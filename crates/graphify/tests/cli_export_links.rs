//! #728: `export` never writes through a symbolic link that the scanned repository put in
//! `graphify-out`.
#![cfg(unix)]

mod common;

use std::os::unix::fs::symlink;

use common::{TempDir, ok_in, read, run_in};

#[test]
fn export_replaces_a_linked_file_and_refuses_a_linked_bundle() {
    let root = TempDir::new();
    let r = root.path();
    root.write("a.go", "package p\n\nfunc A() {}\n");
    ok_in(r, &["build", "."], &[]);
    let outside = TempDir::new();
    let out = root.join("graphify-out");
    for (format, name) in [
        ("graphml", "graph.graphml"),
        ("dot", "graph.dot"),
        ("csv", "graph.nodes.csv"),
        ("csv", "graph.edges.csv"),
    ] {
        outside.write(name, "mine\n");
        // `csv` writes both of its files each time
        let _ = std::fs::remove_file(out.join(name));
        symlink(outside.join(name), out.join(name)).expect("symlink");
        ok_in(r, &["export", format], &[]);
        assert_eq!(read(&outside.join(name)), "mine\n", "{name}");
        assert!(!out.join(name).is_symlink(), "{name}");
    }
    // the bundle directory, then a directory inside it
    let empty = TempDir::new();
    for link in ["okf", "okf/sub"] {
        root.write("sub/b.go", "package p\n\nfunc B() {}\n");
        ok_in(r, &["build", "."], &[]);
        let _ = std::fs::remove_dir_all(out.join("okf"));
        std::fs::create_dir_all(out.join(link).parent().expect("parent")).expect("mkdir");
        symlink(empty.path(), out.join(link)).expect("symlink");
        let run = run_in(r, &["export", "okf"], &[]);
        assert_ne!(run.code, Some(0), "{link}");
        assert!(
            run.stderr.contains("symbolic link"),
            "{link}: {}",
            run.stderr
        );
        // every directory of the bundle gets an index, so this shows a write through the link
        assert!(!empty.join("index.md").exists(), "{link}");
        if link == "okf" {
            std::fs::remove_file(out.join(link)).expect("unlink");
        }
    }
}
