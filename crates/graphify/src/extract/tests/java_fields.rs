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
    let defs: Vec<String> = r.defs.iter().map(|d| d.id.clone()).collect();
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
    let dispatch: Vec<(String, String)> = g
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "dispatches_to")
        .map(|e| (e.source.clone(), e.target.clone()))
        .collect();
    assert_eq!(dispatch, [(id("Limits.size()"), id("Impl.size()"))]);
}
