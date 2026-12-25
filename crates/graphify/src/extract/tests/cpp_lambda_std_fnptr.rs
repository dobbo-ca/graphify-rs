//! graphify-rs-0gc.60, 0gc.79, 0gc.80 (D-139). Oracle: graphifyy 0.9.126
//! `tests/test_cpp_local_callable_shadowing.py`, `test_cpp_std_stubs.py`,
//! `test_c_struct_callback_calls.py`,
//! `test_header_import_collision.py` (`test_decl_def_merge_edge_scope.py` has no counterpart: the
//! port has no ObjC, `.cu` or `.metal` extractor and its fold never de-duplicates edges), and the `d99/cpplam` fixture.

use std::collections::BTreeSet;

use crate::extract::{file_from_bytes, resolve};
use crate::model::Extraction;

fn run(files: &[(&str, &str)]) -> Extraction {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(r, _)| r.to_string()).collect();
    resolve(&results, &names, 1)
}

fn label<'a>(ext: &'a Extraction, id: &str) -> &'a str {
    ext.nodes
        .iter()
        .find(|n| n.id == id)
        .map_or("", |n| n.label.as_str())
}

/// `(source label, target label, line)` of each edge of `relation` from the node `from`.
fn out(ext: &Extraction, from: &str, relation: &str) -> Vec<(String, String)> {
    ext.edges
        .iter()
        .filter(|e| e.relation.as_str() == relation && label(ext, &e.source) == from)
        .map(|e| {
            (
                label(ext, &e.target).to_string(),
                e.source_location.to_string(),
            )
        })
        .collect()
}

// ---- 0gc.60: a local lambda shadows a same-named global ----

#[test]
fn local_lambda_shadows_function_of_another_file() {
    let ext = run(&[
        (
            "a.cpp",
            "int run() {\n  auto box = [](int x) { return x; };\n  return box(1);\n}\n",
        ),
        ("b.cpp", "int box(int x) {\n  return x;\n}\n"),
    ]);
    assert!(out(&ext, "run()", "calls").is_empty(), "{:?}", ext.edges);
}

#[test]
fn local_callable_shadows_function_of_the_same_file() {
    for decl in [
        "auto box = [](int x) { return x; };",
        "std::function<int(int)> box = [](int x) { return x; };",
        "TFunction<int(int)> box;",
    ] {
        let src = format!(
            "int box(int x) {{\n  return x;\n}}\nint run() {{\n  {decl}\n  return box(1);\n}}\n"
        );
        let ext = run(&[("a.cpp", &src)]);
        assert!(
            out(&ext, "run()", "calls").is_empty(),
            "{decl}: {:?}",
            ext.edges
        );
    }
}

#[test]
fn block_local_does_not_hide_a_later_free_call() {
    // d99/cpplam2: the call before the declaration, and after its block, still bind.
    let ext = run(&[
        (
            "a.cpp",
            "void sq() {}\nvoid run2() {{auto sq=[]{}; sq();} sq();}\n",
        ),
        ("b.cpp", "void other() {\n  sq();\n}\n"),
    ]);
    assert_eq!(out(&ext, "run2()", "calls"), [("sq()".into(), "L2".into())]);
    assert_eq!(out(&ext, "other()", "calls").len(), 1);
}

#[test]
fn call_before_the_declaration_still_binds() {
    let ext = run(&[(
        "a.cpp",
        "void box() {}\nvoid run() {\n  box();\n  auto box = [] {};\n  box();\n}\n",
    )]);
    assert_eq!(out(&ext, "run()", "calls"), [("box()".into(), "L3".into())]);
}

#[test]
fn parameter_shadowing_keeps_nested_argument_calls() {
    let ext = run(&[
        (
            "a.cpp",
            "int helper() {\n  return 1;\n}\nint run(std::function<int(int)> box) {\n  return box(helper());\n}\n",
        ),
        ("b.cpp", "int box(int x) {\n  return x;\n}\n"),
    ]);
    let got: Vec<String> = out(&ext, "run()", "calls")
        .into_iter()
        .map(|c| c.0)
        .collect();
    assert_eq!(got, ["helper()"]);
}

#[test]
fn lambda_parameter_shadows_global_function() {
    let ext = run(&[(
        "a.cpp",
        "int box(int x) {\n  return x;\n}\nvoid run() {\n  auto f = [](std::function<int(int)> box) {\n    return box(1);\n  };\n}\n",
    )]);
    assert!(out(&ext, "run()", "calls").is_empty(), "{:?}", ext.edges);
}

// ---- 0gc.79: a std::-qualified type gets its own stub ----

fn refs(ext: &Extraction, from: &str) -> Vec<String> {
    let mut v: Vec<String> = out(ext, from, "references")
        .into_iter()
        .map(|r| r.0)
        .collect();
    v.sort();
    v
}

fn std_corpus(user: &str) -> Extraction {
    run(&[
        (
            "libc/src/history.cc",
            "namespace {\n  struct seconds {\n    double v;\n  };\n}\ndouble age() {\n  return 1;\n}\n",
        ),
        ("libb/src/user.cc", user),
    ])
}

#[test]
fn std_qualified_type_does_not_bind_to_a_project_alias() {
    for field in ["std::chrono::seconds a;", "::std::chrono::seconds a;"] {
        let ext = std_corpus(&format!(
            "#include <chrono>\nstruct Timer {{\n  {field}\n}};\n"
        ));
        let alias = ext
            .nodes
            .iter()
            .find(|n| n.label == "seconds" && !n.source_file.is_empty())
            .expect("project alias");
        let timer = ext.nodes.iter().find(|n| n.label == "Timer").unwrap();
        let tgt: Vec<&str> = ext
            .edges
            .iter()
            .filter(|e| e.relation.as_str() == "references" && e.source == timer.id)
            .map(|e| e.target.as_str())
            .collect();
        assert!(
            !tgt.contains(&alias.id.as_str()),
            "{field}: bound to the alias"
        );
        let stubs: Vec<_> = tgt
            .iter()
            .filter_map(|t| ext.nodes.iter().find(|n| n.id == *t))
            .filter(|n| n.label == "seconds")
            .collect();
        assert!(
            stubs.len() == 1 && stubs[0].source_file.is_empty(),
            "{field}: {stubs:?}"
        );
        assert!(
            !ext.edges.iter().any(|e| e.target == alias.id
                && e.relation.as_str() == "references"
                && e.source != alias.id),
            "{field}: phantom reference to the alias"
        );
    }
}

#[test]
fn unqualified_name_still_binds_to_the_project_symbol() {
    let ext = run(&[
        ("types.hpp", "struct Ticks {};\n"),
        (
            "user.cc",
            "#include \"types.hpp\"\nstruct Clock {\n  Ticks t;\n};\n",
        ),
    ]);
    assert_eq!(refs(&ext, "Clock"), ["Ticks"]);
    let t = ext.nodes.iter().find(|n| n.label == "Ticks").unwrap();
    assert_eq!(t.source_file, "types.hpp");
}

#[test]
fn template_arguments_of_a_std_type_are_still_references() {
    let ext = run(&[
        ("client.hpp", "struct HttpClient {};\nstruct Auth {};\n"),
        (
            "svc.cc",
            "#include <vector>\n#include <map>\n#include <string>\n#include \"client.hpp\"\nstruct Svc {\n  std::vector<HttpClient> clients;\n  std::map<std::string, Auth> auth;\n};\n",
        ),
    ]);
    let got: BTreeSet<String> = refs(&ext, "Svc").into_iter().collect();
    for want in ["HttpClient", "Auth", "vector", "map"] {
        assert!(got.contains(want), "{want} missing from {got:?}");
    }
}

#[test]
fn local_type_named_like_a_std_one_does_not_capture_the_std_reference() {
    let ext = run(&[(
        "a.cc",
        "#include <string>\nstruct string {};\nstruct Holder {\n  std::string s;\n  string t;\n};\n",
    )]);
    let holder = ext.nodes.iter().find(|n| n.label == "Holder").unwrap();
    let tgt: Vec<&crate::model::Node> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "references" && e.source == holder.id)
        .filter_map(|e| ext.nodes.iter().find(|n| n.id == e.target))
        .filter(|n| n.label == "string")
        .collect();
    assert_eq!(tgt.len(), 2, "{tgt:?}");
    assert!(tgt.iter().any(|n| !n.source_file.is_empty()), "local type");
    assert!(tgt.iter().any(|n| n.source_file.is_empty()), "std stub");
}

// ---- 0gc.80: function-pointer field call, fold edge scope, header collision ----

#[test]
fn function_pointer_field_call_does_not_bind_to_a_free_function() {
    for (name, src) in [
        (
            "a.c",
            "struct Ops {\n  void (*run)(void);\n};\nvoid run(void) {}\nvoid invoke_pointer(struct Ops *ops) {\n  ops->run();\n}\nvoid invoke_value(struct Ops ops) {\n  ops.run();\n}\nvoid direct(void) {\n  run();\n}\n",
        ),
        (
            "a.cpp",
            "struct Ops {\n  void (*run)(void);\n};\nvoid run(void) {}\nvoid invoke_pointer(Ops *ops) {\n  ops->run();\n}\nvoid invoke_value(Ops ops) {\n  ops.run();\n}\nvoid direct(void) {\n  run();\n}\n",
        ),
    ] {
        let ext = run(&[(name, src)]);
        let callers: BTreeSet<&str> = ext
            .edges
            .iter()
            .filter(|e| e.relation.as_str() == "calls" && label(&ext, &e.target) == "run()")
            .map(|e| label(&ext, &e.source))
            .collect();
        assert_eq!(callers, BTreeSet::from(["direct()"]), "{name}");
    }
}

#[test]
fn header_does_not_capture_an_import_of_another_language() {
    for (ext_, module, consumer) in [
        (".py", "def run():\n    return 1\n", "import foo\n"),
        (
            ".ts",
            "export function run() {\n  return 1;\n}\n",
            "import { run } from './foo';\nrun();\n",
        ),
    ] {
        let foo = format!("foo{ext_}");
        let con = format!("consumer{ext_}");
        let ext = run(&[
            ("foo.h", "int run(void);\n"),
            ("foo.c", "#include \"foo.h\"\n"),
            (&foo, module),
            (&con, consumer),
        ]);
        let imports: BTreeSet<(String, String)> = ext
            .edges
            .iter()
            .filter(|e| matches!(e.relation.as_str(), "imports" | "imports_from"))
            .map(|e| {
                let tf = ext
                    .nodes
                    .iter()
                    .find(|n| n.id == e.target)
                    .map_or(String::new(), |n| n.source_file.to_string());
                (e.source_file.as_str().to_string(), tf)
            })
            .collect();
        assert!(
            imports.contains(&("foo.c".into(), "foo.h".into())),
            "{imports:?}"
        );
        assert!(imports.contains(&(con, foo)), "{ext_}: {imports:?}");
    }
}
