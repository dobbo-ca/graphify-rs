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
