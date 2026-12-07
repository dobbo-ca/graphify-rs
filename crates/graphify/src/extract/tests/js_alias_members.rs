//! graphify-rs-0gc.87 (upstream #5455, #5525, #5689) and graphify-rs-0gc.89 (#5217, #5241).
//!
//! - A named object type alias (`type P = { read(): number }`, also unqualified `Readonly<{..}>`)
//!   owns its direct method signatures and function-typed properties as `P.read()` nodes, as an
//!   interface owns its signatures (D-138). Nested members, other type expressions and a
//!   `Readonly` that is shadowed are left alone.
//! - A generic type parameter is no type reference (`class Box<Item>` does not reference an
//!   imported `Item`).
//! - Not ported: the `indirect_call` tests of #5217/#5241 assert an `indirect_call` edge for a
//!   callback passed by name; graphify-go has no such relation, so no edge of any relation may
//!   reach a name that a parameter or a captured binding shadows.

use crate::extract::tests::util::{extract_all, extract_bytes};

/// `(owner label, member label)` of every `contains` edge to a `.m()`-style signature node.
fn members(src: &str) -> Vec<(String, String)> {
    let r = extract_bytes("src/ports.ts", src.as_bytes());
    let label = |id: &str| {
        r.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.clone())
    };
    let mut out: Vec<(String, String)> = r
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "contains")
        .map(|e| (label(&e.source), label(&e.target)))
        .filter(|(s, t)| s != "ports.ts" && t.ends_with("()"))
        .collect();
    out.sort();
    out
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

#[test]
fn object_alias_keeps_direct_method_signatures() {
    let got = members(
        "interface InterfacePort { read(): number }\n\
         type AliasPort = {\n\
           read(): number;\n\
           inner: { nested(): number };\n\
         };\n\
         type ReadonlyPort = Readonly</* member contract */ {\n\
           write(): number;\n\
         }>;\n",
    );
    assert_eq!(
        got,
        vec![
            pair("AliasPort", "AliasPort.read()"),
            pair("InterfacePort", "InterfacePort.read()"),
            pair("ReadonlyPort", "ReadonlyPort.write()"),
        ]
    );
}

#[test]
fn object_alias_keeps_direct_callable_properties() {
    let got = members(
        "interface InterfacePort { callback: () => number }\n\
         type AliasPort = {\n\
           read: () => number;\n\
           readonly maybeRead?: (/* annotated */ () => number);\n\
           name: string;\n\
           inner: { nested: () => number };\n\
           fallback: (() => number) | undefined;\n\
         };\n\
         type ReadonlyPort = Readonly<{\n\
           again: () => number;\n\
         }>;\n",
    );
    assert_eq!(
        got,
        vec![
            pair("AliasPort", "AliasPort.maybeRead()"),
            pair("AliasPort", "AliasPort.read()"),
            pair("ReadonlyPort", "ReadonlyPort.again()"),
        ]
    );
}

#[test]
fn generic_and_nested_members_are_not_alias_methods() {
    let got = members(
        "type Box<T> = { inner: T };\n\
         type BoxedPort = Box<{ boxed(): number }>;\n\
         type QualifiedPort = Custom.Readonly<{ qualified(): number }>;\n\
         type NestedPort = { inner: Readonly<{ nested(): number }> };\n",
    );
    assert!(got.is_empty(), "{got:?}");
}

#[test]
fn shadowed_readonly_exposes_no_methods() {
    for decl in [
        "type Readonly<T> = { inner: T };",
        "import type { Wrapper as Readonly } from './wrapper';",
    ] {
        let got = members(&format!(
            "{decl}\n\
             type WrappedPort = Readonly<{{ wrapped(): number }}>;\n\
             type DirectPort = {{ direct(): number }};\n"
        ));
        assert_eq!(
            got,
            vec![pair("DirectPort", "DirectPort.direct()")],
            "{decl}"
        );
    }
}

#[test]
fn unrelated_type_parameter_does_not_hide_readonly() {
    let got = members(
        "function identity<Readonly>(item: Readonly): Readonly { return item; }\n\
         type WrappedPort = Readonly<{ read(): number }>;\n\
         type GenericPort<Readonly> = Readonly<{ hidden(): number }>;\n",
    );
    assert_eq!(got, vec![pair("WrappedPort", "WrappedPort.read()")]);
}

#[test]
fn readonly_declaration_only_shadows_its_lexical_scope() {
    let got = members(
        "namespace Local {\n\
           type Shadowed = Readonly<{ hidden(): number }>;\n\
           type Readonly<T> = { inner: T };\n\
         }\n\
         namespace Local { type Reopened = Readonly<{ write(): number }>; }\n\
         namespace Other { type Visible = Readonly<{ read(): number }>; }\n\
         type Outside = Readonly<{ open(): number }>;\n",
    );
    assert_eq!(
        got,
        vec![
            pair("Outside", "Outside.open()"),
            pair("Reopened", "Reopened.write()"),
            pair("Visible", "Visible.read()"),
        ]
    );
}

#[test]
fn ambient_import_only_shadows_its_own_module_body() {
    let got = members(
        "declare module 'base' { type Readonly<T> = { inner: T }; }\n\
         declare module 'pkg' { import type { Readonly } from 'base';\n\
           type Hidden = Readonly<{ hidden(): number }>; }\n\
         declare module 'pkg' { type Visible = Readonly<{ open(): number }>; }\n",
    );
    assert_eq!(got, vec![pair("Visible", "Visible.open()")]);
}

#[test]
fn alias_methods_are_no_name_based_call_targets() {
    let edges = extract_all(&[(
        "src/ports.ts",
        "export type AliasPort = { read(): number };\n\
         function useBare() { return read(); }\n",
    )]);
    assert!(
        !edges
            .iter()
            .any(|(_, r, t)| r == "calls" && t.contains("read")),
        "{edges:?}"
    );
}

#[test]
fn alias_methods_do_not_supply_a_base_class() {
    let edges = extract_all(&[(
        "src/ports.ts",
        "export type AliasPort = { Base(): number };\n\
         class Derived extends Base {}\n",
    )]);
    assert!(
        !edges
            .iter()
            .any(|(s, r, _)| s == "Derived" && r == "inherits"),
        "{edges:?}"
    );
}

const MODELS: &str = "export class Item {}\nexport class Result {}\nexport class Base {}\n";
const GEN: &str = "import { Item, Result, Base } from './models';\n\
\n\
export interface Repo<Item extends Base> {\n\
  fetch(x: Item): Result;\n\
}\n\
\n\
export class Container<Item> {\n\
  item!: Item;\n\
  list!: Array<Item>;\n\
  results!: Array<Result>;\n\
  map<Result>(fn: (x: Item) => Result): Result {\n\
    throw new Error('unimplemented');\n\
  }\n\
}\n\
\n\
export class Concrete {\n\
  item!: Item;\n\
  get(x: Item): Result {\n\
    throw new Error('unimplemented');\n\
  }\n\
}\n";

fn refs(from: &str, to: &str) -> bool {
    extract_all(&[("models.ts", MODELS), ("gen.ts", GEN)])
        .iter()
        .any(|(s, r, t)| s == from && r == "references" && t == to)
}

#[test]
fn generic_type_parameters_are_no_type_references() {
    assert!(!refs("Container", "Item"));
    assert!(!refs("Container.map()", "Item"));
    assert!(!refs("Container.map()", "Result"));
    assert!(!refs("Repo.fetch()", "Item"));
    // A name no type parameter binds still references.
    assert!(refs("Repo.fetch()", "Result"));
    assert!(refs("Container", "Result"));
    assert!(refs("Concrete", "Item"));
    assert!(refs("Concrete.get()", "Item"));
    assert!(refs("Concrete.get()", "Result"));
}

/// #5217/#5241: the target `value` is a corpus function; a parameter or captured binding named
/// `value` passed on as an argument is no reference to it.
fn reaches_value(a_js: &str) -> bool {
    extract_all(&[
        ("a.js", a_js),
        ("b.js", "function value(x) { return x; }\n"),
    ])
    .iter()
    .any(|(s, _, t)| s != "b.js" && t == "value()")
}

#[test]
fn shadowed_or_captured_names_reach_no_corpus_function() {
    for src in [
        "items.forEach(function (value) {\n  s.on(value);\n});\n",
        "items.forEach(function (value) {\n  emit(value);\n});\n",
        "m.c(function (s) {\n  items.forEach(function (value) {\n    s.on(value);\n  });\n});\n",
        "items.forEach((value) => emit(value));\nitems.map(value => emit(value));\n",
        "m.c(function ($scope, confirm) {\n  $scope.remove = function (value) {\n    confirm({ buttons: { ok: { action: function () { del(value); } } } });\n  };\n});\n",
        "m.c(function () {\n  const value = 1;\n  setTimeout(function () { show(value); });\n});\n",
        "m.c(function (xs) {\n  for (const value of xs) { setTimeout(function () { show(value); }); }\n});\n",
        "m.c(function () {\n  try { run(); } catch (value) { setTimeout(function () { show(value); }); }\n});\n",
        "m.service('s', function () {\n  this.d = function (value) { emit(value); };\n});\n",
        "m.service('s', function () {\n  this.e = function (value) { this.on(value); };\n});\n",
        "m.service('s', function () {\n  var svc = this;\n  this.f = function (value) { return svc.pick(value); };\n});\n",
        "m.controller('c', function ($scope) {\n  $scope.g = function (value) { emit(value); };\n});\n",
        "function Svc() {\n  this.d = function (value) { emit(value); };\n}\n",
        "m.service('s', function (value) {\n  this.d = function () { emit(value); };\n});\n",
        "m.service('s', function () {\n  var api = {};\n  api.d = function (value) { emit(value); };\n  return api;\n});\n",
        "m.service('s', function () {\n  this.d = (value) => { emit(value); };\n});\n",
    ] {
        assert!(!reaches_value(src), "{src}");
    }
}
