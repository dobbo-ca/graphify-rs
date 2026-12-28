//! Port of upstream `extractors/elixir.py` (0.9.133) and the Elixir passes of `extract.py`:
//! modules, protocols, implementations, functions, `alias` / `import` / `require` / `use` and
//! calls of a `.ex` or `.exs` file.
//!
//! What binds across files (imports, `Mod.fun()` and bare calls into an imported module) goes to
//! [`resolve`] as `Result::ex_refs`, so no other language's binder reads it.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use arborist::Node;
use gostd::strings::trim_space;
use gostd::unicode::{is_letter, is_number};

use super::builder::{Builder, line, node_text, parse_root};
use super::extract::{Def, Result};
use super::resolve::MD_BUILTIN_GLOBALS;
use crate::cli::lookup::is_test_path;
use crate::idutil::{make_id, normalize_id, salt_id};
use crate::langfamily;
use crate::model::{self, Confidence, Edge, Loc, Relation};

const CONTAINERS: [&str; 3] = ["defmodule", "defprotocol", "defimpl"];
const DEFS: [&str; 7] = [
    "def",
    "defp",
    "defmacro",
    "defmacrop",
    "defguard",
    "defguardp",
    "defdelegate",
];
const IMPORTS: [&str; 4] = ["alias", "import", "require", "use"];
/// Keywords that are no call in a function body.
const SKIP: [&str; 20] = [
    "def",
    "defp",
    "defmodule",
    "defmacro",
    "defmacrop",
    "defstruct",
    "defprotocol",
    "defimpl",
    "defguard",
    "defdelegate",
    "alias",
    "import",
    "require",
    "use",
    "if",
    "unless",
    "case",
    "cond",
    "with",
    "for",
];

/// Modules nested deeper than this count as written at the top of the file: their full names and
/// scopes would grow with the square of the depth.
const MAX_NEST: usize = 32;

fn children<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    let mut out = Vec::new();
    n.children(&mut out);
    out
}

fn child<'t>(n: Node<'t>, kind: &str) -> Option<Node<'t>> {
    children(n).into_iter().find(|c| c.kind() == kind)
}

fn text(n: Node<'_>, src: &[u8]) -> String {
    node_text(n, src).into_owned()
}

/// One entry of `Result::ex_refs`. A tab in a name becomes a space, which gives the same id.
fn fact(parts: &[&str]) -> String {
    let parts: Vec<String> = parts.iter().map(|p| p.replace('\t', " ")).collect();
    parts.join("\t")
}

fn keyword(call: Node<'_>, src: &[u8]) -> Option<String> {
    child(call, "identifier").map(|c| text(c, src))
}

/// The value of the pair `key:` in the keywords of an argument list.
fn keyword_value<'t>(args: Node<'t>, key: &str, src: &[u8]) -> Option<Node<'t>> {
    for kw in children(args)
        .into_iter()
        .filter(|c| c.kind() == "keywords")
    {
        for pair in children(kw).into_iter().filter(|c| c.kind() == "pair") {
            let mut found = false;
            for sub in children(pair) {
                if sub.kind() == "keyword" {
                    let t = text(sub, src);
                    // The token holds the space after it, a line break too (`do:\n  expr`).
                    found = trim_space(&t).trim_end_matches(':') == key;
                } else if found {
                    return Some(sub);
                }
            }
        }
    }
    None
}

/// The module given for `key`: the `for:` of `defimpl`, the `as:` of `alias`.
fn keyword_alias(args: Node<'_>, key: &str, src: &[u8]) -> Option<String> {
    keyword_value(args, key, src)
        .filter(|v| v.kind() == "alias")
        .map(|v| text(v, src))
}

/// Every module an `alias` / `import` / `require` / `use` names: `Foo.Bar`, or each member of
/// `Foo.{Bar, Baz}`.
fn modules(args: Node<'_>, src: &[u8]) -> Vec<String> {
    for c in children(args) {
        match c.kind() {
            "alias" => return vec![text(c, src)],
            "dot" => {
                let base = child(c, "alias").map(|a| text(a, src));
                if let (Some(base), Some(tuple)) = (base, child(c, "tuple")) {
                    let members: Vec<String> = children(tuple)
                        .into_iter()
                        .filter(|m| m.kind() == "alias")
                        .map(|m| format!("{base}.{}", text(m, src)))
                        .collect();
                    if !members.is_empty() {
                        return members;
                    }
                }
                return vec![text(c, src)];
            }
            _ => {}
        }
    }
    Vec::new()
}

/// The name a definition head defines, under any `when` guard.
fn def_name(args: Node<'_>, src: &[u8]) -> Option<String> {
    for mut c in children(args) {
        while c.kind() == "binary_operator" {
            let head = children(c)
                .into_iter()
                .find(|s| matches!(s.kind(), "call" | "identifier" | "binary_operator"));
            match head {
                Some(h) => c = h,
                None => break,
            }
        }
        match c.kind() {
            "call" => {
                if let Some(name) = keyword(c, src) {
                    return Some(name);
                }
            }
            "identifier" => return Some(text(c, src)),
            _ => {}
        }
    }
    None
}

/// `(__MODULE__|Capital\w*)(.Capital\w*)*`: a receiver that names a module.
fn is_module_ref(s: &str) -> bool {
    s.split('.').enumerate().all(|(i, part)| {
        i == 0 && part == "__MODULE__"
            || part.starts_with(|c: char| c.is_ascii_uppercase())
                && part
                    .chars()
                    .all(|c| is_letter(c) || is_number(c) || c == '_')
    })
}

#[derive(Default)]
struct File {
    /// Module or function id -> the module around it.
    enclosing: HashMap<String, Option<String>>,
    /// Module id -> its full name; the ids in source order.
    names: HashMap<String, String>,
    order: Vec<String>,
    /// Scope -> its `alias` table (`None` is the top of the file).
    aliases: HashMap<Option<String>, HashMap<String, String>>,
    /// Scope -> the modules it `import`s or `use`s.
    imported: HashMap<Option<String>, Vec<String>>,
    /// (module or file, function name) -> id.
    defs: HashMap<(String, String), String>,
    /// Function name -> the modules (or the file) with one.
    owners: HashMap<String, Vec<String>>,
    /// (container, container's span) -> the plain ids that two names of it share.
    groups: HashMap<(String, u32, u32), HashMap<String, BTreeSet<String>>>,
}

impl File {
    /// `name` with its first segment read through the aliases visible from `scope`.
    fn expand(&self, name: &str, scope: Option<&str>) -> String {
        let (first, rest) = match name.split_once('.') {
            Some((f, r)) => (f, Some(r)),
            None => (name, None),
        };
        let mut scope = scope.map(str::to_string);
        let target = if first == "__MODULE__" {
            // `scope` is a module, or a function directly inside one.
            if let Some(s) = &scope
                && !self.names.contains_key(s)
            {
                scope = self.enclosing.get(s).cloned().flatten();
            }
            scope
                .and_then(|s| self.names.get(&s))
                .filter(|n| !n.is_empty())
        } else {
            let mut seen = HashSet::new();
            let mut found = None;
            while seen.insert(scope.clone()) {
                found = self.aliases.get(&scope).and_then(|t| t.get(first));
                if found.is_some() || scope.is_none() {
                    break;
                }
                scope = scope.and_then(|s| self.enclosing.get(&s).cloned().flatten());
            }
            found
        };
        match (target, rest) {
            (None, _) => name.to_string(),
            (Some(t), None) => t.clone(),
            (Some(t), Some(r)) => format!("{t}.{r}"),
        }
    }

    fn record_aliases(&mut self, args: Node<'_>, scope: Option<&str>, src: &[u8]) {
        let full: Vec<String> = modules(args, src)
            .iter()
            .map(|m| self.expand(m, scope))
            .collect();
        let as_name = keyword_alias(args, "as", src);
        let table = self.aliases.entry(scope.map(str::to_string)).or_default();
        match as_name {
            Some(a) => {
                if let [one] = full.as_slice() {
                    table.insert(a, one.clone());
                }
            }
            None => {
                for m in full {
                    let last = m.rsplit('.').next().unwrap_or_default().to_string();
                    table.insert(last, m);
                }
            }
        }
    }

    /// A nested `defmodule Inner` is `Outer.Inner`, and `Inner` is aliased inside `Outer`.
    fn register(&mut self, id: &str, name: &str, parent: Option<&str>) {
        let mut name = name.to_string();
        if let Some(outer) = parent
            .and_then(|p| self.names.get(p))
            .filter(|n| !n.is_empty())
            .cloned()
        {
            let first = name.split('.').next().unwrap_or_default().to_string();
            let full = format!("{outer}.{first}");
            self.aliases
                .entry(parent.map(str::to_string))
                .or_default()
                .insert(first, full);
            name = format!("{outer}.{name}");
        }
        self.name(id, name);
    }

    fn name(&mut self, id: &str, full: String) {
        if self.names.insert(id.to_string(), full).is_none() {
            self.order.push(id.to_string());
        }
    }

    /// The id of the function `name` of `container`. `make_id` drops `_`, `!` and `?` and folds
    /// case, so two names can share one: the single one without a leading `_` or a trailing `!`
    /// or `?` keeps the plain id, the others are salted.
    ///
    /// `scope` is the call that declares the container, or the root.
    fn def_id(&mut self, container: &str, scope: Node<'_>, name: &str, src: &[u8]) -> String {
        let key = (container.to_string(), scope.start_byte(), scope.end_byte());
        let groups = self.groups.entry(key).or_insert_with(|| {
            let mut names: HashMap<String, BTreeSet<String>> = HashMap::new();
            let mut stack = children(scope);
            while let Some(n) = stack.pop() {
                if n.kind() == "call"
                    && let Some(k) = keyword(n, src)
                {
                    if CONTAINERS.contains(&k.as_str()) {
                        continue;
                    }
                    if DEFS.contains(&k.as_str()) {
                        let name = child(n, "arguments").and_then(|a| def_name(a, src));
                        if let Some(name) = name.filter(|n| !normalize_id(n).is_empty()) {
                            let id = make_id(&[container, &name]);
                            names.entry(id).or_default().insert(name);
                        }
                        continue;
                    }
                }
                stack.extend(children(n));
            }
            names.retain(|_, n| n.len() > 1);
            names
        });
        let plain = make_id(&[container, name]);
        let Some(names) = groups.get(&plain) else {
            return plain;
        };
        let public: Vec<&String> = names
            .iter()
            .filter(|n| !n.starts_with('_') && !n.ends_with(['!', '?']))
            .collect();
        if public.len() == 1 && public[0] == name {
            plain
        } else {
            salt_id(&plain, name)
        }
    }

    /// What a call in the module `at` sees: that module, each outer one, then the file.
    fn scopes(&self, at: Option<&String>) -> Vec<Option<String>> {
        let mut out: Vec<Option<String>> = Vec::new();
        let mut at = at.cloned();
        while let Some(c) = at {
            let next = self.enclosing.get(&c).cloned().flatten();
            let c = Some(c);
            // A module in one of the same name shares its id.
            if out.contains(&c) {
                break;
            }
            out.push(c);
            at = next;
        }
        out.push(None);
        out
    }

    /// The function `name` of the first module of `own` that has one.
    fn imported_def(&self, own: &Own<'_>, name: &str) -> Option<String> {
        let owners = self.owners.get(name)?;
        let of = |id: &str| self.defs.get(&(id.to_string(), name.to_string()));
        let id = if owners.len() < own.ids.len() {
            let first = owners.iter().filter_map(|o| own.at.get(o.as_str())).min()?;
            of(own.ids[*first])
        } else {
            own.ids.iter().find_map(|id| of(id))
        };
        id.cloned()
    }
}

/// The modules of this file that one scope imports, by id: in source order and by position.
#[derive(Default)]
struct Own<'a> {
    ids: Vec<&'a str>,
    at: HashMap<&'a str, usize>,
}

fn edge(b: &mut Builder, from: &str, to: &str, relation: Relation, loc: Loc) {
    b.res.edges.push(Edge {
        source: from.into(),
        target: to.into(),
        relation,
        confidence: Confidence::EXTRACTED,
        source_file: b.src,
        source_location: loc,
        context: if relation == Relation::CALLS {
            "call"
        } else {
            ""
        },
        ..Edge::default()
    });
}

/// A module or function: its node, and for name lookups its definition.
fn declare(b: &mut Builder, id: &str, name: &str, label: &str, loc: Loc) -> bool {
    if b.seen.contains(id) {
        return false;
    }
    b.add_node(id, label, loc);
    b.res.defs.push(Def {
        id: id.into(),
        name: name.into(),
        file: (&b.file).into(),
        ..Def::default()
    });
    true
}

/// `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_elixir(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, arborist_grammars::elixir::language(), |root| {
        let mut b = Builder::new(rel);
        let mut f = File::default();
        let bodies = definitions(&mut b, &mut f, root, src);
        calls(&mut b, &mut f, bodies, src);
        b.res
    })
}

/// The modules, functions and imports; the body of each function. No recursion: code nests
/// without limit.
fn definitions<'t>(
    b: &mut Builder,
    f: &mut File,
    root: Node<'t>,
    src: &[u8],
) -> Vec<(String, Node<'t>)> {
    let file_id = b.file_id.clone();
    let mut bodies = Vec::new();
    let mut imports = HashSet::new();
    let mut owned = HashSet::new();
    // A module: its id, the call that declares it and how deep it nests.
    type Module<'t> = Option<Rc<(String, Node<'t>, usize)>>;
    let mut stack: Vec<(Node<'t>, Module<'t>)> = vec![(root, None)];
    let push = |stack: &mut Vec<_>, n: Node<'t>, module: &Module<'t>| {
        stack.extend(children(n).into_iter().rev().map(|c| (c, module.clone())));
    };
    while let Some((n, module)) = stack.pop() {
        let kw = (n.kind() == "call").then(|| keyword(n, src)).flatten();
        let Some(kw) = kw else {
            push(&mut stack, n, &module);
            continue;
        };
        let (args, body) = (child(n, "arguments"), child(n, "do_block"));
        let loc = line(n);
        let parent = module.as_ref().map(|m| m.0.as_str());
        let kw = kw.as_str();
        if CONTAINERS.contains(&kw) {
            let Some((args, name)) = args.and_then(|a| {
                let name = child(a, "alias")?;
                Some((a, text(name, src)))
            }) else {
                continue;
            };
            let depth = module.as_ref().map_or(0, |m| m.2 + 1) % MAX_NEST;
            let outer = parent.filter(|_| depth > 0);
            let id = if kw == "defimpl" {
                let target = keyword_alias(args, "for", src);
                let t = target.as_deref().unwrap_or_default();
                let id = b.plain_id(&["defimpl", &name, t]);
                let label = match &target {
                    Some(t) => format!("{name} (for {t})"),
                    None => name.clone(),
                };
                declare(b, &id, &label, &label, loc);
                let full = target.map_or_else(String::new, |t| format!("{name}.{t}"));
                f.name(&id, full);
                // A protocol of another file: the edge is dropped below.
                let proto = b.plain_id(&[&name]);
                edge(b, &id, &proto, Relation::IMPLEMENTS, loc);
                id
            } else {
                let id = b.plain_id(&[&name]);
                // Only a top-level module is a target of another file: a nested `Supervisor`
                // would take every `use Supervisor`.
                if declare(b, &id, &name, &name, loc) && parent.is_none() {
                    b.res.ex_refs.push(fact(&["m", &id, &name]));
                }
                f.register(&id, &name, outer);
                id
            };
            // Upstream: a `defmodule` is contained by the file even when nested.
            let from = parent
                .filter(|_| kw != "defmodule")
                .unwrap_or(&file_id)
                .to_string();
            edge(b, &from, &id, Relation::CONTAINS, loc);
            f.enclosing.insert(id.clone(), outer.map(str::to_string));
            if let Some(body) = body {
                push(&mut stack, body, &Some(Rc::new((id, n, depth))));
            }
        } else if DEFS.contains(&kw) {
            let Some((args, name)) = args.and_then(|a| Some((a, def_name(a, src)?))) else {
                continue;
            };
            let container = parent.unwrap_or(&file_id).to_string();
            let scope = module.as_ref().map_or(root, |m| m.1);
            let id = f.def_id(&container, scope, &name, src);
            f.enclosing.insert(id.clone(), parent.map(str::to_string));
            declare(b, &id, &name, &format!("{name}()"), loc);
            // A name of no letter or digit (`_`) has the id of its container.
            if id != container && owned.insert((container.clone(), id.clone())) {
                let relation = if parent.is_some() {
                    Relation::METHOD
                } else {
                    Relation::CONTAINS
                };
                edge(b, &container, &id, relation, loc);
            }
            let key = (container, name);
            if !f.defs.contains_key(&key) {
                let owners = f.owners.entry(key.1.clone()).or_default();
                owners.push(key.0.clone());
                f.defs.insert(key, id.clone());
            }
            // `def f(x), do: expr` has no `do_block`.
            if let Some(body) = body.or_else(|| keyword_value(args, "do", src)) {
                bodies.push((id, body));
            }
        } else if let Some(args) = args.filter(|_| IMPORTS.contains(&kw)) {
            for name in modules(args, src) {
                if imports.insert(name.clone()) {
                    let row = (n.start_position().row + 1).to_string();
                    b.res.ex_refs.push(fact(&["i", &row, &name]));
                }
                // `alias` and `require` bring no function into scope.
                if kw == "import" || kw == "use" {
                    let at = parent.map(str::to_string);
                    f.imported.entry(at).or_default().push(name);
                }
            }
            if kw == "alias" {
                f.record_aliases(args, parent, src);
            }
        } else {
            push(&mut stack, n, &module);
        }
    }
    let seen = &b.seen;
    b.res
        .edges
        .retain(|e| seen.contains(e.target.as_str()) || e.relation != Relation::IMPLEMENTS);
    bodies
}

/// The calls of each body: an edge within the file, else a fact for [`resolve`].
fn calls(b: &mut Builder, f: &mut File, bodies: Vec<(String, Node<'_>)>, src: &[u8]) {
    // Of two modules of one name, the later.
    let by_name: HashMap<String, String> = (f.order.iter())
        .map(|id| (f.names[id].clone(), id.clone()))
        .collect();
    // Each scope that imports anything has a number: what it imports, all and of this file.
    let mut level: HashMap<Option<String>, usize> = HashMap::new();
    let mut levels: Vec<(Vec<String>, Own)> = Vec::new();
    for at in std::iter::once(None).chain(f.order.iter().cloned().map(Some)) {
        let Some(names) = f.imported.remove(&at) else {
            continue;
        };
        let mut own = Own::default();
        for id in names.iter().filter_map(|n| by_name.get(n)) {
            own.at.entry(id).or_insert(own.ids.len());
            own.ids.push(id);
        }
        level.insert(at, levels.len());
        levels.push((names, own));
    }
    let mut known: HashMap<(usize, String), Option<String>> = HashMap::new();
    let mut told = HashSet::new();
    let mut seen = HashSet::new();
    for (caller, body) in bodies {
        let own = f.enclosing.get(&caller).cloned().flatten();
        let scopes: Vec<usize> = (f.scopes(own.as_ref()).iter())
            .filter_map(|s| level.get(s).copied())
            .collect();
        let own = own.unwrap_or_else(|| b.file_id.clone());
        let mut stack = vec![body];
        while let Some(n) = stack.pop() {
            stack.extend(children(n).into_iter().rev());
            if n.kind() != "call" {
                continue;
            }
            if let Some(kw) = keyword(n, src).filter(|k| SKIP.contains(&k.as_str())) {
                // A function-local alias.
                if kw == "alias"
                    && let Some(args) = child(n, "arguments")
                {
                    f.record_aliases(args, Some(&caller), src);
                }
                continue;
            }
            let Some(target) = children(n)
                .into_iter()
                .find(|c| matches!(c.kind(), "dot" | "identifier"))
            else {
                continue;
            };
            let row = (n.start_position().row + 1).to_string();
            let (callee, found, unbound);
            if target.kind() == "dot" {
                // `Mod.fun()`. A variable, an atom or a call before the dot names no module.
                let [receiver, _, name] = children(target)[..] else {
                    continue;
                };
                if !matches!(receiver.kind(), "alias" | "identifier" | "dot") {
                    continue;
                }
                let receiver = text(receiver, src);
                if !is_module_ref(&receiver) {
                    continue;
                }
                // It reaches the named module's own function only.
                callee = text(name, src);
                let module = f.expand(&receiver, Some(&caller));
                found = by_name
                    .get(&module)
                    .and_then(|id| f.defs.get(&(id.clone(), callee.clone())).cloned());
                unbound = fact(&["q", &row, &caller, &callee, &module]);
            } else {
                callee = text(target, src);
                if MD_BUILTIN_GLOBALS.contains(&callee.as_str()) {
                    continue;
                }
                // The caller's module, then what it imports.
                found = match f.defs.get(&(own.clone(), callee.clone())) {
                    Some(id) => Some(id.clone()),
                    None => scopes.iter().find_map(|&l| {
                        known
                            .entry((l, callee.clone()))
                            .or_insert_with(|| f.imported_def(&levels[l].1, &callee))
                            .clone()
                    }),
                };
                let at: Vec<String> = scopes.iter().map(usize::to_string).collect();
                let head = ["u", &row, &caller, &callee].into_iter();
                let parts: Vec<&str> = head.chain(at.iter().map(String::as_str)).collect();
                unbound = fact(&parts);
            }
            if let Some(t) = found.filter(|t| *t != caller) {
                if seen.insert((caller.clone(), t.clone())) {
                    edge(b, &caller, &t, Relation::CALLS, line(n));
                }
                continue;
            }
            if unbound.starts_with('u') {
                if scopes.is_empty() {
                    continue;
                }
                for &l in scopes.iter().filter(|l| told.insert(**l)) {
                    let n = l.to_string();
                    let names = levels[l].0.iter().map(String::as_str);
                    let parts: Vec<&str> = ["s", &n].into_iter().chain(names).collect();
                    b.res.ex_refs.push(fact(&parts));
                }
            }
            b.res.ex_refs.push(unbound);
        }
    }
}

/// Of several functions of one name: by upstream's test rule, then the nearest by path.
fn nearest<'a>(from: &str, ids: &[(&'a str, &str)]) -> Option<&'a str> {
    let test = is_test_path(from);
    let mut left: Vec<(&str, &str)> = ids
        .iter()
        .copied()
        .filter(|(_, f)| is_test_path(f) == test)
        .collect();
    if test {
        let here: Vec<_> = left.iter().filter(|(_, f)| *f == from).collect();
        if let [one] = here.as_slice() {
            return Some(one.0);
        }
        if left.is_empty() {
            left = ids.to_vec();
        }
    }
    let dirs = |f: &str| -> Vec<String> {
        let dir = f.rsplit_once('/').map_or("", |(d, _)| d);
        dir.split('/')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect()
    };
    let at = dirs(from);
    // Same file, same directory, then the longest common prefix.
    let score = |f: &str| {
        let d = dirs(f);
        let common = at.iter().zip(&d).take_while(|(a, b)| a == b).count();
        (f == from, d == at, common)
    };
    if left.len() == 1 {
        return Some(left[0].0);
    }
    let best = left.iter().map(|(_, f)| score(f)).max()?;
    let mut top = left.iter().filter(|(_, f)| score(f) == best);
    match (top.next(), top.next()) {
        (Some(one), None) if best != (false, false, 0) => Some(one.0),
        _ => None,
    }
}

/// The imports and the calls into other files, and the nodes of the modules no file declares.
///
/// An import ends on the one top-level module of its name in another file. `Mod.fun()` needs that
/// one module; a bare call needs a function of a file that declares an imported module.
pub(super) fn resolve(
    results: &[Cow<'_, Result>],
    nodes: &[Vec<model::Node>],
) -> (Vec<model::Node>, Vec<Edge>) {
    let ex: Vec<&Result> = results
        .iter()
        .map(|r| &**r)
        .filter(|r| !r.nodes.is_empty() && langfamily::of(&r.file) == "elixir")
        .collect();
    let (mut out_nodes, mut out) = (Vec::new(), Vec::new());
    if ex.iter().all(|r| r.ex_refs.is_empty()) {
        return (out_nodes, out);
    }
    // Module name (and its id form) -> (id, file) of each top-level declaration.
    let mut modules: HashMap<&str, BTreeSet<(&str, &str)>> = HashMap::new();
    let mut by_id: HashMap<String, BTreeSet<(&str, &str)>> = HashMap::new();
    // Name -> the files with a node of it -> its ids.
    let mut named: HashMap<&str, HashMap<&str, Vec<&str>>> = HashMap::new();
    let mut defs: HashMap<(&str, &str), &str> = HashMap::new();
    let mut pairs: HashSet<(&str, &str)> = HashSet::new();
    for r in &ex {
        for fact in &r.ex_refs {
            if let ["m", id, name] = fact.split('\t').collect::<Vec<_>>()[..] {
                modules.entry(name).or_default().insert((id, &r.file));
                by_id
                    .entry(make_id(&[name]))
                    .or_default()
                    .insert((id, &r.file));
            }
        }
        let labels: HashMap<&str, &str> = r
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n.label.as_str()))
            .collect();
        for n in &r.nodes {
            let name = n.label.trim_matches(['(', ')']).trim_start_matches('.');
            let files = named.entry(name).or_default();
            files.entry(&r.file).or_default().push(&n.id);
        }
        for e in &r.edges {
            if e.relation == Relation::METHOD
                && let Some(name) = labels
                    .get(e.target.as_str())
                    .and_then(|l| l.strip_suffix("()"))
            {
                defs.entry((&e.source, name)).or_insert(&e.target);
            }
            if e.relation == Relation::CALLS {
                pairs.insert((&e.source, &e.target));
            }
        }
    }
    let mut ids: HashSet<String> = nodes.iter().flatten().map(|n| n.id.to_string()).collect();
    let mut link = |from: &str, to: &str, relation, confidence, file: &str, row: &str| {
        let context = if relation == Relation::CALLS {
            "call"
        } else {
            "import"
        };
        out.push(Edge {
            source: from.into(),
            target: to.into(),
            relation,
            confidence,
            confidence_score: if confidence == Confidence::INFERRED {
                0.85
            } else {
                1.0
            },
            source_file: model::file_of(file),
            source_location: model::line(row.parse().unwrap_or(1)),
            context,
            ..Edge::default()
        });
    };
    // Bare calls first, then the calls that name a module, as upstream orders its passes.
    for kind in ["i", "u", "q"] {
        for r in &ex {
            let file_id = r.nodes[0].id.as_str();
            // The number of a scope -> the files with a module it imports.
            let mut scopes: HashMap<&str, Vec<&str>> = HashMap::new();
            for fact in &r.ex_refs {
                let parts: Vec<&str> = fact.split('\t').collect();
                match parts[..] {
                    ["i", row, name] if kind == "i" => {
                        let bare = make_id(&[name]);
                        if bare.is_empty() {
                            continue;
                        }
                        let target = match by_id.get(&bare).map(|m| (m.len(), m.first())) {
                            // Of this file: its `contains` edge stays the only one to it.
                            Some((1, Some((id, file)))) if *file != r.file => (*id).to_string(),
                            _ => {
                                if ids.insert(bare.clone()) {
                                    // Labelled by its id, as upstream (`build.py:353-377`).
                                    out_nodes.push(model::Node {
                                        id: (&bare).into(),
                                        label: (&bare).into(),
                                        file_type: "concept".into(),
                                        ..model::Node::default()
                                    });
                                }
                                bare
                            }
                        };
                        link(
                            file_id,
                            &target,
                            Relation::IMPORTS,
                            Confidence::EXTRACTED,
                            &r.file,
                            row,
                        );
                    }
                    ["s", at, ref names @ ..] if kind == "u" => {
                        let files = names.iter().filter_map(|n| modules.get(n)).flatten();
                        scopes.insert(at, files.map(|(_, file)| *file).collect());
                    }
                    ["u", row, caller, callee, ref at @ ..] if kind == "u" => {
                        let Some(files) = named.get(callee) else {
                            continue;
                        };
                        // ponytail: per call, one lookup for each imported module of the corpus.
                        let of = at.iter().filter_map(|a| scopes.get(a)).flatten();
                        let of: BTreeSet<&str> = of.copied().collect();
                        let in_scope: Vec<(&str, &str)> = of
                            .into_iter()
                            .filter_map(|f| Some((f, files.get(f)?)))
                            .flat_map(|(f, ids)| ids.iter().map(move |id| (*id, f)))
                            .collect();
                        let found = match in_scope.as_slice() {
                            [one] => Some(one.0),
                            _ => nearest(&r.file, &in_scope),
                        };
                        if let Some(t) = found
                            && t != caller
                            && pairs.insert((caller, t))
                        {
                            link(
                                caller,
                                t,
                                Relation::CALLS,
                                Confidence::INFERRED,
                                &r.file,
                                row,
                            );
                        }
                    }
                    ["q", row, caller, callee, module] if kind == "q" => {
                        let one = modules.get(module).filter(|m| m.len() == 1);
                        if let Some(t) = one
                            .and_then(|m| m.first())
                            .and_then(|(id, _)| defs.get(&(*id, callee)))
                            && *t != caller
                            && pairs.insert((caller, t))
                        {
                            link(
                                caller,
                                t,
                                Relation::CALLS,
                                Confidence::EXTRACTED,
                                &r.file,
                                row,
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    (out_nodes, out)
}
