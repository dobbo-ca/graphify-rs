//! Go receivers typed `pkg.T` (graphify-rs-0gc.17, B17; graphify-rs-0gc.81): the call binds only
//! to a method of `T` declared at the import path `pkg` stands for, and to nothing when that path
//! is no package of the corpus.

use crate::extract::kinds;

fn resolved(srcs: &[(&str, &str)]) -> Vec<[String; 3]> {
    kinds::register_kinds();
    crate::extract::tests::util::resolve_src(srcs)
        .1
        .into_iter()
        .collect()
}

fn calls_from(edges: &[[String; 3]], from: &str) -> Vec<String> {
    edges
        .iter()
        .filter(|e| e[1] == "calls" && e[0].ends_with(from))
        .map(|e| e[2].clone())
        .collect()
}

const CORPUS: [(&str, &str); 6] = [
    ("go.mod", "example.com/m"),
    (
        "h/h.go",
        "package h\ntype Request struct{}\nfunc (*Request) Hdr() {}\n",
    ),
    (
        "app2/app2.go",
        "package app2\nimport \"net/http\"\nfunc Serve(r *http.Request) { r.Hdr() }\n",
    ),
    (
        "p1/t1.go",
        "package p1\ntype T struct{}\nfunc (*T) Run() {}\n",
    ),
    (
        "p2/t2.go",
        "package p2\ntype T struct{}\nfunc (*T) Run() {}\n",
    ),
    (
        "app/app.go",
        "package app\nimport \"example.com/m/p1\"\nfunc Use(x *p1.T) { x.Run() }\n",
    ),
];

// d102/go3: `r *http.Request` is no corpus `h.Request`; `x *p1.T` is `p1.T` and not `p2.T`.
#[test]
fn qualified_receiver_binds_only_to_the_imported_path() {
    let edges = resolved(&CORPUS);
    assert!(calls_from(&edges, ":Serve()").is_empty(), "{edges:?}");
    assert_eq!(
        calls_from(&edges, ":Use()"),
        ["p1/t1.go:T.Run()"],
        "{edges:?}"
    );
}

fn nodes_labelled(srcs: &[(&str, &str)], label: &str) -> Vec<String> {
    crate::extract::tests::util::resolve_src(srcs)
        .0
        .into_iter()
        .filter(|n| n[1] == label)
        .map(|n| n[0].clone())
        .collect()
}

fn edges_of(edges: &[[String; 3]], rel: &str) -> Vec<String> {
    edges
        .iter()
        .filter(|e| e[1] == rel)
        .map(|e| format!("{} -> {}", e[0], e[2]))
        .collect()
}

// #5209: an internal test file (same package clause) adds a method to a package type; the type
// stays one node and the methods of the other files keep their calls.
#[test]
fn internal_test_file_method_folds_into_the_package_type() {
    let srcs = [
        ("go.mod", "module example.com/app"),
        (
            "exec/sim.go",
            "package exec\ntype Sim struct{}\nfunc (s Sim) Place(x int) int { return x }\n",
        ),
        (
            "seq/seq.go",
            "package seq\nimport \"example.com/app/exec\"\ntype Seq struct {\n\tsim exec.Sim\n}\nfunc (s *Seq) helper() int { return 1 }\nfunc (s *Seq) Run() int { return s.sim.Place(s.helper()) }\n",
        ),
        (
            "seq/extra_test.go",
            "// Test-only helpers.\npackage seq\nfunc (s *Seq) extra() int { return 2 }\n",
        ),
    ];
    assert_eq!(nodes_labelled(&srcs, "Seq"), ["seq/seq.go"]);
    let edges = resolved(&srcs);
    // D-177 (upstream go.py:697-704): the type owns the method (`method`, no file `contains`),
    // and a type of a sibling file is that file's node.
    let methods = edges_of(&edges, "method");
    assert!(
        methods.contains(&"seq/seq.go:Seq -> seq/extra_test.go:Seq.extra()".to_string()),
        "{methods:?}"
    );
    assert_eq!(
        calls_from(&edges, ":Seq.Run()"),
        ["seq/seq.go:Seq.helper()"],
        "{edges:?}"
    );
    // the test file's own method reaches the package's other methods, and they reach it
    let src2 = [
        (
            "seq/a.go",
            "package seq\ntype Seq struct{}\nfunc (s *Seq) helper() int { return 1 }\nfunc (s *Seq) Run() int { return s.extra() }\n",
        ),
        (
            "seq/extra_test.go",
            "package seq\nfunc (s *Seq) extra() int { return s.helper() }\n",
        ),
    ];
    let e2 = resolved(&src2);
    assert_eq!(
        calls_from(&e2, "extra_test.go:Seq.extra()"),
        ["seq/a.go:Seq.helper()"],
        "{e2:?}"
    );
    assert_eq!(
        calls_from(&e2, "a.go:Seq.Run()"),
        ["seq/extra_test.go:Seq.extra()"],
        "{e2:?}"
    );
}

// An external test package shares the directory but is another package: it stays split.
#[test]
fn external_test_package_stays_split() {
    let srcs = [
        (
            "svc/a.go",
            "package svc\ntype Fixture struct{}\nfunc (f *Fixture) Save() {}\n",
        ),
        (
            "svc/a_test.go",
            "package svc_test\ntype Fixture struct{}\nfunc (f *Fixture) Reset() {}\n",
        ),
    ];
    assert_eq!(nodes_labelled(&srcs, "Fixture").len(), 2);
}

// D-165: both packages declare `Seq.helper`; each caller keeps the helper of its own package.
#[test]
fn external_test_package_calls_stay_in_their_package() {
    let srcs = [
        ("go.mod", "module example.com/app"),
        (
            "seq/seq.go",
            "package seq\ntype Seq struct{}\nfunc (s *Seq) helper() int { return 1 }\nfunc (s *Seq) Run() int { return s.helper() }\n",
        ),
        (
            "seq/ext_test.go",
            "package seq_test\ntype Seq struct{}\nfunc (s *Seq) helper() int { return 1 }\nfunc (s *Seq) Go() int { return s.helper() }\n",
        ),
    ];
    let edges = resolved(&srcs);
    assert_eq!(
        calls_from(&edges, "seq/seq.go:Seq.Run()"),
        ["seq/seq.go:Seq.helper()"],
        "{edges:?}"
    );
    assert_eq!(
        calls_from(&edges, "seq/ext_test.go:Seq.Go()"),
        ["seq/ext_test.go:Seq.helper()"],
        "{edges:?}"
    );
}

// #5242: two packages declare `Service`; a bare receiver is a same-package reference.
#[test]
fn bare_receiver_is_scoped_to_the_callers_package() {
    let body = |p: &str| {
        format!(
            "package {p}\ntype Service struct{{}}\nfunc (s *Service) helper() int {{ return 1 }}\nfunc (s *Service) Run() int {{ return s.helper() }}\n"
        )
    };
    let (a, b) = (body("alpha"), body("beta"));
    let edges = resolved(&[
        ("go.mod", "module example.com/app"),
        ("alpha/impl.go", &a),
        ("beta/impl.go", &b),
    ]);
    assert_eq!(
        calls_from(&edges, "alpha/impl.go:Service.Run()"),
        ["alpha/impl.go:Service.helper()"],
        "{edges:?}"
    );
    assert_eq!(
        calls_from(&edges, "beta/impl.go:Service.Run()"),
        ["beta/impl.go:Service.helper()"],
        "{edges:?}"
    );
}

// #5304: the type sits in a sibling file and another package also names it.
#[test]
fn sibling_file_receiver_keeps_its_call_beside_same_named_types() {
    let impl_go = "package alpha\nfunc (s *Service) helper() int { return 1 }\nfunc (s *Service) Run() int { return s.helper() }\n";
    for other in [
        (
            "cmd/main.go",
            "package main\nimport \"example.com/app/alpha\"\ntype deps struct{ svc *alpha.Service }\n",
        ),
        (
            "other/alpha/types.go",
            "package alpha\ntype Service struct{}\nfunc (s *Service) Other() int { return 2 }\n",
        ),
    ] {
        let srcs = [
            ("go.mod", "module example.com/app"),
            ("alpha/types.go", "package alpha\ntype Service struct{}\n"),
            ("alpha/impl.go", impl_go),
            other,
        ];
        let edges = resolved(&srcs);
        assert_eq!(
            calls_from(&edges, "alpha/impl.go:Service.Run()"),
            ["alpha/impl.go:Service.helper()"],
            "{edges:?}"
        );
        assert_eq!(
            nodes_labelled(&srcs, "Service").len(),
            if other.0 == "cmd/main.go" { 1 } else { 2 }
        );
    }
}

// #5409: a local that shadows an imported package name is a local receiver, not the package.
#[test]
fn local_shadowing_an_import_is_a_local_receiver() {
    let mut srcs = CORPUS.to_vec();
    srcs.push((
        "app3/app3.go",
        "package app3\nimport \"example.com/m/p1\"\nfunc Shadow() {\n\tp1 := &T{}\n\tp1.Run()\n}\ntype T struct{}\nfunc (*T) Run() {}\n",
    ));
    let edges = resolved(&srcs);
    assert_eq!(
        calls_from(&edges, ":Shadow()"),
        ["app3/app3.go:T.Run()"],
        "{edges:?}"
    );
}

// D-165: a bare method span of an external test package type is cited through its owner.
#[test]
fn markdown_bare_method_span_of_external_test_type() {
    let edges = resolved(&[
        ("svc/a.go", "package svc\ntype Other struct{}\n"),
        (
            "svc/a_test.go",
            "package svc_test\ntype Fixture struct{}\nfunc (f *Fixture) Reset() {}\n",
        ),
        ("README.md", "# Doc\n\nUse `Fixture`, then `Reset`.\n"),
    ]);
    assert!(
        edges
            .iter()
            .any(|e| e[1] == "references" && e[2].ends_with("a_test.go:Fixture.Reset()")),
        "{edges:?}"
    );
}

// D-165: a package that is itself named `e2e_test` has no external test package: its internal
// test file shares the types of the directory.
#[test]
fn package_named_like_an_external_test_package_stays_whole() {
    let edges = resolved(&[
        (
            "e2e/helpers.go",
            "package e2e_test\ntype Env struct{}\nfunc (e *Env) setup() {}\n",
        ),
        (
            "e2e/suite_test.go",
            "package e2e_test\nfunc (e *Env) Run() { e.setup() }\n",
        ),
    ]);
    assert_eq!(
        calls_from(&edges, "suite_test.go:Env.Run()"),
        ["e2e/helpers.go:Env.setup()"],
        "{edges:?}"
    );
}

// D-165: a field call inside an external test package uses the field types of that package.
#[test]
fn external_test_package_field_call_uses_its_own_field_types() {
    let edges = resolved(&[
        ("p/x.go", "package p\ntype H struct{ q int }\n"),
        (
            "p/x_test.go",
            "package p_test\ntype H struct{ q *Q }\ntype Q struct{}\nfunc (q *Q) Get() {}\nfunc (h *H) Run() { h.q.Get() }\n",
        ),
    ]);
    assert_eq!(
        calls_from(&edges, "x_test.go:H.Run()"),
        ["p/x_test.go:Q.Get()"],
        "{edges:?}"
    );
}

// D-177 (upstream go.py:697-704, :699-700): a method hangs off its type with `method` and has no
// file `contains`; the type of a sibling file is that file's node, and a type no corpus file
// declares gets one node in the method's file.
#[test]
fn receiver_method_hangs_off_the_type_of_a_sibling_file() {
    let srcs = [
        ("p/a.go", "package p\ntype T struct{}\n"),
        (
            "p/b.go",
            "package p\nfunc (t T) M() {}\nfunc (u U) N() {}\n",
        ),
    ];
    let edges = resolved(&srcs);
    assert_eq!(
        edges_of(&edges, "method"),
        ["p/a.go:T -> p/b.go:T.M()", "p/b.go:U -> p/b.go:U.N()"],
        "{edges:?}"
    );
    assert_eq!(
        edges_of(&edges, "contains"),
        ["p/a.go:a.go -> p/a.go:T"],
        "{edges:?}"
    );
    assert_eq!(nodes_labelled(&srcs, "T"), ["p/a.go"]);
    assert_eq!(nodes_labelled(&srcs, "U"), ["p/b.go"]);
}

// D-175 reaches test files only with the import edge: calls and `pkg.T` references keep the
// test-free package (an external test package declaring the same names must not hide them).
#[test]
fn import_edge_test_files_do_not_leak_into_calls_or_type_refs() {
    let srcs = [
        ("go.mod", "example.com/m"),
        ("p/p.go", "package p\ntype T struct{}\nfunc F() {}\n"),
        (
            "p/p_x_test.go",
            "package p_test\ntype T struct{}\nfunc F() {}\n",
        ),
        ("q/q.go", "package q\nfunc Helper() {}\n"),
        ("q/h_test.go", "package q_test\nfunc Helper() {}\n"),
        (
            "app/app.go",
            "package app\nimport (\n\t\"example.com/m/p\"\n\t\"example.com/m/q\"\n)\nfunc Use(x p.T) { p.F(); q.Helper() }\n",
        ),
    ];
    let edges = resolved(&srcs);
    assert_eq!(
        calls_from(&edges, "app.go:Use()"),
        ["p/p.go:F()", "q/q.go:Helper()"],
        "{edges:?}"
    );
    assert!(
        edges_of(&edges, "references").contains(&"app/app.go:Use() -> p/p.go:T".to_string()),
        "{edges:?}"
    );
}

// D-177: a receiver type no corpus file declares must not take the id of a function `server`.
#[test]
fn method_of_unknown_type_does_not_hang_off_a_casefolded_function() {
    for decl in ["func server() {}", "var server = 1"] {
        let src = format!("package p\n{decl}\nfunc (s *Server) Run() {{}}\n");
        let srcs = [("p/b.go", src.as_str())];
        let edges = resolved(&srcs);
        assert_eq!(
            edges_of(&edges, "method"),
            ["p/b.go:Server -> p/b.go:Server.Run()"],
            "{edges:?}"
        );
        assert_eq!(nodes_labelled(&srcs, "Server"), ["p/b.go"]);
    }
}

// D-177: the method hangs off the type, not off a var of the file whose name casefolds to it,
// and the receiver spelling does not take the plain id of a function `server` (go.py:697-704).
#[test]
fn method_of_sibling_type_ignores_a_casefolded_var_and_function() {
    let srcs = [
        ("p/a.go", "package p\ntype Server struct{}\n"),
        (
            "p/b.go",
            "package p\nvar server = 1\nfunc (s *Server) Run() {}\nfunc server2() {}\n",
        ),
    ];
    let edges = resolved(&srcs);
    assert_eq!(
        edges_of(&edges, "method"),
        ["p/a.go:Server -> p/b.go:Server.Run()"],
        "{edges:?}"
    );
    let r = crate::extract::tests::util::extract_bytes(
        "p/b.go",
        b"package p\nfunc (s *Server) Run() {}\nfunc server() {}\n",
    );
    let ids: Vec<&str> = r
        .nodes
        .iter()
        .filter(|n| n.label == "server()")
        .map(|n| n.id.as_str())
        .collect();
    assert_eq!(ids, ["p_b_go_server"], "{ids:?}");
}

// D-199 (upstream `_rewire_unique_stub_nodes`): a Go type name binds only to the one type of the
// corpus. `scanner` is declared in two packages, so the reference in `a/x_test.go` is a stub
// even though a sibling file of its own package declares one; `Uniq` has one declaration.
#[test]
fn go_type_reference_binds_only_to_the_one_type_of_the_corpus() {
    let srcs = [
        ("a/scanner.go", "package a\ntype scanner struct{}\n"),
        ("a/x_test.go", "package a\nfunc f(s *scanner) {}\n"),
        ("b/scanner.go", "package b\ntype scanner struct{}\n"),
        ("c/t.go", "package c\ntype Uniq struct{}\n"),
        ("c/u.go", "package c\nfunc g(u *Uniq) {}\n"),
    ];
    let edges = resolved(&srcs);
    let refs = edges_of(&edges, "references");
    assert!(
        refs.iter().any(|e| e == "a/x_test.go:f() -> :scanner"),
        "{refs:?}"
    );
    assert!(
        refs.iter().any(|e| e == "c/u.go:g() -> c/t.go:Uniq"),
        "{refs:?}"
    );
}

// D-199 (upstream `ensure_named_node`): a type is a node of its file once the walk has met its
// declaration or a method on it. `N` declared below `A` is still a stub when `A` names it, and a
// signature before the first method on `R` is, but the one after it binds to the package's `R`.
#[test]
fn go_type_reference_waits_for_the_declaration_or_a_method_of_its_file() {
    let srcs = [
        (
            "a/x.go",
            "package a\ntype A struct{ n N }\ntype N struct{}\nfunc early(r R) {}\nfunc (r R) M() R { return r }\nfunc late(r R) {}\n",
        ),
        ("a/r.go", "package a\ntype R struct{}\n"),
        ("b/n.go", "package b\ntype N struct{}\ntype R struct{}\n"),
    ];
    let refs = edges_of(&resolved(&srcs), "references");
    let has = |e: &str| refs.iter().any(|r| r == e);
    assert!(has("a/x.go:A -> :N"), "{refs:?}");
    assert!(has("a/x.go:early() -> :R"), "{refs:?}");
    assert!(has("a/x.go:R.M() -> a/r.go:R"), "{refs:?}");
    assert!(has("a/x.go:late() -> a/r.go:R"), "{refs:?}");
}
