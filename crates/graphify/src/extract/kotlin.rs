//! Port of `kotlin.go`: top-level functions, types (class/interface/enum/object) with their
//! methods, imports, and call edges out of a .kt/.kts file. Kotlin interfaces and enum classes
//! are both `class_declaration` nodes; objects are `object_declaration`. Methods nested in a type
//! body are scoped under the type.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, OnceLock};

use arborist::Node;

use super::builder::{Builder, line, node_text, parse_root, recv_text, walk_kinds};
use super::extract::{Def, Result};
use super::golang::field_text;
use super::resolve::MD_BUILTIN_GLOBALS;
use crate::model::{Confidence, Edge, Relation};

/// A type as its members see it.
struct KtScope<'a> {
    /// D-394: the type it is nested in.
    outer: Option<&'a KtScope<'a>>,
    /// How many types are around it.
    depth: usize,
    id: &'a str,
    /// The names that have no ref in it.
    skip: Cow<'a, HashSet<String>>,
    /// The declared types of its properties, see [`kt_props`].
    props: HashMap<String, String>,
}

/// D-394: the depth from which a nested type is no node of its own (see `kt_deep_init`): each id
/// repeats those of all the types around it.
const KT_DEEP: usize = 64;

impl KtScope<'_> {
    /// The declared type of the property `name` of the nearest type that has one.
    fn declared(&self, name: &str) -> Option<&String> {
        std::iter::successors(Some(self), |s| s.outer).find_map(|s| s.props.get(name))
    }
}

/// Go `ktCallKinds`, named by [`register_kinds`].
static KT_CALL_KINDS: OnceLock<u32> = OnceLock::new();

/// Names this language's kinds in Go's init order and stores its masks (see `kinds`).
pub(super) fn register_kinds() {
    KT_CALL_KINDS
        .get_or_init(|| arborist_grammars::kotlin::language().kind_mask(&["call_expression"]));
}

/// Go `extractKotlin`: `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_kotlin(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, arborist_grammars::kotlin::language(), |root| {
        let mut b = Builder::new(rel);
        b.kt_top(root, false, src);
        b.res
    })
}

impl Builder {
    /// The top-level declarations under `parent`. Upstream's generic walk also recurses into an
    /// `ERROR` node (`engine.py:12596`), so a type that tree-sitter left in one (`actual interface
    /// Sink`) is found too. D-202: the methods of such a type, and a companion `fun`, carry
    /// upstream's own `.name()` label, so the node is a label match and no `labels differ`.
    fn kt_top(&mut self, parent: Node<'_>, err: bool, src: &[u8]) {
        for i in 0..parent.child_count() {
            let Some(n) = parent.child(i) else { continue };
            match n.kind() {
                "function_declaration" => self.kt_func(n, src),
                "class_declaration" | "object_declaration" => self.kt_type(n, err, None, src),
                "type_alias" => self.kt_alias(n, src),
                // graphify-rs-0gc.43 (D-110): a top-level initializer belongs to the file.
                "property_declaration" => {
                    let file_id = self.file_id.clone();
                    self.kt_calls_in(n, Some(n), &file_id, true, None, src);
                }
                "import" => self.kt_import(n, src),
                "package_header" => self.res.go_pkg = super::java::jvm_package(n, src),
                "ERROR" => self.kt_top(n, true, src),
                _ => {}
            }
        }
    }

    /// Go `ktFunc`.
    fn kt_func(&mut self, n: Node<'_>, src: &[u8]) {
        let name = field_text(n, "name", src);
        if name.is_empty() {
            return;
        }
        let id = self.id(&[&name]);
        self.def(&id, &name, &format!("{name}()"), line(n));
        self.kt_signature(&id, n, &HashSet::new(), src);
        self.kt_calls(n, &id, None, src);
    }

    /// Go `ktType` records a class/interface/enum/object and the methods declared in its body.
    /// Both `class_body` and `enum_class_body` hold `function_declaration` members directly.
    /// D-394: `outer` is the type a nested one is declared in.
    fn kt_type(&mut self, n: Node<'_>, err: bool, outer: Option<&KtScope<'_>>, src: &[u8]) {
        let name = field_text(n, "name", src);
        if name.is_empty() {
            return;
        }
        if let Some(o) = outer.filter(|o| o.depth >= KT_DEEP) {
            return self.kt_deep_init(o.id, n, src);
        }
        let first = self.res.defs.len();
        let type_id = match outer {
            None => {
                let id = self.id(&[&name]);
                self.def(&id, &name, &name, line(n));
                id
            }
            Some(o) => {
                let id = self.child_id(o.id, &name);
                self.add_node(&id, &name, line(n));
                self.res.edges.push(Edge {
                    source: o.id.into(),
                    target: (&id).into(),
                    relation: Relation::CONTAINS,
                    confidence: Confidence::EXTRACTED,
                    source_file: self.src,
                    source_location: line(n),
                    ..Edge::default()
                });
                self.res.defs.push(Def {
                    id: (&id).into(),
                    name: (&name).into(),
                    file: (&self.file).into(),
                    ..Def::default()
                });
                id
            }
        };
        let d = &mut self.res.defs[first];
        d.is_static = n.kind() == "object_declaration";
        d.inner = kt_first(n, "modifiers").is_some_and(|m| {
            (0..m.named_child_count())
                .filter_map(|i| m.named_child(i))
                .any(|c| node_text(c, src) == "inner")
        });
        // The names of the outermost type hold those nested at any depth.
        let nested = outer.map_or_else(
            || {
                let mut names = HashSet::new();
                kt_nested_types(n, src, &mut names);
                Cow::Owned(names)
            },
            |o| Cow::Borrowed(&*o.skip),
        );
        let scope = KtScope {
            outer,
            depth: outer.map_or(0, |o| o.depth + 1),
            id: &type_id,
            skip: list_type_params(n, "type_parameters", &nested, src),
            props: kt_props(n, src),
        };
        let skip = &*scope.skip;
        self.kt_supertypes(&type_id, n, skip, src);
        self.kt_annotations(&type_id, n, true, src);
        self.kt_class_params(&type_id, n, skip, src);
        // A bare call in class-level code of a class with a supertype could bind to an inherited
        // member the extractor cannot see; the resolver's D-106 guard looks at the caller's
        // owner, which for a type is its file, so emit none rather than a provably wrong edge.
        let bare = kt_first(n, "delegation_specifiers").is_none();

        for i in 0..n.child_count() {
            let Some(body) = n.child(i) else { continue };
            if body.kind() != "class_body" && body.kind() != "enum_class_body" {
                continue;
            }
            for j in 0..body.child_count() {
                let Some(m) = body.child(j) else { continue };
                match m.kind() {
                    "function_declaration" => {
                        self.kt_member(&type_id, if err { "" } else { &name }, m, &scope, src);
                    }
                    "property_declaration" => {
                        self.kt_property(&type_id, m, skip, src);
                        self.kt_calls_in(m, Some(m), &type_id, bare, Some(&scope), src);
                    }
                    "anonymous_initializer" => {
                        self.kt_calls_in(m, Some(m), &type_id, bare, Some(&scope), src)
                    }
                    "class_declaration" | "object_declaration" => {
                        self.kt_type(m, err, Some(&scope), src);
                    }
                    "type_alias" => self.kt_alias(m, src),
                    "enum_entry" => self.kt_enum_entry(&type_id, m, &scope, src),
                    "companion_object" => {
                        // Its members belong to the enclosing type.
                        for k in 0..m.named_child_count() {
                            let Some(cb) = m.named_child(k) else { continue };
                            if cb.kind() != "class_body" {
                                continue;
                            }
                            for l in 0..cb.named_child_count() {
                                let Some(p) = cb.named_child(l) else { continue };
                                match p.kind() {
                                    // D-198: a companion `fun` is a method of the enclosing type.
                                    "function_declaration" => {
                                        self.kt_companion_fun(&type_id, &name, p, &scope, src);
                                    }
                                    "property_declaration" => {
                                        self.kt_property(&type_id, p, skip, src);
                                        self.kt_calls_in(
                                            p,
                                            Some(p),
                                            &type_id,
                                            bare,
                                            Some(&scope),
                                            src,
                                        );
                                    }
                                    "anonymous_initializer" => {
                                        self.kt_calls_in(
                                            p,
                                            Some(p),
                                            &type_id,
                                            bare,
                                            Some(&scope),
                                            src,
                                        );
                                    }
                                    "class_declaration" | "object_declaration" => {
                                        self.kt_type(p, err, Some(&scope), src);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if outer.is_some() {
            for d in &mut self.res.defs[first..] {
                d.nested = true;
            }
        }
    }

    /// D-110: a type nested in `owner_id` deeper than [`KT_DEEP`] gets a node only when its
    /// `init {}` blocks or property initializers (or those of a type nested in it) hold a call: it
    /// is the caller of them.
    fn kt_deep_init(&mut self, owner_id: &str, n: Node<'_>, src: &[u8]) {
        let name = field_text(n, "name", src);
        let Some(body) = kt_class_body(n).filter(|_| kt_has_init_calls(n) && !name.is_empty())
        else {
            return;
        };
        let id = self.child_id(owner_id, &name);
        self.add_node(&id, &name, line(n));
        self.res.edges.push(Edge {
            source: owner_id.into(),
            target: (&id).into(),
            relation: Relation::CONTAINS,
            confidence: Confidence::EXTRACTED,
            source_file: self.src,
            source_location: line(n),
            ..Edge::default()
        });
        let bare = kt_first(n, "delegation_specifiers").is_none();
        for m in kt_members(body) {
            match m.kind() {
                "property_declaration" | "anonymous_initializer" => {
                    self.kt_calls_in(m, Some(m), &id, bare, None, src);
                }
                "class_declaration" | "object_declaration" => self.kt_deep_init(&id, m, src),
                _ => {}
            }
        }
    }

    /// D-124: a `typealias` is a type node; its right-hand side is not walked.
    fn kt_alias(&mut self, n: Node<'_>, src: &[u8]) {
        // The grammar may name the alias by field or leave it as the first identifier.
        let mut name = field_text(n, "name", src);
        if name.is_empty() {
            name = kt_first(n, "identifier")
                .map_or_else(String::new, |c| node_text(c, src).into_owned());
        }
        if name.is_empty() {
            return;
        }
        let id = self.id(&[&name]);
        self.def(&id, &name, &name, line(n));
    }

    /// Go `ktMember` records a method scoped under `owner_id` (a type or an enum entry with an
    /// anonymous body), labelled `ownerName.method()`, registered under the bare method name.
    fn kt_member(
        &mut self,
        owner_id: &str,
        owner_name: &str,
        m: Node<'_>,
        scope: &KtScope<'_>,
        src: &[u8],
    ) {
        let mname = field_text(m, "name", src);
        if mname.is_empty() {
            return;
        }
        let mid = self.child_id(owner_id, &mname);
        self.add_node(&mid, &format!("{owner_name}.{mname}()"), line(m));
        self.res.edges.push(Edge {
            source: owner_id.into(),
            target: (&mid).into(),
            relation: Relation::METHOD,
            confidence: Confidence::EXTRACTED,
            source_file: self.src,
            source_location: line(m),
            ..Edge::default()
        });
        self.res.defs.push(Def {
            id: (&mid).into(),
            name: mname.into(),
            file: (&self.file).into(),
            extension: (0..m.child_count()).any(|i| m.child(i).is_some_and(|c| c.kind() == ".")),
            ..Def::default()
        });
        self.kt_signature(&mid, m, &scope.skip, src);
        self.kt_calls(m, &mid, Some(scope), src);
    }

    /// D-202: a companion `fun` is a method of the enclosing type, but upstream draws no edge
    /// from it to that type (`make(v): Box = Box(v)`), so those calls and refs are dropped.
    fn kt_companion_fun(
        &mut self,
        type_id: &str,
        type_name: &str,
        m: Node<'_>,
        scope: &KtScope<'_>,
        src: &[u8],
    ) {
        let (nc, nt) = (self.res.calls.len(), self.res.type_refs.len());
        let nd = self.res.defs.len();
        self.kt_member(type_id, "", m, scope, src);
        for d in &mut self.res.defs[nd..] {
            d.is_static = true;
        }
        let texts = &self.res.call_text;
        let mut i = 0;
        self.res.calls.retain(|c| {
            i += 1;
            i <= nc || texts[c.callee as usize] != type_name
        });
        let mut i = 0;
        self.res.type_refs.retain(|t| {
            i += 1;
            i <= nt || t.name != type_name
        });
    }

    /// Go `ktEnumEntry` records an enum entry as a `case_of` the enum type; an entry's anonymous
    /// class body contributes its methods to the entry.
    fn kt_enum_entry(&mut self, type_id: &str, n: Node<'_>, scope: &KtScope<'_>, src: &[u8]) {
        let cname = kt_entry_name(n, src);
        if cname.is_empty() {
            return;
        }
        let cid = self.child_id(type_id, &cname);
        self.add_node(&cid, &cname, line(n));
        self.res.edges.push(Edge {
            source: type_id.into(),
            target: (&cid).into(),
            relation: Relation::CASE_OF,
            confidence: Confidence::EXTRACTED,
            source_file: self.src,
            source_location: line(n),
            ..Edge::default()
        });
        for i in 0..n.child_count() {
            let Some(body) = n.child(i) else { continue };
            if body.kind() != "class_body" {
                continue;
            }
            for j in 0..body.child_count() {
                if let Some(m) = body.child(j)
                    && m.kind() == "function_declaration"
                {
                    self.kt_member(&cid, &cname, m, scope, src);
                }
            }
        }
    }

    /// Go `ktImport` records the dotted path of an `import` directive as an import spec.
    fn kt_import(&mut self, n: Node<'_>, src: &[u8]) {
        // D-181: upstream `extract.py:1431-1433` makes no edge for a wildcard import.
        if (0..n.child_count()).any(|i| n.child(i).is_some_and(|c| c.kind() == "*")) {
            return;
        }
        for i in 0..n.child_count() {
            let Some(c) = n.child(i) else { continue };
            if c.kind() == "qualified_identifier" || c.kind() == "identifier" {
                self.imp(&node_text(c, src), line(n));
                return;
            }
        }
    }

    /// Go `ktCalls` walks a function body and records each call site: `f()` by the identifier,
    /// `x.f()` by the trailing member name with its receiver.
    fn kt_calls(
        &mut self,
        fun: Node<'_>,
        caller_id: &str,
        scope: Option<&KtScope<'_>>,
        src: &[u8],
    ) {
        self.kt_calls_in(fun, kt_body(fun), caller_id, true, scope, src);
    }

    /// graphify-rs-0gc.43 (D-110): `kt_calls` over `body`, the part of `fun` that runs: a
    /// function body, or an `init {}` block or property initializer, with the class as caller.
    /// `bare` false drops a bare `f()` call (see `kt_type`). `scope` is the type around `fun`.
    fn kt_calls_in(
        &mut self,
        fun: Node<'_>,
        body: Option<Node<'_>>,
        caller_id: &str,
        bare: bool,
        scope: Option<&KtScope<'_>>,
        src: &[u8],
    ) {
        let mask = *KT_CALL_KINDS
            .get()
            .expect("kinds::register_kinds not called before extract_kotlin");
        let declared = kt_declared_types(fun, body, src);
        walk_kinds(body, mask, |c| {
            let Some(mut callee) = c.child(0) else {
                return true;
            };
            // D-135 (upstream #5312): `!isEmpty()` parses as `(!isEmpty)()`; the call is the
            // operand's.
            while callee.kind() == "unary_expression" {
                let Some(a) = callee.child_by_field_name("argument") else {
                    return true;
                };
                callee = a;
            }
            match callee.kind() {
                "identifier" if !bare => {}
                // Upstream binds no bare call to a builtin global's name (`set(x)`).
                "identifier" if MD_BUILTIN_GLOBALS.contains(&&*node_text(callee, src)) => {}
                "identifier" => self.call(caller_id, &node_text(callee, src), line(c)),
                "navigation_expression" => {
                    if let Some(nm) = kt_nav_name(callee) {
                        let mut recv = recv_text(Some(callee), Some(nm), src);
                        // graphify-rs-0gc.91 (D-105): a receiver with a declared type binds as
                        // that type.
                        let t = match recv.strip_prefix("this.") {
                            // The property of the innermost type, whatever a local shadows (#563).
                            Some(p) if kt_this_is_the_type(c, src) => {
                                scope.and_then(|s| s.props.get(p))
                            }
                            Some(_) => None,
                            None => declared.get(&recv).or_else(|| scope?.declared(&recv)),
                        };
                        if let Some(t) = t.filter(|t| !t.is_empty()).cloned() {
                            recv = t;
                        }
                        self.call_recv(caller_id, &node_text(nm, src), &recv, line(c));
                    }
                }
                _ => {}
            }
            true
        });
    }

    /// Go `ktTypeRefs` records a reference from `id` to each type `t` names, generic arguments
    /// included. Builtins and names in `skip` give nothing.
    fn kt_type_refs(&mut self, id: &str, t: Option<Node<'_>>, skip: &HashSet<String>, src: &[u8]) {
        let Some(t) = t else { return };
        match t.kind() {
            "integral_literal" | "boolean_literal" => {}
            "user_type" => {
                let path = kt_type_path(t, src);
                let (q, name) = kt_split(&path);
                if !skip.contains(name)
                    && !KT_BUILTIN.contains(name)
                    && !JAVA_BUILTIN.contains(name)
                {
                    self.ref_q(id, name, "references", q, line(t));
                }
                self.kt_type_args(id, t, skip, src);
            }
            _ => {
                for i in 0..t.named_child_count() {
                    if let Some(c) = t.named_child(i)
                        && c.kind() != "identifier"
                    {
                        self.kt_type_refs(id, Some(c), skip, src);
                    }
                }
            }
        }
    }

    /// Go `ktTypeArgs` records the types in the `type_arguments` of the user_type `t`.
    fn kt_type_args(&mut self, id: &str, t: Node<'_>, skip: &HashSet<String>, src: &[u8]) {
        for i in 0..t.named_child_count() {
            let Some(args) = t.named_child(i) else {
                continue;
            };
            if args.kind() != "type_arguments" {
                continue;
            }
            for j in 0..args.named_child_count() {
                let Some(a) = args.named_child(j) else {
                    continue;
                };
                if a.kind() != "type_projection" {
                    self.kt_type_refs(id, Some(a), skip, src);
                    continue;
                }
                for k in 0..a.named_child_count() {
                    self.kt_type_refs(id, a.named_child(k), skip, src);
                }
            }
        }
    }

    /// Go `ktSupertypes` records the delegation specifiers of a type: a constructor call is a
    /// superclass, anything else an interface. A builtin base still gets a stub.
    fn kt_supertypes(&mut self, type_id: &str, n: Node<'_>, skip: &HashSet<String>, src: &[u8]) {
        for i in 0..n.named_child_count() {
            let Some(list) = n.named_child(i) else {
                continue;
            };
            if list.kind() != "delegation_specifiers" {
                continue;
            }
            for j in 0..list.named_child_count() {
                let Some(spec) = list.named_child(j) else {
                    continue;
                };
                let mut relation = "implements";
                let mut ut = None;
                let mut k = 0;
                while k < spec.named_child_count() && ut.is_none() {
                    if let Some(c) = spec.named_child(k) {
                        match c.kind() {
                            "constructor_invocation" => {
                                relation = "inherits";
                                ut = kt_first(c, "user_type");
                            }
                            "user_type" => ut = Some(c),
                            "explicit_delegation" => ut = kt_first(c, "user_type"),
                            _ => {}
                        }
                    }
                    k += 1;
                }
                let Some(ut) = ut else { continue };
                let path = kt_type_path(ut, src);
                let (q, name) = kt_split(&path);
                self.ref_q(type_id, name, relation, q, line(ut));
                self.kt_type_args(type_id, ut, skip, src);
            }
        }
    }

    /// Go `ktAnnotations` records the annotations in the modifiers of declaration `n`, and with
    /// `lits` the class literals in their arguments, once per name.
    fn kt_annotations(&mut self, id: &str, n: Node<'_>, lits: bool, src: &[u8]) {
        let Some(mods) = kt_first(n, "modifiers") else {
            return;
        };
        let mut seen = HashSet::new();
        let before = self.res.type_refs.len();
        for i in 0..mods.named_child_count() {
            let Some(a) = mods.named_child(i) else {
                continue;
            };
            if a.kind() != "annotation" {
                continue;
            }
            for j in 0..a.named_child_count() {
                let mut ut = a.named_child(j);
                let mut ci = None;
                if let Some(c) = ut
                    && c.kind() == "constructor_invocation"
                {
                    ci = Some(c);
                    ut = kt_first(c, "user_type");
                }
                let Some(ut) = ut.filter(|u| u.kind() == "user_type") else {
                    continue;
                };
                let path = kt_type_path(ut, src);
                let (q, name) = kt_split(&path);
                if !name.is_empty() && !seen.contains(name) {
                    self.ref_q(id, name, "references", q, line(a));
                    seen.insert(name.to_string());
                }
                if lits && let Some(args) = ci.and_then(|c| kt_first(c, "value_arguments")) {
                    self.kt_class_literals(id, args, &mut seen, src);
                }
            }
        }
        for r in &mut self.res.type_refs[before..] {
            r.context = "attribute".into();
        }
    }

    /// Go `ktClassLiterals` records the types of the `T::class` under `n` not in `seen`. Go
    /// recurses on the expression depth; this walks the same preorder with a stack.
    fn kt_class_literals(&mut self, id: &str, n: Node<'_>, seen: &mut HashSet<String>, src: &[u8]) {
        let mut stack = vec![n];
        while let Some(n) = stack.pop() {
            if n.kind() == "navigation_expression" && n.child_count() >= 3 {
                let mut lhs = None;
                let (mut colons, mut class) = (false, false);
                for i in 0..n.child_count() {
                    let Some(c) = n.child(i) else { continue };
                    if c.kind() == "::" {
                        colons = true;
                    } else if colons && c.kind() == "identifier" && node_text(c, src) == "class" {
                        class = true;
                    } else if !colons && c.is_named() {
                        lhs = Some(c);
                    }
                }
                if colons
                    && class
                    && let Some(lhs) = lhs
                {
                    let text = node_text(lhs, src);
                    let (q, name) = kt_split(kt_unpackaged(&text));
                    if !name.is_empty()
                        && !seen.contains(name)
                        && !KT_BUILTIN.contains(name)
                        && !JAVA_BUILTIN.contains(name)
                    {
                        seen.insert(name.to_string());
                        self.ref_q(id, name, "references", q, line(n));
                    }
                    continue;
                }
            }
            for i in (0..n.named_child_count()).rev() {
                if let Some(c) = n.named_child(i) {
                    stack.push(c);
                }
            }
        }
    }

    /// Go `ktClassParams` records the types and annotations of the val and var parameters of a
    /// primary constructor.
    fn kt_class_params(&mut self, type_id: &str, n: Node<'_>, skip: &HashSet<String>, src: &[u8]) {
        let Some(pc) = kt_first(n, "primary_constructor") else {
            return;
        };
        let Some(list) = kt_first(pc, "class_parameters") else {
            return;
        };
        for i in 0..list.named_child_count() {
            let Some(p) = list.named_child(i) else {
                continue;
            };
            if p.kind() != "class_parameter" {
                continue;
            }
            let mut field = false;
            for j in 0..p.child_count() {
                if p.child(j)
                    .is_some_and(|c| c.kind() == "val" || c.kind() == "var")
                {
                    field = true;
                }
            }
            if let Some(t) = kt_type_of(p)
                && field
            {
                self.kt_type_refs(type_id, Some(t), skip, src);
                self.kt_annotations(type_id, p, true, src);
            }
        }
    }

    /// Go `ktProperty` records the type and annotations of a property.
    fn kt_property(&mut self, type_id: &str, p: Node<'_>, skip: &HashSet<String>, src: &[u8]) {
        let mut t = kt_type_of(p);
        if let Some(v) = kt_first(p, "variable_declaration") {
            t = kt_type_of(v);
        }
        self.kt_type_refs(type_id, t, skip, src);
        self.kt_annotations(type_id, p, true, src);
    }

    /// Go `ktSignature` records the parameter and return types and the annotations of function
    /// `fun`; `skip` holds the type parameters of the enclosing type.
    fn kt_signature(&mut self, id: &str, fun: Node<'_>, skip: &HashSet<String>, src: &[u8]) {
        let skip = list_type_params(fun, "type_parameters", skip, src);
        let (mut after_params, mut after_colon) = (false, false);
        for i in 0..fun.child_count() {
            let Some(c) = fun.child(i) else { continue };
            if c.kind() == "function_value_parameters" {
                after_params = true;
                for j in 0..c.named_child_count() {
                    if let Some(p) = c.named_child(j)
                        && p.kind() == "parameter"
                    {
                        self.kt_type_refs(id, kt_type_of(p), &skip, src);
                    }
                }
            } else if after_params && c.kind() == ":" {
                after_colon = true;
            } else if after_colon && c.is_named() {
                self.kt_type_refs(id, Some(c), &skip, src);
                after_colon = false;
                after_params = false;
            }
        }
        self.kt_annotations(id, fun, false, src);
    }
}

/// graphify-rs-0gc.91 (D-105): the type `t` of the declaration `d` goes to `m` under its name, or
/// "" when the name has another type there.
fn kt_put(m: &mut HashMap<String, String>, d: Node<'_>, t: Option<Node<'_>>, src: &[u8]) {
    let (name, ty) = (
        kt_entry_name(d, src),
        t.map(|t| kt_type_name(t, src)).unwrap_or_default(),
    );
    if name.is_empty() || ty.is_empty() || KT_BUILTIN.contains(kt_split(&ty).1) {
        return;
    }
    let clash = m.get(&name).is_some_and(|o| *o != ty);
    m.insert(name, if clash { String::new() } else { ty });
}

/// graphify-rs-0gc.91 (D-105): the declared types of the properties of the type `t`.
fn kt_props(t: Node<'_>, src: &[u8]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut kids = Vec::new();
    if let Some(list) =
        kt_first(t, "primary_constructor").and_then(|pc| kt_first(pc, "class_parameters"))
    {
        list.named_children(&mut kids);
        for &p in &kids {
            if p.kind() == "class_parameter"
                && (0..p.child_count()).any(|j| {
                    p.child(j)
                        .is_some_and(|c| c.kind() == "val" || c.kind() == "var")
                })
            {
                kt_put(&mut out, p, kt_type_of(p), src);
            }
        }
    }
    if let Some(body) = kt_first(t, "class_body") {
        kids.clear();
        body.named_children(&mut kids);
        for &p in &kids {
            if p.kind() == "property_declaration"
                && let Some(v) = kt_first(p, "variable_declaration")
            {
                kt_put(&mut out, v, kt_type_of(v), src);
            }
        }
    }
    out
}

/// graphify-rs-0gc.91 (D-105): the declared type of each parameter and local of a function. A name
/// declared twice with different types at one level has none; a local hides a parameter, which
/// hides a property ([`KtScope::declared`]).
fn kt_declared_types(fun: Node<'_>, body: Option<Node<'_>>, src: &[u8]) -> HashMap<String, String> {
    fn locals(n: Node<'_>, m: &mut HashMap<String, String>, src: &[u8]) {
        for i in 0..n.named_child_count() {
            let Some(c) = n.named_child(i) else { continue };
            if c.kind() == "property_declaration"
                && let Some(v) = kt_first(c, "variable_declaration")
            {
                kt_put(m, v, kt_type_of(v), src);
            }
            locals(c, m, src);
        }
    }
    let mut out = HashMap::new();
    for i in 0..fun.child_count() {
        let Some(c) = fun.child(i) else { continue };
        if c.kind() != "function_value_parameters" {
            continue;
        }
        for j in 0..c.named_child_count() {
            if let Some(p) = c.named_child(j)
                && p.kind() == "parameter"
            {
                kt_put(&mut out, p, kt_type_of(p), src);
            }
        }
    }
    let mut level = HashMap::new();
    if let Some(b) = body {
        locals(b, &mut level, src);
    }
    out.extend(level);
    out
}

/// Whether `this` at `n` is the enclosing class or object: not an anonymous object, a companion
/// object, the receiver of an extension function or that of a scope function (#563).
fn kt_this_is_the_type(n: Node<'_>, src: &[u8]) -> bool {
    let mut p = n.parent();
    while let Some(x) = p {
        match x.kind() {
            "object_literal" | "companion_object" => return false,
            // `fun Foo.bar()`: the receiver is followed by a dot.
            "function_declaration"
                if (0..x.child_count()).any(|i| x.child(i).is_some_and(|c| c.kind() == ".")) =>
            {
                return false;
            }
            "lambda_literal" if kt_rebinds_this(x, src) => return false,
            "class_declaration" | "object_declaration" => return true,
            _ => {}
        }
        p = x.parent();
    }
    true
}

/// Whether the lambda is that of `o.apply`, `o.run` or `with(o)`: `this` in it is `o`.
// ponytail: the standard scope functions by name; a DSL builder with a receiver still passes
fn kt_rebinds_this(lambda: Node<'_>, src: &[u8]) -> bool {
    let mut p = lambda.parent();
    while let Some(x) = p.filter(|x| x.kind() != "call_expression") {
        p = x.parent();
    }
    let Some(call) = p else { return false };
    let head = src[call.start_byte() as usize..lambda.start_byte() as usize].trim_ascii_end();
    head.starts_with(b"with(") || [&b".apply"[..], b".run"].iter().any(|f| head.ends_with(f))
}

/// graphify-rs-0gc.91: the name of the type `t` stands for (`Foo?` and `a.Foo<B>` are `Foo`),
/// after the types that qualify it (D-394: `Box.Item`).
fn kt_type_name(t: Node<'_>, src: &[u8]) -> String {
    if t.kind() == "user_type" {
        return kt_type_path(t, src);
    }
    (0..t.named_child_count())
        .filter_map(|i| t.named_child(i))
        .find(|c| matches!(c.kind(), "user_type" | "nullable_type" | "type_reference"))
        .map(|c| kt_type_name(c, src))
        .unwrap_or_default()
}

/// Go `ktEntryName`: an enum entry's first identifier child.
fn kt_entry_name(n: Node<'_>, src: &[u8]) -> String {
    for i in 0..n.child_count() {
        if let Some(c) = n.child(i)
            && (c.kind() == "simple_identifier" || c.kind() == "identifier")
        {
            return node_text(c, src).into_owned();
        }
    }
    String::new()
}

/// Go `ktBody`: the `function_body` child of a function_declaration, or `None` for an
/// abstract/interface method.
fn kt_body(fun: Node<'_>) -> Option<Node<'_>> {
    (0..fun.child_count())
        .filter_map(|i| fun.child(i))
        .find(|c| c.kind() == "function_body")
}

/// Go `ktNavName`: the trailing member name of a navigation_expression (`a.b.c` -> `c`), its
/// last identifier child.
fn kt_nav_name(n: Node<'_>) -> Option<Node<'_>> {
    (0..n.child_count())
        .filter_map(|i| n.child(i))
        .rfind(|c| c.kind() == "identifier")
}

/// graphify-rs-0gc.43: whether a type's `init {}` blocks or property initializers, or those of a
/// type nested in it, hold a call.
fn kt_has_init_calls(n: Node<'_>) -> bool {
    let mask = *KT_CALL_KINDS
        .get()
        .expect("kinds::register_kinds not called before extract_kotlin");
    let Some(body) = kt_class_body(n) else {
        return false;
    };
    kt_members(body).into_iter().any(|m| match m.kind() {
        "property_declaration" | "anonymous_initializer" => {
            let mut hit = false;
            walk_kinds(Some(m), mask, |_| {
                hit = true;
                false
            });
            hit
        }
        "class_declaration" | "object_declaration" => kt_has_init_calls(m),
        _ => false,
    })
}

/// The `class_body` or `enum_class_body` of a type.
fn kt_class_body(n: Node<'_>) -> Option<Node<'_>> {
    kt_first(n, "class_body").or_else(|| kt_first(n, "enum_class_body"))
}

/// The members of a type body, a `companion object` being transparent as upstream treats it.
fn kt_members(body: Node<'_>) -> Vec<Node<'_>> {
    let mut out = Vec::new();
    for m in (0..body.named_child_count()).filter_map(|i| body.named_child(i)) {
        if m.kind() == "companion_object" {
            if let Some(cb) = kt_first(m, "class_body") {
                out.extend((0..cb.named_child_count()).filter_map(|i| cb.named_child(i)));
            }
        } else {
            out.push(m);
        }
    }
    out
}

/// Go `ktNestedTypes` adds the names of the types nested in `n` to `out`. No ref to one
/// is made (D-394), so none may bind to a namesake elsewhere.
fn kt_nested_types(n: Node<'_>, src: &[u8], out: &mut HashSet<String>) {
    for i in 0..n.named_child_count() {
        let Some(body) = n.named_child(i) else {
            continue;
        };
        if !matches!(
            body.kind(),
            "class_body" | "enum_class_body" | "companion_object"
        ) {
            continue;
        }
        kt_nested_types(body, src, out);
        for j in 0..body.named_child_count() {
            if let Some(c) = body.named_child(j)
                && (c.kind() == "class_declaration" || c.kind() == "object_declaration")
            {
                out.insert(field_text(c, "name", src));
                kt_nested_types(c, src, out);
            }
        }
    }
}

/// The path of a user_type without its package and type arguments (`a.b.C<D>.E` -> `C.E`).
fn kt_type_path(t: Node<'_>, src: &[u8]) -> String {
    let segs: Vec<_> = (0..t.named_child_count())
        .filter_map(|i| t.named_child(i))
        .filter(|c| c.kind() == "identifier")
        .map(|c| node_text(c, src))
        .collect();
    kt_unpackaged(&segs.join(".")).to_string()
}

/// D-394: `path` without its package, the segments before the first with an upper-case initial.
fn kt_unpackaged(mut path: &str) -> &str {
    while let Some((head, rest)) = path.split_once('.')
        && !kt_upper(head)
    {
        path = rest;
    }
    path
}

/// D-394: whether the name `s` is written as a type's.
pub(super) fn kt_upper(s: &str) -> bool {
    s.starts_with(gostd::unicode::is_upper)
}

/// The types that qualify the last name of `path`, and that name.
fn kt_split(path: &str) -> (&str, &str) {
    path.rsplit_once('.').unwrap_or(("", path))
}

/// Go `ktTypeOf`: the first type child of `n`.
fn kt_type_of(n: Node<'_>) -> Option<Node<'_>> {
    (0..n.named_child_count())
        .filter_map(|i| n.named_child(i))
        .find(|c| matches!(c.kind(), "user_type" | "nullable_type" | "type_reference"))
}

/// Go `ktFirst`: the first named child of `n` of the given kind.
fn kt_first<'t>(n: Node<'t>, kind: &str) -> Option<Node<'t>> {
    (0..n.named_child_count())
        .filter_map(|i| n.named_child(i))
        .find(|c| c.kind() == kind)
}

/// Go `listTypeParams` (`csharp.go:1031`; private copy until graphify-rs-ihc.28 ports it):
/// `skip` plus the names in the `list_kind` child of `n`.
fn list_type_params<'s>(
    n: Node<'_>,
    list_kind: &str,
    skip: &'s HashSet<String>,
    src: &[u8],
) -> Cow<'s, HashSet<String>> {
    let mut out = Cow::Borrowed(skip);
    for i in 0..n.child_count() {
        let Some(list) = n.child(i) else { continue };
        if list.kind() != list_kind {
            continue;
        }
        for j in 0..list.named_child_count() {
            let Some(p) = list.named_child(j) else {
                continue;
            };
            if let Some(id) = (0..p.named_child_count())
                .filter_map(|k| p.named_child(k))
                .find(|c| c.kind() == "identifier")
            {
                out.to_mut().insert(node_text(id, src).into_owned());
            }
        }
    }
    out
}

/// Go `ktBuiltin`: the kotlin.* type names that give no reference.
static KT_BUILTIN: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    super::python::set(&[
        "Any",
        "Unit",
        "Nothing",
        "Boolean",
        "Byte",
        "Short",
        "Int",
        "Long",
        "Float",
        "Double",
        "Char",
        "String",
        "CharSequence",
        "Number",
        "Comparable",
        "Enum",
        "Annotation",
        "Pair",
        "Triple",
        "Lazy",
        "Function",
        "Throwable",
        "Exception",
        "RuntimeException",
        "Error",
        "IllegalArgumentException",
        "IllegalStateException",
        "NullPointerException",
        "IndexOutOfBoundsException",
        "ClassCastException",
        "NumberFormatException",
        "ArithmeticException",
        "UnsupportedOperationException",
        "NoSuchElementException",
        "ConcurrentModificationException",
        "StackOverflowError",
        "OutOfMemoryError",
        "AssertionError",
        "InterruptedException",
        "Array",
        "List",
        "MutableList",
        "ArrayList",
        "Set",
        "MutableSet",
        "HashSet",
        "LinkedHashSet",
        "Map",
        "MutableMap",
        "HashMap",
        "LinkedHashMap",
        "Collection",
        "MutableCollection",
        "Iterable",
        "MutableIterable",
        "Iterator",
        "MutableIterator",
        "ListIterator",
        "MutableListIterator",
        "Sequence",
        "Comparator",
        "Regex",
        "MatchResult",
        "StringBuilder",
    ])
});

/// Go `javaBuiltin` (`java.go:344`; private copy until graphify-rs-ihc.27 ports it): upstream's
/// list of java.* type names that give no reference.
static JAVA_BUILTIN: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    super::python::set(&[
        "Object",
        "String",
        "CharSequence",
        "StringBuilder",
        "StringBuffer",
        "Number",
        "Byte",
        "Short",
        "Integer",
        "Long",
        "Float",
        "Double",
        "Boolean",
        "Character",
        "Void",
        "Class",
        "Enum",
        "Record",
        "Math",
        "System",
        "Thread",
        "Runnable",
        "Comparable",
        "Iterable",
        "Cloneable",
        "AutoCloseable",
        "Appendable",
        "Readable",
        "Process",
        "ProcessBuilder",
        "Runtime",
        "Package",
        "ThreadLocal",
        "InheritableThreadLocal",
        "Throwable",
        "Exception",
        "RuntimeException",
        "Error",
        "IllegalArgumentException",
        "IllegalStateException",
        "NullPointerException",
        "IndexOutOfBoundsException",
        "ArrayIndexOutOfBoundsException",
        "ClassCastException",
        "NumberFormatException",
        "ArithmeticException",
        "UnsupportedOperationException",
        "InterruptedException",
        "CloneNotSupportedException",
        "SecurityException",
        "StackOverflowError",
        "OutOfMemoryError",
        "AssertionError",
        "Collection",
        "List",
        "ArrayList",
        "LinkedList",
        "Vector",
        "Stack",
        "Set",
        "HashSet",
        "LinkedHashSet",
        "TreeSet",
        "SortedSet",
        "NavigableSet",
        "EnumSet",
        "Map",
        "HashMap",
        "LinkedHashMap",
        "TreeMap",
        "SortedMap",
        "NavigableMap",
        "Hashtable",
        "EnumMap",
        "Properties",
        "Queue",
        "Deque",
        "ArrayDeque",
        "PriorityQueue",
        "Iterator",
        "ListIterator",
        "Comparator",
        "Optional",
        "OptionalInt",
        "OptionalLong",
        "OptionalDouble",
        "Collections",
        "Arrays",
        "Objects",
        "Date",
        "Calendar",
        "Random",
        "UUID",
        "Scanner",
        "StringJoiner",
        "StringTokenizer",
        "BitSet",
        "Spliterator",
        "Locale",
        "NoSuchElementException",
        "ConcurrentModificationException",
        "Stream",
        "IntStream",
        "LongStream",
        "DoubleStream",
        "Collector",
        "Collectors",
        "Function",
        "BiFunction",
        "Consumer",
        "BiConsumer",
        "Supplier",
        "Predicate",
        "BiPredicate",
        "UnaryOperator",
        "BinaryOperator",
        "IntFunction",
        "ToIntFunction",
        "ToLongFunction",
        "ToDoubleFunction",
        "Callable",
        "Future",
        "CompletableFuture",
        "CompletionStage",
        "Executor",
        "ExecutorService",
        "Executors",
        "ScheduledExecutorService",
        "TimeUnit",
        "ConcurrentHashMap",
        "ConcurrentMap",
        "CopyOnWriteArrayList",
        "BlockingQueue",
        "CountDownLatch",
        "Semaphore",
        "CyclicBarrier",
        "AtomicInteger",
        "AtomicLong",
        "AtomicBoolean",
        "AtomicReference",
        "Instant",
        "Duration",
        "Period",
        "LocalDate",
        "LocalTime",
        "LocalDateTime",
        "ZonedDateTime",
        "OffsetDateTime",
        "ZoneId",
        "ZoneOffset",
        "DayOfWeek",
        "Month",
        "Year",
        "Clock",
        "DateTimeFormatter",
        "IOException",
        "UncheckedIOException",
        "FileNotFoundException",
        "File",
        "InputStream",
        "OutputStream",
        "Reader",
        "Writer",
        "BufferedReader",
        "BufferedWriter",
        "InputStreamReader",
        "OutputStreamWriter",
        "FileReader",
        "FileWriter",
        "PrintStream",
        "PrintWriter",
        "ByteArrayInputStream",
        "ByteArrayOutputStream",
        "Serializable",
        "Closeable",
        "Path",
        "Paths",
        "Files",
        "BigDecimal",
        "BigInteger",
    ])
});

#[cfg(test)]
#[path = "tests/kotlin.rs"]
mod kotlin_tests;

#[cfg(test)]
#[path = "tests/upstream_kotlin_java.rs"]
mod upstream_kotlin_java_tests;
