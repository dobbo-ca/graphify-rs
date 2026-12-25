//! #914: where `update` and `build` write, and what they report when they do not.

mod common;

use common::{TempDir, ok_in, read, run_in, s};

#[test]
fn graphify_out_naming_the_project_or_a_parent_falls_back() {
    for out in [".", "..", "./", "sub/..", " "] {
        let dir = TempDir::new();
        dir.write("p/a.py", "def f():\n    pass\n");
        dir.write("p/GRAPH_REPORT.md", "my report\n");
        let p = dir.join("p");
        let r = ok_in(&p, &["update", "."], &[("GRAPHIFY_OUT", out)]);
        assert!(p.join("graphify-out/graph.json").is_file(), "{out:?}");
        assert_eq!(read(&p.join("GRAPH_REPORT.md")), "my report\n", "{out:?}");
        let warned = r.stderr.matches("using 'graphify-out' instead").count();
        assert_eq!(warned, usize::from(out != " "), "{out:?}: {}", r.stderr);
    }
}

#[test]
fn refused_write_exits_1() {
    let dir = TempDir::new();
    dir.write("a.py", "def f():\n    pass\n");
    ok_in(dir.path(), &["update", "."], &[]);
    let conflict = "<<<<<<< HEAD\n{}\n=======\n";
    dir.write("graphify-out/graph.json", conflict);
    dir.write("a.py", "def f():\n    pass\ndef g():\n    pass\n");
    for cmd in ["update", "build"] {
        let r = run_in(dir.path(), &[cmd, "."], &[]);
        assert_eq!(r.code, Some(1), "{cmd}: {}", r.stderr);
        assert_eq!(r.stdout, "", "{cmd}");
        assert!(r.stderr.contains("graph.json not written"), "{}", r.stderr);
        assert_eq!(read(&dir.join("graphify-out/graph.json")), conflict);
    }
}

#[test]
fn manifest_that_stops_declaring_a_package_does_not_freeze_the_graph() {
    let dir = TempDir::new();
    let package = "[package]\nname = \"cr\"\nversion = \"0.1.0\"\n[dependencies]\nserde = \"1\"\n";
    dir.write("Cargo.toml", package);
    dir.write("src/lib.rs", "pub fn old_api(){}\n");
    dir.write("src/m.rs", "pub fn m(){}\n");
    ok_in(dir.path(), &["update", "."], &[]);
    // A manifest that does not parse keeps its nodes.
    dir.write("Cargo.toml", "[[[\n");
    assert_eq!(run_in(dir.path(), &["update", "."], &[]).code, Some(1));
    dir.write("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n");
    std::fs::remove_file(dir.join("src/m.rs")).expect("remove m.rs");
    ok_in(dir.path(), &["update", "."], &[]);
    let graph = read(&dir.join("graphify-out/graph.json"));
    assert!(!graph.contains("pkg_serde"), "{graph}");
}

#[test]
fn update_empties_the_graph_of_an_emptied_tree() {
    let dir = TempDir::new();
    dir.write("a.py", "def f():\n    pass\n");
    // Neither a first build nor a first update of an empty tree succeeds.
    let empty = TempDir::new();
    assert_eq!(run_in(empty.path(), &["update", "."], &[]).code, Some(1));
    ok_in(dir.path(), &["update", "."], &[]);
    std::fs::remove_file(dir.join("a.py")).expect("remove a.py");
    let r = ok_in(dir.path(), &["update", "."], &[]);
    assert!(r.stdout.contains("0 nodes"), "{}", r.stdout);
    assert!(!read(&dir.join("graphify-out/graph.json")).contains("a.py"));
    ok_in(dir.path(), &["update", "."], &[]);
}

#[test]
fn mistyped_path_does_not_update_the_enclosing_graph() {
    let dir = TempDir::new();
    dir.write("src/a.py", "def f():\n    pass\n");
    ok_in(dir.path(), &["update", "."], &[]);
    for cmd in ["update", "watch"] {
        let r = run_in(dir.path(), &[cmd, "src/typo"], &[]);
        assert_eq!(r.code, Some(1), "{cmd}: {}", r.stdout);
        assert_eq!(r.stderr, "error: path not found: src/typo\n", "{cmd}");
    }
    ok_in(dir.path(), &["update", "src/a.py"], &[]);
}

#[test]
fn validate_section_and_cycles_do_not_skip_arguments() {
    let dir = TempDir::new();
    dir.write("a.py", "def f():\n    pass\n");
    ok_in(dir.path(), &["update", "."], &[]);
    let bad = dir.write(
        "graphify-out/bad.json",
        r#"{"nodes":[{"id":"a","label":"a"}],"links":[{"source":"a","target":"ghost","relation":"calls"}]}"#,
    );
    for args in [
        &["validate", s(&bad)][..],
        &["validate", "--graph", s(&bad)],
        &["validate", "/nonexistent.json"],
        &["validate", "--nope"],
        &["section", "x", "--ref", "v1"],
        &["cycles", "--ref=v1"],
    ] {
        let r = run_in(dir.path(), args, &[]);
        assert_eq!(r.code, Some(1), "{args:?}: {}", r.stdout);
    }
}

#[test]
fn source_text_of_the_default_graph_and_of_an_outside_one() {
    let dir = TempDir::new();
    dir.write("a/a.py", "def f():\n    pass\n");
    std::fs::create_dir(dir.join("b")).expect("mkdir b");
    let a = dir.join("a");
    let env = &[("GRAPHIFY_OUT", "out")];
    ok_in(&a, &["update", "."], env);
    let graph = a.join("out/graph.json");
    // Read from another directory: the absolute marker is the root.
    let r = ok_in(&dir.join("b"), &["def", "f", "--graph", s(&graph)], &[]);
    assert!(r.stdout.contains("def f():"), "{}", r.stdout);
    // The default graph spelled another way, with a marker of another machine.
    dir.write("a/out/.graphify_root", "/ci/build");
    let r = ok_in(&a, &["def", "f", "--graph", s(&graph)], env);
    assert!(r.stdout.contains("def f():"), "{}", r.stdout);
}

#[test]
fn outside_graph_reads_no_source_above_it() {
    let dir = TempDir::new();
    dir.write("a.py", "def unrelated():\n    pass\n");
    dir.write(
        "out/merged.json",
        r#"{"nodes":[{"id":"f","label":"f()","file_type":"code","source_file":"a.py","source_location":"L1"}],"links":[]}"#,
    );
    let r = ok_in(dir.path(), &["def", "f", "--graph", "out/merged.json"], &[]);
    assert!(!r.stdout.contains("unrelated"), "{}", r.stdout);
}
