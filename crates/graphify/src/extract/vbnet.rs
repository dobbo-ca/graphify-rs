//! Port of upstream `extractors/vbnet.py` (0.9.133): namespaces, types, members, `Imports`,
//! `Inherits` / `Implements` / `Handles` and calls of a `.vb` file, and the call resolver of
//! `resolve_vbnet_calls`.
//!
//! What binds across files goes to [`resolve`] as `Result::vb_refs`, not as `Result::calls`: VB
//! scoping (the caller's type and bases hide a Module's member, a Module is in scope through its
//! namespace, names ignore case) is not the shared binder's name match.

use crate::idutil::label_name;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use arborist::Node;
use gostd::strings::trim_space;
use gostd::unicode::{is_letter, is_number, is_space};

use super::builder::{Builder, go_text, line, node_text, parse_root};
use super::extract::{Def, Result};
use crate::idutil::make_id;
use crate::langfamily;
use crate::model::{self, Confidence, Edge, Loc, Relation, Text, rel};

/// Namespaces nested deeper than this are not joined to the outer names: the full names would grow
/// with the square of the depth.
const MAX_NEST: usize = 32;

/// Of a call target longer than this only the two ends are read: `a.b().b()...` holds each shorter
/// target again.
const LONG_TARGET: usize = 1024;

/// D-1370: a namespace is read by the first of its names that fit in this many bytes, and a longer
/// type of a variable not at all: each type in the namespace and each call holds a copy.
const LONG_NAME: usize = 1024;

/// A type with more bases than this, direct and inherited, resolves nothing through them.
const MAX_BASES: usize = 256;

const METHODS: [&str; 3] = [
    "method_declaration",
    "constructor_declaration",
    "operator_declaration",
];

fn type_kind(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "class_block" => "class",
        "module_block" => "module",
        "interface_block" => "interface",
        "structure_block" => "structure",
        "enum_block" => "enum",
        _ => return None,
    })
}

fn named<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    let mut out = Vec::new();
    n.named_children(&mut out);
    out
}

fn first<'t>(n: Node<'t>, kind: &str) -> Option<Node<'t>> {
    named(n).into_iter().find(|c| c.kind() == kind)
}

fn text(n: Node<'_>, src: &[u8]) -> String {
    node_text(n, src).into_owned()
}

/// Python `str.casefold`: `Straße` and `STRASSE` are one name.
fn fold(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    gostd::xtext::cases::fold(s)
}

/// One entry of `Result::vb_refs`. A tab in a name becomes a space.
fn fact(parts: &[&str]) -> String {
    let parts: Vec<String> = parts.iter().map(|p| p.replace('\t', " ")).collect();
    parts.join("\t")
}

fn word(c: char) -> bool {
    is_letter(c) || is_number(c) || c == '_'
}

/// The length of the identifier `[A-Za-z_]\w*` at the start of `s`.
fn ident_len(s: &str) -> usize {
    if !s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
        return 0;
    }
    s.find(|c| !word(c)).unwrap_or(s.len())
}

fn is_ident(s: &str) -> bool {
    !s.is_empty() && ident_len(s) == s.len()
}

fn is_dotted_name(s: &str) -> bool {
    s.split('.').all(is_ident)
}

fn skip_space(s: &str) -> &str {
    s.trim_start_matches(is_space)
}

/// `s` after the keyword `kw` and the white space it needs, in any case.
fn keyword<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    let head = s.get(..kw.len())?;
    let rest = &s[kw.len()..];
    (head.eq_ignore_ascii_case(kw) && rest.starts_with(is_space)).then(|| skip_space(rest))
}

/// A dotted name at the start of `s`, a leading `Global.` dropped, and what follows it.
fn name_and_rest(s: &str) -> Option<(&str, &str)> {
    let s = match s.get(..7) {
        Some(g) if g.eq_ignore_ascii_case("global.") && ident_len(&s[7..]) > 0 => &s[7..],
        _ => s,
    };
    let mut end = ident_len(s);
    if end == 0 {
        return None;
    }
    while let Some(more) = s[end..].strip_prefix('.').map(ident_len)
        && more > 0
    {
        end += 1 + more;
    }
    Some((&s[..end], skip_space(&s[end..])))
}

/// `(Of` at the start of `rest`.
fn is_generic(rest: &str) -> bool {
    let Some(r) = rest.strip_prefix('(').map(skip_space) else {
        return false;
    };
    r.get(..2).is_some_and(|of| of.eq_ignore_ascii_case("of")) && !r[2..].starts_with(word)
}

/// The type a local, parameter or loop variable is declared with, as written: `As New T()`, `As T`
/// and (with no `As` clause) `= New T()`. Generics, arrays and anything else give none.
fn declared_type(as_clause: Option<&str>, initializer: Option<&str>) -> Option<String> {
    let constructed = |s: &str| {
        let (name, rest) = name_and_rest(keyword(s, "new")?)?;
        Some((!is_generic(rest)).then(|| name.to_string()))
    };
    if let Some(clause) = as_clause.map(trim_space).filter(|c| !c.is_empty()) {
        let clause = keyword(clause, "as")?;
        if let Some(found) = constructed(clause) {
            return found;
        }
        let (name, rest) = name_and_rest(clause)?;
        return rest.is_empty().then(|| name.to_string());
    }
    constructed(trim_space(initializer?))?
}

/// Whether a line leaves a string open with no `'` comment before it.
fn opens_string(src: &[u8]) -> bool {
    src.split(|&c| c == b'\n').any(|line| {
        let mut rest = line.strip_suffix(b"\r").unwrap_or(line);
        if rest.contains(&b'\r') {
            return false;
        }
        while let Some(at) = rest.iter().position(|&c| c == b'\'' || c == b'"') {
            if rest[at] == b'\'' {
                return false;
            }
            match rest[at + 1..].iter().position(|&c| c == b'"') {
                Some(end) => rest = &rest[at + end + 2..],
                None => return true,
            }
        }
        false
    })
}

/// VB 14 lets a string cross line breaks, which the grammar does not read. Each such literal
/// becomes `""` and each line break in it ` _` plus the break, so every later line keeps its number.
fn flatten_multiline_strings(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    let (mut i, n) = (0, src.len());
    let mut at_token_start = true;
    while i < n {
        let ch = src[i];
        // A comment, `'` or `REM`: a `"` there opens nothing.
        let rem = || {
            at_token_start
                && src
                    .get(i..i + 3)
                    .is_some_and(|w| w.eq_ignore_ascii_case(b"rem"))
                && src.get(i + 3).is_none_or(|c| b" \t:\r\n".contains(c))
        };
        if ch == b'\'' || rem() {
            let end = src[i..]
                .iter()
                .position(|&c| c == b'\n')
                .map_or(n, |e| i + e);
            out.extend_from_slice(&src[i..end]);
            i = end;
            continue;
        }
        let interpolated = ch == b'$' && src.get(i + 1) == Some(&b'"');
        if ch == b'"' || interpolated {
            let mut j = i + if interpolated { 2 } else { 1 };
            let mut depth = 0usize;
            while j < n {
                let c = src[j];
                if interpolated && c == b'{' {
                    depth += 1;
                } else if interpolated && c == b'}' && depth > 0 {
                    depth -= 1;
                } else if c == b'"' && depth == 0 {
                    // `""` is a quote in the string.
                    if src.get(j + 1) == Some(&b'"') {
                        j += 2;
                        continue;
                    }
                    break;
                }
                j += 1;
            }
            // Unterminated: left to the parser.
            if j >= n {
                out.extend_from_slice(&src[i..]);
                break;
            }
            let literal = &src[i..=j];
            let breaks = literal.iter().filter(|&&c| c == b'\n').count();
            if breaks > 0 {
                out.extend_from_slice(b"\"\"");
                for _ in 0..breaks {
                    out.extend_from_slice(b" _\n");
                }
            } else {
                out.extend_from_slice(literal);
            }
            i = j + 1;
            at_token_start = false;
            continue;
        }
        out.push(ch);
        at_token_start = !(ch.is_ascii_alphanumeric() || ch == b'_' || ch >= 0x80);
        i += 1;
    }
    out
}

/// `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_vbnet(rel_path: &str, src: &[u8]) -> Option<Result> {
    let src: Cow<'_, [u8]> = if opens_string(src) {
        flatten_multiline_strings(src).into()
    } else {
        src.into()
    };
    parse_root(&src, arborist_grammars::vbnet::language(), |root| {
        let mut x = Walk {
            b: Builder::new(rel_path),
            src: &src,
            seen_edges: HashSet::new(),
            types_by_name: HashMap::new(),
            owner_by_short: HashMap::new(),
            methods: HashMap::new(),
            events: HashMap::new(),
            bodies: Vec::new(),
            handles: Vec::new(),
        };
        x.imports(root);
        x.scan(root);
        x.handles();
        x.calls();
        x.b.res
    })
}

struct Body<'t> {
    node: Node<'t>,
    id: String,
    owner: String,
    type_name: String,
}

struct Walk<'t, 's> {
    b: Builder,
    src: &'s [u8],
    seen_edges: HashSet<(String, String, Relation)>,
    types_by_name: HashMap<String, String>,
    /// Short type name -> its full name, for a call such as `Helpers.Log()`.
    owner_by_short: HashMap<String, String>,
    /// (owner, method name, arity) -> the methods that take so many arguments.
    methods: HashMap<(String, String, usize), Vec<String>>,
    events: HashMap<(String, String), String>,
    bodies: Vec<Body<'t>>,
    handles: Vec<(String, String, String, Loc)>,
}

impl<'t> Walk<'t, '_> {
    /// A node of no file: a namespace, type or event declared elsewhere.
    fn stub(&mut self, id: String, label: &str) -> String {
        if self.b.seen.insert(id.clone()) {
            self.b.res.nodes.push(model::Node {
                id: (&id).into(),
                label: label.into(),
                file_type: "code".into(),
                ..model::Node::default()
            });
        }
        id
    }

    fn edge(&mut self, from: &str, to: &str, relation: Relation, loc: Loc) {
        if from.is_empty()
            || to.is_empty()
            || from == to
            || !self
                .seen_edges
                .insert((from.to_string(), to.to_string(), relation))
        {
            return;
        }
        self.b.res.edges.push(Edge {
            source: from.into(),
            target: to.into(),
            relation,
            confidence: Confidence::EXTRACTED,
            source_file: self.b.src,
            source_location: loc,
            ..Edge::default()
        });
    }

    fn define(&mut self, id: &str, name: &str, owner: &str) {
        self.b.res.defs.push(Def {
            id: id.into(),
            name: name.into(),
            owner: owner.into(),
            file: (&self.b.file).into(),
            ..Def::default()
        });
    }

    /// An alias import (`Imports G = A.B`) brings no namespace into scope.
    fn imports(&mut self, root: Node<'t>) {
        let file_id = self.b.file_id.clone();
        let mut imports: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        for statement in named(root) {
            if statement.kind() != "imports_statement" {
                continue;
            }
            let Some(node) = first(statement, "namespace_name") else {
                continue;
            };
            let namespace = text(node, self.src);
            if statement.child_by_field_name("alias").is_none() && seen.insert(namespace.clone()) {
                imports.push(fold(&namespace));
            }
            let id = make_id(&["vbnet", "namespace", &fold(&namespace)]);
            let target = self.stub(id, &namespace);
            self.edge(&file_id, &target, Relation::IMPORTS, line(statement));
        }
        if !imports.is_empty() {
            let parts: Vec<&str> = std::iter::once("i")
                .chain(imports.iter().map(String::as_str))
                .collect();
            self.b.res.vb_refs.push(fact(&parts));
        }
    }

    /// The namespaces and types, in source order. No recursion: code nests without limit.
    fn scan(&mut self, root: Node<'t>) {
        let file_id = self.b.file_id.clone();
        let mut stack = vec![(root, file_id, String::new(), 0)];
        while let Some((node, parent, namespace, depth)) = stack.pop() {
            match node.kind() {
                "imports_statement" => {}
                "namespace_block" => {
                    let Some(name_node) = node.child_by_field_name("name") else {
                        continue;
                    };
                    let local = text(name_node, self.src);
                    let depth = depth + 1;
                    let full = if namespace.is_empty() || depth > MAX_NEST {
                        local.clone()
                    } else {
                        format!("{namespace}.{local}")
                    };
                    let id = make_id(&[&self.b.stem, "namespace", &fold(&full)]);
                    self.b.add_node(&id, &local, line(node));
                    self.edge(&parent, &id, Relation::CONTAINS, line(node));
                    let full = match full.as_bytes().get(..=LONG_NAME) {
                        Some(head) => {
                            let end = head.iter().rposition(|c| *c == b'.').unwrap_or(0);
                            full[..end].to_string()
                        }
                        None => full,
                    };
                    for child in named(node).into_iter().rev() {
                        if !child.equals(name_node) {
                            stack.push((child, id.clone(), full.clone(), depth));
                        }
                    }
                }
                kind if type_kind(kind).is_some() => {
                    self.process_type(node, &parent, &namespace);
                    // Nested types are the only children left to read.
                    for child in named(node).into_iter().rev() {
                        if child.kind() == "type_declaration" {
                            stack.push((child, parent.clone(), namespace.clone(), depth));
                        }
                    }
                }
                _ => {
                    for child in named(node).into_iter().rev() {
                        stack.push((child, parent.clone(), namespace.clone(), depth));
                    }
                }
            }
        }
    }

    fn data_member(
        &mut self,
        type_id: &str,
        member: Node<'t>,
        name: &str,
        kind: &str,
        relation: Relation,
    ) -> String {
        let row = member.start_position().row.to_string();
        let id = make_id(&[type_id, kind, &fold(name), &row]);
        self.b.add_node(&id, name, line(member));
        self.edge(type_id, &id, relation, line(member));
        // What `Name(..)` may mean instead of a method.
        if relation == Relation::CONTAINS {
            self.b.res.vb_refs.push(fact(&["d", type_id, &fold(name)]));
        }
        id
    }

    fn process_type(&mut self, block: Node<'t>, parent: &str, namespace: &str) {
        let (Some(kind), Some(name_node)) =
            (type_kind(block.kind()), block.child_by_field_name("name"))
        else {
            return;
        };
        let name = text(name_node, self.src);
        let full = if namespace.is_empty() {
            name.clone()
        } else {
            format!("{namespace}.{name}")
        };
        let owner = fold(&full);
        let type_id = make_id(&[&self.b.stem, "type", &owner]);
        if !self.b.seen.contains(&type_id) {
            self.define(&type_id, &name, "");
        }
        self.b.add_node(&type_id, &name, line(block));
        self.edge(parent, &type_id, Relation::CONTAINS, line(block));
        self.types_by_name.insert(fold(&name), type_id.clone());
        self.owner_by_short
            .entry(fold(&name))
            .or_insert_with(|| owner.clone());

        let members = named(block);
        for clause in &members {
            let relation = match clause.kind() {
                "inherits_clause" => Relation::INHERITS,
                "implements_clause" => Relation::IMPLEMENTS,
                _ => continue,
            };
            for node in named(*clause).into_iter().filter(|c| c.kind() == "type") {
                let written = text(node, self.src);
                let short = written.rsplit('.').next().unwrap_or_default();
                let target = match self.types_by_name.get(&fold(short)) {
                    Some(id) => id.clone(),
                    None => self.stub(make_id(&["vbnet", "type", &fold(&written)]), short),
                };
                self.edge(&type_id, &target, relation, line(*clause));
            }
        }

        let nested: Vec<String> = members
            .iter()
            .map(|&c| match c.kind() {
                "type_declaration" => named(c).first().copied().unwrap_or(c),
                _ => c,
            })
            .filter(|c| type_kind(c.kind()).is_some())
            .filter_map(|c| c.child_by_field_name("name"))
            .map(|n| fold(&text(n, self.src)))
            .collect();
        let namespace = fold(namespace);
        let parts: Vec<&str> = ["t", &type_id, kind, &owner, &namespace]
            .into_iter()
            .chain(nested.iter().map(String::as_str))
            .collect();
        self.b.res.vb_refs.push(fact(&parts));

        for &member in &members {
            let member_name = member.child_by_field_name("name");
            match member.kind() {
                // A discriminant case, not a field: `case_of`, as every language with enums.
                "enum_member" => {
                    if let Some(n) = member_name {
                        let n = text(n, self.src);
                        self.data_member(&type_id, member, &n, "enum_member", Relation::CASE_OF);
                    }
                }
                "field_declaration" => {
                    for declarator in named(member) {
                        if declarator.kind() == "variable_declarator"
                            && let Some(n) = declarator.child_by_field_name("name")
                        {
                            let n = text(n, self.src);
                            self.data_member(&type_id, declarator, &n, "field", Relation::CONTAINS);
                        }
                    }
                }
                k @ ("property_declaration" | "event_declaration") => {
                    let Some(n) = member_name else { continue };
                    let n = text(n, self.src);
                    let event = k == "event_declaration";
                    let kind = if event { "event" } else { "property" };
                    let id = self.data_member(&type_id, member, &n, kind, Relation::CONTAINS);
                    if event {
                        self.events.insert((owner.clone(), fold(&n)), id);
                    }
                }
                k if METHODS.contains(&k) => {
                    self.method(member, &type_id, &owner, &name);
                }
                _ => {}
            }
        }
    }

    fn method(&mut self, member: Node<'t>, type_id: &str, owner: &str, type_name: &str) {
        let (name, kind) = if member.kind() == "constructor_declaration" {
            ("New".to_string(), "constructor")
        } else {
            let Some(n) = member.child_by_field_name("name") else {
                return;
            };
            let kind = if member.kind() == "operator_declaration" {
                "operator"
            } else {
                "method"
            };
            (text(n, self.src), kind)
        };
        let parameters: Vec<Node> = member
            .child_by_field_name("parameters")
            .map(named)
            .unwrap_or_default()
            .into_iter()
            .filter(|p| p.kind() == "parameter")
            .collect();
        let most = parameters.len();
        // A default value <=> `Optional` (BC32024/BC30812), whatever the modifier order.
        let fewest = parameters
            .iter()
            .filter(|p| p.child_by_field_name("default_value").is_none())
            .count();
        let folded = fold(&name);
        let row = member.start_position().row.to_string();
        let id = make_id(&[type_id, kind, &folded, &most.to_string(), &row]);
        if !self.b.seen.contains(&id) {
            self.define(&id, &name, type_name);
        }
        self.b.add_node(&id, &format!("{name}()"), line(member));
        self.edge(type_id, &id, Relation::METHOD, line(member));
        for arity in fewest..=most {
            let key = (owner.to_string(), folded.clone(), arity);
            self.methods.entry(key).or_default().push(id.clone());
        }
        let range = format!("{fewest},{most}");
        let parts = ["m", &id, kind, type_id, owner, &folded, &range];
        self.b.res.vb_refs.push(fact(&parts));
        for clause in named(member) {
            if clause.kind() != "handles_clause" {
                continue;
            }
            for handled in named(clause) {
                if handled.kind() == "namespace_name" {
                    let written = text(handled, self.src);
                    let entry = (id.clone(), owner.to_string(), written, line(handled));
                    self.handles.push(entry);
                }
            }
        }
        self.bodies.push(Body {
            node: member,
            id,
            owner: owner.to_string(),
            type_name: type_name.to_string(),
        });
    }

    fn handles(&mut self) {
        for (method, owner, written, loc) in std::mem::take(&mut self.handles) {
            let event = written.rsplit('.').next().unwrap_or_default();
            let target = match self.events.get(&(owner, fold(event))) {
                Some(id) => id.clone(),
                None => self.stub(make_id(&["vbnet", "event", &fold(&written)]), &written),
            };
            self.edge(&method, &target, rel("handles"), loc);
        }
    }

    /// Parameters, locals, loop and catch variables of a method, each with its declared type, or
    /// none when it has none or is declared twice.
    fn locals(&self, body: Node<'t>) -> HashMap<String, Option<String>> {
        let mut table: HashMap<String, Option<String>> = HashMap::new();
        let typed = |clause: Option<Node<'t>>, init: Option<Node<'t>>| {
            let clause = clause.map(|c| node_text(c, self.src));
            let init = init.map(|c| node_text(c, self.src));
            declared_type(clause.as_deref(), init.as_deref()).filter(|t| t.len() <= LONG_NAME)
        };
        let mut declare = |id: Node<'t>, declared: Option<String>| {
            let key = fold(&text(id, self.src));
            table
                .entry(key)
                .and_modify(|t| *t = None)
                .or_insert(declared);
        };
        let parameters = body.child_by_field_name("parameters");
        for p in parameters.map(named).unwrap_or_default() {
            if p.kind() == "parameter"
                && let Some(id) = first(p, "identifier")
            {
                declare(id, typed(first(p, "as_clause"), None));
            }
        }
        let mut pending = vec![body];
        while let Some(node) = pending.pop() {
            if !node.equals(body)
                && matches!(
                    node.kind(),
                    "method_declaration" | "constructor_declaration" | "property_declaration"
                )
            {
                continue;
            }
            match node.kind() {
                "dim_statement" => {
                    let declared = typed(first(node, "as_clause"), first(node, "expression"));
                    for id in named(node) {
                        if id.kind() == "identifier" {
                            declare(id, declared.clone());
                        }
                    }
                }
                "for_each_statement" | "for_statement" | "using_statement" => {
                    if let Some(id) = first(node, "identifier") {
                        declare(id, typed(first(node, "as_clause"), None));
                    }
                }
                "catch_block" => {
                    if let Some(id) = first(node, "identifier") {
                        declare(id, None);
                    }
                }
                _ => {}
            }
            pending.extend(named(node));
        }
        table
    }

    fn calls(&mut self) {
        for body in std::mem::take(&mut self.bodies) {
            let locals = self.locals(body.node);
            let mut stack = vec![body.node];
            while let Some(node) = stack.pop() {
                if !node.equals(body.node)
                    && (METHODS.contains(&node.kind()) || node.kind() == "property_declaration")
                {
                    continue;
                }
                if node.kind() == "invocation" {
                    self.call(&body, &locals, node);
                }
                stack.extend(named(node).into_iter().rev());
            }
        }
    }

    /// One invocation: an edge within the file, else a fact for [`resolve`].
    fn call(&mut self, body: &Body<'t>, locals: &HashMap<String, Option<String>>, node: Node<'t>) {
        let Some(target) = node.child_by_field_name("target") else {
            return;
        };
        let bytes = target.utf8_text(self.src);
        let long = bytes.len() > LONG_TARGET;
        let written = go_text(&bytes[bytes.len().saturating_sub(LONG_TARGET)..]);
        let (receiver_text, callee) = match written.rsplit_once('.') {
            Some(parts) => parts,
            None if long => return,
            None => ("", &*written),
        };
        let receiver = fold(receiver_text);
        let start = go_text(&bytes[..bytes.len().min(LONG_TARGET)]);
        let head = fold(start.rsplit_once('.').map_or("", |(r, _)| r));
        let head = head.split('.').next().unwrap_or_default();
        // `.Save()` inside a With block, and `handler(x)` of a local, call a value.
        let value_call =
            start.starts_with('.') || receiver.is_empty() && locals.contains_key(&fold(callee));
        let is_local = locals.contains_key(head);
        let self_receiver = !value_call
            && !long
            && (receiver.is_empty()
                || receiver == "me"
                || receiver == "myclass"
                || receiver == fold(&body.type_name));
        let target_owner = if value_call {
            None
        } else if self_receiver {
            Some(&body.owner)
        } else if !is_local {
            let short = receiver.rsplit('.').next().unwrap_or_default();
            self.owner_by_short.get(short)
        } else {
            None
        };
        let arguments = node.child_by_field_name("arguments");
        let arity = arguments.map_or(0, |a| named(a).len());
        if let Some(owner) = target_owner
            && let Some([id]) = (self.methods)
                .get(&(owner.clone(), fold(callee), arity))
                .map(Vec::as_slice)
        {
            let id = id.clone();
            self.edge(&body.id, &id, Relation::CALLS, line(node));
            return;
        }
        if value_call
            || long
            || !is_ident(callee)
            || !receiver_text.is_empty() && !is_dotted_name(receiver_text)
        {
            return;
        }
        let kind = if receiver.is_empty() {
            "none"
        } else if self_receiver {
            "me"
        } else if receiver == "mybase" {
            "mybase"
        } else if is_local {
            if receiver != head {
                return;
            }
            "local"
        } else if head == "me" || head == "mybase" {
            return;
        } else {
            "name"
        };
        let declared = match kind {
            "local" => locals.get(&receiver).cloned().flatten(),
            _ => None,
        };
        let (arity, row) = (
            arity.to_string(),
            (node.start_position().row + 1).to_string(),
        );
        self.b.res.vb_refs.push(fact(&[
            "c",
            &body.id,
            callee,
            &arity,
            kind,
            receiver_text,
            declared.as_deref().unwrap_or_default(),
            &row,
        ]));
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Type<'a> {
    Vb(&'a str),
    Cs(&'a str),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Base<'a> {
    /// A type that is not in the corpus.
    External,
    Known(Type<'a>),
}

/// Corpus-wide tables. A VB type is keyed by its full name in lower case, so the parts of a
/// `Partial` type share one entry.
#[derive(Default)]
struct Index<'a> {
    /// Full name -> `class`, `module` or `structure`.
    kind: HashMap<&'a str, &'a str>,
    /// (owner, method) -> its overloads.
    members: HashMap<(&'a str, &'a str), Vec<Overload<'a>>>,
    /// Method name -> the Modules with one, by namespace.
    module_owners: HashMap<&'a str, BTreeMap<&'a str, BTreeSet<&'a str>>>,
    /// Simple name of a class, module, structure or C# type -> its full names.
    full_names: HashMap<String, BTreeSet<String>>,
    /// Owner -> its fields, properties and events.
    data_members: HashMap<&'a str, HashSet<&'a str>>,
    bases: HashMap<&'a str, BTreeSet<Base<'a>>>,
    /// Lower-case `namespace.name` -> the C# types.
    cs_full: HashMap<String, BTreeSet<&'a str>>,
    /// (C# type, lower-case name) -> its methods: id and name.
    cs_methods: HashMap<(&'a str, String), Vec<(&'a str, &'a str)>>,
    chain_external: HashMap<&'a str, bool>,
}

/// One call of `Result::vb_refs` with what its method and type say of it.
struct Call<'a, 'c> {
    callee: &'a str,
    arity: usize,
    kind: &'a str,
    receiver: &'a str,
    receiver_type: &'a str,
    owner: &'a str,
    namespace: &'a str,
    imports: &'c HashSet<&'a str>,
    nested: &'c HashSet<&'a str>,
}

/// The namespace and the namespaces around it, innermost first.
fn enclosing(namespace: &str) -> impl Iterator<Item = &str> {
    let first = Some(namespace).filter(|ns| !ns.is_empty());
    std::iter::successors(first, |ns| Some(ns.rsplit_once('.')?.0)).take(MAX_NEST)
}

/// A method's id and the fewest and most arguments it takes.
type Overload<'a> = (&'a str, usize, usize);

type Found<'a> = (&'a str, Confidence, &'static str);

impl<'a> Index<'a> {
    /// The types a written name can mean from this namespace.
    fn find_types(
        &self,
        written: &str,
        namespace: &str,
        imports: &HashSet<&str>,
    ) -> BTreeSet<Type<'a>> {
        let mut found = BTreeSet::new();
        let written = fold(written);
        let (name, global) = match written.strip_prefix("global.") {
            Some(rest) => (rest, true),
            None => (&*written, false),
        };
        let mut add = |full: &str| {
            found.extend(self.kind.get_key_value(full).map(|(o, _)| Type::Vb(o)));
            let cs = self.cs_full.get(full).into_iter().flatten();
            found.extend(cs.map(|id| Type::Cs(id)));
        };
        let Some(known) = (self.full_names).get(name.rsplit('.').next().unwrap_or_default()) else {
            return found;
        };
        // The shorter list of the two: many `Imports`, or many types of one name.
        if known.len() <= imports.len() {
            for full in known {
                let prefix = full.strip_suffix(name).map(|p| p.strip_suffix('.'));
                if match prefix {
                    Some(None) => full.len() == name.len(),
                    Some(Some(p)) => {
                        !global && (imports.contains(p) || enclosing(namespace).any(|ns| ns == p))
                    }
                    None => false,
                } {
                    add(full);
                }
            }
            return found;
        }
        add(name);
        if !global {
            for prefix in enclosing(namespace).chain(imports.iter().copied()) {
                add(&format!("{prefix}.{name}"));
            }
        }
        found
    }

    /// The one Module in scope with a method `name`.
    fn module(&self, name: &str, call: &Call<'a, '_>) -> Option<&'a str> {
        let by_namespace = self.module_owners.get(name)?;
        let mut found = BTreeSet::new();
        if by_namespace.len() <= call.imports.len() {
            for (&ns, owners) in by_namespace {
                if ns.is_empty()
                    || call.imports.contains(ns)
                    || enclosing(call.namespace).any(|outer| outer == ns)
                {
                    found.extend(owners.iter().take(2));
                }
            }
        } else {
            let scope = std::iter::once("").chain(enclosing(call.namespace));
            for ns in scope.chain(call.imports.iter().copied()) {
                found.extend(by_namespace.get(ns).into_iter().flatten().take(2));
            }
        }
        (found.len() == 1).then(|| found.first().copied())?
    }

    /// Whether the type's base chain ends in a base that is not in the corpus.
    fn chain_external(&mut self, owner: &'a str) -> bool {
        if let Some(&known) = self.chain_external.get(owner) {
            return known;
        }
        let (mut seen, mut stack, mut external) = (HashSet::new(), vec![owner], false);
        while let Some(current) = stack.pop() {
            if !seen.insert(current) {
                continue;
            }
            if seen.len() > MAX_BASES {
                external = true;
                break;
            }
            for base in self.bases.get(current).into_iter().flatten() {
                match base {
                    Base::External => external = true,
                    Base::Known(Type::Vb(b)) => stack.push(b),
                    Base::Known(Type::Cs(_)) => {}
                }
            }
        }
        self.chain_external.insert(owner, external);
        external
    }

    /// Whether the type or a base declares a field, property or event called `name`.
    fn hidden_by_member(&self, owner: &str, name: &str) -> bool {
        let (mut seen, mut stack) = (HashSet::new(), vec![owner]);
        while let Some(current) = stack.pop() {
            if !seen.insert(current) {
                continue;
            }
            let members = self.data_members.get(current);
            if members.is_some_and(|m| m.contains(name)) || seen.len() > MAX_BASES {
                return true;
            }
            for base in self.bases.get(current).into_iter().flatten() {
                if let Base::Known(Type::Vb(b)) = base {
                    stack.push(b);
                }
            }
        }
        false
    }

    /// The method `name` on the type or its nearest base: `(target, found, depth)`. The nearest
    /// type that declares the name decides, at any arity. A VB target must accept the arity; a C#
    /// one has none here, so it needs to be the only method of that name.
    fn lookup(&self, start: Type<'a>, name: &str, arity: usize) -> (Option<&'a str>, bool, usize) {
        let (mut level, mut seen, mut depth) = (vec![start], HashSet::new(), 0);
        while !level.is_empty() {
            if seen.len() > MAX_BASES {
                return (None, true, depth);
            }
            let (mut vb, mut cs, mut next) = (Vec::new(), Vec::new(), Vec::new());
            for t in level {
                if !seen.insert(t) {
                    continue;
                }
                match t {
                    Type::Vb(owner) => {
                        vb.extend(self.members.get(&(owner, name)).into_iter().flatten());
                        for base in self.bases.get(owner).into_iter().flatten() {
                            if let Base::Known(b) = base {
                                next.push(*b);
                            }
                        }
                    }
                    Type::Cs(id) => {
                        let methods = self.cs_methods.get(&(id, name.to_string()));
                        cs.extend(methods.into_iter().flatten().map(|m| m.0));
                    }
                }
            }
            if !vb.is_empty() || !cs.is_empty() {
                let matches: Vec<&str> = if cs.is_empty() {
                    let fits = |m: &&(&str, usize, usize)| (m.1..=m.2).contains(&arity);
                    vb.iter().filter(fits).map(|m| m.0).collect()
                } else if vb.is_empty() {
                    cs
                } else {
                    Vec::new()
                };
                let one = (matches.len() == 1).then(|| matches[0]);
                return (one, true, depth);
            }
            level = next;
            depth += 1;
        }
        (None, false, depth)
    }

    fn resolve(&mut self, call: &Call<'a, '_>) -> Option<Found<'a>> {
        let name = fold(call.callee);
        let external = self.chain_external(call.owner);
        // The caller's base chain may leave the corpus (a Form, a Page): that base may declare
        // the name, which would hide this binding.
        let edge = |target| {
            Some(if external {
                (target, Confidence::INFERRED, "external_base_may_hide")
            } else {
                (target, Confidence::EXTRACTED, "call")
            })
        };
        let inferred = |target| (target, Confidence::INFERRED, "call");
        match call.kind {
            "none" | "me" => {
                let (target, found, depth) = self.lookup(Type::Vb(call.owner), &name, call.arity);
                if found {
                    let context = if depth == 0 {
                        "partial_type_call"
                    } else {
                        "call"
                    };
                    return target.map(|t| (t, Confidence::EXTRACTED, context));
                }
                // A field, property or event of that name is what `Name(..)` means.
                if call.kind == "me" || self.hidden_by_member(call.owner, &name) {
                    return None;
                }
                let module = self.module(&name, call)?;
                edge(self.lookup(Type::Vb(module), &name, call.arity).0?)
            }
            "mybase" => {
                let mut bases = self.bases.get(call.owner)?.iter().filter_map(|b| match b {
                    Base::Known(t) => Some(*t),
                    Base::External => None,
                });
                let (Some(base), None) = (bases.next(), bases.next()) else {
                    return None;
                };
                let target = self.lookup(base, &name, call.arity).0?;
                Some((target, Confidence::EXTRACTED, "call"))
            }
            "local" => {
                if call.receiver_type.is_empty() {
                    return None;
                }
                let types = self.find_types(call.receiver_type, call.namespace, call.imports);
                let (Some(&one), 1) = (types.first(), types.len()) else {
                    return None;
                };
                self.lookup(one, &name, call.arity).0.map(inferred)
            }
            "name" => {
                let head = fold(call.receiver.split('.').next().unwrap_or_default());
                if call.nested.contains(head.as_str()) || self.hidden_by_member(call.owner, &head) {
                    return None;
                }
                let types = self.find_types(call.receiver, call.namespace, call.imports);
                let (Some(&one), 1) = (types.first(), types.len()) else {
                    return None;
                };
                let target = self.lookup(one, &name, call.arity).0?;
                let exact = match one {
                    Type::Vb(_) => true,
                    Type::Cs(id) => (self.cs_methods.get(&(id, name)).into_iter().flatten())
                        .any(|m| *m == (target, call.callee)),
                };
                if exact {
                    edge(target)
                } else {
                    Some(inferred(target))
                }
            }
            _ => None,
        }
    }
}

/// Upstream `_rewire_unique_stub_nodes` for the stubs of VB files, which runs before the calls are
/// resolved: an edge onto one follows to the one type-like definition with its label, of the
/// .NET family. A stub that no edge names any more is dropped.
fn rewire_stubs(files: &[&Result], nodes: &mut [Vec<model::Node>], edges: &mut [Vec<Edge>]) {
    let vb = |file: &str| langfamily::lang_ext(file).eq_ignore_ascii_case(".vb");
    // Each file spells the stub its own way, and each spelling is looked up.
    let stubs: BTreeSet<(usize, &str, String)> = (files.iter().enumerate())
        .flat_map(|(i, r)| r.nodes.iter().map(move |n| (i, n)))
        .filter(|(_, n)| n.source_file.is_empty())
        .map(|(i, n)| (i, n.id.as_str(), label_name(&n.label)))
        .filter(|(.., key)| !key.is_empty())
        .collect();
    if stubs.is_empty() {
        return;
    }
    let wanted: HashSet<String> = stubs.iter().map(|(.., k)| fold(k)).collect();
    // Lower-case key -> (key, id, file).
    let mut real: HashMap<String, BTreeSet<(String, &str, &str)>> = HashMap::new();
    for n in nodes.iter().flatten() {
        let label = trim_space(&n.label);
        if n.file_type != "code"
            || n.source_file.is_empty()
            || label.is_empty()
            || label.ends_with(')')
            || label.contains('.')
            || n.id.starts_with("csharp_namespace_")
            // A YAML key is data: no code names it.
            || langfamily::is_yaml(&n.source_file)
        {
            continue;
        }
        let key = label_name(label);
        let folded = fold(&key);
        if wanted.contains(&folded) {
            let entry = (key, n.id.as_str(), n.source_file.as_str());
            real.entry(folded).or_default().insert(entry);
        }
    }
    let remap: HashMap<String, (String, String)> = stubs
        .iter()
        .filter_map(|(_, stub, key)| {
            let all = real.get(&fold(key))?;
            let mut exact = all.iter().filter(|c| c.0 == *key);
            let found = match (exact.next(), exact.next()) {
                (Some(one), None) => one,
                _ => {
                    let mut ci = all.iter().filter(|c| vb(c.2));
                    let (Some(one), None) = (ci.next(), ci.next()) else {
                        return None;
                    };
                    one
                }
            };
            Some((stub.to_string(), (found.1.to_string(), found.2.to_string())))
        })
        .collect();
    if remap.is_empty() {
        return;
    }
    let mut kept: HashSet<String> = HashSet::new();
    for es in edges.iter_mut() {
        es.retain_mut(|e| {
            let Some((id, file)) = remap.get(e.target.as_str()) else {
                return true;
            };
            if langfamily::cross(e.source_file.as_str(), file) {
                kept.insert(e.target.to_string());
                return true;
            }
            e.target = id.into();
            e.source != e.target
        });
    }
    for ns in nodes {
        ns.retain(|n| !remap.contains_key(n.id.as_str()) || kept.contains(n.id.as_str()));
    }
}

/// The stubs of VB files, then the calls into other files (upstream `resolve_vbnet_calls`): a
/// partial type's other parts, a base class, a Module member, a typed local's methods and a C#
/// type's methods. Only a unique target makes an edge.
pub(super) fn resolve(
    results: &[Cow<'_, Result>],
    nodes: &mut [Vec<model::Node>],
    edges: &mut Vec<Vec<Edge>>,
) {
    let ext = |r: &Result, e: &str| {
        !r.nodes.is_empty() && langfamily::lang_ext(&r.file).eq_ignore_ascii_case(e)
    };
    let vb: Vec<&Result> = results
        .iter()
        .map(|r| &**r)
        .filter(|r| ext(r, ".vb"))
        .collect();
    if vb.is_empty() {
        return;
    }
    rewire_stubs(&vb, nodes, edges);

    let facts: Vec<Vec<Vec<&str>>> = vb
        .iter()
        .map(|r| r.vb_refs.iter().map(|f| f.split('\t').collect()).collect())
        .collect();
    let mut index = Index::default();
    let mut owners: Vec<(&str, &str)> = Vec::new();
    let mut owner_of: HashMap<&str, &str> = HashMap::new();
    // As upstream, of two declarations with one id the first says what it is.
    let mut seen: HashSet<&str> = HashSet::new();
    let mut enums: HashSet<&str> = HashSet::new();
    for f in facts.iter().flatten() {
        match f[..] {
            ["t", id, kind, owner, ..] if seen.insert(id) => {
                if kind == "enum" {
                    enums.insert(id);
                    continue;
                }
                owner_of.insert(id, owner);
                if kind != "interface" {
                    index.kind.insert(owner, kind);
                }
            }
            ["m", id, kind, _, owner, name, range] if seen.insert(id) => {
                let Some((lo, hi)) = range.split_once(',') else {
                    continue;
                };
                let (lo, hi) = (lo.parse().unwrap_or(0), hi.parse().unwrap_or(0));
                // An operator is a caller, never a target in another file.
                if kind != "operator" {
                    let of = index.members.entry((owner, name)).or_default();
                    of.push((id, lo, hi));
                }
                if kind == "method" {
                    owners.push((name, owner));
                }
            }
            _ => {}
        }
    }
    // Simple name, as written -> the ids of the VB types of that name.
    let mut names: HashMap<&str, Vec<&str>> = HashMap::new();
    for n in vb.iter().flat_map(|r| &r.nodes) {
        let id = n.id.as_str();
        if owner_of.contains_key(id) || enums.contains(id) {
            names.entry(n.label.as_str()).or_default().push(id);
        }
    }
    // A Module's members are only reachable unqualified when the owner really is a Module.
    for (name, owner) in owners {
        if index.kind.get(owner) == Some(&"module") {
            let namespace = owner.rsplit_once('.').map_or("", |(ns, _)| ns);
            let of = index.module_owners.entry(name).or_default();
            of.entry(namespace).or_default().insert(owner);
        }
    }
    for f in facts.iter().flatten() {
        if let ["d", type_id, name] = f[..]
            && let Some(owner) = owner_of.get(type_id)
        {
            index.data_members.entry(owner).or_default().insert(name);
        }
    }

    // The top-level C# types, the names of all of them, and their methods.
    let labels: HashMap<&str, (&str, bool)> = (nodes.iter().flatten())
        .map(|n| {
            let real = !n.source_file.is_empty();
            (n.id.as_str(), (n.label.as_str(), real))
        })
        .collect();
    let mut cs_types: HashSet<&str> = HashSet::new();
    let mut cs_names: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for r in results.iter().filter(|r| ext(r, ".cs")) {
        let nested: HashSet<&str> = (r.cs_nested.iter())
            .filter_map(|e| e.strip_prefix("T ")?.split(' ').nth(2))
            .collect();
        for &id in &nested {
            if let Some(&(label, _)) = labels.get(id) {
                cs_names.entry(label).or_default().insert(id);
            }
        }
        for entry in &r.cs_types {
            let mut parts = entry.split(' ');
            let (id, ns) = (
                parts.next().unwrap_or_default(),
                parts.next().unwrap_or_default(),
            );
            let Some(&(label, _)) = labels.get(id).filter(|_| !nested.contains(id)) else {
                continue;
            };
            if !is_ident(label) {
                continue;
            }
            let full = if ns.is_empty() {
                fold(label)
            } else {
                fold(&format!("{ns}.{label}"))
            };
            index.cs_full.entry(full).or_default().insert(id);
            cs_types.insert(id);
            cs_names.entry(label).or_default().insert(id);
        }
    }
    let known = index.kind.keys().copied();
    for full in known.chain(index.cs_full.keys().map(String::as_str)) {
        let name = full.rsplit('.').next().unwrap_or_default().to_string();
        let of = index.full_names.entry(name).or_default();
        of.insert(full.to_string());
    }
    let mut seen_methods = HashSet::new();
    for r in results.iter().filter(|r| ext(r, ".cs")) {
        for e in &r.edges {
            let source = e.source.as_str();
            if e.relation != Relation::METHOD || !seen_methods.insert((source, e.target.as_str())) {
                continue;
            }
            let Some(&(label, _)) = labels.get(e.target.as_str()) else {
                continue;
            };
            let name = label.split('(').next().unwrap_or_default();
            let name = name.rsplit('.').next().unwrap_or_default();
            if !name.is_empty() {
                let of = index.cs_methods.entry((source, fold(name))).or_default();
                of.push((&e.target, name));
            }
        }
    }

    let mut pairs: HashSet<(&str, &str)> = HashSet::new();
    for e in edges.iter().flatten() {
        if e.relation == Relation::INHERITS
            && let Some(owner) = owner_of.get(e.source.as_str())
        {
            let target = e.target.as_str();
            let base = match owner_of.get_key_value(target) {
                _ if !labels.get(target).is_some_and(|l| l.1) => Base::External,
                Some((_, o)) => Base::Known(Type::Vb(o)),
                None => Base::Known(Type::Cs(target)),
            };
            index.bases.entry(owner).or_default().insert(base);
        }
    }
    for r in &vb {
        for e in &r.edges {
            if e.relation == Relation::CALLS {
                pairs.insert((&e.source, &e.target));
            }
        }
    }

    let mut out = Vec::new();
    for (r, facts) in vb.iter().zip(&facts) {
        let imports: HashSet<&str> = (facts.iter())
            .filter(|f| f[0] == "i")
            .flat_map(|f| f[1..].iter().copied())
            .collect();
        // Method id -> (its owner, namespace and nested types), of the `t` entry before it.
        let mut methods: HashMap<&str, (&str, &str, usize)> = HashMap::new();
        let mut nested: Vec<HashSet<&str>> = Vec::new();
        let mut namespace = "";
        for f in facts {
            match f[..] {
                ["t", _, _, _, ns, ref types @ ..] => {
                    namespace = ns;
                    nested.push(types.iter().copied().collect());
                }
                ["m", id, _, _, owner, ..] if !nested.is_empty() => {
                    methods.insert(id, (owner, namespace, nested.len() - 1));
                }
                _ => {}
            }
        }
        // A call written the same way in the same type means the same.
        let mut known: HashMap<(&[&str], &str, usize), Option<Found>> = HashMap::new();
        for f in facts {
            let [
                "c",
                caller,
                callee,
                arity,
                kind,
                receiver,
                receiver_type,
                row,
            ] = f[..]
            else {
                continue;
            };
            let Some(&(owner, namespace, around)) = methods.get(caller) else {
                continue;
            };
            let call = Call {
                callee,
                arity: arity.parse().unwrap_or(0),
                kind,
                receiver,
                receiver_type,
                owner,
                namespace,
                imports: &imports,
                nested: &nested[around],
            };
            let found = *known
                .entry((&f[2..7], owner, around))
                .or_insert_with(|| index.resolve(&call));
            let Some((target, confidence, context)) = found else {
                continue;
            };
            if target == caller || !pairs.insert((caller, target)) {
                continue;
            }
            out.push(Edge {
                source: caller.into(),
                target: target.into(),
                relation: Relation::CALLS,
                confidence,
                confidence_score: if confidence == Confidence::INFERRED {
                    0.85
                } else {
                    1.0
                },
                weight: 1.0,
                source_file: model::file_of(&r.file),
                source_location: model::line(row.parse().unwrap_or(1)),
                context,
                ..Edge::default()
            });
        }
    }
    let dotnet = |e: &Edge| {
        let file = e.source_file.as_str();
        langfamily::of(file) == "dotnet" && !langfamily::lang_ext(file).eq_ignore_ascii_case(".vb")
    };
    // A base or a type of a C# or Razor file that no top-level C# type has the name of: the one VB
    // type spelled so.
    let mut moved: HashSet<Text> = HashSet::new();
    for e in edges.iter_mut().flatten() {
        if matches!(
            e.relation,
            Relation::INHERITS | Relation::IMPLEMENTS | Relation::REFERENCES
        ) && let Some(&(label, false)) = labels.get(e.target.as_str())
            && let Some([id]) = names.get(label).map(Vec::as_slice)
            && !(cs_names.get(label).into_iter().flatten()).any(|id| cs_types.contains(id))
            && dotnet(e)
        {
            moved.insert(std::mem::replace(&mut e.target, (*id).into()));
        }
    }
    let csharp = Csharp::new(edges, &labels, &index, &owner_of, &names, &cs_names);
    out.extend(csharp.calls(results));
    edges.push(out);
    for e in edges.iter().flatten() {
        moved.remove(&e.source);
        moved.remove(&e.target);
    }
    for ns in nodes {
        ns.retain(|n| !moved.contains(&n.id));
    }
}

/// The calls of C# code into VB types, as upstream's C# member call resolver makes them: a type
/// named in source (`Helpers.LogIt(x)`, a Pascal-case member by its declared type, a cast), and
/// `this` or `base` where the C# type has a VB base. Upstream's guesses through a local or a
/// lower-case field are no edges of the built graph (`graph::build`), so none are made here.
/// ponytail: the simple name of the type only, no `Namespace.Type` receivers.
struct Csharp<'a, 'i> {
    labels: &'i HashMap<&'a str, (&'a str, bool)>,
    index: &'i Index<'a>,
    owner_of: &'i HashMap<&'a str, &'a str>,
    names: &'i HashMap<&'a str, Vec<&'a str>>,
    cs_names: &'i HashMap<&'a str, BTreeSet<&'a str>>,
    /// C# type -> its bases; `None`: one is not in the corpus.
    bases: HashMap<String, Option<Vec<String>>>,
    /// Method or property -> its C# type.
    around: HashMap<String, String>,
    /// (C# type, method name).
    own: HashSet<(String, String)>,
}

impl<'a, 'i> Csharp<'a, 'i> {
    fn new(
        edges: &[Vec<Edge>],
        labels: &'i HashMap<&'a str, (&'a str, bool)>,
        index: &'i Index<'a>,
        owner_of: &'i HashMap<&'a str, &'a str>,
        names: &'i HashMap<&'a str, Vec<&'a str>>,
        cs_names: &'i HashMap<&'a str, BTreeSet<&'a str>>,
    ) -> Self {
        let mut x = Csharp {
            labels,
            index,
            owner_of,
            names,
            cs_names,
            bases: HashMap::new(),
            around: HashMap::new(),
            own: HashSet::new(),
        };
        let types: HashSet<&str> = cs_names.values().flatten().copied().collect();
        for e in edges.iter().flatten() {
            let member = e.relation == Relation::METHOD || e.relation == rel("defines");
            if !member && e.relation != Relation::INHERITS || !types.contains(e.source.as_str()) {
                continue;
            }
            let (source, target) = (e.source.to_string(), e.target.to_string());
            let (label, real) = labels.get(e.target.as_str()).copied().unwrap_or_default();
            if !member {
                let bases = x.bases.entry(source).or_insert_with(|| Some(Vec::new()));
                match bases {
                    Some(of) if real => of.push(target),
                    _ => *bases = None,
                }
                continue;
            }
            if e.relation == Relation::METHOD {
                let name = label.split('(').next().unwrap_or_default();
                let name = name.rsplit('.').next().unwrap_or_default();
                x.own.insert((source.clone(), name.to_string()));
            }
            x.around.entry(target).or_insert(source);
        }
        x
    }

    /// The type a node is, of either language.
    fn type_of<'s>(&'s self, id: &'s str) -> Type<'s> {
        match self.owner_of.get(id) {
            Some(owner) => Type::Vb(owner),
            None => Type::Cs(id),
        }
    }

    /// The type a receiver code of `csharp.rs` names: `this`, `base`, `!T` for a type named in
    /// source and `!U T` for a name `T` declared as a `U`.
    fn receiver<'s>(&'s self, code: &str, own: &'s str) -> Option<Type<'s>> {
        if let Some(named) = code.strip_prefix('!') {
            let (declared, name) = named.split_once(' ').unwrap_or(("", named));
            let declared = declared.rsplit(['|', '.']).next().unwrap_or_default();
            for name in [declared, name] {
                let mut ids = match (self.cs_names.get(name), self.names.get(name)) {
                    (Some(ids), _) if ids.len() > 1 => return None,
                    (Some(ids), _) => return ids.first().map(|id| Type::Cs(id)),
                    (_, Some(ids)) => ids.iter().map(|id| self.type_of(id)),
                    _ => continue,
                };
                let one = ids.next()?;
                return ids.all(|t| t == one).then_some(one);
            }
            return None;
        }
        match code {
            "this" => Some(Type::Cs(own)),
            "base" => match self.bases.get(own)?.as_deref()? {
                [one] => Some(self.type_of(one)),
                _ => None,
            },
            _ => None,
        }
    }

    /// The VB method `callee` of `start` or its nearest bases.
    fn method<'s>(&'s self, start: Type<'s>, callee: &str, argc: usize) -> Option<&'s str> {
        // C# tells names apart by case.
        let (name, label) = (fold(callee), format!("{callee}()"));
        let (mut seen, mut stack, mut hit) = (HashSet::new(), vec![start], None);
        while let Some(t) = stack.pop() {
            if !seen.insert(t) {
                continue;
            }
            if seen.len() > MAX_BASES {
                return None;
            }
            match t {
                Type::Cs(id) => {
                    if self.own.contains(&(id.to_string(), callee.to_string())) {
                        return None;
                    }
                    if let Some(bases) = self.bases.get(id) {
                        stack.extend(bases.as_ref()?.iter().map(|b| self.type_of(b)));
                    }
                }
                Type::Vb(owner) => {
                    let all = self.index.members.get(&(owner, name.as_str()));
                    let all: Vec<_> = (all.into_iter().flatten())
                        .filter(|m| self.labels.get(m.0).is_some_and(|l| l.0 == label))
                        .collect();
                    if all.is_empty() {
                        continue;
                    }
                    if hit.is_some() {
                        return None;
                    }
                    hit = Some(all);
                }
            }
        }
        // D-127: of several overloads, the one the arguments fit.
        match &hit?[..] {
            [one] => Some(one.0),
            all => {
                let mut fits = all.iter().filter(|m| (m.1..=m.2).contains(&argc));
                match (fits.next(), fits.next()) {
                    (Some(one), None) => Some(one.0),
                    _ => None,
                }
            }
        }
    }

    fn calls(&self, results: &[Cow<'_, Result>]) -> Vec<Edge> {
        let mut out = Vec::new();
        let mut pairs = HashSet::new();
        let mut known: HashMap<String, Option<&str>> = HashMap::new();
        for r in results {
            if !langfamily::lang_ext(&r.file).eq_ignore_ascii_case(".cs") {
                continue;
            }
            for c in &r.calls {
                let c = r.call(c);
                let Some((code, argc)) = c.recv.split_once('\u{1}') else {
                    continue;
                };
                let caller = c.caller_id.as_str();
                // The same call in the same type means the same. A field or property initializer is
                // a call of the type itself.
                let own = match code.starts_with('!') {
                    true => "",
                    false => self.around.get(caller).map_or(caller, String::as_str),
                };
                let key = [code, own, &c.callee, argc].join("\u{1}");
                let target = *known.entry(key).or_insert_with(|| {
                    let start = self.receiver(code, own)?;
                    let target = self.method(start, &c.callee, argc.parse().ok()?)?;
                    self.labels.get_key_value(target).map(|(id, _)| *id)
                });
                let Some(target) = target else {
                    continue;
                };
                if !pairs.insert((caller.to_string(), target)) {
                    continue;
                }
                out.push(Edge {
                    source: caller.into(),
                    target: target.into(),
                    relation: Relation::CALLS,
                    confidence: Confidence::EXTRACTED,
                    confidence_score: 1.0,
                    weight: 1.0,
                    source_file: model::file_of(&r.file),
                    source_location: c.loc,
                    context: "call",
                    ..Edge::default()
                });
            }
        }
        out
    }
}
