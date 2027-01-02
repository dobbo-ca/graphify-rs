//! Port of upstream `extractors/erlang.py` (0.9.133): the module, functions (by name and arity),
//! records, types, macros, behaviours, includes, exports and calls of a `.erl`, `.hrl` or
//! `.escript` file. [`bind`] is `resolve_erlang_remote_calls`, plus upstream's rewire of a
//! behaviour to the module that declares it.
//!
//! No node is a `Def`: a function is named by name and arity, which no other resolver reads.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use arborist::Node;
use gostd::filepath;
use gostd::strings::trim_space;

use super::builder::{Builder, line, node_text, parse_root, walk};
use super::extract::Result;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Node as GraphNode, Relation, context_of, rel as rel_of};

/// An atom as written, without the quotes of `'a'`.
fn atom(s: &str) -> &str {
    let s = trim_space(s);
    s.strip_prefix('\'')
        .and_then(|x| x.strip_suffix('\''))
        .unwrap_or(s)
}

/// The bytes of `module:function` that can name one: two atoms of 255 characters, and blanks.
const MAX_REMOTE: u32 = 4096;

fn atom_of(n: Node<'_>, src: &[u8]) -> String {
    atom(&node_text(n, src)).to_string()
}

fn named<'t>(n: Node<'t>) -> impl Iterator<Item = Node<'t>> {
    let mut out = Vec::new();
    n.children(&mut out);
    out.into_iter().filter(|c| c.is_named())
}

fn descendant<'t>(n: Node<'t>, kind: &str) -> Option<Node<'t>> {
    let mut found = None;
    walk(Some(n), |c| {
        if found.is_none() && c.kind() == kind {
            found = Some(c);
        }
        found.is_none()
    });
    found
}

/// The arity of `name/arity`, as Python's `int` reads it (`1_0` is 10).
fn arity_of(n: Node<'_>, src: &[u8]) -> Option<usize> {
    let digits = node_text(descendant(n, "integer")?, src).replace('_', "");
    digits.parse().ok()
}

struct Ctx {
    b: Builder,
    edges: HashSet<(String, String, &'static str)>,
    /// (name, arity) -> the id of the function.
    functions: HashMap<(String, usize), String>,
}

impl Ctx {
    fn edge(&mut self, source: &str, target: &str, relation: &'static str, n: Node<'_>) {
        if source == target || !(self.edges).insert((source.into(), target.into(), relation)) {
            return;
        }
        self.b.res.edges.push(Edge {
            source: source.into(),
            target: target.into(),
            relation: rel_of(relation),
            confidence: Confidence::EXTRACTED,
            source_file: self.b.src,
            source_location: line(n),
            ..Edge::default()
        });
    }

    /// A node with no file: a behaviour or an `include_lib` header, one for the whole corpus.
    fn stub(&mut self, id: &str, label: &str, n: Node<'_>) {
        if self.b.seen.insert(id.to_string()) {
            self.b.res.nodes.push(GraphNode {
                id: id.into(),
                label: label.into(),
                file_type: "code".into(),
                source_location: line(n).to_string().into(),
                ..GraphNode::default()
            });
        }
    }

    /// The calls and `fun name/arity` references of the body of `caller`.
    fn calls(&mut self, body: Node<'_>, caller: &str, src: &[u8]) {
        walk(Some(body), |n| {
            match n.kind() {
                "call" => {
                    let (Some(callee), Some(args)) =
                        (n.child_by_field_name("expr"), n.child_by_field_name("args"))
                    else {
                        return true;
                    };
                    let arity = named(args).count();
                    if callee.kind() == "atom" {
                        let key = (atom_of(callee, src), arity);
                        if let Some(target) = self.functions.get(&key).cloned() {
                            self.edge(caller, &target, "calls", n);
                        }
                    } else if callee.kind() == "remote"
                        // An atom has at most 255 characters: what is longer names no function, and each
                        // `:f()` of a chain would keep the text before it.
                        && callee.end_byte() - callee.start_byte() <= MAX_REMOTE
                        && let Some((module, name)) = node_text(callee, src).split_once(':')
                    {
                        let name = format!("{}/{arity}", atom(name));
                        self.b.call_recv(caller, &name, atom(module), line(n));
                    }
                }
                "internal_fun" => {
                    if let (Some(name), Some(arity)) =
                        (n.child_by_field_name("fun"), n.child_by_field_name("arity"))
                    {
                        let key = arity_of(arity, src).map(|a| (atom_of(name, src), a));
                        if let Some(target) = key.and_then(|k| self.functions.get(&k)).cloned() {
                            self.edge(caller, &target, "indirect_call", n);
                        }
                    }
                }
                _ => {}
            }
            true
        });
    }
}

/// The scanner of the grammar reads a run of quotes to its end at each `""` in it, and from a
/// `"""` that no line closes to the end of the file: 1 MB of quotes takes 8 minutes (D-992). True
/// when it would read more than 2^30 bytes that way.
// ponytail: an estimate; a scanner in arborist-rs that remembers where it found no end needs none
fn endless_quotes(src: &[u8]) -> bool {
    let quotes = |b: &&u8| **b == b'"';
    let (mut cost, mut after, mut close) = (0, 0, 0);
    for line in src.split(|&b| b == b'\n').rev() {
        after += line.len() + 1;
        let line = line.trim_ascii();
        for run in line.split(|&b| b != b'"') {
            cost += run.len() * run.len() / 4;
        }
        let open = line.iter().rev().take_while(quotes).count();
        if open > 2 && open > close {
            cost += after * open / 2;
        }
        close = close.max(line.iter().take_while(quotes).count());
    }
    cost > 1 << 30
}

/// `None` when the parse budget stops the parse (see `builder`), or [`endless_quotes`].
pub(crate) fn extract_erlang(rel: &str, src: &[u8]) -> Option<Result> {
    if crate::ts::budget() != 0 && endless_quotes(src) {
        return None;
    }
    parse_root(src, arborist_grammars::erlang::language(), |root| {
        let mut c = Ctx {
            b: Builder::new(rel),
            edges: HashSet::new(),
            functions: HashMap::new(),
        };
        let file_id = c.b.file_id.clone();
        let top: Vec<Node<'_>> = named(root).collect();

        let mut module_id = file_id.clone();
        if let Some(decl) = top.iter().find(|n| n.kind() == "module_attribute")
            && let Some(name) = decl.child_by_field_name("name")
        {
            let module = atom_of(name, src);
            module_id = c.b.id(&["module", &module]);
            c.b.add_node(&module_id, &module, line(*decl));
            c.edge(&file_id, &module_id, "contains", *decl);
        }

        let mut bodies: Vec<(Node<'_>, String)> = Vec::new();
        let mut exports: Vec<((String, usize), Node<'_>)> = Vec::new();
        for &n in &top {
            match n.kind() {
                "export_attribute" => walk(Some(n), |fa| {
                    if fa.kind() == "fa"
                        && let (Some(name), Some(arity)) =
                            (descendant(fa, "atom"), arity_of(fa, src))
                    {
                        exports.push(((atom_of(name, src), arity), fa));
                    }
                    true
                }),
                "behaviour_attribute" => {
                    if let Some(name) = n.child_by_field_name("name") {
                        let text = atom_of(name, src);
                        let id = make_id(&["erlang", "behaviour", &text]);
                        c.stub(&id, &text, name);
                        c.edge(&module_id, &id, "implements", n);
                    }
                }
                "pp_include" | "pp_include_lib" => {
                    let Some(s) = named(n).find(|s| s.kind() == "string") else {
                        continue;
                    };
                    let include = node_text(s, src).trim_matches('"').to_string();
                    if n.kind() == "pp_include" {
                        let path = filepath::join(&[&filepath::dir(rel), &include]);
                        c.edge(&module_id, &make_id(&[&path]), "imports_from", n);
                    } else {
                        let id = make_id(&["erlang", "include_lib", &include]);
                        c.stub(&id, &include, s);
                        c.edge(&module_id, &id, "imports", n);
                    }
                }
                "record_decl" | "type_alias" | "opaque" | "pp_define" => {
                    let (kind, field) = match n.kind() {
                        "record_decl" => ("record", "name"),
                        "pp_define" => ("macro", "lhs"),
                        _ => ("type", "name"),
                    };
                    let Some(holder) = n.child_by_field_name(field) else {
                        continue;
                    };
                    let name_node = holder.child_by_field_name("name").unwrap_or(holder);
                    let name = match kind {
                        "macro" => node_text(name_node, src).into_owned(),
                        "type" => atom_of(name_node, src),
                        // `-record(?R, ..)`: the holder is a macro call with a name of its own.
                        _ => atom_of(holder, src),
                    };
                    let label = match kind {
                        "type" => {
                            let args = holder.child_by_field_name("args");
                            format!("{name}/{}", args.map_or(0, |a| named(a).count()))
                        }
                        _ => name.clone(),
                    };
                    let id = c.b.claim(
                        make_id(&[&module_id, kind, &name]),
                        &format!("{kind}\0{name}"),
                    );
                    c.b.add_node(&id, &label, line(n));
                    c.edge(&module_id, &id, "contains", n);
                }
                "fun_decl" => {
                    for clause in named(n).filter(|x| x.kind() == "function_clause") {
                        let (Some(name), Some(args)) = (
                            clause.child_by_field_name("name"),
                            clause.child_by_field_name("args"),
                        ) else {
                            continue;
                        };
                        let name = atom_of(name, src);
                        let arity = named(args).count();
                        let key = (name, arity);
                        let id = match c.functions.get(&key) {
                            Some(id) => id.clone(),
                            None => {
                                let (name, a) = (&key.0, arity.to_string());
                                let id = c.b.claim(
                                    make_id(&[&module_id, "function", name, &a]),
                                    &format!("function\0{name}\0{a}"),
                                );
                                c.b.add_node(&id, &format!("{name}/{a}"), line(clause));
                                c.edge(&module_id, &id, "contains", clause);
                                c.functions.insert(key, id.clone());
                                id
                            }
                        };
                        if let Some(body) = clause.child_by_field_name("body") {
                            bodies.push((body, id));
                        }
                    }
                }
                _ => {}
            }
        }

        for (key, spec) in exports {
            if let Some(target) = c.functions.get(&key).cloned() {
                c.edge(&module_id, &target, "exports", spec);
            }
        }
        for (body, caller) in bodies {
            c.calls(body, &caller, src);
        }
        c.b.res
    })
}

/// The module of an Erlang file: the id and name of its `-module` node, or the file's own.
fn module_of(r: &Result) -> (String, String) {
    // The bare id: a name with no letter or digit (`'!'`) adds nothing to it.
    let bare = make_id(&[&r.file, "module"]);
    let prefix = bare.clone() + "_";
    if let Some(n) = (r.nodes.iter()).find(|n| n.id == bare || n.id.starts_with(&prefix)) {
        return (n.id.to_string(), n.label.to_string());
    }
    let base = filepath::base(&r.file);
    let stem = base.rsplit_once('.').map_or(&*base, |(s, _)| s);
    (make_id(&[&r.file]), stem.to_string())
}

/// Upstream `resolve_erlang_remote_calls`: `mod:f(..)` binds to the one `f` of that arity in a
/// module `mod`. A behaviour that one module of the corpus declares is that module.
pub(crate) fn bind(
    results: &[Cow<'_, Result>],
    nodes: &mut [Vec<GraphNode>],
    edges: &mut [Vec<Edge>],
) {
    let erlang: Vec<&Result> = results
        .iter()
        .map(|r| &**r)
        .filter(|r| crate::langfamily::of(&r.file) == "erlang")
        .collect();
    if erlang.is_empty() {
        return;
    }
    let mut modules: HashMap<String, Vec<String>> = HashMap::new();
    let mut functions: HashMap<(String, &str), Vec<&str>> = HashMap::new();
    for r in &erlang {
        let (module_id, module) = module_of(r);
        if module_id != make_id(&[&r.file]) {
            let ids = modules.entry(module.clone()).or_default();
            ids.push(module_id.clone());
        }
        let prefix = make_id(&[&module_id, "function"]) + "_";
        let labels: HashMap<&str, &str> = (r.nodes.iter())
            .filter(|n| n.id.starts_with(&prefix))
            .map(|n| (n.id.as_str(), n.label.as_str()))
            .collect();
        for (id, label) in labels {
            functions
                .entry((module.clone(), label))
                .or_default()
                .push(id);
        }
    }

    let mut seen: HashSet<(String, String)> = (edges.iter().flatten())
        .filter(|e| e.relation == Relation::CALLS)
        .map(|e| (e.source.to_string(), e.target.to_string()))
        .collect();
    let mut remote = Vec::new();
    for r in &erlang {
        for call in &r.calls {
            let text = |i: u32| r.call_text[i as usize].as_str();
            let key = (text(call.recv).to_string(), text(call.callee));
            let caller = text(call.caller_id);
            if let Some([target]) = functions.get(&key).map(Vec::as_slice)
                && *target != caller
                && seen.insert((caller.to_string(), target.to_string()))
            {
                remote.push(Edge {
                    source: caller.into(),
                    target: (*target).into(),
                    relation: Relation::CALLS,
                    confidence: Confidence::EXTRACTED,
                    confidence_score: 1.0,
                    context: context_of("remote_call"),
                    source_file: crate::model::file_of(&r.file),
                    source_location: call.loc,
                    weight: 1.0,
                    ..Edge::default()
                });
            }
        }
    }

    // (file, behaviour stub) -> module, by the name as the file writes it: names that differ only in
    // what an id drops (`my-beh`, `my_beh`) share a stub.
    let mut behaviours: HashMap<(&str, &str), &str> = HashMap::new();
    for r in &erlang {
        for n in r.nodes.iter().filter(|n| n.source_file.is_empty()) {
            if let Some([id]) = modules.get(n.label.as_str()).map(Vec::as_slice) {
                behaviours.insert((&r.file, &n.id), id);
            }
        }
    }
    let (mut bound, mut unbound) = (HashSet::new(), HashSet::new());
    for e in edges.iter_mut().flatten() {
        if e.relation != Relation::IMPLEMENTS {
            continue;
        }
        match behaviours.get(&(e.source_file.as_str(), e.target.as_str())) {
            Some(id) => {
                bound.insert(e.target.to_string());
                e.target = (*id).into();
            }
            None => {
                unbound.insert(e.target.to_string());
            }
        }
    }
    bound.retain(|id| !unbound.contains(id));
    for part in nodes {
        part.retain(|n| !(n.source_file.is_empty() && bound.contains(n.id.as_str())));
    }
    if let Some(part) = edges.first_mut() {
        part.extend(remote);
    }
}
