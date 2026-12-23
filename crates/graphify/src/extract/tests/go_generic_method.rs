//! D-263 (#568): a Go method with type parameters of its own.

use crate::extract::tests::util::{extract_bytes, resolve_src};

/// The edges of the corpus as `source relation target`, labels only.
fn edges(srcs: &[(&str, &str)]) -> Vec<String> {
    let label = |s: &str| s.rsplit_once(':').map_or("", |x| x.1).to_string();
    let edges = resolve_src(srcs).1.into_iter();
    edges
        .map(|e| format!("{} {} {}", label(&e[0]), e[1], label(&e[2])))
        .collect()
}

fn has(edges: &[String], want: &str) -> bool {
    edges.iter().any(|e| e == want)
}

const BOX: &str = "package p

type Box[T any] struct{ v T }
type Out struct{}
type U struct{}

func (b *Box[T]) Map[U any, V ~int | ~string](f func(T) U, v V) *Out {
\thelp()
\tb.Get()
\tvar x U
\tx.Do()
\treturn nil
}

func (b *Box[T]) Get() T { return b.v }
func (u U) Do()          {}
func help()              {}
";

#[test]
fn a_method_with_type_parameters_is_a_node_and_a_caller() {
    let got = edges(&[("p/p.go", BOX)]);
    for want in [
        "Box method Box.Map()",
        "Box.Map() calls help()",
        "Box.Map() calls Box.Get()",
        "Box.Map() references Out",
        "Box method Box.Get()",
        "p.go contains help()",
    ] {
        assert!(has(&got, want), "{want}: {got:#?}");
    }
    // `U` and `T` are type parameters, not the types of the package.
    for not in ["Box.Map() references U", "Box.Map() calls U.Do()"] {
        assert!(!has(&got, not), "{not}: {got:#?}");
    }
    let r = extract_bytes("p/p.go", BOX.as_bytes());
    let map = r.nodes.iter().find(|n| n.label == "Box.Map()").unwrap();
    assert_eq!(map.source_location, "L7");
}

#[test]
fn every_form_of_the_type_parameter_list() {
    for m in [
        "func (b B) M[U any]() { help() }",
        "func (B) M[U any]() { help() }",
        "func (b B) M[K comparable, V any](k K) (V, error) { help(); return }",
        "func (b B) M[U interface{ m() }](u U) error { help(); return nil }",
        "func (b B) M[\n\tU any, // ] ) }\n\tW []U,\n](u U) { help() }",
        "func (b B) /* a [ */ M /* b */ [U any] /* c */ (u U) { help() }",
        "var s = `func (b B) N[U any]() {` // it's\nfunc (b B) M[A [2]int](a A) { _ = '['; _ = \"\\\"{\"; help() }",
        "func (b B) A[U any]() {}; func (b B) M[U any]() { help() }",
    ] {
        let src =
            format!("package p\ntype B struct{{}}\n{m}\nfunc help() {{}}\ntype After struct{{}}\n");
        let got = edges(&[("p/p.go", &src)]);
        for want in [
            "B method B.M()",
            "B.M() calls help()",
            "p.go contains After",
        ] {
            assert!(has(&got, want), "{m}: {want}: {got:#?}");
        }
        assert!(!has(&got, "B method B.N()"), "{m}: {got:#?}");
    }
}

#[test]
fn the_type_of_another_file_owns_the_method() {
    let got = resolve_src(&[
        ("p/t.go", "package p\ntype B struct{}\n"),
        ("p/m.go", "package p\nfunc (b *B) M[U any](u U) {}\n"),
    ])
    .1;
    let want = ["p/t.go:B", "method", "p/m.go:B.M()"].map(String::from);
    assert!(got.contains(&want), "{got:#?}");
}

#[test]
fn a_call_on_a_receiver_of_exactly_the_type_binds() {
    let srcs = |f: &'static str| {
        [
            ("go.mod", "example.com/m"),
            (
                "p/t.go",
                "package p\ntype B struct{}\nfunc (b *B) M[U any](u U) {}\ntype O struct{}\n",
            ),
            ("p/f.go", f),
        ]
    };
    for f in [
        "package p\nfunc (b *B) F() { b.M(1) }\n",
        "package p\nfunc F(b *B) { b.M(1) }\n",
        "package p\nfunc F() { b := &B{}; b.M(1) }\n",
        "package p\nvar b = &B{}\nfunc F() { b.M(1) }\n",
        "package p\ntype H struct{ b *B }\nfunc (h *H) F() { h.b.M(1) }\n",
        "package q\nimport \"example.com/m/p\"\nfunc F(b *p.B) { b.M(1) }\n",
    ] {
        let mut s = srcs(f).to_vec();
        if f.starts_with("package q") {
            s[2].0 = "q/f.go";
        }
        let got = edges(&s);
        assert!(
            got.iter().any(|e| e.ends_with("F() calls B.M()")),
            "{f}: {got:#?}"
        );
    }
    for f in [
        "package p\nfunc F(b *O) { b.M(1) }\n",
        "package p\nfunc F() { b := other(); b.M(1) }\n",
        "package p\nfunc F[B any](b B) { b.M(1) }\n",
        "package p\nfunc (b *B) F() { b := other(); b.M(1) }\n",
        "package p\nfunc (B) F() { self := other(); self.M(1) }\n",
        "package p\nimport \"example.com/x\"\nfunc F(b *x.B) { b.M(1) }\n",
        "package p\nfunc F() { M(1) }\n",
    ] {
        let got = edges(&srcs(f));
        assert!(
            !got.iter().any(|e| e.ends_with("calls B.M()")),
            "{f}: {got:#?}"
        );
    }
}

#[test]
fn what_the_corpus_had_stays() {
    // `x.M()` binds to the one `M` a type named `x` has; the ids of `B_M` and `b_m` are taken.
    let rest = "package p
type B struct{}
type X struct{}
func (x X) M() {}
func B_M() {}
func b_m() {}
var l = 1
type I interface{ M() }
func F(x X, i I) { x.M(); i.M(); M() }
";
    let with = format!("{rest}func (b B) M[U any]() {{}}\n");
    let (nodes, before) = resolve_src(&[("p/p.go", rest)]);
    let (nodes2, after) = resolve_src(&[("p/p.go", &with)]);
    assert!(nodes.is_subset(&nodes2) && before.is_subset(&after));
    let ids = |s: &str| {
        let r = extract_bytes("p/p.go", s.as_bytes());
        r.nodes
            .into_iter()
            .map(|n| (n.id, n.label))
            .collect::<Vec<_>>()
    };
    let (a, b) = (ids(rest), ids(&with));
    assert!(a.iter().all(|n| b.contains(n)), "{a:#?} {b:#?}");
    assert_eq!(b.len(), a.len() + 1);
    // A generic method satisfies no interface (Go 1.27).
    assert!(
        !after
            .iter()
            .any(|e| e[1] == "dispatches_to" && e[2].ends_with(":B.M()"))
    );
}

#[test]
fn a_file_with_another_syntax_error_is_read_as_before() {
    let src = "package p\ntype B struct{}\nfunc (b B) M[U any]() {}\nfunc F( {\nfunc G() {}\n";
    let got = edges(&[("p/p.go", src)]);
    assert!(!got.iter().any(|e| e.contains("B.M()")), "{got:#?}");
}
