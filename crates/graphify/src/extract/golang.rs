//! Port of `golang.go`. Filled by graphify-rs-ihc.24.

use crate::fasthash::{HashMap, HashSet};
use std::ops::Range;
use std::sync::{LazyLock, OnceLock};

use arborist::Node;

use super::builder::{
    Builder, base_type_name, bind_type, line, node_text, parse_root, recv_text, walk, walk_kinds,
};
use super::extract::{Def, INDIRECT_RECV, Result};
use super::lua::first_named;
use crate::model::{Confidence, Edge, Loc, Relation, rel};

/// Go `goTypeKinds`, set by `register_kinds`.
static GO_TYPE_KINDS: OnceLock<u32> = OnceLock::new();
/// Go `goCallKinds`, set by `register_kinds`.
static GO_CALL_KINDS: OnceLock<u32> = OnceLock::new();

/// Marks a receiver that is a field of the caller's receiver type: the marker, the field name,
/// the marker and the receiver text as written.
pub(crate) const GO_FIELD_RECV: char = '\x01';

/// #932: marks a receiver that is a package imported by another name than its own; the import path
/// follows.
pub(crate) const GO_PKG_RECV: &str = "\x00gp:";

/// Ends the `go_typed` entry of a receiver whose name or type name the function may declare anew.
pub(crate) const GO_UNSURE: char = '\x01';

/// #867: after `INDIRECT_RECV`, marks a method value stored in a composite literal, not passed.
pub(crate) const GO_STORED_RECV: char = '\x03';

/// #867: begins a type that is the first result of the function that follows: `()newT`, or
/// `()import/path.NewT`. Ends the name of a function in [`Result::go_vars`].
pub(crate) const GO_CALLED: &str = "()";

/// Go `goPredeclared` holds the predeclared types, which are no corpus symbols.
static GO_PREDECLARED: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    super::python::set(&[
        "bool",
        "byte",
        "complex64",
        "complex128",
        "error",
        "float32",
        "float64",
        "int",
        "int8",
        "int16",
        "int32",
        "int64",
        "rune",
        "string",
        "uint",
        "uint8",
        "uint16",
        "uint32",
        "uint64",
        "uintptr",
        "any",
        "comparable",
    ])
});

/// Go `extractGo` pulls functions, methods, type declarations, imports, and call
/// edges out of a .go file. `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_go(rel: &str, src: &[u8]) -> Option<Result> {
    // D-263: the grammar has no type parameters on a method and reads one as no declaration.
    let lists = go_method_type_params(src);
    if !lists.is_empty() {
        let mut blanked = src.to_vec();
        for (_, list, _) in &lists {
            for c in blanked[list.clone()].iter_mut().filter(|c| **c != b'\n') {
                *c = b' ';
            }
        }
        let early = parse_root(src, arborist_grammars::golang::language(), |root| {
            let mut kids = Vec::new();
            root.children(&mut kids);
            kids.iter().map(|n| (n.start_byte(), n.kind())).collect()
        })?;
        let tparams = lists.into_iter().map(|(at, _, names)| (at, names));
        if let Some(res) = go_file(rel, src, &blanked, &tparams.collect(), &early) {
            return Some(res);
        }
    }
    go_file(rel, src, src, &HashMap::default(), &HashSet::default())
}

/// The end of the comment or literal that starts at the byte i, else i + 1.
fn go_skip(s: &[u8], i: usize) -> usize {
    let find = |from: usize, end: &[u8]| {
        let rest = s.get(from..).unwrap_or_default();
        let at = rest.windows(end.len()).position(|w| w == end);
        at.map_or(s.len(), |k| from + k)
    };
    match (s[i], s.get(i + 1)) {
        (b'/', Some(b'/')) => find(i + 2, b"\n"),
        (b'/', Some(b'*')) => (find(i + 2, b"*/") + 2).min(s.len()),
        (b'`', _) => (find(i + 1, b"`") + 1).min(s.len()),
        (q @ (b'"' | b'\''), _) => {
            let mut j = i + 1;
            while j < s.len() && s[j] != q && s[j] != b'\n' {
                j += if s[j] == b'\\' { 2 } else { 1 };
            }
            (j + 1).min(s.len())
        }
        _ => i + 1,
    }
}

/// The first byte from i on that is in no white space or comment.
fn go_code(s: &[u8], mut i: usize) -> usize {
    while i < s.len() {
        let end = go_skip(s, i);
        if !s[i].is_ascii_whitespace() && (s[i] != b'/' || end == i + 1) {
            break;
        }
        i = end;
    }
    i
}

/// The end of the bracketed list that opens with the byte open at i.
fn go_list_end(s: &[u8], i: usize, open: u8) -> Option<usize> {
    if s.get(i) != Some(&open) {
        return None;
    }
    let (mut depth, mut j) = (0, i);
    while j < s.len() {
        match s[j] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            _ => {}
        }
        j = go_skip(s, j);
        if depth == 0 {
            return Some(j);
        }
    }
    None
}

/// D-263: each `func (b B) M[U any](` declared in src: the byte of its `func`, the bytes of the
/// type parameter list and the names it declares. A list the grammar cannot read is left out.
fn go_method_type_params(src: &[u8]) -> Vec<(u32, Range<usize>, HashSet<String>)> {
    let word = |i: usize| {
        let c = src.get(i).copied().unwrap_or(0);
        c == b'_' || c.is_ascii_alphanumeric() || c >= 0x80
    };
    let list_of = |i: usize| -> Option<Range<usize>> {
        let mut j = go_code(src, go_list_end(src, go_code(src, i + 4), b'(')?);
        let name = j;
        while word(j) {
            j += 1;
        }
        let open = go_code(src, j);
        let end = go_list_end(src, open, b'[')?;
        (j > name && src.get(go_code(src, end)) == Some(&b'(')).then_some(open..end)
    };
    let mut out = Vec::new();
    // A declaration starts at the first token of a line or after a `;`, outside every bracket.
    let (mut i, mut depth, mut start) = (0, 0, true);
    while i < src.len() {
        match src[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            _ => {}
        }
        if start
            && depth == 0
            && src[i..].starts_with(b"func")
            && !word(i + 4)
            && let Some(list) = list_of(i)
        {
            let text = [b"package p\nfunc f", &src[list.clone()], b"() {}\n"].concat();
            let names = parse_root(&text, arborist_grammars::golang::language(), |root| {
                let f = (0..root.child_count())
                    .filter_map(|k| root.child(k))
                    .find(|c| c.kind() == "function_declaration")
                    .filter(|_| !root.has_error())?;
                let params = f.child_by_field_name("type_parameters")?;
                Some(go_type_params(Some(params), "identifier", &text))
            });
            if let Some(Some(names)) = names {
                out.push((i as u32, list, names));
            }
        }
        let next = go_skip(src, i);
        let comment = src[i] == b'/' && next > i + 1;
        start = match src[i] {
            b'\n' | b';' => true,
            c => start && (comment || c.is_ascii_whitespace()),
        };
        i = next;
    }
    out
}

/// The facts of the file src, from the tree of `text`: src with the type parameter lists of its
/// methods blanked. `tparams` has the names in each, by the byte the method starts at, and
/// `early` the start and kind of each declaration read with nothing blanked. `None` also when the
/// blanked text has a syntax error: recovery could then lose what src gives.
fn go_file(
    rel: &str,
    src: &[u8],
    text: &[u8],
    tparams: &HashMap<u32, HashSet<String>>,
    early: &HashSet<(u32, &str)>,
) -> Option<Result> {
    parse_root(text, arborist_grammars::golang::language(), |root| {
        let generic =
            |n: Node<'_>| n.kind() == "method_declaration" && tparams.contains_key(&n.start_byte());
        // One pass: `child(i)` starts from the first child on each call.
        let mut kids = Vec::new();
        root.children(&mut kids);
        if !tparams.is_empty()
            && (root.has_error() || kids.iter().filter(|n| generic(**n)).count() != tparams.len())
        {
            return None;
        }
        let mut b = Builder::new(rel);
        b.go_method_tparams.clone_from(tparams);

        let mut rets: HashMap<String, String> = HashMap::default();
        let mut local_types: HashSet<String> = HashSet::default();
        // Go `b.goPkgs`: per-file state, kept here rather than on `Builder`.
        let pkgs = go_pkg_paths(&kids, src);
        // D-263: first what the file has with nothing blanked, then what comes back, which so takes
        // no id and no type of a local from it.
        for late in [false, true] {
            if late {
                if tparams.is_empty() {
                    break;
                }
                b.go_late = true;
                b.claim_members();
                b.res.go_early = b.res.go_lens();
            }
            let pass = || {
                kids.iter().copied().filter(|n| {
                    late != (tparams.is_empty() || early.contains(&(n.start_byte(), n.kind())))
                })
            };
            // Single named return type of each function in this file.
            for n in pass() {
                if n.kind() == "function_declaration" {
                    let name = field_text(n, "name", src);
                    if n.child_by_field_name("type_parameters").is_some() {
                        b.go_generic.insert(name.clone());
                    }
                    let made = go_first_result(n, src, &pkgs);
                    if !made.is_empty() {
                        b.res.go_vars.push(format!("{name}{GO_CALLED} {made}"));
                    }
                    rets.insert(name, go_type_qual(n.child_by_field_name("result"), src));
                }
            }

            // The types this file declares: an iota block of one has its enum members.
            for d in pass() {
                if d.kind() == "type_declaration" {
                    walk(Some(d), |c| {
                        if c.kind() == "type_spec" {
                            local_types.insert(field_text(c, "name", src));
                            return false;
                        }
                        true
                    });
                }
            }

            for n in pass() {
                match n.kind() {
                    "function_declaration" => b.go_func(n, src, &rets, &pkgs),
                    "method_declaration" if generic(n) => {}
                    "method_declaration" => b.go_method(n, src, &rets, &pkgs),
                    "type_declaration" => b.go_types(n, src, &pkgs),
                    "import_declaration" => b.go_imports(n, src),
                    "package_clause" => {
                        b.res.go_pkg = (0..n.named_child_count())
                            .filter_map(|k| n.named_child(k))
                            .find(|c| c.kind() == "package_identifier")
                            .map(|c| node_text(c, src).into_owned())
                            .unwrap_or_default();
                    }
                    _ => {}
                }
            }
            // Value nodes come after every function, method and type of the file, so that they
            // step aside for a node that owns their id.
            for n in pass() {
                if n.kind() == "const_declaration" || n.kind() == "var_declaration" {
                    b.go_values(n, src, &pkgs, &local_types);
                }
            }
            // D-136: the initialiser of a package-level var runs at package init, with no
            // enclosing function: its calls and types are the file's.
            for n in pass() {
                if n.kind() == "var_declaration" {
                    b.go_var_init(n, src, &rets, &pkgs);
                }
            }
            // Member nodes come after every function, method and type of the file, so that
            // they step aside for a node that owns their id.
            for n in pass() {
                if n.kind() == "type_declaration" {
                    b.go_struct_members(n, src);
                    b.go_iface_members(n, src, &pkgs);
                }
            }
        }
        // D-263: last, so that none takes the id of a node the file has without them.
        for &n in &kids {
            if generic(n) {
                b.go_method(n, src, &rets, &pkgs);
            }
        }
        Some(b.res)
    })
    .flatten()
}

impl Builder {
    /// Go `goFunc`.
    fn go_func(
        &mut self,
        n: Node<'_>,
        src: &[u8],
        rets: &HashMap<String, String>,
        pkgs: &HashMap<String, String>,
    ) {
        let name = field_text(n, "name", src);
        if name.is_empty() {
            return;
        }
        let id = self.id(&[&name]);
        self.def(&id, &name, &format!("{name}()"), line(n));
        let skip = go_type_params(n.child_by_field_name("type_parameters"), "identifier", src);
        self.go_signature(&id, n, &skip, src, pkgs);
        self.go_calls(n, &id, "", src, rets);
    }

    /// Go `goMethod`.
    fn go_method(
        &mut self,
        n: Node<'_>,
        src: &[u8],
        rets: &HashMap<String, String>,
        pkgs: &HashMap<String, String>,
    ) {
        let name = field_text(n, "name", src);
        if name.is_empty() {
            return;
        }
        let recv = go_receiver_type(n, src);
        let tparams = self.go_method_tparams.get(&n.start_byte()).cloned();
        let id = if tparams.is_none() {
            self.id(&[&recv, &name])
        } else {
            let plain = self.plain_id(&[&recv, &name]);
            match self.member_id(plain, "method").filter(|_| !recv.is_empty()) {
                Some(id) => id,
                None => return,
            }
        };
        let label = if recv.is_empty() {
            format!("{name}()")
        } else {
            format!("{recv}.{name}()")
        };
        // Register under the bare method name so `x.Method()` call sites resolve.
        if recv.is_empty() {
            self.def(&id, &name, &label, line(n));
        } else {
            // D-177: the type owns the method (`method`, no file `contains`), as upstream
            // go.py:697-704. The type may be declared in a sibling file: resolution then moves
            // the edge to that node.
            self.add_node(&id, &label, line(n));
            self.res.edges.push(Edge {
                // plain, not claimed: a receiver spelling must not take an id from a function
                source: self.plain_id(&[&recv]).into(),
                target: (&id).into(),
                relation: Relation::METHOD,
                confidence: Confidence::EXTRACTED,
                source_file: self.src,
                source_location: line(n),
                ..Edge::default()
            });
            if tparams.is_some() {
                self.res.go_generics.push(format!("{id} {recv} {name}"));
            } else {
                self.res.defs.push(Def {
                    id: (&id).into(),
                    name: name.into(),
                    file: (&self.file).into(),
                    owner: recv.into(),
                    ..Def::default()
                });
            }
        }
        let self_name = match n.child_by_field_name("receiver").and_then(first_named) {
            Some(p) => field_text(p, "name", src),
            None => String::new(),
        };
        // `func (g *Gen[T]) M()`: T is the receiver's type parameter.
        let mut skip = go_receiver_type_params(n, src);
        skip.extend(tparams.unwrap_or_default());
        self.go_signature(&id, n, &skip, src, pkgs);
        self.go_calls(n, &id, &self_name, src, rets);
    }

    /// Go `goTypes`.
    fn go_types(&mut self, n: Node<'_>, src: &[u8], pkgs: &HashMap<String, String>) {
        for i in 0..n.child_count() {
            let Some(c) = n.child(i) else { continue };
            if c.kind() == "type_alias" {
                // D-124: `type A = B` defines A. A same-name qualified re-export
                // (`type Builder = strings.Builder`) keeps resolving to the other package, and
                // the right-hand side is not walked.
                let name = field_text(c, "name", src);
                let reexport = c.child_by_field_name("type").is_some_and(|t| {
                    let t = if t.kind() == "generic_type" {
                        t.child_by_field_name("type").unwrap_or(t)
                    } else {
                        t
                    };
                    t.kind() == "qualified_type" && field_text(t, "name", src) == name
                });
                if !name.is_empty() && !reexport {
                    let id = self.id(&[&name]);
                    self.def(&id, &name, &name, line(c));
                }
                continue;
            }
            if c.kind() != "type_spec" {
                continue;
            }
            let name = field_text(c, "name", src);
            if name.is_empty() {
                continue;
            }
            let id = self.id(&[&name]);
            self.def(&id, &name, &name, line(c));
            self.res.go_fields.push(format!("{name} = "));
            let skip = go_type_params(c.child_by_field_name("type_parameters"), "identifier", src);
            let Some(t) = c.child_by_field_name("type") else {
                continue;
            };
            match t.kind() {
                "struct_type" => {
                    walk(first_named(t), |f| {
                        if f.kind() != "field_declaration" {
                            return f.kind() == "field_declaration_list";
                        }
                        // An unnamed field embeds its type (D-237) and references that
                        // type's arguments.
                        if f.child_by_field_name("name").is_some() {
                            let mut ft = go_field_type(f.child_by_field_name("type"), src, pkgs);
                            if skip.contains(ft.as_str()) {
                                ft.clear();
                            }
                            for k in 0..f.named_child_count() {
                                if let Some(fi) = f.named_child(k)
                                    && fi.kind() == "field_identifier"
                                {
                                    self.res
                                        .go_fields
                                        .push(format!("{name} {} {ft}", node_text(fi, src)));
                                }
                            }
                            self.go_refs(
                                &id,
                                f.child_by_field_name("type"),
                                &skip,
                                src,
                                line(f),
                                pkgs,
                            );
                        } else {
                            let ft = f.child_by_field_name("type");
                            self.go_embedded(&name, ft, src, pkgs);
                            self.go_embed(&id, ft, &skip, src, line(f), pkgs);
                            self.go_type_args(&id, f, &skip, src, pkgs);
                        }
                        false
                    });
                }
                "interface_type" => {
                    // `~int | Early` and `~Early` are type sets; a lone type embeds.
                    for j in 0..t.named_child_count() {
                        let Some(e) = t.named_child(j) else { continue };
                        if e.kind() != "type_elem" {
                            continue;
                        }
                        if e.named_child_count() > 1
                            || e.named_child(0).is_some_and(|c| c.kind() == "negated_type")
                        {
                            let before = self.res.type_refs.len();
                            self.go_refs(&id, Some(e), &skip, src, line(e), pkgs);
                            for r in &mut self.res.type_refs[before..] {
                                r.context = "type_constraint".into();
                            }
                        } else {
                            self.go_embedded(&name, e.named_child(0), src, pkgs);
                            self.go_embed(&id, e.named_child(0), &skip, src, line(e), pkgs);
                            self.go_type_args(&id, e, &skip, src, pkgs);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// A node for each name a package-level `const` or `var` declares, contained by the file,
    /// with a `references` edge to its declared type. No `Def`: no call binds to one.
    fn go_values(
        &mut self,
        n: Node<'_>,
        src: &[u8],
        pkgs: &HashMap<String, String>,
        types: &HashSet<String>,
    ) {
        let no_skip = HashSet::default();
        // The type of a const block's running `iota` sequence; a spec with no type and no
        // value repeats the one before it. An enum member is a const of such a type. Only a
        // type named by a bare identifier starts a sequence: `time.Duration` is not a type
        // of this package.
        let (mut seq_type, mut seq_iota) = (String::new(), false);
        walk(Some(n), |s| {
            let is_const = s.kind() == "const_spec";
            if !is_const && s.kind() != "var_spec" {
                return true;
            }
            let typ = s.child_by_field_name("type");
            let val = s.child_by_field_name("value");
            if is_const {
                if let Some(t) = typ {
                    seq_type = if t.kind() == "type_identifier" {
                        node_text(t, src).into_owned()
                    } else {
                        String::new()
                    };
                    // The enum is the node at the type's id, when that node is the type: a
                    // function that differs only by case may own the id.
                    seq_iota = val.is_some_and(|v| mentions_iota(v, src))
                        && types.contains(&seq_type)
                        && self
                            .res
                            .nodes
                            .iter()
                            .any(|x| x.label == seq_type && x.id == self.id(&[&seq_type]));
                } else if val.is_some() {
                    seq_type.clear();
                    seq_iota = false;
                }
            }
            if !is_const {
                for (name, t, _) in go_spec_types(s, src, pkgs) {
                    self.res.go_vars.push(format!("{name} {t}"));
                }
            }
            for k in 0..s.named_child_count() {
                let Some(v) = s.named_child(k) else { continue };
                if v.kind() != "identifier" {
                    continue;
                }
                let name = node_text(v, src).into_owned();
                if name == "_" {
                    continue;
                }
                // A function `maxGridBits` for a const `MaxGridBits` (casefolded ids), a type or
                // an earlier value owns the id first; then the value steps aside.
                let kind = if is_const { "const" } else { "var" };
                let Some(id) = self.member_id(self.plain_id(&[&name]), kind) else {
                    continue;
                };
                self.add_node(&id, &name, line(v));
                self.res.rust_only.push(id.clone());
                self.contains(&id, line(v));
                self.go_refs(&id, typ, &no_skip, src, line(s), pkgs);
                if is_const && seq_iota {
                    self.res.edges.push(Edge {
                        source: self.id(&[&seq_type]).into(),
                        target: id.into(),
                        relation: Relation::CASE_OF,
                        confidence: Confidence::EXTRACTED,
                        source_file: self.src,
                        source_location: line(v),
                        ..Edge::default()
                    });
                }
            }
            false
        });
    }

    /// D-136 (upstream #4867, #4932): the calls of a package-level `var` declaration, closure
    /// bodies included, are calls of the file, and the file references the types its
    /// declared types, composite literals and `new`/`make` arguments name. A closure body is
    /// function code: its types are left alone.
    fn go_var_init(
        &mut self,
        n: Node<'_>,
        src: &[u8],
        rets: &HashMap<String, String>,
        pkgs: &HashMap<String, String>,
    ) {
        let file_id = self.file_id.clone();
        self.go_calls(n, &file_id, "", src, rets);
        let before = self.res.type_refs.len();
        let no_skip = HashSet::default();
        walk(Some(n), |c| {
            match c.kind() {
                "func_literal" => return false,
                "var_spec" | "composite_literal" => {
                    self.go_refs(
                        &file_id,
                        c.child_by_field_name("type"),
                        &no_skip,
                        src,
                        line(c),
                        pkgs,
                    );
                }
                "argument_list" | "special_argument_list" => {
                    for k in 0..c.named_child_count() {
                        if let Some(a) = c.named_child(k)
                            && (a.kind().ends_with("_type") || a.kind() == "type_identifier")
                        {
                            self.go_refs(&file_id, Some(a), &no_skip, src, line(c), pkgs);
                        }
                    }
                }
                _ => {}
            }
            true
        });
        for r in &mut self.res.type_refs[before..] {
            r.context = "variable_type".into();
        }
    }

    /// The field nodes of each struct type declared under the `type_declaration` n.
    fn go_struct_members(&mut self, n: Node<'_>, src: &[u8]) {
        for i in 0..n.child_count() {
            let Some(c) = n.child(i) else { continue };
            if c.kind() != "type_spec" {
                continue;
            }
            let name = field_text(c, "name", src);
            let Some(t) = c
                .child_by_field_name("type")
                .filter(|t| t.kind() == "struct_type")
            else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            let id = self.id(&[&name]);
            // A function that differs only by case may own the id: it defines no fields.
            if !self.res.nodes.iter().any(|x| x.id == id && x.label == name) {
                continue;
            }
            walk(first_named(t), |f| {
                if f.kind() != "field_declaration" {
                    return f.kind() == "field_declaration_list";
                }
                if f.child_by_field_name("name").is_some() {
                    self.go_field_nodes(&id, &name, f, src);
                }
                false
            });
        }
    }

    /// A node `Type.field` and a `defines` edge from the struct for each name of the field
    /// declaration `f` (upstream `engine.py:11716, 11730-11731`, as C++ members).
    fn go_field_nodes(&mut self, owner_id: &str, owner: &str, f: Node<'_>, src: &[u8]) {
        for k in 0..f.named_child_count() {
            let Some(fi) = f.named_child(k) else { continue };
            if fi.kind() != "field_identifier" {
                continue;
            }
            let fname = node_text(fi, src);
            // A method `Name()` or a type `Type_Field` owns the id first; then the field
            // steps aside.
            let Some(fid) = self.member_id(self.plain_id(&[owner, &fname]), "field") else {
                continue;
            };
            self.add_node(&fid, &format!("{owner}.{fname}"), line(fi));
            self.res.edges.push(Edge {
                source: owner_id.into(),
                target: fid.into(),
                relation: rel("defines"),
                confidence: Confidence::EXTRACTED,
                source_file: self.src,
                source_location: line(fi),
                ..Edge::default()
            });
        }
    }

    /// The method nodes of each interface type declared under the `type_declaration` n.
    fn go_iface_members(&mut self, n: Node<'_>, src: &[u8], pkgs: &HashMap<String, String>) {
        for i in 0..n.child_count() {
            let Some(c) = n.child(i) else { continue };
            if c.kind() != "type_spec" {
                continue;
            }
            let name = field_text(c, "name", src);
            let Some(t) = c
                .child_by_field_name("type")
                .filter(|t| t.kind() == "interface_type")
            else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            let id = self.id(&[&name]);
            let skip = go_type_params(c.child_by_field_name("type_parameters"), "identifier", src);
            self.res.go_ifaces.push(name.clone());
            for j in 0..t.named_child_count() {
                let Some(m) = t.named_child(j) else { continue };
                if m.kind() == "method_elem" || m.kind() == "method_spec" {
                    self.go_iface_method(&id, &name, m, &skip, src, pkgs);
                } else if m.kind() == "type_elem" {
                    // D-136: a lone type name or generic `Base[T]` embeds (a predeclared name
                    // adds no methods); a union, `~T` or a qualified type leaves the method
                    // set unknown.
                    let e = m.named_child(0).filter(|_| m.named_child_count() == 1);
                    let e = e.and_then(|e| match e.kind() {
                        "type_identifier" => Some(e),
                        "generic_type" => e.child_by_field_name("type"),
                        _ => None,
                    });
                    match e.filter(|e| e.kind() == "type_identifier") {
                        Some(e) => {
                            let t = node_text(e, src);
                            if !GO_PREDECLARED.contains(&*t) {
                                self.res.go_ifaces.push(format!("{name} +{t}"));
                            }
                        }
                        None => self.res.go_ifaces.push(format!("{name} !")),
                    }
                }
            }
        }
    }

    /// A bodiless method node `Iface.m()` for the declaration `m` of an interface, owned by
    /// the interface with a `contains` edge from it (upstream 0.9.127 `extractors/go.py`).
    fn go_iface_method(
        &mut self,
        iface_id: &str,
        iface: &str,
        m: Node<'_>,
        skip: &HashSet<String>,
        src: &[u8],
        pkgs: &HashMap<String, String>,
    ) {
        let mname = field_text(m, "name", src);
        if mname.is_empty() {
            return;
        }
        // A function `Iface_m` owns the id first; then the method steps aside.
        let Some(mid) = self.member_id(self.id(&[iface, &mname]), "method") else {
            return;
        };
        self.add_node(&mid, &format!("{iface}.{mname}()"), line(m));
        self.res.edges.push(Edge {
            source: iface_id.into(),
            target: (&mid).into(),
            relation: Relation::CONTAINS,
            confidence: Confidence::EXTRACTED,
            source_file: self.src,
            source_location: line(m),
            ..Edge::default()
        });
        self.res.defs.push(Def {
            id: (&mid).into(),
            name: mname.into(),
            file: (&self.file).into(),
            owner: iface.into(),
            is_abstract: true,
            ..Def::default()
        });
        self.go_signature(&mid, m, skip, src, pkgs);
    }

    /// #867: `owner` embeds the type t, which is also its field of the name of t.
    fn go_embedded(
        &mut self,
        owner: &str,
        t: Option<Node<'_>>,
        src: &[u8],
        pkgs: &HashMap<String, String>,
    ) {
        let typ = go_field_type(t, src, pkgs);
        let name = t.map(|t| base_type_name(&node_text(t, src)));
        let name = name.unwrap_or_default();
        let name = name.trim_start_matches('*');
        (self.res.go_fields).push(format!("{owner} +{name} {typ}"));
    }

    /// D-237: an `embeds` edge from id to the embedded type t, without its type arguments.
    fn go_embed(
        &mut self,
        id: &str,
        t: Option<Node<'_>>,
        skip: &HashSet<String>,
        src: &[u8],
        loc: Loc,
        pkgs: &HashMap<String, String>,
    ) {
        let t = t.map(|t| match t.kind() {
            "generic_type" => t.child_by_field_name("type").unwrap_or(t),
            _ => t,
        });
        // `*T`, `[]T` and other literals are type sets: their names stay `references`.
        let named = t.is_some_and(|t| matches!(t.kind(), "type_identifier" | "qualified_type"));
        let before = self.res.type_refs.len();
        self.go_refs(id, t, skip, src, loc, pkgs);
        if named {
            for r in &mut self.res.type_refs[before..] {
                r.relation = "embeds".into();
            }
        }
    }

    /// Go `goTypeArgs` records the types in the type arguments under n.
    fn go_type_args(
        &mut self,
        id: &str,
        n: Node<'_>,
        skip: &HashSet<String>,
        src: &[u8],
        pkgs: &HashMap<String, String>,
    ) {
        walk(Some(n), |cv| {
            if cv.kind() != "type_arguments" {
                return true;
            }
            self.go_refs(id, Some(cv), skip, src, line(n), pkgs);
            false
        });
    }

    /// Go `goSignature` records the types the parameters and results of fn name.
    fn go_signature(
        &mut self,
        id: &str,
        func: Node<'_>,
        skip: &HashSet<String>,
        src: &[u8],
        pkgs: &HashMap<String, String>,
    ) {
        self.go_refs(
            id,
            func.child_by_field_name("parameters"),
            skip,
            src,
            line(func),
            pkgs,
        );
        self.go_refs(
            id,
            func.child_by_field_name("result"),
            skip,
            src,
            line(func),
            pkgs,
        );
    }

    /// Go `goRefs` records a references edge from id to each type named under n, but
    /// for the predeclared types and the type parameters in skip. `pkg.T` carries
    /// the import path of pkg as its qualifier.
    fn go_refs(
        &mut self,
        id: &str,
        n: Option<Node<'_>>,
        skip: &HashSet<String>,
        src: &[u8],
        loc: Loc,
        pkgs: &HashMap<String, String>,
    ) {
        let mask = *GO_TYPE_KINDS.get().expect("register_kinds");
        walk_kinds(n, mask, |c| {
            if c.kind() == "qualified_type" {
                let mut pkg = field_text(c, "package", src);
                let before = self.res.type_refs.len();
                self.ref_(id, &field_text(c, "name", src), "references", false, loc);
                if self.res.type_refs.len() > before && !pkg.is_empty() {
                    if let Some(p) = pkgs.get(&pkg).filter(|p| !p.is_empty()) {
                        pkg = p.clone();
                    }
                    self.res.type_refs[before].qual = pkg.into();
                }
                return false;
            }
            let name = node_text(c, src);
            if !GO_PREDECLARED.contains(&*name) && !skip.contains(&*name) {
                self.ref_(id, &name, "references", false, loc);
            }
            true
        });
    }

    /// Go `goImports`.
    fn go_imports(&mut self, n: Node<'_>, src: &[u8]) {
        walk(Some(n), |c| {
            if (c.kind() == "import_spec"
                || (c.kind() == "import_declaration" && c.child_by_field_name("path").is_some()))
                && let Some(path) = c.child_by_field_name("path")
            {
                let spec = unquote(&node_text(path, src));
                // The name a file cites the package by: the alias, else the last element of
                // the path (not the package clause, which the path does not show).
                let alias = field_text(c, "name", src);
                let name = if alias.is_empty() {
                    go_pkg_name(&spec).to_string()
                } else {
                    alias
                };
                let dot = name == ".";
                if dot {
                    // Any unqualified type may come from that package.
                    self.go_imps.insert(".".into(), spec.clone());
                } else if !name.is_empty() && name != "_" {
                    self.go_imps.insert(name, spec.clone());
                }
                self.imp(&spec, line(c));
                // The resolver reads the mark: a bare call may name a function of the package.
                if dot && let Some(im) = self.res.imps.last_mut() {
                    im.binds = vec![".".into()];
                }
            }
            true
        });
    }

    /// Go `goCalls` records each call site in the body of function fn, attributing it to
    /// callerID. Both direct calls (`f()`) and method/selector calls (`x.f()`) are
    /// recorded by the called name. self is the enclosing method's receiver name; a
    /// call on it is recorded with the receiver "self". A call on a typed local is
    /// recorded with its type as the receiver.
    ///
    /// The same walk maps the locals of fn to their type, from a parameter
    /// or `var` (`x Foo`, `x *Foo`, `x pkg.Foo`), a composite literal (`x := Foo{}`,
    /// `x := &Foo{}`) or a call to a function in rets (`x := newFoo()`). A local also
    /// declared with anything else, range and type switch included, maps to "".
    // ponytail: one flat scope per function; [`GoDecls`] types what this map leaves, such as
    // `x := pkg.New()`.
    fn go_calls(
        &mut self,
        func: Node<'_>,
        caller_id: &str,
        self_name: &str,
        src: &[u8],
        rets: &HashMap<String, String>,
    ) {
        // Calls count only inside the body, which is the last child of fn; a package-level
        // `var` declaration (D-136) is all body.
        let body_start = if func.kind() == "var_declaration" {
            Some(0)
        } else {
            func.child_by_field_name("body").map(|b| b.start_byte())
        };
        // The scope is flat, so a receiver is typed only once every local is seen.
        struct Site<'t> {
            callee: String,
            recv: String,
            loc: Loc,
            member: bool,
            /// D-152: a method value passed as an argument, not a call.
            value: bool,
            /// #867: a method value stored in a composite literal.
            stored: bool,
            /// #867: the type of a receiver `T{}`, `(&T{})` or `newT()`, and where it is written.
            made: Option<(String, Node<'t>)>,
            at: u32,
        }
        let mut sites: Vec<Site<'_>> = Vec::new();
        let mut types: HashMap<String, String> = HashMap::default();
        // Type names and variables that the function declares in a way `types` does not follow.
        let mut unsure: HashSet<String> = HashSet::default();
        // The receiver's name is declared again outside the receiver list.
        let mut rebound = false;
        let recv_span = func
            .child_by_field_name("receiver")
            .map(|r| (r.start_byte(), r.end_byte()));
        // D-261: every name fn declares, for the receivers `types` does not type.
        let mut decls = GoDecls::default();
        for p in go_receiver_type_params(func, src) {
            decls.add(p, None);
        }
        // D-263: a value of one of these types has a method of no type of the corpus.
        let mut no_types: HashSet<String> = HashSet::default();
        if let Some(names) = self.go_method_tparams.get(&func.start_byte()) {
            for p in names {
                decls.add(p.clone(), None);
            }
            no_types.extend(names.iter().cloned());
            no_types.extend(go_receiver_type_params(func, src));
        }
        let mask = *GO_CALL_KINDS.get().expect("register_kinds");
        walk_kinds(Some(func), mask, |c| {
            decls.visit(c, src, &self.go_imps);
            match c.kind() {
                "call_expression" => {
                    let Some(f) = c.child_by_field_name("function") else {
                        return true;
                    };
                    if body_start.is_none_or(|s| c.start_byte() < s) {
                        return true;
                    }
                    match f.kind() {
                        "identifier" => sites.push(Site {
                            callee: node_text(f, src).into_owned(),
                            recv: String::new(),
                            loc: line(c),
                            member: false,
                            value: false,
                            stored: false,
                            made: None,
                            at: c.start_byte(),
                        }),
                        "selector_expression" => {
                            if let Some(name) = f.child_by_field_name("field") {
                                sites.push(Site {
                                    callee: node_text(name, src).into_owned(),
                                    recv: recv_text(Some(f), Some(name), src),
                                    loc: line(c),
                                    member: true,
                                    value: false,
                                    stored: false,
                                    made: go_made(
                                        f.child_by_field_name("operand"),
                                        src,
                                        &self.go_imps,
                                    ),
                                    at: c.start_byte(),
                                });
                            }
                        }
                        _ => {}
                    }
                    // D-152: `Wrap(s.Health)`; the resolver keeps it only for a typed receiver.
                    if let Some(args) = c.child_by_field_name("arguments") {
                        for i in 0..args.named_child_count() {
                            if let Some(a) = args.named_child(i)
                                && a.kind() == "selector_expression"
                                && let Some(name) = a.child_by_field_name("field")
                            {
                                sites.push(Site {
                                    callee: node_text(name, src).into_owned(),
                                    recv: recv_text(Some(a), Some(name), src),
                                    loc: line(c),
                                    member: true,
                                    value: true,
                                    stored: false,
                                    made: go_made(
                                        a.child_by_field_name("operand"),
                                        src,
                                        &self.go_imps,
                                    ),
                                    at: c.start_byte(),
                                });
                            }
                        }
                    }
                }
                // #867: `[]Handler{s.Health}`, `Route{H: s.Health}`; a key is no value.
                "literal_value" if body_start.is_some_and(|s| c.start_byte() >= s) => {
                    for e in go_named(c) {
                        let mut v = Some(e);
                        if e.kind() == "keyed_element" {
                            v = go_named(e).pop();
                        }
                        while let Some(p) = v.filter(|v| {
                            matches!(v.kind(), "literal_element" | "parenthesized_expression")
                        }) {
                            v = go_named(p).pop();
                        }
                        if let Some(v) = v.filter(|v| v.kind() == "selector_expression")
                            && let Some(name) = v.child_by_field_name("field")
                        {
                            sites.push(Site {
                                callee: node_text(name, src).into_owned(),
                                recv: recv_text(Some(v), Some(name), src),
                                loc: line(v),
                                member: true,
                                value: true,
                                stored: true,
                                made: go_made(v.child_by_field_name("operand"), src, &self.go_imps),
                                at: v.start_byte(),
                            });
                        }
                    }
                }
                "parameter_declaration" | "var_spec" => {
                    let typ = go_type_qual(c.child_by_field_name("type"), src);
                    for i in 0..c.named_child_count() {
                        if let Some(p) = c.named_child(i)
                            && p.kind() == "identifier"
                        {
                            if node_text(p, src) == self_name
                                && recv_span
                                    .is_none_or(|(a, b)| p.start_byte() < a || p.start_byte() >= b)
                            {
                                rebound = true;
                            }
                            bind_type(&mut types, &node_text(p, src), &typ);
                        }
                    }
                }
                "range_clause" | "type_switch_statement" => {
                    // A range or type-switch variable shadows a typed local.
                    let l = if c.kind() == "type_switch_statement" {
                        c.child_by_field_name("alias")
                    } else {
                        c.child_by_field_name("left")
                    };
                    if let Some(l) = l {
                        for i in 0..l.named_child_count() {
                            if let Some(v) = l.named_child(i)
                                && v.kind() == "identifier"
                            {
                                rebound |= node_text(v, src) == self_name;
                                bind_type(&mut types, &node_text(v, src), "");
                            }
                        }
                    }
                }
                "short_var_declaration" => {
                    let (Some(l), Some(r)) = (
                        c.child_by_field_name("left"),
                        c.child_by_field_name("right"),
                    ) else {
                        return true;
                    };
                    for i in 0..l.named_child_count() {
                        let Some(v) = l.named_child(i) else { continue };
                        if v.kind() != "identifier" {
                            continue;
                        }
                        let mut typ = String::new();
                        if l.named_child_count() == r.named_child_count() {
                            let mut e = r.named_child(i);
                            if let Some(u) = e
                                && u.kind() == "unary_expression"
                                && field_text(u, "operator", src) == "&"
                            {
                                e = u.child_by_field_name("operand");
                            }
                            match e {
                                Some(e) if e.kind() == "composite_literal" => {
                                    typ = go_type_qual(e.child_by_field_name("type"), src);
                                }
                                Some(e) if e.kind() == "call_expression" => {
                                    let f = field_text(e, "function", src);
                                    if types.contains_key(&f) || self.go_generic.contains(&f) {
                                        unsure.insert(node_text(v, src).into_owned());
                                    }
                                    typ = rets.get(&f).cloned().unwrap_or_default();
                                }
                                _ => {}
                            }
                        }
                        rebound |= node_text(v, src) == self_name;
                        bind_type(&mut types, &node_text(v, src), &typ);
                    }
                }
                "type_spec" | "type_alias" => {
                    unsure.insert(field_text(c, "name", src));
                }
                // `func f[T any]`, `func (b *Box[T])`, `case v := <-ch`
                "type_parameter_declaration" => {
                    unsure.extend(go_type_params(Some(c), "identifier", src));
                }
                "type_arguments" if recv_span.is_some_and(|(_, b)| c.end_byte() <= b) => {
                    unsure.extend(go_type_params(Some(c), "type_identifier", src));
                }
                "receive_statement" => {
                    let l = c.child_by_field_name("left");
                    unsure.extend(go_type_params(l, "identifier", src));
                }
                _ => {}
            }
            true
        });
        for c in sites {
            if !c.member && no_types.contains(&c.callee) {
                continue; // D-263: a conversion to a type parameter
            }
            if !c.member {
                self.call(caller_id, &c.callee, c.loc);
                continue;
            }
            let mut recv = c.recv;
            let mut typed = None;
            let var_unsure = unsure.contains(&recv);
            // The receiver is the method's own, a field of it or a typed local.
            let mut known = true;
            // D-263: `self` below may be another variable than the receiver.
            if recv_span.is_some()
                && (recv == self_name || recv == "self")
                && (recv.is_empty() || decls.0.get(self_name).is_none_or(|d| d.len() > 1))
            {
                let at = self.res.calls.len();
                self.res.go_shadowed.push(at.to_string());
            }
            if recv == self_name {
                recv = "self".to_string();
            } else if let Some(field) = recv
                .strip_prefix(self_name)
                .and_then(|r| r.strip_prefix('.'))
                .filter(|f| !self_name.is_empty() && !f.is_empty() && !f.contains(['.', '(', '[']))
                // A range variable, a closure parameter or a local of the same name as the
                // receiver is not the receiver.
                .filter(|_| !rebound)
            {
                // `h.q.Get()`: the resolver types the field `q` of the receiver's type.
                recv = format!("{GO_FIELD_RECV}{field}{GO_FIELD_RECV}{recv}");
            } else if let Some((q, t)) = types
                .get(&recv)
                .and_then(|t| t.split_once(GO_TYPED_RECV))
                .filter(|(_, t)| !t.is_empty())
            {
                if q.is_empty() && no_types.contains(t) {
                    continue;
                }
                typed = Some(q.to_string());
                recv = t.to_string();
            } else {
                known = false;
            }
            // D-261: the resolver takes this type only when the name binds nothing.
            let var = if known {
                None
            } else if let Some((t, written)) = c.made {
                (!decls.hides(written, src)).then_some(t)
            } else {
                decls.receiver(&recv, c.at, src, &self.go_imps)
            };
            if c.value && !known && var.is_none() {
                continue;
            }
            if !known
                && !c.value
                && !decls.0.contains_key(&recv)
                && let Some(path) = self.go_imps.get(&recv).filter(|p| go_pkg_name(p) != recv)
            {
                recv = format!("{GO_PKG_RECV}{path}");
            }
            if c.stored {
                recv.insert(0, GO_STORED_RECV);
            }
            if c.value {
                recv.insert_str(0, INDIRECT_RECV);
            }
            if let Some(t) = var {
                let at = self.res.calls.len();
                self.res.go_recvs.push(format!("{at} {t}"));
            }
            // The resolver binds an interface method only to a receiver of known type, and
            // needs the package qualifier of that type.
            if let Some(q) = typed {
                // The qualifier becomes the import path it names here: empty for a type of the
                // package, `?` for a name no import gives (a dot import, a package clause that
                // differs from the path).
                let own = q.is_empty();
                let q = if own {
                    if self.go_imps.contains_key(".") {
                        "?".to_string()
                    } else {
                        q
                    }
                } else {
                    self.go_imps.get(&q).cloned().unwrap_or_else(|| "?".into())
                };
                let at = self.res.calls.len();
                let mut entry = format!("{at} {q}");
                if var_unsure || (own && unsure.contains(&recv)) {
                    entry.push(GO_UNSURE);
                }
                self.res.go_typed.push(entry);
            }
            self.call_recv(caller_id, &c.callee, &recv, c.loc);
        }
    }
}

/// The last element of an import path, past a major version.
fn go_pkg_name(spec: &str) -> &str {
    let mut it = spec.rsplit('/');
    let last = it.next().unwrap_or("");
    let major =
        last.len() > 1 && last.starts_with('v') && last[1..].bytes().all(|b| b.is_ascii_digit());
    if major { it.next().unwrap_or("") } else { last }
}

/// D-261: a local `var x = T{}` or (#867) `x := newT()`.
struct GoVar<'t> {
    typ: String,
    /// The type or the called function as written: a local of a name in it hides the type.
    written: Node<'t>,
    /// The bytes in which the variable is visible.
    from: u32,
    to: u32,
}

/// D-261: the names a function declares, each with its declarations (`None`: of a type unknown
/// here).
#[derive(Default)]
struct GoDecls<'t>(HashMap<String, Vec<Option<GoVar<'t>>>>);

impl<'t> GoDecls<'t> {
    fn add(&mut self, name: String, var: Option<GoVar<'t>>) {
        self.0.entry(name).or_default().push(var);
    }

    /// Records what the node c declares.
    fn visit(&mut self, c: Node<'t>, src: &[u8], pkgs: &HashMap<String, String>) {
        let names = match c.kind() {
            "var_spec" | "short_var_declaration" => {
                let mut up = c.parent();
                while let Some(p) = up
                    && !matches!(
                        p.kind(),
                        "block"
                            | "if_statement"
                            | "for_statement"
                            | "expression_switch_statement"
                            | "type_switch_statement"
                            | "expression_case"
                            | "type_case"
                            | "communication_case"
                            | "default_case"
                    )
                {
                    up = p.parent();
                }
                // None: a package variable.
                if let Some(scope) = up {
                    for (name, typ, written) in go_spec_types(c, src, pkgs) {
                        let var = written.filter(|_| !typ.is_empty()).map(|written| GoVar {
                            typ,
                            written,
                            from: c.end_byte(),
                            to: scope.end_byte(),
                        });
                        self.add(name, var);
                    }
                }
                return;
            }
            "type_spec" | "type_alias" => {
                self.add(field_text(c, "name", src), None);
                return;
            }
            "parameter_declaration"
            | "variadic_parameter_declaration"
            | "type_parameter_declaration"
            | "const_spec" => Some(c),
            "range_clause" | "receive_statement" => c.child_by_field_name("left"),
            "type_switch_statement" => c.child_by_field_name("alias"),
            _ => return,
        };
        let Some(names) = names else { return };
        for i in 0..names.named_child_count() {
            if let Some(v) = names.named_child(i)
                && v.kind() == "identifier"
            {
                self.add(node_text(v, src).into_owned(), None);
            }
        }
    }

    /// Whether the function declares a name of the type or function `written`.
    fn hides(&self, written: Node<'_>, src: &[u8]) -> bool {
        let mut hidden = false;
        walk(Some(written), |n| {
            hidden |= n.child_count() == 0 && self.0.contains_key(&*node_text(n, src));
            !hidden
        });
        hidden
    }

    /// The type of the receiver recv of a call at the byte `at`: of a local `var` whose every
    /// declaration in the function has that type, or "" for a name declared neither here nor by
    /// an import, which can be a package variable. `None` when unsure.
    fn receiver(
        &self,
        recv: &str,
        at: u32,
        src: &[u8],
        pkgs: &HashMap<String, String>,
    ) -> Option<String> {
        let Some(vars) = self.0.get(recv) else {
            let ident = !recv.is_empty() && !recv.contains(['.', '(', '[']);
            return (ident && !pkgs.contains_key(recv)).then(String::new);
        };
        let vars: Vec<&GoVar<'_>> = vars.iter().map(Option::as_ref).collect::<Option<_>>()?;
        let typ = &vars.first()?.typ;
        (!vars.iter().any(|v| self.hides(v.written, src))
            && vars.iter().all(|v| v.typ == *typ)
            && vars.iter().any(|v| v.from <= at && at < v.to))
        .then(|| typ.clone())
    }
}

/// The named children of n, without the comments.
fn go_named<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    (0..n.named_child_count())
        .filter_map(|i| n.named_child(i))
        .filter(|c| c.kind() != "comment")
        .collect()
}

/// #867: the type of the value `T{}`, `(&T{})`, `newT()` or `pkg.NewT()`, as [`go_field_type`]
/// gives it or a [`GO_CALLED`] function, and the node that names the type or the function.
fn go_made<'t>(
    e: Option<Node<'t>>,
    src: &[u8],
    pkgs: &HashMap<String, String>,
) -> Option<(String, Node<'t>)> {
    let mut e = e?;
    loop {
        e = match e.kind() {
            "parenthesized_expression" => go_named(e).pop()?,
            "unary_expression" if field_text(e, "operator", src) == "&" => {
                e.child_by_field_name("operand")?
            }
            _ => break,
        };
    }
    let (typ, at) = match e.kind() {
        "composite_literal" => {
            let t = e.child_by_field_name("type")?;
            (go_field_type(Some(t), src, pkgs), t)
        }
        "call_expression" => {
            let f = e.child_by_field_name("function")?;
            let typ = match f.kind() {
                // With a dot import it may be a function of that package.
                "identifier" if !pkgs.contains_key(".") => {
                    format!("{GO_CALLED}{}", node_text(f, src))
                }
                "selector_expression" => {
                    let path = pkgs.get(&field_text(f, "operand", src))?;
                    format!("{GO_CALLED}{path}.{}", field_text(f, "field", src))
                }
                _ => return None,
            };
            (typ, f)
        }
        _ => return None,
    };
    (!typ.is_empty()).then_some((typ, at))
}

/// #867: the type of the first result of the function n, "" when that is a type parameter.
fn go_first_result(n: Node<'_>, src: &[u8], pkgs: &HashMap<String, String>) -> String {
    let mut t = n.child_by_field_name("result");
    if let Some(list) = t.filter(|t| t.kind() == "parameter_list") {
        let first = go_named(list).into_iter().next();
        t = first.and_then(|p| p.child_by_field_name("type"));
    }
    let typ = go_field_type(t, src, pkgs);
    let params = go_type_params(n.child_by_field_name("type_parameters"), "identifier", src);
    if params.contains(&typ) {
        return String::new();
    }
    typ
}

/// D-261: each name a `var_spec` or a `short_var_declaration` declares, its type as
/// `go_field_type` gives it ("" when unknown) and the node that names the type: the declared
/// type, else what [`go_made`] gives. One call gives several names its results: the first is typed.
fn go_spec_types<'t>(
    spec: Node<'t>,
    src: &[u8],
    pkgs: &HashMap<String, String>,
) -> Vec<(String, String, Option<Node<'t>>)> {
    let left = spec.child_by_field_name("left");
    let mut names = go_named(left.unwrap_or(spec));
    names.retain(|c| left.is_some() || c.kind() == "identifier");
    let value = if left.is_some() { "right" } else { "value" };
    let values = (spec.child_by_field_name(value)).map_or(Vec::new(), go_named);
    let type_of = |k: usize| -> Option<(String, Node<'t>)> {
        if let Some(t) = spec.child_by_field_name("type") {
            return Some((go_field_type(Some(t), src, pkgs), t));
        }
        let call = k == 0 && values.len() == 1 && values[0].kind() == "call_expression";
        if values.len() != names.len() && !call {
            return None;
        }
        go_made(Some(values[k]), src, pkgs)
    };
    names
        .iter()
        .enumerate()
        .map(|(k, n)| {
            let (t, at) = type_of(k).map_or((String::new(), None), |(t, n)| (t, Some(n)));
            (node_text(*n, src).into_owned(), t, at)
        })
        .collect()
}

/// The type parameters the receiver of the method n names (`T` of `func (g *Gen[T]) M()`).
fn go_receiver_type_params(n: Node<'_>, src: &[u8]) -> HashSet<String> {
    let mut out = HashSet::default();
    walk(n.child_by_field_name("receiver"), |c| {
        if c.kind() == "type_arguments" {
            out = go_type_params(Some(c), "type_identifier", src);
        }
        true
    });
    out
}

/// Go `goReceiverType` returns the bare type name of a method receiver, e.g. "Server"
/// for `func (s *Server) Handle()`.
fn go_receiver_type(n: Node<'_>, src: &[u8]) -> String {
    let mut name = String::new();
    walk(n.child_by_field_name("receiver"), |c| {
        if !name.is_empty() {
            return false;
        }
        if c.kind() == "type_identifier" {
            name = node_text(c, src).into_owned();
            return false;
        }
        true
    });
    name
}

/// Go `goTypeParams` returns the names of kind under a type parameter list or a
/// receiver's type arguments.
fn go_type_params(n: Option<Node<'_>>, kind: &str, src: &[u8]) -> HashSet<String> {
    let mut out = HashSet::default();
    walk(n, |cv| {
        if cv.kind() == kind {
            out.insert(node_text(cv, src).into_owned());
        }
        true
    });
    out
}

/// Go `goPkgPaths` maps the name each import binds in the file to its import path.
fn go_pkg_paths(kids: &[Node<'_>], src: &[u8]) -> HashMap<String, String> {
    let mut out = HashMap::default();
    for &d in kids {
        if d.kind() != "import_declaration" {
            continue;
        }
        walk(Some(d), |c| {
            if c.kind() != "import_spec" {
                return true;
            }
            let p = unquote(&field_text(c, "path", src));
            let mut name = field_text(c, "name", src);
            if name.is_empty() {
                // The package of example.com/m/v2 is m by convention.
                let seg: Vec<&str> = p.split('/').collect();
                name = seg[seg.len() - 1].to_string();
                if seg.len() > 1
                    && name.len() > 1
                    && name.as_bytes()[0] == b'v'
                    && name[1..]
                        .trim_matches(|c: char| c.is_ascii_digit())
                        .is_empty()
                {
                    name = seg[seg.len() - 2].to_string();
                }
            }
            out.insert(name, p);
            false
        });
    }
    out
}

/// The type of a struct field for the resolver: `T` for a plain, pointer or generic named type
/// (`*T`, `T[K]`), `importpath.T` for a package-qualified one. A type parameter of the
/// struct is no type of the corpus; the caller drops it.
fn go_field_type(t: Option<Node<'_>>, src: &[u8], pkgs: &HashMap<String, String>) -> String {
    let mut t = t;
    if let Some(p) = t
        && p.kind() == "pointer_type"
    {
        t = p.named_child(0);
    }
    if let Some(g) = t
        && g.kind() == "generic_type"
    {
        t = g.child_by_field_name("type");
    }
    if let Some(q) = t
        && q.kind() == "qualified_type"
    {
        let pkg = field_text(q, "package", src);
        let name = field_text(q, "name", src);
        // A qualifier no import gives (a package clause that is not the tail of the path) is
        // unknown: it is never taken for an import path.
        let Some(path) = pkgs.get(&pkg).filter(|p| !p.is_empty()) else {
            return String::new();
        };
        return if name.is_empty() {
            name
        } else {
            format!("{path}.{name}")
        };
    }
    // With a dot import a bare type may be one of that package: unknown.
    if pkgs.contains_key(".") {
        return String::new();
    }
    go_type_name(t, src)
}

/// Go `goTypeName` returns the name of a plain or pointer named type, else "". A
/// package-qualified type yields its bare name, which is what a method's owner
/// is keyed by.
// ponytail: the package is dropped, so `r *http.Request` can bind to a corpus
// Request when it is the only one with that method; carry the package in Recv
// if that shows up.
fn go_type_name(t: Option<Node<'_>>, src: &[u8]) -> String {
    go_type_parts(t, src).1
}

/// Joins the qualifier and the name of a local's type in the map of the call walk.
const GO_TYPED_RECV: char = '\x02';

/// The package qualifier and the name of a type: `("pkg", "Foo")` for `*pkg.Foo`.
fn go_type_parts(t: Option<Node<'_>>, src: &[u8]) -> (String, String) {
    let mut t = t;
    if let Some(p) = t
        && p.kind() == "pointer_type"
    {
        t = p.named_child(0);
    }
    let mut qual = String::new();
    if let Some(q) = t
        && q.kind() == "qualified_type"
    {
        qual = field_text(q, "package", src);
        t = q.child_by_field_name("name");
    }
    match t {
        Some(t) if t.kind() == "type_identifier" => (qual, node_text(t, src).into_owned()),
        _ => (String::new(), String::new()),
    }
}

/// `go_type_name` with the qualifier kept, as `qualifier GO_TYPED_RECV name`; empty when
/// the type has no name.
fn go_type_qual(t: Option<Node<'_>>, src: &[u8]) -> String {
    let (q, n) = go_type_parts(t, src);
    if n.is_empty() {
        n
    } else {
        format!("{q}{GO_TYPED_RECV}{n}")
    }
}

/// Whether the expression n names `iota`.
fn mentions_iota(n: Node<'_>, src: &[u8]) -> bool {
    let mut found = false;
    walk(Some(n), |c| {
        if c.kind() == "iota" || (c.kind() == "identifier" && node_text(c, src) == "iota") {
            found = true;
        }
        !found
    });
    found
}

// Go fieldText (golang.go:388)
pub(crate) fn field_text(n: Node<'_>, field: &str, src: &[u8]) -> String {
    match n.child_by_field_name(field) {
        Some(c) => node_text(c, src).into_owned(),
        None => String::new(),
    }
}

// Go unquote (golang.go:394)
pub(crate) fn unquote(s: &str) -> String {
    s.trim_matches(['`', '"', '\'']).to_string()
}

/// Names this language's kinds in Go's init order and stores its masks (see `kinds`).
pub(super) fn register_kinds() {
    let lang = arborist_grammars::golang::language();
    let _ = GO_TYPE_KINDS.set(lang.kind_mask(&["type_identifier", "qualified_type"]));
    let _ = GO_CALL_KINDS.set(lang.kind_mask(&[
        "call_expression",
        "parameter_declaration",
        "var_spec",
        "range_clause",
        "type_switch_statement",
        "short_var_declaration",
        "type_spec",
        "type_alias",
        "type_parameter_declaration",
        "type_arguments",
        "variadic_parameter_declaration",
        "const_spec",
        "receive_statement",
        "literal_value",
    ]));
}

#[cfg(test)]
#[path = "tests/gocalls.rs"]
mod gocalls_tests;
