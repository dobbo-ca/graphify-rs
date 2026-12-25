//! #441 (D-393): a base named by one type declared in two files of one namespace.

use super::csharp_calls_tests::cs_call_edges;
use crate::extract::{file, kinds, resolve};
use crate::testutil::TempDir;

const BOX: &str = "namespace N { public class Box { public void A() {} } }\n";
const E: &str =
    "namespace N { public class E : Box { public void M() { this.A(); base.A(); } } }\n";

#[test]
fn duplicate_base_binds_the_first_file() {
    assert_eq!(
        cs_call_edges(&[("B.cs", BOX), ("A.cs", BOX), ("E.cs", E)]),
        ["E.M()[E.cs] -> Box.A()[A.cs] EXTRACTED 1"]
    );
    // A child namespace sees its parent's types.
    let child = E.replace("namespace N ", "namespace N.Sub ");
    assert_eq!(
        cs_call_edges(&[("A.cs", BOX), ("B.cs", BOX), ("E.cs", &child)]),
        ["E.M()[E.cs] -> Box.A()[A.cs] EXTRACTED 1"]
    );
}

#[test]
fn duplicate_base_of_another_arity_or_namespace_stays_unbound() {
    let none: [&str; 0] = [];
    let generic = BOX.replace("class Box", "class Box<T>");
    assert_eq!(
        cs_call_edges(&[("A.cs", BOX), ("B.cs", &generic), ("E.cs", E)]),
        none
    );
    let other = BOX.replace("namespace N ", "namespace P ");
    assert_eq!(
        cs_call_edges(&[("A.cs", BOX), ("B.cs", &other), ("E.cs", E)]),
        none
    );
    // Both in one namespace the referrer does not open.
    let unseen = E.replace("namespace N ", "namespace Q ");
    assert_eq!(
        cs_call_edges(&[("A.cs", BOX), ("B.cs", BOX), ("E.cs", &unseen)]),
        none
    );
}

/// The type references and calls of `files`, as `from relation to[file]`; "" is a stub's file.
fn binds(files: &[(&str, &str)]) -> Vec<String> {
    kinds::register_kinds();
    let root = TempDir::new();
    for &(rel, src) in files {
        root.write(rel, src.as_bytes());
    }
    let results: Vec<_> = (files.iter())
        .map(|(rel, _)| file(root.path(), rel).unwrap_or_else(|e| panic!("File({rel}): {e}")))
        .collect();
    let rels: Vec<String> = files.iter().map(|(r, _)| r.to_string()).collect();
    let ext = resolve(&results, &rels, 1);
    let node = |id: &str| ext.nodes.iter().find(|n| n.id == id).expect(id);
    let mut out: Vec<String> = (ext.edges.iter())
        .filter(|e| matches!(e.relation.as_str(), "inherits" | "references" | "calls"))
        .map(|e| {
            let (from, to) = (node(&e.source), node(&e.target));
            let rel = e.relation.as_str();
            format!("{} {rel} {}[{}]", from.label, to.label, to.source_file)
        })
        .collect();
    out.sort();
    out
}

#[test]
fn delegates_of_two_arities_are_not_one_type() {
    let plain = "namespace N { public delegate void H(); }\n";
    let generic = "namespace N { public delegate void H<T>(T x); }\n";
    let user = "namespace N { public class U { public void M(H h) {} } }\n";
    assert_eq!(
        binds(&[("A.cs", plain), ("B.cs", generic), ("U.cs", user)]),
        ["U.M() references H[]"]
    );
    assert_eq!(
        binds(&[("A.cs", plain), ("B.cs", plain), ("U.cs", user)]),
        ["U.M() references H[A.cs]"]
    );
}

const STUBS: [&str; 2] = ["E inherits Box[]", "E.M() references Box[]"];
const BOUND: [&str; 3] = [
    "E inherits Box[A.cs]",
    "E.M() calls Box.A()[A.cs]",
    "E.M() references Box[A.cs]",
];

/// [`binds`] of `N.Box` in `A.cs` and `B.cs`, and `e` in `E.cs`.
fn with_two(e: &str) -> Vec<String> {
    binds(&[("A.cs", BOX), ("B.cs", BOX), ("E.cs", e)])
}

#[test]
fn a_using_alias_of_the_name_leaves_the_stub() {
    let e =
        "using N;\n@namespace R { @public class E : Box { public void M(Box b) { this.A(); } } }\n";
    assert_eq!(with_two(&e.replace('@', "")), BOUND);
    let alias = "using Box = Ext.Crate; ";
    assert_eq!(with_two(&e.replacen('@', alias, 1).replace('@', "")), STUBS);
    assert_eq!(with_two(&e.replacen('@', "", 1).replace('@', alias)), STUBS);
}

#[test]
fn a_qualifier_must_be_the_namespace() {
    let e = |q: &str| {
        with_two(&format!(
            "namespace N {{ public class E : {q}Box {{ public void M({q}Box b) {{ this.A(); }} }} }}\n"
        ))
    };
    assert_eq!(e("Ext.Lib."), STUBS);
    assert_eq!(e("N."), BOUND);
    assert_eq!(e("global::N."), BOUND);
    // An alias of the qualifier is another namespace.
    let aliased = "using N = Ext.Lib;\nnamespace Q { public class E : N.Box { public void M(N.Box b) { this.A(); } } }\n";
    assert_eq!(with_two(aliased), STUBS);
}

#[test]
fn the_arity_written_must_be_the_candidates() {
    let e = |t: &str| {
        format!(
            "namespace N {{ public class E : {t} {{ public void M({t} b) {{ this.A(); }} }} }}\n"
        )
    };
    assert_eq!(with_two(&e("Box<int>")), STUBS);
    assert_eq!(with_two(&e("N.Box<int>")), STUBS);
    let two = |e: &str| {
        let generic = BOX.replace("class Box", "class Box<T>");
        binds(&[("A.cs", &generic), ("B.cs", &generic), ("E.cs", e)])
    };
    assert_eq!(two(&e("Box")), STUBS);
    assert_eq!(two(&e("Box<int>")), BOUND);
    assert_eq!(two(&e("N.Box<int>")), BOUND);
}

#[test]
fn a_member_sees_what_its_own_type_sees() {
    let e = "namespace N { public class K { public void M(Box b) {} } }\n\
             namespace Q { public class E : Box { public void M(Box b) {} } }\n";
    assert_eq!(
        with_two(e),
        [
            "E inherits Box[]",
            "E.M() references Box[]",
            "K.M() references Box[A.cs]"
        ]
    );
    // A nested type's member sees what the outer type sees.
    let nested = "namespace N { public class K { class I { void M() { F<Box>(); } } } }\n";
    assert_eq!(with_two(nested), ["I.M() references Box[A.cs]"]);
}

#[test]
fn a_nested_type_of_the_name_leaves_the_stub() {
    let own = "namespace N { public class U { delegate void Box(); void M(Box b) {} } }\n";
    assert_eq!(with_two(own), ["U.M() references Box[]"]);
    let base = "namespace N { public class P { public class Box {} }\n\
                public class U : P { void M(Box b) {} } }\n";
    assert_eq!(
        with_two(base),
        ["U inherits P[E.cs]", "U.M() references Box[]"]
    );
}

#[test]
fn the_declaration_of_the_nearest_directory_wins() {
    let e = "namespace N { public class E : Box { public void M(Box b) { this.A(); } } }\n";
    let of = |file: &str| {
        binds(&[
            ("samples/A/Core/Box.cs", BOX),
            ("samples/B/Core/Box.cs", BOX),
            (file, e),
        ])
    };
    let bound = |dir: &str| BOUND.map(|b| b.replace("A.cs", &format!("{dir}/Core/Box.cs")));
    assert_eq!(of("samples/B/Web/E.cs"), bound("samples/B"));
    assert_eq!(of("samples/A/Web/E.cs"), bound("samples/A"));
    // No nearest one.
    assert_eq!(of("samples/C/E.cs"), STUBS);
}

#[test]
fn a_new_of_a_delegate_binds_beside_its_generic_twin() {
    let two = "namespace N { public delegate void H(); public delegate void H<T>(T x); }\n";
    let user = "namespace N { public class U { void Foo() {} public void M() { var h = new H(Foo); } } }\n";
    assert_eq!(
        binds(&[("A.cs", two), ("U.cs", user)]),
        ["U.M() calls H[A.cs]"]
    );
}

#[test]
fn copies_of_two_projects_leave_a_third_its_stub() {
    let copy = "namespace System { public struct HashCode { public void Add(int x) {} } }\n";
    let key = "using System;\nnamespace App { public class Key { int Hash(HashCode h) { return 1; } } }\n";
    let of = |a: &str, b: &str, k: &str| binds(&[(a, copy), (b, copy), (k, key)]);
    let (a, b) = ("a/Compat/HashCode.cs", "b/Compat/HashCode.cs");
    let stub = ["Key.Hash() references HashCode[]"];
    assert_eq!(of(a, b, "c/Key.cs"), stub);
    assert_eq!(of(a, b, "Key.cs"), stub);
    // Nor when all the projects have one parent.
    let (src_a, src_b) = (format!("src/{a}"), format!("src/{b}"));
    assert_eq!(of(&src_a, &src_b, "src/c/Key.cs"), stub);
    assert_eq!(
        of(&src_a, &src_b, "src/b/Key.cs"),
        ["Key.Hash() references HashCode[src/b/Compat/HashCode.cs]"]
    );
    assert_eq!(
        of(a, b, "b/Key.cs"),
        ["Key.Hash() references HashCode[b/Compat/HashCode.cs]"]
    );
    // The copies of one directory are one type.
    assert_eq!(
        of("lib/A.cs", "lib/B.cs", "c/Key.cs"),
        ["Key.Hash() references HashCode[lib/A.cs]"]
    );
    // A stub as the base: no call into a copy either.
    let base = "namespace N { public class Box { protected void A(int x) {} } }\n";
    let e = "namespace N { public class E : Box { void M() { this.A(1); base.A(2); A(3); } } }\n";
    let (a, b) = ("src/AppA/Compat/Box.cs", "src/AppB/Compat/Box.cs");
    assert_eq!(
        binds(&[(a, base), (b, base), ("src/AppC/E.cs", e)]),
        ["E inherits Box[]"]
    );
}

/// The scopes of a file are read once, not once per reference (a debug build took 6.5 s for 8000
/// types, and four times that for twice as many).
#[test]
fn many_references_of_one_file_stay_fast() {
    kinds::register_kinds();
    let types: String = (0..12_000)
        .map(|i| format!("public class K{i} {{ void M(Box b) {{}} void O() {{}} }}\n"))
        .collect();
    let e = format!("namespace N {{\n{types}}}\n");
    let rels = ["A.cs", "B.cs", "E.cs"].map(str::to_string);
    let results: Vec<_> = (rels.iter().zip([BOX, BOX, &e]))
        .map(|(rel, src)| crate::extract::file_from_bytes(rel, src.as_bytes()))
        .collect();
    let start = std::time::Instant::now();
    let ext = resolve(&results, &rels, 1);
    assert!(start.elapsed().as_secs() < 8, "{:?}", start.elapsed());
    let bound = ext.edges.iter().filter(|e| e.target == "a_cs_box").count();
    assert!(bound >= 12_000, "{bound} edges");
}
