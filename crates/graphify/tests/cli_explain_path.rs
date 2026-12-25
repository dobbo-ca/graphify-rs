//! Port of graphify-go `cmd/graphify/explain_path_test.go`: the 6 tests that change the working
//! directory run the binary there (`TestExplainLinesCapsAndGroups` and
//! `TestExplainLinesShortListUngrouped` take `[]query.Neighbor`, which main does not stub yet:
//! they land with the query tests PR, graphify-rs-ihc.13). Then upstream graphify v0.9.107
//! `test_path_cli.py` cases that hold for Go (4 of 22).

mod common;

use std::path::Path;

use common::{Run, TempDir, run_in, s, write};

fn graph(dir: &TempDir, rel: &str, body: &str) {
    write(&dir.join(rel), body);
}

fn ok(r: &Run, what: &str) {
    assert_eq!(
        r.code,
        Some(0),
        "{what}: want success, stderr {:?}",
        r.stderr
    );
}

fn fails(r: &Run, what: &str) {
    assert_ne!(
        r.code,
        Some(0),
        "{what}: want an error, stdout {:?}",
        r.stdout
    );
}

fn go(cwd: &Path, args: &[&str]) -> Run {
    run_in(cwd, args, &[])
}

// --graph makes explain and path load an alternate graph.json (whose nodes exist only there),
// while the default graphify-out/graph.json backs the commands without --graph.
#[test]
fn test_cmd_explain_path_graph_override() {
    let dir = TempDir::new();
    graph(
        &dir,
        "graphify-out/graph.json",
        r#"{"nodes":[{"id":"alpha","label":"alpha"}],"links":[]}"#,
    );
    graph(
        &dir,
        "graphify-out/alt.json",
        r#"{"nodes":[{"id":"beta","label":"beta"},{"id":"gamma","label":"gamma"}],"links":[{"source":"beta","target":"gamma","relation":"calls"}]}"#,
    );
    let cwd = dir.path();
    let alt = cwd.join("graphify-out/alt.json");
    let alt_eq = format!("--graph={}", s(&alt));

    ok(
        &go(cwd, &["explain", "beta", "--graph", s(&alt)]),
        "explain beta --graph alt",
    );
    ok(
        &go(cwd, &["explain", "beta", &alt_eq]),
        "explain beta --graph=alt",
    );
    fails(
        &go(cwd, &["explain", "alpha", "--graph", s(&alt)]),
        "explain alpha --graph alt",
    );
    ok(
        &go(cwd, &["path", "beta", "gamma", "--graph", s(&alt)]),
        "path beta gamma --graph alt",
    );
    ok(
        &go(cwd, &["explain", "alpha"]),
        "explain alpha (default graph)",
    );
    fails(
        &go(cwd, &["explain", "beta"]),
        "explain beta (default graph)",
    );
}

// D-600: a --graph path typed on the command line may be any regular file.
#[test]
fn test_cmd_explain_path_graph_outside_graphify_out() {
    let dir = TempDir::new();
    let other = TempDir::new();
    graph(
        &other,
        "global-graph.json",
        r#"{"nodes":[{"id":"alpha","label":"alpha","file_type":"code","source_file":"a.py","source_location":"L1"},{"id":"beta","label":"beta"}],"links":[{"source":"alpha","target":"beta","relation":"calls"}]}"#,
    );
    let outside = other.join("global-graph.json");
    // The working directory has no graphify-out.
    for args in [
        &["explain", "alpha", "--graph"][..],
        &["path", "alpha", "beta", "--graph"],
        &["def", "alpha", "--graph"],
        &["validate"],
    ] {
        let args = [args, &[s(&outside)]].concat();
        ok(&go(dir.path(), &args), &format!("{args:?}"));
    }
    ok(&go(dir.path(), &["diff", s(&outside), s(&outside)]), "diff");
    for p in [s(&other.join("none.json")), s(other.path())] {
        let r = go(dir.path(), &["explain", "alpha", "--graph", p]);
        fails(&r, p);
        assert!(r.stderr.contains("graph file not found"), "{}", r.stderr);
    }
}

// path follows edge direction by default and only traverses backwards with --undirected,
// pointing the user at the flag.
#[test]
fn test_cmd_path_undirected() {
    let dir = TempDir::new();
    graph(
        &dir,
        "graphify-out/graph.json",
        r#"{"nodes":[{"id":"beta","label":"beta"},{"id":"gamma","label":"gamma"}],"links":[{"source":"beta","target":"gamma","relation":"calls"}]}"#,
    );
    let r = go(dir.path(), &["path", "gamma", "beta"]);
    // D-384: no route is an answer, as upstream
    ok(&r, "path gamma beta");
    assert_eq!(
        r.stdout,
        "No directed path found between 'gamma' and 'beta'. Re-run with --undirected to search ignoring edge direction.\n"
    );
    assert_eq!(r.stderr, "");
    ok(
        &go(dir.path(), &["path", "gamma", "beta", "--undirected"]),
        "path gamma beta --undirected",
    );
}

// path prints each hop's relation and confidence, and flips the arrow when the stored edge runs
// against the direction of travel.
#[test]
fn test_cmd_path_annotates_hops() {
    let dir = TempDir::new();
    graph(
        &dir,
        "graphify-out/graph.json",
        concat!(
            r#"{"nodes":[{"id":"a","label":"a()"},{"id":"b","label":"b()"},{"id":"c","label":"c()"}],"#,
            r#""links":[{"source":"a","target":"b","relation":"calls","confidence":"INFERRED"},"#,
            r#"{"source":"c","target":"b","relation":"imports","confidence":"EXTRACTED"}]}"#,
        ),
    );
    let r = go(dir.path(), &["path", "a()", "c()", "--undirected"]);
    ok(&r, "path a c --undirected");
    assert_eq!(
        r.stdout,
        "Shortest path (2 hops):\n  a() --calls [INFERRED]--> b() <--imports [EXTRACTED]-- c()\nPath confidence: INFERRED (weakest hop 1: calls)\n"
    );
}

// #414 (upstream cli.py:2555-2578, #2487): --directed is the default and a no-op; with
// --undirected it is an error.
#[test]
fn test_cmd_path_directed_flag() {
    let dir = TempDir::new();
    graph(
        &dir,
        "graphify-out/graph.json",
        r#"{"nodes":[{"id":"a","label":"caller()"},{"id":"b","label":"helper()"}],"links":[{"source":"a","target":"b","relation":"calls","confidence":"INFERRED"}]}"#,
    );
    let r = go(dir.path(), &["path", "caller()", "helper()", "--directed"]);
    ok(&r, "path --directed");
    assert!(
        r.stdout
            .starts_with("Shortest path (1 hops):\n  caller() --calls [INFERRED]--> helper()\n"),
        "{:?}",
        r.stdout
    );
    let both = go(
        dir.path(),
        &["path", "caller()", "helper()", "--directed", "--undirected"],
    );
    assert_eq!(both.code, Some(1));
    assert_eq!(
        both.stderr,
        "graphify: --directed and --undirected are mutually exclusive\n"
    );
}

// explain and path accept a repo-relative file path, with or without a leading "./".
#[test]
fn test_cmd_explain_path_source_file() {
    let dir = TempDir::new();
    graph(
        &dir,
        "graphify-out/graph.json",
        concat!(
            r#"{"nodes":["#,
            r#"{"id":"pkg_a_py","label":"a.py","source_file":"pkg/a.py"},"#,
            r#"{"id":"pkg_b_py","label":"b.py","source_file":"pkg/b.py"},"#,
            r#"{"id":"pkg_b_py_foo","label":"foo()","source_file":"pkg/b.py"},"#,
            r#"{"id":"o_b_py","label":"b.py","source_file":"other/pkg/b.py"},"#,
            r#"{"id":"top_py","label":"top.py","source_file":"top.py"},"#,
            r#"{"id":"sub_top_py","label":"top.py","source_file":"sub/top.py"}],"#,
            r#""links":[{"source":"pkg_a_py","target":"pkg_b_py","relation":"imports"}]}"#,
        ),
    );
    for p in ["pkg/b.py", "./pkg/b.py", "./top.py", "sub/top.py"] {
        ok(&go(dir.path(), &["explain", p]), &format!("explain {p}"));
    }
    ok(
        &go(dir.path(), &["path", "pkg/a.py", "./pkg/b.py"]),
        "path by file path",
    );
}

// A directed path may step from a symbol back out to its containing file over a contains edge.
#[test]
fn test_cmd_path_directed_contains_reverse() {
    let dir = TempDir::new();
    graph(
        &dir,
        "graphify-out/graph.json",
        concat!(
            r#"{"nodes":[{"id":"run","label":"run()"},{"id":"helper","label":"helper()"},{"id":"b","label":"b.py","source_file":"b.py"}],"#,
            r#""links":[{"source":"run","target":"helper","relation":"calls","confidence":"EXTRACTED"},"#,
            r#"{"source":"b","target":"helper","relation":"contains","confidence":"EXTRACTED"}]}"#,
        ),
    );
    let r = go(dir.path(), &["path", "run()", "b.py"]);
    ok(&r, "path run() b.py");
    assert_eq!(
        r.stdout,
        "Shortest path (2 hops):\n  run() --calls [EXTRACTED]--> helper() <--contains [EXTRACTED]-- b.py\nPath confidence: EXTRACTED (weakest hop 1: calls)\n"
    );
}

// Upstream `test_path_cli.py` `_write_graph`, at graphify-out/graph.json (Go's --graph must stay
// inside graphify-out, so the upstream `--graph <tmp>/graph.json` is the default graph).
const PATCH_GRAPH: &str = concat!(
    r#"{"directed": false, "multigraph": false, "graph": {}, "nodes": ["#,
    r#"{"id": "create_patch", "label": "createPatchHandler()", "source_file": "server/create-patch-handler.ts", "community": 0},"#,
    r#"{"id": "validate", "label": "validateSanitySession()", "source_file": "server/sanity-validate-session.ts", "community": 0}],"#,
    r#""links": [{"source": "create_patch", "target": "validate", "relation": "calls", "confidence": "EXTRACTED"}]}"#,
);

// D-121 adds the Path confidence line; D-208 the `Shortest path (N hops):` header.
#[test]
fn test_forward_arrow() {
    let dir = TempDir::new();
    graph(&dir, "graphify-out/graph.json", PATCH_GRAPH);
    let r = go(
        dir.path(),
        &["path", "createPatchHandler", "validateSanitySession"],
    );
    ok(&r, "path");
    assert_eq!(
        r.stdout,
        "Shortest path (1 hops):\n  createPatchHandler() --calls [EXTRACTED]--> validateSanitySession()\nPath confidence: EXTRACTED (weakest hop 1: calls)\n"
    );
}

// D-121 adds the Path confidence line; D-208 the `Shortest path (N hops):` header.
#[test]
fn test_reverse_arrow() {
    let dir = TempDir::new();
    graph(&dir, "graphify-out/graph.json", PATCH_GRAPH);
    let r = go(
        dir.path(),
        &[
            "path",
            "validateSanitySession",
            "createPatchHandler",
            "--undirected",
        ],
    );
    ok(&r, "path --undirected");
    assert_eq!(
        r.stdout,
        "Shortest path (1 hops):\n  validateSanitySession() <--calls [EXTRACTED]-- createPatchHandler()\nPath confidence: EXTRACTED (weakest hop 1: calls)\n"
    );
}

// Upstream varies PYTHONHASHSEED over 8 runs; Go's BFS visits neighbours in sorted order, so 8
// runs of the binary give one route over the diamond.
#[test]
fn test_path_deterministic_across_hash_seeds() {
    let dir = TempDir::new();
    graph(
        &dir,
        "graphify-out/graph.json",
        concat!(
            r#"{"directed": false, "multigraph": false, "graph": {}, "nodes": ["#,
            r#"{"id": "a", "label": "Alpha", "source_file": "a.py"},"#,
            r#"{"id": "p", "label": "Pmid", "source_file": "p.py"},"#,
            r#"{"id": "q", "label": "Qmid", "source_file": "q.py"},"#,
            r#"{"id": "b", "label": "Beta", "source_file": "b.py"}],"#,
            r#""links": [{"source": "a", "target": "p", "relation": "calls", "confidence": "EXTRACTED"},"#,
            r#"{"source": "p", "target": "b", "relation": "calls", "confidence": "EXTRACTED"},"#,
            r#"{"source": "a", "target": "q", "relation": "calls", "confidence": "EXTRACTED"},"#,
            r#"{"source": "q", "target": "b", "relation": "calls", "confidence": "EXTRACTED"}]}"#,
        ),
    );
    let routes: std::collections::BTreeSet<String> = (0..8)
        .map(|_| {
            let r = go(dir.path(), &["path", "Alpha", "Beta"]);
            ok(&r, "path Alpha Beta");
            r.stdout
        })
        .collect();
    assert_eq!(routes.len(), 1, "routes {routes:?}");
}

// A file-to-file dependency that only closes through a contained symbol still resolves.
// D-121 adds the Path confidence line; D-208 the `Shortest path (N hops):` header.
#[test]
fn test_path_routes_through_a_contains_edge_to_reach_the_file() {
    let dir = TempDir::new();
    graph(
        &dir,
        "graphify-out/graph.json",
        concat!(
            r#"{"directed": false, "multigraph": false, "graph": {}, "nodes": ["#,
            r#"{"id": "a", "label": "a.py", "source_file": "a.py"},"#,
            r#"{"id": "b", "label": "b.py", "source_file": "b.py"},"#,
            r#"{"id": "helper", "label": "helper()", "source_file": "b.py"}],"#,
            r#""links": [{"source": "a", "target": "helper", "relation": "imports", "confidence": "EXTRACTED"},"#,
            r#"{"source": "b", "target": "helper", "relation": "contains", "confidence": "EXTRACTED"}]}"#,
        ),
    );
    let r = go(dir.path(), &["path", "a.py", "b.py"]);
    ok(&r, "path a.py b.py");
    assert_eq!(
        r.stdout,
        "Shortest path (2 hops):\n  a.py --imports [EXTRACTED]--> helper() <--contains [EXTRACTED]-- b.py\nPath confidence: EXTRACTED (weakest hop 1: imports)\n"
    );
}

/// #492: the header names the id, community and degree, and a cut list says what `--all` gives.
#[test]
fn explain_prints_the_upstream_header_fields() {
    let dir = TempDir::new();
    let nodes: Vec<String> = (0..22)
        .map(|i| format!(r#"{{"id":"n{i}","label":"n{i}"}}"#))
        .collect();
    let links: Vec<String> = (1..22)
        .map(|i| format!(r#"{{"source":"n0","target":"n{i}","relation":"calls"}}"#))
        .collect();
    graph(
        &dir,
        "graphify-out/graph.json",
        &format!(
            r#"{{"nodes":[{{"id":"hub","label":"hub()","file_type":"code","source_file":"h.go","source_location":"L2","community":1,"community_name":"core"}},{}],"links":[{}]}}"#,
            nodes.join(","),
            links.join(",").replace(r#""n0""#, r#""hub""#)
        ),
    );
    let r = go(dir.path(), &["explain", "hub"]);
    ok(&r, "explain hub");
    assert!(
        r.stdout
            .starts_with("hub()  [code]\n  h.go L2\n  ID: hub\n  Community: core\n  Degree: 21\n"),
        "{}",
        r.stdout
    );
    assert!(
        r.stdout
            .contains("  ... 1 more connections (--all lists all 21). Grouped by file:\n"),
        "{}",
        r.stdout
    );
}

#[test]
fn path_with_no_route_answers_on_stdout() {
    let dir = TempDir::new();
    graph(
        &dir,
        "graphify-out/graph.json",
        r#"{"nodes":[{"id":"a","label":"a()"},{"id":"b","label":"b()"}],"links":[]}"#,
    );
    let r = go(dir.path(), &["path", "a", "b", "--undirected"]);
    ok(&r, "path a b --undirected");
    assert_eq!(r.stdout, "No path found between 'a' and 'b'.\n");
}
