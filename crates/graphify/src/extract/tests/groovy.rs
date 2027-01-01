//! D-195: Groovy (`.groovy`, `.gradle`) as upstream 0.9.126 `extract_groovy`. Each expectation is
//! what upstream's tree-sitter-groovy extraction gave for the same source (run on the repro).

use std::collections::BTreeSet;

use crate::extract::{file_from_bytes, kinds, resolve};

/// Nodes as `label@location` and edges as `source -relation-> target@location`, by label, of the
/// resolved files whose path is `rel`.
fn run(files: &[(&str, &str)]) -> (BTreeSet<String>, BTreeSet<String>) {
    kinds::register_kinds();
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(rel, _)| rel.to_string()).collect();
    let ext = resolve(&results, &names, 1);
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.to_string())
    };
    let nodes = ext
        .nodes
        .iter()
        .filter(|n| !n.source_location.is_empty())
        .map(|n| format!("{}@{}", n.label, n.source_location))
        .collect();
    let edges = ext
        .edges
        .iter()
        .map(|e| {
            format!(
                "{} -{}-> {}@{}",
                label(&e.source),
                e.relation.as_str(),
                label(&e.target),
                e.source_location
            )
        })
        .collect();
    (nodes, edges)
}

fn has(set: &BTreeSet<String>, want: &[&str]) {
    for w in want {
        assert!(set.contains(*w), "missing {w:?} in {set:#?}");
    }
}

const SAMPLE: &str = "package com.example

import com.example.Processor
import com.example.util.Helper

class SampleService {
    Processor processor

    SampleService(Processor processor) {
        this.processor = processor
    }

    String process(String input) {
        def result = processor.transform(input)
        return Helper.clean(result)
    }

    private void reset() {
        processor.reset()
    }
}

interface Resettable {
    void reset()
}

class ExtendedService extends SampleService implements Resettable {
    ExtendedService(Processor processor) {
        super(processor)
    }

    void reset() {
        // no-op
    }
}
";

#[test]
fn types_methods_constructors_and_imports() {
    let (nodes, edges) = run(&[("t/sample.groovy", SAMPLE)]);
    // The constructor after a bare field starts at the field's line, as the grammar reads it.
    has(
        &nodes,
        &[
            "sample.groovy@L1",
            "SampleService@L6",
            ".SampleService()@L7",
            ".process()@L13",
            ".reset()@L18",
            "Resettable@L23",
            ".reset()@L24",
            "ExtendedService@L27",
            ".ExtendedService()@L28",
            ".reset()@L32",
        ],
    );
    has(
        &edges,
        &[
            "sample.groovy -contains-> SampleService@L6",
            "SampleService -method-> .SampleService()@L7",
            "SampleService -method-> .process()@L13",
            "Resettable -method-> .reset()@L24",
            "ExtendedService -inherits-> SampleService@L27",
            "ExtendedService -implements-> Resettable@L27",
            "sample.groovy -imports-> processor@L3",
            "sample.groovy -imports-> helper@L4",
        ],
    );
}

#[test]
fn a_call_binds_to_the_last_node_of_the_file_with_that_name() {
    let (_, edges) = run(&[("t/sample.groovy", SAMPLE)]);
    // `processor.reset()` in SampleService.reset: upstream's label map keeps the last `reset`.
    has(&edges, &[".reset() -calls-> .reset()@L19"]);
}

#[test]
fn spock_features_come_from_the_regex_fallback() {
    let src = "import spock.lang.Specification

class SampleSpec extends Specification {
    def setup() {
    }

    def \"should process\"() {
        expect: true
    }

    def 'it isn\\'t'() { }
}
";
    let (nodes, edges) = run(&[("t/spec.groovy", src)]);
    has(
        &nodes,
        &["SampleSpec@L3", ".setup()@L4", "\"should process\"@L7"],
    );
    has(
        &edges,
        &[
            "SampleSpec -method-> \"should process\"@L7",
            "spec.groovy -imports-> specification@L1",
        ],
    );
    // Only the file, its class and the imports survive: no inheritance edge.
    assert!(!edges.iter().any(|e| e.contains("inherits")), "{edges:#?}");
}

#[test]
fn enums_annotations_and_generic_supertypes() {
    let src = "@Anno
class Box<T> extends Base<Item> implements Cmp<T> {
    void put(T t) { }
}
enum Color { RED, GREEN;
    void paint() { }
}
";
    let (nodes, edges) = run(&[("t/box.groovy", src)]);
    has(
        &nodes,
        &[
            "Box@L1",
            ".put()@L3",
            "Color@L5",
            "RED@L5",
            "GREEN@L5",
            ".paint()@L6",
        ],
    );
    has(
        &edges,
        &[
            "Box -references-> Anno@L1",
            "Box -inherits-> Base@L1",
            "Box -references-> Item@L1",
            "Box -implements-> Cmp@L1",
            "Color -case_of-> RED@L5",
            "Color -method-> .paint()@L6",
        ],
    );
}

#[test]
fn a_nested_type_is_contained_by_its_owner() {
    let src = "class Outer {
    class Inner {
        void deep() { }
    }
}
";
    let (_, edges) = run(&[("t/o.groovy", src)]);
    has(
        &edges,
        &["Outer -contains-> Inner@L2", "Inner -method-> .deep()@L3"],
    );
}

#[test]
fn a_typed_top_level_method_is_a_function_but_def_swallows_the_next() {
    let src = "String top(String s) {
    return s.trim()
}
def lost(x) { x }
void swallowed() { }
void kept() { }
";
    let (nodes, _) = run(&[("t/top.groovy", src)]);
    has(&nodes, &["top()@L1", "kept()@L6"]);
    assert!(
        !nodes.iter().any(|n| n.starts_with("swallowed")),
        "{nodes:#?}"
    );
}

#[test]
fn a_gradle_script_has_only_its_file_node() {
    let src = "plugins {
    id 'java'
}
dependencies {
    implementation 'a:b:1'
}
";
    let (nodes, edges) = run(&[("t/build.gradle", src)]);
    assert_eq!(nodes, BTreeSet::from(["build.gradle@L1".to_string()]));
    assert!(edges.is_empty(), "{edges:#?}");
}

#[test]
fn a_gradle_file_extracts_its_classes() {
    let (nodes, _) = run(&[("t/helper.gradle", "class Helper {\n    void go() { }\n}\n")]);
    has(&nodes, &["Helper@L1", ".go()@L2"]);
}

#[test]
fn an_import_binds_to_the_one_file_of_that_stem() {
    let (_, edges) = run(&[
        (
            "a/Str.groovy",
            "import b.Util\nimport b.Gutil\nimport x.Missing\nimport c.Other\nclass Str { }\n",
        ),
        ("b/Util.java", "package b;\npublic class Util { }\n"),
        ("b/Gutil.groovy", "package b\nclass Gutil { }\n"),
        ("b/Other.java", "package b;\nclass Second { }\n"),
    ]);
    has(
        &edges,
        &[
            "Str.groovy -imports-> Util.java@L1",
            "Str.groovy -imports-> Gutil.groovy@L2",
            "Str.groovy -imports-> missing@L3",
            "Str.groovy -imports-> Other.java@L4",
        ],
    );
}

#[test]
fn an_import_binds_to_a_type_defined_after_a_reference_to_it() {
    let (_, edges) = run(&[
        (
            "a/U.groovy",
            "import x.Proc\nimport x.Base\nimport x.Zed\nclass U { }\n",
        ),
        (
            "b/Fix.java",
            "class Base { }\nclass Impl extends Base implements Proc { }\ninterface Proc { }\n",
        ),
    ]);
    has(
        &edges,
        &[
            "U.groovy -imports-> Proc@L1",
            "U.groovy -imports-> base@L2",
            "U.groovy -imports-> zed@L3",
        ],
    );
}

#[test]
fn an_imported_annotation_is_the_stub_of_its_reference() {
    let (nodes, edges) = run(&[(
        "S.groovy",
        "import groovy.transform.CompileStatic\n\n@CompileStatic\nclass Outer { }\n",
    )]);
    has(
        &edges,
        &[
            "S.groovy -imports-> CompileStatic@L1",
            "Outer -references-> CompileStatic@L3",
        ],
    );
    assert!(
        !nodes.iter().any(|n| n.starts_with("compilestatic")),
        "{nodes:#?}"
    );
}

#[test]
fn a_byte_order_mark_is_skipped() {
    let (nodes, edges) = run(&[(
        "Bom.groovy",
        "\u{feff}class Bommed { void m() { n() } void n() {} }\n",
    )]);
    has(&nodes, &["Bommed@L1", ".m()@L1", ".n()@L1"]);
    has(&edges, &[".m() -calls-> .n()@L1"]);
}

#[test]
fn an_overload_puts_the_method_edge_on_the_last_declaration() {
    let (nodes, edges) = run(&[(
        "O.groovy",
        "class O {\n  O() {}\n  O(int a) {}\n  void f() {}\n  void f(int a) {}\n}\n",
    )]);
    has(&nodes, &[".O()@L2", ".f()@L4"]);
    has(&edges, &["O -method-> .O()@L3", "O -method-> .f()@L5"]);
    assert!(!edges.contains("O -method-> .f()@L4"), "{edges:#?}");
}

#[test]
fn a_nested_type_with_itself_as_type_argument_has_no_self_reference() {
    let (nodes, edges) = run(&[(
        "S.groovy",
        "class Outer {\n  static class Inner implements Comparable<Inner> {\n  }\n}\n",
    )]);
    assert!(
        !edges.iter().any(|e| e.contains("Inner -references->")),
        "{edges:#?}"
    );
    assert!(
        !nodes
            .iter()
            .any(|n| n.starts_with("Inner@") && n.ends_with('@')),
        "{nodes:#?}"
    );
}

#[test]
fn an_import_of_a_type_the_file_references_binds_to_that_reference() {
    // The file's own bare reference makes (or binds) the node the import id names.
    let (_, edges) = run(&[
        (
            "a/Str.groovy",
            "import b.Util\nclass Str extends Util { Util u }\n",
        ),
        ("b/Util.java", "package b;\npublic class Util { }\n"),
    ]);
    has(
        &edges,
        &["Str.groovy -imports-> Util@L1", "Str -inherits-> Util@L2"],
    );
    let (_, edges) = run(&[
        (
            "a/Str.groovy",
            "import b.Gutil\nclass Str implements Gutil { }\n",
        ),
        ("b/Gutil.groovy", "package b\ninterface Gutil { }\n"),
    ]);
    has(&edges, &["Str.groovy -imports-> Gutil@L1"]);
    // No definition of the name: the shared stub, not the file of that stem.
    let (_, edges) = run(&[
        ("a/Str.groovy", "import b.Util\n@Util\nclass Str { }\n"),
        ("b/Util.java", "package b;\npublic class Helper { }\n"),
    ]);
    has(&edges, &["Str.groovy -imports-> Util@L1"]);
    assert!(
        !edges.contains("Str.groovy -imports-> Util.java@L1"),
        "{edges:#?}"
    );
}

#[test]
fn an_import_of_the_own_stem_is_dropped_and_a_document_stem_binds() {
    let (nodes, edges) = run(&[("a/Str.groovy", "import a.Str\nclass Str { }\n")]);
    assert!(
        !edges.iter().any(|e| e.contains("-imports->")),
        "{edges:#?}"
    );
    assert!(!nodes.iter().any(|n| n.starts_with("str@")), "{nodes:#?}");
    let (_, edges) = run(&[
        ("a/Str.groovy", "import b.Util\nclass Str { }\n"),
        ("docs/Util.md", "# Util\n"),
    ]);
    has(&edges, &["Str.groovy -imports-> Util.md@L1"]);
}

#[test]
fn a_repeated_import_of_one_target_keeps_the_last_line() {
    let (_, edges) = run(&[
        (
            "a/Str.groovy",
            "import b.Help as H\nimport b.X\nimport b.Help\nclass Str { }\n",
        ),
        ("b/Help.groovy", "class Help { }\n"),
    ]);
    has(&edges, &["Str.groovy -imports-> Help.groovy@L3"]);
    assert!(
        !edges.contains("Str.groovy -imports-> Help.groovy@L1"),
        "{edges:#?}"
    );
}

// #486: a reference in any JVM file binds every Groovy import of the name to the one type.
#[test]
fn import_binds_a_type_referenced_elsewhere_d195() {
    let imp = ("a/X.groovy", "import b.Util\nclass X {}\n");
    let def = ("b/Lib.groovy", "package b\nclass Util {}\n");
    let user = ("c/Y.java", "class Y extends Util {}\n");
    let stem = ("z/Util.groovy", "class Zed {}\n");
    let import_of = |files: &[(&str, &str)]| {
        let (_, edges) = run(files);
        edges
            .into_iter()
            .filter(|e| e.starts_with("X.groovy -imports->"))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        import_of(&[imp, def, user, stem]),
        ["X.groovy -imports-> Util@L1"]
    );
    // No reference: the file of that stem, as before.
    assert_eq!(
        import_of(&[imp, def, stem]),
        ["X.groovy -imports-> Util.groovy@L1"]
    );
    // The file's own class of the name: no edge to it.
    let own = (
        "a/X.groovy",
        "import b.X as BaseX\nclass X extends BaseX {}\n",
    );
    assert_eq!(
        import_of(&[own, ("c/Y.java", "class Y extends X {}\n")]),
        Vec::<String>::new()
    );
    // Two types of the name bind nothing: the node the reference made.
    let other = ("d/Other.groovy", "package d\nclass Util {}\n");
    let (_, edges) = run(&[imp, def, other, ("c/Z.groovy", "class Z extends Util {}\n")]);
    assert!(edges.contains("X.groovy -imports-> Util@L1"), "{edges:?}");
    assert!(edges.contains("Z -inherits-> Util@L1"), "{edges:?}");
}

#[test]
fn a_type_name_at_the_end_of_an_unclosed_body_does_not_panic() {
    let (nodes, _) = run(&[("A.groovy", "class A{class Bb")]);
    has(&nodes, &["A@L1"]);
}

#[test]
fn a_supertype_with_a_close_before_its_open_does_not_panic() {
    for src in [
        "class A extends B>C<D { }",
        "class A extends B<C>D>, E<F>G<H { }",
    ] {
        let (nodes, _) = run(&[("A.groovy", src)]);
        has(&nodes, &["A@L1"]);
    }
}

#[test]
fn a_comment_mark_in_a_slashy_string_hides_no_code() {
    for a in [
        r"void a(String p) { p.split(/\//).each { x() } }",
        r"String a(String p) { p.replaceAll(/\/*$/, '') }",
        r#"def a(p) { return /"{/ }"#,
        "def a(p) { p ==~ /(?x) [{] '{/ }",
        r#"def a(p) { p.split($/ "{$/ /$) }"#,
        "def a(p) { (p) / 2 + p / 2 } // {",
        "def a(p) { [1][0] / 2; p++ / 2 } /* { */",
    ] {
        let src =
            format!("class A {{\n  {a}\n  void b() {{ y() }}\n}}\nclass B {{ void c() {{}} }}");
        let (nodes, _) = run(&[("A.groovy", &src)]);
        has(&nodes, &["A@L1", ".a()@L2", ".b()@L3", "B@L5", ".c()@L5"]);
    }
    let src = "class A {\n  def a(p) { p ==~ /(?x) # '{'\n  {/ }\n  void b() {}\n}";
    has(&run(&[("A.groovy", src)]).0, &[".a()@L2", ".b()@L4"]);
}

#[test]
fn a_slash_in_the_code_of_a_string_hides_no_code() {
    for a in [
        r#"def a(l) { "<ul>${l.collect { "<li>${it}</li>" }.join()}</ul>" }"#,
        r#"def a(l) { "${l ? "<b>x</b>" : ""}" }"#,
        r#"def a(l) { "${l.replace(":/", "")}" }"#,
        r#"def a(l) { "${l.p("jdbc:h2:/mem")}" }"#,
        r#"def a(l) { out << "${l.b { "</td><td>" }}" }"#,
        r#"def a(l) { """${l.b { """</td>""" }}""" }"#,
        r#"def a(l) { /v ${l.replace("/", "")} w/ }"#,
        r#"def a(l) { /v ${l.split(/"{/)} ${[1].each { "{" }} {/ }"#,
        "def a(l) { /v ${l/l} {/ }",
        "def a(l) { $/v ${l/l} $$ / {/$ }",
    ] {
        let src = format!(
            "class A {{\n  {a}\n  void b() {{ y() }}\n  def p(p) {{ p + \"/x/\" }}\n  void c() {{}}\n}}"
        );
        let (nodes, _) = run(&[("A.groovy", &src)]);
        has(
            &nodes,
            &["A@L1", ".a()@L2", ".b()@L3", ".p()@L4", ".c()@L5"],
        );
    }
    let src =
        "class A {\n  def a() { /\\.(${b().join('|')}) c()$/ }\n  def b() {}\n  def c() {}\n}";
    let (_, edges) = run(&[("A.groovy", src)]);
    has(&edges, &[".a() -calls-> .b()@L2"]);
    assert!(!edges.contains(".a() -calls-> .c()@L2"), "{edges:?}");
}

#[test]
fn unclosed_and_nested_type_arguments_stay_fast() {
    let (n, k) = (40_000, 30_000);
    let open = format!("class A {{\n{}", "a<\n".repeat(n));
    let nested = format!("class A extends {}{} {{}}", "A<".repeat(k), ">".repeat(k));
    let bare = "class A\n".repeat(n);
    let bases = format!("class A {} {{}}", "extends B ".repeat(k));
    let code = |s: &str| format!("class A {{\n x = {}", s.repeat(n));
    let strings = ["\"${", "\"${\n", "/${", "/${\"${", "$/${(/", "(/a${b}"].map(code);
    let closed = format!(
        "class A {{ def a = {}{} }}",
        "/${".repeat(n),
        "}/".repeat(n)
    );
    for src in [open, nested, bare, bases, closed]
        .into_iter()
        .chain(strings)
    {
        let start = std::time::Instant::now();
        crate::testutil::on_worker_stack(|| file_from_bytes("A.groovy", src.as_bytes()));
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    }
}
