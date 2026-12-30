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
