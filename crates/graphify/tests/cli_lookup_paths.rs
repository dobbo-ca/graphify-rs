//! #913: `affected`, `importers`, `outline`, `section` and the call lookups on file arguments,
//! node ids, repeated calls and merged graphs.

mod common;

use common::{COMMIT, Run, TempDir, git, run_in};

fn built() -> TempDir {
    let d = TempDir::new();
    d.write(
        "src/store.py",
        "def run():\n    return 1\n\ndef parser():\n    run()\n    x = 1\n    run()\n",
    );
    d.write("src/config.py", "def cfg():\n    return 1\n");
    d.write("src/use.py", "from src.config import cfg\n");
    d.write("src/config.ts", "export function t() { return 1 }\n");
    d.write("src/use.ts", "import { t } from './config'\n");
    d.write(
        "tests/test_store.py",
        "from src.store import run\n\ndef test_run():\n    run()\n    run()\n",
    );
    let r = run_in(d.path(), &["build", "."], &[]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    d
}

fn go(d: &TempDir, args: &[&str]) -> Run {
    run_in(d.path(), args, &[])
}

#[test]
fn a_name_that_is_also_a_directory_is_a_symbol() {
    let d = built();
    d.write("parser/x", "");
    let r = go(&d, &["affected", "parser"]);
    assert!(r.stdout.contains("parser()"), "{}{}", r.stdout, r.stderr);
}

#[test]
fn affected_maps_cwd_paths_and_fails_on_a_mistyped_one() {
    let d = built();
    let sub = d.path().join("src");
    let r = run_in(&sub, &["affected", "../src/store.py"], &[]);
    assert!(r.stdout.contains("run()"), "{}{}", r.stdout, r.stderr);
    let r = go(&d, &["affected", "src/stroe.py"]);
    assert_eq!(r.code, Some(4), "{}{}", r.stdout, r.stderr);
}

#[test]
fn bare_affected_below_the_git_top_sees_the_change() {
    let d = TempDir::new();
    d.write("svc/src/m.py", "def f():\n    return 1\n");
    let svc = d.path().join("svc");
    assert_eq!(run_in(&svc, &["build", "."], &[]).code, Some(0));
    git(d.path(), &["init", "-q"]);
    git(d.path(), &["add", "svc/src"]);
    git(d.path(), &[&COMMIT[..], &["-m", "x"]].concat());
    d.write("svc/src/m.py", "def f():\n    return 2\n");
    let r = run_in(&svc, &["affected"], &[]);
    assert!(r.stdout.contains("f()"), "{}{}", r.stdout, r.stderr);
}

/// git C-quotes such a name unless told not to (`core.quotePath`).
#[test]
fn bare_affected_sees_a_changed_file_with_a_non_ascii_name() {
    let d = TempDir::new();
    d.write("café.py", "def f():\n    return 1\n");
    assert_eq!(go(&d, &["build", "."]).code, Some(0));
    git(d.path(), &["init", "-q"]);
    git(d.path(), &["add", "café.py"]);
    git(d.path(), &[&COMMIT[..], &["-m", "x"]].concat());
    d.write("café.py", "def f():\n    return 2\n");
    let r = go(&d, &["affected"]);
    assert!(r.stdout.contains("f()"), "{}{}", r.stdout, r.stderr);
}

/// `git diff --name-only | graphify affected -`: git C-quotes the name.
#[test]
fn affected_from_stdin_reads_a_c_quoted_name() {
    let d = TempDir::new();
    d.write("café.py", "def f():\n    return 1\n");
    assert_eq!(go(&d, &["build", "."]).code, Some(0));
    d.write("list", "\"caf\\303\\251.py\"\n");
    let out = common::graphify(&["affected", "-"])
        .current_dir(d.path())
        .stdin(std::fs::File::open(d.join("list")).unwrap())
        .output()
        .unwrap();
    let out = String::from_utf8(out.stdout).unwrap();
    assert!(out.contains("f()"), "{out}");
}

#[test]
fn affected_takes_a_node_id() {
    let d = built();
    let r = go(&d, &["affected", "src_store_py_run"]);
    assert!(r.stdout.contains("parser()"), "{}{}", r.stdout, r.stderr);
}

#[test]
fn every_python_call_line_is_listed() {
    let d = built();
    let r = go(&d, &["callees", "parser"]);
    assert!(r.stdout.contains("src/store.py:5  run()"), "{}", r.stdout);
    assert!(r.stdout.contains("src/store.py:7  run()"), "{}", r.stdout);
    let r = go(&d, &["tests", "run"]);
    assert!(
        r.stdout.contains("test_store.py:4") && r.stdout.contains("test_store.py:5"),
        "{}",
        r.stdout
    );
    // An update that rebuilds only another file keeps the lines.
    d.write("src/config.py", "def cfg():\n    return 2\n");
    assert_eq!(go(&d, &["update", "."]).code, Some(0));
    let r = go(&d, &["callees", "parser"]);
    assert!(r.stdout.contains("src/store.py:7"), "{}", r.stdout);
}

#[test]
fn importers_of_a_file_leaves_out_the_same_stem() {
    let d = built();
    let r = go(&d, &["importers", "config.py"]);
    assert_eq!(r.stdout, "src/use.py:1\n", "{}", r.stderr);
    assert_eq!(go(&d, &["importers", "config.rs"]).code, Some(4));
}

#[test]
fn absolute_paths_name_the_file() {
    let d = built();
    d.write("lib/src/store.py", "def other():\n    return 1\n");
    assert_eq!(go(&d, &["build", "."]).code, Some(0));
    let file = d.path().join("src/store.py");
    let file = file.to_str().unwrap();
    let r = go(&d, &["outline", file]);
    assert!(r.stdout.contains("src/store.py:1  run()"), "{}", r.stderr);
    assert!(!r.stdout.contains("lib/"), "{}", r.stdout);
    let r = go(&d, &["def", &format!("{file}:run")]);
    assert!(r.stdout.starts_with("src/store.py:1"), "{}", r.stderr);
    assert_eq!(go(&d, &["outline", "/nowhere/src/store.py"]).code, Some(4));
}

#[test]
fn a_merged_graph_keeps_its_repos_apart() {
    let d = TempDir::new();
    let node = |repo: &str, id: &str, label: &str, file: &str, kind: &str| {
        format!(
            r#"{{"id":"{repo}::{id}","label":"{label}","file_type":"{kind}","source_file":"{file}","source_location":"L1","repo":"{repo}"}}"#
        )
    };
    let nodes: Vec<String> = ["one", "two"]
        .iter()
        .flat_map(|r| {
            [
                node(r, "a_py", "a.py", "a.py", "code"),
                node(r, "a_py_f", "f()", "a.py", "code"),
                node(r, "readme_setup", "Setup", "README.md", "heading"),
            ]
        })
        .collect();
    d.write(
        "graphify-out/graph.json",
        &format!(r#"{{"nodes":[{}],"links":[]}}"#, nodes.join(",")),
    );
    d.write("README.md", "# Setup\n");
    let r = go(&d, &["section", "one::readme_setup"]);
    assert!(r.stderr.contains("merged multi-repo"), "{}", r.stderr);
    let r = go(&d, &["affected", "a.py"]);
    assert_eq!(r.code, Some(3), "{}{}", r.stdout, r.stderr);
    assert!(r.stderr.contains("  two/a.py\n"), "{}", r.stderr);
    assert!(!r.stderr.contains("id:"), "{}", r.stderr);
    let r = go(&d, &["affected", "one::a_py"]);
    assert!(r.stdout.contains("changed (1)"), "{}{}", r.stdout, r.stderr);
    let r = go(&d, &["affected", "one/a.py"]);
    assert!(r.stdout.contains("changed (2)"), "{}{}", r.stdout, r.stderr);
    let r = go(&d, &["outline", "one/a.py"]);
    assert_eq!(r.stdout, "a.py:1  f()\n", "{}", r.stderr);
}

/// A merged graph of repos `one` and `two`: `run()` in `src/a.py`, and a C++ member declared in
/// `c.h` and folded from `c.cpp` in `one`.
fn merged() -> TempDir {
    let d = TempDir::new();
    let run = |repo: &str| {
        format!(
            r#"{{"id":"{repo}::run","label":"run()","file_type":"code","source_file":"src/a.py","source_location":"L1","repo":"{repo}"}}"#
        )
    };
    let go_member = r#"{"id":"one::go","label":"C.go()","file_type":"code","source_file":"c.h","source_location":"L1","repo":"one","attributes":{"definition_file":"c.cpp","definition_location":"L1"}}"#;
    d.write(
        "graphify-out/graph.json",
        &format!(
            r#"{{"nodes":[{},{},{go_member}],"links":[]}}"#,
            run("one"),
            run("two")
        ),
    );
    d.write("src/a.py", "def run():\n    return 'local'\n");
    d
}

#[test]
fn a_repo_path_names_a_folded_definition() {
    let d = merged();
    let r = go(&d, &["affected", "one/c.cpp"]);
    assert!(r.stdout.contains("C.go()"), "{}{}", r.stdout, r.stderr);
}

#[test]
fn a_merged_node_never_shows_the_local_source() {
    let d = merged();
    let r = go(&d, &["show", "two/src/a.py:run"]);
    assert_eq!(r.code, Some(4), "{}{}", r.stdout, r.stderr);
    assert!(r.stderr.contains("merged multi-repo"), "{}", r.stderr);
    let r = go(&d, &["def", "run"]);
    assert_eq!(r.stdout, "one/src/a.py:1\ntwo/src/a.py:1\n", "{}", r.stderr);
    let r = go(&d, &["callees", "run"]);
    assert!(r.stderr.contains("  two/src/a.py:1\n"), "{}", r.stderr);
}

#[test]
fn importers_of_a_module_with_a_symbol_of_its_name() {
    let d = built();
    d.write("src/settings.py", "class store:\n    pass\n");
    d.write("src/use2.py", "from src.store import run\n");
    assert_eq!(go(&d, &["build", "."]).code, Some(0));
    let r = go(&d, &["importers", "store"]);
    assert!(
        r.stdout.contains("src/use2.py:1"),
        "{}{}",
        r.stdout,
        r.stderr
    );
}

#[test]
fn a_dot_path_is_the_working_directorys_file() {
    let d = built();
    d.write("app.py", "def root_fn():\n    return 1\n");
    d.write("src/app.py", "def inner_fn():\n    return 1\n");
    assert_eq!(go(&d, &["build", "."]).code, Some(0));
    let sub = d.path().join("src");
    let r = run_in(&sub, &["affected", "./app.py"], &[]);
    assert!(r.stdout.contains("inner_fn()"), "{}{}", r.stdout, r.stderr);
    assert!(!r.stdout.contains("root_fn()"), "{}", r.stdout);
}

#[test]
fn a_mistyped_file_beside_a_good_one_is_reported() {
    let d = built();
    let r = go(&d, &["affected", "src/config.py", "src/tpyo.py"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(r.stderr.contains("not found: src/tpyo.py"), "{}", r.stderr);
}

#[test]
fn a_symbol_wins_over_the_id_of_an_import_stub() {
    let d = built();
    d.write("src/imp.py", "import parser\n");
    assert_eq!(go(&d, &["build", "."]).code, Some(0));
    let r = go(&d, &["affected", "parser"]);
    assert!(r.stdout.contains("parser()"), "{}{}", r.stdout, r.stderr);
}
