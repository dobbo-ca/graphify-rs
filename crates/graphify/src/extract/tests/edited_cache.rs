//! `resolve` on results that no extractor makes: the cache in `graphify-out` is a file that a
//! user, a merge or another tool can change. The graph may be wrong, but it must end.

use crate::extract::{Result, file_from_bytes, resolve};
use crate::model::{Edge, Relation};

fn run(results: &[Result]) {
    let files: Vec<String> = results.iter().map(|r| r.file.clone()).collect();
    resolve(results, &files, 1);
}

fn edge(source: &str, target: &str, relation: Relation) -> Edge {
    Edge {
        source: source.into(),
        target: target.into(),
        relation,
        ..Edge::default()
    }
}

/// Each constant takes the salted id of its path to leave the other, so the ids never settled:
/// a stack overflow.
#[test]
fn two_results_of_one_path() {
    let r = file_from_bytes("a.rb", b"X = 1\n");
    assert!(!r.rust_only.is_empty());
    run(&[r.clone(), r]);
}

/// `/` is its own parent directory: the list of directories had no end.
#[test]
fn an_import_of_a_file_with_an_absolute_path() {
    run(&[file_from_bytes("/main.py", b"from m import go\n")]);
}

#[test]
fn java_types_that_own_each_other() {
    let text = b"class A { class Item {} class B { Item i; void f() { i.g(); } } }\n";
    let mut results = [
        file_from_bytes("x/A.java", text),
        file_from_bytes("y/A.java", text),
    ];
    for r in &mut results {
        let id = |label: &str| r.nodes.iter().find(|n| n.label == label).unwrap().id;
        let (a, item) = (id("A"), id("Item"));
        r.edges.push(edge(&item, &a, Relation::CONTAINS));
    }
    run(&results);
}

#[test]
fn ruby_modules_that_own_each_other() {
    let text = "module A\n  module B\n    class R; end\n    def f; R.new; end\n  end\nend\n";
    let mut r = file_from_bytes("a.rb", text.as_bytes());
    let id = |end: &str| r.nodes.iter().find(|n| n.label.ends_with(end)).unwrap().id;
    let (b, f) = (id("B"), id("f()"));
    for n in r.nodes.iter_mut().filter(|n| n.label.ends_with("B")) {
        n.label = "C".into();
    }
    r.edges.retain(|e| e.target != b);
    r.edges.push(edge(&f, &b, Relation::CONTAINS));
    run(&[r]);
}

/// A receiver that is only the mark that an extractor puts before a fact.
#[test]
fn receivers_with_no_fact() {
    use crate::extract::javascript::TS_BASE_RECV;
    use crate::extract::python::PY_ORDER_RECV;
    for (file, text, recv) in [
        ("a.py", "def f():\n    x.g()\n", PY_ORDER_RECV.to_string()),
        (
            "a.py",
            "def f():\n    x.g()\n",
            format!("{PY_ORDER_RECV}é\0"),
        ),
        (
            "a.ts",
            "function f() { x.g(); }\n",
            format!("{TS_BASE_RECV}\0"),
        ),
        (
            "a.ts",
            "function f() { x.g(); }\n",
            format!("{TS_BASE_RECV}é\0"),
        ),
    ] {
        let mut r = file_from_bytes(file, text.as_bytes());
        let at = r
            .calls
            .iter()
            .position(|c| r.call_text[c.recv as usize] == "x");
        r.calls[at.unwrap()].recv = r.call_text.len() as u32;
        r.call_text.push(recv);
        run(&[r]);
    }
}

#[test]
fn java_anonymous_classes_that_own_each_other() {
    let text = b"class A { class In {} void g() { new In() { void q() { m(); } }; } }\n";
    let mut r = file_from_bytes("A.java", text);
    let base = crate::extract::java::JAVA_ANON_BASE;
    let anon = r
        .type_refs
        .iter()
        .find(|t| t.relation == base)
        .unwrap()
        .from_id;
    let owner = r.edges.iter().find(|e| e.target == anon).unwrap().source;
    r.edges.push(edge(&anon, &owner, Relation::METHOD));
    r.edges.push(edge(&anon, &owner, Relation::CONTAINS));
    run(&[r]);
}

#[test]
fn a_solidity_using_with_no_library() {
    let mut r = file_from_bytes("A.sol", b"library L {}\ncontract A { using L for uint; }\n");
    let using = r
        .sol_refs
        .iter_mut()
        .find(|f| f.starts_with("u\t"))
        .unwrap();
    assert!(using.contains("\tL\tL"), "{using:?}");
    *using = using.rsplit_once('\t').unwrap().0.to_string();
    run(&[r]);
}
