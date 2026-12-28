//! Upstream graphify 0.9.133 `extractors/objc.py` (`.m`, `.mm` and Objective-C `.h` files):
//! `@interface`, `@implementation`, `@protocol`, methods, enums, imports and the message sends of
//! a file; then `resolve`, upstream's `_merge_decl_def_classes` (a header and its implementation
//! are one class) and `_resolve_objc_member_calls` (a message binds by its receiver's type).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::LazyLock;

use arborist::Node;
use gostd::path;
use gostd::regexp::Regexp;
use gostd::strings::trim_space;

use super::builder::{Builder, line, node_text, parse_root, take_syntax_error};
use super::extract::{Def, Result};
use crate::idutil::make_id;
use crate::model::{
    Confidence, Edge, Node as GraphNode, Relation, file_of, line as model_line, rel,
};

/// ObjC-only directives, illegal in C and C++ (and unknown to MATLAB).
const MARKERS: [&[u8]; 5] = [
    b"@interface",
    b"@protocol",
    b"@implementation",
    b"@import",
    b"#import",
];

fn head(src: &[u8]) -> &[u8] {
    &src[..src.len().min(256 * 1024)]
}

fn has(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Upstream `_is_objc_header` and `_is_objc_source`: a `.h` that is not C or C++, a `.m` that is
/// not MATLAB or Octave.
pub(crate) fn is_objc(src: &[u8]) -> bool {
    MARKERS.iter().any(|m| has(head(src), m))
}

/// Upstream `_OBJC_ENUM_TRAILER_RE`: the annotations between an enum's `}` and its `;`.
const TRAILER: &str = concat!(
    r"\}(?:\s*(?:",
    r"API_AVAILABLE\s*\(\s*[a-zA-Z_]\w*\s*\(\s*\d+(?:\.\d+)*\s*\)",
    r"(?:\s*,\s*[a-zA-Z_]\w*\s*\(\s*\d+(?:\.\d+)*\s*\))*\s*\)",
    r"|NS_SWIFT_NAME\s*\(\s*[a-zA-Z_]\w*(?:\.[a-zA-Z_]\w*)*\s*\)",
    r"))*\s*;",
);

static TRAILER_RE: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(TRAILER));
static WHOLE_TRAILER_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(&format!("^(?:{TRAILER})$")));
static COMMENT_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"(?s)/\*.*?(?:\*/|$)|//[^\n]*"));
static DIRECTIVE_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"(?m)^[ \t]*#[^\n]*"));
static NONNULL_RE: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::must_compile(r"(?s)^\s*NS_ASSUME_NONNULL_BEGIN\b(.*)\bNS_ASSUME_NONNULL_END\s*$")
});
static ENUMS_RE: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::must_compile(concat!(
        r"^\s*(?:typedef\s+NS_(?:ENUM|OPTIONS|CLOSED_ENUM)\s*",
        r"\(\s*\w+(?:\s+\w+)*\s*,\s*\w+\s*\)\s*\{[^{}]*\}\s*;\s*)+$",
    ))
});

/// Upstream `_objc_enum_text`: lines spliced and comments dropped, for matching only.
fn enum_text(src: &[u8]) -> String {
    let text = crate::detect::go_lossy(src)
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace("\\\n", "");
    COMMENT_RE.replace_all_string(&text, " ")
}

/// Upstream `_is_foundation_enum_header`: only `NS_ENUM` typedefs and directives.
pub(crate) fn is_foundation_enum_header(src: &[u8]) -> bool {
    let head = head(src);
    if !has(head, b"NS_") {
        return false;
    }
    let mut text = DIRECTIVE_RE.replace_all_string(&enum_text(head), "");
    if let Some(inner) = NONNULL_RE
        .find_string_submatch(&text)
        .and_then(|m| m.get(1).copied().flatten())
    {
        text = inner.to_string();
    }
    ENUMS_RE.match_string(&TRAILER_RE.replace_all_string(&text, "};"))
}

/// Upstream `_objc_category_base_stem`: `Foo+Cat` -> `Foo`.
fn base_stem(stem: &str) -> &str {
    let ident = |s: &str| {
        s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    match stem.split_once('+') {
        Some((base, suffix)) if ident(base) && ident(suffix) => base,
        _ => stem,
    }
}

fn capitalized(s: &str) -> bool {
    s.chars().next().is_some_and(gostd::unicode::is_upper)
}

fn kids(n: Node<'_>) -> Vec<Node<'_>> {
    let mut out = Vec::new();
    n.children(&mut out);
    out
}

fn first<'t>(n: Node<'t>, kind: &str) -> Option<Node<'t>> {
    kids(n).into_iter().find(|c| c.kind() == kind)
}

/// Preorder over `n` and its descendants.
fn descendants<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    let mut out = Vec::new();
    n.preorder(|c| {
        out.push(c);
        true
    });
    out
}

/// The tokens under `n`, comments left out.
fn leaves(n: Node<'_>) -> Vec<Node<'_>> {
    let mut out = Vec::new();
    n.preorder(|c| {
        if c.kind() == "comment" {
            return false;
        }
        if c.child_count() == 0 {
            out.push(c);
        }
        true
    });
    out
}

/// The name a declarator declares.
fn declarator_name(n: Node<'_>, src: &[u8]) -> Option<String> {
    let mut n = n;
    loop {
        match n.kind() {
            "identifier" | "field_identifier" => return Some(node_text(n, src).into_owned()),
            _ => {
                n = n.child_by_field_name("declarator").or_else(|| {
                    descendants(n)
                        .into_iter()
                        .find(|c| c.kind() == "identifier")
                })?
            }
        }
    }
}

struct Method<'t> {
    id: String,
    node: Node<'t>,
    container: String,
}

/// A message send the file cannot bind.
struct Send {
    caller: String,
    /// `[self.<receiver> callee]`
    field: bool,
    receiver: String,
    /// The receiver's declared type, "" when the file gives none.
    ty: String,
    callee: String,
    line: i64,
}

#[derive(Default)]
struct Objc<'t> {
    methods: Vec<Method<'t>>,
    /// (class id, sigil, selector parts, arity) -> method id
    selectors: HashMap<(String, &'static str, String, usize), String>,
    /// (class id, joined selector) of each method of the file
    local_names: HashSet<(String, String)>,
    /// (label, id) of each class and protocol of the file
    classes: Vec<(String, String)>,
    /// class id -> superclass name
    bases: HashMap<String, String>,
    /// (class id, field) -> type, `None` after two different ones
    fields: BTreeMap<(String, String), Option<String>>,
}

pub(crate) fn extract_objc(rel: &str, src: &[u8]) -> Option<Result> {
    let mut source = src.to_vec();
    // A directive in a CR-only file takes the whole file otherwise.
    if source.contains(&b'\r') && !source.contains(&b'\n') {
        source.iter_mut().for_each(|c| {
            if *c == b'\r' {
                *c = b'\n';
            }
        });
    }
    // The grammar cannot expand these, and then reads no `@interface` after them.
    for m in [&b"NS_ASSUME_NONNULL_BEGIN"[..], b"NS_ASSUME_NONNULL_END"] {
        while let Some(at) = source.windows(m.len()).position(|w| w == m) {
            source[at..at + m.len()].fill(b' ');
        }
    }
    let src = &source[..];
    let mut b = Builder::new(rel);
    let enums = parse_root(src, arborist_grammars::objc::language(), |root| {
        let mut o = Objc::default();
        o.walk(&mut b, root, src);
        o.calls(&mut b, src);
        for ((class, field), ty) in o.fields {
            if let Some(ty) = ty {
                b.res.objc.push(format!("F\t{class}\t{field}\t{ty}"));
            }
        }
        macro_enums(root, src)
    })?;
    for e in enums {
        if let Some(members) = e.members(src) {
            let id = b.id(&[&e.name]);
            b.def(&id, &e.name, &e.name, model_line(e.line));
            for (name, at) in members {
                b.enum_member(&id, &name, model_line(at), true, false);
            }
        }
    }
    let members = b
        .res
        .edges
        .iter()
        .filter(|e| e.relation == Relation::CASE_OF);
    let members: Vec<String> = members.map(|e| e.target.to_string()).collect();
    b.res.rust_only.extend(members);
    // Upstream records no syntax error for ObjC (a `.h` would be read as a generic one).
    take_syntax_error();
    Some(b.res)
}

fn edge(b: &mut Builder, from: &str, to: &str, relation: Relation, at: i64, context: &'static str) {
    b.res.edges.push(Edge {
        source: from.into(),
        target: to.into(),
        relation,
        confidence: Confidence::EXTRACTED,
        source_file: b.src,
        source_location: model_line(at),
        context,
        ..Edge::default()
    });
}

fn line_no(n: Node<'_>) -> i64 {
    i64::from(n.start_position().row) + 1
}

/// A type the resolver binds by name, or a stub of it.
fn type_ref(b: &mut Builder, from: &str, name: &str, relation: &str, context: &str, n: Node<'_>) {
    let before = b.res.type_refs.len();
    b.ref_(from, name, relation, false, line(n));
    if let Some(t) = b.res.type_refs.get_mut(before) {
        t.context = context.into();
    }
}

impl<'t> Objc<'t> {
    /// The declarations of the file, in order. No recursion: a broken file can nest deeply.
    fn walk(&mut self, b: &mut Builder, root: Node<'t>, src: &[u8]) {
        // (node, the class or protocol that holds it)
        let mut stack = vec![(root, None::<String>)];
        while let Some((n, parent)) = stack.pop() {
            let below = |stack: &mut Vec<(Node<'t>, Option<String>)>,
                         nodes: Vec<Node<'t>>,
                         p: &Option<String>| {
                stack.extend(nodes.into_iter().rev().map(|c| (c, p.clone())));
            };
            match n.kind() {
                "preproc_include" => super::c::c_include(b, n, src),
                // `@import Foundation.NSString;`
                "module_import" => {
                    if let Some(p) = n.child_by_field_name("path") {
                        let text = node_text(p, src);
                        let module = trim_space(text.split('.').next().unwrap_or_default());
                        b.imp(module, line(n));
                    }
                }
                "class_interface" => match first(n, "identifier") {
                    Some(name) => {
                        let methods = self.interface(b, n, &node_text(name, src), src);
                        below(&mut stack, methods.0, &Some(methods.1));
                    }
                    None => below(&mut stack, kids(n), &parent),
                },
                "class_implementation" => match first(n, "identifier") {
                    Some(name) => {
                        let name = node_text(name, src);
                        let id = b.id(&[&name]);
                        if !b.seen.contains(&id) {
                            b.add_node(&id, &name, line(n));
                            b.contains(&id, line(n));
                        }
                        self.class(b, &name, &id);
                        let mut inner = Vec::new();
                        for c in kids(n) {
                            match c.kind() {
                                "instance_variables" => self.ivars(c, &id, src),
                                "implementation_definition" => inner.extend(kids(c)),
                                _ => {}
                            }
                        }
                        below(&mut stack, inner, &Some(id));
                    }
                    None => below(&mut stack, kids(n), &parent),
                },
                "protocol_declaration" => {
                    let Some(name) = first(n, "identifier") else {
                        continue;
                    };
                    let name = node_text(name, src);
                    let id = b.id(&[&name]);
                    let label = format!("<{name}>");
                    if !b.seen.contains(&id) {
                        b.add_node(&id, &label, line(n));
                        b.res.defs.push(Def {
                            id: (&id).into(),
                            name: (&*name).into(),
                            file: (&b.file).into(),
                            ..Def::default()
                        });
                    }
                    b.contains(&id, line(n));
                    self.classes.push((label, id.clone()));
                    // `@protocol Derived <Base, Other>`
                    for list in kids(n)
                        .into_iter()
                        .filter(|c| c.kind() == "protocol_reference_list")
                    {
                        for base in kids(list).into_iter().filter(|c| c.kind() == "identifier") {
                            type_ref(b, &id, &node_text(base, src), "implements", "", n);
                        }
                    }
                    below(&mut stack, kids(n), &Some(id));
                }
                "method_declaration" | "method_definition" => self.method(b, n, parent, src),
                "type_definition" => {
                    let spec = first(n, "enum_specifier")
                        .filter(|e| first(*e, "enumerator_list").is_some());
                    let alias = spec.and_then(|spec| {
                        kids(n)
                            .into_iter()
                            .rev()
                            .find(|c| c.kind() == "type_identifier")
                            .or_else(|| first(spec, "type_identifier"))
                    });
                    match (spec, alias) {
                        (Some(spec), Some(alias)) => {
                            c_enum(b, spec, &node_text(alias, src), line_no(n), src);
                        }
                        _ => below(&mut stack, kids(n), &parent),
                    }
                }
                "enum_specifier" => {
                    if let Some(name) = first(n, "type_identifier")
                        && first(n, "enumerator_list").is_some()
                    {
                        c_enum(b, n, &node_text(name, src), line_no(n), src);
                    }
                }
                _ => below(&mut stack, kids(n), &parent),
            }
        }
    }

    fn class(&mut self, b: &mut Builder, name: &str, id: &str) {
        self.classes.push((name.to_string(), id.to_string()));
        b.res.objc.push(format!("K\t{id}\t{name}"));
    }

    /// `@interface Name : Super <Protocols>`; gives its method declarations and its id.
    fn interface(
        &mut self,
        b: &mut Builder,
        n: Node<'t>,
        name: &str,
        src: &[u8],
    ) -> (Vec<Node<'t>>, String) {
        let id = b.id(&[name]);
        let loc = line(n);
        let children = kids(n);
        // `Foo (Cat)` and `Foo ()` extend a class that another `@interface` declares.
        let category = children.iter().any(|c| c.kind() == "(");
        if !category && !b.res.defs.iter().any(|d| d.id == id) {
            b.add_node(&id, name, loc);
            b.def(&id, name, name, loc);
        } else {
            b.add_node(&id, name, loc);
            b.contains(&id, loc);
        }
        self.class(b, name, &id);
        let mut methods = Vec::new();
        let mut colon = false;
        for c in children {
            match c.kind() {
                ":" => colon = true,
                "identifier" if colon => {
                    let base = node_text(c, src);
                    type_ref(b, &id, &base, "inherits", "", n);
                    self.bases.insert(id.clone(), base.into_owned());
                    colon = false;
                }
                "parameterized_arguments" => {
                    for t in kids(c).into_iter().filter(|t| t.kind() == "type_name") {
                        for p in kids(t)
                            .into_iter()
                            .filter(|p| p.kind() == "type_identifier")
                        {
                            type_ref(b, &id, &node_text(p, src), "implements", "", n);
                        }
                    }
                }
                "property_declaration" => {
                    for decl in kids(c)
                        .into_iter()
                        .filter(|d| d.kind() == "struct_declaration")
                    {
                        // `NSArray<Product *> *xs` names both types.
                        let mut seen = HashSet::new();
                        for part in kids(decl)
                            .into_iter()
                            .filter(|p| !matches!(p.kind(), "struct_declarator" | ";"))
                        {
                            for t in descendants(part) {
                                if t.kind() != "type_identifier" {
                                    continue;
                                }
                                let t = node_text(t, src);
                                if seen.insert(t.to_string()) {
                                    type_ref(b, &id, &t, "references", "field", c);
                                }
                            }
                        }
                        self.field(decl, &id, src);
                    }
                }
                "instance_variables" => self.ivars(c, &id, src),
                "method_declaration" => methods.push(c),
                _ => {}
            }
        }
        (methods, id)
    }

    /// The type of one property or ivar: a bare capitalized type and one name. A generic or
    /// `id<P>` types no receiver.
    fn field(&mut self, decl: Node<'_>, class: &str, src: &[u8]) {
        let children = kids(decl);
        let of = |kind: &str| -> Vec<Node<'_>> {
            children
                .iter()
                .copied()
                .filter(|c| c.kind() == kind)
                .collect()
        };
        let (types, names) = (of("type_identifier"), of("struct_declarator"));
        let ([ty], [name]) = (&types[..], &names[..]) else {
            return;
        };
        let ty = node_text(*ty, src);
        let inner = kids(*name);
        let [inner] = inner[..] else {
            return;
        };
        if !capitalized(&ty) {
            return;
        }
        let Some(field) = declarator_name(inner, src) else {
            return;
        };
        let old = self
            .fields
            .entry((class.to_string(), field))
            .or_insert_with(|| Some(ty.to_string()));
        if old.as_deref() != Some(&*ty) {
            *old = None;
        }
    }

    fn ivars(&mut self, n: Node<'_>, class: &str, src: &[u8]) {
        for iv in kids(n)
            .into_iter()
            .filter(|c| c.kind() == "instance_variable")
        {
            for decl in kids(iv)
                .into_iter()
                .filter(|c| c.kind() == "struct_declaration")
            {
                self.field(decl, class, src);
            }
        }
    }

    fn method(&mut self, b: &mut Builder, n: Node<'t>, parent: Option<String>, src: &[u8]) {
        let container = parent.unwrap_or_else(|| b.file_id.clone());
        let children = kids(n);
        let sigil = sigil(&children);
        // The selector is the identifier children: `-tableView:numberOfRowsInSection:`.
        let parts: Vec<Cow<'_, str>> = children
            .iter()
            .filter(|c| c.kind() == "identifier")
            .map(|c| node_text(*c, src))
            .collect();
        let name = parts.concat();
        if name.is_empty() {
            return;
        }
        let id = b.child_id(&container, &name);
        b.add_node(&id, &format!("{sigil}{name}"), line(n));
        // Not a type: no type reference binds to it.
        b.res.rust_only.push(id.clone());
        let arity = children
            .iter()
            .filter(|c| c.kind() == "method_parameter")
            .count();
        let key = (container.clone(), sigil, parts.join(":"), arity);
        self.selectors.insert(key, id.clone());
        self.local_names.insert((container.clone(), name));
        edge(b, &container, &id, Relation::METHOD, line_no(n), "");
        if n.kind() == "method_definition" {
            self.methods.push(Method {
                id,
                node: n,
                container,
            });
        }
    }

    /// The message sends, property reads and `@selector`s of the method bodies.
    fn calls(&mut self, b: &mut Builder, src: &[u8]) {
        let local_classes: HashMap<&str, &str> = self
            .classes
            .iter()
            .map(|(l, i)| (l.as_str(), i.as_str()))
            .collect();
        let class_names: HashMap<&str, &str> =
            local_classes.iter().map(|(&l, &i)| (i, l)).collect();
        let base = |class: &str| {
            self.bases
                .get(class)
                .and_then(|name| local_classes.get(name.as_str()))
                .map(|id| id.to_string())
        };
        let mut siblings: HashMap<&str, HashSet<&str>> = HashMap::new();
        for m in &self.methods {
            siblings.entry(&m.container).or_default().insert(&m.id);
        }
        // `Foo *f = ...;` of every body of the file, the first one kept.
        let mut table: HashMap<String, String> = HashMap::new();
        let mut sends: Vec<Send> = Vec::new();
        let mut called: HashSet<(&str, String)> = HashSet::new();
        let mut accessed: HashSet<(&str, String)> = HashSet::new();

        for m in &self.methods {
            let declarations = local_var_types(m.node, &mut table, src);
            let kind = sigil(&kids(m.node));
            let class = class_names.get(m.container.as_str()).copied();
            // The variables in scope with a class type, and those a `x.getter` can be read on
            // (with the sigil of the getter, "" for another type). The last of a name wins.
            let mut types: Vec<(String, String)> = Vec::new();
            let mut dots: Vec<(String, &'static str)> = vec![("self".into(), kind)];
            dots.extend(class.map(|c| (c.to_string(), "+")));
            // `None`: the scope that had these lengths ends.
            let mut stack = vec![(Some(m.node), 0, 0)];
            while let Some((n, types_len, dots_len)) = stack.pop() {
                let Some(n) = n else {
                    types.truncate(types_len);
                    dots.truncate(dots_len);
                    continue;
                };
                let k = n.kind();
                if matches!(k, "compound_statement" | "for_statement") {
                    stack.push((None, types.len(), dots.len()));
                } else if k == "block_literal" {
                    stack.push((None, usize::MAX, dots.len()));
                }
                let local = |name: &str| {
                    types
                        .iter()
                        .rev()
                        .find(|(v, _)| v == name)
                        .map(|(_, t)| t.clone())
                };
                match k {
                    "method_parameter" => {
                        if let Some(class) = class
                            && let Some(p) = first(n, "identifier")
                            && let Some(t) = first(n, "method_type")
                        {
                            let own = instance_pointer(t, class, src);
                            dots.push((node_text(p, src).into(), if own { "-" } else { "" }));
                        }
                    }
                    "declaration" | "parameter_declaration" | "for_statement" => {
                        let typ = n.child_by_field_name("type");
                        // Fast enumeration has the declarator right on the `for`.
                        let decls: Vec<Node<'_>> = if k == "for_statement" && typ.is_some() {
                            kids(n)
                                .into_iter()
                                .filter(|c| matches!(c.kind(), "identifier" | "pointer_declarator"))
                                .take(1)
                                .collect()
                        } else {
                            (0..)
                                .zip(kids(n))
                                .filter(|&(i, _)| n.field_name_for_child(i) == Some("declarator"))
                                .map(|(_, c)| c)
                                .collect()
                        };
                        for mut decl in decls {
                            if decl.kind() == "init_declarator" {
                                let Some(inner) = decl.child_by_field_name("declarator") else {
                                    continue;
                                };
                                decl = inner;
                            }
                            let Some(var) = declarator_name(decl, src) else {
                                continue;
                            };
                            let pointer = decl.kind() == "pointer_declarator"
                                && decl
                                    .child_by_field_name("declarator")
                                    .is_some_and(|i| i.kind() == "identifier");
                            let own = class.is_some()
                                && typ.map(|t| node_text(t, src)).as_deref() == class;
                            dots.push((var, if pointer && own { "-" } else { "" }));
                        }
                    }
                    _ => {}
                }
                if let Some((var, t)) = declarations.get(&n.start_byte()) {
                    types.push((var.clone(), t.clone()));
                }
                let local = |name: &str| {
                    types
                        .iter()
                        .rev()
                        .find(|(v, _)| v == name)
                        .map(|(_, t)| t.clone())
                };
                if k == "message_expression" {
                    let method = n.child_by_field_name("method");
                    let recv = n.child_by_field_name("receiver");
                    let name = recv
                        .filter(|r| r.kind() == "identifier")
                        .map_or_else(String::new, |r| node_text(r, src).into_owned());
                    let ty = local(&name);
                    // `[Foo alloc]` references `Foo`.
                    if !name.is_empty()
                        && ty.is_none()
                        && method.is_some_and(|m| {
                            m.kind() == "identifier" && node_text(m, src) == "alloc"
                        })
                    {
                        type_ref(b, &m.id, &name, "references", "type", n);
                    }
                    let children = kids(n);
                    let parts: Vec<Cow<'_, str>> = (0..)
                        .zip(&children)
                        .filter(|&(i, c)| {
                            n.field_name_for_child(i) == Some("method") && c.kind() == "identifier"
                        })
                        .map(|(_, c)| node_text(*c, src))
                        .collect();
                    let callee = parts.concat();
                    if !callee.is_empty() {
                        // The class the receiver is of, and the sigil of the methods it takes.
                        let mut owner: Option<String> = None;
                        let mut sig = "-";
                        if !name.is_empty() {
                            if name == "self" {
                                (owner, sig) = (Some(m.container.clone()), kind);
                            } else if name == "super" {
                                (owner, sig) = (base(&m.container), kind);
                            } else if let Some(t) = &ty {
                                owner = local_classes.get(t.as_str()).map(|i| i.to_string());
                            } else if let Some(id) = local_classes.get(name.as_str()) {
                                (owner, sig) = (Some(id.to_string()), "+");
                            }
                        } else if let Some(r) = recv.filter(|r| r.kind() == "message_expression")
                            && let Some(inner) = r.child_by_field_name("receiver")
                            && let Some(sel) = r.child_by_field_name("method")
                            && inner.kind() == "identifier"
                            && local(&node_text(inner, src)).is_none()
                            && node_text(sel, src) == "alloc"
                        {
                            owner = local_classes
                                .get(&*node_text(inner, src))
                                .map(|i| i.to_string());
                        }
                        let arity = children.iter().filter(|c| c.kind() == ":").count();
                        let local_name = owner.as_ref().is_some_and(|o| {
                            self.local_names.contains(&(o.clone(), callee.clone()))
                        });
                        let mut key = (String::new(), sig, parts.join(":"), arity);
                        let mut candidate = None;
                        let mut visited = HashSet::new();
                        while let Some(o) = owner {
                            if !visited.insert(o.clone()) {
                                break;
                            }
                            key.0 = o;
                            candidate = self.selectors.get(&key);
                            if candidate.is_some() {
                                break;
                            }
                            owner = base(&key.0);
                        }
                        if let Some(c) = candidate
                            && *c != m.id
                            && called.insert((&m.id, c.clone()))
                        {
                            edge(b, &m.id, c, Relation::CALLS, line_no(n), "call");
                        }
                        let mut send = |field, receiver, ty| {
                            sends.push(Send {
                                caller: m.id.clone(),
                                field,
                                receiver,
                                ty,
                                callee: callee.clone(),
                                line: line_no(n),
                            });
                        };
                        if !name.is_empty() && !local_name && candidate.is_none() {
                            send(false, name, ty.unwrap_or_default());
                        } else if let Some(r) = recv.filter(|r| r.kind() == "field_expression")
                            && let [object, dot, field] = kids(r)[..]
                            && object.kind() == "identifier"
                            && node_text(object, src) == "self"
                            && dot.kind() == "."
                            && field.kind() == "field_identifier"
                        {
                            // Only `[self.field msg]`: `Foo.shared` must not read as a class.
                            send(true, node_text(field, src).into_owned(), String::new());
                        }
                    }
                } else if k == "field_expression" {
                    let mut recv = n.child_by_field_name("argument");
                    while let Some(r) = recv
                        && r.kind() == "parenthesized_expression"
                        && r.named_child_count() == 1
                    {
                        recv = r.named_child(0);
                    }
                    if let Some(r) = recv.filter(|r| r.kind() == "identifier")
                        && n.child_by_field_name("operator")
                            .is_some_and(|o| o.kind() == ".")
                        && let Some(field) = n.child_by_field_name("field")
                    {
                        let r = node_text(r, src);
                        let sig = dots.iter().rev().find(|(v, _)| *v == r).map(|(_, s)| *s);
                        if let Some(sig) = sig.filter(|s| !s.is_empty()) {
                            let field = node_text(field, src).into_owned();
                            let key = (m.container.clone(), sig, field, 0);
                            if let Some(target) = self.selectors.get(&key)
                                && siblings
                                    .get(m.container.as_str())
                                    .is_some_and(|s| s.contains(target.as_str()))
                                && *target != m.id
                                && accessed.insert((&m.id, target.clone()))
                            {
                                edge(b, &m.id, target, rel("accesses"), line_no(n), "");
                            }
                        }
                    }
                } else if k == "selector_expression" {
                    // `@selector(do:with:)`: the one method of the file with that name.
                    let name: String = kids(n)
                        .into_iter()
                        .filter(|c| c.kind() == "identifier")
                        .map(|c| node_text(c, src))
                        .collect();
                    let mut hits: Vec<&String> = self
                        .methods
                        .iter()
                        .filter(|x| x.id != m.id && x.id == make_id(&[&x.container, &name]))
                        .map(|x| &x.id)
                        .collect();
                    hits.sort();
                    hits.dedup();
                    if !name.is_empty()
                        && let [hit] = hits[..]
                        && called.insert((&m.id, hit.clone()))
                    {
                        edge(b, &m.id, hit, Relation::CALLS, line_no(n), "call");
                    }
                }
                stack.extend(kids(n).into_iter().rev().map(|c| (Some(c), 0, 0)));
            }
        }
        for s in sends {
            let mut ty = s.ty;
            // A capitalized receiver that no local shadows is a class name.
            if ty.is_empty() && !s.field && !capitalized(&s.receiver) {
                ty = table.get(&s.receiver).cloned().unwrap_or_default();
            }
            b.res.objc.push(format!(
                "C\t{}\t{}\t{}\t{ty}\t{}\t{}",
                s.caller,
                if s.field { "f" } else { "r" },
                s.receiver,
                s.callee,
                s.line
            ));
        }
    }
}

fn sigil(children: &[Node<'_>]) -> &'static str {
    let plus = children
        .iter()
        .find(|c| matches!(c.kind(), "+" | "-"))
        .is_some_and(|c| c.kind() == "+");
    if plus { "+" } else { "-" }
}

/// One pointer to `class`, parameter qualifiers aside.
fn instance_pointer(method_type: Node<'_>, class: &str, src: &[u8]) -> bool {
    let Some(typ) = first(method_type, "type_name") else {
        return false;
    };
    if method_type.has_error() {
        return false;
    }
    let mut parts: Vec<Node<'_>> = kids(typ)
        .into_iter()
        .filter(|c| {
            c.is_named()
                && !matches!(
                    c.kind(),
                    "type_qualifier" | "protocol_qualifier" | "comment"
                )
        })
        .collect();
    // The grammar can read a leading nullability word as a type.
    if parts.len() == 3 && matches!(&*node_text(parts[0], src), "nonnull" | "null_unspecified") {
        parts.remove(0);
    }
    matches!(parts[..], [t, p] if t.kind() == "type_identifier"
        && node_text(t, src) == class
        && p.kind() == "abstract_pointer_declarator"
        && p.child_by_field_name("declarator").is_none())
}

/// Upstream `_objc_local_var_types`: `Foo *f = ...;` in a body. Gives the declarations of a
/// capitalized variable by their start byte, which shadow a class in their scope.
fn local_var_types(
    body: Node<'_>,
    table: &mut HashMap<String, String>,
    src: &[u8],
) -> HashMap<u32, (String, String)> {
    let mut out = HashMap::new();
    let mut stack = vec![body];
    while let Some(n) = stack.pop() {
        if n.kind() == "method_definition" && n != body {
            continue;
        }
        if n.kind() == "declaration"
            && let Some(t) = n
                .child_by_field_name("type")
                .or_else(|| first(n, "type_identifier"))
            && t.kind() == "type_identifier"
        {
            let ty = node_text(t, src);
            let decls: Vec<Node<'_>> = kids(n)
                .into_iter()
                .filter(|c| {
                    matches!(
                        c.kind(),
                        "identifier" | "pointer_declarator" | "init_declarator"
                    )
                })
                .collect();
            if capitalized(&ty)
                && let [decl] = decls[..]
                && let Some(var) = declarator_name(decl, src)
            {
                table.entry(var.clone()).or_insert_with(|| ty.to_string());
                if capitalized(&var) {
                    out.insert(n.start_byte(), (var, ty.to_string()));
                }
            }
        }
        stack.extend(kids(n));
    }
    out
}

/// `enum Name { ... }`: its node and a `case_of` edge per enumerator.
fn c_enum(b: &mut Builder, spec: Node<'_>, name: &str, at: i64, src: &[u8]) {
    let id = b.id(&[name]);
    b.def(&id, name, name, model_line(at));
    let Some(body) = first(spec, "enumerator_list") else {
        return;
    };
    for member in kids(body).into_iter().filter(|c| c.kind() == "enumerator") {
        if let Some(m) = first(member, "identifier") {
            b.enum_member(&id, &node_text(m, src), line(member), true, false);
        }
    }
}

/// A `typedef NS_ENUM(Type, Name) { ... };`, which the grammar does not read as an enum.
struct MacroEnum {
    name: String,
    line: i64,
    body: std::ops::Range<usize>,
    body_row: i64,
}

/// Upstream `_macro_enum_members`, first half: the typedefs of the file.
fn macro_enums(root: Node<'_>, src: &[u8]) -> Vec<MacroEnum> {
    if !has(src, b"NS_") {
        return Vec::new();
    }
    let tokens = leaves(root);
    let mut out = Vec::new();
    for mac in descendants(root) {
        if mac.kind() != "macro_type_specifier"
            || !mac.child_by_field_name("name").is_some_and(|n| {
                matches!(
                    &*node_text(n, src),
                    "NS_ENUM" | "NS_OPTIONS" | "NS_CLOSED_ENUM"
                )
            })
        {
            continue;
        }
        let (start, end) = (mac.start_byte(), mac.end_byte());
        let before = tokens.partition_point(|t| t.end_byte() <= start);
        if before == 0 || tokens[before - 1].kind() != "typedef" {
            continue;
        }
        let own = leaves(mac);
        let only = |kind: &str| -> Option<Node<'_>> {
            let mut it = own.iter().filter(|t| t.kind() == kind);
            it.next().copied().filter(|_| it.next().is_none())
        };
        let (Some(open), Some(close), Some(comma)) = (only("("), only(")"), only(",")) else {
            continue;
        };
        if !(open.end_byte() <= comma.start_byte() && comma.end_byte() <= close.start_byte()) {
            continue;
        }
        let types: Vec<Node<'_>> = descendants(mac)
            .into_iter()
            .filter(|n| {
                n.kind() == "type_descriptor"
                    && open.end_byte() <= n.start_byte()
                    && n.end_byte() <= comma.start_byte()
            })
            .collect();
        let outer: Vec<Node<'_>> = types
            .iter()
            .copied()
            .filter(|n| {
                !types.iter().any(|o| {
                    o != n && o.start_byte() <= n.start_byte() && n.end_byte() <= o.end_byte()
                })
            })
            .collect();
        let names: Vec<Node<'_>> = own
            .iter()
            .copied()
            .filter(|t| {
                comma.end_byte() <= t.start_byte()
                    && t.start_byte() < close.start_byte()
                    && t.is_named()
            })
            .collect();
        let ([ty], [name]) = (&outer[..], &names[..]) else {
            continue;
        };
        if !matches!(name.kind(), "identifier" | "type_identifier") {
            continue;
        }
        // No stray token inside either argument.
        let inside = |t: &Node<'_>, n: &Node<'_>| {
            n.start_byte() <= t.start_byte() && t.end_byte() <= n.end_byte()
        };
        if own.iter().any(|t| {
            t.is_missing()
                || (open.end_byte() <= t.start_byte()
                    && t.start_byte() < comma.start_byte()
                    && !inside(t, ty))
                || (comma.end_byte() <= t.start_byte()
                    && t.start_byte() < close.start_byte()
                    && !inside(t, name))
        }) {
            continue;
        }
        let after = &tokens[tokens.partition_point(|t| t.start_byte() < end)..];
        let Some(brace) = after.first().filter(|t| t.kind() == "{") else {
            continue;
        };
        let mut depth = 0;
        let close_brace = after.iter().find(|t| {
            match t.kind() {
                "{" => depth += 1,
                "}" => depth -= 1,
                _ => {}
            }
            depth == 0
        });
        let Some(last) = close_brace else {
            continue;
        };
        let Some(semi) = after
            .iter()
            .find(|t| t.start_byte() >= last.end_byte() && t.kind() == ";" && !t.is_missing())
        else {
            continue;
        };
        let trailer = enum_text(&src[last.start_byte() as usize..semi.end_byte() as usize]);
        if !WHOLE_TRAILER_RE.match_string(&trailer) {
            continue;
        }
        out.push(MacroEnum {
            name: node_text(*name, src).into_owned(),
            line: line_no(mac),
            body: brace.start_byte() as usize..last.end_byte() as usize,
            body_row: i64::from(brace.start_position().row),
        });
    }
    out
}

impl MacroEnum {
    /// Upstream `_macro_enum_members`, second half: the body parsed as a plain enum, and each
    /// member mapped back to the same bytes of the file. `None` when it does not parse cleanly.
    fn members(&self, src: &[u8]) -> Option<Vec<(String, i64)>> {
        let prefix = format!("enum {} ", self.name);
        let body = &src[self.body.clone()];
        let fragment = [prefix.as_bytes(), body, b";"].concat();
        let lang = arborist_grammars::objc::language();
        // The grammar splits `Name __attribute__((..)) = value`: blank the attribute.
        let masked = parse_root(&fragment, lang, |root| {
            let mut masked = fragment.clone();
            if !root.has_error() || !has(&fragment, b"__attribute__") {
                return masked;
            }
            for attr in descendants(root) {
                if attr.kind() != "attribute_specifier"
                    || attr.has_error()
                    || attr.parent().is_none_or(|p| p.kind() != "enumerator_list")
                {
                    continue;
                }
                let end = attr.end_byte() as usize;
                let prev = attr.parent().and_then(|p| {
                    let before = kids(p).into_iter().take_while(|c| *c != attr);
                    before.filter(|c| c.is_named()).last()
                });
                if prev.is_none_or(|p| {
                    p.kind() != "enumerator" || p.child_by_field_name("value").is_some()
                }) || !fragment[end..].trim_ascii_start().starts_with(b"=")
                {
                    continue;
                }
                for c in &mut masked[attr.start_byte() as usize..end] {
                    if !matches!(*c, b'\r' | b'\n') {
                        *c = b' ';
                    }
                }
            }
            masked
        })?;
        parse_root(&masked, lang, |root| {
            let specs: Vec<Node<'_>> = descendants(root)
                .into_iter()
                .filter(|n| n.kind() == "enum_specifier")
                .collect();
            let [spec] = specs[..] else {
                return None;
            };
            let name = spec.child_by_field_name("name")?;
            let list = spec.child_by_field_name("body")?;
            if root.has_error()
                || node_text(name, &fragment) != self.name
                || list.kind() != "enumerator_list"
                || list.start_byte() as usize != prefix.len()
                || list.end_byte() as usize != prefix.len() + body.len()
            {
                return None;
            }
            let children = kids(list);
            // A conditional member would give a partial enum.
            if children.iter().any(|c| {
                !matches!(
                    c.kind(),
                    "{" | "}" | "," | "comment" | "enumerator" | "attribute_specifier"
                )
            }) {
                return None;
            }
            let mut out = Vec::new();
            let mut previous = None;
            for m in children.iter().filter(|c| c.kind() == "enumerator") {
                // The grammar accepts `Bad Other` as two members.
                if previous.is_some_and(|p| {
                    !children.iter().any(|t| {
                        t.kind() == "," && p <= t.start_byte() && t.start_byte() < m.start_byte()
                    })
                }) {
                    return None;
                }
                let id = m
                    .child_by_field_name("name")
                    .or_else(|| first(*m, "identifier"))?;
                if m.has_error() || id.start_byte() < list.start_byte() {
                    return None;
                }
                let at = (id.start_byte() - list.start_byte()) as usize + self.body.start;
                let text = node_text(id, &fragment);
                if src.get(at..at + text.len()) != Some(text.as_bytes()) {
                    return None;
                }
                let row = i64::from(id.start_position().row - list.start_position().row);
                out.push((text.into_owned(), self.body_row + row + 1));
                previous = Some(m.end_byte());
            }
            Some(out)
        })?
    }
}

/// (id, name, file) of each class of the ObjC files.
fn classes<'r>(results: &'r [Cow<'_, Result>]) -> Vec<(&'r str, &'r str, &'r str)> {
    let mut out = Vec::new();
    for r in results {
        for f in &r.objc {
            if let ["K", id, name] = f.split('\t').collect::<Vec<_>>()[..] {
                out.push((id, name, r.file.as_str()));
            }
        }
    }
    out
}

fn stem(file: &str) -> String {
    let base = path::base(file);
    base.rsplit_once('.')
        .map_or(base.clone(), |(s, _)| s.to_string())
}

/// The classes of one name in the header and implementation files of one directory and stem
/// (`Foo+Cat` is `Foo`), as (file, id): the header's first, the one the others become.
fn twins<'r>(classes: &[(&'r str, &'r str, &'r str)]) -> Vec<Vec<(&'r str, &'r str)>> {
    // (directory, base stem, name) -> (file, id)
    type Groups<'r> = BTreeMap<(String, String, &'r str), Vec<(&'r str, &'r str)>>;
    let mut groups = Groups::new();
    for &(id, name, file) in classes {
        let s = stem(file);
        let key = (path::dir(file), base_stem(&s).to_string(), name);
        let group = groups.entry(key).or_default();
        if !group.contains(&(file, id)) {
            group.push((file, id));
        }
    }
    let mut out = Vec::new();
    for mut group in groups.into_values().filter(|g| g.len() > 1) {
        group.sort();
        let headers: Vec<usize> = (0..group.len())
            .filter(|&i| group[i].0.ends_with(".h"))
            .collect();
        let base: Vec<usize> = headers
            .iter()
            .copied()
            .filter(|&i| !stem(group[i].0).contains('+'))
            .collect();
        let keeper = match (&base[..], headers.first()) {
            ([one], _) => *one,
            ([], Some(&first)) => first,
            _ => continue,
        };
        group[..=keeper].rotate_right(1);
        out.push(group);
    }
    out
}

/// The classes that become another one, so that no type reference binds to them.
pub(crate) fn folded<'r>(results: &'r [Cow<'_, Result>]) -> HashSet<&'r str> {
    let mut out = HashSet::new();
    for group in twins(&classes(results)) {
        out.extend(group[1..].iter().map(|&(_, id)| id));
    }
    out
}

/// The corpus passes: a class of a header and of its implementation is one node, then each
/// message a file could not bind goes to the method of its receiver's class.
pub(crate) fn resolve(
    results: &[Cow<'_, Result>],
    nodes: &mut [Vec<GraphNode>],
    edges: &mut [Vec<Edge>],
) {
    let classes = classes(results);
    if classes.is_empty() {
        return;
    }
    let moved = fold(&classes, nodes, edges);
    let new_id = |id: &str| moved.get(id).map_or_else(|| id.to_string(), Clone::clone);
    bind_sends(results, &classes, &new_id, nodes, edges);
}

/// Upstream `_merge_decl_def_classes`: the classes of one name in the header and implementation
/// files of one directory and stem (`Foo+Cat` is `Foo`) become the header's, and so do their
/// methods of one selector. Gives each id that went and the one that took its place.
fn fold(
    classes: &[(&str, &str, &str)],
    nodes: &mut [Vec<GraphNode>],
    edges: &mut [Vec<Edge>],
) -> HashMap<String, String> {
    let is_header = |f: &str| f.ends_with(".h");
    let mut methods: HashMap<&str, Vec<&str>> = HashMap::new();
    for e in edges.iter().flatten() {
        if e.relation == Relation::METHOD {
            methods.entry(&e.source).or_default().push(&e.target);
        }
    }
    let by_id: HashMap<&str, &GraphNode> =
        nodes.iter().flatten().map(|n| (n.id.as_str(), n)).collect();

    let mut moved: HashMap<String, String> = HashMap::new();
    // kept id -> (file, location) of its definition
    let mut defined: HashMap<String, (String, String)> = HashMap::new();
    for group in twins(classes) {
        let keeper = group[0];
        let mut define = |kept: &str, gone: &str, file: &str| {
            if !is_header(file)
                && let Some(n) = by_id.get(gone)
            {
                defined
                    .entry(kept.to_string())
                    .or_insert_with(|| (file.to_string(), n.source_location.to_string()));
            }
        };
        // selector -> method id, the keeper's first
        let mut members: HashMap<&str, &str> = HashMap::new();
        for (file, id) in group {
            if id != keeper.1 {
                define(keeper.1, id, file);
                moved.insert(id.to_string(), keeper.1.to_string());
            }
            for &m in methods.get(id).into_iter().flatten() {
                let Some(n) = by_id.get(m) else {
                    continue;
                };
                let kept = *members
                    .entry(n.label.trim_start_matches(['+', '-']))
                    .or_insert(m);
                if kept != m {
                    define(kept, m, file);
                    moved.insert(m.to_string(), kept.to_string());
                }
            }
        }
    }
    if moved.is_empty() {
        return moved;
    }
    for part in nodes.iter_mut() {
        part.retain(|n| !moved.contains_key(n.id.as_str()));
        for n in part {
            if let Some((file, loc)) = defined.get(n.id.as_str()) {
                n.attributes.insert("definition_file", file);
                n.attributes.insert("definition_location", loc);
            }
        }
    }
    let merged: HashSet<&str> = moved.values().map(String::as_str).collect();
    let mut seen = HashSet::new();
    for part in edges.iter_mut() {
        part.retain_mut(|e| {
            let own = e.source == e.target;
            for end in [&mut e.source, &mut e.target] {
                if let Some(to) = moved.get(end.as_str()) {
                    *end = to.into();
                }
            }
            if !merged.contains(e.source.as_str()) && !merged.contains(e.target.as_str()) {
                return true;
            }
            // A repeat call site is no twin of the merge.
            let site =
                (e.relation == Relation::CALLS).then_some((e.source_file, e.source_location));
            (own || e.source != e.target)
                && seen.insert((e.source, e.target, e.relation, e.context, site))
        });
    }
    moved
}

/// Upstream `_resolve_objc_member_calls`: `self`, `super` and a class name are certain
/// (EXTRACTED), a typed variable, property or ivar INFERRED. No edge for an unknown receiver, or
/// a class name that several classes answer to unless one alone defines the method.
fn bind_sends(
    results: &[Cow<'_, Result>],
    classes: &[(&str, &str, &str)],
    new_id: &dyn Fn(&str) -> String,
    nodes: &[Vec<GraphNode>],
    edges: &mut [Vec<Edge>],
) {
    if !results
        .iter()
        .any(|r| r.objc.iter().any(|f| f.starts_with("C\t")))
    {
        return;
    }
    let key = |name: &str| -> String {
        name.chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_ascii_lowercase()
    };
    let mut named: HashMap<String, Vec<String>> = HashMap::new();
    for &(id, name, _) in classes {
        let id = new_id(id);
        let of = named.entry(key(name)).or_default();
        if !of.contains(&id) {
            of.push(id);
        }
    }
    // (class, field) -> type, `None` after two different ones
    let mut fields: HashMap<(String, &str), Option<&str>> = HashMap::new();
    for f in results.iter().flat_map(|r| &r.objc) {
        if let ["F", class, field, ty] = f.split('\t').collect::<Vec<_>>()[..] {
            let old = fields.entry((new_id(class), field)).or_insert(Some(ty));
            if *old != Some(ty) {
                *old = None;
            }
        }
    }
    let by_id: HashMap<&str, &GraphNode> =
        nodes.iter().flatten().map(|n| (n.id.as_str(), n)).collect();
    let mut methods: HashMap<(&str, &str), &str> = HashMap::new();
    let mut enclosing: HashMap<&str, &str> = HashMap::new();
    let mut bases: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut pairs: HashSet<(String, String)> = HashSet::new();
    for e in edges.iter().flatten() {
        pairs.insert((e.source.to_string(), e.target.to_string()));
        if e.relation == Relation::METHOD {
            enclosing.entry(&e.target).or_insert(&e.source);
            if let Some(n) = by_id.get(e.target.as_str()) {
                let selector = n.label.trim_start_matches(['+', '-']);
                methods.insert((&e.source, selector), &e.target);
            }
        } else if e.relation == Relation::INHERITS {
            bases.entry(&e.source).or_default().push(&e.target);
        }
    }
    // A property of a superclass types `self.<field>` in the subclass too.
    let field_type = |class: &str, field: &str| -> Option<&str> {
        let mut seen = HashSet::new();
        let mut queue = VecDeque::from([class]);
        while let Some(c) = queue.pop_front() {
            if !seen.insert(c) {
                continue;
            }
            if let Some(Some(t)) = fields.get(&(c.to_string(), field)) {
                return Some(t);
            }
            queue.extend(bases.get(c).into_iter().flatten());
        }
        None
    };
    // A definition, not a header's declaration alone.
    let defines = |id: &str| {
        by_id.get(id).is_some_and(|n| {
            n.attributes.get("definition_file").is_some()
                || n.source_file.ends_with(".m")
                || n.source_file.ends_with(".mm")
        })
    };
    let mut made = Vec::new();
    for r in results {
        for f in &r.objc {
            let ["C", caller, kind, receiver, ty, callee, line] =
                f.split('\t').collect::<Vec<_>>()[..]
            else {
                continue;
            };
            let caller = new_id(caller);
            let own = enclosing.get(caller.as_str()).copied();
            let of = |name: &str| named.get(&key(name)).cloned().unwrap_or_default();
            let mut certain = false;
            let types = if kind == "f" {
                own.and_then(|c| field_type(c, receiver))
                    .map_or_else(Vec::new, of)
            } else if matches!(receiver, "self" | "super") {
                certain = true;
                own.map(str::to_string).into_iter().collect()
            } else if ty.is_empty() && capitalized(receiver) {
                certain = true;
                of(receiver)
            } else {
                Some(ty)
                    .filter(|t| !t.is_empty())
                    .or_else(|| own.and_then(|c| field_type(c, receiver)))
                    .map_or_else(Vec::new, of)
            };
            let method = |class: &str| methods.get(&(class, callee)).copied();
            let (target, relation) = match &types[..] {
                [] => continue,
                [class] => match method(class) {
                    Some(m) => (m.to_string(), Relation::CALLS),
                    None => (class.clone(), Relation::REFERENCES),
                },
                // One class split over directories: the one definition, if only one.
                many => {
                    let mut found: Vec<&str> = many
                        .iter()
                        .filter_map(|c| method(c))
                        .filter(|m| defines(m))
                        .collect();
                    found.sort();
                    found.dedup();
                    let [m] = found[..] else {
                        continue;
                    };
                    (m.to_string(), Relation::CALLS)
                }
            };
            if target == caller || !pairs.insert((caller.clone(), target.clone())) {
                continue;
            }
            made.push(Edge {
                source: caller.into(),
                target: target.into(),
                relation,
                context: "call",
                confidence: if certain {
                    Confidence::EXTRACTED
                } else {
                    Confidence::INFERRED
                },
                confidence_score: if certain { 0.0 } else { 0.85 },
                source_file: file_of(&r.file),
                source_location: model_line(line.parse().unwrap_or_default()),
                ..Edge::default()
            });
        }
    }
    if let Some(part) = edges.last_mut() {
        part.extend(made);
    }
}
