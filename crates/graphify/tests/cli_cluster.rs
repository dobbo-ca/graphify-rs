//! `--resolution`, `--exclude-hubs` and `graphify cluster-only` (#413).

mod common;

use std::fs;

use common::{TempDir, run_in, write};
use gostd::json::Value;

#[test]
fn knobs_recluster_and_cluster_only_keeps_ids() {
    let t = TempDir::new();
    write(
        &t.join("a.py"),
        "def a():\n    b()\n    c()\n\ndef b():\n    c()\n\ndef c():\n    a()\n",
    );
    let run = |args: &[&str]| {
        let r = run_in(&t.join("."), args, &[]);
        assert_eq!(r.code, Some(0), "{args:?}: {}", r.stderr);
        r.stdout
    };
    let graph = t.join("graphify-out/graph.json");
    let read = || fs::read_to_string(&graph).expect("graph.json");
    run(&["build", "."]);
    let coarse = read();
    // No file changed: the flags alone must cluster again.
    run(&["update", ".", "--resolution", "50"]);
    let fine = read();
    assert_ne!(coarse, fine);
    // The same clusters and ids come back, so graph.json holds the same values.
    let json = |s: &str| gostd::json::unmarshal::<Value>(s.as_bytes()).expect("JSON");
    run(&["cluster-only", "--resolution=50"]);
    assert_eq!(json(&read()), json(&fine));
    // What the model has no field for is another tool's data: it stays (D-462).
    let foreign = read()
        .replacen("\"directed\":false", "\"directed\":true", 1)
        .replacen("\"id\":", "\"rationale\":\"why\",\"id\":", 1)
        .replacen("\"source\":", "\"author\":\"who\",\"source\":", 1);
    for added in ["\"directed\":true", "rationale", "author"] {
        assert!(foreign.contains(added), "{foreign}");
    }
    fs::write(&graph, &foreign).expect("graph.json");
    run(&["cluster-only", "--resolution=50"]);
    assert_eq!(json(&read()), json(&foreign));
    let out = run(&["cluster-only", ".", "--exclude-hubs", "100"]);
    assert!(out.contains("1 communities"), "{out}");
    assert!(read().contains("\"community\":0"), "{}", read());

    for args in [
        ["update", "--exclude-hubs=x"],
        ["build", "--resolution"],
        ["cluster-only", "--backend=x"],
    ] {
        let r = run_in(&t.join("."), &args, &[]);
        assert_ne!(r.code, Some(0), "{args:?}");
    }
}

#[test]
fn cluster_only_writes_beside_the_right_graph_and_never_shrinks_one() {
    let t = TempDir::new();
    for (dir, src) in [
        ("mine", "def mine():\n    pass\n\ndef more():\n    mine()\n"),
        ("other", "def other():\n    pass\n"),
    ] {
        write(&t.join(&format!("{dir}/a.py")), src);
        let r = run_in(&t.join(dir), &["build", "."], &[("GRAPHIFY_OUT", ".gf")]);
        assert_eq!(r.code, Some(0), "{}", r.stderr);
    }
    let mine = t.join("mine/.gf/graph.json");
    let read = || fs::read_to_string(&mine).expect("graph.json");
    let before = read();

    // #1747: the other project's out directory has the configured name.
    let r = run_in(
        &t.join("mine"),
        &["cluster-only", "--graph", "../other/.gf/graph.json"],
        &[("GRAPHIFY_OUT", ".gf")],
    );
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert_eq!(read(), before);

    // #479: a smaller graph from elsewhere is restored into place, but never over a larger one.
    let other = fs::read_to_string(t.join("other/.gf/graph.json")).expect("other");
    write(&t.join("mine/backup/graph.json"), &other);
    let r = run_in(
        &t.join("mine"),
        &["cluster-only", "--graph", "backup/graph.json"],
        &[("GRAPHIFY_OUT", ".gf")],
    );
    assert_eq!(r.code, Some(1), "{}", r.stdout);
    assert!(r.stderr.contains("refusing to overwrite"), "{}", r.stderr);
    assert_eq!(read(), before);
}
