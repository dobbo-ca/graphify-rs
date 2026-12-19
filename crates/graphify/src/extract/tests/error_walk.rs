//! D-198: upstream 0.9.126's generic walk (`engine.py:12596`) goes into a PHP tree-sitter `ERROR`
//! node, and finds a Python def under a module-level `if`; `require('pkg')` of an external package keeps
//! its const node (`engine.py:7523`). Each source is a shape from the gositter regress corpus.

use std::collections::BTreeSet;

use crate::extract::{file_from_bytes, kinds, resolve};
use crate::model::Relation;

/// Labels of the nodes of one file, as `label@location`.
fn labels(rel: &str, src: &str) -> BTreeSet<String> {
    kinds::register_kinds();
    let results = vec![file_from_bytes(rel, src.as_bytes())];
    let ext = resolve(&results, &[rel.to_string()], 1);
    ext.nodes
        .iter()
        .filter(|n| !n.source_location.is_empty())
        .map(|n| format!("{}@{}", n.label, n.source_location))
        .collect()
}

fn has(set: &BTreeSet<String>, want: &[&str]) {
    for w in want {
        assert!(set.contains(*w), "missing {w:?} in {set:#?}");
    }
}

#[test]
fn php_method_and_class_in_an_error_node() {
    // A method left in an ERROR has no type: a function of the file.
    let got = labels(
        "m.php",
        "\n<?php\n\nclass A {\n    public $static;\n    public $self;\n    public $parent;\n    public $match;\n    public $function;\n    function static() {}\n    function self() {\n    function parent() {}\n    function match() {}\n    function function() {}\n}\n",
    );
    has(&got, &["static()@L10", "parent()@L12"]);
    let got = labels(
        "n.php",
        "<?php\nnamespace Be \\ ta {\n    class A {}\n    class B {\n}\n",
    );
    has(&got, &["A@L3", "B@L4"]);
}

#[test]
fn python_def_under_a_module_level_if() {
    let got = labels(
        "a.py",
        "import os\nif os.name:\n    def in_if(r):\n        return r\ntry:\n    class K:\n        pass\nexcept Exception:\n    def in_exc():\n        pass\n",
    );
    has(&got, &["in_if()@L3", "K@L6", "in_exc()@L9"]);
}

#[test]
fn js_require_of_an_external_package_keeps_its_const() {
    let got = labels(
        "r.js",
        "const fs = require('fs');\nconst loc = require('./x');\nlet m = require(\"withImportDecl_0\");\n",
    );
    has(&got, &["fs@L1", "m@L3"]);
    assert!(!got.iter().any(|l| l.starts_with("loc@")), "{got:#?}");
}

#[test]
fn js_require_const_is_no_call_target_in_another_file() {
    kinds::register_kinds();
    let files = [
        ("a.js", "const merge = require('webpack-merge');\n"),
        (
            "b.js",
            "export function build(a) {\n  return merge(a);\n}\n",
        ),
    ];
    let results: Vec<_> = files
        .iter()
        .map(|(r, s)| file_from_bytes(r, s.as_bytes()))
        .collect();
    let rels: Vec<String> = files.iter().map(|(r, _)| (*r).to_string()).collect();
    let ext = resolve(&results, &rels, 1);
    assert!(ext.nodes.iter().any(|n| n.label == "merge"));
    let m = ext
        .nodes
        .iter()
        .find(|n| n.label == "merge")
        .unwrap()
        .id
        .clone();
    assert!(
        !ext.edges
            .iter()
            .any(|e| e.target == m && e.relation == Relation::CALLS),
        "{:#?}",
        ext.edges
    );
}
