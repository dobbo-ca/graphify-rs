//! D-424 (#487): upstream's `context` on a `references` edge, read off the syntax around the
//! type name. One pass over each parsed tree notes every name in a typed position; a type
//! reference then takes the context of its name on its line.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use arborist::Node;

use super::builder::{line, node_text};
use super::extract::TypeRef;
use crate::model::Loc;

type Names = HashMap<(Loc, String), &'static str>;

thread_local! {
    static NAMES: RefCell<Names> = RefCell::default();
}

/// An enclosing node: where it ends and the context it gives.
struct Open {
    end: u32,
    ctx: &'static str,
    kind: &'static str,
    /// Inside a function type of a typed position: the outer position names every type.
    frozen: bool,
    /// The line of the function whose signature this is in: the line its references carry.
    func: Option<Loc>,
}

/// `ctx` of the components of a primary constructor or a record: upstream writes `field`.
const COMPONENTS: &str = "components";

/// Notes the typed names of one tree. A later name of a line wins, as upstream keeps the last
/// context of an edge.
pub(super) fn note(root: Node<'_>, src: &[u8]) {
    let mut stack: Vec<Open> = Vec::new();
    // The byte ranges that hold a function's return type.
    let mut returns: HashSet<(u32, u32)> = HashSet::new();
    root.preorder(|n| {
        while stack.last().is_some_and(|o| n.start_byte() >= o.end) {
            stack.pop();
        }
        let kind = n.kind();
        let (mut ctx, parent, mut frozen, mut func) = stack
            .last()
            .map_or(("", "", false, None), |o| (o.ctx, o.kind, o.frozen, o.func));
        if matches!(
            kind,
            "block" | "body" | "compound_statement" | "statement_block" | "class_body"
        ) || kind.ends_with("declaration_list")
        {
            ctx = "";
            frozen = false;
            func = None;
        } else if kind.contains("type_argument")
            || kind == "template_argument_list"
            // Python spells the arguments of `list[X]` as a type parameter
            || (kind == "type_parameter" && parent == "generic_type")
        {
            ctx = "generic_arg";
        } else if frozen {
        } else if matches!(kind, "primary_constructor" | "class_parameters")
            || matches!(kind, "parameter_list" | "formal_parameters")
                && matches!(
                    parent,
                    "class_declaration" | "struct_declaration" | "record_declaration"
                )
        {
            ctx = COMPONENTS;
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
        if !ctx.is_empty() && kind.ends_with("function_type") {
            frozen = true;
        }
        if !frozen && (kind.contains("function") || kind.contains("method")) {
            for field in ["return_type", "result", "returns", "type"] {
                if let Some(t) = n.child_by_field_name(field) {
                    returns.insert((t.start_byte(), t.end_byte()));
                }
            }
        }
        // Kotlin has no field for it: the type after the value parameters.
        if kind == "function_declaration" {
            let after = (0..n.child_count())
                .filter_map(|i| n.child(i))
                .skip_while(|c| c.kind() != "function_value_parameters")
                .skip(1)
                .take_while(|c| c.kind() != "function_body");
            if let Some(t) = { after }.find(|c| c.kind().ends_with("_type")) {
                returns.insert((t.start_byte(), t.end_byte()));
            }
        }
        // The outermost node of a signature: C has a `function_declarator` inside its
        // `function_definition`.
        if ["function", "method", "constructor"]
            .iter()
            .any(|k| kind.contains(k))
        {
            func = func.or_else(|| Some(line(n)));
        }
        stack.push(Open {
            end: n.end_byte(),
            ctx,
            kind,
            frozen,
            func,
        });
        // PHP spells a type name `name`
        if !ctx.is_empty()
            && n.child_count() == 0
            && (kind.ends_with("identifier") || kind == "name")
        {
            let name = node_text(n, src).into_owned();
            let ctx = if ctx == COMPONENTS { "field" } else { ctx };
            NAMES.with_borrow_mut(|m| {
                // a name of a signature over many lines is also found on the function's line
                if let Some(at) = func.filter(|at| *at != line(n)) {
                    m.insert((at, name.clone()), ctx);
                }
                m.insert((line(n), name), ctx);
            });
        }
        true
    });
}

/// Gives each `references` of one file its context, unless its extractor set one, and forgets the
/// names noted so far.
pub(super) fn apply(refs: &mut [TypeRef]) {
    let names = NAMES.take();
    // The edge of a source and a name takes the last context, as upstream overwrites it.
    let mut last_of: HashMap<(String, String), String> = HashMap::new();
    for t in refs.iter_mut().filter(|t| t.relation == "references") {
        let last = t.name.rsplit(['.', ':']).next().unwrap_or(&t.name);
        if t.context.is_empty()
            && let Some(ctx) = names.get(&(t.loc, last.to_string()))
        {
            t.context = (*ctx).to_string();
        }
        if !t.context.is_empty() {
            last_of.insert((t.from_id.clone(), t.name.clone()), t.context.clone());
        }
    }
    for t in refs.iter_mut().filter(|t| t.relation == "references") {
        if let Some(ctx) = last_of.get(&(t.from_id.clone(), t.name.clone())) {
            t.context.clone_from(ctx);
        }
    }
}
