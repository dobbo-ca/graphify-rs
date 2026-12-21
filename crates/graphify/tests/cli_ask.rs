//! Port of graphify-go `cmd/graphify/ask_test.go` `TestCmdAskGraphTraversal`: it changes the
//! working directory, so it runs the binary in that directory.

mod common;

use common::{TempDir, run_in, s, write};

// A user-supplied --graph path cannot escape the graphify-out directory to read arbitrary
// on-disk JSON.
#[test]
fn test_cmd_ask_graph_traversal() {
    let dir = TempDir::new();
    std::fs::create_dir_all(dir.join("graphify-out")).expect("mkdir graphify-out");
    let secret = dir.write("secrets.json", r#"{"nodes":[],"links":[]}"#);
    let cwd = dir.path();

    let in_cwd = cwd.join("secrets.json");
    for p in [s(&secret), "../secrets.json", s(&in_cwd)] {
        let r = run_in(cwd, &["ask", "q", "--graph", p], &[]);
        assert_ne!(
            r.code,
            Some(0),
            "ask --graph {p:?} = ok, want containment error"
        );
    }

    // A path inside graphify-out must clear the containment guard.
    let inside = cwd.join("graphify-out/alt.json");
    write(&inside, r#"{"nodes":[],"links":[]}"#);
    let r = run_in(cwd, &["ask", "q", "--graph", s(&inside)], &[]);
    // The graph is empty, so nothing matches: exit 4 (D-081; Go exits 0). Exit 4 and the
    // text prove the load passed the containment guard.
    assert_eq!(
        r.code,
        Some(4),
        "ask --graph {inside:?} (inside graphify-out): {}",
        r.stderr
    );
    assert_eq!(r.stdout, "No matching nodes found.\n");
}

// #435 (upstream 0.9.126 serve.py:2132-2134, `_display_graph_path`): the answer names the graph
// (relative under the cwd, else absolute) and its node count, and Start is a Python list repr.
#[test]
fn test_cmd_ask_header_names_the_graph() {
    let dir = TempDir::new();
    let cwd = dir.path();
    write(
        &cwd.join("graphify-out/graph.json"),
        r#"{"nodes":[{"id":"c","label":"caller()","source_file":"m.go","source_location":"L1"},{"id":"h","label":"it's()","source_file":"m.go","source_location":"L2"}],"links":[{"source":"c","target":"h","relation":"calls","confidence":"EXTRACTED"}]}"#,
    );
    let r = run_in(cwd, &["ask", "caller"], &[]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(
        r.stdout.starts_with(
            "Graph: graphify-out/graph.json (2 nodes) | Traversal: BFS depth=2 | Start: ['caller()'] | "
        ),
        "{:?}",
        r.stdout
    );
    let q = run_in(cwd, &["ask", "x", "--seed", "h"], &[]);
    assert!(q.stdout.contains(r#"Start: ["it's()"]"#), "{:?}", q.stdout);
}
