//! Upstream `tests/test_commonlisp.py` and friends (0.9.133).

use std::collections::HashMap;

use crate::extract::{file_from_bytes, resolve};

fn run(files: &[(&str, &str)]) -> (Vec<String>, Vec<(String, String, String)>) {
    let results: Vec<_> = (files.iter())
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(f, _)| (*f).to_string()).collect();
    let out = resolve(&results, &names, 1);
    // A node with a file is named `file/label`, so a stub is the bare label.
    let labels: HashMap<&str, String> = (out.nodes.iter())
        .map(|n| {
            let file = n.source_file.as_str();
            let label = match file.is_empty() {
                true => n.label.to_string(),
                false => format!("{file}/{}", n.label),
            };
            (n.id.as_str(), label)
        })
        .collect();
    let name = |id: &str| labels.get(id).cloned().unwrap_or_else(|| format!("?{id}"));
    let edges = (out.edges.iter())
        .map(|e| {
            let (s, t) = (name(&e.source), name(&e.target));
            (e.relation.as_str().to_string(), s, t)
        })
        .collect();
    (labels.into_values().collect(), edges)
}

#[track_caller]
fn has(edges: &[(String, String, String)], relation: &str, s: &str, t: &str) {
    let found = edges
        .iter()
        .any(|e| e.0 == relation && e.1 == s && e.2 == t);
    assert!(found, "{relation} {s} {t}: {edges:#?}");
}

const SRC: &str = r#"(defpackage :app
  (:use #:cl :utils))
(in-package :app)

(defclass dog (animal mixin) ((name :initarg :name)))
(defclass animal () ())

(defgeneric speak (x))
(defmethod speak ((d dog))
  "Make a noise."
  (bark d))
(defun bark (d) (upi= d) (format t "woof"))
(DEFUN upi= (a) (bark a))
(defmacro with-dog (&body body) `(progn ,@body))
(defstruct (point :conc-name) x y)
(defvar *name* "not a docstring")
(definline twice (x) "Doubles." (bark x))
(eval-when (:load-toplevel)
  #+sbcl
  (defun inner () (twice 1)))
(require :alexandria)
(deftest not-a-definition () (bark 1))
"#;

#[test]
fn commonlisp_definitions_imports_and_calls() {
    let (nodes, edges) = run(&[("app.lisp", SRC)]);
    for l in [
        "app.lisp/app",
        "app.lisp/speak (generic)",
        "app.lisp/upi=()",
        "app.lisp/with-dog (macro)",
        "app.lisp/point",
        "app.lisp/*name*",
        "app.lisp/twice()",
        "app.lisp/inner()",
        "app.lisp/Doubles.",
        "utils",
        "cl",
    ] {
        assert!(nodes.iter().any(|n| n == l), "{l}: {nodes:#?}");
    }
    assert!(!nodes.iter().any(|n| n.contains("not ")), "{nodes:#?}");
    has(&edges, "contains", "app.lisp/app.lisp", "app.lisp/app");
    has(&edges, "contains", "app.lisp/app", "app.lisp/dog");
    has(&edges, "imports", "app.lisp/app", "utils");
    has(&edges, "imports", "app.lisp/app.lisp", "alexandria");
    has(&edges, "inherits", "app.lisp/dog", "app.lisp/animal");
    has(&edges, "inherits", "app.lisp/dog", "mixin");
    // `speak` is one node, the generic function and its method.
    has(&edges, "method", "app.lisp/app", "app.lisp/speak (generic)");
    has(
        &edges,
        "specializes",
        "app.lisp/speak (generic)",
        "app.lisp/dog",
    );
    has(
        &edges,
        "calls",
        "app.lisp/speak (generic)",
        "app.lisp/bark()",
    );
    has(&edges, "calls", "app.lisp/bark()", "app.lisp/upi=()");
    has(&edges, "calls", "app.lisp/upi=()", "app.lisp/bark()");
    has(&edges, "calls", "app.lisp/twice()", "app.lisp/bark()");
    has(&edges, "calls", "app.lisp/inner()", "app.lisp/twice()");
}

#[test]
fn commonlisp_stubs_bind_across_files() {
    let (nodes, edges) = run(&[
        (
            "app.lisp",
            "(defpackage :app (:use :utils))\n(defclass dog (animal) ())\n",
        ),
        ("lib/utils.cl", "(defpackage :utils)\n"),
        ("lib/animal.lsp", "(defclass animal () ())\n"),
        // D-1061: another language's class of the same name is not a candidate.
        ("animal.py", "class animal:\n    pass\n"),
    ]);
    has(&edges, "imports", "app.lisp/app", "lib/utils.cl/utils");
    has(&edges, "inherits", "app.lisp/dog", "lib/animal.lsp/animal");
    for stub in ["utils", "animal"] {
        assert!(!nodes.iter().any(|n| n == stub), "{stub}: {nodes:#?}");
    }
}

#[test]
fn commonlisp_two_definitions_keep_the_stub() {
    let (_, edges) = run(&[
        ("app.asd", "(require :utils)\n(defun - (a) a)\n"),
        ("a.lisp", "(defpackage :utils)\n"),
        ("b.lisp", "(defpackage :utils)\n"),
    ]);
    has(&edges, "imports", "app.asd/app.asd", "utils");
    // D-1060
    has(&edges, "contains", "app.asd/app.asd", "app.asd/-()");
}

/// D-1060: names of punctuation only have an id each, and none is that of `blank`.
#[test]
fn commonlisp_punctuation_names_are_apart() {
    let (_, edges) = run(&[(
        "a.cl",
        "(defun - () 1)\n(defun @ () 2)\n(defun blank () 3)\n",
    )]);
    for f in ["a.cl/-()", "a.cl/@()", "a.cl/blank()"] {
        has(&edges, "contains", "a.cl/a.cl", f);
    }
}

/// The tokens `#` and `.` are the second element of the form, so `(f)` is no parameter list.
#[test]
fn commonlisp_read_time_value_is_body() {
    let src = "(defun f () 1)\n(defconst +c+ #.(f))\n(defconst +d+ (f))\n";
    let (_, edges) = run(&[("a.lisp", src)]);
    has(&edges, "calls", "a.lisp/+c+()", "a.lisp/f()");
    let d = |e: &&(_, String, _)| e.1 == "a.lisp/+d+()";
    assert_eq!(edges.iter().find(d), None);
}

/// `U` and `u` share a stub id. Each file binds by its own spelling, and a superclass in one file
/// does not keep an import in another from its function.
#[test]
fn commonlisp_each_file_binds_its_own_stub() {
    let (nodes, edges) = run(&[
        ("a.lisp", "(require :U)\n(require :f)\n"),
        ("b.lisp", "(require :u)\n(defclass c (f) ())\n"),
        ("d.lisp", "(defpackage :u)\n(defun f () 1)\n"),
    ]);
    has(&edges, "imports", "b.lisp/b.lisp", "d.lisp/u");
    has(&edges, "imports", "a.lisp/a.lisp", "u");
    has(&edges, "imports", "a.lisp/a.lisp", "d.lisp/f()");
    has(&edges, "inherits", "b.lisp/c", "f");
    assert_eq!(nodes.iter().filter(|n| !n.contains('/')).count(), 2);
}

/// Files whose paths fold to one id keep their own symbols, as upstream.
#[test]
fn commonlisp_files_of_one_id_keep_their_symbols() {
    let src = "(defclass x (y) ())\n(defclass y () ())\n(defun f () (g))\n(defun g () 1)\n";
    let (_, edges) = run(&[("a/b.lisp", src), ("a-b.lisp", src)]);
    for f in ["a/b.lisp", "a-b.lisp"] {
        has(&edges, "inherits", &format!("{f}/x"), &format!("{f}/y"));
        has(&edges, "calls", &format!("{f}/f()"), &format!("{f}/g()"));
    }
}

/// D-1062: upstream has no node for `asdf.lisp` here.
#[test]
fn commonlisp_a_file_is_not_its_package() {
    let (_, edges) = run(&[
        ("asdf.lisp", "(defun load-system () 1)\n"),
        ("a.lisp", "(require :asdf)\n"),
    ]);
    has(
        &edges,
        "contains",
        "asdf.lisp/asdf.lisp",
        "asdf.lisp/load-system()",
    );
    has(&edges, "imports", "a.lisp/a.lisp", "asdf");
}

/// D-1063: without the limit each of these takes a minute or more. Long real shapes are parsed.
#[test]
fn commonlisp_slow_files_are_not_parsed() {
    let over = |src: String| file_from_bytes("x.lisp", src.as_bytes()).over_budget;
    let n = 200_000;
    assert!(over(":".repeat(2 * n)));
    assert!(over(format!("(defun f {}", "\"".repeat(n))));
    assert!(over(format!("(loop for x in y {})", "\"a\" ".repeat(n))));
    assert!(over(format!("(loop {})", "with x = 1 ".repeat(n / 10))));
    assert!(over("#| ".repeat(n)));
    assert!(over(format!("#{}", "{".repeat(n))));
    assert!(over("#C(1 ".repeat(n)));
    assert!(over("(loop for x in y collect x)\n".repeat(n / 10)));
    assert!(!over(format!(
        "(defvar v '({}))",
        "\"a\" #\\( a::b :c ".repeat(n / 20)
    )));
    assert!(!over(
        "(defun f (x) \"d\" (loop repeat 1)) ; :\n".repeat(500)
    ));
}
