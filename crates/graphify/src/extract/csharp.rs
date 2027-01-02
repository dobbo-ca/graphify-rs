//! Port of `csharp.go`: top-level functions, types (class/struct/interface/enum/record and their
//! methods), `using` imports and call edges out of a .cs file. Declarations nested inside
//! (file-scoped) namespaces are descended into so namespaced source still surfaces its
//! definitions.
//!
//! Go keeps `csNested`, `csFields`, `csSupers`, `csOwnNested`, `csGen` and `csDecls` on its
//! builder; here they sit beside a [`Builder`] in [`Ex`].

use crate::fasthash::{HashMap, HashSet};
use std::sync::OnceLock;

use arborist::Node;
use gostd::strings::trim_space;
use gostd::unicode::is_upper;

use super::builder::{
    Builder, kids, line, named_kids as named, nested_path, node_text, parse_root, walk_kinds,
};
use super::extract::{Def, Result};
use super::golang::field_text;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Loc, Relation, rel};

/// Go `csCallKinds`, named by [`register_kinds`].
static CALL_KINDS: OnceLock<u32> = OnceLock::new();
/// Go `csInterfaceKinds`, named by [`register_kinds`].
static INTERFACE_KINDS: OnceLock<u32> = OnceLock::new();

/// D-1370: the `using`s of a scope that are read at most, and their bytes: each type of it holds a
/// copy.
const CS_USINGS: usize = 256;
const CS_USING_BYTES: usize = 16 << 10;

/// Names this language's kinds in Go's init order and stores its masks (see `kinds`):
/// `csCallKinds` (`csharp.go:433`), then `csInterfaceKinds` (`csharp.go:956`).
pub(super) fn register_kinds() {
    let lang = arborist_grammars::csharp::language();
    let _ =
        CALL_KINDS.set(lang.kind_mask(&["invocation_expression", "object_creation_expression"]));
    let _ = INTERFACE_KINDS.set(lang.kind_mask(&["interface_declaration"]));
}

/// Go `extractCSharp`: `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_csharp(rel: &str, src: &[u8]) -> Option<Result> {
    // D-095: parse a copy with the derailing preprocessor lines blanked.
    let blanked = cs_blank_directives(src);
    let ifs = blanked
        .as_ref()
        .map_or_else(Vec::new, |_| cs_if_groups(src));
    let src = blanked.as_deref().unwrap_or(src);
    parse_root(src, arborist_grammars::csharp::language(), |root| {
        let mut ex = Ex {
            b: Builder::new(rel),
            src,
            nested: HashSet::default(),
            fields: HashMap::default(),
            supers: HashMap::default(),
            written: Vec::new(),
            usings: HashMap::default(),
            own_nested: HashSet::default(),
            gens: Vec::new(),
            decls: Vec::new(),
            cur_key: String::new(),
            nth: HashMap::default(),
            ifs,
            unsure: root.has_error(),
            type_ns: HashMap::default(),
            ns_twins: HashSet::default(),
        };
        let ifaces = cs_interface_names(root, src);
        ex.cs_collect(root, &ifaces, String::new());
        ex.cs_link();
        // A nested namesake shares this node upstream.
        for key in ex.fields.keys() {
            let name = key.split_once('`').map_or(key.as_str(), |(n, _)| n);
            ex.nested.remove(name);
        }
        ex.cs_items(root, &ifaces, String::new(), Vec::new());
        if ex.unsure {
            ex.b.res.cs_nested.push("E".to_string());
        }
        // A later ref's stub hides it upstream.
        let res = &mut ex.b.res;
        for g in &ex.gens {
            let id = cut_before(&res.cs_types[g.entry], " ").to_string();
            let is_ref = |t: &super::extract::TypeRef| {
                t.name == g.name && t.relation == "references" && !t.arg
            };
            let prefix = format!("{id} ");
            let plain = res
                .cs_types
                .iter()
                .any(|e| e.starts_with(&prefix) && !e.contains(" `"));
            if !plain
                && !res.type_refs[..g.refs].iter().any(is_ref)
                && res.type_refs[g.refs..].iter().any(is_ref)
            {
                res.cs_types[g.entry].push_str(" ~");
            }
        }
        ex.cs_twins();
        ex.b.flush_nested_calls();
        ex.b.flush_fields();
        ex.b.res
    })
}

/// Go `strings.Cut(s, sep)`'s first result: `s` before the first `sep`, all of `s` without one.
fn cut_before<'s>(s: &'s str, sep: &str) -> &'s str {
    s.split_once(sep).map_or(s, |(a, _)| a)
}

/// The five type declaration kinds `csharp.go` handles alike.
fn is_type_decl(kind: &str) -> bool {
    matches!(
        kind,
        "class_declaration"
            | "struct_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "record_declaration"
    )
}

/// Go `csGen`: a generic type, its `CsTypes` entry and the `TypeRefs` made before it.
struct CsGen {
    entry: usize,
    refs: usize,
    name: String,
}

/// Go `csDecl`: a type declaration, its `CsTypes` entry and line, its own methods and bases.
#[derive(Clone)]
struct CsDecl {
    entry: usize,
    loc: String,
    methods: Vec<String>,
    bases: Vec<String>,
}

/// Go `builder` plus the fields `csharp.go` adds to it.
struct Ex<'a> {
    b: Builder,
    src: &'a [u8],
    /// Go `csNested`: the names of the types nested in a type of the file.
    nested: HashSet<String>,
    /// Go `csFields`: the field table of each top-level type, by `cs_arity_key`, then by
    /// namespace (#1037).
    fields: HashMap<String, HashMap<String, HashMap<String, String>>>,
    /// Go `csSupers`: the inherits bases of each top-level type, keyed as `fields`; a base is
    /// the (namespace, `cs_arity_key`) of a type of the file.
    supers: HashMap<String, HashMap<String, Vec<(String, String)>>>,
    /// The bases as written, (namespace, type key, qualifier, base key), until `cs_link`.
    written: Vec<[String; 4]>,
    /// The namespaces that the `using`s written in each namespace name.
    usings: HashMap<String, Vec<String>>,
    /// Go `csOwnNested`: the nested types of the type whose methods are walked.
    own_nested: HashSet<String>,
    /// Go `csGen`.
    gens: Vec<CsGen>,
    /// Go `csDecls`.
    decls: Vec<CsDecl>,
    /// D-127: the `cs_arity_key` of the type whose members are walked.
    cur_key: String,
    /// D-127: the signatures of the members of one name the type (by `cur_key`) declared so far;
    /// a member with a new signature is an overload and takes a salted id.
    nth: HashMap<String, Vec<String>>,
    /// #674: the bytes of the `#if` groups.
    ifs: Vec<std::ops::Range<usize>>,
    /// #674: whether the namespaces, types and `using` aliases read may not be those built.
    unsure: bool,
    /// #1008: top-level type id -> the first namespace that declares it.
    type_ns: HashMap<String, String>,
    /// #1008: the salted ids, whose members are keyed by the id, not by the type's name.
    ns_twins: HashSet<String>,
}

impl Ex<'_> {
    /// Go `csTwins`: marks each of the types of one name and different arity in this file as a
    /// twin (`*`, `*!` for the one upstream keeps: first by "L<line>" text, then by id) with its
    /// own methods (`.M`) and bases (`:B`), and drops their fields: upstream binds no field table
    /// to a label twice in a file.
    fn cs_twins(&mut self) {
        let cs_types = &mut self.b.res.cs_types;
        let mut by_id: HashMap<String, Vec<CsDecl>> = HashMap::default();
        let mut ids: Vec<String> = Vec::new();
        for d in &self.decls {
            let id = cut_before(&cs_types[d.entry], " ").to_string();
            let group = by_id.entry(id.clone()).or_default();
            if group.is_empty() {
                ids.push(id);
            }
            group.push(d.clone());
        }
        let arity = |cs_types: &[String], d: &CsDecl| -> String {
            let a = cs_types[d.entry].split_once(" `").map_or("", |(_, a)| a);
            cut_before(a, " ").to_string()
        };
        for id in &ids {
            let ds = &by_id[id];
            let view: &[String] = cs_types;
            let seen: HashSet<String> = ds.iter().map(|d| arity(view, d)).collect();
            if ds.len() < 2 || seen.len() < ds.len() {
                // Partial halves merge upstream.
                continue;
            }
            // Ids sort the bare name before name_1. Go `slices.MinFunc`: the first least one.
            let mut kept = &ds[0];
            for d in &ds[1..] {
                let ord = d
                    .loc
                    .cmp(&kept.loc)
                    .then_with(|| arity(view, d).cmp(&arity(view, kept)));
                if ord.is_lt() {
                    kept = d;
                }
            }
            let kept_entry = kept.entry;
            for d in ds {
                // Go drops the field codes: non-empty, not an alias (`&`), holding `=`.
                let mut codes: Vec<String> = cs_types[d.entry]
                    .split(' ')
                    .filter(|f| f.is_empty() || f.starts_with('&') || !f.contains('='))
                    .map(str::to_string)
                    .collect();
                codes.push(if d.entry == kept_entry { "*!" } else { "*" }.to_string());
                for m in &d.methods {
                    codes.push(format!(".{m}"));
                }
                for s in &d.bases {
                    codes.push(format!(":{}", s.replace(' ', "\t")));
                }
                cs_types[d.entry] = codes.join(" ");
            }
        }
    }

    /// Go `csCollect`: records the nested type names and the field table and inherits bases of
    /// each top-level type, before any call is typed: a base may come later in the file.
    fn cs_collect(&mut self, n: Node<'_>, ifaces: &HashSet<String>, mut ns: String) {
        let src = self.src;
        for c in kids(n) {
            match c.kind() {
                k if is_type_decl(k) => {
                    cs_nested_types(c, src, &mut self.nested);
                    let tps = cs_type_params(c, &HashSet::default(), src);
                    let name = cs_arity_key(&field_text(c, "name", src), tps.len());
                    let spaces = self.fields.entry(name.clone()).or_default();
                    let table = spaces.entry(ns.clone()).or_default();
                    for l in kids(c) {
                        if l.kind() != "parameter_list" {
                            continue;
                        }
                        // A primary constructor's parameters are fields.
                        if c.kind() == "interface_declaration" {
                            continue;
                        }
                        for p in named(l) {
                            let t = cs_recv_type(p.child_by_field_name("type"), src);
                            let pn = field_text(p, "name", src);
                            if p.kind() == "parameter"
                                && !t.is_empty()
                                && !tps.contains(&t)
                                && !pn.is_empty()
                            {
                                table.insert(pn, t);
                            }
                        }
                    }
                    for bn in cs_base_types(c) {
                        let base = cs_base_name(Some(bn), src);
                        if !tps.contains(&base)
                            && (c.kind() == "interface_declaration"
                                || !cs_is_interface_name(&base, ifaces))
                        {
                            let mut an = bn;
                            if bn.kind() == "qualified_name"
                                && let Some(q) = bn.child_by_field_name("name")
                            {
                                an = q;
                            }
                            let qual = if bn.kind() == "qualified_name" {
                                field_text(bn, "qualifier", src).replace(' ', "\t")
                            } else {
                                String::new()
                            };
                            let base = cs_arity_key(&base, cs_type_arg_list(an).len());
                            self.written.push([ns.clone(), name.clone(), qual, base]);
                        }
                    }
                    if let Some(body) = c.child_by_field_name("body") {
                        let spaces = self.fields.entry(name).or_default();
                        let table = spaces.entry(ns.clone()).or_default();
                        for m in kids(body) {
                            cs_field(table, m, &tps, src);
                        }
                    }
                }
                "namespace_declaration" => {
                    if let Some(body) = c.child_by_field_name("body") {
                        self.cs_collect(body, ifaces, cs_namespace(&ns, c, src));
                    }
                }
                "using_directive" => {
                    if let Some(u) = cs_use_code(&node_text(c, src)).strip_prefix('+') {
                        self.usings
                            .entry(ns.clone())
                            .or_default()
                            .push(u.to_string());
                    }
                }
                "file_scoped_namespace_declaration" => {
                    // Members follow as siblings, not children (as in `cs_items`).
                    ns = cs_namespace(&ns, c, src);
                    self.cs_collect(c, ifaces, ns.clone());
                }
                _ => {}
            }
        }
    }

    /// Go `csFieldsUp`: merges the field tables of type `name` of the namespace `ns` and its
    /// bases in this file, nearest first.
    fn cs_fields_up(&self, ns: &str, name: &str) -> HashMap<String, String> {
        let mut merged: HashMap<String, String> = HashMap::default();
        let mut seen: HashSet<(&str, &str)> = HashSet::default();
        let mut queue: Vec<(&str, &str)> = vec![(ns, name)];
        let mut i = 0;
        // D-1370: the 64 nearest.
        while i < queue.len() && seen.len() < 64 {
            let (ns, q) = queue[i];
            i += 1;
            if !seen.insert((ns, q)) {
                continue;
            }
            if let Some(t) = self.fields.get(q).and_then(|m| m.get(ns)) {
                for (k, v) in t {
                    merged.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
            let bases = self.supers.get(q).and_then(|m| m.get(ns));
            queue.extend(
                bases
                    .into_iter()
                    .flatten()
                    .map(|(n, b)| (n.as_str(), b.as_str())),
            );
        }
        merged
    }

    /// #1037: fills `supers` from the bases as written, each once: partial halves repeat them.
    fn cs_link(&mut self) {
        for us in self.usings.values_mut() {
            us.sort();
            us.dedup();
            // ponytail: 64 per namespace, so that a hostile file costs no more per base.
            us.truncate(64);
        }
        let mut seen: HashSet<[String; 4]> = HashSet::default();
        let mut linked: HashSet<[String; 4]> = HashSet::default();
        for w in std::mem::take(&mut self.written) {
            if !seen.insert(w.clone()) {
                continue;
            }
            let [ns, name, qual, base] = w;
            for at in self.cs_base_spaces(&ns, &qual, &base) {
                if linked.insert([ns.clone(), name.clone(), at.clone(), base.clone()]) {
                    let spaces = self.supers.entry(name.clone()).or_default();
                    spaces
                        .entry(ns.clone())
                        .or_default()
                        .push((at, base.clone()));
                }
            }
        }
    }

    /// The namespaces of this file whose type `base`, written `qual.base` in the namespace `ns`,
    /// can be, as C# looks: in each namespace from `ns` outward, its own, then those its `using`s
    /// name; else the one that declares it (a `global using` of another file).
    fn cs_base_spaces(&self, ns: &str, qual: &str, base: &str) -> Vec<String> {
        let Some(spaces) = self.fields.get(base) else {
            return Vec::new();
        };
        let global = qual.strip_prefix("global::");
        let qual = global.unwrap_or(qual);
        let mut around = if global.is_some() { "" } else { ns };
        let join = |a: &str, b: &str| match (a, b) {
            (a, "") => a.to_string(),
            ("", b) => b.to_string(),
            (a, b) => format!("{a}.{b}"),
        };
        // ponytail: 64 levels, as for the `using`s.
        for _ in 0..64 {
            let at = join(around, qual);
            if spaces.contains_key(&at) {
                return vec![at];
            }
            let used: Vec<String> = (self.usings.get(around).into_iter().flatten())
                .map(|u| join(u, qual))
                .filter(|at| spaces.contains_key(at))
                .collect();
            if !used.is_empty() {
                return used;
            }
            if around.is_empty() {
                break;
            }
            around = around.rfind('.').map_or("", |i| &around[..i]);
        }
        match spaces.keys().next() {
            Some(only) if spaces.len() == 1 => vec![only.clone()],
            _ => Vec::new(),
        }
    }

    /// Go `csItems`: handles each declaration directly under `n` (a compilation_unit, a
    /// namespace's declaration_list, or a file_scoped_namespace_declaration), recursing into
    /// nested namespaces. `uses` are the usings in scope.
    fn cs_items(
        &mut self,
        n: Node<'_>,
        ifaces: &HashSet<String>,
        mut ns: String,
        mut uses: Vec<String>,
    ) {
        let src = self.src;
        // #674: the length of the namespace that the last `|` of `uses` was written for.
        let mut marked = 0;
        for mut c in kids(n) {
            // Top-level statements wrap their inner statement in a global_statement.
            if c.kind() == "global_statement"
                && c.named_child_count() > 0
                && let Some(inner) = c.named_child(0)
            {
                c = inner;
            }
            let byte = c.start_byte() as usize;
            let next = self.ifs.partition_point(|r| r.end <= byte);
            let in_if = self.ifs.get(next).is_some_and(|r| r.start <= byte);
            self.unsure |= in_if
                && (is_type_decl(c.kind())
                    || matches!(
                        c.kind(),
                        "delegate_declaration"
                            | "namespace_declaration"
                            | "file_scoped_namespace_declaration"
                    ));
            match c.kind() {
                k if is_type_decl(k) => self.cs_type(c, ifaces, &ns, &uses),
                "delegate_declaration" => self.cs_delegate(c, &ns),
                "local_function_statement" => self.cs_func(c),
                // Upstream's walk reaches a method that tree-sitter left in an ERROR (a type
                // header it could not parse) or in a preprocessor group; it belongs to no type.
                "method_declaration" => self.cs_loose_method(c),
                "ERROR" => self.cs_items(c, ifaces, ns.clone(), uses.clone()),
                "using_directive" => {
                    self.cs_using(c, &ns);
                    let u = cs_use_code(&node_text(c, src));
                    if let Some((a, _)) = u.strip_prefix('&').and_then(|a| a.split_once('=')) {
                        // A comment or `unsafe` is read as a part of the name.
                        let odd = |c| matches!(c, '/' | '\\') || gostd::unicode::is_space(c);
                        self.unsure |= in_if || a.contains(odd);
                    }
                    let bytes: usize = uses.iter().map(String::len).sum();
                    let room = uses.len() < CS_USINGS && bytes + u.len() <= CS_USING_BYTES;
                    if !u.is_empty() && room {
                        // #674: the namespace that the `using`s after it are in.
                        // Its length only: every type of the namespace holds a copy.
                        let at = super::resolve::cs_plain(&ns).len();
                        if at != marked {
                            marked = at;
                            uses.push(format!("|{at}"));
                        }
                        uses.push(u);
                    }
                }
                "namespace_declaration" => {
                    let inner = cs_namespace(&ns, c, src);
                    self.cs_ns_node(c, &inner);
                    if let Some(body) = c.child_by_field_name("body") {
                        self.cs_items(body, ifaces, inner, uses.clone());
                    }
                }
                "file_scoped_namespace_declaration" => {
                    // Members follow as siblings, not children.
                    ns = cs_namespace(&ns, c, src);
                    self.cs_ns_node(c, &ns);
                    self.cs_items(c, ifaces, ns.clone(), uses.clone());
                }
                _ => {}
            }
        }
    }

    /// Go `csFunc`: records a top-level (local) function and its call sites.
    fn cs_func(&mut self, n: Node<'_>) {
        let src = self.src;
        let name = field_text(n, "name", src);
        if name.is_empty() {
            return;
        }
        // A type of the same name keeps the plain id (a `scoped` type next to a `scoped()` function).
        let id = if self.fields.contains_key(&name) {
            self.b.id(&[&format!("{name}()")])
        } else {
            self.b.id(&[&name])
        };
        self.b.def(&id, &name, &format!("{name}()"), line(n));
        self.own_nested = HashSet::default();
        self.b.nested.scope.clear();
        let tps = cs_type_params(n, &HashSet::default(), src);
        self.cs_calls(n, &id, &HashMap::default(), &tps);
    }

    /// Upstream `_csharp_extra_walk` (`engine.py:7792-7828`): a `csharp_namespace` node for the
    /// dotted namespace `label` declared by `n`, shared by the files that declare it, with a
    /// `contains` edge from the file.
    fn cs_ns_node(&mut self, n: Node<'_>, label: &str) {
        if field_text(n, "name", self.src).is_empty() {
            return;
        }
        let id = make_id(&["csharp_namespace", label]);
        self.b.add_node(&id, label, line(n));
        self.b.contains(&id, line(n));
    }

    /// A method outside any type body, as upstream's generic walk reads it: a `name()` node the
    /// file contains, with the references of its signature and the calls of its body.
    fn cs_loose_method(&mut self, n: Node<'_>) {
        let src = self.src;
        let name = field_text(n, "name", src);
        if name.is_empty() {
            return;
        }
        let id = self.b.id(&[&name]);
        self.b.def(&id, &name, &format!("{name}()"), line(n));
        self.own_nested = HashSet::default();
        self.b.nested.scope.clear();
        let tps = cs_type_params(n, &HashSet::default(), src);
        let from = self.b.res.type_refs.len();
        cs_signature(&mut self.b, &id, n, &HashSet::default(), src);
        for t in &mut self.b.res.type_refs[from..] {
            t.bare = true;
        }
        let from = self.b.res.type_refs.len();
        self.cs_calls(n, &id, &HashMap::default(), &tps);
        // A generic argument in such a body is a shared stub too.
        for t in &mut self.b.res.type_refs[from..] {
            t.bare |= t.arg;
        }
    }

    /// #1008: the id of the top-level type `name` of the namespace `ns`: the plain one for the
    /// first namespace of the file that declares the name, a salted one (D-040) for each other.
    fn cs_type_id(&mut self, name: &str, ns: &str) -> String {
        let plain = self.b.id(&[name]);
        let first = self
            .type_ns
            .entry(plain.clone())
            .or_insert_with(|| ns.to_string());
        if first == ns {
            return plain;
        }
        let id = self.b.claim(plain, &format!("{name}\u{2}{ns}"));
        self.ns_twins.insert(id.clone());
        id
    }

    /// D-124: a delegate is a body-less type node. D-200: it holds the constructor node `Name.Name()`
    /// upstream gives every type of `class_types` (`extract.py:1761`).
    fn cs_delegate(&mut self, n: Node<'_>, ns: &str) {
        let name = field_text(n, "name", self.src);
        if name.is_empty() {
            return;
        }
        let id = self.cs_type_id(&name, ns);
        self.b.def(&id, &name, &name, line(n));
        self.cs_delegate_ctor(&id, &name, n);
        self.b.res.cs_nested.push(format!("D {id}"));
        // D-393: `H` and `H<T>` are two types. Not the "`" of a class: the index counts those,
        // and `new H(..)` binds the one node of both.
        let arity = match cs_type_params(n, &HashSet::default(), self.src).len() {
            0 => String::new(),
            n => format!(" <{n}"),
        };
        self.b.res.cs_types.push(format!("{id} {ns}{arity}"));
    }

    /// D-200: the phantom constructor of a delegate, a `method` of the delegate type.
    fn cs_delegate_ctor(&mut self, type_id: &str, name: &str, n: Node<'_>) {
        let mid = self.b.child_id(type_id, name);
        self.b.add_node(&mid, &format!("{name}.{name}()"), line(n));
        self.cs_contains(type_id, &mid, n, Relation::METHOD);
    }

    /// Go `csType`: records a type definition and the methods declared in its body, each scoped
    /// under the type's name.
    fn cs_type(&mut self, n: Node<'_>, ifaces: &HashSet<String>, ns: &str, uses: &[String]) {
        let src = self.src;
        let name = field_text(n, "name", src);
        if name.is_empty() {
            return;
        }
        let type_id = self.cs_type_id(&name, ns);
        self.b.def(&type_id, &name, &name, line(n));
        let mut tps = cs_type_params(n, &HashSet::default(), src);
        let key = cs_arity_key(&name, tps.len());
        // #349: a `partial` half, for resolve to merge with the others of its namespace.
        let ns_or = if ns.is_empty() { "-" } else { ns };
        let part = format!("{ns_or} {name}`{}", tps.len());
        let partial = cs_modifier(n, src, &["partial"]);
        if partial {
            self.b.res.cs_nested.push(format!("P {type_id} {part}"));
        }
        self.cur_key = key.clone();
        self.b.nested.scope = nested_path("", &name);
        let fields = self.cs_fields_up(ns, &key);
        let mut nested = HashSet::default();
        cs_nested_types(n, src, &mut nested);
        let skip = cs_type_params(n, &nested, src);
        nested.retain(|k| self.nested.contains(k));
        self.own_nested = nested.clone();
        let mut entry = format!("{type_id} {ns}");
        let empty = HashMap::default();
        let own = self.fields.get(&key).and_then(|m| m.get(ns));
        let own = own.unwrap_or(&empty);
        let mut keys: Vec<String> = own
            .iter()
            .filter(|(k, v)| !k.ends_with("{}") && !nested.contains(*v) && !v.starts_with('*'))
            .map(|(k, _)| k.clone())
            .collect();
        keys.extend(nested.iter().map(|k| format!("^{k}")));
        keys.sort();
        for k in &keys {
            if k.starts_with('^') {
                entry.push(' ');
                entry.push_str(k);
            } else {
                entry.push_str(&format!(" {k}={}", own[k]));
            }
        }
        for u in uses {
            entry.push(' ');
            entry.push_str(u);
        }
        if !tps.is_empty() {
            entry.push_str(&format!(" `{}", tps.len()));
            self.gens.push(CsGen {
                entry: self.b.res.cs_types.len(),
                refs: self.b.res.type_refs.len(),
                name: name.clone(),
            });
        }
        self.b.res.cs_types.push(entry);
        let di = self.decls.len();
        self.decls.push(CsDecl {
            entry: self.b.res.cs_types.len() - 1,
            loc: line(n).to_string(),
            methods: Vec::new(),
            bases: Vec::new(),
        });
        for bn in cs_base_types(n) {
            self.decls[di].bases.push(cs_base_name(Some(bn), src));
        }
        cs_bases(&mut self.b, &type_id, n, src, ifaces, &skip);
        if cs_unseen_base(n, src, ifaces, &skip) {
            self.b.res.cs_nested.push(format!("O {type_id}"));
        }
        if n.kind() == "interface_declaration" {
            self.b.res.cs_nested.push(format!("I {type_id}"));
        }
        // A record or class with a primary constructor takes its parameters as members.
        for ps in kids(n) {
            if ps.kind() == "parameter_list" {
                cs_params(&mut self.b, &type_id, ps, &skip, src);
                // D-127: the primary constructor, a node with no body to walk.
                let cid = self.cs_member(
                    &type_id,
                    &name,
                    &name,
                    &format!("{name}()"),
                    ps,
                    Relation::METHOD,
                );
                self.cs_shape_code(di, '$', &cid, Some(ps));
            }
        }

        let Some(body) = n.child_by_field_name("body") else {
            return;
        };
        for m in kids(body) {
            // #870: an initializer runs when the type or an instance is set up.
            for v in cs_init_values(m) {
                self.cs_calls(v, &type_id, &fields, &tps);
            }
            match m.kind() {
                "field_declaration" => {
                    for v in named(m) {
                        if v.kind() == "variable_declaration" {
                            cs_type_refs(
                                &mut self.b,
                                &type_id,
                                v.child_by_field_name("type"),
                                &skip,
                                src,
                            );
                        }
                    }
                    self.cs_fields(&type_id, &name, m);
                    continue;
                }
                "event_field_declaration" | "event_declaration" => {
                    self.cs_fields(&type_id, &name, m);
                    self.cs_event_names(&type_id, m, n.kind());
                    continue;
                }
                "property_declaration" | "indexer_declaration" => {
                    if m.kind() == "property_declaration" {
                        cs_type_refs(
                            &mut self.b,
                            &type_id,
                            m.child_by_field_name("type"),
                            &skip,
                            src,
                        );
                    }
                    // D-096: a node the accessor and expression bodies call from; never a call
                    // target, so no `Def`.
                    let pname = if m.kind() == "indexer_declaration" {
                        "this[]".to_string()
                    } else {
                        field_text(m, "name", src)
                    };
                    if pname.is_empty() {
                        continue;
                    }
                    let pid = self.cs_member(&type_id, &name, &pname, &pname, m, rel("defines"));
                    let mtps = cs_type_params(m, &tps, src);
                    self.cs_calls(m, &pid, &fields, &mtps);
                    continue;
                }
                "operator_declaration" | "conversion_operator_declaration" => {
                    let oname = cs_operator_name(m, src);
                    let pid = self.cs_member(
                        &type_id,
                        &name,
                        &oname,
                        &format!("{oname}()"),
                        m,
                        Relation::METHOD,
                    );
                    let mtps = cs_type_params(m, &tps, src);
                    self.cs_calls(m, &pid, &fields, &mtps);
                    continue;
                }
                "constructor_declaration" => {
                    // D-127: an instance or static constructor: a node owned by the type, never
                    // a call target by name.
                    // Upstream labels it by its own name: `M() {}` in `class C` is `C.M()`.
                    let cname = field_text(m, "name", src);
                    let cid = self.cs_member(
                        &type_id,
                        &name,
                        &name,
                        &format!("{}()", if cname.is_empty() { &name } else { &cname }),
                        m,
                        Relation::METHOD,
                    );
                    // A static constructor runs once, never on `new`.
                    if !cs_static(m, src) {
                        self.cs_shape_code(di, '$', &cid, m.child_by_field_name("parameters"));
                    }
                    if let Some(init) = cs_ctor_init(m) {
                        let which = if kids(init).any(|k| k.kind() == "base") {
                            "base"
                        } else {
                            "this"
                        };
                        let code = format!("ctor {which}\u{1}{}", cs_argc(init));
                        self.b.call_recv(&cid, &name, &code, line(init));
                    }
                    let mtps = cs_type_params(m, &tps, src);
                    self.cs_calls(m, &cid, &fields, &mtps);
                    continue;
                }
                "method_declaration" => {}
                "enum_member_declaration" => {
                    self.cs_enum_member(&type_id, m);
                    continue;
                }
                k if is_type_decl(k) || k == "delegate_declaration" => {
                    self.cs_nested(m, &type_id, &name, (&part, partial), &mut tps, ifaces);
                    continue;
                }
                _ => continue,
            }
            let mname = field_text(m, "name", src);
            if mname.is_empty() {
                continue;
            }
            let mid = self.cs_member(
                &type_id,
                &name,
                &mname,
                &format!("{mname}()"),
                m,
                Relation::METHOD,
            );
            self.decls[di].methods.push(mname.clone());
            self.cs_shape_code(di, '#', &mid, m.child_by_field_name("parameters"));
            // D-392: a method that a bare call in another type, or any bare call, cannot name.
            let explicit = cs_explicit(m).is_some();
            if explicit || cs_private(m, n.kind(), src) {
                let entry = self.decls[di].entry;
                let who = if explicit { "/x" } else { "/p" };
                self.b.res.cs_types[entry].push_str(who);
            }
            if !explicit {
                let ret = cs_return_info(m, &tps, src);
                self.b
                    .res
                    .cs_nested
                    .push(format!("R {type_id} {mname} {ret}"));
            }
            let mtps = cs_type_params(m, &tps, src);
            // D-102: `static R M(this X x, ...)` extends X; the `@id/X` code tells the resolver.
            if let Some(x) = cs_this_type(m, &mtps, src) {
                let entry = self.decls[di].entry;
                let (low, max) = cs_ext_shape(m, src);
                self.b.res.cs_types[entry].push_str(&format!(" @{mid}/{x}/{low}/{max}"));
            }
            // Register under the bare method name so `x.Method()` call sites resolve.
            self.b.res.defs.push(Def {
                id: (&mid).into(),
                name: mname.into(),
                file: (&self.b.file).into(),
                ..Def::default()
            });
            cs_signature(&mut self.b, &mid, m, &skip, src);
            self.cs_calls(m, &mid, &fields, &mtps);
        }
    }

    /// Go `csUsing`: records the namespace path of a `using` directive as an import. The imported
    /// namespace is the directive's `qualified_name`/`identifier` child; aliased usings
    /// (`using Foo = Bar;`) keep the aliased path.
    fn cs_using(&mut self, n: Node<'_>, ns: &str) {
        for c in kids(n) {
            if matches!(c.kind(), "qualified_name" | "identifier") {
                self.b.imp(&node_text(c, self.src), line(n));
                // D-181: upstream `extract.py:1377-1405` reads the target from the directive's text.
                if let Some(imp) = self.b.res.imps.last_mut() {
                    let (kind, target) = cs_using_target(&node_text(n, self.src));
                    // #871: then its kind and the namespace it is in, for `CsDecls::using`.
                    // Each `using` holds a copy, so a very long one is not read (`s`).
                    let ns = super::resolve::cs_plain(ns);
                    let at = match ns.len() > super::resolve::CS_PATH {
                        true => "s".to_string(),
                        false => format!("{kind}{ns}"),
                    };
                    imp.up = vec![format!("{target}\t{at}")];
                }
                return;
            }
        }
    }

    /// Go `csCalls`: walks the body of the method or local function `fn_node` and records each
    /// call site. A bare call `f()` has no receiver. A member call records the receiver's type,
    /// as a code the resolver reads for .cs files alone:
    ///
    /// ```text
    /// this, base         the caller's own type, its base
    /// !U T               T named in source (a type, a cast, a Pascal-case member), U its declared type
    /// ?U                 a local, parameter or field of type U, an element of a U list, a new U
    /// ?U F               field F of a U
    /// new, new A.B       a construction of the callee type, qualified by A.B
    /// ```
    ///
    /// A member call whose receiver has no type is not recorded.
    fn cs_calls(
        &mut self,
        fn_node: Node<'_>,
        caller_id: &str,
        fields: &HashMap<String, String>,
        tps: &HashSet<String>,
    ) {
        let bodies = cs_bodies(fn_node);
        self.b.distrust_broken(bodies.last().copied(), caller_id);
        let src = self.src;
        // #442: a bare call of the method's own name whose arguments its parameters cannot take
        // calls another function. Outside a type the overloads share one node.
        let own_name = if cs_is_value(fn_node) {
            String::new()
        } else {
            field_text(fn_node, "name", src)
        };
        let (low, arity, variadic) = cs_shape(fn_node.child_by_field_name("parameters"), src);
        let own_nested = &self.own_nested;
        let mask = *CALL_KINDS
            .get()
            .expect("kinds::register_kinds not called before extract_csharp");
        let b = &mut self.b;
        let scope: std::cell::OnceCell<CsScope> = std::cell::OnceCell::new();
        let mut visit = |c: Node<'_>| {
            if c.kind() == "object_creation_expression" {
                let (tail, _, prefix) = cs_read_type_name(c.child_by_field_name("type"), src);
                // #493: a nested type too; the binder reads it through its owner.
                if !tail.is_empty() && !cs_builtin(&tail) {
                    let mut recv = "new".to_string();
                    if !prefix.is_empty() {
                        recv.push(' ');
                        recv.push_str(&prefix);
                    }
                    // D-127: the argument count, for the constructor pick.
                    recv.push_str(&format!("\u{1}{}", cs_argc(c)));
                    b.call_recv(caller_id, &tail, &recv, line(c));
                }
                return true;
            }
            let Some(f) = c.child_by_field_name("function") else {
                return true;
            };
            let bare = match f.kind() {
                "identifier" => Some(f),
                "generic_name" => named(f).find(|id| id.kind() == "identifier"),
                _ => None,
            };
            if let Some(x) = bare
                && node_text(x, src) == own_name
                && (cs_argc(c) < low || (!variadic && cs_argc(c) > arity))
            {
                b.res.no_recursion.push(format!("{caller_id}\0{own_name}"));
            }
            let mut name = None;
            let mut recv = None;
            match f.kind() {
                // D-127: the argument count, for the overload pick.
                "identifier" => {
                    let callee = node_text(f, src);
                    let scope = scope.get_or_init(|| cs_scope_of(fn_node, fields, tps, src));
                    if !scope.local(&callee, c.start_byte()) {
                        let argc = format!("\u{1}{}", cs_argc(c));
                        b.call_recv(caller_id, &callee, &argc, line(c));
                    }
                }
                "generic_name" => cs_targs(b, caller_id, f, tps, own_nested, src),
                "member_access_expression" => {
                    name = f.child_by_field_name("name");
                    recv = f.child_by_field_name("expression");
                }
                "conditional_access_expression" => {
                    if let Some(mb) = named(f).find(|mb| mb.kind() == "member_binding_expression") {
                        name = mb.child_by_field_name("name");
                        recv = f.child_by_field_name("condition");
                    }
                }
                _ => {}
            }
            let (Some(name), Some(recv)) = (name, recv) else {
                return true;
            };
            let mut callee = node_text(name, src).into_owned();
            if name.kind() == "generic_name" {
                cs_targs(b, caller_id, name, tps, own_nested, src);
                if let Some(id) = named(name).find(|id| id.kind() == "identifier") {
                    callee = node_text(id, src).into_owned();
                }
            }
            let mut type_at = |n: &str, at: u32| -> String {
                scope
                    .get_or_init(|| cs_scope_of(fn_node, fields, tps, src))
                    .type_at(n, at)
            };
            let mut declared = |n: &str| {
                scope
                    .get_or_init(|| cs_scope_of(fn_node, fields, tps, src))
                    .declared(n)
            };
            let mut code = cs_recv(recv, c.start_byte(), &mut type_at, &mut declared, src);
            if code.is_empty() {
                // #998: a receiver with no type, for the guarded extension rung: a chain, a
                // literal, a local typed by nothing.
                code = match recv.kind() {
                    "invocation_expression" => "*",
                    "string_literal"
                    | "verbatim_string_literal"
                    | "raw_string_literal"
                    | "interpolated_string_expression" => "*string",
                    "identifier" if !first_is_upper(&node_text(recv, src)) => "*",
                    _ => "",
                }
                .to_string();
            }
            if !code.is_empty() {
                // D-102: the argument count, for the extension arity check.
                let argc = cs_argc(c);
                b.call_recv(caller_id, &callee, &format!("{code}\u{1}{argc}"), line(c));
            }
            true
        };
        for body in bodies {
            walk_kinds(Some(body), mask, &mut visit);
        }
    }

    /// D-168: offers the calls of the method `fn_node` made in the type path `scope` to
    /// `nested_calls`: a bare or `this.` call and a `Path.To.Type.M()` one.
    fn cs_nested_calls(&mut self, fn_node: Node<'_>, caller_id: &str, scope: &str) {
        let src = self.src;
        let mask = *CALL_KINDS.get().expect("kinds::register_kinds not called");
        let nested = &mut self.b.nested;
        let (fields, tps) = (HashMap::default(), HashSet::default());
        let locals: std::cell::OnceCell<CsScope> = std::cell::OnceCell::new();
        let mut visit = |c: Node<'_>| {
            let Some(f) = c.child_by_field_name("function") else {
                return true;
            };
            let (segs, name) = match f.kind() {
                "identifier" | "generic_name" => (Some(Vec::new()), Some(f)),
                "member_access_expression" => {
                    let recv = f.child_by_field_name("expression");
                    let segs = match recv {
                        Some(r) if matches!(r.kind(), "this" | "this_expression") => {
                            Some(Vec::new())
                        }
                        Some(r) => cs_path(r, src),
                        None => None,
                    };
                    (segs, f.child_by_field_name("name"))
                }
                _ => (None, None),
            };
            if let (Some(segs), Some(name)) = (segs, name) {
                let name = if name.kind() == "generic_name" {
                    named(name).find(|id| id.kind() == "identifier")
                } else {
                    Some(name)
                };
                if let Some(name) = name {
                    let callee = node_text(name, src);
                    // D-392: a local of that name is what a bare call calls.
                    let locals = || locals.get_or_init(|| cs_scope_of(fn_node, &fields, &tps, src));
                    if f.kind() == "member_access_expression"
                        || !locals().local(&callee, c.start_byte())
                    {
                        nested.call(caller_id, scope, segs, &callee, line(c));
                    }
                }
            }
            true
        };
        for body in cs_bodies(fn_node) {
            walk_kinds(Some(body), mask, &mut visit);
        }
    }

    /// D-127: the id of the member `mname` of `tname` with the parameter list `sig`: the first
    /// signature declared keeps the plain id, each later one (an overload) takes a salted id of
    /// its own, and a signature declared twice (behind `#if`) is one node.
    fn cs_overload_id(&mut self, type_id: &str, tname: &str, mname: &str, sig: String) -> String {
        let twin = self.ns_twins.contains(type_id);
        let sigs = self
            .nth
            .entry(format!(
                "{}\0{mname}\0{}",
                self.cur_key,
                if twin { type_id } else { "" }
            ))
            .or_default();
        let n = match sigs.iter().position(|s| *s == sig) {
            Some(i) => i + 1,
            None => {
                sigs.push(sig);
                sigs.len()
            }
        };
        if twin {
            if n == 1 {
                return self.b.child_id(type_id, mname);
            }
            let plain = make_id(&[type_id, mname]);
            return self.b.claim(plain, &format!("{type_id}\0{mname}\0{n}"));
        }
        if n == 1 {
            return self.b.id(&[tname, mname]);
        }
        let plain = self.b.plain_id(&[tname, mname]);
        self.b.claim(plain, &format!("{tname}\0{mname}\0{n}"))
    }

    /// D-127: records the argument counts `id` accepts on the type's `CsTypes` entry, as
    /// ` <tag>id/fewest/most` (`-` for `params`): `#` a method, `$` a constructor.
    fn cs_shape_code(&mut self, di: usize, tag: char, id: &str, ps: Option<Node<'_>>) {
        let (low, arity, variadic) = cs_shape(ps, self.src);
        let max = if variadic {
            "-".to_string()
        } else {
            arity.to_string()
        };
        let entry = self.decls[di].entry;
        self.b.res.cs_types[entry].push_str(&format!(" {tag}{id}/{low}/{max}"));
    }

    /// D-162: a type nested in the type `outer_id`: a node keyed under the outer id, with a
    /// `contains` edge from it, and a node for each method and constructor, so same-named nested
    /// types of two owners stay apart. Like the other types it has no `CsTypes` entry or def, so
    /// nothing binds to it by name. D-168: its calls bind to the nested methods of the file
    /// (`nested_calls`). #349: `outer_part` is the namespace and path, with arities, of the outer
    /// type, and whether it and each type around it is `partial`. `tps` holds the type parameters
    /// of the types around; those of `n` are in it while `n` is read.
    // ponytail: overloads of a nested method share one node; add the signature to the key when
    // the call resolver learns nested types.
    fn cs_nested(
        &mut self,
        n: Node<'_>,
        outer_id: &str,
        outer_path: &str,
        outer_part: (&str, bool),
        tps: &mut HashSet<String>,
        ifaces: &HashSet<String>,
    ) {
        let src = self.src;
        let name = field_text(n, "name", src);
        if name.is_empty() {
            return;
        }
        let path = nested_path(outer_path, &name);
        self.b.nested.add_type(&path);
        let type_id = self.b.child_id(outer_id, &name);
        self.b
            .res
            .cs_nested
            .push(format!("T {outer_id} {name} {type_id}"));
        let mut own = cs_type_params(n, &HashSet::default(), src);
        let arity = own.len();
        let part = nested_path(outer_part.0, &format!("{name}`{arity}"));
        let half = outer_part.1 && cs_modifier(n, src, &["partial"]);
        let tag = if half { 'N' } else { 'A' };
        self.b.res.cs_nested.push(format!("{tag} {type_id} {part}"));
        self.b.add_node(&type_id, &name, line(n));
        self.cs_contains(outer_id, &type_id, n, Relation::CONTAINS);
        if n.kind() == "delegate_declaration" {
            self.cs_delegate_ctor(&type_id, &name, n);
            self.b.res.cs_nested.push(format!("D {type_id}"));
        }
        own.retain(|p| tps.insert(p.clone()));
        cs_bases(&mut self.b, &type_id, n, src, ifaces, tps);
        let Some(body) = n.child_by_field_name("body") else {
            for p in &own {
                tps.remove(p);
            }
            return;
        };
        // D-392: its primary constructor and other halves are not read.
        let unseen = cs_unseen_base(n, src, ifaces, tps)
            || kids(n).any(|k| k.kind() == "parameter_list")
            || cs_modifier(n, src, &["partial"]);
        let mut values: HashMap<String, String> = HashMap::default();
        for m in kids(body) {
            cs_field(&mut values, m, tps, src);
            for v in cs_init_values(m) {
                self.cs_nested_calls(v, &type_id, &path);
                self.cs_calls(v, &type_id, &HashMap::default(), tps);
            }
            let explicit = cs_explicit(m).map(|e| node_text(e, src));
            let mname = match m.kind() {
                k if is_type_decl(k) || k == "delegate_declaration" => {
                    self.cs_nested(m, &type_id, &path, (&part, half), tps, ifaces);
                    continue;
                }
                "constructor_declaration" => name.clone(),
                "method_declaration" => field_text(m, "name", src),
                // #493: a property or indexer, as one of a top-level type (D-096, D-203).
                "property_declaration" | "indexer_declaration" => {
                    let pname = if m.kind() == "indexer_declaration" {
                        "this[]".to_string()
                    } else {
                        field_text(m, "name", src)
                    };
                    if !pname.is_empty() {
                        let key = format!("{}{pname}", explicit.as_deref().unwrap_or(""));
                        let pid = self.b.child_id(&type_id, &key);
                        self.cs_explicit_of(&pid, m);
                        self.b.add_node(&pid, &pname, line(m));
                        self.cs_contains(&type_id, &pid, m, rel("defines"));
                        self.cs_nested_calls(m, &pid, &path);
                        self.cs_calls(m, &pid, &HashMap::default(), tps);
                    }
                    continue;
                }
                "enum_member_declaration" => {
                    self.cs_enum_member(&type_id, m);
                    continue;
                }
                "field_declaration" | "event_field_declaration" | "event_declaration" => {
                    self.cs_fields(&type_id, &name, m);
                    self.cs_event_names(&type_id, m, n.kind());
                    continue;
                }
                _ => continue,
            };
            if mname.is_empty() {
                continue;
            }
            let key = format!("{}{mname}", explicit.as_deref().unwrap_or(""));
            let mid = self.b.child_id(&type_id, &key);
            self.cs_explicit_of(&mid, m);
            let label = match field_text(m, "name", src) {
                n if m.kind() == "constructor_declaration" && !n.is_empty() => n,
                _ => mname.clone(),
            };
            self.b.add_node(&mid, &format!("{name}.{label}()"), line(m));
            self.cs_contains(&type_id, &mid, m, Relation::METHOD);
            // #930: no call through the type names an explicit interface member.
            if m.kind() == "method_declaration" && explicit.is_none() {
                self.b.nested.add_method(&path, &mname, &mid);
                self.b
                    .res
                    .cs_nested
                    .push(format!("M {type_id} {mname} {mid}"));
                let ret = cs_return_info(m, tps, src);
                self.b
                    .res
                    .cs_nested
                    .push(format!("R {type_id} {mname} {ret}"));
                if half {
                    let (low, arity, variadic) = cs_shape(m.child_by_field_name("parameters"), src);
                    let max = if variadic { usize::MAX } else { arity };
                    self.b
                        .res
                        .cs_nested
                        .push(format!("S {type_id} {mname} {mid} {low} {max}"));
                }
            }
            self.cs_nested_calls(m, &mid, &path);
            // #506: the calls no nested method binds go to the resolver.
            self.cs_calls(m, &mid, &HashMap::default(), tps);
        }
        if unseen {
            self.b.res.cs_nested.push(format!("O {type_id}"));
        }
        let mut values: Vec<_> = (values.into_iter())
            .filter(|(k, t)| !k.ends_with("[]") && !k.ends_with("{}") && !t.starts_with('*'))
            .map(|(k, t)| format!("H {type_id} {k} {t}"))
            .collect();
        values.sort();
        self.b.res.cs_nested.extend(values);
        for p in &own {
            tps.remove(p);
        }
    }

    /// D-392: records the names the event declaration `m` in a type of kind `owner` declares:
    /// `H id name !`, `-` for a private event.
    fn cs_event_names(&mut self, type_id: &str, m: Node<'_>, owner: &str) {
        let src = self.src;
        let mut names = Vec::new();
        if m.kind() == "event_declaration" && cs_explicit(m).is_none() {
            names.push(field_text(m, "name", src));
        } else if m.kind() == "event_field_declaration" {
            let vars = named(m).filter(|v| v.kind() == "variable_declaration");
            let vars = vars.flat_map(named);
            names.extend(
                vars.filter(|d| d.kind() == "variable_declarator")
                    .map(|d| cs_decl_name(d, src)),
            );
        }
        let who = if cs_private(m, owner, src) { '-' } else { '!' };
        for name in names {
            self.b
                .res
                .cs_nested
                .push(format!("H {type_id} {name} {who}"));
        }
    }

    /// D-391: keeps each name the field or event declaration `m` of the type `owner` declares.
    fn cs_fields(&mut self, owner_id: &str, owner: &str, m: Node<'_>) {
        let src = self.src;
        let kind = if m.kind() != "field_declaration" {
            "event"
        } else if kids(m).any(|k| k.kind() == "modifier" && node_text(k, src) == "const") {
            "const"
        } else {
            "field"
        };
        // An event with accessors has no declarator.
        if m.kind() == "event_declaration" {
            let name = field_text(m, "name", src);
            self.b.field(owner_id, owner, &name, kind, line(m));
        }
        for v in named(m).filter(|v| v.kind() == "variable_declaration") {
            for d in named(v).filter(|d| d.kind() == "variable_declarator") {
                let name = cs_decl_name(d, src);
                self.b.field(owner_id, owner, &name, kind, line(d));
            }
        }
    }

    /// Upstream `_csharp_extra_walk` (`engine.py:7773-7791`): a node per enum member with a
    /// `case_of` edge from the enum.
    fn cs_enum_member(&mut self, enum_id: &str, m: Node<'_>) {
        let name = field_text(m, "name", self.src);
        if !name.is_empty() {
            self.b.enum_member(enum_id, &name, line(m), true, true);
        }
    }

    /// A `contains` (a type), `defines` (a property) or `method` (D-167: a member) edge from `from` to `to`, declared at `at`.
    fn cs_contains(&mut self, from: &str, to: &str, at: Node<'_>, relation: Relation) {
        self.b.res.edges.push(Edge {
            source: from.into(),
            target: to.into(),
            relation,
            confidence: Confidence::EXTRACTED,
            source_file: self.b.src,
            source_location: line(at),
            ..Edge::default()
        });
    }

    /// A type member's node and its edge from the type: `method` for methods, operators and
    /// constructors, `defines` for properties and indexers (D-167, #340).
    fn cs_member(
        &mut self,
        type_id: &str,
        tname: &str,
        mname: &str,
        label: &str,
        m: Node<'_>,
        relation: Relation,
    ) -> String {
        let ps = if m.kind() == "parameter_list" {
            Some(m)
        } else {
            m.child_by_field_name("parameters")
        };
        let mut sig: String = ps.map_or(String::new(), |p| {
            let t = node_text(p, self.src);
            t.chars().filter(|c| !c.is_ascii_whitespace()).collect()
        });
        if cs_static(m, self.src) {
            sig.insert_str(0, "static");
        }
        // #930: `int IFoo.M()` is another member than `int M()`.
        let explicit = cs_explicit(m).map(|e| node_text(e, self.src));
        let key = format!("{}{mname}", explicit.as_deref().unwrap_or(""));
        let mid = self.cs_overload_id(type_id, tname, &key, sig);
        self.cs_explicit_of(&mid, m);
        // D-203: upstream labels a property or indexer by its bare name (`B`, `this[]`).
        let full = if relation != Relation::METHOD {
            label.to_string()
        } else {
            format!("{tname}.{label}")
        };
        self.b.add_node(&mid, &full, line(m));
        self.b.res.edges.push(Edge {
            source: type_id.into(),
            target: (&mid).into(),
            relation,
            confidence: Confidence::EXTRACTED,
            source_file: self.b.src,
            source_location: line(m),
            ..Edge::default()
        });
        mid
    }

    /// #930: records the interface whose member the member `id` implements explicitly, with its
    /// `TypeRef::qual`: `X id IFoo N.Outer`.
    fn cs_explicit_of(&mut self, id: &str, m: Node<'_>) {
        if let Some(e) = cs_explicit(m) {
            let of = cs_base_name(e.named_child(0), self.src);
            let qual = e
                .named_child(0)
                .map_or_else(String::new, |n| cs_qual(n, self.src));
            self.b.res.cs_nested.push(format!("X {id} {of} {qual}"));
        }
    }
}

/// Whether the declaration `m` has one of the modifiers `any`.
fn cs_modifier(m: Node<'_>, src: &[u8], any: &[&str]) -> bool {
    kids(m).any(|k| k.kind() == "modifier" && any.contains(&&*node_text(k, src)))
}

/// D-392: whether the member `m` of a type of kind `owner` is private.
fn cs_private(m: Node<'_>, owner: &str, src: &[u8]) -> bool {
    if owner == "interface_declaration" {
        return cs_modifier(m, src, &["private"]);
    }
    !cs_modifier(m, src, &["public", "protected", "internal"])
}

/// D-392: the `IFoo.` of a member that implements an interface's explicitly (`void IFoo.M() {}`).
fn cs_explicit(m: Node<'_>) -> Option<Node<'_>> {
    kids(m).find(|k| k.kind() == "explicit_interface_specifier")
}

/// D-392: whether the type `n` has a base (of a class, its base class) that no `inherits` edge
/// tells: the base of a record's primary constructor, a name in `skip`, a class with the name of an
/// interface (`IOBase`; `I`, upper, lower is an interface).
fn cs_unseen_base(
    n: Node<'_>,
    src: &[u8],
    ifaces: &HashSet<String>,
    skip: &HashSet<String>,
) -> bool {
    let mut bases = kids(n)
        .filter(|l| l.kind() == "base_list")
        .flat_map(named)
        .filter(|c| c.kind() != "comment");
    match n.kind() {
        "class_declaration" | "record_declaration" => {}
        "interface_declaration" => {
            return bases.any(|c| skip.contains(&cs_base_name(Some(c), src)));
        }
        _ => return false,
    }
    // Only the first can be a class.
    bases.next().is_some_and(|c| {
        let base = cs_base_name(Some(c), src);
        let by_name = cs_is_interface_name(&base, ifaces);
        let sure =
            ifaces.contains(&base) || by_name && base.chars().nth(2).is_some_and(|c| !is_upper(c));
        c.kind() == "primary_constructor_base_type" || skip.contains(&base) || !sure && by_name
    })
}

/// D-096: the name of an operator or conversion operator: `operator +`, `operator implicit T`.
fn cs_operator_name(m: Node<'_>, src: &[u8]) -> String {
    if m.kind() == "conversion_operator_declaration" {
        let kind = kids(m).find(|k| matches!(k.kind(), "implicit" | "explicit"));
        let typ = node_text_opt(m.child_by_field_name("type"), src);
        let kw = kind
            .map(|k| node_text(k, src).into_owned())
            .unwrap_or_default();
        return format!("operator {kw} {typ}");
    }
    let mut op = field_text(m, "operator", src);
    if op.is_empty() {
        // The token after the `operator` keyword.
        let mut it = kids(m).skip_while(|k| k.kind() != "operator");
        it.next();
        op = it
            .next()
            .map(|k| node_text(k, src).into_owned())
            .unwrap_or_default();
    }
    format!("operator {op}")
}

fn node_text_opt(n: Option<Node<'_>>, src: &[u8]) -> String {
    n.map(|n| node_text(n, src).into_owned())
        .unwrap_or_default()
}

/// Go `targs` in `csCalls`: the type arguments of the generic_name `g`, as `Arg` refs, but for the
/// names in `skip` and `nested`. A type with many members can nest many types: no copy of them here.
fn cs_targs(
    b: &mut Builder,
    caller_id: &str,
    g: Node<'_>,
    skip: &HashSet<String>,
    nested: &HashSet<String>,
    src: &[u8],
) {
    let n = b.res.type_refs.len();
    cs_type_args(b, caller_id, g, skip, src);
    let mut args = b.res.type_refs.split_off(n);
    args.retain(|t| !nested.contains(&*t.name));
    for t in &mut args {
        t.arg = true;
    }
    b.res.type_refs.extend(args);
}

/// Go `csField`: adds a field or property declaration `m` to the table: name -> type,
/// name[] -> element type, name{} (and .Keys{}, .Values{}) -> loop element.
fn cs_field(table: &mut HashMap<String, String>, m: Node<'_>, tps: &HashSet<String>, src: &[u8]) {
    let mut t = None;
    let mut names: Vec<String> = Vec::new();
    match m.kind() {
        "field_declaration" => {
            for v in named(m) {
                if v.kind() != "variable_declaration" {
                    continue;
                }
                t = v.child_by_field_name("type");
                for d in named(v) {
                    if d.kind() == "variable_declarator" {
                        names.push(cs_decl_name(d, src));
                    }
                }
            }
            // Properties keep type parameters upstream.
            let (tail, _, _) = cs_read_type_name(t, src);
            if tail.is_empty() || tps.contains(&tail) {
                return;
            }
        }
        "property_declaration" => {
            t = m.child_by_field_name("type");
            names = vec![field_text(m, "name", src)];
        }
        _ => return,
    }
    let typ = match cs_recv_type(t, src) {
        typ if typ.is_empty() => cs_local_type(t, src),
        typ => typ,
    };
    if !typ.starts_with('*') && !first_is_upper(&typ) {
        return;
    }
    let elem = cs_elem_type(t, tps, src);
    let loops = cs_loop_elems(t, tps, src);
    for name in &names {
        if name.is_empty() {
            continue;
        }
        table.insert(name.clone(), typ.clone());
        if !elem.is_empty() {
            table.insert(format!("{name}[]"), elem.clone());
        }
        for (suffix, e) in &loops {
            table.insert(format!("{name}{suffix}{{}}"), e.clone());
        }
    }
}

/// Go `csDeclName`: the name of a variable_declarator.
fn cs_decl_name(d: Node<'_>, src: &[u8]) -> String {
    if let Some(name) = d.child_by_field_name("name") {
        return node_text(name, src).into_owned();
    }
    for c in named(d) {
        if c.kind() == "identifier" {
            return node_text(c, src).into_owned();
        }
    }
    String::new()
}

/// Go `csArityKey`: keys the tables apart for generic twins.
fn cs_arity_key(name: &str, arity: usize) -> String {
    if arity == 0 {
        return name.to_string();
    }
    format!("{name}`{arity}")
}

/// Go `csNamespace`: the namespace `n` declares inside `ns`. D-1370: of a name over `CS_PATH` bytes,
/// which the resolver does not read, no more than shows that: each type of it holds a copy.
fn cs_namespace(ns: &str, n: Node<'_>, src: &[u8]) -> String {
    let mut name = field_text(n, "name", src);
    if name.contains('/') {
        // A comment is no part of the name (`A./* x */B`).
        let masked = cs_mask(name.as_bytes()).0;
        name = gostd::strings::fields(&crate::detect::go_lossy(&masked)).concat();
    }
    // Spaces split CsTypes codes.
    let name = name.replace(' ', "\t");
    let mut full = match ns {
        "" => name,
        _ => format!("{ns}.{name}"),
    };
    full.truncate(full.ceil_char_boundary(super::resolve::CS_PATH + 1));
    full
}

/// Go `csUseCode`: the CsTypes code of a using directive: `+A.B` for a namespace, `&X=A.B` for
/// an alias, "" for `using static`.
fn cs_use_code(text: &str) -> String {
    use gostd::strings::trim_space;
    let t0 = trim_space(text);
    let t0 = t0.strip_suffix(';').unwrap_or(t0);
    let t0 = t0.strip_prefix("global ").unwrap_or(t0);
    let body = trim_space(t0);
    let Some(body) = body.strip_prefix("using") else {
        return String::new();
    };
    if body.starts_with(" static ") {
        return String::new();
    }
    let mut code = format!("+{}", trim_space(body));
    if let Some((a, t)) = body.split_once('=') {
        code = format!("&{}={}", trim_space(a), cs_strip_args(t));
    }
    // Spaces split CsTypes codes.
    code.replace(' ', "\t")
}

/// The target of a `using` alias without its type arguments: upstream strips only a trailing
/// `<...>`.
pub(super) fn cs_strip_args(t: &str) -> &str {
    let mut t = trim_space(t);
    if t.ends_with('>') {
        let bs = t.as_bytes();
        let mut depth: i64 = 0;
        for i in (0..bs.len()).rev() {
            if bs[i] == b'>' {
                depth += 1;
            } else if bs[i] == b'<' {
                depth -= 1;
                if depth == 0 {
                    t = &t[..i];
                    break;
                }
            }
        }
    }
    trim_space(t)
}

/// Go `csRecv`: the receiver code of a member call made at byte `at`.
fn cs_recv(
    recv: Node<'_>,
    at: u32,
    type_at: &mut dyn FnMut(&str, u32) -> String,
    declared: &mut dyn FnMut(&str) -> bool,
    src: &[u8],
) -> String {
    match recv.kind() {
        "identifier" => return cs_named(&node_text(recv, src), at, type_at),
        "this" | "this_expression" => return "this".to_string(),
        "base" | "base_expression" => return "base".to_string(),
        "member_access_expression" => {
            let inner = recv.child_by_field_name("expression");
            let f = recv.child_by_field_name("name");
            let (Some(inner), Some(f)) = (inner, f) else {
                return String::new();
            };
            if f.kind() != "identifier" {
                return String::new();
            }
            match inner.kind() {
                "this" | "this_expression" => {
                    return cs_named(&node_text(f, src), THIS_FIELD, type_at);
                }
                "identifier" => {
                    let t = type_at(&node_text(inner, src), at);
                    if !t.is_empty() && !t.starts_with('%') {
                        return format!("?{t} {}", node_text(f, src));
                    }
                }
                _ => {}
            }
            // D-142: `T.P`, `N.T` or `N.M.T.P`: a type path for the index to read.
            if let Some(segs) = cs_path(recv, src)
                && !declared(&segs[0])
            {
                return format!("@{}", segs.join("."));
            }
        }
        "element_access_expression" => {
            let inner = recv.child_by_field_name("expression");
            if let Some(inner) = inner
                && inner.kind() == "identifier"
            {
                let t = type_at(&format!("{}[]", node_text(inner, src)), at);
                if !t.is_empty() {
                    return format!("?{t}");
                }
            }
        }
        "object_creation_expression" => {
            // Upstream skips the Pascal-case check here.
            let typ = recv.child_by_field_name("type");
            let t = match cs_local_type(typ, src) {
                t if t.is_empty() => cs_type_tail(typ, src),
                t => t,
            };
            if !t.is_empty() {
                return format!("?{t}");
            }
        }
        "parenthesized_expression" => {
            let Some(inner) = recv.named_child(0) else {
                return String::new();
            };
            let t = match inner.kind() {
                "cast_expression" => inner.child_by_field_name("type"),
                "as_expression" => inner.child_by_field_name("right"),
                _ => None,
            };
            let (tail, _, _) = cs_read_type_name(t, src);
            return cs_named(&tail, at, type_at);
        }
        _ => {}
    }
    String::new()
}

/// D-142: the identifiers of `a.b.c`; `None` for anything else.
fn cs_path(n: Node<'_>, src: &[u8]) -> Option<Vec<String>> {
    if n.kind() == "identifier" {
        return Some(vec![node_text(n, src).into_owned()]);
    }
    if n.kind() != "member_access_expression" {
        return None;
    }
    let f = n
        .child_by_field_name("name")
        .filter(|f| f.kind() == "identifier")?;
    let mut segs = cs_path(n.child_by_field_name("expression")?, src)?;
    segs.push(node_text(f, src).into_owned());
    Some(segs)
}

/// Go `csNamed`: the receiver code of a name: a Pascal-case one names a type in source unless
/// its declared type says otherwise, a lowercase one needs a declared type.
fn cs_named(name: &str, at: u32, type_at: &mut dyn FnMut(&str, u32) -> String) -> String {
    if name.is_empty() {
        return String::new();
    }
    let u = type_at(name, at);
    if u.starts_with('*') {
        return u;
    }
    if u.starts_with('%') {
        return format!("?{u}");
    }
    if !first_is_upper(name) {
        if u.is_empty() {
            return String::new();
        }
        return format!("?{u}");
    }
    if u.is_empty() || u == name {
        return format!("!{name}");
    }
    format!("!{u} {name}")
}

/// Go `r, _ := utf8.DecodeRuneInString(s); unicode.IsUpper(r)`: "" decodes to `RuneError`, which
/// is no upper-case letter.
fn first_is_upper(s: &str) -> bool {
    s.chars().next().is_some_and(is_upper)
}

/// Go `csBind`: a name declared over the byte range `[lo, hi)`, with its type ("" for none).
struct CsBind {
    lo: u32,
    hi: u32,
    typ: String,
}

/// Go `csScope`: types the receivers of one method: its declarations by range, and the field
/// table of its type for a name none of them covers or poisons.
struct CsScope<'f> {
    /// Sorted by `lo`.
    binds: HashMap<String, Vec<CsBind>>,
    fields: &'f HashMap<String, String>,
    poison: HashSet<String>,
    /// D-392: the byte range each local, parameter and local function is in scope over.
    locals: HashMap<String, Vec<(u32, u32)>>,
}

/// Where `type_at` reads the field, whatever local hides its name: `this.x`.
const THIS_FIELD: u32 = 0;

impl CsScope<'_> {
    /// D-392: whether `name` at byte `at` is a local, a parameter or a local function.
    fn local(&self, name: &str, at: u32) -> bool {
        let ranges = self.locals.get(name).map_or(&[][..], Vec::as_slice);
        ranges.iter().any(|&(lo, hi)| lo <= at && at < hi)
    }

    /// D-392: declares the local `name` over `scope`.
    fn declare(&mut self, name: String, scope: Node<'_>) {
        let range = (scope.start_byte(), scope.end_byte());
        self.locals.entry(name).or_default().push(range);
    }

    /// D-142: whether `name` is a local, parameter or field: a value, never a namespace or type.
    fn declared(&self, name: &str) -> bool {
        self.binds.contains_key(name)
            || self.poison.contains(name)
            || self.fields.contains_key(name)
    }

    /// Go `typeAt`: the type of `name` at byte `at`: the innermost declaration covering it, else
    /// the field. A tie or an untyped declaration gives "".
    fn type_at(&self, name: &str, at: u32) -> String {
        let bs: &[CsBind] = self.binds.get(name).map_or(&[], Vec::as_slice);
        // Go `slices.BinarySearchFunc(bs, at+1, ...)`: the first bind with lo > at.
        let mut j = bs.partition_point(|d| d.lo <= at) as isize - 1;
        while j >= 0 && bs[j as usize].hi <= at {
            j -= 1;
        }
        if j < 0 {
            if self.poison.contains(name) && at != THIS_FIELD {
                return String::new();
            }
            return self.fields.get(name).cloned().unwrap_or_default();
        }
        let j = j as usize;
        // Scopes nest: an earlier start covering at is wider.
        let (mut typ, mut size, mut n) = ("", 0u32, 0);
        let mut k = j as isize;
        while k >= 0 && bs[k as usize].lo == bs[j].lo {
            let d = &bs[k as usize];
            let w = d.hi.wrapping_sub(d.lo);
            // Go's first case, `d.hi <= at`, does nothing.
            if d.hi > at {
                if n == 0 || w < size {
                    (typ, size, n) = (d.typ.as_str(), w, 1);
                } else if w == size {
                    n += 1;
                }
            }
            k -= 1;
        }
        if n > 1 {
            return String::new();
        }
        typ.to_string()
    }
}

/// A Go `foreach` whose element type waits for the field table (`csScopeOf`'s `loop`).
struct Loop<'t> {
    name: String,
    field: String,
    suffix: String,
    n: Node<'t>,
}

/// Go `csScopeOf`: collects the declarations of `fn_node`. A declaration whose type differs from
/// a same-named field hides that field in all of `fn_node`. Go's `visit` recurses on the tree;
/// this walks it with a stack, in the same preorder.
fn cs_scope_of<'f>(
    fn_node: Node<'_>,
    fields: &'f HashMap<String, String>,
    tps: &HashSet<String>,
    src: &[u8],
) -> CsScope<'f> {
    let mut s = CsScope {
        binds: HashMap::default(),
        fields,
        poison: HashSet::default(),
        locals: HashMap::default(),
    };
    let value = cs_is_value(fn_node);
    // A property or indexer has no `body` field: its whole node is the scope.
    let body = (!value)
        .then(|| fn_node.child_by_field_name("body"))
        .flatten()
        .unwrap_or(fn_node);
    let bind = |s: &mut CsScope, name: &str, typ: &str, scope: Node<'_>, elem: &str| {
        if name.is_empty() {
            return;
        }
        let elem_name = format!("{name}[]");
        for (k, v) in [(name, typ), (elem_name.as_str(), elem)] {
            // A lambda or a block hides the field only inside itself (#870).
            if let Some(f) = fields.get(k)
                && f != v
                // D-1150: a keyword-typed field hides no typed local or parameter.
                && !f.starts_with('*')
                && (scope.start_byte(), scope.end_byte()) == (body.start_byte(), body.end_byte())
                && !matches!(
                    scope.kind(),
                    "lambda_expression" | "anonymous_method_expression"
                )
            {
                s.poison.insert(k.to_string());
            }
            s.binds.entry(k.to_string()).or_default().push(CsBind {
                lo: scope.start_byte(),
                hi: scope.end_byte(),
                typ: v.to_string(),
            });
        }
    };
    let bind_params = |s: &mut CsScope, ps: Option<Node<'_>>, scope: Node<'_>| {
        let Some(ps) = ps else { return };
        for p in kids(ps) {
            match p.kind() {
                "parameter" => {
                    let t = p.child_by_field_name("type");
                    bind(
                        s,
                        &field_text(p, "name", src),
                        &cs_local_type(t, src),
                        scope,
                        &cs_elem_type(t, tps, src),
                    );
                }
                "implicit_parameter" => bind(s, &node_text(p, src), "", scope, ""),
                _ => {}
            }
        }
    };
    let mut loops: Vec<Loop<'_>> = Vec::new();
    let params = (!value)
        .then(|| fn_node.child_by_field_name("parameters"))
        .flatten();
    let init = (!value).then(|| cs_ctor_init(fn_node)).flatten();
    for scope in std::iter::once(body).chain(init) {
        bind_params(&mut s, params, scope);
        for p in params.into_iter().flat_map(named) {
            s.declare(field_text(p, "name", src), scope);
        }
    }
    // (node, scope, D-392: scope of the locals), popped in preorder.
    let mut stack: Vec<_> = if value {
        vec![(body, body, body)]
    } else {
        let init = init.map(|i| (i, i, i));
        init.into_iter()
            .chain(kids(body).map(|c| (c, body, body)))
            .collect()
    };
    stack.reverse();
    while let Some((n, mut scope, mut names)) = stack.pop() {
        cs_declare(&mut s, n, names, src);
        if cs_names_scope(n.kind()) {
            names = n;
        }
        match n.kind() {
            k if is_type_decl(k) => continue,
            "lambda_expression" | "anonymous_method_expression" => {
                let ps = n.child_by_field_name("parameters");
                match ps {
                    Some(ps) if ps.kind() == "implicit_parameter" => {
                        bind(&mut s, &node_text(ps, src), "", n, "");
                    }
                    _ => bind_params(&mut s, ps, n),
                }
            }
            "local_function_statement" => {
                bind_params(&mut s, n.child_by_field_name("parameters"), n);
            }
            "local_declaration_statement" => {
                if let Some(vd) = named(n).find(|vd| vd.kind() == "variable_declaration") {
                    let t = vd.child_by_field_name("type");
                    let declared = cs_local_type(t, src);
                    let elem = cs_elem_type(t, tps, src);
                    for d in named(vd) {
                        if d.kind() != "variable_declarator" {
                            continue;
                        }
                        let mut typ = declared.clone();
                        for g in kids(d) {
                            if !typ.is_empty() {
                                break;
                            }
                            if g.kind() == "object_creation_expression" {
                                typ = cs_local_type(g.child_by_field_name("type"), src);
                            } else if g.kind() == "invocation_expression" {
                                // #364: typed by the return type of the method it calls.
                                typ = cs_deferred_call(g, src);
                                break;
                            } else if let Some(segs) = cs_path(g, src).filter(|v| v.len() > 1) {
                                // D-142: `var m = T.P;` is typed by the path, once its head is
                                // known not to be a value.
                                typ = format!("@{}", segs.join("."));
                            }
                        }
                        bind(&mut s, &cs_decl_name(d, src), &typ, scope, &elem);
                    }
                }
            }
            "foreach_statement" => {
                if let Some(left) = n.child_by_field_name("left")
                    && left.kind() == "identifier"
                {
                    let typ = cs_recv_type(n.child_by_field_name("type"), src);
                    let mut source = None;
                    if typ.is_empty() {
                        source = cs_loop_source(n.child_by_field_name("right"), src);
                    }
                    match source {
                        Some((field, suffix)) => loops.push(Loop {
                            name: node_text(left, src).into_owned(),
                            field,
                            suffix,
                            n,
                        }),
                        None => bind(&mut s, &node_text(left, src), &typ, n, ""),
                    }
                }
            }
            "declaration_expression" | "declaration_pattern" => {
                if let Some(name) = n.child_by_field_name("name")
                    && name.kind() == "identifier"
                {
                    let typ = cs_recv_type(n.child_by_field_name("type"), src);
                    let name = node_text(name, src);
                    // Its scope is a branch, not all of `scope`.
                    let other = |f: &String| *f != typ && !f.starts_with('*');
                    if fields.get(name.as_ref()).is_some_and(other) {
                        s.poison.insert(name.to_string());
                    }
                    bind(&mut s, &name, &typ, scope, "");
                }
            }
            _ => {}
        }
        if matches!(
            n.kind(),
            "block"
                | "lambda_expression"
                | "anonymous_method_expression"
                | "local_function_statement"
        ) {
            scope = n;
        }
        let at = stack.len();
        stack.extend(kids(n).map(|c| (c, scope, names)));
        stack[at..].reverse();
    }
    // Hiding declarations are all known now.
    for l in &loops {
        let mut typ = fields
            .get(&format!("{}{}{{}}", l.field, l.suffix))
            .cloned()
            .unwrap_or_default();
        let start = l.n.start_byte();
        if let Some(bs) = s.binds.get(&l.field) {
            for d in bs {
                if d.lo <= start && start < d.hi {
                    typ = String::new();
                }
            }
        }
        bind(&mut s, &l.name, &typ, l.n, "");
    }
    for k in &s.poison {
        s.binds.remove(k);
    }
    // D-142: a path-typed local whose head names a value is untyped.
    let heads: HashSet<String> = s
        .binds
        .values()
        .flatten()
        .filter_map(|d| d.typ.strip_prefix('@'))
        .map(|p| cut_before(p, ".").to_string())
        .filter(|h| s.declared(h))
        .collect();
    for d in s.binds.values_mut().flatten() {
        // `x.P` with a typed `x` is kept: it is read through the type of `x` below.
        if d.typ
            .strip_prefix('@')
            .is_some_and(|p| heads.contains(cut_before(p, ".")) && p.matches('.').count() != 1)
        {
            d.typ.clear();
        }
    }
    for bs in s.binds.values_mut() {
        bs.sort_by_key(|d| d.lo);
    }
    // #364: `var v = x.M()` reads `x` as its type here: a typed value by its type, an untyped
    // Pascal-case name as a type, else nothing (upstream `receiver_call`).
    let mut calls: Vec<(String, usize, String)> = Vec::new();
    for (k, bs) in &s.binds {
        for (i, d) in bs.iter().enumerate() {
            let Some((recv, rest)) = d.typ.strip_prefix('%').and_then(|c| c.split_once('|')) else {
                continue;
            };
            if recv.is_empty() || recv == "this" {
                continue;
            }
            let t = s.type_at(recv, d.lo);
            let t = match t.strip_prefix("@^") {
                Some(p) => p.split_once('|').map_or("", |x| x.1).to_string(),
                None => t,
            };
            let typ = if !t.is_empty() && !t.starts_with(['@', '%']) && !t.contains(' ') {
                format!("%{t}|{rest}")
            } else if t.is_empty() && first_is_upper(recv) {
                continue;
            } else {
                String::new()
            };
            calls.push((k.clone(), i, typ));
        }
    }
    for (k, i, t) in calls {
        s.binds.get_mut(&k).unwrap()[i].typ = t;
    }
    // D-142: `var a = x.P;` with `x` a typed value is read as `x`'s type and its member `P`.
    let mut typed: Vec<(String, usize, String)> = Vec::new();
    for (k, bs) in &s.binds {
        for (i, d) in bs.iter().enumerate() {
            let Some((h, m)) = d.typ.strip_prefix('@').and_then(|p| p.split_once('.')) else {
                continue;
            };
            if !heads.contains(h) || m.contains('.') {
                continue;
            }
            let t = s.type_at(h, d.lo);
            // #493: a qualified declared type reads by its last name here, as before.
            let t = match t.strip_prefix("@^") {
                Some(p) => p.split_once('|').map_or("", |x| x.1).to_string(),
                None => t,
            };
            let t = if t.is_empty() || t.starts_with('@') || t.contains(' ') {
                String::new()
            } else {
                format!("{t} {m}")
            };
            typed.push((k.clone(), i, t));
        }
    }
    for (k, i, t) in typed {
        s.binds.get_mut(&k).unwrap()[i].typ = t;
    }
    s
}

/// D-392: the nodes a local declared in them does not leave. An `if` is none: `o is Action a` in
/// its condition is in scope after it.
fn cs_names_scope(kind: &str) -> bool {
    matches!(
        kind,
        "block"
            | "switch_body"
            | "switch_section"
            | "switch_expression_arm"
            | "lambda_expression"
            | "anonymous_method_expression"
            | "local_function_statement"
            | "for_statement"
            | "foreach_statement"
            | "while_statement"
            | "do_statement"
            | "using_statement"
            | "fixed_statement"
    )
}

/// D-392: keeps the names the node `n` declares in the scope `at`.
// ponytail: no range variable of a query, no `var (a, b)` pattern (the grammar reads a call).
fn cs_declare(s: &mut CsScope<'_>, n: Node<'_>, at: Node<'_>, src: &[u8]) {
    // A `case` pattern is of its section, any other local of the whole switch.
    let outer = || match at.kind() {
        "switch_section" => at.parent().unwrap_or(at),
        _ => at,
    };
    match n.kind() {
        "parameter" | "declaration_expression" | "declaration_pattern" => {
            s.declare(field_text(n, "name", src), at);
        }
        "implicit_parameter" => s.declare(node_text(n, src).into_owned(), at),
        "local_function_statement" => s.declare(field_text(n, "name", src), outer()),
        "variable_declarator" => s.declare(cs_decl_name(n, src), outer()),
        "foreach_statement" => s.declare(field_text(n, "left", src), n),
        "tuple_pattern" => {
            for i in named(n).filter(|i| i.kind() == "identifier") {
                s.declare(node_text(i, src).into_owned(), outer());
            }
        }
        _ => {}
    }
}

/// Go `csLoopSource`: the field and suffix ("", ".Keys", ".Values") of a foreach over `f`,
/// `this.f`, `f.Keys` or `f.Values`; `None` for anything else.
fn cs_loop_source(e: Option<Node<'_>>, src: &[u8]) -> Option<(String, String)> {
    let e = e?;
    if e.kind() == "identifier" {
        return Some((node_text(e, src).into_owned(), String::new()));
    }
    let inner = e.child_by_field_name("expression");
    let name = e.child_by_field_name("name");
    let (Some(inner), Some(name)) = (inner, name) else {
        return None;
    };
    if e.kind() != "member_access_expression" || name.kind() != "identifier" {
        return None;
    }
    let member = node_text(name, src);
    if matches!(inner.kind(), "this" | "this_expression") {
        return Some((member.into_owned(), String::new()));
    }
    if member == "Values" || member == "Keys" {
        // Go recurses once per `.Keys`/`.Values`; only a bare field may sit under one.
        if let Some((f, sfx)) = cs_loop_source(Some(inner), src)
            && sfx.is_empty()
        {
            return Some((f, format!(".{member}")));
        }
    }
    None
}

/// Go `csReadTypeName`: the last name of a type, generic arguments cut, and the qualifier it was
/// written with: (tail, qualified, prefix).
fn cs_read_type_name(n: Option<Node<'_>>, src: &[u8]) -> (String, bool, String) {
    let (tail, qualified, prefix, _) = cs_type_name(n, src);
    // Spaces split CsTypes and receiver codes.
    (
        tail.replace(' ', "\t"),
        qualified,
        prefix.replace(' ', "\t"),
    )
}

/// Go `csBaseName`: a base_list entry's name, read as upstream does.
fn cs_base_name(n: Option<Node<'_>>, src: &[u8]) -> String {
    cs_type_name(n, src).0
}

/// Go `csTypeName`: (tail, qualified, prefix, ok).
fn cs_type_name(n: Option<Node<'_>>, src: &[u8]) -> (String, bool, String, bool) {
    let Some(n) = n else {
        return (String::new(), false, String::new(), false);
    };
    match n.kind() {
        "identifier" | "predefined_type" => {
            return (node_text(n, src).into_owned(), false, String::new(), true);
        }
        "qualified_name" => {
            let text = node_text(n, src);
            let tail_from = after_last_dot(&text);
            let prefix = text[..text.len() - tail_from.len()].strip_suffix('.');
            let prefix = prefix.unwrap_or("");
            let tail = cut_before(tail_from, "<");
            return (tail.to_string(), true, prefix.to_string(), true);
        }
        _ => {}
    }
    for c in named(n) {
        let r = cs_type_name(Some(c), src);
        if r.3 {
            return r;
        }
    }
    (String::new(), false, String::new(), false)
}

/// A type as a receiver names it: `N.T` when written qualified, else `T`.
fn cs_type_text(n: Option<Node<'_>>, src: &[u8]) -> String {
    let (tail, q, prefix) = cs_read_type_name(n, src);
    if q && !prefix.is_empty() {
        format!("{prefix}.{tail}")
    } else {
        tail
    }
}

/// #364: `count ret` of a method, for `var v = M()`: the number of its own type parameters, and
/// its return type as a receiver names it, `#i` for its i-th type parameter, "" when it names no
/// class (a type parameter of the enclosing types). Upstream `_csharp_return_info`.
fn cs_return_info(m: Node<'_>, class_tps: &HashSet<String>, src: &[u8]) -> String {
    let tps: Vec<String> = kids(m)
        .filter(|l| l.kind() == "type_parameter_list")
        .flat_map(named)
        .filter_map(|p| named(p).find(|i| i.kind() == "identifier"))
        .map(|i| node_text(i, src).into_owned())
        .collect();
    let r = m.child_by_field_name("returns");
    let mut ret = cs_type_text(r, src);
    if let Some(i) = tps.iter().position(|t| *t == ret) {
        ret = if r.is_some_and(|r| r.kind() == "identifier") {
            format!("#{i}")
        } else {
            String::new()
        };
    } else if class_tps.contains(&ret) {
        ret.clear();
    }
    format!("{} {ret}", tps.len())
}

/// #364: `%recv|M|A,B` for `var v = recv.M<A, B>(...)`, where `recv` is "", `this` or an
/// identifier; "" for any other call. Upstream `_csharp_deferred_call`.
fn cs_deferred_call(inv: Node<'_>, src: &[u8]) -> String {
    let Some(mut f) = inv.child_by_field_name("function") else {
        return String::new();
    };
    let mut recv = String::new();
    if f.kind() == "member_access_expression" {
        let (Some(inner), Some(name)) = (
            f.child_by_field_name("expression"),
            f.child_by_field_name("name"),
        ) else {
            return String::new();
        };
        match inner.kind() {
            "this" | "this_expression" => recv = "this".to_string(),
            "identifier" => recv = node_text(inner, src).into_owned(),
            _ => return String::new(),
        }
        f = name;
    }
    let (name, args): (String, Vec<String>) = match f.kind() {
        "identifier" => (node_text(f, src).into_owned(), Vec::new()),
        "generic_name" => {
            let Some(id) = kids(f).find(|c| c.kind() == "identifier") else {
                return String::new();
            };
            let args = kids(f)
                .filter(|c| c.kind() == "type_argument_list")
                .flat_map(named)
                .map(|a| cs_type_text(Some(a), src))
                .collect();
            (node_text(id, src).into_owned(), args)
        }
        _ => return String::new(),
    };
    format!("%{recv}|{name}|{}", args.join(","))
}

/// Go `csRecvType`: the type `t` names when a receiver of it can own a method: Pascal case.
/// #493: the type of a parameter or local: a qualified name `Outer.Inner` (or `Ns.T`) as
/// `@^Outer.Inner|T`, which binds by its path when that ends on a nested type (told from its
/// namesakes) and else as `T`, the [`cs_recv_type`] it had before; any other type as that.
fn cs_local_type(t: Option<Node<'_>>, src: &[u8]) -> String {
    // #998: a keyword type is `*string`, `int?` is `*int`.
    let inner = match t {
        Some(n) if n.kind() == "nullable_type" => n.child_by_field_name("type"),
        t => t,
    };
    if let Some(p) = inner.filter(|t| t.kind() == "predefined_type") {
        return format!("*{}", node_text(p, src));
    }
    fn segs(n: Node<'_>, src: &[u8]) -> Option<Vec<String>> {
        match n.kind() {
            "identifier" => Some(vec![node_text(n, src).into_owned()]),
            "qualified_name" => {
                let mut v = segs(n.child_by_field_name("qualifier")?, src)?;
                v.extend(segs(n.child_by_field_name("name")?, src)?);
                Some(v)
            }
            _ => None,
        }
    }
    let old = cs_recv_type(t, src);
    match t
        .filter(|t| t.kind() == "qualified_name")
        .and_then(|t| segs(t, src))
    {
        Some(v) => format!("@^{}|{old}", v.join(".")),
        None => old,
    }
}

fn cs_recv_type(t: Option<Node<'_>>, src: &[u8]) -> String {
    let (tail, _, _) = cs_read_type_name(t, src);
    if !first_is_upper(&tail) {
        return String::new();
    }
    tail
}

/// Go `csLists`.
fn cs_list(n: &str) -> bool {
    matches!(n, "List" | "IList" | "IReadOnlyList")
}

/// Go `csNameKinds`.
fn cs_name_kind(k: &str) -> bool {
    matches!(k, "identifier" | "qualified_name" | "generic_name")
}

/// Go `csSeqs`.
fn cs_seq(n: &str) -> bool {
    matches!(
        n,
        "List"
            | "IList"
            | "IReadOnlyList"
            | "IEnumerable"
            | "ICollection"
            | "IReadOnlyCollection"
            | "HashSet"
            | "ISet"
            | "SortedSet"
            | "Queue"
            | "Stack"
            | "LinkedList"
    )
}

/// Go `csDicts`.
fn cs_dict(n: &str) -> bool {
    matches!(
        n,
        "Dictionary"
            | "IDictionary"
            | "IReadOnlyDictionary"
            | "SortedDictionary"
            | "SortedList"
            | "ConcurrentDictionary"
    )
}

/// Go `csElemType`: the element type of an array or list type `t`.
fn cs_elem_type(t: Option<Node<'_>>, tps: &HashSet<String>, src: &[u8]) -> String {
    let Some(t) = t else {
        return String::new();
    };
    let mut elem = None;
    match t.kind() {
        "array_type" => elem = t.child_by_field_name("type"),
        "generic_name" => {
            let args = cs_type_arg_list(t);
            if cs_list(&cs_type_tail(Some(t), src)) && args.len() == 1 {
                elem = Some(args[0]);
            }
        }
        _ => {}
    }
    let Some(elem) = elem else {
        return String::new();
    };
    if !cs_name_kind(elem.kind()) {
        return String::new();
    }
    let name = cs_recv_type(Some(elem), src);
    if !cs_list(&name) && !tps.contains(&name) {
        return name;
    }
    String::new()
}

/// Go `csLoopElems`: maps what a foreach over a field of type `t` iterates ("" for the field,
/// ".Keys", ".Values" for a dictionary's) to the element type.
fn cs_loop_elems(
    t: Option<Node<'_>>,
    tps: &HashSet<String>,
    src: &[u8],
) -> HashMap<&'static str, String> {
    let mut args: Vec<Option<Node<'_>>> = Vec::new();
    let mut suffixes: &[&'static str] = &[];
    if let Some(t) = t {
        match t.kind() {
            "array_type" => {
                args = vec![t.child_by_field_name("type")];
                suffixes = &[""];
            }
            "generic_name" => {
                args = cs_type_arg_list(t).into_iter().map(Some).collect();
                let tail = cs_type_tail(Some(t), src);
                if cs_seq(&tail) && args.len() == 1 {
                    suffixes = &[""];
                } else if cs_dict(&tail) && args.len() == 2 {
                    suffixes = &[".Keys", ".Values"];
                }
            }
            _ => {}
        }
    }
    let mut out = HashMap::default();
    for (i, sfx) in suffixes.iter().enumerate() {
        if let Some(a) = args[i]
            && cs_name_kind(a.kind())
        {
            let name = cs_recv_type(Some(a), src);
            if !name.is_empty() && !tps.contains(&name) && !cs_seq(&name) && !cs_dict(&name) {
                out.insert(*sfx, name);
            }
        }
    }
    out
}

/// Go `csTypeTail`.
fn cs_type_tail(t: Option<Node<'_>>, src: &[u8]) -> String {
    cs_read_type_name(t, src).0
}

/// Go `csTypeArgList`: the type arguments of the generic_name `t`.
fn cs_type_arg_list(t: Node<'_>) -> Vec<Node<'_>> {
    let mut out = Vec::new();
    for args in named(t) {
        if args.kind() == "type_argument_list" {
            out.extend(named(args));
        }
    }
    out
}

/// Go `csBuiltins`: upstream's builtin globals; `new X()` of one is no call.
fn cs_builtin(n: &str) -> bool {
    matches!(
        n,
        "String"
            | "Number"
            | "Boolean"
            | "Object"
            | "Array"
            | "Symbol"
            | "BigInt"
            | "Date"
            | "RegExp"
            | "Error"
            | "TypeError"
            | "RangeError"
            | "SyntaxError"
            | "ReferenceError"
            | "EvalError"
            | "URIError"
            | "Promise"
            | "Map"
            | "Set"
            | "WeakMap"
            | "WeakSet"
            | "JSON"
            | "Math"
            | "Reflect"
            | "Proxy"
            | "Intl"
            | "parseInt"
            | "parseFloat"
            | "isNaN"
            | "isFinite"
            | "encodeURIComponent"
            | "decodeURIComponent"
            | "encodeURI"
            | "decodeURI"
            | "URL"
            | "URLSearchParams"
            | "FormData"
            | "Blob"
            | "File"
            | "Headers"
            | "Request"
            | "Response"
            | "AbortController"
            | "AbortSignal"
            | "TextEncoder"
            | "TextDecoder"
            | "console"
            | "str"
            | "int"
            | "float"
            | "bool"
            | "list"
            | "dict"
            | "set"
            | "tuple"
            | "bytes"
            | "len"
            | "range"
            | "enumerate"
            | "zip"
            | "map"
            | "filter"
            | "sum"
            | "min"
            | "max"
            | "print"
            | "open"
            | "isinstance"
            | "type"
            | "super"
            | "sorted"
            | "reversed"
            | "any"
            | "all"
            | "abs"
            | "round"
            | "next"
            | "iter"
            | "hash"
            | "id"
            | "repr"
            | "callable"
            | "getattr"
            | "setattr"
            | "hasattr"
            | "delattr"
            | "vars"
            | "dir"
            | "Int"
            | "Int8"
            | "Int16"
            | "Int32"
            | "Int64"
            | "UInt"
            | "UInt8"
            | "UInt16"
            | "UInt32"
            | "UInt64"
            | "Double"
            | "Float"
            | "Bool"
            | "Character"
            | "Sendable"
            | "Codable"
            | "Decodable"
            | "Encodable"
            | "Equatable"
            | "Hashable"
            | "Identifiable"
            | "Comparable"
            | "CaseIterable"
            | "RawRepresentable"
            | "CustomStringConvertible"
            | "CustomDebugStringConvertible"
            | "AnyObject"
            | "LocalizedError"
            | "Data"
            | "UUID"
            | "Decimal"
            | "Calendar"
            | "Locale"
            | "TimeZone"
            | "Bundle"
            | "IndexPath"
            | "IndexSet"
            | "NotificationCenter"
            | "UserDefaults"
            | "FileManager"
            | "URLSession"
            | "URLRequest"
            | "URLComponents"
            | "JSONDecoder"
            | "JSONEncoder"
            | "DateFormatter"
            | "NumberFormatter"
            | "ISO8601DateFormatter"
            | "NSObject"
            | "NSString"
            | "NSError"
            | "NSLock"
            | "NSAttributedString"
            | "DispatchQueue"
            | "DispatchGroup"
            | "OperationQueue"
            | "RunLoop"
            | "View"
            | "Color"
            | "Font"
    )
}

/// Go `csInterfaceNames`: the interfaces declared anywhere in the file, so a base can be
/// classified as implements rather than inherits.
fn cs_interface_names(root: Node<'_>, src: &[u8]) -> HashSet<String> {
    let mask = *INTERFACE_KINDS
        .get()
        .expect("kinds::register_kinds not called before extract_csharp");
    let mut names = HashSet::default();
    walk_kinds(Some(root), mask, |nv| {
        let name = field_text(nv, "name", src);
        if !name.is_empty() {
            names.insert(name);
        }
        true
    });
    names
}

/// Go `csBases`: records the entries of a type's base_list. C# does not distinguish a base class
/// from an implemented interface syntactically, so a base is an implements target when it is an
/// interface declared in this file or follows the IPascalCase convention, and an inherits target
/// otherwise. Every base of an interface is interface inheritance.
fn cs_bases(
    b: &mut Builder,
    type_id: &str,
    n: Node<'_>,
    src: &[u8],
    ifaces: &HashSet<String>,
    skip: &HashSet<String>,
) {
    let is_interface = n.kind() == "interface_declaration";
    for c in cs_base_types(n) {
        let base = cs_base_name(Some(c), src);
        let mut relation = "inherits";
        if !is_interface && cs_is_interface_name(&base, ifaces) {
            relation = "implements";
        }
        match c.kind() {
            "identifier" | "generic_name" | "qualified_name" => {
                if skip.contains(&base) {
                    continue;
                }
                b.ref_q(type_id, &base, relation, &cs_qual(c, src), line(n));
                let last = c.child_by_field_name("name").unwrap_or(c);
                if last.kind() == "generic_name" {
                    cs_type_args(b, type_id, last, skip, src);
                }
            }
            _ => b.type_ref(type_id, &base, relation, line(n)),
        }
    }
}

/// Go `csBaseTypes`: the base_list entries of `n` upstream reads.
fn cs_base_types(n: Node<'_>) -> Vec<Node<'_>> {
    let mut out = Vec::new();
    for bl in kids(n) {
        if bl.kind() != "base_list" {
            continue;
        }
        // Constructor args; upstream skips `B(x)` record bases.
        out.extend(named(bl).filter(|c| {
            c.kind() != "argument_list" && c.kind() != "primary_constructor_base_type"
        }));
    }
    out
}

/// Go `csIsInterfaceName`: whether `base` names an interface: declared as one in this file, or
/// named IPascalCase by convention.
fn cs_is_interface_name(base: &str, ifaces: &HashSet<String>) -> bool {
    if ifaces.contains(base) {
        return true;
    }
    let mut r = base.chars();
    r.next() == Some('I') && r.next().is_some_and(is_upper)
}

/// Go `csTypeParams`: `skip` plus the type parameters `n` declares.
fn cs_type_params(n: Node<'_>, skip: &HashSet<String>, src: &[u8]) -> HashSet<String> {
    list_type_params(n, "type_parameter_list", skip, src)
}

/// Go `listTypeParams` (`csharp.go:1031`): `skip` plus the names in the `list_kind` child of `n`.
fn list_type_params(
    n: Node<'_>,
    list_kind: &str,
    skip: &HashSet<String>,
    src: &[u8],
) -> HashSet<String> {
    let mut out = skip.clone();
    for list in kids(n) {
        if list.kind() != list_kind {
            continue;
        }
        for p in named(list) {
            if let Some(id) = named(p).find(|id| id.kind() == "identifier") {
                out.insert(node_text(id, src).into_owned());
            }
        }
    }
    out
}

/// Go `csNestedTypes`: adds the names of the types nested in `n` to `out`. They have no node, so
/// a ref to one must not bind to a namesake elsewhere.
fn cs_nested_types(n: Node<'_>, src: &[u8], out: &mut HashSet<String>) {
    let Some(body) = n.child_by_field_name("body") else {
        return;
    };
    for c in named(body) {
        if is_type_decl(c.kind()) {
            out.insert(field_text(c, "name", src));
            cs_nested_types(c, src, out);
        }
    }
}

/// Go `csRef`.
fn cs_ref(b: &mut Builder, id: &str, name: &str, qual: &str, skip: &HashSet<String>, loc: Loc) {
    if !skip.contains(name) {
        b.ref_q(id, name, "references", qual, loc);
    }
}

/// D-393: the `TypeRef::qual` of the type name `t`; `X::` of an `X::T`.
fn cs_qual(t: Node<'_>, src: &[u8]) -> String {
    let mut q = field_text(t, "qualifier", src);
    if t.kind() == "alias_qualified_name" {
        q = format!("{}::", field_text(t, "alias", src));
    }
    let name = t.child_by_field_name("name").unwrap_or(t);
    let args = cs_type_arg_list(name);
    let n = args.iter().filter(|a| a.kind() != "comment").count();
    if n > 0 {
        q.push_str(&format!("`{n}"));
    }
    q
}

/// The text after the last dot that is in no type argument list (`A.B<C.D>` gives `B<C.D>`).
/// Go cuts at the last dot of all (#856).
fn after_last_dot(text: &str) -> &str {
    let b = text.as_bytes();
    let (mut depth, mut from, mut i) = (0usize, 0, 0);
    while i < b.len() {
        match (b[i], b.get(i + 1)) {
            // What a comment holds is not counted.
            (b'/', Some(b'*')) => {
                i += text[i + 2..].find("*/").map_or(b.len(), |n| n + 3);
            }
            (b'/', Some(b'/')) => i += text[i..].find('\n').unwrap_or(b.len()),
            (b'<', _) => depth += 1,
            (b'>', _) => depth = depth.saturating_sub(1),
            (b'.', _) if depth == 0 => from = i + 1,
            _ => {}
        }
        i += 1;
    }
    &text[from..]
}

/// Go `csTypeRefs`: a reference from `id` to each type `t` names, generic arguments included.
/// Keyword types and names in `skip` give nothing; a qualified name keeps its last segment.
fn cs_type_refs(
    b: &mut Builder,
    id: &str,
    t: Option<Node<'_>>,
    skip: &HashSet<String>,
    src: &[u8],
) {
    let Some(t) = t else { return };
    match t.kind() {
        "predefined_type" => {}
        "identifier" => cs_ref(b, id, &node_text(t, src), "", skip, line(t)),
        "qualified_name" => {
            // The last name from the tree: the text of each level of `A.B<A.B<..>>` is not read.
            let Some(last) = t.child_by_field_name("name") else {
                return;
            };
            let ident = named(last).find(|c| c.kind() == "identifier");
            let name = node_text(ident.unwrap_or(last), src);
            cs_ref(b, id, &name, &cs_qual(t, src), skip, line(t));
            // #856: the last name's type arguments are types too.
            if last.kind() == "generic_name" {
                cs_type_args(b, id, last, skip, src);
            }
        }
        "generic_name" => {
            if let Some(c) = named(t).find(|c| matches!(c.kind(), "identifier" | "qualified_name"))
            {
                let text = node_text(c, src);
                cs_ref(
                    b,
                    id,
                    after_last_dot(&text),
                    &cs_qual(t, src),
                    skip,
                    line(c),
                );
            }
            cs_type_args(b, id, t, skip, src);
        }
        "tuple_type" => {
            for el in named(t) {
                if el.kind() == "tuple_element" {
                    cs_type_refs(b, id, el.child_by_field_name("type"), skip, src);
                }
            }
        }
        "alias_qualified_name" => {
            cs_type_refs(b, id, t.child_by_field_name("alias"), skip, src);
            let at = b.res.type_refs.len();
            cs_type_refs(b, id, t.child_by_field_name("name"), skip, src);
            // The name comes before its type arguments; one in `skip` has no reference.
            let name = field_text(t, "name", src);
            let name = gostd::strings::trim_space(cut_before(&name, "<"));
            if let Some(r) = (b.res.type_refs.get_mut(at)).filter(|r| r.name == name) {
                r.qual = cs_qual(t, src).into();
            }
        }
        _ => {
            for c in named(t) {
                cs_type_refs(b, id, Some(c), skip, src);
            }
        }
    }
}

/// Go `csTypeArgs`: the types in the type_argument_list of the generic_name `t`.
fn cs_type_args(b: &mut Builder, id: &str, t: Node<'_>, skip: &HashSet<String>, src: &[u8]) {
    for args in named(t) {
        if args.kind() == "type_argument_list" {
            for a in named(args) {
                cs_type_refs(b, id, Some(a), skip, src);
            }
        }
    }
}

/// D-102: the name of the type an extension method `m` extends: the type of its first parameter
/// when that has `this` (a type parameter extends nothing nameable).
fn cs_this_type(m: Node<'_>, tps: &HashSet<String>, src: &[u8]) -> Option<String> {
    let p = named(m.child_by_field_name("parameters")?).find(|p| p.kind() == "parameter")?;
    if !kids(p).any(|k| node_text(k, src) == "this") {
        return None;
    }
    let t = p.child_by_field_name("type")?;
    let (tail, _, _) = cs_read_type_name(Some(t), src);
    if tail.is_empty() {
        return None;
    }
    // #998: `this T`, of any receiver, is `*`.
    if tps.contains(&tail) {
        return Some("*".to_string());
    }
    let array = if t.kind() == "array_type" { "[]" } else { "" };
    Some(format!("{tail}{array}"))
}

/// D-102: the argument counts `x.M(rest)` of the extension method `m` accepts, as (fewest, most;
/// `-` for `params`): upstream's `min_arity` and `arity - 1`.
fn cs_ext_shape(m: Node<'_>, src: &[u8]) -> (usize, String) {
    let (required, arity, variadic) = cs_shape(m.child_by_field_name("parameters"), src);
    let max = if variadic {
        "-".to_string()
    } else {
        arity.saturating_sub(1).to_string()
    };
    (required.saturating_sub(1), max)
}

/// D-127: (required parameters, parameters, has `params`) of the parameter_list `ps`: upstream's
/// `min_arity`, `arity` and `variadic`.
fn cs_shape(ps: Option<Node<'_>>, src: &[u8]) -> (usize, usize, bool) {
    let Some(ps) = ps else {
        return (0, 0, false);
    };
    let (mut arity, mut required, mut variadic) = (0usize, 0usize, false);
    for p in kids(ps) {
        if p.kind() == "params" {
            variadic = true;
        } else if p.kind() == "parameter" {
            arity += 1;
            if kids(p).any(|k| k.kind() == "params" || node_text(k, src) == "params") {
                variadic = true;
            } else if !kids(p).any(|k| k.kind() == "=") {
                required += 1;
            }
        }
    }
    (required, arity, variadic)
}

/// D-127: whether the declaration `m` has the modifier `static`.
fn cs_static(m: Node<'_>, src: &[u8]) -> bool {
    kids(m).any(|k| k.kind() == "modifier" && node_text(k, src) == "static")
}

/// D-127: the number of arguments of the call or creation `c`.
fn cs_argc(c: Node<'_>) -> usize {
    c.child_by_field_name("arguments")
        .or_else(|| kids(c).find(|k| k.kind() == "argument_list"))
        .map_or(0, |a| named(a).filter(|k| k.kind() == "argument").count())
}

/// Go `csParams`: the type of each parameter of the parameter_list `ps`.
fn cs_params(b: &mut Builder, id: &str, ps: Node<'_>, skip: &HashSet<String>, src: &[u8]) {
    for p in named(ps) {
        if p.kind() == "parameter" {
            cs_type_refs(b, id, p.child_by_field_name("type"), skip, src);
        }
    }
    // The grammar gives the type of `params T[] xs` to the list itself, beside its parameter.
    let mut cur = ps.walk();
    for t in ps.children_by_field_name("type", &mut cur) {
        cs_type_refs(b, id, Some(t), skip, src);
    }
}

/// Go `csSignature`: the parameter and return types and the attributes of method `m`. Upstream
/// reads attributes from methods only.
fn cs_signature(b: &mut Builder, id: &str, m: Node<'_>, skip: &HashSet<String>, src: &[u8]) {
    let skip = cs_type_params(m, skip, src);
    if let Some(ps) = m.child_by_field_name("parameters") {
        cs_params(b, id, ps, &skip, src);
    }
    cs_type_refs(b, id, m.child_by_field_name("returns"), &skip, src);
    let before = b.res.type_refs.len();
    for al in named(m) {
        if al.kind() != "attribute_list" {
            continue;
        }
        for a in named(al) {
            if a.kind() == "attribute"
                && let Some(nm) = a.child_by_field_name("name")
            {
                let text = node_text(nm, src);
                cs_ref(
                    b,
                    id,
                    after_last_dot(&text),
                    &cs_qual(nm, src),
                    &skip,
                    line(a),
                );
            }
        }
    }
    for r in &mut b.res.type_refs[before..] {
        r.context = "attribute".into();
    }
}

/// A conditional-compilation branch (`#if`, `#elif` or `#else`) and what follows its directive.
struct PpBranch {
    items: Vec<PpItem>,
}

/// A line of the file, or a nested `#if` group.
enum PpItem {
    Line(usize),
    Group(Vec<PpBranch>),
}

/// #674: the bytes of each outermost `#if` group of `src`.
fn cs_if_groups(src: &[u8]) -> Vec<std::ops::Range<usize>> {
    let (mut out, mut depth, mut start, mut at) = (Vec::new(), 0usize, 0, 0);
    // A line in a comment or a string is no directive.
    let (_, dirs) = cs_mask(src);
    for (l, dir) in src.split_inclusive(|c| *c == b'\n').zip(dirs) {
        let word = l.trim_ascii_start().strip_prefix(b"#").filter(|_| dir);
        let word = word.map_or(&b""[..], <[u8]>::trim_ascii_start);
        if word.starts_with(b"if") {
            if depth == 0 {
                start = at;
            }
            depth += 1;
        } else if word.starts_with(b"endif") && depth > 0 {
            depth -= 1;
            if depth == 0 {
                out.push(start..at);
            }
        }
        at += l.len();
    }
    out
}

/// The depth down to which a `#if` in a `#if` is a group: one further down is part of the branch
/// around it. `pp_settle` reads the text of a branch once per group around it.
const PP_DEPTH: usize = 32;

/// D-095: a copy of `src` with every preprocessor line blanked, and each later `#elif`/`#else`
/// branch too when its braces or parentheses do not balance or it re-declares a member (name and
/// arity) of a kept branch: tree-sitter reads both sides of `#if A {` / `#else {` as one stream
/// and the class closes early. `None` when `src` has no directive. Bytes keep their offsets.
///
/// ponytail: members are found textually (`name(` after a type word), not parsed.
fn cs_blank_directives(src: &[u8]) -> Option<Vec<u8>> {
    let (masked, dirs) = cs_mask(src);
    if !dirs.iter().any(|d| *d) {
        return None;
    }
    let mut lines: Vec<(usize, usize)> = Vec::with_capacity(dirs.len());
    let mut start = 0;
    for (i, c) in src.iter().enumerate() {
        if *c == b'\n' {
            lines.push((start, i));
            start = i + 1;
        }
    }
    lines.push((start, src.len()));
    // Group the lines by their directives.
    let mut root: Vec<PpItem> = Vec::new();
    let mut stack: Vec<Vec<PpBranch>> = Vec::new();
    // The open groups inside a group at `PP_DEPTH`.
    let mut deeper = 0usize;
    fn push(stack: &mut [Vec<PpBranch>], root: &mut Vec<PpItem>, item: PpItem) {
        match stack.last_mut().and_then(|g| g.last_mut()) {
            Some(b) => b.items.push(item),
            None => root.push(item),
        }
    }
    for (i, (s, e)) in lines.iter().enumerate() {
        if !dirs[i] {
            push(&mut stack, &mut root, PpItem::Line(i));
            continue;
        }
        let text = &src[*s..*e];
        let word: Vec<u8> = text
            .iter()
            .skip_while(|c| **c != b'#')
            .skip(1)
            .skip_while(|c| c.is_ascii_whitespace())
            .take_while(|c| c.is_ascii_alphabetic())
            .copied()
            .collect();
        match word.as_slice() {
            b"if" if stack.len() == PP_DEPTH => deeper += 1,
            b"elif" | b"else" if deeper > 0 => {}
            b"endif" if deeper > 0 => deeper -= 1,
            b"if" => stack.push(vec![PpBranch { items: Vec::new() }]),
            b"elif" | b"else" => {
                if let Some(g) = stack.last_mut() {
                    g.push(PpBranch { items: Vec::new() });
                }
            }
            b"endif" => {
                if let Some(g) = stack.pop() {
                    push(&mut stack, &mut root, PpItem::Group(g));
                }
            }
            _ => {}
        }
    }
    while let Some(g) = stack.pop() {
        push(&mut stack, &mut root, PpItem::Group(g));
    }
    let mut blank = dirs;
    pp_settle(&root, &lines, &masked, &mut blank);
    let mut out = src.to_vec();
    for (i, (s, e)) in lines.iter().enumerate() {
        if blank[i] {
            for c in &mut out[*s..*e] {
                if *c != b'\r' {
                    *c = b' ';
                }
            }
        }
    }
    Some(out)
}

/// Decides each group of `items`, nested groups first.
fn pp_settle(items: &[PpItem], lines: &[(usize, usize)], masked: &[u8], blank: &mut [bool]) {
    for it in items {
        let PpItem::Group(g) = it else { continue };
        for b in g {
            pp_settle(&b.items, lines, masked, blank);
        }
        let mut kept: HashSet<(Vec<u8>, i32)> = HashSet::default();
        for (n, b) in g.iter().enumerate() {
            let mut text = Vec::new();
            pp_text(&b.items, lines, masked, blank, &mut text);
            let sigs = cs_member_sigs(&text);
            let balanced = [(b'{', b'}'), (b'(', b')')].iter().all(|(o, c)| {
                text.iter().filter(|x| *x == o).count() == text.iter().filter(|x| *x == c).count()
            });
            if n > 0 && (!balanced || sigs.iter().any(|s| kept.contains(s))) {
                pp_blank(&b.items, blank);
            } else {
                kept.extend(sigs);
            }
        }
    }
}

/// The masked text of the lines of `items` not blanked.
fn pp_text(
    items: &[PpItem],
    lines: &[(usize, usize)],
    masked: &[u8],
    blank: &[bool],
    out: &mut Vec<u8>,
) {
    for it in items {
        match it {
            PpItem::Line(i) if !blank[*i] => {
                out.extend_from_slice(&masked[lines[*i].0..lines[*i].1]);
                out.push(b'\n');
            }
            PpItem::Line(_) => {}
            PpItem::Group(g) => {
                for b in g {
                    pp_text(&b.items, lines, masked, blank, out);
                }
            }
        }
    }
}

/// Blanks every line of `items`.
fn pp_blank(items: &[PpItem], blank: &mut [bool]) {
    for it in items {
        match it {
            PpItem::Line(i) => blank[*i] = true,
            PpItem::Group(g) => {
                for b in g {
                    pp_blank(&b.items, blank);
                }
            }
        }
    }
}

/// The (name, arity) of each member declared at brace depth 0 of `text`: `name(` or
/// `name<..>(` after a type word or `> ] ?` (arity -1 for `name {` and `name =>`).
fn cs_member_sigs(text: &[u8]) -> Vec<(Vec<u8>, i32)> {
    const KW: &[&[u8]] = &[
        b"if",
        b"while",
        b"for",
        b"foreach",
        b"switch",
        b"catch",
        b"using",
        b"lock",
        b"fixed",
        b"typeof",
        b"sizeof",
        b"nameof",
        b"default",
        b"checked",
        b"unchecked",
        b"return",
        b"new",
        b"await",
        b"throw",
        b"else",
        b"case",
        b"in",
        b"is",
        b"as",
        b"yield",
        b"when",
        b"out",
        b"ref",
        b"base",
        b"this",
    ];
    let word = |c: &u8| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'@';
    let ends = cs_ends(text);
    let mut sigs = Vec::new();
    let (mut depth, mut p) = (0i32, 0);
    while p < text.len() {
        let c = text[p];
        if !word(&c) {
            match c {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            p += 1;
            continue;
        }
        let start = p;
        while p < text.len() && word(&text[p]) {
            p += 1;
        }
        let name = &text[start..p];
        if depth != 0 || KW.contains(&name) {
            continue;
        }
        let before = text[..start].trim_ascii_end();
        let Some(last) = before.last() else { continue };
        let decl = if word(last) {
            let ws = before.iter().rposition(|c| !word(c)).map_or(0, |i| i + 1);
            !KW.contains(&&before[ws..])
        } else {
            matches!(*last, b'>' | b']' | b'?')
        };
        if !decl {
            continue;
        }
        let mut q = p;
        while text.get(q).is_some_and(u8::is_ascii_whitespace) {
            q += 1;
        }
        if text.get(q) == Some(&b'<') {
            q = ends[q];
            if q == 0 {
                continue;
            }
            while text.get(q).is_some_and(u8::is_ascii_whitespace) {
                q += 1;
            }
        }
        match text.get(q) {
            Some(b'{') => sigs.push((name.to_vec(), -1)),
            Some(b'=') if text.get(q + 1) == Some(&b'>') => sigs.push((name.to_vec(), -1)),
            Some(b'(') => {
                let first = text[q + 1..].iter().find(|c| !c.is_ascii_whitespace());
                let empty = first.is_none_or(|c| *c == b')');
                sigs.push((name.to_vec(), if empty { 0 } else { ends[q] as i32 + 1 }));
            }
            _ => {}
        }
    }
    sigs
}

/// For each `<` of `text` the index after the `>` that closes it, 0 when a bracket or `;` comes
/// first; for each `(` the number of commas at its level before the `)` that ends the list. In one
/// pass from the end: a pass for each bracket is quadratic in a run of unclosed ones.
fn cs_ends(text: &[u8]) -> Vec<usize> {
    let mut ends = vec![0; text.len()];
    // The `>` that no `<` has taken yet.
    let mut angles = Vec::new();
    // The commas from here to the end of the list around, then those of the lists around that.
    let (mut commas, mut outer) = (0, Vec::new());
    for (i, c) in text.iter().enumerate().rev() {
        match c {
            b'>' => angles.push(i + 1),
            b'<' => ends[i] = angles.pop().unwrap_or(0),
            b'(' | b')' | b'{' | b'}' | b';' => angles.clear(),
            _ => {}
        }
        match c {
            b'(' | b'[' | b'{' | b'<' => {
                if *c == b'(' {
                    ends[i] = commas;
                }
                commas = outer.pop().unwrap_or(0);
            }
            b')' => outer.push(std::mem::take(&mut commas)),
            // One with no open bracket in the list does not end it.
            b']' | b'}' | b'>' => outer.push(commas),
            b',' => commas += 1,
            _ => {}
        }
    }
    ends
}

/// A copy of `src` with comments, strings and character literals blanked (newlines kept), and
/// whether each line is a preprocessor directive (`#` first on a line, outside any of those).
fn cs_mask(src: &[u8]) -> (Vec<u8>, Vec<bool>) {
    enum St {
        Code,
        Block,
        Verbatim,
        Raw(usize),
    }
    let mut m = src.to_vec();
    let mut dirs = vec![false];
    let mut st = St::Code;
    let mut bol = true;
    let (mut i, n) = (0, src.len());
    let blank = |m: &mut [u8], k: usize| {
        if m[k] != b'\n' && m[k] != b'\r' {
            m[k] = b' ';
        }
    };
    let quotes = |i: usize| src[i..].iter().take_while(|c| **c == b'"').count();
    while i < n {
        let c = src[i];
        if c == b'\n' {
            bol = matches!(st, St::Code);
            dirs.push(false);
            i += 1;
            continue;
        }
        match st {
            St::Block => {
                blank(&mut m, i);
                if c == b'*' && src.get(i + 1) == Some(&b'/') {
                    blank(&mut m, i + 1);
                    i += 1;
                    st = St::Code;
                }
                i += 1;
            }
            St::Verbatim => {
                blank(&mut m, i);
                if c == b'"' {
                    if src.get(i + 1) == Some(&b'"') {
                        blank(&mut m, i + 1);
                        i += 1;
                    } else {
                        st = St::Code;
                    }
                }
                i += 1;
            }
            St::Raw(q) => {
                if c == b'"' {
                    let run = quotes(i);
                    (i..i + run).for_each(|k| blank(&mut m, k));
                    i += run;
                    if run >= q {
                        st = St::Code;
                    }
                } else {
                    blank(&mut m, i);
                    i += 1;
                }
            }
            St::Code => {
                if bol && c.is_ascii_whitespace() {
                    i += 1;
                    continue;
                }
                if bol && c == b'#' {
                    if let Some(d) = dirs.last_mut() {
                        *d = true;
                    }
                    while i < n && src[i] != b'\n' {
                        blank(&mut m, i);
                        i += 1;
                    }
                    continue;
                }
                bol = false;
                match c {
                    b'/' if src.get(i + 1) == Some(&b'/') => {
                        while i < n && src[i] != b'\n' {
                            blank(&mut m, i);
                            i += 1;
                        }
                    }
                    b'/' if src.get(i + 1) == Some(&b'*') => {
                        blank(&mut m, i);
                        blank(&mut m, i + 1);
                        i += 2;
                        st = St::Block;
                    }
                    b'"' | b'\'' => {
                        let run = if c == b'"' { quotes(i) } else { 1 };
                        let verbatim = c == b'"'
                            && i > 0
                            && (src[i - 1] == b'@'
                                || i > 1 && src[i - 1] == b'$' && src[i - 2] == b'@');
                        if run >= 3 {
                            (i..i + run).for_each(|k| blank(&mut m, k));
                            i += run;
                            st = St::Raw(run);
                        } else if verbatim {
                            blank(&mut m, i);
                            i += 1;
                            st = St::Verbatim;
                        } else {
                            blank(&mut m, i);
                            i += 1;
                            while i < n && src[i] != b'\n' {
                                let e = src[i];
                                blank(&mut m, i);
                                i += 1;
                                if e == b'\\' && i < n && src[i] != b'\n' {
                                    blank(&mut m, i);
                                    i += 1;
                                } else if e == c {
                                    break;
                                }
                            }
                        }
                    }
                    _ => i += 1,
                }
            }
        }
    }
    (m, dirs)
}

/// Upstream 0.9.133 `_csharp_initializer_values` (#6262, #870): each `= value` of the field, event
/// or property declaration `m`. A property's `=> value` runs on every read: it is a body.
fn cs_init_values(m: Node<'_>) -> Vec<Node<'_>> {
    match m.kind() {
        "property_declaration" => m
            .child_by_field_name("value")
            .filter(|v| v.kind() != "arrow_expression_clause")
            .into_iter()
            .collect(),
        "field_declaration" | "event_field_declaration" => named(m)
            .filter(|v| v.kind() == "variable_declaration")
            .flat_map(named)
            .filter(|d| d.kind() == "variable_declarator")
            .filter_map(|d| {
                kids(d)
                    .skip_while(|k| k.kind() != "=")
                    .find(|k| k.is_named() && k.kind() != "comment")
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Whether the calls of `n` are those of an initializer value, not of a declaration's body.
fn cs_is_value(n: Node<'_>) -> bool {
    !n.kind().ends_with("_declaration") && n.kind() != "local_function_statement"
}

#[cfg(test)]
#[path = "tests/csharp.rs"]
mod csharp_tests;

#[cfg(test)]
#[path = "tests/csharp_calls.rs"]
mod csharp_calls_tests;

#[cfg(test)]
#[path = "tests/upstream_csharp_calls.rs"]
mod upstream_csharp_calls_tests;

#[cfg(test)]
#[path = "tests/upstream_csharp_types.rs"]
mod upstream_csharp_types_tests;

#[cfg(test)]
#[path = "tests/upstream_csharp_members.rs"]
mod upstream_csharp_members_tests;

#[cfg(test)]
#[path = "tests/upstream_csharp_extension.rs"]
mod upstream_csharp_extension_tests;

#[cfg(test)]
#[path = "tests/csharp_preproc_bodies.rs"]
mod csharp_preproc_bodies_tests;

#[cfg(test)]
#[path = "tests/csharp_ext_methods.rs"]
mod csharp_ext_methods_tests;

#[cfg(test)]
#[path = "tests/csharp_bare_calls.rs"]
mod csharp_bare_calls_tests;
#[cfg(test)]
#[path = "tests/csharp_initializers.rs"]
mod csharp_initializers_tests;

#[cfg(test)]
#[path = "tests/csharp_names.rs"]
mod csharp_names_tests;

#[cfg(test)]
#[path = "tests/csharp_overloads.rs"]
mod csharp_overloads_tests;

#[cfg(test)]
#[path = "tests/csharp_qualified_recv.rs"]
mod csharp_qualified_recv_tests;

/// The `: this(..)` or `: base(..)` of the constructor `m`.
fn cs_ctor_init(m: Node<'_>) -> Option<Node<'_>> {
    kids(m).find(|k| k.kind() == "constructor_initializer")
}

/// The nodes holding the calls of a method, property or indexer: its `body`, or else its accessor
/// lists and expression bodies.
fn cs_bodies<'t>(fn_node: Node<'t>) -> Vec<Node<'t>> {
    if cs_is_value(fn_node) {
        return vec![fn_node];
    }
    // #930: the arguments of `: this(..)` and `: base(..)`.
    let init = cs_ctor_init(fn_node).into_iter().flat_map(kids);
    let init = init.filter(|k| k.kind() == "argument_list");
    match fn_node.child_by_field_name("body") {
        Some(body) => init.chain([body]).collect(),
        None => kids(fn_node)
            .filter(|k| matches!(k.kind(), "accessor_list" | "arrow_expression_clause"))
            .collect(),
    }
}

/// D-181 (upstream `extract.py:1377-1396`): the namespace of a `using` directive, read from its
/// text: after `global`, `static`, or the `=` of an alias. Before it, its kind: `+` a namespace,
/// `=` an alias, `s` a `using static`.
fn cs_using_target(text: &str) -> (char, String) {
    let mut text = trim_space(text).trim_end_matches(';');
    if let Some(r) = text.strip_prefix("global ") {
        text = trim_space(r);
    }
    let Some(body) = text.strip_prefix("using") else {
        return ('+', String::new());
    };
    let body = trim_space(body);
    if let Some(r) = body.strip_prefix("static ") {
        return ('s', trim_space(r).to_string());
    }
    match body.split_once('=') {
        Some((_, rhs)) => ('=', trim_space(rhs).to_string()),
        None => ('+', body.to_string()),
    }
}

#[cfg(test)]
#[path = "tests/upstream_csharp_partial.rs"]
mod upstream_csharp_partial_tests;

#[cfg(test)]
#[path = "tests/csharp_nearest_new_ext.rs"]
mod csharp_nearest_new_ext_tests;
