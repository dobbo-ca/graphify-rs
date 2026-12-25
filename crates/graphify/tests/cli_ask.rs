//! Port of graphify-go `cmd/graphify/ask_test.go` `TestCmdAskGraphTraversal`: it changes the
//! working directory, so it runs the binary in that directory.

mod common;

use common::{TempDir, run_in, s, write};

// D-600: a --graph path typed on the command line may lie outside graphify-out.
#[test]
fn test_cmd_ask_graph_outside_graphify_out() {
    let dir = TempDir::new();
    let file = dir.write("merged.json", r#"{"nodes":[],"links":[]}"#);
    let r = run_in(dir.path(), &["ask", "q", "--graph", s(&file)], &[]);
    // The graph is empty, so nothing matches: exit 4 (D-081).
    assert_eq!(r.code, Some(4), "{}", r.stderr);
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

// #564: flags may come before the question; the answer is that of the flags after it.
#[test]
fn test_cmd_ask_flag_before_the_question() {
    let dir = TempDir::new();
    let cwd = dir.path();
    write(
        &cwd.join("graphify-out/graph.json"),
        r#"{"nodes":[{"id":"c","label":"caller()","source_file":"m.go","source_location":"L1"},{"id":"d","label":"dry_run()","source_file":"m.go","source_location":"L2"}],"links":[{"source":"c","target":"d","relation":"calls","confidence":"EXTRACTED"}]}"#,
    );
    let ask = |a: &[&str]| run_in(cwd, &[&["ask"], a].concat(), &[]);
    for flags in [
        &["--dfs"][..],
        &["--no-tests"],
        &["--no-demote-docs"],
        &["--depth", "1"],
        &["--budget=500", "--dfs"],
        &["--seed", "d"],
        &["--seed=no such node"],
        &["--exclude", "x"],
        &["--context", "calls"],
        &["--graph", "graphify-out/graph.json"],
    ] {
        let after = ask(&[&["caller"], flags].concat());
        let before = ask(&[flags, &["caller"]].concat());
        assert_eq!(
            (before.code, before.stdout, before.stderr),
            (after.code, after.stdout, after.stderr),
            "{flags:?}"
        );
    }
    assert!(ask(&["--dfs", "caller"]).stdout.contains("DFS depth=2"));

    // No question, or an unknown flag before one: the usage, not a search for the flag.
    for a in [
        &["--dfs"][..],
        &["--budget", "500"],
        &["--context", "caller"],
        &["--dfs", "--"],
        &["--nope", "caller"],
        &["--dfs", "--nope", "caller"],
        &["-x", "caller"],
    ] {
        let r = ask(a);
        assert_eq!((r.code, r.stdout.as_str()), (Some(1), ""), "{a:?}");
        assert!(
            r.stderr.contains("usage: graphify ask"),
            "{a:?}: {}",
            r.stderr
        );
    }

    // A question that starts with a dash is still a question, as is anything after `--`.
    for a in [
        &["--dry-run"][..],
        &["--dry-run", "--depth", "1"],
        &["--dry-run flag parsing"],
        &["--dfs", "--", "--dry-run"],
        &["dry_run", "--nope", "caller"],
    ] {
        let r = ask(a);
        assert_eq!(r.code, Some(0), "{a:?}: {}", r.stderr);
        assert!(
            r.stdout.contains("Start: ['dry_run()']"),
            "{a:?}: {}",
            r.stdout
        );
    }
}
