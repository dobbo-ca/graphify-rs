//! graphify-rs-a9n.15: a receiver bound by `new T()` types the member call. Upstream
//! `extractors/engine.py:6467-6478` (file-flat, first binding wins); here the binding is
//! scoped and a name bound twice to different things types nothing.

const LIB: (&str, &str) = (
    "lib.js",
    "export class Store { get() {} }\nexport class Cache { get() {} }\n",
);

/// Which class owns the target `.get()`: the label alone cannot tell, so ask the edge list.
fn owner_of_get(body: &str, caller: &str) -> Vec<String> {
    let src = format!("import {{ Store, Cache }} from './lib.js';\n{body}");
    let results: Vec<_> = [LIB, ("app.js", src.as_str())]
        .iter()
        .map(|(r, s)| crate::extract::file_from_bytes(r, s.as_bytes()))
        .collect();
    let files = vec!["lib.js".to_string(), "app.js".to_string()];
    let ext = crate::extract::resolve(&results, &files, 1);
    ext.edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls" && e.source.ends_with(caller))
        .map(|e| e.target.clone())
        .filter(|t| t.ends_with("_get"))
        .collect()
}

#[test]
fn local_new_binds_to_its_class() {
    let t = owner_of_get(
        "export function f() { const c = new Cache(); return c.get(); }",
        "app_js_f",
    );
    assert_eq!(t, ["lib_js_cache_get"]);
}

#[test]
fn module_singleton_binds_inside_functions_and_arrows() {
    let b = "const single = new Store();\n\
             export function f() { return single.get(); }\n\
             export const g = () => single.get();";
    assert_eq!(owner_of_get(b, "app_js_f"), ["lib_js_store_get"]);
    assert_eq!(owner_of_get(b, "app_js_g"), ["lib_js_store_get"]);
}

#[test]
fn inner_binding_shadows_the_singleton() {
    let b = "const single = new Store();\n\
             export function f() { const single = new Cache(); return single.get(); }";
    assert_eq!(owner_of_get(b, "app_js_f"), ["lib_js_cache_get"]);
}

#[test]
fn reassigned_or_parameter_names_type_nothing() {
    let again = "export function f() { let x = new Store(); x = new Cache(); return x.get(); }";
    assert!(owner_of_get(again, "app_js_f").is_empty(), "reassigned");
    let param = "export function f(c) { return c.get(); }";
    assert!(owner_of_get(param, "app_js_f").is_empty(), "parameter");
    let shadow_param = "const c = new Store();\nexport function f(c) { return c.get(); }";
    assert!(
        owner_of_get(shadow_param, "app_js_f").is_empty(),
        "param shadows"
    );
}

// Review of #183: a binding in an inner block shadows only inside that block.
#[test]
fn block_scoped_binding_does_not_leak() {
    let top = "const s = new Cache();\n";
    let if_block = format!(
        "{top}export function f(flag) {{ if (flag) {{ const s = new Store(); s.put(); }} return s.get(); }}"
    );
    assert_eq!(owner_of_get(&if_block, "app_js_f"), ["lib_js_cache_get"]);
    let try_block = "export function f() { try { const c = new Store(); } finally { c.get(); } }";
    assert!(owner_of_get(try_block, "app_js_f").is_empty(), "try");
    let switch = format!(
        "{top}export function f(k) {{ switch (k) {{ case 1: {{ const s = new Store(); }} }} return s.get(); }}"
    );
    assert_eq!(owner_of_get(&switch, "app_js_f"), ["lib_js_cache_get"]);
    let for_head = format!(
        "{top}export function f(xs) {{ for (const s of xs) {{ s.get(); }} return s.get(); }}"
    );
    assert_eq!(owner_of_get(&for_head, "app_js_f"), ["lib_js_cache_get"]);
    let catch = format!(
        "{top}export function f() {{ try {{ }} catch (s) {{ s.get(); }} return s.get(); }}"
    );
    assert_eq!(owner_of_get(&catch, "app_js_f"), ["lib_js_cache_get"]);
}

#[test]
fn var_hoists_out_of_its_block_and_let_does_not() {
    let var = "export function f(flag) { if (flag) { var s = new Cache(); } return s.get(); }";
    assert_eq!(owner_of_get(var, "app_js_f"), ["lib_js_cache_get"]);
    let inside = "export function f() { { const s = new Cache(); return s.get(); } }";
    assert_eq!(owner_of_get(inside, "app_js_f"), ["lib_js_cache_get"]);
}

#[test]
fn loop_assignment_is_a_reassignment_and_a_property_write_is_not() {
    let lp = "let it = new Store();\nexport function a(xs) { for (it of xs) {} }\n\
              export function b() { return it.get(); }";
    assert!(owner_of_get(lp, "app_js_b").is_empty(), "for-of assigns it");
    let prop = "const app = new Store();\napp.locals = {};\n\
                export function use() { return app.get(); }";
    assert_eq!(owner_of_get(prop, "app_js_use"), ["lib_js_store_get"]);
}

// The extensions the one extractor serves all get the edge.
#[test]
fn every_js_ts_extension_binds() {
    for ext in ["js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts"] {
        let app = format!("app.{ext}");
        let lib = format!("lib.{ext}");
        let src = format!(
            "import {{ Cache }} from './lib.{ext}';\nexport function f() {{ const c = new Cache(); return c.get(); }}"
        );
        let results: Vec<_> = [
            (
                lib.as_str(),
                "export class Cache { get() {} }\nexport class Store { get() {} }\n",
            ),
            (app.as_str(), src.as_str()),
        ]
        .iter()
        .map(|(r, s)| crate::extract::file_from_bytes(r, s.as_bytes()))
        .collect();
        let files = vec![lib.clone(), app.clone()];
        let ext_r = crate::extract::resolve(&results, &files, 1);
        let got: Vec<_> = ext_r
            .edges
            .iter()
            .filter(|e| e.relation.as_str() == "calls" && e.target.ends_with("_get"))
            .map(|e| e.target.clone())
            .collect();
        assert_eq!(got.len(), 1, "{ext}: {got:?}");
        assert!(got[0].contains("cache"), "{ext}: {got:?}");
    }
}

// Round 2 of the #183 review: `var` in a loop head is function-scoped, a function expression's
// own name is its own binding, and a `var` in a static block stays in the block.
#[test]
fn var_in_loop_head_binds_in_the_function() {
    let top = "const s = new Cache();\n";
    for head in ["for (var s of xs) { }", "for (var s in xs) { }"] {
        let b = format!("{top}export function f(xs) {{ {head} return s.get(); }}");
        assert!(owner_of_get(&b, "app_js_f").is_empty(), "{head}");
    }
    let redecl =
        "export function f(xs) { var s = new Store(); for (var s of xs) { } return s.get(); }";
    assert!(owner_of_get(redecl, "app_js_f").is_empty(), "redeclared");
    let hoisted = "const s = new Store();\nexport function f() { s.get(); for (var s in {}) {} }";
    assert!(owner_of_get(hoisted, "app_js_f").is_empty(), "hoisted");
    let lexical =
        format!("{top}export function f(xs) {{ for (const s of xs) {{ }} return s.get(); }}");
    assert_eq!(owner_of_get(&lexical, "app_js_f"), ["lib_js_cache_get"]);
}

#[test]
fn own_name_of_a_function_expression_and_static_block_var() {
    let fe = "const s = new Cache();\nexport const fe = function s() { return s.get(); };";
    assert!(
        owner_of_get(fe, "app_js_fe").is_empty(),
        "named function expression"
    );
    let sb =
        "class K { static { var sv = new Store(); } }\nexport function f() { return sv.get(); }";
    assert!(owner_of_get(sb, "app_js_f").is_empty(), "static block var");
}

// Round 3 of the #183 review: a named class expression binds its own name inside the class.
// The grammar kind of a class expression is `class`.
#[test]
fn own_name_of_a_class_expression() {
    let inside = "const s = new Cache();\nmodule.exports = class s { run() { return s.get(); } };";
    assert!(owner_of_get(inside, "app_js_s_run").is_empty(), "method");
    let field =
        "const s = new Cache();\nexport function f() { return (class s { static x = s.get(); }); }";
    assert!(owner_of_get(field, "app_js_f").is_empty(), "static field");
    let outside =
        "const s = new Cache();\nexport function f() { const k = class s {}; return s.get(); }";
    assert_eq!(owner_of_get(outside, "app_js_f"), ["lib_js_cache_get"]);
}

// Round 4 of the #183 review: TS declarations that bind a name also shadow an outer `new T()`.
fn ts_get_targets(body: &str, caller: &str) -> Vec<String> {
    let src = format!("import {{ Store, Cache }} from './lib';\n{body}");
    let results: Vec<_> = [
        (
            "lib.ts",
            "export class Store { get() {} }\nexport class Cache { get() {} }\n",
        ),
        ("app.ts", src.as_str()),
    ]
    .iter()
    .map(|(r, s)| crate::extract::file_from_bytes(r, s.as_bytes()))
    .collect();
    let files = vec!["lib.ts".to_string(), "app.ts".to_string()];
    crate::extract::resolve(&results, &files, 1)
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls" && e.source.contains(caller))
        .map(|e| e.target.clone())
        .filter(|t| t.ends_with("_get"))
        .collect()
}

#[test]
fn ts_inner_declarations_shadow_the_outer_binding() {
    let top = "const s = new Cache();\n";
    let cases = [
        (
            "abstract class",
            "export function f() { abstract class s { static get() { return 0; } } return s.get(); }",
            "app_ts_f",
        ),
        (
            "abstract class method",
            "{ abstract class s { run() { return s.get(); } } }",
            "app_ts_s_run",
        ),
        (
            "import alias",
            "namespace N { import s = Store; export function k() { return s.get(); } }",
            "app_ts_ns_n_k",
        ),
        (
            "nested namespace",
            "namespace N { namespace s { export function get() { return 0; } } export function h() { return s.get(); } }",
            "app_ts_ns_n_h",
        ),
        (
            "enum",
            "export function f() { enum s { get } return s.get(); }",
            "app_ts_f",
        ),
    ];
    for (what, body, caller) in cases {
        let t = ts_get_targets(&format!("{top}{body}"), caller);
        assert!(t.is_empty(), "{what}: {t:?}");
    }
    // controls: no inner `s`, and a type-space `s`
    let ctl = format!("{top}namespace N {{ export function h() {{ return s.get(); }} }}");
    assert_eq!(ts_get_targets(&ctl, "app_ts_ns_n_h"), ["lib_ts_cache_get"]);
    let ty = format!("{top}type s = Store;\nexport function f() {{ return s.get(); }}");
    assert_eq!(ts_get_targets(&ty, "app_ts_f"), ["lib_ts_cache_get"]);
}

fn calls_from(body: &str, caller: &str) -> Vec<String> {
    let src = format!("import {{ helper }} from './lib.js';\n{body}");
    let results: Vec<_> = [
        (
            "lib.js",
            "export function helper() {}\nexport function render2() {}\n",
        ),
        ("app.js", src.as_str()),
    ]
    .iter()
    .map(|(r, s)| crate::extract::file_from_bytes(r, s.as_bytes()))
    .collect();
    let files = vec!["lib.js".to_string(), "app.js".to_string()];
    crate::extract::resolve(&results, &files, 1)
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls" && e.source.ends_with(caller))
        .map(|e| e.target.clone())
        .collect()
}

// #494: `const h = helper; h()` calls helper. Upstream 0.9.127 does.
#[test]
fn local_const_alias_calls_the_function() {
    let t = calls_from(
        "export function f() { const h = helper; return h(); }",
        "app_js_f",
    );
    assert_eq!(t, ["lib_js_helper"]);
    let module = calls_from(
        "const h = helper;\nexport function f() { return h(); }",
        "app_js_f",
    );
    assert_eq!(module, ["lib_js_helper"]);
}

#[test]
fn reassigned_or_shadowed_alias_calls_nothing() {
    let again = "export function f() { let h = helper; h = other; return h(); }";
    assert!(calls_from(again, "app_js_f").is_empty());
    let param = "const h = helper;\nexport function f(h) { return h(); }";
    assert!(calls_from(param, "app_js_f").is_empty());
}

// Review of #196: the alias target must be the module-level function, declared before the call.
#[test]
fn alias_of_a_local_binding_binds_nothing() {
    let none = |body: &str| calls_from(body, "app_js_f").is_empty();
    // the target is a parameter, a destructured parameter, a local value, a nested function
    assert!(none(
        "function cb() {}\nexport function f(cb) { const h = cb; return h(); }"
    ));
    assert!(none(
        "export function f({ render }) { const r = render; return r(); }"
    ));
    assert!(none(
        "function data() {}\nexport function f() { let data = make(); const g = data; return g(); }"
    ));
    assert!(none(
        "const k = helper;\nexport function f() { function helper() {} return k(); }"
    ));
    assert!(none(
        "const z = helper;\nexport function f() { { function helper() {} return z(); } }"
    ));
    // used before its `var` declaration
    assert!(none("export function f() { h3(); var h3 = helper; }"));
    // an alias declared in a block is not visible outside it
    assert!(none(
        "export function f(c) { if (c) { const g = helper; } return g(); }"
    ));
}

#[test]
fn alias_chains_follow_to_the_function() {
    let t = calls_from(
        "export function f() { const a = helper; const b = a; return b(); }",
        "app_js_f",
    );
    assert_eq!(t, ["lib_js_helper"]);
    let cyc = calls_from(
        "export function f() { const a = b; const b = a; return a(); }",
        "app_js_f",
    );
    assert!(cyc.is_empty(), "{cyc:?}");
}

// Round 2 of the #196 review: a hop of the chain is fixed where the alias is declared, and the
// target must be a module-level function or a name the file does not declare.
#[test]
fn alias_hops_are_fixed_at_the_declaration() {
    let chain =
        "const a = helper; const b = a;\nexport function f() { const a = other; return b(); }";
    assert_eq!(calls_from(chain, "app_js_f"), ["lib_js_helper"]);
    let target = "const h = helper;\nexport function f() { const helper = other; return h(); }";
    assert!(calls_from(target, "app_js_f").is_empty());
}

#[test]
fn alias_of_a_module_level_value_binds_nothing() {
    let val = "const render2 = make(); const r = render2;\nexport function f() { return r(); }";
    assert!(calls_from(val, "app_js_f").is_empty(), "value");
    let new =
        "const render2 = new Store(); const r = render2;\nexport function f() { return r(); }";
    assert!(calls_from(new, "app_js_f").is_empty(), "new");
    let class = "class render2 {}\nconst r = render2;\nexport function f() { return r(); }";
    assert!(calls_from(class, "app_js_f").is_empty(), "class");
}

#[test]
fn alias_of_a_module_level_function_binds_it() {
    for decl in [
        "function target() {}",
        "const target = () => 1;",
        "const target = function () {};",
    ] {
        let b = format!("{decl}\nconst h = target;\nexport function f() {{ return h(); }}");
        assert_eq!(calls_from(&b, "app_js_f"), ["app_js_target"], "{decl}");
    }
}

// Round 3 of the #196 review: a `var` alias of a block-local value is no alias of the function
// of the same name.
#[test]
fn var_alias_of_a_block_local_binds_nothing() {
    let none = |body: &str| calls_from(body, "app_js_f").is_empty();
    assert!(none(
        "function e() {}\nexport function f() { { const e = make(); var t = e; } return t(); }"
    ));
    assert!(none(
        "export function f() { { const helper = make(); var a = helper; } return a(); }"
    ));
    assert!(none(
        "export function f(xs) { for (const helper of xs) { var fa = helper; } return fa(); }"
    ));
    assert!(none(
        "export function f() { try { x(); } catch (helper) { var ca = helper; } return ca(); }"
    ));
    assert!(none(
        "export function f(x) { switch (x) { case 1: { const helper = make(); var s = helper; } } return s(); }"
    ));
    assert!(none(
        "export function f() { blk: { let helper = make(); var l = helper; break blk; } return l(); }"
    ));
    assert!(none(
        "export function f() { { const helper = () => 3; var q = helper; } return q(); }"
    ));
    // a chain rooted at the module-level function stays valid inside a shadowing block
    let chain = "const a = helper;\nexport function f() { { const helper = make(); var b = a; } return b(); }";
    assert_eq!(calls_from(chain, "app_js_f"), ["lib_js_helper"]);
    // control
    assert_eq!(
        calls_from(
            "export function f() { const h = helper; return h(); }",
            "app_js_f"
        ),
        ["lib_js_helper"]
    );
}

// Round 4 of the #196 review.
// A function declared after a `var` alias in the same block is hoisted to the top of the block,
// so it, not the module-level function, is what the alias names.
#[test]
fn block_function_declared_after_the_alias_binds_nothing() {
    let b = "if (globalThis.f) { var ma = helper; function helper() { return 9; } }\n\
             export function f() { return ma(); }";
    assert!(calls_from(b, "app_js_f").is_empty());
}

// A function declared in a `switch` case (or under a label) is
// hoisted to its block too: the alias before it binds nothing.
#[test]
fn function_declared_in_a_switch_case_after_the_alias_binds_nothing() {
    for b in [
        "switch (globalThis.k) { case 1: var ma = helper; function helper() { return 9; } }\n\
         export function f() { return ma(); }",
        "switch (globalThis.k) { default: var ma = helper; function helper() { return 9; } }\n\
         export function f() { return ma(); }",
        "lab: { var ma = helper; function helper() { return 9; } }\n\
         export function f() { return ma(); }",
    ] {
        assert!(calls_from(b, "app_js_f").is_empty(), "{b}");
    }
}

// A function declared in a block nested in the function holds the target name: the alias
// binds nothing, whatever block form holds the declaration (JS and TS).
#[test]
fn alias_of_a_name_a_nested_block_declares_binds_nothing() {
    let cases = [
        (
            "blk",
            "function blk() { var mx = helper; { function helper() {} } return mx(); }",
        ),
        (
            "blkLet",
            "function blkLet() { const mx = helper; { function helper() {} } return mx(); }",
        ),
        (
            "nestSw",
            "function nestSw() { var mx = helper; switch (k) { case 1: function helper() {} } return mx(); }",
        ),
        (
            "caseBlock",
            "function caseBlock() { var mx = helper; switch (k) { case 1: { function helper() {} } } return mx(); }",
        ),
        (
            "ifElse",
            "function ifElse() { var mx = helper; if (k) {} else { function helper() {} } return mx(); }",
        ),
    ];
    for ext in ["js", "ts"] {
        for (name, body) in cases {
            let app = format!("app.{ext}");
            let lib = format!("lib.{ext}");
            let src = format!("import {{ helper }} from './{lib}';\n{body}");
            let results: Vec<_> = [
                (lib.as_str(), "export function helper() {}\n"),
                (app.as_str(), src.as_str()),
            ]
            .iter()
            .map(|(r, s)| crate::extract::file_from_bytes(r, s.as_bytes()))
            .collect();
            let files = vec![lib.clone(), app.clone()];
            let edges: Vec<_> = crate::extract::resolve(&results, &files, 1)
                .edges
                .iter()
                .filter(|e| {
                    e.relation.as_str() == "calls"
                        && e.source
                            .to_ascii_lowercase()
                            .ends_with(&name.to_ascii_lowercase())
                })
                .map(|e| e.target.clone())
                .collect();
            assert!(edges.is_empty(), "{ext} {name}: {edges:?}");
        }
    }
}

// A declaration of the target's name anywhere inside the function that holds the call (an
// arrow, a function expression, a callback, a method) gives no alias. A sibling function's
// declaration or a plain alias still binds the imported function.
#[test]
fn alias_of_a_name_declared_anywhere_in_the_caller_binds_nothing() {
    let none = [
        (
            "nArr",
            "function nArr() { var mx = helper; const f = () => { function helper() {} }; return mx(); }",
        ),
        (
            "cbD",
            "function cbD() { var mx = helper; [1].forEach(function () { function helper() {} }); return mx(); }",
        ),
        (
            "fxD",
            "function fxD() { var mx = helper; const g = function () { function helper() {} }; return mx(); }",
        ),
        (
            "objD",
            "function objD() { var mx = helper; const o = { m() { function helper() {} } }; return mx(); }",
        ),
    ];
    let bound = [
        (
            "okAlias",
            "function okAlias() { var mx = helper; return mx(); }",
        ),
        (
            "sib",
            "function sibA() { function helper() {} }\nfunction sib() { var mx = helper; return mx(); }",
        ),
    ];
    for ext in ["js", "ts"] {
        let run = |body: &str, name: &str| {
            let app = format!("app.{ext}");
            let lib = format!("lib.{ext}");
            let src = format!("import {{ helper }} from './{lib}';\n{body}");
            let results: Vec<_> = [
                (lib.as_str(), "export function helper() {}\n"),
                (app.as_str(), src.as_str()),
            ]
            .iter()
            .map(|(r, s)| crate::extract::file_from_bytes(r, s.as_bytes()))
            .collect();
            let files = vec![lib.clone(), app.clone()];
            crate::extract::resolve(&results, &files, 1)
                .edges
                .iter()
                .filter(|e| {
                    e.relation.as_str() == "calls"
                        && e.source
                            .to_ascii_lowercase()
                            .ends_with(&name.to_ascii_lowercase())
                })
                .map(|e| e.target.clone())
                .collect::<Vec<_>>()
        };
        for (name, body) in none {
            let t = run(body, name);
            assert!(t.is_empty(), "{ext} {name}: {t:?}");
        }
        for (name, body) in bound {
            let t = run(body, name);
            assert_eq!(t, vec![format!("lib_{ext}_helper")], "{ext} {name}");
        }
    }
}

// Only a function declaration is a function: a namespace, import-equals name, enum or abstract
// class aliased at module level binds nothing.
#[test]
fn ts_alias_of_a_non_function_declaration_binds_nothing() {
    let run = |body: &str, caller: &str| {
        let results: Vec<_> = [
            ("lib.ts", "export function third() {}\nexport function fifth() {}\nexport function sixth() {}\nexport function seventh() {}\n"),
            ("app.ts", body),
        ]
        .iter()
        .map(|(r, s)| crate::extract::file_from_bytes(r, s.as_bytes()))
        .collect();
        let files = vec!["lib.ts".to_string(), "app.ts".to_string()];
        crate::extract::resolve(&results, &files, 1)
            .edges
            .iter()
            .filter(|e| e.relation.as_str() == "calls" && e.source.contains(caller))
            .map(|e| e.target.clone())
            .collect::<Vec<_>>()
    };
    for (what, body, caller) in [
        (
            "namespace",
            "namespace third { export const x = 1; }\nconst h = third;\nexport function f() { return h(); }",
            "app_ts_f",
        ),
        (
            "import equals",
            "namespace N { export const v = 1; }\nimport fifth = N.v;\nconst h = fifth;\nexport function f() { return h(); }",
            "app_ts_f",
        ),
        (
            "enum",
            "enum sixth { a }\nconst h = sixth;\nexport function f() { return h(); }",
            "app_ts_f",
        ),
        (
            "abstract class",
            "abstract class seventh {}\nconst h = seventh;\nexport function f() { return h(); }",
            "app_ts_f",
        ),
    ] {
        let t = run(body, caller);
        assert!(t.is_empty(), "{what}: {t:?}");
    }
    // control: an undeclared name still binds, a declared function binds the file's own
    let ok = run(
        "function target() {}\nconst h = target;\nexport function f() { return h(); }",
        "app_ts_f",
    );
    assert_eq!(ok, ["app_ts_target"]);
}

// graphify-rs-0gc.72: a plain class annotation types a parameter or a local (upstream #4598),
// and an unannotated, `any` or generic one types nothing.
#[test]
fn annotated_parameters_and_locals_type_the_receiver() {
    let get = |b: &str| ts_get_targets(b, "app_ts_f");
    let p = "export function f(c: Cache) { return c.get(); }";
    assert_eq!(get(p), ["lib_ts_cache_get"]);
    let l = "export function f() { const c: Store = make(); return c.get(); }";
    assert_eq!(get(l), ["lib_ts_store_get"]);
    for b in [
        "export function f(c) { return c.get(); }",
        "export function f(c: any) { return c.get(); }",
        "export function f(c: Cache | null) { return c.get(); }",
        "export function f(c: Array<Cache>) { return c.get(); }",
        "export function f(c: Cache, d: Store) { c = d; return c.get(); }",
    ] {
        assert!(get(b).is_empty(), "{b}");
    }
}

fn ts_calls(files: &[(&str, &str)], caller: &str) -> Vec<String> {
    let results: Vec<_> = files
        .iter()
        .map(|(r, s)| crate::extract::file_from_bytes(r, s.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(r, _)| r.to_string()).collect();
    crate::extract::resolve(&results, &names, 1)
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls" && e.source.ends_with(caller))
        .map(|e| e.target.clone())
        .collect()
}

// Review of #287: an annotation is the last resort, so an annotated alias or function value keeps
// its alias / `!fn` binding.
#[test]
fn annotated_alias_and_function_value_still_bind() {
    let a = "function helper() {}\nconst h: Handler = helper;\nexport function f() { h(); }\n";
    assert_eq!(ts_calls(&[("app.ts", a)], "app_ts_f"), ["app_ts_helper"]);
    let b =
        "export const helper: Fn = () => {};\nconst h = helper;\nexport function f() { h(); }\n";
    assert_eq!(ts_calls(&[("app.ts", b)], "app_ts_f"), ["app_ts_helper"]);
}

// Review of #287: an annotation naming an imported external type does not bind to an unrelated
// class of the same name that the file neither declares nor imports.
#[test]
fn annotation_needs_the_type_declared_or_imported() {
    let other = ("other.ts", "export class Logger { log() {} }\n");
    let ext =
        "import { Logger } from '@nestjs/common';\nexport function f(l: Logger) { l.log(); }\n";
    assert!(ts_calls(&[other, ("app.ts", ext)], "app_ts_f").is_empty());
    let own = "import { Logger } from './other';\nexport function f(l: Logger) { l.log(); }\n";
    assert_eq!(
        ts_calls(&[other, ("app.ts", own)], "app_ts_f"),
        ["other_ts_logger_log"]
    );
}

// #494: aliases bind in a TS file as in a JS one: an import, a renamed import, a local
// function, and an alias called inside a closure.
#[test]
fn aliases_bind_in_typescript() {
    let lib = (
        "lib.ts",
        "export function persist() {}\nexport function load() {}\n",
    );
    let imports = "import { persist, load as read } from './lib';\nfunction local() {}\n";
    for (body, want) in [
        ("const p = persist; p();", "lib_ts_persist"),
        ("const p = read; p();", "lib_ts_load"),
        ("const p = local; p();", "app_ts_local"),
        (
            "const p = persist; [1].forEach(() => p());",
            "lib_ts_persist",
        ),
    ] {
        let app = format!("{imports}export function f(): void {{ {body} }}\n");
        assert_eq!(
            ts_calls(&[lib, ("app.ts", &app)], "app_ts_f"),
            [want],
            "{body}"
        );
    }
}
