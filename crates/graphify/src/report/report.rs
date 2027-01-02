//! Port of `report.go`: renders GRAPH_REPORT.md.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;
use std::path::Path;
use std::thread::{self, Scope, ScopedJoinHandle};

use crate::STACK_BYTES;
use crate::analyze::{
    bridge_scores, god_nodes, import_cycles, is_real_node, isolated_nodes, method_ids,
    questions_from, surprising,
};
use crate::cluster::{label_communities_by_hub, scores};
use crate::detect::go_lossy;
use crate::export::md;
use crate::model::{Confidence, Edge, Graph, Text};
use crate::security::sanitize_label;
use gostd::json::Value;

/// Go `minCommunitySize` (report.go:17).
const MIN_COMMUNITY_SIZE: usize = 3;

/// Upstream `detect.py` `CORPUS_WARN_THRESHOLD`, `CORPUS_UPPER_THRESHOLD`, `FILE_COUNT_UPPER`.
const CORPUS_WARN_WORDS: usize = 50_000;
const CORPUS_UPPER_WORDS: usize = 500_000;
const FILE_COUNT_UPPER: usize = 500;

/// What the walk and the word count found, for `## Corpus Check`.
#[derive(Debug, Default)]
pub struct Corpus {
    pub files: usize,
    pub words: usize,
    /// Files no extractor handles, by lowercased extension (`(none)` without one).
    pub unclassified: BTreeMap<String, i64>,
    /// Set when those files are a large share of the files seen.
    pub unclassified_warning: Option<String>,
    /// Printed in place of the counts when no file was walked.
    pub warning: Option<&'static str>,
}

/// Go `Generate` (report.go:20): builds the GRAPH_REPORT.md body. A commit is shortened to 8
/// bytes; `""` omits the freshness section. The analyses only read the graph, so the slow ones
/// run side by side, as Go's goroutines.
pub fn generate(
    g: &Graph,
    c: &BTreeMap<i64, Vec<Text>>,
    root: &str,
    built_at_commit: &str,
    corpus: &Corpus,
) -> String {
    generate_excluding(g, c, root, built_at_commit, corpus, 0)
}

/// [`generate`] with the god nodes above the degree percentile `exclude_hubs` left out (0 keeps
/// all).
pub fn generate_excluding(
    g: &Graph,
    c: &BTreeMap<i64, Vec<Text>>,
    root: &str,
    built_at_commit: &str,
    corpus: &Corpus,
    exclude_hubs: i64,
) -> String {
    let (scores, gods, surprises, labels, names, isolated, cycles, between) = thread::scope(|s| {
        let scores = spawn(s, || scores(g, c));
        let gods = spawn(s, || god_nodes(g, 10, exclude_hubs));
        let surprises = spawn(s, || surprising(g, c, 5));
        // Real labels per community, read three times below.
        let labels = spawn(s, || {
            let methods = method_ids(g);
            c.iter()
                .map(|(cid, nodes)| (*cid, real_labels(g, nodes, &methods)))
                .collect::<BTreeMap<i64, Vec<String>>>()
        });
        let names = spawn(s, || label_communities_by_hub(g, c));
        let isolated = spawn(s, || isolated_nodes(g));
        let cycles = spawn(s, || import_cycles(g, 5, 20));
        let between = bridge_scores(g, c);
        (
            joined(scores),
            joined(gods),
            joined(surprises),
            joined(labels),
            joined(names),
            joined(isolated),
            joined(cycles),
            between,
        )
    });
    let thin = labels
        .values()
        .filter(|l| l.len() < MIN_COMMUNITY_SIZE)
        .count();
    let confidence = confidence_breakdown(g);
    let ambiguous: Vec<&Edge> = g
        .edges()
        .iter()
        .filter(|e| e.confidence == Confidence::AMBIGUOUS)
        .collect();

    let mut b = String::new();

    writeln!(b, "# Graph Report - {}", root_label(root)).unwrap();
    writeln!(b).unwrap();
    corpus_check(&mut b, corpus);
    writeln!(b).unwrap();
    writeln!(b, "## Summary").unwrap();
    let shown = match thin {
        0 => String::new(),
        _ => format!(" ({} shown, {thin} thin omitted)", c.len() - thin),
    };
    writeln!(
        b,
        "- {} nodes · {} edges · {} communities{shown}",
        g.num_nodes(),
        g.num_edges(),
        c.len()
    )
    .unwrap();
    writeln!(b, "- {confidence}").unwrap();
    let parser_skips = g.over_budget - g.over_budget_dart - g.too_deep;
    if parser_skips > 0 {
        writeln!(
            b,
            "- {parser_skips} file(s) skipped: parser made no progress (GRAPHIFY_PARSE_BUDGET)"
        )
        .unwrap();
    }
    if g.too_deep > 0 {
        writeln!(b, "- {} file(s) skipped: nested too deep", g.too_deep).unwrap();
    }
    if g.over_budget_dart > 0 {
        writeln!(
            b,
            "- {} Dart file(s) skipped: unclosed brackets past the Dart extractor's fixed limit",
            g.over_budget_dart
        )
        .unwrap();
    }
    if !built_at_commit.is_empty() {
        writeln!(b).unwrap();
        writeln!(b, "## Graph Freshness").unwrap();
        writeln!(b, "- Built from commit: `{}`", short(built_at_commit)).unwrap();
        writeln!(
            b,
            "- Run `git rev-parse HEAD` and compare to check if the graph is stale."
        )
        .unwrap();
        writeln!(b, "- Run `graphify build .` after code changes to rebuild.").unwrap();
    }

    // #353: every community with a node the listing would show, thin ones included.
    if labels.values().any(|l| !l.is_empty()) {
        writeln!(b).unwrap();
        writeln!(b, "## Community Hubs (Navigation)").unwrap();
        for (cid, real) in &labels {
            if !real.is_empty() {
                writeln!(b, "- {}", names[cid]).unwrap();
            }
        }
    }

    writeln!(b).unwrap();
    writeln!(b, "## God Nodes (most connected - your core abstractions)").unwrap();
    if gods.is_empty() {
        writeln!(b, "- None detected.").unwrap();
    }
    for (i, n) in gods.iter().enumerate() {
        writeln!(b, "{}. `{}` - {} edges", i + 1, n.label, n.degree).unwrap();
    }

    writeln!(b).unwrap();
    writeln!(
        b,
        "## Surprising Connections (you probably didn't know these)"
    )
    .unwrap();
    if surprises.is_empty() {
        writeln!(b, "- None detected.").unwrap();
    }
    for s in &surprises {
        let mut note = String::new();
        if !s.note.is_empty() {
            note = format!("  _{}_", s.note);
        }
        writeln!(
            b,
            "- `{}` --{}--> `{}`  [{}]",
            s.source, s.relation, s.target, s.confidence
        )
        .unwrap();
        writeln!(b, "  {} → {}{}", s.source_files[0], s.source_files[1], note).unwrap();
    }

    writeln!(b).unwrap();
    writeln!(b, "## Import Cycles").unwrap();
    if cycles.is_empty() {
        writeln!(b, "- None detected.").unwrap();
    }
    for cy in &cycles {
        let mut path = cy.files.clone();
        path.push(cy.files[0].clone());
        writeln!(
            b,
            "- {}-file cycle: `{}`",
            cy.files.len(),
            path.join(" -> ")
        )
        .unwrap();
    }

    hyperedges(&mut b, g);

    writeln!(b).unwrap();
    writeln!(b, "## Communities ({} total, {thin} thin omitted)", c.len()).unwrap();
    for cid in sorted_keys(c) {
        let mut display: &[String] = &labels[&cid];
        if display.len() < MIN_COMMUNITY_SIZE {
            continue;
        }
        let (mut suffix, total) = (String::new(), display.len());
        if display.len() > 8 {
            suffix = format!(" (+{} more)", display.len() - 8);
            display = &display[..8];
        }
        writeln!(b).unwrap();
        writeln!(b, "### Community {cid} - \"{}\"", names[&cid]).unwrap();
        writeln!(
            b,
            "Cohesion: {:.2}",
            scores.get(&cid).copied().unwrap_or(0.0)
        )
        .unwrap();
        writeln!(b, "Nodes ({}): {}{}", total, display.join(", "), suffix).unwrap();
    }

    if !ambiguous.is_empty() {
        writeln!(b).unwrap();
        writeln!(b, "## Ambiguous Edges - Review These").unwrap();
        for e in &ambiguous {
            writeln!(
                b,
                "- `{}` --{}--> `{}`  [AMBIGUOUS]",
                node_label(g, &e.source),
                e.relation,
                node_label(g, &e.target)
            )
            .unwrap();
            writeln!(b, "  {} · relation: {}", e.source_file, e.relation).unwrap();
        }
    }

    let amb_pct = percent(ambiguous.len(), g.num_edges());
    if isolated.len() + thin > 0 || amb_pct > 20 {
        writeln!(b).unwrap();
        writeln!(b, "## Knowledge Gaps").unwrap();
        if !isolated.is_empty() {
            let mut labels: Vec<String> = isolated
                .iter()
                .map(|id| format!("`{}`", node_label(g, id)))
                .collect();
            let mut suffix = String::new();
            if labels.len() > 5 {
                suffix = format!(" (+{} more)", labels.len() - 5);
                labels.truncate(5);
            }
            writeln!(
                b,
                "- **{} isolated node(s):** {}{}",
                isolated.len(),
                labels.join(", "),
                suffix
            )
            .unwrap();
            writeln!(
                b,
                "  These have <=1 connection - possible missing edges or undocumented components."
            )
            .unwrap();
        }
        if thin > 0 {
            writeln!(
                b,
                "- **{thin} thin communities (<{MIN_COMMUNITY_SIZE} nodes) omitted from report** - run `graphify query` to explore isolated nodes."
            )
            .unwrap();
        }
        if amb_pct > 20 {
            writeln!(
                b,
                "- **High ambiguity: {amb_pct}% of edges are AMBIGUOUS.** Review the Ambiguous Edges section above."
            )
            .unwrap();
        }
    }

    let questions = questions_from(g, c, &names, 7, &isolated, &scores, between);
    writeln!(b).unwrap();
    writeln!(b, "## Suggested Questions").unwrap();
    if let [q] = &questions[..]
        && q.kind == "no_signal"
    {
        writeln!(b, "_{}_", q.why).unwrap();
        return b;
    }
    writeln!(
        b,
        "_Questions this graph is uniquely positioned to answer:_"
    )
    .unwrap();
    writeln!(b).unwrap();
    let (low, high): (Vec<_>, Vec<_>) = questions.iter().partition(|q| q.kind == "ambiguous_edge");
    for q in high {
        writeln!(b, "- **{}**\n  _{}_", q.question, q.why).unwrap();
    }
    if !low.is_empty() {
        writeln!(b).unwrap();
        writeln!(b, "### Low-confidence Hints").unwrap();
        writeln!(
            b,
            "_AMBIGUOUS edges — the extractor was unsure. Verify before acting on these._"
        )
        .unwrap();
        writeln!(b).unwrap();
        for q in low {
            writeln!(b, "- **{}**\n  _{}_", q.question, q.why).unwrap();
        }
    }
    b
}

/// Starts one analysis of the report on a thread of `s`.
fn spawn<'s, T: Send + 's>(
    s: &'s Scope<'s, '_>,
    f: impl FnOnce() -> T + Send + 's,
) -> ScopedJoinHandle<'s, T> {
    thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn_scoped(s, f)
        .expect("spawn a report thread")
}

fn joined<T>(h: ScopedJoinHandle<'_, T>) -> T {
    h.join().unwrap_or_else(|e| std::panic::resume_unwind(e))
}

/// Upstream `report.py`'s `## Corpus Check`, with the size warning of `detect.py`.
fn corpus_check(b: &mut String, c: &Corpus) {
    let (files, words) = (c.files, commas(c.words));
    writeln!(b, "## Corpus Check").unwrap();
    if let Some(warning) = c.warning {
        writeln!(b, "- {warning}").unwrap();
        return;
    }
    if c.words < CORPUS_WARN_WORDS {
        writeln!(
            b,
            "- Corpus is ~{words} words - fits in a single context window. You may not need a graph."
        )
        .unwrap();
        return;
    }
    if c.words >= CORPUS_UPPER_WORDS || files >= FILE_COUNT_UPPER {
        writeln!(
            b,
            "- Large corpus: {files} files · ~{words} words. Semantic extraction will be expensive (many Claude tokens). Consider running on a subfolder."
        )
        .unwrap();
        return;
    }
    writeln!(b, "- {files} files · ~{words} words").unwrap();
    writeln!(
        b,
        "- Verdict: corpus is large enough that graph structure adds value."
    )
    .unwrap();
    let unclassified: i64 = c.unclassified.values().sum();
    if unclassified > 0 {
        let mut top: Vec<(&String, &i64)> = c.unclassified.iter().collect();
        top.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        let top: Vec<String> = top
            .iter()
            .take(3)
            // A file name reaches agents here: no newline or escape from it.
            .map(|(ext, n)| format!("{} {n}", sanitize_label(ext)))
            .collect();
        writeln!(
            b,
            "- Unclassified: {unclassified} file(s) not represented in the graph (top: {})",
            top.join(", ")
        )
        .unwrap();
    }
    if let Some(w) = &c.unclassified_warning {
        writeln!(b, "- WARNING: {w}").unwrap();
    }
}

/// [`md`], plus emphasis and the two link forms GFM makes of bare text. A `_` between two
/// letters or digits is no emphasis, so node ids stay as they are.
fn inline(s: &str) -> String {
    let chars: Vec<char> = md(s).chars().collect();
    let word = |i: Option<usize>| {
        i.and_then(|i| chars.get(i))
            .is_some_and(|c| c.is_ascii_alphanumeric())
    };
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if matches!(c, '*' | '~') || c == '_' && !(word(i.checked_sub(1)) && word(Some(i + 1))) {
            out.push('\\');
        }
        out.push(c);
    }
    out.replace("://", "\\://").replace("www.", "www\\.")
}

/// Upstream `report.py`'s `## Hyperedges`; no section without one. Label, ids and confidence
/// are model text, so none of them can start a line or Markdown markup (D-466).
fn hyperedges(b: &mut String, g: &Graph) {
    if g.hyperedges.is_empty() {
        return;
    }
    let text = |v: Option<&Value>| match v {
        Some(Value::String(s)) => inline(&sanitize_label(s)),
        _ => String::new(),
    };
    writeln!(b).unwrap();
    writeln!(b, "## Hyperedges (group relationships)").unwrap();
    for h in &g.hyperedges {
        let Value::Object(h) = h else { continue };
        let members = match h.get("nodes") {
            Some(Value::Array(a)) => a.iter().map(|v| text(Some(v))).collect(),
            _ => Vec::new(),
        };
        let mut label = text(h.get("label"));
        if label.is_empty() {
            label = text(h.get("id"));
        }
        let mut conf = text(h.get("confidence"));
        if conf.is_empty() {
            conf = "INFERRED".to_string();
        }
        if let Some(Value::Number(score)) = h.get("confidence_score") {
            write!(conf, " {score:.2}").unwrap();
        }
        writeln!(b, "- **{label}** — {} [{conf}]", members.join(", ")).unwrap();
    }
}

/// Python `f"{n:,}"`.
fn commas(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

/// `g.Nodes[id].Label`; Go would panic on a missing node (nil `*Node`), as `unwrap` does.
fn node_label<'a>(g: &'a Graph, id: &str) -> &'a str {
    &g.node(id).unwrap().label
}

/// Python `round(n / total * 100)`.
fn percent(n: usize, total: usize) -> u64 {
    (n as f64 / total.max(1) as f64 * 100.0).round_ties_even() as u64
}

/// Go `confidenceBreakdown` (report.go:187), rounded and with upstream's INFERRED count and
/// average confidence.
fn confidence_breakdown(g: &Graph) -> String {
    let mut counts: BTreeMap<Confidence, usize> = BTreeMap::new();
    let mut sum = 0.0;
    for e in g.edges() {
        *counts.entry(e.confidence).or_insert(0) += 1;
        if e.confidence == Confidence::INFERRED {
            // 0 is "no score" in the model.
            let s = e.confidence_score;
            sum += if s != 0.0 && s.is_finite() { s } else { 0.5 };
        }
    }
    let count = |k: Confidence| counts.get(&k).copied().unwrap_or(0);
    let pct = |k: Confidence| percent(count(k), g.num_edges());
    let mut out = format!(
        "Extraction: {}% EXTRACTED · {}% INFERRED · {}% AMBIGUOUS",
        pct(Confidence::EXTRACTED),
        pct(Confidence::INFERRED),
        pct(Confidence::AMBIGUOUS)
    );
    let inferred = count(Confidence::INFERRED);
    if inferred > 0 {
        // Python `round(x, 2)`, printed as Python prints a float.
        let avg = format!("{:.2}", sum / inferred as f64);
        let avg: f64 = avg.parse().unwrap_or(0.5);
        write!(
            out,
            " · INFERRED: {inferred} edges (avg confidence: {avg:?})"
        )
        .unwrap();
    }
    out
}

/// The labels of the nodes a community listing shows.
fn real_labels(g: &Graph, nodes: &[Text], methods: &HashSet<&str>) -> Vec<String> {
    nodes
        .iter()
        .filter(|id| is_real_node(g, id, methods))
        .map(|id| g.node(id).unwrap().label.to_string())
        .collect()
}

/// Upstream `_portable_root_label` (#2628): the basename of `root`, so the report does not hold
/// a host path. Only ``, `.` and `..` are looked up on disk.
fn root_label(root: &str) -> String {
    let raw = root.replace('\\', "/");
    let name = |p: &Path| Some(p.file_name()?.to_string_lossy().into_owned());
    name(Path::new(&raw))
        .or_else(|| {
            let dir = if raw.is_empty() { "." } else { &raw };
            name(&Path::new(dir).canonicalize().ok()?)
        })
        .unwrap_or_else(|| root.to_string())
}

/// Go `sortedKeys` (report.go:216). The map is already ordered by key.
fn sorted_keys(m: &BTreeMap<i64, Vec<Text>>) -> Vec<i64> {
    m.keys().copied().collect()
}

/// Go `short` (report.go:232): the first 8 bytes; Go can cut inside a rune, which prints as
/// U+FFFD (plan R3).
fn short(s: &str) -> String {
    if s.len() > 8 {
        go_lossy(&s.as_bytes()[..8])
    } else {
        s.to_string()
    }
}
