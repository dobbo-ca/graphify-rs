//! graphify-rs-a9n C++ lookup gaps: data member nodes (a9n.16). Oracle: graphifyy 0.9.127,
//! `extractors/engine.py:11651-11731` (field_declaration -> node, class `defines` field).

use std::collections::BTreeSet;

use crate::extract::{file_from_bytes, resolve};

/// `(source label, relation, target label)` of every edge, and the node labels.
fn graph(files: &[(&str, &str)]) -> (BTreeSet<String>, BTreeSet<(String, String, String)>) {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(r, _)| r.to_string()).collect();
    let ext = resolve(&results, &names, 1);
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.clone())
    };
    let nodes = ext.nodes.iter().map(|n| n.label.clone()).collect();
    let edges = ext
        .edges
        .iter()
        .map(|e| (label(&e.source), e.relation.to_string(), label(&e.target)))
        .collect();
    (nodes, edges)
}

fn has(e: &BTreeSet<(String, String, String)>, s: &str, r: &str, t: &str) -> bool {
    e.contains(&(s.to_string(), r.to_string(), t.to_string()))
}

#[test]
fn struct_and_class_fields_are_nodes() {
    let (nodes, edges) = graph(&[(
        "opts.h",
        "struct Options {\n  int WorkersField;\n  static int Counter;\n  int a, *b;\n  int arr[3];\n  unsigned bits : 3;\n  void (*cb)(int);\n  int size() const;\n};\nclass Service {\n  Store* store_;\n  Options opts_;\n};\n",
    )]);
    for (owner, f) in [
        ("Options", "WorkersField"),
        ("Options", "Counter"),
        ("Options", "a"),
        ("Options", "b"),
        ("Options", "arr"),
        ("Options", "bits"),
        ("Options", "cb"),
        ("Service", "store_"),
        ("Service", "opts_"),
    ] {
        assert!(nodes.contains(f), "missing field node {f}: {nodes:?}");
        assert!(
            has(&edges, owner, "defines", f),
            "missing {owner} defines {f}: {edges:?}"
        );
    }
    // A method declaration is not a field.
    assert!(
        !nodes.contains("size"),
        "method declared as a field: {nodes:?}"
    );
}

#[test]
fn fields_behind_conditionals_and_in_namespaces() {
    let (_, edges) = graph(&[(
        "n.hpp",
        "namespace ns {\nclass C {\n#ifdef X\n  int guarded;\n#endif\n  int plain;\n};\n}\n",
    )]);
    assert!(has(&edges, "C", "defines", "guarded"), "{edges:?}");
    assert!(has(&edges, "C", "defines", "plain"), "{edges:?}");
}
