//! D-424 (#487): upstream's `context` on a `references` edge, read off the syntax around the
//! type name. One pass over each parsed tree notes every name in a typed position; a type
//! reference then takes the context of its name on its line.

use std::cell::RefCell;
use std::collections::HashMap;

use arborist::Node;

use super::builder::{line, node_text};
use super::extract::TypeRef;
use crate::model::Loc;

type Names = HashMap<(Loc, String), &'static str>;

thread_local! {
    static NAMES: RefCell<Names> = RefCell::default();
}

/// Notes the typed names of one tree. A later name of a line wins, as upstream keeps the last
/// context of an edge.
pub(super) fn note(root: Node<'_>, src: &[u8]) {
    // The enclosing nodes: where each ends and the context it gives.
    let mut stack: Vec<(u32, &'static str, &'static str)> = Vec::new();
    // The byte ranges that hold a function's return type.
    let mut returns: Vec<(u32, u32)> = Vec::new();
    root.preorder(|n| {
        while stack.last().is_some_and(|&(end, ..)| n.start_byte() >= end) {
            stack.pop();
        }
        let kind = n.kind();
        let (mut ctx, parent) = stack.last().map_or(("", ""), |s| (s.1, s.2));
        if matches!(
            kind,
            "block" | "body" | "compound_statement" | "statement_block" | "class_body"
        ) || kind.ends_with("declaration_list")
        {
            ctx = "";
        } else if kind.contains("type_argument")
            // Python spells the arguments of `list[X]` as a type parameter
            || (kind == "type_parameter" && parent == "generic_type")
        {
            ctx = "generic_arg";
        } else if returns.contains(&(n.start_byte(), n.end_byte())) {
            ctx = "return_type";
        } else if matches!(ctx, "" | "field")
            && kind.contains("parameter")
            && !kind.contains("type_parameter")
        {
            ctx = "parameter_type";
        } else if ctx.is_empty()
            && (kind.contains("field_declaration")
                || kind.contains("field_definition")
                || kind.contains("property"))
        {
            ctx = "field";
        }
        if kind.contains("function") || kind.contains("method") {
            for field in ["return_type", "result", "returns", "type"] {
                if let Some(t) = n.child_by_field_name(field) {
                    returns.push((t.start_byte(), t.end_byte()));
                }
            }
        }
        stack.push((n.end_byte(), ctx, kind));
        if !ctx.is_empty() && n.child_count() == 0 && kind.ends_with("identifier") {
            let name = node_text(n, src).into_owned();
            NAMES.with_borrow_mut(|m| m.insert((line(n), name), ctx));
        }
        true
    });
}

/// Gives each `references` of one file its context, and forgets the names noted so far.
pub(super) fn apply(refs: &mut [TypeRef]) {
    let names = NAMES.take();
    for t in refs.iter_mut().filter(|t| t.relation == "references") {
        let last = t.name.rsplit(['.', ':']).next().unwrap_or(&t.name);
        if let Some(ctx) = names.get(&(t.loc, last.to_string())) {
            t.context = (*ctx).to_string();
        }
    }
}
