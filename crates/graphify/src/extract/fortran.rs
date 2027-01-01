//! Port of upstream `extractors/fortran.py` (0.9.133): programs, modules, derived types,
//! subroutines, functions, generic interfaces, `use` statements and calls of a Fortran file, the
//! capital-F suffixes after `cpp`. [`bind`] is upstream's `_rewire_unique_stub_nodes` for the
//! names a Fortran file does not define.

use crate::idutil::label_name;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use arborist::Node;
use gostd::filepath::ext;
use gostd::strings::{to_lower, trim_space};

use super::builder::{Builder, line, node_text, parse_root, walk};
use super::extract::Result;
use crate::idutil::{make_id, salt_id};
use crate::langfamily::lang_ext;
use crate::model::{Confidence, Edge, Node as GraphNode, Text, context_of, rel as rel_of};

/// The suffixes upstream gives to `cpp`, case kept.
const CPP_EXTS: [&str; 5] = [".F", ".F90", ".F95", ".F03", ".F08"];
/// More preprocessed text than this is a macro bomb: the file is read as written.
const CPP_MAX: u64 = 32 << 20;

/// Upstream `_strip_include_directives`: every `#include` line is blank, so that `cpp` reads no
/// file of the host (GHSA-pcc4-rvhr-2pr8). The line numbers stay.
fn strip_includes(src: &[u8]) -> Vec<u8> {
    let blank = |l: &[u8]| {
        let word = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_';
        (l.trim_ascii_start().strip_prefix(b"#"))
            .and_then(|r| r.trim_ascii_start().strip_prefix(b"include"))
            .is_some_and(|r| !r.first().is_some_and(word))
    };
    let lines: Vec<&[u8]> = src
        .split(|&b| b == b'\n')
        .map(|l| if blank(l) { &l[..0] } else { l })
        .collect();
    lines.join(&b'\n')
}

/// D-1030: whether `cpp` could still read a file that `src` names: `%:include`, `#import`,
/// `#include_next`, `#embed`, a comment before the word, a word over two lines, or a bare `\r`
/// before the directive, none of which [`strip_includes`] sees.
fn may_include(src: &[u8]) -> bool {
    // Join the lines that end in a backslash.
    let mut text = Vec::with_capacity(src.len());
    let mut i = 0;
    while i < src.len() {
        if src[i] == b'\\' {
            let mut j = i + 1;
            while matches!(src.get(j), Some(b' ' | b'\t' | 0x0b | 0x0c | 0)) {
                j += 1;
            }
            if matches!(src.get(j), Some(b'\n' | b'\r')) {
                i = j + 1 + usize::from(src[j..].starts_with(b"\r\n"));
                continue;
            }
        }
        text.push(src[i]);
        i += 1;
    }
    // Each place after a `#` is read once, and a search for the end of a comment goes on from the
    // last one, so the whole is linear. A `#` after text (`!#include`, `a = '#'`) is no directive.
    let mut seen = vec![false; text.len() + 1];
    let mut end = 0;
    let mut starts = true;
    (0..text.len()).any(|at| {
        let first = starts;
        match text[at] {
            b'\n' | b'\r' => starts = true,
            b' ' | b'\t' => {}
            b'/' if at > 0 && text[at - 1] == b'*' => starts = true,
            c => starts = !c.is_ascii_graphic(),
        }
        if !first {
            return false;
        }
        let rest = &text[at..];
        let Some(mut rest) = (rest.strip_prefix(b"#"))
            .or_else(|| rest.strip_prefix(b"%:"))
            .or_else(|| rest.strip_prefix(b"??="))
        else {
            return false;
        };
        loop {
            if std::mem::replace(&mut seen[text.len() - rest.len()], true) {
                return false;
            }
            if let [b' ' | b'\t' | 0x0b | 0x0c | 0, tail @ ..] = rest {
                rest = tail;
            } else if rest.starts_with(b"/*") {
                let body = text.len() - rest.len() + 2;
                if end < body {
                    let found = text[body..].windows(2).position(|w| w == b"*/");
                    end = found.map_or(text.len(), |p| body + p);
                }
                rest = text.get(end + 2..).unwrap_or_default();
            } else {
                break;
            }
        }
        [&b"include"[..], b"import", b"embed"]
            .iter()
            .any(|w| rest.starts_with(w))
    })
}

/// `cpp -w -P` of `src` on its stdin, `None` when it fails, gives nothing or takes too long.
fn run_cpp(src: Vec<u8>) -> Option<Vec<u8>> {
    // `cpp` starts a program that does the work: a group of their own ends both, and the limits
    // (2 GB, and the time below) hold also when this process ends first. macOS has no `-v` limit.
    let mut child = Command::new("sh")
        .args([
            "-c",
            "ulimit -t 30; ulimit -v 2000000; exec cpp \"$@\"",
            "sh",
        ])
        // As `gfortran` runs it: else `//`, which joins two strings, starts a comment.
        .arg("-traditional-cpp")
        // One argument: Apple's `cpp` reads a `/dev/null` of its own as the input, and gives nothing.
        .args(["-w", "-P", "-nostdinc", "-I/dev/null"])
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let (mut stdin, stdout) = (child.stdin.take()?, child.stdout.take()?);
    std::thread::spawn(move || stdin.write_all(&src));
    let (send, recv) = mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let read = stdout.take(CPP_MAX + 1).read_to_end(&mut out);
        let _ = send.send(read.map(|_| out));
    });
    let out = recv.recv_timeout(Duration::from_secs(30));
    let out = out.ok().and_then(std::io::Result::ok);
    let out = out.filter(|o| !o.is_empty() && o.len() as u64 <= CPP_MAX);
    if out.is_none() {
        // The shell's own `kill`: std cannot signal a group.
        let group = format!("kill -9 -{}", child.id());
        let _ = (Command::new("sh").args(["-c", &group]))
            .stderr(Stdio::null())
            .status();
        let _ = child.kill();
    }
    let ok = child.wait().is_ok_and(|s| s.success());
    out.filter(|_| ok)
}

/// Upstream `_cpp_preprocess`: without `cpp` the text with its includes blanked.
fn preprocess(src: &[u8]) -> Vec<u8> {
    let safe = strip_includes(src);
    if may_include(&safe) {
        return safe;
    }
    run_cpp(safe.clone()).unwrap_or(safe)
}

fn children<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    let mut out = Vec::new();
    n.children(&mut out);
    out
}

fn child<'t>(n: Node<'t>, kind: &str) -> Option<Node<'t>> {
    children(n).into_iter().find(|c| c.kind() == kind)
}

fn identifiers(n: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    children(n).into_iter().filter(|c| c.kind() == "identifier")
}

struct Ctx<'s> {
    b: Builder,
    src: &'s [u8],
}

impl Ctx<'_> {
    /// Fortran names have no case. `None` for a name with no letter or digit: the `$` of a
    /// continuation line, the missing name of `subroutine (x)`.
    fn name(&self, n: Node<'_>) -> Option<String> {
        let name = to_lower(&node_text(n, self.src));
        (!make_id(&[&name]).is_empty()).then_some(name)
    }

    fn id(&self, name: &str) -> String {
        make_id(&[&self.b.file, name])
    }

    /// The name of a `*_statement` of `n`.
    fn name_of(&self, n: Node<'_>, statement: &str) -> Option<String> {
        children(child(n, statement)?)
            .into_iter()
            .find(|c| matches!(c.kind(), "name" | "identifier"))
            .and_then(|c| self.name(c))
    }

    /// The node of a `use name`: each file has its own, as upstream when two files have one.
    fn used_id(&self, name: &str) -> String {
        salt_id(&make_id(&[name]), &self.b.file)
    }

    /// The node `name` of this file, else a node with no file for [`bind`].
    fn named(&mut self, name: &str) -> String {
        let here = [self.id(name), self.used_id(name)];
        if let Some(id) = here.into_iter().find(|i| self.b.seen.contains(i)) {
            return id;
        }
        let id = make_id(&[name]);
        if self.b.seen.insert(id.clone()) {
            self.b.res.nodes.push(GraphNode {
                id: id.as_str().into(),
                label: name.into(),
                file_type: "code".into(),
                ..GraphNode::default()
            });
        }
        id
    }

    fn edge(&mut self, source: &str, target: &str, relation: &str, context: &str, n: Node<'_>) {
        if source == target {
            return;
        }
        self.b.res.edges.push(Edge {
            source: source.into(),
            target: target.into(),
            relation: rel_of(relation),
            confidence: Confidence::EXTRACTED,
            source_file: self.b.src,
            source_location: line(n),
            context: context_of(context),
            ..Edge::default()
        });
    }

    /// A node `name` that `owner` defines.
    fn define(&mut self, owner: &str, name: &str, label: &str, n: Node<'_>) -> String {
        let id = self.id(name);
        self.b.add_node(&id, label, line(n));
        self.edge(owner, &id, "defines", "", n);
        id
    }

    /// The derived types of the parameters and of the result of a subroutine or function.
    fn signature_refs(&mut self, scope: Node<'_>, id: &str, is_function: bool) {
        let statement = if is_function {
            "function_statement"
        } else {
            "subroutine_statement"
        };
        let Some(stmt) = child(scope, statement) else {
            return;
        };
        let params: HashSet<String> = child(stmt, "parameters")
            .map(|p| identifiers(p).filter_map(|c| self.name(c)).collect())
            .unwrap_or_default();
        // With no `result(..)` the result variable has the name of the function.
        let result = is_function
            .then(|| match child(stmt, "function_result") {
                Some(r) => child(r, "identifier").and_then(|c| self.name(c)),
                None => self.name_of(scope, statement),
            })
            .flatten();
        for decl in children(scope) {
            if decl.kind() != "variable_declaration" {
                continue;
            }
            let Some(ty) = child(decl, "derived_type").and_then(|d| child(d, "type_name")) else {
                continue;
            };
            let Some(ty) = self.name(ty) else {
                continue;
            };
            for var in identifiers(decl) {
                let Some(name) = self.name(var) else {
                    continue;
                };
                let context = if params.contains(&name) {
                    "parameter_type"
                } else if result.as_ref() == Some(&name) {
                    "return_type"
                } else {
                    continue;
                };
                let target = self.named(&ty);
                self.edge(id, &target, "references", context, var);
            }
        }
    }

    /// The calls of one statement of the body of `caller`.
    fn calls(&mut self, body: Node<'_>, caller: &str) {
        walk(Some(body), |n| {
            match n.kind() {
                "subroutine" | "function" | "module" | "program" | "internal_procedures" => {
                    return false;
                }
                // `call name(..)` is a call wherever `name` is defined.
                "subroutine_call" => {
                    if let Some(name) = child(n, "identifier").and_then(|c| self.name(c)) {
                        let target = self.named(&name);
                        self.edge(caller, &target, "calls", "call", n);
                    }
                }
                // `name(..)` is also an array element: only a node of this file.
                "call_expression" => {
                    if let Some(name) = child(n, "identifier").and_then(|c| self.name(c)) {
                        let target = self.id(&name);
                        if self.b.seen.contains(&target) {
                            self.edge(caller, &target, "calls", "call", n);
                        }
                    }
                }
                _ => {}
            }
            true
        });
    }
}

/// In text that does not parse, the scanner of the grammar reads a word to its end at each letter
/// of it, `99999H` to the 99999th character after it at each digit, and `/*` to the next `*/` or
/// the end of the file: 100 KB of one word take 10 seconds (D-1031). True when that is more than
/// 2^30 bytes.
// ponytail: an estimate, as D-992; a scanner in arborist-rs that remembers its ends needs none
fn endless_tokens(src: &[u8]) -> bool {
    let word = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_' || !b.is_ascii();
    let (mut cost, mut at) = (0usize, 0);
    while let Some(start) = src[at..].iter().position(word).map(|p| at + p) {
        let len = src[start..].iter().take_while(|b| word(b)).count();
        at = start + len;
        cost = cost.saturating_add(len.saturating_mul(len) / 2);
    }
    let mut end = src.len();
    for (i, pair) in src.windows(2).enumerate().rev() {
        match pair {
            b"*/" => end = i,
            b"/*" => cost = cost.saturating_add(end - i),
            _ => {}
        }
    }
    let (mut digits, mut count) = (0usize, 0usize);
    let mut i = 0;
    while i < src.len() {
        match src[i] {
            d @ b'0'..=b'9' => {
                digits += 1;
                count = (count.saturating_mul(10)).saturating_add(usize::from(d - b'0'));
            }
            // The digits may go on in the next line, between two `&`.
            b'&' if digits > 0 => {
                let blank = src[i + 1..].iter().take_while(|b| b.is_ascii_whitespace());
                let next = i + 1 + blank.count();
                if src.get(next) == Some(&b'&') {
                    i = next;
                } else {
                    (digits, count) = (0, 0);
                }
            }
            b => {
                if matches!(b, b'h' | b'H') {
                    cost = cost.saturating_add(digits * count.min(src.len() - i));
                }
                (digits, count) = (0, 0);
            }
        }
        i += 1;
    }
    cost > 1 << 30
}

/// `None` when the parse budget stops the parse (see `builder`), or [`endless_tokens`].
pub(crate) fn extract_fortran(rel: &str, src: &[u8]) -> Option<Result> {
    // The suffix of the file itself, also when the project declares it as another language's.
    let src: Cow<'_, [u8]> = if CPP_EXTS.contains(&ext(rel)) {
        preprocess(src).into()
    } else {
        src.into()
    };
    if crate::ts::budget() != 0 && endless_tokens(&src) {
        return None;
    }
    parse_root(&src, arborist_grammars::fortran::language(), |root| {
        let mut c = Ctx {
            b: Builder::new(rel),
            src: &src,
        };
        let file = c.b.file_id.clone();
        // The bodies whose calls are read, after all of the file's nodes are there.
        let mut bodies: Vec<(Node<'_>, String)> = Vec::new();
        // (type or generic, procedure, where): resolved after the walk, as the calls are.
        let mut methods = Vec::new();
        let mut generics = Vec::new();
        let mut stack = vec![(root, file)];
        while let Some((n, scope)) = stack.pop() {
            let mut inner = None;
            match n.kind() {
                "program" | "module" => {
                    let statement = format!("{}_statement", n.kind());
                    let Some(name) = c.name_of(n, &statement) else {
                        continue;
                    };
                    let file = c.b.file_id.clone();
                    let id = c.define(&file, &name, &name, n);
                    if n.kind() == "program" {
                        bodies.push((n, id.clone()));
                    }
                    inner = Some(id);
                }
                "subroutine" | "function" => {
                    let statement = format!("{}_statement", n.kind());
                    let Some(name) = c.name_of(n, &statement) else {
                        continue;
                    };
                    let id = c.define(&scope, &name, &format!("{name}()"), n);
                    bodies.push((n, id.clone()));
                    c.signature_refs(n, &id, n.kind() == "function");
                    inner = Some(id);
                }
                "derived_type_definition" => {
                    let Some(stmt) = child(n, "derived_type_statement") else {
                        continue;
                    };
                    let Some(name) = child(stmt, "type_name").and_then(|t| c.name(t)) else {
                        continue;
                    };
                    let id = c.define(&scope, &name, &name, n);
                    let base = child(stmt, "base_type_specifier")
                        .and_then(|b| child(b, "identifier"))
                        .and_then(|b| c.name(b));
                    if let Some(base) = base {
                        let target = c.named(&base);
                        c.edge(&id, &target, "inherits", "", n);
                    }
                    let procs = child(n, "derived_type_procedures").map(children);
                    for p in procs.into_iter().flatten() {
                        if p.kind() != "procedure_statement" {
                            continue;
                        }
                        // `area => circle_area` is implemented by the second name.
                        let implementation = child(p, "binding")
                            .and_then(|b| child(b, "method_name"))
                            .or_else(|| child(p, "method_name"))
                            .and_then(|m| c.name(m));
                        if let Some(m) = implementation {
                            methods.push((id.clone(), m, p));
                        }
                    }
                    continue;
                }
                "interface" => {
                    let name = child(n, "interface_statement")
                        .and_then(|s| child(s, "name"))
                        .and_then(|m| c.name(m));
                    // A named generic interface is callable; an unnamed one is walked.
                    if let Some(name) = name {
                        let id = c.define(&scope, &name, &format!("{name}()"), n);
                        for p in children(n) {
                            if p.kind() != "procedure_statement" {
                                continue;
                            }
                            for m in children(p) {
                                if m.kind() == "method_name"
                                    && let Some(name) = c.name(m)
                                {
                                    generics.push((id.clone(), name, p));
                                }
                            }
                        }
                        continue;
                    }
                }
                "use_statement" => {
                    let name = children(n)
                        .into_iter()
                        .find(|x| matches!(x.kind(), "module_name" | "name" | "identifier"))
                        .and_then(|x| c.name(x));
                    if let Some(name) = name {
                        let mut id = make_id(&[&name]);
                        // A type or a call of the name came first: one node.
                        if !c.b.seen.contains(&id) {
                            id = c.used_id(&name);
                            c.b.add_node(&id, &name, line(n));
                        }
                        c.edge(&scope, &id, "imports", "use", n);
                    }
                    continue;
                }
                _ => {}
            }
            let scope = inner.unwrap_or(scope);
            stack.extend(children(n).into_iter().rev().map(|k| (k, scope.clone())));
        }
        for (ty, name, at) in methods {
            let target = c.named(&name);
            c.edge(&ty, &target, "method", "type_bound_procedure", at);
        }
        for (generic, name, at) in generics {
            let target = c.named(&name);
            c.edge(&generic, &target, "dispatches_to", "generic_interface", at);
        }
        for (body, id) in bodies {
            for statement in children(body) {
                let header = matches!(
                    statement.kind(),
                    "subroutine_statement"
                        | "function_statement"
                        | "program_statement"
                        | "module_statement"
                );
                if !header {
                    c.calls(statement, &id);
                }
            }
        }
        c.b.res
    })
}

pub(super) fn is_fortran(file: &str) -> bool {
    matches!(
        to_lower(lang_ext(file)).as_str(),
        ".f" | ".f90" | ".f95" | ".f03" | ".f08"
    )
}

/// Upstream `_rewire_unique_stub_nodes` for the names a Fortran file uses and does not define:
/// each binds to the one type, module or program of the corpus with its label, else, unless it is
/// a base type, to the one function.
pub(super) fn bind(
    results: &[Cow<'_, Result>],
    nodes: &mut [Vec<GraphNode>],
    edges: &mut [Vec<Edge>],
) {
    // `foo` and `foo_` are one id: each file binds the name it has.
    let stubs: Vec<(&str, &GraphNode)> = (results.iter())
        .filter(|r| is_fortran(&r.file))
        .flat_map(|r| r.nodes.iter().map(|n| (r.file.as_str(), n)))
        .filter(|(_, n)| n.source_file.is_empty())
        .collect();
    if stubs.is_empty() {
        return;
    }
    let supertypes: HashSet<(&str, &str)> = (edges.iter().flatten())
        .filter(|e| e.relation.as_str() == "inherits")
        .map(|e| (e.source_file.as_str(), e.target.as_str()))
        .collect();
    let key = |label: &str| label_name(trim_space(label));
    // Upstream `_CASE_INSENSITIVE_EXTS`.
    let folds = |file: &str| {
        matches!(
            to_lower(lang_ext(file)).as_str(),
            ".php"
                | ".phtml"
                | ".php3"
                | ".php4"
                | ".php5"
                | ".php7"
                | ".phps"
                | ".sql"
                | ".nim"
                | ".nims"
                | ".nimble"
                | ".cbl"
                | ".cob"
                | ".cobol"
                | ".cpy"
                | ".vb"
        )
    };
    let mut defined: HashSet<&str> = HashSet::new();
    let mut types: HashMap<String, Vec<&str>> = HashMap::new();
    let mut folded: HashMap<String, Vec<&str>> = HashMap::new();
    let mut functions: HashMap<String, Vec<&str>> = HashMap::new();
    for n in nodes.iter().flatten().filter(|n| !n.source_file.is_empty()) {
        defined.insert(n.id.as_str());
        let (label, file) = (trim_space(&n.label), n.source_file.as_str());
        let k = key(label);
        if k.is_empty()
            || n.file_type != "code"
            || label.starts_with('.')
            || crate::langfamily::is_yaml(file)
        {
            continue;
        }
        if label.ends_with(')') {
            if !label.contains('.') {
                functions.entry(k).or_default().push(&n.id);
            }
        } else if !label.contains('.') || to_lower(file).ends_with(".sql") {
            if folds(file) {
                folded.entry(to_lower(&k)).or_default().push(&n.id);
            }
            types.entry(k).or_default().push(&n.id);
        }
    }
    // (file, stub) -> what it is.
    let mut remap: HashMap<(&str, &str), String> = HashMap::new();
    let mut apart: Vec<GraphNode> = Vec::new();
    // The node of `foo` may have the label of a `foo_` that came first.
    let mut other_name: HashSet<(Text, Text)> = HashSet::new();
    for &(file, n) in &stubs {
        let id = n.id.as_str();
        if n.label != id {
            other_name.insert((n.id, n.label));
        }
        let k = key(&n.label);
        let one = |m: &HashMap<String, Vec<&str>>, k: &str| match m.get(k)?.as_slice() {
            [to] => Some((*to).to_string()),
            _ => None,
        };
        let to = one(&types, &k)
            .or_else(|| one(&folded, &to_lower(&k)))
            .or_else(|| one(&functions, &k).filter(|_| !supertypes.contains(&(file, id))));
        if let Some(to) = to {
            remap.insert((file, id), to);
        } else if defined.contains(id) || n.label != id {
            // Another thing has the id: a script `run` for `call run`, or `foo` for `call foo_`.
            let own = salt_id(id, &n.label);
            apart.push(GraphNode {
                id: own.as_str().into(),
                ..n.clone()
            });
            remap.insert((file, id), own);
        }
    }
    if remap.is_empty() {
        return;
    }
    // A stub is never the source of an edge.
    for e in edges.iter_mut().flatten() {
        if let Some(to) = remap.get(&(e.source_file.as_str(), e.target.as_str())) {
            e.target = to.into();
        }
    }
    let bound: HashSet<&str> = remap.keys().map(|&(_, id)| id).collect();
    let used: HashSet<&str> = (edges.iter().flatten())
        .flat_map(|e| [e.source.as_str(), e.target.as_str()])
        .collect();
    for part in nodes.iter_mut() {
        part.retain_mut(|n| {
            if n.source_file.is_empty() && other_name.contains(&(n.id, n.label)) {
                n.label = n.id.as_str().into();
            }
            let id = n.id.as_str();
            !(n.source_file.is_empty() && bound.contains(id) && !used.contains(id))
        });
    }
    if let Some(part) = nodes.last_mut() {
        apart.sort_by_key(|n| n.id);
        apart.dedup_by(|a, b| a.id == b.id);
        part.extend(apart);
    }
}
