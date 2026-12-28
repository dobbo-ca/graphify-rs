//! Port of upstream `extractors/commonlisp.py` (0.9.133): the packages, classes, functions,
//! methods, macros, other `def..` forms, docstrings, imports and same-file calls of a `.lisp`,
//! `.cl`, `.lsp` or `.asd` file. [`bind`] is the part of upstream `_rewire_unique_stub_nodes`
//! that binds an imported package or a superclass to its definition in another file.
//!
//! No node is a `Def`. Ids are `make_id`, which folds case as the Lisp reader does.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use arborist::Node;
use gostd::strings::{to_lower, trim_space};

use super::builder::{Builder, line, node_text, parse_root, walk};
use super::extract::Result;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Node as GraphNode, Relation, rel as rel_of};

/// Standard definers of data: the label is the bare name, and no body is read for calls.
const DATA_DEFINERS: &[&str] = &[
    "defstruct",
    "deftype",
    "define-condition",
    "defvar",
    "defparameter",
    "defconstant",
    "define-symbol-macro",
];

/// Data definers whose second argument is a value: a string there is no docstring.
const VALUE_DEFINERS: &[&str] = &["defvar", "defparameter", "defconstant"];

const MACRO_DEFINERS: &[&str] = &[
    "define-modify-macro",
    "define-compiler-macro",
    "define-setf-expander",
    "defsetf",
];

/// Symbols that start with `def` and define nothing.
const NOT_DEFINERS: &[&str] = &[
    "default",
    "default-value",
    "defaults",
    "define",
    "defer",
    "deferred",
    "deflate",
    "deftest",
];

/// Special forms and standard macros that are no call.
#[rustfmt::skip]
const SPECIAL_FORMS: &[&str] = &[
    "let", "let*", "flet", "labels", "macrolet",
    "if", "when", "unless", "cond", "case", "ecase", "typecase", "etypecase",
    "progn", "prog1", "prog2", "block", "return-from", "tagbody", "go",
    "lambda", "function", "funcall", "apply",
    "setf", "setq", "psetf", "psetq", "incf", "decf", "push", "pop",
    "loop", "do", "do*", "dolist", "dotimes", "map", "mapcar", "mapc",
    "format", "print", "princ", "prin1", "write", "terpri",
    "and", "or", "not", "null",
    "values", "multiple-value-bind", "multiple-value-setq",
    "declare", "the", "locally", "eval-when",
    "quote", "backquote",
    "error", "signal", "warn", "assert", "check-type",
    "handler-case", "handler-bind", "restart-case", "ignore-errors",
    "unwind-protect", "catch", "throw",
    "with-open-file", "with-output-to-string", "with-input-from-string",
    "with-slots", "with-accessors",
    "defvar", "defparameter", "defconstant",
    "in-package", "require", "provide", "use-package",
    "t", "nil",
];

/// The name as an id part: the operator characters `make_id` drops get words, so `upi=`, `upi<`
/// and `upi>` stay apart.
fn id_part(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        out.push_str(match c {
            '=' => "_eq",
            '<' => "_lt",
            '>' => "_gt",
            '?' => "_p",
            '!' => "_bang",
            '+' => "_plus",
            '*' => "_star",
            '/' => "_slash",
            '%' => "_pct",
            '&' => "_amp",
            _ => {
                out.push(c);
                continue;
            }
        });
    }
    out
}

/// The children but the parentheses. The tokens of `#.(f)` count: that list is no parameter list.
fn parts<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    let mut out = Vec::new();
    n.children(&mut out);
    out.retain(|c| !matches!(c.kind(), "(" | ")"));
    out
}

fn first_sym(n: Node<'_>, src: &[u8]) -> Option<String> {
    let sym = parts(n).into_iter().find(|c| c.kind() == "sym_lit")?;
    Some(node_text(sym, src).into_owned())
}

/// The name of a `:keyword` or `#:symbol`.
fn keyword(n: Node<'_>, src: &[u8]) -> String {
    let t = node_text(n, src);
    t.trim_start_matches(':')
        .trim_start_matches(['#', ':'])
        .to_string()
}

fn unquoted(n: Node<'_>, src: &[u8]) -> String {
    node_text(n, src).trim_matches('"').to_string()
}

/// Whether a list that starts with the lowercased symbol `first` defines its second element.
fn is_definer(first: &str) -> bool {
    DATA_DEFINERS.contains(&first)
        || MACRO_DEFINERS.contains(&first)
        || (first.starts_with("def") && !NOT_DEFINERS.contains(&first))
}

/// Calls `f` on each list that upstream reads as a form: the lists of the file, and those inside
/// a list or reader conditional for which `f` was false.
fn forms<'t>(root: Node<'t>, mut f: impl FnMut(Node<'t>) -> bool) {
    walk(Some(root), |n| match n.kind() {
        "list_lit" => !f(n),
        "include_reader_macro" => true,
        _ => n.start_byte() == root.start_byte() && n.kind() == root.kind(),
    });
}

struct Ctx<'s, 't> {
    b: Builder,
    src: &'s [u8],
    package: Option<String>,
    /// The classes of the file, so a superclass written above its `defclass` is no stub.
    classes: HashSet<String>,
    /// The bodies to read for calls, with their caller.
    bodies: Vec<(String, Vec<Node<'t>>)>,
}

impl<'t> Ctx<'_, 't> {
    fn text(&self, n: Node<'_>) -> String {
        node_text(n, self.src).into_owned()
    }

    /// The id of the symbol `name` of this file.
    fn id(&self, name: &str) -> String {
        let id = make_id(&[&self.b.stem, &id_part(name)]);
        // D-1060: a name of punctuation only does not take the file's id.
        if id == self.b.file_id {
            let bytes: String = name.bytes().map(|b| format!("{b:02x}")).collect();
            return make_id(&[&self.b.stem, "blank", &bytes]);
        }
        id
    }

    fn edge(&mut self, source: &str, target: &str, relation: &'static str, n: Node<'_>) {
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
    }

    /// A node with no file for an imported package or a superclass of another file.
    fn stub(&mut self, name: &str) -> String {
        let id = make_id(&[&id_part(name)]);
        if !id.is_empty() && self.b.seen.insert(id.clone()) {
            self.b.res.nodes.push(GraphNode {
                id: (&id).into(),
                label: name.into(),
                file_type: "code".into(),
                ..GraphNode::default()
            });
        }
        id
    }

    /// The package of the file that the current `in-package` names, else the file.
    fn parent(&self) -> String {
        if let Some(package) = &self.package {
            let id = self.id(package);
            if self.b.seen.contains(&id) {
                return id;
            }
        }
        self.b.file_id.clone()
    }

    /// Adds the node and its edge from [`Ctx::parent`].
    fn define(&mut self, name: &str, label: &str, relation: &'static str, n: Node<'_>) -> String {
        let id = self.id(name);
        self.b.add_node(&id, label, line(n));
        let parent = self.parent();
        self.edge(&parent, &id, relation, n);
        id
    }

    fn docstring(&mut self, form: &[Node<'_>], owner: &str) {
        let Some(&s) = form.iter().find(|c| c.kind() == "str_lit") else {
            return;
        };
        let text = unquoted(s, self.src);
        if text.is_empty() {
            return;
        }
        let id = make_id(&[owner, "rationale"]);
        if self.b.seen.insert(id.clone()) {
            let label: String = crate::security::redact_secrets(&text)
                .chars()
                .take(120)
                .collect();
            self.b.res.nodes.push(GraphNode {
                id: (&id).into(),
                label: label.into(),
                file_type: "rationale".into(),
                source_file: (&self.b.file).into(),
                source_location: line(s).to_string().into(),
                ..GraphNode::default()
            });
        }
        self.edge(&id, owner, "rationale_for", s);
    }

    fn defpackage(&mut self, form: Node<'t>) {
        let children = parts(form);
        let name = children.iter().find_map(|&c| match c.kind() {
            "kwd_lit" => Some(keyword(c, self.src)),
            "sym_lit" => Some(self.text(c)).filter(|t| t != "defpackage"),
            _ => None,
        });
        let Some(name) = name.filter(|n| !n.is_empty()) else {
            return;
        };
        let id = self.id(&name);
        self.b.add_node(&id, &name, line(form));
        let file_id = self.b.file_id.clone();
        self.edge(&file_id, &id, "contains", form);
        self.package = Some(name);
        for &clause in children.iter().filter(|c| c.kind() == "list_lit") {
            if first_sym(clause, self.src).is_some() {
                continue;
            }
            let clause_parts = parts(clause);
            let is_use = |c: &&Node<'_>| c.kind() == "kwd_lit" && keyword(**c, self.src) == "use";
            let Some(head) = clause_parts.iter().find(is_use).map(|c| c.start_byte()) else {
                continue;
            };
            for &used in &clause_parts {
                if used.kind() != "kwd_lit" || used.start_byte() == head {
                    continue;
                }
                let used = keyword(used, self.src);
                if used != "use" {
                    let target = self.stub(&used);
                    self.edge(&id, &target, "imports", clause);
                }
            }
        }
    }

    fn defclass(&mut self, form: Node<'t>) {
        let children = parts(form);
        let Some(name) = children.iter().filter(|c| c.kind() == "sym_lit").nth(1) else {
            return;
        };
        let name = self.text(*name);
        let id = self.define(&name, &name, "contains", form);
        let Some(&supers) = children.iter().find(|c| c.kind() == "list_lit") else {
            return;
        };
        for sup in parts(supers) {
            if sup.kind() != "sym_lit" {
                continue;
            }
            let sup = self.text(sup);
            let local = self.id(&sup);
            let target = if self.b.seen.contains(&local) || self.classes.contains(&sup) {
                local
            } else {
                self.stub(&sup)
            };
            self.edge(&id, &target, "inherits", supers);
        }
    }

    /// A `defun`, `defmethod`, `defgeneric` or `defmacro`.
    fn defun(&mut self, form: Node<'t>) {
        let children = parts(form);
        let Some(&header) = children.iter().find(|c| c.kind() == "defun_header") else {
            return;
        };
        let header = parts(header);
        let mut keyword = "defun";
        for k in header.iter().filter(|c| c.kind() == "defun_keyword") {
            let mut tokens = Vec::new();
            k.children(&mut tokens);
            let kinds = tokens.iter().map(|t| t.kind());
            let mut known =
                kinds.filter(|t| matches!(*t, "defun" | "defmethod" | "defgeneric" | "defmacro"));
            keyword = known.next().unwrap_or(keyword);
        }
        let Some(name) = header.iter().find(|c| c.kind() == "sym_lit") else {
            return;
        };
        let name = self.text(*name);
        let (label, relation) = match keyword {
            "defmethod" => (format!(".{name}()"), "method"),
            "defmacro" => (format!("{name} (macro)"), "contains"),
            "defgeneric" => (format!("{name} (generic)"), "contains"),
            _ => (format!("{name}()"), "contains"),
        };
        let id = self.define(&name, &label, relation, form);

        // `(defmethod name ((param class) ..) ..)`: the classes it specializes on.
        if keyword == "defmethod"
            && let Some(&params) = header.iter().find(|c| c.kind() == "list_lit")
        {
            for param in parts(params) {
                if param.kind() != "list_lit" {
                    continue;
                }
                let class = parts(param)
                    .into_iter()
                    .filter(|c| c.kind() == "sym_lit")
                    .nth(1);
                if let Some(class) = class {
                    let target = self.id(&self.text(class));
                    self.edge(&id, &target, "specializes", param);
                }
            }
        }
        self.docstring(&children, &id);
        let body = (children.into_iter())
            .filter(|c| !matches!(c.kind(), "defun_header" | "str_lit"))
            .collect();
        self.bodies.push((id, body));
    }

    /// `(definer name ..)`: a standard definer or a macro whose name starts with `def`.
    fn def_form(&mut self, form: Node<'t>, definer: &str) {
        let children = parts(form);
        let src = self.src;
        let is_definer =
            |c: &Node<'_>| c.kind() == "sym_lit" && to_lower(&node_text(*c, src)) == definer;
        let name = (children.iter().skip_while(|c| !is_definer(c)).skip(1))
            .find(|c| matches!(c.kind(), "sym_lit" | "list_lit"));
        // `(defstruct (foo :conc-name ..) ..)`
        let name = match name {
            Some(&c) if c.kind() == "list_lit" => first_sym(c, self.src),
            Some(&c) => Some(self.text(c)),
            None => None,
        };
        let Some(name) = name else {
            return;
        };
        let data = DATA_DEFINERS.contains(&definer);
        let label = if data {
            name.clone()
        } else if MACRO_DEFINERS.contains(&definer) || definer.contains("macro") {
            format!("{name} (macro)")
        } else {
            format!("{name}()")
        };
        let id = self.define(&name, &label, "contains", form);
        if !VALUE_DEFINERS.contains(&definer) {
            self.docstring(&children, &id);
        }
        if data {
            return;
        }
        // The body follows the definer, the name, the parameters and the docstring.
        let mut i = usize::from(children.first().is_some_and(is_definer));
        for kinds in [&["sym_lit", "list_lit"][..], &["list_lit"], &["str_lit"]] {
            i += usize::from(children.get(i).is_some_and(|c| kinds.contains(&c.kind())));
        }
        self.bodies.push((id, children[i..].to_vec()));
    }

    /// True when `form` is a definition or a package directive, which is then not read further.
    fn form(&mut self, form: Node<'t>) -> bool {
        let children = parts(form);
        if let Some(&defun) = children.iter().find(|c| c.kind() == "defun") {
            self.defun(defun);
            return true;
        }
        let Some(first) = first_sym(form, self.src) else {
            return false;
        };
        match to_lower(&first).as_str() {
            "defpackage" => self.defpackage(form),
            "in-package" => {
                let name = children.iter().find_map(|&c| match c.kind() {
                    "kwd_lit" => Some(keyword(c, self.src)),
                    "sym_lit" => Some(self.text(c)).filter(|t| t != "in-package"),
                    _ => None,
                });
                if name.is_some() {
                    self.package = name;
                }
            }
            "defclass" => self.defclass(form),
            "require" | "ql:quickload" => {
                let module = children
                    .iter()
                    .find(|c| matches!(c.kind(), "kwd_lit" | "str_lit"));
                if let Some(&m) = module {
                    let name = if m.kind() == "kwd_lit" {
                        keyword(m, self.src)
                    } else {
                        unquoted(m, self.src)
                    };
                    if !name.is_empty() {
                        let target = self.stub(&name);
                        let file_id = self.b.file_id.clone();
                        self.edge(&file_id, &target, "imports", form);
                    }
                }
            }
            definer if is_definer(definer) => self.def_form(form, definer),
            _ => return false,
        }
        true
    }

    /// The calls from each body to the symbols of the file.
    fn calls(&mut self) {
        let mut symbols: HashMap<String, String> = HashMap::new();
        for n in &self.b.res.nodes {
            let label = n.label.replace(" (macro)", "").replace(" (generic)", "");
            let name = label.trim_matches(['(', ')']).trim_start_matches('.');
            symbols.insert(to_lower(name), n.id.to_string());
        }
        let mut seen = HashSet::new();
        for (caller, body) in std::mem::take(&mut self.bodies) {
            for node in body {
                walk(Some(node), |n| {
                    if n.kind() == "list_lit"
                        && let Some(callee) = first_sym(n, self.src)
                    {
                        let callee = to_lower(&callee);
                        if !SPECIAL_FORMS.contains(&callee.as_str())
                            && let Some(target) = symbols.get(&callee)
                            && *target != caller
                            && seen.insert((caller.clone(), target.clone()))
                        {
                            self.edge(&caller, target, "calls", n);
                        }
                    }
                    n.kind() != "defun"
                });
            }
        }
    }
}

/// A list that [`slow_to_parse`] counts the slow atoms of.
#[derive(Clone, Copy, PartialEq)]
enum List {
    /// `(loop ..)`: its strings, characters and `with` clauses.
    Loop,
    /// `(defun ..)` before its parameters: its strings and keywords.
    Def,
    /// `#C(..)`: all its atoms.
    Complex,
    Other,
}

/// True when the parse would take more than about 2^30 steps (D-1063). It is quadratic in the
/// `loop` forms of a file and in the atoms of [`List`], both few in real code, in the colons with
/// no name after them, and in the `#|` or `#{` that nothing closes.
// ponytail: an estimate of the shapes known to be slow; a limit on the work in arborist-rs needs none
fn slow_to_parse(src: &[u8]) -> bool {
    let in_name = |b: &u8| !b.is_ascii_whitespace() && !b"()\";'`,\\#".contains(b);
    let (mut cost, mut loops, mut colons) = (0u64, 0u64, 0u64);
    let mut open: Vec<(List, u64)> = Vec::new();
    let mut i = 0;
    while let Some((&first, after)) = src.get(i..).and_then(<[u8]>::split_first) {
        i += 1;
        let (kind, atoms) = open.last().copied().unwrap_or((List::Other, 0));
        let mut slow = u64::from(kind == List::Complex);
        match first {
            b';' => {
                i += after.iter().take_while(|b| **b != b'\n').count();
                continue;
            }
            b'#' if matches!(after.first(), Some(b'|' | b'{')) => {
                let (start, end): (&[u8], &[u8]) = match after[0] {
                    b'|' => (b"#|", b"|#"),
                    _ => (b"{", b"}"),
                };
                let Some(n) = after.windows(end.len()).position(|w| w == end) else {
                    let starts = src[i - 1..].windows(start.len()).filter(|w| *w == start);
                    cost += (starts.count() * after.len() / 8) as u64;
                    break;
                };
                i += n + end.len();
                continue;
            }
            b'#' if after.starts_with(b"C(") || after.starts_with(b"c(") => {
                open.push((List::Complex, 1));
                i += 2;
                continue;
            }
            b'(' => {
                if let Some(list) = open.last_mut().filter(|l| l.0 == List::Def) {
                    list.0 = List::Other;
                }
                let head = after.trim_ascii_start();
                let n = head.iter().take_while(|b| in_name(b)).count();
                let kind = match &head[..n] {
                    b"loop" | b"cl:loop" => List::Loop,
                    b"defun" | b"defmacro" | b"defmethod" | b"defgeneric" => List::Def,
                    _ => List::Other,
                };
                loops += u64::from(kind == List::Loop);
                open.push((kind, 0));
                continue;
            }
            b')' => {
                open.pop();
                cost += atoms * atoms;
                continue;
            }
            b'"' => {
                while src.get(i).is_some_and(|b| *b != b'"') {
                    i += 1 + usize::from(src[i] == b'\\');
                }
                i += 1;
                slow |= u64::from(kind != List::Other);
            }
            b'#' if after.first() == Some(&b'\\') => {
                i += 2;
                slow |= u64::from(kind == List::Loop);
            }
            b'\\' => i += 1,
            b if !in_name(&b) && b != b'#' => continue,
            _ => {
                let n = after.iter().take_while(|b| in_name(b)).count();
                let name = &src[i - 1..i + n];
                i += n;
                let tail = name.iter().rev().take_while(|b| **b == b':').count() as u64;
                let inner = name.iter().filter(|b| **b == b':').count() as u64 - tail;
                colons += u64::from(tail > 0);
                cost += tail * tail / 128 + inner * inner / 16;
                slow |= u64::from(kind == List::Def && first == b':');
                slow += 2 * u64::from(kind == List::Loop && name == b"with");
            }
        }
        if let Some(list) = open.last_mut() {
            list.1 += slow;
        }
    }
    let left: u64 = open.iter().map(|l| l.1).sum();
    cost + left * left + colons * colons / 4 + 12 * loops * loops > 1 << 30
}

/// `None` when the parse budget stops the parse (see `builder`), or [`slow_to_parse`].
pub(crate) fn extract_commonlisp(rel: &str, src: &[u8]) -> Option<Result> {
    if crate::ts::budget() != 0 && slow_to_parse(src) {
        return None;
    }
    parse_root(src, arborist_grammars::commonlisp::language(), |root| {
        let mut c = Ctx {
            b: Builder::new(rel),
            src,
            package: None,
            classes: HashSet::new(),
            bodies: Vec::new(),
        };
        forms(root, |form| {
            let first = first_sym(form, src).map(|s| to_lower(&s));
            let first = first.as_deref().unwrap_or("");
            if first == "defclass" {
                let name = parts(form)
                    .into_iter()
                    .filter(|c| c.kind() == "sym_lit")
                    .nth(1);
                c.classes.extend(name.map(|n| c.text(n)));
                return true;
            }
            matches!(
                first,
                "defpackage" | "in-package" | "require" | "ql:quickload"
            ) || is_definer(first)
        });
        forms(root, |form| c.form(form));
        c.calls();
        let mut res = c.b.res;
        // A method can specialize on a class that no node of the file is.
        res.edges
            .retain(|e| e.relation == Relation::IMPORTS || c.b.seen.contains(e.target.as_str()));
        res
    })
}

/// Upstream's label key: the ASCII letters, digits and underscores.
fn label_key(label: &str) -> String {
    label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect()
}

/// An imported package or a superclass that one Common Lisp definition of its name has is that
/// definition: a type (package, class, struct), else, unless its file inherits from it, a
/// function. Each file binds by its own spelling, as two files share the stub of `Foo` and `foo`.
/// D-1061: only a Common Lisp definition.
pub(crate) fn bind(
    results: &[Cow<'_, Result>],
    nodes: &mut [Vec<GraphNode>],
    edges: &mut [Vec<Edge>],
) {
    let is_lisp = |f: &str| crate::langfamily::of(f) == "commonlisp";
    let lisp = || results.iter().filter(|r| is_lisp(&r.file));
    // (file, id) -> the label there
    let stubs: HashMap<(&str, &str), &str> = lisp()
        .flat_map(|r| r.nodes.iter().map(|n| (r.file.as_str(), n)))
        .filter(|(_, n)| n.source_file.is_empty())
        .map(|(f, n)| ((f, n.id.as_str()), n.label.as_str()))
        .collect();
    if stubs.is_empty() {
        return;
    }
    let mut defined: HashSet<&str> = HashSet::new();
    let mut types: HashMap<String, HashSet<&str>> = HashMap::new();
    let mut functions: HashMap<String, HashSet<&str>> = HashMap::new();
    for n in nodes.iter().flatten().filter(|n| !n.source_file.is_empty()) {
        defined.insert(&n.id);
        let label = trim_space(&n.label);
        if !is_lisp(&n.source_file) || n.file_type != "code" || label.starts_with('.') {
            continue;
        }
        let into = match (label.ends_with(')'), label.contains('.')) {
            (false, false) => &mut types,
            (true, false) => &mut functions,
            _ => continue,
        };
        into.entry(label_key(label)).or_default().insert(&n.id);
    }
    let supers: HashSet<(&str, &str)> = lisp()
        .flat_map(|r| r.edges.iter().map(|e| (r.file.as_str(), e)))
        .filter(|(_, e)| e.relation == Relation::INHERITS)
        .map(|(f, e)| (f, e.target.as_str()))
        .collect();
    let one = |m: &HashMap<String, HashSet<&str>>, key: &str| {
        let ids = m.get(key).filter(|ids| ids.len() == 1)?;
        ids.iter().next().map(|id| (*id).to_string())
    };
    let remap: HashMap<(&str, &str), String> = (stubs.iter())
        .filter(|((_, id), _)| !defined.contains(id))
        .filter_map(|(at, label)| {
            let key = label_key(label);
            if key.is_empty() {
                return None;
            }
            let function = || one(&functions, &key).filter(|_| !supers.contains(at));
            Some((*at, one(&types, &key).or_else(function)?))
        })
        .collect();
    if remap.is_empty() {
        return;
    }
    let mut left: HashSet<&str> = remap.keys().map(|(_, id)| *id).collect();
    for e in edges.iter_mut().flatten() {
        if let Some(to) = remap.get(&(e.source_file.as_str(), e.target.as_str())) {
            e.target = to.into();
        } else {
            left.remove(e.target.as_str());
        }
    }
    for part in nodes {
        part.retain(|n| !(n.source_file.is_empty() && left.contains(n.id.as_str())));
    }
}
