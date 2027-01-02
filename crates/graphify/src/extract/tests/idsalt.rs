//! D-040 (B01) and D-041 (B50): differently spelled declarations (`_x`/`x`, `Run`/`run`, class
//! `Foo`/def `foo`) stay separate nodes, and a symbol never takes a file's or a heading's id.
//! The fixtures are upstream's: c105/phpus, c105/javaus, d96/pyfold, d102/py1, v105adv/ids3,
//! d96/jsid2 and d96/ddup (upstream `test_php_member_collisions.py` and `ids.py`
//! `DeclIdRegistry`, #2810, #4854, #4904). Run/run in JS merges upstream into one node with a
//! `run -> run` self-loop; here it is two nodes (the self-loop is wrong).

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};

use crate::extract::idsalt::salt_file_collisions;
use crate::extract::{file_from_bytes, kinds, resolve};
use crate::idutil::{make_id, salt_id};
use crate::model::Extraction;

fn run(srcs: &[(&str, &str)]) -> Extraction {
    kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(rel, _)| (*rel).to_string()).collect();
    resolve(&results, &files, 1)
}

/// Every node id is its own: a repeated id is a node that was lost.
fn assert_unique_ids(ext: &Extraction) {
    let ids: HashSet<&str> = ext.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids.len(), ext.nodes.len(), "a node id repeats");
}

fn labels(ext: &Extraction) -> BTreeSet<&str> {
    ext.nodes.iter().map(|n| n.label.as_str()).collect()
}

/// (source label, relation, target label) of every edge.
fn edges(ext: &Extraction) -> BTreeSet<(String, String, String)> {
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map(|n| n.label.to_string())
            .unwrap_or_default()
    };
    ext.edges
        .iter()
        .map(|e| {
            (
                label(&e.source),
                e.relation.as_str().to_string(),
                label(&e.target),
            )
        })
        .collect()
}

fn has_edge(ext: &Extraction, s: &str, rel: &str, t: &str) -> bool {
    edges(ext).contains(&(s.to_string(), rel.to_string(), t.to_string()))
}

#[test]
fn test_php_underscore_twin_methods_are_two_nodes() {
    let ext = run(&[(
        "a.php",
        "<?php\nclass A {\n    private function _x() { return 1; }\n\
         \x20   public function x() { return $this->_x(); }\n\
         \x20   public function y() { return $this->x(); }\n}\n\
         class B {\n    public function z(A $b) { return $b->x(); }\n}\n",
    )]);
    assert_unique_ids(&ext);
    for l in ["A._x()", "A.x()", "A.y()"] {
        assert!(labels(&ext).contains(l), "missing {l}");
    }
    assert!(has_edge(&ext, "A.y()", "calls", "A.x()"));
    assert!(has_edge(&ext, "A.x()", "calls", "A._x()"));
}

#[test]
fn test_java_run_twins_and_underscore_twins_are_separate_nodes() {
    let ext = run(&[(
        "A.java",
        "class A {\n    private int _name() { return 1; }\n    int name() { return _name(); }\n\
         \x20   void run() { name(); }\n    void Run() { run(); }\n}\n",
    )]);
    assert_unique_ids(&ext);
    for l in ["A._name()", "A.name()", "A.run()", "A.Run()"] {
        assert!(labels(&ext).contains(l), "missing {l}");
    }
}

#[test]
fn test_python_underscore_method_twins_keep_their_callers() {
    let ext = run(&[(
        "a.py",
        "class A:\n    def _run(self):\n        pass\n    def run(self):\n        pass\n\
         \x20   def _only(self):\n        pass\n\ndef main():\n    a = A()\n    a.run()\n",
    )]);
    assert_unique_ids(&ext);
    for l in ["A._run()", "A.run()", "A._only()"] {
        assert!(labels(&ext).contains(l), "missing {l}");
    }
    assert!(has_edge(&ext, "main()", "calls", "A.run()"));
    assert!(!has_edge(&ext, "main()", "calls", "A._run()"));
}

#[test]
fn test_python_main_and_underscore_main_are_two_nodes() {
    let ext = run(&[(
        "pkg/cli.py",
        "def main():\n    pass\n\ndef _main():\n    helper()\n\ndef helper():\n    pass\n",
    )]);
    assert_unique_ids(&ext);
    for l in ["main()", "_main()", "helper()"] {
        assert!(labels(&ext).contains(l), "missing {l}");
    }
    assert!(has_edge(&ext, "_main()", "calls", "helper()"));
}

#[test]
fn test_python_class_and_function_differing_by_case_are_two_nodes() {
    let ext = run(&[("m.py", "class Foo:\n    pass\n\ndef foo():\n    pass\n")]);
    assert_unique_ids(&ext);
    assert!(labels(&ext).contains("Foo"));
    assert!(labels(&ext).contains("foo()"));
}

#[test]
fn test_python_nested_method_and_flat_function_are_two_nodes() {
    let ext = run(&[(
        "m.py",
        "class Foo:\n    def bar(self):\n        pass\n\ndef foo_bar():\n    pass\n",
    )]);
    assert_unique_ids(&ext);
    assert!(labels(&ext).contains("Foo.bar()"));
    assert!(labels(&ext).contains("foo_bar()"));
}

#[test]
fn test_python_docstring_of_the_salted_method_stays_on_it() {
    let ext = run(&[(
        "m.py",
        "class A:\n    def _x(self):\n        \"\"\"private doc of the hidden twin\"\"\"\n\
         \x20   def x(self):\n        \"\"\"public doc of the visible twin\"\"\"\n",
    )]);
    assert_unique_ids(&ext);
    let id_of = |l: &str| {
        ext.nodes
            .iter()
            .find(|n| n.label == l)
            .map(|n| n.id)
            .unwrap_or_default()
    };
    let (private, public) = (id_of("A._x()"), id_of("A.x()"));
    assert_ne!(private, public);
    let rationale_of = |id: &str, text: &str| {
        ext.edges.iter().any(|e| {
            e.relation.as_str() == "rationale_for"
                && e.target == id
                && ext
                    .nodes
                    .iter()
                    .any(|n| n.id == e.source && n.label.contains(text))
        })
    };
    assert!(rationale_of(&private, "private doc"));
    assert!(rationale_of(&public, "public doc"));
}

#[test]
fn test_js_underscore_twins_keep_the_import_call_on_the_public_one() {
    let ext = run(&[
        (
            "a.js",
            "export function _save() { return 1; }\nexport function save() { return 2; }\n",
        ),
        (
            "b.js",
            "import { save } from './a';\nexport function go() { return save(); }\n",
        ),
    ]);
    assert_unique_ids(&ext);
    assert!(labels(&ext).contains("_save()"));
    assert!(labels(&ext).contains("save()"));
    assert!(has_edge(&ext, "go()", "calls", "save()"));
    assert!(!has_edge(&ext, "go()", "calls", "_save()"));
    // The import binds through `type_defs`, which sees the salted id.
    assert!(has_edge(&ext, "b.js", "imports", "save()"));
    let go = ext.nodes.iter().find(|n| n.label == "go()").unwrap();
    let call = ext
        .edges
        .iter()
        .find(|e| e.source == go.id && e.relation.as_str() == "calls")
        .unwrap();
    // A bare cross-file call binds by name (`disambiguate`), so it is INFERRED as for any name
    // that is not a twin; salting (graphify-rs-0gc.1, D-040) does not change the confidence.
    assert_eq!(call.confidence, crate::model::Confidence::INFERRED);
}

#[test]
fn test_python_inherits_a_type_declared_after_its_function_twin() {
    let ext = run(&[(
        "m.py",
        "def foo():\n    pass\n\nclass Foo:\n    pass\n\nclass Bar(Foo):\n    pass\n",
    )]);
    assert_unique_ids(&ext);
    assert!(has_edge(&ext, "Bar", "inherits", "Foo"));
}

#[test]
fn test_js_run_and_run_by_case_are_two_nodes_without_a_self_loop() {
    let ext = run(&[(
        "c.js",
        "function run() { return 1; }\nfunction Run() { return run(); }\nfunction FOO() { return Run(); }\n",
    )]);
    assert_unique_ids(&ext);
    for l in ["run()", "Run()", "FOO()"] {
        assert!(labels(&ext).contains(l), "missing {l}");
    }
    assert!(has_edge(&ext, "Run()", "calls", "run()"));
    assert!(has_edge(&ext, "FOO()", "calls", "Run()"));
    assert!(!has_edge(&ext, "run()", "calls", "run()"));
}

#[test]
fn test_identical_spellings_still_share_one_node() {
    let ext = run(&[("m.py", "def f():\n    pass\n\ndef f():\n    pass\n")]);
    assert_eq!(ext.nodes.iter().filter(|n| n.label == "f()").count(), 1);
}

#[test]
fn test_symbol_that_takes_another_files_id_is_salted() {
    // The file `a_js.js` and the class `Js` of `a.js` are both `a_js_js` (d96/jsid2).
    let ext = run(&[
        ("a.js", "export class Js {}\n"),
        ("a_js.js", "export function q() {}\n"),
        (
            "b.js",
            "import { Js } from './a.js';\nexport function main() { return new Js(); }\n",
        ),
    ]);
    assert_unique_ids(&ext);
    assert!(labels(&ext).contains("Js"));
    assert!(labels(&ext).contains("a_js.js"));
    let file_id = ext
        .nodes
        .iter()
        .find(|n| n.label == "a_js.js")
        .map(|n| n.id.as_str());
    assert_eq!(file_id, Some("a_js_js"));
    let main_to: Vec<&str> = ext
        .edges
        .iter()
        .filter(|e| {
            ext.nodes
                .iter()
                .any(|n| n.id == e.source && n.label == "main()")
        })
        .map(|e| e.target.as_str())
        .collect();
    assert!(
        main_to
            .iter()
            .any(|t| ext.nodes.iter().any(|n| n.id == *t && n.label == "Js"))
    );
    assert!(has_edge(&ext, "b.js", "imports", "Js"));
    assert!(
        !main_to.contains(&"a_js_js"),
        "main() points at the file a_js.js"
    );
}

#[test]
fn test_symbol_that_takes_a_heading_id_is_salted() {
    // The heading `# test x py f` of pkg.md and `f()` of pkg/test_x.py are both
    // `pkg_test_x_py_f` (d96/ddup).
    let ext = run(&[
        ("pkg/test_x.py", "def f():\n    pass\n\ndef g():\n    f()\n"),
        ("pkg.md", "# test x py f\n\nSee `f`.\n"),
    ]);
    assert_unique_ids(&ext);
    assert!(labels(&ext).contains("f()"));
    assert!(labels(&ext).contains("test x py f"));
    assert!(has_edge(&ext, "g()", "calls", "f()"));
    assert!(!has_edge(&ext, "g()", "calls", "test x py f"));
    let heading = ext
        .nodes
        .iter()
        .find(|n| n.label == "test x py f")
        .map(|n| n.id.as_str());
    assert_eq!(heading, Some("pkg_test_x_py_f"));
}

fn id_of<'a>(ext: &'a Extraction, label: &str) -> &'a str {
    &ext.nodes.iter().find(|n| n.label == label).unwrap().id
}

#[test]
fn test_unique_public_spelling_keeps_the_plain_id_whatever_the_order() {
    // graphify-rs-0gc.110: redis `_sdsnewlen` (sds.c:98) comes before `sdsnewlen`.
    let c = run(&[(
        "sds.c",
        "static int _sdsnewlen(void) { return 1; }\nint sdsnewlen(void) { return _sdsnewlen(); }\n",
    )]);
    assert_unique_ids(&c);
    assert_eq!(id_of(&c, "sdsnewlen()"), "sds_c_sdsnewlen");
    assert_ne!(id_of(&c, "_sdsnewlen()"), "sds_c_sdsnewlen");
    assert!(has_edge(&c, "sdsnewlen()", "calls", "_sdsnewlen()"));
    let py = run(&[("a.py", "def _x():\n    pass\n\ndef x():\n    pass\n")]);
    assert_eq!(id_of(&py, "x()"), "a_py_x");
    // Go: the single exported spelling.
    let go = run(&[("a.go", "package a\n\nfunc run() {}\n\nfunc Run() {}\n")]);
    assert_eq!(id_of(&go, "Run()"), "a_go_run");
    // No unique public spelling: the first declared keeps it.
    let both = run(&[("b.py", "def _x():\n    pass\n\ndef __x():\n    pass\n")]);
    assert_eq!(id_of(&both, "_x()"), "b_py_x");
}

/// D-196: `_OUTPUT.md` and `output.md` share the id `docs_cmdline_opts_output` (curl); both
/// files and both `OUTPUT` headings stay (upstream salts both ids).
#[test]
fn test_markdown_files_with_one_id_stay_two_nodes() {
    let c = run(&[
        ("d/_OUTPUT.md", "# OUTPUT\nbody\n"),
        ("d/output.md", "---\ntitle: Out\n---\n# OUTPUT\nbody\n"),
    ]);
    assert_unique_ids(&c);
    let files: Vec<_> = c
        .nodes
        .iter()
        .filter(|n| n.label.ends_with(".md"))
        .map(|n| (n.label.as_str(), n.source_file.as_str()))
        .collect();
    assert_eq!(files.len(), 2, "{files:?}");
    let heads = c.nodes.iter().filter(|n| n.label == "OUTPUT").count();
    assert_eq!(heads, 2);
    // the page label is the file name, not the frontmatter title
    assert!(c.nodes.iter().any(|n| n.label == "output.md"));
    assert_eq!(
        c.edges
            .iter()
            .filter(|e| e.relation.as_str() == "contains")
            .count(),
        2
    );
}

/// D-196: a heading id that is another markdown file's page id (curl `CURLOPT_SSLENGINE.md`
/// `DEFAULT` and `CURLOPT_SSLENGINE_DEFAULT.md`) keeps both nodes.
#[test]
fn test_markdown_heading_and_page_with_one_id_stay_two_nodes() {
    let c = run(&[
        (
            "d/A.md",
            "# DEFAULT
body
",
        ),
        (
            "d/A_DEFAULT.md",
            "# NAME
body
",
        ),
    ]);
    assert_unique_ids(&c);
    let labels = labels(&c);
    assert!(
        labels.contains("DEFAULT") && labels.contains("A_DEFAULT.md"),
        "{labels:?}"
    );
}

/// D-196: a link to a salted page lands on that page, not on the heading or page that holds the
/// plain id (upstream remaps each edge target by its target file).
#[test]
fn test_markdown_link_to_salted_page_lands_on_page() {
    let c = run(&[
        (
            "README.md",
            "# Top\n[g](docs/guide_install.md)\n[o](docs/output.md)\n",
        ),
        (
            "docs/guide.md",
            "# Guide\n## Install\n[i](guide_install.md)\n",
        ),
        ("docs/guide_install.md", "# Page\n"),
        ("docs/_OUTPUT.md", "# X\n"),
        ("docs/output.md", "# Y\n"),
    ]);
    assert_unique_ids(&c);
    let e = edges(&c);
    let r = |s: &str, t: &str| (s.to_string(), "references".to_string(), t.to_string());
    assert!(e.contains(&r("README.md", "guide_install.md")), "{e:?}");
    assert!(e.contains(&r("guide.md", "guide_install.md")), "{e:?}");
    assert!(e.contains(&r("README.md", "output.md")), "{e:?}");
    assert!(!e.contains(&r("README.md", "Install")), "{e:?}");
}

#[test]
fn test_markdown_index_contains_lands_on_salted_page() {
    let c = run(&[
        ("docs/index.md", "# Index\n"),
        ("docs/guide.md", "# Guide\n## Install\n"),
        ("docs/guide_install.md", "# Page\n"),
        ("docs/a/b.md", "# B\n"),
        ("docs/a_b.md", "# AB\n"),
    ]);
    assert_unique_ids(&c);
    let e = edges(&c);
    let r = |t: &str| {
        (
            "index.md".to_string(),
            "contains".to_string(),
            t.to_string(),
        )
    };
    assert!(e.contains(&r("guide_install.md")), "{e:?}");
    assert!(e.contains(&r("a_b.md")), "{e:?}");
    assert!(!e.contains(&r("Install")), "{e:?}");
    assert!(!e.contains(&r("b.md")), "{e:?}");
}

// #535: `grpc/grpc.h` and `grpc++/grpc++.h` fold to one file id; each takes its own, and each
// include edge ends on the header it names.
#[test]
fn test_c_headers_of_one_file_id_stay_two_nodes() {
    let ext = run(&[
        ("include/grpc/grpc.h", "void c_api(void);\n"),
        ("include/grpc++/grpc++.h", "class Channel {};\n"),
        ("src/use.c", "#include <grpc/grpc.h>\n"),
        ("src/usecc.cc", "#include <grpc++/grpc++.h>\n"),
    ]);
    assert_unique_ids(&ext);
    let imported: BTreeSet<(&str, &str)> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "imports")
        .map(|e| {
            let label = |id: &str| {
                let n = ext.nodes.iter().find(|n| n.id == id).expect("a node");
                n.label.as_str()
            };
            (label(&e.source), label(&e.target))
        })
        .collect();
    assert_eq!(
        imported,
        [("use.c", "grpc.h"), ("usecc.cc", "grpc++.h")].into()
    );
}

// #535: in a file with a salted id a free function stays free, and a markdown link finds it.
#[test]
fn test_salted_c_files_keep_calls_and_links() {
    let ext = run(&[
        ("src/foo-bar.c", "int helper(void) { return 1; }\n"),
        ("src/foo_bar.c", "int other(void) { return 2; }\n"),
        (
            "src/main.c",
            "int helper(void);\nint run(void) { return helper(); }\n",
        ),
        ("README.md", "# T\n[src](src/foo-bar.c)\n"),
    ]);
    let label = |id: &str| {
        let n = ext.nodes.iter().find(|n| n.id == id);
        n.map_or("dangling", |n| n.label.as_str()).to_string()
    };
    let edges: BTreeSet<(String, &str, String)> = ext
        .edges
        .iter()
        .filter(|e| matches!(e.relation.as_str(), "calls" | "references"))
        .map(|e| (label(&e.source), e.relation.as_str(), label(&e.target)))
        .collect();
    let edge = |s: &str, r, t: &str| (s.to_string(), r, t.to_string());
    assert!(
        edges.contains(&edge("run()", "calls", "helper()")),
        "{edges:?}"
    );
    assert!(
        edges.contains(&edge("README.md", "references", "foo-bar.c")),
        "{edges:?}"
    );
}

// #650: one name in two such headers is two symbols, each in its own file.
#[test]
fn test_symbols_of_headers_of_one_file_id_stay_two_nodes() {
    let body = "static inline int init(void) { return 1; }\nstruct Opt { int x; };\n";
    let ext = run(&[
        ("include/grpc/grpc.h", body),
        ("include/grpc++/grpc++.h", body),
    ]);
    assert_unique_ids(&ext);
    for name in ["init()", "Opt"] {
        let files: BTreeSet<&str> = ext
            .nodes
            .iter()
            .filter(|n| n.label == name)
            .map(|n| n.source_file.as_str())
            .collect();
        assert_eq!(files.len(), 2, "{name}: {files:?}");
    }
}

// #650: the receiver types and the recursion guard of a salted function follow its new id.
#[test]
fn test_salted_cpp_functions_keep_their_facts() {
    let header = |class: &str| {
        format!(
            "class {class} {{ public: void go(); }};\n\
             inline void init() {{ {class} a; a.go(); }}\n\
             inline int open(int x) {{ return ::open(x); }}\n"
        )
    };
    let (alpha, beta) = (header("Alpha"), header("Beta"));
    let ext = run(&[
        ("include/grpc/grpc.h", &alpha),
        ("include/grpc++/grpc++.h", &beta),
    ]);
    let label = |id: &str| {
        let n = ext.nodes.iter().find(|n| n.id == id).expect("a node");
        format!("{}:{}", n.source_file, n.label)
    };
    let calls: BTreeSet<(String, String)> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .map(|e| (label(&e.source), label(&e.target)))
        .collect();
    let own = |f: &str, c: &str| (format!("{f}:init()"), format!("{f}:{c}.go()"));
    assert_eq!(
        calls,
        [
            own("include/grpc/grpc.h", "Alpha"),
            own("include/grpc++/grpc++.h", "Beta")
        ]
        .into()
    );
}

/// #764: a collision copies the two files that take part in it, not the whole result set.
#[test]
fn a_collision_copies_only_the_renamed_files() {
    kinds::register_kinds();
    let results: Vec<_> = [
        ("z/a-b.h", "int f(void);\n"),
        ("z/a_b.h", "int g(void);\n"),
        ("z/other.h", "int h(void);\n"),
    ]
    .iter()
    .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
    .collect();
    let views: Vec<_> = results.iter().map(Cow::Borrowed).collect();
    let out = salt_file_collisions(&views).expect("the two paths fold to one id");
    let owned: Vec<bool> = out.iter().map(|r| matches!(r, Cow::Owned(_))).collect();
    assert_eq!(owned, [true, true, false]);
}

/// #810: a markdown node never takes the id of a code file node, and both stay.
#[test]
fn test_markdown_node_does_not_take_a_code_file_id() {
    let ext = run(&[
        ("x.py", "def run():\n    pass\n"),
        ("x.md", "# py\n"),
        ("y", "#!/usr/bin/env python3\ndef go():\n    pass\n"),
        ("y.md", "# Title\n"),
        ("deploy", "#!/bin/bash\nrun() {\n  true\n}\n"),
        ("deploy-run.md", "# How\n"),
        ("x-py-run.md", "# Why\n"),
    ]);
    assert_unique_ids(&ext);
    let labels = labels(&ext);
    for l in [
        "x.py",
        "x.md",
        "py",
        "y",
        "y.md",
        "Title",
        "deploy",
        "deploy-run.md",
        "x-py-run.md",
    ] {
        assert!(labels.contains(l), "{l}: {labels:?}");
    }
    let edges = edges(&ext);
    for (file, inner) in [
        ("x.md", "py"),
        ("x.py", "run()"),
        ("y.md", "Title"),
        ("x.py", "run()"),
        ("deploy-run.md", "How"),
        ("x-py-run.md", "Why"),
    ] {
        assert!(has_edge(&ext, file, "contains", inner), "{file}: {edges:?}");
    }
    assert!(has_edge(&ext, "deploy", "defines", "run()"), "{edges:?}");
}

/// D-482: a Dart concept node has a bare id; the page and the heading that meet it move.
#[test]
fn test_markdown_does_not_take_a_dart_concept_id() {
    let c = run(&[
        (
            "a.dart",
            "@riverpod\nclass Cart {\n  void go(c) {\n    c.push('/home');\n  }\n}\n",
        ),
        ("cartProvider.md", "text\n"),
        ("route.md", "# Route\n## Home\n"),
    ]);
    assert_unique_ids(&c);
    let l = labels(&c);
    for want in ["cartProvider", "cartProvider.md", "Route /home", "Home"] {
        assert!(l.contains(want), "{want}: {l:?}");
    }
    assert!(has_edge(&c, "Cart", "defines", "cartProvider"));
    assert!(has_edge(&c, "go", "navigates", "Route /home"));
}

#[test]
fn test_python_files_of_one_file_id_stay_two_nodes() {
    let ext = run(&[
        (
            "test/utils.py",
            "def load():\n    return 1\n\ndef only_a():\n    return load()\n",
        ),
        ("test_utils.py", "def load():\n    return 2\n"),
        (
            "main.py",
            "from test.utils import load\n\ndef main():\n    return load()\n",
        ),
    ]);
    let file = |id: &str| {
        let n = ext.nodes.iter().find(|n| n.id == id);
        n.map(|n| n.source_file.to_string()).unwrap_or_default()
    };
    let ends = |rel: &str| -> BTreeSet<(String, String)> {
        let of = ext.edges.iter().filter(|e| e.relation.as_str() == rel);
        of.map(|e| (file(&e.source), file(&e.target))).collect()
    };
    let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
    assert!(ends("imports_from").contains(&pair("main.py", "test/utils.py")));
    for f in ["test/utils.py", "test_utils.py"] {
        let id = salt_id(&make_id(&[f]), f);
        assert!(ext.nodes.iter().any(|n| n.id == id), "{f}");
    }
}

/// A symbol of two folded files keeps its plain id outside C, so every reference that recomputes
/// it still binds (D-041).
#[test]
fn test_references_to_symbols_of_folded_files_still_bind() {
    let py = "class _Eq:\n    pass\n\nclass Kid(_Eq):\n    pass\n";
    let ts = "export function loader() {}\nexport class Loader {}\n";
    let rs = "m!(Mode);\nimpl Mode { pub fn go(self) {} }\npub fn run() -> Mode { todo!() }\n";
    let tf = "variable \"region\" {}\n";
    let main_tf = "resource \"aws_instance\" \"i\" {\n  region = var.region\n}\n";
    let ext = run(&[
        ("t/u.py", py),
        ("t_u.py", py),
        ("src/a/b.ts", ts),
        ("src/a_b.ts", ts),
        (
            "src/main.ts",
            "import { Loader } from './a/b'\nclass M extends Loader {}\n",
        ),
        ("r/a/b.rs", rs),
        ("r/a_b.rs", rs),
        ("m/a-b/var.tf", tf),
        ("m/a-b/main.tf", main_tf),
        ("m/a_b/var.tf", tf),
    ]);
    let sourced: HashSet<&str> = ext
        .nodes
        .iter()
        .filter(|n| !n.source_file.is_empty())
        .map(|n| n.id.as_str())
        .collect();
    for (label, relation) in [
        ("_Eq", "inherits"),
        ("Loader", "inherits"),
        ("Loader", "imports"),
        ("Mode", "references"),
        ("var.region", "references"),
    ] {
        let to: Vec<_> = ext
            .edges
            .iter()
            .filter(|e| e.relation.as_str() == relation)
            .filter(|e| {
                ext.nodes
                    .iter()
                    .any(|n| n.id == e.target && n.label == label)
            })
            .collect();
        assert!(!to.is_empty(), "{relation} {label}");
        for e in to {
            assert!(sourced.contains(&*e.target), "{relation} {label} is a stub");
        }
    }
}

#[test]
fn test_a_type_name_that_folds_to_nothing_makes_no_stub_in_a_folded_file() {
    let sc = "class W { def f(x: M[String, ?]): Int = 1 }\n";
    let ext = run(&[("s/a/b.scala", sc), ("s/a_b.scala", sc)]);
    assert!(!ext.nodes.iter().any(|n| n.label == "?"), "{:?}", ext.nodes);
}

/// A script's call of another one of its own file id, and a solution's project nodes.
#[test]
fn test_extracted_edges_and_project_nodes_follow_a_salted_file() {
    let ext = run(&[
        ("wd.sh", "bash ./_wd.sh\n"),
        ("_wd.sh", "echo hi\n"),
        (
            "a.slnx",
            "<Solution><Project Path=\"x/y.csproj\" /><Project Path=\"x_y.csproj\" /></Solution>",
        ),
        ("x/y.csproj", "<Project></Project>"),
        ("x_y.csproj", "<Project></Project>"),
    ]);
    let id = |f: &str| salt_id(&make_id(&[f]), f);
    let has = |s: &str, t: &str| ext.edges.iter().any(|e| e.source == s && e.target == t);
    assert!(has(&id("wd.sh"), &id("_wd.sh")));
    let sln = make_id(&["a.slnx"]);
    assert!(has(&sln, &id("x/y.csproj")) && has(&sln, &id("x_y.csproj")));
    // The solution's node of a project is the project file's own.
    let projects = ext
        .nodes
        .iter()
        .filter(|n| n.source_file.ends_with(".csproj"));
    let ids: HashSet<&str> = projects.map(|n| n.id.as_str()).collect();
    assert_eq!(ids.len(), 2);
}

/// A project path with no file, folding onto a real one, makes no second node.
#[test]
fn test_missing_project_of_a_folded_path_makes_no_second_node() {
    let ext = run(&[
        (
            "a.slnx",
            "<Solution><Project Path=\"x/y.csproj\" /><Project Path=\"x_y.csproj\" /></Solution>",
        ),
        ("x_y.csproj", "<Project></Project>"),
    ]);
    let projects: Vec<_> = ext
        .nodes
        .iter()
        .filter(|n| n.label != "a.slnx")
        .map(|n| n.id.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    assert_eq!(projects, [make_id(&["x_y.csproj"])]);
}

/// Files with no `Result.file`, ids built without the extension, and two paths of one id named
/// in one file.
#[test]
fn test_every_reference_to_a_folded_file_follows_it() {
    let ext = run(&[
        ("a-b/x.tf", "resource \"aws_vpc\" \"v\" {}\n"),
        ("a_b/x.tf", "resource \"aws_eip\" \"e\" {}\n"),
        ("p/q.cls", "public class A {}\n"),
        ("p_q.cls", "public class A {}\n"),
        ("s/c-d.sh", "echo hi\n"),
        ("s/c_d.sh", "echo hi\n"),
        ("r.sh", "bash s/c-d.sh\nbash s/c_d.sh\n"),
        ("bin/run.sh", "bash ./run_.sh\nbash ./_run.sh\n"),
        ("bin/run_.sh", "echo hi\n"),
        ("bin/_run.sh", "echo hi\n"),
        (
            ".github/workflows/w.yml",
            "on: push\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: |\n          bash s/c-d.sh\n          bash s/c_d.sh\n",
        ),
        (
            "m.cbl",
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. M.\n       DATA DIVISION.\n       COPY \"k/l.cpy\".\n",
        ),
        ("k/l.cpy", "       01 A PIC X.\n"),
        ("k_l.cpy", "       01 B PIC X.\n"),
    ]);
    let id = |f: &str| salt_id(&make_id(&[f]), f);
    let has = |s: &str, t: &str| ext.edges.iter().any(|e| e.source == s && e.target == t);
    for f in ["a-b/x.tf", "a_b/x.tf", "p/q.cls", "p_q.cls"] {
        assert!(ext.nodes.iter().any(|n| n.id == id(f)), "{f}");
    }
    let w = make_id(&[".github/workflows/w.yml"]);
    for from in [make_id(&["r.sh"]), w] {
        assert!(has(&from, &id("s/c-d.sh")) && has(&from, &id("s/c_d.sh")));
    }
    let run = id("bin/run.sh");
    assert!(run != id("bin/run_.sh"));
    assert!(has(&run, &id("bin/run_.sh")) && has(&run, &id("bin/_run.sh")));
    assert!(!has(&run, &run));
    assert!(has("m_cbl_program_m", &id("k/l.cpy")), "{:?}", ext.edges);
}

/// A path of punctuation alone folds to the empty id: its salted id is the 13 bytes of the salt,
/// and an import of the file still ends on it.
#[test]
fn import_of_a_salted_file_with_an_empty_plain_id() {
    let ext = run(&[
        ("_", "#!/bin/bash\nfoo() { echo a; }\n"),
        ("__", "#!/bin/bash\nbar() { echo b; }\n"),
        ("main.sh", "#!/bin/bash\nsource ./__\nbar\n"),
    ]);
    let want = ("main.sh".into(), "imports_from".into(), "__".into());
    assert!(edges(&ext).contains(&want), "{:?}", edges(&ext));
}

/// The class `Ts` of `a.ts` has the id of the file `a_ts.ts`, so it is salted. Its typed fields
/// must move with it: a subclass still reads the type of `this.repo` from them.
#[test]
fn test_salted_ts_class_keeps_its_fields_for_a_subclass() {
    let srcs = |third: &'static str| {
        [
            ("repo.ts", "export class Repo { save() {} }\n"),
            (
                "a.ts",
                "import { Repo } from \"./repo\";\nexport class Ts { repo: Repo; }\n",
            ),
            (third, "export const q = 1;\n"),
            (
                "sub.ts",
                "import { Ts } from \"./a\";\nexport class Sub extends Ts { run() { this.repo.save(); } }\n",
            ),
        ]
    };
    for third in ["zz.ts", "a_ts.ts"] {
        let ext = run(&srcs(third));
        assert!(has_edge(&ext, "Sub", "inherits", "Ts"), "{third}");
        assert!(
            has_edge(&ext, "Sub.run()", "calls", "Repo.save()"),
            "{third}: {:?}",
            edges(&ext)
        );
    }
}
