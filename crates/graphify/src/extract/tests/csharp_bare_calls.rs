//! #441 (D-393): a base named by one type declared in two files of one namespace.
//! #429 (D-392): the method a bare `M()` calls, by C# name lookup.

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
fn duplicate_base_of_another_arity_or_namespace_is_no_rival() {
    let none: [&str; 0] = [];
    // #930: the one of the arity and the namespace that `E` sees.
    let one = ["E.M()[E.cs] -> Box.A()[A.cs] EXTRACTED 1"];
    let generic = BOX.replace("class Box", "class Box<T>");
    assert_eq!(
        cs_call_edges(&[("A.cs", BOX), ("B.cs", &generic), ("E.cs", E)]),
        one
    );
    let other = BOX.replace("namespace N ", "namespace P ");
    assert_eq!(
        cs_call_edges(&[("A.cs", BOX), ("B.cs", &other), ("E.cs", E)]),
        one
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
        ["U.M() references H[A.cs]"]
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

/// #674: [`binds`] of the lone `decl` in `A.cs`, and `e` in `E.cs`.
fn with_one(decl: &str, e: &str) -> Vec<String> {
    binds(&[("A.cs", decl), ("E.cs", e)])
}

/// `E` and its method, both naming `t`.
fn uses_of(t: &str) -> String {
    format!("public class E : {t} {{ public void M({t} b) {{ this.A(); }} }}")
}

const BOX_T: &str = "namespace N { public class Box<T> { public void A() {} } }\n";
const SUB: &str = "namespace N.Sub { public class Box { public void A() {} } }\n";

#[test]
fn a_lone_candidate_that_the_written_name_rules_out_is_a_stub() {
    let (e, sub, int) = (uses_of("Box"), uses_of("Sub.Box"), uses_of("Box<int>"));
    let mut bad = Vec::new();
    for (decl, src) in [
        // An alias of the name to another type.
        (
            BOX,
            format!("using Box = Ext.Crate;\nnamespace Q {{ {e} }}"),
        ),
        (
            BOX,
            format!("using N; using Box = N.Crate;\nnamespace Q {{ {e} }}"),
        ),
        (
            BOX,
            format!("namespace Q {{ using N; using Box = Ext.Crate; {e} }}"),
        ),
        (BOX, format!("using Box = Ext.Crate;\nnamespace Q; {e}")),
        (
            BOX,
            format!("using Box = Ext.Box<int>;\nnamespace Q {{ {e} }}"),
        ),
        (
            BOX,
            format!("using Ext = Other;\nnamespace Q {{ using Box = Ext.Box; {e} }}"),
        ),
        // In the namespace of the type itself: legal only where that type is not referenced.
        (BOX, format!("namespace N {{ using Box = Ext.Crate; {e} }}")),
        // The nearest alias decides.
        (
            BOX,
            format!(
                "using L = N;\nnamespace Q {{ using L = Ext.Lib; {} }}",
                uses_of("L.Box")
            ),
        ),
        // A qualifier.
        (BOX, format!("namespace N {{ {} }}", uses_of("Ext.Lib.Box"))),
        (BOX, format!("namespace N {{ {} }}", uses_of("System.Box"))),
        (
            BOX,
            format!("namespace N {{ {} }}", uses_of("Map<int>.Box")),
        ),
        (BOX, format!("namespace App {{ {} }}", uses_of("App.Box"))),
        (SUB, format!("namespace Q {{ {} }}", uses_of("N.Box"))),
        (
            SUB,
            format!("namespace N {{ {} }}", uses_of("global::Sub.Box")),
        ),
        (
            BOX,
            format!("using N = Ext;\nnamespace Q {{ {} }}", uses_of("N.Box")),
        ),
        (SUB, format!("using Sub = Ext;\nnamespace Q {{ {sub} }}")),
        // The arity.
        (BOX, format!("namespace N {{ {int} }}")),
        (BOX, format!("namespace N {{ {} }}", uses_of("N.Box<int>"))),
        (BOX_T, format!("namespace Q {{ {} }}", uses_of("N.Box"))),
        (
            BOX_T,
            format!("namespace N {{ {} }}", uses_of("Box<int, int>")),
        ),
    ] {
        if with_one(decl, &src) != STUBS {
            bad.push(src);
        }
    }
    assert_eq!(bad, NONE);
    // `global::Box` is of no namespace.
    let field = "namespace N { public class E { global::Box b; } }\n";
    assert!(!with_one(BOX, field).contains(&"E references Box[A.cs]".to_string()));
}

#[test]
fn a_lone_candidate_the_written_name_allows_binds() {
    let (e, sub, int) = (uses_of("Box"), uses_of("Sub.Box"), uses_of("Box<int>"));
    let mut bad = Vec::new();
    for (decl, src) in [
        // An alias that names the type, also with its arguments.
        (BOX, format!("using Box = N.Box;\nnamespace Q {{ {e} }}")),
        (
            BOX,
            format!("using Box = global::N.Box;\nnamespace Q {{ {e} }}"),
        ),
        (BOX, format!("using Box = N . Box;\nnamespace Q {{ {e} }}")),
        (
            BOX_T,
            format!("using Box = N.Box<int>;\nnamespace Q {{ {e} }}"),
        ),
        (SUB, format!("namespace N {{ using Box = Sub.Box; {e} }}")),
        (
            BOX,
            format!("using X = N;\nnamespace Q {{ using Box = X.Box; {e} }}"),
        ),
        (
            BOX,
            format!("using X = N.Box;\nnamespace Q {{ using Box = X; {e} }}"),
        ),
        // C# finds these before the alias of the file: a type of a namespace around the class,
        // and one of a `using` inside it.
        (
            BOX,
            format!("using Box = Ext.Crate;\nnamespace N {{ {e} }}"),
        ),
        (BOX, format!("using Box = Ext.Crate;\nnamespace N.Sub; {e}")),
        (
            BOX,
            format!("using Box = Ext.Crate;\nnamespace Q {{ using N; {e} }}"),
        ),
        (
            SUB,
            format!("using Box = Ext.Crate;\nnamespace N {{ using Sub; {e} }}"),
        ),
        (SUB, format!("using Sub = Ext;\nnamespace N {{ {sub} }}")),
        // An alias has no type arguments.
        (
            BOX_T,
            format!("using Box = Ext.Crate; using N;\nnamespace Q {{ {int} }}"),
        ),
        // A branch that may not be the one built.
        (
            BOX,
            format!("using N;\n#if X\nusing Box = Ext.Crate;\n#endif\nnamespace Q {{ {e} }}"),
        ),
        // Qualifiers.
        (BOX, uses_of("N.Box")),
        (BOX, uses_of("global::N.Box")),
        (BOX, format!("namespace N {{ {} }}", uses_of("@N.Box"))),
        (SUB, format!("namespace N {{ {sub} }}")),
        (SUB, format!("namespace N.Other {{ {sub} }}")),
        (
            SUB,
            format!("namespace N {{ namespace Other {{ {sub} }} }}"),
        ),
        (
            BOX,
            format!("using X = N;\nnamespace Q {{ {} }}", uses_of("X.Box")),
        ),
        (
            SUB,
            format!("using X = N;\nnamespace Q {{ {} }}", uses_of("X.Sub.Box")),
        ),
        (
            SUB,
            format!("namespace N {{ using X = Sub; {} }}", uses_of("X.Box")),
        ),
        (
            SUB,
            format!(
                "extern alias X;\nnamespace Q {{ {} }}",
                uses_of("X::N.Sub.Box")
            ),
        ),
        (
            BOX_T,
            format!("namespace Q {{ {} }}", uses_of("N.Box<int>")),
        ),
        // A comment is no type argument.
        (
            BOX_T,
            format!("namespace N {{ {} }}", uses_of("Box<int /* n */>")),
        ),
        // No `using` in sight: a global one can be in another file, or in the project.
        (BOX, format!("namespace Q {{ {e} }}")),
        (BOX_T, format!("namespace Q {{ {int} }}")),
        // A namespace that the parser or a directive leaves in doubt.
        (BOX, format!("namespace Q {{ {} }} }}", uses_of("Ext.Box"))),
    ] {
        if with_one(decl, &src) != BOUND {
            bad.push(src);
        }
    }
    assert_eq!(bad, NONE);
    for decl in [
        "#if X\nnamespace M {\n#else\nnamespace N {\n#endif\npublic class Box { public void A() {} } }\n",
        "#if X\nnamespace M;\n#else\nnamespace N;\n#endif\npublic class Box { public void A() {} }\n",
        "namespace N;\npublic class Box { public void A() {} }\n",
        "namespace N { public partial class Box { public void A() {} } }\nnamespace N { public partial class Box { } }\n",
    ] {
        let e = format!("namespace Q {{ {} }}", uses_of("N.Box"));
        assert_eq!(with_one(decl, &e), BOUND, "{decl}");
    }
}

#[test]
fn a_reference_without_a_base_binds_as_written() {
    // `global::Box`, an alias of the name is not it.
    let decl = "public class Box { public void A() {} }\n";
    let e = "using Box = Ext.Crate;\nnamespace Q { public class E { global::Box b; } }\n";
    let to = |v: Vec<String>| v.contains(&"E references Box[A.cs]".to_string());
    assert!(to(with_one(decl, e)));
    // `X::Box`, `X` an alias of the namespace.
    let e = "using X = N; using Box = Ext.Crate;\nnamespace Q { public class E { X::Box b; } }\n";
    assert!(to(with_one(BOX, e)));
    assert!(!to(with_one(BOX, &e.replace("= N", "= Ext"))));
    let generic = "public class Box<T> { public void A() {} }\n";
    let e = "namespace Q { public class E { global::Box<int> b; } }\n";
    assert!(to(with_one(generic, e)));
    // An attribute.
    let foo = "namespace N { public class Foo : System.Attribute {} }\n";
    let e = |a: &str| format!("namespace N {{ public class E {{ [{a}] void M() {{}} }} }}\n");
    let to = |a: &str| with_one(foo, &e(a)).contains(&"E.M() references Foo[A.cs]".to_string());
    assert!(to("Foo") && to("N.Foo"));
    assert!(!to("Ext.Lib.Foo"));
    // The file's own type of the name: a stub beside it.
    let own = "namespace N { class Version {} class E { System.Version a; N.Version b; } }\n";
    let both = ["E references Version[E.cs]", "E references Version[]"];
    assert_eq!(binds(&[("E.cs", own)]), both);
    // `R` in the file of `R<T>`: as before, no edge.
    let generic = "namespace N { public class Box<T> : Box {} }\n";
    assert_eq!(binds(&[("A.cs", generic)]), NONE);
}

#[test]
fn a_candidate_of_the_directory_is_read_as_a_lone_one() {
    let other = BOX.replace("namespace N ", "namespace P ");
    let of = |t: &str| {
        let e = format!("namespace Q {{ {} }}", uses_of(t));
        binds(&[("p/A.cs", BOX), ("q/B.cs", &other), ("p/E.cs", &e)])
    };
    assert_eq!(of("Box"), BOUND.map(|b| b.replace("A.cs", "p/A.cs")));
    assert_eq!(of("N.Box"), BOUND.map(|b| b.replace("A.cs", "p/A.cs")));
    // #921: the one written in full, of another directory.
    let far = BOUND.map(|b| b.replace("A.cs", "q/B.cs"));
    assert_eq!(of("global::P.Box"), far);
}

/// An alias of the project can be declared where no file read here has it: a `.props` file, a
/// folder outside the graph, or a `using` in a spelling that is not read.
#[test]
fn a_name_that_an_unseen_alias_can_stand_for_binds() {
    let e = format!("namespace Q {{ {} }}", uses_of("L.Box"));
    let bound = |a: &str, e: &str, g: &str| {
        let files = [("A.cs", a), ("E.cs", e), ("G.cs", g)];
        assert_eq!(binds(&files), BOUND, "{e} {g}");
    };
    bound(BOX, &e, "");
    bound(BOX_T, &format!("namespace Q {{ {} }}", uses_of("Box")), "");
    let nested = uses_of("Box");
    bound(
        BOX,
        &format!("namespace Q {{ using Box = L.Box; {nested} }}"),
        "",
    );
    bound(
        BOX,
        &format!("namespace Q {{ using Box = L; {nested} }}"),
        "",
    );
    for g in [
        "global using L = N;",
        "global\tusing L = N;",
        "global\nusing L = N;",
        "global using @L = N;",
        "global using L/*c*/= N;",
        "global using unsafe L = N;",
        "using L /* the ns */ = N;",
        "using /* the ns */ L = N;",
        "using L/**/=N;",
    ] {
        if g.starts_with("global") {
            bound(BOX, &e, g);
        }
        bound(BOX, &format!("{g}\n{e}"), "");
    }
    // An alias that is not read, nearer than one that is.
    let near = uses_of("L.Box");
    let near = format!("using L = Ext;\nnamespace Q {{ using L /*c*/ = N; {near} }}");
    bound(BOX, &near, "");
    // A name that is no alias's.
    let system = format!("namespace Q {{ {} }}", uses_of("System.Box"));
    assert_eq!(with_one(BOX, &system), STUBS);
}

/// The `global::` of a nested type or a type parameter, which has no reference, is not that of
/// its first type argument.
#[test]
fn the_type_argument_of_a_skipped_name_keeps_its_own_qualifier() {
    let a = "public class Box<T> {}\nnamespace N { public class Foo {} }\n";
    for e in [
        "class E { class Box {} global::Box<Foo> f; }",
        "class E { class Lazy {} global::Lazy<Foo> f; }",
        "class E<Box> { global::Box<Foo> f; }",
    ] {
        let got = with_one(a, &format!("namespace N {{ {e} }}\n"));
        assert!(got.contains(&"E references Foo[A.cs]".to_string()), "{e}");
    }
}

/// `A.B<C.D<int>>` names `B`, with `D` as its argument (D-398): each is judged by its own name.
#[test]
fn a_type_argument_read_from_a_qualified_generic_binds() {
    for (name, t) in [
        ("Lazy", "System.Lazy<N.Box<int>>"),
        ("Func", "global::System.Func<string, N.Box<int>>"),
    ] {
        let e = format!("using Box = Ext.Crate;\nnamespace Q {{ public class E {{ {t} f; }} }}\n");
        let stub = format!("E references {name}[]");
        assert_eq!(
            with_one(BOX_T, &e),
            ["E references Box[A.cs]", &stub],
            "{t}"
        );
    }
}

/// Each level doubled the time.
#[test]
fn an_alias_declared_again_at_each_level_is_read_once_a_level() {
    let open: String = (0..40)
        .map(|i| format!("namespace n{i} {{ using L = L.S; "))
        .collect();
    let e = format!("{open} {} {}", uses_of("L.Box"), "}".repeat(40));
    assert_eq!(with_one(BOX, &e), STUBS);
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

/// The calls edges of one file `A.cs`, as `from -> to`, of either confidence (D-423).
fn calls(src: &str) -> Vec<String> {
    let all = cs_call_edges(&[("A.cs", src)]);
    let short = |e: &String| {
        let e = e.replace("[A.cs]", "");
        e.replace(" INFERRED 0.85", "").replace(" EXTRACTED 1", "")
    };
    all.iter().map(short).collect()
}

const NONE: [&str; 0] = [];
const OTHER: &str = "class Other { void M(){} }\n";

#[test]
fn a_bare_call_walks_the_type_its_bases_and_the_enclosing_types() {
    let two = "class A { void M(){} void Go(){ M(); } } class B { void M(){} void Go(){ M(); } }\n";
    assert_eq!(calls(two), ["A.Go() -> A.M()", "B.Go() -> B.M()"]);
    // A base, in another file, at any depth.
    let base = "class Base0 { protected void M(){} } class Base : Base0 { private void M(){} }\n";
    let d = "class D : Base { void Go(){ M(); } }\n";
    assert_eq!(
        cs_call_edges(&[("Base.cs", base), ("D.cs", d), ("Other.cs", OTHER)]),
        ["D.Go()[D.cs] -> Base0.M()[Base.cs] INFERRED 0.85"]
    );
    // The enclosing types, and their bases.
    let outer =
        "class Outer { static void M(){} class Mid { class Inner { void Go(){ M(); } } } }\n";
    assert_eq!(
        calls(&format!("{outer}{OTHER}")),
        ["Inner.Go() -> Outer.M()"]
    );
    let up = "class Outer : Base { class Inner : IFoo { void Go(){ M(); } } }\nclass Base { public void M(){} }\n";
    assert_eq!(calls(&format!("{up}{OTHER}")), ["Inner.Go() -> Base.M()"]);
    let mid = "class Outer { class Mid { static void M(){} class Inner { void Go(){ M(); } } } }\n";
    assert_eq!(calls(&format!("{mid}{OTHER}")), ["Inner.Go() -> Mid.M()"]);
}

#[test]
fn a_bare_call_picks_by_argument_count() {
    // Nothing fits: not a method of another type.
    let a = "class A { void M(int a){} void Go(){ M(); } }\n";
    assert_eq!(calls(&format!("{a}{OTHER}")), NONE);
    // The count may be misread: the lone method of the name keeps its edge.
    let opt = "class A { void M([Optional] int a){} void Go(){ M(); } }\n";
    assert_eq!(calls(opt), ["A.Go() -> A.M()"]);
    // Nor when two fit.
    let two = "class A { void M(int a){} void M(string a){} }\nclass D : A2 { void Go(){ M(1); } }\nclass A2 { public void M(int a){} public void M(string a){} }\n";
    let other = "class Other { void M(int a){} }\n";
    assert_eq!(
        cs_call_edges(&[
            ("A.cs", other),
            ("B.cs", &two.replace("class A {", "class Z {"))
        ]),
        NONE
    );
    // The base overload that does.
    let b = "class B { public void M(){} } class A : B { void M(int a){} void Go(){ M(); } }\n";
    assert_eq!(calls(&format!("{b}{OTHER}")), ["A.Go() -> B.M()"]);
}

#[test]
fn a_local_a_parameter_or_a_delegate_member_is_no_method() {
    for go in [
        "void Go(){ void M(){} M(); }",
        "void Go(){ M(); void M(){} }",
        "void Go(Action M){ M(); }",
        "void Go(){ Action M = null; M(); }",
        "void Go(){ if (true) { Action M = null; F(() => M()); } }",
        "void Go(){ F(M => M()); F(delegate(Action M) { M(); }); }",
        "void Go(){ foreach (var M in Ms) M(); }",
        "void Go(){ foreach (var (n, M) in Ms) M(); }",
        "void Go(){ var (n, M) = Two(); M(); }",
        "void Go(object o){ if (o is Action M) M(); G(out Action N); }",
        "void Go(){ for (Action M = null; ; ) M(); }",
        "void Go(object o){ switch (o) { case Action M: M(); break; } }",
        "int Go(object o) => o switch { Action M => M(), _ => 0 };",
    ] {
        let a = format!("class A {{ void M(){{}} {go} }}\n");
        assert_eq!(calls(&a), NONE, "{go}");
        let nested = format!("class A {{ class I {{ void M(){{}} {go} }} }}\n");
        assert_eq!(calls(&nested), NONE, "nested {go}");
    }
    for member in [
        "event Action M;",
        "Action M;",
        "Func<int>? M { get; }",
        "delegate void H(); H M;",
        "event Action M { add {} remove {} }",
    ] {
        let of = |t: &str| format!("class {t} {{ {member} void Go(){{ M(); }} }}\n");
        assert_eq!(calls(&format!("{}{OTHER}", of("A"))), NONE, "{member}");
        let nested = format!("class Outer {{ static void M(){{}} {} }}\n", of("I"));
        assert_eq!(calls(&nested), NONE, "nested {member}");
    }
    let base = "class B { protected event Action M; } class D : B { void Go(){ M(); } }\n";
    assert_eq!(calls(&format!("{base}{OTHER}")), NONE);
    // Outside the scope of the local, and past a member that nothing can call.
    let out = "class A { void M(){} void Go(){ { Action M = null; M(); } M(); } }\n";
    assert_eq!(calls(out), ["A.Go() -> A.M()"]);
    let case = "class A { void M(){} void Go(int k){ switch (k) { case 1: Action M = null; M(); break; } M(); } }\n";
    assert_eq!(calls(case), ["A.Go() -> A.M()"]);
    let label = "class A { void M(){} void Go(object o){ switch (o) { case Action M: break; default: M(); break; } } }\n";
    assert_eq!(calls(label), ["A.Go() -> A.M()"]);
    let count = "class B { public void M(){} } class D : B { int M; void Go(){ M(); } }\n";
    assert_eq!(calls(&format!("{count}{OTHER}")), ["D.Go() -> B.M()"]);
}

#[test]
fn an_unseen_base_leaves_the_call_to_the_unique_name() {
    // (what comes before `M`, the call's edge)
    for (src, want) in [
        (
            "class A(int x) : B(x) { void M(int a){} void Go(){ M(); } } class B(int x) { public void M(){} }",
            "A.Go() -> B.M()",
        ),
        (
            "record A(int X) : B(X) { void M(int a){} void Go(){ M(); } } record B(int X) { public void M(){} }",
            "A.Go() -> B.M()",
        ),
        (
            "class A : IOBase { void M(int a){} void Go(){ M(); } } class IOBase { public void M(){} }",
            "A.Go() -> IOBase.M()",
        ),
        (
            "class A : Ext { void M(int a){} void Go(){ M(); } } class B { public void M(){} }",
            "A.Go() -> B.M()",
        ),
        (
            "class O { static void M(){} class I : EventArgs { void Go(){ M(); } } }",
            "I.Go() -> O.M()",
        ),
        (
            "class O { static void M(){} partial class I { void Go(){ M(); } } }",
            "I.Go() -> O.M()",
        ),
        (
            "class A { RequestDelegate M; void Go(){ M(); } } class B { public void M(){} }",
            "A.Go() -> B.M()",
        ),
        (
            "class A : B, IFoo { void IFoo.M(){} void Go(){ M(); } } class B { public void M(){} }",
            "A.Go() -> B.M()",
        ),
    ] {
        assert_eq!(calls(&format!("{src}\n")), [want], "{src}");
    }
    // #1008: two namespaces of one file are two types, so `Q.A` takes `M` from its base.
    let two = "namespace P { class A { void M(){} } } namespace Q { class A : B { void Go(){ M(); } } class B { public void M(){} } }\n";
    assert_eq!(calls(two), ["A.Go() -> B.M()"]);
}

#[test]
fn a_static_using_still_binds_a_unique_name() {
    assert_eq!(
        cs_call_edges(&[
            (
                "a.cs",
                "using static N.Util;\nclass C { void Go(){ Help(); } }\n"
            ),
            (
                "b.cs",
                "namespace N { static class Util { public static void Help(){} } }\n"
            ),
        ]),
        ["C.Go()[a.cs] -> Util.Help()[b.cs] INFERRED 0.85"]
    );
}

/// The calls of `Home.Go()`, which calls `M()`, with `U.M()` for a `using static`.
fn home(using: &str, base: &str, decl: &str) -> Vec<String> {
    let home = format!(
        "{using} using static Web.U;\nnamespace Web {{ class Home : {base} {{ void Go(){{ M(); }} }} }}\n"
    );
    let u = "namespace Web { static class U { public static void M(){} } }\n";
    let decl = format!("namespace Game {{ {decl} }}\n");
    let all = cs_call_edges(&[("g/Page.cs", &decl), ("w/Home.cs", &home), ("w/U.cs", u)]);
    let short = |e: &String| e.replace(" INFERRED 0.85", "");
    all.iter().map(short).collect()
}

const PAGE: &str = "class Page { protected void M(){} }";
const TO_U: [&str; 1] = ["Home.Go()[Home.cs] -> U.M()[U.cs]"];
const TO_PAGE: [&str; 1] = ["Home.Go()[Home.cs] -> Page.M()[Page.cs]"];

#[test]
fn a_bare_call_walks_only_a_base_the_type_can_name() {
    // Another assembly's `Page`: the namespace is not open, another one is written, or an alias.
    assert_eq!(home("using System.Web.UI;", "Page", PAGE), TO_U);
    assert_eq!(home("using Game;", "System.Web.UI.Page", PAGE), TO_U);
    assert_eq!(
        home("using Game; using Page = Ext.Page;", "Page", PAGE),
        TO_U
    );
    // Another arity.
    let generic = PAGE.replace("Page", "Page<T>");
    assert_eq!(home("using Game;", "Page", &generic), TO_U);
    assert_eq!(home("using Game;", "Page<int>", PAGE), TO_U);
    // The type itself, over the `using static`.
    assert_eq!(home("using Game;", "Page", PAGE), TO_PAGE);
    assert_eq!(home("", "Game.Page", PAGE), TO_PAGE);
    assert_eq!(home("using Game;", "Page<int>", &generic), TO_PAGE);
}

#[test]
fn a_base_only_its_name_ties_adds_no_edge() {
    let decl = format!("namespace Game {{ {PAGE} }}\n");
    let home = "using Ext;\nnamespace Web { class Home : Page { void Go(){ M(); } } }\n";
    let [x, y] = ["X", "Y"].map(|t| format!("namespace Web {{ class {t} {{ void M(){{}} }} }}\n"));
    let edges = |home: &str| {
        cs_call_edges(&[
            ("g/P.cs", &decl),
            ("w/H.cs", home),
            ("w/X.cs", &x),
            ("w/Y.cs", &y),
        ])
    };
    assert_eq!(edges(home), NONE);
    assert_eq!(
        edges(&home.replace("Ext", "Game")),
        ["Home.Go()[H.cs] -> Page.M()[P.cs] INFERRED 0.85"]
    );
    // #930: of two types that the base can name, the one of its own namespace, not of the `using`.
    let two = cs_call_edges(&[
        ("g/P.cs", &decl),
        ("w/Q.cs", &decl.replace("Game", "Web")),
        ("g/H.cs", &home.replace("Ext", "Game")),
        ("g/X.cs", &x),
    ]);
    assert_eq!(two, ["Home.Go()[H.cs] -> Page.M()[Q.cs] INFERRED 0.85"]);
}

#[test]
fn a_class_inherits_no_interface_method() {
    let page = "public interface Page { void M(){} }";
    assert_eq!(home("using Game;", "Page", page), TO_U);
    // An interface does.
    let i = "interface Sub : Page { void Go(){ M(); } }\n";
    assert_eq!(
        cs_call_edges(&[("I.cs", i), ("O.cs", OTHER), ("P.cs", page)]),
        ["Sub.Go()[I.cs] -> Page.M()[P.cs] INFERRED 0.85"]
    );
    // Nor is an explicit implementation called by its name.
    let explicit = "class A : Page { void Page.M(){} void Go(){ M(); } }\n";
    assert_eq!(cs_call_edges(&[("A.cs", explicit), ("P.cs", page)]), NONE);
}

/// The climb through the enclosing types, and the walk of the bases, stop at 64 (they took 23 s
/// and 14 s in a debug build), and a call from a deeper type makes no climb (64 steps of ids that
/// grow with the depth).
#[test]
fn a_bare_call_in_deep_types_stays_fast() {
    kinds::register_kinds();
    let calls = |n: usize| (0..n).map(|i| format!("g{i}(); ")).collect::<String>();
    let nest: String = (0..1000).map(|i| format!("class N{i} {{ ")).collect();
    let deep = |calls: &str| format!("{nest}void F() {{ {calls} }}{}\n", " }".repeat(1000));
    // No type declares the `g`s of the first call, `Z` those of the others.
    let names = |n: usize| {
        let decls: String = (0..n).map(|i| format!("void g{i}() {{ }} ")).collect();
        format!("class Z {{ {decls}}}\n")
    };
    let bases: String = (1..1500)
        .map(|i| format!("class C{i} : C{} {{ }}\n", i - 1))
        .collect();
    let last = format!("class D : C1499 {{ void F() {{ {} }} }}\n", calls(5000));
    let time = |src: String| {
        // A debug build walks 1000 levels on a larger stack only.
        let run = move || {
            let r = crate::extract::file_from_bytes("A.cs", src.as_bytes());
            let start = std::time::Instant::now();
            resolve(&[r], &["A.cs".to_string()], 1);
            start.elapsed()
        };
        let thread = std::thread::Builder::new().stack_size(256 << 20);
        thread.spawn(run).expect("a thread").join().expect("a time")
    };
    let times = [
        time(deep(&calls(5000))),
        time(format!("{}{}", names(5000), deep(&calls(5000)))),
        time(format!("class C0 {{ }}\n{bases}{}{last}", names(5000))),
    ];
    assert!(times.iter().all(|t| t.as_secs() < 8), "{times:?}");
}

#[test]
fn deep_and_wide_using_lists_stay_cheap_and_bind_as_unread() {
    let deep: String = (0..200)
        .map(|i| format!("namespace n{i} {{ using L = L.S; "))
        .collect();
    let wide: String = (0..2000).map(|i| format!("using U{i}; ")).collect();
    for head in [deep, format!("{wide}using L = Ext.L; namespace Q {{ ")] {
        let close = "}".repeat(head.matches('{').count());
        let e =
            format!("{head}public class E : L.Box {{ public void M() {{ this.A(); }} }} {close}\n");
        let got = binds(&[("A.cs", BOX), ("E.cs", &e)]);
        assert_eq!(got, ["E inherits Box[A.cs]", "E.M() calls Box.A()[A.cs]"]);
        let r = crate::extract::csharp::extract_csharp("E.cs", e.as_bytes()).unwrap();
        let held: usize = r.cs_types.iter().map(String::len).sum();
        assert!(held < 8 * e.len(), "{held} for {}", e.len());
    }
}

#[test]
fn a_long_alias_target_is_not_followed() {
    let long = "z".repeat(5000);
    let head: String = (0..60)
        .map(|i| format!("namespace m{i} {{ using L = L.{long}; "))
        .collect();
    let close = "}".repeat(60);
    let e = format!("{head}public class E : L.Box {{ public void M() {{ this.A(); }} }} {close}\n");
    let got = binds(&[("A.cs", BOX), ("E.cs", &e)]);
    assert_eq!(got, ["E inherits Box[A.cs]", "E.M() calls Box.A()[A.cs]"]);
}

#[test]
fn an_if_in_a_comment_and_a_comment_in_a_namespace_are_not_read() {
    // The alias of the `#if` group is in doubt, so the reference binds.
    let e = "/*\n#if NOT\n*/\n#if X\nusing Box = Ext.Crate;\n#endif\nnamespace R { public class E : Box { public void M() { this.A(); } } }\n";
    let got = binds(&[("A.cs", BOX), ("E.cs", e)]);
    assert_eq!(got, ["E inherits Box[A.cs]", "E.M() calls Box.A()[A.cs]"]);
    let a = "namespace N./* x */B { public class Box { public void A() {} } }\n";
    let e = "namespace Q { public class E : N.B.Box { public void M() { this.A(); } } }\n";
    let got = binds(&[("A.cs", a), ("E.cs", e)]);
    assert_eq!(got, ["E inherits Box[A.cs]", "E.M() calls Box.A()[A.cs]"]);
}

#[test]
fn a_long_namespace_is_not_read() {
    let ns = "z".repeat(300);
    let e = format!(
        "using L = Ext.L; namespace {ns} {{ public class E : L.Box {{ public void M() {{ this.A(); }} }} }}\n"
    );
    let got = binds(&[("A.cs", BOX), ("E.cs", &e)]);
    assert_eq!(got, ["E inherits Box[A.cs]", "E.M() calls Box.A()[A.cs]"]);
}

#[test]
fn a_dot_in_a_type_argument_does_not_cut_the_name() {
    let list = "namespace N { public class List<T> { public void A() {} } }\n";
    let e = "namespace Q { public class E : N.List<N.Box<int>> { public void M(N.List<N.Box> b) { this.A(); } } }\n";
    let got = binds(&[("A.cs", list), ("B.cs", BOX), ("E.cs", e)]);
    assert!(
        got.contains(&"E inherits List[A.cs]".to_string()),
        "{got:?}"
    );
    assert!(
        got.contains(&"E.M() calls List.A()[A.cs]".to_string()),
        "{got:?}"
    );
    assert!(!got.iter().any(|g| g.contains('>')), "{got:?}");
    assert!(
        !got.iter().any(|g| g.starts_with("E inherits Box")),
        "{got:?}"
    );
}

#[test]
fn a_comment_in_a_type_argument_and_a_generic_qualified_base() {
    let gen_t = "namespace N { public class Gen<T> { public void A() {} } public interface IHandler<T> {} }\n";
    let e = "namespace Q { public class E : N.IHandler<N.Box> { public void M(N.Gen<Cmd /* => */> g) { g.A(); } } }\n";
    let got = binds(&[("A.cs", gen_t), ("B.cs", BOX), ("E.cs", e)]);
    assert!(
        got.contains(&"E.M() calls Gen.A()[A.cs]".to_string()),
        "{got:?}"
    );
    assert!(
        got.contains(&"E references Box[B.cs]".to_string()),
        "{got:?}"
    );
}

/// The `imports` edges of `files`, as `from to[file]`; "" is a stub's file.
fn imports(files: &[(&str, &str)]) -> Vec<String> {
    let ext = super::csharp_tests::run(files);
    let node = |id: &str| ext.nodes.iter().find(|n| n.id == id).expect(id);
    let mut out: Vec<String> = (ext.edges.iter())
        .filter(|e| e.relation.as_str() == "imports")
        .map(|e| {
            let (from, to) = (node(&e.source), node(&e.target));
            format!("{} {}[{}]", from.label, to.label, to.source_file)
        })
        .collect();
    out.sort();
    out
}

const FOO: &str = "namespace App { public class Foo { public void M() {} } }\n";
const FOO2: &str = "namespace App.Models { public class Foo { public void Q() {} } }\n";

/// #871: upstream `_resolve_cross_file_csharp_imports`.
#[test]
fn a_using_ends_on_its_namespace_or_type() {
    let uses = "using App;\nusing System;\nusing F = App.Foo;\nusing G = global::App.Models.Foo;\nusing static App.Foo;\nusing Md = App.Models;\nclass U {}\n";
    assert_eq!(
        imports(&[("a/A.cs", FOO), ("b/B.cs", FOO2), ("U.cs", uses)]),
        [
            "U.cs App[a/A.cs]",
            "U.cs Foo[a/A.cs]",
            "U.cs Foo[b/B.cs]",
            "U.cs app_foo[]",
            "U.cs app_models[]",
            "U.cs system[]",
        ]
    );
    // Inside a namespace the names around it come first; a mere parent of one has no node.
    let near = "namespace App { using Models; using F = Models.Foo; class U {} }\n";
    let other = "namespace Models { public class Foo {} }\n";
    assert_eq!(
        imports(&[("a/A.cs", FOO2), ("b/B.cs", other), ("U.cs", near)]),
        ["U.cs App.Models[a/A.cs]", "U.cs Foo[a/A.cs]"]
    );
    // Two arities of one name: which one is not known.
    let generic = FOO.replace("Foo", "Foo<T>");
    assert_eq!(
        imports(&[
            ("A.cs", FOO),
            ("B.cs", &generic),
            ("U.cs", "using F = App.Foo<int>;\n")
        ]),
        ["U.cs app_foo_int[]"]
    );
}

/// #871: upstream `_resolve_alias`.
#[test]
fn a_reference_through_a_using_alias_binds_its_type() {
    let with = |u: &str| binds(&[("a/A.cs", FOO), ("b/B.cs", FOO2), ("U.cs", u)]);
    let u = |uses: &str, t: &str| {
        format!(
            "{uses}\nnamespace Q {{ public class U : {t} {{ public void R() {{ M(); var x = new {t}(); }} }} }}\n"
        )
    };
    // `new F()` draws no edge, as upstream.
    let bound = ["U inherits Foo[a/A.cs]", "U.R() calls Foo.M()[a/A.cs]"];
    assert_eq!(with(&u("using F = App.Foo;", "F")), bound);
    assert_eq!(with(&u("using F = global::App.Foo;", "F")), bound);
    assert_eq!(
        with(&u("using Md = App.Models;", "Md.Foo"))[0],
        "U inherits Foo[b/B.cs]"
    );
    // An alias of an outer namespace in the target of the alias; the nearest decides.
    let outer = "using F = App.Models.Foo;\nusing A = App;\nnamespace Q { using F = A.Foo; public class U : F {} }\n";
    assert_eq!(with(outer), ["U inherits Foo[a/A.cs]"]);
    // Outside the corpus, and a type `F` that is nearer than the alias.
    let outside = "using F = Ext.Foo;\nnamespace Q { public class U : F {} }\n";
    assert_eq!(with(outside), ["U inherits F[]"]);
    let own = "using F = App.Foo;\nnamespace Q { public class F {} public class U : F {} }\n";
    assert_eq!(with(own), ["U inherits F[U.cs]"]);
    // In an `#if` the alias may not be the one built.
    let doubt = "#if X\nusing F = App.Foo;\n#endif\nnamespace Q { public class U : F { void R() { new F(); } } }\n";
    assert_eq!(with(doubt), ["U inherits F[]"]);
}

/// #871: as upstream, `new F()` draws no edge through a `using` alias: a nearer alias, a type
/// parameter, type arguments, another arity or a nearer copy can make `F` another type.
#[test]
fn a_new_through_a_using_alias_draws_no_edge() {
    let two = ("b/B.cs", "namespace App { public class Foo<T> {} }\n");
    let r = "public void R() { var x = new F(); }";
    let cases = [
        format!("using F = App.Foo;\nnamespace Q {{ using F = Ext.Bar; class U {{ {r} }} }}\n"),
        "using T = App.Foo;\nnamespace Q { class U<T> where T : new() { void R() { new T(); } } }\n"
            .to_string(),
        "using T = App.Foo;\nclass U { T R<T>() where T : new() { return new T(); } }\n".to_string(),
        "using F = App.Foo;\nclass U { void R() { new F<int>(); } }\n".to_string(),
    ];
    for u in &cases {
        let got = binds(&[("a/A.cs", FOO), ("U.cs", u)]);
        assert!(!got.iter().any(|e| e.contains("calls")), "{u}: {got:?}");
    }
    let u = format!("using F = App.Foo<int>;\nclass U {{ {r} }}\n");
    assert_eq!(binds(&[("a/A.cs", FOO), two, ("U.cs", &u)]), NONE);
    // The nearest copy, and the namespaces around the alias, for the base.
    let u = format!("using F = App.Foo;\nclass U : F {{ {r} }}\n");
    let copies = |at: &str| binds(&[("p1/A.cs", FOO), ("p2/A.cs", FOO), (at, &u)]);
    assert_eq!(copies("p2/U.cs"), ["U inherits Foo[p2/A.cs]"]);
    assert_eq!(copies("p2/x/U.cs"), ["U inherits Foo[p2/A.cs]"]);
    assert_eq!(copies("p3/U.cs"), ["U inherits F[]"]);
    assert_eq!(copies("U.cs"), ["U inherits F[]"]);
    let same = [("p/B.cs", FOO), ("p/A.cs", FOO), ("U.cs", u.as_str())];
    assert_eq!(binds(&same), ["U inherits Foo[p/A.cs]"]);
    let near = ("b/B.cs", "namespace Q.App { public class Foo {} }\n");
    let u = format!("namespace Q {{ using F = App.Foo; class U : F {{ {r} }} }}\n");
    let got = binds(&[("a/A.cs", FOO), near, ("U.cs", &u)]);
    assert_eq!(got, ["U inherits Foo[b/B.cs]"]);
}

/// #871: n `using`s of one name with n declarations, and n references through an alias with the
/// name of n types, took 14 s and 4 s in a release build.
#[test]
fn many_aliases_of_many_declarations_stay_fast() {
    kinds::register_kinds();
    let time = |file: &dyn Fn(usize) -> [(String, String); 2]| {
        let (rels, results): (Vec<String>, Vec<_>) = (0..4000)
            .flat_map(file)
            .map(|(rel, src)| {
                let r = crate::extract::file_from_bytes(&rel, src.as_bytes());
                (rel, r)
            })
            .unzip();
        let start = std::time::Instant::now();
        resolve(&results, &rels, 1);
        start.elapsed()
    };
    let user = |i: usize| {
        let src = format!("using F = App.Foo;\nclass U{i} : F {{}}\n");
        (format!("u/U{i}.cs"), src)
    };
    let foo = "namespace App { public class Foo {} }\n";
    let rival = |i: usize| match i {
        0 => foo.to_string(),
        _ => format!("namespace N{i} {{ public class F {{}} }}\n"),
    };
    let times = [
        time(&|i| [(format!("a/P{i}.cs"), foo.to_string()), user(i)]),
        time(&|i| [(format!("a{i}/P.cs"), foo.to_string()), user(i)]),
        time(&|i| [(format!("a/P{i}.cs"), rival(i)), user(i)]),
    ];
    assert!(times.iter().all(|t| t.as_secs() < 8), "{times:?}");
}
