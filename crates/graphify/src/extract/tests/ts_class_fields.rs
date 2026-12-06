//! TS class fields and constructor parameter properties as nodes (graphify-rs-a9n.13).
//! Beyond upstream: node `Class.field` with a `defines` edge from the class, as the C++ data
//! members of graphify-rs-a9n.16 (see graphify-rs-0gc.29).

use crate::extract::file_from_bytes;

#[test]
fn class_fields_and_parameter_properties_are_nodes() {
    crate::extract::kinds::register_kinds();
    let src = "export class WorkersOpts {\n  workers: number = 4;\n  static label = 'x';\n  #secret = 1;\n  cb = () => 1;\n  constructor(private size: number, public readonly name: string, plain: number) {}\n  run() {}\n}\n";
    let r = file_from_bytes("src/o.ts", src.as_bytes());
    let label = |id: &str| {
        r.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.clone())
    };
    let defs: Vec<(String, String)> = r
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "defines")
        .map(|e| (label(&e.source), label(&e.target)))
        .collect();
    for f in ["workers", "label", "#secret", "size", "name"] {
        assert!(
            defs.contains(&("WorkersOpts".into(), format!("WorkersOpts.{f}"))),
            "{f}: {defs:?}"
        );
    }
    // A plain constructor parameter is no field; a function-valued field stays a method.
    assert!(!defs.iter().any(|d| d.1 == "WorkersOpts.plain"), "{defs:?}");
    assert!(!defs.iter().any(|d| d.1 == "WorkersOpts.cb"), "{defs:?}");
    assert!(r.nodes.iter().any(|n| n.label == "WorkersOpts.cb()"));
}
