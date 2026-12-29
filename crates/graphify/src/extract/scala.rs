//! Port of `scala.go`. Filled by graphify-rs-ihc.36.
//!
//! Go recurses on input depth in `scalaItem` (braced packages), `scalaNested`, `scalaTypeParams`,
//! `scalaBounds` and `scalaTypeRefs`; each is ported with an explicit stack in the same visit
//! order (plan hazard "Stack depth").

use crate::fasthash::{HashMap, HashSet};
use std::sync::OnceLock;

use arborist::Node;

use super::builder::{Builder, line, node_text, parse_root, recv_text, walk_kinds};
use super::extract::{Def, Result};
use super::golang::field_text;
use super::lua::child_by_kind;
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
        for i in 0..root.child_count() {
            if let Some(n) = root.child(i) {
                b.scala_item(n, &local, src);
            }
        }
        b.flush_nested_calls();
        scala_drop_imported(&mut b.res, root, &local, src);
        b.scala_lexical_refs(root, src);
        b.res
    })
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
                    self.scala_extension(n, local, &HashSet::default(), src)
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
        self.scala_ids.insert(n.start_byte(), type_id.clone());

        let body = n.child_by_field_name("body");
        let skip = scala_type_params(n, &scala_nested(body, src), src);
        self.scala_bases(&type_id, n, src);
        self.scala_class_refs(&type_id, n, &skip, src);
        let Some(body) = body else {
            return;
        };
        // #938: what a nested type must not look up, and whether a base can bring it a name.
        let mut hidden = skip.clone();
        hidden.extend(scala_aliases(body, src));
        let open = scala_brings_names(n, body);
        for i in 0..body.child_count() {
            let Some(m) = body.child(i) else { continue };
            self.nested.scope = name.clone();
            match m.kind() {
                "val_definition" | "var_definition" => {
                    self.scala_type_refs(&type_id, m.child_by_field_name("type"), &skip, src);
                }
                // D-226, upstream #2052: `self: A with B =>` requires A and B (not the type
                // itself); a bare `self =>` names nothing.
                "self_type" => {
                    let mut own = skip.clone();
                    own.insert(name.clone());
                    let t = m.named_child(1);
                    self.scala_type_refs_as(&type_id, t, &own, "requires", src);
                }
                "type_definition" => {
                    // `type F[A] = Map[A, B]`: A is the alias's own parameter.
                    let own = scala_type_params(m, &skip, src);
                    self.scala_type_refs(&type_id, m.child_by_field_name("type"), &own, src);
                }
                _ => {}
            }
            if m.kind() == "extension_definition" {
                self.scala_extension(m, local, &skip, src);
                continue;
            }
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
                self.scala_nested_type(m, &type_id, &name, &hidden, open, src);
                continue;
            }
            self.scala_member(&type_id, &name, m, &skip, false, src);
        }
    }

    /// #938: the bases and class-parameter types of a nested type, marked `scoped`: the name
    /// alone is no evidence, so the resolver binds it only in the file or package of the type.
    /// No qualified name and no name in `skip` is looked up.
    fn scala_nested_refs(&mut self, id: &str, n: Node<'_>, skip: &HashSet<String>, src: &[u8]) {
        let at = self.res.type_refs.len();
        self.scala_bases(id, n, src);
        self.scala_class_refs(id, n, skip, src);
        let qualified = scala_qualified(n, src);
        let refs = self.res.type_refs.split_off(at);
        let refs = refs
            .into_iter()
            .filter(|r| !skip.contains(&*r.name) && !qualified.contains(&*r.name));
        self.res.type_refs.extend(refs.map(|mut r| {
            r.scoped = true;
            r
        }));
    }

    /// #985: an edge to each type that a nested type, or a method of one, names and that a
    /// template body around it declares: a sibling, or one further out. It is in this file, so
    /// the resolver, which knows no nested type, is not asked.
    fn scala_lexical_refs(&mut self, root: Node<'_>, src: &[u8]) {
        let is_type = |c: &Node<'_>| {
            matches!(
                c.kind(),
                "class_definition"
                    | "object_definition"
                    | "trait_definition"
                    | "enum_definition"
                    | "given_definition"
            )
        };
        // (a type, the types declared around it, the type parameters around it, nested or not)
        let mut stack = Vec::new();
        let mut tops: Vec<Node<'_>> = (0..root.child_count())
            .filter_map(|i| root.child(i))
            .collect();
        while let Some(n) = tops.pop() {
            if is_type(&n) {
                stack.push((n, HashMap::default(), HashSet::default(), false));
            } else if n.kind() == "package_clause"
                && let Some(body) = n.child_by_field_name("body")
            {
                tops.extend((0..body.child_count()).filter_map(|i| body.child(i)));
            }
        }
        stack.reverse();
        while let Some((n, around, params, nested)) = stack.pop() {
            let params = scala_type_params(n, &params, src);
            let Some(id) = self.scala_ids.get(&n.start_byte()).cloned() else {
                continue;
            };
            if nested {
                let at = self.res.type_refs.len();
                self.scala_bases(&id, n, src);
                self.scala_class_refs(&id, n, &params, src);
                let mut skip = scala_qualified(n, src);
                skip.extend(params.iter().cloned());
                self.scala_bind_lexical(at, &around, &skip);
            }
            let Some(body) = n.child_by_field_name("body") else {
                continue;
            };
            let members: Vec<Node<'_>> = (0..body.child_count())
                .filter_map(|i| body.child(i))
                .collect();
            let mut visible: HashMap<String, String> = around;
            for m in &members {
                // An `object` declares no type of its name.
                if is_type(m)
                    && m.kind() != "object_definition"
                    && let Some(id) = self.scala_ids.get(&m.start_byte())
                {
                    visible.insert(scala_type_name(*m, src), id.clone());
                }
            }
            for name in scala_aliases(body, src) {
                visible.remove(&name);
            }
            for m in members.into_iter().rev() {
                if is_type(&m) {
                    stack.push((m, visible.clone(), params.clone(), true));
                } else if nested && let Some(mid) = self.scala_ids.get(&m.start_byte()).cloned() {
                    let at = self.res.type_refs.len();
                    self.scala_signature(&mid, m, &params, src);
                    self.scala_bind_lexical(at, &visible, &HashSet::default());
                }
            }
        }
    }

    /// Takes the references from `at` on: an edge for each whose name `visible` holds and
    /// `skip` does not, nothing for the others.
    fn scala_bind_lexical(
        &mut self,
        at: usize,
        visible: &HashMap<String, String>,
        skip: &HashSet<String>,
    ) {
        for r in self.res.type_refs.split_off(at) {
            let Some(target) = visible.get(&*r.name) else {
                continue;
            };
            if skip.contains(&*r.name) || *target == *r.from_id {
                continue;
            }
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
        outer: &HashSet<String>,
        open: bool,
        src: &[u8],
    ) {
        let name = scala_type_name(n, src);
        if name.is_empty() {
            return;
        }
        let type_id = self.child_id(outer_id, &name);
        let path = format!("{outer_path}.{name}");
        self.nested.add_type(&path);
        self.add_node(&type_id, &name, line(n));
        self.scala_ids.insert(n.start_byte(), type_id.clone());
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
        // The owner's type parameters and nested types, and this type's own name, are not refs.
        let mut known = scala_nested(body, src);
        known.extend(outer.iter().cloned());
        known.insert(name.clone());
        let skip = scala_type_params(n, &known, src);
        if !open {
            self.scala_nested_refs(&type_id, n, &skip, src);
        }
        let Some(body) = body else { return };
        let mut hidden = skip.clone();
        hidden.extend(scala_aliases(body, src));
        let open = open || scala_brings_names(n, body);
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
                self.scala_nested_type(m, &type_id, &path, &hidden, open, src);
            } else {
                self.scala_member(&type_id, &name, m, &skip, true, src);
            }
        }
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
        self.scala_ids.insert(m.start_byte(), mid.clone());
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
        outer: &HashSet<String>,
        src: &[u8],
    ) {
        let recv = scala_extension_receiver(n, src).filter(|r| local.contains(r));
        let skip = scala_type_params(n, outer, src);
        for i in 0..n.child_count() {
            let Some(m) = n.child(i) else { continue };
            match &recv {
                Some(r) => {
                    let type_id = self.id(&[r]);
                    self.scala_member(&type_id, r, m, &skip, false, src);
                }
                None if m.kind() == "function_definition" => self.scala_func(m, &skip, src),
                None => {}
            }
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
                        if record {
                            self.call_recv(caller_id, &name, &recv, line(c));
                        }
                    }
                }
                _ => {}
            }
            true
        });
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
            let t = gostd::strings::trim_space(&t);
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

/// The last name of each qualified name in the bases and the `derives` clause of `n`.
fn scala_qualified(n: Node<'_>, src: &[u8]) -> HashSet<String> {
    let mut out = HashSet::default();
    let mut stack: Vec<Node<'_>> = n
        .child_by_field_name("extend")
        .into_iter()
        .chain(child_by_kind(n, "derives_clause"))
        .collect();
    while let Some(c) = stack.pop() {
        if matches!(c.kind(), "stable_type_identifier" | "field_expression") {
            let last = c.named_child_count().checked_sub(1);
            if let Some(last) = last.and_then(|i| c.named_child(i)) {
                out.insert(node_text(last, src).into_owned());
            }
        } else if c.kind() != "arguments" {
            push_named_rev(&mut stack, c);
        }
    }
    out
}

/// Whether the members of the type `n` can see names that its body does not declare.
fn scala_brings_names(n: Node<'_>, body: Node<'_>) -> bool {
    n.child_by_field_name("extend").is_some() || child_by_kind(body, "self_type").is_some()
}

/// The names of the `type` members of a template body.
fn scala_aliases<'a>(body: Node<'a>, src: &'a [u8]) -> impl Iterator<Item = String> + 'a {
    (0..body.named_child_count())
        .filter_map(move |i| body.named_child(i))
        .filter(|c| c.kind() == "type_definition")
        .map(|c| field_text(c, "name", src))
}

/// #938: drops the `scoped` references that an import of the file can give another meaning: a
/// name that it writes, and, after a wildcard, a name that the file does not declare.
fn scala_drop_imported(res: &mut Result, root: Node<'_>, local: &HashSet<String>, src: &[u8]) {
    if !res.type_refs.iter().any(|t| t.scoped) {
        return;
    }
    let (mut names, mut wildcard) = (HashSet::default(), false);
    let mut stack = vec![(root, false)];
    while let Some((n, imported)) = stack.pop() {
        let imported = imported || n.kind() == "import_declaration";
        if imported {
            match n.kind() {
                "identifier" | "type_identifier" => {
                    names.insert(node_text(n, src).into_owned());
                }
                "namespace_wildcard" => wildcard = true,
                _ => {}
            }
        }
        stack.extend(
            (0..n.named_child_count())
                .filter_map(|i| n.named_child(i))
                .map(|c| (c, imported)),
        );
    }
    res.type_refs.retain(|t| {
        !t.scoped || !names.contains(&*t.name) && (!wildcard || local.contains(&*t.name))
    });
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
