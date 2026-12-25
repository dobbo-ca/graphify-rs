//! `diagnose multigraph` and `benchmark` (#446).

use std::path::Path;
use std::process::Command;

fn graphify(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_graphify"))
        .args(args)
        .current_dir(dir)
        .env_remove("GRAPHIFY_OUT")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        std::str::from_utf8(&out.stderr).unwrap()
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn diagnose_and_benchmark_report_a_graph() {
    let dir = std::env::temp_dir().join(format!("graphify-diagnose-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("g.json"),
        r#"{"directed":false,"nodes":[{"id":"a","label":"main","source_file":"a.py"},{"id":"b","label":"b","source_file":"b.py"}],
"links":[{"source":"a","target":"b","relation":"calls","source_location":"L1"},
{"from":"a","to":"b","relation":"calls","source_location":"L1"},
{"source":"a","target":"b","relation":"uses"},
{"source":"b","target":"a","relation":"calls"},
{"source":"a","target":"ref_x"},{"source":"a","target":"gone"},{"source":"a"},7]}"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("x.py"),
        "    seen_calls: set[tuple[str, str]] = set()\n",
    )
    .unwrap();

    let text = graphify(
        &dir,
        &[
            "diagnose",
            "multigraph",
            "--graph",
            "./g.json",
            "--extract-path",
            "x.py",
        ],
    );
    assert_eq!(
        text,
        "[graphify] MultiDiGraph edge-collapse diagnostic
input: g.json
input_stage: provided JSON (normal graph.json is post-build)
effective_directed: False
nodes: 2
unverified_code_nodes: 0
raw_edges: 8
valid_candidate_edges: 4
missing_endpoint_edges: 1
dangling_endpoint_edges: 1
external_reference_edges: 1
self_loop_edges: 0
exact_duplicate_edges: 1
directed_unique_endpoint_pairs: 2
directed_same_endpoint_collapsed_edges: 2
undirected_unique_endpoint_pairs: 1
undirected_same_endpoint_collapsed_edges: 3
same_endpoint_group_count: 1
relation_variant_groups: 1
source_file_variant_groups: 0
source_location_variant_groups: 0
context_variant_groups: 0
post_build_graph_type: Graph
post_build_edges: 3
producer_suppression_sites: 1
producer_suppression_examples:
  - L1 seen_calls arity=2
examples:
  - a -> b edges=3 relations=['calls', 'uses'] locations=['', 'L1'] contexts=['']
note: normal graph.json is post-build; raw producer loss must be measured earlier.
"
    );
    let json = graphify(
        &dir,
        &["diagnose", "multigraph", "--graph", "g.json", "--json"],
    );
    assert!(
        json.starts_with("{\n  \"schema_version\": 1,\n  \"summary\": {\n    \"node_count\": 2,"),
        "{json}"
    );
    assert!(json.contains("\"producer_suppression\": {\n    \"path\": \"\",\n    \"total_sites\": 0,\n    \"sites\": [],"), "{json}");

    // numbers keep their Python text, nested values their `json.dumps` form, controls are escaped
    std::fs::write(
        dir.join("n.json"),
        r#"{"nodes":[{"id":9007199254740992},{"id":9007199254740993},{"id":"z"}],
"edges":[{"source":9007199254740992,"target":"z","weight":1.0},
{"source":9007199254740993,"target":"z"},
{"source":9007199254740992,"target":"z","weight":1,"context":"x\u001b\u200b"},
{"source":9007199254740992,"target":"z","context":{"k":["<T>",1.50]}}]}"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("y.py"),
        "seen_a = 1\u{c}seen_b = 2\rseen_c: int\n\u{a0}seen_d = 1\n",
    )
    .unwrap();
    let text = graphify(
        &dir,
        &[
            "diagnose",
            "multigraph",
            "--graph",
            "n.json",
            "--extract-path",
            "y.py",
        ],
    );
    for line in [
        "nodes: 3",
        "exact_duplicate_edges: 0",
        "directed_same_endpoint_collapsed_edges: 2",
        "producer_suppression_sites: 4",
        r#"  - 9007199254740992 -> z edges=3 relations=[''] locations=[''] contexts=['', 'x\x1b\u200b', '{"k": ["<T>", 1.5]}']"#,
    ] {
        assert!(text.lines().any(|l| l == line), "{line}\n{text}");
    }

    std::fs::write(
        dir.join("e.json"),
        r#"{"nodes":[{"id":"a","label":"main"}],"edges":[{"source":"a","target":"e1"},{"source":"a","target":"e2"}]}"#,
    )
    .unwrap();
    let bench = graphify(&dir, &["benchmark", "e.json"]);
    assert!(
        bench.contains("  Corpus:          150 words") && bench.contains("3 nodes, 2 edges"),
        "{bench}"
    );

    std::fs::write(dir.join(".graphify_detect.json"), r#"{"total_words":3000}"#).unwrap();
    std::fs::write(
        dir.join("b.json"),
        r#"{"nodes":[{"id":"a","label":"main","source_file":"a.py"}],"links":[]}"#,
    )
    .unwrap();
    let bench = graphify(&dir, &["benchmark", "b.json"]);
    assert!(
        bench.contains("  Corpus:          3,000 words → ~4,000 tokens (naive)\n"),
        "{bench}"
    );
    assert!(
        bench.contains("x] what is the main entry point\n"),
        "{bench}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn diagnose_text_drops_control_characters_from_ids() {
    let dir = std::env::temp_dir().join(format!("graphify-diagnose-ctl-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("g.json"),
        r#"{"nodes":[{"id":"\u001b[2Jx\n"},{"id":"y\u009b\u0007"}],
"links":[{"source":"\u001b[2Jx\n","target":"y\u009b\u0007"},{"source":"\u001b[2Jx\n","target":"y\u009b\u0007"}]}"#,
    )
    .unwrap();
    let text = graphify(&dir, &["diagnose", "multigraph", "--graph", "g.json"]);
    assert!(text.contains("\n  - [2Jx -> y edges=2 "), "{text:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

// #793: Python's `json` reads `NaN` and `±Infinity`, so `diagnose` does too.
#[test]
fn diagnose_reads_nan_and_infinity() {
    let dir = std::env::temp_dir().join(format!("graphify-diagnose-nan-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("g.json"),
        r#"{"nodes":[{"id":"a"},{"id":"b"}],
"links":[{"source":"a","target":"b","weight":NaN},{"source":"a","target":"b","weight":-Infinity},
{"source":"a","target":"b","context":"NaN","weight":Infinity}]}"#,
    )
    .unwrap();
    let text = graphify(&dir, &["diagnose", "multigraph", "--graph", "g.json"]);
    assert!(text.contains("raw_edges: 3"), "{text}");
    for bad in [
        r#"{"nodes":[-NaN]}"#,
        r#"{"nodes":[1NaN]}"#,
        r#"{NaN:1}"#,
        r#"{"a":"\"#,
    ] {
        std::fs::write(dir.join("bad.json"), bad).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_graphify"))
            .args(["diagnose", "multigraph", "--graph", "bad.json"])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{bad}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
