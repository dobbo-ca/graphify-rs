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
