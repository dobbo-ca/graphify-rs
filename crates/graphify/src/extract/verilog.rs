//! Port of `verilog.go`. Filled by graphify-rs-ihc.41.

use crate::fasthash::{HashMap, HashSet};
use std::sync::{LazyLock, OnceLock};

use arborist::Node;
use gostd::regexp::Regexp;
use gostd::strings::trim_space;

use super::builder::{Builder, line, node_text, parse_root, walk, walk_kinds};
use super::extract::{Def, Result};
use crate::model::{Confidence, Edge, Relation, line as model_line, rel};

/// Go `verilogCallKinds`, set by `register_kinds`.
static VERILOG_CALL_KINDS: OnceLock<u32> = OnceLock::new();

/// Go `extractVerilog` pulls modules/programs/interfaces/packages (as types), classes
/// (+ methods), top-level functions/tasks, `include` directives (as imports), and
/// call edges out of a Verilog / SystemVerilog file. The grammar exposes no field
/// names, so names are read from the first identifier descendant of each
/// declaration; calls are recorded by the called name and resolved by Resolve.
/// `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_verilog(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, arborist_grammars::verilog::language(), |root| {
        let mut b = Builder::new(rel);

        b.verilog_items(root, src);
        b.verilog_instances(root, src);
        // D-200: classes are read from the text, as upstream does.
        b.sv_classes(&crate::detect::go_lossy(src));
        // #933: the calls of an out-of-class body whose class is not in the file have no caller.
        let ids: HashSet<&str> = b.res.nodes.iter().map(|n| n.id.as_str()).collect();
        let text = &b.res.call_text;
        (b.res.calls).retain(|c| ids.contains(text[c.caller_id as usize].as_str()));
        b.res
    })
}

impl Builder {
    /// Go `verilogItems` handles each item directly under n (a source_file, a package
    /// body, or a wrapper node), unwrapping package/item wrappers so the declarations
    /// they hold still surface.
    fn verilog_items(&mut self, n: Node<'_>, src: &[u8]) {
        for i in 0..n.child_count() {
            let Some(c) = n.child(i) else { continue };
            match c.kind() {
                "module_declaration" | "program_declaration" | "interface_declaration" => {
                    self.verilog_module(c, src)
                }
                "package_declaration" => self.verilog_package(c, src),
                "function_declaration" | "task_declaration" => self.verilog_subroutine(c, src),
                "include_compiler_directive" => self.verilog_include(c, src),
                // Top-level functions/tasks/classes are wrapped in this node.
                "package_or_generate_item_declaration" | "package_export_declaration" => {
                    self.verilog_items(c, src)
                }
                // #933: a module the grammar cannot parse is an ERROR node with its items in it. Its
                // tasks and functions are the file's, as upstream's, but no call from another file
                // names them.
                "ERROR" => self.verilog_items(c, src),
                "module_or_generate_item" => {
                    let file_id = self.file_id.clone();
                    self.verilog_module_subs(c, &file_id, "", src);
                }
                _ => {}
            }
        }
    }

    /// Go `verilogModule` records a module/program/interface as a type definition. Its
    /// name is the first simple_identifier in its header. Nested functions/tasks and
    /// call sites inside the body are recorded under the module.
    fn verilog_module(&mut self, n: Node<'_>, src: &[u8]) {
        let name = header_name(n, src);
        if name.is_empty() {
            return;
        }
        let id = self.id(&[&name]);
        self.def(&id, &name, &name, line(n));
        // #340: upstream `verilog.py:313` writes `defines` for a module; it has no node for an
        // interface or program, so those keep `def`'s `contains`.
        if n.kind() == "module_declaration"
            && let Some(e) = self.res.edges.last_mut()
        {
            e.relation = rel("defines");
        }
        self.verilog_module_subs(n, &id, &name, src);
        self.verilog_calls(Some(n), &id, src);
    }

    /// D-201: a module instantiates the module type of each `module_instantiation` or
    /// `checker_instantiation` in its body (upstream `extractors/verilog.py:351-386`): an edge to
    /// the module of this file that bears the name, else a reference the resolver binds to the one
    /// module of the corpus or leaves as a stub.
    fn verilog_instances(&mut self, root: Node<'_>, src: &[u8]) {
        let mut locals = HashSet::default();
        walk(Some(root), |c| {
            if c.kind() == "module_declaration" {
                locals.insert(header_name(c, src));
            }
            true
        });
        let mut stack = vec![(root, String::new())];
        while let Some((n, module)) = stack.pop() {
            let mut module = module;
            match n.kind() {
                "class_declaration" | "interface_class_declaration" => continue,
                "module_declaration" => {
                    let name = header_name(n, src);
                    if !name.is_empty() {
                        module = self.id(&[&name]);
                    }
                }
                // #933: `do_it();` in a statement, a call that the grammar reads as an instance
                // without a name.
                "checker_instantiation"
                    if child_of_kind(n, "name_of_instance")
                        .is_some_and(|i| trim_space(&node_text(i, src)).is_empty()) => {}
                "module_instantiation" | "checker_instantiation" if !module.is_empty() => {
                    let ty = match n.child_by_field_name("module_type") {
                        Some(t) => trim_space(&node_text(t, src)).to_string(),
                        None => first_simple_ident(Some(n), src),
                    };
                    if !ty.is_empty() && locals.contains(&ty) {
                        self.res.edges.push(Edge {
                            source: (&module).into(),
                            target: self.id(&[&ty]).into(),
                            relation: rel("instantiates"),
                            confidence: Confidence::EXTRACTED,
                            source_file: self.src,
                            source_location: line(n),
                            ..Edge::default()
                        });
                    } else {
                        self.ref_(&module, &ty, "instantiates", false, line(n));
                        // upstream's stub has the bare id of the name, one node for every file
                        if let Some(t) = self.res.type_refs.last_mut() {
                            t.bare = true;
                        }
                    }
                }
                // D-227: `import pkg::*;` imports from the package, from the module or the file
                // (upstream `extractors/verilog.py:341-351`). The resolver binds the name to the
                // package of the corpus or leaves a stub.
                "package_import_declaration" => {
                    let from = if module.is_empty() {
                        self.file_id.clone()
                    } else {
                        module.clone()
                    };
                    for i in 0..n.named_child_count() {
                        if let Some(item) = n.named_child(i)
                            && item.kind() == "package_import_item"
                        {
                            let text = node_text(item, src);
                            let pkg = trim_space(text.split("::").next().unwrap_or_default());
                            self.ref_(&from, pkg, "imports_from", false, line(n));
                        }
                    }
                    continue;
                }
                _ => {}
            }
            for i in (0..n.child_count()).rev() {
                if let Some(c) = n.child(i) {
                    stack.push((c, module.clone()));
                }
            }
        }
    }

    /// D-200: a function (`name()`) or task (`name`) declared in a module is a node with a
    /// `contains` edge from the module (upstream `extractors/verilog.py:307-333`); classes are
    /// skipped, the text pass reads them.
    fn verilog_module_subs(&mut self, n: Node<'_>, mod_id: &str, mod_name: &str, src: &[u8]) {
        let mut subs = Vec::new();
        walk(Some(n), |c| match c.kind() {
            "class_declaration" | "interface_class_declaration" => false,
            "function_declaration" | "task_declaration" => {
                subs.push(c);
                true
            }
            _ => true,
        });
        for c in subs {
            if method_body(c, src).is_some() {
                continue;
            }
            let name = subroutine_name(c, src);
            if name.is_empty() {
                continue;
            }
            let id = self.id(&[mod_name, &name]);
            self.add_node(&id, &sub_label(c, &name), line(c));
            self.res.edges.push(Edge {
                source: mod_id.into(),
                target: id.into(),
                relation: Relation::CONTAINS,
                confidence: Confidence::EXTRACTED,
                source_file: self.src,
                source_location: line(c),
                ..Edge::default()
            });
        }
    }

    /// Go `verilogPackage` records a package as a type definition (its name is the first
    /// package_identifier) and descends into its items so packaged functions, tasks
    /// and classes surface.
    fn verilog_package(&mut self, n: Node<'_>, src: &[u8]) {
        let name = first_ident_in(n, "package_identifier", src);
        if name.is_empty() {
            return;
        }
        let id = self.id(&[&name]);
        self.def(&id, &name, &name, line(n));
        self.verilog_items(n, src);
    }

    /// Go `verilogSubroutine` records a top-level function/task as a definition and its
    /// internal call sites.
    fn verilog_subroutine(&mut self, n: Node<'_>, src: &[u8]) {
        // #933: the class pass makes the node of the method.
        if let Some((class, method)) = method_body(n, src) {
            if !method.is_empty() {
                let id = self.id(&[&self.id(&[&class]), &method]);
                self.verilog_calls(Some(n), &id, src);
            }
            return;
        }
        let name = subroutine_name(n, src);
        if name.is_empty() {
            return;
        }
        let id = self.id(&[&name]);
        self.def(&id, &name, &sub_label(n, &name), line(n));
        if let Some(d) = self.res.defs.last_mut() {
            d.func = true;
        }
        self.verilog_calls(Some(n), &id, src);
    }

    /// Go `verilogInclude` records the path of an `include "x.svh"` directive as an
    /// import. The quotes are stripped so the spec is a plain path (an external
    /// dependency, since it is not a relative ./ path).
    fn verilog_include(&mut self, n: Node<'_>, src: &[u8]) {
        for i in 0..n.child_count() {
            let Some(c) = n.child(i) else { continue };
            if c.kind() == "double_quoted_string" {
                let spec = node_text(c, src).trim_matches('"').to_string();
                self.imp(&spec, line(n));
                return;
            }
        }
    }

    /// Go `verilogCalls` walks a declaration body and records each user call site. Direct
    /// task/function calls (`f(...)`) come from tf_call; method calls (`x.f(...)`)
    /// come from method_call. System tasks (`$display`) are skipped as builtins.
    fn verilog_calls(&mut self, body: Option<Node<'_>>, caller_id: &str, src: &[u8]) {
        if body.is_none() {
            return;
        }
        walk_kinds(
            body,
            *VERILOG_CALL_KINDS.get().expect("register_kinds"),
            |c| {
                match c.kind() {
                    "tf_call" => {
                        let name = first_child_ident(c, src);
                        if !name.is_empty() && name != "new" {
                            self.call(caller_id, &name, line(c));
                        }
                    }
                    "method_call" => {
                        if let Some(mb) = child_of_kind(c, "method_call_body")
                            && let Some(mi) = child_of_kind(mb, "method_identifier")
                        {
                            let name = first_simple_ident(Some(mi), src);
                            if name != "new" {
                                self.call(caller_id, &name, line(c));
                            }
                        }
                    }
                    _ => {}
                }
                true
            },
        );
    }
}

/// A function is labelled `name()`, a task `name` (upstream `extractors/verilog.py:312`, `:323`).
fn sub_label(n: Node<'_>, name: &str) -> String {
    if n.kind() == "task_declaration" {
        name.to_string()
    } else {
        format!("{name}()")
    }
}

/// Go `headerName` returns the first simple_identifier inside the *_header child of a
/// module/program/interface declaration (its declared name).
fn header_name(n: Node<'_>, src: &[u8]) -> String {
    for i in 0..n.child_count() {
        let Some(c) = n.child(i) else { continue };
        if c.kind().ends_with("_header") {
            return first_simple_ident(Some(c), src);
        }
    }
    String::new()
}

/// Go `subroutineName` returns the declared name of a function/task by digging into
/// its *_identifier node (function_identifier / task_identifier), skipping any
/// leading return-type identifier.
fn subroutine_name(n: Node<'_>, src: &[u8]) -> String {
    let mut name = String::new();
    walk(Some(n), |c| {
        if !name.is_empty() {
            return false;
        }
        if c.kind() == "function_identifier" || c.kind() == "task_identifier" {
            name = first_simple_ident(Some(c), src);
            return false;
        }
        true
    });
    name
}

/// #933: the class and the method of an out-of-class body, `function int Base::size();`. The
/// grammar takes the class for the name and leaves `::size` in an ERROR node.
fn method_body(n: Node<'_>, src: &[u8]) -> Option<(String, String)> {
    let body = (0..n.child_count())
        .filter_map(|i| n.child(i))
        .find(|c| c.kind().ends_with("_body_declaration"))?;
    let kids: Vec<_> = (0..body.child_count())
        .filter_map(|i| body.child(i))
        .collect();
    let at = kids
        .iter()
        .position(|c| matches!(c.kind(), "function_identifier" | "task_identifier"))?;
    let rest = kids.get(at + 1).filter(|c| c.kind() == "ERROR")?;
    let sep = child_of_kind(*rest, "::")?;
    let mut method = String::new();
    for c in (0..rest.child_count()).filter_map(|i| rest.child(i)) {
        if c.start_byte() > sep.start_byte() && method.is_empty() {
            method = first_simple_ident(Some(c), src);
        }
    }
    Some((first_simple_ident(Some(kids[at]), src), method))
}

/// Go `firstIdentIn` returns the simple_identifier text of the first descendant of n
/// whose kind is wrapperKind (e.g. package_identifier, class_identifier).
fn first_ident_in(n: Node<'_>, wrapper_kind: &str, src: &[u8]) -> String {
    let mut name = String::new();
    walk(Some(n), |c| {
        if !name.is_empty() {
            return false;
        }
        if c.kind() == wrapper_kind {
            name = first_simple_ident(Some(c), src);
            return false;
        }
        true
    });
    name
}

/// Go `firstSimpleIdent` returns the text of the first simple_identifier at or below n.
fn first_simple_ident(n: Option<Node<'_>>, src: &[u8]) -> String {
    if n.is_none() {
        return String::new();
    }
    let mut name = String::new();
    walk(n, |c| {
        if !name.is_empty() {
            return false;
        }
        if c.kind() == "simple_identifier" {
            name = node_text(c, src).into_owned();
            return false;
        }
        true
    });
    name
}

/// Go `firstChildIdent` returns the text of the first direct simple_identifier child
/// of n (the callee name of a tf_call, before its argument list).
fn first_child_ident(n: Node<'_>, src: &[u8]) -> String {
    for i in 0..n.child_count() {
        let Some(c) = n.child(i) else { continue };
        if c.kind() == "simple_identifier" {
            return node_text(c, src).into_owned();
        }
    }
    String::new()
}

/// Go `childOfKind` returns the first direct child of n with the given kind, or None.
fn child_of_kind<'t>(n: Node<'t>, kind: &str) -> Option<Node<'t>> {
    for i in 0..n.child_count() {
        if let Some(c) = n.child(i)
            && c.kind() == kind
        {
            return Some(c);
        }
    }
    None
}

const PARENS_INNER: &str = r"(?:[^()]|\([^()]*\))*";

static CLASS_RE: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::must_compile(r"(?s)\b(?:(interface)\s+)?class\s+(\w+)([^;{]*)\s*;(.*?)\bendclass\b")
});
static FUNC_RE: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::must_compile(&format!(
        r"(?m)\bfunction\s+(?:([A-Za-z_]\w*(?:\s*#\s*\({PARENS_INNER}\))?)\s+)?(\w+)\s*\(({PARENS_INNER})\)\s*;"
    ))
});
static TASK_RE: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::must_compile(&format!(r"(?m)\btask\s+(\w+)\s*\(({PARENS_INNER})\)\s*;"))
});
static PARAM_RE: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::must_compile(&format!(
        r"^\s*(?:input|output|inout|ref|const\s+ref)?\s*([A-Za-z_]\w*(?:\s*#\s*\({PARENS_INNER}\))?)\s+\w+"
    ))
});
static FIELD_RE: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::must_compile(
        r"(?m)^\s*(?:(?:rand|randc|local|protected|static|const|automatic|var)\s+)*([A-Za-z_]\w*(?:\s*#\s*\([^;]+?\))?)\s+\w+\s*;",
    )
});
static HASH_ARGS_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(&format!(r"#\s*\(({PARENS_INNER})\)")));
static BLOCK_COMMENT_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"(?s)/\*.*?\*/"));
static LINE_COMMENT_RE: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r"//.*"));
static FUNC_BODY_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"(?s)\bfunction\b.*?\bendfunction\b"));
static TASK_BODY_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"(?s)\btask\b.*?\bendtask\b"));
static EXTENDS_RE: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r"\bextends\s+(\w+)"));
static IMPLEMENTS_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"\bimplements\s+([^;{]+)"));
static TYPE_PARAM_RE: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r"\btype\s+(\w+)"));
static HEAD_RE: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r"^([A-Za-z_]\w*)"));

/// Upstream `_SV_BUILTIN_TYPES` and `_SV_NON_TYPE_WORDS`.
const NOT_TYPES: &[&str] = &[
    "bit",
    "logic",
    "reg",
    "wire",
    "int",
    "integer",
    "shortint",
    "longint",
    "byte",
    "time",
    "real",
    "shortreal",
    "void",
    "string",
    "type",
    "event",
    "mailbox",
    "semaphore",
    "process",
    "chandle",
    "return",
    "if",
    "else",
    "for",
    "foreach",
    "while",
    "case",
    "begin",
    "end",
    "function",
    "task",
    "class",
    "endclass",
    "endfunction",
    "endtask",
];

/// Upstream `_sv_split_type_list`: the top-level comma-separated items, trimmed, none empty.
fn split_type_list(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0usize, 0);
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(trim_space(&text[start..i]));
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(trim_space(&text[start..]));
    parts.retain(|p| !p.is_empty());
    parts
}

/// Upstream `_sv_collect_type_refs`: the type name and each `#(...)` argument, as (name, generic).
fn collect_type_refs(type_text: &str, generic: bool, skip: &[String]) -> Vec<(String, bool)> {
    let mut refs = Vec::new();
    let text = trim_space(type_text);
    if let Some(Some(m)) = HEAD_RE
        .find_string_submatch(text)
        .map(|v| v.get(1).copied().flatten())
        && !NOT_TYPES.contains(&m)
        && !skip.iter().any(|s| s == m)
    {
        refs.push((m.to_string(), generic));
    }
    if let Some(Some(args)) = HASH_ARGS_RE
        .find_string_submatch(text)
        .map(|v| v.get(1).copied().flatten())
    {
        for a in split_type_list(args) {
            refs.extend(collect_type_refs(a, true, skip));
        }
    }
    refs
}

/// The edge-writing state of the text pass: upstream's `label_to_nid`.
struct Sv<'a> {
    b: &'a mut Builder,
    labels: HashMap<String, String>,
    /// The (source, target) pairs that have an `inherits` or `implements` edge.
    supers: HashSet<(String, String)>,
}

impl Sv<'_> {
    fn add_node(&mut self, id: &str, label: &str, ln: i64) {
        self.b.add_node(id, label, model_line(ln));
        self.labels.insert(label.to_string(), id.to_string());
    }

    /// Records a class or method as a `Def` as origin/main did, so a unique `new` or method name
    /// keeps binding where it did and a lone Rust `new` does not become unique (D-200); `func`
    /// marks a bare-labelled method, which a markdown span gates as a `name()` label is.
    fn def(&mut self, id: &str, name: &str, func: bool) {
        self.b.res.defs.push(Def {
            id: id.into(),
            name: name.into(),
            file: (&self.b.file).into(),
            func,
            ..Def::default()
        });
    }

    fn edge(&mut self, src: &str, tgt: &str, relation: Relation, ln: i64) {
        self.b.res.edges.push(Edge {
            source: src.into(),
            target: tgt.into(),
            relation,
            confidence: Confidence::EXTRACTED,
            source_file: self.b.src,
            source_location: model_line(ln),
            ..Edge::default()
        });
    }

    /// Upstream `add_edge`: the edge to the node labelled `label`, made first if none is.
    fn edge_to(&mut self, src: &str, label: &str, relation: Relation, ln: i64) {
        let tgt = match self.labels.get(label) {
            Some(t) => t.clone(),
            None => {
                let t = self.b.id(&[label]);
                self.add_node(&t, label, ln);
                t
            }
        };
        // Upstream's undirected graph merges a `references` edge into an `inherits` or
        // `implements` edge between the same two nodes, so it never shows.
        if relation == Relation::INHERITS || relation == Relation::IMPLEMENTS {
            self.supers.insert((src.to_string(), tgt.clone()));
        } else if relation == Relation::REFERENCES
            && self.supers.contains(&(src.to_string(), tgt.clone()))
        {
            return;
        }
        self.edge(src, &tgt, relation, ln);
    }

    /// `references` edges to the types of `ty`; `ctx` says where it is written.
    fn refs(&mut self, src: &str, ty: &str, ctx: &'static str, skip: &[String], ln: i64) {
        for (name, generic) in collect_type_refs(ty, false, skip) {
            let before = self.b.res.edges.len();
            self.edge_to(src, &name, Relation::REFERENCES, ln);
            let Some(new) = self.b.res.edges.get(before) else {
                continue;
            };
            let (target, context) = (new.target, if generic { "generic_arg" } else { ctx });
            // the pair takes the last context, as upstream overwrites it
            let own = self.b.res.edges.iter_mut().rev();
            for e in own.take_while(|e| e.source == src) {
                if e.target == target {
                    e.context = context;
                }
            }
        }
    }

    fn params(&mut self, src: &str, params: &str, skip: &[String], ln: i64) {
        for p in split_type_list(params) {
            if let Some(m) = PARAM_RE.find_string_submatch(p)
                && let Some(Some(ty)) = m.get(1)
            {
                self.refs(src, ty, "parameter_type", skip, ln);
            }
        }
    }
}

impl Builder {
    /// D-200: upstream `_augment_systemverilog_semantics` (`extractors/verilog.py:115-239`). Every
    /// `class` (and `interface class`) of the comment-stripped text is a node with a `defines`
    /// edge from the file, an `inherits` edge for `extends`, `implements` edges, `references`
    /// edges for the types of its fields, and for each `function` and `task` a plain-labelled
    /// node with a `method` edge from the class and `references` edges for its types. Lines
    /// are counted in the raw text at the offset found in the stripped text, as upstream does.
    fn sv_classes(&mut self, raw: &str) {
        let text = BLOCK_COMMENT_RE.replace_all_string(raw, "");
        let text = LINE_COMMENT_RE.replace_all_string(&text, "");
        let labels = self
            .res
            .nodes
            .iter()
            .map(|n| (n.label.to_string(), n.id.to_string()))
            .collect();
        let file_id = self.file_id.clone();
        let mut sv = Sv {
            b: self,
            labels,
            supers: HashSet::default(),
        };
        let nl = |s: &str| s.bytes().filter(|&c| c == b'\n').count() as i64;
        // Matches come in order, so the char offset and raw line count advance incrementally.
        let (mut t_byte, mut t_chars, mut r_byte, mut r_chars, mut r_lines) = (0, 0, 0, 0, 0);
        for m in CLASS_RE.find_all_submatch_index(text.as_bytes(), -1) {
            let g = |i: usize| m[i].map_or("", |(a, z)| &text[a..z]);
            let (name, header, body) = (g(2), g(3), g(4));
            let start = m[0].map_or(0, |x| x.0);
            t_chars += text[t_byte..start].chars().count();
            t_byte = start;
            let r_end = raw[r_byte..]
                .char_indices()
                .nth(t_chars - r_chars)
                .map_or(raw.len(), |(i, _)| r_byte + i);
            r_lines += nl(&raw[r_byte..r_end]);
            r_chars += raw[r_byte..r_end].chars().count();
            r_byte = r_end;
            let ln = 1 + r_lines;
            let type_params: Vec<String> = TYPE_PARAM_RE
                .find_all_string_submatch(header, -1)
                .iter()
                .filter_map(|v| v[1].map(str::to_string))
                .collect();
            let class_id = sv.b.id(&[name]);
            sv.add_node(&class_id, name, ln);
            sv.edge(&file_id, &class_id, rel("defines"), ln);
            // The class is a `Def` as on origin/main: a bare span naming one of its methods
            // needs the class cited (D-158 owner evidence).
            sv.def(&class_id, name, false);
            if let Some(v) = EXTENDS_RE.find_string_submatch(header) {
                sv.edge_to(&class_id, v[1].unwrap_or(""), Relation::INHERITS, ln);
            }
            if let Some(v) = IMPLEMENTS_RE.find_string_submatch(header) {
                for i in split_type_list(v[1].unwrap_or("")) {
                    let n = trim_space(i.split('#').next().unwrap_or(""));
                    sv.edge_to(&class_id, n, Relation::IMPLEMENTS, ln);
                }
            }
            // A method's locals must not leak into the field scan.
            let blank = |s: &str| "\n".repeat(nl(s) as usize);
            let no_fns = FUNC_BODY_RE.replace_all_string_func(body, blank);
            let no_methods = TASK_BODY_RE.replace_all_string_func(&no_fns, blank);
            for f in FIELD_RE.find_all_submatch_index(no_methods.as_bytes(), -1) {
                let Some((a, z)) = f[1] else { continue };
                let fl = ln + nl(&no_methods[..a]);
                sv.refs(&class_id, &no_methods[a..z], "field", &type_params, fl);
            }
            for f in FUNC_RE.find_all_submatch_index(body.as_bytes(), -1) {
                let g = |i: usize| f[i].map_or("", |(a, z)| &body[a..z]);
                let fl = ln + nl(&body[..f[0].map_or(0, |x| x.0)]);
                let id = sv.b.id(&[&class_id, g(2)]);
                sv.add_node(&id, g(2), fl);
                sv.edge(&class_id, &id, Relation::METHOD, fl);
                sv.def(&id, g(2), true);
                sv.refs(&id, g(1), "return_type", &type_params, fl);
                sv.params(&id, g(3), &type_params, fl);
            }
            for t in TASK_RE.find_all_submatch_index(body.as_bytes(), -1) {
                let g = |i: usize| t[i].map_or("", |(a, z)| &body[a..z]);
                let tl = ln + nl(&body[..t[0].map_or(0, |x| x.0)]);
                let id = sv.b.id(&[&class_id, g(1)]);
                sv.add_node(&id, g(1), tl);
                sv.edge(&class_id, &id, Relation::METHOD, tl);
                sv.def(&id, g(1), true);
                sv.params(&id, g(2), &type_params, tl);
            }
        }
    }
}

/// Names this language's kinds in Go's init order and stores its masks (see `kinds`).
pub(super) fn register_kinds() {
    let mask = arborist_grammars::verilog::language().kind_mask(&["tf_call", "method_call"]);
    let _ = VERILOG_CALL_KINDS.set(mask);
}

#[cfg(test)]
#[path = "tests/verilog.rs"]
mod verilog_tests;
