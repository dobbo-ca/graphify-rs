//! #1060: the visual outputs under `GRAPHIFY_OUT`, `export --help` and the export messages.

mod common;

use std::fs;

use common::{TempDir, ok_in, run_in};

const GRAPH: &str = r#"{"nodes":[{"id":"a","label":"a","community":0},{"id":"b","label":"b","community":1}],
"links":[{"source":"a","target":"b","relation":"calls"}]}"#;

fn project(out: &str, graph: &str) -> TempDir {
    let d = TempDir::new();
    fs::create_dir_all(d.path().join(out)).expect("mkdir");
    fs::write(d.path().join(out).join("graph.json"), graph).expect("graph.json");
    d
}

#[test]
fn graphify_out_names_the_project_and_the_title() {
    let d = project("myout", GRAPH);
    let env = [("GRAPHIFY_OUT", "myout")];
    ok_in(d.path(), &["export", "callflow-html"], &env);
    let name = d.path().canonicalize().expect("path");
    let name = name.file_name().expect("name").to_string_lossy();
    let stem = name.trim_matches(['-', '.', '_']);
    assert!(
        d.path()
            .join(format!("myout/{stem}-callflow.html"))
            .exists()
    );
    ok_in(d.path(), &["export", "html"], &env);
    let page = fs::read_to_string(d.path().join("myout/graph.html")).expect("graph.html");
    assert!(page.contains("<title>graphify - myout/graph.html</title>"));
}

#[test]
fn export_help_runs_nothing() {
    let d = project("graphify-out", GRAPH);
    for args in [
        &["export", "--help"][..],
        &["export", "html", "-h"],
        &["export", "obsidian", "-?"],
        &["export", "callflow-html", "--help"],
    ] {
        let r = run_in(d.path(), args, &[]);
        assert_eq!(r.code, Some(0), "{args:?}");
    }
    for made in ["graph.html", "obsidian", "graph.graphml"] {
        assert!(!d.path().join("graphify-out").join(made).exists(), "{made}");
    }
}

#[test]
fn obsidian_says_what_it_pruned_and_skipped() {
    let d = project("graphify-out", GRAPH);
    ok_in(d.path(), &["export", "obsidian"], &[]);
    fs::write(
        d.path().join("graphify-out/graph.json"),
        r#"{"nodes":[{"id":"a","label":"a","community":0}],"links":[]}"#,
    )
    .expect("graph.json");
    let r = run_in(d.path(), &["export", "obsidian"], &[]);
    assert!(
        r.stderr
            .contains("note(s) for nodes no longer in the graph"),
        "{}",
        r.stderr
    );

    let nodes: Vec<String> = (0..7)
        .map(|i| format!(r#"{{"id":"n{i}","label":"n{i}","community":0}}"#))
        .collect();
    let graph = format!(r#"{{"nodes":[{}],"links":[]}}"#, nodes.join(","));
    let d = project("graphify-out", &graph);
    fs::create_dir(d.path().join("vault")).expect("vault");
    for i in 0..7 {
        fs::write(d.path().join(format!("vault/n{i}.md")), "mine").expect("note");
    }
    let r = run_in(d.path(), &["export", "obsidian", "--dir", "vault"], &[]);
    assert!(
        r.stderr
            .contains("(+2 more). Export into an empty directory"),
        "{}",
        r.stderr
    );
}

#[test]
fn callflow_warns_on_a_large_graph() {
    let nodes: Vec<String> = (0..5000)
        .map(|i| format!(r#"{{"id":"n{i}","label":"n{i}","community":{}}}"#, i % 2))
        .collect();
    let graph = format!(r#"{{"nodes":[{}],"links":[]}}"#, nodes.join(","));
    let d = project("graphify-out", &graph);
    let r = run_in(d.path(), &["export", "callflow-html"], &[]);
    assert!(r.stderr.contains("WARNING: Large graph"), "{}", r.stderr);
}
