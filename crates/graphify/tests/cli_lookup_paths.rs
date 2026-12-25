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
    assert!(r.stderr.contains("two/a.py  id: two::a_py"), "{}", r.stderr);
    let r = go(&d, &["affected", "one::a_py"]);
    assert!(r.stdout.contains("changed (1)"), "{}{}", r.stdout, r.stderr);
    let r = go(&d, &["affected", "one/a.py"]);
    assert!(r.stdout.contains("changed (2)"), "{}{}", r.stdout, r.stderr);
    let r = go(&d, &["outline", "one/a.py"]);
    assert_eq!(r.stdout, "a.py:1  f()\n", "{}", r.stderr);
}
