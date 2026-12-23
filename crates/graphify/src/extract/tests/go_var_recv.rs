//! D-261 (#558): Go calls through a package variable or a local `var x = T{}`.

use crate::extract::tests::util::resolve_src;
use crate::extract::{file_from_bytes, resolve};
use crate::model::Relation;

fn calls_from(srcs: &[(&str, &str)], from: &str) -> Vec<String> {
    resolve_src(srcs)
        .1
        .into_iter()
        .filter(|e| e[1] == "calls" && e[0].ends_with(from))
        .map(|e| e[2].clone())
        .collect()
}

/// Two types of package p and one of q with a method `Do`.
const TYPES: [(&str, &str); 3] = [
    ("go.mod", "example.com/m"),
    (
        "p/t.go",
        "package p\ntype T struct{}\nfunc (t *T) Do() {}\ntype U struct{}\nfunc (u *U) Do() {}\ntype E struct{ T }\n",
    ),
    (
        "q/t.go",
        "package q\ntype T struct{}\nfunc (t *T) Do() {}\n",
    ),
];

/// The calls of `F()` in `p/f.go`, whose source after the `package` clause is src.
fn calls_of_f(src: &str) -> Vec<String> {
    let src = format!("package p\n{src}");
    let mut srcs = TYPES.to_vec();
    srcs.push(("p/f.go", &src));
    calls_from(&srcs, ":F()")
}

#[test]
fn call_through_a_package_variable_binds_to_its_type() {
    for decl in [
        "var x = &T{}\n",
        "var x = T{}\n",
        "var x *T\n",
        "var n, x = 1, &T{}\n",
        "var (\n\tn = 1\n\tx = newT() // c\n)\nfunc newT() *T { return nil }\n",
    ] {
        let got = calls_of_f(&format!("{decl}func F() {{ x.Do() }}\n"));
        assert_eq!(got, ["p/t.go:T.Do()"], "{decl}");
    }
    let q = calls_of_f("import \"example.com/m/q\"\nvar x = &q.T{}\nfunc F() { x.Do() }\n");
    assert_eq!(q, ["q/t.go:T.Do()"]);
}

#[test]
fn package_variable_of_a_sibling_file() {
    let mut srcs = TYPES.to_vec();
    srcs.push(("p/v.go", "package p\nvar x = &T{}\n"));
    srcs.push(("p/f.go", "package p\nfunc F() { x.Do() }\n"));
    srcs.push(("q/f.go", "package q\nfunc G() { x.Do() }\n"));
    srcs.push(("p/x_test.go", "package p_test\nfunc H() { x.Do() }\n"));
    assert_eq!(calls_from(&srcs, ":F()"), ["p/t.go:T.Do()"]);
    // Another package, and the external test package, have no `x`.
    assert!(calls_from(&srcs, ":G()").is_empty());
    assert!(calls_from(&srcs, ":H()").is_empty());
    // A build-tag pair that gives the variable two types.
    srcs.push(("p/v_windows.go", "package p\nvar x = &U{}\n"));
    assert!(calls_from(&srcs, ":F()").is_empty());
}

#[test]
fn call_through_a_local_var_binds_to_the_type_of_its_value() {
    for body in [
        "var x = T{}; x.Do()",
        "var x = &T{}; if true { x.Do() }",
        "var x = newT(); func() { x.Do() }()",
        "switch { case true: var x = T{}; x.Do() }",
        "if true { var x = T{}; x.Do() } else { var x = &T{}; x.Do() }",
    ] {
        let got = calls_of_f(&format!(
            "func newT() *T {{ return nil }}\nfunc F() {{ {body} }}\n"
        ));
        assert!(
            got.contains(&"p/t.go:T.Do()".to_string()),
            "{body}: {got:?}"
        );
        assert!(!got.iter().any(|t| t.contains("U.Do")), "{body}: {got:?}");
    }
}

#[test]
fn unsure_receivers_bind_nothing() {
    // A local of the name hides the package variable, whatever declares it.
    for f in [
        "func F(x other) { x.Do() }",
        "func F(x ...other) { x.Do() }",
        "func F() { x := other(); x.Do() }",
        "func F() { var x = other(); x.Do() }",
        "func F() { const x = other(1); x.Do() }",
        "func F() { for _, x := range other() { x.Do() } }",
        "func F() { switch x := y.(type) { case int: x.Do() } }",
        "func F() { select { case x := <-ch: x.Do() } }",
        "func F() { type x struct{}; x.Do() }",
        "func F() { func(x other) { x.Do() }(y) }",
    ] {
        let got = calls_of_f(&format!("var x = &T{{}}\n{f}\n"));
        assert!(!got.iter().any(|t| t.contains("Do()")), "{f}: {got:?}");
    }
    for f in [
        // Outside the block of the variable, or before it.
        "func F() { { var x = T{} }; x.Do() }",
        "func F() { x.Do(); var x = T{} }",
        // The type is a local one or a type parameter.
        "func F() { type T struct{}; var x = T{}; x.Do() }",
        "func F[T any]() { var x = T{}; x.Do() }",
        "func (g *G[T]) F() { var x = T{}; x.Do() }",
        "func id[T any](t T) T { return t }\nfunc F() { var x = id(1); x.Do() }",
        // A slice, a type of no corpus package, a method of an embedded type.
        "func F() { var x = []T{}; x.Do() }",
        "import \"net/http\"\nfunc F() { var x = http.T{}; x.Do() }",
        "import . \"net/http\"\nfunc F() { var x = T{}; x.Do() }",
        "func F() { var x = E{}; x.Do() }",
        "func F() { var x, y = T{}, U{}; x.y.Do() }",
    ] {
        let srcs = format!("package p\n{f}\n");
        let mut all = TYPES.to_vec();
        all.push(("p/f.go", &srcs));
        let got = calls_from(&all, "F()");
        assert!(!got.iter().any(|t| t.contains("Do()")), "{f}: {got:?}");
    }
}

#[test]
fn package_variable_typed_as_an_interface_binds_to_the_interface_method() {
    let got = calls_of_f("type Doer interface{ Do() }\nvar x Doer = &T{}\nfunc F() { x.Do() }\n");
    assert_eq!(got, ["p/f.go:Doer.Do()"]);
}

#[test]
fn an_edge_of_before_keeps_its_line() {
    let src = "package p\ntype T struct{}\nfunc (t *T) Do() {}\nvar x = &T{}\nfunc F(t *T) {\n\tx.Do()\n\tt.Do()\n}\n";
    let lines: Vec<String> = resolve(
        &[file_from_bytes("p/p.go", src.as_bytes())],
        &["p/p.go".to_string()],
        1,
    )
    .edges
    .iter()
    .filter(|e| e.relation == Relation::CALLS)
    .map(|e| e.source_location.to_string())
    .collect();
    assert_eq!(lines.first().map(String::as_str), Some("L7"), "{lines:?}");
}

#[test]
fn a_call_the_name_binds_stays() {
    // `store` names the package directory: the edge of before stands.
    let srcs = [
        ("go.mod", "example.com/m"),
        (
            "store/s.go",
            "package store\ntype S struct{}\nfunc (s *S) Put() {}\n",
        ),
        (
            "p/p.go",
            "package p\ntype T struct{}\nfunc (t *T) Put() {}\nvar store = &T{}\nfunc F() { store.Put() }\n",
        ),
    ];
    assert_eq!(calls_from(&srcs, ":F()"), ["store/s.go:S.Put()"]);
}
