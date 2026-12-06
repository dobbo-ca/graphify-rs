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

// Review of #189: a member whose id a later declaration of the file takes steps aside; the
// class keeps its node, label and the file's `contains` edge.
#[test]
fn enum_member_does_not_take_the_id_of_a_later_declaration() {
    crate::extract::kinds::register_kinds();
    let src = "enum Color { Red, Green = 2 }\nclass Color_Green {}\n";
    let r = file_from_bytes("src/a.ts", src.as_bytes());
    let class = r
        .nodes
        .iter()
        .find(|n| n.label == "Color_Green")
        .expect("class node");
    assert_eq!(class.id, "src_a_ts_color_green");
    assert!(
        r.edges
            .iter()
            .any(|e| e.relation.as_str() == "contains" && e.target == class.id),
        "the file contains the class"
    );
    let green = r
        .nodes
        .iter()
        .find(|n| n.label == "Green")
        .expect("member node");
    assert_ne!(green.id, class.id);
    assert!(
        r.edges
            .iter()
            .any(|e| e.relation.as_str() == "case_of" && e.target == green.id)
    );
}

// Review of #189: `.mts`, `.cts` and the `<script lang="ts">` of components use the TS walk.
#[test]
fn enum_members_in_mts_cts_and_components() {
    crate::extract::kinds::register_kinds();
    for (f, src, member) in [
        ("src/c.mts", "export enum MtsE { M1 }\n", "M1"),
        ("src/d.cts", "export enum CtsE { C1 }\n", "C1"),
        (
            "src/e.vue",
            "<script lang=\"ts\">export enum VueE { V1, V2 }</script>\n",
            "V1",
        ),
        (
            "src/f.svelte",
            "<script lang=\"ts\">enum SvE { S1 }</script>\n",
            "S1",
        ),
    ] {
        let r = file_from_bytes(f, src.as_bytes());
        assert!(
            r.nodes.iter().any(|n| n.label == member),
            "{f}: {:?}",
            r.nodes
        );
    }
}

// Review of #189: members are made last, so they never take a prototype method's or an export
// orphan's id.
#[test]
fn enum_member_never_takes_a_method_or_orphan_id() {
    crate::extract::kinds::register_kinds();
    let src = "export enum animal { Bark, Sit }\nexport function Animal(this: any) {}\nAnimal.prototype.Bark = function () { return 1; };\n";
    let r = file_from_bytes("src/proto.ts", src.as_bytes());
    let n = r
        .nodes
        .iter()
        .find(|n| n.id == "src_proto_ts_animal_bark")
        .expect("method node");
    assert_eq!(n.label, "Animal.Bark()");
    assert!(r.nodes.iter().any(|n| n.label == "Sit"));
    let src = "enum Q { R }\nif (true) { export const Q_R = 1; }\n";
    let r = file_from_bytes("src/parseerr.ts", src.as_bytes());
    let n = r.nodes.iter().find(|n| n.id == "src_parseerr_ts_q_r");
    assert!(n.is_none_or(|n| n.label == "Q_R"), "{:?}", r.nodes);
}

// Review of #189: punctuation-only and enum-id members add nothing, and a step-aside never
// steals the id of a real member.
#[test]
fn enum_member_ids_follow_upstream() {
    crate::extract::kinds::register_kinds();
    let has = |r: &crate::extract::Result, l: &str| r.nodes.iter().any(|n| n.label == l);
    let src = "export enum Op { \"+\" = \"add\", \"-\" = \"sub\" }\nenum P { \"-\" = 1, \"+\" = 2, case = 3 }\n";
    let r = file_from_bytes("src/ops.ts", src.as_bytes());
    for l in ["+", "-"] {
        assert!(!has(&r, l), "{l}");
    }
    assert!(has(&r, "case"));
    let src = "enum E { A, A_case, a }\nclass E_A {}\n";
    let r = file_from_bytes("src/e.ts", src.as_bytes());
    assert!(
        has(&r, "A") && has(&r, "A_case") && has(&r, "E_A"),
        "{:?}",
        r.nodes
    );
}
