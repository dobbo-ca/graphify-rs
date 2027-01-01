//! Port of upstream `reflect.py` (#356): aggregates the outcomes of the `save-result` docs under
//! `memory/` into LESSONS.md and the `.graphify_learning.json` overlay beside graph.json, which
//! `explain`, `ask` and GRAPH_REPORT.md read. Topics come from graph.json's `community_name`
//! (D-245).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use gostd::json::{Value, marshal_indent, unmarshal};
use gostd::strings::trim_space;

use crate::cache::hash_bytes;
use crate::cli::save_result::MEMORY_DIR_PATH;
use crate::fsutil::write_file_atomic;
use crate::query;
use crate::security::sanitize_label;

pub const SIDECAR: &str = ".graphify_learning.json";
const PROVENANCE_CAP: usize = 5;
const UNCATEGORIZED: &str = "Uncategorized";

/// The frontmatter of one memory doc.
#[derive(Default)]
struct Doc {
    date: String,
    question: String,
    outcome: String,
    correction: String,
    nodes: Vec<String>,
}

/// Reverses the double-quoted escaping of `save-result` (and of upstream's `_yaml_str`).
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let rest = it.as_str();
        let Some(n) = it.next() else {
            out.push(c);
            break;
        };
        let simple = match n {
            'n' => Some('\n'),
            'r' => Some('\r'),
            't' => Some('\t'),
            '0' => Some('\0'),
            '"' | '\\' => Some(n),
            'L' => Some('\u{2028}'),
            'P' => Some('\u{2029}'),
            _ => None,
        };
        if let Some(c) = simple {
            out.push(c);
            continue;
        }
        let len = match n {
            'x' => 2,
            'u' => 4,
            _ => 0,
        };
        let hex = rest.get(1..1 + len).filter(|h| !h.is_empty());
        match hex.and_then(|h| char::from_u32(u32::from_str_radix(h, 16).ok()?)) {
            Some(c) => {
                out.push(c);
                it = rest[1 + len..].chars();
            }
            None => {
                out.push('\\');
                out.push(n);
            }
        }
    }
    out
}

/// The `"..."` items of a flow list, unescaped.
fn quoted_items(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut start = None;
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        match start {
            None if c == '"' => start = Some(i + 1),
            None => {}
            Some(_) if escaped => escaped = false,
            Some(_) if c == '\\' => escaped = true,
            Some(b) if c == '"' => {
                out.push(unescape(&s[b..i]));
                start = None;
            }
            Some(_) => {}
        }
    }
    out
}

/// The recognised frontmatter of a memory doc, `None` when there is none.
fn parse_doc(text: &str) -> Option<Doc> {
    let mut lines = text.lines();
    if trim_space(lines.next()?) != "---" {
        return None;
    }
    let mut doc = Doc::default();
    for line in lines {
        if trim_space(line) == "---" {
            break;
        }
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let val = trim_space(val);
        if key == "source_nodes" {
            if let Some(list) = val.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
                doc.nodes = quoted_items(list);
            }
            continue;
        }
        let field = match key {
            "date" => &mut doc.date,
            "question" => &mut doc.question,
            "outcome" => &mut doc.outcome,
            "correction" => &mut doc.correction,
            _ => continue,
        };
        if let Some(v) = val.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
            *field = unescape(v);
        }
    }
    Some(doc)
}

/// Every `*.md` regular file of `dir`. A symlink can lead out of `dir`, so it is not read.
#[allow(clippy::disallowed_methods)] // any order: `load_docs` sorts, `fresh` takes the newest
fn memory_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(dir) = dir.canonicalize() else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| p.as_os_str().as_encoded_bytes().ends_with(b".md"))
        .collect()
}

/// The memory docs of `dir`, oldest first (date, then file name).
fn load_docs(dir: &Path) -> Vec<Doc> {
    let mut files = memory_files(dir);
    files.sort();
    let mut docs: Vec<Doc> = files
        .iter()
        .filter_map(|p| parse_doc(&fs::read_to_string(p).ok()?))
        .collect();
    docs.sort_by(|a, b| a.date.cmp(&b.date));
    docs
}

/// Seconds since 1970 of an ISO date or datetime (no zone means UTC).
pub(crate) fn parse_date(s: &str) -> Option<f64> {
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let t = s.get(r)?;
        t.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| t.parse().ok())?
    };
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    // Howard Hinnant's `days_from_civil`.
    let y = if m <= 2 { y - 1 } else { y };
    let yoe = y.rem_euclid(400);
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let days = y.div_euclid(400) * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let mut secs = (days * 86_400) as f64;
    if s.len() > 10 {
        secs += (num(11..13)? * 3600 + num(14..16)? * 60) as f64;
        let mut rest = &s[16..];
        if let Some(r) = rest.strip_prefix(':') {
            let end = r.find(['Z', '+', '-']).unwrap_or(r.len());
            secs += r[..end].parse::<f64>().ok()?;
            rest = &r[end..];
        }
        if let Some((sign, zone)) = rest.split_at_checked(1)
            && sign != "Z"
        {
            let (h, m) = zone.split_once(':')?;
            let off = (h.parse::<i64>().ok()? * 3600 + m.parse::<i64>().ok()? * 60) as f64;
            secs += if sign == "-" { off } else { -off };
        }
    }
    Some(secs)
}

/// A signal's weight: it halves every `half_life` days; an undated one keeps 1.
fn decay(date: &str, now: f64, half_life: f64) -> f64 {
    match parse_date(date) {
        Some(t) if half_life > 0.0 => 0.5f64.powf((now - t).max(0.0) / 86_400.0 / half_life),
        _ => 1.0,
    }
}

/// What the docs said about one cited node.
#[derive(Default)]
struct Score {
    score: f64,
    pos: usize,
    neg: usize,
    last: String,
    /// (date, question, outcome) of the useful and corrected citations.
    provenance: Vec<(String, String, String)>,
}

impl Score {
    /// The score to 9 places, so the order and the verdict do not turn on the last bit.
    fn rounded(&self) -> f64 {
        format!("{:.9}", self.score).parse().unwrap_or(self.score)
    }

    fn verdict(&self) -> &'static str {
        let s = self.rounded();
        if s > 0.0 {
            "useful"
        } else if s < 0.0 {
            "dead end"
        } else {
            "even"
        }
    }
}

/// The aggregate of all docs, or of one topic's.
#[derive(Default)]
struct Bucket {
    /// useful, dead_end, corrected, unmarked
    counts: [usize; 4],
    nodes: BTreeMap<String, Score>,
    /// question to (date, nodes); the latest doc of a question wins
    dead_ends: BTreeMap<String, (String, Vec<String>)>,
    /// question to (date, correction)
    corrections: BTreeMap<String, (String, String)>,
}

impl Bucket {
    fn add(&mut self, doc: &Doc, nodes: &[String], weight: f64) {
        let (slot, sign) = match doc.outcome.as_str() {
            "useful" => (0, 1.0),
            "dead_end" => (1, -1.0),
            "corrected" => (2, -1.0),
            _ => (3, 0.0),
        };
        self.counts[slot] += 1;
        for n in nodes.iter().filter(|_| sign != 0.0) {
            let s = self.nodes.entry(n.clone()).or_default();
            s.score += sign * weight;
            if sign > 0.0 {
                s.pos += 1;
            } else {
                s.neg += 1;
            }
            if doc.date > s.last {
                s.last.clone_from(&doc.date);
            }
            if doc.outcome != "dead_end" {
                s.provenance
                    .push((doc.date.clone(), doc.question.clone(), doc.outcome.clone()));
            }
        }
        let (q, date) = (doc.question.clone(), doc.date.clone());
        if doc.outcome == "dead_end" {
            self.dead_ends.insert(q, (date, nodes.to_vec()));
        } else if doc.outcome == "corrected" {
            self.corrections.insert(q, (date, doc.correction.clone()));
        }
    }

    /// The preferred, tentative and contested nodes, each highest score first. A node with only
    /// negative signals is in none.
    fn split(&self, min: usize) -> [Vec<(&String, &Score)>; 3] {
        let mut out: [Vec<(&String, &Score)>; 3] = Default::default();
        for (n, s) in &self.nodes {
            if s.pos == 0 {
                continue;
            }
            let i = if s.neg > 0 {
                2
            } else {
                usize::from(s.pos < min)
            };
            out[i].push((n, s));
        }
        for list in &mut out {
            list.sort_by(|a, b| b.1.rounded().total_cmp(&a.1.rounded()));
        }
        out
    }

    fn render(&self, out: &mut String, min: usize) {
        let [preferred, tentative, contested] = self.split(min);
        let empty = preferred.is_empty()
            && tentative.is_empty()
            && contested.is_empty()
            && self.dead_ends.is_empty()
            && self.corrections.is_empty();
        let mut list = |title: String, lines: Vec<String>| {
            if !lines.is_empty() {
                let _ = writeln!(out, "{title}\n\n{}\n", lines.join("\n"));
            }
        };
        let used = |l: &[(&String, &Score)]| {
            l.iter()
                .map(|(n, s)| format!("- `{}` ({}× useful)", one_line(n), s.pos))
                .collect()
        };
        list(
            format!("**Preferred sources** — corroborated by ≥{min} useful results; start here."),
            used(&preferred),
        );
        list(
            format!("**Tentative** — useful in fewer than {min} results; verify before relying."),
            used(&tentative),
        );
        list(
            "**Contested** — mixed signals; recency decides.".to_string(),
            contested
                .iter()
                .map(|(n, s)| {
                    let verdict = match s.verdict() {
                        "even" => "evenly split".to_string(),
                        v => format!("recency leans **{v}**"),
                    };
                    let day: String = s.last.chars().take(10).collect();
                    let latest = if day.is_empty() {
                        day
                    } else {
                        format!(" (latest {day})")
                    };
                    format!(
                        "- `{}` — {}× useful, {}× dead end/corrected → {verdict}{latest}",
                        one_line(n),
                        s.pos,
                        s.neg
                    )
                })
                .collect(),
        );
        list(
            "**Known dead ends** — led nowhere; don't re-derive.".to_string(),
            by_date(&self.dead_ends)
                .iter()
                .map(|(q, nodes)| format!("- \"{}\"{}", one_line(q), cited(" — ", nodes)))
                .collect(),
        );
        list(
            "**Corrections** — do these differently.".to_string(),
            by_date(&self.corrections)
                .iter()
                .map(|(q, c)| format!("- \"{}\" → {}", one_line(q), one_line(c)))
                .collect(),
        );
        if empty {
            out.push_str("_No marked outcomes yet._\n\n");
        }
    }
}

/// D-660: a saved value as one Markdown line, so a newline in it cannot end the list item or
/// start a heading.
fn one_line(s: &str) -> Cow<'_, str> {
    let breaks = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    if !s.contains(breaks) {
        return Cow::Borrowed(s);
    }
    let words = s.split(|c: char| gostd::unicode::is_space(c) || breaks(c));
    words
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .into()
}

/// The entries of a question map, by (date, question).
fn by_date<T>(m: &BTreeMap<String, (String, T)>) -> Vec<(&String, &T)> {
    let mut v: Vec<_> = m.iter().collect();
    v.sort_by(|a, b| a.1.0.cmp(&b.1.0));
    v.into_iter().map(|(q, (_, x))| (q, x)).collect()
}

/// `` <sep>`a`, `b` ``, or nothing without nodes.
fn cited(sep: &str, nodes: &[String]) -> String {
    if nodes.is_empty() {
        return String::new();
    }
    let quoted: Vec<String> = nodes.iter().map(|n| format!("`{}`", one_line(n))).collect();
    format!("{sep}{}", quoted.join(", "))
}

/// The inputs of one `reflect` run.
pub struct Options {
    pub memory_dir: PathBuf,
    pub out: PathBuf,
    pub graph: Option<PathBuf>,
    pub half_life_days: f64,
    pub min_corroboration: usize,
}

/// True when LESSONS.md is at least as new as every memory doc and the graph (`--if-stale`).
pub fn fresh(o: &Options) -> bool {
    let mtime = |p: &Path| fs::metadata(p).and_then(|m| m.modified()).ok();
    let Some(out) = mtime(&o.out) else {
        return false;
    };
    memory_files(&o.memory_dir)
        .iter()
        .chain(o.graph.iter())
        .filter_map(|p| mtime(p))
        .all(|t| t <= out)
}

/// Writes LESSONS.md, and the overlay when there is a graph. Returns the number of docs and the
/// useful, dead_end, corrected and unmarked counts.
pub fn reflect(o: &Options) -> std::io::Result<(usize, [usize; 4])> {
    let docs = load_docs(&o.memory_dir);
    let graph = o.graph.as_deref().and_then(|p| query::load(p).ok());
    let nodes = graph.as_ref().map_or(&[][..], |g| &g.nodes);

    // Cited by id or by label. Topics: smallest community id first, so a shared label keeps it.
    let known: BTreeSet<&str> = nodes
        .iter()
        .flat_map(|n| [n.id.as_str(), n.label.as_str()])
        .collect();
    let mut named: Vec<&query::Node> = nodes
        .iter()
        .filter(|n| !n.community_name.is_empty())
        .collect();
    // A label a Python value shares keeps the topic of the other node (D-265).
    named.sort_by_cached_key(|n| {
        let community = n.community.map(|c| c.to_string());
        (n.is_value(), community, n.id.clone())
    });
    let mut topic_of: BTreeMap<&str, &str> = BTreeMap::new();
    for n in &named {
        for key in [&n.id, &n.label] {
            topic_of.entry(key).or_insert(&n.community_name);
        }
    }

    let now = now_secs() as f64;
    let mut all = Bucket::default();
    let mut topics: BTreeMap<&str, Bucket> = BTreeMap::new();
    for doc in &docs {
        let mut seen = BTreeSet::new();
        let cited: Vec<String> = doc
            .nodes
            .iter()
            .filter(|n| known.is_empty() || known.contains(n.as_str()))
            .filter(|n| seen.insert(n.as_str()))
            .cloned()
            .collect();
        // The plurality topic of the cited nodes; a tie goes to the smaller name.
        let mut votes: BTreeMap<&str, usize> = BTreeMap::new();
        for t in cited.iter().filter_map(|n| topic_of.get(n.as_str())) {
            *votes.entry(t).or_default() += 1;
        }
        let topic = votes
            .iter()
            .rev()
            .max_by_key(|v| v.1)
            .map_or(UNCATEGORIZED, |v| v.0);
        let weight = decay(&doc.date, now, o.half_life_days);
        all.add(doc, &cited, weight);
        topics.entry(topic).or_default().add(doc, &cited, weight);
    }

    let [useful, dead, corrected, unmarked] = all.counts;
    let mut md = format!(
        "# Lessons\n\n_Auto-generated by `graphify reflect` from {} session {} in graphify-out/memory/. Deterministic; no LLM. Use for orientation — verify before relying, and revisit dead ends if the code has changed since._\n\n## Summary\n\n- {useful} useful · {dead} dead ends · {corrected} corrected · {unmarked} unmarked\n\n## Lessons\n\n",
        docs.len(),
        if docs.len() == 1 {
            "memory"
        } else {
            "memories"
        }
    );
    all.render(&mut md, o.min_corroboration);
    if !topic_of.is_empty() && !topics.is_empty() {
        md.push_str("## By topic\n\n");
        let mut order: Vec<(&&str, &Bucket)> = topics.iter().collect();
        order.sort_by_key(|t| *t.0 == UNCATEGORIZED);
        for (name, bucket) in order {
            let _ = write!(md, "### {name}\n\n");
            bucket.render(&mut md, o.min_corroboration);
        }
    }
    let md = format!("{}\n", md.trim_end_matches('\n'));
    if let Some(dir) = o.out.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }
    // Through a rename: a write that stops partway must not leave a file `fresh` takes as current.
    write_file_atomic(&o.out, md.as_bytes(), 0o644)?;

    if let Some(path) = &o.graph {
        // Best-effort: the overlay must never break LESSONS.md.
        let overlay = overlay(&all, o.min_corroboration, nodes, path);
        if let Ok(mut data) = marshal_indent(&overlay, "", "  ") {
            data.push(b'\n');
            let _ = write_file_atomic(&path.with_file_name(SIDECAR), &data, 0o644);
        }
    }
    Ok((docs.len(), all.counts))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn text(s: &str) -> Value {
    Value::String(s.to_string())
}

fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Object(fields.map(|(k, v)| (k.to_string(), v)).into())
}

/// The overlay, keyed by node id. A citation that is no id and not exactly one node's label is
/// skipped.
fn overlay(all: &Bucket, min: usize, nodes: &[query::Node], graph: &Path) -> Value {
    let by_id: BTreeMap<&str, &query::Node> = nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut by_label: BTreeMap<&str, Vec<&query::Node>> = BTreeMap::new();
    for n in nodes {
        by_label.entry(&n.label).or_default().push(n);
    }
    for l in by_label.values_mut() {
        *l = query::prefer_named(std::mem::take(l));
    }
    let mut out: BTreeMap<String, Value> = BTreeMap::new();
    for (status, list) in ["preferred", "tentative", "contested"]
        .into_iter()
        .zip(all.split(min))
    {
        for (cited, s) in list {
            let node = by_id.get(cited.as_str()).or_else(|| {
                by_label
                    .get(cited.as_str())
                    .filter(|l| l.len() == 1)
                    .map(|l| &l[0])
            });
            let Some(node) = node else { continue };
            if out.contains_key(&node.id) {
                continue;
            }
            let mut events = s.provenance.clone();
            events.sort_by(|a, b| b.cmp(a));
            let provenance = events
                .iter()
                .take(PROVENANCE_CAP)
                .map(|(date, q, outcome)| {
                    object([
                        ("q", text(q)),
                        ("date", text(date)),
                        ("outcome", text(outcome)),
                    ])
                })
                .collect();
            let fingerprint = source_path(&node.source_file, graph, None)
                .and_then(|p| fs::read(p).ok())
                .map_or_else(String::new, |b| hash_bytes(&b));
            let mut entry = object([
                ("status", text(status)),
                ("score", Value::Number(s.rounded())),
                ("uses", Value::Number(s.pos as f64)),
                ("last", text(&s.last)),
                ("label", text(&node.label)),
                ("source_file", text(&node.source_file)),
                ("code_fingerprint", text(&fingerprint)),
                ("provenance", Value::Array(provenance)),
            ]);
            if let ("contested", Value::Object(m)) = (status, &mut entry) {
                m.insert("verdict".to_string(), text(s.verdict()));
                m.insert("neg".to_string(), Value::Number(s.neg as f64));
            }
            out.insert(node.id.clone(), entry);
        }
    }
    let now = now_secs();
    let (y, mo, d) = crate::cli::save_result::civil_from_days((now / 86_400) as i64);
    let (h, mi, s) = (now % 86_400 / 3600, now % 3600 / 60, now % 60);
    object([
        ("version", Value::Number(1.0)),
        (
            "generated_at",
            text(&format!(
                "{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}+00:00"
            )),
        ),
        ("nodes", Value::Object(out)),
    ])
}

/// The file a node's `source_file` names: under `root`, else the one `.graphify_root` records,
/// beside or above the out directory, or under the working directory.
fn source_path(src: &str, graph: &Path, root: Option<&Path>) -> Option<PathBuf> {
    if src.is_empty() {
        return None;
    }
    let out = graph.parent()?;
    let parent = out.parent().unwrap_or(out);
    let recorded = fs::read_to_string(out.join(".graphify_root")).unwrap_or_default();
    let recorded = trim_space(recorded.trim_start_matches('\u{feff}'));
    let mut roots = vec![out, parent];
    // graphify-out sits under the root; a flat layout has graph.json at the root.
    let out_name = crate::detect::graphify_out_env();
    let out_name = out_name
        .as_ref()
        .map_or(Path::new("graphify-out"), Path::new);
    if out.file_name() == out_name.file_name() {
        roots.reverse();
    }
    if let Some(root) = root {
        roots.insert(0, root);
    } else if !recorded.is_empty() {
        roots.insert(0, Path::new(recorded));
    }
    roots.push(Path::new(""));
    roots.iter().map(|r| r.join(src)).find(|p| p.is_file())
}

/// One overlay entry as the readers show it.
pub struct Lesson {
    pub status: String,
    pub uses: i64,
    pub neg: i64,
    pub score: f64,
    pub label: String,
    /// The source file changed or vanished since `reflect` fingerprinted it.
    pub stale: bool,
}

/// The overlay beside `graph`, by node id; empty when there is none or it is unreadable. `root`
/// is the scanned tree, when the caller knows it better than `.graphify_root` does.
pub fn load_overlay(graph: &Path, root: Option<&Path>) -> BTreeMap<String, Lesson> {
    let mut out = BTreeMap::new();
    let Ok(data) = fs::read(graph.with_file_name(SIDECAR)) else {
        return out;
    };
    let Ok(Value::Object(top)) = &unmarshal::<Value>(&data) else {
        return out;
    };
    let Some(Value::Object(nodes)) = top.get("nodes") else {
        return out;
    };
    for (id, entry) in nodes {
        let Value::Object(e) = entry else { continue };
        let string = |k: &str| match e.get(k) {
            Some(Value::String(s)) => s.as_str(),
            _ => "",
        };
        let number = |k: &str| match e.get(k) {
            Some(Value::Number(n)) => *n,
            _ => 0.0,
        };
        let src = string("source_file");
        let stale = !src.is_empty()
            && source_path(src, graph, root)
                .and_then(|p| fs::read(p).ok())
                .is_none_or(|b| hash_bytes(&b) != string("code_fingerprint"));
        out.insert(
            id.clone(),
            Lesson {
                status: sanitize_label(string("status")),
                uses: number("uses") as i64,
                neg: number("neg") as i64,
                score: number("score"),
                label: string("label").to_string(),
                stale,
            },
        );
    }
    out
}

/// A score as Python prints a float, as upstream's lines do.
pub(crate) fn py_float(f: f64) -> String {
    if f != 0.0 && !(1e-4..1e16).contains(&f.abs()) {
        let s = format!("{f:e}");
        let (m, e) = s.split_once('e').unwrap_or((&s, "0"));
        let e: i32 = e.parse().unwrap_or(0);
        return format!("{m}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs());
    }
    format!("{f:?}")
}

/// The `Lesson:` line `explain` prints under the node, without the newline.
pub fn explain_line(graph: &Path, id: &str) -> Option<String> {
    let e = load_overlay(graph, None).remove(id)?;
    let (uses, score) = (e.uses, py_float(e.score));
    let mut line = match e.status.as_str() {
        "contested" => format!("  Lesson: contested (useful {uses} / dead-end {})", e.neg),
        "preferred" => {
            format!("  Lesson: preferred source (start here) — {uses} useful, score={score}")
        }
        "" => format!("  Lesson: tentative — {uses} useful, score={score}"),
        s => format!("  Lesson: {s} — {uses} useful, score={score}"),
    };
    if e.stale {
        line.push_str(" [code changed since — re-verify]");
    }
    Some(line)
}

/// GRAPH_REPORT.md's `## Work-memory lessons`: the preferred sources of the overlay and the dead
/// ends of the memory docs under `root`, the scanned tree. Empty without either.
pub fn report_section(graph: &Path, root: &Path) -> String {
    let overlay = load_overlay(graph, Some(root));
    let mut preferred: Vec<(&String, &Lesson)> = overlay
        .iter()
        .filter(|(_, e)| e.status == "preferred")
        .collect();
    preferred
        .sort_by(|a, b| (b.1.uses.cmp(&a.1.uses)).then_with(|| b.1.score.total_cmp(&a.1.score)));
    let mut all = Bucket::default();
    for doc in load_docs(&root.join(MEMORY_DIR_PATH)) {
        let mut seen = BTreeSet::new();
        let nodes: Vec<String> = doc
            .nodes
            .iter()
            .filter(|n| seen.insert(n.as_str()))
            .cloned()
            .collect();
        all.add(&doc, &nodes, 1.0);
    }
    let mut out = String::new();
    if preferred.is_empty() && all.dead_ends.is_empty() {
        return out;
    }
    out.push_str("\n## Work-memory lessons\n");
    if !preferred.is_empty() {
        out.push_str("\n**Preferred sources** — corroborated by past sessions; start here.\n");
        for (id, e) in preferred.iter().take(10) {
            let label = if e.label.is_empty() { id } else { &e.label };
            let stale = if e.stale {
                " _(code changed — re-verify)_"
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "- `{label}` ({}× useful, score={}){stale}",
                e.uses,
                py_float(e.score)
            );
        }
    }
    if !all.dead_ends.is_empty() {
        out.push_str("\n**Known dead ends** — questions that led nowhere; don't re-derive.\n");
        for (q, nodes) in by_date(&all.dead_ends) {
            let _ = writeln!(out, "- \"{}\"{}", one_line(q), cited(" -> ", nodes));
        }
    }
    out
}
