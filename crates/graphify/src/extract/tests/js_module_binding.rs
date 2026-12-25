//! graphify-rs-0gc.2 and graphify-rs-0gc.3: `ns.f()` and `m.f()` bind through the module the
//! receiver names, to a callable definition only; `const X = require('./m')` is an import, not
//! a const node. Fixtures: the c105, a93, v105adv, d102 and v102r corpora of upstream parity.

use std::collections::BTreeSet;

use crate::extract::tests::util::resolve_src;

type Out = (BTreeSet<[String; 2]>, BTreeSet<[String; 3]>);

fn has(o: &Out, s: &str, rel: &str, t: &str) -> bool {
    o.1.contains(&[s.to_string(), rel.to_string(), t.to_string()])
}

fn calls_from(o: &Out, s: &str) -> Vec<String> {
    o.1.iter()
        .filter(|e| e[1] == "calls" && e[0].starts_with(s))
        .map(|e| e[2].clone())
        .collect()
}

// c105/jsns: the receiver binds through its module, never through a file stem.
#[test]
fn namespace_and_require_bind_through_the_module() {
    let o = resolve_src(&[
        (
            "c.js",
            "function handler() { return 3; }\nmodule.exports = { handler };\n",
        ),
        (
            "m.js",
            "export function handler() { return 1; }\nexport const config = { handler: 1 };\n",
        ),
        ("other.js", "export function handler() { return 2; }\n"),
        (
            "use.js",
            "import * as ns from './m';\nexport function run() { return ns.handler(); }\n",
        ),
        (
            "usec.js",
            "const m = require('./c');\nfunction go() { return m.handler(); }\nmodule.exports = { go };\n",
        ),
    ]);
    assert!(has(&o, "use.js:run()", "calls", "m.js:handler()"), "{o:?}");
    assert!(has(&o, "usec.js:go()", "calls", "c.js:handler()"), "{o:?}");
    assert!(!has(&o, "usec.js:go()", "calls", "m.js:handler()"), "{o:?}");
    assert!(
        !has(&o, "use.js:run()", "calls", "other.js:handler()"),
        "{o:?}"
    );
}

// c105/jsnoncall2: an exported object and a const are no call target.
#[test]
fn module_member_that_is_a_value_binds_nothing() {
    let o = resolve_src(&[
        (
            "m.js",
            "export const handler = { a: 1 };\nexport const LIMIT = 5;\n",
        ),
        (
            "m2.js",
            "const cfg = { a: 1 };\nmodule.exports = { cfg };\n",
        ),
        (
            "use.js",
            "import * as m from './m';\nexport function run() { m.handler(); return m.LIMIT(); }\n",
        ),
        (
            "usec.js",
            "const m = require('./m2');\nfunction go() { return m.cfg(); }\nmodule.exports = { go };\n",
        ),
    ]);
    assert!(calls_from(&o, "use.js:").is_empty(), "{o:?}");
    assert!(calls_from(&o, "usec.js:").is_empty(), "{o:?}");
}

// v105adv/jscls: a class stays callable through the namespace.
#[test]
fn class_stays_callable_through_the_namespace() {
    let o = resolve_src(&[
        (
            "m.js",
            "export class Widget { }\nexport function make() { return 1; }\n",
        ),
        (
            "use.js",
            "import * as m from './m';\nexport function run() { return m.Widget(); }\n",
        ),
    ]);
    assert!(has(&o, "use.js:run()", "calls", "m.js:Widget"), "{o:?}");
}

// A local of the namespace's name hides it.
#[test]
fn shadowed_namespace_binds_nothing() {
    let o = resolve_src(&[
        ("m.js", "export function handler() { return 1; }\n"),
        (
            "use.js",
            "import * as ns from './m';\nexport function run(ns) { return ns.handler(); }\n",
        ),
    ]);
    assert!(calls_from(&o, "use.js:").is_empty(), "{o:?}");
}

// A receiver named like a file or a directory says nothing about it.
#[test]
fn file_stem_receiver_binds_nothing() {
    let o = resolve_src(&[
        ("app/routes.js", "export function get() { return 1; }\n"),
        (
            "main.js",
            "const app = express();\nexport function run() { return app.get(); }\n",
        ),
    ]);
    assert!(calls_from(&o, "main.js:").is_empty(), "{o:?}");
}

// a93/cjs: `new Widget()` binds to the class of the required module, and no const node of the
// require is left.
#[test]
fn require_binds_new_to_the_class() {
    let o = resolve_src(&[
        (
            "app.js",
            "const Widget = require('./widget');\nconst make = factory();\nfunction factory() { return 1; }\nfunction main() {\n  const w = new Widget();\n  w.draw();\n}\n",
        ),
        (
            "widget.js",
            "class Widget {\n  draw() { return 1; }\n}\nmodule.exports = Widget;\n",
        ),
    ]);
    assert!(
        has(&o, "app.js:main()", "calls", "widget.js:Widget"),
        "{o:?}"
    );
    assert!(
        !o.0.contains(&["app.js".to_string(), "Widget".to_string()]),
        "{o:?}"
    );
}

// v105adv/jsbarrel2 and jsbarrel3: a destructured require through a barrel reaches the real
// definition, not a decoy of the same name.
#[test]
fn barrel_require_binds_the_definition() {
    let o = resolve_src(&[
        (
            "other.js",
            "class SourceCode {}\nmodule.exports = SourceCode;\n",
        ),
        (
            "consumer.js",
            "const { SourceCode } = require('./lib/index');\nfunction create() { return new SourceCode(); }\nmodule.exports = { create };\n",
        ),
        (
            "lib/index.js",
            "const SourceCode = require('./source');\nmodule.exports = { SourceCode };\n",
        ),
        (
            "lib/source.js",
            "class SourceCode {}\nmodule.exports = SourceCode;\n",
        ),
    ]);
    assert!(
        has(
            &o,
            "consumer.js:create()",
            "calls",
            "lib/source.js:SourceCode"
        ),
        "{o:?}"
    );
    assert!(!o.0.iter().any(|n| n[1].starts_with('{')), "{o:?}");

    let o = resolve_src(&[
        (
            "other.js",
            "function Thing() { return 2; }\nmodule.exports = Thing;\n",
        ),
        (
            "use.js",
            "const { Thing } = require('./lib/index');\nfunction main() { return Thing(); }\nmodule.exports = { main };\n",
        ),
        (
            "lib/index.js",
            "const Thing = require('./thing');\nmodule.exports = { Thing };\n",
        ),
        (
            "lib/thing.js",
            "function Thing() { return 1; }\nmodule.exports = Thing;\n",
        ),
    ]);
    assert!(
        has(&o, "use.js:main()", "calls", "lib/thing.js:Thing()"),
        "{o:?}"
    );
    assert!(
        !has(&o, "use.js:main()", "calls", "other.js:Thing()"),
        "{o:?}"
    );
}

// d102/js1 and v102r/js2: a class extending a required one inherits the real class.
#[test]
fn require_base_class_is_inherited() {
    let o = resolve_src(&[
        (
            "base.js",
            "class Base { hello() {} }\nmodule.exports = Base;\n",
        ),
        (
            "derived.js",
            "const Base = require('./base');\nclass Derived extends Base { go() {} }\nmodule.exports = Derived;\n",
        ),
        (
            "base3.js",
            "class Base { hi() {} }\nmodule.exports = { Base };\n",
        ),
        (
            "derived3.js",
            "const { Base } = require('./base3');\nclass E extends Base {}\n",
        ),
    ]);
    assert!(
        has(&o, "derived.js:Derived", "inherits", "base.js:Base"),
        "{o:?}"
    );
    assert!(
        has(&o, "derived3.js:E", "inherits", "base3.js:Base"),
        "{o:?}"
    );
    assert!(
        !o.0.contains(&["derived.js".to_string(), "Base".to_string()]),
        "{o:?}"
    );
}

// A class named like its file keeps its own qualifier: `Widget.make()` and `w.draw()` bind.
#[test]
fn class_named_like_its_file_still_binds() {
    let o = resolve_src(&[
        (
            "Widget.ts",
            "export class Widget { static make() { return 1; } draw() { return 2; } }\n",
        ),
        (
            "use.ts",
            "import { Widget } from './Widget';\nexport function run() { Widget.make(); const w = new Widget(); return w.draw(); }\n",
        ),
    ]);
    let c = calls_from(&o, "use.ts:run()");
    assert!(c.iter().any(|t| t.ends_with("Widget.make()")), "{o:?}");
    assert!(c.iter().any(|t| t.ends_with("Widget.draw()")), "{o:?}");
}

// d96/jsq (graphify-rs-0gc.42, D-099): a `?query` or `#fragment` on a JS/TS relative specifier
// is no part of the file name; a C include keeps its `#`.
#[test]
fn import_query_and_fragment_are_stripped_d099() {
    let o = resolve_src(&[
        (
            "a.js",
            "import { f } from './mod.js?v=1';\nimport { g } from './mod2.js#frag';\nexport function main() {\n  f();\n  g();\n}\n",
        ),
        ("mod.js", "export function f() {}\n"),
        ("mod2.js", "export function g() {}\n"),
    ]);
    assert!(
        has(&o, "a.js:a.js", "imports_from", "mod.js:mod.js"),
        "{:?}",
        o.1
    );
    assert!(
        has(&o, "a.js:a.js", "imports_from", "mod2.js:mod2.js"),
        "{:?}",
        o.1
    );
    assert!(has(&o, "a.js:main()", "calls", "mod.js:f()"), "{:?}", o.1);
    assert!(
        !o.1.iter().any(|e| e[2].contains('?') || e[2].contains('#')),
        "{:?}",
        o.1
    );
    // A non-relative specifier is not cut.
    let a = resolve_src(&[
        ("x.js", "export function f() {}\n"),
        (
            "b.js",
            "import { f } from '@/x.js?v=1';\nexport function m() { f(); }\n",
        ),
    ]);
    assert!(
        !has(&a, "b.js:b.js", "imports_from", "x.js:x.js"),
        "{:?}",
        a.1
    );
    let c = resolve_src(&[
        ("C#/api.h", "int api(void);\n"),
        (
            "m.c",
            "#include \"C#/api.h\"\nint m(void) {\n  return api();\n}\n",
        ),
    ]);
    assert!(has(&c, "m.c:m.c", "imports", "C#/api.h:api.h"), "{:?}", c.1);
}

const HELPERS: (&str, &str) = ("helpers.ts", "export function format(x) { return x; }\n");
const BARREL: (&str, &str) = ("barrel.ts", "export * as ns from './helpers';\n");

// Upstream 0.9.133 `test_js_namespace_import_call_edges.py` (#6090; #863).
#[test]
fn a_namespace_re_export_binds_its_members() {
    let o = resolve_src(&[
        HELPERS,
        BARREL,
        ("again.ts", "export { ns } from './barrel';\n"),
        (
            "user.ts",
            "import { ns } from './barrel';\nexport function go(x) { return ns.format(x); }\n\
             export function hidden(ns) { return ns.format('a'); }\n",
        ),
        (
            "far.ts",
            "import { ns as api } from './again';\nexport function run(x) { return api.format(x); }\n",
        ),
    ]);
    for (s, rel, t) in [
        ("barrel.ts:barrel.ts", "contains", "barrel.ts:ns"),
        ("barrel.ts:barrel.ts", "re_exports", "helpers.ts:helpers.ts"),
        ("user.ts:user.ts", "imports", "barrel.ts:ns"),
        ("user.ts:go()", "calls", "helpers.ts:format()"),
        ("far.ts:run()", "calls", "helpers.ts:format()"),
    ] {
        assert!(has(&o, s, rel, t), "{s} {rel} {t}: {o:?}");
    }
    assert!(calls_from(&o, "user.ts:hidden").is_empty(), "{o:?}");
}

// Upstream 0.9.133 `test_ts_inheritance.py` (#6145; #863).
#[test]
fn a_module_qualifies_a_base() {
    let o = resolve_src(&[
        (
            "base.ts",
            "export class Animal {}\nexport class $Pet {}\nexport interface Walker<T> {}\n\
             export function mixin() {}\n",
        ),
        ("other.ts", "export class Plant {}\n"),
        ("barrel.ts", "export * as ns from './base';\n"),
        (
            "d.ts",
            "import * as base from './base';\nimport * as other from './other';\n\
             import { ns } from './barrel';\nimport * as ext from 'ext';\nclass Plant {}\n\
             export class Dog extends base.Animal implements base.Walker<string> {}\n\
             export class Cat extends base.$Pet {}\n\
             export interface Fast extends base.Walker<number> {}\n\
             export class Far extends ns.Animal {}\n\
             export class Stray extends other.Animal {}\n\
             export class Own extends base.Plant {}\n\
             export class Ext extends ext.Animal {}\n\
             export class Fn extends base.mixin {}\n",
        ),
        (
            "j.js",
            "import * as base from './base';\nexport class JsDog extends base.Animal {}\n",
        ),
    ]);
    let got: Vec<String> = (o.1.iter())
        .filter(|e| e[1] == "inherits" || e[1] == "implements")
        .map(|e| e.join(" "))
        .collect();
    assert_eq!(
        got,
        [
            "d.ts:Cat inherits base.ts:$Pet",
            "d.ts:Dog implements base.ts:Walker",
            "d.ts:Dog inherits base.ts:Animal",
            "d.ts:Far inherits base.ts:Animal",
            "d.ts:Fast inherits base.ts:Walker",
            "j.js:JsDog inherits base.ts:Animal",
        ]
    );
}

// An explicit export of a name hides every `export *` of it (ES).
#[test]
fn an_explicit_export_hides_a_star_export() {
    let edges = |barrel: &str| -> Vec<String> {
        let o = resolve_src(&[
            (
                "a.ts",
                "export class Svc { static g() { return new Svc(); } go() {} }\n",
            ),
            ("i.ts", barrel),
            ("far.ts", "export * from './i';\n"),
            (
                "u.ts",
                "import * as n from './i';\nimport { Svc } from './far';\n\
                 export class X extends n.Svc {}\nexport class Y extends Svc {}\n\
                 export function u1() { new n.Svc().go(); }\n\
                 export function u2() { new Svc().go(); }\n\
                 export function u3() { const s = Svc.g(); s.go(); }\n",
            ),
        ]);
        (o.1.iter())
            .filter(|e| e[0].starts_with("u.ts:") && e[2].starts_with("a.ts:"))
            .filter(|e| e[1] == "inherits" || e[2].ends_with(".go()"))
            .map(|e| e.join(" "))
            .collect()
    };
    assert_eq!(
        edges("export * from './a';\n"),
        [
            "u.ts:X inherits a.ts:Svc",
            "u.ts:Y inherits a.ts:Svc",
            "u.ts:u1() calls a.ts:Svc.go()",
            "u.ts:u2() calls a.ts:Svc.go()",
            "u.ts:u3() calls a.ts:Svc.go()",
        ]
    );
    for barrel in [
        "export { Svc } from 'ext';\nexport * from './a';\n",
        "export * from './a';\nexport { Svc } from 'ext';\n",
        "import { Base as B } from 'ext';\nexport { B as Svc };\nexport * from './a';\n",
        "const B = pick();\nexport { B as Svc };\nexport * from './a';\n",
    ] {
        assert!(edges(barrel).is_empty(), "{barrel}: {:?}", edges(barrel));
    }
}

#[test]
fn a_namespace_re_export_with_no_node_binds_its_members() {
    let o = resolve_src(&[
        HELPERS,
        (
            "barrel.ts",
            "export * as _ from './helpers';\nexport * as $ from './helpers';\n",
        ),
        ("again.ts", "export { _ } from './barrel';\n"),
        (
            "user.ts",
            "import { _, $ } from './barrel';\nimport { _ as far } from './again';\n\
             export function u() { _.format(1); }\nexport function v() { $.format(1); }\n\
             export function w() { far.format(1); }\n",
        ),
    ]);
    for s in ["user.ts:u()", "user.ts:v()", "user.ts:w()"] {
        assert!(has(&o, s, "calls", "helpers.ts:format()"), "{s}: {o:?}");
    }
    assert!(!o.1.iter().any(|e| e[2].contains('*')), "{o:?}");
}

// #925: a local of a callback, or a function that a module does not export, is no call of another
// file.
#[test]
fn a_bare_call_binds_to_no_unexported_function_of_another_file() {
    let o = resolve_src(&[
        (
            "a.test.ts",
            "import { defineStore } from './store';\nit('x', () => {\n  const useCounter = defineStore('c');\n  const action = (f) => f;\n  useCounter(); action(() => 1); helper(); kept();\n});\nit('p', () => { const { render } = lib(); render(); });\nexport function View() { const App = pick(); return App(); }\n",
        ),
        (
            "b.test.ts",
            "import { defineStore } from './store';\nfunction useCounter() {}\nfunction action() {}\nfunction App() {}\nfunction helper() {}\n",
        ),
        // A script: its functions are global, but a local still hides them.
        ("c.js", "function render() {}\nfunction kept() {}\n"),
        ("store.ts", "export function defineStore(n) {}\n"),
    ]);
    assert_eq!(
        calls_from(&o, "a.test.ts"),
        ["c.js:kept()", "store.ts:defineStore()"],
        "{o:?}"
    );
}

// #925: a local that takes a function out of a module keeps the edge.
#[test]
fn a_local_bound_by_a_require_still_calls_the_function() {
    let o = resolve_src(&[
        (
            "a.js",
            "function run() {\n  const { go } = require('./m');\n  go();\n}\n",
        ),
        ("m.js", "function go() {}\nmodule.exports = { go };\n"),
    ]);
    assert!(has(&o, "a.js:run()", "calls", "m.js:go()"), "{o:?}");
}

// #925: `export { Hono as HonoBase }` of the file's own class.
#[test]
fn a_class_exported_under_another_name_keeps_its_edges() {
    let o = resolve_src(&[
        (
            "base.js",
            "class Hono { get() {} }\nclass Other {}\nexport { Hono as HonoBase, Other as Hono };\n",
        ),
        (
            "hono.js",
            "import { HonoBase } from './base.js';\nexport class App extends HonoBase { run() { this.get(); } }\n",
        ),
        (
            "ns.js",
            "import * as b from './base.js';\nexport class Ns extends b.HonoBase {}\nexport class O extends b.Hono {}\n",
        ),
    ]);
    for (s, rel, t) in [
        ("hono.js:hono.js", "imports", "base.js:Hono"),
        ("hono.js:App", "inherits", "base.js:Hono"),
        ("hono.js:App.run()", "calls", "base.js:Hono.get()"),
        ("ns.js:Ns", "inherits", "base.js:Hono"),
        ("ns.js:O", "inherits", "base.js:Other"),
    ] {
        assert!(has(&o, s, rel, t), "{s} {rel} {t}: {o:?}");
    }
}

// #925: what an `export default` wraps or casts is exported; a name it only reads is not.
#[test]
fn a_wrapped_default_export_is_no_private_function() {
    for (def, value) in [
        ("const F = () => 1;", "observer(F)"),
        ("function F() {}", "React.memo(F)"),
        ("class F {}", "connect(a => a)(F)"),
        ("function F() {}", "F as React.FC<{}>"),
        ("function F() {}", "styled(F)(s)"),
    ] {
        let o = resolve_src(&[
            ("m.ts", &format!("{def}\nexport default {value};\n")),
            (
                "a.ts",
                "import F from './m';\nexport function run() { F(); }\n",
            ),
        ]);
        let got = calls_from(&o, "a.ts");
        assert!(got.len() == 1, "{value} {o:?}");
    }
    let o = resolve_src(&[
        (
            "m.ts",
            "function F() {}\nexport default make(F(), () => F());\n",
        ),
        (
            "a.ts",
            "import x from 'x';\nexport function run() { F(); }\n",
        ),
    ]);
    assert_eq!(calls_from(&o, "a.ts"), [""; 0], "{o:?}");
}

// #925: a local that takes a function out of a module in any way calls it; one that takes the name
// out of anything else does not.
#[test]
fn a_local_that_holds_what_a_module_gives_calls_it() {
    let m = (
        "m.js",
        "export function go() {}\nfunction inner() {}\nexport const api = { inner };\nexport default { inner };\n",
    );
    let head = "import dflt, { api } from './m';\nimport React from 'react';\n";
    for (body, to) in [
        ("import('./m').then(({ go }) => go());", "go"),
        (
            "import('./m').then(function (m) { const { go } = m; go(); });",
            "go",
        ),
        ("let go; ({ go } = await import('./m')); go();", "go"),
        (
            "let go; it(() => { go = require('./m').go; }); it(() => { go(); });",
            "go",
        ),
        ("const { go } = await vi.importActual('./m'); go();", "go"),
        (
            "const m = jest.requireActual('./m'); const { go } = m; go();",
            "go",
        ),
        (
            "const [{ go }] = await Promise.all([import('./m')]); go();",
            "go",
        ),
        (
            "const go = await import('./m').then((m) => m.go); go();",
            "go",
        ),
        ("const { go } = await import('./barrel'); go();", "go"),
        ("const { go } = require('./cjs'); go();", "go"),
        ("const { go } = await import(`./${x}`); go();", "go"),
        ("const { go } = await load(); go();", "go"),
        ("const { inner } = api; inner();", "inner"),
        ("const { inner } = dflt; inner();", "inner"),
        ("const { go } = React; go();", ""),
        ("const { go } = require('./other'); go();", ""),
        ("const { go } = lib(); go();", ""),
        (
            "const { go } = lib(); go(); { const { go } = require('./m'); }",
            "",
        ),
        ("import('./m').then(() => {}); f(({ go }) => go());", ""),
    ] {
        let a = format!(
            "{head}async function run() {{ {body} }}\nasync function load() {{ return import('./m'); }}\n"
        );
        let o = resolve_src(&[
            m,
            ("a.js", &a),
            ("barrel.js", "export * from './m';\n"),
            ("cjs.js", "module.exports = { ...require('./m') };\n"),
            ("other.js", "export function no() {}\n"),
        ]);
        let mut got = calls_from(&o, "a.js:run()");
        got.retain(|t| t.starts_with("m.js"));
        let want: Vec<_> = (Some(to).filter(|t| !t.is_empty()).into_iter())
            .map(|t| format!("m.js:{t}()"))
            .collect();
        assert_eq!(got, want, "{body} {o:?}");
    }
    let o = resolve_src(&[
        m,
        (
            "a.js",
            "import { api } from './m';\nconst { inner } = api;\nexport function run() { inner(); }\n",
        ),
    ]);
    assert!(has(&o, "a.js:run()", "calls", "m.js:inner()"), "{o:?}");
}
