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

const REPO: &str = "export class Repo { save() {} static staticSave() {} }";

/// Who calls `Repo.staticSave()` of `repo.ts` in a file that holds `src`.
fn static_callers(src: &str) -> Vec<String> {
    let (_, calls) = graph(&[("repo.ts", REPO), ("a.ts", src)]);
    calls.into_iter().map(|(s, _)| s).collect()
}

// Upstream 0.9.133 `test_ts_receiver_member_calls.py` (#5928).
#[test]
fn a_binding_of_the_name_hides_the_imported_class() {
    for run in [
        "export function run(Repo) { Repo.staticSave(); }",
        "export function run(Repo: Missing) { Repo.staticSave(); }",
        "export const run = (Repo) => { Repo.staticSave(); };",
        "export function run() { const Repo = pick(); Repo.staticSave(); }",
        "export function run(xs) { for (const Repo of xs) { Repo.staticSave(); } }",
        "export function run(Repo) { xs.forEach(() => Repo.staticSave()); }",
        "export function run() { try {} catch (Repo) { Repo.staticSave(); } }",
        "export const run = function Repo() { Repo.staticSave(); };",
        "export function run() { go(function Repo() { Repo.staticSave(); }); }",
        "export function run() { go(function* Repo() { Repo.staticSave(); }); }",
        "var Repo = pick();\nexport function run() { Repo.staticSave(); }",
        "export var Repo = pick();\nexport function run() { Repo.staticSave(); }",
        "function Repo() {}\nexport function run() { Repo.staticSave(); }",
    ] {
        let got = static_callers(&format!("import {{ Repo }} from './repo';\n{run}\n"));
        assert!(got.is_empty(), "{run}: {got:?}");
    }
}

#[test]
fn a_name_that_can_be_the_class_still_binds() {
    let run = "export function run() { Repo.staticSave(); }";
    for src in [
        format!("import {{ Repo }} from './repo';\n{run}"),
        format!("import {{ Repo }} from './repo';\nfunction other(Repo) {{}}\n{run}"),
        format!("const Repo = require('./repo').Repo;\n{run}"),
        format!("const {{ Repo }} = require('./repo');\n{run}"),
        format!("const lib = require('./repo');\nconst {{ Repo }} = lib;\nimport './repo';\n{run}"),
        format!("import * as ns from './repo';\nconst Repo = ns.Repo;\n{run}"),
        "import type { Repo } from './repo';\nexport async function run() { \
         const { Repo } = await import('./repo'); Repo.staticSave(); }"
            .to_string(),
        // A decorator and a default value bind no name.
        "import { Repo } from './repo';\nexport function run(a = Repo) { Repo.staticSave(); }"
            .to_string(),
    ] {
        assert_eq!(static_callers(&src), ["run()"], "{src}");
    }
    let got = static_callers(
        "import { Repo } from './repo';\n\
         class S { constructor(@Inject(Repo) private r: any) { Repo.staticSave(); } }",
    );
    assert_eq!(got, ["S.constructor()"]);
    // The class itself, inside it and in a namespace, and a member the file gives a value.
    for (src, want) in [
        (
            "class Repo { static s() {} static run() { Repo.s(); } }",
            call("Repo.run()", "Repo.s()"),
        ),
        (
            "namespace N { export class Repo { static s() {} } export function run() { Repo.s(); } }",
            call("run()", "Repo.s()"),
        ),
        (
            "export const Api = {};\nApi.put = function () {};\nexport function run() { Api.put(); }",
            call("run()", "Api.put()"),
        ),
    ] {
        let (_, calls) = graph(&[("a.ts", src)]);
        assert_eq!(calls, [want].into(), "{src}");
    }
}

// Upstream 0.9.133 `test_capitalized_this_field_is_not_a_type_qualified_call` (#6124).
#[test]
fn a_capitalised_this_field_is_not_the_class_of_that_name() {
    let (_, calls) = graph(&[
        ("room.ts", "export class GameRoom { endGame() {} }"),
        (
            "manager.ts",
            "import type { GameRoom } from './room';\n\
             class Host { static endGame() {} }\n\
             export class Manager {\n\
               constructor(private Host: GameRoom) {}\n\
               disconnect() { this.Host.endGame(); }\n\
               direct() { Host.endGame(); }\n\
             }\n\
             export class Untyped { Host: any; run() { this.Host.endGame(); } }\n\
             export function loose(this: any, Host: GameRoom) { this.Host.endGame(); }",
        ),
    ]);
    assert_eq!(
        calls,
        [
            call("Manager.disconnect()", "room.ts:GameRoom.endGame()"),
            call("Manager.direct()", "Host.endGame()"),
        ]
        .into()
    );
}

// Upstream 0.9.133 `test_ts_static_this_method_does_not_bind_instance_only_base_method` (#6056).
#[test]
fn an_inherited_member_of_a_static_this_is_static() {
    let (_, calls) = graph(&[
        (
            "base.ts",
            "export class Base { instanceOnly() {} static shared() {} }",
        ),
        (
            "child.ts",
            "import { Base } from './base';\n\
             export class Child extends Base {\n\
               static callInstance() { this.instanceOnly(); }\n\
               static callStatic() { this.shared(); }\n\
               run() { this.instanceOnly(); this.shared(); }\n\
             }",
        ),
    ]);
    assert_eq!(
        calls,
        [
            call("Child.callStatic()", "base.ts:Base.shared()"),
            call("Child.run()", "base.ts:Base.instanceOnly()"),
        ]
        .into()
    );
}

/// A static and an instance member of one name share a node, in either order.
#[test]
fn a_member_that_is_static_and_instance_fits_both() {
    for swap in [false, true] {
        let pair = |a: &str, b: &str| {
            if swap {
                format!("{b} {a}")
            } else {
                format!("{a} {b}")
            }
        };
        let compare = pair("compare(o: any) {}", "static compare(a: any, b: any) {}");
        let base =
            format!("export class Base {{ {compare} protected log() {{}} static create() {{}} }}");
        let from = pair("static from() { this.create(); }", "from() { this.log(); }");
        let child = format!(
            "import {{ Base }} from './base';\nexport class V extends Base {{ {from}\n\
             static sort(xs: any[]) {{ return xs.sort((a, b) => this.compare(a, b)); }}\n\
             gt(o: any) {{ return this.compare(o); }} }}"
        );
        let (_, calls) = graph(&[("base.ts", &base), ("c.ts", &child)]);
        assert_eq!(
            calls,
            [
                call("V.sort()", "base.ts:Base.compare()"),
                call("V.gt()", "base.ts:Base.compare()"),
                call("V.from()", "base.ts:Base.create()"),
                call("V.from()", "base.ts:Base.log()"),
            ]
            .into(),
            "swap: {swap}"
        );
    }
}

#[test]
fn a_class_of_a_function_scope_is_the_class() {
    let (_, calls) = graph(&[(
        "a.js",
        "(function () { class Mod { static s() {} } function run() { Mod.s(); }\n\
         class Two { static t() { Mod.s(); Two.u(); } static u() {} } })();",
    )]);
    assert_eq!(
        calls,
        [
            call("run()", "Mod.s()"),
            call("Two.t()", "Mod.s()"),
            call("Two.t()", "Two.u()"),
        ]
        .into()
    );
    let cb = "describe('x', () => { class Repo { static staticSave() {} }\n\
              function run() { Repo.staticSave(); } });";
    // The local class, not the imported one.
    for src in [
        cb.to_string(),
        format!("import {{ Repo }} from './repo';\n{cb}"),
    ] {
        let (_, calls) = graph(&[("repo.ts", REPO), ("a.ts", &src)]);
        assert_eq!(calls, [call("run()", "Repo.staticSave()")].into(), "{src}");
    }
    // A local class without the member names no other class's.
    let got = static_callers(
        "import { Repo } from './repo';\n\
         export function run() { class Repo { static other() {} } Repo.staticSave(); }",
    );
    assert!(got.is_empty(), "{got:?}");
}

// Upstream 0.9.133 `test_js_require_in_expression.py` (#5731, #5799).
#[test]
fn a_require_anywhere_in_a_function_is_the_functions_import() {
    crate::extract::kinds::register_kinds();
    let imports = |main: &str| {
        let srcs = [
            ("h.cjs", "module.exports = { name: 'h' };"),
            ("main.cjs", main),
        ];
        let results: Vec<_> = srcs
            .iter()
            .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
            .collect();
        let ext = resolve(&results, &srcs.map(|(f, _)| f.to_string()), 1);
        let mut got: Vec<String> = ext
            .edges
            .iter()
            .filter(|e| e.relation.as_str() == "imports_from")
            .map(|e| format!("{} {}", e.source, e.target))
            .collect();
        got.sort();
        got
    };
    for body in [
        "return require('./h.cjs');",
        "use(require('./h.cjs'));",
        "return [require('./h.cjs')];",
        "require('./h.cjs');",
        "const a = require('./h.cjs'); return a;",
    ] {
        let got = imports(&format!("function lazy() {{ {body} }}"));
        assert_eq!(got, ["main_cjs_lazy h_cjs"], "{body}");
    }
    for top in [
        "use(require('./h.cjs'));",
        "const o = { f: require('./h.cjs') };",
        "let g; g = require('./h.cjs').value;",
    ] {
        assert_eq!(imports(top), ["main_cjs h_cjs"], "{top}");
    }
    let none = "const mods = [require(name), require.resolve('./h.cjs'), o.require('./h.cjs')];";
    assert_eq!(imports(none), Vec::<String>::new());
}

/// The `(target file, method)` calls of `run()` in `main.ts`, which holds `src`, beside a
/// `base.ts` with the classes `Base` and `Child`.
fn made(src: &str) -> Vec<String> {
    let (_, calls) = graph(&[
        (
            "base.ts",
            "export class Base { ping() { return 1; } }\nexport class Child extends Base {}\n",
        ),
        ("main.ts", src),
    ]);
    (calls.into_iter())
        .filter(|(s, t)| s.ends_with("run()") && t.ends_with(".ping()"))
        .map(|(_, t)| t)
        .collect()
}

// Upstream 0.9.133 `test_ts_new_chained_calls.py` (#863).
#[test]
fn a_method_called_on_a_new_expression_binds_to_its_class() {
    for src in [
        "import { Base } from './base';\nexport function run() { return new Base().ping(); }",
        "import { Base } from './base';\nexport function run() { return (new Base()).ping(); }",
        "import { Base as B } from './base';\nexport function run() { return new B().ping(); }",
        "import { Child } from './base';\nexport function run() { return new Child().ping(); }",
        "import * as ns from './base';\nexport function run() { return new ns.Base().ping(); }",
        "import * as ns from './base';\n\
         export function run() { const Base = 1; return new ns.Base().ping(); }",
    ] {
        assert_eq!(made(src), ["base.ts:Base.ping()"], "{src}");
    }
    assert_eq!(
        made("class Own { ping() {} }\nexport function run() { return new Own().ping(); }"),
        ["Own.ping()"]
    );
    for src in [
        "import { Base } from './base';\nexport function run(Base) { return new Base().ping(); }",
        "import * as ns from './base';\nexport function run(ns) { return new ns.Base().ping(); }",
        "export function run() { return new Base().ping(); }",
        "import { Child } from './base';\nimport { Base } from 'ext';\n\
         export function run() { return new Base().ping(); }",
        "import { Base } from './base';\nimport * as ext from 'ext';\n\
         export function run() { return new ext.Base().ping(); }",
        "import { Base } from './base';\n\
         export class R { Base = Base; run() { return new this.Base().ping(); } }",
        "import { Base } from './base';\nexport function run(base) { return new base().ping(); }",
    ] {
        assert!(made(src).is_empty(), "{src}: {:?}", made(src));
    }
}

/// The callers of a `doThing()` where `make` is a member of the class `Svc` of `svc.ts`.
fn factory_callers(make: &str, src: &str) -> Vec<String> {
    let svc = format!(
        "export class Svc {{ {make} doThing() {{}} }}\nexport class Other {{ doThing() {{}} }}\n"
    );
    let (_, calls) = graph(&[("svc.ts", &svc), ("use.ts", src)]);
    (calls.into_iter())
        .filter(|(_, t)| t.ends_with(".doThing()"))
        .map(|(s, t)| format!("{s} {t}"))
        .collect()
}

// Upstream 0.9.133 `test_ts_receiver_member_calls.py` (#5889, #6274; #863).
#[test]
fn a_static_factory_types_its_receiver() {
    let local = "import { Svc } from './svc';\n\
                 export function run() { const s = Svc.make(); return s.doThing(); }";
    let module = "import { Svc } from './svc';\nconst s = Svc.make();\n\
                  export function run() { return s.doThing(); }";
    for make in [
        "static make(): Svc { return pick(); }",
        "static make(): Svc | null { return pick(); }",
        "static make() { return new Svc(); }",
        "static make() { return this._i || (this._i = new Svc()); }",
        "static make() { return this._i ?? (this._i = new Svc()); }",
        "static make(x) { return x ? new Svc(1) : new Svc(2); }",
    ] {
        for src in [local, module] {
            let got = factory_callers(make, src);
            assert_eq!(got, ["run() svc.ts:Svc.doThing()"], "{make} {src}");
        }
    }
    for make in [
        "static make(x) { return x ? new Svc() : new Other(); }",
        "static make() { return pick() || new Svc(); }",
        "static async make() { return new Svc(); }",
        "static get make() { return new Svc(); }",
        "static make<Svc>(): Svc { return pick(); }",
        "static make(a: 1): Svc; static make(a: 2): Other; static make(a: any): Svc { return pick(); }",
        "make(): Svc { return new Svc(); }",
    ] {
        let got = factory_callers(make, local);
        assert!(got.is_empty(), "{make}: {got:?}");
    }
    let make = "static make(): Svc { return new Svc(); }";
    for src in [
        "import { Svc } from './svc';\n\
         export function run(Svc) { const s = Svc.make(); return s.doThing(); }",
        "import { Svc } from 'ext';\nimport { Other } from './svc';\n\
         export function run() { const s = Svc.make(); return s.doThing(); }",
        "import { Svc } from './svc';\nconst factory = { make(): Svc { return new Svc(); } };\n\
         const s = factory.make();\nexport function run() { return s.doThing(); }",
    ] {
        let got = factory_callers(make, src);
        assert!(got.is_empty(), "{src}: {got:?}");
    }
}

/// Whether `x || (x = new Svc())` types the result of the factory: only an `x` that can hold
/// nothing else does.
#[test]
fn a_kept_instance_is_its_class_only_when_nothing_else_is_stored() {
    let calls = |src: &str| -> Vec<String> {
        let src = format!(
            "class Svc {{ go() {{}} }}\nclass Other {{ go() {{}} }}\n{src}\n\
             export function run() {{ const s = make(); return s.go(); }}\n\
             export function run2() {{ const s = R.make(); return s.go(); }}\n"
        );
        let (_, calls) = graph(&[("a.ts", &src)]);
        (calls.into_iter())
            .filter(|(_, t)| t.ends_with(".go()"))
            .map(|(s, t)| format!("{s} {t}"))
            .collect()
    };
    for src in [
        "let cur; function make() { return cur || (cur = new Svc()); }",
        "let cur: Svc | null = null; function make() { return cur ?? (cur = new Svc()); }\n\
         function reset() { cur = undefined; }",
    ] {
        assert_eq!(calls(src), ["run() Svc.go()"], "{src}");
    }
    for src in [
        "class R { static make() { return R.i || (R.i = new Svc()); } }",
        "class R { static #i; static make() { return this.#i ?? (this.#i = new Svc()); } }",
        "class R extends B { static i = null; static make() { return R.i || (R.i = new Svc()); } }",
    ] {
        assert_eq!(calls(src), ["run2() Svc.go()"], "{src}");
    }
    for src in [
        "function make(l) { return l || (l = new Svc()); }",
        "function make(l: Other) { return l ?? (l = new Svc()); }",
        "let cur = new Other(); function make() { return cur || (cur = new Svc()); }",
        "let cur; cur = pick(); function make() { return cur || (cur = new Svc()); }",
        "let cur; [cur] = pick(); function make() { return cur || (cur = new Svc()); }",
        "let cur; cur ||= new Other(); function make() { return cur || (cur = new Svc()); }",
        "declare let cur; function make() { return cur || (cur = new Svc()); }",
        "function make() { return cur || (cur = new Svc()); }",
        "import { o } from './o'; function make() { return o.i || (o.i = new Svc()); }",
        "class R { static make(v: Other) { return v ?? (v = new Svc()); } }",
        "let cur = new Other(); class R { static make() { return cur || (cur = new Svc()); } }",
        "class R { static i = new Other(); static make() { return R.i || (R.i = new Svc()); } }",
        "class R { static get i() { return pick(); } static make() { return R.i || (R.i = new Svc()); } }",
        "class R { static make() { return R.i || (R.i = new Svc()); } }\nR.i = pick();",
        "class R extends B { static make() { return R.i || (R.i = new Svc()); } }",
        "class R { static make() { return Q.i || (Q.i = new Svc()); } }",
    ] {
        assert!(calls(src).is_empty(), "{src}: {:?}", calls(src));
    }
}

#[test]
fn a_call_of_a_local_value_is_not_the_import_of_that_name() {
    let (_, calls) = graph(&[
        (
            "u.ts",
            "export function helper() {} export function load() {}",
        ),
        (
            "a.ts",
            "import { helper } from './u';\n\
             export function p(helper) { helper(); }\n\
             export function q() { const helper = () => 1; helper(); }\n\
             export function r() { let helper; helper = 1; helper(); }\n\
             export function s(o) { const { helper } = o; helper(); }\n\
             export function t({ a: helper }) { helper(); }\n\
             export function u() { try {} catch (helper) { helper(); } }\n\
             export function v(xs) { for (const helper of xs) helper(); }\n\
             export async function ok() { const { load } = await import('./u'); load(); }\n\
             export function ok2() { const { load } = require('./u'); load(); }\n\
             export function ok4() { [1].map(() => helper()); }",
        ),
    ]);
    let want = [
        call("ok()", "u.ts:load()"),
        call("ok2()", "u.ts:load()"),
        call("ok4()", "u.ts:helper()"),
    ];
    assert_eq!(calls, want.into(), "{calls:?}");
}

#[test]
fn a_local_that_still_reaches_the_call_target_keeps_its_edge() {
    let (_, calls) = graph(&[
        (
            "u.ts",
            "export function helper() {} export function load() {}",
        ),
        (
            "a.ts",
            "import { load } from './u';\n\
             import * as u from './u';\n\
             export async function a() { const { load } = await vi.importActual<typeof import('./u')>('./u'); load(); }\n\
             export function b() { const { load } = jest.requireActual<typeof import('./u')>('./u'); load(); }\n\
             export function c(x) { const load = x ? require('./u').load : null; load(); }\n\
             export async function d() { const m = await import('./u'); const load = m.load.bind(m); load(); }\n\
             export function e() { const load = u.load.bind(u); load(); }\n\
             export async function f() { const { load } = await vi.importActual<M>('./u'); load(); }",
        ),
        (
            "ns.ts",
            "import { helper } from './u';\n\
             export namespace N { export function helper() {} export function n1() { helper(); } }",
        ),
    ]);
    let want = [
        call("a()", "u.ts:load()"),
        call("b()", "u.ts:load()"),
        call("c()", "u.ts:load()"),
        call("d()", "u.ts:load()"),
        call("e()", "u.ts:load()"),
        call("f()", "u.ts:load()"),
        call("n1()", "helper()"),
    ];
    assert_eq!(calls, want.into(), "{calls:?}");
}

#[test]
fn a_namespace_re_export_contains_edge_says_so() {
    crate::extract::kinds::register_kinds();
    let f = file_from_bytes("a.ts", b"export * as re from './u';");
    let ext = resolve(&[f], &["a.ts".to_string()], 1);
    let contains: Vec<_> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "contains")
        .map(|e| e.context.to_string())
        .collect();
    assert_eq!(contains, ["namespace_export"]);
}
