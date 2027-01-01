//! The shared extractor toolkit of `extract.go:329-623`: the per-file builder and the tree
//! helpers every language extractor uses. Shared API.
//!
//! Go keeps every language's per-file state on one `builder`. Here the builder holds only what
//! its own methods read; a language's extra state (Go `goPkgs`, `javaRets`, `cppTParams`, ...)
//! lives in that extractor's own file, beside a `Builder`.
//!
//! Tests: `src/extract/tests/builder.rs`.
//!
//! Extractor convention: `pub(crate) fn extract_<lang>(rel: &str, src: &[u8]) -> Option<Result>`
//! in `src/extract/<go file>.rs`; `None` means the parse budget stopped the parse (Go's
//! `ts.ErrBudget` panic), and `file_from_bytes` then returns the file node with `over_budget`
//! set, as Go's `FileFromBytes` recover does.

use crate::fasthash::{HashMap, HashSet};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::hash_map::Entry;
use std::rc::Rc;

use arborist::{Language, Node, TreeCursor};
use gostd::strings::trim_space;

use super::extract::{Call, DYN_DEFERRED, Def, Imp, Result, TypeRef};
use super::resolve::stub_id;
use crate::idutil::{bound_id, make_id, salt_id};
use crate::model::{
    Confidence, Edge, File, Loc, MEMBER_VALUE, Relation, file_of, line as model_line, rel,
};

/// Go `builder` (`extract.go:352`): the fields its own methods read.
pub(crate) struct Builder {
    /// Go `file`: the slash-relative path.
    pub(crate) file: String,
    /// Go `src`: `file` as edges hold it.
    pub(crate) src: File,
    pub(crate) file_id: String,
    /// The id prefix of the symbols: the file path.
    pub(crate) stem: String,
    pub(crate) res: Result,
    pub(crate) seen: HashSet<String>,
    /// Go `jsNS`: the JS/TS namespace around the walk (read by `id` and `def`).
    pub(crate) js_ns: Option<Rc<JsNs>>,
    /// Go `jsNSDefs`: namespace members, kept if no plain def has the name.
    pub(crate) js_ns_defs: Vec<Def>,
    /// Go `strs`: text -> its number in `res.call_text`.
    strs: HashMap<String, u32>,
    /// Go: the import path of each package name a file imports (`http` -> `net/http`).
    pub(crate) go_imps: HashMap<String, String>,
    /// The generic functions of a Go file: the type one returns may be its type parameter.
    pub(crate) go_generic: HashSet<String>,
    /// The names of the nested Java types in scope.
    pub(crate) java_nested: HashSet<String>,
    /// The anonymous Java classes around the current one.
    pub(super) java_anon: usize,
    /// #938: the nested types and type references of a Scala file.
    pub(super) scala: super::scala::ScalaRefs,
    /// D-263: the type parameters of each Go method that has its own, by its start byte.
    pub(crate) go_method_tparams: HashMap<u32, HashSet<String>>,
    /// D-263: the walk is at the declarations that come back with the type parameters blanked.
    pub(crate) go_late: bool,
    /// The spelling that first took each plain id (D-040); a different spelling is salted.
    claims: RefCell<HashMap<String, String>>,
    /// Every id [`Builder::claim`] gave out -> its spelling (the key of its children).
    raws: RefCell<HashMap<String, String>>,
    /// The stub ids of the first `.0` entries of `res.type_refs`, for [`Builder::member_id`].
    pub(crate) stub_ids: RefCell<(usize, HashSet<String>)>,
    /// D-168: the nested types and method calls of a C# or Scala file.
    pub(crate) nested: super::nested_calls::Nested,
    /// D-1200, D-1201: the calls bound to a method of this file.
    pub(super) bound: Vec<super::bound_calls::Bound>,
    /// The node of each Kotlin method, by the byte of its declaration.
    pub(super) kt_ids: HashMap<u32, String>,
    pub(super) kt_chains: super::kotlin_chains::KtChains,
    /// #864: the types and aliases of a Kotlin file.
    pub(super) kt_file: super::kotlin_calls::KtFile,
    /// D-566: the variables of a Java file.
    pub(super) java_names: std::rc::Rc<super::java::JavaNames>,
    /// D-390: the fields to make nodes of: (owner id, owner name, name, kind, location).
    fields: Vec<(String, String, String, &'static str, Loc)>,
    /// See [`free_id`].
    pub(crate) next_ids: HashMap<String, usize>,
}

/// A JS/TS namespace.
pub(crate) struct JsNs {
    /// The names of the namespaces down to this one, `\0` between them. D-1340: past
    /// [`MAX_NS_PATH`] bytes a hash of them, so ids do not grow with the depth.
    pub(crate) path: String,
    /// The namespace around it.
    pub(crate) up: Option<Rc<JsNs>>,
}

const MAX_NS_PATH: usize = 512;

impl JsNs {
    pub(crate) fn new(name: &str, up: Option<Rc<JsNs>>) -> JsNs {
        let mut path = match &up {
            Some(up) => format!("{}\0{name}", up.path),
            None => name.to_string(),
        };
        if path.len() > MAX_NS_PATH {
            path = salt_id("", &path);
        }
        JsNs { path, up }
    }
}

/// `id`, or when it is taken `id` with `salt`, then with a number too. `next` keeps, for each id
/// that got a number, the one to try first: a name that comes n times is not counted from 1 again
/// each time.
pub(crate) fn free_id(
    next: &mut HashMap<String, usize>,
    id: String,
    salt: &str,
    taken: impl Fn(&str) -> bool,
) -> String {
    if !taken(&id) {
        return id;
    }
    let salted = make_id(&[&id, salt]);
    if !taken(&salted) {
        return salted;
    }
    let n = next.entry(salted).or_insert(2);
    loop {
        let numbered = make_id(&[&id, salt, &n.to_string()]);
        if !taken(&numbered) {
            return numbered;
        }
        *n += 1;
    }
}

impl Builder {
    /// Go `newBuilder`: the file node (`idutil.MakeID(rel)`, label `filepath.Base(rel)`, L1).
    pub(crate) fn new(rel: &str) -> Builder {
        let file_id = make_id(&[rel]);
        let mut b = Builder {
            file: rel.to_string(),
            src: file_of(rel),
            file_id: file_id.clone(),
            stem: rel.to_string(),
            res: Result {
                file: rel.to_string(),
                ..Result::default()
            },
            seen: HashSet::default(),
            js_ns: None,
            js_ns_defs: Vec::new(),
            strs: HashMap::default(),
            go_imps: HashMap::default(),
            go_generic: HashSet::default(),
            java_nested: HashSet::default(),
            java_anon: 0,
            scala: super::scala::ScalaRefs::default(),
            go_method_tparams: HashMap::default(),
            go_late: false,
            claims: RefCell::default(),
            raws: RefCell::default(),
            stub_ids: RefCell::default(),
            nested: super::nested_calls::Nested::default(),
            bound: Vec::new(),
            kt_ids: HashMap::default(),
            kt_chains: super::kotlin_chains::KtChains::default(),
            kt_file: super::kotlin_calls::KtFile::default(),
            java_names: std::rc::Rc::default(),
            fields: Vec::new(),
            next_ids: HashMap::default(),
        };
        b.add_node(&file_id, &gostd::filepath::base(rel), model_line(1));
        b
    }

    /// Go `addNode`: a `code` node once per id.
    pub(crate) fn add_node(&mut self, id: &str, label: &str, loc: Loc) {
        if !self.seen.insert(id.to_string()) {
            return;
        }
        self.res.nodes.push(crate::model::Node {
            id: id.into(),
            label: (*short_label(label)).into(),
            file_type: "code".into(),
            source_file: (&self.file).into(),
            source_location: loc.to_string().into(),
            ..crate::model::Node::default()
        });
    }

    /// D-390: keeps the field `name` of `owner` for [`Builder::flush_fields`].
    pub(crate) fn field(
        &mut self,
        owner_id: &str,
        owner: &str,
        name: &str,
        kind: &'static str,
        loc: Loc,
    ) {
        if !name.is_empty() {
            let f = (owner_id.into(), owner.into(), name.into(), kind, loc);
            self.fields.push(f);
        }
    }

    /// D-390: a node `Owner.name` and a `defines` edge from its owner for each kept field. Last of
    /// all, so each steps aside for every other node of the file. No `Def`: nothing binds to one.
    pub(crate) fn flush_fields(&mut self) {
        // The ids of the stubs the resolver may make for a referenced type.
        let stubs: HashSet<String> = self.res.type_refs.iter().map(stub_id).collect();
        let mut done = HashSet::default();
        for (owner_id, owner, name, kind, loc) in std::mem::take(&mut self.fields) {
            if !done.insert((owner_id.clone(), name.clone())) {
                continue;
            }
            let plain = make_id(&[&owner_id, &name]);
            let label = format!("{owner}.{name}");
            let id = self.value_node(plain, &label, MEMBER_VALUE, kind, loc, &stubs);
            self.res.rust_only.push(id.clone());
            self.res.edges.push(Edge {
                source: owner_id.into(),
                target: id.into(),
                relation: rel("defines"),
                confidence: Confidence::EXTRACTED,
                source_file: self.src,
                source_location: loc,
                ..Edge::default()
            });
        }
    }

    /// D-265: the node, marked `key`, under `plain` or, when that is taken, under `plain` with
    /// `kind` and a number; its id.
    pub(crate) fn value_node(
        &mut self,
        plain: String,
        label: &str,
        key: &str,
        kind: &str,
        loc: Loc,
        stubs: &HashSet<String>,
    ) -> String {
        let taken = |i: &str| self.seen.contains(i) || stubs.contains(i);
        let id = free_id(&mut self.next_ids, plain, kind, taken);
        self.add_node(&id, label, loc);
        if let Some(node) = self.res.nodes.last_mut() {
            node.attributes.insert(key, kind);
        }
        id
    }

    /// The id of a member node (a field, const, var or interface method): `id`, or `id` with
    /// `kind` added when another node of the file already owns it (`make_id` casefolds, so
    /// a field `name` and a method `Name()` share an id). `None` when both are taken.
    pub(crate) fn member_id(&self, id: String, kind: &str) -> Option<String> {
        // The resolver makes the stub of a referenced type that no node of the file defines as
        // `make_id(file, name)` (`make_id(file, "pkg.name")` when qualified); a node with that
        // id would take the stub's place and drop the references to it.
        // The set takes only the references that came since the last call: a file can have
        // thousands of both (#371).
        let (done, stubs) = &mut *self.stub_ids.borrow_mut();
        for t in &self.res.type_refs[*done..] {
            stubs.insert(if t.qual.is_empty() {
                make_id(&[&t.file, &t.name])
            } else {
                make_id(&[&t.file, &format!("{}.{}", t.qual, t.name)])
            });
        }
        *done = self.res.type_refs.len();
        let taken = |i: &str| self.seen.contains(i) || stubs.contains(i);
        if !taken(&id) {
            return Some(id);
        }
        let alt = make_id(&[&id, kind]);
        (!taken(&alt)).then_some(alt)
    }

    /// Go `id`: `make_id(stem, parts...)`, inside a JS namespace `make_id(stem, "ns", ns...,
    /// parts...)`. A name that is all punctuation must not take the file's id: it becomes
    /// `id("blank")`.
    pub(crate) fn id(&self, parts: &[&str]) -> String {
        let (id, raw) = self.id_raw(parts);
        self.claim(id, &raw)
    }

    /// [`Builder::id`] without the claim (D-040): the plain id of `parts`. The late kinds (fields,
    /// enum members, variants, interface signatures, globals) use it and step aside by their own
    /// suffix when a node holds the id; they never take a salted id, and never make an earlier
    /// declaration's spelling the one that gets salted.
    pub(crate) fn plain_id(&self, parts: &[&str]) -> String {
        self.id_raw(parts).0
    }

    /// The plain id, and the spelling to claim it with.
    fn id_raw(&self, parts: &[&str]) -> (String, String) {
        let mut all: Vec<&str> = vec![&self.stem];
        if let Some(ns) = &self.js_ns {
            // ponytail: the "ns" part keeps members off plain ids, a name "ns_x" still collides
            all.push("ns");
            all.extend(ns.path.split('\0'));
        }
        all.extend_from_slice(parts);
        let id = make_id(&all);
        if id == self.file_id {
            // ponytail: every such name in a file shares one node, as before
            return self.id_raw(&["blank"]);
        }
        (id, all[1..].join("\0"))
    }

    /// D-040: `plain` for the spelling `raw` that first takes it; a later, differently spelled
    /// declaration (`_x`/`x`, `Run`/`run`, `Foo.bar`/`foo_bar`) gets `plain` + a hash of its
    /// spelling (upstream `DeclIdRegistry`). The same spelling again is the same id.
    pub(crate) fn claim(&self, plain: String, raw: &str) -> String {
        let raw = &*bound_id(raw);
        let id = match self.claims.borrow_mut().entry(plain.clone()) {
            // The pre-scan gave the plain id to another spelling (public over underscore).
            Entry::Vacant(_) if super::idsalt::preferred(&plain).is_some_and(|p| p != raw) => {
                salt_id(&plain, raw)
            }
            Entry::Vacant(v) => {
                v.insert(raw.to_string());
                plain.clone()
            }
            Entry::Occupied(o) if o.get() == raw => plain.clone(),
            Entry::Occupied(_) => salt_id(&plain, raw),
        };
        // D-263: a declaration that comes back takes no id from one read without it.
        if !self.go_late {
            super::idsalt::note(&plain, raw, &id);
        }
        self.raws.borrow_mut().insert(id.clone(), raw.to_string());
        id
    }

    /// D-263: claims the ids of the members and values so far, which only [`Builder::member_id`]
    /// gave out, for no spelling: a later declaration that differs only by case is salted.
    pub(crate) fn claim_members(&self) {
        let mut claims = self.claims.borrow_mut();
        for id in &self.seen {
            claims.entry(id.clone()).or_default();
        }
    }

    /// The id a claimed `id` has without a salt.
    pub(crate) fn unsalted(&self, id: &str) -> String {
        let raws = self.raws.borrow();
        raws.get(id).map_or_else(
            || id.to_string(),
            |raw| self.plain_id(&raw.split('\0').collect::<Vec<_>>()),
        )
    }

    /// The id of the member `name` of the declaration `owner_id` (a member of a salted owner is
    /// keyed under the salted id, as upstream does).
    pub(crate) fn child_id(&self, owner_id: &str, name: &str) -> String {
        let owner_raw = self
            .raws
            .borrow()
            .get(owner_id)
            .cloned()
            .unwrap_or_default();
        self.claim(make_id(&[owner_id, name]), &format!("{owner_raw}\0{name}"))
    }

    /// A node per enum member and a `case_of` edge from the enum node `enum_id`, upstream's shared
    /// shape (`engine.py:8144` Kotlin, `:7952` Scala, `:8115` PHP, `:7787` C#, `zig.py:110`). The
    /// id is `make_id(enum_id, name)`. `claim` (C#, whose pre-scan salts case-only twins apart,
    /// D-040) routes it through [`Builder::child_id`]; without it (Zig, Scala, PHP) twins fold to
    /// one id. `guard` (Scala, PHP, C#) leaves a member whose id another node already holds with
    /// that node and no edge; Zig has no guard and makes the edge anyway.
    pub(crate) fn enum_member(
        &mut self,
        enum_id: &str,
        name: &str,
        loc: Loc,
        claim: bool,
        guard: bool,
    ) {
        let id = if claim {
            self.child_id(enum_id, name)
        } else {
            make_id(&[enum_id, name])
        };
        if guard && self.seen.contains(&id) {
            return;
        }
        self.add_node(&id, name, loc);
        self.res.edges.push(Edge {
            source: enum_id.into(),
            target: id.into(),
            relation: Relation::CASE_OF,
            confidence: Confidence::EXTRACTED,
            source_file: self.src,
            source_location: loc,
            ..Edge::default()
        });
    }

    /// Go `contains`: a `contains` edge from the file node.
    pub(crate) fn contains(&mut self, child_id: &str, loc: Loc) {
        self.res.edges.push(Edge {
            source: (&self.file_id).into(),
            target: child_id.into(),
            relation: Relation::CONTAINS,
            confidence: Confidence::EXTRACTED,
            source_file: self.src,
            source_location: loc,
            ..Edge::default()
        });
    }

    /// Go `def`: the node, a `contains` edge from the file, and a definition for resolution
    /// (inside a JS namespace, kept aside in `js_ns_defs`).
    pub(crate) fn def(&mut self, id: &str, name: &str, display_label: &str, loc: Loc) {
        self.add_node(id, display_label, loc);
        self.contains(id, loc);
        let d = Def {
            id: id.into(),
            name: name.into(),
            file: (&self.file).into(),
            ..Def::default()
        };
        if self.js_ns.is_some() {
            self.js_ns_defs.push(d);
            return;
        }
        self.res.defs.push(d);
    }

    /// Go `call`: a bare call; nothing when the caller or the callee is empty.
    pub(crate) fn call(&mut self, caller_id: &str, callee: &str, loc: Loc) {
        self.call_recv_text(caller_id, callee, None, loc);
    }

    /// #442: error recovery can put the calls of the next function in `body`'s function.
    pub(crate) fn distrust_broken(&mut self, body: Option<Node<'_>>, caller_id: &str) {
        if body.is_some_and(|b| b.parent().unwrap_or(b).has_error()) {
            self.res.no_recursion.push(caller_id.to_string());
        }
    }

    /// Go `text`: the number of `s` in `res.call_text`, added on first use (0 is `""`).
    pub(crate) fn text(&mut self, s: &str) -> u32 {
        if self.strs.is_empty() {
            self.strs.insert(String::new(), 0);
            self.res.call_text = vec![String::new()];
        }
        if let Some(&i) = self.strs.get(s) {
            return i;
        }
        let i = self.res.call_text.len() as u32;
        self.strs.insert(s.to_string(), i);
        self.res.call_text.push(s.to_string());
        i
    }

    /// Go `callRecv`: a member or qualified call with its receiver text.
    pub(crate) fn call_recv(&mut self, caller_id: &str, callee: &str, recv: &str, loc: Loc) {
        self.call_recv_text(caller_id, callee, Some(recv), loc);
    }

    fn call_recv_text(&mut self, caller_id: &str, callee: &str, recv: Option<&str>, loc: Loc) {
        if callee.is_empty() || caller_id.is_empty() {
            return;
        }
        // Go numbers the caller, then the callee, then the receiver.
        let caller_id = self.text(caller_id);
        let callee = self.text(callee);
        let recv = recv.map_or(0, |r| self.text(r));
        self.res.calls.push(Call {
            caller_id,
            callee,
            loc,
            recv,
        });
    }

    /// Go `typeRef`: a supertype reference for resolve to bind by name.
    pub(crate) fn type_ref(&mut self, from_id: &str, name: &str, relation: &str, loc: Loc) {
        if from_id.is_empty() || name.is_empty() {
            return;
        }
        self.res.type_refs.push(TypeRef {
            from_id: from_id.into(),
            name: name.into(),
            relation: relation.into(),
            file: (&self.file).into(),
            loc,
            ..TypeRef::default()
        });
    }

    /// Go `ref` (`ref` is a Rust keyword): a name in a type position or a decorator; resolve
    /// binds it or points the edge at a stub node.
    pub(crate) fn ref_(&mut self, from_id: &str, name: &str, relation: &str, deco: bool, loc: Loc) {
        if from_id.is_empty() || name.is_empty() {
            return;
        }
        self.res.type_refs.push(TypeRef {
            from_id: from_id.into(),
            name: name.into(),
            relation: relation.into(),
            file: (&self.file).into(),
            loc,
            stub: true,
            deco,
            ..TypeRef::default()
        });
    }

    /// Go `refQ`: `ref_` for a name written with the qualifier `q`.
    pub(crate) fn ref_q(&mut self, from_id: &str, name: &str, relation: &str, q: &str, loc: Loc) {
        let before = self.res.type_refs.len();
        self.ref_(from_id, name, relation, false, loc);
        if let Some(t) = self.res.type_refs.get_mut(before) {
            t.qual = q.into();
        }
    }

    /// Go `imp`.
    pub(crate) fn imp(&mut self, spec: &str, loc: Loc) {
        self.imp_typed(spec, loc, false);
    }

    /// Go `impTyped`: `imp` with the TypeScript `import type` flag.
    pub(crate) fn imp_typed(&mut self, spec: &str, loc: Loc, type_only: bool) {
        if spec.is_empty() {
            return;
        }
        self.res.imps.push(Imp {
            file_id: self.file_id.clone(),
            file: self.file.clone(),
            spec: spec.to_string(),
            loc,
            type_only,
            ..Imp::default()
        });
    }

    /// Go `impDeferred`: an `import()` inside `caller`, a function of the file.
    pub(crate) fn imp_deferred(&mut self, spec: &str, loc: Loc, caller: &str) {
        if spec.is_empty() || caller.is_empty() {
            return;
        }
        self.res.imps.push(Imp {
            file_id: caller.to_string(),
            file: self.file.clone(),
            spec: spec.to_string(),
            loc,
            dynamic: DYN_DEFERRED,
            ..Imp::default()
        });
    }

    /// Go `impRel`: `imp` for a spec relative to the importing file's directory.
    pub(crate) fn imp_rel(&mut self, spec: &str, loc: Loc) {
        if spec.is_empty() {
            return;
        }
        self.res.imps.push(Imp {
            file_id: self.file_id.clone(),
            file: self.file.clone(),
            spec: spec.to_string(),
            loc,
            rel: true,
            ..Imp::default()
        });
    }

    /// Go `addRationale`: a `rationale` node keyed on its line and a `rationale_for` edge from
    /// it to `parent_id`.
    pub(crate) fn add_rationale(&mut self, text: &str, line_num: i64, parent_id: &str) {
        let rid = self.id(&["rationale", &itoa(line_num)]);
        let loc = model_line(line_num);
        if self.seen.insert(rid.clone()) {
            self.res.nodes.push(crate::model::Node {
                id: (&rid).into(),
                label: rationale_label(text).into(),
                file_type: "rationale".into(),
                source_file: (&self.file).into(),
                source_location: loc.to_string().into(),
                ..crate::model::Node::default()
            });
        }
        self.res.edges.push(Edge {
            source: rid.into(),
            target: parent_id.into(),
            relation: Relation::RATIONALE_FOR,
            confidence: Confidence::EXTRACTED,
            source_file: self.src,
            source_location: loc,
            ..Edge::default()
        });
    }
}

/// Go `parseRoot`: parses `src` with `lang` and runs `f` on the root; `None` when the parse
/// budget stops the parse.
pub(crate) fn parse_root<R>(
    src: &[u8],
    lang: &'static Language,
    f: impl FnOnce(Node<'_>) -> R,
) -> Option<R> {
    crate::ts::parse(src, lang, |root| {
        // No JSON kind is a name or a declaration: there is nothing to note.
        if lang.tables.name != "json" {
            super::type_context::note(root, src);
        }
        let out = f(root);
        // After `f`: the file's own parse is the last one to end.
        SYNTAX_ERROR.set(syntax_error(root));
        out
    })
}

thread_local! {
    static SYNTAX_ERROR: Cell<Option<(u32, bool)>> = const { Cell::new(None) };
}

/// The [`syntax_error`] of the last [`parse_root`] on this thread.
pub(crate) fn take_syntax_error() -> Option<(u32, bool)> {
    SYNTAX_ERROR.take()
}

/// Upstream's `parse_errors`: the line of the first `ERROR` over several lines and `true`, else
/// the line of the first error and `false`. `None` for a clean tree.
fn syntax_error(root: Node<'_>) -> Option<(u32, bool)> {
    if !root.has_error() {
        return None;
    }
    let row = |n: Node<'_>| n.start_position().row + 1;
    let mut kids = Vec::new();
    let mut stack = vec![root];
    let mut first: Option<Node<'_>> = None;
    while let Some(n) = stack.pop() {
        if n.is_error()
            && n.end_position().row > n.start_position().row
            && first.is_none_or(|f| n.start_byte() < f.start_byte())
        {
            first = Some(n);
        }
        kids.clear();
        n.children(&mut kids);
        stack.extend(kids.iter().filter(|c| c.has_error()));
    }
    if let Some(n) = first {
        return Some((row(n), true));
    }
    let mut n = root;
    while !n.is_error() && !n.is_missing() {
        kids.clear();
        n.children(&mut kids);
        let Some(c) = kids.iter().find(|c| c.has_error()) else {
            break;
        };
        n = *c;
    }
    Some((row(n), false))
}

/// Go `n.Utf8Text(src)` as text. arborist-rs returns the bytes; `src` went through `to_utf8`
/// and the lexer advances by whole runes, so a node's range ends on a rune boundary and the text
/// is borrowed. If it ever is not (a bug, or an odd ERROR/MISSING range), a debug build fails
/// naming the range; a release build keeps going with [`go_text`], as Go keeps going with a
/// string of invalid bytes.
pub(crate) fn node_text<'s>(n: Node<'_>, src: &'s [u8]) -> Cow<'s, str> {
    let b = n.utf8_text(src);
    if std::str::from_utf8(b).is_err() && cfg!(debug_assertions) {
        panic!(
            "node text {}..{} is not valid UTF-8",
            n.start_byte(),
            n.end_byte()
        );
    }
    go_text(b)
}

/// The text Go holds for these bytes: borrowed when they are valid UTF-8, else
/// `detect::go_lossy` (one U+FFFD per byte Go's `DecodeRune` reads as `RuneError` of width 1,
/// which graph.json writes as Go does, plan R3). No assert: [`node_text`] has it.
pub(crate) fn go_text(b: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(b) {
        Ok(s) => Cow::Borrowed(s),
        Err(_) => Cow::Owned(crate::detect::go_lossy(b)),
    }
}

/// Go `line`: the node's start row + 1.
pub(crate) fn line(n: Node<'_>) -> Loc {
    model_line(i64::from(n.start_position().row) + 1)
}

/// Go `itoa`: decimal digits of a positive number, `"0"` for zero, `""` for a negative one
/// (Go's loop never runs).
pub(crate) fn itoa(i: i64) -> String {
    if i < 0 {
        return String::new();
    }
    i.to_string()
}

/// Go `bindType`: `name` holds a `typ` value; a second, different binding clears it.
pub(crate) fn bind_type(types: &mut HashMap<String, String>, name: &str, typ: &str) {
    let typ = match types.get(name) {
        Some(old) if old != typ => "",
        _ => typ,
    };
    types.insert(name.to_string(), typ.to_string());
}

/// Go `recvSeps`: the member-access operators that end a receiver, longest first.
const RECV_SEPS: [&str; 6] = ["?->", "?.", "->", "::", ".", ":"];

/// A source text longer than this is not stored whole: each call of a chain would hold the text of
/// the chain before it.
const MAX_TEXT: usize = 1024;
/// The bytes kept of each end of a longer text.
const TEXT_END: usize = 128;

fn ends(s: &str, mark: &str) -> String {
    let head = &s[..s.floor_char_boundary(TEXT_END)];
    let tail = &s[s.ceil_char_boundary(s.len() - TEXT_END)..];
    format!("{head}{mark}{tail}")
}

/// D-1361: a receiver or a callee, without its middle when it is long. What the resolver asks of a
/// text that is no path is its first and its last name. The mark is no name, and holds the length,
/// so two calls of a chain keep different texts.
pub(crate) fn short_text(s: String) -> String {
    if s.len() <= MAX_TEXT {
        return s;
    }
    ends(&s, &format!("(?{})", s.len()))
}

/// D-1360: the path of the type `name` in the type of the path `outer`, "" for none. An outer path
/// or a name that is long is cut as an id is; the name still ends the path.
pub(crate) fn nested_path(outer: &str, name: &str) -> String {
    let dot = if outer.is_empty() { "" } else { "." };
    format!("{}{dot}{}", bound_id(outer), bound_id(name))
}

/// D-1360: the label of a node, without its middle when it is long.
pub(crate) fn short_label(s: &str) -> Cow<'_, str> {
    if s.len() <= MAX_TEXT {
        return Cow::Borrowed(s);
    }
    Cow::Owned(ends(s, "…"))
}

/// [`full_recv_text`], short enough to keep.
pub(crate) fn recv_text(expr: Option<Node<'_>>, name: Option<Node<'_>>, src: &[u8]) -> String {
    short_text(full_recv_text(expr, name, src))
}

/// Go `recvText`: the source between the start of `expr` and its trailing `name`, minus the
/// access operator.
pub(crate) fn full_recv_text(expr: Option<Node<'_>>, name: Option<Node<'_>>, src: &[u8]) -> String {
    let (Some(expr), Some(name)) = (expr, name) else {
        return String::new();
    };
    let raw = go_text(&src[expr.start_byte() as usize..name.start_byte() as usize]);
    let s = trim_space(&raw);
    for sep in RECV_SEPS {
        if let Some(rest) = s.strip_suffix(sep) {
            return trim_space(rest).to_string();
        }
    }
    s.to_string()
}

/// Go `baseTypeName`: generic or constructor arguments cut (`Foo<Bar>` -> `Foo`), a qualified
/// path's last segment kept (`p.q.A` -> `A`).
pub(crate) fn base_type_name(text: &str) -> String {
    let text = match text.find(['<', '[', '(']) {
        Some(i) => &text[..i],
        None => text,
    };
    let text = match text.rfind('.') {
        Some(i) => &text[i + 1..],
        None => text,
    };
    trim_space(text).to_string()
}

/// Upstream `_shorten_rationale_label` (0.9.126 `extract.py:1990-2007`, D-185): secrets redacted
/// first, whitespace collapsed, then `textwrap.shorten(text, width=80, placeholder="…")`, with a
/// plain 79-char cut plus `…` when that leaves nothing but the placeholder (first word over 80).
pub(crate) fn rationale_label(text: &str) -> String {
    const WIDTH: usize = 80;
    let text = crate::security::redact_secrets(text);
    let flat = text
        .split(py_space)
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let label = textwrap_shorten(&flat, WIDTH);
    if label.is_empty() || label == "…" {
        let n = flat.chars().count();
        return if n <= WIDTH {
            flat
        } else {
            flat.chars().take(WIDTH - 1).collect::<String>() + "…"
        };
    }
    label
}

/// Python `str.isspace` / `str.split()` separators.
pub(crate) fn py_space(c: char) -> bool {
    gostd::unicode::is_space(c) || ('\x1c'..='\x1f').contains(&c)
}

/// Python `\w`.
pub(crate) fn py_word(c: char) -> bool {
    gostd::unicode::is_letter(c) || gostd::unicode::is_number(c) || c == '_'
}

/// `textwrap`'s `[^\d\W]`: `\w` minus decimal digits (Nd), so letters, `_` and non-decimal
/// numbers such as `²` and `Ⅻ` count.
fn py_letter(c: char) -> bool {
    py_word(c) && !gostd::unicode::category("Nd").is_some_and(|nd| gostd::unicode::is(nd, c))
}

/// `textwrap.TextWrapper.wordsep_re` split of one space-free word (Python 3.15
/// `textwrap.py` `_wordsep_re`): chunks end after a hyphen between letters
/// (`well-known` -> `well-`, `known`) and around `--` runs.
fn wordsep_chunks(w: &[char]) -> Vec<String> {
    let wp = |c: char| py_word(c) || "!\"'&.,?".contains(c);
    let mut out = Vec::new();
    let mut i = 0;
    while i < w.len() {
        // em-dash run between word characters: `(?<=wp) -{2,} (?=\w)`
        if i > 0 && wp(w[i - 1]) && w[i] == '-' {
            let mut e = i;
            while e < w.len() && w[e] == '-' {
                e += 1;
            }
            if e - i >= 2 && e < w.len() && py_word(w[e]) {
                out.push(w[i..e].iter().collect());
                i = e;
                continue;
            }
        }
        // lazy `nws+?` then the first alternative that holds
        let mut e = i + 1;
        loop {
            if e >= w.len() {
                break;
            }
            // hyphenated word: the hyphen at `e` is part of the chunk
            if w[e] == '-' {
                let lb = (e >= 2 && py_letter(w[e - 1]) && py_letter(w[e - 2]))
                    || (e >= 3 && py_letter(w[e - 1]) && w[e - 2] == '-' && py_letter(w[e - 3]));
                let la = e + 1 < w.len()
                    && py_letter(w[e + 1])
                    && ((e + 2 < w.len() && py_letter(w[e + 2]))
                        || (e + 3 < w.len() && w[e + 2] == '-' && py_letter(w[e + 3])));
                if lb && la {
                    e += 1;
                    break;
                }
            }
            // em-dash after this chunk: `(?<=wp) (?=-{2,}\w)`
            if wp(w[e - 1]) && w[e] == '-' {
                let mut k = e;
                while k < w.len() && w[k] == '-' {
                    k += 1;
                }
                if k - e >= 2 && k < w.len() && py_word(w[k]) {
                    break;
                }
            }
            e += 1;
        }
        out.push(w[i..e.min(w.len())].iter().collect());
        i = e.min(w.len());
    }
    out
}

/// `textwrap.shorten(flat, width, placeholder="…")` for already-collapsed text (single spaces):
/// one line, whole chunks while they fit, then chunks dropped from the end until the placeholder
/// fits after a non-space chunk (Python `_wrap_chunks` with `max_lines=1`).
fn textwrap_shorten(flat: &str, width: usize) -> String {
    let mut chunks: Vec<String> = Vec::new();
    for (n, word) in flat.split(' ').enumerate() {
        if n > 0 {
            chunks.push(" ".to_string());
        }
        if !word.is_empty() {
            chunks.extend(wordsep_chunks(&word.chars().collect::<Vec<_>>()));
        }
    }
    let mut line: Vec<String> = Vec::new();
    let mut cur = 0;
    let mut k = 0;
    while k < chunks.len() {
        let l = chunks[k].chars().count();
        if cur + l > width {
            break;
        }
        line.push(chunks[k].clone());
        cur += l;
        k += 1;
    }
    if k < chunks.len() {
        let chunk: Vec<char> = chunks[k].chars().collect();
        if chunk.len() > width {
            // `_handle_long_word`: break_long_words, breaking after a hyphen when one fits
            let space_left = width - cur;
            let mut end = space_left;
            if chunk.len() > space_left
                && let Some(h) = chunk[..space_left].iter().rposition(|&c| c == '-')
                && h > 0
                && chunk[..h].iter().any(|&c| c != '-')
            {
                end = h + 1;
            }
            line.push(chunk[..end].iter().collect());
            cur = line.iter().map(|c| c.chars().count()).sum();
            k = chunks.len() + 1; // chunks remain: the line was cut
        }
    }
    if let Some(c) = line.pop_if(|c| c == " ") {
        cur -= c.chars().count();
    }
    if !line.is_empty() && k == chunks.len() {
        return line.concat();
    }
    while let Some(last) = line.last() {
        if last != " " && cur < width {
            line.push("…".to_string());
            return line.concat();
        }
        cur -= last.chars().count();
        line.pop();
    }
    "…".to_string()
}

/// Go `walk`: preorder over `n` and its descendants; `f` returns false to skip a node's
/// children. A null node visits nothing.
pub(crate) fn walk<'t>(n: Option<Node<'t>>, f: impl FnMut(Node<'t>) -> bool) {
    if let Some(n) = n {
        n.preorder(f);
    }
}

/// The children of `n`. `Node::child(i)` reads the ones before it again. That is cheap for the first
/// few, all that most nodes have (#762), but quadratic for a long run of comments or an `ERROR` node:
/// the rest come from one read.
pub(crate) fn kids<'t>(n: Node<'t>) -> impl Iterator<Item = Node<'t>> {
    let mut all = Vec::new();
    (0..n.child_count()).filter_map(move |i| {
        if i < 16 {
            return n.child(i);
        }
        if all.is_empty() {
            n.children(&mut all);
        }
        all.get(i as usize).copied()
    })
}

/// [`kids`] for the named children.
pub(crate) fn named_kids<'t>(n: Node<'t>) -> impl Iterator<Item = Node<'t>> {
    let mut all = Vec::new();
    (0..n.named_child_count()).filter_map(move |i| {
        if i < 16 {
            return n.named_child(i);
        }
        if all.is_empty() {
            n.named_children(&mut all);
        }
        all.get(i as usize).copied()
    })
}

/// The nodes above `n`, the nearest first.
pub(crate) fn climb(n: Node<'_>) -> Vec<Node<'_>> {
    std::iter::successors(n.parent(), |p| p.parent()).collect()
}

/// [`climb`] for nodes in `top`, given in document order. It is one walk down from `top` for all of
/// them: `Node::parent` walks down from the root of the file for each step (#371), and a walk per
/// node reads the siblings before it again (#916).
pub(crate) struct Climber<'t> {
    top: Node<'t>,
    /// the climb of `top`
    outer: Vec<Node<'t>>,
    cur: TreeCursor<'t>,
    /// the nodes from `top` down to the parent of `cur`
    ups: Vec<Node<'t>>,
}

impl<'t> Climber<'t> {
    pub(crate) fn new(top: Node<'t>, outer: Vec<Node<'t>>) -> Self {
        Climber {
            top,
            outer,
            cur: top.walk(),
            ups: Vec::new(),
        }
    }

    /// The nodes above `n`, the nearest first.
    pub(crate) fn climb(&mut self, n: Node<'t>) -> Vec<Node<'t>> {
        self.above(n).collect()
    }

    /// [`Climber::climb`], for a caller that stops early.
    pub(crate) fn above(&mut self, n: Node<'t>) -> impl Iterator<Item = Node<'t>> {
        let (far, outer) = match self.seek(n) {
            true => (Vec::new(), &self.outer[..]),
            false => (climb(n), &[][..]),
        };
        let near = self.ups.iter().rev().chain(outer).copied();
        far.into_iter().chain(near)
    }

    /// Moves to `n`; false when it is not further on, and then back to the top.
    fn seek(&mut self, n: Node<'t>) -> bool {
        while self.cur.node() != n {
            let at = self.cur.node();
            if at.end_byte() >= n.end_byte() && self.cur.goto_first_child() {
                self.ups.push(at);
                continue;
            }
            while !self.cur.goto_next_sibling() {
                if self.ups.pop().is_none() || !self.cur.goto_parent() {
                    *self = Climber::new(self.top, std::mem::take(&mut self.outer));
                    return false;
                }
            }
        }
        true
    }
}

/// Go `walkKinds`: [`walk`] that calls `f` only for kinds in `mask` (from the language's
/// `register_kinds`, named before any parse).
pub(crate) fn walk_kinds<'t>(n: Option<Node<'t>>, mask: u32, f: impl FnMut(Node<'t>) -> bool) {
    if let Some(n) = n {
        n.preorder_mask(mask, f);
    }
}

/// Python `str.splitlines()`: the text split at `\n`, `\r\n`, `\r`, `\v`, `\f`, `\x1c`-`\x1e`,
/// `\x85`, U+2028 and U+2029, with no empty last line (the line extractors of upstream).
pub(crate) fn py_lines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if !matches!(
            c,
            '\n' | '\r' | '\x0b' | '\x0c' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
        ) {
            continue;
        }
        out.push(&s[start..i]);
        start = i + c.len_utf8();
        if c == '\r' && it.next_if(|&(_, n)| n == '\n').is_some() {
            start += 1;
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}
