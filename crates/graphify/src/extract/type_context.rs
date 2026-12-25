//! D-424 (#487): upstream's `context` on a `references` edge, read off the syntax around the
//! type name. One pass over each parsed tree notes every name in a typed position; a type
//! reference then takes the context of its name on its line.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use arborist::Node;

use super::builder::{line, node_text};
use super::extract::TypeRef;
use crate::model::Loc;
use crate::model::Text;

/// The contexts of a name on a line, each with its first and last rank in upstream's order of
/// emission, and in how many bodies and values they were written.
#[derive(Default)]
struct Seen {
    depth: u32,
    ctxs: Vec<(&'static str, u64, u64)>,
    /// The line of the declaration, when the name is on a later one: upstream reads a signature
    /// as a whole. `true`: a component keeps its own line, but for a context bound.
    decl: Option<(Loc, bool)>,
}

/// The `Seen` of a name on a line, for each kind of source that can hold it: a type or a file,
/// a function, a closure. A one-line class has a header and members, with an edge each.
type Names = HashMap<(Loc, String), [Seen; 3]>;

const TYPE: usize = 0;
const METHOD: usize = 1;
const CLOSURE: usize = 2;

thread_local! {
    static NAMES: RefCell<Names> = RefCell::default();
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
    /// The bases of a type: upstream emits their arguments before the rest of the type.
    pub const BASES: u32 = 1 << 26;
    /// A clause upstream does not read: no name below it is noted.
    pub const UNREAD: u32 = 1 << 27;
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
            matches!(kind, "class_body" | "protocol_body" | "enum_class_body")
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
                        | "subscript_declaration"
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
        (
            is::FUNCTION,
            has("function") || has("method") || kind == "subscript_declaration",
        ),
        (is::CONSTRUCTOR, has("constructor")),
        (is::FUNCTION_DECLARATION, kind == "function_declaration"),
        (
            is::BASES,
            kind.starts_with("delegation_specifier")
                || matches!(
                    kind,
                    "superclass"
                        | "super_interfaces"
                        | "extends_interfaces"
                        | "base_list"
                        | "base_class_clause"
                        | "extends_clause"
                        | "inheritance_specifier"
                ),
        ),
        (
            is::UNREAD,
            matches!(
                kind,
                "where_clause"
                    | "type_constraints"
                    | "type_parameter_constraints_clause"
                    | "field_initializer_list"
                    | "trailing_return_type"
                    | "noexcept"
                    | "requires_clause"
            ) || has("comment"),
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
    /// The line the node starts on.
    at: Loc,
    ctx: &'static str,
    kind: u32,
    /// Inside a function type of a typed position: the outer position names every type.
    frozen: bool,
    /// The line of the declaration this is in: the line its references carry.
    func: Option<Loc>,
    /// How many bodies and values enclose it.
    depth: u32,
    /// `TYPE` or `METHOD`: what declares the names here.
    source: usize,
    closure: bool,
    /// A position upstream does not read: its names give way to the others of the line.
    weak: bool,
}

/// `ctx` of the components of a primary constructor or a record: upstream writes `field`.
const COMPONENTS: &str = "components";

/// Notes the typed names of one tree, each with its rank in upstream's order of emission: the
/// bases, then the text, then the return type of a Java or C# method, then a context bound. A name inside a body or a
/// value does not replace one outside: upstream reads only the type.
pub(super) fn note(root: Node<'_>, src: &[u8]) {
    let mut stack: Vec<Open> = Vec::new();
    // The byte ranges that hold a function's return type.
    let mut returns: Vec<(u32, u32)> = Vec::new();
    // `classify` by symbol: a tree has many nodes of few kinds.
    let mut kinds = [0u32; 1024];
    // the node after an `=` is the value or the default of a declaration
    let mut after_equals = false;
    // Scala's second and later parameter lists
    let mut unread: Vec<u32> = Vec::new();
    // Where the last clause that is not read ends, and the last bases.
    let (mut muted, mut bases) = (0, 0);
    // The return type of a Java or C# method, which upstream emits after the parameters.
    let mut late = 0..0;
    // Kotlin's receiver types, and the arguments of Python's `X[..]` in a typed position.
    let (mut receivers, mut generics): (Vec<u32>, Vec<u32>) = Default::default();
    // The roots by which `extends_clause` and `class_parameter` are Scala's and Kotlin's.
    let (scala, kotlin) = (
        root.kind() == "compilation_unit",
        root.kind() == "source_file",
    );
    root.preorder(|n| {
        while stack.last().is_some_and(|o| n.start_byte() >= o.end) {
            stack.pop();
        }
        if n.start_byte() < muted {
            return true;
        }
        let kind = match kinds.get_mut(n.symbol() as usize) {
            Some(k) => {
                if *k == 0 {
                    *k = classify(n.kind());
                }
                *k
            }
            None => classify(n.kind()),
        };
        if kind & is::UNREAD != 0
            || unread.contains(&n.start_byte()) && n.kind() == "parameters"
            // upstream reads no type argument of a Scala base, and no plain Kotlin parameter
            || scala && n.kind() == "extends_clause"
            || kotlin
                && n.kind() == "class_parameter"
                && !(0..n.child_count())
                    .filter_map(|i| n.child(i))
                    .any(|c| matches!(c.kind(), "val" | "var"))
        {
            muted = n.end_byte();
            return true;
        }
        if kind & is::BASES != 0 {
            bases = n.end_byte();
        }
        let (mut ctx, parent, mut frozen, mut func, mut depth, mut source, mut closure) = stack
            .last()
            .map_or(("", 0, false, None, 0, TYPE, false), |o| {
                (
                    o.ctx, o.kind, o.frozen, o.func, o.depth, o.source, o.closure,
                )
            });
        // upstream reads no attribute argument, and no type of a Kotlin receiver or a Kotlin or
        // Scala callback's parameters
        let weak = stack.last().is_some_and(|o| o.weak)
            || ctx == "attribute"
                && kind & is::TYPE_ARGUMENTS == 0
                && n.kind().contains("argument")
            || n.kind() == "parameter_types"
            || n.kind() == "function_type"
                && ctx != "generic_arg"
                && (0..n.child_count())
                    .filter_map(|i| n.child(i))
                    .any(|c| c.kind() == "function_type_parameters")
            || receivers.contains(&n.start_byte());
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
        } else if n.kind() == "context_bound" {
            ctx = "type_bound";
        } else if generics.contains(&n.start_byte())
            || kind & is::TYPE_ARGUMENTS != 0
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
        } else if returns.contains(&(n.start_byte(), n.end_byte())) {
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
            for field in ["return_type", "result", "returns", "type"] {
                if let Some(t) = n.child_by_field_name(field) {
                    returns.push((t.start_byte(), t.end_byte()));
                    if field != "return_type" && n.kind() == "method_declaration" {
                        late = t.start_byte()..t.end_byte();
                    }
                }
            }
            let lists = (0..n.child_count())
                .filter_map(|i| n.child(i))
                .filter(|c| c.kind() == "parameters");
            unread.extend(lists.skip(1).map(|c| c.start_byte()));
        }
        if n.kind() == "subscript" && !ctx.is_empty() {
            let value = n.child_by_field_name("value").map(|v| v.start_byte());
            let args = (0..n.named_child_count()).filter_map(|i| n.named_child(i));
            generics.extend(args.map(|c| c.start_byte()).filter(|at| Some(*at) != value));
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
            let mut before = (0..n.child_count()).filter_map(|i| n.child(i));
            if kotlin && before.any(|c| c.kind() == ".") {
                let types = (0..n.child_count())
                    .filter_map(|i| n.child(i))
                    .take_while(|c| c.kind() != ".")
                    .filter(|c| c.kind().ends_with("_type"));
                receivers.extend(types.map(|c| c.start_byte()));
            }
        }
        // The outermost node of a signature: C has a `function_declarator` inside its
        // `function_definition`.
        // A member of a type and an enum case too; `field_declaration_list` also reads `FIELD`.
        // The bases and the components carry the line of their type.
        if kind & is::BASES != 0 || ctx == COMPONENTS {
            func = func.or_else(|| stack.last().map(|o| o.at));
        }
        let declaration =
            is::FUNCTION | is::DECLARED_FUNCTION | is::CONSTRUCTOR | is::FIELD | is::ENUM_ENTRY;
        if kind & declaration != 0 && kind & is::MEMBERS == 0 {
            func = func.or_else(|| Some(line(n)));
        }
        // The next node starts at the end of a leaf or after it, so a leaf never encloses.
        if n.child_count() > 0 {
            stack.push(Open {
                end: n.end_byte(),
                at: line(n),
                ctx,
                kind,
                frozen,
                func,
                depth,
                source,
                closure,
                weak,
            });
        } else if !ctx.is_empty() && kind & is::NAME != 0 {
            let name = node_text(n, src).into_owned();
            let component = ctx == COMPONENTS || stack.iter().any(|o| o.ctx == COMPONENTS);
            let ctx = if ctx == COMPONENTS { "field" } else { ctx };
            let phase: u64 = match n.start_byte() {
                _ if ctx == "type_bound" => 3,
                at if at < bases => 0,
                at if late.contains(&at) => 2,
                _ => 1,
            };
            let rank = phase << 32 | u64::from(n.start_byte());
            // upstream takes the last part of `a.Foo`, but the first of Kotlin's and Swift's
            let rest = src[n.end_byte() as usize..].trim_ascii_start();
            let qualifier = !kotlin
                && (rest.starts_with(b"::") || rest.starts_with(b".") && !rest.starts_with(b".."));
            // a name that upstream does not read gives way as one in a body does
            let depth = depth * 2 + u32::from(weak || qualifier);
            NAMES.with_borrow_mut(|m| {
                // a name of a signature over many lines is also found on the function's line
                let mut put = |at, decl: Option<(Loc, bool)>| {
                    let seen = m.entry((at, name.clone())).or_default();
                    for (i, old) in seen.iter_mut().enumerate() {
                        if !(i == source || closure && i == CLOSURE)
                            || !old.ctxs.is_empty() && depth > old.depth
                        {
                            continue;
                        }
                        if depth < old.depth {
                            old.ctxs.clear();
                        }
                        old.depth = depth;
                        // a component keeps its line when a base on it names the same type
                        let component = old.decl.is_some_and(|d| d.1);
                        old.decl = decl.map(|(at, c)| (at, c || component));
                        match old.ctxs.iter_mut().find(|c| c.0 == ctx) {
                            Some(c) => (c.1, c.2) = (c.1.min(rank), c.2.max(rank)),
                            None => old.ctxs.push((ctx, rank, rank)),
                        }
                    }
                };
                let decl = func.filter(|at| *at != line(n));
                if let Some(at) = decl {
                    put(at, None);
                }
                put(line(n), decl.map(|at| (at, component)));
            });
        }
        true
    });
}

/// Gives each `references` of one file its context, unless its extractor set one, and forgets the
/// names noted so far.
pub(super) fn apply(refs: &mut [TypeRef], nodes: &[crate::model::Node]) {
    let names = NAMES.take();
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
    let mut last_of: HashMap<(Text, Text), Text> = HashMap::new();
    // JS/TS: upstream drops a repeat of a context whatever its line.
    let mut js_seen: HashSet<(Text, Text, Text)> = HashSet::new();
    for t in refs.iter_mut().filter(|t| t.relation == "references") {
        let last = t.name.rsplit(['.', ':']).next().unwrap_or(&t.name);
        // an extractor's `variable_type` or `type_bound` gives way to the syntax's `generic_arg`
        let weak = t.context == "variable_type" || t.context == "type_bound";
        let order = order.get(&*t.from_id).copied().unwrap_or(&[TYPE, METHOD]);
        let ext = t.file.rsplit('.').next().unwrap_or("");
        // Upstream keeps the first copy of a repeated edge, but not in Go or Rust.
        let repeats = matches!(ext, "go" | "rs");
        let seen_at = |at| {
            let seen = names.get(&(at, last.to_string()))?;
            order.iter().map(|&i| &seen[i]).find(|s| !s.ctxs.is_empty())
        };
        let seen = seen_at(t.loc).map(|seen| match seen.decl {
            Some((at, component)) => seen_at(at)
                .filter(|d| !component || d.ctxs.iter().any(|c| c.0 == "type_bound"))
                .unwrap_or(seen),
            None => seen,
        });
        if let Some(seen) = seen
            && let Some(&(ctx, ..)) =
                { seen.ctxs.iter() }.max_by_key(|c| if repeats { c.2 } else { c.1 })
            && (t.context.is_empty() || weak && ctx == "generic_arg")
        {
            t.context = ctx.into();
        }
        let js = matches!(
            ext,
            "js" | "jsx"
                | "mjs"
                | "cjs"
                | "ts"
                | "tsx"
                | "mts"
                | "cts"
                | "vue"
                | "svelte"
                | "astro"
        );
        if !t.context.is_empty() && (!js || js_seen.insert((t.from_id, t.name, t.context))) {
            // Upstream gives each Java or C# overload a node, and the graph keeps the first edge:
            // a later signature does not replace the first one, as a type argument in a body does.
            let signature = |c: &str| c == "parameter_type" || c == "return_type";
            let last = last_of.entry((t.from_id, t.name)).or_insert(t.context);
            if !(matches!(ext, "java" | "cs") && signature(last) && signature(&t.context)) {
                *last = t.context;
            }
        }
    }
    for t in refs.iter_mut().filter(|t| t.relation == "references") {
        if let Some(ctx) = last_of.get(&(t.from_id, t.name)) {
            t.context = *ctx;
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
            ("public_field_definition", is::FIELD),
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
}
