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
            "g.json",
            "--extract-path",
            "x.py",
        ],
    );
    for line in [
        "effective_directed: False",
        "raw_edges: 8",
        "valid_candidate_edges: 4",
        "missing_endpoint_edges: 1",
        "dangling_endpoint_edges: 1",
        "external_reference_edges: 1",
        "exact_duplicate_edges: 1",
        "directed_same_endpoint_collapsed_edges: 2",
        "undirected_same_endpoint_collapsed_edges: 3",
        "relation_variant_groups: 1",
        "post_build_edges: 3",
        "  - L1 seen_calls arity=2",
        "  - a -> b edges=3 relations=['calls', 'uses'] locations=['', 'L1'] contexts=['']",
    ] {
        assert!(text.lines().any(|l| l == line), "{line}\n{text}");
    }
    let json = graphify(
        &dir,
        &["diagnose", "multigraph", "--graph", "g.json", "--json"],
    );
    assert!(
        json.starts_with("{\n  \"schema_version\": 1,\n  \"summary\": {\n    \"node_count\": 2,"),
        "{json}"
    );
    assert!(json.contains("\"producer_suppression\": {\n    \"path\": \"\",\n    \"total_sites\": 0,\n    \"sites\": [],"), "{json}");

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
