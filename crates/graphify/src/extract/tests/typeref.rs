//! #993, #997, #1021: what a type reference binds to.

use crate::extract::{file_from_bytes, resolve};
use crate::idutil::label_name;

/// The "file:label" of the source and target of every `references` and `inherits` edge. A
/// stub's file is empty.
fn refs(srcs: &[(&str, &str)]) -> Vec<(String, String)> {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| f.to_string()).collect();
    let ext = resolve(&results, &files, 1);
    let name = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or_else(String::new, |n| format!("{}:{}", n.source_file, n.label))
    };
    ext.edges
        .iter()
        .filter(|e| matches!(e.relation.as_str(), "references" | "inherits"))
        .map(|e| (name(&e.source), name(&e.target)))
        .collect()
}

fn has(refs: &[(String, String)], from: &str, to: &str) -> bool {
    refs.iter().any(|(s, t)| s == from && t == to)
}

#[test]
fn a_yaml_key_is_no_type() {
    let yml = (
        "docker-compose.yml",
        "services:\n  app:\n    command: run\n",
    );
    let cpp = ("a.cpp", "struct Use { command c; };\n");
    let r = refs(&[cpp, yml]);
    assert!(has(&r, "a.cpp:Use", ":command"), "{r:?}");
    let r = refs(&[cpp, yml, ("b.hpp", "struct command { int x; };\n")]);
    assert!(has(&r, "a.cpp:Use", "b.hpp:command"), "{r:?}");
}

#[test]
fn a_qualified_cpp_type_binds_by_its_qualifier() {
    let r = refs(&[
        (
            "base/clock.h",
            "struct Clock { using duration = long; };\nstruct W { Clock::duration d; };\n",
        ),
        (
            "tests/stub.cc",
            "namespace stub { struct S { int duration; }; }\n",
        ),
        (
            "net.h",
            "namespace outer { namespace net { struct Conn { int fd; }; } }\n",
        ),
        (
            "use.cc",
            "namespace N = outer::net;\nstruct A { net::Conn c; };\nstruct B { N::Conn c; };\n\
             struct C { db::Conn c; };\n",
        ),
        ("flat.cc", "namespace a_b { struct X { int i; }; }\n"),
        (
            "nested.cc",
            "namespace a { namespace b { struct X { int j; }; } }\n",
        ),
        (
            "x.cc",
            "struct U1 { a_b::X x; };\nstruct U2 { a::b::X y; };\n",
        ),
    ]);
    assert!(has(&r, "base/clock.h:W", ":duration"), "{r:?}");
    assert!(has(&r, "use.cc:A", "net.h:Conn"), "{r:?}");
    assert!(has(&r, "use.cc:B", "net.h:Conn"), "{r:?}");
    assert!(has(&r, "use.cc:C", ":Conn"), "{r:?}");
    assert!(has(&r, "x.cc:U1", "flat.cc:X"), "{r:?}");
    assert!(has(&r, "x.cc:U2", "nested.cc:X"), "{r:?}");
    assert!(!has(&r, "x.cc:U1", "nested.cc:X"), "{r:?}");
}

#[test]
fn a_qualified_cpp_type_of_the_own_file() {
    let r = refs(&[(
        "one.cc",
        "namespace a { struct duration { int x; }; }\n\
         namespace { namespace n { struct T {}; } }\n\
         struct W { Clock::duration d; };\nstruct V { a::duration e; n::T t; };\n",
    )]);
    assert!(has(&r, "one.cc:W", ":duration"), "{r:?}");
    assert!(has(&r, "one.cc:V", "one.cc:duration"), "{r:?}");
    assert!(has(&r, "one.cc:V", "one.cc:T"), "{r:?}");
}

#[test]
fn label_name_keeps_non_ascii_letters() {
    for (label, want) in [
        (".get_total()", "get_total"),
        ("_Response", "_Response"),
        ("List<T>", "ListT"),
        ("Billing::Rounding", "BillingRounding"),
        ("", ""),
        ("Заказ API", "ЗаказAPI"),
    ] {
        assert_eq!(label_name(label), want);
    }
    assert_eq!(label_name("Cafe\u{301}"), label_name("Caf\u{e9}"));
    assert_ne!(label_name("Straße"), label_name("Strasse"));
}

#[test]
fn a_cyrillic_type_binds_to_its_own_name_only() {
    let client = ("a.h", "class Клиент {};\n");
    let use_ = ("b.cpp", "void f(Заказ* p) {}\n");
    let r = refs(&[client, use_]);
    assert!(!r.iter().any(|(_, t)| t == "a.h:Клиент"), "{r:?}");
    let r = refs(&[client, use_, ("c.h", "class Заказ {};\n")]);
    assert!(has(&r, "b.cpp:f()", "c.h:Заказ"), "{r:?}");
    let r = refs(&[
        ("a.vb", "Public Class Заказ\nEnd Class\n"),
        ("b.vb", "Public Class Sale\n    Inherits Заказ\nEnd Class\n"),
    ]);
    assert!(has(&r, "b.vb:Sale", "a.vb:Заказ"), "{r:?}");
}

/// The review cases: each of these bound before the qualifier counted.
#[test]
fn a_written_path_that_is_no_suffix_of_the_definition() {
    let r = refs(&[
        (
            "conn.h",
            "namespace lib { inline namespace v1 { struct Conn { int fd; }; } }\n\
             namespace impl { struct Sock { int s; }; }\n\
             namespace api { using impl::Sock; }\n\
             struct Base { struct Iter { int i; }; };\nstruct Derived : Base { int d; };\n",
        ),
        (
            "use.cc",
            "using D = Base;\nvoid f(lib::Conn* c) {}\nvoid v(lib::v1::Conn* c) {}\n\
             void g(api::Sock* c) {}\nvoid h(Derived::Iter* c) {}\nvoid k(D::Iter* c) {}\n",
        ),
    ]);
    for (from, to) in [
        ("f", "Conn"),
        ("v", "Conn"),
        ("g", "Sock"),
        ("h", "Iter"),
        ("k", "Iter"),
    ] {
        let (from, to) = (format!("use.cc:{from}()"), format!("conn.h:{to}"));
        assert!(has(&r, &from, &to), "{from} {to} {r:?}");
    }
}

#[test]
fn a_nested_class_defined_out_of_line() {
    let r = refs(&[(
        "widget.cc",
        "class Widget { public: class Impl; };\n\
         class Widget::Impl { public: struct Node { int n; }; int x; };\n\
         void useImpl(Widget::Impl* i) {}\nvoid useNode(Widget::Impl::Node* i) {}\n",
    )]);
    assert!(has(&r, "widget.cc:useImpl()", "widget.cc:Impl"), "{r:?}");
    assert!(has(&r, "widget.cc:useNode()", "widget.cc:Node"), "{r:?}");
}

#[test]
fn a_type_nested_in_a_specialization() {
    let primary = "template <class T> struct Traits { struct State { T t; }; };\n";
    let special = "template <> struct Traits<int> { struct State { int x; }; };\n";
    let use_ = (
        "use.cc",
        "void f(Traits<int>::State* s) {}\nvoid g(Traits<char>::State* s) {}\n",
    );
    let r = refs(&[("a.hpp", primary), ("b.hpp", special), use_]);
    assert!(has(&r, "use.cc:f()", "b.hpp:State"), "{r:?}");
    assert!(!has(&r, "use.cc:f()", "a.hpp:State"), "{r:?}");
    assert!(has(&r, "use.cc:g()", "a.hpp:State"), "{r:?}");
    let forward = "template <class T> struct Traits;\n";
    let r = refs(&[("a.hpp", forward), ("b.hpp", special), use_]);
    assert!(has(&r, "use.cc:f()", "b.hpp:State"), "{r:?}");
}

/// Sizes that take minutes when a reference scans every path or copies a whole alias.
#[test]
fn qualified_lookups_stay_linear() {
    let n = 20_000;
    let mut src: String = (0..n)
        .map(|i| format!("namespace n{i}{{typedef int X;}}\n"))
        .collect();
    src.push_str(&format!(
        "namespace a={};\nstruct S{{\n",
        "b".repeat(200_000)
    ));
    for i in 0..n {
        src.push_str(&format!("z::X f{i}; a::X g{i};\n"));
    }
    src.push_str("};\n");
    let start = std::time::Instant::now();
    refs(&[("big.cc", &src)]);
    assert!(start.elapsed().as_secs() < 60, "{:?}", start.elapsed());
}

#[test]
fn a_specialization_that_can_own_the_arguments_ends_the_search() {
    let h = (
        "a.hpp",
        "template <class T> struct Traits { struct State { T t; }; };\n\
         template <> struct Traits<int> { int other; };\n\
         template <class T> struct Traits<T*> { struct State { int x; }; };\n",
    );
    let r = refs(&[
        h,
        (
            "use.cc",
            "void f(Traits<int>::State* s) {}\nvoid g(Traits<char*>::State* s) {}\n\
             void h(Traits<char>::State* s) {}\n",
        ),
    ]);
    assert!(has(&r, "use.cc:f()", ":State"), "{r:?}");
    assert!(!has(&r, "use.cc:g()", "a.hpp:State"), "{r:?}");
    assert!(has(&r, "use.cc:h()", "a.hpp:State"), "{r:?}");
}

#[test]
fn a_base_or_alias_needs_the_one_qualified_owner() {
    let lib = (
        "lib.h",
        "struct Base { struct Iter { int i; }; };\n\
         namespace a { struct Derived : Base { int d; }; using D = Base; }\n\
         namespace b { struct Derived { int d; }; }\n\
         struct Two { struct Iter { int j; }; };\nstruct Both : Base, Two { int k; };\n\
         struct Out : Base, ext::Thing { int k; };\n",
    );
    let r = refs(&[
        lib,
        (
            "use.cc",
            "void ok(a::Derived::Iter* p) {}\nvoid alias(a::D::Iter* p) {}\n\
             void other(b::Derived::Iter* p) {}\nvoid foreign(c::D::Iter* p) {}\n\
             void either(Derived::Iter* p) {}\nvoid two(Both::Iter* p) {}\n\
             void out(Out::Iter* p) {}\n",
        ),
    ]);
    for f in ["ok", "alias"] {
        assert!(has(&r, &format!("use.cc:{f}()"), "lib.h:Iter"), "{f} {r:?}");
    }
    for f in ["other", "foreign", "either", "two", "out"] {
        assert!(has(&r, &format!("use.cc:{f}()"), ":Iter"), "{f} {r:?}");
    }
}
