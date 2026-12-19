//! graphify-rs-p5 (upstream 0.9.126 `_csharp_extra_walk`, the generic walk): the C# shapes the
//! gositter regress inputs hit. A namespace is a node, a method tree-sitter leaves in an ERROR is
//! a free `name()` node, a nested delegate is a node, a type beats a same-named local function,
//! and a constructor is labelled by its own name.

use crate::extract::kinds;
use crate::extract::tests::util::resolve_src;

fn has(srcs: &[(&str, &str)], nodes: &[[&str; 2]], edges: &[[&str; 3]]) {
    kinds::register_kinds();
    let (n, e) = resolve_src(srcs);
    for w in nodes {
        assert!(
            n.contains(&[w[0].to_string(), w[1].to_string()]),
            "node {w:?}; got {n:?}"
        );
    }
    for w in edges {
        assert!(
            e.contains(&[w[0].to_string(), w[1].to_string(), w[2].to_string()]),
            "edge {w:?}; got {e:?}"
        );
    }
}

#[test]
fn namespaces_are_nodes_the_file_contains() {
    has(
        &[(
            "A.cs",
            "namespace Outer {\n  namespace Inner { class C { } }\n}\n",
        )],
        &[["A.cs", "Outer"], ["A.cs", "Outer.Inner"]],
        &[],
    );
    has(
        &[("B.cs", "namespace Serilog.Core;\nclass D { }\n")],
        &[["B.cs", "Serilog.Core"]],
        &[],
    );
}

#[test]
fn a_namespace_of_two_files_is_one_node_of_the_first() {
    kinds::register_kinds();
    let (n, _) = resolve_src(&[
        ("a.cs", "namespace N;\nclass A { }\n"),
        ("b.cs", "namespace N;\nclass B { }\n"),
    ]);
    assert!(n.contains(&["a.cs".to_string(), "N".to_string()]), "{n:?}");
    assert!(!n.contains(&["b.cs".to_string(), "N".to_string()]), "{n:?}");
}

#[test]
fn a_method_in_an_error_is_a_free_node() {
    // The `#if` inside the base list derails the header, and the file is cut inside the type: the
    // type is an ERROR holding its methods.
    has(
        &[(
            "S.cs",
            "namespace N;\n\nsealed class S : IA, IB\n#if X\n    , IC\n#endif\n{\n    public void Dispose()\n    {\n    }\n\n    public Task Run(Item i)\n    {\n    }\n\n    public void Cut",
        )],
        &[["S.cs", "Dispose()"], ["S.cs", "Run()"]],
        &[
            ["S.cs:S.cs", "contains", "S.cs:Run()"],
            ["S.cs:Run()", "references", ":Task"],
            ["S.cs:Run()", "references", ":Item"],
        ],
    );
}

#[test]
fn a_nested_delegate_is_a_node_its_type_contains() {
    has(
        &[("Z.cs", "class Z {\n  delegate void Zed();\n}\n")],
        &[["Z.cs", "Zed"], ["Z.cs", "Zed.Zed()"]],
        &[
            ["Z.cs:Z", "contains", "Z.cs:Zed"],
            ["Z.cs:Zed", "method", "Z.cs:Zed.Zed()"],
        ],
    );
}

#[test]
fn a_type_keeps_its_name_next_to_a_local_function() {
    has(
        &[("L.cs", "void scoped() { }\nclass scoped { }\n")],
        &[["L.cs", "scoped"], ["L.cs", "scoped()"]],
        &[],
    );
}

#[test]
fn a_constructor_is_labelled_by_its_own_name() {
    has(
        &[("C.cs", "class C {\n  M() { }\n}\n")],
        &[["C.cs", "C.M()"]],
        &[["C.cs:C", "method", "C.cs:C.M()"]],
    );
}

#[test]
fn a_loose_method_shares_its_stubs_and_its_generic_argument_reference() {
    kinds::register_kinds();
    let loose = "class S : IA\n#if X\n  , IC\n#endif\n{\n  [Fact]\n  void M() { B.By<Value>(); }\n  void Cut";
    let (n, e) = resolve_src(&[("a.cs", loose), ("b.cs", loose)]);
    let facts = n.iter().filter(|x| x[1] == "Fact").count();
    assert_eq!(facts, 1, "{n:?}");
    let values = n.iter().filter(|x| x[1] == "Value").count();
    assert_eq!(values, 1, "{n:?}");
    let refs = e
        .iter()
        .filter(|x| x[1] == "references" && x[2].ends_with(":Value"))
        .count();
    assert_eq!(refs, 2, "{e:?}");
}
