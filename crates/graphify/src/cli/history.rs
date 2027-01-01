//! `graphify history` and `update --history`: port of upstream graphify 0.9.139
//! `cli.py:_cmd_history` and `cli.py:_ingest_history_sidecar` over [`crate::history`].
//! `--store` (queries on the SQLite export) is not ported (`parity/DIVERGENCES.md` D-1300).

#![allow(clippy::disallowed_methods)] // no graphify-go twin: Go string semantics buy nothing

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::time::Duration;

use gostd::filepath::{dir, join};
use gostd::json::Value;

use super::gitref::Rev;
use super::lookup::{source_lines, source_root};
use super::main::{lock_out, out_dir, strs};
use super::{Error, Out, msg};
use crate::detect::{git_may_fetch, hardened_git, output_within};
use crate::fsutil::write_file_atomic;
use crate::history::{
    History, Ingest, Obj, Policy, Report, SCHEMA, View, int, normalize, now, pick, sqlite, text,
    view_attrs,
};

const GIT_TIMEOUT: Duration = Duration::from_secs(10);
/// A bad `history.json` value, sha or timestamp.
const EXIT_BAD_VALUE: i32 = 4;
/// How many entities `cite` answers for.
const CITE_CAP: usize = 50;

const USAGE: &str = "Usage:
  graphify history stats [--history PATH]
  graphify history timeline <node-or-edge-selector> [--history PATH]
  graphify history as-of <ISO> [--tx ISO] [--out PATH] [--history PATH]
  graphify history at-commit <sha> [--out PATH] [--history PATH]
  graphify history cite <selector> [--at-commit SHA | --as-of ISO [--tx ISO]]
                          [--repo PATH] [--context N] [--history PATH]
  graphify history neighbors <node-id> [--at-commit SHA | --as-of ISO [--tx ISO]]
                          [--history PATH]
  graphify history export-sqlite <db-path> [--history PATH]
  graphify history ingest <graph.json> [--valid ISO] [--tx ISO] [--commit SHA]
                          [--policy tx-latest|confidence|valid-latest]
                          [--partial] [--history PATH]
";

struct Args<'a> {
    rest: Vec<String>,
    stderr: Out<'a>,
}

impl Args<'_> {
    fn fail(&mut self, code: i32, message: &str) -> Error {
        match w!(self.stderr, "error: {message}\n") {
            Ok(()) => Error::Exit(code),
            Err(e) => e,
        }
    }

    fn opt(&mut self, name: &str) -> Result<Option<String>, Error> {
        let Some(i) = self.rest.iter().position(|a| a == name) else {
            return Ok(None);
        };
        if i + 1 >= self.rest.len() {
            return Err(self.fail(2, &format!("{name} requires a value")));
        }
        let value = self.rest.remove(i + 1);
        self.rest.remove(i);
        Ok(Some(value))
    }

    /// The `N` positional arguments left after the options.
    fn positional<const N: usize>(&mut self) -> Result<[String; N], Error> {
        let args = std::mem::take(&mut self.rest);
        match <[String; N]>::try_from(args) {
            Ok(a) if a.iter().all(|a| !a.starts_with("--")) => Ok(a),
            _ => {
                w!(self.stderr, "{USAGE}")?;
                Err(Error::Exit(2))
            }
        }
    }

    fn time(&mut self, value: &str) -> Result<String, Error> {
        match normalize(value) {
            Some(t) => Ok(t),
            None => Err(self.fail(EXIT_BAD_VALUE, &format!("not an ISO 8601 time: {value}"))),
        }
    }

    /// The view that `--at-commit`, `--as-of` and `--tx` ask for.
    fn view(&mut self, history: &History, q: &Query) -> Result<View, Error> {
        if let Some(sha) = &q.sha {
            return match history.commit_seq(sha) {
                Ok(seq) => Ok(View::Commit(seq)),
                Err(e) => Err(self.fail(EXIT_BAD_VALUE, &e)),
            };
        }
        if q.valid.is_none() && q.tx.is_none() {
            return Ok(View::Live);
        }
        let at = now();
        Ok(View::At {
            valid: self.time(q.valid.as_deref().unwrap_or(&at))?,
            tx: self.time(q.tx.as_deref().unwrap_or(&at))?,
        })
    }

    fn query(&mut self) -> Result<Query, Error> {
        let q = Query {
            sha: self.opt("--at-commit")?,
            valid: self.opt("--as-of")?,
            tx: self.opt("--tx")?,
        };
        if q.sha.is_some() && (q.valid.is_some() || q.tx.is_some()) {
            return Err(self.fail(2, "--at-commit does not go with --as-of or --tx"));
        }
        Ok(q)
    }
}

struct Query {
    sha: Option<String>,
    valid: Option<String>,
    tx: Option<String>,
}

fn load(path: &str) -> Result<History, Error> {
    History::load(Path::new(path)).map_err(Error::Msg)
}

fn save(path: &Path, history: History) -> Result<(), Error> {
    let data = history.into_json().map_err(msg)?;
    if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(d).map_err(msg)?;
    }
    write_file_atomic(path, &data, 0o644).map_err(msg)
}

fn read_graph(path: &str) -> Result<Obj, Error> {
    let data = fs::read(path).map_err(|e| Error::Msg(format!("{path}: {e}")))?;
    let mut v: Value = gostd::json::unmarshal(&data).map_err(msg)?;
    // Any other object would read as an empty graph, and a full ingest would remove all facts.
    let list = |m: &Obj, k: &str| matches!(m.get(k), Some(Value::Array(_)));
    match &mut v {
        // The edge list is the one `History::ingest` reads: `edges` only without `links`.
        Value::Object(m)
            if list(m, "nodes")
                && list(
                    m,
                    if m.contains_key("links") {
                        "links"
                    } else {
                        "edges"
                    },
                ) =>
        {
            Ok(std::mem::take(m))
        }
        _ => Err(Error::Msg(format!(
            "{path} is not a graph.json: it needs the arrays `nodes` and `links` or `edges`"
        ))),
    }
}

/// `git -C dir args` on one line, or `None`. The repository's config is untrusted.
fn git(dir: &str, args: &[&str]) -> Option<String> {
    let dir = if Path::new(dir).is_dir() {
        dir.to_string()
    } else {
        gostd::filepath::dir(dir)
    };
    let mut cmd = hardened_git(Path::new(&dir));
    let out = output_within(cmd.args(args), GIT_TIMEOUT).ok()?;
    let line = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !line.is_empty()).then_some(line)
}

/// The committer date of HEAD. `log.showSignature` would run the config's `gpg.program`.
fn head_time(dir: &str) -> Option<String> {
    let args = [
        "-c",
        "log.showSignature=false",
        "show",
        "-s",
        "--no-show-signature",
        "--format=%cI",
        "HEAD",
        // A file named HEAD makes the name ambiguous without it.
        "--",
    ];
    normalize(&git(dir, &args)?)
}

fn head_sha(dir: &str) -> Option<String> {
    git(dir, &["rev-parse", "HEAD"])
}

/// The lock of the directory of `path`. A writer takes it before it reads the graph, HEAD and
/// the history, so that a run that waited records what is there after the wait.
fn lock(path: &str, stderr: Out<'_>) -> Result<Option<fs::File>, Error> {
    let parent = dir(path);
    let _ = fs::create_dir_all(&parent);
    lock_out(&parent, stderr)
}

/// Loads the history at `path`, folds `graph` into it and writes it. The caller holds [`lock`].
fn fold(path: &str, graph: &Obj, run: &Ingest<'_>) -> Result<Report, Error> {
    let mut history = load(path)?;
    let report = history.ingest(graph, run);
    save(Path::new(path), history)?;
    Ok(report)
}

/// `update --history`: adds the graph.json in `out` to `out/history.json`. A failure is
/// reported and does not fail the update.
pub(super) fn add_build(
    root: &str,
    out: &str,
    stdout: Out<'_>,
    stderr: Out<'_>,
) -> Result<(), Error> {
    let graph_path = join(&[out, "graph.json"]);
    if fs::metadata(&graph_path).is_err() {
        return Ok(());
    }
    let path = join(&[out, "history.json"]);
    let _lock = match lock(&path, stderr) {
        Ok(l) => l,
        Err(e) => return w!(stderr, "[graphify history] skipped: {e}\n"),
    };
    let tx = now();
    let valid = head_time(root).unwrap_or_else(|| tx.clone());
    let commit = head_sha(root);
    let run = Ingest {
        valid: &valid,
        tx: &tx,
        commit: commit.as_deref(),
        policy: Policy::TxLatest,
        full: true,
    };
    match read_graph(&graph_path).and_then(|g| fold(&path, &g, &run)) {
        Ok(r) => w!(
            stdout,
            "History updated ({path}): +{} new, {} reappeared, {} revised, {} corrected, {} tombstoned, {} unchanged ({} moved line) (valid_time={valid})\n",
            r.added,
            r.reappeared,
            r.revised,
            r.superseded,
            r.tombstoned,
            r.unchanged,
            r.relocated
        ),
        Err(e) => w!(stderr, "[graphify history] skipped: {e}\n"),
    }
}

pub(super) fn cmd_history(
    args: &[OsString],
    stdout: Out<'_>,
    stderr: Out<'_>,
) -> Result<(), Error> {
    let mut rest = strs(args);
    if rest.is_empty() {
        w!(stderr, "{USAGE}")?;
        return Err(Error::Exit(2));
    }
    let sub = rest.remove(0);
    let mut a = Args { rest, stderr };
    let path = match a.opt("--history")? {
        Some(p) => p,
        None => join(&[&out_dir(), "history.json"]),
    };
    if a.rest.iter().any(|x| x == "--store") {
        return Err(a.fail(
            2,
            "--store is not supported; history.json gives the same answers",
        ));
    }
    match sub.as_str() {
        "stats" => {
            a.positional::<0>()?;
            stats(&path, stdout)
        }
        "timeline" => {
            let [selector] = a.positional()?;
            timeline(&path, &selector, stdout)
        }
        "neighbors" => neighbors(&mut a, &path, stdout),
        "as-of" => {
            let out = a.opt("--out")?;
            let tx = a.opt("--tx")?;
            let [valid] = a.positional()?;
            let history = load(&path)?;
            let shown = tx.clone().unwrap_or_else(|| "now".to_string());
            let q = Query {
                sha: None,
                valid: Some(valid.clone()),
                tx,
            };
            let view = a.view(&history, &q)?;
            let note = format!("valid_at={valid}, tx_at={shown}");
            emit(&history.graph(&view), out.as_deref(), &note, stdout)
        }
        "at-commit" => {
            let out = a.opt("--out")?;
            let [sha] = a.positional()?;
            let history = load(&path)?;
            let q = Query {
                sha: Some(sha.clone()),
                valid: None,
                tx: None,
            };
            let view = a.view(&history, &q)?;
            let note = format!("at commit {sha}");
            emit(&history.graph(&view), out.as_deref(), &note, stdout)
        }
        "cite" => cite(&mut a, &path, stdout),
        "export-sqlite" => {
            let [db] = a.positional()?;
            let history = load(&path)?;
            let rows = sqlite::export(&history, Path::new(&db)).map_err(Error::Msg)?;
            w!(
                stdout,
                "wrote {rows} versions, {} commits to {db}\n",
                history.commits().len()
            )
        }
        "ingest" => ingest(&mut a, &path, stdout),
        _ => {
            w!(
                a.stderr,
                "error: unknown history subcommand '{sub}'\n{USAGE}"
            )?;
            Err(Error::Exit(2))
        }
    }
}

fn stats(path: &str, stdout: Out<'_>) -> Result<(), Error> {
    let history = load(path)?;
    w!(stdout, "history: {path}  (schema {SCHEMA})\n")?;
    for (name, (entities, versions, live)) in ["nodes", "edges"].into_iter().zip(history.counts()) {
        w!(
            stdout,
            "  {name}: {entities} entities, {versions} versions, {live} live, {} tombstoned\n",
            entities - live
        )?;
    }
    w!(stdout, "  commits recorded: {}\n", history.commits().len())
}

fn timeline(path: &str, selector: &str, stdout: Out<'_>) -> Result<(), Error> {
    let history = load(path)?;
    let rows = history.timeline(selector);
    if rows.is_empty() {
        return w!(stdout, "no history for '{selector}'\n");
    }
    for (kind, entity, v) in rows {
        let attr = |k: &str| match v.get("attrs") {
            Some(Value::Object(m)) => text(m, k).filter(|s| !s.is_empty()),
            _ => None,
        };
        let tag = attr("relation")
            .or_else(|| attr("confidence"))
            .unwrap_or(kind);
        let at = |k: &str, open: &'static str| text(v, k).unwrap_or(open).to_string();
        w!(
            stdout,
            "[{kind}] {entity} ({tag})\n    valid: {} -> {}\n    tx:    {} -> {}\n",
            at("valid_from", "?"),
            at("valid_to", "open"),
            at("tx_from", "?"),
            at("tx_to", "current")
        )?;
    }
    Ok(())
}

fn neighbors(a: &mut Args<'_>, path: &str, stdout: Out<'_>) -> Result<(), Error> {
    let q = a.query()?;
    let [id] = a.positional()?;
    let history = load(path)?;
    let view = a.view(&history, &q)?;
    let (node, edges, others) = history.neighbors(&id, &view);
    if node.is_none() && edges.is_empty() {
        return w!(stdout, "no neighbourhood for '{id}' in this view\n");
    }
    let label = node.as_ref().and_then(|n| text(n, "label")).unwrap_or(&id);
    w!(
        stdout,
        "{label}  ({} edges, {others} neighbours)\n",
        edges.len()
    )?;
    for e in &edges {
        let get = |k: &str| text(e, k).unwrap_or("");
        w!(
            stdout,
            "  [{}] {} -> {}\n",
            get("relation"),
            get("source"),
            get("target")
        )?;
    }
    Ok(())
}

fn emit(graph: &Value, out: Option<&str>, note: &str, stdout: Out<'_>) -> Result<(), Error> {
    let data = gostd::json::marshal(graph).map_err(msg)?;
    let Some(out) = out else {
        // `w!` keeps the closed-pipe exit 0.
        return w!(stdout, "{}\n", String::from_utf8_lossy(&data));
    };
    let count = |k: &str| match graph {
        Value::Object(m) => match m.get(k) {
            Some(Value::Array(a)) => a.len(),
            _ => 0,
        },
        _ => 0,
    };
    if let Some(d) = Path::new(out)
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
    {
        fs::create_dir_all(d).map_err(msg)?;
    }
    write_file_atomic(Path::new(out), &data, 0o644).map_err(msg)?;
    w!(
        stdout,
        "wrote {} nodes, {} edges to {out} ({note})\n",
        count("nodes"),
        count("links")
    )
}

/// The first and last line that `source_location` (`L12` or `L12-L20`) names.
fn line_span(loc: &str) -> Option<(usize, usize)> {
    let mut numbers = loc
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|n| n.parse::<usize>().ok());
    let start = numbers.next()?;
    let end = numbers.next().unwrap_or(start);
    Some((start.min(end), start.max(end)))
}

/// `history cite`: the source lines behind each fact. history.json is untrusted: a path is
/// read only under the repository root ([`source_lines`]), and a commit id reaches git only
/// when it is hex, so that no value can be an option.
fn cite(a: &mut Args<'_>, path: &str, stdout: Out<'_>) -> Result<(), Error> {
    let q = a.query()?;
    let repo = a.opt("--repo")?;
    let context = match a.opt("--context")? {
        None => 0,
        Some(v) => match v.parse::<usize>() {
            Ok(n) => n,
            Err(_) => return Err(a.fail(2, "--context must be an integer of 0 or more")),
        },
    };
    let [selector] = a.positional()?;
    let history = load(path)?;
    let view = a.view(&history, &q)?;
    let repo = repo.unwrap_or_else(|| source_root(&join(&[&dir(path), "graph.json"])));
    // The commit whose blobs are read, and why they cannot be.
    let (rev, refused) = match &view {
        View::Commit(seq) => {
            let sha = history.commit_sha(*seq).unwrap_or("");
            if !(4..=64).contains(&sha.len()) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                (None, Some("the history records no valid commit id"))
            } else if git_may_fetch(Path::new(&repo)) {
                (None, Some("a partial clone needs git 2.45 or newer"))
            } else {
                let rev = Rev {
                    graph_path: String::new(),
                    repo: repo.clone(),
                    sha: sha.to_string(),
                    // relative to `repo`, which can be below the top of the repository
                    prefix: "./".to_string(),
                };
                (Some(rev), None)
            }
        }
        _ => (None, None),
    };
    let source = match (&view, &rev) {
        (View::Commit(_), Some(r)) => r.sha.chars().take(12).collect(),
        (View::Commit(_), None) => "?".to_string(),
        _ => "worktree".to_string(),
    };
    let mut files: HashMap<String, Option<Vec<String>>> = HashMap::new();
    let mut any = false;
    for (kind, entity, versions) in history.select(&selector).take(CITE_CAP) {
        any = true;
        let Some(version) = pick(versions, &view) else {
            w!(
                stdout,
                "[{kind}] {entity}  (no location)\n  -- not present in this view\n"
            )?;
            continue;
        };
        let attrs = view_attrs(version, &view);
        let file = text(&attrs, "source_file").filter(|f| !f.is_empty());
        let span = text(&attrs, "source_location")
            .and_then(line_span)
            .or_else(|| {
                let n = usize::try_from(int(&attrs, "source_location")?).ok()?;
                Some((n, n))
            });
        let at = match (file, span) {
            (Some(f), Some((line, _))) if line > 0 => format!("{f}:{line}"),
            _ => "(no location)".to_string(),
        };
        w!(stdout, "[{kind}] {entity}  {at} @ {source}\n")?;
        let (Some(file), Some((start, end))) = (file, span) else {
            w!(stdout, "  -- no source location recorded\n")?;
            continue;
        };
        if let Some(why) = refused {
            w!(stdout, "  -- {why}\n")?;
            continue;
        }
        let lines = files
            .entry(file.to_string())
            .or_insert_with(|| source_lines(&repo, rev.as_ref(), file));
        let Some(lines) = lines else {
            let why = if rev.is_some() {
                "file absent at that commit"
            } else {
                "file not found in work tree"
            };
            w!(stdout, "  -- {why}\n")?;
            continue;
        };
        let first = start.saturating_sub(context).max(1);
        let last = end.saturating_add(context).min(lines.len());
        if first > lines.len() {
            w!(stdout, "  -- line past end of file at that commit\n")?;
            continue;
        }
        for (n, line) in (first..).zip(&lines[first - 1..last.max(first - 1)]) {
            w!(stdout, "  {n:>5}  {line}\n")?;
        }
    }
    if !any {
        w!(stdout, "no history for '{selector}'\n")?;
    }
    Ok(())
}

fn ingest(a: &mut Args<'_>, path: &str, stdout: Out<'_>) -> Result<(), Error> {
    let name = a
        .opt("--policy")?
        .unwrap_or_else(|| "tx-latest".to_string());
    let Some(policy) = Policy::parse(&name) else {
        return Err(a.fail(
            2,
            "--policy must be one of tx-latest, confidence, valid-latest",
        ));
    };
    let valid = a.opt("--valid")?.map(|v| a.time(&v)).transpose()?;
    let tx = a.opt("--tx")?.map(|v| a.time(&v)).transpose()?;
    let commit = a.opt("--commit")?;
    let before = a.rest.len();
    a.rest.retain(|x| x != "--partial");
    let full = a.rest.len() == before;
    let [graph_path] = a.positional()?;
    if !Path::new(&graph_path).is_file() {
        return Err(a.fail(1, &format!("not found: {graph_path}")));
    }
    let _lock = lock(path, a.stderr)?;
    let graph = read_graph(&graph_path)?;
    let tx = tx.unwrap_or_else(now);
    let at = dir(&graph_path);
    let valid = valid
        .or_else(|| head_time(&at))
        .unwrap_or_else(|| tx.clone());
    let commit = commit.or_else(|| head_sha(&at));
    let run = Ingest {
        valid: &valid,
        tx: &tx,
        commit: commit.as_deref(),
        policy,
        full,
    };
    let r = fold(path, &graph, &run)?;
    let short: String = commit.as_deref().unwrap_or("-").chars().take(12).collect();
    w!(
        stdout,
        "ingested {graph_path} with policy={name} (valid_time={valid}, commit={short}):\n  +{} new, {} reappeared, {} revised, {} corrected, {} kept, {} tombstoned, {} unchanged ({} moved line)\n",
        r.added,
        r.reappeared,
        r.revised,
        r.superseded,
        r.kept,
        r.tombstoned,
        r.unchanged,
        r.relocated
    )
}
