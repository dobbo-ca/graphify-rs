//! `--resolution`, `--exclude-hubs` and `graphify cluster-only` (#413).

mod common;

use std::fs;

use common::{TempDir, run_in, write};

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
    // The same clusters and ids come back, so graph.json is the same bytes.
    run(&["cluster-only", "--resolution=50"]);
    assert_eq!(read(), fine);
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
