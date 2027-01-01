//! Port of `kotlin.go`: top-level functions, types (class/interface/enum/object) with their
//! methods, imports, and call edges out of a .kt/.kts file. Kotlin interfaces and enum classes
//! are both `class_declaration` nodes; objects are `object_declaration`. Methods nested in a type
//! body are scoped under the type.

use crate::fasthash::{HashMap, HashSet};
use std::borrow::Cow;
use std::sync::{LazyLock, OnceLock};

use arborist::Node;

use super::bound_calls::Bound;
use super::builder::{
    Builder, Climber, climb, full_recv_text, line, node_text, parse_root, short_text, walk_kinds,
};
use super::extract::{Def, INDIRECT_RECV, Result};
use super::golang::field_text;
use super::kotlin_calls::{KtFile, KtNames, KtSig, call_line, lambda_call};
use super::kotlin_chains::{KtChains, Site};
use super::resolve::MD_BUILTIN_GLOBALS;
use crate::idutil::make_id;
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
    /// #864: in an anonymous object, the names that the function around it binds.
    names: Option<&'a KtNames>,
    /// #864: the name of the type, in the companion object of it.
    companion: Option<&'a str>,
    /// #864: the type parameters of the type itself.
    generic: HashSet<String>,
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
    KT_CALL_KINDS.get_or_init(|| {
        arborist_grammars::kotlin::language().kind_mask(&["call_expression", "callable_reference"])
    });
}

/// Go `extractKotlin`: `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_kotlin(rel: &str, src: &[u8]) -> Option<Result> {
    let blanked = kt_blank_backing_fields(src);
    let src = blanked.as_deref().unwrap_or(src);
    parse_root(src, arborist_grammars::kotlin::language(), |root| {
        let mut b = Builder::new(rel);
        b.kt_file = KtFile::new(root, src);
        b.kt_chains = KtChains::new(root, src);
        b.kt_top(root, false, src);
        let ids = std::mem::take(&mut b.kt_ids);
        b.flush_bound_calls(&ids, &HashSet::default());
        b.res
    })
}

/// Upstream `_normalize_kotlin_explicit_backing_fields` (#866): `src` with the keyword of each
/// explicit backing field (a line `field = ...`, Kotlin 2.2) that is in an `ERROR` node blanked, when
/// it parses with no error then. The grammar does not know them and loses the rest of the file.
pub(super) fn kt_blank_backing_fields(src: &[u8]) -> Option<Vec<u8>> {
    let lang = arborist_grammars::kotlin::language();
    let mut at = 0;
    let mut fields: Vec<(usize, usize)> = Vec::new(); // row, byte of `field`
    for (row, l) in src.split(|b| *b == b'\n').enumerate() {
        let blank = |l: &[u8]| l.iter().take_while(|b| matches!(b, b' ' | b'\t')).count();
        let indent = blank(l);
        if let Some(rest) = l[indent..].strip_prefix(b"field")
            && rest[blank(rest)..].starts_with(b"=")
        {
            fields.push((row, at + indent));
        }
        at += l.len() + 1;
    }
    if fields.is_empty() {
        return None;
    }
    crate::ts::parse(src, lang, |root| {
        let mut stack = vec![root];
        let mut errors = Vec::new();
        while let Some(n) = stack.pop() {
            if n.kind() == "ERROR" {
                errors.push(n.start_position().row as usize..=n.end_position().row as usize);
            } else if n.has_error() {
                stack.extend(kt_children(n));
            }
        }
        fields.retain(|(row, _)| errors.iter().any(|e| e.contains(row)));
    })?;
    if fields.is_empty() {
        return None;
    }
    let mut out = src.to_vec();
    for (_, at) in fields {
        out[at..at + b"field".len()].fill(b' ');
    }
    let clean = crate::ts::parse(&out, lang, |root| !root.has_error())?;
    clean.then_some(out)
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
                "type_alias" => self.kt_alias(n, true, src),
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
        // D-566: `fun Fallback.icon()`.
        let kids = kt_children(n);
        if let Some(dot) = kids.iter().position(|c| c.kind() == ".")
            && let Some(t) = dot.checked_sub(1).map(|i| kids[i])
        {
            let ovl = format!("e\t{id}\t{}", kt_type_name(t, src));
            self.res.java_ovl.push(ovl);
        }
        self.kt_signature(&id, n, &HashSet::default(), src);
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
        // D-564: the bare superclass of a class with secondary constructors is known by its kind.
        if kt_children(n).iter().any(|c| c.kind() == "class") {
            self.res.java_ovl.push(format!("t\t{type_id}"));
        }
        // The names of the outermost type hold those nested at any depth.
        let nested = outer.map_or_else(
            || {
                let mut names = HashSet::default();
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
            names: outer.and_then(|o| o.names),
            companion: None,
            generic: list_type_params(n, "type_parameters", &HashSet::default(), src).into_owned(),
        };
        let skip = &*scope.skip;
        self.kt_supertypes(&type_id, n, skip, src);
        self.kt_annotations(&type_id, n, true, src);
        self.kt_class_params(&type_id, n, skip, src);
        // A bare call in class-level code of a class with a supertype could bind to an inherited
        // member the extractor cannot see; the resolver's D-106 guard looks at the caller's
        // owner, which for a type is its file, so emit none rather than a provably wrong edge.
        let bare = kt_first(n, "delegation_specifiers").is_none();

        self.kt_body(n, err, &name, bare, &scope, src);
        if outer.is_some() {
            for d in &mut self.res.defs[first..] {
                d.nested = true;
            }
        }
    }

    /// The members declared in the body of the type `n` of `scope`, labelled with `name`.
    fn kt_body(
        &mut self,
        n: Node<'_>,
        err: bool,
        name: &str,
        bare: bool,
        scope: &KtScope<'_>,
        src: &[u8],
    ) {
        let (type_id, skip) = (scope.id, &*scope.skip);
        for i in 0..n.child_count() {
            let Some(body) = n.child(i) else { continue };
            if body.kind() != "class_body" && body.kind() != "enum_class_body" {
                continue;
            }
            for j in 0..body.child_count() {
                let Some(m) = body.child(j) else { continue };
                match m.kind() {
                    "function_declaration" => {
                        self.kt_member(type_id, if err { "" } else { name }, m, scope, src);
                    }
                    "property_declaration" => {
                        self.kt_property(type_id, m, skip, src);
                        self.kt_calls_in(m, Some(m), type_id, bare, Some(scope), src);
                    }
                    "anonymous_initializer" => {
                        self.kt_calls_in(m, Some(m), type_id, bare, Some(scope), src)
                    }
                    "class_declaration" | "object_declaration" => {
                        self.kt_type(m, err, Some(scope), src);
                    }
                    "type_alias" => self.kt_alias(m, false, src),
                    "enum_entry" => self.kt_enum_entry(type_id, m, scope, src),
                    "companion_object" => {
                        // Its members belong to the enclosing type.
                        let scope = &KtScope {
                            outer: scope.outer,
                            depth: scope.depth,
                            id: type_id,
                            skip: Cow::Borrowed(skip),
                            props: scope.props.clone(),
                            names: scope.names,
                            companion: Some(name),
                            generic: HashSet::default(),
                        };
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
                                        self.kt_companion_fun(type_id, name, p, scope, src);
                                    }
                                    "property_declaration" => {
                                        self.kt_property(type_id, p, skip, src);
                                        self.kt_calls_in(
                                            p,
                                            Some(p),
                                            type_id,
                                            bare,
                                            Some(scope),
                                            src,
                                        );
                                    }
                                    "anonymous_initializer" => {
                                        self.kt_calls_in(
                                            p,
                                            Some(p),
                                            type_id,
                                            bare,
                                            Some(scope),
                                            src,
                                        );
                                    }
                                    "class_declaration" | "object_declaration" => {
                                        self.kt_type(p, err, Some(scope), src);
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

    /// D-124: a `typealias` is a type node. A file-level one (`top`) references the types its
    /// target names (upstream #6221).
    fn kt_alias(&mut self, n: Node<'_>, top: bool, src: &[u8]) {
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
        if top {
            self.kt_alias_target(&id, &name, n, src);
        }
    }

    /// The `references` of the alias `name`, when its target is a plain or nullable type.
    fn kt_alias_target(&mut self, id: &str, name: &str, n: Node<'_>, src: &[u8]) {
        let typed = |k: &str| matches!(k, "user_type" | "nullable_type");
        fn find<'t>(n: Node<'t>, want: &dyn Fn(&str) -> bool) -> Option<Node<'t>> {
            (0..n.named_child_count())
                .filter_map(|i| n.named_child(i))
                .find(|c| want(c.kind()))
        }
        let Some(mut target) = find(n, &typed) else {
            return;
        };
        if target.kind() == "nullable_type" {
            let Some(inner) = find(target, &|k| k == "user_type") else {
                return;
            };
            target = inner;
        }
        // `other.Repository` must not bind to a local `Repository`.
        if (0..target.child_count()).any(|i| target.child(i).is_some_and(|c| c.kind() == ".")) {
            return;
        }
        let mut skip =
            list_type_params(n, "type_parameters", &HashSet::default(), src).into_owned();
        skip.insert(name.to_string());
        let first = self.res.type_refs.len();
        self.kt_type_refs(id, Some(target), &skip, src);
        let outer = kt_split(&kt_type_path(target, src)).1.to_string();
        let mut outer_seen = false;
        for r in &mut self.res.type_refs[first..] {
            r.loc = line(n);
            // The walk records the outer type first.
            if !outer_seen && *r.name == *outer {
                outer_seen = true;
            } else {
                r.context = "generic_arg".into();
            }
        }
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
        let mid = self.kt_overload_id(
            self.child_id(owner_id, &mname),
            owner_id,
            &mname,
            KtSig::of(
                m,
                scope.companion.is_some(),
                list_type_params(m, "type_parameters", &scope.generic, src).into_owned(),
                src,
            ),
        );
        self.kt_ids.insert(m.start_byte(), mid.clone());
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

    /// D-564: the id of the method `sig` of a name whose plain id is `mid`. The first overload keeps
    /// that, a later one is keyed by its signature; `java_ovl` lists the group as Java's (D-128),
    /// and the signature of each.
    fn kt_overload_id(&mut self, mid: String, owner_id: &str, name: &str, sig: KtSig) -> String {
        // ponytail: a scan of the file's methods per overload; an index if a file has thousands
        let head = format!("s\t{mid}\t");
        let first = (self.seen.contains(&mid))
            .then(|| self.res.java_ovl.iter().find(|s| s.starts_with(&head)))
            .flatten()
            .and_then(|s| KtSig::parse(s));
        let Some((_, first)) = first else {
            self.res.java_ovl.push(sig.line(&mid));
            return mid;
        };
        let key = sig.key();
        if key == first.key() {
            return mid;
        }
        let id = self.child_id(owner_id, &format!("{name}({key})"));
        if !self.seen.contains(&id) {
            let head = format!("m {mid} {mid} ");
            if !self.res.java_ovl.iter().any(|s| s.starts_with(&head)) {
                self.res.java_ovl.push(head + &first.arity());
            }
            let ovl = &mut self.res.java_ovl;
            ovl.push(format!("m {mid} {id} {}", sig.arity()));
            ovl.push(sig.line(&id));
        }
        id
    }

    /// D-202: a companion `fun` is a method of the enclosing type, but upstream draws no edge
    /// from it to that type (`make(v): Box = Box(v)`): its refs are dropped here, its calls in
    /// [`Self::kt_calls_in`].
    fn kt_companion_fun(
        &mut self,
        type_id: &str,
        type_name: &str,
        m: Node<'_>,
        scope: &KtScope<'_>,
        src: &[u8],
    ) {
        let (nd, nt) = (self.res.defs.len(), self.res.type_refs.len());
        self.kt_member(type_id, "", m, scope, src);
        // The method; the rest is what anonymous objects in it declare.
        let Some(d) = self.res.defs.get_mut(nd) else {
            return;
        };
        d.is_static = true;
        let id = d.id;
        let mut i = 0;
        self.res.type_refs.retain(|t| {
            i += 1;
            i <= nt || t.name != type_name || t.from_id != id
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
        // D-181: upstream `extract.py:1431-1433` makes no edge for a wildcard import. D-566: the
        // resolver looks a type up in the package, as Java's `w spec` (D-166).
        if (0..n.child_count()).any(|i| n.child(i).is_some_and(|c| c.kind() == "*")) {
            if let Some(p) =
                kt_first(n, "qualified_identifier").or_else(|| kt_first(n, "identifier"))
            {
                let wild = format!("w {}", node_text(p, src));
                self.res.java_ovl.push(wild);
            }
            return;
        }
        for i in 0..n.child_count() {
            let Some(c) = n.child(i) else { continue };
            if c.kind() == "qualified_identifier" || c.kind() == "identifier" {
                self.imp(&node_text(c, src), line(n));
                // `import a.B as C`: the name follows the path.
                if let (Some(im), Some(alias)) = (
                    self.res.imps.last_mut(),
                    (i + 1..n.child_count())
                        .filter_map(|j| n.child(j))
                        .find(|c| c.kind() == "identifier"),
                ) {
                    im.binds.push(node_text(alias, src).into_owned());
                }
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
        let own;
        let names = match scope.and_then(|s| s.names) {
            Some(names) => names,
            None => {
                own = KtNames::new(fun, src);
                &own
            }
        };
        // Past the depth of a type node an anonymous object has none either.
        let depth = scope.map_or(0, |s| s.depth + 1);
        let anon = match kt_body(fun) {
            Some(body) if depth < KT_DEEP => kt_literals(body),
            _ => Vec::new(),
        };
        self.kt_calls_of(
            fun,
            kt_body(fun),
            caller_id,
            true,
            scope,
            (names, &anon),
            src,
        );
        for n in anon {
            self.kt_anon(n, fun, caller_id, depth, scope, names, src);
        }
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
        let own;
        let names = match scope.and_then(|s| s.names) {
            Some(names) => names,
            None => {
                own = KtNames::new(fun, src);
                &own
            }
        };
        self.kt_calls_of(fun, body, caller_id, bare, scope, (names, &[]), src);
    }

    /// [`Self::kt_calls_in`] without the calls in the bodies of the anonymous objects `anon`. No
    /// edge for a name that a parameter, a local or a type written in `fun` hides (D-564).
    #[allow(clippy::too_many_arguments)]
    fn kt_calls_of(
        &mut self,
        fun: Node<'_>,
        body: Option<Node<'_>>,
        caller_id: &str,
        bare: bool,
        scope: Option<&KtScope<'_>>,
        (names, anon): (&KtNames, &[Node<'_>]),
        src: &[u8],
    ) {
        let mask = *KT_CALL_KINDS
            .get()
            .expect("kinds::register_kinds not called before extract_kotlin");
        // D-202: a companion `fun` has no call of its type.
        let owner = (scope.and_then(|s| s.companion)).filter(|_| fun.kind().starts_with("fun"));
        // Only the functions of a companion are in scope inside it.
        let in_companion = scope.is_some_and(|s| s.companion.is_some());
        let none = HashSet::default();
        let outer = scope.map_or(&none, |s| &*s.skip);
        // The trailing lambdas around a call that is still to come, by its bytes.
        let mut wrapped: HashMap<(u32, u32), usize> = HashMap::default();
        let skip: Vec<_> = (anon.iter())
            .filter_map(|n| kt_first(*n, "class_body"))
            .map(|b| b.start_byte()..b.end_byte())
            .collect();
        let Some(body) = body else { return };
        let mut climber = None;
        walk_kinds(Some(body), mask, |c| {
            let i = skip.partition_point(|r| r.end <= c.start_byte());
            if skip.get(i).is_some_and(|r| r.start <= c.start_byte()) {
                return true;
            }
            if c.kind() == "callable_reference" {
                // D-566: `::name`, a function handed over to be called later.
                let parts: Vec<_> = kt_children(c)
                    .into_iter()
                    .filter(|n| n.is_named())
                    .collect();
                if let [name] = parts[..]
                    && name.kind() == "identifier"
                    && !names.binds(&node_text(name, src), c)
                {
                    let name = node_text(name, src);
                    if in_companion {
                        let ovl = format!("c\t{}\tc\t0", self.res.calls.len());
                        self.res.java_ovl.push(ovl);
                    }
                    self.call_recv(caller_id, &name, INDIRECT_RECV, line(c));
                }
                return true;
            }
            let lambdas = wrapped.remove(&(c.start_byte(), c.end_byte()));
            let lambdas = lambdas.unwrap_or(0);
            if let Some(call) = lambda_call(c) {
                wrapped.insert((call.start_byte(), call.end_byte()), lambdas + 1);
            }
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
            let calls = self.res.calls.len();
            let mut companion = in_companion;
            match callee.kind() {
                "identifier" if !bare => {}
                // Upstream binds no bare call to a builtin global's name (`set(x)`).
                "identifier" if MD_BUILTIN_GLOBALS.contains(&&*node_text(callee, src)) => {}
                "identifier" => {
                    let name = node_text(callee, src);
                    if owner != Some(&*name)
                        && !names.hides(&name, (c, lambdas), fun, &self.kt_file, outer, src)
                    {
                        self.call(caller_id, &name, line(c));
                    }
                }
                "navigation_expression" => {
                    if let Some(nm) = kt_nav_name(callee)
                        && owner != Some(&*node_text(nm, src))
                    {
                        // D-1201: the resolver binds nothing for a call on a call result.
                        let site = Site {
                            names,
                            property: &|p| scope.and_then(|s| s.declared(p)).cloned(),
                            call: c,
                        };
                        let name = node_text(nm, src);
                        if let Some(value) = callee.named_child(0)
                            && let Some(decl) = self.kt_chains.target(value, &name, &site, src)
                        {
                            self.bound.push(Bound {
                                caller: caller_id.to_string(),
                                decl,
                                name: name.into_owned(),
                                loc: line(c),
                                call: None,
                            });
                        }
                        let mut recv = full_recv_text(Some(callee), Some(nm), src);
                        // D-566: `!rule.ready()` parses as `(!rule).ready()`: a prefix operator is
                        // applied to the result.
                        let operand = recv.trim_start_matches(['!', '-', '+', ' ']);
                        if operand.starts_with(gostd::unicode::is_letter) {
                            recv = operand.to_string();
                        }
                        if recv.starts_with("super<") {
                            recv.retain(|c| !gostd::unicode::is_space(c));
                        }
                        // graphify-rs-0gc.91 (D-105): a receiver with a declared type binds as
                        // that type.
                        let t = match recv.strip_prefix("this.") {
                            // The property of the innermost type, whatever a local shadows (#563).
                            // Whether there is such a property comes first: the climb costs more.
                            Some(p) => (scope.and_then(|s| s.props.get(p)))
                                .filter(|_| {
                                    let climber = climber
                                        .get_or_insert_with(|| Climber::new(body, climb(body)));
                                    kt_this_is_the_type(&climber.climb(c), src)
                                })
                                .cloned(),
                            None => {
                                let end = recv.find(|c: char| {
                                    !(gostd::unicode::is_letter(c)
                                        || gostd::unicode::is_number(c)
                                        || c == '_')
                                });
                                let head = &recv[..end.unwrap_or(recv.len())];
                                let t = match names.receiver(head, c) {
                                    Some(t) => Some(t.to_string()),
                                    None => scope.and_then(|s| s.declared(head)).cloned(),
                                };
                                // A value hides the object or class of its name.
                                // One of the first name of `pkg.Type` hides the package (D-566).
                                if t.as_ref().is_some_and(|t| t.is_empty() || end.is_some())
                                    && recv.split('.').any(kt_upper)
                                {
                                    return true;
                                }
                                t.filter(|_| end.is_none())
                            }
                        };
                        if let Some(t) = t.filter(|t| !t.is_empty()) {
                            recv = t;
                            companion = false;
                        } else if recv.rsplit('.').next().is_some_and(kt_upper) {
                            companion = true;
                        }
                        let recv = short_text(recv);
                        self.call_recv(caller_id, &node_text(nm, src), &recv, line(c));
                    }
                }
                _ => {}
            }
            if self.res.calls.len() > calls {
                let place = (companion, names.in_lambda(c));
                let call = call_line(calls, (c, lambdas), place, src);
                self.res.java_ovl.push(call);
            }
            true
        });
    }

    /// D-564: a node for the anonymous object `n` in the function `fun`, as upstream: labelled with
    /// its first supertype, contained by the function, with its bases and members. Its defs are
    /// `nested`: no name alone reaches them.
    #[allow(clippy::too_many_arguments)]
    fn kt_anon(
        &mut self,
        n: Node<'_>,
        fun: Node<'_>,
        fun_id: &str,
        depth: usize,
        outer: Option<&KtScope<'_>>,
        names: &KtNames,
        src: &[u8],
    ) {
        let loc = line(n);
        let base = kt_first(n, "delegation_specifiers")
            .and_then(|l| kt_first(l, "delegation_specifier"))
            .and_then(|s| {
                kt_first(s, "user_type").or_else(|| kt_first(s.named_child(0)?, "user_type"))
            })
            .map(|t| kt_split(&kt_type_path(t, src)).1.to_string());
        let label = base.unwrap_or_else(|| format!("object@{loc}"));
        // A second one of the same type on the same line gets a salted id.
        let id = self.claim(
            make_id(&[fun_id, &format!("object:{label}"), &loc.to_string()]),
            &format!("{fun_id}\0{}", n.start_byte()),
        );
        self.add_node(&id, &label, loc);
        self.res.edges.push(Edge {
            source: fun_id.into(),
            target: (&id).into(),
            relation: Relation::CONTAINS,
            confidence: Confidence::EXTRACTED,
            source_file: self.src,
            source_location: loc,
            ..Edge::default()
        });
        let defs = self.res.defs.len();
        self.res.defs.push(Def {
            id: (&id).into(),
            // No name that a Kotlin file can write.
            name: "object".into(),
            file: (&self.file).into(),
            inner: true,
            ..Def::default()
        });
        let none = HashSet::default();
        let around = outer.map_or(&none, |o| &*o.skip);
        let scope = KtScope {
            outer,
            depth,
            id: &id,
            skip: list_type_params(fun, "type_parameters", around, src),
            props: kt_props(n, src),
            names: Some(names),
            companion: None,
            generic: HashSet::default(),
        };
        let refs = self.res.type_refs.len();
        self.kt_supertypes(&id, n, &scope.skip, src);
        // Upstream reads no type arguments here.
        let mut i = 0;
        self.res.type_refs.retain(|t| {
            i += 1;
            i <= refs || t.relation != "references"
        });
        self.kt_body(n, false, &label, true, &scope, src);
        for d in &mut self.res.defs[defs..] {
            d.nested = true;
        }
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
        let mut seen = HashSet::default();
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
            if field {
                self.kt_prop_name(type_id, p, src);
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
            self.kt_prop_name(type_id, v, src);
        }
        self.kt_type_refs(type_id, t, skip, src);
        self.kt_annotations(type_id, p, true, src);
    }

    /// D-566: the property `d` of a type hides the object and the function of its name.
    fn kt_prop_name(&mut self, type_id: &str, d: Node<'_>, src: &[u8]) {
        let ovl = format!("v\t{type_id}\t{}", kt_entry_name(d, src));
        self.res.java_ovl.push(ovl);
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
    if name.is_empty() {
        return;
    }
    if ty.is_empty() || KT_BUILTIN.contains(kt_split(&ty).1) {
        // It still hides the object or class of its name (#864).
        if kt_upper(&name) {
            m.insert(name, String::new());
        }
        return;
    }
    let clash = m.get(&name).is_some_and(|o| *o != ty);
    m.insert(name, if clash { String::new() } else { ty });
}

/// graphify-rs-0gc.91 (D-105): the declared types of the properties of the type `t`.
fn kt_props(t: Node<'_>, src: &[u8]) -> HashMap<String, String> {
    let mut out = HashMap::default();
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

/// graphify-rs-0gc.91 (D-105): the type `t` that a parameter or local declares, or "" when that is
/// none that a call can bind to.
pub(super) fn kt_receiver_type(t: Option<Node<'_>>, src: &[u8]) -> String {
    let ty = t.map(|t| kt_type_name(t, src)).unwrap_or_default();
    if KT_BUILTIN.contains(kt_split(&ty).1) {
        return String::new();
    }
    ty
}

/// The outermost anonymous objects of the function body `body`, in source order. Upstream stops
/// at a local function.
fn kt_literals(body: Node<'_>) -> Vec<Node<'_>> {
    let mut out = Vec::new();
    let mut stack = vec![body];
    while let Some(n) = stack.pop() {
        match n.kind() {
            "function_declaration" => {}
            "object_literal" => out.push(n),
            _ => stack.extend(kt_children(n).into_iter().rev()),
        }
    }
    out
}

/// Whether `this` below the nodes `ups`, the nearest first, is the enclosing class or object: not
/// an anonymous object, a companion object, the receiver of an extension function or that of a
/// scope function (#563).
fn kt_this_is_the_type(ups: &[Node<'_>], src: &[u8]) -> bool {
    for (i, x) in ups.iter().enumerate() {
        match x.kind() {
            "object_literal" | "companion_object" => return false,
            // `fun Foo.bar()`: the receiver is followed by a dot.
            "function_declaration"
                if (0..x.child_count()).any(|i| x.child(i).is_some_and(|c| c.kind() == ".")) =>
            {
                return false;
            }
            "lambda_literal" if kt_rebinds_this(*x, &ups[i + 1..], src) => return false,
            "class_declaration" | "object_declaration" => return true,
            _ => {}
        }
    }
    true
}

/// Whether the lambda below `ups` is that of `o.apply`, `o.run` or `with(o)`: `this` in it is `o`.
// ponytail: the standard scope functions by name; a DSL builder with a receiver still passes
fn kt_rebinds_this(lambda: Node<'_>, ups: &[Node<'_>], src: &[u8]) -> bool {
    let Some(call) = ups.iter().find(|x| x.kind() == "call_expression") else {
        return false;
    };
    kt_rebinds(&src[call.start_byte() as usize..lambda.start_byte() as usize])
}

/// Whether a lambda with `head` of its call before it rebinds `this`.
pub(super) fn kt_rebinds(head: &[u8]) -> bool {
    let head = head.trim_ascii_end();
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
pub(super) fn kt_nav_name(n: Node<'_>) -> Option<Node<'_>> {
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
pub(super) fn kt_type_path(t: Node<'_>, src: &[u8]) -> String {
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

/// The children of `n`.
pub(super) fn kt_children<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    let mut out = Vec::new();
    n.children(&mut out);
    out
}

/// Go `ktFirst`: the first named child of `n` of the given kind.
pub(super) fn kt_first<'t>(n: Node<'t>, kind: &str) -> Option<Node<'t>> {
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
pub(super) static KT_BUILTIN: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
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
#[path = "tests/kotlin_calls.rs"]
mod kotlin_calls_tests;

#[cfg(test)]
#[path = "tests/upstream_kotlin_java.rs"]
mod upstream_kotlin_java_tests;
