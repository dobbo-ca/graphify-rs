//! graphify-rs-a9n.15: types a JS/TS member-call receiver bound by `new T()`.
//!
//! Upstream (`extractors/engine.py:6467-6478`) keeps one file-wide `name -> T` table (one class per
//! name, the last binding in source order), so a shadowed name, or two functions that bind one
//! name to different classes, all get that class. This table has one entry per scope: a function, the file, and
//! each block that holds `let`/`const` (`var` goes to its function). A name bound twice to
//! different things in a scope types nothing; so does a parameter, a catch or loop variable, and
//! a name assigned anywhere after its declaration.

use std::collections::{HashMap, HashSet};

use gositter::Node;

use super::builder::{bind_type, node_text};

/// Scope key: the byte span of the function, block or file.
type Span = (u32, u32);

#[derive(Default)]
pub(super) struct JsNews {
    scopes: HashMap<Span, HashMap<String, String>>,
    /// Names assigned after their declaration (`x = ...`, `x++`, `for (x of ...)`).
    assigned: HashSet<String>,
}

fn is_function(kind: &str) -> bool {
    matches!(
        kind,
        "function_declaration"
            | "generator_function_declaration"
            | "function_expression"
            | "function"
            | "generator_function"
            | "arrow_function"
            | "method_definition"
            | "program"
    )
}

/// A node that holds `let`/`const` declarations of its own.
fn is_block(kind: &str) -> bool {
    matches!(
        kind,
        "statement_block"
            | "for_statement"
            | "for_in_statement"
            | "switch_body"
            | "class_static_block"
            | "class"
    )
}

fn span(n: Node<'_>) -> Span {
    (n.start_byte(), n.end_byte())
}

/// Every name a binding or assignment pattern holds. A property or element target
/// (`app.x = 1`, `a[0] = 1`) names no variable, so the walk stops at it.
fn pattern_names(n: Node<'_>, src: &[u8], out: &mut Vec<String>) {
    match n.kind() {
        "member_expression" | "subscript_expression" => return,
        "identifier" | "shorthand_property_identifier_pattern" => {
            out.push(node_text(n, src).into_owned());
        }
        _ => {}
    }
    for i in 0..n.child_count() {
        if let Some(c) = n.child(i) {
            pattern_names(c, src, out);
        }
    }
}

impl JsNews {
    pub(super) fn build(root: Node<'_>, src: &[u8]) -> JsNews {
        let mut t = JsNews::default();
        t.visit(root, span(root), span(root), src);
        t
    }

    fn clear(&mut self, scope: Span, name: &str) {
        bind_type(self.scopes.entry(scope).or_default(), name, "");
    }

    /// `scope` takes `let`/`const`, `func` takes `var`, parameters and function names.
    fn visit(&mut self, n: Node<'_>, mut scope: Span, mut func: Span, src: &[u8]) {
        let kind = n.kind();
        let outer = scope;
        if is_function(kind) && kind != "program" {
            scope = span(n);
            func = scope;
            let mut names = Vec::new();
            for f in ["parameters", "parameter"] {
                if let Some(p) = n.child_by_field_name(f) {
                    pattern_names(p, src, &mut names);
                }
            }
            for nm in names {
                self.clear(scope, &nm);
            }
        } else if is_block(kind) {
            scope = span(n);
            // A `var` in a static block stays in the block.
            if kind == "class_static_block" {
                func = scope;
            }
        }
        // A function or class expression's own name is bound inside it.
        if matches!(kind, "function_expression" | "generator_function" | "class")
            && let Some(nm) = n.child_by_field_name("name")
        {
            let nm = node_text(nm, src).into_owned();
            self.clear(scope, &nm);
        }
        match kind {
            "variable_declarator" => {
                // `var` hoists to the function; `let` and `const` stay in their block.
                let is_var = n
                    .parent()
                    .is_some_and(|p| p.kind() == "variable_declaration");
                let at = if is_var { func } else { scope };
                self.declarator(n, at, src);
            }
            "assignment_expression" | "augmented_assignment_expression" | "update_expression" => {
                let mut names = Vec::new();
                for f in ["left", "argument"] {
                    if let Some(l) = n.child_by_field_name(f) {
                        pattern_names(l, src, &mut names);
                    }
                }
                self.assigned.extend(names);
            }
            "for_in_statement" => {
                let mut names = Vec::new();
                if let Some(l) = n.child_by_field_name("left") {
                    pattern_names(l, src, &mut names);
                }
                if let Some(k) = n.child_by_field_name("kind") {
                    // `for (const x of xs)`: a new binding in the loop's scope; `var` binds
                    // in the function.
                    let at = if node_text(k, src) == "var" {
                        func
                    } else {
                        scope
                    };
                    for x in names {
                        self.clear(at, &x);
                    }
                } else {
                    // `for (x of xs)`: assigns an outer variable.
                    self.assigned.extend(names);
                }
            }
            "catch_clause" => {
                let mut names = Vec::new();
                if let Some(l) = n.child_by_field_name("parameter") {
                    pattern_names(l, src, &mut names);
                }
                // The catch body is its own block, so bind the parameter to it.
                let body = n.child_by_field_name("body").map_or(scope, span);
                for x in names {
                    self.clear(body, &x);
                }
            }
            // Declarations that bind a name in the enclosing scope. A `namespace a.b` binds `a`;
            // a `namespace "m"` binds no name.
            "function_declaration"
            | "generator_function_declaration"
            | "class_declaration"
            | "abstract_class_declaration"
            | "enum_declaration"
            | "internal_module"
            | "module"
            | "import_alias" => {
                let nm = n
                    .child_by_field_name("name")
                    .or_else(|| n.named_child(0))
                    .map(|c| {
                        if c.kind() == "nested_identifier" {
                            c.named_child(0).unwrap_or(c)
                        } else {
                            c
                        }
                    })
                    .filter(|c| matches!(c.kind(), "identifier" | "type_identifier"));
                if let Some(nm) = nm {
                    let nm = node_text(nm, src).into_owned();
                    self.clear(outer, &nm);
                }
            }
            _ => {}
        }
        for i in 0..n.child_count() {
            if let Some(c) = n.child(i) {
                self.visit(c, scope, func, src);
            }
        }
    }

    fn declarator(&mut self, n: Node<'_>, at: Span, src: &[u8]) {
        let Some(nm) = n.child_by_field_name("name") else {
            return;
        };
        if nm.kind() != "identifier" {
            let mut names = Vec::new();
            pattern_names(nm, src, &mut names);
            for x in names {
                self.clear(at, &x);
            }
            return;
        }
        // A class name, or "=name" for `const h = name` (an alias of a function).
        let value = n.child_by_field_name("value");
        let typ = value
            .filter(|v| v.kind() == "new_expression")
            .and_then(|v| v.child_by_field_name("constructor"))
            .filter(|c| c.kind() == "identifier")
            .map(|c| node_text(c, src).into_owned())
            .unwrap_or_default();
        let nm = node_text(nm, src).into_owned();
        bind_type(self.scopes.entry(at).or_default(), &nm, &typ);
    }

    /// The class `name` holds at `call`, or `None` when the innermost scope that binds it does
    /// not bind it to exactly one class.
    pub(super) fn type_of(&self, call: Node<'_>, name: &str) -> Option<&str> {
        if self.assigned.contains(name) {
            return None;
        }
        let mut p = call.parent();
        while let Some(x) = p {
            if (is_function(x.kind()) || is_block(x.kind()))
                && let Some(t) = self.scopes.get(&span(x)).and_then(|m| m.get(name))
            {
                return Some(t.as_str()).filter(|t| !t.is_empty());
            }
            p = x.parent();
        }
        None
    }

    /// Whether a function or block around `call` binds `name` itself (a parameter, a local, a
    /// catch or loop variable): then `name` is not the module-level one.
    pub(super) fn shadows(&self, call: Node<'_>, name: &str) -> bool {
        let mut p = call.parent();
        while let Some(x) = p {
            if x.kind() != "program"
                && (is_function(x.kind()) || is_block(x.kind()))
                && self
                    .scopes
                    .get(&span(x))
                    .is_some_and(|m| m.contains_key(name))
            {
                return true;
            }
            p = x.parent();
        }
        false
    }
}
