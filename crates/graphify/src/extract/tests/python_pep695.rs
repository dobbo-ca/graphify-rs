//! D-111 (graphify-rs-0gc.84, upstream #5682): PEP 695 type parameters make no type reference.

use crate::extract::file_from_bytes;

#[test]
fn test_pep695_type_params_make_no_refs_d111() {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes(
        "m.py",
        concat!(
            "class Box[T: int, *Ts, **P]:\n",
            "    def get[U](self, x: T, y: U, z: Real) -> T: ...\n",
            "\n",
            "def f[V](a: V, b: Box) -> V: ...\n",
            "\n",
            "type Alias[W] = list[W]\n",
        )
        .as_bytes(),
    );
    let names: Vec<&str> = r.type_refs.iter().map(|t| t.name.as_str()).collect();
    for tp in ["T", "Ts", "P", "U", "V", "W"] {
        assert!(!names.contains(&tp), "{tp} in {names:?}");
    }
    assert!(
        names.contains(&"Real") && names.contains(&"Box"),
        "{names:?}"
    );
    assert!(r.defs.iter().any(|d| d.name == "Alias"));
    assert!(!r.defs.iter().any(|d| d.name == "W"));
}

#[test]
fn test_type_param_scope_is_its_def_d111() {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes("m.py", b"def f[T](a: T): ...\n\ndef g(a: T): ...\n");
    let n = r.type_refs.iter().filter(|t| t.name == "T").count();
    assert_eq!(n, 1);
}
