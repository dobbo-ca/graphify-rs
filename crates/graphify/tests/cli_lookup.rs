//! Terse `file:line` lookups (`def`, `callers`, `callees`, `chain`, `importers`, `tests`,
//! `outline`): a port of upstream graphify v0.9.127 `tests/test_terse_commands.py`
//! (graphify-rs-a9n.1, graphify-rs-a9n.2), plus the cases for the two upstream flaws we fix:
//! `FILE:NAME` matches the full relative path, and the `callers` rg cross-check is quiet.
//! graphify-go has no such commands, so there is no Go golden.

#![allow(clippy::disallowed_methods)] // no graphify-go twin: Go string semantics buy nothing

mod common;

use common::{Run, TempDir, run_in};

// Line numbers below MUST match the node source_locations in `nodes()`.
const APP_PY: &str = "\
# app module



def alpha():
    return beta()
    # prose about alpha


def beta():
    return gamma()



def gamma():
    return 42



class Widget:

    def run(self):
        return gamma()
";

const OTHER_PY: &str = "\
import app
from app import beta
def alpha():
    return 1
";

// helper.py calls beta() at L4: the fixture graph has NO edge for it, so the rg cross-check
// must flag it.
const HELPER_PY: &str = "\
from app import beta
import app
def use():
    return beta()
";

const TEST_APP_PY: &str = "\
import app



def test_beta():
    app.gamma()
    app.beta()
";

fn node(id: &str, label: &str, file: &str, loc: &str, ft: &str) -> String {
    format!(
        r#"{{"id":"{id}","label":"{label}","file_type":"{ft}","source_file":"{file}","source_location":"{loc}"}}"#
    )
}

fn link(src: &str, tgt: &str, rel: &str, file: &str, loc: &str) -> String {
    format!(
        r#"{{"source":"{src}","target":"{tgt}","relation":"{rel}","confidence":"EXTRACTED","source_file":"{file}","source_location":"{loc}"}}"#
    )
}

fn nodes() -> Vec<String> {
    vec![
        node("app", "app.py", "app.py", "L1", "code"),
        node("app_alpha", "alpha()", "app.py", "L5", "code"),
        node("app_beta", "beta()", "app.py", "L10", "code"),
        node("app_gamma", "gamma()", "app.py", "L15", "code"),
        node("app_widget", "Widget", "app.py", "L20", "code"),
        node("app_widget_run", ".run()", "app.py", "L22", "code"),
        // a prose node sharing app.py: never a symbol
        node(
            "app_rationale",
            "Some prose about the alpha helper",
            "app.py",
            "L7",
            "rationale",
        ),
        node("other", "other.py", "other.py", "L1", "code"),
        node("other_alpha", "alpha()", "other.py", "L3", "code"),
        node("helper", "helper.py", "helper.py", "L1", "code"),
        node(
            "tests_test_app",
            "test_app.py",
            "tests/test_app.py",
            "L1",
            "code",
        ),
        node(
            "tests_test_beta",
            "test_beta()",
            "tests/test_app.py",
            "L5",
            "code",
        ),
    ]
}

fn links() -> Vec<String> {
    vec![
        link("app_alpha", "app_beta", "calls", "app.py", "L6"),
        link("app_beta", "app_gamma", "calls", "app.py", "L11"),
        link("app_widget_run", "app_gamma", "calls", "app.py", "L23"),
        link(
            "tests_test_beta",
            "app_gamma",
            "calls",
            "tests/test_app.py",
            "L6",
        ),
        link(
            "tests_test_beta",
            "app_beta",
            "calls",
            "tests/test_app.py",
            "L7",
        ),
        link("app_widget", "app_widget_run", "method", "app.py", "L22"),
        link("app", "app_alpha", "contains", "app.py", "L5"),
        link("app", "app_beta", "contains", "app.py", "L10"),
        link("app", "app_gamma", "contains", "app.py", "L15"),
        link("app", "app_widget", "contains", "app.py", "L20"),
        link("other", "app", "imports", "other.py", "L1"),
        link("helper", "app", "imports_from", "helper.py", "L1"),
    ]
}

fn write_graph(dir: &TempDir, nodes: &[String], links: &[String]) {
    dir.write(
        "graphify-out/graph.json",
        &format!(
            r#"{{"directed":true,"multigraph":false,"graph":{{}},"nodes":[{}],"links":[{}]}}"#,
            nodes.join(","),
            links.join(",")
        ),
    );
}

fn fixture() -> TempDir {
    let d = TempDir::new();
    d.write("app.py", APP_PY);
    d.write("other.py", OTHER_PY);
    d.write("helper.py", HELPER_PY);
    d.write("tests/test_app.py", TEST_APP_PY);
    write_graph(&d, &nodes(), &links());
    d
}

fn go(d: &TempDir, args: &[&str]) -> Run {
    run_in(d.path(), args, &[])
}

// ---------------------------------------------------------------- def

#[test]
fn def_single() {
    let r = go(&fixture(), &["def", "gamma"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert_eq!(r.stdout.trim(), "app.py:15  def gamma():");
}

#[test]
fn def_lists_all_when_ambiguous() {
    let r = go(&fixture(), &["def", "alpha"]);
    assert_eq!(r.code, Some(0));
    assert_eq!(
        r.stdout.lines().collect::<Vec<_>>(),
        ["app.py:5  def alpha():", "other.py:3  def alpha():"]
    );
}

#[test]
fn def_file_qualifier() {
    let r = go(&fixture(), &["def", "other.py:alpha"]);
    assert_eq!(r.code, Some(0));
    assert_eq!(r.stdout.trim(), "other.py:3  def alpha():");
}

#[test]
fn def_class_method() {
    // The method label is ".run()": the class comes from the `method` edge.
    let r = go(&fixture(), &["def", "Widget.run"]);
    assert_eq!(r.code, Some(0));
    assert_eq!(r.stdout.trim(), "app.py:22  def run(self):");
}

#[test]
fn def_not_found_exits_4_and_hints_outline() {
    let r = go(&fixture(), &["def", "does_not_exist"]);
    assert_eq!(r.code, Some(4));
    assert!(r.stderr.contains("not found"), "{}", r.stderr);
    assert!(r.stderr.contains("outline"), "{}", r.stderr);
}

#[test]
fn prose_node_is_not_a_definition() {
    assert_eq!(go(&fixture(), &["def", "Some"]).code, Some(4));
}

#[test]
fn file_qualifier_is_the_full_relative_path_not_the_basename() {
    // Upstream matches the basename, so `a/util.py:run` also finds b/util.py:run.
    let d = TempDir::new();
    d.write("a/util.py", "def run():\n    pass\n");
    d.write("b/util.py", "def run():\n    pass\n");
    write_graph(
        &d,
        &[
            node("a_run", "run()", "a/util.py", "L1", "code"),
            node("b_run", "run()", "b/util.py", "L1", "code"),
        ],
        &[],
    );
    let r = go(&d, &["def", "a/util.py:run"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert_eq!(r.stdout.trim(), "a/util.py:1  def run():");
    // a bare basename still reaches both, so the answer is honest about the tie
    let r = go(&d, &["def", "util.py:run"]);
    assert_eq!(r.stdout.lines().count(), 2, "{}", r.stdout);
    // a different directory with the same basename matches nothing
    assert_eq!(go(&d, &["def", "c/util.py:run"]).code, Some(4));
}

#[test]
fn external_node_without_a_file_is_not_a_definition() {
    let d = fixture();
    let mut ns = nodes();
    ns.push(node("ext_gamma", "gamma()", "", "", "code"));
    write_graph(&d, &ns, &links());
    let r = go(&d, &["def", "gamma"]);
    assert_eq!(r.stdout.trim(), "app.py:15  def gamma():", "{}", r.stdout);
}

#[test]
fn unknown_flag_is_an_error() {
    let r = go(&fixture(), &["def", "gamma", "--bogus"]);
    assert_eq!(r.code, Some(1));
    assert!(r.stderr.contains("unknown flag --bogus"), "{}", r.stderr);
}

// ------------------------------------------------------------ callers

#[test]
fn callers_lists_graph_sites() {
    let r = go(&fixture(), &["callers", "gamma"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(r.stdout.contains("app.py:11  beta()"), "{}", r.stdout);
    assert!(r.stdout.contains("app.py:23  .run()"), "{}", r.stdout);
    assert!(
        r.stdout.contains("tests/test_app.py:6  test_beta()"),
        "{}",
        r.stdout
    );
}

#[test]
fn callers_ambiguous_exits_3_and_lists_candidates() {
    let r = go(&fixture(), &["callers", "alpha"]);
    assert_eq!(r.code, Some(3));
    assert!(r.stderr.contains("ambiguous"), "{}", r.stderr);
    assert!(r.stderr.contains("app.py:5") && r.stderr.contains("other.py:3"));
}

#[test]
fn callers_rg_agrees_when_the_graph_covers_every_call_line() {
    if !common::rg_usable("callers_rg_agrees_when_the_graph_covers_every_call_line") {
        return;
    }
    let r = go(&fixture(), &["callers", "gamma"]);
    assert!(r.stdout.contains("rg agrees"), "{}", r.stdout);
    assert!(!r.stdout.contains("no edge for"), "{}", r.stdout);
}

#[test]
fn callers_rg_flags_a_call_line_the_graph_has_no_edge_for() {
    if !common::rg_usable("callers_rg_flags_a_call_line_the_graph_has_no_edge_for") {
        return;
    }
    let r = go(&fixture(), &["callers", "beta"]);
    assert_eq!(r.code, Some(0));
    assert!(r.stdout.contains("app.py:6  alpha()"), "{}", r.stdout);
    let (_, miss) = r
        .stdout
        .split_once("rg found 1 call line(s) the graph has no edge for")
        .unwrap_or_else(|| panic!("no miss notice in {}", r.stdout));
    assert!(miss.contains("helper.py:4"), "{miss}");
    assert!(!miss.contains("app.py:10"), "the def line: {miss}");
    assert!(!miss.contains("app.py:6"), "a graph site: {miss}");
    assert!(
        !miss.contains("tests/test_app.py:7"),
        "a graph site: {miss}"
    );
}

#[test]
fn callers_rg_check_ignores_comments_other_languages_and_other_targets_edges() {
    if !common::rg_usable(
        "callers_rg_check_ignores_comments_other_languages_and_other_targets_edges",
    ) {
        return;
    }
    // helper.py:4 stays the one real miss; every line below is noise upstream reports.
    let d = fixture();
    d.write("notes.js", "beta();\n");
    d.write("c.py", "# beta() is called later\nx = 1\n");
    // a call the graph resolved to a different `beta`
    d.write("d.py", "def f(o):\n    return o.beta()\n");
    write_graph(
        &d,
        &[
            nodes(),
            vec![
                node("d", "d.py", "d.py", "L1", "code"),
                node("d_f", "f()", "d.py", "L1", "code"),
                node("d_beta", ".beta()", "d.py", "L9", "code"),
            ],
        ]
        .concat(),
        &[links(), vec![link("d_f", "d_beta", "calls", "d.py", "L2")]].concat(),
    );
    let r = go(&d, &["callers", "app.py:beta"]);
    assert!(
        r.stdout.contains("rg found 1 call line(s)"),
        "want exactly the helper.py miss: {}",
        r.stdout
    );
    assert!(r.stdout.contains("helper.py:4"));
    for noise in ["notes.js", "c.py", "d.py:2"] {
        let (_, tail) = r.stdout.split_once("no edge for").unwrap();
        assert!(!tail.contains(noise), "{noise} reported: {}", r.stdout);
    }
}

#[test]
fn callers_without_rg_says_the_check_was_skipped() {
    let d = fixture();
    let r = run_in(d.path(), &["callers", "gamma"], &[("PATH", "/nonexistent")]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(r.stdout.contains("rg cross-check skipped"), "{}", r.stdout);
    assert!(r.stdout.contains("app.py:11  beta()"));
}

#[test]
fn callers_depth_indents_callers_of_callers() {
    let r = go(&fixture(), &["callers", "gamma", "--depth", "2"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    let lines: Vec<&str> = r.stdout.lines().collect();
    assert!(lines.contains(&"app.py:11  beta()"), "{lines:?}");
    // alpha calls beta: indented under beta's line
    let i = lines
        .iter()
        .position(|l| *l == "app.py:11  beta()")
        .unwrap();
    assert_eq!(lines[i + 1], "  app.py:6  alpha()", "{lines:?}");
}

#[test]
fn callers_depth_must_be_a_positive_integer() {
    for bad in ["0", "x"] {
        let r = go(&fixture(), &["callers", "gamma", "--depth", bad]);
        assert_eq!(r.code, Some(1), "--depth {bad}");
        assert!(r.stderr.contains("--depth"), "{}", r.stderr);
    }
}

// ------------------------------------------------------------ callees

#[test]
fn callees() {
    let r = go(&fixture(), &["callees", "beta"]);
    assert_eq!(r.code, Some(0));
    assert_eq!(r.stdout.trim(), "app.py:11  gamma()");
}

#[test]
fn callees_class_method() {
    let r = go(&fixture(), &["callees", "Widget.run"]);
    assert!(r.stdout.contains("app.py:23  gamma()"), "{}", r.stdout);
}

#[test]
fn callees_none() {
    let r = go(&fixture(), &["callees", "gamma"]);
    assert_eq!(r.code, Some(0));
    assert!(r.stdout.contains("no callees recorded"), "{}", r.stdout);
}

// -------------------------------------------------------------- chain

#[test]
fn chain() {
    let r = go(&fixture(), &["chain", "alpha", "gamma"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    let lines: Vec<&str> = r.stdout.lines().collect();
    assert_eq!(lines[0], "app.py:6  alpha() -> beta()  return beta()");
    assert_eq!(lines[1], "app.py:11  beta() -> gamma()  return gamma()");
}

#[test]
fn chain_no_path() {
    let r = go(&fixture(), &["chain", "gamma", "alpha"]);
    assert_eq!(r.code, Some(0));
    assert!(r.stdout.contains("no call path"), "{}", r.stdout);
}

/// Upstream `_recursive_graph` (0.9.129 #5948): fact calls itself, f and g call each other, h
/// calls f.
#[test]
fn chain_back_to_a_recursive_start() {
    let d = TempDir::new();
    let n = |id: &str, loc: &str| node(id, &format!("{id}()"), "m.py", loc, "code");
    write_graph(
        &d,
        &[n("fact", "L1"), n("f", "L5"), n("g", "L9"), n("h", "L13")],
        &[
            link("fact", "fact", "calls", "m.py", "L2"),
            link("f", "g", "calls", "m.py", "L6"),
            link("g", "f", "calls", "m.py", "L10"),
            link("h", "f", "calls", "m.py", "L14"),
        ],
    );
    for (from, to, want) in [
        ("fact", "fact", "m.py:2  fact() -> fact()\n"),
        ("f", "f", "m.py:6  f() -> g()\nm.py:10  g() -> f()\n"),
        ("g", "g", "m.py:10  g() -> f()\nm.py:6  f() -> g()\n"),
        ("h", "g", "m.py:14  h() -> f()\nm.py:6  f() -> g()\n"),
        ("h", "h", "no call path from 'h' to 'h'\n"),
    ] {
        let r = go(&d, &["chain", from, to]);
        assert_eq!((r.code, r.stdout.as_str()), (Some(0), want), "{from} {to}");
    }
}

// ---------------------------------------------------------- importers

#[test]
fn importers_by_file() {
    let r = go(&fixture(), &["importers", "app.py"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(r.stdout.contains("other.py:1"), "{}", r.stdout);
    assert!(r.stdout.contains("helper.py:1"), "{}", r.stdout);
}

#[test]
fn importers_by_module_name() {
    let r = go(&fixture(), &["importers", "app"]);
    assert!(r.stdout.contains("other.py:1"), "{}", r.stdout);
}

#[test]
fn importers_unknown_exits_4() {
    assert_eq!(go(&fixture(), &["importers", "nope.py"]).code, Some(4));
}

// -------------------------------------------------------------- tests

#[test]
fn tests_command() {
    let r = go(&fixture(), &["tests", "beta"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(
        r.stdout.contains("tests/test_app.py:7  test_beta()"),
        "{}",
        r.stdout
    );
    assert!(
        !r.stdout.contains("app.py:6"),
        "a non-test caller: {}",
        r.stdout
    );
}

#[test]
fn tests_none() {
    let r = go(&fixture(), &["tests", "app.py:alpha"]);
    assert_eq!(r.code, Some(0));
    assert!(r.stdout.contains("no tests found"), "{}", r.stdout);
}

/// Upstream `test_tests_ambiguous_fails_closed` (0.9.129 #5943).
#[test]
fn tests_ambiguous_fails_closed() {
    let r = go(&fixture(), &["tests", "alpha"]);
    assert_eq!((r.code, r.stdout.as_str()), (Some(3), ""));
    assert!(
        r.stderr.contains("ambiguous")
            && r.stderr.contains("app.py:5")
            && r.stderr.contains("other.py:3"),
        "{}",
        r.stderr
    );
}

/// Upstream `test_tests_command_members.py` (0.9.132 #6183): calls to a type's members count, also
/// those of a nested type; a production caller does not, and a file is not expanded.
#[test]
fn tests_count_calls_to_members() {
    let d = TempDir::new();
    let nodes = [
        node("file", "Report.kt", "src/Report.kt", "L1", "code"),
        node("sr", "Report", "src/Report.kt", "L51", "code"),
        node("sr_inner", "Report.Winner", "src/Report.kt", "L55", "code"),
        node("sr_mark", ".mark()", "src/Report.kt", "L58", "code"),
        node("sr_render", ".render()", "src/Report.kt", "L63", "code"),
        node("idle", "Idle", "src/Report.kt", "L70", "code"),
        node("ns", "pkg", "src/pkg.kt", "L1", "code"),
        node("t1", "test_mark()", "tests/ReportTest.kt", "L40", "code"),
        node("t2", "test_render()", "tests/ReportTest.kt", "L50", "code"),
        node("vm", "build()", "app/Vm.kt", "L539", "code"),
    ];
    let links = [
        link("ns", "file", "contains", "src/pkg.kt", "L1"),
        link("file", "sr", "contains", "src/Report.kt", "L51"),
        link("file", "idle", "contains", "src/Report.kt", "L70"),
        link("sr", "sr_inner", "contains", "src/Report.kt", "L55"),
        link("sr_inner", "sr_mark", "method", "src/Report.kt", "L58"),
        link("sr", "sr_render", "method", "src/Report.kt", "L63"),
        link("t1", "sr_mark", "calls", "tests/ReportTest.kt", "L44"),
        link("t2", "sr_render", "calls", "tests/ReportTest.kt", "L54"),
        link("vm", "sr_render", "calls", "app/Vm.kt", "L539"),
    ];
    write_graph(&d, &nodes, &links);
    let r = go(&d, &["tests", "Report"]);
    assert_eq!(
        (r.code, r.stdout.as_str()),
        (
            Some(0),
            "tests/ReportTest.kt:44  test_mark()\ntests/ReportTest.kt:54  test_render()\n"
        ),
        "{}",
        r.stderr
    );
    for name in ["Idle", "pkg"] {
        let r = go(&d, &["tests", name]);
        assert!(r.stdout.contains("no tests found"), "{name}: {}", r.stdout);
    }
}

/// A getter beside the field it reads (D-023): nothing calls a field, so it makes no tie.
#[test]
fn tests_getter_beside_its_field() {
    let d = TempDir::new();
    d.write("Cargo.toml", "[package]\nname = \"r\"\n");
    d.write("src/lib.rs", "pub mod ring;\n");
    d.write(
        "src/ring.rs",
        "pub struct Ring { len: usize }\nimpl Ring {\n    pub fn len(&self) -> usize { self.len }\n}\n",
    );
    d.write(
        "tests/ring_test.rs",
        "use r::ring::Ring;\nfn t_param(r: &Ring) { let _n = r.len(); }\nfn t_ufcs(r: &Ring) { Ring::len(r); }\n",
    );
    let b = run_in(d.path(), &["build", "."], &[]);
    assert_eq!(b.code, Some(0), "{}", b.stderr);
    for name in ["Ring.len", "len", "len()", "ring.rs:len"] {
        let r = go(&d, &["tests", name]);
        assert_eq!(
            (r.code, r.stdout.as_str()),
            (
                Some(0),
                "tests/ring_test.rs:2  t_param()\ntests/ring_test.rs:3  t_ufcs()\n"
            ),
            "{name}: {}",
            r.stderr
        );
    }
}

/// A C++ class and its in-class constructor declaration (D-051) are one name; a second class of
/// that name is still a tie.
#[test]
fn tests_class_beside_its_constructor() {
    let d = TempDir::new();
    d.write(
        "src/node.h",
        "class Node {\n public:\n  Node();\n  Node(int d);\n  int depth();\n};\n",
    );
    d.write(
        "src/node.cpp",
        "#include \"node.h\"\nint Node::depth() { return 1; }\n",
    );
    d.write(
        "tests/node_test.cpp",
        "#include \"../src/node.h\"\nvoid testDepth() { Node n; n.depth(); }\n",
    );
    let b = run_in(d.path(), &["build", "."], &[]);
    assert_eq!(b.code, Some(0), "{}", b.stderr);
    for name in ["Node", "node.h:Node"] {
        let r = go(&d, &["tests", name]);
        assert_eq!(
            (r.code, r.stdout.as_str()),
            (Some(0), "tests/node_test.cpp:2  testDepth()\n"),
            "{name}: {}",
            r.stderr
        );
    }
    d.write("src/other.h", "class Node {\n  int x();\n};\n");
    let b = run_in(d.path(), &["build", "."], &[]);
    assert_eq!(b.code, Some(0), "{}", b.stderr);
    let r = go(&d, &["tests", "Node"]);
    assert_eq!((r.code, r.stdout.as_str()), (Some(3), ""), "{}", r.stderr);
}

// ------------------------------------------------------------ outline

#[test]
fn outline_sorted_by_line_without_prose() {
    let r = go(&fixture(), &["outline", "app.py"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert_eq!(
        r.stdout.lines().collect::<Vec<_>>(),
        [
            "app.py:5  alpha()",
            "app.py:10  beta()",
            "app.py:15  gamma()",
            "app.py:20  Widget",
            "app.py:22  .run()",
        ]
    );
}

#[test]
fn outline_not_found_exits_4() {
    assert_eq!(go(&fixture(), &["outline", "nope.py"]).code, Some(4));
}

// ---------------------------------------------------------------- misc

#[test]
fn missing_graph_file() {
    let d = TempDir::new();
    let r = go(&d, &["def", "x"]);
    assert_eq!(r.code, Some(1));
    assert!(r.stderr.contains("graphify-out/graph.json"), "{}", r.stderr);
}

#[test]
fn usage_on_missing_argument() {
    let r = go(&fixture(), &["chain", "onlyone"]);
    assert_eq!(r.code, Some(2));
    assert!(r.stderr.contains("usage: graphify chain"), "{}", r.stderr);
}

/// #418: a package node is a `code` node, but `show` prints its whole manifest, with no warning.
#[test]
fn show_of_a_package_node_prints_the_manifest() {
    let dir = TempDir::new();
    dir.write(
        "Cargo.toml",
        "[package]\nname = \"mypkg\"\nversion = \"1.0.0\"\n",
    );
    dir.write("src/lib.rs", "pub fn f() {}\n");
    let b = run_in(dir.path(), &["build", "."], &[]);
    assert_eq!(b.code, Some(0), "{}", b.stderr);
    let r = run_in(dir.path(), &["show", "mypkg"], &[]);
    assert!(r.stdout.contains("version = \"1.0.0\""), "{}", r.stdout);
    assert!(!r.stderr.contains("does not mention"), "{}", r.stderr);
}

/// #845: a Rust construction is a `references` edge with context `constructor`; the call
/// commands still read it as the call it is, so rg finds no line the graph does not have.
#[test]
fn a_rust_construction_is_a_call_site() {
    let d = TempDir::new();
    d.write("src/ids.rs", "pub struct ClientId(pub u32);\n");
    d.write(
        "src/uses.rs",
        "use crate::ids::ClientId;\npub fn wrap(raw: u32) -> ClientId {\n    ClientId(raw)\n}\n",
    );
    common::ok_in(d.path(), &["update", "."], &[]);
    let r = common::ok_in(d.path(), &["callers", "ClientId"], &[]);
    assert!(r.stdout.contains("src/uses.rs:3  wrap()"), "{}", r.stdout);
    assert!(!r.stdout.contains("no edge for"), "{}", r.stdout);
    let r = common::ok_in(d.path(), &["chain", "wrap", "ClientId"], &[]);
    assert!(r.stdout.contains("src/uses.rs:3"), "{}", r.stdout);
    // A filter on `calls` keeps it too.
    let r = common::ok_in(
        d.path(),
        &["affected", "src/ids.rs", "--relation", "calls"],
        &[],
    );
    assert!(r.stdout.contains("wrap()"), "{}", r.stdout);
    let r = common::ok_in(
        d.path(),
        &["ask", "src/ids.rs::ClientId", "--context", "calls"],
        &[],
    );
    assert!(r.stdout.contains("wrap()"), "{}", r.stdout);
    common::ok_in(d.path(), &["export", "callflow-html"], &[]);
    let out = d.join("graphify-out");
    let html = std::fs::read_dir(&out)
        .expect("graphify-out")
        .filter_map(|e| Some(e.ok()?.path()))
        .find(|p| p.to_string_lossy().ends_with("-callflow.html"))
        .expect("a callflow page");
    let html = common::read(&html);
    assert!(
        html.contains(">calls<") || html.contains("|calls|"),
        "{html}"
    );
}

// ---------------------------------------------------------------- upstream 0.9.129-0.9.132 (#876)

#[test]
fn importers_resolves_a_dotted_module_of_the_corpus() {
    let d = TempDir::new();
    d.write("lib/pkg/__init__.py", "");
    d.write("lib/pkg/mod.py", "def f():\n    pass\n");
    d.write("lib/b.py", "import pkg.mod\nimport pkg\n");
    assert_eq!(go(&d, &["build", "."]).code, Some(0));
    assert_eq!(go(&d, &["importers", "pkg.mod"]).stdout, "lib/b.py:1\n");
    // a whole path component, not the end of one
    assert_eq!(go(&d, &["importers", "kg.mod"]).code, Some(4));

    // a file with the stem of the first part is another module
    let d = TempDir::new();
    d.write("pkg/__init__.py", "");
    d.write("pkg/mod.py", "def f():\n    pass\n");
    d.write("src/b.py", "import pkg.mod\n");
    d.write("web/pkg.js", "export const z = 1;\n");
    d.write("web/use.js", "import {z} from \"./pkg\";\n");
    assert_eq!(go(&d, &["build", "."]).code, Some(0));
    assert_eq!(go(&d, &["importers", "pkg.mod"]).stdout, "src/b.py:1\n");
    assert_eq!(go(&d, &["importers", "pkg.js"]).stdout, "web/use.js:1\n");
}

#[test]
fn outline_takes_a_stem_when_no_file_has_the_name() {
    let d = TempDir::new();
    let f = |id: &str, file: &str| node(id, &format!("{id}()"), file, "L2", "code");
    write_graph(
        &d,
        &[
            f("cfg", "src/config.py"),
            f("json", "src/config.py.json"),
            f("dotted", "src/my.utils.py"),
        ],
        &[],
    );
    for (target, want) in [
        ("config", "src/config.py:2  cfg()\n"),
        ("src/config", "src/config.py:2  cfg()\n"),
        ("config.py", "src/config.py:2  cfg()\n"),
        ("my.utils", "src/my.utils.py:2  dotted()\n"),
    ] {
        assert_eq!(go(&d, &["outline", target]).stdout, want, "{target}");
    }
    assert_eq!(go(&d, &["outline", "my"]).code, Some(4));
}

/// Upstream `tests/test_partial_extraction_persistence.py` and `test_partial_extraction_warning.py`.
#[test]
fn a_file_with_a_syntax_error_is_marked_partial() {
    let d = TempDir::new();
    d.write("fine.py", "def fine():\n    return 1\n");
    d.write("broken.lua", "local t = {\nfunction f() end\n");
    d.write(
        "bad.js",
        "function ok() {}\nfunction broken( { ) ] }}}}\nfunction after() {}\n",
    );
    // one short error that costs nothing beside other symbols is no loss
    d.write("small.js", "function a() {}\nlet x = ;\nfunction b() {}\n");
    let r = go(&d, &["build", "."]);
    assert!(
        r.stderr.contains("2 file(s) had syntax errors and may be partially extracted: bad.js (error region at line 2, 1 symbol(s) extracted), broken.lua (error region at line"),
        "{}",
        r.stderr
    );
    let json = std::fs::read_to_string(d.path().join("graphify-out/graph.json")).unwrap();
    assert_eq!(json.matches("partial_extraction").count(), 2, "{json}");

    let note = "note: bad.js was partially extracted (syntax error at line 2; 1 symbol(s) kept)";
    for args in [["outline", "bad.js"], ["def", "ok"]] {
        let r = go(&d, &args);
        assert_eq!(r.code, Some(0));
        assert!(r.stderr.contains(note), "{args:?}: {}", r.stderr);
    }
    assert_eq!(go(&d, &["outline", "fine.py"]).stderr, "");
    let r = go(&d, &["def", "after"]);
    assert_eq!(r.code, Some(4));
    assert!(
        r.stderr.contains("2 partially extracted file(s)"),
        "{}",
        r.stderr
    );
    // the record of an unchanged file comes back from the cache
    d.write("fine.py", "def finer():\n    return 1\n");
    assert_eq!(go(&d, &["update", "."]).code, Some(0));
    assert!(go(&d, &["outline", "bad.js"]).stderr.contains(note));
}

/// Upstream `tests/test_class_over_constructor.py`.
#[test]
fn affected_of_a_type_takes_its_constructors_along() {
    let d = TempDir::new();
    d.write(
        "src/Impl.java",
        "public class Impl {\n  public Impl() {}\n  public Impl(int a) {}\n  public void go() {}\n  static class Inner { Inner() {} }\n}\n",
    );
    d.write(
        "src/Use.java",
        "public class Use {\n  public void run() { new Impl().go(); }\n  void inner() { new Impl.Inner(); }\n}\n",
    );
    d.write(
        "src/Cs.cs",
        "class Cs {\n  public Cs() {}\n}\nclass CsU {\n  void R() { new Cs(); }\n}\n",
    );
    // the graph has no edge for a C++ construction: a refusal, not "nothing impacted"
    d.write(
        "src/cc.cpp",
        "class Cc {\npublic:\n  Cc() {}\n};\nvoid run() { new Cc(); }\n",
    );
    assert_eq!(go(&d, &["build", "."]).code, Some(0));
    for (name, user) in [
        ("Impl", "Use.run()"),
        ("src/Impl.java::Impl", "Use.run()"),
        ("Inner", "Use.inner()"),
        ("Cs", "CsU.R()"),
    ] {
        let r = go(&d, &["affected", name]);
        assert_eq!(r.code, Some(0), "{name}: {}", r.stderr);
        assert!(
            r.stdout.contains(&format!("impacted (1):\n  {user}")),
            "{}",
            r.stdout
        );
    }
    for name in ["Impl()", "Cc"] {
        assert_eq!(go(&d, &["affected", name]).code, Some(3), "{name}");
    }
}
