//! Port of upstream `extractors/dm.py` (0.9.133), BYOND DreamMaker: the types, procs, includes,
//! calls and `new`s of a `.dm` or `.dme` file, the icon states of a `.dmi` sheet, the types a
//! `.dmm` map uses, and the windows and controls of a `.dmf` interface.
//!
//! Only a global proc is a `Def`: upstream binds a call from another file by the whole label, and
//! the label of a proc of a type holds its path. An `#include` is an `Imp`.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::atomic::AtomicBool;

use arborist::Node;
use gostd::strings::to_lower;

use super::builder::{Builder, line, node_text, parse_root, py_lines, py_space, walk};
use super::extract::Result;
use super::resolve::MD_BUILTIN_GLOBALS;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Loc, context_of, line as at_line, rel as rel_of};

/// `.dmm` files over this size give nothing, as upstream.
const MAX_MAP: usize = 50 * 1024 * 1024;
/// The most of a `zTXt` description that is unpacked, as upstream.
const MAX_DESCRIPTION: u64 = 1024 * 1024;

/// Python `str.strip()`.
fn strip(s: &str) -> &str {
    s.trim_matches(py_space)
}

/// Python `bytes.decode("utf-8", errors="replace")`: one U+FFFD for each cut sequence.
fn decode(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len());
    for chunk in b.utf8_chunks() {
        out.push_str(chunk.valid());
        if !chunk.invalid().is_empty() {
            out.push(char::REPLACEMENT_CHARACTER);
        }
    }
    out
}

fn edge(b: &mut Builder, source: &str, target: &str, relation: &str, context: &str, loc: Loc) {
    if source.is_empty() || target.is_empty() || source == target {
        return;
    }
    b.res.edges.push(Edge {
        source: source.into(),
        target: target.into(),
        relation: rel_of(relation),
        confidence: Confidence::EXTRACTED,
        context: context_of(context),
        source_file: b.src,
        source_location: loc,
        weight: 1.0,
        ..Edge::default()
    });
}

fn child<'t>(n: Node<'t>, kind: &str) -> Option<Node<'t>> {
    let mut all = Vec::new();
    n.children(&mut all);
    all.into_iter().find(|c| c.kind() == kind)
}

/// The path of an `#include`, with `/` for `\` and no leading `./`.
fn include_path(n: Node<'_>, src: &[u8]) -> String {
    let raw = if n.kind() == "string_literal" {
        let mut all = Vec::new();
        n.children(&mut all);
        all.into_iter()
            .filter(|c| c.kind() == "string_content")
            .map(|c| node_text(c, src).into_owned())
            .collect()
    } else {
        strip(&node_text(n, src))
            .trim_matches(['\'', '"'])
            .to_string()
    };
    let path = raw.replace('\\', "/");
    path.strip_prefix("./").unwrap_or(&path).to_string()
}

/// The procs and `new /type`s of a file, and what a call in it can name.
struct Calls {
    /// The lowercased last segment of a label -> the nodes with it.
    names: HashMap<String, Vec<String>>,
    /// The lowercased label that starts with `/` -> the nodes with it.
    paths: HashMap<String, Vec<String>>,
    seen: HashSet<(String, String)>,
}

impl Calls {
    fn new(b: &Builder) -> Calls {
        let mut c = Calls {
            names: HashMap::new(),
            paths: HashMap::new(),
            seen: HashSet::new(),
        };
        let procs: HashSet<&str> = (b.res.nodes.iter())
            .filter_map(|n| Some(n.label.strip_suffix("()")?.trim_matches('/')))
            .collect();
        for n in &b.res.nodes {
            let label = n.label.trim_matches(['(', ')']);
            let last = label.rsplit('/').next().unwrap_or(label);
            let id = n.id.to_string();
            // Upstream has one node for a type `/a/b` and a proc `/a/b()`: a call names the proc.
            let twin = !n.label.ends_with("()") && procs.contains(label.trim_matches('/'));
            if !last.is_empty() && !twin {
                c.names.entry(to_lower(last)).or_default().push(id.clone());
            }
            if label.starts_with('/') {
                c.paths.entry(to_lower(label)).or_default().push(id);
            }
        }
        c
    }

    /// Binds to the one node of the file with that name. A bare call that finds none goes to the
    /// resolver, which knows the global procs of the other files, unless it names a builtin.
    fn call(&mut self, b: &mut Builder, caller: &str, callee: &str, member: bool, loc: Loc) {
        match self.names.get(&to_lower(callee)).map(Vec::as_slice) {
            Some([target]) if target != caller => {
                if self.seen.insert((caller.to_string(), target.clone())) {
                    edge(b, caller, target, "calls", "call", loc);
                }
            }
            _ if !member && !MD_BUILTIN_GLOBALS.contains(&callee) => b.call(caller, callee, loc),
            _ => {}
        }
    }

    fn body(&mut self, b: &mut Builder, block: Node<'_>, caller: &str, src: &[u8]) {
        walk(Some(block), |n| {
            match n.kind() {
                "proc_definition"
                | "proc_override"
                | "type_proc_definition"
                | "type_proc_override"
                | "type_definition" => return false,
                "call_expression" => {
                    if let Some(name) = n.child_by_field_name("name") {
                        let callee = node_text(name, src);
                        if callee != ".." {
                            self.call(b, caller, &callee, false, line(n));
                        }
                    }
                }
                "field_proc_expression" => {
                    if let Some(name) = n.child_by_field_name("proc") {
                        self.call(b, caller, &node_text(name, src), true, line(n));
                    }
                }
                "new_expression" => {
                    if let Some(path) = child(n, "type_path") {
                        let text = to_lower(strip(&node_text(path, src)));
                        if let Some([target]) = self.paths.get(&text).map(Vec::as_slice)
                            && target != caller
                            && self.seen.insert((caller.to_string(), target.clone()))
                        {
                            edge(b, caller, target, "instantiates", "call", line(n));
                        }
                    }
                }
                _ => {}
            }
            true
        });
    }
}

/// The node of the type `path`, which the file contains.
fn type_node(b: &mut Builder, path: &str, loc: Loc) -> String {
    let id = b.id(&[path.trim_matches('/')]);
    b.add_node(&id, path, loc);
    let file = b.file_id.clone();
    edge(b, &file, &id, "contains", "", loc);
    id
}

/// The node `owner/name()` of a proc of the type `owner`.
fn method(b: &mut Builder, owner: &(String, String), name: &str, loc: Loc) -> String {
    let (path, owner_id) = owner;
    let id = b.id(&[path.trim_matches('/'), name]);
    b.add_node(&id, &format!("{path}/{name}()"), loc);
    edge(b, owner_id, &id, "method", "", loc);
    id
}

/// The scanner of the grammar reads a run of comment lines, blank lines and lone `\` to its end
/// again at each comment and `\` in it: 1 MB of them takes minutes (D-1071). True when it would
/// read more than 2^30 bytes that way.
// ponytail: an estimate; a scanner in arborist-rs that remembers the end of the run needs none
fn endless_gap(src: &[u8]) -> bool {
    let (mut cost, mut at, mut in_block) = (0, 0, false);
    // The comments and `\` of the run, and the sum of their offsets.
    let (mut n, mut starts) = (0, 0);
    for l in src.split_inclusive(|&b| b == b'\n') {
        let text = l.trim_ascii();
        let opens = !in_block && text.starts_with(b"/*");
        if in_block || opens {
            let rest = &text[if opens { 2 } else { 0 }..];
            in_block = !rest.windows(2).any(|w| w == b"*/");
        }
        if opens || !in_block && (text.starts_with(b"//") || text == b"\\") {
            n += 1;
            starts += at;
        } else if !in_block && !text.is_empty() && !text.ends_with(b"*/") {
            cost += n * at - starts;
            (n, starts) = (0, 0);
        }
        at += l.len();
    }
    cost + n * at - starts > 1 << 30
}

/// `None` when the parse budget stops the parse (see `builder`), or [`endless_gap`].
pub(crate) fn extract_dm(rel: &str, src: &[u8]) -> Option<Result> {
    if crate::ts::budget() != 0 && endless_gap(src) {
        return None;
    }
    parse_root(src, arborist_grammars::dm::language(), |root| {
        let mut b = Builder::new(rel);
        // (path, id) of each type that a `type_definition` opens.
        let mut owners: Vec<(String, String)> = Vec::new();
        let mut bodies: Vec<(Node<'_>, String)> = Vec::new();
        // A stack, not recursion: the depth of a tree is the input's choice.
        let mut todo: Vec<(Node<'_>, Option<usize>)> = vec![(root, None)];
        let mut children = Vec::new();
        while let Some((n, owner)) = todo.pop() {
            let (mut next, mut under) = (Some(n), owner);
            match n.kind() {
                "preproc_include" => {
                    if let Some(file) = n.child_by_field_name("file") {
                        b.imp(&include_path(file, src), line(n));
                    }
                    next = None;
                }
                "type_definition" => {
                    next = None;
                    if let Some(tp) = child(n, "type_path") {
                        let path = strip(&node_text(tp, src)).to_string();
                        let id = type_node(&mut b, &path, line(n));
                        under = Some(owners.len());
                        owners.push((path, id));
                        next = child(n, "type_body");
                    }
                }
                "type_proc_definition" | "type_proc_override" => {
                    next = None;
                    if let (Some(at), Some(name)) = (owner, n.child_by_field_name("name")) {
                        let id = method(&mut b, &owners[at], &node_text(name, src), line(n));
                        bodies.extend(child(n, "block").map(|block| (block, id)));
                    }
                }
                "proc_definition" | "proc_override" => {
                    next = None;
                    let of = child(n, "type_path").map(|tp| {
                        let path = strip(&node_text(tp, src)).to_string();
                        let id = type_node(&mut b, &path, line(n));
                        (path, id)
                    });
                    if let Some(name) = n.child_by_field_name("name") {
                        let name = node_text(name, src);
                        let id = match &of {
                            Some(of) => method(&mut b, of, &name, line(n)),
                            None => {
                                // The spelling holds the `()`: a type `/name` is another node.
                                let label = format!("{name}()");
                                let id = b.claim(b.plain_id(&[&name]), &label);
                                b.def(&id, &name, &label, line(n));
                                id
                            }
                        };
                        bodies.extend(child(n, "block").map(|block| (block, id)));
                    }
                }
                "operator_override" | "type_operator_override" => next = None,
                _ => {}
            }
            if let Some(next) = next {
                children.clear();
                next.children(&mut children);
                todo.extend(children.iter().rev().map(|&c| (c, under)));
            }
        }
        let mut calls = Calls::new(&b);
        for (block, caller) in bodies {
            calls.body(&mut b, block, &caller, src);
        }
        b.res
    })
}

/// The `Description` text of a `.dmi`, a PNG; "" when it has none.
fn description(data: &[u8]) -> String {
    let Some(mut rest) = data.strip_prefix(b"\x89PNG\r\n\x1a\n") else {
        return String::new();
    };
    while let Some((head, tail)) = rest.split_first_chunk::<8>() {
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let payload = &tail[..len.min(tail.len())];
        let kind = &head[4..];
        if kind == b"tEXt" || kind == b"zTXt" {
            let Some(null) = payload.iter().position(|&c| c == 0) else {
                break;
            };
            if &payload[..null] == b"Description" {
                if kind == b"tEXt" {
                    return decode(&payload[null + 1..]);
                }
                let packed = payload.get(null + 2..).unwrap_or_default();
                static NO_CANCEL: AtomicBool = AtomicBool::new(false);
                let mut text = Vec::new();
                if let Ok(z) = deflate::zlib::Reader::new(packed, &Default::default(), &NO_CANCEL) {
                    // A short or broken stream keeps what came out before the error.
                    let _ = z.take(MAX_DESCRIPTION).read_to_end(&mut text);
                }
                return decode(&text);
            }
        }
        // The payload and its CRC.
        rest = tail.get(len.saturating_add(4)..).unwrap_or_default();
    }
    String::new()
}

/// A node `id` with a `contains` edge from `owner`, once.
fn part(b: &mut Builder, owner: &str, id: &str, label: &str, loc: Loc) {
    if !b.seen.contains(id) {
        b.add_node(id, label, loc);
        edge(b, owner, id, "contains", "", loc);
    }
}

/// The icon states of a `.dmi`. The line of each is its line in the description.
pub(crate) fn extract_dmi(rel: &str, data: &[u8]) -> Result {
    let mut b = Builder::new(rel);
    let file = b.file_id.clone();
    for (i, text) in py_lines(&description(data)).into_iter().enumerate() {
        let text = strip(text);
        if !text.starts_with("state =") {
            continue;
        }
        let value = strip(text.split_once('=').map_or("", |(_, v)| v));
        let name = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        if !name.is_empty() {
            let id = b.id(&["state", name]);
            part(
                &mut b,
                &file,
                &id,
                &format!("\"{name}\""),
                at_line(i as i64 + 1),
            );
        }
    }
    b.res
}

/// Whether the line at the start of `s` opens the grid of a map: `(1,1,1) =`.
fn opens_grid(s: &str) -> bool {
    let mut rest = s;
    for mark in ["(", ",", ",", ")"] {
        let Some(after) = rest.strip_prefix(mark) else {
            return false;
        };
        rest = after.trim_start_matches(py_space);
        if mark != ")" {
            let digits = rest.trim_start_matches(|c: char| c.is_ascii_digit());
            if digits.len() == rest.len() {
                return false;
            }
            rest = digits.trim_start_matches(py_space);
        }
    }
    rest.starts_with('=')
}

/// The entries of a tile `(a, b{x = 1, y = "}"}, c)`, split at the commas of the tile itself.
fn tile_entries(body: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut from, mut in_string, mut escape) = (0i64, 0, false, false);
    for (i, c) in body.char_indices() {
        if escape {
            escape = false;
        } else if in_string {
            escape = c == '\\';
            in_string = c != '"';
        } else {
            match c {
                '"' => in_string = true,
                '(' | '{' | '[' => depth += 1,
                ')' | '}' | ']' => depth -= 1,
                ',' if depth == 0 => {
                    out.push(&body[from..i]);
                    from = i + 1;
                }
                _ => {}
            }
        }
    }
    out.push(&body[from..]);
    out
}

/// A `uses` edge to each type path of the tile dictionary of a `.dmm`; `None` for a huge one.
pub(crate) fn extract_dmm(rel: &str, src: &[u8]) -> Option<Result> {
    if src.len() > MAX_MAP {
        return None;
    }
    let mut b = Builder::new(rel);
    let file = b.file_id.clone();
    let text = decode(src).replace("\r\n", "\n").replace('\r', "\n");
    let mut starts = std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1));
    let grid = starts.find(|&i| opens_grid(&text[i..]));
    let dictionary = &text[..grid.unwrap_or(text.len())];

    let mut seen = HashSet::new();
    let mut chunk = String::new();
    let (mut open, mut depth, mut in_string, mut escape) = (0, 0i64, false, false);
    for (i, l) in py_lines(dictionary).into_iter().enumerate() {
        for c in l.chars() {
            if escape {
                escape = false;
            } else if in_string {
                escape = c == '\\';
                in_string = c != '"';
            } else if c == '"' {
                in_string = true;
            } else if c == '(' {
                if depth == 0 {
                    open = i as i64 + 1;
                }
                depth += 1;
            } else if c == ')' {
                depth -= 1;
            }
            chunk.push(c);
        }
        chunk.push('\n');
        if depth != 0 {
            continue;
        }
        if let (Some(from), Some(to)) = (chunk.find('('), chunk.rfind(')'))
            && to > from
        {
            for entry in tile_entries(&chunk[from + 1..to]) {
                let path = strip(entry.split('{').next().unwrap_or_default());
                let target = make_id(&[path]);
                if path.starts_with('/') && seen.insert(target.clone()) {
                    edge(&mut b, &file, &target, "uses", "map", at_line(open));
                }
            }
        }
        chunk.clear();
    }
    Some(b.res)
}

/// The name of a `key "name"` line.
fn quoted<'a>(l: &'a str, key: &str) -> Option<&'a str> {
    let rest = strip(l).strip_prefix(key)?;
    let name = rest.trim_start_matches(py_space);
    if name.len() == rest.len() {
        return None;
    }
    let name = name.strip_prefix('"')?.strip_suffix('"')?;
    (!name.is_empty() && !name.contains('"')).then_some(name)
}

/// The value of a `type = VALUE` line.
fn control_type(l: &str) -> Option<&str> {
    let rest = strip(l).strip_prefix("type")?;
    let value = rest
        .trim_start_matches(py_space)
        .strip_prefix('=')?
        .trim_start_matches(py_space);
    (!value.is_empty() && !value.contains(py_space)).then_some(value)
}

/// The windows of a `.dmf` and their controls.
pub(crate) fn extract_dmf(rel: &str, src: &[u8]) -> Result {
    let mut b = Builder::new(rel);
    let file = b.file_id.clone();
    let mut window: Option<(String, String)> = None; // id, name
    let mut elem: Option<(String, String)> = None;
    // id -> its place in the nodes, for the elements that have no type yet. Upstream reads a
    // ` [` in the name as one.
    let mut untyped: HashMap<String, usize> = HashMap::new();
    for (i, l) in py_lines(&decode(src)).into_iter().enumerate() {
        let loc = at_line(i as i64 + 1);
        if let Some(name) = quoted(l, "window") {
            let id = b.id(&["window", name]);
            part(&mut b, &file, &id, &format!("window \"{name}\""), loc);
            window = Some((id, name.to_string()));
            elem = None;
        } else if let (Some(name), Some((owner, of))) = (quoted(l, "elem"), &window) {
            let id = b.id(&["elem", of, name]);
            if !b.seen.contains(&id) {
                if !name.contains(" [") {
                    untyped.insert(id.clone(), b.res.nodes.len());
                }
                part(&mut b, owner, &id, &format!("elem \"{name}\""), loc);
            }
            elem = Some((id, name.to_string()));
        } else if let (Some(kind), Some((id, name))) = (control_type(l), &elem)
            && let Some(at) = untyped.remove(id)
        {
            b.res.nodes[at].label = format!("elem \"{name}\" [{kind}]").into();
        }
    }
    b.res
}
