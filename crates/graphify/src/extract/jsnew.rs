//! graphify-rs-a9n.15: types a JS/TS member-call receiver bound by `new T()`.
//!
//! Upstream (`extractors/engine.py:6467-6478`) keeps one file-wide `name -> T` table (one class per
//! name, the last binding in source order), so a shadowed name, or two functions that bind one
//! name to different classes, all get that class. This table has one entry per scope: a function, the file, and
//! each block that holds `let`/`const` (`var` goes to its function). A name bound twice to
//! different things in a scope types nothing; so does a parameter, a catch or loop variable, and
//! a name assigned anywhere after its declaration.

use crate::fasthash::{HashMap, HashSet};
use std::cell::OnceCell;
use std::collections::BTreeSet;

use arborist::Node;

use super::builder::{bind_type, node_text};
use super::golang::{field_text, unquote};
use super::javascript::{JS_GIVEN_RECV, TS_DESTRUCTURED_RECV, TS_RETURNED_RECV, TS_TYPED_RECV};
use super::lua::child_by_kind;

/// Marks a name a function binds to a relative module: `REQUIRE\0spec@end`.
const REQUIRE: &str = "\x00rm:";

/// Marks a name bound to what a function returns: `FACTORY\0name`, or `FACTORY\0Class.name` for
/// a static method (D-373).
const FACTORY: &str = "\x00fc:";

/// Marks a name destructured from `this`: `THIS_FIELD\0field@end`.
const THIS_FIELD: &str = "\x00th:";

/// Scope key: the byte span of the function, block or file.
type Span = (u32, u32);

/// No scope: that of the names an import binds.
const NO_SPAN: Span = (u32::MAX, 0);

/// A function, a block or the file: a node that can hold bindings.
struct ScopeNode {
    span: Span,
    kind: &'static str,
    /// The scope node around this one, by its place in [`JsNews::order`].
    up: Option<usize>,
}

#[derive(Default)]
pub(super) struct JsNews {
    /// The span of the file's own scope.
    root: Span,
    /// Every scope node in document order, so a lookup does not climb the tree: a
    /// `Node::parent` walks down from the root each time (#371).
    order: Vec<ScopeNode>,
    scopes: HashMap<Span, HashMap<String, String>>,
    /// Names assigned after their declaration (`x = ...`, `x++`, `for (x of ...)`).
    assigned: HashSet<String>,
    /// Per function (or the file): the names of function declarations in blocks nested in it,
    /// at any depth but not inside another function.
    nested_fns: HashMap<Span, HashSet<String>>,
    /// Every function declaration by name, at any depth: the start byte of each.
    fn_decls: HashMap<String, Vec<u32>>,
    /// #862: per scope, the names it binds, and whether to a value that cannot be a class
    /// declared elsewhere (upstream `_js_type_receiver_shadowed`). A name read from a module
    /// (`const { Repo } = require('./m')`) can. The file's own scope holds values only.
    hides: HashMap<Span, HashMap<String, bool>>,
    /// #862: per scope other than the file, the classes declared in it.
    classes: HashMap<Span, HashSet<String>>,
    /// The start byte of every declarator of a `var`.
    vars: HashSet<u32>,
    /// The name of every type parameter of the file.
    pub(super) type_params: HashSet<String>,
    /// Names that hold a module: `import * as ns`, and what is read from a module.
    modules: HashSet<String>,
    /// What each variable and property (`.x`) of the file holds, made by [`JsNews::held`].
    held: OnceCell<HashMap<String, Held>>,
    /// #925: per scope, the names that hold what a module gives, made by [`JsNews::given`].
    given: OnceCell<HashMap<Span, HashMap<String, Specs>>>,
}

/// The specifiers of the modules a value can come from, "" for one that is no literal.
type Specs = BTreeSet<String>;

/// The one class a name holds besides `null` and `undefined` ("" for none), `None` when it can
/// hold anything else.
type Held = Option<String>;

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

/// The class a parameter or declarator `n` is annotated with (`r: Repo`), when its `field` is a
/// plain identifier and the annotation is a bare type name (no generic, union or `any`).
fn annotated_class(n: Node<'_>, field: &str, src: &[u8]) -> Option<String> {
    if n.child_by_field_name(field)?.kind() != "identifier" {
        return None;
    }
    let t = n.child_by_field_name("type")?;
    let t = t.named_child(0).filter(|t| t.kind() == "type_identifier")?;
    Some(format!("{TS_TYPED_RECV}{}", node_text(t, src)))
}

/// The specifier of `require('./m')`, the value `v` of the declarator `d`, when `d` is not at
/// module level: there the `require` is an import with names of its own (D-091).
fn local_require(d: Node<'_>, v: Node<'_>, src: &[u8]) -> Option<String> {
    // The value first: nearly every one is no `require`, and `Node::parent` is slow.
    if v.kind() != "call_expression"
        || node_text(v.child_by_field_name("function")?, src) != "require"
    {
        return None;
    }
    let args = v.child_by_field_name("arguments")?;
    let arg = args.named_child(0).filter(|a| a.kind() == "string")?;
    let spec = unquote(&node_text(arg, src));
    if args.named_child_count() != 1 || !spec.starts_with('.') {
        return None;
    }
    let mut p = d.parent()?.parent()?;
    if p.kind() == "export_statement" {
        p = p.parent()?;
    }
    (p.kind() != "program").then_some(spec)
}

/// Every name a binding or assignment pattern holds. A property or element target
/// (`app.x = 1`, `a[0] = 1`) names no variable, so the walk stops at it; nor do a decorator, a
/// type, a computed key or a default value.
fn pattern_names(n: Node<'_>, src: &[u8], out: &mut Vec<String>) {
    match n.kind() {
        "member_expression"
        | "subscript_expression"
        | "decorator"
        | "type_annotation"
        | "computed_property_name" => return,
        "assignment_pattern" | "object_assignment_pattern" => {
            if let Some(l) = n.child_by_field_name("left") {
                pattern_names(l, src, out);
            }
            return;
        }
        "required_parameter" | "optional_parameter" => {
            if let Some(p) = n.child_by_field_name("pattern") {
                pattern_names(p, src, out);
            }
            return;
        }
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

/// Whether `name` starts with a capital, as a class does.
pub(super) fn is_class_name(name: &str) -> bool {
    name.chars().next().is_some_and(gostd::unicode::is_upper)
}

/// The node that holds the declaration `n`, exported or not: `program` for one of the file
/// itself, `internal_module` or `module` for one of a TS namespace.
fn holder(n: Node<'_>) -> Option<&'static str> {
    let up = n.parent().filter(|p| p.kind() == "export_statement");
    let p = up.unwrap_or(n).parent()?;
    p.parent()
        .filter(|g| matches!(g.kind(), "internal_module" | "module"))
        .or(Some(p))
        .map(|p| p.kind())
}

/// `n` without the parentheses around it.
pub(super) fn unparen(mut n: Node<'_>) -> Node<'_> {
    while n.kind() == "parenthesized_expression"
        && let Some(c) = n.named_child(0)
    {
        n = c;
    }
    n
}

/// The variable `x`, or `.x` for a property, that each target in the pattern `n` names.
fn target_keys(n: Node<'_>, src: &[u8], out: &mut Vec<String>) {
    match n.kind() {
        "identifier" | "shorthand_property_identifier_pattern" => {
            out.push(node_text(n, src).into_owned());
        }
        "member_expression" => out.push(format!(".{}", field_text(n, "property", src))),
        "subscript_expression" => {
            if let Some(i) = n.child_by_field_name("index") {
                out.push(format!(".{}", unquote(&node_text(i, src))));
            }
        }
        _ => {
            for i in 0..n.named_child_count() {
                if let Some(c) = n.named_child(i) {
                    target_keys(c, src, out);
                }
            }
        }
    }
}

/// Every `new` expression the value `v` can be, `None` when it can be anything else. The `x` of
/// `x || (x = new T())` and `x ?? (x = new T())` goes to `kept`.
fn made<'t>(
    v: Node<'t>,
    src: &[u8],
    out: &mut Vec<Node<'t>>,
    kept: &mut Vec<Node<'t>>,
) -> Option<()> {
    let v = unparen(v);
    let field = |f| v.child_by_field_name(f).map(unparen);
    match v.kind() {
        "new_expression" => out.push(v),
        "assignment_expression" => made(field("right")?, src, out, kept)?,
        "ternary_expression" => {
            made(field("consequence")?, src, out, kept)?;
            made(field("alternative")?, src, out, kept)?;
        }
        "binary_expression" => {
            let (left, right) = (field("left")?, field("right")?);
            if !matches!(node_text(field("operator")?, src).as_ref(), "||" | "??") {
                return None;
            }
            let keeps = right.kind() == "assignment_expression"
                && right
                    .child_by_field_name("left")
                    .is_some_and(|l| node_text(l, src) == node_text(left, src));
            if keeps {
                kept.push(left);
            } else {
                made(left, src, out, kept)?;
            }
            made(right, src, out, kept)?;
        }
        _ => return None,
    }
    Some(())
}

/// The function a call names: `make`, or `Class.make` of a capitalised name.
fn factory_name(f: Node<'_>, src: &[u8]) -> Option<String> {
    match f.kind() {
        "identifier" => Some(node_text(f, src).into_owned()),
        "member_expression" => {
            let class = f
                .child_by_field_name("object")
                .filter(|o| o.kind() == "identifier")?;
            let method = f
                .child_by_field_name("property")
                .filter(|p| p.kind() == "property_identifier")?;
            let class = node_text(class, src);
            is_class_name(&class).then(|| format!("{class}.{}", node_text(method, src)))
        }
        _ => None,
    }
}

/// The name of the class or function that `f` of [`factory_name`] starts with.
fn factory_root(f: &str) -> &str {
    f.split('.').next().unwrap_or(f)
}

/// The value of each `return` of `n` itself, not of a function or class in it.
fn returns<'t>(n: Node<'t>, out: &mut Vec<Option<Node<'t>>>) {
    if n.kind() == "return_statement" {
        out.push((0..n.named_child_count()).find_map(|i| n.named_child(i)));
        return;
    }
    for i in 0..n.child_count() {
        if let Some(c) = n.child(i)
            && !is_function(c.kind())
            && c.kind() != "class"
        {
            returns(c, out);
        }
    }
}

/// The text of the string `n`, "" for any other expression.
fn literal(n: Node<'_>, src: &[u8]) -> String {
    match n.kind() {
        "string" => unquote(&node_text(n, src)).to_string(),
        _ => String::new(),
    }
}

impl JsNews {
    pub(super) fn build(root: Node<'_>, src: &[u8]) -> JsNews {
        let mut t = JsNews {
            root: span(root),
            ..JsNews::default()
        };
        t.visit(root, span(root), span(root), None, src);
        t
    }

    /// Binds the functions a block or the file declares directly in it, before its statements
    /// are visited, so an alias before a declaration sees it.
    fn hoist_functions(&mut self, n: Node<'_>, scope: Span, src: &[u8]) {
        for i in 0..n.named_child_count() {
            if let Some(c) = n.named_child(i) {
                self.hoist_statement(c, scope, src);
            }
        }
    }

    /// Binds a function declaration `c` is, or holds under a statement that opens no scope of
    /// its own (`export`, a `switch` case, a label, an unbraced `if` body).
    fn hoist_statement(&mut self, c: Node<'_>, scope: Span, src: &[u8]) {
        match c.kind() {
            "function_declaration" | "generator_function_declaration" => {
                if let Some(nm) = c.child_by_field_name("name") {
                    let nm = node_text(nm, src).into_owned();
                    bind_type(self.scopes.entry(scope).or_default(), &nm, "!fn");
                }
            }
            "export_statement" => {
                if let Some(d) = c.child_by_field_name("declaration") {
                    self.hoist_statement(d, scope, src);
                }
            }
            "switch_case" | "switch_default" | "labeled_statement" | "if_statement"
            | "else_clause" => {
                for i in 0..c.named_child_count() {
                    if let Some(x) = c.named_child(i) {
                        self.hoist_statement(x, scope, src);
                    }
                }
            }
            _ => {}
        }
    }

    /// Records that `scope` binds `name`, and whether that hides a class of the name. Only a
    /// capitalised name can be one.
    fn hide(&mut self, scope: Span, name: &str, hides: bool) {
        if !is_class_name(name) {
            return;
        }
        let names = self.hides.entry(scope).or_default();
        *names.entry(name.to_string()).or_default() |= hides;
    }

    /// Whether `v` reads a module: `require('./m').X`, `await import('./m')`, `ns.X`.
    fn reads_module(&self, v: Option<Node<'_>>, src: &[u8]) -> bool {
        let Some(v) = v else { return false };
        match v.kind() {
            "identifier" => self.modules.contains(node_text(v, src).as_ref()),
            "member_expression" => self.reads_module(v.child_by_field_name("object"), src),
            "call_expression" => v
                .child_by_field_name("function")
                .is_some_and(|f| matches!(node_text(f, src).as_ref(), "require" | "import")),
            "await_expression" | "parenthesized_expression" | "as_expression" => {
                self.reads_module(v.named_child(0), src)
            }
            _ => false,
        }
    }

    /// Records what the declarator `n` in `at` hides.
    fn hide_declarator(&mut self, n: Node<'_>, at: Span, src: &[u8]) {
        let Some(nm) = n.child_by_field_name("name") else {
            return;
        };
        let value = n.child_by_field_name("value");
        let module = self.reads_module(value, src);
        let mut names = Vec::new();
        pattern_names(nm, src, &mut names);
        if module {
            self.modules.extend(names.iter().cloned());
        }
        if !names.iter().any(|x| is_class_name(x)) {
            return;
        }
        let Some(decl) = n.parent() else { return };
        // A class of a namespace, and a class value of the file, is still the class.
        let holder = holder(decl);
        if matches!(holder, Some("internal_module" | "module"))
            || at == self.root
                && (holder != Some("program") || value.is_some_and(|v| v.kind() == "class"))
        {
            return;
        }
        for x in names {
            self.hide(at, &x, !module);
        }
    }

    fn clear(&mut self, scope: Span, name: &str) {
        bind_type(self.scopes.entry(scope).or_default(), name, "");
    }

    /// `scope` takes `let`/`const`, `func` takes `var`, parameters and function names.
    /// `up` is the scope node around `n`, by its place in `order`.
    fn visit(
        &mut self,
        n: Node<'_>,
        mut scope: Span,
        mut func: Span,
        mut up: Option<usize>,
        src: &[u8],
    ) {
        let kind = n.kind();
        if is_function(kind) || is_block(kind) {
            self.order.push(ScopeNode {
                span: span(n),
                kind,
                up,
            });
            up = Some(self.order.len() - 1);
        }
        let outer = scope;
        let outer_func = func;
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
                self.hide(scope, &nm, true);
            }
            // `(r: Repo)`: a plain parameter with a simple class annotation is that class.
            if let Some(ps) = n.child_by_field_name("parameters") {
                for i in 0..ps.named_child_count() {
                    if let Some(p) = ps.named_child(i)
                        && let Some(t) = annotated_class(p, "pattern", src)
                        && let Some(id) = p.child_by_field_name("pattern")
                    {
                        let id = node_text(id, src).into_owned();
                        // Overwrite the cleared slot: `bind_type` would keep a differing second binding empty.
                        self.scopes.entry(scope).or_default().insert(id, t);
                    }
                }
            }
        } else if is_block(kind) {
            scope = span(n);
            // A `var` in a static block stays in the block.
            if kind == "class_static_block" {
                func = scope;
            }
        }
        // Function declarations are hoisted to the top of their block.
        if is_block(kind) || kind == "program" {
            self.hoist_functions(n, scope, src);
        }
        // A function or class expression's own name is bound inside it.
        if matches!(kind, "function_expression" | "generator_function" | "class")
            && let Some(nm) = n.child_by_field_name("name")
        {
            let nm = node_text(nm, src).into_owned();
            self.clear(scope, &nm);
            if kind != "class" {
                self.hide(scope, &nm, true);
            }
        }
        match kind {
            "type_parameter" => {
                self.type_params.insert(field_text(n, "name", src));
            }
            "namespace_import" => {
                if let Some(nm) = n.named_child(0) {
                    self.modules.insert(node_text(nm, src).into_owned());
                }
            }
            "variable_declaration" => {
                for i in 0..n.named_child_count() {
                    if let Some(c) = n.named_child(i)
                        && c.kind() == "variable_declarator"
                    {
                        self.vars.insert(c.start_byte());
                    }
                }
            }
            "variable_declarator" => {
                // `var` hoists to the function; `let` and `const` stay in their block.
                let is_var = self.vars.contains(&n.start_byte());
                let at = if is_var { func } else { scope };
                self.declarator(n, at, src);
                self.hide_declarator(n, at, src);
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
                        if at != self.root {
                            self.hide(at, &x, true);
                        }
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
                    self.hide(body, &x, true);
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
                    // Only a function declaration is a function: a class, enum, namespace or
                    // import alias is not.
                    let typ = if matches!(
                        kind,
                        "function_declaration" | "generator_function_declaration"
                    ) {
                        "!fn"
                    } else {
                        ""
                    };
                    bind_type(self.scopes.entry(outer).or_default(), &nm, typ);
                    // A class of the file or of a namespace is the class.
                    if is_class_name(&nm)
                        && match kind {
                            "class_declaration" | "abstract_class_declaration" => {
                                outer != self.root
                            }
                            _ => typ == "!fn" || kind == "enum_declaration",
                        }
                        && !matches!(holder(n), Some("internal_module" | "module"))
                    {
                        self.hide(outer, &nm, true);
                        if kind.ends_with("class_declaration") {
                            self.classes.entry(outer).or_default().insert(nm.clone());
                        }
                    }
                    if typ == "!fn" {
                        self.fn_decls
                            .entry(nm.clone())
                            .or_default()
                            .push(n.start_byte());
                    }
                    if typ == "!fn" && outer != outer_func {
                        self.nested_fns.entry(outer_func).or_default().insert(nm);
                    }
                }
            }
            _ => {}
        }
        for i in 0..n.child_count() {
            if let Some(c) = n.child(i) {
                self.visit(c, scope, func, up, src);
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
            let methods = self.destructured(n, nm, src);
            for x in names {
                let typ = methods.get(&x).map_or("", String::as_str);
                bind_type(self.scopes.entry(at).or_default(), &x, typ);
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
        // "!fn" marks a function value; "=name@end" an alias of `name`, valid after `end`, with
        // a chain followed to its root where it is declared.
        let typ = if !typ.is_empty() {
            typ
        } else if let Some(spec) = value.and_then(|v| local_require(n, v, src)) {
            format!("{REQUIRE}\0{spec}@{}", n.end_byte())
        } else if value.is_some_and(|v| {
            matches!(
                v.kind(),
                "arrow_function" | "function_expression" | "function" | "generator_function"
            )
        }) {
            "!fn".to_string()
        } else if let Some(v) = value.filter(|v| v.kind() == "identifier") {
            let v = node_text(v, src).into_owned();
            match self.lookup(n, &v).and_then(|t| t.strip_prefix('=')) {
                // A chain keeps the root where its alias was declared.
                Some(r) => {
                    let root = r.rsplit_once('@').map_or(v.as_str(), |(t, _)| t);
                    format!("={}@{}", root, n.end_byte())
                }
                // A value bound by a function or block around this declaration is not the
                // module-level function of that name (a `var` hoists out of its block).
                None if self.shadows(n, &v) => String::new(),
                None => format!("={}@{}", v, n.end_byte()),
            }
        } else {
            // Last resort, after the alias and function-value forms: `const r: Repo = make()`,
            // else `const r = make()` or `Class.make()` with that name no local of a function or
            // block (D-373).
            annotated_class(n, "name", src).unwrap_or_else(|| {
                value
                    .filter(|v| v.kind() == "call_expression")
                    .and_then(|v| v.child_by_field_name("function"))
                    .and_then(|f| factory_name(f, src))
                    .filter(|f| f != "require" && !self.shadows(n, factory_root(f)))
                    .map(|f| format!("{FACTORY}\0{f}"))
                    .unwrap_or_default()
            })
        };
        let nm = node_text(nm, src).into_owned();
        bind_type(self.scopes.entry(at).or_default(), &nm, &typ);
    }

    /// D-262 (#494): `const { m, k: n } = o` with `o` of a declared type: `m` and `n` hold
    /// "type\0o\0key@end" behind [`TS_DESTRUCTURED_RECV`], valid after `end`. A default, a
    /// nested pattern and a string or computed key hold nothing.
    fn destructured(&self, n: Node<'_>, pattern: Node<'_>, src: &[u8]) -> HashMap<String, String> {
        let mut out = HashMap::default();
        let Some(o) = n.child_by_field_name("value").filter(|v| {
            matches!(v.kind(), "identifier" | "this") && pattern.kind() == "object_pattern"
        }) else {
            return out;
        };
        // #430: `const { repo } = this`: the name holds the field `repo`.
        let this = o.kind() == "this";
        let recv = if this {
            THIS_FIELD.to_string()
        } else {
            let o = node_text(o, src);
            let Some(t) = self
                .lookup(n, &o)
                .and_then(|t| t.strip_prefix(TS_TYPED_RECV))
            else {
                return out;
            };
            format!("{TS_DESTRUCTURED_RECV}{t}\0{o}")
        };
        for i in 0..pattern.named_child_count() {
            let Some(p) = pattern.named_child(i) else {
                continue;
            };
            let (key, name) = match p.kind() {
                "shorthand_property_identifier_pattern" => (Some(p), Some(p)),
                "pair_pattern" => (
                    p.child_by_field_name("key")
                        .filter(|k| k.kind() == "property_identifier"),
                    p.child_by_field_name("value")
                        .filter(|v| v.kind() == "identifier"),
                ),
                _ => continue,
            };
            if let (Some(key), Some(name)) = (key, name) {
                let typ = format!("{recv}\0{}@{}", node_text(key, src), n.end_byte());
                out.insert(node_text(name, src).into_owned(), typ);
            }
        }
        out
    }

    /// The scope nodes around `call`, the innermost first.
    fn around(&self, call: Node<'_>) -> impl Iterator<Item = &ScopeNode> {
        let (start, end) = span(call);
        let last = self.order.partition_point(|o| o.span.0 <= start);
        std::iter::successors(last.checked_sub(1), |&i| self.order[i].up)
            .map(|i| &self.order[i])
            .filter(move |o| {
                o.span.1 >= end
                    // A node of the same span is `call` itself, or above or below it.
                    && (o.span != (start, end)
                        || std::iter::successors(call.parent(), |p| p.parent())
                            .take_while(|p| span(*p) == o.span)
                            .any(|p| p.kind() == o.kind))
            })
    }

    /// Whether a `function` around `n` lies inside the body that starts at `body_start`: only
    /// such a node can have a `this` of its own, and this list needs no climb to say so.
    pub(super) fn function_within(&self, n: Node<'_>, body_start: u32) -> bool {
        self.around(n)
            .take_while(|o| o.span.0 > body_start)
            .any(|o| {
                matches!(
                    o.kind,
                    "function_expression"
                        | "function"
                        | "function_declaration"
                        | "generator_function"
                )
            })
    }

    /// #925: the receiver code of a bare call of a variable `name`: [`TS_RETURNED_RECV`] when a
    /// function or block around `call` binds it, [`JS_GIVEN_RECV`] when the file does and it holds
    /// what a module gives; then the specifiers of the modules it can come from.
    pub(super) fn local_recv(&self, call: Node<'_>, name: &str, src: &[u8]) -> Option<String> {
        let scope = self.binder(call, name)?;
        let of_file = scope == self.root;
        if of_file && self.scopes[&scope][name] == "!fn" {
            return None;
        }
        let given = self.given.get_or_init(|| {
            let root = std::iter::successors(call.parent(), |p| p.parent()).last();
            self.given(root.unwrap_or(call), src)
        });
        let specs = given.get(&scope).and_then(|g| g.get(name));
        let specs = specs.map(|s| s.iter().map(String::as_str).collect::<Vec<_>>());
        if of_file && specs.is_none() {
            return None;
        }
        let code = if of_file {
            JS_GIVEN_RECV
        } else {
            TS_RETURNED_RECV
        };
        Some(format!(
            "{code}{}",
            specs.map_or(String::new(), |s| format!("\0{}", s.join("\0")))
        ))
    }

    /// The innermost scope around `n` that binds `name`.
    fn binder(&self, n: Node<'_>, name: &str) -> Option<Span> {
        self.around(n)
            .map(|o| o.span)
            .find(|s| self.scopes.get(s).is_some_and(|m| m.contains_key(name)))
    }

    /// Reads every declaration, assignment and `.then(({ f }) => ..)` of the file `root` that
    /// takes a value out of a module.
    // ponytail: a variable that holds another value too counts as well.
    fn given(&self, root: Node<'_>, src: &[u8]) -> HashMap<Span, HashMap<String, Specs>> {
        let mut out: HashMap<Span, HashMap<String, Specs>> = HashMap::default();
        // The file binds an import, but not in `scopes`: no span is its scope.
        let mut found = Vec::new();
        root.preorder(|n| {
            match n.kind() {
                "import_statement" => {
                    let from = n.child_by_field_name("source");
                    let spec = from.map(|f| unquote(&node_text(f, src)).to_string());
                    let clause = child_by_kind(n, "import_clause");
                    if let Some((spec, clause)) = spec.zip(clause) {
                        clause.preorder(|c| {
                            let name = c.child_by_field_name("alias");
                            let name = name.or_else(|| c.child_by_field_name("name"));
                            let name = match c.kind() {
                                "import_specifier" => name,
                                "identifier" => Some(c),
                                _ => return true,
                            };
                            let names = out.entry(NO_SPAN).or_default();
                            if let Some(name) = name {
                                let name = node_text(name, src).into_owned();
                                names.entry(name).or_default().insert(spec.clone());
                            }
                            false
                        });
                    }
                    return false;
                }
                "variable_declarator"
                | "assignment_expression"
                | "call_expression"
                | "function_declaration" => found.push(n),
                _ => {}
            }
            true
        });
        // Twice: a function can stand after its call.
        for _ in 0..2 {
            for n in &found {
                self.give(*n, src, &mut out);
            }
        }
        out
    }

    /// Files what `n` takes out of a module under each name it binds.
    fn give(&self, n: Node<'_>, src: &[u8], out: &mut HashMap<Span, HashMap<String, Specs>>) {
        let field = |f| n.child_by_field_name(f);
        let mut names = Vec::new();
        let (to, specs, at) = match n.kind() {
            "variable_declarator" => {
                let v = field("value").map(unparen);
                let f = v.filter(|v| is_function(v.kind()));
                let specs = f.map(|f| self.returned_specs(f, src, out));
                let specs = specs.or_else(|| v.map(|v| self.specs(v, src, out)));
                (field("name"), specs, None)
            }
            "assignment_expression" => {
                let v = field("right").map(|v| self.specs(v, src, out));
                (field("left"), v, None)
            }
            "function_declaration" => (field("name"), Some(self.returned_specs(n, src, out)), None),
            _ => {
                let then = field("function").filter(|f| field_text(*f, "property", src) == "then");
                let of = then.and_then(|f| f.child_by_field_name("object"));
                let f = field("arguments").and_then(|a| a.named_child(0));
                let Some((of, f)) = of.zip(f.filter(|f| is_function(f.kind()))) else {
                    return;
                };
                let p = f.child_by_field_name("parameters");
                let p = p.and_then(|p| p.named_child(0));
                let p = p.or_else(|| f.child_by_field_name("parameter"));
                (p, Some(self.specs(of, src, out)), Some(span(f)))
            }
        };
        let Some((to, specs)) = to.zip(specs.filter(|s| !s.is_empty())) else {
            return;
        };
        pattern_names(to, src, &mut names);
        for x in names {
            if let Some(at) = at.or_else(|| self.binder(n, &x)) {
                let names = out.entry(at).or_default();
                names.entry(x).or_default().extend(specs.iter().cloned());
            }
        }
    }

    /// The modules that the value `v` comes from.
    fn specs(
        &self,
        v: Node<'_>,
        src: &[u8],
        given: &HashMap<Span, HashMap<String, Specs>>,
    ) -> Specs {
        let of = |f| v.child_by_field_name(f);
        let first = |n: Option<Node<'_>>| n.map(|n| self.specs(n, src, given));
        let found = match v.kind() {
            "identifier" => {
                let name = node_text(v, src);
                let at = self.binder(v, &name).unwrap_or(NO_SPAN);
                given.get(&at).and_then(|g| g.get(name.as_ref())).cloned()
            }
            "member_expression" | "subscript_expression" => first(of("object")),
            "await_expression"
            | "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "non_null_expression" => first(v.named_child(0)),
            "ternary_expression" => {
                let of = [of("consequence"), of("alternative")];
                let of = of.into_iter().flatten();
                Some(of.flat_map(|x| self.specs(x, src, given)).collect())
            }
            // `f<typeof import('./m')>('./m')` parses as `f < typeof .. > ('./m')`.
            "binary_expression" => {
                let lt = of("left").filter(|l| l.kind() == "binary_expression");
                let f = lt.and_then(|l| l.child_by_field_name("left"));
                let f = f.map(|f| match f.kind() {
                    "await_expression" => f.named_child(0).unwrap_or(f),
                    _ => f,
                });
                let actual = f.is_some_and(|f| {
                    let p = field_text(f, "property", src);
                    matches!(p.as_str(), "requireActual" | "importActual")
                });
                let arg = of("right").filter(|_| actual).map(unparen);
                arg.map(|a| Specs::from([literal(a, src)]))
            }
            "call_expression" => {
                let arg = of("arguments").and_then(|a| a.named_child(0));
                // The grammar reads `await f<T>(x)` as a call of `await f`.
                let f = of("function").map(|f| match f.kind() {
                    "await_expression" => f.named_child(0).unwrap_or(f),
                    _ => f,
                });
                let f = f.map(|f| (f, node_text(f, src)));
                match f {
                    Some((f, name)) if f.kind() != "member_expression" => {
                        if matches!(name.as_ref(), "require" | "import") {
                            arg.map(|a| Specs::from([literal(a, src)]))
                        } else {
                            first(Some(f))
                        }
                    }
                    Some((f, name)) => {
                        match (field_text(f, "property", src).as_str(), arg) {
                            ("requireActual" | "importActual", Some(a)) => {
                                Some(Specs::from([literal(a, src)]))
                            }
                            // `import('./m').then((m) => m.f)`
                            ("then" | "bind", _) => first(f.child_by_field_name("object")),
                            ("all", Some(a)) if name == "Promise.all" && a.kind() == "array" => {
                                let of =
                                    (0..a.named_child_count()).filter_map(|i| a.named_child(i));
                                Some(of.flat_map(|x| self.specs(x, src, given)).collect())
                            }
                            _ => None,
                        }
                    }
                    None => None,
                }
            }
            _ => None,
        };
        found.unwrap_or_default()
    }

    /// The modules that what the function `f` returns comes from.
    fn returned_specs(
        &self,
        f: Node<'_>,
        src: &[u8],
        given: &HashMap<Span, HashMap<String, Specs>>,
    ) -> Specs {
        let mut values = Vec::new();
        match f.child_by_field_name("body") {
            Some(b) if b.kind() == "statement_block" => returns(b, &mut values),
            b => values.push(b),
        }
        let values = values.into_iter().flatten();
        values.flat_map(|v| self.specs(v, src, given)).collect()
    }

    /// What `name` holds at `call`: the innermost scope that binds it decides; `None` when that
    /// binding is not one value.
    fn lookup(&self, call: Node<'_>, name: &str) -> Option<&str> {
        if self.assigned.contains(name) {
            return None;
        }
        self.around(call)
            .find_map(|o| self.scopes.get(&o.span)?.get(name))
            .map(String::as_str)
            .filter(|t| !t.is_empty())
    }

    /// Whether the innermost scope that binds `name` at `call` hides a class of that name:
    /// `Some(true)` for a value of the file itself or a class of a function or block, which can
    /// have members in this file, `Some(false)` for another value of a function or block.
    pub(super) fn hides(&self, call: Node<'_>, name: &str) -> Option<bool> {
        self.around(call)
            .find_map(|o| {
                let hides = self.hides.get(&o.span)?.get(name)?;
                let class = self.classes.get(&o.span).is_some_and(|c| c.contains(name));
                Some((o.kind == "program" || class, *hides))
            })
            .filter(|(_, hides)| *hides)
            .map(|(top, _)| top)
    }

    /// The class `name` holds at `call`, or `None` when the innermost scope that binds it does
    /// not bind it to exactly one class.
    pub(super) fn type_of(&self, call: Node<'_>, name: &str) -> Option<&str> {
        self.lookup(call, name).filter(|t| {
            !t.starts_with('=')
                && *t != "!fn"
                && !t.starts_with(TS_DESTRUCTURED_RECV)
                && !t.starts_with(THIS_FIELD)
                && !t.starts_with(REQUIRE)
                && !t.starts_with(FACTORY)
        })
    }

    /// The function whose result `name` holds at `call`, when nothing assigns that function.
    pub(super) fn factory_of(&self, call: Node<'_>, name: &str) -> Option<&str> {
        let f = self.lookup(call, name)?.strip_prefix(FACTORY)?;
        f.strip_prefix('\0')
            .filter(|f| !self.assigned.contains(factory_root(f)))
    }

    /// The class `T` when the function `f`, called `name`, is no generator and no `async`
    /// function, and every one of its `return`s is `new T()` ([`made`]), `T` being no local of `f`.
    pub(super) fn returned_class(&self, f: Node<'_>, name: &str, src: &[u8]) -> Option<String> {
        if f.kind().starts_with("generator")
            || (0..f.child_count()).any(|i| f.child(i).is_some_and(|c| c.kind() == "async"))
            || self.assigned.contains(name)
        {
            return None;
        }
        let body = f.child_by_field_name("body")?;
        let mut values = Vec::new();
        if body.kind() == "statement_block" {
            returns(body, &mut values);
        } else {
            values.push(Some(body));
        }
        let mut class: Option<String> = None;
        let (mut news, mut kept) = (Vec::new(), Vec::new());
        for v in values {
            made(v?, src, &mut news, &mut kept)?;
        }
        for v in news {
            let c = v
                .child_by_field_name("constructor")
                .filter(|c| c.kind() == "identifier")?;
            let c = node_text(c, src).into_owned();
            if self.shadows(v, &c) || class.as_ref().is_some_and(|x| *x != c) {
                return None;
            }
            class = Some(c);
        }
        (kept.iter().all(|x| self.kept_class(*x, src) == class)).then_some(class)?
    }

    /// The one class that `x`, read in a function, can hold: a variable the file declares, or a
    /// property of the class around it (`this.x`, `C.x`) that no base can hold.
    fn kept_class(&self, x: Node<'_>, src: &[u8]) -> Held {
        let mut up = std::iter::successors(x.parent(), |p| p.parent());
        let key = if x.kind() == "identifier" {
            let name = node_text(x, src);
            self.around(x)
                .any(|o| (self.scopes.get(&o.span)).is_some_and(|m| m.contains_key(name.as_ref())))
                .then(|| name.into_owned())?
        } else {
            let o = x
                .child_by_field_name("object")
                .filter(|_| x.kind() == "member_expression")?;
            let class = up.find(|p| {
                matches!(
                    p.kind(),
                    "class" | "class_declaration" | "abstract_class_declaration"
                )
            })?;
            let name = field_text(x, "property", src);
            let body = class.child_by_field_name("body")?;
            let declares = |i| {
                body.named_child(i).is_some_and(|f| {
                    ["name", "property"]
                        .iter()
                        .any(|k| field_text(f, k, src) == name)
                })
            };
            let own = child_by_kind(class, "class_heritage").is_none()
                || (0..body.named_child_count()).any(declares);
            let this = o.kind() == "this"
                || o.kind() == "identifier"
                    && node_text(o, src) == field_text(class, "name", src)
                    && !self.shadows(x, &node_text(o, src));
            (own && this).then(|| format!(".{name}"))?
        };
        self.held
            .get_or_init(|| self.held(up.last().unwrap_or(x), src))
            .get(&key)?
            .clone()
    }

    /// Reads every binding and assignment of the file `root`, by name alone: a parameter `x`
    /// anywhere makes every `x` hold anything.
    fn held(&self, root: Node<'_>, src: &[u8]) -> HashMap<String, Held> {
        let mut out: HashMap<String, Held> = HashMap::default();
        root.preorder(|n| {
            let field = |f| n.child_by_field_name(f);
            let mut keys = Vec::new();
            let mut holds = None;
            let mut store = |to: Option<Node<'_>>, v: Option<Held>| {
                let Some(to) = to.map(unparen) else { return };
                target_keys(to, src, &mut keys);
                if !matches!(to.kind(), "object_pattern" | "array_pattern") {
                    holds = v.flatten();
                }
            };
            let value =
                |f| Some(field(f).map_or(Some(String::new()), |v| self.value_class(v, src)));
            match n.kind() {
                "variable_declarator" => {
                    let up = n.parent().and_then(|p| p.parent());
                    let ambient = up.is_some_and(|p| p.kind() == "ambient_declaration");
                    store(field("name"), value("value").filter(|_| !ambient));
                }
                "assignment_expression" => store(field("left"), value("right")),
                "augmented_assignment_expression" => {
                    let op = field("operator").map(|o| node_text(o, src));
                    let sets = matches!(op.as_deref(), Some("||=" | "??=" | "&&="));
                    store(field("left"), value("right").filter(|_| sets));
                }
                "update_expression" => store(field("argument"), None),
                "for_in_statement" => store(field("left"), None),
                "catch_clause" => store(field("parameter"), None),
                "field_definition" | "public_field_definition" => {
                    let name = field("property").or_else(|| field("name"));
                    keys.extend(name.map(|p| format!(".{}", unquote(&node_text(p, src)))));
                    holds = value("value").flatten();
                }
                k => {
                    if k == "method_definition" {
                        keys.push(format!(".{}", field_text(n, "name", src)));
                    }
                    if is_function(k) {
                        for p in ["parameters", "parameter"].into_iter().filter_map(field) {
                            target_keys(p, src, &mut keys);
                        }
                    }
                }
            }
            for k in keys {
                let had = out.entry(k).or_insert_with(|| Some(String::new()));
                *had = match (had.take(), &holds) {
                    (Some(a), Some(b)) if a.is_empty() || a == *b => Some(b.clone()),
                    (Some(a), Some(b)) if b.is_empty() => Some(a),
                    _ => None,
                };
            }
            true
        });
        out
    }

    /// The [`Held`] of a variable that takes the value `v`.
    fn value_class(&self, v: Node<'_>, src: &[u8]) -> Held {
        let v = unparen(v);
        if matches!(node_text(v, src).as_ref(), "null" | "undefined") {
            return Some(String::new());
        }
        let c = v
            .child_by_field_name("constructor")
            .filter(|c| v.kind() == "new_expression" && c.kind() == "identifier")?;
        let c = node_text(c, src);
        (!self.shadows(v, &c)).then(|| c.into_owned())
    }

    /// The specifier `name` was bound to by a `require` in a function or block around `call`.
    pub(super) fn require_of(&self, call: Node<'_>, name: &str) -> Option<&str> {
        let t = self.lookup(call, name)?.strip_prefix(REQUIRE)?;
        let (spec, end) = t.strip_prefix('\0')?.rsplit_once('@')?;
        (end.parse::<u32>().ok()? <= call.start_byte()).then_some(spec)
    }

    /// The `this` field that `name`, destructured from `this` before `call`, holds there.
    pub(super) fn field_of(&self, call: Node<'_>, name: &str) -> Option<&str> {
        let t = self.lookup(call, name)?.strip_prefix(THIS_FIELD)?;
        let (key, end) = t.strip_prefix('\0')?.rsplit_once('@')?;
        (end.parse::<u32>().ok()? <= call.start_byte()).then_some(key)
    }

    /// Whether the innermost scope that binds `name` at `call` binds it to a function.
    pub(super) fn is_fn(&self, call: Node<'_>, name: &str) -> bool {
        self.lookup(call, name) == Some("!fn")
    }

    /// The receiver code and the method that `name`, destructured from a typed receiver before
    /// `call`, holds there.
    pub(super) fn method_of(&self, call: Node<'_>, name: &str) -> Option<(&str, &str)> {
        let t = self.lookup(call, name)?;
        let (recv, key) = t
            .starts_with(TS_DESTRUCTURED_RECV)
            .then_some(t)?
            .rsplit_once('\0')?;
        let (key, end) = key.rsplit_once('@')?;
        (end.parse::<u32>().ok()? <= call.start_byte()).then_some((recv, key))
    }

    /// The function `name` aliases at `call` (`const h = helper`; a chain was followed to its
    /// root where it is declared): the alias must be declared before the call, and the target
    /// must be no local of a function or block around the call (a parameter, a local value or a
    /// nested function) and, when the file declares it at module level, a function. Upstream's
    /// `ts_local_alias_at` (`engine.py:9592-9618`) takes a module-level function declared
    /// before the call.
    pub(super) fn alias_of(&self, call: Node<'_>, name: &str) -> Option<String> {
        let rest = self.lookup(call, name)?.strip_prefix('=')?;
        let (target, end) = rest.rsplit_once('@')?;
        let module_kind = self.scopes.get(&self.root).and_then(|m| m.get(target));
        let ok = end.parse::<u32>().ok()? <= call.start_byte()
            && !self.assigned.contains(target)
            && !self.shadows(call, target)
            && !self.nested_declares(call, target)
            && module_kind.is_none_or(|t| t == "!fn");
        ok.then(|| target.to_string())
    }

    /// Whether a function around `call` (or the file) declares a function `name` in a nested
    /// block: which function a bare `name` is then depends on the block, so it is not one.
    fn nested_declares(&self, call: Node<'_>, name: &str) -> bool {
        // The outermost function around the call: any declaration of `name` inside it, at any
        // depth (block, arrow, function expression, method), makes `name` ambiguous.
        let outer = self
            .around(call)
            .filter(|o| is_function(o.kind) && o.kind != "program")
            .last();
        if let Some(ScopeNode { span: (lo, hi), .. }) = outer {
            return self
                .fn_decls
                .get(name)
                .is_some_and(|v| v.iter().any(|s| s > lo && s < hi));
        }
        self.nested_fns
            .get(&self.root)
            .is_some_and(|s| s.contains(name))
    }

    /// Whether the innermost function or block that binds `name` at `call` gives it a value
    /// that comes from no module.
    pub(super) fn own_value(&self, call: Node<'_>, name: &str, src: &[u8]) -> bool {
        self.shadows(call, name)
            && self.local_recv(call, name, src).as_deref() == Some(TS_RETURNED_RECV)
    }

    /// Whether a function or block around `call` binds `name` itself (a parameter, a local, a
    /// catch or loop variable): then `name` is not the module-level one.
    pub(super) fn shadows(&self, call: Node<'_>, name: &str) -> bool {
        self.around(call).filter(|o| o.kind != "program").any(|o| {
            self.scopes
                .get(&o.span)
                .is_some_and(|m| m.contains_key(name))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #371: `around` gives the scope nodes a climb by `Node::parent` gives, at every node.
    #[test]
    fn around_is_the_climb_to_the_root() {
        // The second file is one function: its span is that of the `program`.
        for src in [
            "import x from 'x';\nclass A { static { var s = 1; } m(p) { for (const i of p) { i(); } } }\n\
             const f = (a) => a.map(function g(b) { return b ? class {} : () => () => b; });\n\
             switch (f) { case 1: { try { x(); } catch (e) { e(); } } }\n",
            "function f() { return () => f }",
            "() => {}",
        ] {
            let lang = arborist_grammars::javascript::language();
            crate::ts::parse(src.as_bytes(), lang, |root| {
                let news = JsNews::build(root, src.as_bytes());
                root.preorder(|n| {
                    let climb: Vec<_> = std::iter::successors(n.parent(), |p| p.parent())
                        .filter(|p| is_function(p.kind()) || is_block(p.kind()))
                        .map(|p| (span(p), p.kind()))
                        .collect();
                    let got: Vec<_> = news.around(n).map(|o| (o.span, o.kind)).collect();
                    assert_eq!(got, climb, "{} {:?} in {src}", n.kind(), span(n));
                    true
                });
            })
            .expect("parses");
        }
    }
}
