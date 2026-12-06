//! graphify-rs-0gc.41: `import m from './obj'; m.foo()` binds through
//! `export default { foo() {} }`. Upstream 0.9.127 binds it (EXTRACTED). A spread, a computed
//! key or a getter makes the member set uncertain, so no edge.

use crate::extract::tests::util::extract_all;

fn edges(obj: &str) -> Vec<(String, String, String)> {
    extract_all(&[
        ("obj.js", obj),
        (
            "run.js",
            "import m from './obj.js';\nexport function run() { m.foo(); m.bar(); }\n",
        ),
    ])
    .into_iter()
    .filter(|(_, r, _)| r == "calls")
    .collect()
}

fn has(e: &[(String, String, String)], t: &str) -> bool {
    e.iter().any(|(s, _, x)| s == "run()" && x == t)
}

#[test]
fn default_object_method_binds_through_the_import() {
    let e = edges("export default { foo() { return 1; }, bar: function () {} };\n");
    assert!(has(&e, "foo()"), "{e:?}");
    // a pair value is no node, so no edge for bar
    assert!(!has(&e, "bar()"), "{e:?}");
}

#[test]
fn uncertain_object_binds_nothing() {
    for obj in [
        "const x = {};\nexport default { ...x, foo() {} };\n",
        "export default { ['f' + 'oo']() {}, foo() {} };\n",
        "export default { get foo() { return 1; }, bar() {} };\n",
        "export default { foo() {}, foo() {} };\n",
    ] {
        let e = edges(obj);
        assert!(!has(&e, "foo()"), "{obj}: {e:?}");
    }
}
