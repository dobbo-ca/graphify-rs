//! #1028 (D-1291): the dated copy of a semantic or curated graph before it is replaced.

#![allow(clippy::disallowed_methods)] // one directory, in any order

mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use common::{TempDir, ok_in, run_in};

const LABELS: &str = r#"{"0":"Billing"}"#;

/// A built tree of one file.
fn built() -> TempDir {
    let d = TempDir::new();
    d.write("a.py", "def a():\n    pass\n");
    ok_in(d.path(), &["build", "."], &[]);
    d
}

/// The dated directories of `d`.
fn copies(d: &TempDir) -> Vec<PathBuf> {
    fs::read_dir(d.path().join("graphify-out"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            let name = p.file_name().unwrap().to_str().unwrap();
            name.len() == 10 && name.starts_with("20")
        })
        .collect()
}

fn read(p: impl AsRef<Path>) -> String {
    fs::read_to_string(p).unwrap()
}

/// Changes the tree, runs `args` and gives graph.json from before.
fn rewrite(d: &TempDir, args: &[&str], env: &[(&str, &str)]) -> String {
    let old = read(d.path().join("graphify-out/graph.json"));
    d.write("b.py", "def b():\n    pass\n");
    ok_in(d.path(), args, env);
    old
}

#[test]
fn a_protected_graph_is_copied_before_build_update_and_cluster_only() {
    for args in [
        &["build", ".", "--force"][..],
        &["update", "."],
        &["cluster-only", "."],
    ] {
        for (file, text) in [
            (".graphify_semantic.json", "{}"),
            (".graphify_labels.json", LABELS),
        ] {
            let d = built();
            d.write(&format!("graphify-out/{file}"), text);
            // The indented form: `cluster-only` then writes another graph.json too.
            let old = rewrite(&d, args, &[("GRAPHIFY_PRETTY_JSON", "1")]);
            let to = copies(&d);
            assert_eq!(to.len(), 1, "{args:?} {file}");
            assert_eq!(read(to[0].join("graph.json")), old, "{args:?} {file}");
            assert!(to[0].join("GRAPH_REPORT.md").is_file());
        }
    }
}

#[test]
fn no_copy_without_a_reason_or_when_turned_off() {
    let d = built();
    d.write(
        "graphify-out/.graphify_labels.json",
        r#"{"0":"Community 0"}"#,
    );
    rewrite(&d, &["build", "."], &[]);
    assert!(copies(&d).is_empty());
    d.write("graphify-out/.graphify_labels.json", LABELS);
    ok_in(d.path(), &["build", "."], &[("GRAPHIFY_NO_BACKUP", "1")]);
    assert!(copies(&d).is_empty());
}

#[test]
fn a_copy_is_not_scanned() {
    let d = built();
    d.write("graphify-out/.graphify_labels.json", LABELS);
    rewrite(&d, &["build", "."], &[]);
    let to = copies(&d).remove(0);
    fs::write(to.join("stray.py"), "def stray():\n    pass\n").unwrap();
    // The memory walk enters graphify-out.
    d.write("graphify-out/memory/q.md", "# q\n");
    ok_in(d.path(), &["build", ".", "--force"], &[]);
    assert!(!read(d.path().join("graphify-out/graph.json")).contains("stray"));
}

/// The out directory can be repository content: no link there is followed.
#[test]
fn links_are_not_followed() {
    let d = built();
    let elsewhere = TempDir::new();
    elsewhere.write("secret", "secret");
    let out = d.path().join("graphify-out");
    d.write("graphify-out/.graphify_labels.json", LABELS);
    rewrite(&d, &["build", "."], &[]);
    let to = copies(&d).remove(0);

    // A link as an artifact is not read; one at a destination is replaced.
    symlink(elsewhere.path().join("secret"), out.join("manifest.json")).unwrap();
    fs::remove_file(to.join("graph.json")).unwrap();
    symlink(elsewhere.path().join("secret"), to.join("graph.json")).unwrap();
    let old = read(out.join("graph.json"));
    d.write("e.py", "def e():\n    pass\n");
    d.write("graphify-out/.graphify_labels.json", LABELS);
    ok_in(d.path(), &["build", "."], &[]);
    assert_eq!(read(elsewhere.path().join("secret")), "secret");
    assert_eq!(read(to.join("graph.json")), old);
    assert!(!to.join("manifest.json").exists());

    // A link at the dated name gets a warning, and the write goes on.
    fs::remove_dir_all(&to).unwrap();
    symlink(elsewhere.path(), &to).unwrap();
    d.write("c.py", "def c():\n    pass\n");
    let r = ok_in(d.path(), &["build", "."], &[]);
    assert!(r.stderr.contains("backup failed"), "{}", r.stderr);
    assert!(!elsewhere.path().join("graph.json").exists());
    assert!(read(out.join("graph.json")).contains("c.py"));
}

/// A closed pipe at the message must not stop the write.
#[test]
fn a_closed_stdout_does_not_stop_the_write() {
    for args in [&["build", "."][..], &["cluster-only", "."]] {
        let d = built();
        d.write("graphify-out/.graphify_labels.json", LABELS);
        d.write("b.py", "def b():\n    pass\n");
        let graph = d.path().join("graphify-out/graph.json");
        let old = read(&graph);
        let mut child = Command::new(env!("CARGO_BIN_EXE_graphify"))
            .args(args)
            .current_dir(d.path())
            .env("GRAPHIFY_PRETTY_JSON", "1")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdout.take());
        assert!(child.wait().unwrap().success());
        assert_ne!(read(&graph), old, "{args:?}");
        assert_eq!(copies(&d).len(), 1, "{args:?}");
    }
}

#[test]
fn todays_copy_takes_new_sidecars_and_loses_its_temp_files() {
    let d = built();
    d.write("graphify-out/.graphify_labels.json", LABELS);
    rewrite(&d, &["build", "."], &[]);
    let to = copies(&d).remove(0);
    // The copy has this graph.json, but not these names.
    fs::copy(
        d.path().join("graphify-out/graph.json"),
        to.join("graph.json"),
    )
    .unwrap();
    d.write("graphify-out/.graphify_labels.json", r#"{"0":"Invoices"}"#);
    fs::write(to.join(".gfy-123"), "left").unwrap();
    d.write("c.py", "def c():\n    pass\n");
    ok_in(d.path(), &["build", "."], &[]);
    assert!(read(to.join(".graphify_labels.json")).contains("Invoices"));
    assert!(!to.join(".gfy-123").exists());
}

#[test]
fn a_run_that_changes_no_graph_keeps_the_copy() {
    let d = built();
    d.write("graphify-out/.graphify_labels.json", LABELS);
    let old = rewrite(&d, &["build", "."], &[]);
    let to = copies(&d).remove(0);
    d.write("graphify-out/.graphify_labels.json", LABELS);
    ok_in(d.path(), &["build", "."], &[]);
    assert_eq!(read(to.join("graph.json")), old);
}

#[test]
fn a_refused_cluster_only_keeps_the_copy() {
    let d = built();
    d.write("graphify-out/.graphify_labels.json", LABELS);
    let old = rewrite(&d, &["build", "."], &[]);
    let to = copies(&d).remove(0);
    d.write(
        "small.json",
        r#"{"directed":false,"multigraph":false,"graph":{},"nodes":[],"links":[]}"#,
    );
    let r = run_in(
        d.path(),
        &["cluster-only", ".", "--graph", "small.json"],
        &[],
    );
    assert_eq!(r.code, Some(1), "{}", r.stderr);
    assert_eq!(read(to.join("graph.json")), old);
}

/// The new graph is staged under no fixed name, which a repository could hold.
#[test]
fn a_directory_at_a_staging_name_does_not_stop_the_write() {
    let d = built();
    d.write("graphify-out/.graphify_labels.json", LABELS);
    d.write("graphify-out/.graph.json.next/keep", "x");
    let old = rewrite(&d, &["build", "."], &[]);
    assert_eq!(read(copies(&d).remove(0).join("graph.json")), old);
    assert!(read(d.path().join("graphify-out/graph.json")).contains("b.py"));
    for e in fs::read_dir(d.path().join("graphify-out")).unwrap() {
        let name = e.unwrap().file_name();
        assert!(!name.to_str().unwrap().starts_with(".gfy-"), "{name:?}");
    }
}
