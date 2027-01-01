//! Port of `scala.go`. Filled by graphify-rs-ihc.36.
//!
//! Go recurses on input depth in `scalaItem` (braced packages), `scalaNested`, `scalaTypeParams`,
//! `scalaBounds` and `scalaTypeRefs`; each is ported with an explicit stack in the same visit
//! order (plan hazard "Stack depth").

use crate::fasthash::{HashMap, HashSet};
use std::sync::OnceLock;

use arborist::Node;

use gostd::strings::trim_space;

use super::bound_calls::Bound;
use super::builder::{Builder, line, nested_path, node_text, parse_root, recv_text, walk_kinds};
use super::extract::{Def, Result};
use super::golang::field_text;
use super::lua::child_by_kind;
use super::scala_receivers::Scopes;
use crate::model::{Confidence, Edge, Relation, context_of, rel};

/// Go `scalaCallKinds`, set by `register_kinds`.
static SCALA_CALL_KINDS: OnceLock<u32> = OnceLock::new();

/// Go `extractScala` pulls top-level functions, types (class/object/trait/enum) and their
/// methods, imports, and call edges out of a .scala/.sc file. `None` when the parse budget stops
/// the parse (see `builder`).
pub(crate) fn extract_scala(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, arborist_grammars::scala::language(), |root| {
        let mut b = Builder::new(rel);
        let local = scala_local_types(root, src);
        b.scala.local.clone_from(&local);
        for i in 0..root.child_count() {
            if let Some(n) = root.child(i) {
                b.scala_item(n, &local, src);
            }
        }
        // First, so that `drop_calls` moves the places of the calls it keeps.
        b.scala_receivers(root, src);
        let nested = b.flush_nested_calls();
        let ids = std::mem::take(&mut b.scala.ids);
        b.flush_bound_calls(&ids, &nested);
        b.scala.ids = ids;
        b.scala_decide(root, &local, src);
        b.scala_member_imports(root, src);
        b.res
    })
}

/// The names of the parameters, `val`s and `var`s of a file.
fn scala_values(root: Node<'_>, src: &[u8]) -> HashSet<String> {
    let mut out = HashSet::default();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        let name = match n.kind() {
            "parameter" | "class_parameter" => n.child_by_field_name("name"),
            "val_definition" | "var_definition" => n.child_by_field_name("pattern"),
            _ => None,
        };
        if let Some(name) = name {
            out.insert(node_text(name, src).into_owned());
        }
        stack.extend((0..n.named_child_count()).filter_map(|i| n.named_child(i)));
    }
    out
}

/// The names of the types this file gives a node: top-level ones and those in braced packages.
fn scala_local_types(root: Node<'_>, src: &[u8]) -> HashSet<String> {
    let mut out = HashSet::default();
    let mut stack: Vec<Node<'_>> = (0..root.child_count())
        .filter_map(|i| root.child(i))
        .collect();
    while let Some(n) = stack.pop() {
        match n.kind() {
            "class_definition" | "object_definition" | "trait_definition" | "enum_definition" => {
                out.insert(field_text(n, "name", src));
            }
            "package_clause" => {
                if let Some(body) = n.child_by_field_name("body") {
                    stack.extend((0..body.child_count()).filter_map(|i| body.child(i)));
                }
            }
            _ => {}
        }
    }
    out
}

/// What a reference inside a type can see. One for all the types around: with a copy for each,
/// nested types took memory with the square of their depth.
#[derive(Default)]
struct ScalaScope {
    /// What the bodies around declare: a class, trait or enum by its start byte, `None` for an
    /// alias.
    names: HashMap<String, Option<u32>>,
    /// The names of the types nested under the bodies around: no other file's type.
    hidden: HashSet<String>,
    params: HashSet<String>,
    /// A type around has a base or a self type, which can bring names in.
    open: bool,
    /// The start byte of the nearest body around, 0 for none.
    body: u32,
}

/// What [`ScalaScope`] had before one type, and what that type added.
struct ScalaOwn {
    names: Vec<(String, Option<Option<u32>>)>,
    hidden: Vec<String>,
    params: Vec<String>,
    open: bool,
    body: u32,
}

impl ScalaScope {
    /// Adds the type parameters of `n`. [`Self::leave`] takes them back.
    fn enter(&mut self, n: Node<'_>, src: &[u8]) -> ScalaOwn {
        let mut params: Vec<String> = Vec::new();
        for p in scala_type_params(n, &HashSet::default(), src) {
            if self.params.insert(p.clone()) {
                params.push(p);
            }
        }
        ScalaOwn {
            names: Vec::new(),
            hidden: Vec::new(),
            params,
            open: self.open,
            body: self.body,
        }
    }

    /// Adds what the body of `n` declares, and to `bases` where the names of its bases count.
    fn enter_body(
        &mut self,
        own: &mut ScalaOwn,
        n: Node<'_>,
        body: Node<'_>,
        bases: &mut HashMap<String, Vec<Span>>,
        src: &[u8],
    ) {
        // `scala_nested` reads the types of the types too, but not those of a `given`.
        if self.body == 0 || n.kind() == "given_definition" {
            for name in scala_nested(Some(body), src) {
                if self.hidden.insert(name.clone()) {
                    own.hidden.push(name);
                }
            }
        }
        self.body = body.start_byte();
        let extend = n.child_by_field_name("extend");
        let self_type = child_by_kind(body, "self_type");
        self.open |= extend.is_some() || self_type.is_some();
        let mut stack: Vec<Node<'_>> = extend.into_iter().chain(self_type).collect();
        while let Some(c) = stack.pop() {
            if c.kind() == "type_identifier" {
                let all = bases.entry(node_text(c, src).into_owned()).or_default();
                all.push((body.start_byte(), body.end_byte()));
            } else if c.kind() != "arguments" {
                push_named_rev(&mut stack, c);
            }
        }
        for c in (0..body.named_child_count()).filter_map(|i| body.named_child(i)) {
            let what = match c.kind() {
                "class_definition" | "trait_definition" | "enum_definition" => Some(c.start_byte()),
                "type_definition" => None,
                _ => continue,
            };
            let name = field_text(c, "name", src);
            let old = self.names.insert(name.clone(), what);
            own.names.push((name, old));
        }
    }

    fn leave(&mut self, own: ScalaOwn) {
        for (name, old) in own.names.into_iter().rev() {
            match old {
                Some(old) => self.names.insert(name, old),
                None => self.names.remove(&name),
            };
        }
        for n in &own.hidden {
            self.hidden.remove(n);
        }
        for p in &own.params {
            self.params.remove(p);
        }
        (self.open, self.body) = (own.open, own.body);
    }
}

/// Where a reference stands, to decide it when every type of the file has a node.
struct ScalaMark {
    /// The index in `type_refs`.
    at: usize,
    /// The start byte of the declaration around that the name means.
    lexical: Option<u32>,
    hidden: bool,
    open: bool,
    /// [`ScalaScope::body`].
    body: u32,
    /// #938: of a header or a field of a nested type, which binds no name without evidence.
    nested: bool,
    alias: bool,
    /// The package that the name is written with.
    qual: Option<String>,
}

/// The nested types of a file and the references inside types.
#[derive(Default)]
pub(crate) struct ScalaRefs {
    /// The names of the file-level types of the file.
    local: HashSet<String>,
    /// The node of each type and method, by its start byte.
    ids: HashMap<u32, String>,
    /// The nested types of each name: the start byte and the name of the type around.
    decls: HashMap<String, Vec<(u32, String)>>,
    /// The bodies of the types with each name in their bases or self type.
    bases: HashMap<String, Vec<Span>>,
    marks: Vec<ScalaMark>,
    /// D-1200: each `x.m()` by the bytes of the call; `decl` is set when the file is read.
    sites: Vec<(Span, Bound)>,
}

/// From a byte to a byte.
type Span = (u32, u32);

/// #931: the bytes in which each name bound in the function with the body `body` is a parameter, a
/// local or a member of a local type, and the bytes of the local types that can inherit others.
fn scala_locals(body: Option<Node<'_>>, src: &[u8]) -> (HashMap<String, Vec<Span>>, Vec<Span>) {
    let mut out: HashMap<String, Vec<Span>> = HashMap::default();
    let mut open = Vec::new();
    let Some(top) = body.and_then(|b| b.parent()) else {
        return (out, open);
    };
    let mut stack = vec![(top, (top.start_byte(), top.end_byte()))];
    while let Some((n, around)) = stack.pop() {
        let own = (n.start_byte(), n.end_byte());
        let (mut inside, mut at) = (around, around);
        let name = |f: &str| n.child_by_field_name(f);
        let names = match n.kind() {
            "function_definition" | "function_declaration" => {
                inside = own;
                name("name").filter(|_| n != top)
            }
            "class_definition" | "object_definition" => {
                inside = own;
                let body = name("body").filter(|_| name("extend").is_some());
                open.extend(body.map(|b| (b.start_byte(), b.end_byte())));
                name("name")
            }
            "instance_expression" => {
                let body = child_by_kind(n, "template_body");
                open.extend(body.map(|b| (b.start_byte(), b.end_byte())));
                None
            }
            "block" | "template_body" | "for_expression" => {
                inside = own;
                None
            }
            "lambda_expression" => {
                (inside, at) = (own, own);
                name("parameters")
            }
            "case_clause" => {
                (inside, at) = (own, own);
                name("pattern")
            }
            "val_definition" | "var_definition" => name("pattern"),
            "parameter" | "class_parameter" => name("name"),
            "enumerator" => n.named_child(0),
            _ => None,
        };
        // A type in a pattern (`Some`) is no `identifier`.
        let mut bound: Vec<Node<'_>> = names.into_iter().collect();
        while let Some(x) = bound.pop() {
            if x.kind() == "identifier" {
                let all = out.entry(node_text(x, src).into_owned()).or_default();
                all.push(at);
            }
            bound.extend((0..x.named_child_count()).filter_map(|i| x.named_child(i)));
        }
        let children = (0..n.child_count()).filter_map(|i| n.child(i));
        stack.extend(children.map(|c| (c, inside)));
    }
    (out, open)
}

/// The type a Scala 3 `extension` extends: the type of the single parameter of the first
/// non-`using` clause, generic and qualified types reduced to their last name. `None` when it
/// names no type or one of the extension's own type parameters.
fn scala_extension_receiver(n: Node<'_>, src: &[u8]) -> Option<String> {
    let clause = (0..n.child_count()).filter_map(|i| n.child(i)).find(|c| {
        c.kind() == "parameters"
            && !(0..c.child_count()).any(|j| c.child(j).is_some_and(|u| u.kind() == "using"))
    })?;
    let param = (0..clause.named_child_count())
        .filter_map(|i| clause.named_child(i))
        .find(|c| c.kind() == "parameter")?;
    let mut t = param.child_by_field_name("type")?;
    if t.kind() == "generic_type" {
        t = t.child_by_field_name("type")?;
    }
    if t.kind() == "stable_type_identifier" {
        t = t.named_child(t.named_child_count().checked_sub(1)?)?;
    }
    if t.kind() != "type_identifier" {
        return None;
    }
    let name = node_text(t, src).into_owned();
    (!scala_type_params(n, &HashSet::default(), src).contains(&name)).then_some(name)
}

impl Builder {
    /// Go `scalaItem` handles one compilation-unit-level item, descending into braced package
    /// clauses so package-organised sources still surface their definitions.
    fn scala_item(&mut self, n: Node<'_>, local: &HashSet<String>, src: &[u8]) {
        let mut stack = vec![n];
        while let Some(n) = stack.pop() {
            match n.kind() {
                "function_definition" => self.scala_func(n, &HashSet::default(), src),
                "extension_definition" => {
                    self.nested.scope.clear();
                    self.scala_extension(n, local, &ScalaScope::default(), src)
                }
                "class_definition" | "object_definition" | "trait_definition"
                | "enum_definition" | "package_object" | "given_definition" => {
                    self.scala_type(n, local, src)
                }
                "import_declaration" => self.scala_import(n, src),
                // D-201: a file-scope `val`, `var` or `type` references the types it names
                // from the file (`extractors/engine.py:11374`).
                "val_definition" | "var_definition" | "type_definition" => {
                    let id = self.file_id.clone();
                    let skip = scala_type_params(n, &HashSet::default(), src);
                    self.scala_type_refs(&id, n.child_by_field_name("type"), &skip, src);
                }
                "package_clause" => {
                    // D-394: `p name` keeps it, for a Java class below a type of the file.
                    let name = field_text(n, "name", src);
                    self.res.java_ovl.push(format!("p {name}"));
                    // Braced `package foo { ... }` nests definitions in a template body.
                    if let Some(body) = n.child_by_field_name("body") {
                        for i in (0..body.child_count()).rev() {
                            if let Some(c) = body.child(i) {
                                stack.push(c);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Go `scalaFunc`.
    fn scala_func(&mut self, n: Node<'_>, skip: &HashSet<String>, src: &[u8]) {
        let name = field_text(n, "name", src);
        if name.is_empty() {
            return;
        }
        let id = self.id(&[&name]);
        self.def(&id, &name, &format!("{name}()"), line(n));
        self.scala_signature(&id, n, skip, src);
        self.nested.scope.clear();
        self.scala_calls(n.child_by_field_name("body"), &id, true, src);
    }

    /// Go `scalaType` records a class/object/trait/enum and the methods in its template body,
    /// scoping each method under the type's name.
    fn scala_type(&mut self, n: Node<'_>, local: &HashSet<String>, src: &[u8]) {
        let name = scala_type_name(n, src);
        if name.is_empty() {
            return;
        }
        let type_id = self.id(&[&name]);
        self.def(&type_id, &name, &name, line(n));
        self.scala.ids.insert(n.start_byte(), type_id.clone());

        let body = n.child_by_field_name("body");
        let mut scope = ScalaScope::default();
        let mut own = scope.enter(n, src);
        self.scala_header(&type_id, n, &scope, false, src);
        let Some(body) = body else {
            return;
        };
        scope.enter_body(&mut own, n, body, &mut self.scala.bases, src);
        let mut extensions = Vec::new();
        for i in 0..body.child_count() {
            let Some(m) = body.child(i) else { continue };
            self.nested.scope = nested_path("", &name);
            if m.kind() == "extension_definition" {
                extensions.push(m);
                continue;
            }
            self.scala_field(&type_id, &name, m, &scope, false, src);
            if m.kind() == "enum_case_definitions" {
                self.scala_cases(&type_id, m, src);
                continue;
            }
            if matches!(
                m.kind(),
                "class_definition"
                    | "object_definition"
                    | "trait_definition"
                    | "enum_definition"
                    | "given_definition"
            ) {
                self.scala_nested_type(m, &type_id, &name, &mut scope, src);
                continue;
            }
            let at = self.res.type_refs.len();
            self.scala_member(&type_id, &name, m, &scope.params, false, src);
            self.scala_mark(at, &scope, false, &HashMap::default());
        }
        // After the loop: a receiver declared further down has its node.
        for m in extensions {
            self.nested.scope = nested_path("", &name);
            self.scala_extension(m, local, &scope, src);
        }
    }

    /// The bases and class-parameter types of the type `n`, whose type parameters are in `scope`.
    fn scala_header(
        &mut self,
        id: &str,
        n: Node<'_>,
        scope: &ScalaScope,
        nested: bool,
        src: &[u8],
    ) {
        let at = self.res.type_refs.len();
        self.scala_bases(id, n, src);
        self.scala_class_refs(id, n, &scope.params, src);
        let qualified = if nested {
            scala_qualified(n, src)
        } else {
            HashMap::default()
        };
        self.scala_mark(at, scope, nested, &qualified);
    }

    /// The types that a `val`, `var`, `type` or self type of the type `name` names.
    fn scala_field(
        &mut self,
        type_id: &str,
        name: &str,
        m: Node<'_>,
        scope: &ScalaScope,
        nested: bool,
        src: &[u8],
    ) {
        let at = self.res.type_refs.len();
        match m.kind() {
            "val_definition" | "var_definition" => {
                self.scala_type_refs(type_id, m.child_by_field_name("type"), &scope.params, src);
            }
            // D-226, upstream #2052: `self: A with B =>` requires A and B (not the type
            // itself); a bare `self =>` names nothing.
            "self_type" => {
                let mut own = scope.params.clone();
                own.insert(name.to_string());
                let t = m.named_child(1);
                self.scala_type_refs_as(type_id, t, &own, "requires", src);
            }
            "type_definition" => {
                // `type F[A] = Map[A, B]`: A is the alias's own parameter.
                let own = scala_type_params(m, &scope.params, src);
                self.scala_type_refs(type_id, m.child_by_field_name("type"), &own, src);
            }
            _ => {}
        }
        self.scala_mark(at, scope, nested, &HashMap::default());
    }

    /// Notes where the references from `at` on stand.
    fn scala_mark(
        &mut self,
        at: usize,
        scope: &ScalaScope,
        nested: bool,
        qualified: &HashMap<String, String>,
    ) {
        for (i, r) in self.res.type_refs.iter().enumerate().skip(at) {
            let name = &*r.name;
            let qual = qualified.get(name).cloned();
            let declared = scope.names.get(name).copied();
            self.scala.marks.push(ScalaMark {
                at: i,
                lexical: declared.flatten().filter(|_| qual.is_none()),
                hidden: scope.hidden.contains(name) || scope.params.contains(name),
                open: scope.open,
                body: scope.body,
                nested,
                alias: declared == Some(None),
                qual,
            });
        }
    }

    /// D-1230: `i path` for what each import names, one in a class body too (no `imps` entry
    /// records that): a bare call keeps a method of a type that an import names.
    fn scala_member_imports(&mut self, root: Node<'_>, src: &[u8]) {
        if self.res.calls.is_empty() {
            return;
        }
        let imports = scala_imports(root, src);
        let named = imports.names.iter().map(|(n, p)| format!("{p}.{n}"));
        let mut specs: Vec<String> = named.chain(imports.wildcards.clone()).collect();
        specs.sort();
        specs.dedup();
        // `import ctx._` of a value of the file: its type is not told by the name.
        let values = scala_values(root, src);
        let instance = specs.iter().any(|s| {
            let head = s.split('.').next().unwrap_or_default();
            head == "this" || values.contains(head)
        });
        if instance {
            specs.push("?".to_string());
        }
        let tagged = specs.into_iter().map(|s| format!("i {s}"));
        self.res.java_ovl.extend(tagged);
    }

    /// Decides each marked reference. A type that a body around declares is that node (#985,
    /// #987), and so is the one nested type of the name where an import or a base can bring it
    /// in: these are edges of this file, and the resolver, which knows no nested type, is not
    /// asked. A reference of a nested type is otherwise `scoped` (#938), and `qual` is the
    /// package it must be of, `?` for one that the file does not tell.
    fn scala_decide(&mut self, root: Node<'_>, local: &HashSet<String>, src: &[u8]) {
        let marks = std::mem::take(&mut self.scala.marks);
        if marks.is_empty() {
            return;
        }
        let imports = scala_imports(root, src);
        let mut drop = HashSet::default();
        for m in marks {
            let r = &self.res.type_refs[m.at];
            let name = &*r.name;
            let imported = imports.names.get(name);
            let brought = |owner: &str| {
                let ends = |p: &String| p.rsplit('.').next() == Some(owner);
                match imported {
                    Some(from) => ends(from),
                    None => {
                        let all = self.scala.bases.get(owner).map_or(&[][..], Vec::as_slice);
                        all.iter().any(|s| s.0 <= m.body && m.body < s.1)
                            || imports.wildcards.iter().any(ends)
                    }
                }
            };
            let cousin = match self.scala.decls.get(name).map(Vec::as_slice) {
                Some([(at, owner)]) if !local.contains(name) && brought(owner) => Some(*at),
                _ => None,
            };
            let target = m.lexical.or(cousin.filter(|_| m.qual.is_none()));
            if let Some(target) = target.and_then(|at| self.scala.ids.get(&at)) {
                if *target != *r.from_id {
                    self.res.edges.push(Edge {
                        source: r.from_id,
                        target: target.into(),
                        relation: rel(&r.relation),
                        confidence: Confidence::EXTRACTED,
                        source_file: self.src,
                        source_location: r.loc,
                        context: context_of(&r.context),
                        ..Edge::default()
                    });
                }
                drop.insert(m.at);
                continue;
            }
            if m.hidden || m.nested && m.alias && local.contains(name) {
                drop.insert(m.at);
                continue;
            }
            if !m.nested {
                continue;
            }
            let unknown =
                m.alias || !local.contains(name) && (m.open || !imports.wildcards.is_empty());
            let qual = m
                .qual
                .or_else(|| imported.cloned())
                .or_else(|| unknown.then(|| "?".to_string()));
            let r = &mut self.res.type_refs[m.at];
            r.scoped = true;
            r.qual = qual.unwrap_or_default().into();
        }
        let mut at = 0;
        self.res.type_refs.retain(|_| {
            at += 1;
            !drop.contains(&(at - 1))
        });
    }

    /// Upstream `_scala_extra_walk` (`engine.py:7937-7955`): a node per `simple_enum_case` /
    /// `full_enum_case` of an `enum_case_definitions`, named by its first `identifier`, with a
    /// `case_of` edge from the enum.
    fn scala_cases(&mut self, enum_id: &str, defs: Node<'_>, src: &[u8]) {
        for i in 0..defs.child_count() {
            let Some(c) = defs.child(i) else { continue };
            if !matches!(c.kind(), "simple_enum_case" | "full_enum_case") {
                continue;
            }
            let Some(id) = (0..c.child_count())
                .filter_map(|j| c.child(j))
                .find(|x| x.kind() == "identifier")
            else {
                continue;
            };
            let name = node_text(id, src);
            if !name.is_empty() {
                self.enum_member(enum_id, &name, line(c), false, true);
            }
        }
    }

    /// D-162: a type nested in the type `outer_id`: a node keyed under the outer id, with a
    /// `contains` edge from it, and a node for each method. Like a method of a nested type in the
    /// other languages it has no def, so nothing binds to it by name. D-168: its calls bind to the
    /// nested methods of the file (`nested_calls`), `outer_path` being the path of the owner.
    fn scala_nested_type(
        &mut self,
        n: Node<'_>,
        outer_id: &str,
        outer_path: &str,
        scope: &mut ScalaScope,
        src: &[u8],
    ) {
        let name = scala_type_name(n, src);
        if name.is_empty() {
            return;
        }
        let type_id = self.child_id(outer_id, &name);
        let path = nested_path(outer_path, &name);
        self.nested.add_type(&path);
        self.add_node(&type_id, &name, line(n));
        self.scala.ids.insert(n.start_byte(), type_id.clone());
        // An `object` declares no type of its name.
        if n.kind() != "object_definition" {
            let owner = outer_path.rsplit('.').next().unwrap_or_default();
            let decls = self.scala.decls.entry(name.clone()).or_default();
            decls.push((n.start_byte(), owner.to_string()));
        }
        self.res.edges.push(Edge {
            source: outer_id.into(),
            target: (&type_id).into(),
            relation: Relation::CONTAINS,
            confidence: Confidence::EXTRACTED,
            source_file: self.src,
            source_location: line(n),
            ..Edge::default()
        });
        let body = n.child_by_field_name("body");
        let mut own = scope.enter(n, src);
        self.scala_header(&type_id, n, scope, true, src);
        let Some(body) = body else {
            scope.leave(own);
            return;
        };
        scope.enter_body(&mut own, n, body, &mut self.scala.bases, src);
        let mut extensions = Vec::new();
        for i in 0..body.child_count() {
            let Some(m) = body.child(i) else { continue };
            self.nested.scope = path.clone();
            if m.kind() == "enum_case_definitions" {
                self.scala_cases(&type_id, m, src);
                continue;
            }
            if matches!(
                m.kind(),
                "class_definition"
                    | "object_definition"
                    | "trait_definition"
                    | "enum_definition"
                    | "given_definition"
            ) {
                self.scala_nested_type(m, &type_id, &path, scope, src);
            } else if m.kind() == "extension_definition" {
                extensions.push(m);
            } else {
                self.scala_field(&type_id, &name, m, scope, true, src);
                let at = self.res.type_refs.len();
                self.scala_member(&type_id, &name, m, &scope.params, true, src);
                self.scala_mark(at, scope, false, &HashMap::default());
            }
        }
        for m in extensions {
            self.nested.scope = path.clone();
            let local = self.scala.local.clone();
            self.scala_extension(m, &local, scope, src);
        }
        scope.leave(own);
    }

    /// One method of the type `name` (node `type_id`): a node, a contains edge, its signature
    /// refs and calls.
    fn scala_member(
        &mut self,
        type_id: &str,
        name: &str,
        m: Node<'_>,
        skip: &HashSet<String>,
        nested: bool,
        src: &[u8],
    ) {
        if m.kind() != "function_definition" && m.kind() != "function_declaration" {
            return;
        }
        let mname = field_text(m, "name", src);
        if mname.is_empty() {
            return;
        }
        let mid = if nested {
            self.child_id(type_id, &mname)
        } else {
            self.id(&[name, &mname])
        };
        if nested {
            let scope = self.nested.scope.clone();
            self.nested.add_method(&scope, &mname, &mid);
            if let Some(ret) = scala_type_segs(m.child_by_field_name("return_type"), src) {
                self.nested.add_ret(&scope, &mname, ret);
            }
        }
        self.add_node(&mid, &format!("{name}.{mname}()"), line(m));
        self.scala.ids.insert(m.start_byte(), mid.clone());
        self.res.edges.push(Edge {
            source: type_id.into(),
            target: (&mid).into(),
            relation: Relation::METHOD,
            confidence: Confidence::EXTRACTED,
            source_file: self.src,
            source_location: line(m),
            ..Edge::default()
        });
        // Register under the bare method name so `x.method()` call sites resolve.
        if !nested {
            self.res.defs.push(Def {
                id: (&mid).into(),
                name: mname.into(),
                file: (&self.file).into(),
                is_abstract: m.kind() == "function_declaration",
                ..Def::default()
            });
        }
        self.scala_signature(&mid, m, skip, src);
        // #506: a nested method's calls go to the resolver too; nested_calls takes back the
        // ones a sibling binds.
        self.scala_calls(m.child_by_field_name("body"), &mid, true, src);
    }

    /// A Scala 3 `extension (r: T) def m`: `m` belongs to `T` when this file declares `T`, else
    /// it is a file-level function (upstream mints a stub for `T`; here it attaches to the file).
    fn scala_extension(
        &mut self,
        n: Node<'_>,
        local: &HashSet<String>,
        scope: &ScalaScope,
        src: &[u8],
    ) {
        let recv = scala_extension_receiver(n, src);
        // The node of a receiver that a body around declares.
        let nested = recv.as_ref().and_then(|r| *scope.names.get(r)?);
        let nested = nested.and_then(|at| self.scala.ids.get(&at)).cloned();
        let recv = recv.filter(|r| nested.is_some() || local.contains(r));
        let skip = scala_type_params(n, &scope.params, src);
        for i in 0..n.child_count() {
            let Some(m) = n.child(i) else { continue };
            let at = self.res.type_refs.len();
            match &recv {
                Some(r) => {
                    let type_id = nested.clone().unwrap_or_else(|| self.id(&[r]));
                    self.scala_member(&type_id, r, m, &skip, nested.is_some(), src);
                }
                None if m.kind() == "function_definition" => self.scala_func(m, &skip, src),
                None => {}
            }
            self.scala_mark(at, scope, false, &HashMap::default());
        }
    }

    /// Go `scalaImport` records the dotted path of an `import` declaration, e.g.
    /// `scala.collection.mutable.Map` for `import scala.collection.mutable.Map`, or `a.b` for
    /// `import a.b.{c, d}`. Selector groups and wildcards are dropped. Path segments and their
    /// `.` separators are anonymous/named children, so raw children are iterated.
    fn scala_import(&mut self, n: Node<'_>, src: &[u8]) {
        let mut path = String::new();
        for i in 0..n.child_count() {
            let Some(c) = n.child(i) else { continue };
            match c.kind() {
                "identifier" | "operator_identifier" | "." => path.push_str(&node_text(c, src)),
                "namespace_selectors" | "namespace_wildcard" | "as_renamed_identifier" => {
                    // Stop at the first selector clause; everything before it is the path.
                    self.imp(trim_trailing_dot(&path), line(n));
                    return;
                }
                _ => {}
            }
        }
        self.imp(trim_trailing_dot(&path), line(n));
    }

    /// Go `scalaCalls` walks a definition body and records each call site. Direct calls (`f()`)
    /// record the identifier; field calls (`x.f()`) record the trailing field name.
    /// D-168: every call is offered to `nested_calls`; only a call of a type's own method is also
    /// recorded for the resolver (`record`), as a nested method has no def to bind it.
    fn scala_calls(&mut self, body: Option<Node<'_>>, caller_id: &str, record: bool, src: &[u8]) {
        if body.is_none() {
            return;
        }
        let scope = self.nested.scope.clone();
        let (locals, open) = scala_locals(body, src);
        let table = scala_receiver_table(body.and_then(|b| b.parent()), body, src);
        let mask = *SCALA_CALL_KINDS.get().expect("register_kinds");
        walk_kinds(body, mask, |c| {
            let Some(mut f) = c.child_by_field_name("function") else {
                return true;
            };
            // `f[T]()` wraps the callee in a generic_function.
            if f.kind() == "generic_function"
                && let Some(g) = f.child_by_field_name("function")
            {
                f = g;
            }
            match f.kind() {
                "identifier" => {
                    let name = node_text(f, src);
                    let at = |s: &Span| s.0 <= f.start_byte() && f.start_byte() < s.1;
                    // #931: a local function or value of the name is no method.
                    if locals.get(&*name).is_some_and(|all| all.iter().any(at)) {
                        return true;
                    }
                    self.nested
                        .call(caller_id, &scope, Vec::new(), &name, line(c));
                    if record {
                        if open.iter().any(at) {
                            let n = self.res.calls.len();
                            self.res.java_ovl.push(format!("l {n}"));
                        }
                        self.call(caller_id, &name, line(c));
                    }
                }
                "field_expression" => {
                    if let Some(name) = f.child_by_field_name("field") {
                        let recv = recv_text(Some(f), Some(name), src);
                        let segs = scala_recv(f.child_by_field_name("value"), &table, src, 0);
                        let name = node_text(name, src);
                        if let Some((segs, calls)) = segs {
                            self.nested
                                .call_chain(caller_id, &scope, segs, calls, &name, line(c));
                        }
                        let at = self.res.calls.len();
                        if record {
                            self.call_recv(caller_id, &name, &recv, line(c));
                        }
                        let site = Bound {
                            caller: caller_id.to_string(),
                            decl: 0,
                            name: name.into_owned(),
                            loc: line(c),
                            call: (self.res.calls.len() > at).then_some(at),
                        };
                        self.scala
                            .sites
                            .push(((c.start_byte(), c.end_byte()), site));
                    }
                }
                _ => {}
            }
            true
        });
    }

    /// D-1200: keeps the calls whose receiver a class of the file types. One [`Scopes`] reads
    /// each scope of the file once.
    fn scala_receivers(&mut self, root: Node<'_>, src: &[u8]) {
        let mut calls = HashMap::default();
        let mask = *SCALA_CALL_KINDS.get().expect("register_kinds");
        walk_kinds(Some(root), mask, |c| {
            calls.insert((c.start_byte(), c.end_byte()), c);
            true
        });
        let mut scopes = Scopes::new(root);
        for (at, mut site) in std::mem::take(&mut self.scala.sites) {
            let recv = calls.get(&at).and_then(|c| {
                let mut f = c.child_by_field_name("function")?;
                if f.kind() == "generic_function" {
                    f = f.child_by_field_name("function")?;
                }
                Some((*c, f.child_by_field_name("value")?))
            });
            if let Some(decl) = recv.and_then(|(c, v)| scopes.target(c, v, &site.name, src)) {
                site.decl = decl;
                self.bound.push(site);
            }
        }
    }

    /// Go `scalaBases` records the first base as inherits and the rest as mixes_in.
    fn scala_bases(&mut self, type_id: &str, n: Node<'_>, src: &[u8]) {
        let Some(ext) = n.child_by_field_name("extend") else {
            return;
        };
        let mut rel = "inherits";
        for i in 0..ext.named_child_count() {
            let Some(mut c) = ext.named_child(i) else {
                continue;
            };
            if c.kind() == "generic_type" {
                match c.child_by_field_name("type") {
                    Some(t) => c = t,
                    None => continue,
                }
            }
            let mut name = String::new();
            match c.kind() {
                "type_identifier" => name = node_text(c, src).into_owned(),
                "stable_type_identifier" => {
                    for j in 0..c.named_child_count() {
                        if let Some(s) = c.named_child(j) {
                            name = node_text(s, src).into_owned();
                        }
                    }
                }
                _ => {}
            }
            if !name.is_empty() {
                self.ref_(type_id, &name, rel, false, line(c));
                rel = "mixes_in";
            }
        }
    }

    /// Go `scalaClassRefs` records the constructor parameter types, context bounds and derives
    /// clause of a type.
    fn scala_class_refs(&mut self, type_id: &str, n: Node<'_>, skip: &HashSet<String>, src: &[u8]) {
        for i in 0..n.named_child_count() {
            let Some(c) = n.named_child(i) else { continue };
            match c.kind() {
                "class_parameters" => {
                    for j in 0..c.named_child_count() {
                        if let Some(p) = c.named_child(j)
                            && p.kind() == "class_parameter"
                        {
                            self.scala_type_refs(type_id, p.child_by_field_name("type"), skip, src);
                        }
                    }
                }
                "type_parameters" => self.scala_bounds(type_id, c, skip, src),
                "derives_clause" => {
                    for j in 0..c.named_child_count() {
                        let Some(mut d) = c.named_child(j) else {
                            continue;
                        };
                        if d.kind() != "type_identifier"
                            && d.named_child_count() > 0
                            && let Some(last) = d.named_child(d.named_child_count() - 1)
                        {
                            d = last;
                        }
                        if d.kind() == "type_identifier" {
                            let before = self.res.type_refs.len();
                            self.ref_(type_id, &node_text(d, src), "references", false, line(d));
                            for r in &mut self.res.type_refs[before..] {
                                r.context = "derives".into();
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Go `scalaSignature` records the types of the first parameter list, the return type and
    /// the context bounds of a function.
    fn scala_signature(&mut self, id: &str, n: Node<'_>, skip: &HashSet<String>, src: &[u8]) {
        let skip = scala_type_params(n, skip, src);
        let mut params = false;
        for i in 0..n.named_child_count() {
            let Some(c) = n.named_child(i) else { continue };
            match c.kind() {
                "parameters" => {
                    if params {
                        continue;
                    }
                    params = true;
                    for j in 0..c.named_child_count() {
                        if let Some(p) = c.named_child(j)
                            && p.kind() == "parameter"
                        {
                            self.scala_type_refs(id, p.child_by_field_name("type"), &skip, src);
                        }
                    }
                }
                "type_parameters" => self.scala_bounds(id, c, &skip, src),
                _ => {}
            }
        }
        self.scala_type_refs(id, n.child_by_field_name("return_type"), &skip, src);
    }

    /// Go `scalaBounds` records the context bounds (`[A: Ordering]`) of a type parameter list,
    /// nested lists included.
    fn scala_bounds(&mut self, id: &str, list: Node<'_>, skip: &HashSet<String>, src: &[u8]) {
        let mut stack = Vec::new();
        push_named_rev(&mut stack, list);
        while let Some(c) = stack.pop() {
            match c.kind() {
                "type_parameters" => push_named_rev(&mut stack, c),
                "context_bound" => {
                    let before = self.res.type_refs.len();
                    self.scala_type_refs(id, c.child_by_field_name("type"), skip, src);
                    for r in &mut self.res.type_refs[before..] {
                        r.context = "type_bound".into();
                    }
                }
                _ => {}
            }
        }
    }

    /// Go `scalaTypeRefs` records a reference from id to each type t names, generic arguments
    /// included. Names in skip give nothing.
    fn scala_type_refs(
        &mut self,
        id: &str,
        t: Option<Node<'_>>,
        skip: &HashSet<String>,
        src: &[u8],
    ) {
        self.scala_type_refs_as(id, t, skip, "references", src);
    }

    /// [`Self::scala_type_refs`] with another relation.
    fn scala_type_refs_as(
        &mut self,
        id: &str,
        t: Option<Node<'_>>,
        skip: &HashSet<String>,
        relation: &str,
        src: &[u8],
    ) {
        let Some(t) = t else { return };
        let mut stack = vec![t];
        while let Some(t) = stack.pop() {
            match t.kind() {
                "type_identifier" => {
                    let name = node_text(t, src);
                    if !skip.contains(&*name) {
                        self.ref_(id, &name, relation, false, line(t));
                    }
                }
                "generic_type" => {
                    // Go visits the base, then each type argument, in order.
                    let mut next = Vec::new();
                    if let Some(base) = t.child_by_field_name("type")
                        && base.kind() == "type_identifier"
                    {
                        next.push(base);
                    }
                    for i in 0..t.named_child_count() {
                        if let Some(args) = t.named_child(i)
                            && args.kind() == "type_arguments"
                        {
                            for j in 0..args.named_child_count() {
                                if let Some(a) = args.named_child(j) {
                                    next.push(a);
                                }
                            }
                        }
                    }
                    stack.extend(next.into_iter().rev());
                }
                "compound_type"
                | "infix_type"
                | "function_type"
                | "tuple_type"
                | "annotated_type"
                | "projected_type"
                | "match_type"
                | "type_case_clause"
                | "repeated_parameter_type"
                | "lazy_parameter_type" => {
                    push_named_rev(&mut stack, t);
                }
                _ => {}
            }
        }
    }
}

/// The name of a type definition; an anonymous `given` is named after its type.
fn scala_type_name(n: Node<'_>, src: &[u8]) -> String {
    let name = field_text(n, "name", src);
    if name.is_empty() && n.kind() == "given_definition" {
        return scala_given_name(n, src);
    }
    name
}

/// Upstream `_scala_given_synthetic_name`: `given <Type>` for an anonymous given, `given` when
/// the type names no base.
fn scala_given_name(n: Node<'_>, src: &[u8]) -> String {
    for i in 0..n.child_count() {
        let Some(c) = n.child(i) else { continue };
        let base = match c.kind() {
            "generic_type" => (0..c.child_count()).filter_map(|j| c.child(j)).find(|x| {
                matches!(
                    x.kind(),
                    "type_identifier" | "stable_type_identifier" | "identifier"
                )
            }),
            "type_identifier" | "stable_type_identifier" => Some(c),
            _ => None,
        };
        if let Some(b) = base {
            let t = node_text(b, src);
            let t = trim_space(&t);
            if !t.is_empty() {
                return format!("given {t}");
            }
        }
    }
    "given".to_string()
}

/// Pushes the named children of `n` in reverse, so popping visits them in order.
fn push_named_rev<'t>(stack: &mut Vec<Node<'t>>, n: Node<'t>) {
    for i in (0..n.named_child_count()).rev() {
        if let Some(c) = n.named_child(i) {
            stack.push(c);
        }
    }
}

/// Go `trimTrailingDot` (scala.go).
fn trim_trailing_dot(s: &str) -> &str {
    s.strip_suffix('.').unwrap_or(s)
}

/// D-168: the names of a receiver written as a dotted path of identifiers, none for `this`.
fn scala_path(n: Option<Node<'_>>, src: &[u8]) -> Option<Vec<String>> {
    let n = n?;
    match n.kind() {
        // tree-sitter-scala parses `this` as an identifier.
        "identifier" if node_text(n, src) == "this" => Some(Vec::new()),
        "identifier" => Some(vec![node_text(n, src).into_owned()]),
        "field_expression" => {
            let mut segs = scala_path(n.child_by_field_name("value"), src)?;
            segs.push(node_text(n.child_by_field_name("field")?, src).into_owned());
            Some(segs)
        }
        _ => None,
    }
}

/// #493: a receiver as the nested binder reads it: a type path and the methods called on it in
/// turn. A parameter or local typed in `table` is its type, `new T()` is `T`.
fn scala_recv(
    n: Option<Node<'_>>,
    table: &HashMap<String, Vec<String>>,
    src: &[u8],
    depth: u32,
) -> Option<(Vec<String>, Vec<String>)> {
    let n = n?;
    if depth > 16 {
        return None;
    }
    match n.kind() {
        "identifier" => {
            if let Some(t) = table.get(&*node_text(n, src)) {
                return Some((t.clone(), Vec::new()));
            }
        }
        "instance_expression" => {
            let t = (0..n.named_child_count())
                .filter_map(|i| n.named_child(i))
                .find(|c| c.kind() != "arguments");
            return Some((scala_type_segs(t, src)?, Vec::new()));
        }
        "parenthesized_expression" if n.named_child_count() == 1 => {
            return scala_recv(n.named_child(0), table, src, depth + 1);
        }
        "call_expression" => {
            let f = n.child_by_field_name("function")?;
            return match f.kind() {
                "identifier" => Some((Vec::new(), vec![node_text(f, src).into_owned()])),
                "field_expression" => {
                    let (segs, mut calls) =
                        scala_recv(f.child_by_field_name("value"), table, src, depth + 1)?;
                    calls.push(node_text(f.child_by_field_name("field")?, src).into_owned());
                    Some((segs, calls))
                }
                _ => None,
            };
        }
        _ => {}
    }
    Some((scala_path(Some(n), src)?, Vec::new()))
}

/// #493: a type as a path (`Left.Builder`), its type arguments dropped.
fn scala_type_segs(t: Option<Node<'_>>, src: &[u8]) -> Option<Vec<String>> {
    let t = t?;
    match t.kind() {
        "type_identifier" => Some(vec![node_text(t, src).into_owned()]),
        "stable_type_identifier" => Some(
            (0..t.named_child_count())
                .filter_map(|i| t.named_child(i))
                .map(|c| node_text(c, src).into_owned())
                .collect(),
        ),
        "generic_type" => scala_type_segs(t.child_by_field_name("type"), src),
        _ => None,
    }
}

/// #493: the declared type of each parameter of `func` and each `val` or `var` of `body`, typed
/// or `= new T(...)`. A name declared twice with two types is dropped.
fn scala_receiver_table(
    func: Option<Node<'_>>,
    body: Option<Node<'_>>,
    src: &[u8],
) -> HashMap<String, Vec<String>> {
    let mut table: HashMap<String, Vec<String>> = HashMap::default();
    let mut ambiguous: HashSet<String> = HashSet::default();
    let mut bind = |name: String, t: Option<Vec<String>>| {
        let Some(t) = t else { return };
        if name.is_empty() || ambiguous.contains(&name) {
            return;
        }
        if table.get(&name).is_some_and(|old| *old != t) {
            table.remove(&name);
            ambiguous.insert(name);
        } else {
            table.insert(name, t);
        }
    };
    if let Some(ps) = func.and_then(|f| f.child_by_field_name("parameters")) {
        for p in (0..ps.named_child_count()).filter_map(|i| ps.named_child(i)) {
            if p.kind() == "parameter" {
                bind(
                    field_text(p, "name", src),
                    scala_type_segs(p.child_by_field_name("type"), src),
                );
            }
        }
    }
    let mut stack: Vec<Node<'_>> = body.into_iter().collect();
    while let Some(n) = stack.pop() {
        if matches!(n.kind(), "val_definition" | "var_definition")
            && let Some(pat) = n.child_by_field_name("pattern")
            && pat.kind() == "identifier"
        {
            let t = scala_type_segs(n.child_by_field_name("type"), src).or_else(|| {
                n.child_by_field_name("value")
                    .filter(|v| v.kind() == "instance_expression")
                    .and_then(|v| scala_recv(Some(v), &HashMap::default(), src, 0))
                    .map(|r| r.0)
            });
            bind(node_text(pat, src).into_owned(), t);
        }
        stack.extend((0..n.named_child_count()).filter_map(|i| n.named_child(i)));
    }
    table
}

/// The last name of each qualified name in the bases and the `derives` clause of `n`, with
/// what stands before it.
fn scala_qualified(n: Node<'_>, src: &[u8]) -> HashMap<String, String> {
    let mut out = HashMap::default();
    let mut stack: Vec<Node<'_>> = n
        .child_by_field_name("extend")
        .into_iter()
        .chain(child_by_kind(n, "derives_clause"))
        .collect();
    while let Some(c) = stack.pop() {
        if matches!(c.kind(), "stable_type_identifier" | "field_expression") {
            if let Some((qual, name)) = node_text(c, src).rsplit_once('.') {
                out.insert(trim_space(name).to_string(), trim_space(qual).to_string());
            }
        } else if c.kind() != "arguments" {
            push_named_rev(&mut stack, c);
        }
    }
    out
}

/// What the imports of a file write, anywhere in it.
#[derive(Default)]
struct ScalaImports {
    /// Each name, with the path before it; `?` for the new name of a renamed one.
    names: HashMap<String, String>,
    /// The path before each wildcard.
    wildcards: Vec<String>,
}

fn scala_imports(root: Node<'_>, src: &[u8]) -> ScalaImports {
    let mut out = ScalaImports::default();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if n.kind() != "import_declaration" {
            stack.extend((0..n.named_child_count()).filter_map(|i| n.named_child(i)));
            continue;
        }
        let text = node_text(n, src);
        let text = text.trim_start_matches("import").replace('`', "");
        // `a.b.C`, `a.{C, D => E}`, `a._`, `a.*`, `a.given`, and several after a comma.
        let mut rest = trim_space(&text);
        while !rest.is_empty() {
            let (path, names) = match rest.find(['{', ',']) {
                Some(i) if rest[i..].starts_with('{') => {
                    let end = rest[i..].find('}').map_or(rest.len(), |e| i + e);
                    let path = trim_space(&rest[..i]).trim_end_matches('.');
                    let names = &rest[i + 1..end];
                    rest = rest.get(end + 1..).unwrap_or_default();
                    (path, names)
                }
                at => {
                    let one = &rest[..at.unwrap_or(rest.len())];
                    rest = &rest[one.len()..];
                    trim_space(one).rsplit_once('.').unwrap_or(("", one))
                }
            };
            for name in names.split(',').map(trim_space) {
                let renamed = name.split_once("=>").or_else(|| name.split_once(" as "));
                if matches!(name, "_" | "*" | "given") {
                    out.wildcards.push(path.to_string());
                } else if let Some((_, new)) = renamed {
                    out.names
                        .insert(trim_space(new).to_string(), "?".to_string());
                } else {
                    out.names.insert(name.to_string(), path.to_string());
                }
            }
            rest = rest.trim_start_matches([',', ' ', '\n']);
        }
    }
    out
}

/// Go `scalaNested` returns the names of the types nested in the template body. They have no
/// node, so a ref to one must not bind to a namesake.
fn scala_nested(body: Option<Node<'_>>, src: &[u8]) -> HashSet<String> {
    let mut out = HashSet::default();
    let mut stack: Vec<Node<'_>> = body.into_iter().collect();
    while let Some(body) = stack.pop() {
        for i in 0..body.named_child_count() {
            let Some(c) = body.named_child(i) else {
                continue;
            };
            if matches!(
                c.kind(),
                "class_definition" | "object_definition" | "trait_definition" | "enum_definition"
            ) {
                out.insert(field_text(c, "name", src));
                stack.extend(c.child_by_field_name("body"));
            }
        }
    }
    out
}

/// Go `scalaTypeParams` returns skip plus the type parameters n declares.
fn scala_type_params(n: Node<'_>, skip: &HashSet<String>, src: &[u8]) -> HashSet<String> {
    let mut out = skip.clone();
    let mut stack = Vec::new();
    for i in 0..n.named_child_count() {
        if let Some(c) = n.named_child(i)
            && c.kind() == "type_parameters"
        {
            stack.push(c);
        }
    }
    while let Some(list) = stack.pop() {
        for i in 0..list.named_child_count() {
            let Some(c) = list.named_child(i) else {
                continue;
            };
            match c.kind() {
                "identifier" => {
                    out.insert(node_text(c, src).into_owned());
                }
                "covariant_type_parameter" | "contravariant_type_parameter" => {
                    out.insert(field_text(c, "name", src));
                }
                "type_parameters" => stack.push(c),
                _ => {}
            }
        }
    }
    out
}

/// Names this language's kinds in Go's init order and stores its masks (see `kinds`).
pub(super) fn register_kinds() {
    SCALA_CALL_KINDS
        .get_or_init(|| arborist_grammars::scala::language().kind_mask(&["call_expression"]));
}

#[cfg(test)]
#[path = "tests/scala.rs"]
mod scala_tests;
