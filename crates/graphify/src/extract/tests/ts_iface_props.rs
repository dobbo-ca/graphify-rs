//! TS interface and type-literal properties as nodes (graphify-rs-a9n.14). Beyond upstream:
//! node `Type.prop` with a `defines` edge from the interface or type alias.

use crate::extract::file_from_bytes;

#[test]
fn interface_and_type_literal_properties_are_nodes() {
    crate::extract::kinds::register_kinds();
    let src = "export interface Options { workers: number; label?: string; readonly id: number }\nexport type Cfg = { size: number; on: () => void };\ntype Alias = Options;\n";
    let r = file_from_bytes("src/p.ts", src.as_bytes());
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
    for (t, p) in [
        ("Options", "workers"),
        ("Options", "label"),
        ("Options", "id"),
        ("Cfg", "size"),
        ("Cfg", "on"),
    ] {
        assert!(
            defs.contains(&(t.into(), format!("{t}.{p}"))),
            "{t}.{p}: {defs:?}"
        );
    }
    assert_eq!(defs.len(), 5, "{defs:?}");
}
