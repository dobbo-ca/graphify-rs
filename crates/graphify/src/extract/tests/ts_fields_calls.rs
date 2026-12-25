//! TS calls through typed fields and constructor parameter properties
//! (#491, graphify-rs-0gc.85). Upstream 0.9.127 `engine.py:6416`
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
            .map_or(id.to_string(), |n| n.label.to_string())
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

fn has(c: &BTreeSet<(String, String)>, a: &str, b: &str) -> bool {
    c.contains(&(a.to_string(), b.to_string()))
}

// Review of #193 (1): a type that comes from an external package binds to no local class of
// the same name.
#[test]
fn external_type_binds_to_nothing() {
    let c = calls(&[
        (
            "src/ext.ts",
            "import type { Repo } from 'ext-pkg';\nexport class ExtUser { constructor(private repo: Repo) {} go() { this.repo.save(); } }\n",
        ),
        (
            "src/local/repo.ts",
            "export class Repo { save() {} }\nexport class OtherRepo { save() {} }\n",
        ),
    ]);
    assert!(c.is_empty(), "{c:?}");
}

// Review of #193 (2): a builtin type name is no user class.
#[test]
fn builtin_type_names_bind_to_nothing() {
    let c = calls(&[
        (
            "src/f.ts",
            "export class Fetcher { res: Response; run() { return this.res.json(); } }\n",
        ),
        ("src/r.ts", "export class Response { json() {} }\n"),
    ]);
    assert!(c.is_empty(), "{c:?}");
}

// Review of #193 (3, 4, 5): static and instance fields apart; tiers; conflicts; `this` of a
// nested function or class is not the class's.
#[test]
fn field_table_follows_upstream_tiers() {
    let c = calls(&[(
        "src/t.ts",
        r#"
export class Foo { ping() {} }
export class Bar { ping() {} }
export class Baz { m() {} }
export class Statics { static x: Foo; x: Bar; inst() { this.x.ping(); } static st() { this.x.ping(); } }
export class Reassign {
  reset() { this.r = new Bar(); }
  constructor() { this.r = new Foo(); }
  r: any;
  use() { this.r.ping(); }
}
export class Conflict {
  k: any;
  constructor(f: boolean) { if (f) { this.k = new Foo(); } else { this.k = new Bar(); } }
  use() { this.k.ping(); }
}
export class NestedThis {
  q: any;
  setup() { function inner(this: any) { this.q = new Baz(); } class Inner { make() { this.q = new Foo(); } } }
  use() { this.q.m(); }
}
export class Nullable { n: Foo | null = null; use() { this.n.ping(); } }
export class Generic { g: Box<Bar>; use() { this.g.ping(); } }
export class Qualified { w: ns.Foo; use() { this.w.ping(); } }
"#,
    )]);
    assert!(has(&c, "Statics.inst()", "Bar.ping()"), "{c:?}");
    assert!(has(&c, "Statics.st()", "Foo.ping()"), "{c:?}");
    assert!(has(&c, "Reassign.use()", "Foo.ping()"), "{c:?}");
    assert!(!c.iter().any(|e| e.0 == "Conflict.use()"), "{c:?}");
    assert!(!c.iter().any(|e| e.0 == "NestedThis.use()"), "{c:?}");
    assert!(has(&c, "Nullable.use()", "Foo.ping()"), "{c:?}");
    assert!(!c.iter().any(|e| e.0 == "Qualified.use()"), "{c:?}");
}

// Review of #193 (8) and the non-null receiver `this.s!.m()`.
#[test]
fn js_field_initializer_and_non_null_receiver() {
    let c = calls(&[(
        "src/car.js",
        "class Engine { start() {} }\nclass Car { engine = new Engine(); go() { this.engine.start(); } }\n",
    )]);
    assert!(has(&c, "Car.go()", "Engine.start()"), "{c:?}");
    let c = calls(&[("src/o.ts", SRC)]);
    assert!(has(&c, "Other.viaField()", "Stack.compute()"), "{c:?}");
}

// Review of #193: with two visible types of one name (here a re-extending `Repo` and another
// module's `Repo`), the bind needs exactly one visible type, as upstream; it must not pick the
// one that happens to have the method.
#[test]
fn two_visible_types_of_one_name_bind_to_nothing() {
    let c = calls(&[
        (
            "src/lib/base.ts",
            "import { BaseRepo } from 'typeorm';\nexport class Repo extends BaseRepo {}\n",
        ),
        (
            "src/lib/other.ts",
            "export class Repo { save() {} }\nexport const helper = 1;\n",
        ),
        (
            "src/svc.ts",
            "import { Repo } from './lib/base';\nimport { helper } from './lib/other';\nclass Svc { constructor(private repo: Repo) {}\n go() { this.repo.save(); return helper; } }\n",
        ),
    ]);
    assert!(!c.iter().any(|e| e.1 == "Repo.save()"), "{c:?}");
}

// Review of #193: `this` in a function expression with an explicit `this` parameter is not
// the class, as upstream. An arrow function and a plain callback keep the class's `this`.
#[test]
fn this_parameter_function_is_a_this_boundary() {
    let c = calls(&[(
        "src/thisfn.ts",
        "class Foo { ping() {} }\nclass Host { x: Foo;\n viaFnExpr() { const f = function (this: any) { this.x.ping(); }; return f; }\n viaArrow() { const g = () => { this.x.ping(); }; return g; } }\n",
    )]);
    assert!(
        !c.contains(&("Host.viaFnExpr()".into(), "Foo.ping()".into())),
        "{c:?}"
    );
    assert!(
        c.contains(&("Host.viaArrow()".into(), "Foo.ping()".into())),
        "{c:?}"
    );
}

// Review of #193: a function expression bound to a const or used as an object-literal property
// value has its own node upstream, so its `this` is not the class; a callback, an IIFE and a
// `.bind(this)` function keep the class's `this`, as upstream. A parameter named `thisArg`
// is no `this` parameter.
#[test]
fn bound_function_expression_is_a_this_boundary() {
    let c = calls(&[(
        "src/thisfn2.ts",
        "class Foo { ping() {} }\nclass Host { x: Foo;\n viaPlain() { const f = function () { this.x.ping(); }; return f; }\n prop() { return { run: function () { this.x.ping(); } }; }\n cb() { [1].forEach(function () { this.x.ping(); }); }\n withArg() { const g = function (thisArg: any) { this.x.ping(); }; return g; } }\n",
    )]);
    let has = |m: &str| c.contains(&(m.to_string(), "Foo.ping()".to_string()));
    assert!(!has("Host.viaPlain()"), "{c:?}");
    assert!(!has("Host.prop()"), "{c:?}");
    assert!(has("Host.cb()"), "{c:?}");
}

// #491: a field typed by a base class (in another file, which imports the type: the subclass's
// file need not), static or instance; an own field hides the base's. As upstream, the walk goes
// only through bases that type a field, so `E2` (base `D` types none) binds nothing. Accessors
// type their name, and `this.x = p` takes the type of a typed parameter `p`.
#[test]
fn inherited_fields_accessors_and_typed_parameters() {
    let c = calls(&[
        (
            "src/repo.ts",
            "export class RepoA { save() { return 1; } }\nexport class RepoB { save() { return 2; } }\n",
        ),
        (
            "src/base.ts",
            "import { RepoA, RepoB } from './repo';\nexport class Base { protected repo: RepoB; static s: RepoA; }\n",
        ),
        (
            "src/d.ts",
            r#"import { Base } from './base';
import { RepoA } from './repo';
export class D extends Base { run() { return this.repo.save(); } }
export class E2 extends D { go() { return this.repo.save(); } }
export class SD extends Base { static go() { return this.s.save(); } }
export class Sh extends Base { repo: RepoA; run() { return this.repo.save(); } }
export class Get { get r(): RepoA { return new RepoA(); } run() { this.r.save(); } }
export class Set { set w(v: RepoA) {} run() { this.w.save(); } }
export class P { init(r: RepoA) { this.p = r; } run() { return this.p.save(); } }
"#,
        ),
    ]);
    assert!(has(&c, "D.run()", "RepoB.save()"), "{c:?}");
    assert!(!c.iter().any(|e| e.0 == "E2.go()"), "{c:?}");
    assert!(has(&c, "SD.go()", "RepoA.save()"), "{c:?}");
    assert!(has(&c, "Sh.run()", "RepoA.save()"), "{c:?}");
    assert!(!has(&c, "Sh.run()", "RepoB.save()"), "{c:?}");
    assert!(has(&c, "Get.run()", "RepoA.save()"), "{c:?}");
    assert!(has(&c, "Set.run()", "RepoA.save()"), "{c:?}");
    assert!(has(&c, "P.run()", "RepoA.save()"), "{c:?}");
}

const OWNERS: &str = "export class Owner { retire() {} rest() {} }\n\
    export interface IOwner { retire(): void }\n\
    export type AOwner = { retire(): void };\n";

/// What `f` of `body`, a file that imports the types of [`OWNERS`], calls.
fn destructured(body: &str) -> Vec<String> {
    let src = format!("import {{ Owner, IOwner, AOwner }} from './owner';\n{body}\n");
    calls(&[("src/owner.ts", OWNERS), ("src/app.ts", &src)])
        .into_iter()
        .filter(|e| e.0 == "f()")
        .map(|e| e.1)
        .collect()
}

// D-262 (#494): `const { retire } = owner; retire()` calls what `owner.retire()` does.
#[test]
fn destructured_method_binds_through_the_declared_type() {
    for (body, want) in [
        (
            "function f(o: Owner) { const { retire } = o; retire(); }",
            "Owner.retire()",
        ),
        (
            "function f(o: Owner) { const { rest, retire: finish } = o; finish(); }",
            "Owner.retire()",
        ),
        (
            "function f(o: Owner) { const { retire } = o; [1].forEach(() => retire()); }",
            "Owner.retire()",
        ),
        (
            "function f(o: IOwner) { const { retire } = o; retire(); }",
            "IOwner.retire()",
        ),
        (
            "function f(o: AOwner) { const { retire } = o; retire(); }",
            "AOwner.retire()",
        ),
        (
            "const o: Owner = make();\nconst { retire } = o;\nfunction f() { retire(); }",
            "Owner.retire()",
        ),
    ] {
        assert_eq!(destructured(body), [want], "{body}");
    }
}

#[test]
fn destructured_name_that_is_not_the_method_binds_nothing() {
    for body in [
        "function f(o: Owner) { let { retire } = o; retire = other; retire(); }",
        "function f(o: Owner) { retire(); const { retire } = o; }",
        "function f(o: Owner) { const { retire } = o; [1].map((retire) => retire()); }",
        "function f(o: Owner) { const { retire = other } = o; retire(); }",
        "function f(o: Owner) { const { retire: finish = other } = o; finish(); }",
        "function f(o: Owner) { const { rest: { retire } } = o; retire(); }",
        "function f(o: Owner) { const { ['retire']: finish } = o; finish(); }",
        "function f(o: Owner) { const { gone } = o; gone(); }",
        "function f(o: Owner) { const { retire } = o; retire.retire(); }",
        "function f(o: Owner) { o = other; const { retire } = o; retire(); }",
    ] {
        assert!(destructured(body).is_empty(), "{body}");
    }
    // The type comes from outside the corpus.
    let c = calls(&[
        ("src/owner.ts", OWNERS),
        (
            "src/app.ts",
            "import { Owner } from 'ext';\nfunction f(o: Owner) { const { retire } = o; retire(); }\n",
        ),
    ]);
    assert!(c.is_empty(), "{c:?}");
}

// The bare call keeps the edge its name gives it.
#[test]
fn destructured_name_keeps_the_edge_to_a_free_function() {
    let body =
        "export function retire() {}\nfunction f(o: Owner) { const { retire } = o; retire(); }";
    assert_eq!(destructured(body), ["Owner.retire()", "retire()"]);
}
