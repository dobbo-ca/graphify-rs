//! Go interface method calls dispatch to the methods of the types that satisfy the interface
//! implicitly (graphify-rs-0gc.37, upstream `go_dispatch.py`, #4934; D-136).

use crate::extract::kinds;
use crate::extract::tests::util::extract_all;
use crate::extract::{file_from_bytes, resolve};

fn dispatch(srcs: &[(&str, &str)]) -> Vec<(String, String, f64)> {
    kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(rel, _)| (*rel).to_string()).collect();
    let ext = resolve(&results, &files, 1);
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map(|n| n.label.to_string())
            .unwrap_or_default()
    };
    let mut v: Vec<_> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "dispatches_to")
        .map(|e| (label(&e.source), label(&e.target), e.confidence_score))
        .collect();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v
}

fn pair(s: &str, t: &str, c: f64) -> (String, String, f64) {
    (s.into(), t.into(), c)
}

#[test]
fn call_through_the_interface_and_dispatch_to_both_implementers() {
    kinds::register_kinds();
    let src = "package iface\ntype Runner interface { Exec() }\ntype One struct{}\nfunc (*One) Exec() {}\ntype Two struct{}\nfunc (*Two) Exec() {}\ntype Holder struct { r Runner }\nfunc (h *Holder) Do() { h.r.Exec() }\nfunc Call(r Runner) { r.Exec() }\n";
    let edges = extract_all(&[("iface/i.go", src)]);
    assert!(edges.contains(&("Call()".into(), "calls".into(), "Runner.Exec()".into())));
    assert_eq!(
        dispatch(&[("iface/i.go", src)]),
        vec![
            pair("Runner.Exec()", "One.Exec()", 0.75),
            pair("Runner.Exec()", "Two.Exec()", 0.75),
        ]
    );
}

#[test]
fn one_implementer_across_packages_scores_085_and_value_receivers_count() {
    let d = dispatch(&[
        (
            "shape/shape.go",
            "package shape\ntype Shape interface {\n\tArea() float64\n\tName() string\n}\n",
        ),
        (
            "sq/sq.go",
            "package sq\ntype Square struct{}\nfunc (s Square) Area() float64 { return 1 }\nfunc (s *Square) Name() string { return \"s\" }\n",
        ),
    ]);
    assert_eq!(
        d,
        vec![
            pair("Shape.Area()", "Square.Area()", 0.85),
            pair("Shape.Name()", "Square.Name()", 0.85),
        ]
    );
}

#[test]
fn a_type_missing_a_method_and_an_empty_interface_dispatch_nothing() {
    assert!(
        dispatch(&[(
            "s/s.go",
            "package s\ntype Shape interface {\n\tArea() float64\n\tName() string\n}\ntype Sq struct{}\nfunc (s Sq) Area() float64 { return 1 }\ntype Any interface{}\ntype Box struct{}\nfunc (b Box) Get() int { return 0 }\n",
        )])
        .is_empty()
    );
}

#[test]
fn embedded_interface_methods_are_required_and_each_interface_dispatches() {
    let d = dispatch(&[(
        "io2/io.go",
        "package io2\ntype Reader interface {\n\tRead() int\n}\ntype ReadCloser interface {\n\tReader\n\tClose() error\n}\ntype File struct{}\nfunc (f *File) Read() int { return 0 }\nfunc (f *File) Close() error { return nil }\ntype Pipe struct{}\nfunc (p *Pipe) Close() error { return nil }\n",
    )]);
    assert!(
        d.contains(&pair("ReadCloser.Close()", "File.Close()", 0.85)),
        "{d:?}"
    );
    assert!(
        d.contains(&pair("Reader.Read()", "File.Read()", 0.85)),
        "{d:?}"
    );
    assert!(!d.iter().any(|(_, t, _)| t.starts_with("Pipe")), "{d:?}");
}

#[test]
fn an_interface_embedding_an_external_interface_is_skipped() {
    assert!(
        dispatch(&[(
            "rc/rc.go",
            "package rc\nimport \"io\"\ntype ReadCloser interface {\n\tio.Reader\n\tClose() error\n}\ntype Pipe struct{}\nfunc (p *Pipe) Close() error { return nil }\n",
        )])
        .is_empty()
    );
}

#[test]
fn a_type_set_interface_is_skipped() {
    assert!(
        dispatch(&[(
            "n/n.go",
            "package n\ntype Num interface {\n\t~int | ~string\n\tString() string\n}\ntype T int\nfunc (t T) String() string { return \"\" }\n",
        )])
        .is_empty()
    );
}

#[test]
fn an_unexported_method_dispatches_only_within_its_directory() {
    let d = dispatch(&[
        (
            "a/a.go",
            "package a\ntype runner interface {\n\trun()\n}\ntype local struct{}\nfunc (l local) run() {}\n",
        ),
        (
            "b/b.go",
            "package b\ntype remote struct{}\nfunc (r remote) run() {}\n",
        ),
    ]);
    assert_eq!(d, vec![pair("runner.run()", "local.run()", 0.85)]);
}

#[test]
fn more_than_ten_implementers_are_skipped() {
    let mut src = String::from("package c\ntype closer interface {\n\tClose() error\n}\n");
    for i in 0..11 {
        src.push_str(&format!(
            "type T{i} struct{{}}\nfunc (t T{i}) Close() error {{ return nil }}\n"
        ));
    }
    assert!(dispatch(&[("c/c.go", &src)]).is_empty());
    let mut src = String::from("package c\ntype closer interface {\n\tClose() error\n}\n");
    for i in 0..10 {
        src.push_str(&format!(
            "type T{i} struct{{}}\nfunc (t T{i}) Close() error {{ return nil }}\n"
        ));
    }
    let d = dispatch(&[("c/c.go", &src)]);
    assert_eq!(d.len(), 10, "{d:?}");
    assert!(d.iter().all(|(_, _, c)| *c == 0.65));
}

#[test]
fn an_interface_embedding_error_dispatches_on_its_own_methods() {
    let d = dispatch(&[(
        "e/e.go",
        "package e\ntype CodedError interface {\n\terror\n\tCode() int\n}\ntype E struct{}\nfunc (e E) Error() string { return \"\" }\nfunc (e E) Code() int { return 0 }\n",
    )]);
    assert!(
        d.contains(&pair("CodedError.Code()", "E.Code()", 0.85)),
        "{d:?}"
    );
}

#[test]
fn an_interface_embedding_a_generic_interface_counts_its_methods() {
    let d = dispatch(&[(
        "g/g.go",
        "package g\ntype Base[T any] interface {\n\tGet() T\n}\ntype Box interface {\n\tBase[int]\n\tPut(v int)\n}\ntype B struct{}\nfunc (b B) Get() int { return 0 }\nfunc (b B) Put(v int) {}\n",
    )]);
    assert!(d.contains(&pair("Box.Put()", "B.Put()", 0.85)), "{d:?}");
}
