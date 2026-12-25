//! #561, #399, #400, #430: JS/TS declarations and calls that upstream drops.

use std::collections::BTreeSet;

use crate::extract::{file_from_bytes, resolve};

type Labels = BTreeSet<String>;
type Calls = BTreeSet<(String, String)>;

/// Node labels and `calls` edges; a target in another file is `file:label`.
fn graph(srcs: &[(&str, &str)]) -> (Labels, Calls) {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    let ext = resolve(&results, &files, 1);
    let node = |id: &str| ext.nodes.iter().find(|n| n.id == id);
    let calls = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .filter_map(|e| {
            let (s, t) = (node(&e.source)?, node(&e.target)?);
            let other = if s.source_file == t.source_file {
                String::new()
            } else {
                format!("{}:", t.source_file)
            };
            Some((s.label.to_string(), format!("{other}{}", t.label)))
        })
        .collect();
    (
        ext.nodes.iter().map(|n| n.label.to_string()).collect(),
        calls,
    )
}

fn call(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

#[test]
fn a_const_that_is_not_exported_has_a_node_and_no_call_binds_to_it() {
    let (nodes, calls) = graph(&[
        (
            "a.ts",
            "const limit = 5; let server; const name2 = () => 1;\nconst fs = require('node:fs').promises;",
        ),
        ("b.ts", "function run() { limit(); }"),
    ]);
    assert!(
        nodes.contains("limit") && nodes.contains("server"),
        "{nodes:?}"
    );
    assert!(!nodes.contains("fs"), "{nodes:?}");
    assert!(calls.is_empty(), "{calls:?}");
}

#[test]
fn a_field_function_calls_its_own_nested_function() {
    let (_, calls) = graph(&[
        (
            "a.js",
            "class A { f = () => { function inner() {} inner(); } }",
        ),
        ("b.js", "export function inner() {}"),
    ]);
    assert_eq!(calls, [call("A.f()", "inner()")].into(), "{calls:?}");
}

#[test]
fn an_exported_wrapper_call_is_a_function() {
    let (nodes, calls) = graph(&[(
        "a.ts",
        "function wrap(f) { return f } function save() {}\n\
         exports.put = wrap(async (req) => { save(); });\n\
         module.exports.get = wrap(() => save()) as any;\n\
         exports.plain = wrap(save);",
    )]);
    assert!(calls.contains(&call("put()", "save()")), "{calls:?}");
    assert!(calls.contains(&call("get()", "save()")), "{calls:?}");
    assert!(!nodes.contains("plain()"), "{nodes:?}");
}

#[test]
fn a_field_destructured_from_this_has_the_field_type() {
    let (_, calls) = graph(&[(
        "a.ts",
        "export class Repo { save() {} }\n\
         export class Other { save() {} }\n\
         export class S {\n\
           repo: Repo; other: Other;\n\
           run() { const { repo, other: o } = this; repo.save(); o.save(); }\n\
           early() { late.save(); const { repo: late } = this; }\n\
         }",
    )]);
    let save = calls.iter().filter(|c| c.0 == "S.run()").count();
    assert_eq!(save, 2, "{calls:?}");
    assert!(!calls.iter().any(|c| c.0 == "S.early()"), "{calls:?}");
}

#[test]
fn a_wrapped_export_keeps_what_its_closures_declare() {
    let (nodes, calls) = graph(&[(
        "a.js",
        "function api() {}\n\
         exports.Repo = (function () { class Repo { save() { api(); } } return Repo })();\n\
         exports.put = wrap(() => { class Box { open() {} } Old.prototype.go = function () {}; });",
    )]);
    for l in ["Repo", "Repo.save()", "put()", "Box", "Box.open()"] {
        assert!(nodes.contains(l), "{l}: {nodes:?}");
    }
    assert!(calls.contains(&call("Repo.save()", "api()")), "{calls:?}");
}

#[test]
fn a_const_steps_aside_for_a_stub_and_for_another_spelling() {
    let (nodes, _) = graph(&[(
        "a.ts",
        "let component; @Component() class Host {}\nconst thing = 1; class Thing {}",
    )]);
    for l in ["component", "Component", "thing", "Thing"] {
        assert!(nodes.contains(l), "{l}: {nodes:?}");
    }
}

#[test]
fn the_methods_of_a_const_value_have_nodes() {
    let (nodes, calls) = graph(&[(
        "a.ts",
        "function helper() {}\n\
         const api = { run() { helper(); }, deep: { no() {} } } as const;\n\
         export const CE = class { cn() {} };",
    )]);
    assert!(
        nodes.contains("api.run()") && nodes.contains("CE.cn()"),
        "{nodes:?}"
    );
    assert!(!nodes.contains("api.no()"), "{nodes:?}");
    assert!(calls.contains(&call("api.run()", "helper()")), "{calls:?}");
}

#[test]
fn the_methods_of_a_class_field_belong_to_the_field() {
    let (nodes, calls) = graph(&[(
        "a.ts",
        "function helper() {}\n\
         class C {\n\
           h = { onX() { helper(); } };\n\
           static I = class { im() {} };\n\
           t: { tm(): void };\n\
           f: { fm(): void } = () => {};\n\
         }\n\
         var a1: { m1(): void } = () => {};",
    )]);
    for l in ["C.h.onX()", "C.I.im()", "C.t.tm()", "C.f.fm()", "a1.m1()"] {
        assert!(nodes.contains(l), "{l}: {nodes:?}");
    }
    assert!(
        !nodes.contains("C.onX()") && !nodes.contains("onX()"),
        "{nodes:?}"
    );
    assert!(calls.contains(&call("C.h.onX()", "helper()")), "{calls:?}");
}

#[test]
fn a_type_literal_inside_a_type_argument_makes_no_method() {
    let (nodes, _) = graph(&[(
        "a.tsx",
        "const Dlg: React.FC<{ onOpen(): void }> = () => null;",
    )]);
    assert!(!nodes.iter().any(|n| n.contains("onOpen")), "{nodes:?}");
}

#[test]
fn a_fields_method_never_takes_a_class_methods_id() {
    let (nodes, _) = graph(&[(
        "a.ts",
        "class C { on = { click() {} }; on_click() {} 'h' = { x() {} }; }",
    )]);
    for l in [".on_click()", "C.on.click()", "C.h", "C.h.x()"] {
        assert!(
            nodes.iter().any(|n| n == l || n.ends_with(l)),
            "{l}: {nodes:?}"
        );
    }
}

#[test]
fn a_member_call_on_a_functions_own_require_binds_through_the_module() {
    let (_, calls) = graph(&[
        (
            "a.js",
            "function run() { const k = require('./g'); k.go(); }\n\
             function other(k) { k.go(); }\n\
             function far() { if (x) { const k = require('./h'); } k.go(); }",
        ),
        ("g.js", "export function go() {}"),
        ("h.js", "export function go() {}"),
    ]);
    assert_eq!(calls, [call("run()", "g.js:go()")].into(), "{calls:?}");
}

#[test]
fn a_local_require_hides_a_default_import_of_the_same_name() {
    let (_, calls) = graph(&[
        (
            "a.js",
            "import k from './m';\n\
             function run() { const k = require('./g'); k.go(); }\n\
             function miss() { const k = require('./none'); k.go(); }",
        ),
        ("m.js", "export default { go() {} };"),
        ("g.js", "export function go() {}"),
    ]);
    assert_eq!(calls, [call("run()", "g.js:go()")].into(), "{calls:?}");
}

#[test]
fn a_member_or_const_closure_calls_its_own_nested_function() {
    let (nodes, calls) = graph(&[
        (
            "a.js",
            "exports.x = function () { function inner() {} inner(); };\n\
             const y = wrap(() => { function other() {} other(); });\n\
             function F() { function deep() {} this.m = () => { deep(); }; }\n",
        ),
        (
            "b.js",
            "export function inner() {}\nexport function other() {}\nexport function deep() {}\n",
        ),
    ]);
    assert!(nodes.contains("inner()"), "{nodes:?}");
    for (from, to) in [("x()", "inner()"), ("y", "other()"), ("F.m()", "deep()")] {
        assert!(calls.contains(&call(from, to)), "{calls:?}");
    }
    assert!(!calls.iter().any(|(_, t)| t.contains("b.js")), "{calls:?}");
}

#[test]
fn a_nested_function_of_one_closure_does_not_take_a_sibling_closures_call() {
    let (_, calls) = graph(&[
        (
            "a.js",
            "import { run } from './run';\n\
             const app = compose(() => { function run() {} run(); }, () => { run(); });\n",
        ),
        ("run.js", "export function run() {}\n"),
    ]);
    assert!(calls.contains(&call("app", "run.js:run()")), "{calls:?}");
}

#[test]
fn an_import_probes_upstream_order_and_a_function_owns_its_require() {
    crate::extract::kinds::register_kinds();
    let srcs = [
        (
            "a.ts",
            "import './order';\nfunction load() { const g = require('./g'); }\nrequire('./h');\n",
        ),
        ("order.tsx", ""),
        ("order.mts", ""),
        ("g.ts", ""),
        ("h.ts", ""),
    ];
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    let ext = resolve(&results, &files, 1);
    let node = |id: &str| ext.nodes.iter().find(|n| n.id == id);
    let got: Vec<String> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "imports_from")
        .filter_map(|e| {
            Some(format!(
                "{} {}",
                node(&e.source)?.label,
                node(&e.target)?.label
            ))
        })
        .collect();
    for want in ["a.ts order.tsx", "load() g.ts", "a.ts h.ts"] {
        assert!(got.iter().any(|g| g == want), "{want}: {got:?}");
    }
    assert!(!got.iter().any(|g| g == "a.ts g.ts"), "{got:?}");
}

#[test]
fn a_factory_that_always_returns_new_types_its_result() {
    let (_, calls) = graph(&[
        (
            "svc.ts",
            "export class Svc { run() {} }\n\
             export class Other { run() {} }\n\
             export function makeSvc() { return new Svc(); }\n\
             export const arrow = () => new Svc();\n\
             export function either(x) { if (x) return new Svc(); return new Other(); }\n\
             export async function later() { return new Svc(); }\n",
        ),
        ("o.ts", "export class Third { run() {} }"),
        (
            "a.ts",
            "import { makeSvc, arrow, either, later } from './svc';\n\
             function a() { const s = makeSvc(); s.run(); }\n\
             function b() { const s = arrow(); s.run(); }\n\
             function c() { const s = either(1); s.run(); }\n\
             function d() { const s = later(); s.run(); }\n",
        ),
    ]);
    let typed: Vec<&str> = calls
        .iter()
        .filter(|(_, t)| t.ends_with(".run()"))
        .map(|(s, _)| s.as_str())
        .collect();
    assert_eq!(typed, ["a()", "b()"], "{calls:?}");
}
