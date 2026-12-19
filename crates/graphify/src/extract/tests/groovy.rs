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
            .map_or(id.to_string(), |n| n.label.clone())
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
fn an_import_binds_to_the_one_jvm_type_of_that_name() {
    let (_, edges) = run(&[
        (
            "t/User.groovy",
            "import a.b.Processor\nimport x.Missing\nclass User { }\n",
        ),
        (
            "t/Processor.java",
            "package c.d;\npublic class Processor { }\n",
        ),
    ]);
    has(
        &edges,
        &[
            "User.groovy -imports-> Processor@L1",
            "User.groovy -imports-> missing@L2",
        ],
    );
}
