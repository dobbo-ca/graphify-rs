//! graphify-rs-a9n.15: types a JS/TS member-call receiver bound by `new T()`.
//!
//! Upstream (`extractors/engine.py:6467-6478`) keeps one file-wide `name -> T` table where the
//! first binding wins, so a shadowed, reassigned or clashing name gets the wrong class. This
//! table is per scope, a name bound twice to different things types nothing, and a name that
//! is ever assigned, a parameter, a catch or loop variable types nothing in its scope.

use std::collections::{HashMap, HashSet};

use gositter::Node;

use super::builder::{bind_type, node_text};

/// Scope key: the byte span of the function (or the file).
type Span = (u32, u32);

#[derive(Default)]
pub(super) struct JsNews {
    scopes: HashMap<Span, HashMap<String, String>>,
    /// Names assigned after their declaration (`x = ...`, `x++`, `for (x of ...)`).
    assigned: HashSet<String>,
}

fn is_scope(kind: &str) -> bool {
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

fn span(n: Node<'_>) -> Span {
    (n.start_byte(), n.end_byte())
}

/// Every identifier a binding pattern names (over-collects defaults; that only clears more).
fn pattern_names(n: Node<'_>, src: &[u8], out: &mut Vec<String>) {
    if matches!(
        n.kind(),
        "identifier" | "shorthand_property_identifier_pattern"
    ) {
        out.push(node_text(n, src).into_owned());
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
        t.visit(root, span(root), src);
        t
    }

    fn clear(&mut self, scope: Span, name: &str) {
        bind_type(self.scopes.entry(scope).or_default(), name, "");
    }

    fn visit(&mut self, n: Node<'_>, mut scope: Span, src: &[u8]) {
        let kind = n.kind();
        if is_scope(kind) && kind != "program" {
            scope = span(n);
            let mut names = Vec::new();
            for f in ["parameters", "parameter"] {
                if let Some(p) = n.child_by_field_name(f) {
                    pattern_names(p, src, &mut names);
                }
            }
            for nm in names {
                self.clear(scope, &nm);
            }
        }
        match kind {
            "variable_declarator" => {
                let name = n.child_by_field_name("name");
                let new_ty = n
                    .child_by_field_name("value")
                    .filter(|v| v.kind() == "new_expression")
                    .and_then(|v| v.child_by_field_name("constructor"))
                    .filter(|c| c.kind() == "identifier")
                    .map(|c| node_text(c, src).into_owned());
                if let Some(nm) = name {
                    if nm.kind() == "identifier" {
                        let nm = node_text(nm, src).into_owned();
                        let typ = new_ty.unwrap_or_default();
                        bind_type(self.scopes.entry(scope).or_default(), &nm, &typ);
                    } else {
                        let mut names = Vec::new();
                        pattern_names(nm, src, &mut names);
                        for x in names {
                            self.clear(scope, &x);
                        }
                    }
                }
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
            "for_in_statement" | "catch_clause" => {
                let mut names = Vec::new();
                for f in ["left", "parameter"] {
                    if let Some(l) = n.child_by_field_name(f) {
                        pattern_names(l, src, &mut names);
                    }
                }
                for x in names {
                    self.clear(scope, &x);
                }
            }
            "function_declaration" | "generator_function_declaration" | "class_declaration" => {
                if let Some(nm) = n.child_by_field_name("name") {
                    // The name lives in the enclosing scope, not the function's own.
                    let nm = node_text(nm, src).into_owned();
                    self.clear(self.outer_of(n, scope), &nm);
                }
            }
            _ => {}
        }
        for i in 0..n.child_count() {
            if let Some(c) = n.child(i) {
                self.visit(c, scope, src);
            }
        }
    }

    /// The scope a declaration's name belongs to: its parent's, not its own.
    fn outer_of(&self, n: Node<'_>, own: Span) -> Span {
        let mut p = n.parent();
        while let Some(x) = p {
            if is_scope(x.kind()) {
                return span(x);
            }
            p = x.parent();
        }
        own
    }

    /// The class `name` holds at `call`, or `None` when no scope binds it to exactly one class.
    pub(super) fn type_of(&self, call: Node<'_>, name: &str) -> Option<&str> {
        if self.assigned.contains(name) {
            return None;
        }
        let mut p = call.parent();
        while let Some(x) = p {
            if is_scope(x.kind())
                && let Some(t) = self.scopes.get(&span(x)).and_then(|m| m.get(name))
            {
                return Some(t.as_str()).filter(|t| !t.is_empty());
            }
            p = x.parent();
        }
        None
    }
}
