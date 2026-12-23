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

/// The edges by node, without the stub nodes; `Map` below is what hides the rest of a file.
fn placed(srcs: &[(&str, &str)]) -> Vec<String> {
    let edges = resolve_src(srcs).1.into_iter();
    edges.map(|e| e.join(" ")).collect()
}

#[test]
fn what_comes_back_ties_with_nothing() {
    // `Seq.All()` is read only beside `Map`; `All()` keeps its calls, and an exact receiver binds.
    let got = placed(&[
        ("go.mod", "example.com/m"),
        (
            "xs/find.go",
            "package xs\nfunc All(n int) bool { return n > 0 }\n",
        ),
        (
            "xs/of.go",
            "package xs\ntype Seq[T any] struct{ v T }\nfunc (s Seq[T]) Map[U any](f func(T) U) U { return f(s.v) }\nfunc (s Seq[T]) All(n int) bool { return All(n) }\n",
        ),
        (
            "q/q.go",
            "package q\nimport \"example.com/m/xs\"\nfunc Use() bool { return xs.All(1) }\nfunc Typed(s xs.Seq[int]) bool { return s.All(1) }\n",
        ),
    ]);
    for want in [
        "q/q.go:Use() calls xs/find.go:All()",
        "xs/of.go:Seq.All() calls xs/find.go:All()",
        "xs/of.go:Seq method xs/of.go:Seq.All()",
    ] {
        assert!(has(&got, want), "{want}: {got:#?}");
    }
}

#[test]
fn a_type_that_comes_back_ties_with_nothing() {
    let gen_ = "package b
type B struct{}
type L[E any] []E
func (L[E1]) Zip[E2, R any](l L[E2], f func(E1, E2) R) L[R] { panic(42) }
type Pair struct{}
func (b B) Two() Pair { return Pair{} }
";
    let got = placed(&[
        (
            "a/a.go",
            "package a\ntype Pair struct{}\nfunc F(p Pair) {}\n",
        ),
        ("b/b.go", gen_),
    ]);
    assert!(has(&got, "a/a.go:F() references a/a.go:Pair"), "{got:#?}");
    assert!(has(&got, "b/b.go:b.go contains b/b.go:Pair"), "{got:#?}");
    // No stub is left of the tie.
    assert!(!has(&got, "a/a.go:F() references :Pair"), "{got:#?}");
}

#[test]
fn a_node_that_comes_back_takes_no_id() {
    let ids = |s: &str| {
        let r = extract_bytes("p/p.go", s.as_bytes());
        let ids = r.nodes.into_iter().map(|n| (n.label, n.id));
        ids.collect::<std::collections::HashMap<_, _>>()
    };
    let head = "package p\ntype S struct{}\nfunc (s S) take() {}\n";
    let zip = "func (S) Zip[E2, R any](l E2, f func(S, E2) R) R { panic(42) }\n";
    let with = format!("{head}{zip}func (s S) Take() {{}}\n");
    let (a, b) = (ids(head), ids(&with));
    assert_eq!(a["S.take()"], b["S.take()"]);
    assert!(b.contains_key("S.Take()"), "{b:#?}");
}

#[test]
fn a_conversion_to_the_type_parameter_is_no_call() {
    let got = edges(&[(
        "p/p.go",
        "package p\ntype R struct{}\nfunc Int() int { return 1 }\nfunc (r *R) N[Int ~int | ~int64](n Int) Int { return Int(3) }\n",
    )]);
    assert!(has(&got, "R method R.N()"), "{got:#?}");
    assert!(!has(&got, "R.N() calls Int()"), "{got:#?}");
}

#[test]
fn what_comes_back_is_no_early_field_or_value() {
    let head = "package p
type S struct{ name string }
var count = 1
const kind = 2
func help() {}
";
    let zip = "func (S) Zip[E2, R any](l E2, f func(S, E2) R) R { panic(42) }\n";
    let late = "func (s S) Name() string { help(); return s.name }
func Count() int { help(); return count }
type Kind struct{}
func (k Kind) Run() { help() }
";
    let nodes = |s: &str| {
        let r = extract_bytes("p/p.go", s.as_bytes());
        let nodes = r.nodes.into_iter().map(|n| (n.label, n.id));
        nodes.collect::<std::collections::BTreeMap<_, _>>()
    };
    let (a, b) = (nodes(head), nodes(&format!("{head}{zip}{late}")));
    assert!(
        a.iter().all(|(l, id)| b.get(l) == Some(id)),
        "{a:#?} {b:#?}"
    );
    let ids: std::collections::HashSet<_> = b.values().collect();
    assert_eq!(ids.len(), b.len(), "{b:#?}");
    let got = edges(&[("p/p.go", &format!("{head}{zip}{late}"))]);
    for want in [
        "S defines S.name",
        "S method S.Name()",
        "S.Name() calls help()",
        "p.go contains count",
        "p.go contains Count()",
        "Count() calls help()",
        "p.go contains kind",
        "p.go contains Kind",
        "Kind method Kind.Run()",
        "Kind.Run() calls help()",
    ] {
        assert!(has(&got, want), "{want}: {got:#?}");
    }
    for not in [
        "S method S.name",
        "count calls help()",
        "kind method Kind.Run()",
    ] {
        assert!(!has(&got, not), "{not}: {got:#?}");
    }
}
