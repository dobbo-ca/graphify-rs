//! graphify-go `internal/extract/component_test.go`.

use crate::extract::{file_from_bytes, resolve};

// A .vue SFC's <script> block must yield its function defs and import edges even
// though the surrounding template/style is not valid JS. The mask preserves line
// numbers, so the function node keeps its true source location, and a template-
// layer dynamic import is recovered by the regex fallback.
#[test]
fn test_extract_vue_component() {
    crate::extract::kinds::register_kinds();
    let src = r#"<template>
  <component :is="() => import('./LazyWidget.vue')" />
  <div>{{ greet() }}</div>
</template>
<script setup lang="ts">
import { helper } from './helper'
import { ref } from 'vue'

function greet(): string {
  return helper('hi')
}
</script>
<style scoped>
.foo { color: red; }
</style>
"#;
    let rel = "components/Greeter.vue";
    let res = file_from_bytes(rel, src.as_bytes());

    // Function node from the <script> block, at its true (masked-preserving) line.
    let mut greet = false;
    for n in &res.nodes {
        if n.label == "greet()" {
            greet = true;
            assert_eq!(n.source_location, "L9", "greet() source location");
        }
    }
    assert!(
        greet,
        "missing greet() function node; nodes={:?}",
        res.nodes
    );

    // Static import from the <script> block plus the template-layer dynamic import.
    for want in ["./helper", "vue", "./LazyWidget.vue"] {
        assert!(
            res.imps.iter().any(|im| im.spec == want),
            "missing import {want:?}; imps={:?}",
            res.imps
        );
    }

    // Resolve turns the bare 'vue' import into an external concept + imports edge.
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    let ext = resolve(&[res], &[rel.to_string()], workers);
    let import_edge = ext
        .edges
        .iter()
        .any(|e| e.relation.as_str() == "imports" && e.source_file.as_str() == rel);
    assert!(import_edge, "no import edge produced for {rel}");
}

/// #424: scriptlet code and `include()` of an EJS template.
#[test]
fn ejs_scriptlets_and_includes() {
    crate::extract::kinds::register_kinds();
    let page = "<h1><%= title %></h1>
<% function ejsFn() { return 1 } %>
<%- include(\"header\") %>
<%- include('parts') %>
<%- include('gone') %>
<% // <%%
%>
<script>const x = <%- data %>; function inScript() {}</script>
<script type=\"text/template\">function notJs() {}</script>
<%# function commented() {} %>
";
    let files = [
        ("v/page.ejs", page),
        ("v/header.ejs", "<p>h</p>\n"),
        ("v/parts/index.ejs", "<p>p</p>\n"),
    ];
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| crate::extract::extract::file_from_bytes(rel, src.as_bytes()))
        .collect();
    let rels: Vec<String> = files.iter().map(|f| f.0.to_string()).collect();
    let ext = crate::extract::resolve::resolve(&results, &rels, 1);
    let node = |id: &str| ext.nodes.iter().find(|n| n.id == id);
    let mut got: Vec<(String, String, String)> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "includes")
        .map(|e| {
            let t = node(&e.target).expect("include target");
            (
                e.loc().to_string(),
                t.label.to_string(),
                t.source_file.to_string(),
            )
        })
        .collect();
    got.sort();
    let want = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
    assert_eq!(
        got,
        [
            want("L3", "header.ejs", "v/header.ejs"),
            want("L4", "index.ejs", "v/parts/index.ejs"),
            want("L5", "gone", "v/page.ejs"),
        ]
    );
    let has = |label: &str| ext.nodes.iter().any(|n| n.label == label);
    assert!(has("ejsFn()") && has("inScript()"), "{:?}", ext.nodes);
    assert!(!has("notJs()") && !has("commented()"), "{:?}", ext.nodes);
}

/// `-%>` is not code, and an include nothing matches does not bind the page of that name.
#[test]
fn ejs_slurp_tags_and_an_include_named_like_a_page() {
    crate::extract::kinds::register_kinds();
    let page = "<% function first() { return 1 } -%>
<% function second() { return 2 } _%>
<%- include('changelog') %>
";
    let files = [("v/page.ejs", page), ("changelog.md", "# Changes\n")];
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| crate::extract::extract::file_from_bytes(rel, src.as_bytes()))
        .collect();
    let rels: Vec<String> = files.iter().map(|f| f.0.to_string()).collect();
    let ext = crate::extract::resolve::resolve(&results, &rels, 1);
    let has = |label: &str| ext.nodes.iter().any(|n| n.label == label);
    assert!(has("first()") && has("second()"), "{:?}", ext.nodes);
    let targets: Vec<_> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "includes")
        .filter_map(|e| ext.nodes.iter().find(|n| n.id == e.target))
        .map(|t| t.source_file.as_str())
        .collect();
    assert_eq!(targets, ["v/page.ejs"]);
}

/// #977: a dotfile is read by its shebang; `.ino` and `.ejs` mark a syntax error.
#[test]
fn dotfile_shebang_and_syntax_marks() {
    use crate::extract::extract::file_from_bytes;
    let r = file_from_bytes(".xinitrc", b"#!/bin/sh\nfoo() { :; }\n");
    assert!(r.nodes.iter().any(|n| n.label == "foo()"), "{:?}", r.nodes);
    for (rel, src) in [("a.ino", "class {{{\n"), ("a.ejs", "<% function ( %>\n")] {
        assert_ne!(file_from_bytes(rel, src.as_bytes()).error_line, 0, "{rel}");
    }
}

/// #977: a shell dotfile sources the files beside it, and its bare commands are shell calls.
#[test]
fn dotfile_shell_sources_and_calls() {
    let files = [
        (
            "h/.xinitrc",
            "#!/bin/sh\nsource lib.sh\nsource \"$DIR/lib2.sh\"\nmain() { exec_wm; }\n",
        ),
        ("h/lib.sh", "a() { :; }\n"),
        ("h/lib2.sh", "b() { :; }\n"),
        ("l/a.py", "def exec_wm():\n    pass\n"),
    ];
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| crate::extract::extract::file_from_bytes(rel, src.as_bytes()))
        .collect();
    let rels: Vec<String> = files.iter().map(|f| f.0.to_string()).collect();
    let ext = crate::extract::resolve::resolve(&results, &rels, 1);
    let file = |id: &str| {
        let n = ext.nodes.iter().find(|n| n.id == id);
        n.map_or("", |n| n.source_file.as_str())
    };
    let mut imports: Vec<&str> = (ext.edges.iter())
        .filter(|e| e.relation.as_str() == "imports_from")
        .map(|e| file(&e.target))
        .collect();
    imports.sort();
    assert_eq!(imports, ["h/lib.sh", "h/lib2.sh"], "{:?}", ext.edges);
    assert!(
        !(ext.edges.iter()).any(|e| e.relation.as_str() == "calls" && file(&e.target) == "l/a.py"),
        "{:?}",
        ext.edges
    );
}

/// #977: a dotfile with a declared language keeps that language's imports, and no name of
/// another language binds into a shell script without an extension.
#[test]
fn declared_dotfile_imports_and_no_bind_into_scripts() {
    use crate::extract::extract::file_from_bytes;
    // Process-wide: no other test names these two.
    crate::langfamily::set_declared(vec![
        (".pythonrc".to_string(), ".py"),
        (".zshrc".to_string(), ".sh"),
    ]);
    let files = [
        ("p/.pythonrc", "from helpers import greet\n"),
        ("p/helpers.py", "def greet():\n    pass\n"),
        ("z/.zshrc", "source /lib/x.sh\n"),
        ("lib/x.sh", "a() { :; }\n"),
        ("bin/tool", "#!/bin/sh\ndeploy() { :; }\n"),
        ("src/a.py", "def main():\n    deploy()\n"),
    ];
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let rels: Vec<String> = files.iter().map(|f| f.0.to_string()).collect();
    let ext = crate::extract::resolve::resolve(&results, &rels, 1);
    let file = |id: &str| {
        let n = ext.nodes.iter().find(|n| n.id == id);
        n.map_or("", |n| n.source_file.as_str())
    };
    let imports: Vec<(&str, &str)> = (ext.edges.iter())
        .filter(|e| e.relation.as_str() == "imports_from")
        .map(|e| (file(&e.source), file(&e.target)))
        .collect();
    assert!(
        imports.contains(&("p/.pythonrc", "p/helpers.py")),
        "{:?}",
        ext.edges
    );
    assert!(
        !imports.contains(&("z/.zshrc", "lib/x.sh")),
        "{:?}",
        ext.edges
    );
    assert!(
        !(ext.edges.iter()).any(|e| file(&e.source) == "src/a.py" && file(&e.target) == "bin/tool"),
        "{:?}",
        ext.edges
    );
}
