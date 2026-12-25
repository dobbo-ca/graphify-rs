//! D-181: an import that names no corpus file is the leaf node upstream 0.9.126 names it (its
//! id is also its label), reached by the relation of its language's `_import_*`.

use crate::extract::{Result, file_from_bytes, resolve};

/// The sorted `imports`/`imports_from` edges of a corpus, as `source rel target`, and the
/// concept nodes among the targets that are labelled otherwise than by their id.
fn import_edges(srcs: &[(&str, &str)]) -> Vec<String> {
    crate::extract::kinds::register_kinds();
    let mut results = vec![Result::default()];
    let mut files: Vec<String> = Vec::new();
    for (f, s) in srcs {
        results.push(file_from_bytes(f, s.as_bytes()));
        files.push(f.to_string());
    }
    files.sort();
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    let out = resolve(&results, &files, workers);
    for n in out.nodes.iter().filter(|n| n.file_type == "concept") {
        assert_eq!(
            n.label, n.id,
            "an external import stub is labelled by its id"
        );
    }
    let mut edges: Vec<String> = out
        .edges
        .iter()
        .filter(|e| matches!(e.relation.as_str(), "imports" | "imports_from"))
        .map(|e| format!("{} {} {}", e.source, e.relation.as_str(), e.target))
        .collect();
    edges.sort();
    edges
}

fn check(file: &str, src: &str, want: &[&str]) {
    let got = import_edges(&[(file, src)]);
    assert_eq!(got, want, "{file}:\n{src}");
}

#[test]
fn test_kotlin_import_is_its_last_segment() {
    // upstream extract.py:1408-1463; an alias does not change the target.
    check(
        "a.kt",
        "import kotlin.math.sqrt\nimport foo.bar.Baz as Q\n",
        &["a_kt imports baz", "a_kt imports sqrt"],
    );
}

#[test]
fn test_kotlin_wildcard_import_makes_no_edge() {
    // upstream extract.py:1431-1433
    check(
        "a.kt",
        "import foo.mid.*\nimport x.Y\n",
        &["a_kt imports y"],
    );
}

#[test]
fn test_java_import_is_its_last_segment() {
    // upstream extract.py:1280-1316
    check(
        "A.java",
        "import java.util.ArrayList;\nimport static java.lang.Math.max;\nclass A {}\n",
        &["a_java imports arraylist", "a_java imports max"],
    );
}

#[test]
fn test_java_on_demand_import_is_its_package() {
    check(
        "A.java",
        "import java.io.*;\nclass A {}\n",
        &["a_java imports io"],
    );
}

#[test]
fn test_scala_import_is_its_first_identifier() {
    // upstream extract.py:1466-1483 reads the first identifier child, a bug: `scala.collection.mutable`
    // is `scala`.
    check(
        "a.scala",
        "import scala.collection.mutable\nimport foo.{A, B}\n",
        &["a_scala imports foo", "a_scala imports scala"],
    );
}

#[test]
fn test_zig_import_is_the_file_name_stem() {
    // upstream zig.py:62-82
    check(
        "a.zig",
        "const std = @import(\"std\");\nconst x = @import(\"sub/code_actions.zig\");\n",
        &["a_zig imports_from code_actions", "a_zig imports_from std"],
    );
}

#[test]
fn test_zig_import_in_a_comptime_or_test_block() {
    // D-199: upstream's walk recurses into `comptime` and `test` blocks (zig.py:86-155).
    check(
        "a.zig",
        "comptime {\n    _ = @import(\"lsp/code_actions.zig\");\n}\ntest \"x\" {\n    _ = @import(\"t.zig\");\n}\n",
        &["a_zig imports_from code_actions", "a_zig imports_from t"],
    );
}

#[test]
fn test_bash_bare_source_is_imports_of_its_id() {
    // D-199: bash.py:786-798, a bare name that binds no file, also in a script with no extension.
    check(
        "run",
        "#!/bin/bash\nsource \"config.sh\"\n",
        &["run imports config_sh"],
    );
}

#[test]
fn test_lua_require_is_its_dotted_name() {
    // upstream extract.py:1876-1891, resolution.py:1035-1063
    check(
        "a.lua",
        "local a = require(\"core.keymap\")\nlocal b = require 'core/common'\n",
        &["a_lua imports core_common", "a_lua imports core_keymap"],
    );
}

#[test]
fn test_lua_require_in_a_function_makes_no_edge() {
    // upstream's walker does not enter a function declaration.
    check(
        "a.lua",
        "local function f()\n  local z = require(\"in.fn\")\nend\n",
        &[],
    );
}

#[test]
fn test_lua_declaration_takes_its_first_require() {
    // upstream reads the whole declaration with one regex.
    check(
        "a.lua",
        "local x, y = require(\"p.four\"), require(\"q.five\")\n",
        &["a_lua imports p_four"],
    );
}

#[test]
fn test_csharp_using_forms() {
    // upstream extract.py:1377-1405: `static` and alias take the rest of the directive.
    check(
        "a.cs",
        "global using System.Linq;\nusing static System.Math;\nusing Al = Foo.Bar;\nclass C {}\n",
        &[
            "a_cs imports foo_bar",
            "a_cs imports system_linq",
            "a_cs imports system_math",
        ],
    );
}

#[test]
fn test_rust_use_is_its_last_segment() {
    // upstream rust.py:219-224, 1008-1024; an `as` alias stays in the name.
    check(
        "a.rs",
        "use std::collections::HashMap;\nuse ext::*;\nuse alias::Thing as Other;\n",
        &[
            "a_rs imports_from ext",
            "a_rs imports_from hashmap",
            "a_rs imports_from thing_as_other",
        ],
    );
}

#[test]
fn test_rust_use_group_is_its_bindings() {
    // upstream rust.py:1026-1036 and extract.py:15041: the group's own edge is dropped.
    check(
        "a.rs",
        "use a::{b::{c, d as e}, f::*, g::{self, h}};\n",
        &[
            "a_rs imports_from c",
            "a_rs imports_from d_as_e",
            "a_rs imports_from f",
            "a_rs imports_from g",
            "a_rs imports_from h",
        ],
    );
}

#[test]
fn test_rust_mod_declaration_makes_no_edge() {
    check("a.rs", "mod missing;\n", &[]);
}

#[test]
fn test_js_external_import_is_ref_package() {
    // upstream resolution.py:982-1033: the package root, scoped packages keep two segments.
    check(
        "a.js",
        "import m from 'mod/sub';\nimport s from '@org/thing/x';\nconst p = require('lodash/fp');\n",
        &[
            "a_js imports_from ref_lodash",
            "a_js imports_from ref_mod",
            "a_js imports_from ref_org_thing",
        ],
    );
}

#[test]
fn test_js_missing_relative_import_is_ref_path() {
    // upstream extract.py:1186-1194: the whole relative specifier.
    check(
        "src/a.ts",
        "import { x } from './nothere.js';\nimport { y } from '../up/two';\n",
        &[
            "src_a_ts imports_from ref_nothere_js",
            "src_a_ts imports_from ref_up_two",
        ],
    );
}

#[test]
fn test_ts_import_equals_require() {
    // upstream extract.py:1163-1176
    check(
        "a.ts",
        "import eq = require('eq-lib');\n",
        &["a_ts imports_from ref_eq_lib"],
    );
}

#[test]
fn test_python_import_is_imports_of_the_module() {
    // upstream extract.py:1008-1043; the alias is dropped.
    check(
        "a.py",
        "import os.path as osp\nimport socketserver\n",
        &["a_py imports os_path", "a_py imports socketserver"],
    );
}

#[test]
fn test_python_from_import_is_imports_from_the_module() {
    // upstream extract.py:1100-1143
    check(
        "a.py",
        "from cryptography.hazmat import backends\n",
        &["a_py imports_from cryptography_hazmat"],
    );
}

#[test]
fn test_python_missing_relative_import_is_the_module_under_the_root() {
    // upstream extract.py:930-944: no file behind it, so the dotted path from the scan root;
    // a bare `from . import x` at the root has none and is `ref_`.
    check(
        "pkg/a.py",
        "from .rel import t\nfrom . import s\nfrom ... import above\n",
        &[
            "pkg_a_py imports_from pkg",
            "pkg_a_py imports_from pkg_rel",
            "pkg_a_py imports_from ref",
        ],
    );
}

#[test]
fn test_python_import_under_type_checking_is_type_only() {
    crate::extract::kinds::register_kinds();
    let results = vec![
        Result::default(),
        file_from_bytes(
            "a.py",
            b"from typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    import tc_only\n",
        ),
    ];
    let out = resolve(&results, &["a.py".to_string()], 1);
    let e = out
        .edges
        .iter()
        .find(|e| e.target == "tc_only")
        .expect("an edge to tc_only");
    assert!(e.type_only());
}

/// The sorted edges of `rels` of a corpus, as `source rel target @line`.
fn rel_edges(srcs: &[(&str, &str)], rels: &[&str]) -> Vec<String> {
    crate::extract::kinds::register_kinds();
    let mut results = vec![Result::default()];
    let mut files: Vec<String> = Vec::new();
    for (f, s) in srcs {
        results.push(file_from_bytes(f, s.as_bytes()));
        files.push(f.to_string());
    }
    files.sort();
    let out = resolve(&results, &files, 1);
    let mut edges: Vec<String> = out
        .edges
        .iter()
        .filter(|e| rels.contains(&e.relation.as_str()))
        .map(|e| {
            format!(
                "{} {} {} @{}",
                e.source,
                e.relation.as_str(),
                e.target,
                e.source_location
            )
        })
        .collect();
    edges.sort();
    edges
}

#[test]
fn test_js_external_dynamic_import_is_the_bare_package() {
    // upstream extract.py:2855-2899 (rescued `import()`): no `ref_`, the package root.
    let got = rel_edges(
        &[(
            "a.js",
            "const m = import('later');\nconst n = import('@sc/pkg/deep');\n",
        )],
        &["dynamic_import"],
    );
    assert_eq!(
        got,
        [
            "a_js dynamic_import later @",
            "a_js dynamic_import sc_pkg @"
        ]
    );
}

#[test]
fn test_rust_use_group_binding_has_its_own_line() {
    // upstream rust.py:252, 267-269: each binding is at its own line.
    let got = rel_edges(
        &[(
            "a.rs",
            "use std::{\n    fmt,\n    io::{\n        Read,\n        Write,\n    },\n};\n",
        )],
        &["imports_from"],
    );
    assert_eq!(
        got,
        [
            "a_rs imports_from fmt @L2",
            "a_rs imports_from read @L4",
            "a_rs imports_from write @L5",
        ]
    );
}

#[test]
fn test_js_require_outside_a_declarator_is_an_import() {
    // upstream 0.9.133 `_js_free_require_call` (#5731, #862).
    check(
        "a.js",
        "require('bare');\nmodule.exports = require('reexp');\nfoo(require('arg'));\nw = require('assigned');\nrequire('or1') || require('or2');\nconst k = require('kept');\nconst y = require('chain').y;\n",
        &[
            "a_js imports_from ref_arg",
            "a_js imports_from ref_assigned",
            "a_js imports_from ref_bare",
            "a_js imports_from ref_chain",
            "a_js imports_from ref_kept",
            "a_js imports_from ref_or1",
            "a_js imports_from ref_or2",
            "a_js imports_from ref_reexp",
        ],
    );
}

#[test]
fn test_python_namespace_dir_found_through_an_ancestor() {
    // upstream resolution.py:3769-3778: a non-package ancestor of the importer is probed too.
    let got = import_edges(&[
        ("py/a.py", "from nsdir2 import zzz\nfrom rel.nsr import k\n"),
        ("py/nsdir2/other.py", "x = 1\n"),
        ("py/rel/nsr/m.py", "x = 1\n"),
    ]);
    assert_eq!(got, Vec::<String>::new());
}

/// `source rel target` of the edges into the nodes labelled `LanguageFn`/`languagefn` or `foo`,
/// by target label; no edge may dangle.
fn type_edges(srcs: &[(&str, &str)]) -> Vec<String> {
    crate::extract::kinds::register_kinds();
    let results: Vec<Result> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| f.to_string()).collect();
    let out = resolve(&results, &files, 1);
    let mut got: Vec<String> = Vec::new();
    for e in &out.edges {
        let node = out.nodes.iter().find(|n| n.id == e.target);
        let n = node.unwrap_or_else(|| panic!("dangling {} {}", e.source, e.target));
        if matches!(e.relation.as_str(), "imports_from" | "references") {
            got.push(format!(
                "{} {} {}:{}",
                e.source,
                e.relation.as_str(),
                n.id,
                n.label
            ));
        }
    }
    got.sort();
    got
}

#[test]
fn test_rust_use_of_a_type_ends_on_the_files_stub() {
    // upstream extractors/rust.py:1008-1036: the import and the reference share `make_id(name)`.
    let src = "use t::LanguageFn;\npub struct H { f: LanguageFn }\n";
    assert_eq!(
        type_edges(&[("a.rs", src), ("b.rs", src)]),
        [
            "a_rs imports_from a_rs_languagefn:LanguageFn",
            "a_rs_h references a_rs_languagefn:LanguageFn",
            "b_rs imports_from b_rs_languagefn:LanguageFn",
            "b_rs_h references b_rs_languagefn:LanguageFn",
        ]
    );
    // A file that only imports the name keeps the concept node.
    assert_eq!(
        type_edges(&[("a.rs", src), ("c.rs", "use t::LanguageFn;\n")]),
        [
            "a_rs imports_from a_rs_languagefn:LanguageFn",
            "a_rs_h references a_rs_languagefn:LanguageFn",
            "c_rs imports_from languagefn:languagefn",
        ]
    );
}

#[test]
fn test_rust_use_of_two_cases_of_a_name_dangles_nothing() {
    let got = type_edges(&[(
        "a.rs",
        "use a::{foo, Foo};\npub struct H { f: Foo, g: foo }\n",
    )]);
    assert!(
        got.contains(&"a_rs_h references foo:foo".to_string()),
        "{got:?}"
    );
}
