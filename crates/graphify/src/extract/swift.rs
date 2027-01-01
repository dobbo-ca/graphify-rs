//! D-204: upstream 0.9.126 `extract_swift` (`extract.py:5109`): the generic walk with
//! `_SWIFT_CONFIG` (`extract.py:1949`) and its Swift branches in `extractors/engine.py`. Types
//! (`class`, `struct`, `enum`, `actor`, `extension` and `protocol`) with their methods,
//! initializers, subscripts and enum cases, free functions, `import` modules, supertypes, the
//! types of fields, parameters and return types, and call edges out of a .swift file.

use crate::fasthash::{HashMap, HashSet};

use arborist::Node;

use super::builder::{Builder, line, node_text, parse_root, recv_text};
use super::extract::{Def, Result};
use super::resolve::MD_BUILTIN_GLOBALS;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Relation};

/// The member kinds of `_SWIFT_CONFIG.function_types`.
const FUNC_KINDS: &[&str] = &[
    "function_declaration",
    "protocol_function_declaration",
    "init_declaration",
    "deinit_declaration",
    "subscript_declaration",
    "macro_declaration",
];

/// `_SWIFT_CONFIG.function_boundary_types`: a call walk does not enter them.
const BOUNDARY_KINDS: &[&str] = &[
    "function_declaration",
    "protocol_function_declaration",
    "init_declaration",
    "deinit_declaration",
    "subscript_declaration",
];

/// `extract_swift`: `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_swift(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, arborist_grammars::swift::language(), |root| {
        let mut b = Builder::new(rel);
        let s = pre_scan(root, src);
        b.sw_top(root, &s, src);
        b.res
    })
}

/// What the whole file says before the walk: upstream `_swift_pre_scan` (protocol and class-like
/// names, for `_swift_classify_base`) and the file's `name -> type` table (`swift_type_table`),
/// which upstream reads corpus-side once the file is walked, so the last binding of a name wins.
#[derive(Default)]
struct Scan {
    protocols: HashSet<String>,
    classes: HashSet<String>,
    types: HashMap<String, String>,
    generics: Generics,
}

fn pre_scan(root: Node<'_>, src: &[u8]) -> Scan {
    let mut s = Scan::default();
    let generics = Generics::new(root, src);
    root.preorder(|n| {
        match n.kind() {
            "protocol_declaration" => {
                if let Some(t) = n
                    .child_by_field_name("name")
                    .or_else(|| first_kind(n, &["type_identifier"]))
                {
                    let t = node_text(t, src);
                    if !t.is_empty() {
                        s.protocols.insert(t.into_owned());
                    }
                }
            }
            "class_declaration" => {
                if matches!(decl_keyword(n), Some("class" | "struct" | "enum" | "actor"))
                    && let Some(t) = n.child_by_field_name("name")
                {
                    let t = node_text(t, src);
                    if !t.is_empty() {
                        s.classes.insert(t.into_owned());
                    }
                }
            }
            // `engine.py:12048-12069`: a parameter's declared type.
            "parameter" => {
                let ty = n.child_by_field_name("type");
                let t = ty.and_then(|t| recv_type(t, src)).or_else(|| {
                    type_refs(ty, &generics, src)
                        .into_iter()
                        .find(|(_, generic)| !generic)
                        .map(|(t, _)| t)
                });
                if let (Some(t), Some(p)) = (t, n.child_by_field_name("name")) {
                    s.types.insert(node_text(p, src).into_owned(), t);
                }
            }
            // `engine.py:11298-11352` and `_swift_local_var_types`: a property or local binding
            // typed by its annotation, a constructor call `Type()` or a `Type.shared` access.
            // ponytail: one table for the file, as upstream's; a name bound twice keeps the last.
            "property_declaration" => {
                if let (Some(name), Some(t)) = (prop_name(n, src), prop_type(n, &generics, src)) {
                    s.types.insert(name, t);
                }
            }
            _ => {}
        }
        true
    });
    s.generics = generics;
    s
}

impl Builder {
    /// The declarations of the file. The generic walk also enters an `ERROR` node, so a
    /// declaration that tree-sitter left in one is still found (as `kt_top`).
    fn sw_top(&mut self, parent: Node<'_>, s: &Scan, src: &[u8]) {
        for n in kids(parent) {
            match n.kind() {
                "import_declaration" => self.sw_import(n, src),
                "class_declaration" | "protocol_declaration" => self.sw_type(n, None, s, src),
                "function_declaration" | "macro_declaration" => {
                    let name = func_name(n, src);
                    if make_id(&[&name]).is_empty() {
                        continue;
                    }
                    let id = self.id(&[&name]);
                    if !self.seen.contains(&id) {
                        self.def(&id, &name, &format!("{name}()"), line(n));
                    }
                    self.sw_calls_then_signature(&id, "", n, s, src);
                }
                "ERROR" => self.sw_top(n, s, src),
                _ => {}
            }
        }
    }

    /// `_import_swift` (`extract.py:1920`): `import CoreKit` names a module, so the file imports a
    /// node of the module's own (`type=module` upstream), labelled by its name.
    fn sw_import(&mut self, n: Node<'_>, src: &[u8]) {
        let Some(m) = first_kind(n, &["identifier"]) else {
            return;
        };
        let name = node_text(m, src).into_owned();
        let id = make_id(&[&name]);
        if id.is_empty() {
            return;
        }
        self.add_node(&id, &name, line(n));
        self.imp(&name, line(n));
    }

    /// A type or `extension` (`engine.py:9990-10160`): its node (an extension in the file of its
    /// type is that type's node), its supertypes, and its body. A nested type is contained by
    /// `outer`, the file's other types by the file.
    fn sw_type(&mut self, n: Node<'_>, outer: Option<&str>, s: &Scan, src: &[u8]) {
        let Some(name) = n
            .child_by_field_name("name")
            .or_else(|| first_kind(n, &["simple_identifier", "type_identifier", "user_type"]))
            .map(|t| node_text(t, src).into_owned())
            .filter(|t| !make_id(&[t.as_str()]).is_empty())
        else {
            return;
        };
        let id = self.id(&[&name]);
        let loc = line(n);
        if !self.seen.contains(&id) {
            match outer {
                Some(o) if o != id => {
                    self.add_node(&id, &name, loc);
                    self.res.edges.push(Edge {
                        source: o.into(),
                        target: (&id).into(),
                        relation: Relation::CONTAINS,
                        confidence: Confidence::EXTRACTED,
                        source_file: self.src,
                        source_location: loc,
                        ..Edge::default()
                    });
                    self.res.defs.push(Def {
                        id: (&id).into(),
                        name: (&name).into(),
                        file: (&self.file).into(),
                        ..Def::default()
                    });
                }
                _ => self.def(&id, &name, &name, loc),
            }
        }

        // For `objc::extensions`: a type this file only extends.
        if decl_keyword(n) == Some("extension")
            && !s.classes.contains(&name)
            && !s.protocols.contains(&name)
        {
            self.res.objc.push(format!("E\t{id}"));
        }

        // Swift spells a superclass and a protocol the same way (`_swift_classify_base`).
        let protocol = n.kind() == "protocol_declaration";
        let kind = decl_keyword(n);
        let mut first = true;
        for spec in kids(n).filter(|c| c.kind() == "inheritance_specifier") {
            let Some(t) = first_kind(spec, &["user_type", "type_identifier"]) else {
                continue;
            };
            let base = if t.kind() == "user_type" {
                first_kind(t, &["type_identifier"])
                    .map_or_else(String::new, |c| node_text(c, src).into_owned())
            } else {
                node_text(t, src).into_owned()
            };
            if base.is_empty() {
                continue;
            }
            let relation = if protocol {
                "inherits"
            } else if s.protocols.contains(&base) {
                "implements"
            } else if s.classes.contains(&base) {
                "inherits"
            } else if matches!(kind, Some("struct" | "enum" | "extension" | "actor")) || !first {
                "implements"
            } else {
                "inherits"
            };
            first = false;
            self.ref_(&id, &base, relation, false, loc);
            if t.kind() == "user_type" {
                for args in kids(t).filter(|c| c.kind() == "type_arguments") {
                    for a in kids(args).filter(|a| a.is_named()) {
                        for (r, _) in type_refs(Some(a), &s.generics, src) {
                            self.ref_(&id, &r, "references", false, loc);
                        }
                    }
                }
            }
        }

        let Some(body) = n.child_by_field_name("body").or_else(|| {
            first_kind(
                n,
                &[
                    "class_body",
                    "protocol_body",
                    "function_body",
                    "enum_class_body",
                ],
            )
        }) else {
            return;
        };
        for m in kids(body) {
            match m.kind() {
                k if FUNC_KINDS.contains(&k) => self.sw_member(&id, &name, m, s, src),
                "property_declaration" => self.sw_property(&id, &name, m, s, src),
                "class_declaration" | "protocol_declaration" => self.sw_type(m, Some(&id), s, src),
                "enum_entry" => self.sw_case(&id, &name, m, s, src),
                _ => {}
            }
        }
    }

    /// A method, initializer, deinitializer or subscript of the type `owner_id`: `.name()`, a
    /// `method` edge, and a definition for call sites (a protocol requirement has no body).
    fn sw_member(&mut self, owner_id: &str, owner: &str, m: Node<'_>, s: &Scan, src: &[u8]) {
        let name = func_name(m, src);
        // ponytail: an operator (`static func ==`) makes no id and no node; port upstream's
        // node for it if one is ever seen in a corpus.
        if make_id(&[&name]).is_empty() {
            return;
        }
        let mid = self.child_id(owner_id, &name);
        if !self.seen.contains(&mid) {
            self.add_node(&mid, &format!(".{name}()"), line(m));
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
                name: name.into(),
                file: (&self.file).into(),
                is_abstract: m.kind() == "protocol_function_declaration",
                ..Def::default()
            });
        }
        self.sw_calls_then_signature(&mid, owner, m, s, src);
    }

    /// The calls of a function, then the types of its parameters and its return type
    /// (`engine.py:12048-12089`). Upstream's graph keeps one edge per pair of nodes (D-164), and
    /// a `method` or `calls` edge replaces the `references` of the same pair: so no reference
    /// to `owner`, the type of a method, nor to a name the function calls bare (`Type()`).
    fn sw_calls_then_signature(
        &mut self,
        fid: &str,
        owner: &str,
        f: Node<'_>,
        s: &Scan,
        src: &[u8],
    ) {
        let before = self.res.calls.len();
        self.sw_calls(fid, body_of(f), s, src);
        // ponytail: a bare call that binds to nothing still drops the reference of its name.
        let called: HashSet<String> = self.res.calls[before..]
            .iter()
            .filter(|c| c.recv == 0)
            .map(|c| self.res.call_text[c.callee as usize].clone())
            .collect();
        let mut refs = Vec::new();
        for p in kids(f).filter(|p| p.kind() == "parameter") {
            refs.extend(type_refs(p.child_by_field_name("type"), &s.generics, src));
        }
        refs.extend(type_refs(
            f.child_by_field_name("return_type"),
            &s.generics,
            src,
        ));
        for (r, _) in refs {
            if r != owner && !called.contains(&r) {
                self.ref_(fid, &r, "references", false, line(f));
            }
        }
    }

    /// A stored or computed property of the type `owner_id` (`engine.py:11298-11372`): the types
    /// of its annotation, the calls of an initializer that is a call (the type is the caller),
    /// and a computed or observed property's node `.name` with the calls of its body.
    fn sw_property(&mut self, owner_id: &str, owner: &str, p: Node<'_>, s: &Scan, src: &[u8]) {
        let loc = line(p);
        for (r, _) in type_refs(first_kind(p, &["type_annotation"]), &s.generics, src) {
            // The enclosing type itself draws no edge.
            if r != owner {
                self.ref_(owner_id, &r, "references", false, loc);
            }
        }
        for c in kids(p).filter(|c| c.kind() == "call_expression") {
            self.sw_calls(owner_id, Some(c), s, src);
        }
        let bodies: Vec<Node<'_>> = kids(p)
            .filter(|c| matches!(c.kind(), "computed_property" | "willset_didset_block"))
            .collect();
        let Some(name) = prop_name(p, src).filter(|n| !bodies.is_empty() && !n.is_empty()) else {
            return;
        };
        let pid = self.child_id(owner_id, &name);
        if !self.seen.contains(&pid) {
            self.add_node(&pid, &format!(".{name}"), loc);
            self.res.edges.push(Edge {
                source: owner_id.into(),
                target: (&pid).into(),
                relation: Relation::METHOD,
                confidence: Confidence::EXTRACTED,
                source_file: self.src,
                source_location: loc,
                ..Edge::default()
            });
        }
        for b in bodies {
            self.sw_calls(&pid, Some(b), s, src);
        }
    }

    /// `_swift_extra_walk` (`engine.py:7837`): a node per case of an `enum_entry`, a `case_of`
    /// edge from the enum, and a reference from the enum to each associated-value type.
    fn sw_case(&mut self, enum_id: &str, enum_name: &str, e: Node<'_>, s: &Scan, src: &[u8]) {
        let loc = line(e);
        for c in kids(e).filter(|c| c.kind() == "simple_identifier") {
            let name = node_text(c, src).into_owned();
            self.enum_member(enum_id, &name, loc, false, false);
        }
        for c in kids(e).filter(|c| c.kind() == "enum_type_parameters") {
            for g in kids(c).filter(|g| g.is_named()) {
                for (r, _) in type_refs(Some(g), &s.generics, src) {
                    if r != enum_name {
                        self.ref_(enum_id, &r, "references", false, loc);
                    }
                }
            }
        }
    }

    /// The calls in `body` (`engine.py:13262-13291`), not those of a nested function. `f()` is a
    /// bare call, `x.f()` a call with the receiver `x` (`_swift_receiver_name`), or with the type
    /// the file declares for `x`.
    fn sw_calls(&mut self, caller: &str, body: Option<Node<'_>>, s: &Scan, src: &[u8]) {
        let Some(body) = body else { return };
        body.preorder(|c| {
            match c.kind() {
                k if BOUNDARY_KINDS.contains(&k) => return false,
                // `#stringify(...)`: a free macro, by its bare name.
                "macro_invocation" => {
                    if let Some(n) = first_kind(c, &["simple_identifier"]) {
                        self.call(caller, &node_text(n, src), line(c));
                    }
                }
                "call_expression" => self.sw_call(caller, c, s, src),
                _ => {}
            }
            true
        });
    }

    fn sw_call(&mut self, caller: &str, c: Node<'_>, s: &Scan, src: &[u8]) {
        let Some(first) = c.child(0).and_then(operand_tail) else {
            return;
        };
        match first.kind() {
            "simple_identifier" => {
                let name = node_text(first, src);
                // Upstream binds no call to a builtin global's name (`print`, `Int(x)`).
                if !MD_BUILTIN_GLOBALS.contains(&&*name) {
                    self.call(caller, &name, line(c));
                }
            }
            "navigation_expression" => {
                let Some(nm) = kids(first)
                    .filter(|k| k.kind() == "navigation_suffix")
                    .flat_map(kids)
                    .filter(|k| k.kind() == "simple_identifier")
                    .last()
                else {
                    return;
                };
                let recv_node = first.child(0).and_then(operand_tail);
                let recv = match recv_node.map(|r| r.kind()) {
                    Some("self_expression") => "self".to_string(),
                    Some("super_expression") => "super".to_string(),
                    _ => {
                        let r = recv_node
                            .and_then(|r| recv_name(r, src))
                            .unwrap_or_else(|| recv_text(Some(first), Some(nm), src));
                        s.types.get(&r).cloned().unwrap_or(r)
                    }
                };
                self.call_recv(caller, &node_text(nm, src), &recv, line(c));
            }
            _ => {}
        }
    }
}

/// The children of `n`.
fn kids(n: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    (0..n.child_count()).filter_map(move |i| n.child(i))
}

/// The first child of `n` of one of `kinds`.
fn first_kind<'t>(n: Node<'t>, kinds: &[&str]) -> Option<Node<'t>> {
    kids(n).find(|c| kinds.contains(&c.kind()))
}

/// `_swift_declaration_keyword`: the keyword that says what a `class_declaration` declares.
fn decl_keyword(n: Node<'_>) -> Option<&'static str> {
    kids(n)
        .find(|c| {
            !c.is_named()
                && matches!(
                    c.kind(),
                    "class" | "struct" | "enum" | "extension" | "actor"
                )
        })
        .map(|c| c.kind())
}

/// The name upstream gives a function node: `deinit` and `subscript` have no name field.
fn func_name(f: Node<'_>, src: &[u8]) -> String {
    match f.kind() {
        "deinit_declaration" => "deinit".to_string(),
        "subscript_declaration" => "subscript".to_string(),
        _ => f
            .child_by_field_name("name")
            .or_else(|| first_kind(f, &["simple_identifier", "type_identifier", "user_type"]))
            .map_or_else(String::new, |n| node_text(n, src).into_owned()),
    }
}

/// The body a function's calls are read from: its `body` field, else a `function_body` child.
fn body_of(f: Node<'_>) -> Option<Node<'_>> {
    f.child_by_field_name("body")
        .or_else(|| first_kind(f, &["function_body"]))
}

/// `_swift_property_name`: the name a property binds.
fn prop_name(p: Node<'_>, src: &[u8]) -> Option<String> {
    for c in kids(p) {
        if c.kind() == "pattern" {
            if let Some(n) = first_kind(c, &["simple_identifier"]) {
                return Some(node_text(n, src).into_owned());
            }
        } else if c.kind() == "simple_identifier" {
            return Some(node_text(c, src).into_owned());
        }
    }
    None
}

/// The type a property's annotation or initializer names (`engine.py:11303-11345`).
fn prop_type(p: Node<'_>, g: &Generics, src: &[u8]) -> Option<String> {
    if let Some(a) = first_kind(p, &["type_annotation"]) {
        return recv_type(a, src).or_else(|| {
            type_refs(Some(a), g, src)
                .into_iter()
                .find(|(_, generic)| !generic)
                .map(|(t, _)| t)
        });
    }
    for c in kids(p) {
        let Some(head) = c.child(0) else { continue };
        match (c.kind(), head.kind()) {
            // `Type()`; `Outer.Inner()`.
            ("call_expression", "simple_identifier") => {
                let t = node_text(head, src);
                if t.chars().next().is_some_and(gostd::unicode::is_upper) {
                    return Some(t.into_owned());
                }
            }
            ("call_expression", "navigation_expression") => {
                if let Some(t) = recv_name(head, src).filter(|t| t.contains('.')) {
                    return Some(t);
                }
            }
            // `Type.shared`.
            ("navigation_expression", "simple_identifier") => {
                let t = node_text(head, src);
                if t.chars().next().is_some_and(gostd::unicode::is_upper) {
                    return Some(t.into_owned());
                }
            }
            _ => {}
        }
    }
    None
}

/// `_swift_receiver_type_name`: the dotted name of a `user_type`, through an annotation or an
/// optional.
fn recv_type(n: Node<'_>, src: &[u8]) -> Option<String> {
    match n.kind() {
        "user_type" => {
            let names: Vec<String> = kids(n)
                .filter(|c| c.kind() == "type_identifier")
                .map(|c| node_text(c, src).into_owned())
                .collect();
            Some(names.join(".")).filter(|s| !s.is_empty())
        }
        "type_annotation" | "optional_type" | "implicitly_unwrapped_optional_type" => kids(n)
            .filter(|c| c.is_named())
            .find_map(|c| recv_type(c, src)),
        _ => None,
    }
}

/// `_swift_receiver_name`: the receiver of `recv.m()` to depth 1: `vm`, `Type`,
/// `Outer.Builder` (every segment a capitalised name), `svc` for `self.svc`.
fn recv_name(n: Node<'_>, src: &[u8]) -> Option<String> {
    match n.kind() {
        "simple_identifier" => Some(node_text(n, src).into_owned()),
        "navigation_expression" => {
            let mut names = Vec::new();
            let mut stack = vec![n];
            let mut whole = true;
            while let Some(c) = stack.pop() {
                match c.kind() {
                    "simple_identifier" => names.push(node_text(c, src).into_owned()),
                    "navigation_expression" | "navigation_suffix" => {
                        let named: Vec<Node<'_>> = kids(c).filter(|k| k.is_named()).collect();
                        stack.extend(named.into_iter().rev());
                    }
                    _ => {
                        whole = false;
                        break;
                    }
                }
            }
            if whole
                && !names.is_empty()
                && names
                    .iter()
                    .all(|s| s.chars().next().is_some_and(gostd::unicode::is_upper))
            {
                return Some(names.join("."));
            }
            let head = n.child(0)?;
            match head.kind() {
                "simple_identifier" => Some(node_text(head, src).into_owned()),
                "self_expression" => kids(n)
                    .filter(|k| k.kind() == "navigation_suffix")
                    .flat_map(kids)
                    .find(|k| k.kind() == "simple_identifier")
                    .map(|k| node_text(k, src).into_owned()),
                _ => None,
            }
        }
        _ => None,
    }
}

/// `_swift_operand_tail`: tree-sitter-swift reads `a + f()` as `(a + f)()` and `!f()` as
/// `(!f)()`; the call is its last operand's. An implicit member `.make()` is left whole.
fn operand_tail(mut n: Node<'_>) -> Option<Node<'_>> {
    loop {
        n = match n.kind() {
            "additive_expression" | "multiplicative_expression" => n.child_by_field_name("rhs")?,
            "prefix_expression" if n.child(0).is_some_and(|c| c.kind() != ".") => {
                n.child_by_field_name("target")?
            }
            _ => return Some(n),
        };
    }
}

/// `_swift_type_parameters_in_scope`: the generic parameters of the file, which name no corpus
/// type in the declaration that has them. Each name with the start of its declarations, in order,
/// and the last end of these so far: declarations nest, so the last one that starts before a node
/// tells whether one is around it. Upstream reads the declarations around each reference again.
#[derive(Default)]
struct Generics(HashMap<String, Vec<(u32, u32)>>);

impl Generics {
    fn new(root: Node<'_>, src: &[u8]) -> Generics {
        let mut out: HashMap<String, Vec<(u32, u32)>> = HashMap::default();
        let mut buf = Vec::new();
        root.preorder(|n| {
            // From the scope down: `parent` reads the tree from its root.
            buf.clear();
            n.children(&mut buf);
            for &list in buf.iter().filter(|c| c.kind() == "type_parameters") {
                for p in kids(list).filter(|c| c.kind() == "type_parameter") {
                    if let Some(t) = first_kind(p, &["type_identifier"]) {
                        let spans = out.entry(node_text(t, src).into_owned()).or_default();
                        spans.push((n.start_byte(), n.end_byte()));
                    }
                }
            }
            true
        });
        for spans in out.values_mut() {
            spans.sort_by_key(|s| s.0);
            let mut last = 0;
            for s in spans {
                last = last.max(s.1);
                s.1 = last;
            }
        }
        Generics(out)
    }

    /// Whether `name` is a generic parameter at `n`.
    fn has(&self, name: &str, n: Node<'_>) -> bool {
        self.0.get(name).is_some_and(|spans| {
            let i = spans.partition_point(|s| s.0 <= n.start_byte());
            i > 0 && spans[i - 1].1 >= n.end_byte()
        })
    }
}

/// `_swift_collect_type_refs`: the type names of a type expression in source order, each with
/// whether it is a generic argument. `Self` and generic parameters in scope are none. A
/// qualified `A.B` gives its head, as upstream's. An explicit stack keeps deep nesting off the
/// call stack.
fn type_refs(n: Option<Node<'_>>, g: &Generics, src: &[u8]) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let Some(top) = n else { return out };
    let push = |t: Node<'_>, generic: bool, out: &mut Vec<(String, bool)>| {
        let text = node_text(t, src);
        if !text.is_empty() && text != "Self" && !g.has(&text, top) {
            out.push((text.into_owned(), generic));
        }
    };
    let mut stack = vec![(top, false)];
    while let Some((n, generic)) = stack.pop() {
        let mut next: Vec<(Node<'_>, bool)> = Vec::new();
        match n.kind() {
            "user_type" => {
                if let Some(t) = first_kind(n, &["type_identifier"]) {
                    push(t, generic, &mut out);
                }
                for args in kids(n).filter(|c| c.kind() == "type_arguments") {
                    next.extend(kids(args).filter(|a| a.is_named()).map(|a| (a, true)));
                }
            }
            "type_identifier" => push(n, generic, &mut out),
            _ if n.is_named() => {
                next.extend(kids(n).filter(|c| c.is_named()).map(|c| (c, generic)));
            }
            _ => {}
        }
        stack.extend(next.into_iter().rev());
    }
    out
}
