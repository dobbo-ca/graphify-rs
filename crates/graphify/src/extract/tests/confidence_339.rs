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

/// The edges of a corpus.
fn corpus(files: &[(&str, &str)]) -> Vec<String> {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = files
        .iter()
        .map(|(f, src)| file_from_bytes(f, src.as_bytes()))
        .collect();
    let paths: Vec<String> = files.iter().map(|(f, _)| f.to_string()).collect();
    let ext = resolve(&results, &paths, 1);
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or("", |n| n.label.as_str())
    };
    ext.edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .map(|e| {
            format!(
                "{} calls {} {}",
                label(&e.source),
                label(&e.target),
                e.confidence.as_str()
            )
        })
        .collect()
}

// D-1240 (#1018): as upstream 0.9.132.
#[test]
fn test_js_ts_inherited_calls_through_named_bases_are_extracted() {
    for ext in ["ts", "js"] {
        let e = corpus(&[
            (&format!("base.{ext}"), "export class Base { ping() {} }\n"),
            (
                &format!("mid.{ext}"),
                "import { Base } from './base';\nexport class Mid extends Base {}\n",
            ),
            (
                &format!("child.{ext}"),
                "import { Mid } from './mid';\nexport class Child extends Mid {\n  run() { super.ping(); }\n  go() { this.ping(); }\n}\n",
            ),
        ]);
        has(&e, "Child.run() calls Base.ping() EXTRACTED");
        has(&e, "Child.go() calls Base.ping() EXTRACTED");
    }
}

// D-1240 (#1018): as upstream.
#[test]
fn test_php_this_self_static_and_parent_calls_are_extracted() {
    let e = corpus(&[
        (
            "Model.php",
            "<?php\nnamespace App;\nclass Model { function title() {} static function make() {} }\n",
        ),
        (
            "Saves.php",
            "<?php\nnamespace App;\ntrait Saves { function store() {} function twice() { $this->store(); } }\n",
        ),
        (
            "Category.php",
            "<?php\nnamespace App;\nclass Category extends Model {\n  use Saves;\n  function a() { return parent::title(); }\n  function b() { return $this->title(); }\n  function c() { return self::make(); }\n  function d() { return static::make(); }\n  function e() { $this->save(); }\n  function f() { $this->store(); }\n  function g() { return function () { $this->save(); }; }\n  function h(Model $m) { $m->title(); }\n  function save() {}\n}\n",
        ),
    ]);
    has(&e, "Category.a() calls Model.title() EXTRACTED");
    has(&e, "Category.b() calls Model.title() EXTRACTED");
    has(&e, "Category.c() calls Model.make() EXTRACTED");
    has(&e, "Category.d() calls Model.make() EXTRACTED");
    has(&e, "Category.e() calls Category.save() EXTRACTED");
    has(&e, "Category.f() calls Saves.store() EXTRACTED");
    has(&e, "Saves.twice() calls Saves.store() EXTRACTED");
    has(&e, "Category.h() calls Model.title() INFERRED");
    has(&e, "{closure#1}() calls Category.save() EXTRACTED");
}

// D-1240: a base of a plain name that the class's namespace lacks is a guess.
#[test]
fn test_php_base_bound_by_name_alone_stays_inferred() {
    let e = corpus(&[
        (
            "Model.php",
            "<?php\nnamespace Other;\nclass Model { function title() {} }\n",
        ),
        (
            "Category.php",
            "<?php\nnamespace App;\nclass Category extends Model { function a() { parent::title(); } function b() { $this->title(); } }\n",
        ),
    ]);
    has(&e, "Category.a() calls Model.title() INFERRED");
    has(&e, "Category.b() calls Model.title() INFERRED");
}

// D-1240: review of #1047. A method of an anonymous class has no node: its calls are credited to
// the method around it, so `$this`, `self` and `parent` there are not sure.
#[test]
fn test_php_anonymous_class_calls_stay_inferred() {
    let e = corpus(&[
        (
            "Model.php",
            "<?php\nnamespace App;\nclass Model { function __construct() {} function title() {} }\n",
        ),
        (
            "Category.php",
            "<?php\nnamespace App;\nclass Category extends Model {\n  function inh() { return new class extends Other { function __construct() { parent::__construct(); } function go() { $this->title(); } }; }\n  function own() { return new class { function save() {} function go() { $this->save(); self::save(); } }; }\n  function clo() { return function () { return new class { function go() { $this->save(); } }; }; }\n  function arg() { return new class($this->save()) {}; }\n  function save() {}\n}\n",
        ),
    ]);
    for bad in ["inh() calls", "own() calls", "{closure#1}() calls"] {
        assert!(
            !e.iter()
                .any(|e| e.contains(bad) && e.ends_with("EXTRACTED")),
            "{e:#?}"
        );
    }
    has(&e, "Category.arg() calls Category.save() EXTRACTED");
}

// D-1240: review of #1047. The class around a closure is the one of its own file.
#[test]
fn test_php_closure_in_guarded_class_is_not_sure_of_a_namesake() {
    let e = corpus(&[
        (
            "compat.php",
            "<?php\nif (!class_exists('Poly')) { class Poly { function run() { return function () { $this->m(); }; } function m() {} } }\n",
        ),
        ("Poly.php", "<?php\nclass Poly { function m() {} }\n"),
    ]);
    assert!(
        !e.iter()
            .any(|e| e.starts_with("{closure") && e.ends_with("EXTRACTED")),
        "{e:#?}"
    );
}
