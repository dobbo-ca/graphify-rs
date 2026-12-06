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
