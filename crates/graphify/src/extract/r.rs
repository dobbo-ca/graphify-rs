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
use crate::idutil::{bound_id, make_id};
use crate::model::{Confidence, Edge, Loc, Node as GraphNode, Relation, Text};

const CLASS_CONSTRUCTORS: [&str; 3] = ["R6Class", "setRefClass", "ggproto"];

/// Calls that declare or import; the last arm of `R::declaration` is `setGeneric`.
const DECLARATIONS: [&str; 7] = [
    "library",
    "require",
    "source",
    "setClass",
    "setRefClass",
    "setMethod",
    "setGeneric",
];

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

/// The scopes inside each other that are read: an id holds the names of all of them. Upstream
/// reads nothing of a file with some hundreds (Python's recursion limit).
const MAX_SCOPES: usize = 100;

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

/// The function a `call` node names, without a `pkg::` qualifier; empty when it is no name. As
/// upstream, `pkg:::f` is not `f`.
fn callee<'s>(call: Node<'_>, src: &'s [u8]) -> Cow<'s, str> {
    let f = call.child_by_field_name("function").and_then(|f| {
        let of = |field| f.child_by_field_name(field);
        match f.kind() {
            "identifier" => Some(f),
            "namespace_operator" if text(of("operator")?, src) == "::" => of("rhs"),
            _ => None,
        }
    });
    f.map_or(Cow::Borrowed(""), |f| text(f, src))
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

/// How a node is read.
#[derive(Clone, Copy, PartialEq)]
enum Read {
    /// A statement, at the top level or in a function.
    Top,
    Nested,
    /// The `inherit` or `contains` argument of a class.
    Superclass,
    /// `name = function` in a list of methods.
    Method,
}

/// A node still to read, with the scope that declares what it binds.
struct Todo<'t> {
    node: Node<'t>,
    owner: String,
    read: Read,
}

/// Puts the children of `node` on the stack, the first on top.
fn push<'t>(todo: &mut Vec<Todo<'t>>, node: Node<'t>, owner: &str, read: Read) {
    todo.extend(named(node).into_iter().rev().map(|node| Todo {
        node,
        owner: owner.to_string(),
        read,
    }));
}

struct R<'t, 's> {
    b: Builder,
    src: &'s [u8],
    edges: HashSet<(String, String, Relation)>,
    /// Scope id and name -> the function of that name.
    defs: HashMap<(String, String), String>,
    parents: HashMap<String, String>,
    /// The nodes that a call can bind to: not a variable.
    callable: HashSet<String>,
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

    /// The node of a function or a class. When a variable has the id, it stays a variable.
    fn callable(&mut self, id: &str, name: &str, label: &str, loc: Loc) {
        if !self.b.seen.contains(id) {
            self.callable.insert(id.to_string());
        }
        self.b.add_node(id, label, loc);
        if !self.callable.contains(id) {
            return;
        }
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
            return bound_id(&format!("{owner}__operator__{hex}")).into_owned();
        }
        // Verbatim, so the scope of an operator keeps its own namespace.
        if owner.contains("__operator__") {
            return bound_id(&format!("{owner}_{}", make_id(&[name]))).into_owned();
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
        if self.scopes(owner).nth(MAX_SCOPES).is_some() {
            return;
        }
        let id = self.id_in(owner, name);
        self.callable(&id, name, &format!("{name}()"), line(at));
        self.edge(owner, &id, relation, line(at));
        self.defs
            .insert((owner.to_string(), name.to_string()), id.clone());
        self.parents.insert(id.clone(), owner.to_string());
        if let Some(body) = body {
            push(todo, body, &id, Read::Nested);
            self.bodies.push((id, body));
        }
    }

    fn class(&mut self, name: &str, at: Node<'_>, owner: &str) -> String {
        let id = self.b.id(&["class", name]);
        self.callable(&id, name, name, line(at));
        self.edge(owner, &id, Relation::CONTAINS, line(at));
        self.parents.insert(id.clone(), owner.to_string());
        self.classes.insert(name.to_string(), id.clone());
        id
    }

    /// Puts the superclass and the listed methods of a class constructor call on the stack.
    fn members(&self, todo: &mut Vec<Todo<'t>>, class: &str, call: Node<'t>) {
        let src = self.src;
        let from = todo.len();
        let mut add = |node, read| {
            todo.push(Todo {
                node,
                owner: class.to_string(),
                read,
            });
        };
        for argument in args_of(call) {
            let key = argument.child_by_field_name("name");
            match &*key.map_or(Cow::Borrowed(""), |k| text(k, src)) {
                // R6Class says `inherit`, setClass and setRefClass say `contains`.
                "inherit" | "contains" => add(argument, Read::Superclass),
                "public" | "private" | "active" | "methods" => {
                    let list = value_of(argument).filter(|v| {
                        let f = v.child_by_field_name("function");
                        v.kind() == "call" && f.is_some_and(|f| text(f, src) == "list")
                    });
                    for member in list.map_or_else(Vec::new, args_of) {
                        add(member, Read::Method);
                    }
                }
                _ => {}
            }
        }
        todo[from..].reverse();
    }

    fn superclass(&mut self, argument: Node<'_>, class: &str) {
        let Some(value) = value_of(argument) else {
            return;
        };
        let base = string_of(argument, self.src);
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

    /// `library`, `require`, `source`, `setClass`, `setRefClass`, `setMethod` and `setGeneric`.
    fn declaration(&mut self, todo: &mut Vec<Todo<'t>>, call: Node<'t>, owner: &str) -> bool {
        let src = self.src;
        let args = args_of(call);
        let Some(&first) = args.first() else {
            return false;
        };
        let what = callee(call, src);
        if !DECLARATIONS.contains(&&*what) || what == "setMethod" && args.len() < 3 {
            return false;
        }
        let name = string_of(first, src);
        match &*what {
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
                        from_import: true,
                        up: vec![SOURCE.into()],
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
            "setMethod" => {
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
            _ => {
                if !name.is_empty() {
                    self.function(todo, &name, call, None, owner, Relation::CONTAINS);
                }
            }
        }
        true
    }

    fn declare(&mut self, root: Node<'t>) {
        let src = self.src;
        let mut todo = Vec::new();
        push(&mut todo, root, &self.b.file_id, Read::Top);
        while let Some(Todo { node, owner, read }) = todo.pop() {
            if read == Read::Superclass {
                self.superclass(node, &owner);
                continue;
            }
            if read == Read::Method {
                if let (Some(n), Some(f)) = (node.child_by_field_name("name"), value_of(node))
                    && f.kind() == "function_definition"
                {
                    let (name, body) = (text(n, src), f.child_by_field_name("body"));
                    self.function(&mut todo, &name, f, body, &owner, Relation::METHOD);
                }
                continue;
            }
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
                } else if read == Read::Top {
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
            push(&mut todo, node, &owner, read);
        }
    }

    /// `scope` and those around it. A class that its own method declares again makes a cycle.
    fn scopes<'a>(&'a self, scope: &'a str) -> impl Iterator<Item = &'a str> {
        let mut seen = HashSet::new();
        std::iter::successors(Some(scope), |s| self.parents.get(*s).map(String::as_str))
            .take_while(move |s| seen.insert(*s))
    }

    fn local(&self, caller: &str, name: &str) -> Option<String> {
        (self.scopes(caller))
            .find_map(|s| self.defs.get(&(s.to_string(), name.to_string())))
            .cloned()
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
                    && on.kind() == "identifier"
                    && m.kind() == "identifier"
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

/// The `up` of a `source()` import. No shell import has it: an Rscript and a shell script can both
/// have no extension.
const SOURCE: &str = "source()";

/// Whether `im` is a `source()`: an extensionless script (a shebang) can be of any language.
pub(crate) fn is_source(im: &Imp) -> bool {
    im.from_import && im.up == [SOURCE]
}

/// `src` for the grammar, whose scanner reads each `r"(` without its `)"` to the end of the file.
/// There a `v` stands for the `r`: it too is an identifier, or an escape in a string, so the tree
/// is the same.
fn without_open_raw_strings(src: &[u8]) -> Cow<'_, [u8]> {
    let hyphens = |at: usize| src[at..].iter().take_while(|&&c| c == b'-').count();
    let quote = |at: usize| src.get(at).copied().filter(|c| matches!(c, b'"' | b'\''));
    // The closing bracket, the hyphens and the quote of a raw string -> the last place they are at.
    let mut last = HashMap::new();
    for (i, &c) in src.iter().enumerate() {
        if matches!(c, b')' | b']' | b'}') {
            let n = hyphens(i + 1);
            if let Some(q) = quote(i + 1 + n) {
                last.insert((c, n, q), i);
            }
        }
    }
    let mut out = Cow::Borrowed(src);
    for (i, &c) in src.iter().enumerate() {
        let Some(q) = quote(i + 1).filter(|_| matches!(c, b'r' | b'R')) else {
            continue;
        };
        let n = hyphens(i + 2);
        let close = match src.get(i + 2 + n) {
            Some(b'(') => b')',
            Some(b'[') => b']',
            Some(b'{') => b'}',
            _ => continue,
        };
        // The `r` of the keyword `for` starts no raw string.
        if last.get(&(close, n, q)).is_none_or(|&end| end < i) && !src[..i].ends_with(b"fo") {
            out.to_mut()[i] = if c == b'r' { b'v' } else { b'V' };
        }
    }
    out
}

/// `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_r(rel: &str, src: &[u8]) -> Option<Result> {
    let text = without_open_raw_strings(src);
    parse_root(&text, arborist_grammars::r::language(), |root| {
        let mut r = R {
            b: Builder::new(rel),
            src,
            edges: HashSet::new(),
            callable: HashSet::new(),
            defs: HashMap::new(),
            parents: HashMap::new(),
            classes: HashMap::new(),
            bodies: Vec::new(),
        };
        r.b.res.r_lang = true;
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

/// The passes over the whole corpus: [`sourced_calls`], and a superclass that its file does not declare
/// ends on the one R class or variable of that name (upstream's stub rewiring).
pub(crate) fn bind(
    results: &[Cow<'_, Result>],
    nodes: &mut [Vec<GraphNode>],
    edges: &mut Vec<Vec<Edge>>,
) {
    let r_files: Vec<&Result> = (results.iter())
        .map(|r| &**r)
        .filter(|r| r.r_lang)
        .collect();
    if r_files.is_empty() {
        return;
    }
    let calls = sourced_calls(results, &r_files, edges);
    // Name -> its class, and its variable (`Base <- setClass("Base")` makes one alone); `None`
    // when two files have one.
    let mut named: [HashMap<&str, Option<&str>>; 2] = Default::default();
    for r in &r_files {
        let defs: HashSet<&str> = r.defs.iter().map(|d| &*d.id).collect();
        for n in r.nodes.iter().skip(1) {
            if n.source_file.is_empty() || n.label.ends_with("()") {
                continue;
            }
            let variable = !defs.contains(n.id.as_str());
            (named[usize::from(variable)].entry(&n.label))
                .and_modify(|c| *c = None)
                .or_insert(Some(&n.id));
        }
    }
    let [classes, variables] = named;
    // By the label, as upstream: the ids of `base` and `Base` are the same.
    let mut bound: HashMap<Text, Text> = HashMap::new();
    for n in nodes.iter().flatten().filter(|n| n.source_file.is_empty()) {
        let name = n.label.as_str();
        if let Some(&Some(class)) = classes.get(name).or_else(|| variables.get(name))
            && *n.id == *make_id(&["r", "class", &n.label])
        {
            bound.insert(n.id, class.into());
        }
    }
    for e in edges.iter_mut().flatten() {
        if e.relation == Relation::INHERITS
            && let Some(&class) = bound.get(&e.target)
        {
            e.target = class;
        }
    }
    for part in nodes {
        part.retain(|n| !n.source_file.is_empty() || !bound.contains_key(&n.id));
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
