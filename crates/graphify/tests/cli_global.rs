//! #446: `merge-graphs` and `global`, under a temp HOME.

mod common;

use common::{TempDir, ok_in, read, run_in, s};

const GRAPH: &str = r#"{"directed":false,"multigraph":false,"graph":{},"nodes":[
{"id":"app","label":"app.py","source_file":"app.py","community":0},
{"id":"os","label":"os","source_file":""}],
"links":[{"source":"os","target":"app","relation":"imports"}]}"#;

#[test]
fn merge_graphs_prefixes_ids_by_repo() {
    let dir = TempDir::new();
    let a = dir.write("a/graphify-out/graph.json", GRAPH);
    let b = dir.write("b/graphify-out/graph.json", GRAPH);
    let out = dir.join("out/merged.json");
    let r = ok_in(
        dir.path(),
        &["merge-graphs", s(&a), s(&b), "--out", s(&out)],
        &[],
    );
    assert!(
        r.stdout.contains("Merged 2 graphs -> 4 nodes, 2 edges"),
        "{}",
        r.stdout
    );
    let merged = read(&out);
    for want in [
        r#""id":"a::app""#,
        r#""id":"b::app""#,
        // The second repo's community 0 is offset.
        r#""community":1"#,
        r#""source":"b::os","target":"b::app""#,
    ] {
        assert!(merged.contains(want), "{want} in {merged}");
    }
}

#[test]
fn global_add_list_remove() {
    let dir = TempDir::new();
    let home = [("HOME", s(dir.path()))];
    dir.write("a/graphify-out/graph.json", GRAPH);
    dir.write("b/graphify-out/graph.json", GRAPH);
    let add = |repo: &str| {
        let graph = format!("{repo}/graphify-out/graph.json");
        ok_in(dir.path(), &["global", "add", &graph], &home).stdout
    };
    assert!(add("a").contains("Added 'a' to global graph: +2 nodes, -0 pruned"));
    // The sourceless `os` joins the one already there.
    assert!(add("b").contains("+1 nodes, -0 pruned"));
    assert!(add("b").contains("unchanged since last add"));
    let global = dir.join(".graphify/global-graph.json");
    let graph = read(&global);
    assert!(
        graph.contains(r#""source":"a::os","target":"b::app""#),
        "{graph}"
    );

    let list = ok_in(dir.path(), &["global", "list"], &home).stdout;
    assert!(list.contains("  a: 2 nodes, added "), "{list}");
    let removed = ok_in(dir.path(), &["global", "remove", "a"], &home).stdout;
    assert!(removed.contains("(2 nodes pruned)"), "{removed}");
    assert!(!read(&global).contains("a::"));
    let again = run_in(dir.path(), &["global", "remove", "a"], &home);
    assert_eq!(again.code, Some(1));
    assert!(
        again.stderr.contains("not in global graph"),
        "{}",
        again.stderr
    );
}
