//! Upstream `extractors/r.py`, on the whole pipeline.

use crate::extract::{file_from_bytes, resolve};
use crate::model::Extraction;

fn run(files: &[(&str, &str)]) -> Extraction {
    let results: Vec<_> = files
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(f, _)| f.to_string()).collect();
    resolve(&results, &names, 1)
}

/// `source relation target` by label, with ` [context]` on a sourced call.
fn edges(x: &Extraction) -> Vec<String> {
    let label = |id: &str| {
        x.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or_else(|| format!("?{id}"), |n| n.label.to_string())
    };
    let mut out: Vec<String> = x
        .edges
        .iter()
        .map(|e| {
            let mut s = format!(
                "{} {} {}",
                label(&e.source),
                e.relation.as_str(),
                label(&e.target)
            );
            if e.context == "sourced_call" {
                s += " [sourced_call]";
            }
            s
        })
        .collect();
    out.sort();
    out
}

const UTILS: &str = r#"helper <- function(x) x
Base <- R6Class("Base")
"#;

const MAIN: &str = r#"library(dplyr)
require("stats")
source("utils.R")
source("missing.R")
limit <- 10
function(x) x -> right
`%||%` <- function(a, b) a
Person <- R6::R6Class("Person", inherit = Base,
  public = list(
    greet = function() { self$name(); helper(1); dplyr::filter(1) },
    name = function() print(1)
  ))
methods::setClass("P4", contains = "Person")
setGeneric("area", function(shape) standardGeneric("area"))
setMethod("show", "P4", function(object) area(object))
outer <- function() {
  inner <- function() right(1)
  inner()
  outer()
}
"#;

#[test]
fn r_extracts_classes_functions_imports_and_sourced_calls() {
    let x = run(&[("R/main.r", MAIN), ("R/utils.R", UTILS)]);
    assert_eq!(
        edges(&x),
        [
            "P4 inherits Person",
            "P4 method show()",
            "Person inherits Base",
            "Person method greet()",
            "Person method name()",
            "greet() calls dplyr::filter()",
            "greet() calls helper() [sourced_call]",
            "greet() calls name()",
            "inner() calls right()",
            "main.r contains P4",
            "main.r contains Person",
            "main.r contains `%||%`()",
            "main.r contains area()",
            "main.r contains limit",
            "main.r contains outer()",
            "main.r contains right()",
            "main.r imports dplyr",
            "main.r imports stats",
            "main.r imports_from utils.R",
            "outer() calls inner()",
            "outer() contains inner()",
            "show() calls area()",
            "utils.R contains Base",
            "utils.R contains helper()",
        ]
    );
}

#[test]
fn r_script_by_shebang_and_a_base_of_no_file() {
    let x = run(&[(
        "bin/tool",
        "#!/usr/bin/env Rscript\nsetClass(\"A\", contains = \"Nowhere\")\n",
    )]);
    assert_eq!(edges(&x), ["A inherits Nowhere", "tool contains A"]);
}

#[test]
fn r_superclass_of_another_file_is_that_class() {
    let child = "Kid <- R6Class(\"Kid\", inherit = Base)\n";
    let x = run(&[("kid.R", child), ("utils.R", UTILS)]);
    let base = x.nodes.iter().filter(|n| n.label == "Base").count();
    let inherits = x.edges.iter().find(|e| e.relation.as_str() == "inherits");
    assert_eq!(base, 1);
    assert_eq!(
        inherits.map(|e| e.target.as_str()),
        Some("utils_r_class_base")
    );
}

#[test]
fn r_binds_no_call_without_source() {
    let x = run(&[("a.R", "f <- function() helper()\n"), ("b.R", UTILS)]);
    assert!(
        !edges(&x).iter().any(|e| e.contains(" calls ")),
        "{:#?}",
        edges(&x)
    );
}

/// A class that its own method declares again must not make a cycle of scopes.
#[test]
fn r_class_declared_in_its_own_method() {
    let source =
        "A <- R6Class(\"A\", public = list(m = function() { B <- R6Class(\"A\"); gone() }))\n";
    let x = run(&[("a.R", source)]);
    assert!(!edges(&x).iter().any(|e| e.contains(" calls ")));
}

/// A node that was a variable first is no callable, and a call through `source()` skips it.
#[test]
fn r_sourced_call_of_a_name_that_is_a_variable() {
    let lib = "dup <- 1\ndup <- function() 2\n";
    let x = run(&[
        ("m.R", "source('u.R')\nf <- function() dup()\n"),
        ("u.R", lib),
    ]);
    assert!(!edges(&x).iter().any(|e| e.contains(" calls ")));
}

/// The stubs of `ff` and `Ff` have one id, and `V <- setClass(..)` makes a variable `V`.
#[test]
fn r_superclass_by_its_exact_name() {
    let source = "setClass('Ff', contains = 'ff')\nff <- function() 1\n\
                  V <- setClass('V')\nsetClass('W', contains = 'V')\n";
    let x = run(&[("m.R", source)]);
    let got = edges(&x);
    assert!(got.contains(&"Ff inherits ff".to_string()), "{got:#?}");
    let w =
        (x.edges.iter()).find(|e| e.source == "m_r_class_w" && e.relation.as_str() == "inherits");
    assert_eq!(w.map(|e| e.target.as_str()), Some("m_r_v"));
}

/// Without an extension the calls bind through `source()` all the same, and by no other way.
#[test]
fn r_script_by_shebang_binds_only_sourced_calls() {
    let tool = "#!/usr/bin/env Rscript\nsource('u.R')\nsource('none.R')\n\
                f <- function() { helper(1); lone() }\n";
    let x = run(&[
        ("tool", tool),
        ("u.R", UTILS),
        ("v.R", "lone <- function() 1\n"),
    ]);
    let got = edges(&x);
    let calls: Vec<_> = got.iter().filter(|e| e.contains(" calls ")).collect();
    assert_eq!(calls, ["f() calls helper() [sourced_call]"]);
    assert!(got.contains(&"tool imports_from u.R".to_string()));
    assert!(!x.nodes.iter().any(|n| n.label.contains("none")));
}

/// As upstream: `pkg:::R6Class`, `base::list` and `self$"m"` are not read, and a class declared in
/// a method is known to the arguments after it.
#[test]
fn r_forms_upstream_does_not_read() {
    let source = "A <- R6:::R6Class('A', public = list(m = function() 1))\n\
                  B <- R6Class('B', public = base::list(m = function() 1))\n\
                  C <- R6Class('C', public = list(\"q\" = function() 1, r = function() self$\"q\"()))\n";
    let got = edges(&run(&[("m.R", source)]));
    assert!(
        !got.iter()
            .any(|e| e.starts_with("A ") || e.starts_with("B "))
    );
    assert!(!got.iter().any(|e| e.contains(" calls ")), "{got:#?}");
    let late = "A <- R6Class('A', public = list(m = function() { setClass('L') }), inherit = L)\n";
    let x = run(&[("a.R", late), ("b.R", "setClass('L')\n")]);
    let to = x.edges.iter().find(|e| e.relation.as_str() == "inherits");
    assert_eq!(to.map(|e| e.target.as_str()), Some("a_r_class_l"));
}

/// Each `r"(` without an end would be read to the end of the file, and each scope is in the ids of
/// those inside it.
#[test]
fn r_large_files_take_linear_time() {
    let open = "r\"---(".repeat(50_000) + "\nf <- function() 1\n";
    file_from_bytes("a.R", open.as_bytes());
    let deep = "a <- function() if (b) ".repeat(50_000) + "1\n";
    let nodes = file_from_bytes("b.R", deep.as_bytes()).nodes.len();
    assert!((50..200).contains(&nodes), "{nodes}");
    // `for` starts no raw string, and an escape stays one.
    let x = run(&[(
        "c.R",
        "g <- function() { for\"(\"; '\\r\"('; helper() }\nhelper <- function() r\"(a)\"\n",
    )]);
    assert!(edges(&x).contains(&"c.R contains helper()".to_string()));
}
