//! D-424 (#487): upstream's `context` on a `references` edge, read off the syntax around the
//! type name. One pass over each parsed tree notes every name in a typed position; a type
//! reference then takes the context of its name on its line.

use crate::fasthash::HashMap;
use std::cell::RefCell;

use arborist::{Language, Node};

use super::builder::{line, node_text};
use super::extract::TypeRef;
use crate::model::Loc;
use crate::model::Text;

/// The context of a name on a line, and in how many bodies and values it was written.
type Seen = Option<(&'static str, u32)>;

/// The `Seen` of a name on a line, for each kind of source that can hold it: a type or a file,
/// a function, a closure. A one-line class has a header and members, with an edge each.
type Names = HashMap<(Loc, String), [Seen; 3]>;

const TYPE: usize = 0;
const METHOD: usize = 1;
const CLOSURE: usize = 2;

/// `classify` by symbol for one language: a tree has many nodes of few kinds.
type Kinds = (&'static Language, Box<[u32; 1024]>);

thread_local! {
    static NAMES: RefCell<Names> = RefCell::default();
    /// The context of a name by the line of a declaration that starts before the name's line.
    static LATER: RefCell<HashMap<(Loc, String), &'static str>> = RefCell::default();
    /// Kept from file to file, one for each language seen on this thread.
    static KINDS: RefCell<Vec<Kinds>> = RefCell::default();
}

/// What `note` asks of the name of a node kind, one bit for each question.
mod is {
    pub const SEEN: u32 = 1;
    /// A body of code: the outer position ends here.
    pub const BODY: u32 = 1 << 1;
    pub const TYPE_ARGUMENTS: u32 = 1 << 2;
    pub const TYPE_PARAMETER: u32 = 1 << 3;
    pub const GENERIC_TYPE: u32 = 1 << 4;
    pub const COMPONENTS: u32 = 1 << 5;
    pub const PARAMETER_LIST: u32 = 1 << 6;
    pub const TYPE_DECLARATION: u32 = 1 << 7;
    pub const PARAMETER: u32 = 1 << 8;
    pub const FIELD: u32 = 1 << 9;
    pub const FUNCTION_TYPE: u32 = 1 << 10;
    pub const FUNCTION: u32 = 1 << 11;
    pub const CONSTRUCTOR: u32 = 1 << 12;
    pub const FUNCTION_DECLARATION: u32 = 1 << 13;
    pub const NAME: u32 = 1 << 14;
    pub const ANNOTATION: u32 = 1 << 15;
    pub const ATTRIBUTE: u32 = 1 << 16;
    pub const ATTRIBUTE_LIST: u32 = 1 << 17;
    pub const ENUM_ENTRY: u32 = 1 << 18;
    pub const TYPE_ALIAS: u32 = 1 << 19;
    /// A value or a body without an `=` before it.
    pub const VALUE: u32 = 1 << 20;
    pub const EQUALS: u32 = 1 << 21;
    /// What follows an `=` here is not a value: it is a type, or the rest of `operator=`.
    pub const NO_VALUE_AFTER_EQUALS: u32 = 1 << 22;
    /// A list of members: the outer position ends here, but a member's type is a declared one.
    pub const MEMBERS: u32 = 1 << 23;
    /// The declaration of a function: a source of its own.
    pub const DECLARED_FUNCTION: u32 = 1 << 24;
    pub const ANONYMOUS_FUNCTION: u32 = 1 << 25;
    /// A declaration that [`super::note_later`] reads.
    pub const LATER: u32 = 1 << 26;
}

fn classify(kind: &str) -> u32 {
    let has = |s: &str| kind.contains(s);
    [
        (
            is::BODY,
            matches!(
                kind,
                "block"
                    | "body"
                    | "compound_statement"
                    | "statement_block"
                    | "function_body"
                    | "constructor_body"
            ),
        ),
        (
            is::MEMBERS,
            kind == "class_body"
                || kind.ends_with("declaration_list") && kind != "ordered_field_declaration_list",
        ),
        (
            is::DECLARED_FUNCTION,
            (has("function") || has("method") || has("constructor"))
                && [
                    "_declaration",
                    "_definition",
                    "_item",
                    "_declarator",
                    "_signature",
                    "_statement",
                    "_elem",
                ]
                .iter()
                .any(|end| kind.ends_with(end))
                || matches!(
                    kind,
                    "init_declaration"
                        | "secondary_constructor"
                        | "operator_declaration"
                        | "conversion_operator_declaration"
                ),
        ),
        // PHP's `{closure}`, a node of its own
        (
            is::ANONYMOUS_FUNCTION,
            has("anonymous_function") || kind == "arrow_function",
        ),
        (
            is::TYPE_ARGUMENTS,
            has("type_argument") || kind == "template_argument_list",
        ),
        (is::TYPE_PARAMETER, kind == "type_parameter"),
        (is::GENERIC_TYPE, kind == "generic_type"),
        (
            is::COMPONENTS,
            matches!(kind, "primary_constructor" | "class_parameters"),
        ),
        (
            is::PARAMETER_LIST,
            matches!(kind, "parameter_list" | "formal_parameters"),
        ),
        (
            is::TYPE_DECLARATION,
            matches!(
                kind,
                "class_declaration" | "struct_declaration" | "record_declaration"
            ),
        ),
        (is::PARAMETER, has("parameter") && !has("type_parameter")),
        (
            is::FIELD,
            has("field_declaration")
                || has("field_definition")
                || has("property")
                // Rust `const` and `static`, Scala `val` and `var`
                || matches!(
                    kind,
                    "const_item" | "static_item" | "val_definition" | "var_definition"
                ),
        ),
        // Java and Kotlin; `attribute` is C#'s, under an `attribute_list`
        (
            is::ANNOTATION,
            matches!(kind, "annotation" | "marker_annotation"),
        ),
        (is::ATTRIBUTE, kind == "attribute"),
        (is::ATTRIBUTE_LIST, kind == "attribute_list"),
        // Swift: the types of an enum case
        (is::ENUM_ENTRY, kind == "enum_entry"),
        (is::TYPE_ALIAS, kind == "type_definition"),
        // C#'s `=>`, Swift's computed property, Kotlin's accessors and `by`, C++'s `T x{..}`
        (
            is::VALUE,
            matches!(
                kind,
                "arrow_expression_clause"
                    | "computed_property"
                    | "willset_didset_block"
                    | "getter"
                    | "setter"
                    | "property_delegate"
                    | "initializer_list"
            ),
        ),
        (is::EQUALS, kind == "="),
        (
            is::NO_VALUE_AFTER_EQUALS,
            kind == "operator_name"
                || kind.starts_with("type_")
                || kind.starts_with("typealias")
                || has("type_parameter")
                || kind == "default_type",
        ),
        (is::FUNCTION_TYPE, kind.ends_with("function_type")),
        (is::FUNCTION, has("function") || has("method")),
        (is::CONSTRUCTOR, has("constructor")),
        (is::FUNCTION_DECLARATION, kind == "function_declaration"),
        (
            is::LATER,
            matches!(
                kind,
                "public_field_definition"
                    | "property_signature"
                    | "property_declaration"
                    | "protocol_property_declaration"
                    | "enum_entry"
                    | "init_declaration"
                    | "class_declaration"
                    | "protocol_declaration"
                    | "field_declaration"
                    | "class_specifier"
                    | "struct_specifier"
            ),
        ),
        // PHP spells a type name `name`
        (is::NAME, kind.ends_with("identifier") || kind == "name"),
    ]
    .iter()
    .fold(is::SEEN, |all, &(bit, on)| if on { all | bit } else { all })
}

/// An enclosing node: where it ends and the context it gives.
struct Open {
    end: u32,
    ctx: &'static str,
    kind: u32,
    /// Inside a function type of a typed position: the outer position names every type.
    frozen: bool,
    /// The line of the function whose signature this is in: the line its references carry.
    func: Option<Loc>,
    /// How many bodies and values enclose it.
    depth: u32,
    /// `TYPE` or `METHOD`: what declares the names here.
    source: usize,
    closure: bool,
}

/// `ctx` of the components of a primary constructor or a record: upstream writes `field`.
const COMPONENTS: &str = "components";

/// Notes the names of a TypeScript field, a Swift member or base and a C++ field or base that are
/// on a later line than their declaration, which is the line their references carry. Only the
/// type is read: no attribute, value or initializer.
fn note_later(n: Node<'_>, src: &[u8]) {
    let at = line(n);
    let named = |n| {
        let n: Node<'_> = n;
        (0..n.named_child_count()).filter_map(move |i| n.named_child(i))
    };
    let typed = |c: &Node<'_>| c.kind().ends_with("_type");
    let note = |t, ctx| note_type(t, ctx, at, src);
    match n.kind() {
        "public_field_definition" | "property_signature" => {
            n.child_by_field_name("type")
                .into_iter()
                .for_each(|t| note(t, "field"));
        }
        "property_declaration" | "protocol_property_declaration" => named(n)
            .filter(|c| c.kind() == "type_annotation")
            .for_each(|t| note(t, "field")),
        "enum_entry" => named(n)
            .filter(|c| c.kind() == "enum_type_parameters")
            .flat_map(named)
            .filter(typed)
            .for_each(|t| note(t, "type")),
        "init_declaration" => named(n)
            .filter(|c| c.kind() == "parameter")
            .filter_map(|p| p.child_by_field_name("type"))
            .for_each(|t| note(t, "parameter_type")),
        // a base is no reference: only its type arguments are
        "class_declaration" | "protocol_declaration" => named(n)
            .filter(|c| c.kind() == "inheritance_specifier")
            .for_each(|t| note(t, "")),
        "class_specifier" | "struct_specifier" => named(n)
            .filter(|c| c.kind() == "base_class_clause")
            .for_each(|t| note(t, "")),
        // not a method: its `type` is a return type
        "field_declaration" => {
            let mut declarator = n.child_by_field_name("declarator");
            while let Some(d) = declarator {
                if d.kind() == "function_declarator" {
                    return;
                }
                declarator = d
                    .child_by_field_name("declarator")
                    .or_else(|| named(d).find(|c| c.kind().ends_with("declarator")));
            }
            n.child_by_field_name("type")
                .into_iter()
                .for_each(|t| note(t, "field"));
        }
        _ => {}
    }
}

/// The names of the type `t` in the position `ctx`, for [`note_later`] of a declaration on `at`.
fn note_type(t: Node<'_>, ctx: &'static str, at: Loc, src: &[u8]) {
    let kind = t.kind();
    if kind == "type_identifier" {
        if !ctx.is_empty() && line(t) != at {
            let name = node_text(t, src).into_owned();
            LATER.with_borrow_mut(|m| m.insert((at, name), ctx));
        }
        return;
    }
    // signatures, member lists and expressions are left out
    if kind.contains("function")
        || kind.ends_with("_expression")
        || kind.ends_with("declaration_list")
        || matches!(kind, "object_type" | "type_query" | "decltype")
    {
        return;
    }
    // a qualifier is no reference
    if matches!(kind, "nested_type_identifier" | "qualified_identifier") {
        if let Some(name) = t.child_by_field_name("name") {
            note_type(name, ctx, at, src);
        }
        return;
    }
    let ctx = if matches!(kind, "type_arguments" | "template_argument_list") {
        "generic_arg"
    } else {
        ctx
    };
    // upstream reads the first name of Swift's `A.B`
    let mut named = false;
    for c in (0..t.named_child_count()).filter_map(|i| t.named_child(i)) {
        let name = c.kind() == "type_identifier";
        if !(kind == "user_type" && name && named) {
            note_type(c, ctx, at, src);
        }
        named |= name;
    }
}

/// Notes the typed names of one tree. A later name of a line wins, as upstream keeps the last
/// context of an edge, but not one inside a body or a value: upstream reads only the type.
pub(super) fn note(root: Node<'_>, src: &[u8]) {
    let mut stack: Vec<Open> = Vec::new();
    // The byte ranges that hold a function's return type.
    let mut returns: Vec<(u32, u32)> = Vec::new();
    let lang = root.language();
    let fields = ["return_type", "result", "returns", "type"].map(|f| lang.field_id_for_name(f));
    let (_, mut kinds) = KINDS
        .with_borrow_mut(|all| {
            let at = all.iter().position(|(l, _)| std::ptr::eq(*l, lang));
            at.map(|i| all.swap_remove(i))
        })
        .unwrap_or_else(|| (lang, Box::new([0; 1024])));
    // the node after an `=` is the value or the default of a declaration
    let mut after_equals = false;
    root.preorder(|n| {
        let kind = match kinds.get_mut(n.symbol() as usize) {
            Some(k) => {
                if *k == 0 {
                    *k = classify(n.kind());
                }
                *k
            }
            None => classify(n.kind()),
        };
        let leaf = n.child_count() == 0;
        // A leaf encloses nothing: it matters as an `=` or as a name.
        if leaf && kind & (is::NAME | is::EQUALS) == 0 {
            after_equals &= kind & is::VALUE != 0 || n.is_extra();
            return true;
        }
        while stack.last().is_some_and(|o| n.start_byte() >= o.end) {
            stack.pop();
        }
        if kind & is::LATER != 0 {
            note_later(n, src);
        }
        let (mut ctx, parent, mut frozen, mut func, mut depth, mut source, mut closure) = stack
            .last()
            .map_or(("", 0, false, None, 0, TYPE, false), |o| {
                (
                    o.ctx, o.kind, o.frozen, o.func, o.depth, o.source, o.closure,
                )
            });
        if kind & is::MEMBERS != 0 {
            (source, closure) = (TYPE, false);
        } else if kind & is::DECLARED_FUNCTION != 0 {
            source = METHOD;
        }
        closure |= kind & is::ANONYMOUS_FUNCTION != 0;
        let value = kind & is::VALUE != 0 || !n.is_extra() && std::mem::take(&mut after_equals);
        // `@A(value = X.class)` is all annotation
        if kind & is::EQUALS != 0 && ctx != "attribute" && parent & is::NO_VALUE_AFTER_EQUALS == 0 {
            after_equals = true;
        }
        if kind & (is::BODY | is::MEMBERS) != 0 || value {
            depth += u32::from(kind & is::BODY != 0 || value);
            ctx = "";
            frozen = false;
            func = None;
        } else if kind & is::TYPE_ARGUMENTS != 0
            // Python spells the arguments of `list[X]` as a type parameter
            || (kind & is::TYPE_PARAMETER != 0 && parent & is::GENERIC_TYPE != 0)
        {
            ctx = "generic_arg";
        } else if kind & is::ANNOTATION != 0
            || kind & is::ATTRIBUTE != 0 && parent & is::ATTRIBUTE_LIST != 0
        {
            ctx = "attribute";
        } else if frozen {
        } else if kind & is::COMPONENTS != 0
            || kind & is::PARAMETER_LIST != 0 && parent & is::TYPE_DECLARATION != 0
        {
            ctx = COMPONENTS;
        } else if returns
            .iter()
            .any(|r| r.0 == n.start_byte() && r.1 == n.end_byte())
        {
            ctx = "return_type";
        } else if matches!(ctx, "" | "field") && kind & is::PARAMETER != 0 {
            ctx = "parameter_type";
        } else if ctx.is_empty() && kind & is::FIELD != 0 {
            ctx = "field";
        } else if ctx.is_empty() && kind & is::ENUM_ENTRY != 0 {
            ctx = "type";
        } else if ctx.is_empty()
            && kind & is::TYPE_ALIAS != 0
            // Scala's `type A = B` is a `field`; a C typedef has a `declarator`
            && n.child_by_field_name("declarator").is_none()
        {
            ctx = "field";
        }
        if !ctx.is_empty() && kind & is::FUNCTION_TYPE != 0 {
            frozen = true;
        }
        if !frozen && kind & is::FUNCTION != 0 {
            // starts only grow: a range that ends before this node matches no later one
            returns.retain(|r| r.1 >= n.start_byte());
            for field in fields {
                if let Some(t) = n.child_by_field_id(field) {
                    returns.push((t.start_byte(), t.end_byte()));
                }
            }
        }
        // Kotlin has no field for it: the type after the value parameters.
        if kind & is::FUNCTION_DECLARATION != 0 {
            let after = (0..n.child_count())
                .filter_map(|i| n.child(i))
                .skip_while(|c| c.kind() != "function_value_parameters")
                .skip(1)
                .take_while(|c| c.kind() != "function_body");
            if let Some(t) = { after }.find(|c| c.kind().ends_with("_type")) {
                returns.push((t.start_byte(), t.end_byte()));
            }
        }
        // The outermost node of a signature: C has a `function_declarator` inside its
        // `function_definition`.
        if kind & (is::FUNCTION | is::CONSTRUCTOR) != 0 {
            func = func.or_else(|| Some(line(n)));
        }
        // The next node starts at the end of a leaf or after it, so a leaf never encloses.
        if !leaf {
            stack.push(Open {
                end: n.end_byte(),
                ctx,
                kind,
                frozen,
                func,
                depth,
                source,
                closure,
            });
        } else if !ctx.is_empty() && kind & is::NAME != 0 {
            let name = node_text(n, src).into_owned();
            let ctx = if ctx == COMPONENTS { "field" } else { ctx };
            NAMES.with_borrow_mut(|m| {
                // a name of a signature over many lines is also found on the function's line
                let mut put = |at, name| {
                    let seen = m.entry((at, name)).or_default();
                    for (i, old) in seen.iter_mut().enumerate() {
                        if (i == source || closure && i == CLOSURE)
                            && old.is_none_or(|old| depth <= old.1)
                        {
                            *old = Some((ctx, depth));
                        }
                    }
                };
                if let Some(at) = func.filter(|at| *at != line(n)) {
                    put(at, name.clone());
                }
                put(line(n), name);
            });
        }
        true
    });
    KINDS.with_borrow_mut(|all| all.push((lang, kinds)));
}

/// The context of the name `name` on the line `loc` of the file in work, "" for none: for a
/// reference whose extractor gives it another name than the source has (Python, D-366).
pub(super) fn context_at(loc: Loc, name: &str) -> &'static str {
    NAMES.with_borrow(|names| {
        let seen = names.get(&(loc, name.to_string()));
        seen.and_then(|s| s[METHOD].or(s[TYPE]))
            .map_or("", |(ctx, _)| ctx)
    })
}

/// Gives each `references` of one file its context, unless its extractor set one, and forgets the
/// names noted so far.
pub(super) fn apply(refs: &mut [TypeRef], nodes: &[crate::model::Node]) {
    let names = NAMES.take();
    let later = LATER.take();
    // Where to look first for the names of a source, by the shape of its label.
    let order: HashMap<&str, &[usize]> = nodes
        .iter()
        .filter(|n| n.label.ends_with("()"))
        .map(|n| {
            let order: &[usize] = if n.label.contains('{') {
                &[CLOSURE, METHOD, TYPE]
            } else {
                &[METHOD, TYPE]
            };
            (&*n.id, order)
        })
        .collect();
    // The edge of a source and a name takes the last context, as upstream overwrites it.
    let mut last_of: HashMap<(Text, Text), Text> = HashMap::default();
    for t in refs.iter_mut().filter(|t| t.relation == "references") {
        let last = t.name.rsplit(['.', ':']).next().unwrap_or(&t.name);
        // an extractor's `variable_type` or `type_bound` gives way to the syntax's `generic_arg`
        let weak = t.context == "variable_type" || t.context == "type_bound";
        let order = order.get(&*t.from_id).copied().unwrap_or(&[TYPE, METHOD]);
        if let Some(seen) = names.get(&(t.loc, last.to_string()))
            && let Some((ctx, _)) = order.iter().find_map(|&i| seen[i])
            && (t.context.is_empty() || weak && ctx == "generic_arg")
        {
            t.context = ctx.into();
        }
        if !t.context.is_empty() {
            last_of.insert((t.from_id, t.name), t.context);
        }
    }
    for t in refs.iter_mut().filter(|t| t.relation == "references") {
        if let Some(ctx) = last_of.get(&(t.from_id, t.name)) {
            t.context = *ctx;
        }
    }
    // Last, and only for a reference that still has no context, so no context changes: the name
    // is on a later line than its declaration.
    let mut fallback: HashMap<(Text, Text), &str> = HashMap::default();
    for t in refs.iter().filter(|t| {
        t.relation == "references"
            && t.context.is_empty()
            && matches!(
                crate::langfamily::lang_ext(&t.file),
                ".ts"
                    | ".tsx"
                    | ".mts"
                    | ".cts"
                    | ".swift"
                    | ".cpp"
                    | ".cc"
                    | ".cxx"
                    | ".hpp"
                    | ".hh"
                    | ".h"
            )
    }) {
        let last = t.name.rsplit(['.', ':']).next().unwrap_or(&t.name);
        if let Some(ctx) = later.get(&(t.loc, last.to_string())) {
            fallback.insert((t.from_id, t.name), ctx);
        }
    }
    for t in refs.iter_mut() {
        if t.relation == "references"
            && t.context.is_empty()
            && let Some(ctx) = fallback.get(&(t.from_id, t.name))
        {
            t.context = (*ctx).into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bits of a kind are the answers of the name rules, and every kind has at least `SEEN`.
    #[test]
    fn a_kind_is_classified_by_its_name() {
        for (kind, bits) in [
            ("declaration_list", is::MEMBERS),
            ("function_body", is::BODY | is::FUNCTION),
            ("operator_name", is::NO_VALUE_AFTER_EQUALS),
            ("template_argument_list", is::TYPE_ARGUMENTS),
            (
                "type_parameter",
                is::TYPE_PARAMETER | is::NO_VALUE_AFTER_EQUALS,
            ),
            ("type_parameters", is::NO_VALUE_AFTER_EQUALS),
            ("formal_parameters", is::PARAMETER_LIST | is::PARAMETER),
            ("public_field_definition", is::FIELD | is::LATER),
            ("function_type", is::FUNCTION_TYPE | is::FUNCTION),
            (
                "function_declaration",
                is::FUNCTION | is::FUNCTION_DECLARATION | is::DECLARED_FUNCTION,
            ),
            (
                "constructor_declaration",
                is::CONSTRUCTOR | is::DECLARED_FUNCTION,
            ),
            ("type_identifier", is::NAME | is::NO_VALUE_AFTER_EQUALS),
            ("=", is::EQUALS),
            ("(", 0),
        ] {
            assert_eq!(classify(kind), is::SEEN | bits, "{kind}");
        }
    }

    /// `parse_root` does not run `note` on JSON: no kind of the grammar gives it anything.
    #[test]
    fn json_has_no_kind_to_note() {
        let lang = arborist_grammars::json::language();
        for symbol in 0..u16::MAX {
            let Some(kind) = lang.symbol_name(symbol) else {
                continue;
            };
            assert_eq!(classify(kind) & (is::NAME | is::LATER), 0, "{kind}");
        }
    }
}
