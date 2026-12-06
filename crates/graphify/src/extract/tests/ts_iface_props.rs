//! TS interface and type-literal properties as nodes (graphify-rs-a9n.14). Beyond upstream:
//! node `Type.prop` with a `defines` edge from the interface or type alias.

use crate::extract::{file_from_bytes, resolve};

fn defines(src: &str) -> Vec<(String, String)> {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes("src/p.ts", src.as_bytes());
    let label = |id: &str| {
        r.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.clone())
    };
    r.edges
        .iter()
        .filter(|e| e.relation.as_str() == "defines")
        .map(|e| (label(&e.source), label(&e.target)))
        .collect()
}

/// The labels of the nodes and `(source, relation, target)` labels of the edges of one resolved
/// file.
fn resolved(src: &str) -> (Vec<String>, Vec<(String, String, String)>) {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes("a.ts", src.as_bytes());
    let ext = resolve(&[r], &["a.ts".to_string()], 1);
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
        .map(|e| {
            (
                label(&e.source),
                e.relation.as_str().to_string(),
                label(&e.target),
            )
        })
        .collect();
    (nodes, edges)
}

#[test]
fn interface_and_type_literal_properties_are_nodes() {
    let defs = defines(
        "export interface Options { workers: number; label?: string; readonly id: number }\n\
         export type Cfg = { size: number; on: () => void };\n\
         type Alias = Options;\n",
    );
    for (t, p) in [
        ("Options", "workers"),
        ("Options", "label"),
        ("Options", "id"),
        ("Cfg", "size"),
    ] {
        assert!(
            defs.contains(&(t.into(), format!("{t}.{p}"))),
            "{t}.{p}: {defs:?}"
        );
    }
    // A function-typed property of a type literal is a method upstream (engine.py:11014): not here.
    assert_eq!(defs.len(), 4, "{defs:?}");
}

#[test]
fn string_keys_lose_quotes_and_other_keys_are_no_nodes() {
    let defs = defines(
        "interface O { \"quoted-key\": string; 0: number; [Symbol.iterator]: () => number; ok: 1 }\n",
    );
    assert_eq!(
        defs,
        vec![
            ("O".to_string(), "O.quoted-key".to_string()),
            ("O".to_string(), "O.ok".to_string())
        ],
        "{defs:?}"
    );
}

// Review of #200: a property never takes the id of a declaration of the file.
#[test]
fn property_steps_aside_for_a_later_function() {
    let (nodes, edges) = resolved(
        "export interface Options { workers: number }\n\
         export function Options_workers(): number { return 1; }\n\
         export function caller() { return Options_workers(); }\n",
    );
    assert!(
        nodes.contains(&"Options_workers()".to_string()),
        "{nodes:?}"
    );
    assert!(nodes.contains(&"Options.workers".to_string()), "{nodes:?}");
    assert!(
        edges.contains(&(
            "caller()".into(),
            "calls".into(),
            "Options_workers()".into()
        )),
        "{edges:?}"
    );
    assert!(
        !edges
            .iter()
            .any(|e| e.1 == "calls" && e.2 == "Options.workers")
    );
}

#[test]
fn property_steps_aside_for_a_later_interface() {
    let (nodes, _) = resolved(
        "export interface ApiErrorResponseDto { details?: ApiErrorResponseDto_details }\n\
         export interface ApiErrorResponseDto_details { code: number }\n",
    );
    assert!(
        nodes.contains(&"ApiErrorResponseDto_details".to_string()),
        "{nodes:?}"
    );
    assert!(
        nodes.contains(&"ApiErrorResponseDto.details".to_string()),
        "{nodes:?}"
    );
}

// Review of #200: with interface and class merging the class method keeps node, def and call.
#[test]
fn merged_class_method_wins_over_a_property() {
    let (nodes, edges) = resolved(
        "export interface Store { get: (k: string) => number }\n\
         export class Store {\n  get(k: string): number { return 1; }\n  other() { return this.get(\"x\"); }\n}\n",
    );
    assert!(nodes.contains(&"Store.get()".to_string()), "{nodes:?}");
    assert!(
        edges.contains(&("Store.other()".into(), "calls".into(), "Store.get()".into())),
        "{edges:?}"
    );
}

#[test]
fn merged_interfaces_repeat_a_property_once() {
    let defs = defines("interface A { x: number }\ninterface A { x: number; y: number }\n");
    assert_eq!(defs.len(), 2, "{defs:?}");
}
