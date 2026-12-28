//! Port of upstream `extractors/r.py` (0.9.133): functions, R6/S4/R5/ggproto classes and their
//! methods, top-level variables, `library` / `require` packages, `source` imports and calls of a
//! `.r` file.
//!
//! A call binds in the extractor to a definition of an enclosing scope. Any other call binds only
//! to a definition of a file that the caller's file sources ([`bind`]).

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};

use arborist::Node;
use gostd::strings::trim_space;

use super::builder::{Builder, line, node_text, parse_root, walk};
use super::extract::{Def, Imp, Result};
use super::idsalt::FileIds;
use crate::idutil::make_id;
use crate::langfamily;
use crate::model::{Confidence, Edge, Loc, Node as GraphNode, Relation};

const CLASS_CONSTRUCTORS: [&str; 3] = ["R6Class", "setRefClass", "ggproto"];

/// Calls that no sourced file is asked for.
const NON_PROJECT_CALLS: [&str; 13] = [
    "R6Class",
    "c",
    "get",
    "ggproto",
    "library",
    "list",
    "print",
    "require",
    "setClass",
    "setGeneric",
    "setMethod",
    "setRefClass",
    "source",
];

/// In one read: `Node::child(i)` reads the siblings before it again.
fn named<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    let mut out = Vec::new();
    n.named_children(&mut out);
    out
}

fn text<'s>(n: Node<'_>, src: &'s [u8]) -> Cow<'s, str> {
    node_text(n, src)
}

fn unquote(s: &str) -> &str {
    let s = trim_space(s);
    let quoted = |q: char| s.strip_prefix(q).and_then(|r| r.strip_suffix(q));
    quoted('"').or_else(|| quoted('\'')).unwrap_or(s)
}

/// The value of an `argument`: its last named child that is not its name.
fn value_of(argument: Node<'_>) -> Option<Node<'_>> {
    let name = argument.child_by_field_name("name");
    named(argument).into_iter().rfind(|&c| Some(c) != name)
}

fn string_of(argument: Node<'_>, src: &[u8]) -> String {
    value_of(argument).map_or_else(String::new, |v| unquote(&text(v, src)).to_string())
}

/// The arguments of a `call` node.
fn args_of(call: Node<'_>) -> Vec<Node<'_>> {
    let arguments = call.child_by_field_name("arguments");
    let mut out = arguments.map_or_else(Vec::new, named);
    out.retain(|a| a.kind() == "argument");
    out
}

/// The function a `call` node names, without a `pkg::` qualifier.
fn callee<'s>(call: Node<'_>, src: &'s [u8]) -> Cow<'s, str> {
    let f = call.child_by_field_name("function");
    let name = f.map_or(Cow::Borrowed(""), |f| text(f, src));
    match name.rsplit_once("::") {
        Some((_, last)) => Cow::Owned(trim_space(last).to_string()),
        None => name,
    }
}

/// `name <- value`, `value -> name` and their kin: the name's node and the value.
fn binding<'t>(n: Node<'t>, src: &[u8]) -> Option<(Node<'t>, Node<'t>)> {
    if n.kind() != "binary_operator" {
        return None;
    }
    let lhs = n.child_by_field_name("lhs")?;
    let rhs = n.child_by_field_name("rhs")?;
    let (name, value) = match &*text(n.child_by_field_name("operator")?, src) {
        "->" | "->>" => (rhs, lhs),
        "<-" | "<<-" | "=" => (lhs, rhs),
        _ => return None,
    };
    (name.kind() == "identifier").then_some((name, value))
}

/// A statement still to read, with the scope that declares what it binds.
struct Todo<'t> {
    node: Node<'t>,
    owner: String,
    top: bool,
}

/// Puts the children of `node` on the stack, the first on top.
fn push<'t>(todo: &mut Vec<Todo<'t>>, node: Node<'t>, owner: &str, top: bool) {
    todo.extend(named(node).into_iter().rev().map(|node| Todo {
        node,
        owner: owner.to_string(),
        top,
    }));
}

struct R<'t, 's> {
    b: Builder,
    src: &'s [u8],
    edges: HashSet<(String, String, Relation)>,
    /// Scope id and name -> the function of that name.
    defs: HashMap<(String, String), String>,
    parents: HashMap<String, String>,
    classes: HashMap<String, String>,
    bodies: Vec<(String, Node<'t>)>,
}

impl<'t> R<'t, '_> {
    fn edge(&mut self, from: &str, to: &str, relation: Relation, loc: Loc) {
        let key = (from.to_string(), to.to_string(), relation);
        if from == to || !self.edges.insert(key) {
            return;
        }
        self.b.res.edges.push(Edge {
            source: from.into(),
            target: to.into(),
            relation,
            confidence: Confidence::EXTRACTED,
            source_file: self.b.src,
            source_location: loc,
            ..Edge::default()
        });
    }

    /// A node of no file: a package or a function of one.
    fn external(&mut self, id: &str, label: &str) {
        if self.b.seen.insert(id.to_string()) {
            self.b.res.nodes.push(GraphNode {
                id: id.into(),
                label: label.into(),
                file_type: "code".into(),
                ..GraphNode::default()
            });
        }
    }

    fn def(&mut self, id: &str, name: &str) {
        self.b.res.defs.push(Def {
            id: id.into(),
            name: name.into(),
            file: (&self.b.file).into(),
            ..Def::default()
        });
    }

    fn id_in(&self, owner: &str, name: &str) -> String {
        // `make_id` drops punctuation: `%||%` would be empty, `%foo%` would be `foo`.
        if make_id(&[name]).is_empty() || name.starts_with('`') {
            let hex: String = name.bytes().map(|c| format!("{c:02x}")).collect();
            return format!("{owner}__operator__{hex}");
        }
        // Verbatim, so the scope of an operator keeps its own namespace.
        if owner.contains("__operator__") {
            return format!("{owner}_{}", make_id(&[name]));
        }
        self.b.child_id(owner, name)
    }

    /// Declares the function `name` and puts its body on the stack.
    fn function(
        &mut self,
        todo: &mut Vec<Todo<'t>>,
        name: &str,
        at: Node<'t>,
        body: Option<Node<'t>>,
        owner: &str,
        relation: Relation,
    ) {
        let id = self.id_in(owner, name);
        self.b.add_node(&id, &format!("{name}()"), line(at));
        self.edge(owner, &id, relation, line(at));
        self.def(&id, name);
        self.defs
            .insert((owner.to_string(), name.to_string()), id.clone());
        self.parents.entry(id.clone()).or_insert(owner.to_string());
        if let Some(body) = body {
            push(todo, body, &id, false);
            self.bodies.push((id, body));
        }
    }

    fn class(&mut self, name: &str, at: Node<'_>, owner: &str) -> String {
        let id = self.b.id(&["class", name]);
        self.b.add_node(&id, name, line(at));
        self.edge(owner, &id, Relation::CONTAINS, line(at));
        self.def(&id, name);
        self.parents.entry(id.clone()).or_insert(owner.to_string());
        self.classes.insert(name.to_string(), id.clone());
        id
    }

    /// The superclass and the listed methods of a class constructor call.
    fn members(&mut self, todo: &mut Vec<Todo<'t>>, class: &str, call: Node<'t>) {
        let src = self.src;
        let mut methods = Vec::new();
        for argument in args_of(call) {
            let key = argument.child_by_field_name("name");
            let key = key.map_or(Cow::Borrowed(""), |k| text(k, src));
            let Some(value) = value_of(argument) else {
                continue;
            };
            // R6Class says `inherit`, setClass and setRefClass say `contains`.
            if matches!(&*key, "inherit" | "contains") {
                let base = string_of(argument, src);
                let base = base.rsplit('$').next().unwrap_or_default();
                if !base.is_empty() {
                    let id = self.classes.get(base).cloned().unwrap_or_else(|| {
                        let id = make_id(&["r", "class", base]);
                        self.external(&id, base);
                        id
                    });
                    self.edge(class, &id, Relation::INHERITS, line(value));
                }
            }
            if !matches!(&*key, "public" | "private" | "active" | "methods")
                || value.kind() != "call"
                || callee(value, src) != "list"
            {
                continue;
            }
            for member in args_of(value) {
                if let (Some(n), Some(f)) = (member.child_by_field_name("name"), value_of(member))
                    && f.kind() == "function_definition"
                {
                    methods.push((n, f));
                }
            }
        }
        // Each puts its body on top of the stack, so the last goes first.
        let at = self.bodies.len();
        for (n, f) in methods.into_iter().rev() {
            let body = f.child_by_field_name("body");
            self.function(todo, &text(n, src), f, body, class, Relation::METHOD);
        }
        self.bodies[at..].reverse();
    }

    /// `library`, `require`, `source`, `setClass`, `setRefClass`, `setMethod` and `setGeneric`.
    fn declaration(&mut self, todo: &mut Vec<Todo<'t>>, call: Node<'t>, owner: &str) -> bool {
        let src = self.src;
        let args = args_of(call);
        let Some(&first) = args.first() else {
            return false;
        };
        let name = string_of(first, src);
        match &*callee(call, src) {
            "library" | "require" => {
                if !name.is_empty() {
                    let id = make_id(&["r", "package", &name]);
                    self.external(&id, &name);
                    let file = self.b.file_id.clone();
                    self.edge(&file, &id, Relation::IMPORTS, line(call));
                }
            }
            "source" => {
                if !name.is_empty() && !name.contains(['$', '(']) {
                    self.b.res.imps.push(Imp {
                        file_id: self.b.file_id.clone(),
                        file: self.b.file.clone(),
                        spec: name,
                        loc: line(call),
                        rel: true,
                        ..Imp::default()
                    });
                }
            }
            "setClass" | "setRefClass" => {
                if !name.is_empty() {
                    let id = match self.classes.get(&name) {
                        Some(id) => id.clone(),
                        None => self.class(&name, call, owner),
                    };
                    self.members(todo, &id, call);
                }
            }
            "setMethod" if args.len() >= 3 => {
                let class = string_of(args[1], src);
                let implementation = value_of(args[args.len() - 1]);
                if let Some(f) = implementation
                    && !name.is_empty()
                    && !class.is_empty()
                {
                    let id = match self.classes.get(&class) {
                        Some(id) => id.clone(),
                        None => self.class(&class, call, owner),
                    };
                    if f.kind() == "function_definition" {
                        let body = f.child_by_field_name("body");
                        self.function(todo, &name, f, body, &id, Relation::METHOD);
                    }
                }
            }
            "setGeneric" => {
                if !name.is_empty() {
                    self.function(todo, &name, call, None, owner, Relation::CONTAINS);
                }
            }
            _ => return false,
        }
        true
    }

    fn declare(&mut self, root: Node<'t>) {
        let src = self.src;
        let mut todo = Vec::new();
        push(&mut todo, root, &self.b.file_id, true);
        while let Some(Todo { node, owner, top }) = todo.pop() {
            if let Some((name_node, value)) = binding(node, src) {
                let name = text(name_node, src);
                if value.kind() == "function_definition" {
                    let body = value.child_by_field_name("body");
                    self.function(&mut todo, &name, value, body, &owner, Relation::CONTAINS);
                } else if value.kind() == "call"
                    && CLASS_CONSTRUCTORS.contains(&&*callee(value, src))
                {
                    let given = args_of(value).first().map(|&a| string_of(a, src));
                    let given = given.filter(|g| !g.is_empty());
                    let class = given.unwrap_or_else(|| name.to_string());
                    let id = self.class(&class, node, &owner);
                    self.members(&mut todo, &id, value);
                } else if top {
                    let id = self.id_in(&owner, &name);
                    self.b.add_node(&id, &name, line(name_node));
                    self.edge(&owner, &id, Relation::CONTAINS, line(name_node));
                }
                continue;
            }
            if node.kind() == "call" && self.declaration(&mut todo, node, &owner) {
                continue;
            }
            // The grammar puts a right assignment after a one-expression body inside that body.
            if node.kind() == "function_definition" {
                if let Some(body) = node.child_by_field_name("body")
                    && let Some(op) = body.child_by_field_name("operator")
                    && matches!(&*text(op, src), "->" | "->>")
                    && let Some((name, value)) = binding(body, src)
                {
                    let name = text(name, src);
                    let relation = Relation::CONTAINS;
                    self.function(&mut todo, &name, node, Some(value), &owner, relation);
                }
                continue;
            }
            push(&mut todo, node, &owner, top);
        }
    }

    fn local(&self, caller: &str, name: &str) -> Option<String> {
        let mut scope = Some(caller);
        while let Some(s) = scope {
            if let Some(id) = self.defs.get(&(s.to_string(), name.to_string())) {
                return Some(id.clone());
            }
            scope = self.parents.get(s).map(String::as_str);
        }
        None
    }

    fn call(&mut self, caller: &str, n: Node<'_>) {
        let src = self.src;
        let Some(f) = n.child_by_field_name("function") else {
            return;
        };
        let part = |name| f.child_by_field_name(name);
        match f.kind() {
            "identifier" => {
                let name = text(f, src);
                if let Some(to) = self.local(caller, &name) {
                    self.edge(caller, &to, Relation::CALLS, line(n));
                } else if !NON_PROJECT_CALLS.contains(&&*name) {
                    self.b.call(caller, &name, line(n));
                }
            }
            // `self$m()` and `private$m()`; `super$m()` is of a class this file may not have.
            "extract_operator" => {
                if let (Some(on), Some(m)) = (part("lhs"), part("rhs"))
                    && matches!(&*text(on, src), "self" | "private")
                    && let Some(to) = self.local(caller, &text(m, src))
                {
                    self.edge(caller, &to, Relation::CALLS, line(n));
                }
            }
            "namespace_operator" => {
                if let (Some(package), Some(function)) = (part("lhs"), part("rhs")) {
                    let (package, function) = (text(package, src), text(function, src));
                    let pid = make_id(&["r", "package", &package]);
                    self.external(&pid, &package);
                    let id = make_id(&[&pid, "function", &function]);
                    self.external(&id, &format!("{package}::{function}()"));
                    self.edge(caller, &id, Relation::CALLS, line(n));
                }
            }
            _ => {}
        }
    }
}

/// `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_r(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, arborist_grammars::r::language(), |root| {
        let mut r = R {
            b: Builder::new(rel),
            src,
            edges: HashSet::new(),
            defs: HashMap::new(),
            parents: HashMap::new(),
            classes: HashMap::new(),
            bodies: Vec::new(),
        };
        r.declare(root);
        for (caller, body) in std::mem::take(&mut r.bodies) {
            walk(Some(body), |n| {
                if n.kind() == "call" {
                    r.call(&caller, n);
                }
                // A nested function is a body of its own, or no caller at all.
                n.kind() != "function_definition"
            });
        }
        r.b.res
    })
}

/// The passes over the whole corpus: [`sourced_calls`], and a superclass no class of its file has
/// ends on the one R class of that name (upstream's stub rewiring).
pub(crate) fn bind(
    results: &[Cow<'_, Result>],
    nodes: &mut [Vec<GraphNode>],
    edges: &mut Vec<Vec<Edge>>,
) {
    let r_files: Vec<&Result> = (results.iter())
        .map(|r| &**r)
        .filter(|r| langfamily::of(&r.file) == "r")
        .collect();
    if r_files.is_empty() {
        return;
    }
    let calls = sourced_calls(results, &r_files, edges);
    // Stub id -> the class of its name; `None` when two files have one.
    let mut classes: HashMap<String, Option<&str>> = HashMap::new();
    for r in &r_files {
        let labels: HashSet<(&str, &str)> = (r.nodes.iter())
            .map(|n| (n.id.as_str(), n.label.as_str()))
            .collect();
        for d in r
            .defs
            .iter()
            .filter(|d| labels.contains(&(&*d.id, &*d.name)))
        {
            (classes.entry(make_id(&["r", "class", &d.name])))
                .and_modify(|c| *c = c.filter(|&c| c == &*d.id))
                .or_insert(Some(&d.id));
        }
    }
    let mut bound = HashSet::new();
    for e in edges.iter_mut().flatten() {
        if e.relation == Relation::INHERITS
            && let Some(&Some(class)) = classes.get(e.target.as_str())
        {
            bound.insert(e.target.to_string());
            e.target = class.into();
        }
    }
    for part in nodes {
        part.retain(|n| !n.source_file.is_empty() || !bound.contains(n.id.as_str()));
    }
    edges.push(calls);
}

/// Upstream `resolve_r_sourced_calls`: a call that its own file does not define binds to the one
/// definition of its name in the R files that the file sources.
fn sourced_calls(
    results: &[Cow<'_, Result>],
    r_files: &[&Result],
    edges: &[Vec<Edge>],
) -> Vec<Edge> {
    let fids = FileIds::new(results);
    let files: HashMap<String, &Result> =
        (r_files.iter()).map(|&r| (fids.of(&r.file), r)).collect();
    let mut sourced: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for e in edges.iter().flatten() {
        if e.relation == Relation::IMPORTS_FROM
            && files.contains_key(e.source.as_str())
            && files.contains_key(e.target.as_str())
        {
            let of = sourced.entry(&e.source).or_default();
            of.insert(&e.target);
        }
    }
    let mut callables: HashMap<(&str, &str), BTreeSet<&str>> = HashMap::new();
    for &file in sourced.values().flatten() {
        for d in &files[file].defs {
            (callables.entry((file, &d.name)).or_default()).insert(&d.id);
        }
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for r in r_files {
        let Some(of) = sourced.get(fids.of(&r.file).as_str()) else {
            continue;
        };
        for c in &r.calls {
            let c = r.call(c);
            let found: BTreeSet<&str> = (of.iter())
                .filter_map(|&file| callables.get(&(file, c.callee.as_str())))
                .flatten()
                .copied()
                .collect();
            let mut found = found.into_iter();
            let (Some(to), None) = (found.next(), found.next()) else {
                continue;
            };
            if to == c.caller_id || !seen.insert((c.caller_id.clone(), to)) {
                continue;
            }
            out.push(Edge {
                source: (&c.caller_id).into(),
                target: to.into(),
                relation: Relation::CALLS,
                context: "sourced_call",
                confidence: Confidence::EXTRACTED,
                source_file: crate::model::file_of(&r.file),
                source_location: c.loc,
                ..Edge::default()
            });
        }
    }
    out
}
