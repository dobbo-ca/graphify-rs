//! TS enum members (graphify-rs-a9n.12). Upstream 0.9.127 `engine.py:7820-7852`: a node per member
//! (bare or `= value`, quoted names unquoted) and an edge enum -`case_of`-> member.

use crate::extract::file_from_bytes;

#[test]
fn enum_members_are_nodes_with_case_of_edges() {
    crate::extract::kinds::register_kinds();
    let src =
        "export enum Color { Red, Green = 2, \"Odd Name\" = 7 }\nenum Value { Value, value }\n";
    let r = file_from_bytes("src/e.ts", src.as_bytes());
    let label = |id: &str| {
        r.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.clone())
    };
    let cases: Vec<(String, String)> = r
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "case_of")
        .map(|e| (label(&e.source), label(&e.target)))
        .collect();
    for m in ["Red", "Green", "Odd Name"] {
        assert!(
            cases.contains(&("Color".into(), m.into())),
            "{m}: {cases:?}"
        );
    }
    // `Value` and `value` share one id: the first keeps the node.
    assert_eq!(
        cases.iter().filter(|c| c.0 == "Value").count(),
        1,
        "{cases:?}"
    );
}
