//! D-390 (#560): a Java field, constant or record component is a node `Type.name` with `defines`
//! from its type.

use crate::extract::{file_from_bytes, resolve};

const SRC: &str = "interface Limits { int SIZE = 1, MIN = 2; int size(); }
class Impl implements Limits { int size, Size; Inner Inner; static class Inner { int depth; }
  public int size() { return size; } Object o() { return new Runnable() { int n; }; } }
enum Mode { FAST; int code; }
record P(int x) { static int N; }
";

#[test]
fn fields_and_constants_are_nodes() {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes("x.java", SRC.as_bytes());
    let defs: Vec<_> = r.defs.iter().map(|d| d.id).collect();
    let g = resolve(&[r], &["x.java".to_string()], 1);
    let id = |label: &str| {
        let n = g.nodes.iter().find(|n| n.label == label);
        n.map_or("", |n| n.id.as_str()).to_string()
    };
    assert_eq!(id("Limits.SIZE"), "x_java_limits_size_const");
    assert_eq!(id("Impl.size"), "x_java_impl_size_field");
    assert_eq!(id("Impl.Size"), "x_java_impl_size_field_2");
    assert_eq!(id("Impl.Inner"), "x_java_impl_inner_field");
    for label in ["Limits.MIN", "Inner.depth", "Mode.code", "P.x", "P.N"] {
        assert_ne!(id(label), "", "{label}");
    }
    assert_eq!(id("Runnable.n"), "");
    for n in g
        .nodes
        .iter()
        .filter(|n| n.attributes.contains_key("member_value"))
    {
        assert!(!defs.contains(&n.id), "{}", n.label);
        assert!(
            g.edges
                .iter()
                .any(|e| e.relation.as_str() == "defines" && e.target == n.id),
            "{}",
            n.label
        );
    }
    let dispatch: Vec<_> = g
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "dispatches_to")
        .map(|e| (e.source.to_string(), e.target.to_string()))
        .collect();
    assert_eq!(dispatch, [(id("Limits.size()"), id("Impl.size()"))]);
}

/// `A.x` of `a-b.java` and the class `A.X` of `a_b.java` share an id: the field takes a salted one,
/// in either file order.
#[test]
fn field_with_an_id_of_another_file_is_salted() {
    crate::extract::kinds::register_kinds();
    let mut srcs = [
        ("a-b.java", "class A { int x; }"),
        ("a_b.java", "class A { class X { void q() {} } int y; }"),
    ];
    for _ in 0..2 {
        let rs: Vec<_> = (srcs.iter())
            .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
            .collect();
        let g = resolve(&rs, &srcs.map(|(f, _)| f.to_string()), 1);
        let id = |label: &str| {
            let n = g.nodes.iter().find(|n| n.label == label);
            n.map_or("", |n| n.id.as_str())
        };
        assert_eq!(id("X"), "a_b_java_a_x");
        assert_eq!(id("A.x"), "a_b_java_a_x_386204620c37");
        let defines = |e: &&crate::model::Edge| e.relation.as_str() == "defines";
        assert!(
            g.edges
                .iter()
                .filter(defines)
                .any(|e| e.target == id("A.x"))
        );
        srcs.reverse();
    }
}

/// A field whose id is that of a stub, of another file or of a qualified type of its own, leaves
/// the stub its id and its edges.
#[test]
fn field_leaves_a_stub_its_id() {
    crate::extract::kinds::register_kinds();
    let own = ("O.java", "class B { int c; org.lib.B_c z; }");
    let far = ("a/b.java", "class A { int x; }");
    let near = ("a_b.java", "class W { A_x h; } class S extends A_x { }");
    for srcs in [&[own][..], &[far, near], &[near, far]] {
        let rs: Vec<_> = (srcs.iter())
            .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
            .collect();
        let files: Vec<String> = srcs.iter().map(|(f, _)| f.to_string()).collect();
        let g = resolve(&rs, &files, 1);
        let into = |label: &str| {
            let n = g.nodes.iter().find(|n| n.label == label);
            let n = n.unwrap_or_else(|| panic!("no node {label}"));
            g.edges.iter().filter(|e| e.target == n.id).count()
        };
        if srcs.len() == 1 {
            assert_eq!((into("B_c"), into("B.c")), (1, 1));
        } else {
            assert_eq!((into("A_x"), into("A.x")), (2, 1));
        }
    }
}
