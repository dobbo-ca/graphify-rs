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
