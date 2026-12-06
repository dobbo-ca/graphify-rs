//! `--no-docs` and `--no-tests` (and their `.graphifyrc` defaults) for `query`, `def`,
//! `callers` and `callees` (graphify-rs-a9n.4). Markdown headings and test files flood agent
//! lookups. Neither upstream 0.9.127 nor graphify-go has these flags.

#![allow(clippy::disallowed_methods)] // no graphify-go twin

mod common;

use common::{Run, TempDir, run_in};

const APP_PY: &str = "\
def alpha():
    return gamma()


def gamma():
    return 42
";
const TEST_PY: &str = "\
def test_gamma():
    gamma()
";
// a call in a test file the graph has no edge for
const TEST_EXTRA_PY: &str = "\
def test_more():
    gamma()
";

fn fixture() -> TempDir {
    let d = TempDir::new();
    d.write("app.py", APP_PY);
    d.write("tests/test_app.py", TEST_PY);
    d.write("tests/test_extra.py", TEST_EXTRA_PY);
    d.write("README.md", "# Title\n\n## Rules\n\ntext\n");
    d.write(
        "graphify-out/graph.json",
        r#"{"directed":true,"multigraph":false,"graph":{},"nodes":[
{"id":"app","label":"app.py","file_type":"code","source_file":"app.py","source_location":"L1"},
{"id":"alpha","label":"alpha()","file_type":"code","source_file":"app.py","source_location":"L1"},
{"id":"gamma","label":"gamma()","file_type":"code","source_file":"app.py","source_location":"L5"},
{"id":"tapp","label":"test_app.py","file_type":"code","source_file":"tests/test_app.py","source_location":"L1"},
{"id":"tgamma","label":"test_gamma()","file_type":"code","source_file":"tests/test_app.py","source_location":"L1"},
{"id":"readme","label":"README.md","file_type":"document","source_file":"README.md","source_location":"L1"},
{"id":"rules","label":"Rules","file_type":"heading","source_file":"README.md","source_location":"L3"},
{"id":"trules","label":"rules_for_gamma()","file_type":"code","source_file":"tests/test_app.py","source_location":"L1"}
],"links":[
{"source":"alpha","target":"gamma","relation":"calls","confidence":"EXTRACTED","source_file":"app.py","source_location":"L2"},
{"source":"tgamma","target":"gamma","relation":"calls","confidence":"EXTRACTED","source_file":"tests/test_app.py","source_location":"L2"}
]}"#,
    );
    d
}

fn go(d: &TempDir, args: &[&str]) -> Run {
    run_in(d.path(), args, &[])
}

#[test]
fn def_finds_a_heading_unless_no_docs() {
    let d = fixture();
    assert_eq!(go(&d, &["def", "Rules"]).code, Some(0));
    let r = go(&d, &["def", "Rules", "--no-docs"]);
    assert_eq!(r.code, Some(4), "{}", r.stdout);
}

#[test]
fn def_no_tests_drops_test_files() {
    let d = fixture();
    assert_eq!(go(&d, &["def", "test_gamma"]).code, Some(0));
    assert_eq!(go(&d, &["def", "test_gamma", "--no-tests"]).code, Some(4));
    // a flag can come before the name
    assert_eq!(go(&d, &["def", "--no-tests", "test_gamma"]).code, Some(4));
}

#[test]
fn callers_no_tests_drops_test_call_sites_and_the_rg_noise_from_them() {
    let d = fixture();
    let all = go(&d, &["callers", "gamma"]);
    assert!(
        all.stdout.contains("tests/test_app.py:2  test_gamma()"),
        "{}",
        all.stdout
    );
    assert!(
        all.stdout.contains("tests/test_extra.py:2"),
        "rg miss: {}",
        all.stdout
    );
    let r = go(&d, &["callers", "gamma", "--no-tests"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(r.stdout.contains("app.py:2  alpha()"), "{}", r.stdout);
    assert!(!r.stdout.contains("tests/"), "{}", r.stdout);
    assert!(r.stdout.contains("rg agrees"), "{}", r.stdout);
}

#[test]
fn callees_no_docs_is_accepted() {
    assert_eq!(
        go(&fixture(), &["callees", "alpha", "--no-docs"]).code,
        Some(0)
    );
}

#[test]
fn query_filters_by_file_kind() {
    let d = fixture();
    assert!(go(&d, &["query", "^Rules$"]).stdout.contains("README.md"));
    let r = go(&d, &["query", "^Rules$", "--no-docs"]);
    assert_eq!((r.code, r.stdout.as_str()), (Some(4), "no matches\n"));
    // the flag may come first
    let r = go(&d, &["query", "--no-docs", "rules"]);
    assert!(!r.stdout.contains("README"), "{}", r.stdout);
    assert!(r.stdout.contains("rules_for_gamma()"), "{}", r.stdout);
    let r = go(&d, &["query", "gamma", "--no-tests"]);
    assert!(r.stdout.contains("gamma()"), "{}", r.stdout);
    assert!(!r.stdout.contains("test_gamma"), "{}", r.stdout);
}

#[test]
fn graphifyrc_sets_the_defaults_and_a_flag_turns_them_back() {
    let d = fixture();
    d.write(
        ".graphifyrc",
        "# agent defaults\n\nno-docs = true\nno-tests=true\n",
    );
    assert_eq!(go(&d, &["def", "Rules"]).code, Some(4));
    assert_eq!(go(&d, &["def", "test_gamma"]).code, Some(4));
    assert_eq!(go(&d, &["def", "Rules", "--docs"]).code, Some(0));
    assert_eq!(go(&d, &["def", "test_gamma", "--tests"]).code, Some(0));
    assert_eq!(go(&d, &["query", "^Rules$"]).code, Some(4));
    // found from a subdirectory too
    d.write("sub/keep", "");
    assert_eq!(run_in(&d.join("sub"), &["def", "Rules"], &[]).code, Some(4));
}

#[test]
fn graphifyrc_with_an_unknown_key_is_an_error() {
    let d = fixture();
    d.write(".graphifyrc", "no-doc = true\n");
    let r = go(&d, &["def", "gamma"]);
    assert_eq!(r.code, Some(1));
    assert!(r.stderr.contains(".graphifyrc"), "{}", r.stderr);
    assert!(r.stderr.contains("no-doc"), "{}", r.stderr);
}

#[test]
fn the_filter_flags_are_unknown_where_they_mean_nothing() {
    let r = go(&fixture(), &["chain", "alpha", "gamma", "--no-docs"]);
    assert_eq!(r.code, Some(1));
    assert!(r.stderr.contains("unknown flag --no-docs"), "{}", r.stderr);
}
