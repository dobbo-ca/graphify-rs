//! `graphify prs` and the MCP PR tools: port of upstream `prs.py` (#446).
//!
//! `gh` output and the scanned repository are untrusted: control characters are dropped from
//! every string read from them, `git` runs through `hardened_git`, and the `git` that `gh` itself
//! starts gets the same settings through its environment. Triage asks the Bedrock backend of
//! `--semantic`: `parity/DIVERGENCES.md` D-490.

// These commands have no graphify-go twin, so Go's string semantics buy no parity here.
#![allow(clippy::disallowed_methods)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gostd::json::{Value, unmarshal};

use super::githead::GIT_ENV;
use super::{Error, Out};
use crate::detect::{go_lossy, hardened_git, output_within};
use crate::query;

const HELP: &str = "graphify prs — graph-aware PR dashboard.

Usage:
  graphify prs                   # dashboard of the open PRs (the newest 50)
  graphify prs <number>          # deep dive on one PR
  graphify prs --triage          # Claude on Bedrock ranks your review queue
  graphify prs --worktrees       # show worktree → branch → PR mapping
  graphify prs --conflicts       # PRs sharing graph communities (merge-order risk)
  graphify prs --base <branch>   # filter to PRs targeting this base (default: the default branch)
  graphify prs --repo <owner/repo> --graph <graph.json> --wrong-base";

const GH_TIMEOUT: Duration = Duration::from_secs(30);
const GIT_TIMEOUT: Duration = Duration::from_secs(10);
const STALE_DAYS: i64 = 14;
const STATUS_ORDER: [&str; 8] = [
    "WRONG-BASE",
    "CI-FAIL",
    "CHANGES-REQ",
    "DRAFT",
    "STALE",
    "PENDING",
    "APPROVED",
    "READY",
];
/// The open PRs that are read, the newest first.
const MAX_PRS: usize = 50;
const PR_JSON_FIELDS: &str = "number,title,state,headRefName,baseRefName,author,isDraft,reviewDecision,statusCheckRollup,updatedAt";
const NO_GH: &str = "gh CLI not found or not authenticated. Run: gh auth login";

struct Pr {
    number: i64,
    title: String,
    branch: String,
    base: String,
    author: String,
    draft: bool,
    review: String,
    ci: &'static str,
    days_old: i64,
    expected_base: String,
    worktree: Option<String>,
    communities: Vec<i64>,
    nodes: usize,
    files: Vec<String>,
    /// `gh pr diff` failed: the impact is unknown, not zero.
    unread: bool,
}

impl Pr {
    fn status(&self) -> &'static str {
        if self.base != self.expected_base {
            "WRONG-BASE"
        } else if self.ci == "FAILURE" {
            "CI-FAIL"
        } else if self.review == "CHANGES_REQUESTED" {
            "CHANGES-REQ"
        } else if self.draft {
            "DRAFT"
        } else if self.days_old >= STALE_DAYS {
            "STALE"
        } else if self.review == "APPROVED" {
            "APPROVED"
        } else if self.ci == "PENDING" {
            "PENDING"
        } else {
            "READY"
        }
    }

    fn rank(&self) -> usize {
        let s = self.status();
        STATUS_ORDER.iter().position(|&o| o == s).unwrap_or(99)
    }

    fn blast_radius(&self) -> String {
        if self.unread {
            return "unknown: files unread".to_string();
        }
        if self.nodes == 0 {
            return String::new();
        }
        let (n, c) = (self.nodes, self.communities.len());
        format!(
            "{n} node{} / {c} communit{}",
            if n == 1 { "" } else { "s" },
            if c == 1 { "y" } else { "ies" }
        )
    }

    /// The line of upstream `format_prs_text`, the triage prompt and `triage_prs`.
    fn summary(&self) -> String {
        let impact = match self.blast_radius() {
            b if b.is_empty() => b,
            b => format!("  blast_radius={b}"),
        };
        format!(
            "#{} [{}] CI={} review={} age={}d author={}{impact}",
            self.number,
            self.status(),
            self.ci,
            if self.review.is_empty() {
                "none"
            } else {
                &self.review
            },
            self.days_old,
            self.author
        )
    }
}

/// An untrusted string without its control characters (terminal escapes, newlines).
pub(super) fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

fn text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => clean(s),
        _ => String::new(),
    }
}

/// The stdout of `gh args`, run in `cwd`; `None` on any failure.
fn gh(cwd: Option<&Path>, args: &[&str]) -> Option<Vec<u8>> {
    let mut cmd = Command::new("gh");
    cmd.args(args)
        .env("GH_PROMPT_DISABLED", "1")
        // Either one colours piped output, `--json` too.
        .env_remove("GH_FORCE_TTY")
        .env_remove("CLICOLOR_FORCE");
    if let Some(d) = cwd {
        cmd.current_dir(d);
        for k in GIT_ENV {
            cmd.env_remove(k);
        }
    }
    // `gh` asks `git` which repository this is: what `hardened_git` sets, as environment.
    cmd.env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "core.fsmonitor")
        .env("GIT_CONFIG_VALUE_0", "false")
        .env("GIT_CONFIG_KEY_1", "core.hooksPath")
        .env("GIT_CONFIG_VALUE_1", "/dev/null")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "");
    let out = output_within(&mut cmd, GH_TIMEOUT).ok()?;
    out.status.success().then_some(out.stdout)
}

fn gh_json(cwd: Option<&Path>, args: &[&str], repo: Option<&str>) -> Option<Value> {
    let mut args = args.to_vec();
    if let Some(r) = repo {
        args.extend(["--repo", r]);
    }
    unmarshal(&gh(cwd, &args)?).ok()
}

/// The stdout of a hardened `git args` in `cwd`.
fn git(cwd: Option<&Path>, args: &[&str]) -> Option<String> {
    let mut cmd = hardened_git(cwd.unwrap_or(Path::new(".")));
    if cwd.is_some() {
        for k in GIT_ENV {
            cmd.env_remove(k);
        }
    }
    let out = output_within(cmd.args(args), GIT_TIMEOUT).ok()?;
    out.status.success().then(|| go_lossy(&out.stdout))
}

/// gh, then `origin/HEAD` (not for another repository), then `main`.
fn default_branch(repo: Option<&str>, cwd: Option<&Path>) -> String {
    let mut args = vec!["repo", "view"];
    // A positional argument: one that starts with `-` would be a gh flag.
    args.extend(repo.filter(|r| !r.starts_with('-')));
    args.extend(["--json", "defaultBranchRef"]);
    if let Some(v) = gh_json(cwd, &args, None)
        && let Value::Object(o) = &v
        && let Some(Value::Object(r)) = o.get("defaultBranchRef")
    {
        let name = text(r.get("name"));
        if !name.is_empty() {
            return name;
        }
    }
    if repo.is_none()
        && let Some(out) = git(cwd, &["symbolic-ref", "refs/remotes/origin/HEAD"])
    {
        let r = clean(out.trim());
        let name = r.strip_prefix("refs/remotes/origin/").unwrap_or(&r);
        if !name.is_empty() {
            return name.to_string();
        }
    }
    "main".to_string()
}

fn parse_ci(rollup: Option<&Value>) -> &'static str {
    let Some(Value::Array(runs)) = rollup else {
        return "NONE";
    };
    let (mut conclusions, mut statuses) = (BTreeSet::new(), BTreeSet::new());
    for r in runs {
        let Value::Object(r) = r else { continue };
        // A CheckRun has status and conclusion, a commit status only a state.
        let c = match text(r.get("conclusion")) {
            c if c.is_empty() => text(r.get("state")),
            c => c,
        };
        conclusions.insert(c);
        statuses.insert(text(r.get("status")));
    }
    let any = |set: &BTreeSet<String>, of: &[&str]| of.iter().any(|&v| set.contains(v));
    if any(
        &conclusions,
        &[
            "FAILURE",
            "CANCELLED",
            "TIMED_OUT",
            "ACTION_REQUIRED",
            "STARTUP_FAILURE",
            "ERROR",
        ],
    ) {
        "FAILURE"
    } else if any(
        &statuses,
        &["REQUESTED", "QUEUED", "IN_PROGRESS", "WAITING", "PENDING"],
    ) || any(&conclusions, &["PENDING", "EXPECTED"])
    {
        "PENDING"
    } else if conclusions.contains("SUCCESS") {
        "SUCCESS"
    } else {
        "NONE"
    }
}

fn author(v: Option<&Value>) -> String {
    match v {
        Some(Value::Object(a)) => text(a.get("login")),
        _ => "?".to_string(),
    }
}

fn parse_pr(item: &Value, expected_base: &str) -> Option<Pr> {
    let Value::Object(o) = item else { return None };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    let updated = crate::reflect::parse_date(&text(o.get("updatedAt"))).unwrap_or(now);
    Some(Pr {
        number: match o.get("number") {
            Some(Value::Number(n)) => *n as i64,
            _ => 0,
        },
        title: text(o.get("title")),
        branch: text(o.get("headRefName")),
        base: text(o.get("baseRefName")),
        author: author(o.get("author")),
        draft: matches!(o.get("isDraft"), Some(Value::Bool(true))),
        review: text(o.get("reviewDecision")),
        ci: parse_ci(o.get("statusCheckRollup")),
        days_old: ((now - updated) / 86_400.0).floor() as i64,
        expected_base: expected_base.to_string(),
        worktree: None,
        communities: Vec::new(),
        nodes: 0,
        files: Vec::new(),
        unread: false,
    })
}

/// Said where a list of PRs is not all of them.
fn cut_note() -> String {
    format!("More than {MAX_PRS} open PRs: only the newest {MAX_PRS} are read.")
}

/// The newest open PRs, each with the worktree that has its branch, and whether there are more.
fn fetch_prs(repo: Option<&str>, base: &str, cwd: Option<&Path>) -> Option<(Vec<Pr>, bool)> {
    // One more than is read tells whether that is all.
    let limit = (MAX_PRS + 1).to_string();
    let args = [
        "pr",
        "list",
        "--state",
        "open",
        "--limit",
        &limit,
        "--json",
        PR_JSON_FIELDS,
    ];
    let reply = gh_json(cwd, &args, repo)?;
    let Value::Array(raw) = &reply else {
        return None;
    };
    let worktrees = fetch_worktrees(cwd);
    let mut prs: Vec<Pr> = raw
        .iter()
        .take(MAX_PRS)
        .filter_map(|i| parse_pr(i, base))
        .collect();
    for p in &mut prs {
        p.worktree = worktrees.get(&p.branch).cloned();
    }
    Some((prs, raw.len() > MAX_PRS))
}

/// A path as a git diff header writes it: C-quoted when it has unusual bytes.
pub(super) fn unquote(s: &str) -> String {
    let Some(q) = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return s.to_string();
    };
    let mut out = Vec::new();
    let mut bytes = q.bytes();
    while let Some(b) = bytes.next() {
        if b != b'\\' {
            out.push(b);
            continue;
        }
        out.push(match bytes.next() {
            Some(b'a') => 7,
            Some(b'b') => 8,
            Some(b't') => b'\t',
            Some(b'n') => b'\n',
            Some(b'v') => 11,
            Some(b'f') => 12,
            Some(b'r') => b'\r',
            Some(d @ b'0'..=b'7') => bytes.by_ref().take(2).fold(d - b'0', |n, d| {
                n.wrapping_mul(8).wrapping_add(d.wrapping_sub(b'0'))
            }),
            Some(c) => c,
            None => break,
        });
    }
    go_lossy(&out)
}

/// The paths a git diff changes, both names of a rename. Only header lines start with these words:
/// a line of a hunk starts with a space, `+`, `-` or `\`.
fn diff_files(diff: &str) -> Vec<String> {
    let mut files = Vec::new();
    for line in diff.lines() {
        let path = if let Some(rest) = line.strip_prefix("diff --git ") {
            // `a/P b/P`: two halves. A rename has its own two lines.
            let mid = rest.len() / 2;
            let side =
                |s: Option<&str>, prefix| Some(unquote(s?).strip_prefix(prefix)?.to_string());
            let a = side(rest.get(..mid), "a/");
            a.filter(|a| side(rest.get(mid + 1..), "b/").as_ref() == Some(a))
        } else {
            ["rename from ", "rename to ", "copy to "]
                .iter()
                .find_map(|k| line.strip_prefix(k))
                .map(unquote)
        };
        files.extend(path.map(|f| clean(&f)).filter(|f| !f.is_empty()));
    }
    files
}

/// The files a PR changes; `None` when `gh` fails or times out. Not `--name-only`: it keeps git's
/// quoting and drops the old name of a rename.
fn fetch_files(number: i64, repo: Option<&str>, cwd: Option<&Path>) -> Option<Vec<String>> {
    let n = number.to_string();
    let mut args = vec!["pr", "diff", &n];
    if let Some(r) = repo {
        args.extend(["--repo", r]);
    }
    Some(diff_files(&go_lossy(&gh(cwd, &args)?)))
}

/// Branch to worktree path.
fn fetch_worktrees(cwd: Option<&Path>) -> BTreeMap<String, String> {
    let out = git(cwd, &["worktree", "list", "--porcelain"]).unwrap_or_default();
    let mut map = BTreeMap::new();
    let mut path = "";
    for line in out.split('\n') {
        if line.is_empty() {
            path = "";
        } else if let Some(p) = line.strip_prefix("worktree ") {
            path = p;
        } else if let Some(b) = line.strip_prefix("branch refs/heads/")
            && !path.is_empty()
        {
            map.insert(clean(b), clean(path));
        }
    }
    map
}

/// The communities and the node count of the graph's files that `files` name.
fn impact(files: &[String], graph: &[query::Node]) -> (Vec<i64>, usize) {
    let same = |a: &str, b: &str| a == b || a.strip_suffix(b).is_some_and(|p| p.ends_with('/'));
    let (mut communities, mut nodes) = (BTreeSet::new(), 0);
    for n in graph {
        let src = n.source_file.as_str();
        if !src.is_empty() && files.iter().any(|f| same(src, f) || same(f, src)) {
            communities.extend(n.community);
            nodes += 1;
        }
    }
    (communities.into_iter().collect(), nodes)
}

/// Fetches the file lists, eight at a time, and sets each PR's impact.
fn attach_impact(prs: &mut [&mut Pr], g: &[query::Node], repo: Option<&str>, cwd: Option<&Path>) {
    for chunk in prs.chunks_mut(8) {
        std::thread::scope(|s| {
            for pr in chunk {
                s.spawn(move || {
                    let files = fetch_files(pr.number, repo, cwd);
                    pr.unread = files.is_none();
                    pr.files = files.unwrap_or_default();
                    (pr.communities, pr.nodes) = impact(&pr.files, g);
                });
            }
        });
    }
}

/// The graph's nodes, read as upstream `_load_graph_json`: a value of the wrong type drops only
/// itself, where [`query::load`] refuses the whole graph.
fn load_nodes(path: &Path) -> Result<Vec<query::Node>, String> {
    crate::security::check_graph_file_size(path).map_err(|e| e.to_string())?;
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data);
    let graph = unmarshal(data).map_err(|e| e.to_string())?;
    let Value::Object(graph) = &graph else {
        return Err("not a JSON object".to_string());
    };
    let Some(Value::Array(nodes)) = graph.get("nodes") else {
        return Ok(Vec::new());
    };
    let node = |v: &Value| {
        let Value::Object(o) = v else { return None };
        Some(query::Node {
            id: text(o.get("id")),
            label: text(o.get("label")),
            source_file: text(o.get("source_file")),
            community: match o.get("community") {
                Some(Value::Number(n)) if n.fract() == 0.0 => Some(*n as i64),
                Some(Value::String(s)) => s.trim().parse().ok(),
                _ => None,
            },
            ..Default::default()
        })
    };
    Ok(nodes.iter().filter_map(node).collect())
}

/// Up to four node labels of each community.
fn community_labels(graph: &[query::Node]) -> BTreeMap<i64, Vec<String>> {
    let mut out: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for n in graph {
        let Some(c) = n.community else { continue };
        let label = if n.label.is_empty() { &n.id } else { &n.label };
        let label = clean(label.trim());
        let labels = out.entry(c).or_default();
        if !label.is_empty() && labels.len() < 4 {
            labels.push(label);
        }
    }
    out
}

/// ANSI colours, off when stdout is not a terminal or `NO_COLOR` is set.
#[derive(Clone, Copy)]
struct Paint(bool);

impl Paint {
    fn c(self, code: &str, t: &str) -> String {
        if self.0 {
            format!("\x1b[{code}m{t}\x1b[0m")
        } else {
            t.to_string()
        }
    }
    fn green(self, t: &str) -> String {
        self.c("32", t)
    }
    fn red(self, t: &str) -> String {
        self.c("31", t)
    }
    fn yellow(self, t: &str) -> String {
        self.c("33", t)
    }
    fn cyan(self, t: &str) -> String {
        self.c("36", t)
    }
    fn bold(self, t: &str) -> String {
        self.c("1", t)
    }
    fn dim(self, t: &str) -> String {
        self.c("2", t)
    }

    /// The status, coloured and padded to `width` visible characters.
    fn status(self, s: &str, width: usize) -> String {
        let painted = match s {
            "READY" => self.green(s),
            "APPROVED" => self.bold(&self.green(s)),
            "CI-FAIL" | "CHANGES-REQ" => self.red(s),
            "DRAFT" | "PENDING" => self.yellow(s),
            _ => self.dim(s),
        };
        painted + &" ".repeat(width.saturating_sub(s.len()))
    }

    fn ci(self, s: &str) -> String {
        match s {
            "SUCCESS" => self.green("✓"),
            "FAILURE" => self.red("✗"),
            "PENDING" => self.yellow("…"),
            _ => self.dim("–"),
        }
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    s.chars().take(n - 1).chain(['…']).collect()
}

fn render_dashboard(
    out: Out<'_>,
    p: Paint,
    prs: &[Pr],
    base: &str,
    show_wrong: bool,
) -> Result<(), Error> {
    let (mut actionable, mut wrong): (Vec<&Pr>, Vec<&Pr>) =
        prs.iter().partition(|pr| pr.base == base);
    actionable.sort_by_key(|pr| (pr.rank(), pr.days_old));
    let head = format!(
        "  graphify prs  ·  base: {base}  ·  {} PRs",
        actionable.len()
    );
    w!(out, "\n{}\n\n", p.bold(&head))?;
    if actionable.is_empty() {
        w!(
            out,
            "{}\n",
            p.dim("  No open PRs targeting this base branch.")
        )?;
    } else {
        w!(
            out,
            "     #  CI  STATUS         UPDATED   IMPACT                  TITLE\n"
        )?;
        let rule = |n| "─".repeat(n);
        w!(
            out,
            "  {}  {}  {}  {}  {}  {}\n",
            rule(4),
            rule(2),
            rule(13),
            rule(8),
            rule(22),
            rule(40)
        )?;
    }
    for pr in &actionable {
        let age = if pr.days_old > 0 {
            format!("{}d", pr.days_old)
        } else {
            "today".to_string()
        };
        let blast = pr.blast_radius();
        let blast = if blast.is_empty() {
            "–".to_string()
        } else {
            truncate(&blast, 22)
        };
        let blast = p.dim(&blast) + &" ".repeat(22usize.saturating_sub(blast.chars().count()));
        let num = format!("#{}", pr.number);
        w!(
            out,
            "  {}{}{}  {}  {}  {age:>6}   {blast}  {}{}\n",
            p.bold(&num),
            " ".repeat(6usize.saturating_sub(num.len())),
            match pr.worktree {
                Some(_) => format!(" {}", p.cyan("⬡")),
                None => "  ".to_string(),
            },
            p.ci(pr.ci),
            p.status(pr.status(), 13),
            truncate(&pr.title, 52),
            if pr.draft {
                p.dim(" [draft]")
            } else {
                String::new()
            }
        )?;
    }
    let count = |s: &str| actionable.iter().filter(|pr| pr.status() == s).count();
    let mut parts = Vec::new();
    for (status, what) in [
        ("READY", "ready"),
        ("APPROVED", "approved"),
        ("PENDING", "pending CI"),
        ("CI-FAIL", "CI failing"),
        ("CHANGES-REQ", "changes requested"),
        ("DRAFT", "draft"),
        ("STALE", "stale"),
    ] {
        let n = count(status);
        if n > 0 {
            let t = format!("{n} {what}");
            parts.push(match status {
                "READY" => p.green(&t),
                "APPROVED" => p.bold(&p.green(&t)),
                "CI-FAIL" | "CHANGES-REQ" => p.red(&t),
                "STALE" => p.dim(&t),
                _ => p.yellow(&t),
            });
        }
    }
    if !wrong.is_empty() {
        parts.push(p.dim(&format!("{} wrong base", wrong.len())));
    }
    w!(out, "\n  {}\n\n", parts.join(" · "))?;
    if !wrong.is_empty() && show_wrong {
        let head = format!("  ── {} PRs targeting wrong base ──", wrong.len());
        w!(out, "{}\n", p.dim(&head))?;
        wrong.sort_by_key(|pr| std::cmp::Reverse(pr.number));
        for pr in wrong {
            let line = format!(
                "  #{:4}  base={:12}  {}",
                pr.number,
                pr.base,
                truncate(&pr.title, 60)
            );
            w!(out, "{}\n", p.dim(&line))?;
        }
        w!(out, "\n")?;
    }
    Ok(())
}

fn render_worktrees(
    out: Out<'_>,
    p: Paint,
    prs: &[Pr],
    worktrees: &BTreeMap<String, String>,
) -> Result<(), Error> {
    w!(out, "\n{}\n\n", p.bold("  Worktrees"))?;
    if worktrees.is_empty() {
        return w!(out, "{}\n\n", p.dim("  No active worktrees found."));
    }
    for (branch, path) in worktrees {
        w!(out, "  {}\n    {} {branch}", p.cyan(path), p.dim("branch:"))?;
        match prs.iter().rev().find(|pr| pr.branch == *branch) {
            Some(pr) => w!(
                out,
                "  ->  PR {}  [{}]  {}\n\n",
                p.bold(&format!("#{}", pr.number)),
                p.status(pr.status(), 0),
                truncate(&pr.title, 50)
            )?,
            None => w!(out, "  {}\n\n", p.dim("(no open PR)"))?,
        }
    }
    Ok(())
}

fn render_conflicts(
    out: Out<'_>,
    p: Paint,
    prs: &[Pr],
    base: &str,
    labels: &BTreeMap<i64, Vec<String>>,
    cut: bool,
) -> Result<(), Error> {
    // In order of first appearance, as a Python dict.
    let mut by_community: Vec<(i64, Vec<&Pr>)> = Vec::new();
    let mut any = false;
    for pr in prs {
        if pr.base != base {
            continue;
        }
        for &c in &pr.communities {
            any = true;
            match by_community.iter_mut().find(|(k, _)| *k == c) {
                Some((_, v)) => v.push(pr),
                None => by_community.push((c, vec![pr])),
            }
        }
    }
    let unread: Vec<String> = prs
        .iter()
        .filter(|pr| pr.base == base && pr.unread)
        .map(|pr| format!("#{}", pr.number))
        .collect();
    if !unread.is_empty() {
        let t = format!(
            "\n  Could not read the file list of PR {}: its overlap is unknown.",
            unread.join(", ")
        );
        w!(out, "{}\n", p.yellow(&t))?;
    }
    if !any {
        // Unread lists, said above, are why: the graph is not at fault.
        if !unread.is_empty() {
            return w!(out, "\n");
        }
        let t = "\n  No graph impact data - run with a valid graph.json to detect conflicts.\n";
        return w!(out, "{}\n", p.dim(t));
    }
    by_community.retain(|(_, v)| v.len() > 1);
    if by_community.is_empty() {
        if !unread.is_empty() {
            let t = "\n  No community overlap between the other open PRs.\n";
            return w!(out, "{}\n", p.dim(t));
        }
        if cut {
            let t = "\n  No community overlap between the PRs that were read.\n";
            return w!(out, "{}\n", p.dim(t));
        }
        let t = "\n  No community overlap between open PRs - safe to merge in any order.\n";
        return w!(out, "{}\n", p.green(t));
    }
    by_community.sort_by_key(|(_, v)| std::cmp::Reverse(v.len()));
    let head = "  Community conflicts (PRs sharing the same graph community)";
    w!(out, "\n{}\n\n", p.bold(head))?;
    for (c, v) in by_community {
        let names = match labels.get(&c) {
            Some(l) if !l.is_empty() => p.dim(&format!("  — {}", l.join(", "))),
            _ => String::new(),
        };
        w!(
            out,
            "  {}{names}  ({} PRs overlap)\n",
            p.yellow(&format!("Community {c}")),
            v.len()
        )?;
        for pr in v {
            w!(
                out,
                "    #{:4}  {}  {}\n",
                pr.number,
                p.status(pr.status(), 13),
                truncate(&pr.title, 55)
            )?;
        }
        w!(out, "\n")?;
    }
    Ok(())
}

fn render_detail(out: Out<'_>, p: Paint, pr: &Pr) -> Result<(), Error> {
    let head = format!("  PR #{}  ·  {}", pr.number, p.status(pr.status(), 0));
    w!(out, "\n{}\n  {}\n\n", p.bold(&head), pr.title)?;
    w!(
        out,
        "  {}  {}  ->  {}\n",
        p.dim("branch:"),
        pr.branch,
        pr.base
    )?;
    w!(out, "  {}  {}\n", p.dim("author:"), pr.author)?;
    w!(out, "  {} {}d ago\n", p.dim("updated:"), pr.days_old)?;
    w!(out, "  {}      {} {}\n", p.dim("CI:"), p.ci(pr.ci), pr.ci)?;
    if !pr.review.is_empty() {
        w!(out, "  {} {}\n", p.dim("review:"), pr.review)?;
    }
    if let Some(wt) = &pr.worktree {
        w!(out, "  {} {}\n", p.dim("worktree:"), p.cyan(wt))?;
    }
    if pr.nodes > 0 {
        w!(
            out,
            "\n  {}  {}\n",
            p.bold("Graph impact:"),
            pr.blast_radius()
        )?;
        w!(out, "  {} {:?}\n", p.dim("communities:"), pr.communities)?;
        if !pr.files.is_empty() {
            w!(out, "  {} {}\n", p.dim("files changed:"), pr.files.len())?;
            for f in pr.files.iter().take(10) {
                w!(out, "    {}\n", p.dim(f))?;
            }
            if pr.files.len() > 10 {
                let more = format!("    … and {} more", pr.files.len() - 10);
                w!(out, "{}\n", p.dim(&more))?;
            }
        }
    } else if pr.unread {
        let t = pr.blast_radius();
        w!(out, "\n  {}  {t}\n", p.bold("Graph impact:"))?;
    }
    w!(out, "\n")
}

/// Ranks the review queue with the model of the `--semantic` backend. A failure is only reported,
/// as upstream does.
fn triage(out: Out<'_>, stderr: Out<'_>, p: Paint, prs: &[Pr], base: &str) -> Result<(), Error> {
    let lines: Vec<String> = prs
        .iter()
        .filter(|pr| pr.base == base && !["WRONG-BASE", "STALE"].contains(&pr.status()))
        .map(|pr| format!("PR {}\n  title: {}", pr.summary(), pr.title))
        .collect();
    if lines.is_empty() {
        return w!(out, "{}\n", p.dim("  No actionable PRs to triage."));
    }
    let prompt = format!(
        "You are a senior engineer helping triage a PR review queue. Given these open PRs, rank them by review priority for the repo maintainer. For each PR give: priority number, one sentence on what action to take and why. Be direct and specific. Format each as: #<number> — <action>.\n\n{}",
        lines.join("\n\n")
    );
    w!(
        out,
        "\n{}{}\n\n",
        p.bold("  Triage"),
        p.dim(&format!(" (bedrock / {})", ::bedrock::MODEL))
    )?;
    let _ = out.flush();
    let answer = ::bedrock::Client::new(::bedrock::Config::new("us-east-1"))
        .and_then(|c| c.complete(&prompt));
    match answer {
        Ok(a) => {
            for line in a.lines() {
                w!(out, "  {}\n", clean(line))?;
            }
            w!(out, "\n")
        }
        Err(e) => {
            let t = format!("Triage failed: {}", clean(&e.to_string()));
            w!(stderr, "\n\n  {}\n", p.red(&t))
        }
    }
}

/// `graphify prs [number] [--triage|--worktrees|--conflicts] [--base B] [--repo R] [--graph path]`.
pub fn cmd_prs(args: &[OsString], out: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let (mut base, mut repo, mut graph, mut number) = (None, None, None, None);
    let (mut do_triage, mut do_worktrees, mut do_conflicts, mut wrong) =
        (false, false, false, false);
    let mut args = super::main::strs(args).into_iter();
    while let Some(a) = args.next() {
        let value = |v: Option<String>| v.ok_or_else(|| super::msg(format!("{a} needs a value")));
        match a.as_str() {
            "--triage" => do_triage = true,
            "--worktrees" => do_worktrees = true,
            "--conflicts" => do_conflicts = true,
            "--wrong-base" => wrong = true,
            "--base" | "-b" => base = Some(value(args.next())?),
            "--repo" | "-R" => repo = Some(value(args.next())?),
            "--graph" => graph = Some(value(args.next())?),
            "-h" | "--help" => return w!(out, "{HELP}\n"),
            _ => match a.split_once('=') {
                Some(("--base", v)) => base = Some(v.to_string()),
                Some(("--repo", v)) => repo = Some(v.to_string()),
                Some(("--graph", v)) => graph = Some(v.to_string()),
                // Upstream ignores any other argument: the report is then not the one asked for.
                _ => match a.trim_start_matches('#').parse::<i64>() {
                    Ok(n) if n >= 0 => number = Some(n),
                    _ => return Err(super::msg(format!("unknown argument {a}"))),
                },
            },
        }
    }
    let p = Paint(
        std::io::stdout().is_terminal()
            && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty()),
    );
    let repo = repo.as_deref();
    let graph = PathBuf::from(graph.unwrap_or_else(super::main::default_graph_path));
    let base = base.unwrap_or_else(|| default_branch(repo, None));
    let Some((mut prs, cut)) = fetch_prs(repo, &base, None) else {
        w!(stderr, "{}\n", p.red(&format!("  Error: {NO_GH}")))?;
        return Err(Error::Exit(1));
    };
    // An absent or unreadable graph only means no impact; the second is said.
    let mut load = || {
        if !graph.exists() {
            return None;
        }
        load_nodes(&graph)
            .map_err(|e| {
                let t = format!("  warning: no graph impact, {}: {e}", graph.display());
                let _ = w!(stderr, "{}\n", clean(&t));
            })
            .ok()
    };

    if let Some(number) = number {
        let found = prs.iter().position(|pr| pr.number == number);
        let mut pr = match found {
            Some(i) => prs.swap_remove(i),
            None => {
                let n = number.to_string();
                let args = ["pr", "view", &n, "--json", PR_JSON_FIELDS];
                let open = gh_json(None, &args, repo)
                    .filter(|v| matches!(v, Value::Object(o) if text(o.get("state")) == "OPEN"));
                let Some(mut pr) = open.and_then(|v| parse_pr(&v, &base)) else {
                    let t = format!("  PR #{number} not found in open PRs.");
                    w!(stderr, "{}\n", p.red(&t))?;
                    return Err(Error::Exit(1));
                };
                pr.worktree = fetch_worktrees(None).remove(&pr.branch);
                pr
            }
        };
        if let Some(g) = load() {
            attach_impact(&mut [&mut pr], &g, repo, None);
        }
        return render_detail(out, p, &pr);
    }

    if cut {
        w!(out, "\n{}\n", p.yellow(&format!("  {}", cut_note())))?;
    }
    // One `gh pr diff` per PR: only for the views that show impact.
    let mut labels = BTreeMap::new();
    if (do_triage || do_conflicts)
        && let Some(g) = load()
    {
        let mut open: Vec<&mut Pr> = prs
            .iter_mut()
            .filter(|pr| pr.status() != "WRONG-BASE")
            .collect();
        attach_impact(&mut open, &g, repo, None);
        labels = community_labels(&g);
    }

    if do_triage {
        render_dashboard(out, p, &prs, &base, wrong)?;
        triage(out, stderr, p, &prs, &base)
    } else if do_worktrees {
        render_worktrees(out, p, &prs, &fetch_worktrees(None))
    } else if do_conflicts {
        render_dashboard(out, p, &prs, &base, wrong)?;
        render_conflicts(out, p, &prs, &base, &labels, cut)
    } else {
        render_dashboard(out, p, &prs, &base, wrong)
    }
}

/// MCP `list_prs`.
pub(super) fn list_text(repo: Option<&str>, base: Option<&str>, cwd: Option<&Path>) -> String {
    let base = base.map_or_else(|| default_branch(repo, cwd), str::to_string);
    let Some((prs, cut)) = fetch_prs(repo, &base, cwd) else {
        return format!("Error: {NO_GH}");
    };
    let mut actionable: Vec<&Pr> = prs.iter().filter(|p| p.base == base).collect();
    actionable.sort_by_key(|p| (p.rank(), p.days_old));
    let mut lines = vec![format!(
        "Open PRs targeting {base}: {}  ({} on wrong base, not shown)\n",
        actionable.len(),
        prs.len() - actionable.len()
    )];
    if cut {
        lines.push(cut_note());
    }
    lines.extend(
        actionable
            .iter()
            .map(|p| format!("{}\n  {}", p.summary(), p.title)),
    );
    lines.join("\n\n")
}

/// MCP `get_pr_impact`: any base branch.
pub(super) fn impact_text(
    number: i64,
    repo: Option<&str>,
    cwd: Option<&Path>,
    g: &query::Graph,
) -> String {
    let n = number.to_string();
    let args = ["pr", "view", &n, "--json", PR_JSON_FIELDS];
    let Some(pr) = gh_json(cwd, &args, repo).and_then(|v| parse_pr(&v, "")) else {
        return format!("Error: PR #{number} not found or gh not authenticated.");
    };
    let Some(files) = fetch_files(number, repo, cwd) else {
        return format!(
            "PR #{number}: could not read its file list (gh pr diff failed or timed out); graph impact is unknown."
        );
    };
    if files.is_empty() {
        return format!("PR #{number}: no changed files found (may require gh auth).");
    }
    let (communities, nodes) = impact(&files, &g.nodes);
    let mut lines = vec![
        format!("PR #{number}: {}", pr.title),
        format!(
            "CI: {}  Review: {}",
            pr.ci,
            if pr.review.is_empty() {
                "none"
            } else {
                &pr.review
            }
        ),
        format!("Base: {}  Author: {}", pr.base, pr.author),
        format!(
            "\nGraph impact: {nodes} nodes across {} communities",
            communities.len()
        ),
        format!("Communities touched: {communities:?}"),
        format!("Files changed ({}):", files.len()),
    ];
    lines.extend(files.iter().take(20).map(|f| format!("  {f}")));
    if files.len() > 20 {
        lines.push(format!("  … and {} more", files.len() - 20));
    }
    lines.join("\n")
}

/// MCP `triage_prs`: the data for the client's model to rank.
pub(super) fn triage_text(
    repo: Option<&str>,
    base: Option<&str>,
    cwd: Option<&Path>,
    g: &query::Graph,
    // The paths of this host, not for a client on the network.
    host_paths: bool,
) -> String {
    let base = base.map_or_else(|| default_branch(repo, cwd), str::to_string);
    let Some((mut prs, cut)) = fetch_prs(repo, &base, cwd) else {
        return format!("Error: {NO_GH}");
    };
    let mut actionable: Vec<&mut Pr> = prs
        .iter_mut()
        .filter(|p| p.base == base && !["WRONG-BASE", "STALE"].contains(&p.status()))
        .collect();
    if actionable.is_empty() {
        let note = if cut { cut_note() } else { String::new() };
        let t = format!("No actionable PRs targeting {base}. {note}");
        return t.trim_end().to_string();
    }
    attach_impact(&mut actionable, &g.nodes, repo, cwd);
    actionable.sort_by_key(|p| p.rank());
    let mut lines = vec![format!(
        "Actionable PRs targeting {base}: {}\nRank these by review priority. Higher blast_radius = more graph communities affected = higher merge risk.\n",
        actionable.len()
    )];
    if cut {
        lines.push(cut_note());
    }
    lines.extend(actionable.iter().map(|p| {
        let wt = p
            .worktree
            .as_ref()
            .filter(|_| host_paths)
            .map_or_else(String::new, |w| format!("  worktree={w}"));
        format!("PR {}{wt}\n  title: {}", p.summary(), p.title)
    }));
    lines.join("\n\n")
}
