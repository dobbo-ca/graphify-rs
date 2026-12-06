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
fn csharp_delegate_is_a_node_without_a_constructor() {
    has(
        &[(
            "A.cs",
            "namespace N {\n  public delegate int Handler(string s);\n  public class A {\n    public Handler H;\n  }\n  public class B {\n    public void Take(Handler h) { }\n  }\n}\n",
        )],
        &[["A.cs", "Handler"]],
        &[
            ["A.cs:A", "references", "A.cs:Handler"],
            ["A.cs:B.Take()", "references", "A.cs:Handler"],
        ],
        &[["A.cs", "Handler.Handler()"]],
    );
}
