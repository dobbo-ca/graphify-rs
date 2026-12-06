//! TS calls through typed fields and constructor parameter properties
//! (graphify-rs-0td.1, graphify-rs-0gc.85). Upstream 0.9.127 `engine.py:6416`
//! `_ts_receiver_type_table`: the call binds to the declared type's method, so a field typed by
//! an interface binds to the interface method, not to an implementer.

use std::collections::BTreeSet;

use crate::extract::{file_from_bytes, resolve};

fn calls(srcs: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    let ext = resolve(&results, &files, 1);
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.clone())
    };
    ext.edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .map(|e| (label(&e.source), label(&e.target)))
        .collect()
}

const SRC: &str = r#"
export interface Row { id: number }
export interface StoreIface { fetchRows(): Row[] }
export class MemStore implements StoreIface { fetchRows(): Row[] { return []; } }
export interface WorkersOpts { size(): number }
export class Stack { compute() { return 1; } }
export class Service {
  stack = new Stack();
  typed: StoreIface;
  constructor(private store: StoreIface, private opts: WorkersOpts) {}
  run() { this.store.fetchRows(); this.opts.size(); this.stack.compute(); this.typed.fetchRows(); }
}
export class Other {
  private s: Stack | null = null;
  viaField() { this.s!.compute(); }
}
"#;

#[test]
fn typed_fields_bind_to_the_declared_type_method() {
    let c = calls(&[("src/a.ts", SRC)]);
    let has = |a: &str, b: &str| c.contains(&(a.to_string(), b.to_string()));
    assert!(has("Service.run()", "StoreIface.fetchRows()"), "{c:?}");
    assert!(has("Service.run()", "WorkersOpts.size()"), "{c:?}");
    assert!(has("Service.run()", "Stack.compute()"), "{c:?}");
    assert!(
        !has("Service.run()", "MemStore.fetchRows()"),
        "an interface-typed field must not bind to an implementer: {c:?}"
    );
}

#[test]
fn typed_field_binds_across_files_through_an_import() {
    let c = calls(&[
        (
            "src/types.ts",
            "export interface StoreIface { fetchRows(): number[] }\n",
        ),
        (
            "src/svc.ts",
            "import { StoreIface } from './types';\nexport class Svc { constructor(private store: StoreIface) {}\n run() { this.store.fetchRows(); } }\n",
        ),
    ]);
    assert!(
        c.contains(&("Svc.run()".into(), "StoreIface.fetchRows()".into())),
        "{c:?}"
    );
}
