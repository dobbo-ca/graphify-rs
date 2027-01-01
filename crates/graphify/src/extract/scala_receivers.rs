//! D-1200 (upstream 0.9.134 `_ScalaScopes`, `_scala_member_target`): a Scala `x.m()` binds the
//! `m` of the class of this file that `x` is declared as. The nearest declaration decides, so an
//! untyped one hides a typed one further out. A type that the source does not say, or that has no
//! node here, binds nothing.

use std::rc::Rc;

use arborist::Node;

use super::builder::node_text;
use super::golang::field_text;
use crate::fasthash::{HashMap, HashSet};

const BLOCKS: [&str; 4] = [
    "block",
    "indented_block",
    "case_clause",
    "lambda_expression",
];
const BODIES: [&str; 3] = ["template_body", "with_template_body", "enum_body"];
const OWNERS: [&str; 5] = [
    "class_definition",
    "object_definition",
    "trait_definition",
    "enum_definition",
    "given_definition",
];
const VALUES: [&str; 4] = [
    "val_definition",
    "var_definition",
    "val_declaration",
    "var_declaration",
];

/// What one scope declares: the definition of each type (`None` when it is no class with a node)
/// and the statement that declares each value.
#[derive(Default)]
struct Declared<'t> {
    types: HashMap<String, Option<Node<'t>>>,
    values: HashMap<String, Node<'t>>,
    /// The parameters of every list of a class or method.
    params: HashMap<String, Node<'t>>,
    /// The first method of each name, one with a body before a declaration.
    methods: HashMap<String, Node<'t>>,
    /// The names that the patterns of a `case` or a `for` bind, each with its type.
    bound: HashMap<String, Option<Node<'t>>>,
}

/// The type of a name: `None` when a scope does not declare it, `Some(None)` when the class is
/// not known.
type Found<'t> = Option<Option<Node<'t>>>;

/// The most classes of one linearization, as the resolver bounds an `inherits` chain.
const CLASSES: usize = 64;

/// D-1370: the scopes around a receiver that are read at most: it binds nothing in more.
const SCOPES: usize = 256;

/// The named children, read once: `named_child(i)` scans from the first one.
fn kids(n: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    let mut all = Vec::new();
    n.children(&mut all);
    all.into_iter().filter(|c| c.is_named())
}

/// Whether `n` declares a name of its own: the only nodes that a lookup stops at.
fn is_scope(n: Node<'_>) -> bool {
    OWNERS.contains(&n.kind())
        || BLOCKS.contains(&n.kind())
        || matches!(
            n.kind(),
            "compilation_unit" | "for_expression" | "instance_expression"
        )
        || kids(n).any(|c| {
            VALUES.contains(&c.kind())
                || OWNERS.contains(&c.kind())
                || matches!(
                    c.kind(),
                    "type_parameters"
                        | "type_definition"
                        | "self_type"
                        | "function_definition"
                        | "function_declaration"
                        | "parameters"
                        | "class_parameters"
                        | "bindings"
                )
        })
}

fn span(n: Node<'_>) -> (u32, u32) {
    (n.start_byte(), n.end_byte())
}

/// Whether `n` is in the body of the `new T { ... }` `made`, not in its arguments.
fn in_body(made: Node<'_>, n: Node<'_>) -> bool {
    kids(made).any(|c| {
        c.kind() == "template_body"
            && c.start_byte() <= n.start_byte()
            && n.end_byte() <= c.end_byte()
    })
}

/// A node and the nearest scope above it, by the bytes of the node.
type Up<'t> = HashMap<(u32, u32), Vec<(Node<'t>, Option<Node<'t>>)>>;

pub(super) struct Scopes<'t> {
    /// `Node::parent` walks down from the root (#371): one walk notes the scope above each call,
    /// type name and scope.
    up: Up<'t>,
    declared: HashMap<(u32, u32, &'static str), Rc<Declared<'t>>>,
    /// Each class of a linearization, by the byte of its definition.
    orders: HashMap<u32, Option<Rc<Vec<Node<'t>>>>>,
}

impl<'t> Scopes<'t> {
    pub(super) fn new(root: Node<'t>) -> Self {
        let mut up = Up::default();
        let mut stack = vec![(root, None, 0)];
        while let Some((n, above, depth)) = stack.pop() {
            let scope = is_scope(n);
            if scope || matches!(n.kind(), "call_expression" | "type_identifier") {
                let above = above.filter(|_| depth <= SCOPES);
                up.entry(span(n)).or_default().push((n, above));
            }
            let (below, depth) = if scope {
                (Some(n), depth + 1)
            } else {
                (above, depth)
            };
            let mut all = Vec::new();
            n.children(&mut all);
            stack.extend(all.into_iter().map(|c| (c, below, depth)));
        }
        Scopes {
            up,
            declared: HashMap::default(),
            orders: HashMap::default(),
        }
    }

    /// The nearest scope above the call, type name or scope `n`.
    fn up(&self, n: Node<'t>) -> Option<Node<'t>> {
        self.up.get(&span(n))?.iter().find(|(m, _)| *m == n)?.1
    }

    fn declared(&mut self, scope: Node<'t>, src: &[u8]) -> Rc<Declared<'t>> {
        let key = (scope.start_byte(), scope.end_byte(), scope.kind());
        if let Some(d) = self.declared.get(&key) {
            return d.clone();
        }
        let mut out = Declared::default();
        let patterns: Vec<Node<'t>> = match scope.kind() {
            "case_clause" => scope.child_by_field_name("pattern").into_iter().collect(),
            "for_expression" => kids(scope)
                .filter(|c| c.kind() == "enumerators")
                .flat_map(kids)
                .filter_map(|e| e.named_child(0))
                .collect(),
            _ => Vec::new(),
        };
        for (name, t) in patterns.into_iter().flat_map(|p| pattern(p, src)) {
            out.bound.entry(name).or_insert(t);
        }
        for s in kids(scope) {
            let name = field_text(s, "name", src);
            match s.kind() {
                "type_parameters" => {
                    for mut p in kids(s) {
                        while let Some(c) = p.named_child(0) {
                            p = c;
                        }
                        out.types.insert(node_text(p, src).into_owned(), None);
                    }
                }
                "class_definition" | "trait_definition" | "enum_definition" => {
                    let node = (!BLOCKS.contains(&scope.kind())).then_some(s);
                    out.types.entry(name).or_insert(node);
                }
                "type_definition" => {
                    out.types.entry(name).or_insert(None);
                }
                k if VALUES.contains(&k) => {
                    let p = (s.child_by_field_name("pattern"))
                        .or_else(|| s.child_by_field_name("name"));
                    for (bound, _) in p.map(|p| pattern(p, src)).unwrap_or_default() {
                        out.values.entry(bound).or_insert(s);
                    }
                }
                "self_type" => {
                    if let Some(c) = s.named_child(0) {
                        out.values
                            .entry(node_text(c, src).into_owned())
                            .or_insert(s);
                    }
                }
                "function_definition" | "function_declaration" => {
                    let m = out.methods.entry(name.clone()).or_insert(s);
                    if m.kind() == "function_declaration" {
                        *m = s;
                    }
                    out.values.entry(name).or_insert(s);
                }
                "object_definition" | "given_definition" => {
                    out.values.entry(name).or_insert(s);
                }
                "parameters" | "class_parameters" | "bindings" => {
                    for p in kids(s) {
                        out.params.entry(field_text(p, "name", src)).or_insert(p);
                    }
                }
                _ => {}
            }
        }
        let out = Rc::new(out);
        self.declared.insert(key, out.clone());
        out
    }

    /// The definition of the class a type identifier names.
    fn class(&mut self, n: Node<'t>, src: &[u8]) -> Option<Node<'t>> {
        if n.kind() != "type_identifier" {
            return None;
        }
        let name = node_text(n, src);
        let mut scope = self.up(n);
        while let Some(s) = scope {
            if let Some(t) = self.declared(s, src).types.get(&*name) {
                return *t;
            }
            scope = self.up(s);
        }
        None
    }

    /// The class a written type names.
    fn type_of(&mut self, mut n: Option<Node<'t>>, src: &[u8]) -> Option<Node<'t>> {
        while let Some(t) = n
            && matches!(t.kind(), "generic_type" | "lazy_parameter_type")
        {
            n = t.child_by_field_name("type").or_else(|| t.named_child(0));
        }
        self.class(n?, src)
    }

    /// `Repo` for the expression `new Repo(...)`.
    fn made(&mut self, mut n: Option<Node<'t>>, src: &[u8]) -> Option<Node<'t>> {
        while let Some(p) = n
            && p.kind() == "parenthesized_expression"
            && p.named_child_count() == 1
        {
            n = p.named_child(0);
        }
        let n = n.filter(|n| n.kind() == "instance_expression")?;
        self.type_of(n.named_child(0), src)
    }

    /// The classes of this file that the definition `n` names as its bases, left to right.
    fn bases(&mut self, n: Node<'t>, src: &[u8]) -> Vec<Node<'t>> {
        let mut stack: Vec<Node<'t>> = if n.kind() == "instance_expression" {
            vec![n]
        } else {
            kids(n).filter(|c| c.kind() == "extends_clause").collect()
        };
        let mut out = Vec::new();
        while let Some(c) = stack.pop() {
            if c.kind() == "type_identifier" {
                out.extend(self.class(c, src));
                continue;
            }
            let base = |c: &Node<'_>| {
                matches!(
                    c.kind(),
                    "type_identifier" | "generic_type" | "compound_type"
                )
            };
            stack.extend(kids(c).filter(base));
        }
        out.reverse();
        out
    }

    /// `class` and its bases of this file, in the order Scala looks a member up: the rightmost
    /// base first, and a base reached twice counts where it comes last. That is a postorder of
    /// the bases from the left, read backwards. `None` over [`CLASSES`] of them.
    fn linearization(&mut self, class: Node<'t>, src: &[u8]) -> Option<Rc<Vec<Node<'t>>>> {
        if let Some(order) = self.orders.get(&class.start_byte()) {
            return order.clone();
        }
        let mut seen = HashSet::default();
        let mut order = Vec::new();
        let mut stack = vec![(class, false)];
        while let Some((c, done)) = stack.pop() {
            if done {
                order.push(c);
            } else if seen.insert(c.start_byte()) {
                if seen.len() > CLASSES {
                    break;
                }
                stack.push((c, true));
                let bases = self.bases(c, src);
                stack.extend(bases.into_iter().rev().map(|b| (b, false)));
            }
        }
        order.reverse();
        let order = (seen.len() <= CLASSES).then(|| Rc::new(order));
        self.orders.insert(class.start_byte(), order.clone());
        order
    }

    /// The type of the `name` declared directly in a block or body.
    fn value(&mut self, scope: Node<'t>, name: &str, src: &[u8]) -> Found<'t> {
        let s = *self.declared(scope, src).values.get(name)?;
        Some(match s.kind() {
            // `self: Other =>` may take a method from Other.
            "self_type" => self
                .instance(scope)
                .filter(|i| s.named_child_count() <= 1 && i.kind() != "instance_expression"),
            "object_definition" => (!BLOCKS.contains(&scope.kind())).then_some(s),
            k if VALUES.contains(&k) => {
                let p =
                    (s.child_by_field_name("pattern")).or_else(|| s.child_by_field_name("name"));
                if !p.is_some_and(|p| matches!(p.kind(), "identifier" | "identifiers")) {
                    None
                } else if let Some(t) = s.child_by_field_name("type") {
                    self.type_of(Some(t), src)
                } else {
                    self.made(s.child_by_field_name("value"), src)
                }
            }
            _ if kids(s).any(|c| c.kind() == "parameters") => None,
            _ => self.type_of(s.child_by_field_name("return_type"), src),
        })
    }

    /// The type that `scope` itself gives `name`.
    fn bound(&mut self, scope: Node<'t>, name: &str, src: &[u8]) -> Found<'t> {
        if scope.kind() == "lambda_expression" {
            let p = scope.child_by_field_name("parameters");
            if p.is_some_and(|p| p.kind() == "identifier" && node_text(p, src) == name) {
                return Some(None);
            }
        }
        let t = self.declared(scope, src).bound.get(name).copied();
        if let Some(t) = t {
            return Some(self.type_of(t, src));
        }
        if !BODIES.contains(&scope.kind())
            && let Some(p) = self.declared(scope, src).params.get(name).copied()
        {
            return Some(self.type_of(p.child_by_field_name("type"), src));
        }
        self.value(scope, name, src)
    }

    /// The type of the field `name` that a class gets from a base of this file.
    fn inherited(&mut self, class: Node<'t>, name: &str, src: &[u8]) -> Found<'t> {
        let order = self.linearization(class, src)?;
        for base in order.iter().skip(1).copied() {
            for body in kids(base).filter(|c| BODIES.contains(&c.kind())) {
                let stmt = self.declared(body, src).values.get(name).copied();
                if stmt.is_some_and(|s| s.kind() != "self_type" && !private(s, src)) {
                    return self.value(body, name, src);
                }
            }
            let params = kids(base).filter(|c| c.kind() == "class_parameters");
            for p in params.flat_map(kids) {
                let field = (0..p.child_count())
                    .filter_map(|i| p.child(i))
                    .any(|c| matches!(c.kind(), "val" | "var"));
                if field && !private(p, src) && field_text(p, "name", src) == name {
                    return Some(self.type_of(p.child_by_field_name("type"), src));
                }
            }
        }
        None
    }

    fn in_scope(&mut self, call: Node<'t>, name: &str, src: &[u8]) -> Option<Node<'t>> {
        let mut scope = self.up(call);
        while let Some(s) = scope {
            let mut found = self.bound(s, name, src);
            // The fields of `new T` are in scope in its body, not in its arguments.
            if found.is_none()
                && (OWNERS.contains(&s.kind())
                    || s.kind() == "instance_expression" && in_body(s, call))
            {
                found = self.inherited(s, name, src);
            }
            if let Some(t) = found {
                return t;
            }
            scope = self.up(s);
        }
        None
    }

    /// The class definition, or `new Repo { ... }`, whose `this` holds at `n`.
    fn instance(&self, n: Node<'t>) -> Option<Node<'t>> {
        let mut scope = self.up(n);
        while let Some(s) = scope
            && !OWNERS.contains(&s.kind())
            && !(s.kind() == "instance_expression" && in_body(s, n))
        {
            scope = self.up(s);
        }
        scope
    }

    /// What `recv.m()` is called on: the class, and whether it is `super`, which skips its own.
    fn receiver(
        &mut self,
        call: Node<'t>,
        mut recv: Node<'t>,
        callee: &str,
        src: &[u8],
    ) -> Option<(Node<'t>, bool)> {
        while recv.kind() == "parenthesized_expression" && recv.named_child_count() == 1 {
            recv = recv.named_child(0)?;
        }
        let typed = |t: Option<Node<'t>>| t.map(|t| (t, false));
        match recv.kind() {
            // `super[Base].m()`
            "generic_function" => {
                let f = recv.child_by_field_name("function")?;
                let named = recv.child_by_field_name("type_arguments")?.named_child(0);
                if node_text(f, src) != "super" {
                    return None;
                }
                typed(self.type_of(named, src))
            }
            "identifier" => {
                let name = node_text(recv, src);
                if name != "this" && name != "super" {
                    return typed(self.in_scope(call, &name, src));
                }
                let mut own = self.instance(call)?;
                // Inside `new Repo { ... }`, `this` and `super` start at that Repo, unless the body declares the
                // method itself: that one has no node.
                let anonymous = own.kind() == "instance_expression";
                if anonymous {
                    let body = kids(own).filter(|c| BODIES.contains(&c.kind()));
                    let declares = body
                        .into_iter()
                        .any(|b| self.declared(b, src).values.contains_key(callee));
                    if name == "this" && declares {
                        return None;
                    }
                    own = self.made(Some(own), src)?;
                }
                // The Repo of `new Repo { ... }` is what `super` means: its own is not skipped.
                Some((own, name == "super" && !anonymous))
            }
            "field_expression" => {
                let value = recv.child_by_field_name("value")?;
                let outer = node_text(value, src);
                let field = node_text(recv.child_by_field_name("field")?, src);
                if field == "this" {
                    let mut p = self.up(call);
                    while let Some(s) = p
                        && !(OWNERS.contains(&s.kind()) && field_text(s, "name", src) == outer)
                    {
                        p = self.up(s);
                    }
                    return typed(p);
                }
                // `this.repo.m()`
                let own = self.instance(call).filter(|_| outer == "this")?;
                let bodies = kids(own).filter(|c| BODIES.contains(&c.kind()));
                for scope in std::iter::once(own).chain(bodies) {
                    if let Some(t) = self.bound(scope, &field, src) {
                        return typed(t);
                    }
                }
                typed(self.inherited(own, &field, src).flatten())
            }
            _ => typed(self.made(Some(recv), src)),
        }
    }

    /// The byte of the declaration of the method `name` that `call` on `recv` runs. A method
    /// with a body wins over one a later trait only declares.
    pub(super) fn target(
        &mut self,
        call: Node<'t>,
        recv: Node<'t>,
        name: &str,
        src: &[u8],
    ) -> Option<u32> {
        let (class, sup) = self.receiver(call, recv, name, src)?;
        let order = self.linearization(class, src)?;
        let mut declared = None;
        for (i, c) in order.iter().enumerate().skip(usize::from(sup)) {
            let bodies = kids(*c).filter(|b| BODIES.contains(&b.kind()));
            let Some(m) = bodies
                .filter_map(|b| self.declared(b, src).methods.get(name).copied())
                .next()
            else {
                continue;
            };
            // The class's own goes first, with a body or not.
            if m.kind() == "function_definition" || i == 0 {
                return Some(m.start_byte());
            }
            declared.get_or_insert(m.start_byte());
        }
        declared
    }
}

/// The names a pattern binds, each with its type node when it has one.
fn pattern<'t>(p: Node<'t>, src: &[u8]) -> Vec<(String, Option<Node<'t>>)> {
    let mut out = Vec::new();
    let mut stack = vec![(p, None)];
    while let Some((n, t)) = stack.pop() {
        if n.kind() == "identifier" {
            out.push((node_text(n, src).into_owned(), t));
        } else if n.kind() == "typed_pattern" {
            if let Some(inner) = n.child_by_field_name("pattern") {
                stack.push((inner, n.child_by_field_name("type")));
            }
        } else {
            stack.extend(kids(n).map(|c| (c, None)));
        }
    }
    out
}

fn private(n: Node<'_>, src: &[u8]) -> bool {
    kids(n).any(|c| c.kind() == "modifiers" && node_text(c, src).starts_with("private"))
}
