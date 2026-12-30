//! #975: upstream 0.9.138 `extractors/blood_ts.py` and `blood_dispatch.py`: namespaces,
//! functions and methods, types with their variants, `impl`, `test`/`prop`, the manifest of
//! `package.blood`, same-file calls and type references. The grammar is in the binary, so
//! upstream's regex fallback is not ported; only its manifest reader is, which upstream uses
//! with the grammar too. A qualified call (`Cart.new()`, `std.num.by_key()`) goes to [`bind`]
//! as `Result::blood_refs`.

use std::borrow::Cow;
use std::sync::LazyLock;

use arborist::Node;
use gostd::regexp::Regexp;

use super::builder::{Builder, line, node_text, parse_root};
use super::extract::{Def, Result};
use crate::fasthash::{HashMap, HashSet};
use crate::idutil::{make_id, salt_id};
use crate::model::{
    Confidence, Edge, Loc, Node as GraphNode, Relation, file_of, line as at_line, rel,
};

/// The item keywords and other words that look like a callee.
const KEYWORDS: &[&str] = &[
    "if",
    "else",
    "while",
    "for",
    "match",
    "loop",
    "return",
    "let",
    "const",
    "fn",
    "struct",
    "enum",
    "trait",
    "impl",
    "type",
    "test",
    "prop",
    "needs",
    "fails",
    "provide",
    "where",
    "requires",
    "ensures",
    "from",
    "defer",
    "errdefer",
    "move",
    "mut",
    "view",
    "as",
    "in",
    "is",
    "break",
    "continue",
    "and",
    "or",
    "not",
    "true",
    "false",
    "self",
    "Self",
    "recur",
    "namespace",
    "race",
    "linear",
    "pub",
    "extern",
    "export",
    "async",
    "unsafe",
    "await",
    "yield",
    "throw",
    "catch",
    "service",
    "layer",
    "bundle",
];

macro_rules! regexps {
    ($($name:ident = $re:expr;)*) => {
        $(static $name: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile($re));)*
    };
}

regexps! {
    TYPE_TOK = r"(?:r#)?[A-Za-z_]\w*(?:\.(?:r#)?[A-Za-z_]\w*)*";
    TYPE_NAME = r"^\s*(?:r#)?[A-Za-z_][\w.#]*";
    TEST_NAME = r#"^\s*"((?:\\.|[^"\\\n])*)""#;
    DEPS = r"\bdeps\s*:\s*\[";
    NAME_FIELD = r#"\bname\s*:\s*"([^"\n]+)""#;
}

/// Spaces for `src[range]`, but for the line breaks.
fn blank(src: &mut [u8], range: std::ops::Range<usize>) {
    for b in &mut src[range] {
        if *b != b'\n' {
            *b = b' ';
        }
    }
}

/// The `Capitalized { .. }` that opens a manifest.
struct Manifest {
    /// The file with its comments and literals blank.
    blanked: Vec<u8>,
    /// The head word, the `{` and the `}` that closes it (or where the items start).
    head: (usize, usize),
    open: usize,
    end: usize,
}

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// The first byte at or after `i` that is no white space and in no `//` comment.
fn skip_trivia(src: &[u8], mut i: usize) -> usize {
    loop {
        match src.get(i..) {
            Some([c, ..]) if c.is_ascii_whitespace() => i += 1,
            Some([b'/', b'/', ..]) => i += src[i..].iter().take_while(|&&c| c != b'\n').count(),
            _ => return i,
        }
    }
}

/// The head word and the `{` of a file that opens with `Capitalized {`.
fn manifest_head(src: &[u8]) -> Option<((usize, usize), usize)> {
    let start = skip_trivia(src, 0);
    if !src.get(start)?.is_ascii_uppercase() {
        return None;
    }
    let stop = start + src[start..].iter().take_while(|&&c| is_word(c)).count();
    let open = skip_trivia(src, stop);
    (src.get(open) == Some(&b'{')).then_some(((start, stop), open))
}

/// `src` with its comments, strings and char literals blank, in one pass. Upstream's pattern,
/// and raw strings. What no quote closes stays.
fn blank_literals(src: &[u8]) -> Vec<u8> {
    let mut out = src.to_vec();
    let count = |from: usize, c: u8| src[from..].iter().take_while(|&&b| b == c).count();
    // What an earlier search showed: no `"""` closes, no `"` closes before `open_line`, and
    // no raw string of `open_raw` `#` or more closes.
    let (mut no_triple, mut open_line, mut open_raw) = (false, 0, usize::MAX);
    let mut i = 0;
    while i < src.len() {
        let mut end = None;
        match src[i] {
            b'/' if src.get(i + 1) == Some(&b'/') => {
                end = Some(i + src[i..].iter().take_while(|&&c| c != b'\n').count());
            }
            b'r' if i == 0 || !is_word(src[i - 1]) => {
                let hashes = count(i + 1, b'#');
                let quote = i + 1 + hashes;
                if src.get(quote) == Some(&b'"') && hashes < open_raw {
                    let mut j = quote + 1;
                    while j < src.len() && end.is_none() {
                        if src[j] == b'"' && count(j + 1, b'#') >= hashes {
                            end = Some(j + 1 + hashes);
                        }
                        j += 1;
                    }
                    if end.is_none() {
                        open_raw = hashes;
                    }
                }
            }
            b'"' => {
                if !no_triple && src[i..].starts_with(b"\"\"\"") {
                    let mut j = i + 3;
                    while j < src.len() && !src[j..].starts_with(b"\"\"\"") {
                        j += if src[j] == b'\\' { 2 } else { 1 };
                    }
                    end = (j < src.len()).then_some(j + 3);
                    no_triple = end.is_none();
                }
                if end.is_none() && i >= open_line {
                    let mut j = i + 1;
                    while j < src.len() && !matches!(src[j], b'"' | b'\n') {
                        // A `\` takes the next byte, but for a line break.
                        let escape = src[j] == b'\\' && src.get(j + 1) != Some(&b'\n');
                        j += if escape { 2 } else { 1 };
                    }
                    if src.get(j) == Some(&b'"') {
                        end = Some(j + 1);
                    } else {
                        open_line = j;
                    }
                }
            }
            b'\'' => {
                // One char or one escape.
                let escape = src.get(i + 1) == Some(&b'\\');
                let first = i + 1 + usize::from(escape);
                if src
                    .get(first)
                    .is_some_and(|&c| c != b'\n' && (escape || c != b'\''))
                {
                    let mut close = first + 1;
                    while src.get(close).is_some_and(|&c| c & 0xC0 == 0x80) {
                        close += 1;
                    }
                    end = (src.get(close) == Some(&b'\'')).then_some(close + 1);
                }
            }
            _ => {}
        }
        match end {
            Some(end) => {
                let end = end.min(src.len());
                blank(&mut out, i..end);
                i = end;
            }
            None => i += 1,
        }
    }
    out
}

/// Where the first line after `from` that starts an item is, else the end of `src`.
fn first_item(src: &[u8], from: usize) -> usize {
    const ITEMS: &[&[u8]] = &[
        b"fn",
        b"pub",
        b"struct",
        b"enum",
        b"trait",
        b"impl",
        b"service",
        b"layer",
        b"bundle",
        b"const",
        b"type",
        b"test",
        b"prop",
        b"namespace",
    ];
    (from + 1..src.len())
        .filter(|&i| src[i - 1] == b'\n')
        .find(|&i| {
            let word = src[i..].iter().take_while(|&&c| is_word(c)).count();
            src[i] == b'@' || ITEMS.contains(&&src[i..i + word])
        })
        .map_or(src.len(), |i| i - 1)
}

fn manifest_span(src: &[u8]) -> Option<Manifest> {
    let (head, open) = manifest_head(src)?;
    let blanked = blank_literals(src);
    let mut end = closing(&blanked, open, b'{', b'}');
    // A `{` that nothing closes must not take the items.
    if end == blanked.len() {
        end = first_item(&blanked, open);
    }
    Some(Manifest {
        blanked,
        head,
        open,
        end,
    })
}

/// `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_blood(rel_path: &str, src: &[u8]) -> Option<Result> {
    let mut code = src.to_vec();
    // A `#![..]` is an attribute of the grammar.
    if code.starts_with(b"#!") && !code.starts_with(b"#![") {
        let line_end = code.iter().position(|&c| c == b'\n').unwrap_or(code.len());
        blank(&mut code, 0..line_end);
    }
    let start = code.clone();
    let manifest = manifest_span(&code);
    // The grammar takes the items after a manifest into it.
    if let Some(m) = &manifest {
        let end = (m.end + 1).min(code.len());
        blank(&mut code, m.head.0..end);
    }
    parse_root(&code, arborist_grammars::blood::language(), |root| {
        let mut c = Ctx {
            b: Builder::new(rel_path),
            src: &code,
            edges: HashSet::default(),
            free_fns: HashMap::default(),
            types: HashMap::default(),
            bodies: Vec::new(),
            type_sites: Vec::new(),
            module: String::new(),
            namespace: String::new(),
        };
        c.extract(root, &start, manifest.as_ref());
        c.b.res
    })
}

struct Ctx<'t> {
    b: Builder,
    src: &'t [u8],
    edges: HashSet<(String, String, Relation)>,
    /// Name to node of the free functions; `None` when two have the name.
    free_fns: HashMap<String, Option<String>>,
    /// Name to node of the declared types; `None` when two have the name.
    types: HashMap<String, Option<String>>,
    bodies: Vec<(String, Node<'t>)>,
    /// `(node, start, end, line, context)` of a signature or of fields.
    type_sites: Vec<(String, usize, usize, Loc, &'static str)>,
    /// The first top-level namespace, else the file: the container of the items.
    module: String,
    /// The name of that namespace; empty for the file.
    namespace: String,
}

/// Identifier without its `r#` escapes.
fn unraw(s: &str) -> String {
    s.replace("r#", "")
}

fn is_name(n: Node<'_>) -> bool {
    matches!(n.kind(), "identifier" | "raw_identifier")
}

fn children(n: Node<'_>) -> Vec<Node<'_>> {
    let mut out = Vec::new();
    n.children(&mut out);
    out
}

/// The children of the `name` field: a dotted name has one per identifier.
fn name_nodes(n: Node<'_>) -> Vec<Node<'_>> {
    (0..n.child_count())
        .filter(|&i| n.field_name_for_child(i) == Some("name"))
        .filter_map(|i| n.child(i))
        .filter(|c| c.is_named())
        .collect()
}

/// The line of the item keyword, not of an attribute or `pub` above it.
fn keyword_line(n: Node<'_>, kw: &str) -> Loc {
    children(n)
        .into_iter()
        .find(|c| !c.is_named() && c.kind() == kw)
        .map_or_else(|| line(n), line)
}

/// The `{ ... }` of a function or test. A clause that ends in a call (`requires f(a) { .. }`)
/// takes the body as its trailing block, so the fallback is the block that ends the item.
fn body_of(n: Node<'_>) -> Option<Node<'_>> {
    if let Some(b) = n.child_by_field_name("body") {
        return Some(b);
    }
    let end = n.end_byte();
    let mut found: Option<Node<'_>> = None;
    let mut stack = vec![n];
    while let Some(cur) = stack.pop() {
        for c in children(cur) {
            if c.kind() == "block"
                && c.end_byte() == end
                && found.is_none_or(|f| c.start_byte() < f.start_byte())
            {
                found = Some(c);
            }
            stack.push(c);
        }
    }
    found
}

impl<'t> Ctx<'t> {
    fn text(&self, n: Node<'_>) -> Cow<'t, str> {
        node_text(n, self.src)
    }

    fn edge(&mut self, from: &str, to: &str, relation: Relation, loc: Loc, context: &'static str) {
        if !self.edges.insert((from.into(), to.into(), relation)) {
            return;
        }
        self.b.res.edges.push(Edge {
            source: from.into(),
            target: to.into(),
            relation,
            confidence: Confidence::EXTRACTED,
            source_file: self.b.src,
            source_location: loc,
            context,
            ..Edge::default()
        });
    }

    /// A node a call can name.
    fn def(&mut self, id: &str, name: &str, label: &str, loc: Loc) {
        self.b.add_node(id, label, loc);
        self.b.res.defs.push(Def {
            id: id.into(),
            name: name.into(),
            file: (&self.b.file).into(),
            ..Def::default()
        });
    }

    fn reg_type(&mut self, name: &str, id: &str) {
        self.types
            .entry(name.into())
            .and_modify(|t| {
                if t.as_deref() != Some(id) {
                    *t = None;
                }
            })
            .or_insert_with(|| Some(id.into()));
    }

    fn namespace_name(&self, n: Node<'_>) -> String {
        let parts: Vec<String> = children(n)
            .into_iter()
            .filter(|&c| c.is_named() && is_name(c))
            .map(|c| unraw(&self.text(c)))
            .collect();
        parts.join(".")
    }

    /// `start` is the file with its manifest.
    fn extract(&mut self, root: Node<'t>, start: &[u8], manifest: Option<&Manifest>) {
        let file_id = self.b.file_id.clone();
        let mut top = Vec::new();
        root.named_children(&mut top);
        self.module = file_id;
        if let Some(&ns) = top.iter().find(|n| n.kind() == "namespace_item")
            && !start[..ns.start_byte() as usize].contains(&b'{')
        {
            let name = self.namespace_name(ns);
            self.module = self.b.id(&["namespace", &name]);
            self.namespace = name;
        }
        if let Some(m) = manifest {
            self.manifest(start, m);
        }
        let module = self.module.clone();
        for it in top {
            self.item(it, &module);
        }
        self.calls();
        self.type_refs();
    }

    /// The fact that the type of an `impl` or of `fn Cart.new` is of this file's namespace,
    /// which may declare it in another file: [`bind`] reads it.
    fn owner_namespace(&mut self, id: &str) {
        if !self.namespace.is_empty() {
            // The `.` keeps `idsalt` from a namespace that reads as an id.
            let fact = format!("\t{id}\t.{}", self.namespace);
            self.b.res.blood_refs.push(fact);
        }
    }

    fn item(&mut self, it: Node<'t>, container: &str) {
        match it.kind() {
            "namespace_item" => {
                let name = self.namespace_name(it);
                let id = self.b.id(&["namespace", &name]);
                let loc = keyword_line(it, "namespace");
                self.b.add_node(&id, &name, loc);
                let file_id = self.b.file_id.clone();
                self.edge(&file_id, &id, Relation::CONTAINS, loc, "");
            }
            "fn_item" => self.function(it, container, false),
            kind @ ("struct_item" | "enum_item" | "trait_item" | "service_item" | "layer_item"
            | "bundle_item") => {
                let names = name_nodes(it);
                let Some(&last) = names.last() else { return };
                let name = unraw(&self.text(last));
                let loc = keyword_line(it, kind.trim_end_matches("_item"));
                let id = self.b.id(&[&name]);
                self.def(&id, &name, &name, loc);
                self.edge(container, &id, Relation::CONTAINS, loc, "");
                self.reg_type(&name, &id);
                match kind {
                    "enum_item" => {
                        for v in children(it).into_iter().filter(|v| v.kind() == "variant") {
                            let Some(&n) = name_nodes(v).first() else {
                                continue;
                            };
                            let vname = unraw(&self.text(n));
                            let vid = self.b.child_id(&id, &vname);
                            self.def(&vid, &vname, &vname, line(v));
                            self.edge(&id, &vid, Relation::CASE_OF, line(v), "");
                        }
                    }
                    "struct_item" => {}
                    _ => self.methods(it, &id),
                }
                if matches!(kind, "struct_item" | "enum_item") {
                    let (start, end) = (last.end_byte() as usize, it.end_byte() as usize);
                    let site = (id, start, end, loc, "field_type");
                    self.type_sites.push(site);
                }
            }
            "impl_item" => {
                let Some(t) = it.child_by_field_name("type") else {
                    return;
                };
                let name = simple_type_name(&self.text(t));
                if name.is_empty() {
                    return;
                }
                let loc = keyword_line(it, "impl");
                let id = self.b.id(&[&name]);
                self.def(&id, &name, &name, loc);
                self.reg_type(&name, &id);
                self.owner_namespace(&id);
                if let Some(t) = it.child_by_field_name("trait") {
                    let name = simple_type_name(&self.text(t));
                    if !name.is_empty() {
                        let mut trait_id = self.b.id(&[&name]);
                        if !self.b.seen.contains(&trait_id) {
                            // Salted: the plain id is that of a file or of another
                            // language's symbol (D-540).
                            trait_id = salt_id(&make_id(&[&name]), "blood");
                            self.b.add_node(&trait_id, &name, loc);
                        }
                        self.edge(&id, &trait_id, Relation::IMPLEMENTS, loc, "impl");
                    }
                }
                self.methods(it, &id);
            }
            kind @ ("const_item" | "type_item") => {
                let Some(&n) = name_nodes(it).first() else {
                    return;
                };
                let name = unraw(&self.text(n));
                let loc = keyword_line(it, kind.trim_end_matches("_item"));
                let id = self.b.id(&[&name]);
                self.def(&id, &name, &name, loc);
                self.edge(container, &id, Relation::CONTAINS, loc, "");
                if kind == "type_item" {
                    self.reg_type(&name, &id);
                }
            }
            "test_item" => {
                let kw = match it.child(0).map(|c| c.kind()) {
                    Some("prop") => "prop",
                    _ => "test",
                };
                let text = it.child_by_field_name("name").map(|n| self.text(n));
                let name = text.as_deref().and_then(quoted).unwrap_or("");
                let loc = keyword_line(it, kw);
                let number = loc.to_string().trim_start_matches('L').to_string();
                let key = if name.is_empty() { &number } else { name };
                let id = self.b.id(&[kw, key]);
                self.b.add_node(&id, &format!("{kw} \"{name}\""), loc);
                let module = self.module.clone();
                self.edge(&module, &id, Relation::CONTAINS, loc, "");
                if let Some(body) = body_of(it) {
                    self.bodies.push((id, body));
                }
            }
            _ => {}
        }
    }

    fn methods(&mut self, it: Node<'t>, owner: &str) {
        for c in children(it).into_iter().filter(|c| c.kind() == "fn_item") {
            self.function(c, owner, true);
        }
    }

    /// `fn std.Ordering.then` is the method `then` of `Ordering` (a capitalized qualifier), and
    /// `fn std.num.by_key` a free function.
    fn function(&mut self, it: Node<'t>, container: &str, in_type: bool) {
        let names = name_nodes(it);
        let parts: Vec<String> = names.iter().map(|&n| unraw(&self.text(n))).collect();
        let Some(name) = parts.last() else { return };
        let owner = parts
            .len()
            .checked_sub(2)
            .map(|i| parts[i].as_str())
            .filter(|o| o.starts_with(|c: char| gostd::unicode::is_upper(c)));
        let loc = keyword_line(it, "fn");
        let id = if in_type || owner.is_some() {
            let owner_id = match owner.filter(|_| !in_type) {
                Some(owner) => {
                    let id = self.b.id(&[owner]);
                    self.def(&id, owner, owner, loc);
                    self.reg_type(owner, &id);
                    self.owner_namespace(&id);
                    id
                }
                None => container.into(),
            };
            let id = self.b.child_id(&owner_id, name);
            self.def(&id, name, &format!(".{name}()"), loc);
            self.edge(&owner_id, &id, Relation::METHOD, loc, "");
            id
        } else {
            let id = self.b.id(&[name]);
            self.def(&id, name, &format!("{name}()"), loc);
            self.edge(container, &id, Relation::CONTAINS, loc, "");
            self.free_fns
                .entry(name.clone())
                .and_modify(|f| *f = None)
                .or_insert_with(|| Some(id.clone()));
            id
        };
        let body = body_of(it);
        let start = names.last().map_or(it.start_byte(), |n| n.end_byte()) as usize;
        let end = body.map_or(it.end_byte(), |b| b.start_byte()) as usize;
        self.type_sites
            .push((id.clone(), start, end, loc, "signature_type"));
        if let Some(body) = body {
            self.bodies.push((id, body));
        }
    }

    fn calls(&mut self) {
        for (caller, body) in std::mem::take(&mut self.bodies) {
            let mut seen: HashSet<String> = HashSet::default();
            // Upstream's order: the children of a popped node in turn, the last popped first.
            // The first line of a repeated call is the one kept.
            let mut stack = vec![body];
            while let Some(cur) = stack.pop() {
                for c in children(cur) {
                    if matches!(c.kind(), "call_expr" | "generic_call_expr") {
                        self.call(&caller, c, &mut seen);
                    }
                    stack.push(c);
                }
            }
        }
    }

    fn call(&mut self, caller: &str, call: Node<'_>, seen: &mut HashSet<String>) {
        let Some(f) = call.child_by_field_name("function") else {
            return;
        };
        let Some((callee, member, raw)) = self.callee(f) else {
            return;
        };
        if callee.is_empty() || (!raw && KEYWORDS.contains(&callee.as_str())) {
            return;
        }
        let loc = line(call);
        if member {
            let segments = self.path_segments(f);
            if segments.len() >= 2 {
                let n = loc.to_string();
                self.b.res.blood_refs.push(format!(
                    "{caller}\t{}\t{callee}\t{}",
                    n.trim_start_matches('L'),
                    segments.join("\t")
                ));
            }
            return;
        }
        match self.free_fns.get(&callee).cloned().flatten() {
            Some(target) if target != caller => {
                if seen.insert(target.clone()) {
                    self.edge(caller, &target, Relation::CALLS, loc, "call");
                }
            }
            // Upstream's shared pass makes no edge from a function to itself.
            Some(_) => {}
            None => self.b.call(caller, &callee, loc),
        }
    }

    /// `(callee, is a member call, is a raw identifier)` of a call's function: `obj.m` and a
    /// dotted path are member calls. `None` for an expression with no name.
    fn callee(&self, f: Node<'_>) -> Option<(String, bool, bool)> {
        let named = |n: Node<'_>| (unraw(&self.text(n)), n.kind() == "raw_identifier");
        if f.kind() == "member_expr" {
            let (name, raw) = named(f.child_by_field_name("property").filter(|&p| is_name(p))?);
            return Some((name, true, raw));
        }
        let path = if f.kind() == "primary" {
            children(f).into_iter().find(|c| c.kind() == "path")?
        } else {
            f
        };
        if path.kind() != "path" {
            return None;
        }
        let idents: Vec<Node<'_>> = children(path)
            .into_iter()
            .filter(|s| s.kind() == "path_segment")
            .filter_map(|s| children(s).into_iter().find(|&c| is_name(c)))
            .collect();
        let (name, raw) = named(*idents.last()?);
        Some((name, idents.len() > 1, raw))
    }

    /// The dotted identifiers of a callee (`std.num.by_key`); empty when a part is a call, an
    /// index or a parenthesised expression (`names().contains`).
    fn path_segments(&self, mut n: Node<'_>) -> Vec<String> {
        // The properties of the member chain, last first.
        let mut tail = Vec::new();
        loop {
            match n.kind() {
                "member_expr" => {
                    let (Some(object), Some(p)) = (
                        n.child_by_field_name("object"),
                        n.child_by_field_name("property").filter(|&p| is_name(p)),
                    ) else {
                        return Vec::new();
                    };
                    tail.push(unraw(&self.text(p)));
                    n = object;
                }
                "primary" => {
                    let mut named = Vec::new();
                    n.named_children(&mut named);
                    let [only] = named[..] else {
                        return Vec::new();
                    };
                    n = only;
                }
                _ => break,
            }
        }
        let mut head = Vec::new();
        if n.kind() == "path" {
            for s in children(n)
                .into_iter()
                .filter(|s| s.kind() == "path_segment")
            {
                let Some(id) = children(s).into_iter().find(|&c| is_name(c)) else {
                    return Vec::new();
                };
                head.push(unraw(&self.text(id)));
            }
        } else if is_name(n) {
            head.push(unraw(&self.text(n)));
        }
        if head.is_empty() {
            return head;
        }
        head.extend(tail.into_iter().rev());
        head
    }

    /// A signature or a field type references the types the file declares. Upstream reads the
    /// capitalized words of the source region.
    fn type_refs(&mut self) {
        for (from, start, end, loc, context) in std::mem::take(&mut self.type_sites) {
            let region = crate::detect::go_lossy(&self.src[start..end.max(start)]);
            for m in TYPE_TOK.find_all_string_index(&region, -1) {
                let path = unraw(&region[m.0..m.1]);
                let name = path.rsplit('.').next().unwrap_or("");
                if !name.starts_with(|c: char| gostd::unicode::is_upper(c)) {
                    continue;
                }
                if let Some(Some(to)) = self.types.get(name).cloned()
                    && to != from
                {
                    self.edge(&from, &to, Relation::REFERENCES, loc, context);
                }
            }
        }
    }

    /// Upstream's manifest reader: a node for the `Capitalized {` that opens the file, labelled
    /// by the package name, and an `imports` edge for each entry of its `deps`.
    fn manifest(&mut self, src: &[u8], m: &Manifest) {
        let (blanked, open, end) = (&m.blanked, m.open, m.end);
        let (start, stop) = m.head;
        let breaks =
            |range: std::ops::Range<usize>| src[range].iter().filter(|&&c| c == b'\n').count();
        let line_of = |at: usize| at_line(1 + breaks(0..at) as i64);
        let text = |a: usize, b: usize| crate::detect::go_lossy(&src[a..b]);
        let loc = line_of(start);
        let head = text(start, stop);
        let package = NAME_FIELD
            .find_submatch_index(&src[open..end])
            .filter(|_| head == "Package")
            .and_then(|m| m[1])
            .map(|(a, b)| text(open + a, open + b));
        let id = self.b.id(&[&head]);
        self.b.add_node(&id, package.as_ref().unwrap_or(&head), loc);
        let file_id = self.b.file_id.clone();
        self.edge(&file_id, &id, Relation::CONTAINS, loc, "");
        let found = DEPS.find_submatch_index(&blanked[open..end]);
        let Some(deps) = found.and_then(|m| m[0]) else {
            return;
        };
        let from = open + deps.1 - 1;
        let to = closing(&blanked[..end], from, b'[', b']');
        // The line of the last dependency, counted on from there.
        let (mut at_byte, mut at_number) = (from, 1 + breaks(0..from));
        for m in NAME_FIELD.find_all_submatch_index(&src[from..to], -1) {
            let (Some((at, _)), Some((a, b))) = (m[0], m[1]) else {
                continue;
            };
            let dep = text(from + a, from + b);
            at_number += breaks(at_byte..from + at);
            at_byte = from + at;
            // Salted: a Cargo or npm package of the name is another package (D-540).
            let dep_id = salt_id(&make_id(&["pkg", &dep]), "blood");
            let loc = at_line(at_number as i64);
            self.b.add_node(&dep_id, &dep, loc);
            self.edge(&id, &dep_id, Relation::IMPORTS, loc, "dependency");
        }
    }
}

/// The inside of the string literal that opens `s`.
fn quoted(s: &str) -> Option<&str> {
    let (a, b) = TEST_NAME.find_submatch_index(s.as_bytes())?[1]?;
    Some(&s[a..b])
}

/// The index of the bracket that closes the one at `at`, or the end of `s`.
fn closing(s: &[u8], at: usize, open: u8, close: u8) -> usize {
    let mut depth = 0usize;
    for (i, &c) in s.iter().enumerate().skip(at) {
        if c == open {
            depth += 1;
        } else if c == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return i;
            }
        }
    }
    s.len()
}

/// The last segment of the leading type name: `Vec<User>` is `Vec`, `a.b.Type` is `Type`.
fn simple_type_name(s: &str) -> String {
    TYPE_NAME
        .find_string_index(s)
        .map_or_else(String::new, |m| {
            let name = s[m.0..m.1]
                .trim_start_matches(gostd::unicode::is_space)
                .replace("r#", "");
            name.rsplit('.').next().unwrap_or("").to_string()
        })
}

/// Upstream `resolve_blood_dispatch_calls`: `Cart.new()` is the method `new` of the type `Cart`,
/// and `std.num.by_key()` the function `by_key` of the namespace `std.num`. A target must be the
/// only one, or the only one of the caller's file.
pub(crate) fn bind(
    results: &[Cow<'_, Result>],
    nodes: &[Vec<GraphNode>],
    edges: &mut Vec<Vec<Edge>>,
) {
    if results.iter().all(|r| r.blood_refs.is_empty()) {
        return;
    }
    let mut label: HashMap<&str, &str> = HashMap::default();
    let mut file: HashMap<&str, &str> = HashMap::default();
    let mut free: HashMap<&str, Vec<&str>> = HashMap::default();
    let mut bare: HashMap<&str, Vec<&str>> = HashMap::default();
    for n in nodes.iter().flatten() {
        let (id, l) = (n.id.as_str(), n.label.as_str());
        label.insert(id, l);
        if !n.source_file.as_str().ends_with(".blood") {
            continue;
        }
        file.insert(id, n.source_file.as_str());
        if l.starts_with('.') {
        } else if let Some(name) = l.strip_suffix("()") {
            free.entry(name).or_default().push(id);
        } else if !l.contains('(') {
            bare.entry(l).or_default().push(id);
        }
    }
    let mut methods: HashMap<(&str, &str), Vec<&str>> = HashMap::default();
    let mut container: HashMap<&str, &str> = HashMap::default();
    // The namespace of a type that only an `impl` or a `fn Cart.new` of the file names.
    let mut owned: HashMap<&str, &str> = HashMap::default();
    let mut existing: HashSet<(&str, &str, Loc)> = HashSet::default();
    for fact in results.iter().flat_map(|r| &r.blood_refs) {
        if let Some((id, namespace)) = fact.strip_prefix('\t').and_then(|f| f.split_once("\t.")) {
            owned.insert(id, namespace);
        }
    }
    for e in edges.iter().flatten() {
        let (from, to) = (e.source.as_str(), e.target.as_str());
        if e.relation == Relation::METHOD && file.contains_key(from) {
            let method = label.get(to).and_then(|l| l.strip_prefix('.'));
            if let Some(name) = method.and_then(|l| l.strip_suffix("()")) {
                methods.entry((from, name)).or_default().push(to);
            }
        } else if e.relation == Relation::CONTAINS && file.contains_key(to) {
            container.insert(to, from);
        } else if e.relation == Relation::CALLS || e.relation == Relation::INDIRECT_CALL {
            existing.insert((from, to, e.loc()));
        }
    }

    let choose = |candidates: &[&str], caller: &str| -> Option<String> {
        let mut c: Vec<&str> = candidates
            .iter()
            .copied()
            .filter(|&c| c != caller)
            .collect();
        c.sort();
        c.dedup();
        if c.len() > 1 {
            c.retain(|id| file.get(id) == file.get(caller));
        }
        match c[..] {
            [one] => Some(one.to_string()),
            _ => None,
        }
    };

    let mut added = Vec::new();
    let mut made: HashSet<(String, String, Loc)> = HashSet::default();
    for r in results {
        for fact in &r.blood_refs {
            let f: Vec<&str> = fact.split('\t').collect();
            let [caller, at, callee, ref segments @ ..] = f[..] else {
                continue;
            };
            if segments.len() < 2 || !file.contains_key(caller) {
                continue;
            }
            let receiver = segments[segments.len() - 2];
            let mut target = None;
            if receiver.starts_with(|c: char| gostd::unicode::is_upper(c)) {
                // `std.a.Cart.new` is of the `Cart` that the namespace `std.a` holds.
                let namespace = segments[..segments.len() - 2].join(".");
                let candidates: Vec<&str> = (bare.get(receiver).into_iter().flatten())
                    .filter(|&&t| {
                        namespace.is_empty()
                            || (container.get(t).and_then(|c| label.get(c)))
                                .or_else(|| owned.get(t))
                                == Some(&namespace.as_str())
                    })
                    .filter_map(|&t| methods.get(&(t, callee)))
                    .flatten()
                    .copied()
                    .collect();
                target = choose(&candidates, caller);
            }
            if target.is_none() {
                let namespace = segments[..segments.len() - 1].join(".");
                let candidates: Vec<&str> = (free.get(callee).into_iter().flatten())
                    .filter(|&&f| {
                        container.get(f).and_then(|c| label.get(c)) == Some(&namespace.as_str())
                    })
                    .copied()
                    .collect();
                target = choose(&candidates, caller);
            }
            let Some(target) = target else { continue };
            let loc = at_line(at.parse().unwrap_or(0));
            // One edge for each line: the model folds them into `also_seen`.
            if existing.contains(&(caller, target.as_str(), loc))
                || !made.insert((caller.into(), target.clone(), loc))
            {
                continue;
            }
            added.push(Edge {
                source: caller.into(),
                target: target.into(),
                relation: rel("calls"),
                confidence: Confidence::INFERRED,
                context: "call",
                source_file: file_of(&r.file),
                source_location: loc,
                ..Edge::default()
            });
        }
    }
    edges.push(added);
}

#[cfg(test)]
#[path = "tests/blood.rs"]
mod blood_tests;
