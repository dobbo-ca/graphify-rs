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

fn labels(file: &str, src: &str) -> Vec<(String, String)> {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes(file, src.as_bytes());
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

// Review of #198: a field never takes the id of a later declaration; it steps aside.
#[test]
fn field_does_not_take_the_id_of_a_later_function() {
    crate::extract::kinds::register_kinds();
    let src = "export class Other { size = 1; }\nexport function Other_size() { return 3; }\nexport function useIt() { return Other_size(); }\n";
    let results = vec![file_from_bytes("src/store.ts", src.as_bytes())];
    let files = vec!["src/store.ts".to_string()];
    let ext = crate::extract::resolve(&results, &files, 1);
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.clone())
    };
    let edges: Vec<_> = ext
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
    assert!(
        ext.nodes.iter().any(|n| n.label == "Other_size()"),
        "{edges:?}"
    );
    assert!(
        ext.nodes.iter().any(|n| n.label == "Other.size"),
        "{edges:?}"
    );
    assert!(
        edges.contains(&("useIt()".into(), "calls".into(), "Other_size()".into())),
        "{edges:?}"
    );
    assert!(!edges.iter().any(|e| e.1 == "calls" && e.2 == "Other.size"));
}

// Review of #198: every field gets a node, even when a method or another field took its id.
#[test]
fn every_field_gets_a_node() {
    let d = labels(
        "src/s.ts",
        "class Store { static create = 1; #items = []; items() {} create() {} secret = 0; #secret = 1; }\n",
    );
    for f in ["create", "#items", "secret", "#secret"] {
        assert!(
            d.contains(&("Store".into(), format!("Store.{f}"))),
            "{f}: {d:?}"
        );
    }
    assert_eq!(d.len(), 4, "{d:?}");
}

// Review of #198: `.tsx`, `.mts`, `.cts`, abstract and declare fields; quoted keys lose their
// quotes; computed and numeric keys are no fields.
#[test]
fn field_kinds_and_extensions() {
    for f in ["src/a.tsx", "src/a.mts", "src/a.cts"] {
        let d = labels(
            f,
            "abstract class A { abstract ab: number; declare dc: string; 'q-key': number; [Symbol.iterator] = 1; 42 = 2; real = 3; }\n",
        );
        for n in ["ab", "dc", "q-key", "real"] {
            assert!(
                d.contains(&("A".into(), format!("A.{n}"))),
                "{f} {n}: {d:?}"
            );
        }
        assert_eq!(d.len(), 4, "{f}: {d:?}");
    }
}

// Review of #198: a decorated field sits on its name's line, not the decorator's.
#[test]
fn decorated_field_is_on_the_name_line() {
    crate::extract::kinds::register_kinds();
    let src = "class D {\n  @Prop({\n    a: 1,\n  })\n  status!: number;\n}\n";
    let r = file_from_bytes("src/d.ts", src.as_bytes());
    let n = r.nodes.iter().find(|n| n.label == "D.status").unwrap();
    assert_eq!(n.source_location, "L5");
}

// Review of #198: an unresolved decorator's stub node has the id `make_id(file, name)`; a field
// must step aside from it, or the stub is relabelled and its `references` edges are lost.
#[test]
fn field_does_not_take_the_id_of_a_decorator_stub() {
    crate::extract::kinds::register_kinds();
    let src = "import { Api_prop } from 'some-decorators';\nexport class Api { prop = 1; }\n@Api_prop\nexport class Handler {}\n";
    let results = vec![file_from_bytes("src/dext.ts", src.as_bytes())];
    let ext = crate::extract::resolve(&results, &["src/dext.ts".to_string()], 1);
    let stub = ext
        .nodes
        .iter()
        .find(|n| n.id == "src_dext_ts_api_prop")
        .expect("stub node");
    assert_eq!(stub.label, "Api_prop");
    assert!(
        ext.edges
            .iter()
            .any(|e| e.relation.as_str() == "references" && e.target == stub.id),
        "the decorator's references edge"
    );
    assert!(ext.nodes.iter().any(|n| n.label == "Api.prop"));
}

// Review of #198: a field whose `<id>_field` is taken too still gets a node.
#[test]
fn field_steps_aside_more_than_once() {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes("src/a.ts", b"class A { x() {} x = 2; x_field() {} }\n");
    assert!(r.nodes.iter().any(|n| n.label == "A.x"), "{:?}", r.nodes);
}
