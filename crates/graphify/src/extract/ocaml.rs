//! Port of upstream `extractors/ocaml.py` (0.9.134): the modules, values, types, variant
//! constructors, classes and `open`s of a `.ml` or `.mli` file, and the calls of a `.ml` file.
//! [`bind_stubs`] is upstream `_rewire_unique_stub_nodes` for the names a file does not define;
//! D-1010, D-1011.

use crate::idutil::label_name;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use arborist::Node;
use gostd::strings::to_lower;

use super::builder::{Builder, line, node_text, parse_root};
use super::extract::Result;
use crate::idutil::{make_id, salt_id};
use crate::langfamily;
use crate::model::{Confidence, Edge, Loc, Node as GraphNode, Relation, rel};

fn children<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    let mut out = Vec::new();
    n.children(&mut out);
    out
}

fn child<'t>(n: Node<'t>, kind: &str) -> Option<Node<'t>> {
    children(n).into_iter().find(|c| c.kind() == kind)
}

/// `None` also for the empty name the parser puts where one is missing.
fn child_text<'s>(n: Node<'_>, kind: &str, src: &'s [u8]) -> Option<Cow<'s, str>> {
    (child(n, kind).map(|c| node_text(c, src))).filter(|t| !t.is_empty())
}

/// The last name of a `*_path` node (`Geo.area` is `area`); the qualifier is in a child.
fn last_name(path: Node<'_>, src: &[u8]) -> Option<String> {
    let name = |c: &Node<'_>| matches!(c.kind(), "value_name" | "module_name" | "constructor_name");
    let last = node_text(children(path).into_iter().rfind(name)?, src);
    (!last.is_empty()).then(|| last.into_owned())
}

/// The first module of a qualified path (`Stdlib.List.map` is `Stdlib`).
fn root_module(path: Node<'_>, src: &[u8]) -> Option<String> {
    let mut at = child(path, "module_path")?;
    while let Some(inner) = child(at, "module_path") {
        at = inner;
    }
    child(at, "module_name").map(|c| node_text(c, src).into_owned())
}

/// The `object ... end` of a class binding; a parametric class holds it deeper.
fn object_body(binding: Node<'_>) -> Option<Node<'_>> {
    let mut stack = children(binding);
    while let Some(n) = stack.pop() {
        if matches!(n.kind(), "object_expression" | "class_body_type") {
            return Some(n);
        }
        stack.extend(children(n));
    }
    None
}

/// What the walk does with a node. `from` and `until` are the bytes a binding is visible at.
enum Role {
    Any,
    /// `top`: a `let` of the file or of a `struct` is a definition.
    Let {
        top: bool,
        from: u32,
        until: u32,
    },
    Module {
        from: u32,
        until: u32,
    },
    Class,
    /// A member of a class, whose body ends at this byte.
    Member(u32),
}

struct Item<'t> {
    node: Node<'t>,
    /// The parent of `node`.
    up: Node<'t>,
    role: Role,
    /// The node that contains a definition here.
    owner: Rc<str>,
    /// The node that makes a call here.
    scope: Rc<str>,
}

impl<'t> Item<'t> {
    fn new(node: Node<'t>, up: Node<'t>, role: Role, owner: &Rc<str>, scope: &Rc<str>) -> Self {
        Item {
            node,
            up,
            role,
            owner: owner.clone(),
            scope: scope.clone(),
        }
    }
}

fn push_children<'t>(next: &mut Vec<Item<'t>>, node: Node<'t>, owner: &Rc<str>, scope: &Rc<str>) {
    for c in children(node) {
        next.push(Item::new(c, node, Role::Any, owner, scope));
    }
}

/// Only the bindings of a `let ... and`, `module ... and` or `class ... and`.
fn push_bindings<'t>(
    next: &mut Vec<Item<'t>>,
    node: Node<'t>,
    kind: &str,
    role: impl Fn() -> Role,
    owner: &Rc<str>,
    scope: &Rc<str>,
) {
    for c in children(node).into_iter().filter(|c| c.kind() == kind) {
        next.push(Item::new(c, node, role(), owner, scope));
    }
}

/// The end of a structure item, or of the file: it stays in scope.
const END: u32 = u32::MAX;

/// `let` and `module` are in scope only after their definition, unless `rec`: in
/// `let map t = map t` the inner `map` is an earlier one.
fn visible_from(definition: Node<'_>) -> u32 {
    if child(definition, "rec").is_some() {
        definition.start_byte()
    } else {
        definition.end_byte()
    }
}

/// `let ... in e` ends with `e`.
fn visible_until(up: Node<'_>) -> u32 {
    if up.kind() == "let_expression" {
        up.end_byte()
    } else {
        END
    }
}

/// The module expression a wrapper or functor application is built on.
fn module_operand(n: Node<'_>) -> Option<Node<'_>> {
    let field = ["module", "functor", "body"]
        .into_iter()
        .find_map(|f| n.child_by_field_name(f));
    field.or_else(|| {
        (n.kind() == "parenthesized_module_expression")
            .then(|| children(n).into_iter().find(|c| c.is_named()))
            .flatten()
    })
}

/// The `struct` a module expression is built on, through its wrappers.
fn anon_struct(mut n: Node<'_>) -> Option<Node<'_>> {
    while n.kind() != "structure" {
        n = module_operand(n)?;
    }
    Some(n)
}

/// OCaml keeps values and modules apart.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Space {
    Value,
    Module,
}

enum Target<'t> {
    Node(Rc<str>),
    /// A module expression (an alias or functor application), and the module it is written in.
    Alias(Node<'t>, Rc<str>),
    /// A name with no node here: a parameter, a local, another file's module.
    Outside,
}

struct Binding<'t> {
    from: u32,
    until: u32,
    target: Target<'t>,
}

/// An `open` or an `include` of a module.
#[derive(Clone, Copy)]
struct Open<'t> {
    from: u32,
    until: u32,
    module: Node<'t>,
    include: bool,
}

/// `""` is [`Target::Outside`]; `None` is "not bound".
type Found = Option<Rc<str>>;

/// ponytail: how many aliases and includes a lookup follows before it gives up, so a long chain
/// cannot overflow the stack; an explicit stack if real code needs more.
const MAX_HOPS: usize = 200;

/// ponytail: D-1223, the limits of one search, which keep a hostile file linear: the modules that
/// hold the caller, the `open`s it passes and the bindings of one name it passes. Past a limit the
/// call gets no edge. An interval index of the visible `open`s if real code needs more.
const MAX_SCOPES: usize = 64;
const MAX_OPENS: usize = 1024;
const MAX_BINDINGS: usize = 4096;

/// D-1222: a longer id is replaced by a hash, so ids do not grow with the depth of the modules.
const MAX_ID: usize = 512;

struct Site<'t> {
    caller: Rc<str>,
    callee: String,
    qualifier: Option<Node<'t>>,
    path: String,
    loc: Loc,
    /// The module the call is written in, and its offset.
    container: Rc<str>,
    at: u32,
}

#[derive(Default)]
struct Scopes<'t> {
    bindings: HashMap<(Space, Rc<str>, String), Vec<Binding<'t>>>,
    /// Module or class id -> the one that holds it.
    parent: HashMap<Rc<str>, Rc<str>>,
    opened: HashMap<Rc<str>, Vec<Open<'t>>>,
    /// Module expression -> the module it denotes.
    resolved: HashMap<(u32, u32, &'t str), Rc<str>>,
    members: HashMap<(Space, Rc<str>, String), Found>,
    hops: usize,
}

impl<'t> Scopes<'t> {
    fn bind(
        &mut self,
        space: Space,
        container: &Rc<str>,
        name: &str,
        (from, until): (u32, u32),
        target: Target<'t>,
    ) {
        let key = (space, container.clone(), name.to_string());
        self.bindings.entry(key).or_default().push(Binding {
            from,
            until,
            target,
        });
    }

    /// The names in the pattern of a parameter, match case or local `let`. They get no node, but
    /// hide any definition of the same name.
    fn bind_locals(&mut self, node: Node<'t>, container: &Rc<str>, span: (u32, u32), src: &[u8]) {
        let mut stack: Vec<Node<'t>> = node.child_by_field_name("pattern").into_iter().collect();
        while let Some(n) = stack.pop() {
            let mut space = Space::Value;
            let name = match n.kind() {
                "value_name" | "value_pattern" => Some(node_text(n, src)),
                // `{ f; _ }`
                "field_pattern" if n.child_by_field_name("pattern").is_none() => children(n)
                    .into_iter()
                    .find(|c| c.is_named())
                    .and_then(|path| child_text(path, "field_name", src)),
                // `(module M : S)`
                "package_pattern" => {
                    space = Space::Module;
                    child_text(n, "module_name", src)
                }
                _ => None,
            };
            if let Some(name) = name.filter(|n| !n.is_empty()) {
                self.bind(space, container, &name, span, Target::Outside);
            }
            stack.extend(children(n).into_iter().filter(|c| c.is_named()));
        }
    }

    /// The id of the module a module expression in `container` denotes. For a functor
    /// application that is the functor, whose body defines the members.
    fn module(&mut self, node: Node<'t>, container: &Rc<str>, src: &[u8]) -> Rc<str> {
        let key = (node.start_byte(), node.end_byte(), node.kind());
        if let Some(id) = self.resolved.get(&key) {
            return id.clone();
        }
        // A cyclic alias resolves to nothing.
        self.resolved.insert(key, "".into());
        if self.hops == MAX_HOPS {
            return "".into();
        }
        self.hops += 1;
        let found = if node.kind() != "module_path" {
            module_operand(node).map(|n| self.module(n, container, src))
        } else {
            let name = last_name(node, src).unwrap_or_default();
            match child(node, "module_path") {
                None => self.lookup(Space::Module, container, &name, node.start_byte(), src),
                Some(prefix) => {
                    let outer = self.module(prefix, container, src);
                    (!outer.is_empty())
                        .then(|| self.member(Space::Module, &outer, &name, src))
                        .flatten()
                }
            }
        };
        self.hops -= 1;
        let found = found.unwrap_or_else(|| "".into());
        self.resolved.insert(key, found.clone());
        found
    }

    /// What `container.name` denotes, including what `container` includes.
    fn member(&mut self, space: Space, container: &Rc<str>, name: &str, src: &[u8]) -> Found {
        let key = (space, container.clone(), name.to_string());
        if let Some(found) = self.members.get(&key) {
            return found.clone();
        }
        // Modules that include each other.
        self.members.insert(key.clone(), None);
        if self.hops == MAX_HOPS {
            return None;
        }
        self.hops += 1;
        let found = self.find(space, container, name, END, src);
        self.hops -= 1;
        self.members.insert(key, found.clone());
        found
    }

    /// The latest binding of `name` in one container that is visible at offset `at` ([`END`] =
    /// from outside): its own, one an `include` brings in, or one an `open` does, which ends
    /// before [`END`] as it exports nothing.
    fn find(
        &mut self,
        space: Space,
        container: &Rc<str>,
        name: &str,
        at: u32,
        src: &[u8],
    ) -> Found {
        let key = (space, container.clone(), name.to_string());
        let mut own = None;
        if let Some(list) = self.bindings.get(&key) {
            let visible = |b: &Binding| b.from <= at && at <= b.until;
            let near = list.iter().rev().take(MAX_BINDINGS);
            own = match near.into_iter().position(visible) {
                // A `val` of a sealing signature (`from` = END) is older than any `include`.
                Some(back) => {
                    let i = list.len() - 1 - back;
                    Some((i, list[i].from % END))
                }
                None if list.len() > MAX_BINDINGS => return Some("".into()),
                None => None,
            };
        }
        let count = self.opened.get(container).map_or(0, Vec::len);
        for (passed, i) in (0..count).rev().enumerate() {
            let open = self.opened[container][i];
            if own.is_some_and(|(_, from)| open.from <= from) {
                break;
            }
            if passed == MAX_OPENS {
                return Some("".into());
            }
            if open.from <= at && (open.include || at < open.until) {
                let module = self.module(open.module, container, src);
                if !module.is_empty()
                    && let Some(found) = self.member(space, &module, name, src)
                {
                    return Some(found);
                }
            }
        }
        let (i, _) = own?;
        let (node, within) = match &self.bindings[&key][i].target {
            Target::Node(id) => return Some(id.clone()),
            Target::Outside => return Some("".into()),
            Target::Alias(node, within) => (*node, within.clone()),
        };
        Some(self.module(node, &within, src))
    }

    /// [`Scopes::find`] in `container`, then in each module that holds it.
    fn lookup(
        &mut self,
        space: Space,
        container: &Rc<str>,
        name: &str,
        at: u32,
        src: &[u8],
    ) -> Found {
        let mut scope = container.clone();
        let mut opens = 0;
        for _ in 0..MAX_SCOPES {
            if let Some(found) = self.find(space, &scope, name, at, src) {
                return Some(found);
            }
            opens += self.opened.get(&scope).map_or(0, Vec::len);
            if opens > MAX_OPENS {
                break;
            }
            scope = self.parent.get(&scope)?.clone();
        }
        Some("".into())
    }
}

struct Ocaml<'t> {
    b: Builder,
    scopes: Scopes<'t>,
    /// Node id -> what it stands for: (container id, kind, name).
    owners: HashMap<String, (Rc<str>, &'static str, String)>,
    declared: HashSet<String>,
    /// The start of each signature that seals a module (`module M : sig .. end`).
    sealing: HashSet<u32>,
    /// D-1251: the start of each `struct` that no name or `include` exports, and the offset
    /// where its names leave the scope.
    hidden: HashMap<u32, u32>,
    /// D-1280: where the walk is, and the end of the last `open` with a module body it entered.
    at: u32,
    open_end: u32,
    /// D-1280: node id -> every definition of it is inside such an `open`.
    private: HashMap<Rc<str>, bool>,
}

impl<'t> Ocaml<'t> {
    /// Where a definition in `up` leaves the scope.
    fn until(&self, up: Node<'_>) -> u32 {
        let hidden = (up.kind() == "structure").then(|| self.hidden.get(&up.start_byte()));
        hidden
            .flatten()
            .copied()
            .unwrap_or_else(|| visible_until(up))
    }

    /// Hides the names of the `struct` of `module`, if it has one, from `until` (its own end
    /// when `None`).
    fn hide(&mut self, module: Node<'_>, until: Option<u32>) {
        if let Some(s) = anon_struct(module) {
            let until = until.unwrap_or_else(|| s.end_byte());
            self.hidden.insert(s.start_byte(), until);
        }
    }

    fn edge(&mut self, from: &str, to: &str, relation: Relation, confidence: Confidence, loc: Loc) {
        if to.is_empty() {
            return;
        }
        self.b.res.edges.push(Edge {
            source: from.into(),
            target: to.into(),
            relation,
            confidence,
            source_file: self.b.src,
            source_location: loc,
            weight: 1.0,
            ..Edge::default()
        });
    }

    /// Adds the node of a definition and links it to its container; its id.
    ///
    /// The id carries the module path: nearly every submodule has its own `t` or `create`. Types,
    /// values and modules are separate namespaces (`type t` / `let t`, `Shape` / `shape`), so a
    /// later one of those on the same id is salted apart.
    fn declare(&mut self, owner: &Rc<str>, name: &str, kind: &'static str, loc: Loc) -> Rc<str> {
        let top = **owner == *self.b.file_id;
        let mut id = if top {
            self.b.plain_id(&[name])
        } else {
            make_id(&[owner, name])
        };
        if id.len() > MAX_ID {
            id = salt_id(&self.b.file_id, &format!("{owner} {name}"));
        }
        let what = (owner.clone(), kind, name.to_string());
        // `id == owner`: a name of no letter or digit (`module _`).
        if *id == **owner || *self.owners.entry(id.clone()).or_insert(what.clone()) != what {
            id = salt_id(&id, &format!("{kind} {name}"));
        }
        // D-1280: a private name does not stop a call of another file's definition of it.
        let private = self.at < self.open_end;
        if !private {
            self.declared.insert(name.into());
        }
        self.b.add_node(&id, name, loc);
        let relation = match kind {
            "method" => Relation::METHOD,
            _ if top => rel("defines"),
            _ => rel("contains"),
        };
        self.edge(owner, &id, relation, Confidence::EXTRACTED, loc);
        let id: Rc<str> = id.into();
        *self.private.entry(id.clone()).or_insert(true) &= private;
        id
    }

    /// The node with no source of a name another file may define; no node and no id for a name
    /// of no letter or digit (`__`).
    fn stub(&mut self, name: &str) -> String {
        let id = make_id(&[name]);
        if !id.is_empty() && self.b.seen.insert(id.clone()) {
            self.b.res.nodes.push(GraphNode {
                id: (&id).into(),
                label: name.into(),
                file_type: "code".into(),
                ..GraphNode::default()
            });
        }
        id
    }

    /// No recursion: expressions nest without limit.
    fn walk(&mut self, root: Node<'t>, src: &[u8]) -> Vec<Site<'t>> {
        let mut sites = Vec::new();
        let file: Rc<str> = self.b.file_id.as_str().into();
        let mut stack = vec![Item::new(root, root, Role::Any, &file, &file)];
        while let Some(Item {
            node,
            up,
            role,
            owner,
            scope,
        }) = stack.pop()
        {
            self.at = node.start_byte();
            let at = line(node);
            // The items that come from this node, in source order.
            let mut next = Vec::new();
            match (role, node.kind()) {
                (Role::Let { top, from, until }, _) => {
                    let mut inner = scope.clone();
                    let name = child_text(node, "value_name", src).filter(|_| top);
                    if let Some(name) = name {
                        inner = self.declare(&owner, &name, "value", at);
                        let target = Target::Node(inner.clone());
                        (self.scopes).bind(Space::Value, &owner, &name, (from, until), target);
                    } else if until < END {
                        (self.scopes).bind_locals(node, &owner, (from, until), src);
                    }
                    push_children(&mut next, node, &owner, &inner);
                }
                (Role::Module { from, until }, _) => {
                    if let Some(name) = child_text(node, "module_name", src) {
                        let id = self.declare(&owner, &name, "module", at);
                        self.scopes.parent.insert(id.clone(), owner.clone());
                        let mut body = node.child_by_field_name("body");
                        let mut params = children(node);
                        while let Some(b) = body.filter(|b| {
                            matches!(
                                b.kind(),
                                "typed_module_expression"
                                    | "parenthesized_module_expression"
                                    | "functor"
                            )
                        }) {
                            params.extend(children(b));
                            body = module_operand(b);
                        }
                        let target = match body {
                            Some(b) if matches!(b.kind(), "module_path" | "module_application") => {
                                Target::Alias(b, owner.clone())
                            }
                            _ => Target::Node(id.clone()),
                        };
                        (self.scopes).bind(Space::Module, &owner, &name, (from, until), target);
                        for p in params.iter().filter(|p| p.kind() == "module_parameter") {
                            if let Some(name) = child_text(*p, "module_name", src) {
                                let span = (p.end_byte(), END);
                                (self.scopes).bind(
                                    Space::Module,
                                    &id,
                                    &name,
                                    span,
                                    Target::Outside,
                                );
                            }
                        }
                        let signature = child(node, "signature");
                        self.sealing.extend(signature.map(|s| s.start_byte()));
                        push_children(&mut next, node, &id, &scope);
                    }
                }
                (Role::Class, _) => {
                    if let Some(name) = child_text(node, "class_name", src) {
                        let id = self.declare(&owner, &name, "class", at);
                        self.scopes.parent.insert(id.clone(), owner.clone());
                        // `class c f = let g = ... in object ... end`
                        let mut header = Some(node);
                        while let Some(h) = header {
                            for c in children(h) {
                                if c.kind() == "parameter" {
                                    let span = (c.end_byte(), h.end_byte());
                                    self.scopes.bind_locals(c, &id, span, src);
                                } else if c.kind() == "value_definition" {
                                    for lb in children(c) {
                                        let span = (visible_from(c), h.end_byte());
                                        self.scopes.bind_locals(lb, &id, span, src);
                                    }
                                }
                            }
                            header = h.child_by_field_name("body");
                        }
                        if let Some(body) = object_body(node) {
                            for m in children(body) {
                                let role = Role::Member(body.end_byte());
                                next.push(Item::new(m, body, role, &id, &scope));
                            }
                        }
                    }
                }
                (Role::Member(_), "method_definition" | "method_specification") => {
                    if let Some(name) = child_text(node, "method_name", src) {
                        // Not bound: only `obj#m` reaches a method, never a bare `m`.
                        let id = self.declare(&owner, &name, "method", at);
                        push_children(&mut next, node, &owner, &id);
                    }
                }
                (
                    Role::Member(end),
                    "instance_variable_definition" | "instance_variable_specification",
                ) => {
                    if let Some(name) = child_text(node, "instance_variable_name", src) {
                        self.declare(&owner, &name, "field", at);
                        let span = (node.end_byte(), end);
                        (self.scopes).bind(Space::Value, &owner, &name, span, Target::Outside);
                    }
                }
                // Upstream walks no other member (`inherit`, `initializer`).
                (Role::Member(_), _) => {}
                // D-1011: a `.mli` spells it `open_module_signature`.
                (_, kind @ ("open_module" | "open_module_signature")) => {
                    let path =
                        child(node, "module_path").or_else(|| child(node, "extended_module_path"));
                    if let Some(path) = path
                        && let Some(name) = last_name(path, src)
                    {
                        let to = self.stub(&name);
                        self.edge(
                            &owner,
                            &to,
                            Relation::IMPORTS_FROM,
                            Confidence::INFERRED,
                            at,
                        );
                        // D-1221: it ends with its struct, also one that has no node
                        // (`include struct .. end`); in a signature it opens no value.
                        let until = if up.kind() == "compilation_unit" {
                            END
                        } else {
                            up.end_byte()
                        };
                        if kind == "open_module" {
                            self.scopes
                                .opened
                                .entry(owner.clone())
                                .or_default()
                                .push(Open {
                                    from: node.end_byte(),
                                    until,
                                    module: path,
                                    include: false,
                                });
                        }
                    }
                    // D-1280: `open struct .. end`. Its names stay in scope up to the end of what
                    // holds the `open`, and are not exported from there.
                    if kind == "open_module" {
                        let until = if up.kind() == "compilation_unit" {
                            END - 1
                        } else {
                            up.end_byte()
                        };
                        for c in children(node) {
                            self.hide(c, Some(until));
                        }
                        self.open_end = self.open_end.max(node.end_byte());
                        push_children(&mut next, node, &owner, &scope);
                    }
                }
                (_, "module_definition") => {
                    let (from, until) = (visible_from(node), self.until(up));
                    let role = || Role::Module { from, until };
                    push_bindings(&mut next, node, "module_binding", role, &owner, &scope);
                }
                (_, "module_type_definition") => {
                    if let Some(name) = child_text(node, "module_type_name", src) {
                        let id = self.declare(&owner, &name, "module type", at);
                        self.scopes.parent.insert(id.clone(), owner.clone());
                        push_children(&mut next, node, &id, &scope);
                    } else {
                        push_children(&mut next, node, &owner, &scope);
                    }
                }
                (_, "value_definition") => {
                    let top = matches!(up.kind(), "compilation_unit" | "structure");
                    let (from, until) = (visible_from(node), self.until(up));
                    let role = || Role::Let { top, from, until };
                    push_bindings(&mut next, node, "let_binding", role, &owner, &scope);
                }
                (_, "value_specification") => {
                    if let Some(name) = child_text(node, "value_name", src) {
                        let id = self.declare(&owner, &name, "value", at);
                        // D-1220: not a value in scope. Only `M.name`, from outside, reaches it,
                        // and only for the signature of `M` itself, not of a functor parameter.
                        if self.sealing.contains(&up.start_byte()) {
                            let target = Target::Node(id);
                            (self.scopes).bind(Space::Value, &owner, &name, (END, END), target);
                        }
                    }
                }
                (_, "type_definition") => {
                    for b in children(node) {
                        if b.kind() == "type_binding" {
                            self.type_binding(b, &owner, src);
                        }
                    }
                }
                (_, "class_definition") => {
                    let role = || Role::Class;
                    push_bindings(&mut next, node, "class_binding", role, &owner, &scope);
                }
                (_, kind) => {
                    let open = match kind {
                        // `M.(e)`, `M.[e]`, `M.{e}`
                        "local_open_expression" => children(node)
                            .into_iter()
                            .find(|c| c.is_named())
                            .map(|m| (node.start_byte(), node.end_byte(), m, false)),
                        "include_module" => node.child_by_field_name("module").map(|m| {
                            // In a hidden `struct` it is an `open` that ends with it.
                            let outer = (up.kind() == "structure")
                                .then(|| self.hidden.get(&up.start_byte()).copied())
                                .flatten();
                            if outer.is_some() {
                                self.hide(m, outer);
                            }
                            (node.end_byte(), outer.unwrap_or(END), m, outer.is_none())
                        }),
                        _ => None,
                    };
                    match kind {
                        "package_expression" => {
                            for c in children(node) {
                                self.hide(c, None);
                            }
                        }
                        // The argument of a functor, not the functor.
                        "module_application" => {
                            for c in children(node).into_iter().skip(1) {
                                self.hide(c, None);
                            }
                        }
                        _ => {}
                    }
                    if let Some((from, until, module, include)) = open {
                        (self.scopes.opened.entry(owner.clone()).or_default()).push(Open {
                            from,
                            until,
                            module,
                            include,
                        });
                    }
                    match kind {
                        "parameter" => {
                            let span = (node.end_byte(), up.end_byte());
                            self.scopes.bind_locals(node, &owner, span, src);
                        }
                        "match_case" => {
                            let span = (node.start_byte(), node.end_byte());
                            self.scopes.bind_locals(node, &owner, span, src);
                        }
                        "application_expression" => {
                            if let Some(f) = children(node).into_iter().find(|c| c.is_named())
                                && f.kind() == "value_path"
                                && let Some(callee) = last_name(f, src)
                            {
                                sites.push(Site {
                                    caller: scope.clone(),
                                    callee,
                                    qualifier: child(f, "module_path"),
                                    path: node_text(f, src).into_owned(),
                                    loc: at,
                                    container: owner.clone(),
                                    at: f.start_byte(),
                                });
                            }
                        }
                        _ => {}
                    }
                    push_children(&mut next, node, &owner, &scope);
                }
            }
            stack.extend(next.into_iter().rev());
        }
        sites
    }

    fn type_binding(&mut self, binding: Node<'_>, owner: &Rc<str>, src: &[u8]) {
        let Some(name) = child_text(binding, "type_constructor", src) else {
            return;
        };
        let id = self.declare(owner, &name, "type", line(binding));
        for variants in children(binding) {
            if variants.kind() != "variant_declaration" {
                continue;
            }
            for c in children(variants) {
                if c.kind() == "constructor_declaration"
                    && let Some(case) = child_text(c, "constructor_name", src)
                {
                    self.declare(&id, &case, "constructor", line(c));
                }
            }
        }
    }

    /// The call edges, last, so a call may name a later definition.
    fn calls(&mut self, sites: Vec<Site<'t>>, src: &[u8]) {
        for s in sites {
            let scopes = &mut self.scopes;
            let target = match s.qualifier {
                None => scopes.lookup(Space::Value, &s.container, &s.callee, s.at, src),
                Some(q) => {
                    let module = scopes.module(q, &s.container, src);
                    (!module.is_empty())
                        .then(|| scopes.member(Space::Value, &module, &s.callee, src))
                        .flatten()
                }
            };
            let (to, confidence) = match target {
                // A parameter or a local.
                Some(id) if id.is_empty() => continue,
                Some(id) => (id.to_string(), Confidence::EXTRACTED),
                None if !self.declared.contains(&s.callee) => {
                    (self.stub(&s.callee), Confidence::INFERRED)
                }
                // `Reg_spec.create` beside a local `create`, which a bare stub would bind to.
                None if s.qualifier.is_some() => (self.stub(&s.path), Confidence::INFERRED),
                // A name of an external `open`: this file's declaration is not in scope.
                None => continue,
            };
            self.edge(&s.caller, &to, Relation::CALLS, confidence, s.loc);
        }
    }
}

/// `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_ocaml(rel_path: &str, src: &[u8], interface: bool) -> Option<Result> {
    let language = if interface {
        arborist_grammars::ocaml_interface::language()
    } else {
        arborist_grammars::ocaml::language()
    };
    parse_root(src, language, |root| {
        let mut o = Ocaml {
            b: Builder::new(rel_path),
            scopes: Scopes::default(),
            owners: HashMap::new(),
            declared: HashSet::new(),
            sealing: HashSet::new(),
            hidden: HashMap::new(),
            at: 0,
            open_end: 0,
            private: HashMap::new(),
        };
        let sites = o.walk(root, src);
        o.calls(sites, src);
        let private = o.private.into_iter().filter(|(_, private)| *private);
        (o.b.res.default_members).extend(private.map(|(id, _)| id.to_string()));
        o.b.res
    })
}

/// Each stub of an OCaml file binds to the one OCaml definition of the corpus with its name.
pub(crate) fn bind_stubs(
    results: &[Cow<'_, Result>],
    nodes: &mut [Vec<GraphNode>],
    edges: &mut [Vec<Edge>],
) {
    let is_ocaml = |f: &str| matches!(to_lower(langfamily::lang_ext(f)).as_str(), ".ml" | ".mli");
    let stubs: Vec<(&str, &GraphNode)> = results
        .iter()
        .filter(|r| is_ocaml(&r.file))
        .flat_map(|r| r.nodes.iter().map(|n| (r.file.as_str(), n)))
        .filter(|(_, n)| n.source_file.is_empty())
        .collect();
    if stubs.is_empty() {
        return;
    }
    // D-1280: a name of an `open struct` is in reach of its own file only.
    let private: HashSet<&str> = results
        .iter()
        .filter(|r| is_ocaml(&r.file))
        .flat_map(|r| r.default_members.iter().map(String::as_str))
        .collect();
    let mut defined: HashSet<&str> = HashSet::new();
    let mut by_name: HashMap<String, Vec<&str>> = HashMap::new();
    for n in nodes.iter().flatten().filter(|n| !n.source_file.is_empty()) {
        defined.insert(n.id.as_str());
        // A dot is a file node's label.
        if is_ocaml(&n.source_file) && !n.label.contains('.') && !private.contains(n.id.as_str()) {
            by_name.entry(label_name(&n.label)).or_default().push(&n.id);
        }
    }
    let remap: HashMap<(&str, &str), String> = stubs
        .into_iter()
        .filter(|(_, n)| !defined.contains(n.id.as_str()))
        .filter_map(
            |(from, n)| match by_name.get(&label_name(&n.label))?.as_slice() {
                [to] => Some(((from, n.id.as_str()), to.to_string())),
                _ => None,
            },
        )
        .collect();
    if remap.is_empty() {
        return;
    }
    for e in edges.iter_mut().flatten() {
        let from = e.source_file;
        if let Some(to) = remap.get(&(from.as_str(), e.target.as_str())) {
            e.target = to.into();
        }
    }
    let bound: HashSet<&str> = remap.keys().map(|&(_, id)| id).collect();
    let used: HashSet<&str> = edges
        .iter()
        .flatten()
        .flat_map(|e| [e.source.as_str(), e.target.as_str()])
        .collect();
    for part in nodes {
        part.retain(|n| {
            !(n.source_file.is_empty()
                && bound.contains(n.id.as_str())
                && !used.contains(n.id.as_str()))
        });
    }
}
