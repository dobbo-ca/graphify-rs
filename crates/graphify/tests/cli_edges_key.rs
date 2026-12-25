//! #375: a graph.json that stores its edges under `edges` keeps them; a clamped `--node-limit`
//! is reported.

mod common;

use common::{TempDir, ok_in, read};

const GRAPH: &str = r#"{"nodes":[{"id":"a","label":"a","community":0},{"id":"b","label":"b","community":0}],
"edges":[{"source":"a","target":"b","relation":"calls","confidence":"EXTRACTED"}]}"#;

#[test]
fn edges_key_is_read_as_links() {
    let root = TempDir::new();
    let r = root.path();
    root.write("graphify-out/graph.json", GRAPH);
    for (format, name, want) in [
        ("graphml", "graph.graphml", "<edge "),
        ("dot", "graph.dot", "->"),
        ("csv", "graph.edges.csv", "calls"),
    ] {
        ok_in(r, &["export", format], &[]);
        let out = read(&root.join("graphify-out").join(name));
        assert!(out.contains(want), "{format}: {out}");
    }
    let path = ok_in(r, &["path", "a", "b"], &[]);
    assert!(path.stdout.contains("calls"), "{}", path.stdout);
    ok_in(r, &["cluster-only"], &[]);
    let report = read(&root.join("graphify-out/GRAPH_REPORT.md"));
    assert!(report.contains("1 edges"), "{report}");

    root.write("g.json", GRAPH);
    ok_in(r, &["merge-driver", "g.json", "g.json", "g.json"], &[]);
    let merged = read(&root.join("g.json"));
    assert!(merged.contains(r#""relation":"calls""#), "{merged}");
}

#[test]
fn a_clamped_node_limit_is_reported() {
    let root = TempDir::new();
    let r = root.path();
    root.write("graphify-out/graph.json", GRAPH);
    let run = ok_in(r, &["export", "html", "--node-limit", "6000"], &[]);
    assert_eq!(run.stderr, "--node-limit 6000 clamped to 5000\n");
    let run = ok_in(r, &["export", "html", "--node-limit", "5000"], &[]);
    assert_eq!(run.stderr, "");
}
