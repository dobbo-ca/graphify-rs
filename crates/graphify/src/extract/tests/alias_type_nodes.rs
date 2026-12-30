//! graphify-rs-0gc.36 (D-124, upstream 8cfda7f, d2ac22c, 0a351ea): Go `type A = B`, Kotlin
//! `typealias` and C# `delegate` are type nodes, so references to them do not land on stubs.

use crate::extract::kinds;
use crate::extract::tests::util::resolve_src;

fn has(srcs: &[(&str, &str)], nodes: &[[&str; 2]], edges: &[[&str; 3]], absent: &[[&str; 2]]) {
    kinds::register_kinds();
    let (n, e) = resolve_src(srcs);
    for w in nodes {
        assert!(
            n.contains(&[w[0].to_string(), w[1].to_string()]),
            "node {w:?}; got {n:?}"
        );
    }
    for w in absent {
        assert!(
            !n.contains(&[w[0].to_string(), w[1].to_string()]),
            "unexpected {w:?}"
        );
    }
    for w in edges {
        assert!(
            e.contains(&[w[0].to_string(), w[1].to_string(), w[2].to_string()]),
            "edge {w:?}; got {e:?}"
        );
    }
}

#[test]
fn go_alias_is_a_node_and_reexport_is_not() {
    has(
        &[
            ("go.mod", "module ex\ngo 1.22\n"),
            (
                "pkg/a.go",
                "package pkg\n\nimport \"strings\"\n\ntype Real struct{ N int }\n\ntype Alias = Real\n\ntype Builder = strings.Builder\n\ntype Field = strings.Field[int]\n",
            ),
            (
                "pkg/b.go",
                "package pkg\n\ntype Holder struct {\n\tA Alias\n}\n\nfunc Use(a Alias) Alias { return a }\n",
            ),
        ],
        &[["pkg/a.go", "Alias"]],
        &[
            ["pkg/b.go:Holder", "references", "pkg/a.go:Alias"],
            ["pkg/b.go:Use()", "references", "pkg/a.go:Alias"],
        ],
        &[["pkg/a.go", "Builder"], ["pkg/a.go", "Field"]],
    );
}

#[test]
fn kotlin_typealias_is_a_node() {
    has(
        &[(
            "A.kt",
            "package p\nclass Real\ntypealias Alias = Real\nclass Holder(val a: Alias) {\n  fun use(x: Alias): Alias = x\n}\n",
        )],
        &[["A.kt", "Alias"]],
        &[
            ["A.kt:Holder", "references", "A.kt:Alias"],
            ["A.kt:Holder.use()", "references", "A.kt:Alias"],
        ],
        &[],
    );
}

#[test]
fn csharp_delegate_is_a_node_with_a_constructor_d200() {
    has(
        &[(
            "A.cs",
            "namespace N {\n  public delegate int Handler(string s);\n  public class A {\n    public Handler H;\n  }\n  public class B {\n    public void Take(Handler h) { }\n  }\n}\n",
        )],
        &[["A.cs", "Handler"], ["A.cs", "Handler.Handler()"]],
        &[
            ["A.cs:A", "references", "A.cs:Handler"],
            ["A.cs:B.Take()", "references", "A.cs:Handler"],
            ["A.cs:Handler", "method", "A.cs:Handler.Handler()"],
        ],
        &[],
    );
}

// graphify-rs-0gc.14 (D-140, upstream 3bab267 #4580, b492c8f #4951, 3c17545 #4526): a C++
// `using X = ...;` and each `typedef` declarator at namespace scope is a type node.
#[test]
fn cpp_alias_and_typedef_are_nodes() {
    has(
        &[
            (
                "a.hpp",
                "namespace ns {\nstruct Real { int n; };\nusing Alias = Real;\ntypedef Real TD;\nclass C {\n  using Inner = Real;\n};\n}\n",
            ),
            (
                "b.cpp",
                "#include \"a.hpp\"\nnamespace ns {\nstruct Holder {\n  Alias a;\n  TD t;\n};\nvoid use(Alias a, TD t) {}\n}\n",
            ),
        ],
        &[["a.hpp", "Alias"], ["a.hpp", "TD"]],
        &[
            ["b.cpp:Holder", "references", "a.hpp:Alias"],
            ["b.cpp:Holder", "references", "a.hpp:TD"],
            ["b.cpp:use()", "references", "a.hpp:Alias"],
            ["b.cpp:use()", "references", "a.hpp:TD"],
        ],
        &[["a.hpp", "Inner"]],
    );
}

#[test]
fn cpp_alias_named_like_a_function_keeps_both() {
    has(
        &[(
            "box.cpp",
            "using Session = int;\nvoid session() {}\nstruct Holder { Session s; };\n",
        )],
        &[["box.cpp", "Session"], ["box.cpp", "session()"]],
        &[["box.cpp:Holder", "references", "box.cpp:Session"]],
        &[],
    );
}

#[test]
fn cpp_function_pointer_and_pointer_typedefs_and_template_alias() {
    has(
        &[(
            "t.hpp",
            "typedef void (*cb_t)(int);\ntypedef int *IntP, Arr[4];\ntemplate <typename T> using V = T;\n#ifdef X\ntypedef long L;\n#endif\n",
        )],
        &[
            ["t.hpp", "cb_t"],
            ["t.hpp", "IntP"],
            ["t.hpp", "Arr"],
            ["t.hpp", "V"],
            ["t.hpp", "L"],
        ],
        &[],
        &[],
    );
}

#[test]
fn cpp_same_name_reexport_and_tag_typedef_add_no_alias_node() {
    // `using Bar = ns::Bar;` and `typedef struct Foo {..} Foo;` denote the original type.
    let srcs = [(
        "r.hpp",
        "namespace ns { struct Bar {}; }\nusing Bar = ns::Bar;\ntypedef struct Foo { int a; } Foo;\ntypedef struct Named { int a; } NamedT;\n",
    )];
    has(
        &srcs,
        &[["r.hpp", "Foo"], ["r.hpp", "Named"], ["r.hpp", "NamedT"]],
        &[],
        &[],
    );
    let (n, _) = resolve_src(&srcs);
    for label in ["Bar", "Foo"] {
        let c = n
            .iter()
            .filter(|x| x[0] == "r.hpp" && x[1] == label)
            .count();
        assert_eq!(c, 1, "{label} in {n:?}");
    }
}

// An `extern "C"` header is C++: the typedef and the body-less struct it names are nodes.
#[test]
fn extern_c_header_routes_to_cpp_and_typedef_is_a_node() {
    has(
        &[(
            "d.h",
            "#ifdef __cplusplus\nextern \"C\" {\n#endif\ntypedef struct ctx ctx_t;\nint g(ctx_t *c);\n#ifdef __cplusplus\n}\n#endif\n",
        )],
        &[["d.h", "ctx"], ["d.h", "ctx_t"]],
        &[],
        &[],
    );
    // A plain C header stays on the C extractor.
    has(
        &[("c.h", "typedef struct ctx ctx_t;\nint f(ctx_t *c);\n")],
        &[],
        &[],
        &[["c.h", "ctx"], ["c.h", "ctx_t"]],
    );
}

/// Upstream #6221: a file-level Kotlin `typealias` references the types its target names.
#[test]
fn kotlin_typealias_references_its_target() {
    let src = "class Repository\nclass Box<T>\ntypealias Repo = Repository\n\
        typealias OptRepo = Repository?\ntypealias RepoList = List<Repository>\n\
        typealias RemoteRepo = other.Repository\ntypealias BoxAlias<T> = Box<T>\n\
        typealias Self = Self\n";
    let res = crate::extract::file_from_bytes("A.kt", src.as_bytes());
    let mut got: Vec<String> = res
        .type_refs
        .iter()
        .map(|r| {
            let from = res.nodes.iter().find(|n| n.id == r.from_id).unwrap();
            format!("{} {} {} {}", from.label, r.name, r.context, r.loc)
        })
        .collect();
    got.sort();
    let want = [
        "BoxAlias Box  L7",
        "OptRepo Repository  L4",
        "Repo Repository  L3",
        "RepoList Repository generic_arg L5",
    ];
    assert_eq!(got, want);
    assert!(!res.nodes.iter().any(|n| n.label == "T"));
}
