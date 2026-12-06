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

fn run_edges(run_src: &str) -> bool {
    let e = extract_all(&[
        ("obj.js", "export default { foo() { return 1; } };\n"),
        ("run.js", run_src),
    ]);
    e.iter().any(|(_, r, t)| r == "calls" && t == "foo()")
}

// Review of #191: a local of the same name hides the default import.
#[test]
fn shadowed_receiver_binds_nothing() {
    let head = "import m from './obj.js';\n";
    assert!(
        run_edges(&format!("{head}export function run() {{ m.foo(); }}")),
        "control"
    );
    for body in [
        "export function run(m) { m.foo(); }",
        "export function run() { const m = make(); m.foo(); }",
        "export function run() { let m; m.foo(); }",
        "export function run() { try {} catch (m) { m.foo(); } }",
        "export function run(xs) { for (const m of xs) { m.foo(); } }",
        "export const run = (m) => m.foo();",
        "export function run() { { const m = make(); m.foo(); } }",
    ] {
        assert!(!run_edges(&format!("{head}{body}")), "{body}");
    }
    // A shadow in another function does not hide the import here.
    let other =
        format!("{head}function a(m) {{ return m; }}\nexport function run() {{ m.foo(); }}");
    assert!(run_edges(&other));
}

// Review of #191: a top-level declaration of the same name earlier in the file owns the id, so
// the object's method has no node of its own and nothing binds to it.
#[test]
fn method_sharing_a_top_level_id_binds_nothing() {
    for obj in [
        "function foo() { return 1; }\nexport default { foo() { return 2; } };\n",
        "export const foo = () => 1;\nexport default { foo() { return 2; } };\n",
    ] {
        let e = extract_all(&[
            ("obj.js", obj),
            (
                "run.js",
                "import m from './obj.js';\nexport function run() { m.foo(); }\n",
            ),
        ]);
        assert!(
            !e.iter().any(|(s, r, _)| s == "run()" && r == "calls"),
            "{obj}: {e:?}"
        );
    }
}
