//! D-423 (#339): upstream's confidence values for hierarchy edges and for the calls that a file
//! resolves itself.

use crate::extract::{file_from_bytes, resolve};

/// (relation, source label, target label, confidence) of the edges of one file.
fn edges(file: &str, src: &str) -> Vec<String> {
    crate::extract::kinds::register_kinds();
    let results = [file_from_bytes(file, src.as_bytes())];
    let ext = resolve(&results, &[file.to_string()], 1);
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or("", |n| n.label.as_str())
    };
    ext.edges
        .iter()
        .filter(|e| matches!(e.relation.as_str(), "calls" | "inherits" | "implements"))
        .map(|e| {
            format!(
                "{} {} {} {}",
                label(&e.source),
                e.relation.as_str(),
                label(&e.target),
                e.confidence.as_str()
            )
        })
        .collect()
}

#[track_caller]
fn has(edges: &[String], want: &str) {
    assert!(edges.iter().any(|e| e == want), "{want}: {edges:#?}");
}

#[test]
fn test_hierarchy_and_in_file_calls_are_extracted() {
    let e = edges(
        "a.py",
        "def helper():\n    pass\n\nclass Base:\n    def a(self):\n        helper()\n        self.b()\n    def b(self):\n        pass\n\nclass C(Base):\n    pass\n",
    );
    has(&e, "Base.a() calls helper() EXTRACTED");
    has(&e, "Base.a() calls Base.b() EXTRACTED");
    has(&e, "C inherits Base EXTRACTED");
    let e = edges(
        "A.java",
        "interface I {}\nclass B {}\nclass A extends B implements I {}\n",
    );
    has(&e, "A inherits B EXTRACTED");
    has(&e, "A implements I EXTRACTED");
}

#[test]
fn test_go_receiver_call_and_rust_macro_argument_stay_inferred() {
    let e = edges(
        "a.go",
        "package a\n\ntype S struct{}\n\nfunc helper() {}\n\nfunc (s *S) a() {\n\thelper()\n\ts.b()\n}\n\nfunc (s *S) b() {}\n",
    );
    has(&e, "S.a() calls helper() EXTRACTED");
    has(&e, "S.a() calls S.b() INFERRED");
    let e = edges(
        "a.rs",
        "fn helper() -> u8 { 0 }\nfn other() -> u8 { 0 }\nfn f() {\n    other();\n    assert_eq!(helper(), 0);\n}\n",
    );
    has(&e, "f() calls other() EXTRACTED");
    has(&e, "f() calls helper() INFERRED");
}

#[test]
fn test_rust_shadowed_calls_stay_inferred_and_macro_names_bind_nothing() {
    let e = edges(
        "a.rs",
        "fn info() {}\nfn parse() {}\nfn helper() -> u8 { 1 }\nfn direct() {}\n\nfn run() {\n    log::info!(\"a\");\n    let parse = |s: u8| s;\n    parse(1);\n}\n\nmod tests {\n    use super::{direct, helper};\n    fn t() {\n        assert_eq!(helper(), 1);\n        direct();\n    }\n}\n",
    );
    assert!(
        !e.iter().any(|e| e.starts_with("run() calls info()")),
        "{e:?}"
    );
    has(&e, "run() calls parse() INFERRED");
    has(&e, "t() calls helper() INFERRED");
    has(&e, "t() calls direct() EXTRACTED");
}
