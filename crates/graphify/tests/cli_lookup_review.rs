//! Cases from the review of PR #186: where the `callers` rg cross-check hid misses upstream
//! reports, and `importers` and `FILE:NAME` edge cases.

#![allow(clippy::disallowed_methods)] // no graphify-go twin

mod common;

use common::{Run, TempDir, run_in};

fn node(id: &str, label: &str, file: &str, loc: &str) -> String {
    format!(
        r#"{{"id":"{id}","label":"{label}","file_type":"code","source_file":"{file}","source_location":"{loc}"}}"#
    )
}

fn call(src: &str, tgt: &str, file: &str, loc: &str) -> String {
    format!(
        r#"{{"source":"{src}","target":"{tgt}","relation":"calls","confidence":"EXTRACTED","source_file":"{file}","source_location":"{loc}"}}"#
    )
}

fn rel(src: &str, tgt: &str, r: &str, file: &str, loc: &str) -> String {
    format!(
        r#"{{"source":"{src}","target":"{tgt}","relation":"{r}","confidence":"EXTRACTED","source_file":"{file}","source_location":"{loc}"}}"#
    )
}

fn project(files: &[(&str, &str)], nodes: &[String], links: &[String]) -> TempDir {
    let d = TempDir::new();
    for (f, t) in files {
        d.write(f, t);
    }
    d.write(
        "graphify-out/graph.json",
        &format!(
            r#"{{"directed":true,"multigraph":false,"graph":{{}},"nodes":[{}],"links":[{}]}}"#,
            nodes.join(","),
            links.join(",")
        ),
    );
    d
}

fn go(d: &TempDir, args: &[&str]) -> Run {
    run_in(d.path(), args, &[])
}

/// The text after the rg verdict line.
fn misses(r: &Run) -> &str {
    r.stdout.split_once("no edge for").map_or("", |(_, t)| t)
}

#[test]
fn a_line_with_an_edge_to_another_callee_is_still_a_miss() {
    if !common::rg_usable("a_line_with_an_edge_to_another_callee_is_still_a_miss") {
        return;
    }
    // Finding 1: the only edge on the line goes to `local`, not to `helper`.
    let d = project(
        &[(
            "mix.py",
            "def helper():\n    pass\n\ndef local(x):\n    pass\n\ndef mix_a():\n    helper()\n\ndef mix_b():\n    helper()\n    return local(helper())\n",
        )],
        &[
            node("helper", "helper()", "mix.py", "L1"),
            node("local", "local()", "mix.py", "L4"),
            node("mix_a", "mix_a()", "mix.py", "L7"),
            node("mix_b", "mix_b()", "mix.py", "L10"),
        ],
        &[
            call("mix_a", "helper", "mix.py", "L8"),
            call("mix_b", "helper", "mix.py", "L11"),
            call("mix_b", "local", "mix.py", "L12"),
        ],
    );
    let r = go(&d, &["callers", "helper"]);
    assert!(misses(&r).contains("mix.py:12"), "{}", r.stdout);
}

#[test]
fn a_chained_call_whose_only_edge_is_the_constructor_is_a_miss() {
    if !common::rg_usable("a_chained_call_whose_only_edge_is_the_constructor_is_a_miss") {
        return;
    }
    let d = project(
        &[(
            "app.py",
            "class Widget:\n    def run(self):\n        pass\n\ndef use():\n    return Widget().run()\n",
        )],
        &[
            node("widget", "Widget", "app.py", "L1"),
            node("run", ".run()", "app.py", "L2"),
            node("use", "use()", "app.py", "L5"),
        ],
        &[
            rel("widget", "run", "method", "app.py", "L2"),
            call("use", "widget", "app.py", "L6"),
        ],
    );
    let r = go(&d, &["callers", "Widget.run"]);
    assert!(misses(&r).contains("app.py:6"), "{}", r.stdout);
}

#[test]
fn a_func_literal_before_the_call_does_not_make_the_line_a_definition() {
    if !common::rg_usable("a_func_literal_before_the_call_does_not_make_the_line_a_definition") {
        return;
    }
    // Finding 2.
    let d = project(
        &[
            (
                "m.go",
                "package m\n\nfunc Work() {}\n\nfunc Run() {\n\tgo func() { Work() }()\n}\n",
            ),
            (
                "u.js",
                "function work() {}\nconst fn = work();\nreturn xs.map(function (x) { return work(x) })\n",
            ),
        ],
        &[
            node("gwork", "Work()", "m.go", "L3"),
            node("jwork", "work()", "u.js", "L1"),
        ],
        &[],
    );
    let r = go(&d, &["callers", "Work"]);
    assert!(misses(&r).contains("m.go:6"), "{}", r.stdout);
    let r = go(&d, &["callers", "work"]);
    assert!(misses(&r).contains("u.js:2"), "{}", r.stdout);
    assert!(misses(&r).contains("u.js:3"), "{}", r.stdout);
    // the definitions stay out: a Go receiver, `def`, `fn`
    let d = project(
        &[("m.go", "package m\n\nfunc (s *S) Work() {}\n")],
        &[node("w", "S.Work()", "m.go", "L3")],
        &[],
    );
    assert!(go(&d, &["callers", "Work"]).stdout.contains("agrees"));
}

#[test]
fn importers_finds_a_package_by_path_and_a_file_without_its_extension() {
    // Finding 3: a Go stdlib package is a node with a label and no file.
    let d = project(
        &[("go/main.go", "package main\n"), ("py/util.py", "x = 1\n"), ("js/app.ts", "\n")],
        &[
            node("main", "main.go", "go/main.go", "L1"),
            r#"{"id":"crypto_sha256","label":"crypto/sha256","file_type":"code","source_file":"","source_location":""}"#
                .to_string(),
            node("util", "util.py", "py/util.py", "L1"),
            node("app", "app.ts", "js/app.ts", "L1"),
            node("user", "user.py", "py/user.py", "L1"),
        ],
        &[
            rel("main", "crypto_sha256", "imports", "go/main.go", "L4"),
            rel("user", "util", "imports", "py/user.py", "L1"),
            rel("user", "app", "imports", "py/user.py", "L2"),
        ],
    );
    let r = go(&d, &["importers", "crypto/sha256"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert_eq!(r.stdout.trim(), "go/main.go:4");
    assert!(
        go(&d, &["importers", "py/util"])
            .stdout
            .contains("py/user.py:1")
    );
    assert!(
        go(&d, &["importers", "./js/app"])
            .stdout
            .contains("py/user.py:2")
    );
    assert_eq!(go(&d, &["importers", "no/such/pkg"]).code, Some(4));
}

/// #555: the stub of an external module is labelled by its id (`go_pkg_encoding_json`), and
/// `importers` takes the name as the source writes it.
#[test]
fn importers_finds_an_external_module_by_its_source_name() {
    let d = TempDir::new();
    d.write("go.mod", "module example.com/m\n\ngo 1.21\n");
    d.write(
        "a.go",
        "package m\n\nimport (\n\t\"encoding/json\"\n\t\"testing\"\n)\n\nfunc F(t *testing.T) { json.Marshal(1) }\n",
    );
    d.write("p.py", "import os.path\n\ndef testing():\n    pass\n");
    d.write(
        "w.ts",
        "import React from \"react\";\nimport { x } from \"@scope/pkg\";\nexport const k = x(React);\n",
    );
    // In-repo files whose id or stem is that of an external name, and their importer.
    d.write("encoding_json.py", "A = 1\n");
    d.write("scope_pkg.py", "B = 1\n");
    d.write("os.py", "C = 1\n");
    d.write(
        "q.py",
        "import encoding_json\nimport scope_pkg\nimport os\n",
    );
    let r = go(&d, &["update", "."]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    for (name, want) in [
        ("encoding/json", "a.go:4"),
        ("testing", "a.go:5"),
        // The file `os.py` is not `os.path` (#876).
        ("os.path", "p.py:1"),
        ("react", "w.ts:1"),
        ("@scope/pkg", "w.ts:2"),
        ("encoding_json", "q.py:1"),
        ("os", "q.py:3"),
    ] {
        let r = go(&d, &["importers", name]);
        assert_eq!(r.stdout.trim(), want, "{name}: {}", r.stderr);
    }
    // A path is no module name, and neither is a name with no letter or digit.
    for name in ["./react", "/react", "@", "encoding/xml"] {
        assert_eq!(go(&d, &["importers", name]).code, Some(4), "{name}");
    }
}

/// #555: an id folds case and punctuation, so an external module can share the id of another
/// name. Only an import that spells the name as asked is one of its importers.
#[test]
fn importers_takes_no_external_import_of_another_spelling() {
    let d = TempDir::new();
    d.write("py/_typing.py", "T = 1\n");
    d.write(
        "py/a.py",
        "from typing import Any\nfrom py._typing import T\n",
    );
    d.write("py/b.py", "from typing import Any\n");
    d.write("py/Queue.py", "Q = 1\n");
    d.write("py/c.py", "from queue import Queue\n");
    d.write("src/Events.ts", "export const Events = 1;\n");
    d.write(
        "src/a.ts",
        "import { EventEmitter } from \"events\";\nimport { Events } from \"./Events\";\n",
    );
    d.write("src/b.ts", "import { Events } from \"events\";\n");
    d.write("src/node-http.js", "exports.x = 1;\n");
    d.write(
        "src/c.js",
        "const h = require('node:http');\nconst { x } = require('./node-http');\n",
    );
    d.write(
        "src/d.js",
        "const h = require('node:http');\nconst t = require('node:test');\nh('node-test');\n",
    );
    d.write("src/e.ts", "import {\n  k,\n} from \"@scope/pkg\";\n");
    d.write("src/f.ts", "import k from \"@scope/pkg/sub\";\n");
    d.write("j/TypeToken.java", "package j;\nclass TypeToken {}\n");
    d.write(
        "j/A.java",
        "package j;\nimport com.google.common.reflect.TypeToken;\nclass A {}\n",
    );
    let r = go(&d, &["update", "."]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    for (name, want) in [
        ("_typing", "py/a.py:2"),
        ("typing", "py/a.py:1\npy/b.py:1"),
        ("Queue", "no importers recorded for 'Queue'"),
        ("Events", "src/a.ts:2"),
        ("events", "src/a.ts:1\nsrc/b.ts:1"),
        ("node-http", "src/c.js:2"),
        ("node:http", "src/c.js:1\nsrc/d.js:1"),
        ("@scope/pkg", "src/e.ts:1\nsrc/f.ts:1"),
        ("TypeToken", "no importers recorded for 'TypeToken'"),
    ] {
        let r = go(&d, &["importers", name]);
        assert_eq!(r.stdout.trim(), want, "{name}: {}", r.stderr);
    }
    assert_eq!(go(&d, &["importers", "node-test"]).code, Some(4));
}

/// #555: the external imports of a dotted name add to what its stem finds and hide none of it.
#[test]
fn importers_keeps_the_stem_matches_beside_an_external_module() {
    let d = TempDir::new();
    d.write("a.py", "from unittest import mock\n");
    d.write("b.py", "from unittest.mock import X\n");
    d.write("c.py", "import unittest\n");
    let r = go(&d, &["update", "."]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    for (name, want) in [
        ("unittest.mock", "a.py:1\nb.py:1\nc.py:1"),
        ("unittest", "a.py:1\nc.py:1"),
    ] {
        let r = go(&d, &["importers", name]);
        assert_eq!(r.stdout.trim(), want, "{name}: {}", r.stderr);
    }
}

#[test]
fn a_line_starting_with_a_deref_is_not_a_comment() {
    if !common::rg_usable("a_line_starting_with_a_deref_is_not_a_comment") {
        return;
    }
    // Finding 4.
    let d = project(
        &[(
            "m.c",
            "int compute(int x);\nvoid f(int *p) {\n    int a = 1;\n    *p = compute(2);\n    /* compute(3) */\n    * compute(4)\n}\n",
        )],
        &[node("c", "compute()", "m.c", "L1")],
        &[],
    );
    let r = go(&d, &["callers", "compute"]);
    assert!(misses(&r).contains("m.c:4"), "{}", r.stdout);
    assert!(!misses(&r).contains("m.c:5"), "{}", r.stdout);
}

#[test]
fn a_dollar_name_is_searched_literally() {
    if !common::rg_usable("a_dollar_name_is_searched_literally") {
        return;
    }
    // Finding 5.
    let d = project(
        &[(
            "use.ts",
            "function $q(x) {}\n$q(5);\n[1].map((v) => $q(v));\n",
        )],
        &[node("q", "$q()", "use.ts", "L1")],
        &[],
    );
    let r = go(&d, &["callers", "$q"]);
    assert!(misses(&r).contains("use.ts:2"), "{}", r.stdout);
    assert!(misses(&r).contains("use.ts:3"), "{}", r.stdout);
}

#[cfg(unix)]
#[test]
fn an_unreadable_file_does_not_hide_the_hits_or_blame_a_missing_rg() {
    if !common::rg_usable("an_unreadable_file_does_not_hide_the_hits_or_blame_a_missing_rg") {
        return;
    }
    // Finding 6.
    use std::os::unix::fs::PermissionsExt;
    let d = project(
        &[
            ("u.py", "def helper():\n    pass\n\nhelper()\n"),
            ("locked.py", "x = 1\n"),
        ],
        &[node("h", "helper()", "u.py", "L1")],
        &[],
    );
    let p = d.join("locked.py");
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
    let r = go(&d, &["callers", "helper"]);
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
    if std::fs::read(&p).is_err() {
        return; // running as root: the file is readable and nothing fails
    }
    assert!(misses(&r).contains("u.py:4"), "{}", r.stdout);
    assert!(!r.stdout.contains("not installed"), "{}", r.stdout);
}

#[test]
fn outline_and_the_file_filter_agree_on_bare_names() {
    // Finding 7.
    let d = project(
        &[("js/app.ts", "\n"), ("py/app.py", "\n")],
        &[
            node("a", "f()", "js/app.ts", "L1"),
            node("b", "g()", "py/app.py", "L1"),
        ],
        &[],
    );
    // No file is named `app`: both have it as their stem (#876, upstream #5946).
    assert_eq!(
        go(&d, &["outline", "app"]).stdout,
        "js/app.ts:1  f()\npy/app.py:1  g()\n"
    );
    assert_eq!(
        go(&d, &["outline", "app.py"]).stdout.trim(),
        "py/app.py:1  g()"
    );
    let r = go(&d, &["def", "x:f"]);
    assert_eq!(r.code, Some(4));
    assert!(!r.stderr.contains("outline x"), "{}", r.stderr);
}

#[test]
fn an_owner_is_found_through_case_of_defines_and_contains() {
    // Cross-PR note: graphify-rs emits no `method` relation for enum members and fields.
    let d = project(
        &[(
            "shapes.ts",
            "enum Color {\n  Red,\n}\nclass Counter {\n  value_ = 0;\n}\n",
        )],
        &[
            node("color", "Color", "shapes.ts", "L1"),
            node("red", "Red", "shapes.ts", "L2"),
            node("counter", "Counter", "shapes.ts", "L4"),
            node("value", "value_", "shapes.ts", "L5"),
            node("file", "shapes.ts", "shapes.ts", "L1"),
        ],
        &[
            rel("color", "red", "case_of", "shapes.ts", "L2"),
            rel("counter", "value", "defines", "shapes.ts", "L5"),
            rel("file", "color", "contains", "shapes.ts", "L1"),
        ],
    );
    assert!(go(&d, &["def", "Color.Red"]).stdout.contains("shapes.ts:2"));
    assert!(
        go(&d, &["def", "Counter.value_"])
            .stdout
            .contains("shapes.ts:5")
    );
    assert_eq!(go(&d, &["def", "Counter.Red"]).code, Some(4));
}

#[test]
fn c_header_and_java_declarations_are_not_missed_calls() {
    // Round 2, finding 3.
    if !common::rg_usable("c_header_and_java_declarations_are_not_missed_calls") {
        return;
    }
    let d = project(
        &[
            (
                "w.hpp",
                "class Widget {\npublic:\n    void reset();\n    int count() const;\n};\n\nint helper(int x);\n",
            ),
            (
                "w.cpp",
                "#include \"w.hpp\"\nint helper(int x) { return x; }\nint Widget::count() const { return helper(1); }\nvoid Widget::reset() { count(); }\n",
            ),
            (
                "Svc.java",
                "class Svc {\n    public void work(int n) { }\n    public void work(String s) { }\n    void run() { work(1); }\n}\n",
            ),
        ],
        &[
            node("helper", "helper()", "w.cpp", "L2"),
            node("count", "Widget.count()", "w.cpp", "L3"),
            node("widget", "Widget", "w.hpp", "L1"),
            node("reset", "Widget.reset()", "w.cpp", "L4"),
            node("work", "Svc.work()", "Svc.java", "L2"),
            node("run", "Svc.run()", "Svc.java", "L4"),
        ],
        &[
            call("count", "helper", "w.cpp", "L3"),
            call("reset", "count", "w.cpp", "L4"),
            call("run", "work", "Svc.java", "L4"),
        ],
    );
    for name in ["helper", "Widget.count", "Svc.work"] {
        let r = go(&d, &["callers", name]);
        assert!(r.stdout.contains("rg agrees"), "{name}: {}", r.stdout);
    }
    // a real miss in a header body still shows, and `return f(...)` is not a declaration
    d.write(
        "w.hpp",
        "int helper(int x);\ninline int g() { return helper(2); }\n",
    );
    let r = go(&d, &["callers", "helper"]);
    assert!(misses(&r).contains("w.hpp:2"), "{}", r.stdout);
    assert!(!misses(&r).contains("w.hpp:1"), "{}", r.stdout);
}

#[test]
fn a_markdown_heading_is_not_an_owner() {
    // Round 2, finding 4.
    let d = project(
        &[("app.py", "class Widget:\n    def run(self):\n        pass\n"), ("README.md", "# Widget\n\n## run\n")],
        &[
            node("widget", "Widget", "app.py", "L1"),
            node("run", ".run()", "app.py", "L2"),
            r#"{"id":"h1","label":"Widget","file_type":"heading","source_file":"README.md","source_location":"L1"}"#.to_string(),
            r#"{"id":"h2","label":"run","file_type":"heading","source_file":"README.md","source_location":"L3"}"#.to_string(),
        ],
        &[
            rel("widget", "run", "method", "app.py", "L2"),
            rel("h1", "h2", "contains", "README.md", "L3"),
        ],
    );
    let r = go(&d, &["def", "Widget.run"]);
    assert_eq!(r.stdout.lines().count(), 1, "{}", r.stdout);
    assert!(r.stdout.starts_with("app.py:2"), "{}", r.stdout);
}

/// #563: no `agrees` for a value nothing calls, and a bare Go builtin is no missed method call.
#[test]
fn callers_cross_check_noise() {
    if !common::rg_usable("callers_cross_check_noise") {
        return;
    }
    let d = project(
        &[(
            "m.go",
            "package m\n\nconst Limit = 1\n\nfunc (s *S) len() int { return 0 }\n\nfunc f(x []int) int { return len(x) }\nfunc g(s *S) int { return s.len() }\ntype W struct{}\nfunc (c *C) delete(k int) {}\nfunc h(c *C) {\n\tc.store().\n\t\tdelete(1)\n}\n",
        )],
        &[
            node("limit", "Limit", "m.go", "L3"),
            node("len", "S.len()", "m.go", "L5"),
            node("w", "W", "m.go", "L9"),
            node("delete", "C.delete()", "m.go", "L10"),
        ],
        &[],
    );
    let r = go(&d, &["callers", "Limit"]);
    assert!(!r.stdout.contains("agrees"), "{}", r.stdout);
    let r = go(&d, &["callers", "S.len"]);
    assert!(r.stdout.contains("m.go:8"), "{}", r.stdout);
    assert!(!r.stdout.contains("m.go:7"), "{}", r.stdout);
    // a type that nothing calls still agrees
    let r = go(&d, &["callers", "W"]);
    assert!(r.stdout.contains("agrees"), "{}", r.stdout);
    // the dot on the line above makes a builtin's name a method call
    let r = go(&d, &["callers", "C.delete"]);
    assert!(r.stdout.contains("m.go:13"), "{}", r.stdout);
}

#[test]
fn an_annotated_class_nothing_calls_is_still_agreed_with() {
    if !common::rg_usable("an_annotated_class_nothing_calls_is_still_agreed_with") {
        return;
    }
    let d = project(
        &[(
            "Widget.java",
            "@Service\npublic class Widget {\n  int a;\n}\n",
        )],
        &[node("widget", "Widget", "Widget.java", "L1")],
        &[],
    );
    let r = go(&d, &["callers", "Widget"]);
    assert!(r.stdout.contains("rg agrees"), "{}", r.stdout);
}
