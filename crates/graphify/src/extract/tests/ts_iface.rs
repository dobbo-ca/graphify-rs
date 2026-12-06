//! TS interface method signatures and abstract methods with a body (graphify-rs-a9n.11).
//! Upstream 0.9.127 `extract.py:1616` lists `method_signature` and `abstract_method_signature`
//! as function types, so `interface I { m(): T }` gives a method node owned by `I`.

use crate::extract::file_from_bytes;

fn labels_and_edges(src: &str) -> (Vec<String>, Vec<(String, String, String)>) {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes("src/s.ts", src.as_bytes());
    let label = |id: &str| {
        r.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.clone())
    };
    let nodes = r.nodes.iter().map(|n| n.label.clone()).collect();
    let edges = r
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
fn interface_method_signature_is_a_method_node() {
    let (nodes, edges) = labels_and_edges(
        "interface Row { id: number }\n\
         export interface StoreIface { fetchRows(): Row[]; name: string; close?(): void }\n",
    );
    assert!(
        nodes.contains(&"StoreIface.fetchRows()".into()),
        "{nodes:?}"
    );
    assert!(nodes.contains(&"StoreIface.close()".into()), "{nodes:?}");
    assert!(
        edges.contains(&(
            "StoreIface".into(),
            "contains".into(),
            "StoreIface.fetchRows()".into()
        )),
        "{edges:?}"
    );
    // The signature's types still reference their names.
    assert!(!nodes.contains(&"StoreIface.name()".into()));
}

#[test]
fn abstract_method_with_a_body_is_a_method_node() {
    let (nodes, _) = labels_and_edges(
        "export abstract class Base { abstract go(): void; abstract stop() {} }\n",
    );
    assert!(nodes.contains(&"Base.go()".into()), "{nodes:?}");
    assert!(nodes.contains(&"Base.stop()".into()), "{nodes:?}");
}

/// Resolved `(source label, relation, target label)` of every edge of a corpus.
fn resolved(srcs: &[(&str, &str)]) -> Vec<(String, String, String)> {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    let ext = crate::extract::resolve(&results, &files, 1);
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.clone())
    };
    ext.edges
        .iter()
        .map(|e| {
            (
                label(&e.source),
                e.relation.as_str().to_string(),
                label(&e.target),
            )
        })
        .collect()
}

// Review of #184: an interface method is no name-based call target (a call on an untyped
// `client.files.post()` must not bind to the `post` of an interface the file imports from).
#[test]
fn interface_methods_are_no_name_based_call_targets() {
    let edges = resolved(&[
        (
            "files/index.ts",
            "export interface FilesRequestBuilder { post(body: string): Promise<void>; }\n",
        ),
        (
            "files/abort/index.ts",
            "export interface AbortRequestBuilder { post(): Promise<void>; }\nexport const AbortMeta = 1;\n",
        ),
        (
            "app.ts",
            "import { AbortMeta } from \"./files/abort/index\";\ndeclare const client: any;\nexport function createFile() { return client.files.post(\"x\"); }\n",
        ),
    ]);
    assert!(
        !edges
            .iter()
            .any(|e| e.1 == "calls" && e.2.ends_with(".post()")),
        "{edges:?}"
    );
}

// Review of #184: a backtick name in markdown binds as on main: not to an interface signature,
// and an interface signature does not make the name of a class method ambiguous.
#[test]
fn interface_methods_are_no_markdown_symbols() {
    let edges = resolved(&[
        (
            "a.ts",
            "export interface JsonResponse { status(code: number): void; }\n",
        ),
        ("NOTES.md", "# Notes\n\n| col |\n|---|\n| `status` |\n"),
    ]);
    assert!(
        !edges
            .iter()
            .any(|e| e.0 == "NOTES.md" && e.2.ends_with(".status()")),
        "{edges:?}"
    );
    let edges = resolved(&[
        (
            "s.ts",
            "export interface StoreIface { fetchRows(): number[]; }\nexport class Store implements StoreIface { fetchRows() { return []; } }\n",
        ),
        // graphify-rs-0gc.8 (B08, D-044): a bare method span binds only with evidence, so the
        // document also mentions its owner `Store`.
        (
            "README.md",
            "# R\n\nCall `Store` and `fetchRows` to read rows.\n",
        ),
    ]);
    assert!(
        edges
            .iter()
            .any(|e| e.1 == "references" && e.2 == "Store.fetchRows()"),
        "{edges:?}"
    );
}

// Review of #184: with declaration merging the class's method keeps its node and location
// (the interface signature is first in the file); overloads add one `contains` edge.
#[test]
fn merged_class_method_keeps_its_location_and_overloads_one_edge() {
    crate::extract::kinds::register_kinds();
    let src = "interface Store { fetchRows(): void }\nclass Store { fetchRows() { return 1; } }\ninterface Repo { find(a: string): void; find(a: number): void; }\n";
    let r = file_from_bytes("src/m.ts", src.as_bytes());
    let n = r
        .nodes
        .iter()
        .find(|n| n.label == "Store.fetchRows()")
        .unwrap();
    assert_eq!(n.source_location, "L2");
    assert!(
        r.defs.iter().any(|d| d.id == n.id),
        "the class method keeps its def"
    );
    let find = r.nodes.iter().find(|n| n.label == "Repo.find()").unwrap();
    let k = r
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "contains" && e.target == find.id)
        .count();
    assert_eq!(k, 1);
}

// Review of #184: a signature never takes another node's id, whatever the declaration order;
// it steps aside, so no call binds to an interface node by accident.
#[test]
fn interface_signature_steps_aside_from_other_nodes() {
    crate::extract::kinds::register_kinds();
    let before = "export function foo_bar() { return 1; }\nexport interface Foo { bar(): Y }\n";
    let after = "export interface Foo { bar(): Y }\nexport function foo_bar() { return 1; }\n";
    let cls = "class Foo_bar { baz() {} }\ninterface Foo { bar_baz(): Y }\n";
    for (name, src, own, own_label) in [
        ("before", before, "src_o_ts_foo_bar", "foo_bar()"),
        ("after", after, "src_o_ts_foo_bar", "foo_bar()"),
        ("class", cls, "src_o_ts_foo_bar_baz", "Foo_bar.baz()"),
    ] {
        let r = file_from_bytes("src/o.ts", src.as_bytes());
        let n = r.nodes.iter().find(|n| n.id == own).unwrap();
        assert_eq!(n.label, own_label, "{name}");
        assert!(
            r.nodes.iter().any(|n| n.label.starts_with("Foo.bar")),
            "{name}: {:?}",
            r.nodes
        );
        // The stepped-aside signature's refs are its own, not the other node's.
        assert!(
            !r.type_refs
                .iter()
                .any(|t| t.from_id == own && t.name == "Y"),
            "{name}"
        );
        assert!(r.type_refs.iter().any(|t| t.name == "Y"), "{name}");
    }
}

// Review of #184: the type refs of a signature are rewritten from the placeholder to the final
// node id, also when the node steps aside.
#[test]
fn signature_type_refs_belong_to_the_final_node_id() {
    crate::extract::kinds::register_kinds();
    let src = "export function foo_bar() {}\nexport interface Foo { bar(): Y; bar_baz(x: Z): void }\nexport interface StoreIface { fetchRows(): Row[] }\n";
    let r = file_from_bytes("src/o.ts", src.as_bytes());
    let from = |name: &str| {
        r.type_refs
            .iter()
            .filter(|t| t.name == name)
            .map(|t| t.from_id.clone())
            .collect::<Vec<_>>()
    };
    // `foo_bar` is taken by the function, so `Foo.bar()` steps aside.
    assert_eq!(from("Y"), vec!["src_o_ts_foo_bar_sig".to_string()]);
    assert_eq!(
        from("Row"),
        vec!["src_o_ts_storeiface_fetchrows".to_string()]
    );
    assert!(
        r.type_refs.iter().all(|t| !t.from_id.starts_with('\0')),
        "no placeholder left: {:?}",
        r.type_refs
    );
    // Resolved: the edge from the method node to an imported type.
    let edges = resolved(&[
        ("src/row.ts", "export interface Row { id: number }\n"),
        (
            "src/s.ts",
            "import { Row } from './row';\nexport interface StoreIface { fetchRows(): Row[] }\n",
        ),
    ]);
    assert!(
        edges.contains(&(
            "StoreIface.fetchRows()".into(),
            "references".into(),
            "Row".into()
        )),
        "{edges:?}"
    );
}
