//! Port of `zig.go`: functions, container types (struct/enum/union/opaque) plus their
//! methods, `@import` dependencies, and call edges out of a .zig file.
//!
//! Zig has no dedicated class/import statements: types are values bound by a `const`, e.g.
//! `const Foo = struct { ... }`, and imports are `const std = @import("std")`. So a top-level
//! definition is a variable_declaration whose value is a container declaration or an @import
//! builtin, and a method is a function_declaration nested inside a container body.

use std::sync::OnceLock;

use arborist::Node;

use super::builder::{
    Builder, full_recv_text, line, node_text, parse_root, short_text, walk, walk_kinds,
};
use super::extract::{Def, Result};
use super::golang::{field_text, unquote};
use super::lua::child_by_kind;
use crate::fasthash::{HashMap, HashSet};
use crate::model::{Confidence, Edge, Relation};

/// Go `extractZig`: `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_zig(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, arborist_grammars::zig::language(), |root| {
        let mut b = Builder::new(rel);
        let mut s = Scan::default();
        // The top-level types first: they keep the plain id over a nested namesake.
        for n in (0..root.child_count()).filter_map(|i| root.child(i)) {
            if n.kind() == "variable_declaration"
                && zig_var_value(n).is_some_and(|v| is_type_decl(v.kind()))
            {
                let id = b.plain_id(&[&zig_var_name(n, src)]);
                s.parent.insert(id, b.file_id.clone());
            }
        }
        let file = b.file_id.clone();
        s.fields(root, &file, src);
        zig_top(&mut b, &mut s, root, src);
        zig_calls(&mut b, &s, src);
        b.res
    })
}

/// The declarations under `parent`. Upstream's generic `walk` (`zig.py:86-155`) recurses into
/// every node but a function and a variable declaration: an `ERROR` node, a `comptime` or
/// `test` block, so `_ = @import("x.zig")` there is an import too.
fn zig_top<'t>(b: &mut Builder, s: &mut Scan<'t>, parent: Node<'t>, src: &[u8]) {
    for i in 0..parent.child_count() {
        let Some(n) = parent.child(i) else { continue };
        match n.kind() {
            "function_declaration" => zig_func(b, s, n, src),
            "variable_declaration" => {
                let file = b.file_id.clone();
                zig_var_decl(b, s, n, &file, src);
            }
            _ => zig_top(b, s, n, src),
        }
    }
}

/// Go `zigFunc`: records a top-level function definition and the calls in its body.
fn zig_func<'t>(b: &mut Builder, s: &mut Scan<'t>, n: Node<'t>, src: &[u8]) {
    let name = field_text(n, "name", src);
    if name.is_empty() {
        return;
    }
    let id = b.id(&[&name]);
    b.def(&id, &name, &format!("{name}()"), line(n));
    let file = b.file_id.clone();
    s.function(n, &name, id, file);
}

/// Go `zigVarDecl`: handles a `const`/`var` binding. If its value is a container declaration
/// it becomes a type (with nested methods); if its value is an `@import("...")` it becomes an
/// import. `scope` is the file or the type that holds the binding.
fn zig_var_decl<'t>(b: &mut Builder, s: &mut Scan<'t>, n: Node<'t>, scope: &str, src: &[u8]) {
    let name = zig_var_name(n, src);
    if name.is_empty() {
        return;
    }
    let Some(val) = zig_var_value(n) else {
        return;
    };
    if !is_type_decl(val.kind())
        && let Some(d) = binding(n)
    {
        s.decls.entry((scope.into(), name.clone())).or_insert(d);
    }
    match val.kind() {
        "struct_declaration" | "enum_declaration" | "union_declaration" | "opaque_declaration" => {
            // D-202: a type found past an `ERROR` has methods labelled `.name()` as upstream
            // writes them (no `labels differ`).
            let past_err = child_by_kind(n, "ERROR").is_some();
            let id = type_id(b, s, &name, scope);
            zig_type(b, s, &id, &name, val, past_err, src)
        }
        "error_set_declaration" => {
            // Upstream `zig.py:173-199`: the type plus a `case_of` member per identifier.
            let type_id = type_id(b, s, &name, scope);
            b.def(&type_id, &name, &name, line(n));
            for i in 0..val.child_count() {
                let Some(c) = val.child(i).filter(|c| c.kind() == "identifier") else {
                    continue;
                };
                let mname = node_text(c, src);
                if !mname.is_empty() {
                    b.enum_member(&type_id, &mname, line(c), false, false);
                }
            }
        }
        "builtin_function" => {
            let spec = zig_import_spec(val, src);
            if !spec.is_empty() {
                b.imp(&spec, line(n));
            }
        }
        _ => {}
    }
}

/// The id of the type `name` declared in `scope`, as upstream `add_container`: a top-level
/// type, else the first nested one, keeps the plain id and any other is qualified by its owner.
fn type_id<'t>(b: &Builder, s: &mut Scan<'t>, name: &str, scope: &str) -> String {
    let plain = b.plain_id(&[name]);
    let first = s.parent.entry(plain).or_insert_with(|| scope.into());
    let id = if first != scope && scope != b.file_id {
        b.child_id(scope, name)
    } else {
        b.id(&[name])
    };
    s.parent.entry(id.clone()).or_insert_with(|| scope.into());
    s.decls
        .insert((scope.into(), name.into()), Decl::Type(id.clone()));
    id
}

/// Go `zigType`: records a container type definition and each method (a function_declaration
/// directly inside the container body) scoped under it.
fn zig_type<'t>(
    b: &mut Builder,
    s: &mut Scan<'t>,
    type_id: &str,
    name: &str,
    container: Node<'t>,
    past_err: bool,
    src: &[u8],
) {
    b.def(type_id, name, name, line(container));
    s.fields(container, type_id, src);
    // Another file cannot name the methods of a nested type by their ids (D-1121).
    let nested = s.parent.get(type_id).is_some_and(|p| *p != b.file_id);

    // Upstream `zig.py:90-117`: the `container_field` members of an enum or tagged union
    // (`union(enum)`, `union(Tag)`: a `(` child) are cases; a bare union's or struct's are not.
    let cases = zig_has_cases(container);
    // The ids a nested type can take here: a case of that id (`resize` beside `Resize`) claims
    // its spelling, so whichever comes second is salted.
    let types: HashSet<String> = (0..container.child_count())
        .filter_map(|i| container.child(i))
        .filter(|m| {
            m.kind() == "variable_declaration"
                && zig_var_value(*m).is_some_and(|v| is_type_decl(v.kind()))
        })
        .map(|m| crate::idutil::make_id(&[type_id, &zig_var_name(m, src)]))
        .collect();
    for i in 0..container.child_count() {
        let Some(m) = container.child(i) else {
            continue;
        };
        if cases && m.kind() == "container_field" {
            zig_case(b, &types, type_id, m, src);
            continue;
        }
        if m.kind() == "container_field" {
            zig_anon_cases(b, &types, type_id, m, src);
            continue;
        }
        if m.kind() == "variable_declaration" {
            // Upstream's recursion reaches a container nested in this one.
            zig_var_decl(b, s, m, type_id, src);
            continue;
        }
        if m.kind() != "function_declaration" {
            continue;
        }
        let mname = field_text(m, "name", src);
        if mname.is_empty() {
            continue;
        }
        let mid = b.child_id(type_id, &mname);
        let owner = if past_err { "" } else { name };
        b.add_node(&mid, &format!("{owner}.{mname}()"), line(m));
        b.res.edges.push(Edge {
            source: type_id.into(),
            target: (&mid).into(),
            relation: Relation::METHOD,
            confidence: Confidence::EXTRACTED,
            source_file: b.src,
            source_location: line(m),
            ..Edge::default()
        });
        // Register under the bare method name so `x.method()` call sites resolve.
        b.res.defs.push(Def {
            id: (&mid).into(),
            name: mname.as_str().into(),
            file: (&b.file).into(),
            private: nested,
            ..Def::default()
        });
        s.function(m, &mname, mid, type_id.into());
    }
}

/// Whether `container`'s `container_field`s are cases: an enum, or a tagged union
/// (`union(enum)`, `union(Tag)`: a `(` child). A bare union's or struct's are not.
fn zig_has_cases(container: Node<'_>) -> bool {
    container.kind() == "enum_declaration"
        || (container.kind() == "union_declaration"
            && (0..container.child_count())
                .any(|i| container.child(i).is_some_and(|c| c.kind() == "(")))
}

/// A case member `m` of the enum `type_id`.
fn zig_case(b: &mut Builder, types: &HashSet<String>, type_id: &str, m: Node<'_>, src: &[u8]) {
    let mname = match m.child_by_field_name("name") {
        Some(n) => node_text(n, src).into_owned(),
        None => (0..m.child_count())
            .filter_map(|j| m.child(j))
            .find(|c| c.kind() == "identifier")
            .map(|c| node_text(c, src).into_owned())
            .unwrap_or_default(),
    };
    if !mname.is_empty() {
        // Salted only where a nested type has the id; case twins still share a node (D-182).
        let typed = types.contains(&crate::idutil::make_id(&[type_id, &mname]));
        b.enum_member(type_id, &mname, line(m), typed, false);
    }
}

/// An anonymous enum in a field's type (`kind: enum { lo, hi }`): upstream's recursion reaches
/// its members with the enclosing container as parent, so they are cases of `type_id`.
fn zig_anon_cases(
    b: &mut Builder,
    types: &HashSet<String>,
    type_id: &str,
    n: Node<'_>,
    src: &[u8],
) {
    for i in 0..n.child_count() {
        let Some(c) = n.child(i) else { continue };
        if c.kind() == "enum_declaration" || c.kind() == "union_declaration" {
            if zig_has_cases(c) {
                for j in 0..c.child_count() {
                    if let Some(m) = c.child(j).filter(|m| m.kind() == "container_field") {
                        zig_case(b, types, type_id, m, src);
                    }
                }
            }
        } else {
            zig_anon_cases(b, types, type_id, c, src);
        }
    }
}

/// Go `zigVarName`: the bound name of a variable_declaration: the leading `identifier` child
/// (the `:` type and any alignment clauses come after it).
fn zig_var_name(n: Node<'_>, src: &[u8]) -> String {
    for i in 0..n.child_count() {
        let Some(c) = n.child(i) else { continue };
        if c.kind() == "identifier" {
            return node_text(c, src).into_owned();
        }
    }
    String::new()
}

/// Go `zigVarValue`: the value expression of a variable_declaration (the node after `=`),
/// skipping the name identifier, the `type` field, and the alignment/section metadata that can
/// precede it.
fn zig_var_value(n: Node<'_>) -> Option<Node<'_>> {
    let type_field = n.child_by_field_name("type");
    let mut seen_name = false;
    for i in 0..n.child_count() {
        let Some(c) = n.child(i) else { continue };
        if !c.is_named() {
            continue;
        }
        if type_field.is_some_and(|t| c.equals(t)) {
            continue;
        }
        match c.kind() {
            "identifier" => {
                if !seen_name {
                    seen_name = true;
                    continue;
                }
                return Some(c);
            }
            // D-202: upstream scans every child for the value (`zig.py:145-152`), so an `ERROR`
            // between the name and the value (`const Err\0r = error{ Foo };`) is no value.
            "byte_alignment" | "address_space" | "link_section" | "string" | "ERROR" => continue,
            _ => {}
        }
        return Some(c);
    }
    None
}

/// Go `zigImportSpec`: the imported path for an `@import("path")` builtin, or "" if the
/// builtin is something else.
fn zig_import_spec(bf: Node<'_>, src: &[u8]) -> String {
    let mut ident = None;
    let mut args = None;
    for i in 0..bf.child_count() {
        let Some(c) = bf.child(i) else { continue };
        match c.kind() {
            "builtin_identifier" => ident = Some(c),
            "arguments" => args = Some(c),
            _ => {}
        }
    }
    let (Some(ident), Some(args)) = (ident, args) else {
        return String::new();
    };
    if node_text(ident, src) != "@import" {
        return String::new();
    }
    let mut spec = String::new();
    walk(Some(args), |c| {
        if !spec.is_empty() {
            return false;
        }
        if c.kind() == "string" {
            spec = unquote(&node_text(c, src));
            return false;
        }
        true
    });
    spec
}

/// Go `zigCallKinds`.
static ZIG_CALL_KINDS: OnceLock<u32> = OnceLock::new();

/// Go `zigCalls`: walks each function body and records each call site. Direct calls (`f()`)
/// record the identifier. A `x.f()` call goes by the type of `x` (upstream `zig.py`
/// `member_target`): a type of this file takes the edge here; a value of another module goes
/// to the resolver under its type name; a value of unknown type gets nothing (D-1121).
fn zig_calls<'t>(b: &mut Builder, s: &Scan<'t>, src: &[u8]) {
    let mask = *ZIG_CALL_KINDS.get().expect("register_kinds");
    let mut t = Types::new(s, src);
    for f in &s.fns {
        let body = f.node.child_by_field_name("body");
        if body.is_none() {
            continue;
        }
        t.bind_locals(f.node);
        walk_kinds(body, mask, |c| {
            let Some(func) = c.child_by_field_name("function") else {
                return true;
            };
            match func.kind() {
                "identifier" => b.call(&f.id, &node_text(func, src), line(c)),
                "field_expression" => {
                    if let Some(m) = func.child_by_field_name("member") {
                        zig_member_call(b, &mut t, f, c, func, m);
                    }
                }
                _ => {}
            }
            true
        });
    }
}

fn zig_member_call<'t>(
    b: &mut Builder,
    t: &mut Types<'_, 't>,
    f: &Fn<'t>,
    call: Node<'t>,
    func: Node<'t>,
    member: Node<'t>,
) {
    let src = t.src;
    let callee = node_text(member, src);
    let object = func.child_by_field_name("object");
    // `var l: Lexer = try .init();`: the annotation names the receiver.
    let receiver = object.or_else(|| t.annotated.get(&call.start_byte()).copied());
    let text = full_recv_text(Some(func), Some(member), src);
    match receiver.and_then(|r| t.resolve(r, &f.scope, 0)) {
        Some(Ty::Local(owner)) => {
            let target = t.s.methods.get(&(owner, callee.into_owned()));
            // Upstream and D-400: Zig keeps no edge of a function to itself.
            if let Some(target) = target.filter(|id| **id != f.id) {
                b.res.edges.push(Edge {
                    source: (&f.id).into(),
                    target: target.into(),
                    relation: Relation::CALLS,
                    confidence: Confidence::EXTRACTED,
                    source_file: b.src,
                    source_location: line(call),
                    ..Edge::default()
                });
            }
        }
        Some(Ty::Std) => {}
        // The resolver binds it in that file only; a type of no `.zig` path binds nowhere.
        Some(Ty::Value(Import {
            spec: Some(spec),
            name,
        })) => {
            let name = name.unwrap_or_default();
            let recv = format!("{ZIG_IMPORTED_RECV}{spec}{ZIG_IMPORTED_RECV}{name}");
            b.call_recv(&f.id, &callee, &recv, line(call));
        }
        Some(Ty::Value(_)) => {}
        Some(Ty::Module(_)) => b.call_recv(&f.id, &callee, &short_text(text), line(call)),
        // An unknown receiver that is written as a type (`Lexer(u8).init()`) still names one.
        None => {
            let tail = text.rsplit('.').next().unwrap_or("");
            if object.is_some() && tail.starts_with(gostd::unicode::is_upper) {
                b.call_recv(&f.id, &callee, &short_text(text), line(call));
            }
        }
    }
}

/// What a receiver expression names or holds.
#[derive(Clone)]
enum Ty {
    /// A type of this file, by id.
    Local(String),
    /// `std`, `builtin`, C or a type without nodes: no method of the corpus is the target.
    Std,
    /// A path into another module.
    Module(Import),
    /// A value whose type another module declares.
    Value(Import),
}

#[derive(Clone)]
struct Import {
    /// The `@import` path when it names a `.zig` file.
    spec: Option<String>,
    /// The names after the `@import`, joined by `.`.
    name: Option<String>,
}

/// Marks a `Call::recv` as `<mark>spec<mark>Type`: a value of a type of the file `spec`.
pub(super) const ZIG_IMPORTED_RECV: char = '\u{3}';

/// The blocks of one name that are looked through for the innermost one that holds a use.
const ZIG_BLOCK_HOPS: usize = 64;

/// A parameter, local or capture, visible in `start..end`.
struct Local<'t> {
    start: u32,
    end: u32,
    /// The nearest entry of the same name whose block holds this one.
    up: Option<usize>,
    decl: Option<Decl<'t>>,
}

/// What a name of a scope or a block stands for.
enum Decl<'t> {
    Type(String),
    /// The type annotation (`typed`) or the value.
    Expr {
        node: Node<'t>,
        typed: bool,
    },
}

struct Fn<'t> {
    node: Node<'t>,
    id: String,
    /// The file or the type that holds the function.
    scope: String,
}

/// The names of a file, by (scope id, name). The file is a scope too: a Zig file is a struct.
#[derive(Default)]
struct Scan<'t> {
    decls: HashMap<(String, String), Decl<'t>>,
    fields: HashMap<(String, String), Decl<'t>>,
    parent: HashMap<String, String>,
    methods: HashMap<(String, String), String>,
    returns: HashMap<(String, String), Node<'t>>,
    fns: Vec<Fn<'t>>,
}

impl<'t> Scan<'t> {
    fn function(&mut self, node: Node<'t>, name: &str, id: String, scope: String) {
        let key = (scope.clone(), name.to_string());
        if let Some(t) = node.child_by_field_name("type") {
            self.returns.insert(key.clone(), t);
        }
        self.methods.insert(key, id.clone());
        self.fns.push(Fn { node, id, scope });
    }

    fn fields(&mut self, container: Node<'t>, scope: &str, src: &[u8]) {
        let cases = container.kind() == "enum_declaration";
        for i in 0..container.child_count() {
            let Some(c) = container.child(i).filter(|c| c.kind() == "container_field") else {
                continue;
            };
            let Some(name) = c.child_by_field_name("name").or_else(|| {
                (0..c.child_count())
                    .filter_map(|j| c.child(j))
                    .find(|n| n.kind() == "identifier")
            }) else {
                continue;
            };
            let decl = if cases {
                Decl::Type(scope.into())
            } else {
                match c.child_by_field_name("type") {
                    Some(node) if !is_type_decl(node.kind()) => Decl::Expr { node, typed: true },
                    _ => continue,
                }
            };
            let key = (scope.to_string(), node_text(name, src).into_owned());
            self.fields.insert(key, decl);
        }
    }
}

/// The annotation, else the value, of a variable_declaration.
fn binding(n: Node<'_>) -> Option<Decl<'_>> {
    match n.child_by_field_name("type") {
        Some(node) => Some(Decl::Expr { node, typed: true }),
        None => zig_var_value(n).map(|node| Decl::Expr { node, typed: false }),
    }
}

/// ponytail: bounds alias and member chains (`const a = a.b;` too); a longer one is unknown.
const ZIG_TYPE_DEPTH: u32 = 32;

/// The most nodes of the arguments of a `std` call searched for a type of this file.
const ZIG_ARG_NODES: usize = 256;

struct Types<'a, 't> {
    s: &'a Scan<'t>,
    src: &'a [u8],
    /// The parameters, locals and captures of the function in hand, by name, in block order.
    locals: HashMap<String, Vec<Local<'t>>>,
    /// The outermost types declared inside the function in hand, in source order.
    local_types: Vec<(u32, u32)>,
    /// `var l: T = .init()`: the annotation, by the start of the call.
    annotated: HashMap<u32, Node<'t>>,
    memo: HashMap<(u32, u32, &'static str), Option<Ty>>,
}

impl<'a, 't> Types<'a, 't> {
    fn new(s: &'a Scan<'t>, src: &'a [u8]) -> Self {
        Types {
            s,
            src,
            locals: HashMap::default(),
            local_types: Vec::new(),
            annotated: HashMap::default(),
            memo: HashMap::default(),
        }
    }

    /// One walk that carries the parents down: `Node::parent` walks from the root.
    fn bind_locals(&mut self, func: Node<'t>) {
        self.locals.clear();
        self.local_types.clear();
        self.annotated.clear();
        let mut kids = Vec::new();
        // node, parent, grandparent, inside a local type
        let mut stack = vec![(func, None::<Node<'t>>, None::<Node<'t>>, false)];
        while let Some((n, parent, grandparent, mut in_type)) = stack.pop() {
            match n.kind() {
                "parameter" => {
                    if let (Some(name), Some(block)) = (n.child_by_field_name("name"), grandparent)
                    {
                        let name = node_text(name, self.src).into_owned();
                        let decl = n
                            .child_by_field_name("type")
                            .map(|node| Decl::Expr { node, typed: true });
                        self.bind(name, block, decl);
                    }
                }
                "variable_declaration" => {
                    if let Some(block) = parent {
                        self.bind(zig_var_name(n, self.src), block, binding(n));
                    }
                    if let (Some(ty), Some(mut value)) =
                        (n.child_by_field_name("type"), zig_var_value(n))
                    {
                        if value.kind() == "try_expression"
                            && let Some(inner) = value.named_child(0)
                        {
                            value = inner;
                        }
                        self.annotated.insert(value.start_byte(), ty);
                    }
                }
                "payload" => {
                    if let Some(block) = parent {
                        kids.clear();
                        n.named_children(&mut kids);
                        for c in &kids {
                            self.bind(node_text(*c, self.src).into_owned(), block, None);
                        }
                    }
                }
                k if is_type_decl(k) && !in_type => {
                    self.local_types.push((n.start_byte(), n.end_byte()));
                    in_type = true;
                }
                _ => {}
            }
            kids.clear();
            n.named_children(&mut kids);
            stack.extend(kids.iter().map(|c| (*c, Some(n), parent, in_type)));
        }
        self.local_types.sort_by_key(|r| r.0);
        for v in self.locals.values_mut() {
            v.sort_by_key(|l| (l.start, std::cmp::Reverse(l.end)));
            let mut open: Vec<usize> = Vec::new();
            for i in 0..v.len() {
                while open.last().is_some_and(|&o| v[o].end <= v[i].start) {
                    open.pop();
                }
                v[i].up = open.last().copied();
                open.push(i);
            }
        }
    }

    fn bind(&mut self, name: String, block: Node<'t>, decl: Option<Decl<'t>>) {
        self.locals.entry(name).or_default().push(Local {
            start: block.start_byte(),
            end: block.end_byte(),
            up: None,
            decl,
        });
    }

    /// The type `n`, written in `scope`, names or holds; `None` when unknown.
    fn resolve(&mut self, n: Node<'t>, scope: &str, depth: u32) -> Option<Ty> {
        if depth > ZIG_TYPE_DEPTH {
            return None;
        }
        let key = (n.start_byte(), n.end_byte(), n.kind());
        if let Some(t) = self.memo.get(&key) {
            return t.clone();
        }
        self.memo.insert(key, None); // a self-referential binding stays unknown
        let t = self.resolve_node(n, scope, depth + 1);
        self.memo.insert(key, t.clone());
        t
    }

    fn decl(&mut self, node: Node<'t>, typed: bool, scope: &str, depth: u32) -> Option<Ty> {
        match self.resolve(node, scope, depth) {
            Some(Ty::Module(q)) if typed => Some(Ty::Value(q)),
            t => t,
        }
    }

    fn resolve_node(&mut self, n: Node<'t>, scope: &str, depth: u32) -> Option<Ty> {
        let s = self.s;
        let first = (0..n.named_child_count())
            .filter_map(|i| n.named_child(i))
            .next();
        let last = n
            .named_child_count()
            .checked_sub(1)
            .and_then(|i| n.named_child(i));
        match n.kind() {
            "identifier" => self.name(n, scope, depth),
            "builtin_function" => self.builtin(n, scope),
            k if is_type_decl(k) => Some(Ty::Std), // a function-local type: it has no nodes
            // `if (x) @import("a.zig") else @import("b.zig")`: a module, which one is unknown.
            "if_expression" | "switch_expression" => {
                self.has_import(n).then_some(Ty::Module(Import {
                    spec: None,
                    name: None,
                }))
            }
            "pointer_type"
            | "nullable_type"
            | "error_union_type"
            | "try_expression"
            | "parenthesized_expression"
            | "null_coercion_expression"
            | "dereference_expression" => {
                self.resolve(n.child_by_field_name("ok").or(last)?, scope, depth)
            }
            "catch_expression" => self.resolve(first?, scope, depth),
            "struct_initializer" => self.decl(first?, true, scope, depth),
            "binary_expression"
                if (0..n.child_count())
                    .any(|i| n.child(i).is_some_and(|c| c.kind() == "orelse")) =>
            {
                self.resolve(first?, scope, depth)
            }
            "field_expression" => {
                let owner = self.resolve(n.child_by_field_name("object")?, scope, depth)?;
                let member = node_text(n.child_by_field_name("member")?, self.src).into_owned();
                match owner {
                    Ty::Local(owner) => {
                        let key = (owner, member);
                        match s.decls.get(&key).or_else(|| s.fields.get(&key))? {
                            Decl::Type(id) => Some(Ty::Local(id.clone())),
                            &Decl::Expr { node, typed } => self.decl(node, typed, &key.0, depth),
                        }
                    }
                    Ty::Std => Some(Ty::Std),
                    Ty::Module(m) => Some(Ty::Module(Import {
                        // The whole path: the resolver binds a top-level type only.
                        name: Some(match m.name {
                            Some(outer) => format!("{outer}.{member}"),
                            None => member,
                        }),
                        ..m
                    })),
                    Ty::Value(_) => None, // the type of the field is in another file
                }
            }
            "call_expression" => self.returned(n, scope, depth),
            _ => None,
        }
    }

    fn name(&mut self, n: Node<'t>, scope: &str, depth: u32) -> Option<Ty> {
        let s = self.s;
        let name = node_text(n, self.src).into_owned();
        // Sibling blocks may reuse a name: the innermost block wins.
        if let Some(v) = self.locals.get(&name) {
            let pos = n.start_byte();
            let mut i = v.partition_point(|l| l.start <= pos).checked_sub(1);
            for _ in 0..ZIG_BLOCK_HOPS {
                let Some(l) = i.map(|i| &v[i]) else { break };
                if pos < l.end {
                    let t = match l.decl {
                        Some(Decl::Expr { node, typed }) => self.decl(node, typed, scope, depth),
                        Some(Decl::Type(ref id)) => Some(Ty::Local(id.clone())),
                        None => None,
                    };
                    // `self`/`this` of no known type (`anytype`, `@ptrCast`, `create(Self)`)
                    // is the type that holds the method.
                    return t.or_else(|| {
                        matches!(name.as_str(), "self" | "this").then(|| Ty::Local(scope.into()))
                    });
                }
                i = l.up;
            }
            if i.is_some() {
                return None; // too many blocks of the name to tell
            }
        }
        let mut at = scope.to_string();
        for _ in 0..ZIG_TYPE_DEPTH {
            let key = (at, name.clone());
            match s.decls.get(&key) {
                Some(Decl::Type(id)) => return Some(Ty::Local(id.clone())),
                Some(&Decl::Expr { node, typed }) => return self.decl(node, typed, &key.0, depth),
                None => at = s.parent.get(&key.0)?.clone(),
            }
        }
        None
    }

    fn builtin(&mut self, n: Node<'t>, scope: &str) -> Option<Ty> {
        let text = node_text(n, self.src);
        if text.starts_with("@This") {
            // In a type declared inside a function, `@This()` is that type, which has no node.
            let pos = n.start_byte();
            let i = self.local_types.partition_point(|r| r.0 <= pos);
            if i > 0 && pos < self.local_types[i - 1].1 {
                return Some(Ty::Std);
            }
            return Some(Ty::Local(scope.into()));
        }
        if text.starts_with("@cImport") {
            return Some(Ty::Std);
        }
        if !text.starts_with("@import") {
            return None;
        }
        let spec = zig_import_spec(n, self.src);
        // Only the bare names are external: `builtin.zig` is a file of the corpus.
        Some(if spec == "std" || spec == "builtin" {
            Ty::Std
        } else {
            Ty::Module(Import {
                spec: spec.ends_with(".zig").then_some(spec),
                name: None,
            })
        })
    }

    fn has_import(&self, n: Node<'t>) -> bool {
        let mut stack = vec![n];
        for _ in 0..ZIG_ARG_NODES {
            let Some(n) = stack.pop() else { break };
            if n.kind() == "builtin_function" && node_text(n, self.src).starts_with("@import") {
                return true;
            }
            push_named(&mut stack, n);
        }
        false
    }

    /// The declared return type of the function a call names.
    fn returned(&mut self, call: Node<'t>, scope: &str, depth: u32) -> Option<Ty> {
        let s = self.s;
        let func = call.child_by_field_name("function")?;
        let (owner, name) = match func.kind() {
            "identifier" => {
                let name = node_text(func, self.src).into_owned();
                let mut at = scope.to_string();
                for _ in 0..ZIG_TYPE_DEPTH {
                    if s.methods.contains_key(&(at.clone(), name.clone())) {
                        break;
                    }
                    at = s.parent.get(&at)?.clone();
                }
                (Ty::Local(at), name)
            }
            "field_expression" => {
                let owner = self.resolve(func.child_by_field_name("object")?, scope, depth)?;
                let name = node_text(func.child_by_field_name("member")?, self.src);
                (owner, name.into_owned())
            }
            _ => return None,
        };
        match owner {
            Ty::Local(owner) => {
                let key = (owner, name);
                let node = *s.returns.get(&key)?;
                self.decl(node, true, &key.0, depth)
            }
            // `allocator.create(Parser)` / `std.ArrayList(Parser)` can hand a type of this
            // file back: a local type among the arguments leaves the result unknown.
            Ty::Std => (!self.mentions_local_type(call, func, scope, depth)).then_some(Ty::Std),
            _ => None,
        }
    }

    fn mentions_local_type(
        &mut self,
        call: Node<'t>,
        func: Node<'t>,
        scope: &str,
        depth: u32,
    ) -> bool {
        let mut stack = Vec::new();
        push_named(&mut stack, call);
        stack.retain(|c| !c.equals(func));
        for _ in 0..ZIG_ARG_NODES {
            let Some(n) = stack.pop() else { break };
            if matches!(
                n.kind(),
                "identifier" | "builtin_function" | "field_expression"
            ) && matches!(self.resolve(n, scope, depth), Some(Ty::Local(_)))
            {
                return true;
            }
            // `self.gpa` says nothing about the type of `self`.
            if n.kind() != "field_expression" {
                push_named(&mut stack, n);
            }
        }
        false
    }
}

/// Pushes the named children of `n`, and keeps no more than [`ZIG_ARG_NODES`] to visit.
fn push_named<'t>(stack: &mut Vec<Node<'t>>, n: Node<'t>) {
    if stack.len() < ZIG_ARG_NODES {
        n.named_children(stack);
    }
}

fn is_type_decl(kind: &str) -> bool {
    matches!(
        kind,
        "struct_declaration"
            | "enum_declaration"
            | "union_declaration"
            | "opaque_declaration"
            | "error_set_declaration"
    )
}

/// Names this language's kinds in Go's init order and stores its masks (see `kinds`).
pub(super) fn register_kinds() {
    let _ = ZIG_CALL_KINDS.set(arborist_grammars::zig::language().kind_mask(&["call_expression"]));
}

#[cfg(test)]
#[path = "tests/zig.rs"]
mod zig_tests;
