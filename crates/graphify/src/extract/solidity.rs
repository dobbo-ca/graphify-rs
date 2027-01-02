//! Port of upstream `extractors/solidity.py` (0.9.133): the contracts, interfaces, libraries,
//! members, free functions, imports and calls of a `.sol` file. [`bind`] is
//! `resolve_solidity_type_references`, then `resolve_solidity_inherited_calls`.
//!
//! What binds across files goes to [`bind`] as `Result::sol_refs`, and no call to the shared
//! resolver: a Solidity name is visible only through the contract's bases and the file's imports.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::rc::Rc;

use arborist::Node;
use gostd::filepath;
use gostd::strings::{fields, trim_space};
use gostd::unicode::{is_letter, is_number};

use super::builder::{Builder, line, node_text, parse_root, walk};
use super::extract::{Def, Result};
use crate::fasthash::{HashMap, HashSet};
use crate::idutil::label_name;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Node as GraphNode, Relation, rel as rel_of};

fn type_kind(kind: &str) -> Option<&'static str> {
    match kind {
        "contract_declaration" => Some("contract"),
        "interface_declaration" => Some("interface"),
        "library_declaration" => Some("library"),
        _ => None,
    }
}

fn is_type(kind: &str) -> bool {
    matches!(kind, "contract" | "interface" | "library")
}

fn all<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    let mut out = Vec::new();
    n.children(&mut out);
    out
}

fn named<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    let mut out = Vec::new();
    n.named_children(&mut out);
    out
}

fn text<'s>(n: Node<'_>, src: &'s [u8]) -> Cow<'s, str> {
    node_text(n, src)
}

fn field_text<'s>(n: Node<'_>, field: &str, src: &'s [u8]) -> Option<Cow<'s, str>> {
    n.child_by_field_name(field).map(|c| text(c, src))
}

fn arguments(n: Node<'_>) -> usize {
    named(n)
        .iter()
        .filter(|c| c.kind() == "call_argument")
        .count()
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// The length of the ASCII identifier at the start of `s`.
fn identifier_len(s: &str) -> usize {
    match s.bytes().next() {
        Some(b) if is_word(b) && !b.is_ascii_digit() => {
            s.bytes().take_while(|&b| is_word(b)).count()
        }
        _ => 0,
    }
}

fn is_identifier(s: &str) -> bool {
    !s.is_empty() && identifier_len(s) == s.len()
}

/// One spelling per type: whitespace collapsed, none beside `[]().,` and `=>`, and the
/// elementary aliases expanded (`uint` -> `uint256`).
fn normalize_type(written: &str) -> String {
    let punct = |c: char| "[]().,".contains(c);
    let mut spaced = String::new();
    for word in fields(written) {
        if !(spaced.is_empty()
            || spaced.ends_with(punct)
            || spaced.ends_with("=>")
            || word.starts_with(punct)
            || word.starts_with("=>"))
        {
            spaced.push(' ');
        }
        spaced.push_str(word);
    }
    let word = |c: char| is_letter(c) || is_number(c) || c == '_';
    spaced
        .split_inclusive(|c| !word(c))
        .map(|part| {
            let end = part.find(|c| !word(c)).unwrap_or(part.len());
            let (name, rest) = part.split_at(end);
            let name = match name {
                "uint" => "uint256",
                "int" => "int256",
                "byte" => "bytes1",
                other => other,
            };
            format!("{name}{rest}")
        })
        .collect()
}

/// The value type of `mapping(K=>V)` or the element type of `T[]` / `T[n]`.
fn element_type(written: &str) -> Option<&str> {
    if let Some(inner) = written
        .strip_prefix("mapping(")
        .and_then(|x| x.strip_suffix(')'))
    {
        let mut depth = 0;
        for (i, c) in inner.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ if depth == 0 && inner[i..].starts_with("=>") => {
                    let value = &inner[i + 2..];
                    // A named mapping value (`mapping(address a => uint256 b)`).
                    return Some(match value.rsplit_once(' ') {
                        Some((v, name)) if is_identifier(name) && name != "payable" => v,
                        _ => value,
                    });
                }
                _ => {}
            }
        }
        return None;
    }
    if !written.ends_with(']') {
        return None;
    }
    let mut depth = 0;
    for (i, c) in written.char_indices().rev() {
        match c {
            ']' => depth += 1,
            '[' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&written[..i]).filter(|s| !s.is_empty());
                }
            }
            _ => {}
        }
    }
    None
}

fn builtin_member(written: &str) -> Option<&'static str> {
    match written {
        "msg.sender" | "tx.origin" => Some("address"),
        "msg.value" | "block.timestamp" | "block.number" | "block.chainid" => Some("uint256"),
        _ => None,
    }
}

fn builtin_call(written: &str) -> Option<&'static str> {
    match written {
        "keccak256" | "sha256" | "blockhash" => Some("bytes32"),
        "abi.encode"
        | "abi.encodePacked"
        | "abi.encodeWithSelector"
        | "abi.encodeWithSignature"
        | "abi.encodeCall" => Some("bytes"),
        _ => None,
    }
}

/// The receiver of a member call whose object the grammar merged with a preceding operator
/// (`a || super.f(x)` parses as `(a || super).f`).
fn rightmost_operand(mut base: Node<'_>) -> Node<'_> {
    loop {
        let inner = match base.kind() {
            "expression" => named(base).first().copied().unwrap_or(base),
            _ => base,
        };
        let field = match inner.kind() {
            "binary_expression" => "right",
            "unary_expression" => "argument",
            _ => return base,
        };
        match inner.child_by_field_name(field) {
            Some(right) => base = right,
            None => return base,
        }
    }
}

/// The `member_expression` of a member call `recv.f(..)`.
fn member_callee(callee: Node<'_>) -> Option<Node<'_>> {
    let inner = match callee.kind() {
        "expression" => named(callee).first().copied().unwrap_or(callee),
        _ => callee,
    };
    Some(inner).filter(|n| n.kind() == "member_expression")
}

/// The name a callee ends with, and what is written before its dot, the receiver read past a
/// swallowed operator. `None` for a callee that ends with no name (`f(1)(2)`), which binds nothing.
/// Reads only the end of the text: in `x.f().f()` each callee holds the one before.
fn callee_name<'s>(callee: Node<'_>, src: &'s [u8]) -> Option<(Option<&'s [u8]>, &'s str)> {
    if let Some(inner) = member_callee(callee)
        && let (Some(object), Some(property)) = (
            inner.child_by_field_name("object"),
            inner.child_by_field_name("property"),
        )
    {
        let base = rightmost_operand(object);
        if base.start_byte() != object.start_byte() || base.end_byte() != object.end_byte() {
            return Some((Some(base.utf8_text(src)), identifier(property, src)?));
        }
    }
    let written = callee.utf8_text(src);
    let len = written.iter().rev().take_while(|&&b| is_word(b)).count();
    let (before, name) = written.split_at(written.len() - len);
    let name = as_identifier(name)?;
    match before {
        [] => Some((None, name)),
        [before @ .., b'.'] => Some((Some(before), name)),
        _ => None,
    }
}

/// `written` when it is one name; reads no further than the name.
fn as_identifier(written: &[u8]) -> Option<&str> {
    let len = written.iter().take_while(|&&b| is_word(b)).count();
    let name = std::str::from_utf8(&written[..len]).ok()?;
    (len == written.len() && is_identifier(name)).then_some(name)
}

fn identifier<'s>(n: Node<'_>, src: &'s [u8]) -> Option<&'s str> {
    as_identifier(n.utf8_text(src))
}

fn unwrap(mut n: Node<'_>) -> Node<'_> {
    while matches!(n.kind(), "expression" | "parenthesized_expression") {
        match named(n)[..] {
            [only] => n = only,
            _ => break,
        }
    }
    n
}

/// The contract a type was written in: its name and the types it declares.
#[derive(Default)]
struct Context {
    owner: String,
    local_types: HashSet<String>,
}

/// A normalized type text and the contract it was written in.
type Typed<'a> = (String, &'a Context);

/// The variables a function sees: its own, over the state variables of the contract. `None` for a
/// name declared with two types.
struct Scope<'a> {
    locals: HashMap<String, Option<Typed<'a>>>,
    state: &'a HashMap<String, Typed<'a>>,
}

impl<'a> Scope<'a> {
    fn contains(&self, name: &str) -> bool {
        self.locals.contains_key(name) || self.state.contains_key(name)
    }

    fn get(&self, name: &str) -> Option<Typed<'a>> {
        match self.locals.get(name) {
            Some(local) => local.clone(),
            None => self.state.get(name).cloned(),
        }
    }
}

/// What is known of the whole file before the walk.
#[derive(Default)]
struct FileTypes<'a> {
    src: &'a [u8],
    /// `import {A as B}`: B -> A.
    aliases: HashMap<String, String>,
    /// Struct fields by qualified struct name, for `s.field.f()`.
    structs: HashMap<String, (&'a Context, HashMap<String, String>)>,
    top: Context,
}

impl FileTypes<'_> {
    /// `written` with its leading type name qualified by the contract that declares it, and an
    /// import alias replaced by the name it imports.
    fn qualify(&self, written: &str, context: &Context) -> String {
        let len = identifier_len(written);
        if len == 0 {
            return written.to_string();
        }
        let (head, rest) = written.split_at(len);
        if !rest.starts_with('.') && !context.owner.is_empty() && context.local_types.contains(head)
        {
            return format!("{}.{written}", context.owner);
        }
        format!(
            "{}{rest}",
            self.aliases.get(head).map_or(head, String::as_str)
        )
    }

    fn normalized(&self, n: Node<'_>) -> String {
        normalize_type(&text(n, self.src))
    }
}

/// The receiver typing of one function body.
struct Body<'a, 'f> {
    file: &'f FileTypes<'a>,
    scope: Scope<'f>,
    context: &'f Context,
    local_functions: &'f HashSet<String>,
}

impl<'f> Body<'_, 'f> {
    fn typed(&self, n: Node<'_>, depth: u32) -> Option<Typed<'f>> {
        // ponytail: a receiver nested this deep is not one a person wrote; bounds the recursion.
        if depth > 64 {
            return None;
        }
        let file = self.file;
        match n.kind() {
            "identifier" => self.scope.get(&text(n, file.src)),
            "array_access" => {
                let base = unwrap(n.child_by_field_name("base")?);
                let (written, context) = self.typed(base, depth + 1)?;
                Some((element_type(&written)?.to_string(), context))
            }
            "member_expression" => {
                if n.end_byte() - n.start_byte() < 16
                    && let Some(t) = builtin_member(&text(n, file.src))
                {
                    return Some((t.to_string(), &file.top));
                }
                let object = unwrap(n.child_by_field_name("object")?);
                let (written, context) = self.typed(object, depth + 1)?;
                let (context, fields) = file.structs.get(&file.qualify(&written, context))?;
                let property = field_text(n, "property", file.src)?;
                Some((fields.get(&*property)?.clone(), *context))
            }
            "type_cast_expression" => {
                let t = named(n)
                    .into_iter()
                    .find(|c| c.kind() == "primitive_type")?;
                Some((file.normalized(t), &file.top))
            }
            "payable_conversion_expression" => Some(("address payable".to_string(), &file.top)),
            "call_expression" => {
                let function = unwrap(n.child_by_field_name("function")?);
                // Only a name and `abi.encode` are read: the text of `x.f().f` is as long as the chain.
                let name = identifier(function, file.src).is_some();
                let of = function.child_by_field_name("object");
                if !name && of.is_none_or(|o| identifier(o, file.src) != Some("abi")) {
                    return None;
                }
                let written = file.normalized(function);
                if let Some(t) = builtin_call(&written) {
                    return Some((t.to_string(), &file.top));
                }
                // `T(x)`: a conversion to `T`; [`bind`] checks that it names a type.
                let conversion = name
                    && arguments(n) == 1
                    && !self.scope.contains(&written)
                    && !self.local_functions.contains(&written);
                conversion.then_some((written, self.context))
            }
            _ => None,
        }
    }

    /// The declared type of the receiver of `callee`, and, for `g(..).f()`, `g` and its arity.
    fn member_receiver(&self, callee: Node<'_>) -> Option<(String, String, String)> {
        let object = member_callee(callee)?.child_by_field_name("object")?;
        let receiver = unwrap(rightmost_operand(object));
        let typed = self
            .typed(receiver, 0)
            .map(|(t, c)| self.file.qualify(&t, c))
            .unwrap_or_default();
        let mut result_of = (String::new(), String::new());
        if receiver.kind() == "call_expression" {
            let name = receiver
                .child_by_field_name("function")
                .and_then(|f| identifier(unwrap(f), self.file.src));
            if let Some(name) = name
                && !self.scope.contains(name)
                && builtin_call(name).is_none()
            {
                result_of = (name.to_string(), arguments(receiver).to_string());
            }
        }
        (!typed.is_empty() || !result_of.0.is_empty()).then_some((typed, result_of.0, result_of.1))
    }
}

/// Parameter, return and local variable types of a function or modifier.
fn declared_types<'a>(
    callable: Node<'_>,
    file: &FileTypes<'_>,
    context: &'a Context,
    state: &'a HashMap<String, Typed<'a>>,
) -> Scope<'a> {
    let mut locals: HashMap<String, Option<Typed<'a>>> = HashMap::default();
    walk(Some(callable), |n| {
        if matches!(n.kind(), "parameter" | "variable_declaration")
            && let (Some(t), Some(name)) =
                (n.child_by_field_name("type"), n.child_by_field_name("name"))
        {
            let typed = Some((file.normalized(t), context));
            locals
                .entry(text(name, file.src).into_owned())
                .and_modify(|old| {
                    if old.as_ref().map(|o| &o.0) != typed.as_ref().map(|t| &t.0) {
                        *old = None;
                    }
                })
                .or_insert(typed);
        }
        true
    });
    Scope { locals, state }
}

/// The facts of a node for [`bind`]: upstream's node `metadata`.
#[derive(Default)]
struct Meta {
    arity: Option<usize>,
    declared: String,
    returns: String,
    first_param: String,
}

struct Ctx<'a> {
    b: Builder,
    src: &'a [u8],
    edges: HashSet<(String, String, &'static str)>,
}

impl Ctx<'_> {
    fn edge(&mut self, source: &str, target: &str, relation: &'static str, n: Node<'_>) -> bool {
        if source.is_empty()
            || target.is_empty()
            || source == target
            || !(self.edges).insert((source.into(), target.into(), relation))
        {
            return false;
        }
        self.b.res.edges.push(Edge {
            source: source.into(),
            target: target.into(),
            relation: rel_of(relation),
            confidence: Confidence::EXTRACTED,
            source_file: self.b.src,
            source_location: line(n),
            weight: 1.0,
            ..Edge::default()
        });
        true
    }

    /// The node `id`, once, with its facts.
    fn node(&mut self, id: &str, label: &str, n: Node<'_>, kind: &str, meta: Meta) {
        if self.b.seen.contains(id) {
            return;
        }
        self.b.add_node(id, label, line(n));
        // What upstream marks `_callable`: a Markdown code span can name it.
        if kind == "contract" || label.ends_with(')') {
            self.b.res.defs.push(Def {
                id: id.into(),
                name: label.strip_suffix("()").unwrap_or(label).into(),
                file: (&self.b.file).into(),
                ..Def::default()
            });
        }
        let arity = meta.arity.map_or(String::new(), |a| a.to_string());
        self.b.res.sol_refs.push(format!(
            "n\t{id}\t{kind}\t{arity}\t{}\t{}\t{}",
            meta.declared, meta.returns, meta.first_param
        ));
    }

    /// An edge to the type `name`, on a node with no file until [`bind`] finds the type.
    fn type_edge(&mut self, source: &str, name: &str, relation: &'static str, n: Node<'_>) {
        let id = make_id(&["solidity", "type", name]);
        if self.b.seen.insert(id.clone()) {
            self.b.res.nodes.push(GraphNode {
                id: (&id).into(),
                label: name.into(),
                file_type: "code".into(),
                source_location: line(n).to_string().into(),
                ..GraphNode::default()
            });
        }
        if self.edge(source, &id, relation, n) {
            self.b
                .res
                .sol_refs
                .push(format!("t\t{source}\t{id}\t{relation}\t{name}"));
        }
    }

    /// A call [`bind`] resolves: `kind` is `inherited`, `super`, `modifier`, `qualified` or
    /// `member`; `extra` is the qualifier, the receiver's type and the call it is the result of.
    fn park(
        &mut self,
        caller: &str,
        kind: &str,
        callee: &str,
        arity: Option<usize>,
        n: Node<'_>,
        extra: [&str; 4],
    ) {
        let arity = arity.map_or(String::new(), |a| a.to_string());
        let row = i64::from(n.start_position().row) + 1;
        self.b.res.sol_refs.push(format!(
            "c\t{caller}\t{kind}\t{callee}\t{arity}\t{row}\t{}",
            extra.join("\t")
        ));
    }

    /// The `using A for T;` / `using {f, L.g} for T [global];` directives directly in `scope`.
    fn using(&mut self, scope: Node<'_>, owner: &str, file: &FileTypes<'_>, context: &Context) {
        for directive in named(scope) {
            if directive.kind() != "using_directive" {
                continue;
            }
            let Some(target) = directive.child_by_field_name("source") else {
                continue;
            };
            let target = match target.kind() {
                "any_source_type" => "*".to_string(),
                _ => file.qualify(&file.normalized(target), context),
            };
            let children = named(directive);
            let (form, what) = match children.iter().find(|c| c.kind() == "type_alias") {
                Some(&library) => (
                    "L",
                    vec![file.qualify(&file.normalized(library), &file.top)],
                ),
                None => {
                    // An operator binding (`{eq as ==}`) attaches no member.
                    let functions: Vec<String> = children
                        .iter()
                        .filter(|a| {
                            a.kind() == "using_alias" && !all(**a).iter().any(|c| c.kind() == "as")
                        })
                        .flat_map(|a| named(*a))
                        .filter(|c| c.kind() == "user_defined_type")
                        .map(|c| file.qualify(&file.normalized(c), &file.top))
                        .collect();
                    if functions.is_empty() {
                        continue;
                    }
                    ("F", functions)
                }
            };
            let global = u8::from(all(directive).iter().any(|c| c.kind() == "global"));
            self.b.res.sol_refs.push(format!(
                "u\t{owner}\t{global}\t{target}\t{form}\t{}",
                what.join("\t")
            ));
        }
    }
}

/// `arity:types` of a function, modifier or constructor, the part of its id that keeps overloads
/// apart, and the arity.
fn signature(declaration: Node<'_>, src: &[u8]) -> (String, usize) {
    let parameters: Vec<_> = named(declaration)
        .into_iter()
        .filter(|c| matches!(c.kind(), "parameter" | "fallback_receive_parameter"))
        .collect();
    let types: Vec<_> = parameters
        .iter()
        .filter_map(|p| field_text(*p, "type", src))
        .collect();
    let arity = parameters.len();
    (format!("{arity}:{}", types.join(",")), arity)
}

/// The type a `using` directive attaches a library or free function to.
fn first_parameter_type(callable: Node<'_>, file: &FileTypes<'_>, context: &Context) -> String {
    named(callable)
        .into_iter()
        .find(|c| c.kind() == "parameter")
        .and_then(|p| p.child_by_field_name("type"))
        .map(|t| file.qualify(&file.normalized(t), context))
        .unwrap_or_default()
}

/// The imports of the file, and its `import {A as B}` names.
fn imports(c: &mut Ctx<'_>, rel: &str, root: Node<'_>) -> HashMap<String, String> {
    let mut aliases = HashMap::default();
    let file_id = c.b.file_id.clone();
    for declaration in named(root) {
        if declaration.kind() != "import_directive" {
            continue;
        }
        let mut imported: Option<String> = None;
        for (i, child) in all(declaration).into_iter().enumerate() {
            let field = declaration.field_name_for_child(i as u32);
            if field == Some("import_name") {
                imported = Some(text(child, c.src).into_owned());
            } else if field == Some("alias") && imported.is_some() {
                // A namespace alias (`import "./x.sol" as X;`) has no name before it.
                aliases.insert(
                    text(child, c.src).into_owned(),
                    imported.take().unwrap_or_default(),
                );
            } else if child.kind() == "," {
                imported = None;
            }
        }
        let Some(written) = field_text(declaration, "source", c.src) else {
            continue;
        };
        let written = trim_space(&written);
        let relative = ['"', '\'']
            .iter()
            .find_map(|&q| written.strip_prefix(q)?.strip_suffix(q))
            .unwrap_or(written);
        if relative.is_empty()
            || relative.starts_with('/')
            || relative.starts_with("http:")
            || relative.starts_with("https:")
        {
            continue;
        }
        let path = filepath::join(&[&filepath::dir(rel), relative]);
        // Outside the corpus: its id would drop the `..` and name a file inside it.
        if path == ".." || path.starts_with("../") {
            continue;
        }
        let at = c.b.res.edges.len();
        if c.edge(&file_id, &make_id(&[&path]), "imports_from", declaration) {
            c.b.res.path_refs.push(format!("{at}\t{path}"));
        }
    }
    aliases
}

/// The calls, `emit`s and `revert`s of a contract member's body.
fn member_calls(
    c: &mut Ctx<'_>,
    body: Node<'_>,
    caller: &str,
    typing: &Body<'_, '_>,
    functions: &HashMap<(String, usize), Vec<String>>,
    references: &HashMap<(String, usize), String>,
) {
    let src = c.src;
    walk(Some(body), |n| {
        match n.kind() {
            "call_expression" => {
                let Some(callee_node) = n.child_by_field_name("function") else {
                    return true;
                };
                let Some((before, callee)) = callee_name(callee_node, src) else {
                    return true;
                };
                let arity = arguments(n);
                let own = before.is_none_or(|b| b == b"this" || b.starts_with(b"this."));
                let key = (callee.to_string(), arity);
                let candidates = functions.get(&key).filter(|_| own);
                if let Some([target]) = candidates.map(Vec::as_slice) {
                    c.edge(caller, target, "calls", n);
                } else if let Some(target) = references.get(&key).filter(|_| before.is_none()) {
                    c.edge(caller, target, "references", n);
                } else if candidates.is_none() && own {
                    c.park(caller, "inherited", callee, Some(arity), n, [""; 4]);
                } else if before == Some(b"super") {
                    c.park(caller, "super", callee, Some(arity), n, [""; 4]);
                } else {
                    other_call(c, caller, callee_node, (before, callee), arity, n, typing);
                }
            }
            "emit_statement" | "revert_statement" => {
                let emit = n.kind() == "emit_statement";
                let Some(mut emitted) = n.child_by_field_name(if emit { "name" } else { "error" })
                else {
                    return true;
                };
                if emitted.kind() == "expression"
                    && let Some(&inner) = named(emitted).first()
                {
                    emitted = inner;
                }
                let args = if emit {
                    Some(n)
                } else {
                    named(n)
                        .into_iter()
                        .find(|x| x.kind() == "revert_arguments")
                };
                let arity = args.map_or(0, arguments);
                if emitted.kind() == "identifier" {
                    let callee = text(emitted, src).into_owned();
                    match functions.get(&(callee.clone(), arity)).map(Vec::as_slice) {
                        Some([target]) => {
                            c.edge(caller, target, "calls", n);
                        }
                        None => c.park(caller, "inherited", &callee, Some(arity), n, [""; 4]),
                        Some(_) => {}
                    }
                } else if emitted.kind() == "member_expression"
                    && let (Some(qualifier), Some(property)) = (
                        emitted.child_by_field_name("object"),
                        emitted.child_by_field_name("property"),
                    )
                    && qualifier.kind() == "identifier"
                {
                    // `revert Errors.Err(..)`.
                    let qualifier = text(qualifier, src);
                    let qualifier = typing
                        .file
                        .aliases
                        .get(&*qualifier)
                        .map_or(&*qualifier, |a| a);
                    let extra = [qualifier, "", "", ""];
                    c.park(
                        caller,
                        "qualified",
                        &text(property, src),
                        Some(arity),
                        n,
                        extra,
                    );
                }
            }
            _ => {}
        }
        true
    });
}

/// A call that is no call of the contract's own name: on a typed receiver, or `Lib.f(..)`. Any
/// other (`a.b.f()`) names nothing and is dropped.
fn other_call(
    c: &mut Ctx<'_>,
    caller: &str,
    callee_node: Node<'_>,
    (before, callee): (Option<&[u8]>, &str),
    arity: usize,
    n: Node<'_>,
    typing: &Body<'_, '_>,
) {
    if let Some((typed, name, name_arity)) = typing.member_receiver(callee_node) {
        let extra = ["", &typed, &name, &name_arity];
        c.park(caller, "member", callee, Some(arity), n, extra);
    } else if let Some(before) = before
        && let Some(qualifier) = as_identifier(before)
        && !matches!(qualifier, "super" | "this")
    {
        let qualifier = typing.file.aliases.get(qualifier).map_or(qualifier, |a| a);
        let extra = [qualifier, "", "", ""];
        c.park(caller, "qualified", callee, Some(arity), n, extra);
    }
}

fn contract(
    c: &mut Ctx<'_>,
    declaration: Node<'_>,
    of: &'static str,
    file: &FileTypes<'_>,
    context: &Context,
) {
    let src = c.src;
    let (Some(name), Some(body)) = (
        field_text(declaration, "name", src),
        declaration.child_by_field_name("body"),
    ) else {
        return;
    };
    let file_id = c.b.file_id.clone();
    let type_id = c.b.id(&[of, &name]);
    // A contract declared twice is one node, the first.
    let first = !c.b.seen.contains(&type_id);
    c.node(&type_id, &name, declaration, of, Meta::default());
    if first {
        c.using(body, &type_id, file, context);
    }
    c.edge(&file_id, &type_id, "contains", declaration);

    for child in named(declaration) {
        if child.kind() == "inheritance_specifier"
            && let Some(ancestor) = field_text(child, "ancestor", src)
        {
            let base = ancestor.rsplit('.').next().unwrap_or_default();
            c.type_edge(&type_id, base, "inherits", child);
        }
    }

    let mut functions: HashMap<(String, usize), Vec<String>> = HashMap::default();
    let mut modifiers: HashMap<String, String> = HashMap::default();
    let mut references: HashMap<(String, usize), String> = HashMap::default();
    let mut bodies: Vec<(Node<'_>, String, Node<'_>)> = Vec::new();
    let mut state: HashMap<String, Typed<'_>> = HashMap::default();
    let mut invoked: Vec<(String, String, Node<'_>)> = Vec::new();

    // Overloads are apart by signature, `_f` and `f` by the salt of `Builder::claim`.
    let claim = |c: &mut Ctx<'_>, kind: &str, name: &str, signature: &str| {
        let plain = make_id(&[&type_id, kind, name, signature]);
        c.b.claim(plain, &format!("{kind}\0{name}"))
    };

    for member in named(body) {
        let member_name = field_text(member, "name", src);
        match member.kind() {
            "using_directive" => {
                // `using Lib for T;` names the library as a child; `using {f, g} for T;` wraps
                // each in a `using_alias`.
                let mut aliases = named(member);
                for child in named(member) {
                    if child.kind() == "using_alias" {
                        aliases.extend(named(child));
                    }
                }
                aliases.retain(|c| {
                    matches!(c.kind(), "type_alias" | "identifier" | "user_defined_type")
                });
                for alias in aliases {
                    let written = text(alias, src);
                    let name = written.rsplit('.').next().unwrap_or_default();
                    if !written.is_empty() {
                        c.type_edge(&type_id, name, "uses", member);
                    }
                }
            }
            "struct_declaration" => {
                let Some(name) = member_name else { continue };
                let id = claim(c, "struct", &name, &name);
                c.node(&id, &name, member, "struct", Meta::default());
                c.edge(&type_id, &id, "contains", member);
                for field in member
                    .child_by_field_name("body")
                    .map_or_else(Vec::new, named)
                {
                    if field.kind() == "struct_member"
                        && let Some(field_name) = field_text(field, "name", src)
                    {
                        let field_id = make_id(&[&id, "field", &field_name]);
                        c.node(&field_id, &field_name, field, "field", Meta::default());
                        c.edge(&id, &field_id, "contains", field);
                    }
                }
            }
            "enum_declaration" => {
                let Some(name) = member_name else { continue };
                let id = claim(c, "enum", &name, &name);
                c.node(&id, &name, member, "enum", Meta::default());
                c.edge(&type_id, &id, "contains", member);
                for value in member
                    .child_by_field_name("body")
                    .map_or_else(Vec::new, named)
                {
                    if value.kind() == "enum_value" {
                        let value_name = text(value, src);
                        let value_id = make_id(&[&id, &value_name]);
                        c.node(&value_id, &value_name, value, "enum_value", Meta::default());
                        c.edge(&id, &value_id, "case_of", value);
                    }
                }
            }
            kind @ ("event_definition" | "error_declaration" | "state_variable_declaration") => {
                let Some(name) = member_name else { continue };
                let arity = named(member)
                    .iter()
                    .filter(|p| {
                        matches!(
                            p.kind(),
                            "event_parameter" | "error_parameter" | "parameter"
                        )
                    })
                    .count();
                let key = (name.to_string(), arity);
                if kind == "state_variable_declaration" {
                    let mut meta = Meta::default();
                    if let Some(t) = member.child_by_field_name("type") {
                        let written = file.normalized(t);
                        meta.declared = file.qualify(&written, context);
                        state.insert(name.to_string(), (written, context));
                    }
                    let id = claim(c, "state_variable", &name, &name);
                    c.node(&id, &name, member, "state_variable", meta);
                    c.edge(&type_id, &id, "contains", member);
                    references.insert(key, id);
                } else {
                    // `emit E(..)` and `revert Err(..)` call the event or error.
                    let kind = if kind == "event_definition" {
                        "event"
                    } else {
                        "error"
                    };
                    let meta = Meta {
                        arity: Some(arity),
                        ..Meta::default()
                    };
                    let id = claim(c, kind, &name, &name);
                    c.node(&id, &name, member, kind, meta);
                    c.edge(&type_id, &id, "contains", member);
                    functions.entry(key).or_default().push(id);
                }
            }
            kind @ ("function_definition"
            | "constructor_definition"
            | "modifier_definition"
            | "fallback_receive_definition") => {
                let (name, callable) = match kind {
                    "constructor_definition" => ("constructor".to_string(), "constructor"),
                    "fallback_receive_definition" => {
                        let name = if text(member, src).starts_with("receive") {
                            "receive"
                        } else {
                            "fallback"
                        };
                        (name.to_string(), name)
                    }
                    _ => {
                        let Some(name) = member_name else { continue };
                        let callable = if kind == "modifier_definition" {
                            "modifier"
                        } else {
                            "function"
                        };
                        (name.into_owned(), callable)
                    }
                };
                let (signature, arity) = signature(member, src);
                let mut meta = Meta {
                    arity: Some(arity),
                    ..Meta::default()
                };
                if of == "library" && callable == "function" {
                    meta.first_param = first_parameter_type(member, file, context);
                }
                let returns: Vec<_> = named(member)
                    .into_iter()
                    .filter(|r| r.kind() == "return_type_definition")
                    .flat_map(named)
                    .filter(|p| p.kind() == "parameter")
                    .map(|p| p.child_by_field_name("type"))
                    .collect();
                if let [Some(t)] = returns[..] {
                    meta.returns = file.qualify(&file.normalized(t), context);
                }
                let id = claim(c, callable, &name, &signature);
                c.node(&id, &format!("{name}()"), member, callable, meta);
                c.edge(&type_id, &id, "method", member);
                if callable == "modifier" {
                    modifiers.insert(name, id.clone());
                } else {
                    functions.entry((name, arity)).or_default().push(id.clone());
                }
                if let Some(body) = member.child_by_field_name("body") {
                    bodies.push((body, id.clone(), member));
                }
                if callable != "modifier" {
                    for child in named(member) {
                        if child.kind() == "modifier_invocation"
                            && let Some(m) =
                                named(child).into_iter().find(|x| x.kind() == "identifier")
                        {
                            invoked.push((id.clone(), text(m, src).into_owned(), child));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    for (caller, modifier, n) in invoked {
        match modifiers.get(&modifier) {
            Some(target) => {
                c.edge(&caller, target, "uses", n);
            }
            // Declared in a base, or a base-constructor call, which binds nothing.
            None => c.park(&caller, "modifier", &modifier, None, n, [""; 4]),
        }
    }

    let own: HashSet<String> = functions.keys().map(|k| k.0.clone()).collect();
    for (body, caller, callable) in bodies {
        let typing = Body {
            file,
            scope: declared_types(callable, file, context, &state),
            context,
            local_functions: &own,
        };
        member_calls(c, body, &caller, &typing, &functions, &references);
    }
}

/// Free (file-level) functions and their calls.
fn free_functions(c: &mut Ctx<'_>, root: Node<'_>, file: &FileTypes<'_>) {
    let src = c.src;
    let file_id = c.b.file_id.clone();
    let mut functions: HashMap<(String, usize), Vec<String>> = HashMap::default();
    let mut bodies: Vec<(Node<'_>, String, Node<'_>)> = Vec::new();
    for declaration in named(root) {
        if declaration.kind() != "function_definition" {
            continue;
        }
        let Some(name) = field_text(declaration, "name", src) else {
            continue;
        };
        let (signature, arity) = signature(declaration, src);
        let plain = make_id(&[&c.b.stem, "function", &name, &signature]);
        let id = c.b.claim(plain, &format!("function\0{name}"));
        let meta = Meta {
            arity: Some(arity),
            first_param: first_parameter_type(declaration, file, &file.top),
            ..Meta::default()
        };
        c.node(&id, &format!("{name}()"), declaration, "function", meta);
        c.edge(&file_id, &id, "contains", declaration);
        if let Some(body) = declaration.child_by_field_name("body") {
            bodies.push((body, id.clone(), declaration));
        }
        functions
            .entry((name.into_owned(), arity))
            .or_default()
            .push(id);
    }

    // Only one free function of this file is linked here; a contract's method is never guessed.
    let names: HashSet<String> = functions.keys().map(|k| k.0.clone()).collect();
    let state = HashMap::default();
    for (body, caller, callable) in bodies {
        let typing = Body {
            file,
            scope: declared_types(callable, file, &file.top, &state),
            context: &file.top,
            local_functions: &names,
        };
        walk(Some(body), |n| {
            if n.kind() != "call_expression" {
                return true;
            }
            let Some(callee_node) = n.child_by_field_name("function") else {
                return true;
            };
            let Some((before, name)) = callee_name(callee_node, src) else {
                return true;
            };
            let arity = arguments(n);
            if before.is_some() {
                other_call(c, &caller, callee_node, (before, name), arity, n, &typing);
            } else if let Some([target]) = functions.get(&(name.into(), arity)).map(Vec::as_slice) {
                c.edge(&caller, target, "calls", n);
            }
            true
        });
    }
}

/// `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_solidity(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, arborist_grammars::solidity::language(), |root| {
        let mut c = Ctx {
            b: Builder::new(rel),
            src,
            edges: HashSet::default(),
        };
        c.b.res.nodes[0].source_location = line(root).to_string().into();
        let file_id = c.b.file_id.clone();

        // The types each contract declares, then the fields of each struct of the file.
        let declarations: Vec<(Node<'_>, Context)> = named(root)
            .into_iter()
            .map(|d| {
                let mut context = Context::default();
                if type_kind(d.kind()).is_some()
                    && let (Some(name), Some(body)) =
                        (field_text(d, "name", src), d.child_by_field_name("body"))
                {
                    context.owner = name.into_owned();
                    context.local_types = named(body)
                        .into_iter()
                        .filter(|m| {
                            matches!(
                                m.kind(),
                                "struct_declaration"
                                    | "enum_declaration"
                                    | "user_defined_type_definition"
                            )
                        })
                        .filter_map(|m| field_text(m, "name", src))
                        .map(Cow::into_owned)
                        .collect();
                }
                (d, context)
            })
            .collect();
        let mut file = FileTypes {
            src,
            aliases: imports(&mut c, rel, root),
            ..FileTypes::default()
        };
        let top = Context::default();
        let fields = |file: &FileTypes<'_>, s: Node<'_>| -> HashMap<String, String> {
            s.child_by_field_name("body")
                .map_or_else(Vec::new, named)
                .into_iter()
                .filter(|f| f.kind() == "struct_member")
                .filter_map(|f| {
                    let name = field_text(f, "name", src)?.into_owned();
                    Some((name, file.normalized(f.child_by_field_name("type")?)))
                })
                .collect()
        };
        for (d, context) in &declarations {
            if d.kind() == "struct_declaration" {
                if let Some(name) = field_text(*d, "name", src) {
                    let found = fields(&file, *d);
                    file.structs.insert(name.into_owned(), (&top, found));
                }
            } else if !context.owner.is_empty() {
                for m in d.child_by_field_name("body").map_or_else(Vec::new, named) {
                    if m.kind() == "struct_declaration"
                        && let Some(name) = field_text(m, "name", src)
                    {
                        let found = fields(&file, m);
                        let name = format!("{}.{name}", context.owner);
                        file.structs.insert(name, (context, found));
                    }
                }
            }
        }

        c.using(root, &file_id, &file, &file.top);
        for (d, context) in &declarations {
            if let Some(kind) = type_kind(d.kind()) {
                contract(&mut c, *d, kind, &file, context);
            }
        }
        free_functions(&mut c, root, &file);
        c.b.res
    })
}

/// The most types of one hierarchy, and the most `using` directives of one scope, that are read:
/// every contract of a generated chain would list all the others.
const MOST: usize = 256;

/// The C3 merge of `id` with the linearizations of its bases and their list. `None` when they
/// cannot be merged.
fn merge<'a>(id: &'a str, mut sequences: Vec<&[&'a str]>) -> Option<Vec<&'a str>> {
    // In how many sequences a type comes after the head.
    let mut later: HashMap<&str, usize> = HashMap::default();
    for &x in sequences.iter().flat_map(|s| s.iter().skip(1)) {
        *later.entry(x).or_default() += 1;
    }
    let mut out = vec![id];
    loop {
        let mut heads = sequences.iter().filter_map(|s| s.first().copied());
        let Some(head) = heads.find(|h| later.get(h).is_none_or(|&n| n == 0)) else {
            return sequences.iter().all(|s| s.is_empty()).then_some(out);
        };
        out.push(head);
        for s in &mut sequences {
            if s.first() == Some(&head) {
                *s = &s[1..];
                if let Some(n) = s.first().and_then(|next| later.get_mut(next)) {
                    *n -= 1;
                }
            }
        }
    }
}

#[derive(Default)]
struct Info<'a> {
    kind: &'a str,
    arity: Option<usize>,
    declared: &'a str,
    returns: &'a str,
    first_param: &'a str,
    label: &'a str,
    file: &'a str,
}

struct Using<'a> {
    global: bool,
    target: &'a str,
    library: &'a str,
    /// Of `{f, L.g}`: a name -> its libraries, `""` for a free function.
    functions: HashMap<&'a str, BTreeSet<&'a str>>,
}

struct Park<'a> {
    file: &'a str,
    caller: &'a str,
    kind: &'a str,
    callee: &'a str,
    arity: Option<usize>,
    line: i64,
    qualifier: &'a str,
    receiver: &'a str,
    result_of: &'a str,
    result_arity: Option<usize>,
}

/// A function that a `using` directive can attach: its library or file, its name, its arity and
/// the type of its first parameter.
type Attached<'a> = (&'a str, &'a str, usize, &'a str);

/// A linearization, and whether the bases could be merged.
type Linear<'a> = (Rc<[&'a str]>, bool);

#[derive(Default)]
struct Corpus<'a> {
    nodes: HashMap<&'a str, Info<'a>>,
    owner: HashMap<&'a str, &'a str>,
    /// The functions, events and errors of a type by name and arity; its modifiers by name.
    functions: HashMap<(&'a str, &'a str, usize), Vec<&'a str>>,
    modifiers: HashMap<(&'a str, &'a str), Vec<&'a str>>,
    attached: HashMap<Attached<'a>, Vec<&'a str>>,
    bases: HashMap<&'a str, Vec<&'a str>>,
    /// The `using` directives of a type, or of a file (by its path).
    using: HashMap<&'a str, Vec<Rc<Using<'a>>>>,
    file_using: HashMap<&'a str, Vec<Rc<Using<'a>>>>,
    /// The `global` directives by their type, each with its file.
    global_using: HashMap<&'a str, Vec<(&'a str, Rc<Using<'a>>)>>,
    state_variables: HashMap<&'a str, HashMap<&'a str, &'a str>>,
    /// A name -> the types with it and their files, and the files with a free function of it.
    types: HashMap<&'a str, Vec<(&'a str, &'a str)>>,
    free: HashMap<&'a str, BTreeSet<&'a str>>,
    imported: HashMap<&'a str, BTreeSet<&'a str>>,
    reachable: HashMap<&'a str, Rc<BTreeSet<&'a str>>>,
    linear: HashMap<&'a str, Linear<'a>>,
}

impl<'a> Corpus<'a> {
    fn kind(&self, id: &str) -> &'a str {
        self.nodes.get(id).map_or("", |n| n.kind)
    }

    fn function(&mut self, of: &'a str, name: &'a str, id: &'a str) {
        let arity = self.nodes.get(id).and_then(|n| n.arity).unwrap_or(0);
        let found = self.functions.entry((of, name, arity)).or_default();
        found.push(id);
    }

    fn attach(&mut self, scope: &'a str, name: &'a str, id: &'a str) {
        if let Some(n) = self.nodes.get(id)
            && let (Some(arity), false) = (n.arity, n.first_param.is_empty())
        {
            let key = (scope, name, arity, n.first_param);
            self.attached.entry(key).or_default().push(id);
        }
    }

    fn file_of(&self, id: &str) -> &'a str {
        self.nodes.get(id).map_or("", |n| n.file)
    }

    /// Solidity's C3 linearization of `id`, most derived first; a right-to-left depth-first order
    /// when the bases cannot be merged, or are [`MOST`] or more.
    fn linearization(&mut self, id: &'a str) -> Rc<[&'a str]> {
        // ponytail: starts again when full, so that a corpus of deep hierarchies fits in memory.
        if self.linear.len() > 1 << 14 {
            self.linear.clear();
        }
        self.linear_at(id, &mut HashSet::default()).0
    }

    /// `active` are the types whose bases are being read. Not deeper than [`MOST`].
    fn linear_at(&mut self, id: &'a str, active: &mut HashSet<&'a str>) -> Linear<'a> {
        if let Some(done) = self.linear.get(id) {
            return done.clone();
        }
        let mut order = Vec::new();
        let mut seen = HashSet::default();
        let mut stack = vec![id];
        while order.len() < MOST
            && let Some(t) = stack.pop()
        {
            if seen.insert(t) {
                order.push(t);
                let bases = self.bases.get(t).map_or(&[][..], Vec::as_slice);
                stack.extend(&bases[bases.len().saturating_sub(2 * MOST)..]);
            }
        }
        let mut merged = None;
        if order.len() < MOST && active.insert(id) {
            let bases = self.bases.get(id).cloned().unwrap_or_default();
            let parents: Vec<&str> = bases.into_iter().rev().collect();
            // The first base that fails ends it, else a cycle is read once for each way to it.
            let lists: Option<Vec<_>> = (parents.iter())
                .map(|&p| match active.contains(p) {
                    true => None,
                    false => Some(self.linear_at(p, active)).filter(|l| l.1),
                })
                .collect();
            active.remove(id);
            merged = lists.and_then(|lists| {
                let mut sequences: Vec<&[&str]> = lists.iter().map(|l| &*l.0).collect();
                sequences.push(&parents);
                merge(id, sequences)
            });
        }
        let ok = merged.is_some();
        let linear = (Rc::from(merged.unwrap_or(order)), ok);
        self.linear.insert(id, linear.clone());
        linear
    }

    /// The one member `name` of the first type of `linear` that has one.
    fn find(
        &self,
        linear: &[&'a str],
        name: &'a str,
        arity: Option<usize>,
        kind: &str,
    ) -> Option<&'a str> {
        for &t in linear {
            // `x.name()` reads a public state variable's getter.
            if kind == "member"
                && self
                    .state_variables
                    .get(t)
                    .is_some_and(|v| v.contains_key(name))
            {
                return None;
            }
            let members = match arity {
                Some(arity) => self.functions.get(&(t, name, arity)),
                None => self.modifiers.get(&(t, name)),
            };
            // A value's members are its functions, not its events or errors.
            let mut found = (members.into_iter().flatten().copied())
                .filter(|id| kind != "member" || self.kind(id) == "function");
            if let Some(first) = found.next() {
                return found.next().is_none().then_some(first);
            }
        }
        None
    }

    /// Every file `file` imports, directly or through the files it imports.
    fn reachable(&mut self, file: &'a str) -> Rc<BTreeSet<&'a str>> {
        if let Some(found) = self.reachable.get(file) {
            return found.clone();
        }
        let mut seen = BTreeSet::new();
        let mut stack = vec![file];
        while let Some(current) = stack.pop() {
            for &f in self.imported.get(current).into_iter().flatten() {
                if f != file && seen.insert(f) {
                    stack.push(f);
                }
            }
        }
        let found = Rc::new(seen);
        self.reachable.insert(file, found.clone());
        found
    }

    /// Of `at`, what is in `file` or in a file it imports; with `transitive`, when there is none,
    /// in every file it reaches.
    fn visible(
        &mut self,
        at: Vec<(&'a str, &'a str)>,
        file: &'a str,
        transitive: bool,
    ) -> Vec<&'a str> {
        let of = |files: Option<&BTreeSet<&str>>| -> Vec<&'a str> {
            let seen = |f: &str| f == file || files.is_some_and(|s| s.contains(f));
            at.iter().filter(|x| seen(x.0)).map(|x| x.1).collect()
        };
        let direct = of(self.imported.get(file));
        if !direct.is_empty() || !transitive || at.is_empty() {
            return direct;
        }
        of(Some(&self.reachable(file)))
    }

    fn visible_types(&mut self, file: &'a str, name: &str, transitive: bool) -> Vec<&'a str> {
        let at = self.types.get(name).cloned().unwrap_or_default();
        self.visible(at, file, transitive)
    }

    /// `(type, file)` readings of a member call's receiver, best first.
    fn receiver_types(&mut self, call: &Park<'a>) -> Vec<(&'a str, &'a str)> {
        let mut readings = Vec::new();
        if !call.receiver.is_empty() {
            readings.push((call.receiver, self.file_of(call.caller)));
        }
        let Some(&contract) = self.owner.get(call.caller) else {
            return readings;
        };
        let linear = self.linearization(contract);
        if call.kind == "qualified" && !call.qualifier.is_empty() {
            // Not a local or own state variable, so maybe a base contract's.
            let found = linear
                .iter()
                .skip(1)
                .find_map(|&t| self.state_variables.get(t)?.get(call.qualifier).copied());
            if let Some(n) = found.and_then(|id| self.nodes.get(id))
                && !n.declared.is_empty()
            {
                readings.push((n.declared, n.file));
            }
        }
        if !call.result_of.is_empty()
            && let Some(f) = self.find(&linear, call.result_of, call.result_arity, "inherited")
            && let Some(n) = self.nodes.get(f)
            && !n.returns.is_empty()
        {
            readings.push((n.returns, n.file));
        }
        readings
    }

    /// `recv.f()` bound through the receiver's contract or interface type.
    fn typed_member(&mut self, call: &Park<'a>) -> Option<&'a str> {
        for (name, file) in self.receiver_types(call) {
            let scope = self.visible_types(file, name, true);
            if scope.is_empty() {
                continue;
            }
            return match scope[..] {
                [t] if matches!(self.kind(t), "contract" | "interface") => {
                    let linear = self.linearization(t);
                    self.find(&linear, call.callee, call.arity, "member")
                }
                _ => None,
            };
        }
        None
    }

    /// The libraries and files whose functions named `name` a directive attaches; `None` when its
    /// library is ambiguous.
    fn scopes(&mut self, using: &Using<'a>, file: &'a str, name: &str) -> Option<Vec<&'a str>> {
        if !using.library.is_empty() {
            let libraries = self.visible_types(file, using.library, true);
            return match libraries[..] {
                [] => Some(libraries),
                [l] if self.kind(l) == "library" => Some(libraries),
                _ => None,
            };
        }
        let mut scopes = Vec::new();
        for &qualifier in using.functions.get(name).into_iter().flatten() {
            if qualifier.is_empty() {
                let at = self.free.get(name).into_iter().flatten();
                let at = at.map(|&f| (f, f)).collect();
                scopes.extend(self.visible(at, file, true));
                continue;
            }
            let libraries = self.visible_types(file, qualifier, true);
            if libraries.len() > 1 {
                return None;
            }
            scopes.extend(libraries);
        }
        Some(scopes)
    }

    /// `recv.f()` bound to the one function a `using` directive attaches to the receiver's type.
    fn using_member(&mut self, call: &Park<'a>) -> Option<&'a str> {
        let arity = call.arity?;
        let file = self.file_of(call.caller);
        let contract = self.owner.get(call.caller).copied().unwrap_or("");
        for (type_name, _) in self.receiver_types(call) {
            let own = self.using.get(contract).into_iter().flatten();
            let top = self.file_using.get(file).into_iter().flatten();
            let mut directives: Vec<(&str, Rc<Using<'_>>)> = own
                .chain(top.filter(|u| !u.global))
                .filter(|u| u.target == "*" || u.target == type_name)
                .map(|u| (file, u.clone()))
                .collect();
            let global = self.global_using.get(type_name).into_iter().flatten();
            directives.extend(global.cloned());
            let mut found = BTreeSet::new();
            for (at, using) in directives {
                for scope in self.scopes(&using, at, call.callee)? {
                    let key = (scope, call.callee, arity + 1, type_name);
                    found.extend(self.attached.get(&key).into_iter().flatten().copied());
                }
            }
            if !found.is_empty() {
                return found.pop_first().filter(|_| found.is_empty());
            }
        }
        None
    }

    fn resolve(&mut self, call: &Park<'a>) -> Option<&'a str> {
        let contract = self.owner.get(call.caller).copied();
        match call.kind {
            // A type's own member beats a `using`-attached function.
            "member" => self.typed_member(call).or_else(|| self.using_member(call)),
            // `Lib.f()` names its type, so a free function calls libraries too.
            "qualified" => {
                let file = self.file_of(call.caller);
                let scope = self.visible_types(file, call.qualifier, false);
                match scope[..] {
                    [_] => self.find(&scope, call.callee, call.arity, call.kind),
                    // A base contract's state variable, or a value with a `using` function.
                    [] => self.typed_member(call).or_else(|| self.using_member(call)),
                    _ => None,
                }
            }
            kind => {
                let linear = self.linearization(contract?);
                let bases = linear.get(1..).unwrap_or_default();
                self.find(bases, call.callee, call.arity, kind)
            }
        }
    }
}

/// What a call binds by: the contract, the file and the facts of its [`Park`].
type Alike<'a> = ([&'a str; 7], [Option<usize>; 2]);

/// Upstream `resolve_solidity_type_references`, then `resolve_solidity_inherited_calls`.
pub(crate) fn bind(
    results: &[Cow<'_, Result>],
    nodes: &mut [Vec<GraphNode>],
    edges: &mut [Vec<Edge>],
) {
    let solidity: Vec<&Result> = results
        .iter()
        .map(|r| &**r)
        .filter(|r| crate::langfamily::of(&r.file) == "solidity")
        .collect();
    if solidity.is_empty() {
        return;
    }
    let mut c = Corpus::default();
    let mut files: HashMap<&str, &str> = HashMap::default();
    let mut calls = Vec::new();
    let mut types = Vec::new();
    for r in &solidity {
        let labels: HashMap<&str, &str> = (r.nodes.iter())
            .map(|n| (n.id.as_str(), n.label.as_str()))
            .collect();
        let file_id = r.nodes.first().map_or("", |n| n.id.as_str());
        files.insert(file_id, &r.file);
        for fact in &r.sol_refs {
            let f: Vec<&str> = fact.split('\t').collect();
            match f[..] {
                ["n", id, kind, arity, declared, returns, first_param] => {
                    let label = labels.get(id).copied().unwrap_or("");
                    if is_type(kind) {
                        c.types.entry(label).or_default().push((&r.file, id));
                    }
                    c.nodes.insert(
                        id,
                        Info {
                            kind,
                            arity: arity.parse().ok(),
                            declared,
                            returns,
                            first_param,
                            label,
                            file: &r.file,
                        },
                    );
                }
                ["u", owner, global, target, form, ref what @ ..] => {
                    let mut using = Using {
                        global: global == "1",
                        target,
                        library: what.first().filter(|_| form == "L").copied().unwrap_or(""),
                        functions: HashMap::default(),
                    };
                    for f in what.iter().filter(|_| form != "L") {
                        let (library, name) = f.rsplit_once('.').unwrap_or(("", f));
                        using.functions.entry(name).or_default().insert(library);
                    }
                    let using = Rc::new(using);
                    let of = if owner == file_id {
                        if using.global {
                            let of_type = c.global_using.entry(target).or_default();
                            of_type.push((r.file.as_str(), using.clone()));
                            of_type.truncate(MOST);
                        }
                        c.file_using.entry(&r.file).or_default()
                    } else {
                        c.using.entry(owner).or_default()
                    };
                    of.push(using);
                    of.truncate(MOST);
                }
                ["t", source, stub, relation, name] => types.push((source, stub, relation, name)),
                [
                    "c",
                    caller,
                    kind,
                    callee,
                    arity,
                    line,
                    qualifier,
                    receiver,
                    result_of,
                    result_arity,
                ] => {
                    calls.push(Park {
                        file: &r.file,
                        caller,
                        kind,
                        callee,
                        arity: arity.parse().ok(),
                        line: line.parse().unwrap_or(0),
                        qualifier,
                        receiver,
                        result_of,
                        result_arity: result_arity.parse().ok(),
                    });
                }
                _ => {}
            }
        }
    }
    for e in edges.iter().flatten() {
        if e.relation == rel_of("imports_from")
            && let (Some(&from), Some(&to)) =
                (files.get(e.source.as_str()), files.get(e.target.as_str()))
        {
            c.imported.entry(from).or_default().insert(to);
        }
    }

    // The type an `inherits` or `using` names, in the file or its direct imports; else, as
    // upstream `_rewire_unique_stub_nodes` does first, the one type-like node of that name or,
    // for a name no contract inherits, the one function (`using {f} for T`).
    let stubs: HashSet<String> = types.iter().map(|t| label_name(t.3)).collect();
    let bases: HashSet<&str> = (edges.iter().flatten())
        .filter(|e| e.relation == rel_of("inherits"))
        .map(|e| e.target.as_str())
        .collect();
    // (name, is a function) -> (id, file)
    let mut named: HashMap<(String, bool), Vec<(&str, &str)>> = HashMap::default();
    for n in nodes.iter().flatten() {
        let l = n.label.as_str();
        let function = l.ends_with(')');
        if n.file_type != "code"
            || n.source_file.is_empty()
            || l.contains('.')
            || crate::langfamily::is_yaml(&n.source_file)
        {
            continue;
        }
        let name = label_name(l);
        if stubs.contains(&name) {
            let at = (n.id.as_str(), n.source_file.as_str());
            named.entry((name, function)).or_default().push(at);
        }
    }
    let mut bound: HashMap<(&str, &str, &str), String> = HashMap::default();
    for (source, stub, relation, name) in types {
        let file = c.file_of(source);
        let target = match c.visible_types(file, name, false)[..] {
            [target] => target,
            _ => {
                let one =
                    |function| match named.get(&(label_name(name), function)).map(Vec::as_slice) {
                        Some(&[at]) => Some(at),
                        _ => None,
                    };
                let found = one(false).or_else(|| one(true).filter(|_| !bases.contains(stub)));
                match found {
                    Some((target, to)) if !crate::langfamily::cross(file, to) => target,
                    _ => continue,
                }
            }
        };
        bound.insert((source, stub, relation), target.into());
    }
    let mut unbound: HashSet<String> = HashSet::default();
    let mut retargeted: HashSet<String> = HashSet::default();
    for e in edges.iter_mut().flatten() {
        if crate::langfamily::of(e.source_file.as_str()) != "solidity" {
            continue;
        }
        match bound.get(&(&*e.source, &*e.target, e.relation.as_str())) {
            Some(target) => {
                retargeted.insert(e.target.to_string());
                e.target = target.into();
            }
            None => {
                unbound.insert(e.target.to_string());
            }
        }
    }
    retargeted.retain(|id| !unbound.contains(id));
    for part in nodes {
        part.retain(|n| !(n.source_file.is_empty() && retargeted.contains(n.id.as_str())));
    }

    let keys: HashMap<&str, &str> = c.nodes.keys().map(|&k| (k, k)).collect();
    let mut existing: HashSet<(&str, &str, Relation)> = HashSet::default();
    for e in edges.iter().flatten() {
        let Some(&target) = keys.get(e.target.as_str()) else {
            continue;
        };
        let (kind, label) = (c.kind(target), c.nodes[target].label);
        let name = label.strip_suffix("()").unwrap_or(label);
        if let Some(&file) = files.get(e.source.as_str()) {
            if e.relation == Relation::CONTAINS && kind == "function" {
                c.free.entry(name).or_default().insert(file);
                c.attach(file, name, target);
            }
            continue;
        }
        let Some(&source) = keys.get(e.source.as_str()) else {
            continue;
        };
        existing.insert((source, target, e.relation));
        if !is_type(c.kind(source)) {
            continue;
        }
        let relation = e.relation.as_str();
        if relation == "method" {
            c.owner.insert(target, source);
            if kind == "function" {
                c.function(source, name, target);
                c.attach(source, name, target);
            } else if kind == "modifier" {
                let of = c.modifiers.entry((source, name)).or_default();
                of.push(target);
            }
        } else if relation == "contains" && kind == "state_variable" {
            c.state_variables
                .entry(source)
                .or_default()
                .insert(label, target);
        } else if relation == "contains" && matches!(kind, "event" | "error") {
            // An event or error is a call target too (`emit E()`).
            c.function(source, label, target);
        } else if relation == "inherits" && is_type(kind) {
            c.bases.entry(source).or_default().push(target);
        }
    }

    let mut found = Vec::new();
    // Two calls that differ only in their line, or in the function of one contract, bind alike.
    let mut known: HashMap<Alike<'_>, Option<&str>> = HashMap::default();
    for call in &calls {
        if call.caller.is_empty() || call.callee.is_empty() {
            continue;
        }
        let alike = (
            [
                c.owner.get(call.caller).copied().unwrap_or(""),
                call.file,
                call.kind,
                call.callee,
                call.qualifier,
                call.receiver,
                call.result_of,
            ],
            [call.arity, call.result_arity],
        );
        let target = match known.get(&alike) {
            Some(&target) => target,
            None => *known.entry(alike).or_insert(c.resolve(call)),
        };
        let Some(target) = target else {
            continue;
        };
        if target == call.caller {
            continue;
        }
        let relation = rel_of(if call.kind == "modifier" {
            "uses"
        } else {
            "calls"
        });
        if existing.insert((call.caller, target, relation)) {
            found.push(Edge {
                source: call.caller.into(),
                target: target.into(),
                relation,
                confidence: Confidence::EXTRACTED,
                confidence_score: 1.0,
                source_file: crate::model::file_of(call.file),
                source_location: crate::model::line(call.line),
                weight: 1.0,
                ..Edge::default()
            });
        }
    }
    if let Some(part) = edges.first_mut() {
        part.extend(found);
    }
}
