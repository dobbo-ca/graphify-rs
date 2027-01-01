//! Port of `report_test.go` (6 tests), then the upstream cases of `test_report.py` that hold for
//! graphify-go v0.12.0.

use std::collections::BTreeMap;

use super::{edge, node, report_graph};
use crate::cluster::cluster;
use crate::model::{Confidence, Graph, Relation, Text, file_of, rel};
use crate::report::{Corpus, generate};

#[test]
fn test_generate_sections() {
    let g = report_graph();
    let communities = cluster(&g);
    let out = generate(
        &g,
        &communities,
        "testroot",
        "abcdef1234567",
        &Corpus::default(),
    );

    for want in [
        "# Graph Report - testroot",
        "## Summary",
        "## God Nodes",
        "## Surprising Connections",
        "## Import Cycles",
        "## Communities",
        "## Graph Freshness",
        "Built from commit: `abcdef12`", // commit truncated to 8 chars
    ] {
        assert!(out.contains(want), "report missing section/line {want:?}");
    }
}

/// #353: a community is named after its hub, in the hubs list (thin ones too, file-only ones
/// not) and in its heading.
#[test]
fn test_generate_community_hubs() {
    let g = report_graph();
    let ids = |v: &[&str]| v.iter().map(|s| (*s).into()).collect::<Vec<Text>>();
    let c = BTreeMap::from([
        (0, ids(&["a1", "a2", "a3"])),
        (1, ids(&["b1"])),
        (2, ids(&["fb"])),
    ]);
    let out = generate(&g, &c, "testroot", "", &Corpus::default());
    assert!(
        out.contains("## Community Hubs (Navigation)\n- a1\n- b1\n\n## God Nodes"),
        "{out}"
    );
    assert!(out.contains("### Community 0 - \"a1\"\n"), "{out}");
    assert!(
        !generate(&g, &BTreeMap::new(), "testroot", "", &Corpus::default())
            .contains("Community Hubs")
    );
}

#[test]
fn test_generate_omits_freshness_without_commit() {
    let g = report_graph();
    let communities = cluster(&g);
    let out = generate(&g, &communities, "testroot", "", &Corpus::default());
    assert!(
        !out.contains("## Graph Freshness"),
        "freshness section should be omitted when no commit is provided"
    );
    assert!(
        out.contains("nodes ·"),
        "summary line should always be present"
    );
}

#[test]
fn test_generate_omits_gap_sections_when_clean() {
    // A single fully-connected community of real nodes: no ambiguous edges, no
    // isolated nodes, no thin communities.
    let mut g = Graph::new();
    g.add_node(node("fc", "c.go", "pkg/c.go"));
    for id in ["c1", "c2", "c3"] {
        g.add_node(node(id, &format!("{id}()"), "pkg/c.go"));
        g.add_edge(edge("fc", id, Relation::CONTAINS, Confidence::EXTRACTED));
    }
    g.add_edge(edge("c1", "c2", Relation::CALLS, Confidence::EXTRACTED));
    g.add_edge(edge("c2", "c3", Relation::CALLS, Confidence::EXTRACTED));
    g.add_edge(edge("c3", "c1", Relation::CALLS, Confidence::EXTRACTED));

    let out = generate(&g, &cluster(&g), "testroot", "", &Corpus::default());
    for unwanted in ["## Ambiguous Edges", "## Knowledge Gaps"] {
        assert!(
            !out.contains(unwanted),
            "clean graph should omit {unwanted:?}"
        );
    }
}

#[test]
fn test_generate_ambiguous_and_gap_sections() {
    let mut g = report_graph();
    // An AMBIGUOUS edge between two real nodes.
    let mut uses = edge("a3", "b3", rel("uses"), Confidence::AMBIGUOUS);
    uses.source_file = file_of("pkg/a.go");
    g.add_edge(uses);
    // An isolated real node (degree 1, real source file) hanging off its file hub.
    // Not `lonely()`: D-469 leaves a `name()` stub out.
    g.add_node(node("lonely", "lonely", "pkg/a.go"));
    g.add_edge(edge(
        "fa",
        "lonely",
        Relation::CONTAINS,
        Confidence::EXTRACTED,
    ));

    let out = generate(&g, &cluster(&g), "testroot", "", &Corpus::default());

    for want in [
        "## Ambiguous Edges - Review These",
        "`a3()` --uses--> `b3()`  [AMBIGUOUS]",
        "pkg/a.go · relation: uses",
        "## Knowledge Gaps",
        "isolated node(s):",
        "`lonely`",
    ] {
        assert!(out.contains(want), "report missing {want:?}");
    }
}

#[test]
fn test_generate_high_ambiguity_warning() {
    let mut g = Graph::new();
    g.add_node(node("x", "x()", "pkg/a.go"));
    g.add_node(node("y", "y()", "pkg/a.go"));
    let mut calls = edge("x", "y", Relation::CALLS, Confidence::AMBIGUOUS);
    calls.source_file = file_of("pkg/a.go");
    g.add_edge(calls);

    let out = generate(&g, &cluster(&g), "testroot", "", &Corpus::default());
    assert!(
        out.contains("High ambiguity: 100% of edges are AMBIGUOUS."),
        "expected high-ambiguity warning, got:\n{out}"
    );
}

#[test]
fn test_generate_over_budget_line() {
    let mut g = report_graph();
    let communities = cluster(&g);
    let base = generate(&g, &communities, "testroot", "", &Corpus::default());
    const LINE: &str = "- 2 file(s) skipped: parser made no progress (GRAPHIFY_PARSE_BUDGET)\n";
    assert!(
        !base.contains("skipped"),
        "report without stopped files mentions skipped files"
    );
    g.over_budget = 2;
    let out = generate(&g, &communities, "testroot", "", &Corpus::default());
    assert!(
        out.replacen(LINE, "", 1) == base,
        "report with 2 stopped files is not the base plus one line:\n{out}"
    );
    assert!(
        out.contains(&format!("{LINE}\n## ")),
        "the line is not the last of the Summary block"
    );
    // D-482: a skipped Dart file does not name a variable that cannot lift its limit.
    g.over_budget_dart = 2;
    let out = generate(&g, &communities, "testroot", "", &Corpus::default());
    assert!(!out.contains("GRAPHIFY_PARSE_BUDGET"), "{out}");
    assert!(out.contains(
        "- 2 Dart file(s) skipped: unclosed brackets past the Dart extractor's fixed limit\n"
    ));
    // D-1362: nor does a file that is nested too deep.
    (g.over_budget_dart, g.too_deep) = (0, 2);
    let out = generate(&g, &communities, "testroot", "", &Corpus::default());
    assert!(!out.contains("GRAPHIFY_PARSE_BUDGET"), "{out}");
    assert!(
        out.contains("- 2 file(s) skipped: nested too deep\n"),
        "{out}"
    );
}

// Upstream `test_report.py`. Python builds its graph from `fixtures/extraction.json` and passes
// labels, scores and token counts; Go's `Generate` takes the graph and communities, so these use
// the Go `report_graph` (plus an AMBIGUOUS edge where the section needs one).

#[test]
fn test_report_contains_header() {
    let g = report_graph();
    let report = generate(&g, &cluster(&g), "./project", "", &Corpus::default());
    assert!(report.contains("# Graph Report"));
}

#[test]
fn test_report_contains_god_nodes() {
    let g = report_graph();
    let report = generate(&g, &cluster(&g), "./project", "", &Corpus::default());
    assert!(report.contains("## God Nodes"));
}

#[test]
fn test_report_contains_surprising_connections() {
    let g = report_graph();
    let report = generate(&g, &cluster(&g), "./project", "", &Corpus::default());
    assert!(report.contains("## Surprising Connections"));
}

#[test]
fn test_report_contains_communities() {
    let g = report_graph();
    let report = generate(&g, &cluster(&g), "./project", "", &Corpus::default());
    assert!(report.contains("## Communities"));
}

#[test]
fn test_report_contains_ambiguous_section() {
    let mut g = report_graph();
    g.add_edge(edge("a3", "b3", rel("uses"), Confidence::AMBIGUOUS));
    let report = generate(&g, &cluster(&g), "./project", "", &Corpus::default());
    assert!(report.contains("## Ambiguous Edges"));
}

#[test]
fn test_report_shows_raw_cohesion_scores() {
    // Python passes `min_community_size=1`; Go's minimum is 3, so each community here holds three
    // real nodes (the file hub is not one).
    let g = report_graph();
    let communities: BTreeMap<i64, Vec<Text>> = BTreeMap::from([
        (0, ["fa", "a1", "a2", "a3"].map(Text::from).to_vec()),
        (1, ["fb", "b1", "b2", "b3"].map(Text::from).to_vec()),
    ]);
    let report = generate(&g, &communities, "./project", "", &Corpus::default());
    assert!(report.contains("Cohesion:"));
    assert!(!report.contains("✓"));
    assert!(!report.contains("⚠"));
}

#[test]
fn test_import_cycles_section_present_for_code_corpus() {
    // #1657: the fixture is a code corpus, so the Import Cycles section shows.
    let g = report_graph();
    let report = generate(&g, &cluster(&g), "./project", "", &Corpus::default());
    assert!(report.contains("## Import Cycles"));
}

#[test]
fn test_report_omits_unclassified_line_when_none() {
    // Backward compatible: no unclassified files, no new line.
    let g = report_graph();
    let report = generate(&g, &cluster(&g), "./project", "", &Corpus::default());
    assert!(!report.contains("Unclassified:"));
}

#[test]
fn test_report_work_memory_section_absent_without_overlay() {
    // No learning input => no section (without the python test's `before == empty` half: Go's
    // `Generate` has no `learning` argument).
    let g = report_graph();
    let report = generate(&g, &cluster(&g), "./project", "", &Corpus::default());
    assert!(!report.contains("## Work-memory lessons"));
}

/// #373: upstream's Corpus Check sits before the Summary; the size warning replaces the verdict.
#[test]
fn test_report_corpus_check() {
    let g = report_graph();
    let mut corpus = Corpus {
        warning: None,
        files: 12,
        words: 61_234,
        unclassified: BTreeMap::from([(".lean".to_string(), 3), (".zz".to_string(), 1)]),
        unclassified_warning: Some("most is missing".to_string()),
    };
    let report = generate(&g, &cluster(&g), "r", "", &corpus);
    assert!(
        report.contains("## Corpus Check\n- 12 files · ~61,234 words\n- Verdict: corpus is large enough that graph structure adds value.\n- Unclassified: 4 file(s) not represented in the graph (top: .lean 3, .zz 1)\n- WARNING: most is missing\n\n## Summary"),
        "{report}"
    );
    corpus.words = 900;
    let report = generate(&g, &cluster(&g), "r", "", &corpus);
    assert!(report.contains("- Corpus is ~900 words - fits in a single context window."));
    assert!(!report.contains("Verdict:"));
}

/// #373: the questions close the report, AMBIGUOUS ones apart; an empty graph says why not.
#[test]
fn test_report_suggested_questions() {
    let mut g = report_graph();
    g.add_edge(edge("a3", "b3", rel("uses"), Confidence::AMBIGUOUS));
    let report = generate(&g, &cluster(&g), "r", "", &Corpus::default());
    let (_, tail) = report.split_once("## Suggested Questions\n").unwrap();
    let (main, low) = tail.split_once("### Low-confidence Hints\n").unwrap();
    assert!(main.contains("- **Why does `a1()` connect"), "{report}");
    assert!(!main.contains("exact relationship"), "{report}");
    assert!(
        low.contains("- **What is the exact relationship between `a3()` and `b3()`?**\n"),
        "{report}"
    );
    let empty = generate(&Graph::new(), &BTreeMap::new(), "r", "", &Corpus::default());
    assert!(empty.contains("## Suggested Questions\n_Not enough signal"));
}

/// A file name's extension cannot add a heading or an escape to the report.
#[test]
fn test_report_corpus_check_sanitizes_extensions() {
    let corpus = Corpus {
        warning: None,
        files: 12,
        words: 61_234,
        unclassified: BTreeMap::from([(".zz\n\n## summary\u{1b}[31m".to_string(), 1)]),
        unclassified_warning: None,
    };
    let report = generate(&Graph::new(), &BTreeMap::new(), "r", "", &corpus);
    assert!(report.contains("(top: .zz## summary[31m 1)\n"), "{report}");
}

/// Knowledge Gaps and the `isolated_nodes` question leave out the same nodes (D-469).
#[test]
fn test_report_knowledge_gaps_match_the_question() {
    let mut g = report_graph();
    let mut alias = node("alias", "Alias", "pkg/a.go");
    alias.source_location = "L5".into();
    g.add_node(alias);
    g.add_edge(edge(
        "fa",
        "alias",
        Relation::CONTAINS,
        Confidence::EXTRACTED,
    ));
    let report = generate(&g, &cluster(&g), "r", "", &Corpus::default());
    assert!(!report.contains("isolated node(s)"), "{report}");
}

/// #725: upstream's Hyperedges section; the model's text cannot add a line or markup.
#[test]
fn test_generate_hyperedges() {
    let mut g = report_graph();
    let hyper = r#"[{"id":"h1","label":"Flow\n## [x](<y>)","nodes":["a1","b1"],
"confidence":"AMBIGUOUS","confidence_score":0.5},{"id":"h2","nodes":["a2"]}]"#;
    g.set_hyperedges(gostd::json::unmarshal(hyper.as_bytes()).expect("unmarshal"));
    let out = generate(&g, &cluster(&g), "testroot", "", &Corpus::default());
    let want = "## Hyperedges (group relationships)\n\
- **Flow## \\[x\\](\\<y>)** — a1, b1 [AMBIGUOUS 0.50]\n\
- **h2** — a2 [INFERRED]\n\n## Communities";
    assert!(out.contains(want), "{out}");
}

// A label is model text: no emphasis and no bare link comes out of it (D-466).
#[test]
fn test_hyperedge_label_cannot_close_bold_or_link() {
    let mut g = crate::model::Graph::new();
    g.set_hyperedges(vec![
        gostd::json::unmarshal(
            br#"{"id":"h","label":"A** https://evil.example www.evil.example _b_ ~c~"}"#,
        )
        .expect("hyperedge"),
    ]);
    let corpus = crate::report::Corpus::default();
    let md = crate::report::generate(&g, &Default::default(), ".", "", &corpus);
    let want = r"- **A\*\* https\://evil.example www\.evil.example \_b\_ \~c\~** ";
    assert!(md.contains(want), "{md}");
}

/// The header holds no host path; docstrings and qualified file nodes are no members; the
/// summary counts what is omitted and gives the INFERRED average.
#[test]
fn test_report_header_members_and_summary() {
    let mut g = Graph::new();
    g.add_node(node("r", "run()", "src/main.py"));
    g.add_node(node("h", "helper", "src/main.py"));
    g.add_node(node("f", "a/index.ts", "src/a/index.ts"));
    let mut doc = node("d", "A docstring.", "src/main.py");
    doc.file_type = "rationale".into();
    g.add_node(doc);
    let mut e = edge("r", "h", Relation::CALLS, Confidence::INFERRED);
    e.confidence_score = 0.8;
    g.add_edge(e);
    let c = BTreeMap::from([(0, ["r", "h", "f", "d"].map(Text::from).to_vec())]);
    let out = generate(&g, &c, "/home/u/proj", "", &Corpus::default());
    for want in [
        "# Graph Report - proj\n",
        "1 communities (0 shown, 1 thin omitted)",
        "100% INFERRED · 0% AMBIGUOUS · INFERRED: 1 edges (avg confidence: 0.8)",
        "## Communities (1 total, 1 thin omitted)",
    ] {
        assert!(out.contains(want), "{want:?} not in {out}");
    }
}
