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
    let m = ext.nodes.iter().find(|n| n.label == "merge").unwrap().id;
    assert!(
        !ext.edges
            .iter()
            .any(|e| e.target == m && e.relation == Relation::CALLS),
        "{:#?}",
        ext.edges
    );
}

/// D-202: each source is a shape from the gositter regress corpus; a method found in an `ERROR`
/// node (or past one) carries upstream's own `.name()` label.
#[test]
fn kotlin_type_in_an_error_node_and_a_companion_fun() {
    let got = labels(
        "k.kt",
        "package okio\n\nimport java.io.Closeable\n\nactual interface Sink : Closeable, Flushable {\n  @Throws(IOException::class)\n  actual fun write(source: Buffer, byteCount: Long)\n\n  @Throws(IOException::class)\n  actual override fun close()\n}$a",
    );
    has(&got, &["Sink@L5", ".write()@L6", ".close()@L9"]);
    let got = labels(
        "c.kt",
        "package okio\n\nclass Typed<T : Any>(list: List<T>) : AbstractList<T>() {\n  override fun get(index: Int) = list[index]\n\n  companion object {\n    @JvmStatic\n    inline fun <T : Any> of(values: Iterable<T>): Typed<T> {\n      return Typed(values.toList())\n    }\n  }\n}\n",
    );
    has(&got, &["Typed@L3", "Typed.get()@L4", ".of()@L7"]);
    let ext = file_from_bytes(
        "c.kt",
        "package okio\n\nclass Typed<T : Any>(list: List<T>) {\n  companion object {\n    fun of(values: Iterable<T>): Typed<T> {\n      return Typed(values.toList())\n    }\n  }\n}\n".as_bytes(),
    );
    assert!(
        ext.type_refs.iter().all(|t| t.name != "Typed"),
        "{:#?}",
        ext.type_refs
    );
    assert!(
        ext.calls
            .iter()
            .all(|c| ext.call_text[c.callee as usize] != "Typed"),
        "{:#?}",
        ext.calls
    );
}

#[test]
fn kotlin_function_in_a_truncated_class() {
    let got = labels(
        "t.kt",
        "package okio\n\nclass GzipSinkTest {\n  @Test\n  fun gzipGunzip() {\n    val data = Buffer()\n    data.writeUtf8(\"x\")\n    gzipSink.close()\n  }\n\n  @Test\n  fun other() {\n    try",
    );
    has(&got, &["gzipGunzip()@L4"]);
}

#[test]
fn python_def_and_class_in_an_error_node() {
    let got = labels(
        "p.py",
        "import os\n\ndeflinesDiff(line1, line2):\n    norm1 = f(line1  line2)\n\nclass houghlines_test(Base):\n\n    def test_houghlines(self):\n\n       fn = 1\n\n        src = self.et_sample(fn)\n",
    );
    has(&got, &["test_houghlines()@L8"]);
    let got = labels(
        "n.py",
        "import cv2 as cv\ndef linesDiff(a, b):\n    n = cv.norm(a - b)\n    return n\n\nclass houghlines_test(Base):\n    def test_houghlines(self):\n        fn = \"x\"\n\0\n        eps = 5\n",
    );
    has(
        &got,
        &[
            "linesDiff()@L2",
            "houghlines_test@L6",
            ".test_houghlines()@L7",
        ],
    );
}

#[test]
fn ts_method_signature_in_a_class_body_error() {
    let got = labels(
        "m.ts",
        "export class ViewContext {\n\tpublic readonly viewModel: IViewModel;\n *  Copyright (c) Microsoft Corporation. All rights reserved.\n\n\tconstructor(a: IA) {\n\t\tthis.a = a;\n\t}\n\n\tpublic add(h: H): void {\n\t}\n}\n",
    );
    has(
        &got,
        &[
            "ViewContext@L1",
            ".Copyright()@L3",
            "ViewContext.add()@L9",
            "ViewContext.constructor()@L5",
        ],
    );
}

#[test]
fn zig_type_past_an_error_node() {
    let got = labels("e.zig", "const Err\0r = error{ Foo, Bar };\n");
    has(&got, &["Err@L1", "Foo@L1", "Bar@L1"]);
    let got = labels(
        "s.zig",
        "const Po#nt = struct {\n    x: f64,\n\n    pub fn distance(self: Point) f64 {\n        return self.x;\n    }\n};\n",
    );
    has(&got, &["Po@L1", ".distance()@L4"]);
}

#[test]
fn luau_is_lua_and_a_file_level_call_draws_no_calls_edge() {
    kinds::register_kinds();
    let rel = "s.luau";
    let src = "local Server = {}\n\nfunction Server.new(config)\n\treturn config\nend\n\nlocal function main()\n\tlocal s = Server.new({})\nend\n\nmain()\n";
    let results = vec![file_from_bytes(rel, src.as_bytes())];
    let ext = resolve(&results, &[rel.to_string()], 1);
    let l: BTreeSet<String> = ext.nodes.iter().map(|n| n.label.to_string()).collect();
    assert!(l.contains("Server.new()") && l.contains("main()"), "{l:#?}");
    let main = ext.nodes.iter().find(|n| n.label == "main()").unwrap();
    assert!(
        !ext.edges
            .iter()
            .any(|e| e.relation == Relation::CALLS && e.target == main.id),
        "{:#?}",
        ext.edges
    );
    assert!(
        ext.edges.iter().any(|e| e.relation == Relation::CALLS),
        "main() still calls Server.new()"
    );
}

#[test]
fn wow_toc_is_read_by_the_lua_extractor() {
    kinds::register_kinds();
    let rel = "a.toc";
    assert!(crate::detect::SUPPORTED_EXTENSIONS.contains(&".toc"));
    let src = "## Interface: 100207\nlocal x = require(\"Core\")\nfunction Hello() end\nfunction Fact(n) return Fact(n - 1) end\nfunction f() require(\"in.fn\") end\n";
    let results = vec![file_from_bytes(rel, src.as_bytes())];
    let ext = resolve(&results, &[rel.to_string()], 1);
    assert!(
        ext.nodes.iter().any(|n| n.label == "Hello()"),
        "{:#?}",
        ext.nodes
    );
    assert!(
        ext.edges
            .iter()
            .any(|e| e.relation == Relation::IMPORTS && e.target == "core"),
        "{:#?}",
        ext.edges
    );
    // as in `.lua`: a require inside a function draws no edge, and recursion keeps its self edge
    assert!(
        !ext.edges.iter().any(|e| e.target == "in_fn"),
        "{:#?}",
        ext.edges
    );
    assert!(
        ext.edges
            .iter()
            .any(|e| e.relation == Relation::CALLS && e.source == e.target),
        "{:#?}",
        ext.edges
    );
    // upstream drops a guessed call between a `.toc` and any known language
    assert!(crate::langfamily::cross("a.toc", "b.py"));
    assert!(crate::langfamily::cross("a.toc", "b.lua"));
    assert!(!crate::langfamily::cross("a.toc", "b.toc"));
}

// #788: a `.toc` `require` names the Lua file, and `graph::build` keeps the edge.
#[test]
fn wow_toc_require_resolves_to_the_lua_file() {
    kinds::register_kinds();
    let files = [("a.toc", "require(\"Core\")\n"), ("Core.lua", "-- c\n")];
    let results: Vec<_> = (files.iter())
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let rels: Vec<String> = files.iter().map(|(rel, _)| rel.to_string()).collect();
    let g = crate::graph::build(resolve(&results, &rels, 1));
    assert!(
        (g.edges().iter())
            .any(|e| e.relation == Relation::IMPORTS && e.target.contains("core_lua")),
        "{:#?}",
        g.edges()
    );
}
