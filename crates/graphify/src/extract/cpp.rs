//! Port of `cpp.go`: free functions, types (class/struct/enum + methods), #includes /
//! using-declarations, and call edges out of a C++ file. Items nested in `namespace` blocks are
//! descended into so namespaced code still surfaces its definitions. Methods are scoped under
//! their enclosing type, whether defined inline in the class body or out-of-line as
//! `Type::method`.

use crate::fasthash::{HashMap, HashSet};
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::{LazyLock, OnceLock};

use arborist::Node;

use super::builder::{
    Builder, Climber, full_recv_text, kids, line, named_kids, node_text, parse_root, recv_text,
    short_text, walk, walk_kinds,
};
use super::c::{c_typedef, sig_types};
use super::cpp_blank::{
    Excluded, blank_decl_macros, blank_define_comments, blank_qml_macros, cond_views, find,
    has_cuda_specifier,
};
use super::cpp_resolve::CPP_QUALIFIER_MAX;
use super::extract::{Def, Result};
use super::lua::first_named;
use crate::idutil::{bound_id, make_id};
use crate::model::{Confidence, Edge, Loc, Relation, rel};

/// The Go `builder` plus its `cppTParams` (the template parameters in scope).
struct Cpp {
    b: Builder,
    /// Go `cppTParams`.
    t_params: HashSet<String>,
    /// The data members seen so far, emitted once the whole file is read.
    late_fields: Vec<LateField>,
    /// The method declarations seen so far, emitted with the data members.
    late_decls: Vec<LateDecl>,
    /// The members this file defines outside their class, as (class name, member name).
    out_of_line: HashSet<(String, String)>,
    /// The ids of the stub nodes resolve makes for the types this file names and does not define
    /// (`make_id(stem, Name)`): a member never takes one.
    stub_ids: HashSet<String>,
    /// #848: the id of each specialization, by its name with the arguments.
    spec_ids: HashMap<String, String>,
    /// #932: the names of the class template specializations defined so far (`Box<int>`).
    spec_types: HashSet<String>,
    /// The enumerators seen so far, emitted once the whole file is read.
    late_enums: Vec<LateEnum>,
    /// The variables seen so far, emitted once the whole file is read.
    late_globals: Vec<LateGlobal>,
    /// The names of the namespaces being read.
    ns: Vec<String>,
    /// The full namespace path of the code being read (an anonymous namespace is `@anon`), and
    /// the qualifier chain of the out-of-line function being read.
    nsp: Vec<String>,
    qual: String,
    /// The nested types seen so far, read once the whole file is: see `cpp_nested_type`.
    late_nested: VecDeque<LateNested>,
    /// The id key of the type whose body is being read (`Outer_Inner` for a nested type).
    scope: String,
    /// The full path of that type (`ns::Outer::Inner`).
    tpath: String,
    /// D-1141: `tpath` with the scopes that out-of-line class definitions write.
    qpath: String,
    /// See [`cpp_conditionals`].
    conditionals: Vec<Range<u32>>,
    /// Whether the items being read are in a file or namespace scope, past the conditional
    /// wrappers and templates around them, which are no scope: a class body or function is.
    alias_scope: bool,
}

/// A namespace or file scope variable waiting for the end of the file, like a `LateField`.
struct LateGlobal {
    /// The namespaces it is in, then its name.
    parts: Vec<String>,
    name: String,
    loc: Loc,
}

/// An enumerator waiting for the end of the file, like a `LateField`.
struct LateEnum {
    enum_id: String,
    name: String,
    loc: Loc,
}

/// A class, struct, union or enum written in a class body, found again by its byte range.
struct LateNested {
    outer_id: String,
    outer_key: String,
    outer_path: String,
    outer_qpath: String,
    start: u32,
    end: u32,
    t_params: HashSet<String>,
}

/// A method declaration without a body, waiting for the end of the file like a data member.
struct LateDecl {
    type_id: String,
    /// The type's name, for the label.
    owner: String,
    /// The type's id key (`Outer_Inner` for a nested type), for the id.
    key: String,
    /// The type's full path (`ns::Outer::Inner`).
    path: String,
    name: String,
    loc: Loc,
    /// `cpp_member_sig` of the declaration: empty when it cannot fold with a definition.
    sig: String,
}

/// A data member waiting for the end of the file: by then every function, method and type has
/// its node, so the member can step aside from any of them.
struct LateField {
    type_id: String,
    owner: String,
    name: String,
    loc: Loc,
}

/// Go `extractCpp`: `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_cpp(rel: &str, src: &[u8]) -> Option<Result> {
    let mut src = blank_cpp_export_macros(src);
    if let Some(b) = blank_decl_macros(&src) {
        src = b;
    }
    if let Some(b) = blank_qml_macros(&src) {
        src = b;
    }
    if let Some(b) = blank_define_comments(&src) {
        src = b;
    }
    let src = &src[..];
    let (mut res, err) = extract_cpp_src(rel, src, &[])?;
    if err && let Some(views) = cond_views(src) {
        // graphify-rs-0gc.32: a `#if` inside an argument or initializer list made the parse
        // fail. Keep the union of the calls of one view per branch, if every view parses.
        let mut merged: Option<Result> = None;
        for (v, starts) in &views {
            match extract_cpp_src(rel, v, starts) {
                Some((r, false)) => match merged.as_mut() {
                    None => merged = Some(r),
                    Some(m) => merge_view_calls(m, r),
                },
                _ => return Some(res),
            }
        }
        res = merged.unwrap_or(res);
    }
    Some(res)
}

/// Adds the calls, receiver facts and type references of `v` that `m` has not.
// ponytail: nodes and edges of a declaration inside a branch are not merged, the first view's stay.
fn merge_view_calls(m: &mut Result, v: Result) {
    let text = |r: &Result, i: u32| r.call_text[i as usize].clone();
    let key = |r: &Result, c: &super::extract::Call| {
        (
            text(r, c.caller_id),
            text(r, c.callee),
            text(r, c.recv),
            c.loc,
        )
    };
    let mut seen: HashSet<_> = m.calls.iter().map(|c| key(m, c)).collect();
    for c in &v.calls {
        let k = key(&v, c);
        if seen.insert(k.clone()) {
            let mut at = |s: &str| {
                if m.call_text.is_empty() {
                    m.call_text.push(String::new());
                }
                m.call_text.iter().position(|t| t == s).unwrap_or_else(|| {
                    m.call_text.push(s.to_string());
                    m.call_text.len() - 1
                }) as u32
            };
            let (caller_id, callee, recv) = (at(&k.0), at(&k.1), at(&k.2));
            m.calls.push(super::extract::Call {
                caller_id,
                callee,
                loc: k.3,
                recv,
            });
        }
    }
    for t in v.cpp_types {
        if !m.cpp_types.contains(&t) {
            m.cpp_types.push(t);
        }
    }
    for t in v.type_refs {
        if !m.type_refs.contains(&t) {
            m.type_refs.push(t);
        }
    }
}

/// The parse and walk of one source; the flag is whether the tree has an error, or a group at
/// `starts` (upstream's recovery check) does not sit in an initializer or argument list.
fn extract_cpp_src(rel: &str, src: &[u8], starts: &[usize]) -> Option<(Result, bool)> {
    parse_root(src, arborist_grammars::cpp::language(), |root| {
        let mut c = Cpp {
            b: Builder::new(rel),
            t_params: HashSet::default(),
            late_fields: Vec::new(),
            late_decls: Vec::new(),
            out_of_line: HashSet::default(),
            stub_ids: HashSet::default(),
            spec_ids: HashMap::default(),
            spec_types: HashSet::default(),
            late_enums: Vec::new(),
            late_globals: Vec::new(),
            ns: Vec::new(),
            nsp: Vec::new(),
            qual: String::new(),
            late_nested: VecDeque::new(),
            scope: String::new(),
            tpath: String::new(),
            qpath: String::new(),
            conditionals: cpp_conditionals(root, src),
            alias_scope: false,
        };

        c.cpp_items(root, src);
        c.cpp_string_tests(src);
        c.cpp_alias_facts(root, src);
        c.cpp_namespace_aliases(root, src);
        c.cpp_usings(root, src);
        c.cpp_flush_nested(root, src);
        c.cpp_reserve_stubs();
        c.cpp_flush_decls();
        c.cpp_flush_enums();
        c.cpp_flush_fields();
        c.cpp_flush_globals();
        (
            c.b.res,
            root.has_error() || !starts.iter().all(|&b| in_list(root, b)),
        )
    })
}

/// Upstream's check on a recovered group: the first `initializer_list`, `argument_list` or
/// `compound_statement` around byte `b` is not a `compound_statement`, and there is one.
fn in_list(root: Node<'_>, b: usize) -> bool {
    let mut n = root;
    while let Some(c) = (0..n.child_count())
        .filter_map(|i| n.child(i))
        .find(|c| c.start_byte() as usize <= b && b < c.end_byte() as usize)
    {
        n = c;
    }
    let mut n = Some(n);
    while let Some(x) = n {
        match x.kind() {
            "initializer_list" | "argument_list" => return true,
            "compound_statement" => return false,
            _ => n = x.parent(),
        }
    }
    false
}

/// Go `cppExportMacroRe` (`cpp.go:28`). Anchored: it runs only where a keyword starts, not over
/// the whole file.
static CPP_EXPORT_MACRO_RE: LazyLock<gostd::regexp::Regexp> = LazyLock::new(|| {
    gostd::regexp::Regexp::must_compile(
        r"^(?:class|struct)\s+((?:[A-Z][A-Z0-9_]*\s+)+)([A-Za-z_]\w*(?:\s+final)?\s*)([:{])",
    )
});

/// Upstream `_CPP_STRING_TEST_RE` (`extract.py:3523`): a doctest or Catch2 `TEST_CASE("name")`,
/// which the grammar reads as an ERROR.
static CPP_STRING_TEST_RE: LazyLock<gostd::regexp::Regexp> = LazyLock::new(|| {
    gostd::regexp::Regexp::must_compile(
        r#"(?m)^[ \t]*(?:TEST_CASE|TEST_CASE_TEMPLATE|SCENARIO)\s*\(\s*"((?:[^"\\]|\\.)+)""#,
    )
});

/// Whether a line of `src` may start a `CPP_STRING_TEST_RE` match; a text that is not UTF-8 may.
fn has_test_line(src: &[u8]) -> bool {
    std::str::from_utf8(src).map_or(true, |t| {
        t.split('\n').any(|l| {
            let l = l.trim_start_matches([' ', '\t']);
            l.starts_with("TEST_CASE") || l.starts_with("SCENARIO")
        })
    })
}

/// Go `blankCppExportMacros` (`cpp.go:36`): the ALL-CAPS export macros between `class`/`struct`
/// and the type name (`class Q_CORE_EXPORT Widget`) become spaces: the grammar otherwise reads
/// the macro as the type and the class as a function. Newlines are kept so offsets and line
/// numbers hold.
pub(crate) fn blank_cpp_export_macros(src: &[u8]) -> Vec<u8> {
    let mut out: Option<Vec<u8>> = None;
    let mut excluded = Excluded::new(src);
    let next = |kw: &[u8], from: usize| find(&src[from..], kw).map_or(src.len(), |i| from + i);
    let (mut ci, mut si) = (next(b"class", 0), next(b"struct", 0));
    let mut pos = 0;
    loop {
        if ci < pos {
            ci = next(b"class", pos);
        }
        if si < pos {
            si = next(b"struct", pos);
        }
        let p = ci.min(si);
        if p == src.len() {
            break;
        }
        pos = p + 1;
        // The \b the unanchored pattern began with.
        if p > 0 && (src[p - 1] == b'_' || src[p - 1].is_ascii_alphanumeric()) {
            continue;
        }
        let Some(m) = CPP_EXPORT_MACRO_RE.find_submatch_index(&src[p..]) else {
            continue;
        };
        let g = |i: usize| m[i].expect("group");
        let (m0, m1) = (g(0).0 + p, g(0).1 + p);
        let (m2, m3) = (g(1).0 + p, g(1).1 + p);
        let (m4, m5) = (g(2).0 + p, g(2).1 + p);
        let (m6, m7) = (g(3).0 + p, g(3).1 + p);
        pos = m1;
        // D-140: a keyword in a comment or literal starts no type.
        if excluded.has(p) {
            continue;
        }
        // `for (class API v : items)` is a variable, not a type.
        if gostd::strings::bytes_trim_space(&src[..m0]).ends_with(b"(") {
            continue;
        }
        // `class API v{1};` is a brace initialiser.
        let rest = gostd::strings::bytes_trim_space(&src[m7..]);
        if src[m6] == b'{' && !rest.is_empty() && b"0123456789\"'-".contains(&rest[0]) {
            continue;
        }
        let mut end = m3;
        // `class API WIDGET final :` has no lookahead: WIDGET is the name.
        if gostd::strings::bytes_trim_space(&src[m4..m5]) == b"final" {
            let t = gostd::strings::bytes_trim_space(&src[m2..m3]);
            end = m2
                + t.iter()
                    .rposition(|c| b" \t\r\n".contains(c))
                    .map_or(0, |i| i + 1);
        }
        let out = out.get_or_insert_with(|| src.to_vec());
        for c in &mut out[m2..end] {
            if *c != b'\r' && *c != b'\n' {
                *c = b' ';
            }
        }
    }
    out.unwrap_or_else(|| src.to_vec())
}

impl Cpp {
    /// Go `cppItems`: handles each item directly under n (a translation_unit or a namespace's
    /// declaration_list), recursing into nested namespaces.
    fn cpp_items(&mut self, n: Node<'_>, src: &[u8]) {
        let outer = self.alias_scope;
        let kind = n.kind();
        if kind != "template_declaration" && !kind.starts_with("preproc_") {
            self.alias_scope = matches!(kind, "translation_unit" | "declaration_list");
        }
        for (i, c) in (0..).zip(kids(n)) {
            // D-254: `J\ttag` for `struct tag {` whose body the parse left in pieces.
            if n.kind() == "ERROR"
                && matches!(c.kind(), "struct" | "union" | "enum")
                && let (Some(tag), Some(open)) = (n.child(i + 1), n.child(i + 2))
                && tag.kind() == "type_identifier"
                && open.kind() == "{"
            {
                let tag = node_text(tag, src);
                self.b.res.cpp_types.push(format!("J\t{tag}"));
            }
            match c.kind() {
                "function_definition" => self.cpp_func(c, n, src),
                "class_specifier" | "struct_specifier" | "union_specifier" | "enum_specifier" => {
                    self.cpp_type(c, src)
                }
                "declaration" => {
                    // A declaration that the parser recovered inside an ERROR names junk.
                    if !n.is_error() {
                        self.cpp_globals(c, src);
                    }
                    self.cpp_global_names(c, src);
                    self.cpp_static_decls(c, src);
                    self.cpp_elaborated(c, src);
                }
                "preproc_include" => self.cpp_include(c, src),
                "using_declaration" => self.cpp_using(c, src),
                "namespace_definition" => {
                    if let Some(body) = c.child_by_field_name("body") {
                        // `namespace a::b {` is one entry; an anonymous namespace adds none.
                        let name = cpp_name_text(c.child_by_field_name("name"), src);
                        let depth = self.ns.len();
                        let pdepth = self.nsp.len();
                        if name.is_empty() {
                            self.nsp.push("@anon".to_string());
                        } else {
                            self.nsp.extend(
                                node_text(c.child_by_field_name("name").unwrap(), src)
                                    .split("::")
                                    .map(str::to_string),
                            );
                        }
                        cpp_ns_fit(&mut self.nsp);
                        // `S\tpath`: a namespace declared in this file; `I\tpath` if inline.
                        let path = self.nsp.join("::");
                        if !path.is_empty() {
                            self.b.res.cpp_types.push(format!("S\t{path}"));
                            if node_text(c, src).starts_with("inline ") {
                                self.b.res.cpp_types.push(format!("I\t{path}"));
                            }
                        }
                        if !name.is_empty() {
                            self.ns.extend(
                                node_text(c.child_by_field_name("name").unwrap(), src)
                                    .split("::")
                                    .map(str::to_string),
                            );
                            cpp_ns_fit(&mut self.ns);
                        }
                        self.cpp_items(body, src);
                        self.ns.truncate(depth);
                        self.nsp.truncate(pdepth);
                    }
                }
                "template_declaration" => {
                    // Unwrap `template<...>` and re-dispatch on the templated item.
                    // Its parameters name no type while it lasts.
                    let inner = cpp_template_params(c, &self.t_params, src);
                    let outer = std::mem::replace(&mut self.t_params, inner);
                    self.cpp_items(c, src);
                    self.t_params = outer;
                }
                "preproc_if"
                | "preproc_ifdef"
                | "preproc_else"
                | "preproc_elif"
                | "preproc_elifdef"
                | "linkage_specification"
                | "declaration_list"
                | "ERROR" => self.cpp_items(c, src),
                "type_definition" => {
                    // `typedef struct S {...} T;` defines S.
                    if let Some(spec) = c.child_by_field_name("type")
                        && matches!(
                            spec.kind(),
                            "struct_specifier" | "union_specifier" | "enum_specifier"
                        )
                        && spec.child_by_field_name("body").is_some()
                    {
                        self.cpp_type(spec, src);
                    }
                    self.cpp_alias_nodes(c, src);
                    self.cpp_elaborated(c, src);
                    c_typedef(&mut self.b, c, src);
                }
                "alias_declaration" => self.cpp_alias_nodes(c, src),
                _ => {}
            }
        }
        self.alias_scope = outer;
    }

    /// D-171: `N\tname\ttarget` for each `using name = T;` and `typedef T name;` at namespace or
    /// file scope (not a class member or a function-local one, whose name is not corpus-wide):
    /// `target` is the receiver type of `T` (`~T` through a
    /// smart pointer), empty when it is not one type (a template alias).
    fn cpp_alias_facts(&mut self, root: Node<'_>, src: &[u8]) {
        let mut facts: Vec<String> = Vec::new();
        let mask = *CPP_ALIAS_KINDS.get().expect("register_kinds");
        let mut climber = Climber::new(root, Vec::new());
        walk_kinds(Some(root), mask, |n| {
            let alias = n.kind() == "alias_declaration";
            // A member, local or in-template alias is scoped: record it with no target, so a
            // namespace-scope alias of the same name is poisoned (two targets bind nothing).
            let ups = climber.climb(n);
            let scoped = ups.iter().any(|p| {
                matches!(
                    p.kind(),
                    "field_declaration_list" | "function_definition" | "compound_statement"
                )
            });
            let templ = scoped || (ups.first()).is_some_and(|p| p.kind() == "template_declaration");
            let mut t = n.child_by_field_name("type");
            if let Some(d) = t.filter(|d| d.kind() == "type_descriptor") {
                t = d.child_by_field_name("type");
            }
            let target = if templ {
                String::new()
            } else {
                self.cpp_decl_type(t, src)
            };
            let mut names: Vec<String> = Vec::new();
            if alias {
                names.push(cpp_name_text(n.child_by_field_name("name"), src));
            } else {
                for j in 0..n.child_count() {
                    if n.field_name_for_child(j) != Some("declarator") {
                        continue;
                    }
                    let mut cur = n.child(j);
                    while let Some(d) = cur
                        && d.kind() != "type_identifier"
                    {
                        cur = d.child_by_field_name("declarator");
                    }
                    if let Some(d) = cur {
                        names.push(node_text(d, src).into_owned());
                    }
                }
            }
            for name in names.into_iter().filter(|x| !x.is_empty()) {
                facts.push(format!("N\t{name}\t{target}"));
                // D-1143: a member or local alias of the name leaves `name::T` unsure.
                if scoped {
                    facts.push(format!("QB\t?::{name}\t"));
                }
            }
            true
        });
        for f in facts {
            if !self.b.res.cpp_types.contains(&f) {
                self.b.res.cpp_types.push(f);
            }
        }
    }

    /// D-140 (upstream 3bab267, b492c8f, 3c17545): a node, contained by the file, for each type
    /// name a namespace or file scope `using X = ...;` or `typedef` declares, so a reference to it
    /// lands on a declaration, not a stub. A member alias (`using value_type = T;`) is none, nor a
    /// same-name re-export (`using Bar = ns::Bar;`, `typedef struct Foo {..} Foo;`). A body-less
    /// `struct S` a typedef names is defined too (`typedef struct ctx ctx_t;`).
    fn cpp_alias_nodes(&mut self, n: Node<'_>, src: &[u8]) {
        if !self.alias_scope {
            return;
        }
        let mut target = n.child_by_field_name("type");
        // The tag a body-less typedef'd struct names, and the name the target ends in.
        let mut own: Vec<String> = Vec::new();
        if let Some(t) = target {
            if matches!(
                t.kind(),
                "struct_specifier" | "class_specifier" | "union_specifier" | "enum_specifier"
            ) {
                let tag = cpp_name_text(t.child_by_field_name("name"), src);
                if !tag.is_empty() {
                    if t.child_by_field_name("body").is_none()
                        && n.kind() == "type_definition"
                        && !self.b.seen.contains(&self.b.id(&[&tag]))
                    {
                        self.cpp_type(t, src);
                    }
                    own.push(tag);
                }
            }
            if t.kind() == "type_descriptor" {
                target = t.child_by_field_name("type");
            }
        }
        if let Some(mut t) = target
            && t.kind() == "qualified_identifier"
        {
            while t.kind() == "qualified_identifier" {
                match t.child_by_field_name("name") {
                    Some(x) => t = x,
                    None => break,
                }
            }
            if t.kind() == "template_type"
                && let Some(x) = t.child_by_field_name("name")
            {
                t = x;
            }
            own.push(node_text(t, src).into_owned());
        }
        let mut names: Vec<String> = Vec::new();
        if n.kind() == "alias_declaration" {
            names.push(cpp_name_text(n.child_by_field_name("name"), src));
        } else {
            for j in 0..n.child_count() {
                if n.field_name_for_child(j) != Some("declarator") {
                    continue;
                }
                let mut cur = n.child(j);
                while let Some(d) = cur
                    && d.kind() != "type_identifier"
                {
                    cur = d.child_by_field_name("declarator").or_else(|| {
                        (d.kind() == "parenthesized_declarator")
                            .then(|| d.named_child(0))
                            .flatten()
                    });
                }
                if let Some(d) = cur {
                    names.push(node_text(d, src).into_owned());
                }
            }
        }
        for name in names {
            if name.is_empty() || own.contains(&name) {
                continue;
            }
            own.push(name.clone());
            let id = self.b.id(&[&name]);
            if !self.b.seen.contains(&id) {
                self.b.def(&id, &name, &name, line(n));
            }
            let mut path = self.nsp.join("::");
            if !path.is_empty() {
                path.push_str("::");
            }
            self.b.res.cpp_types.push(format!("QN\t{id}\t{path}{name}"));
            // D-1143: what `name::T` can be looked up in.
            if let Some(t) = target.filter(|t| {
                matches!(
                    t.kind(),
                    "type_identifier" | "qualified_identifier" | "template_type"
                )
            }) {
                let t = cpp_fold_spaces(&node_text(t, src));
                self.b.res.cpp_types.push(format!("QB\t{path}{name}\t{t}"));
            }
        }
    }

    /// Beyond upstream (graphify-rs-a9n.19): a node, contained by the file, for each variable a
    /// namespace or file scope `declaration` declares (`constexpr int N = 8;`, `int g;`,
    /// `extern int e;`), each name of a structured binding. A prototype (`int f(int);`,
    /// `void (*signal(int))(int);`) is no variable, and a variable is no call target, so it
    /// registers no definition; a declaration with a syntax error gives none. The node is
    /// emitted once the whole file is read (`cpp_flush_globals`).
    fn cpp_globals(&mut self, n: Node<'_>, src: &[u8]) {
        // A damaged declaration names junk.
        if n.has_error() {
            return;
        }
        for i in 0..n.child_count() {
            let Some(d) = n.child(i) else { continue };
            if n.field_name_for_child(i) != Some("declarator")
                || cpp_is_method_decl(Some(d))
                || cpp_returns_function_pointer(d)
            {
                continue;
            }
            for (name, _) in cpp_bound_names(d, src) {
                if !name.is_empty() {
                    let mut parts = self.ns.clone();
                    parts.push(name.clone());
                    self.late_globals.push(LateGlobal {
                        parts,
                        name,
                        loc: line(d),
                    });
                }
            }
        }
    }

    /// Emits the variables once the file is read. A variable never takes the id of another node,
    /// whichever came first (`int x;` beside `bool x_var() {...}`): `make_id(stem, ns..., name,
    /// "var")`, then `..., "var", "2"`. The namespaces keep `a::x` and `b::x` apart.
    fn cpp_flush_globals(&mut self) {
        let mut done: HashSet<Vec<String>> = HashSet::default();
        for g in std::mem::take(&mut self.late_globals) {
            if !done.insert(g.parts.clone()) {
                continue;
            }
            let mut parts: Vec<&str> = g.parts.iter().map(String::as_str).collect();
            parts.push("var");
            let id = (1..)
                .map(|n| {
                    let mut p = parts.clone();
                    let num = n.to_string();
                    if n > 1 {
                        p.push(&num);
                    }
                    self.b.plain_id(&p)
                })
                .find(|id| !self.b.seen.contains(id) && !self.stub_ids.contains(id))
                .expect("unbounded range");
            self.b.add_node(&id, &g.name, g.loc);
            self.b.res.rust_only.push(id.clone());
            self.b.contains(&id, g.loc);
        }
    }

    /// Go `cppFunc`: records a free function (or an out-of-line method definition such as
    /// `Server::start`). Out-of-line definitions whose declarator names a scope are scoped under
    /// that type so they share the type's method node.
    fn cpp_func(&mut self, n: Node<'_>, parent: Node<'_>, src: &[u8]) {
        let (mut scope, mut name) = cpp_declarator_name(n.child_by_field_name("declarator"), src);
        let spec = cpp_specialization(n, parent, src);
        // #932: `void Box<int>::f() {..}` is a member of the specialization `Box<int>`.
        let spec_scope = self.cpp_spec_scope(n, parent, src);
        if let Some(s) = &spec_scope {
            scope.clone_from(s);
        }
        if name.is_empty() && spec.is_none() {
            return;
        }
        if !scope.is_empty() {
            let scope_name = scope.clone();
            let class = match &spec_scope {
                Some(s) => s,
                None => scope.rsplit("::").next().unwrap_or(&scope),
            };
            self.out_of_line.insert((class.to_string(), name.clone()));
            let mid = self.b.id(&[&scope, &name]);
            // D-203: upstream labels the out-of-line definition of a constructor or destructor
            // `Scope::name()` (the class body makes no method of them). An ordinary method
            // keeps `Scope.name()` (D-180).
            let ctor = name.starts_with('~') || cpp_base_name(class) == name;
            let sep = if ctor { "::" } else { "." };
            self.b
                .add_node(&mid, &format!("{scope}{sep}{name}()"), line(n));
            // The full qualifier (`net::io` for `net::io::f`): the function lies there if it is a
            // namespace.
            self.qual = cpp_scope_chain(n.child_by_field_name("declarator"), src);
            if let Some(s) = &spec_scope {
                self.qual
                    .truncate(self.qual.rfind("::").map_or(0, |i| i + 2));
                self.qual.push_str(s);
            }
            // B12: a definition of a member a header declares may fold into the declaration
            // (`Y` facts, see `cpp_resolve`). Every one counts, also where the file declares
            // the class: the resolver drops those of a file that defines it.
            let sig = cpp_member_sig(n, Some(parent), &self.conditionals, src);
            let ns = self.nsp.join("::");
            self.b
                .res
                .cpp_types
                .push(format!("Y\tf\t{mid}\t{ns}\t{}\t{name}\t{sig}", self.qual));
            let type_id = self.b.id(&[&scope]);
            if !self.b.seen.contains(&type_id) {
                // class is in a header: Resolve finds it
                self.b.contains(&mid, line(n));
                self.b.res.defs.push(Def {
                    id: (&mid).into(),
                    name: name.into(),
                    file: (&self.b.file).into(),
                    owner: scope.into(),
                    ..Def::default()
                });
                self.cpp_signature(&mid, n, src);
                let parts = cpp_bodies(n);
                self.cpp_record_types(&mid, n, &scope_name, &parts, src);
                self.cpp_calls(n, &parts, &mid, src);
                self.qual.clear();
                return;
            }
            self.b.res.edges.push(Edge {
                source: type_id.into(),
                target: (&mid).into(),
                // #311 (D-167): a method of the type; upstream makes no constructor node.
                relation: if ctor {
                    Relation::CONTAINS
                } else {
                    Relation::METHOD
                },
                confidence: Confidence::EXTRACTED,
                source_file: self.b.src,
                source_location: line(n),
                ..Edge::default()
            });
            self.b.res.defs.push(Def {
                id: (&mid).into(),
                name: name.into(),
                file: (&self.b.file).into(),
                ..Def::default()
            });
            self.cpp_signature(&mid, n, src);
            let parts = cpp_bodies(n);
            self.cpp_record_types(&mid, n, &scope_name, &parts, src);
            self.cpp_calls(n, &parts, &mid, src);
            self.qual.clear();
            return;
        }
        // #848: a specialization has its own id and is named with its arguments. A call site
        // names `f` also for `f<0>()`, so no call binds to it, and it cannot take the calls,
        // the facts or the namespace of its primary.
        let id = match spec {
            Some((base, args)) => {
                name = format!("{base}{args}");
                // One node per name, as for overloads: an id probe per repeat is quadratic.
                match self.spec_ids.get(&name) {
                    Some(id) => id.clone(),
                    None => {
                        let id = self.cpp_free_id(&[&base, &args, "spec"], "dup");
                        // Claimed, so a later `void f_int_spec()` is salted and stays a node.
                        let id = self.b.claim(id, &name);
                        self.spec_ids.insert(name.clone(), id.clone());
                        id
                    }
                }
            }
            None => self.b.id(&[&name]),
        };
        self.b.def(&id, &name, &format!("{name}()"), line(n));
        let parts = cpp_bodies(n);
        self.cpp_record_types(&id, n, "", &parts, src);
        self.cpp_signature(&id, n, src);
        // A `static` function has internal linkage, like a function of an anonymous namespace.
        if (0..n.child_count()).any(|i| {
            n.child(i).is_some_and(|c| {
                c.kind() == "storage_class_specifier" && node_text(c, src) == "static"
            })
        }) {
            self.qual = "@anon".to_string();
        }
        self.cpp_calls(n, &parts, &id, src);
        self.qual.clear();
    }

    /// #932: the name of the specialization that the out-of-line member definition `n` is of
    /// (`Box<int>` for `void Box<int>::f() {..}`), when the file defines it. With no `template`
    /// before it, it can also be one of another file; the resolver takes the primary when none is.
    /// `template <> void Box<int>::f() {..}` is a member of the primary.
    fn cpp_spec_scope(&self, n: Node<'_>, parent: Node<'_>, src: &[u8]) -> Option<String> {
        let mut d = n.child_by_field_name("declarator")?;
        while d.kind() != "qualified_identifier" {
            d = d
                .child_by_field_name("declarator")
                .or_else(|| first_named(d))?;
        }
        while let Some(x) = d.child_by_field_name("name")
            && x.kind() == "qualified_identifier"
        {
            d = x;
        }
        let full = cpp_template_name(d.child_by_field_name("scope"), src)?;
        if self.spec_types.contains(&full) {
            return Some(full);
        }
        let primary = cpp_base_name(&full);
        (parent.kind() != "template_declaration"
            && !self.b.seen.contains(&self.b.plain_id(&[primary])))
        .then_some(full)
    }

    /// Go `cppSignature`: records a references edge from the function id to the types its
    /// return type and its parameters name.
    fn cpp_signature(&mut self, id: &str, func: Node<'_>, src: &[u8]) {
        sig_types(func, |t| self.cpp_type_refs(id, Some(t), src, line(func)));
    }

    /// Go `cppTypeRefs`: records a references edge from id to the type t names and to its
    /// template arguments. `struct S` and a primitive type give nothing, and a template
    /// parameter in scope names no type.
    fn cpp_type_refs(&mut self, id: &str, t: Option<Node<'_>>, src: &[u8], loc: Loc) {
        self.cpp_type_refs_in(id, t, src, loc, "");
    }

    /// `cpp_type_refs` for a name written with the qualifier `q` (D-1141): `a::b` for
    /// `a::b::T`, and `std` for every `std::` name, which gets a stub of its own (0gc.79).
    fn cpp_type_refs_in(&mut self, id: &str, t: Option<Node<'_>>, src: &[u8], loc: Loc, q: &str) {
        let Some(t) = t else { return };
        match t.kind() {
            "type_identifier" => {
                let name = node_text(t, src);
                if !self.t_params.contains(&*name) && !self.dialect_qualifier(&name) {
                    if q.is_empty() {
                        self.b.ref_(id, &name, "references", false, loc);
                    } else {
                        self.b.ref_q(id, &name, "references", q, loc);
                    }
                }
            }
            "qualified_identifier" => {
                let text = node_text(t, src);
                let std = q == "std" || text.trim_start_matches("::").starts_with("std::");
                // A scope that is no plain name (`T::x`, `decltype(v)::x`) leaves the tail bare.
                let (mut name, mut scopes, mut plain) = (t, Vec::new(), true);
                while name.kind() == "qualified_identifier" {
                    if let Some(s) = name.child_by_field_name("scope") {
                        match self.cpp_scope_name(s, src) {
                            Some(s) => scopes.push(s),
                            None => plain = false,
                        }
                    }
                    let Some(next) = name.child_by_field_name("name") else {
                        return;
                    };
                    name = next;
                }
                let q = if std {
                    "std".to_string()
                } else if plain {
                    scopes.join("::")
                } else {
                    String::new()
                };
                self.cpp_type_refs_in(id, Some(name), src, loc, &q);
            }
            "template_type" => {
                self.cpp_type_refs_in(id, t.child_by_field_name("name"), src, loc, q);
                self.cpp_template_args(id, t, src, loc);
            }
            _ => {}
        }
    }

    /// D-1141: a scope of a qualified type name. A specialization keeps its arguments
    /// (`Traits<int>`), one that names a template parameter does not; `None` for a template
    /// parameter and for no plain name.
    fn cpp_scope_name(&self, s: Node<'_>, src: &[u8]) -> Option<String> {
        let param = |w: &str| self.t_params.contains(w);
        match s.kind() {
            "namespace_identifier" | "type_identifier" => {
                let s = node_text(s, src);
                (!param(&s)).then(|| s.into_owned())
            }
            "template_type" => match cpp_template_name(Some(s), src) {
                Some(full) if !cpp_words(&full).any(param) => Some(full),
                _ => s
                    .child_by_field_name("name")
                    .map(|n| node_text(n, src).into_owned()),
            },
            _ => None,
        }
    }

    /// D-1141, upstream `_cpp_namespace_aliases`: `N::T` with `namespace N = a::b;` anywhere in
    /// the file is `a::b::T`. An alias with two targets stays as written.
    fn cpp_namespace_aliases(&mut self, root: Node<'_>, src: &[u8]) {
        let mut found: HashMap<String, Option<String>> = HashMap::default();
        walk(Some(root), |n| {
            if n.kind() != "namespace_alias_definition" {
                return true;
            }
            let Some(name) = n.child_by_field_name("name") else {
                return false;
            };
            let target = (0..n.named_child_count())
                .filter_map(|i| n.named_child(i))
                .find(|c| {
                    c.start_byte() > name.start_byte()
                        && matches!(
                            c.kind(),
                            "namespace_identifier" | "nested_namespace_specifier"
                        )
                });
            if let Some(t) = target {
                let t = gostd::strings::fields(&node_text(t, src)).concat();
                let t = t.trim_start_matches(':').to_string();
                let old = found
                    .entry(node_text(name, src).into_owned())
                    .or_insert_with(|| Some(t.clone()));
                if old.as_ref() != Some(&t) {
                    *old = None;
                }
            }
            false
        });
        if found.is_empty() {
            return;
        }
        for r in &mut self.b.res.type_refs {
            if r.relation != "references" || r.qual.is_empty() {
                continue;
            }
            let mut q = r.qual.to_string();
            // Chained aliases; the bound stops a cycle.
            for _ in 0..8 {
                let (head, rest) = q.split_at(q.find("::").unwrap_or(q.len()));
                let Some(Some(target)) = found.get(head) else {
                    break;
                };
                // Every reference holds a copy: a long target stays as written.
                if target.len() + rest.len() > CPP_QUALIFIER_MAX {
                    break;
                }
                q = format!("{target}{rest}");
            }
            if q == "std" || q.starts_with("std::") {
                q = "std".to_string();
            }
            r.qual = q.as_str().into();
        }
    }

    /// D-203, upstream `_CPP_DIALECT_TYPE_QUALIFIERS` (`engine.py:2973`): in a Metal or CUDA file
    /// the grammar reads a leading `kernel` / `__global__` as the declaration's type, and no
    /// reference is made to it. Keyed by extension: the words are plain identifiers in C++.
    fn dialect_qualifier(&self, name: &str) -> bool {
        const METAL: [&str; 10] = [
            "kernel",
            "vertex",
            "fragment",
            "device",
            "constant",
            "threadgroup",
            "threadgroup_imageblock",
            "thread",
            "ray_data",
            "object_data",
        ];
        const CUDA: [&str; 11] = [
            "__global__",
            "__device__",
            "__host__",
            "__shared__",
            "__constant__",
            "__managed__",
            "__restrict__",
            "__forceinline__",
            "__noinline__",
            "__grid_constant__",
            "__launch_bounds__",
        ];
        match crate::langfamily::lang_ext(&self.b.file)
            .to_ascii_lowercase()
            .as_str()
        {
            ".metal" => METAL.contains(&name),
            ".cu" | ".cuh" => CUDA.contains(&name),
            _ => false,
        }
    }

    /// Go `cppTemplateArgs`: records the types in the template arguments of t.
    fn cpp_template_args(&mut self, id: &str, t: Node<'_>, src: &[u8], loc: Loc) {
        let Some(args) = t.child_by_field_name("arguments") else {
            return;
        };
        for i in 0..args.named_child_count() {
            if let Some(a) = args.named_child(i)
                && a.kind() == "type_descriptor"
            {
                self.cpp_type_refs(id, a.child_by_field_name("type"), src, loc);
            }
        }
    }

    /// Go `cppType`: records a class/struct/union/enum and the methods inside its body. Inline
    /// methods appear as function_definition children of the field_declaration_list and are
    /// scoped under the type's name.
    fn cpp_type(&mut self, n: Node<'_>, src: &[u8]) {
        self.cpp_type_in(n, src, None);
    }

    /// D-197, upstream `_augment_cpp_string_tests` (`extract.py:3531`): a node labelled with the
    /// quoted name for each `TEST_CASE("name")` line, contained by the file.
    fn cpp_string_tests(&mut self, src: &[u8]) {
        // Few files have one, and the regexp steps over every byte.
        if !has_test_line(src) {
            return;
        }
        for m in CPP_STRING_TEST_RE.find_all_submatch_index(src, -1) {
            let (Some((at, _)), Some((a, z))) = (m[0], m[1]) else {
                continue;
            };
            let name = crate::detect::go_lossy(&src[a..z]);
            let loc =
                crate::model::line(src[..at].iter().filter(|&&c| c == b'\n').count() as i64 + 1);
            let id = self.b.id(&[&name]);
            if !self.b.seen.contains(&id) {
                self.b.add_node(&id, &format!("\"{name}\""), loc);
                self.b.contains(&id, loc);
            }
        }
    }

    /// D-197: upstream's walk reaches every `struct X` written in a declaration (a parameter, a
    /// return type, a variable's type, `struct W {..} w;`) outside a body, and makes the type node of a name that has
    /// none yet.
    fn cpp_elaborated(&mut self, decl: Node<'_>, src: &[u8]) {
        let mut specs = Vec::new();
        walk(Some(decl), |n| {
            if matches!(
                n.kind(),
                "compound_statement" | "field_declaration_list" | "enumerator_list"
            ) {
                return false;
            }
            if matches!(
                n.kind(),
                "class_specifier" | "struct_specifier" | "union_specifier" | "enum_specifier"
            ) {
                specs.push(n);
            }
            true
        });
        for s in specs {
            let name = cpp_name_text(s.child_by_field_name("name"), src);
            if !name.is_empty() && !self.b.seen.contains(&self.b.plain_id(&[&name])) {
                self.cpp_type(s, src);
            }
        }
    }

    /// `cpp_type`, for a type written in the body of the type with id key `outer` too: its id is
    /// scoped to that type, takes the first free one, and only the type contains it. Returns the
    /// id of the type node.
    fn cpp_type_in(&mut self, n: Node<'_>, src: &[u8], outer: Option<&str>) -> Option<String> {
        let mut name = cpp_name_text(n.child_by_field_name("name"), src);
        if name.is_empty() {
            return None;
        }
        // #932: `template <> class Box<int> {..}` is a type of its own, named with its arguments.
        if n.child_by_field_name("body").is_some()
            && let Some(full) = cpp_template_name(n.child_by_field_name("name"), src)
        {
            // A partial one: with its parameters as `\x01`, for `CppTypes::spec`.
            let glob = cpp_words(&full)
                .map(|w| if self.t_params.contains(w) { "\x01" } else { w })
                .collect::<String>();
            if glob != full {
                self.b.res.cpp_types.push(format!("E\t{glob}"));
            }
            self.spec_types.insert(full.clone());
            name = full;
        }
        let mut path = match outer {
            None => self.nsp.join("::"),
            Some(_) => bound_id(&self.tpath).into_owned(),
        };
        if !path.is_empty() {
            path.push_str("::");
        }
        path.push_str(&name);
        // D-1141: `class Widget::Impl {..}` is `Widget::Impl`, not `Impl`.
        let mut qpath = match outer {
            None => self.nsp.join("::"),
            Some(_) => bound_id(&self.qpath).into_owned(),
        };
        let mut written = n.child_by_field_name("name");
        // D-1230: `class Foo::Impl` is inside a class that is not around it here.
        if n.child_by_field_name("body").is_some()
            && written.is_some_and(|x| x.kind() == "qualified_identifier")
        {
            self.b.res.java_ovl.push("i ?".to_string());
        }
        while let Some(x) = written.filter(|x| x.kind() == "qualified_identifier") {
            if let Some(s) = x
                .child_by_field_name("scope")
                .and_then(|s| self.cpp_scope_name(s, src))
            {
                if !qpath.is_empty() {
                    qpath.push_str("::");
                }
                qpath.push_str(&s);
            }
            written = x.child_by_field_name("name");
        }
        if !qpath.is_empty() {
            qpath.push_str("::");
        }
        qpath.push_str(&name);
        let type_id = match outer {
            None => {
                let id = self.b.id(&[&name]);
                self.b.def(&id, &name, &name, line(n));
                // D-150: a plain class or struct at namespace scope, for `fold_forwards`.
                let path = self.nsp.join("::");
                if matches!(n.kind(), "class_specifier" | "struct_specifier")
                    && !path.contains("@anon")
                    && n.parent().is_some_and(|p| {
                        !matches!(p.kind(), "template_declaration" | "type_definition")
                    })
                    && !cpp_conditional(n, &self.conditionals)
                {
                    let k = if n.child_by_field_name("body").is_some() {
                        "H"
                    } else {
                        "W"
                    };
                    self.b
                        .res
                        .cpp_types
                        .push(format!("{k}\t{path}\t{name}\t{id}"));
                }
                id
            }
            Some(key) => {
                let id = self.cpp_free_id(&[key, &name], "type");
                self.b.add_node(&id, &name, line(n));
                self.b.res.defs.push(Def {
                    id: (&id).into(),
                    name: (&name).into(),
                    file: (&self.b.file).into(),
                    ..Def::default()
                });
                id
            }
        };

        // D-1141: the qualified name a written `A::T` is compared with.
        self.b.res.cpp_types.push(format!("QN\t{type_id}\t{qpath}"));

        for i in 0..n.named_child_count() {
            let Some(c) = n.named_child(i) else { continue };
            if c.kind() != "base_class_clause" {
                continue;
            }
            for j in 0..c.named_child_count() {
                let Some(mut base) = c.named_child(j) else {
                    continue;
                };
                if base.kind() == "access_specifier" {
                    continue;
                }
                // `: Base<Dep>` inherits Base and references Dep.
                let bname = cpp_name_text(Some(base), src);
                // A qualified base (`ext::Base`) is not the corpus class `Base`.
                let written = if base.kind() == "qualified_identifier" {
                    cpp_fold_spaces(&node_text(base, src))
                } else {
                    cpp_template_name(Some(base), src).unwrap_or_else(|| bname.clone())
                };
                self.b.res.cpp_types.push(format!("B\t{name}\t{written}"));
                // D-1143: the base of this class, by its full path.
                if !self.t_params.contains(&bname) {
                    self.b.res.cpp_types.push(format!("QB\t{qpath}\t{written}"));
                }
                if !self.t_params.contains(&bname) {
                    // The arguments: the base can be a specialization.
                    let args = if written.ends_with('>') { &written } else { "" };
                    self.b.ref_q(&type_id, &bname, "inherits", args, line(n));
                }
                if base.kind() == "qualified_identifier" {
                    match base.child_by_field_name("name") {
                        Some(x) => base = x,
                        None => continue,
                    }
                }
                if base.kind() == "template_type" {
                    self.cpp_template_args(&type_id, base, src, line(n));
                }
            }
        }

        if let Some(body) = n.child_by_field_name("body") {
            // Each definition of a class name, to tell a name defined twice from one defined once.
            self.b
                .res
                .cpp_types
                .push(format!("C\t{name}\t{}:{}", self.b.file, cpp_span(n).0));
            let key = outer.map_or_else(|| name.clone(), |k| format!("{}_{name}", bound_id(k)));
            // D-260: each definition of a class, by its full path.
            self.b.res.cpp_types.push(format!("K\t{path}"));
            let saved_path = std::mem::replace(&mut self.tpath, path);
            let saved_qpath = std::mem::replace(&mut self.qpath, qpath);
            let saved = std::mem::replace(&mut self.scope, key);
            if n.kind() == "enum_specifier" {
                self.cpp_enumerators(body, &type_id, src);
            }
            self.cpp_members(body, &type_id, &name, src);
            self.scope = saved;
            self.tpath = saved_path;
            self.qpath = saved_qpath;
        }
        Some(type_id)
    }

    /// Go `cppMembers`: records the inline methods directly under body, and those behind a
    /// preprocessor conditional in it.
    fn cpp_members(&mut self, body: Node<'_>, type_id: &str, name: &str, src: &[u8]) {
        for m in kids(body) {
            if m.kind().starts_with("preproc_") {
                self.cpp_members(m, type_id, name, src);
                continue;
            }
            if m.kind() == "field_declaration"
                && !cpp_is_method_decl(m.child_by_field_name("declarator"))
            {
                self.cpp_type_refs(type_id, m.child_by_field_name("type"), src, line(m));
            }
            if m.kind() == "field_declaration" {
                self.cpp_nested_type(m, type_id, src);
                self.cpp_fields(m, type_id, name, src);
                self.cpp_anon_fields(m, name, src);
            }
            // `template <class T> static T v;` is a variable template member.
            if m.kind() == "template_declaration" {
                for j in 0..m.named_child_count() {
                    if let Some(c) = m.named_child(j)
                        && matches!(c.kind(), "declaration" | "field_declaration")
                    {
                        self.cpp_fields(c, type_id, name, src);
                        self.cpp_method_decls(c, type_id, name, src);
                    }
                }
            }
            // A destructor or constructor declaration (`virtual ~T();`) is a `declaration`.
            if matches!(m.kind(), "field_declaration" | "declaration") {
                self.cpp_method_decls(m, type_id, name, src);
            }
            // D-197: `friend void f() {..}` defines a free function; upstream's walk has no
            // `friend_declaration` branch, so the function inside is a plain one.
            if m.kind() == "friend_declaration" {
                for j in 0..m.named_child_count() {
                    if let Some(c) = m.named_child(j)
                        && c.kind() == "function_definition"
                    {
                        self.cpp_func(c, m, src);
                    }
                }
            }
            // D-150: `template<class T> void Inline() {}` in the body is a method too; its
            // parameters name no type while it lasts.
            let tmpl = (m.kind() == "template_declaration")
                .then(|| {
                    (0..m.named_child_count())
                        .filter_map(|j| m.named_child(j))
                        .find(|c| c.kind() == "function_definition")
                })
                .flatten();
            let outer_params = tmpl.map(|_| {
                let inner = cpp_template_params(m, &self.t_params, src);
                std::mem::replace(&mut self.t_params, inner)
            });
            let m = tmpl.unwrap_or(m);
            if m.kind() != "function_definition" {
                continue;
            }
            self.cpp_member_def(m, type_id, name, src);
            if let Some(p) = outer_params {
                self.t_params = p;
            }
        }
    }

    /// One inline method `m` in the body of the type `name`.
    fn cpp_member_def(&mut self, m: Node<'_>, type_id: &str, name: &str, src: &[u8]) {
        let (_, mname) = cpp_declarator_name(m.child_by_field_name("declarator"), src);
        if mname.is_empty() {
            return;
        }
        let mid = self.b.id(&[&self.scope, &mname]);
        self.b.add_node(&mid, &format!("{name}.{mname}()"), line(m));
        let ctor = mname.starts_with('~') || mname == cpp_base_name(name);
        self.b.res.edges.push(Edge {
            source: type_id.into(),
            target: (&mid).into(),
            // #311 (D-167): a method of the type; upstream makes no constructor node.
            relation: if ctor {
                Relation::CONTAINS
            } else {
                Relation::METHOD
            },
            confidence: Confidence::EXTRACTED,
            source_file: self.b.src,
            source_location: line(m),
            ..Edge::default()
        });
        // Register under the bare method name so `x.method()` sites resolve.
        self.b.res.defs.push(Def {
            id: (&mid).into(),
            name: mname.into(),
            file: (&self.b.file).into(),
            ..Def::default()
        });
        self.cpp_signature(&mid, m, src);
        let parts = cpp_bodies(m);
        self.cpp_record_types(&mid, m, name, &parts, src);
        self.cpp_calls(m, &parts, &mid, src);
    }

    /// The class a declared type names, for the receiver of a member call: `T`, `T*`, `const T&`,
    /// `ns::T`, `T<A>` and `std::unique_ptr<T>` give `T`; `auto`, primitives and a template
    /// parameter give nothing. A smart pointer gives `~T`.
    fn cpp_decl_type(&self, t: Option<Node<'_>>, src: &[u8]) -> String {
        let Some(t) = t else { return String::new() };
        let name = match t.kind() {
            "type_identifier" => node_text(t, src).into_owned(),
            "qualified_identifier" => {
                let inner = self.cpp_decl_type(t.child_by_field_name("name"), src);
                // #493: the qualifier stays (`Left::Builder`); the resolver drops it unless two
                // classes share the name.
                return match t.child_by_field_name("scope") {
                    Some(sc)
                        if !inner.is_empty()
                            && !inner.starts_with('~')
                            && matches!(sc.kind(), "namespace_identifier" | "type_identifier") =>
                    {
                        format!("{}::{inner}", node_text(sc, src))
                    }
                    _ => inner,
                };
            }
            "struct_specifier" | "class_specifier" | "union_specifier" => {
                cpp_name_text(t.child_by_field_name("name"), src)
            }
            "template_type" => {
                let n = cpp_name_text(t.child_by_field_name("name"), src);
                if matches!(
                    n.as_str(),
                    "unique_ptr" | "shared_ptr" | "weak_ptr" | "scoped_ptr"
                ) && let Some(args) = t.child_by_field_name("arguments")
                    && let Some(a) = args.named_child(0)
                    && a.kind() == "type_descriptor"
                {
                    // `~T`: reached through `->` only, `p.reset()` is the smart pointer's own.
                    let inner = self.cpp_decl_type(a.child_by_field_name("type"), src);
                    return if inner.is_empty() || inner.starts_with('~') {
                        String::new()
                    } else {
                        format!("~{inner}")
                    };
                }
                if self.t_params.contains(&n) {
                    return String::new();
                }
                // #932: the arguments stay; the resolver drops them unless they name a
                // specialization.
                cpp_template_name(Some(t), src).unwrap_or(n)
            }
            _ => String::new(),
        };
        if self.t_params.contains(&name) {
            return String::new();
        }
        name
    }

    /// Records the declared types of the parameters and the locals of a function, and the class of
    /// a method, as `cpp_types` facts keyed by the function's node id. A local carries the lines
    /// it is visible in and the line it is declared on; a name the resolver cannot type (`auto`,
    /// a structured binding) is recorded without a type, so that it still hides a field of the
    /// same name. Lambda and `catch` parameters and range-for variables are locals too.
    fn cpp_record_types(
        &mut self,
        id: &str,
        func: Node<'_>,
        class: &str,
        parts: &[CppPart<'_>],
        src: &[u8],
    ) {
        if !class.is_empty() {
            self.b.res.cpp_types.push(format!("M\t{id}\t{class}"));
        }
        // (name, type, declared on, visible from, visible to); a parameter is declared on 0
        let mut vars: Vec<(String, String, u32, u32, u32)> = Vec::new();
        let (fs, fe) = cpp_span(func);
        let mut decl = func.child_by_field_name("declarator");
        while let Some(d) = decl
            && d.kind() != "function_declarator"
        {
            decl = d
                .child_by_field_name("declarator")
                .or_else(|| first_named(d));
        }
        if let Some(params) = decl.and_then(|d| d.child_by_field_name("parameters")) {
            for i in 0..params.named_child_count() {
                let Some(p) = params.named_child(i) else {
                    continue;
                };
                if p.kind() != "parameter_declaration" {
                    continue;
                }
                let t = self.cpp_decl_type(p.child_by_field_name("type"), src);
                if let Some(d) = p.child_by_field_name("declarator") {
                    vars.push((cpp_field_name(d, src), t, 0, fs, fe));
                }
            }
        }
        for local in parts.iter().flat_map(|(_, locals)| locals) {
            let n = local.node;
            match n.kind() {
                "declaration" => {
                    let t = self.cpp_decl_type(n.child_by_field_name("type"), src);
                    let (from, to) = local.scope().map_or((fs, fe), cpp_span);
                    for i in 0..n.child_count() {
                        if let Some(d) = n.child(i)
                            && n.field_name_for_child(i) == Some("declarator")
                        {
                            for (name, typed) in cpp_bound_names(d, src) {
                                let t = if typed { t.clone() } else { String::new() };
                                vars.push((name, t, cpp_span(n).0, from, to));
                            }
                        }
                    }
                }
                // A lambda or `catch` parameter.
                "parameter_declaration" => {
                    // Only the parameter list of a lambda or `catch` declares names in the body:
                    // a function type, a function pointer or a local class's method does not.
                    if !matches!(
                        local.ups,
                        [_, "catch_clause" | "lambda_expression", _]
                            | [
                                _,
                                "abstract_function_declarator" | "lambda_declarator",
                                "lambda_expression"
                            ]
                    ) {
                        continue;
                    }
                    let t = self.cpp_decl_type(n.child_by_field_name("type"), src);
                    let (from, to) = local.scope().map_or((fs, fe), cpp_span);
                    if let Some(d) = n.child_by_field_name("declarator") {
                        vars.push((cpp_field_name(d, src), t, from, from, to));
                    }
                }
                "for_range_loop" => {
                    let t = self.cpp_decl_type(n.child_by_field_name("type"), src);
                    let (from, to) = cpp_span(n);
                    if let Some(d) = n.child_by_field_name("declarator") {
                        for (name, typed) in cpp_bound_names(d, src) {
                            let t = if typed { t.clone() } else { String::new() };
                            vars.push((name, t, from, from, to));
                        }
                    }
                }
                _ => {}
            }
        }
        for (v, t, decl, from, to) in vars {
            if !v.is_empty() {
                self.b
                    .res
                    .cpp_types
                    .push(format!("V\t{id}\t{v}\t{t}\t{decl}\t{from}\t{to}"));
            }
        }
    }

    /// `T\tpath\tname` for a namespace-scope function declared `static` (`static void run();`):
    /// a later definition of it without `static` keeps the internal linkage.
    fn cpp_static_decls(&mut self, n: Node<'_>, src: &[u8]) {
        let is_static = (0..n.child_count()).any(|i| {
            n.child(i).is_some_and(|c| {
                c.kind() == "storage_class_specifier" && node_text(c, src) == "static"
            })
        });
        if !is_static {
            return;
        }
        for i in 0..n.child_count() {
            let Some(mut d) = n.child(i) else { continue };
            if n.field_name_for_child(i) != Some("declarator") {
                continue;
            }
            while matches!(
                d.kind(),
                "pointer_declarator" | "reference_declarator" | "parenthesized_declarator"
            ) {
                let Some(x) = d.child_by_field_name("declarator") else {
                    break;
                };
                d = x;
            }
            if d.kind() != "function_declarator" {
                continue;
            }
            let (scope, name) = cpp_declarator_name(Some(d), src);
            if scope.is_empty() && !name.is_empty() {
                let path = self.nsp.join("::");
                self.b.res.cpp_types.push(format!("T\t{path}\t{name}"));
            }
        }
    }

    /// The names a namespace-scope declaration declares (`extern Conn* g_conn;`): a global
    /// is another reading of a receiver name, so no local type is trusted beside it.
    fn cpp_global_names(&mut self, n: Node<'_>, src: &[u8]) {
        for i in 0..n.child_count() {
            let Some(d) = n.child(i) else { continue };
            if n.field_name_for_child(i) != Some("declarator") || cpp_is_method_decl(Some(d)) {
                continue;
            }
            for (name, _) in cpp_bound_names(d, src) {
                if !name.is_empty() {
                    self.b.res.cpp_types.push(format!("G\t{name}"));
                }
            }
        }
    }

    /// A node per enumerator of an `enum` / `enum class`, with a `case_of` edge from the enum.
    /// Upstream 0.9.127 `engine.py:8200-8249`.
    fn cpp_enumerators(&mut self, body: Node<'_>, enum_id: &str, src: &[u8]) {
        for e in named_kids(body) {
            if e.kind() != "enumerator" {
                continue;
            }
            let mname = cpp_name_text(e.child_by_field_name("name"), src);
            if !mname.is_empty() {
                self.late_enums.push(LateEnum {
                    enum_id: enum_id.to_string(),
                    name: mname,
                    loc: line(e),
                });
            }
        }
    }

    /// Emits the enumerators once the file is read. A member is scoped to the id of its own enum
    /// (so `A::Kind::X` and `B::Kind::X` are two nodes) and never takes the id of another node:
    /// `make_id(enum id, name)`, then `..., "variant"`, `..., "variant", "2"`.
    fn cpp_flush_enums(&mut self) {
        let mut done: HashSet<(String, String)> = HashSet::default();
        for en in std::mem::take(&mut self.late_enums) {
            if !done.insert((en.enum_id.clone(), en.name.clone())) {
                continue;
            }
            let mid = self.cpp_free_id_with(&|p| make_id(p), &[&en.enum_id, &en.name], "variant");
            self.b.add_node(&mid, &en.name, en.loc);
            self.b.res.edges.push(Edge {
                source: en.enum_id.into(),
                target: mid.into(),
                relation: Relation::CASE_OF,
                confidence: Confidence::EXTRACTED,
                source_file: self.b.src,
                source_location: en.loc,
                ..Edge::default()
            });
        }
    }

    /// A class, struct, union or enum written in a class body (`struct Inner {...};`): its own
    /// type node, contained by the enclosing type. Upstream `engine.py:11663-11689`.
    fn cpp_nested_type(&mut self, m: Node<'_>, outer_id: &str, src: &[u8]) {
        let Some(spec) = m.child_by_field_name("type") else {
            return;
        };
        if !matches!(
            spec.kind(),
            "class_specifier" | "struct_specifier" | "union_specifier" | "enum_specifier"
        ) || spec.child_by_field_name("body").is_none()
        {
            return;
        }
        let iname = cpp_name_text(spec.child_by_field_name("name"), src);
        if iname.is_empty() {
            return;
        }
        // Read at the end of the file: every method and type has its node by then, so the
        // nested type steps aside from any of them whichever came first.
        self.late_nested.push_back(LateNested {
            outer_id: outer_id.to_string(),
            outer_key: self.scope.clone(),
            outer_path: self.tpath.clone(),
            outer_qpath: self.qpath.clone(),
            start: spec.start_byte(),
            end: spec.end_byte(),
            t_params: self.t_params.clone(),
        });
    }

    /// A method declared without a body (`void put(int);`, `virtual Row f() = 0;`): a node, a
    /// `contains` edge from the class, and a bodiless definition for resolution. Upstream
    /// `engine.py:11699-11721`.
    fn cpp_method_decls(&mut self, m: Node<'_>, type_id: &str, owner: &str, src: &[u8]) {
        for i in 0..m.child_count() {
            let Some(d) = m.child(i) else { continue };
            if m.field_name_for_child(i) != Some("declarator") || !cpp_is_method_decl(Some(d)) {
                continue;
            }
            let (_, mname) = cpp_declarator_name(Some(d), src);
            if mname.is_empty() {
                continue;
            }
            self.late_decls.push(LateDecl {
                type_id: type_id.to_string(),
                owner: owner.to_string(),
                key: self.scope.clone(),
                path: self.tpath.clone(),
                name: mname,
                loc: line(d),
                sig: cpp_member_sig(m, m.parent(), &self.conditionals, src),
            });
        }
    }

    /// Emits the method declarations once the file is read. A declaration never takes the id of
    /// another node, whichever came first (`Node::visit();` beside a later `node_visit()`): it
    /// tries `make_id(stem, class, name)`, then `...decl`, `...decl_2`. A node of the same label
    /// there (an overload, or the inline definition) is the node already. `Counter();` and
    /// `~Counter();` normalise to one id: the second is its own node (`...dtor`).
    fn cpp_flush_decls(&mut self) {
        // The id of the node of the declarations, `None` when they must not fold.
        let mut done: HashMap<(String, String), Option<String>> = HashMap::default();
        for d in std::mem::take(&mut self.late_decls) {
            let key = (d.type_id.clone(), d.name.clone());
            if let Some(mid) = done.get(&key) {
                // An overload: one more declaration of the same node.
                if let Some(mid) = mid {
                    self.b
                        .res
                        .cpp_types
                        .push(format!("Y\td\t{mid}\t{}\t{}\t{}", d.path, d.name, d.sig));
                }
                continue;
            }
            let label = format!("{}.{}()", d.owner, d.name);
            let out_of_line = self
                .out_of_line
                .contains(&(d.owner.clone(), d.name.clone()));
            let plain = self.b.plain_id(&[&d.key, &d.name]);
            // D-203: an out-of-line constructor or destructor is labelled `Owner::name()`.
            let scoped = format!("{}::{}()", d.owner, d.name);
            if self
                .b
                .res
                .nodes
                .iter()
                .any(|n| n.id == plain && (n.label == label || n.label == scoped))
            {
                // A body in this file is the node. The overloads declared beside an in-class
                // body can still be defined elsewhere. Not so if the node can be that of
                // another class of this name (the id ignores the namespace), or if the file
                // defines the member outside the class: `#ifdef` can make that one of two
                // alternatives.
                let other_class = self.b.res.cpp_types.iter().any(|f| {
                    f.strip_prefix("K\t")
                        .is_some_and(|p| p != d.path && p.rsplit("::").next() == Some(&d.owner))
                });
                let mid = (!other_class && !out_of_line).then_some(plain);
                if let Some(mid) = &mid {
                    self.b
                        .res
                        .cpp_types
                        .push(format!("Y\td\t{mid}\t{}\t{}\t{}", d.path, d.name, d.sig));
                }
                done.insert(key, mid);
                continue;
            }
            let ctor_or_dtor = d.name.starts_with('~') || d.name == cpp_base_name(&d.owner);
            let mid = self.cpp_free_id(
                &[&d.key, &d.name],
                if ctor_or_dtor { "dtor" } else { "decl" },
            );
            self.b.add_node(&mid, &label, d.loc);
            self.b.res.cpp_types.push(format!("M\t{mid}\t{}", d.owner));
            // A body outside the class is missed above when names differ by case only.
            let fold = (!out_of_line).then(|| mid.clone());
            if let Some(mid) = &fold {
                self.b
                    .res
                    .cpp_types
                    .push(format!("Y\td\t{mid}\t{}\t{}\t{}", d.path, d.name, d.sig));
            }
            done.insert(key, fold);
            self.b.res.edges.push(Edge {
                source: d.type_id.into(),
                target: (&mid).into(),
                // #311 (D-167): a method of the type; upstream makes no constructor node.
                relation: if ctor_or_dtor {
                    Relation::CONTAINS
                } else {
                    Relation::METHOD
                },
                confidence: Confidence::EXTRACTED,
                source_file: self.b.src,
                source_location: d.loc,
                ..Edge::default()
            });
            self.b.res.defs.push(Def {
                id: mid.into(),
                name: d.name.into(),
                file: (&self.b.file).into(),
                is_abstract: true,
                ..Def::default()
            });
        }
    }

    /// The fields of an anonymous union or struct member belong to the enclosing class: each is
    /// recorded as a field fact only (no node), so a field of that name hides a base field.
    fn cpp_anon_fields(&mut self, m: Node<'_>, owner: &str, src: &[u8]) {
        let Some(spec) = m.child_by_field_name("type") else {
            return;
        };
        if !matches!(spec.kind(), "union_specifier" | "struct_specifier")
            || spec.child_by_field_name("name").is_some()
            || m.child_by_field_name("declarator").is_some()
        {
            return;
        }
        let Some(body) = spec.child_by_field_name("body") else {
            return;
        };
        // The members, also those inside a preprocessor block of the body (as cpp_members reads).
        let mut decls = Vec::new();
        let mut stack = vec![body];
        while let Some(b) = stack.pop() {
            for f in named_kids(b) {
                if f.kind() == "field_declaration" {
                    decls.push(f);
                } else if f.kind().starts_with("preproc_") {
                    stack.push(f);
                }
            }
        }
        for f in decls {
            for j in 0..f.child_count() {
                let Some(d) = f.child(j) else { continue };
                if f.field_name_for_child(j) != Some("declarator") || cpp_is_method_decl(Some(d)) {
                    continue;
                }
                let fname = cpp_field_name(d, src);
                if !fname.is_empty() {
                    self.b.res.cpp_types.push(format!("F\t{owner}\t{fname}\t"));
                }
            }
            self.cpp_anon_fields(f, owner, src);
        }
    }

    /// Upstream 0.9.127 `engine.py:11651`: a node and a `defines` edge from the class for each
    /// data member a `field_declaration` declares (`int a, *b;`, `static int n;`, `T (*cb)(int);`).
    /// A method declaration is not a field.
    fn cpp_fields(&mut self, m: Node<'_>, type_id: &str, owner: &str, src: &[u8]) {
        for i in 0..m.child_count() {
            let Some(d) = m.child(i) else { continue };
            if m.field_name_for_child(i) != Some("declarator") || cpp_is_method_decl(Some(d)) {
                continue;
            }
            // `int Q::*pm;` parses as the field `Q` followed by an ERROR: a pointer to member.
            // D-197: that is a lone `:` ERROR; the one of `Q_OBJECT public: Foo()` holds nodes and
            // leaves `public` a field.
            if m.child(i + 1)
                .is_some_and(|x| x.is_error() && x.named_child_count() == 0)
            {
                continue;
            }
            let fname = cpp_field_name(d, src);
            if fname.is_empty() {
                continue;
            }
            // Every field name is recorded, a type that is not known as `""`: a name beside a
            // local is another reading of it.
            let ftype = self.cpp_decl_type(m.child_by_field_name("type"), src);
            self.b
                .res
                .cpp_types
                .push(format!("F\t{owner}\t{fname}\t{ftype}"));
            self.late_fields.push(LateField {
                type_id: type_id.to_string(),
                owner: self.scope.clone(),
                name: fname,
                loc: line(d),
            });
        }
    }

    /// Reserves the id of the stub node of every type the file names (`Router_base` in
    /// `class Router : public Router_base`): resolve makes it after this pass, from the same
    /// `make_id(stem, Name)` a definition of the type has, and a node with that id owns it.
    fn cpp_reserve_stubs(&mut self) {
        let ids: Vec<String> = self
            .b
            .res
            .type_refs
            .iter()
            .filter(|t| t.stub)
            .map(|t| self.b.plain_id(&[&t.name]))
            .collect();
        self.stub_ids.extend(ids);
    }

    /// Reads the nested types once the file is read (one may hold another).
    fn cpp_flush_nested(&mut self, root: Node<'_>, src: &[u8]) {
        if self.late_nested.is_empty() {
            return;
        }
        // One walk for all: to go down from the root for each reads its siblings again.
        let mut specs: HashMap<(u32, u32), Node<'_>> = HashMap::default();
        let mask = *CPP_TYPE_KINDS.get().expect("register_kinds");
        walk_kinds(Some(root), mask, |n| {
            specs.entry((n.start_byte(), n.end_byte())).or_insert(n);
            true
        });
        while let Some(ln) = self.late_nested.pop_front() {
            let Some(&spec) = specs.get(&(ln.start, ln.end)) else {
                continue;
            };
            let t = std::mem::replace(&mut self.t_params, ln.t_params);
            self.tpath = ln.outer_path;
            self.qpath = ln.outer_qpath;
            let inner = self.cpp_type_in(spec, src, Some(&ln.outer_key));
            self.t_params = t;
            if let Some(inner_id) = inner {
                self.b.res.edges.push(Edge {
                    source: ln.outer_id.into(),
                    target: inner_id.into(),
                    relation: Relation::CONTAINS,
                    confidence: Confidence::EXTRACTED,
                    source_file: self.b.src,
                    source_location: line(spec),
                    ..Edge::default()
                });
            }
        }
    }

    /// Emits the data members once the file is read. A field never takes the id of another
    /// node, whichever came first (`value_` beside `value()`, `Dev::ops` beside a later
    /// `struct Dev_ops`): it tries `make_id(stem, class, name)`, then `...field`, `...field_2`.
    /// A (class, name) pair seen twice (a class in both branches of an `#if`) is one node.
    fn cpp_flush_fields(&mut self) {
        let mut done: HashSet<(String, String)> = HashSet::default();
        for f in std::mem::take(&mut self.late_fields) {
            if !done.insert((f.type_id.clone(), f.name.clone())) {
                continue;
            }
            let fid = self.cpp_free_id(&[&f.owner, &f.name], "field");
            self.b.add_node(&fid, &f.name, f.loc);
            self.b.res.edges.push(Edge {
                source: f.type_id.into(),
                target: fid.into(),
                relation: rel("defines"),
                confidence: Confidence::EXTRACTED,
                source_file: self.b.src,
                source_location: f.loc,
                ..Edge::default()
            });
        }
    }

    /// The first of `parts`, `parts + suffix`, `parts + suffix + 2`, ... that no node has.
    fn cpp_free_id(&self, parts: &[&str], suffix: &str) -> String {
        self.cpp_free_id_with(&|p| self.b.plain_id(p), parts, suffix)
    }

    /// `cpp_free_id` for ids made by `mk` (`make_id` without the file stem, for a key that
    /// already holds it).
    fn cpp_free_id_with(
        &self,
        mk: &dyn Fn(&[&str]) -> String,
        parts: &[&str],
        suffix: &str,
    ) -> String {
        let mut p = parts.to_vec();
        std::iter::once(mk(&p))
            .chain({
                p.push(suffix);
                std::iter::once(mk(&p))
            })
            .chain((2..).map(|n| {
                let num = n.to_string();
                let mut q = p.clone();
                q.push(&num);
                mk(&q)
            }))
            .find(|id| !self.b.seen.contains(id) && !self.stub_ids.contains(id))
            .expect("unbounded range")
    }

    /// Go `cppInclude`: records the included header. `#include "x.h"` records the path without
    /// quotes; `#include <x>` records the bare header name.
    fn cpp_include(&mut self, n: Node<'_>, src: &[u8]) {
        let Some(p) = n.child_by_field_name("path") else {
            return;
        };
        let text = node_text(p, src);
        let mut spec: &str = &text;
        match p.kind() {
            "string_literal" => {
                if cpp_conditional(n, &self.conditionals) {
                    // D-150: a conditional include proves no forward declaration.
                    self.b
                        .res
                        .cpp_types
                        .push(format!("Z\t{}", trim_delims(spec, b'"', b'"')));
                }
                self.b.imp_rel(trim_delims(spec, b'"', b'"'), line(n));
                return;
            }
            "system_lib_string" => spec = trim_delims(spec, b'<', b'>'),
            _ => {}
        }
        self.b.imp(spec, line(n));
    }

    /// Go `cppUsing`: records a `using` declaration's qualified path as an import.
    fn cpp_using(&mut self, n: Node<'_>, src: &[u8]) {
        // D-203: upstream makes no import of a `using` in a CUDA or Metal file.
        if matches!(
            crate::langfamily::lang_ext(&self.b.file)
                .to_ascii_lowercase()
                .as_str(),
            ".metal" | ".cu" | ".cuh"
        ) {
            return;
        }
        for c in kids(n) {
            if c.kind() == "identifier" || c.kind() == "qualified_identifier" {
                let name = node_text(c, src);
                self.b.imp(&name, line(n));
                return;
            }
        }
    }

    /// Every namespace alias and every `using` outside a function body, as facts for the
    /// namespace filter of a bare call: `A\talias\ttarget` for `namespace alias = a::b;`, and
    /// `U\tname\tscope\tkind` for a `using`: the name as written, the scope ("" at file level, the
    /// full path of a namespace block, `f:id` in a function body) and the kind (`d` for `using
    /// namespace N;`, `f` for `using N::f;`). A `using` in a class body names no scope. A `using`
    /// in a function body is read by `cpp_calls`.
    fn cpp_usings(&mut self, root: Node<'_>, src: &[u8]) {
        let mask = *CPP_USING_KINDS.get().expect("register_kinds");
        let mut climber = Climber::new(root, Vec::new());
        walk_kinds(Some(root), mask, |c| {
            self.cpp_using_facts(c, src, || {
                let mut path: Vec<String> = Vec::new();
                for p in climber.climb(c).iter().rev() {
                    match p.kind() {
                        "function_definition"
                        | "class_specifier"
                        | "struct_specifier"
                        | "union_specifier" => return None,
                        "namespace_definition" => {
                            let n = cpp_name_text(p.child_by_field_name("name"), src);
                            let full = p
                                .child_by_field_name("name")
                                .map(|x| node_text(x, src))
                                .unwrap_or_default();
                            if n.is_empty() {
                                path.push("@anon".to_string());
                            } else {
                                path.extend(full.split("::").map(str::to_string));
                            }
                        }
                        _ => {}
                    }
                }
                cpp_ns_fit(&mut path);
                Some(path.join("::"))
            });
            true
        });
    }

    /// The facts of one `using` or namespace alias node `c`; `scope` gives the scope of a `using`,
    /// or `None` for none.
    fn cpp_using_facts(&mut self, c: Node<'_>, src: &[u8], scope: impl FnOnce() -> Option<String>) {
        let name = c.child_by_field_name("name");
        let is_using = c.kind() == "using_declaration";
        let scope = if is_using {
            let Some(sc) = scope() else { return };
            Some(sc)
        } else {
            None
        };
        for i in 0..c.child_count() {
            let Some(k) = c.child(i) else { continue };
            if !matches!(
                k.kind(),
                "identifier" | "qualified_identifier" | "namespace_identifier"
            ) || Some(k) == name
            {
                continue;
            }
            let written = node_text(k, src);
            let fact = match &scope {
                Some(sc) => {
                    let kind = if node_text(c, src).starts_with("using namespace") {
                        "d"
                    } else {
                        "f"
                    };
                    format!("U\t{written}\t{sc}\t{kind}")
                }
                None => format!(
                    "A\t{}\t{written}",
                    name.map(|a| node_text(a, src)).unwrap_or_default()
                ),
            };
            self.b.res.cpp_types.push(fact);
            return;
        }
    }

    /// The locals and parameters of the function whose body is `body`, as `(name, from, to)` byte
    /// ranges in which the name is bound: a local from the end of its declaration to the end of
    /// its block, a parameter in the whole function (graphify-rs-0gc.60).
    fn cpp_shadows(
        &self,
        func: Node<'_>,
        body: Node<'_>,
        locals: &[CppLocal<'_>],
        src: &[u8],
    ) -> Vec<(String, u32, u32)> {
        let mut out = Vec::new();
        let whole = (body.start_byte(), body.end_byte());
        let bytes = |s: Node<'_>| (s.start_byte(), s.end_byte());
        let mut decl = func.child_by_field_name("declarator");
        while let Some(d) = decl
            && d.kind() != "function_declarator"
        {
            decl = d
                .child_by_field_name("declarator")
                .or_else(|| first_named(d));
        }
        if let Some(params) = decl.and_then(|d| d.child_by_field_name("parameters")) {
            for i in 0..params.named_child_count() {
                if let Some(p) = params.named_child(i)
                    && p.kind() == "parameter_declaration"
                    && let Some(d) = p.child_by_field_name("declarator")
                {
                    out.push((cpp_field_name(d, src), whole.0, whole.1));
                }
            }
        }
        for local in locals {
            let n = local.node;
            match n.kind() {
                "declaration" => {
                    let (_, to) = local.scope().map_or(whole, bytes);
                    for i in 0..n.child_count() {
                        // A local prototype (`int box(int);`) names the function, not a value.
                        if let Some(d) = n.child(i)
                            && n.field_name_for_child(i) == Some("declarator")
                            && d.kind() != "function_declarator"
                        {
                            for (name, _) in cpp_bound_names(d, src) {
                                out.push((name, n.end_byte(), to));
                            }
                        }
                    }
                }
                "parameter_declaration"
                    if matches!(
                        local.ups,
                        [_, "abstract_function_declarator", "lambda_expression"]
                    ) =>
                {
                    let (from, to) = local.scope().map_or(whole, bytes);
                    if let Some(d) = n.child_by_field_name("declarator") {
                        out.push((cpp_field_name(d, src), from, to));
                    }
                }
                // `[make = 3] {..}`
                "lambda_capture_initializer" => {
                    let (from, to) = local.scope().map_or(whole, bytes);
                    if let Some(d) = n.child_by_field_name("left") {
                        out.push((node_text(d, src).to_string(), from, to));
                    }
                }
                "for_range_loop" => {
                    if let Some(d) = n.child_by_field_name("declarator") {
                        for (name, _) in cpp_bound_names(d, src) {
                            out.push((name, n.start_byte(), n.end_byte()));
                        }
                    }
                }
                _ => {}
            }
        }
        out.retain(|(n, _, _)| !n.is_empty());
        out
    }

    /// Go `cppCalls`: walks a function body and records each call site. Direct calls (`f()`),
    /// member calls (`x.f()` / `p->f()`), and scoped calls (`N::f()`) all record the trailing
    /// called name.
    fn cpp_calls(&mut self, func: Node<'_>, parts: &[CppPart<'_>], caller_id: &str, src: &[u8]) {
        for (body, locals) in parts {
            self.cpp_calls_in(func, *body, locals, caller_id, src);
        }
    }

    fn cpp_calls_in(
        &mut self,
        func: Node<'_>,
        body: Node<'_>,
        locals: &[CppLocal<'_>],
        caller_id: &str,
        src: &[u8],
    ) {
        // `Builder::distrust_broken`, once per part, without the climb to `func`.
        if func.has_error() {
            self.b.res.no_recursion.push(caller_id.to_string());
        }
        let mut path = self.nsp.clone();
        path.extend(
            self.qual
                .split("::")
                .filter(|p| !p.is_empty())
                .map(str::to_string),
        );
        if !path.is_empty() {
            self.b
                .res
                .cpp_types
                .push(format!("P\t{caller_id}\t{}", path.join("::")));
        }
        let umask = *CPP_USING_KINDS.get().expect("register_kinds");
        walk_kinds(Some(body), umask, |c| {
            if c.kind() == "using_declaration" {
                self.cpp_using_facts(c, src, || Some(format!("f:{caller_id}")));
            }
            true
        });
        let shadows = self.cpp_shadows(func, body, locals, src);
        let (bs, be) = (body.start_byte(), body.end_byte());
        // The functions and classes in the body.
        let mut inner: Vec<(u32, u32)> = Vec::new();
        let local = *CPP_LOCAL_KINDS.get().expect("register_kinds");
        walk_kinds(Some(body), local, |n| {
            if (n.start_byte(), n.end_byte()) != (bs, be) {
                inner.push((n.start_byte(), n.end_byte()));
            }
            true
        });
        let mask = *CPP_CALL_KINDS.get().expect("register_kinds");
        walk_kinds(Some(body), mask, |c| {
            let Some(func) = c.child_by_field_name("function") else {
                return true;
            };
            // A call anywhere inside a local class (member function, initializer, base specifier):
            // its names are that class's own, so the receiver gets no type (`X`).
            if func.kind() == "field_expression"
                && let Some(f) = func.child_by_field_name("field")
                && inner
                    .iter()
                    .any(|&(from, to)| from <= c.start_byte() && c.end_byte() <= to)
            {
                let recv = recv_text(Some(func), Some(f), src);
                self.b
                    .res
                    .cpp_types
                    .push(format!("X\t{caller_id}\t{}\t{recv}", cpp_span(c).0));
            }
            match func.kind() {
                "identifier" => {
                    // graphify-rs-0gc.60: a local or parameter hides the name from its
                    // declaration to the end of its block.
                    let name = node_text(func, src);
                    let at = func.start_byte();
                    if !shadows
                        .iter()
                        .any(|(n, from, to)| *n == name && *from <= at && at < *to)
                    {
                        self.b.call(caller_id, &name, line(c));
                    }
                }
                "field_expression" => {
                    if let Some(f) = func.child_by_field_name("field") {
                        let recv = recv_text(Some(func), Some(f), src);
                        // `p.reset()` on a smart pointer is not `p->reset()`: the dot is kept.
                        if let Some(a) = func.child_by_field_name("argument")
                            && !src[a.end_byte() as usize..f.start_byte() as usize].contains(&b'>')
                        {
                            self.b
                                .res
                                .cpp_types
                                .push(format!("D\t{caller_id}\t{}\t{recv}", cpp_span(c).0));
                        }
                        self.b
                            .call_recv(caller_id, &cpp_name_text(Some(f), src), &recv, line(c));
                    }
                }
                "qualified_identifier" => {
                    let mut nm = func.child_by_field_name("name");
                    while let Some(x) = nm
                        && x.kind() == "qualified_identifier"
                    {
                        nm = x.child_by_field_name("name");
                    }
                    if let Some(nm) = nm {
                        let mut recv = full_recv_text(Some(func), Some(nm), src);
                        // The arguments of a specialization name it. With no call in them, no other
                        // call keeps them too.
                        if !recv.ends_with('>') || recv.contains('(') {
                            recv = short_text(recv);
                        }
                        // `::read()` in `File::read` is the global one, no recursion.
                        if recv.is_empty() {
                            let name = cpp_name_text(Some(nm), src);
                            self.b.res.no_recursion.push(format!("{caller_id}\0{name}"));
                        }
                        // A template parameter is no class: `T::template Tick<int>()` binds nothing.
                        if !self.t_params.contains(&recv) {
                            if !recv.is_empty() && !recv.starts_with("std") {
                                self.b
                                    .res
                                    .cpp_types
                                    .push(format!("Q\t{caller_id}\t{}\t{recv}", cpp_span(c).0));
                            }
                            self.b.call_recv(
                                caller_id,
                                &cpp_name_text(Some(nm), src),
                                &recv,
                                line(c),
                            );
                        }
                    }
                }
                "template_function" => self.b.call(
                    caller_id,
                    &cpp_name_text(func.child_by_field_name("name"), src),
                    line(c),
                ),
                _ => {}
            }
            true
        });
    }
}

/// The parts of the function `func` that run: the member-initializer list of a constructor, which
/// lies beside the body, and the body. The body of `S::S() try : v(f()) {} catch (...) {}` is on
/// no field.
fn cpp_bodies(func: Node<'_>) -> Vec<CppPart<'_>> {
    let body = func.child_by_field_name("body");
    (0..func.child_count())
        .filter_map(|i| func.child(i))
        .filter(|c| {
            c.kind() == "field_initializer_list" || c.kind() == "try_statement" && body.is_none()
        })
        .chain(body)
        .map(|part| (part, cpp_locals(part)))
        .collect()
}

/// A part of a function that runs, with its `cpp_locals`.
type CppPart<'t> = (Node<'t>, Vec<CppLocal<'t>>);

/// A node that declares names in a function body.
struct CppLocal<'t> {
    node: Node<'t>,
    /// The kinds of the three nodes around a `parameter_declaration`, the nearest first.
    ups: [&'static str; 3],
    /// The nearest `cpp_scope_kinds` node around it that the walk of the part passed.
    around: Option<Node<'t>>,
}

impl<'t> CppLocal<'t> {
    /// The node that scopes its names; `None` for the whole function. The climb is for a scope
    /// outside the part.
    fn scope(&self) -> Option<Node<'t>> {
        let kinds = cpp_scope_kinds(self.node.kind());
        self.around.or_else(|| {
            std::iter::successors(self.node.parent(), |p| p.parent())
                .find(|p| kinds.contains(&p.kind()))
        })
    }
}

/// The kinds that scope what a `kind` node declares.
fn cpp_scope_kinds(kind: &str) -> &'static [&'static str] {
    match kind {
        "declaration" => &CPP_BLOCKS,
        "parameter_declaration" => &["lambda_expression", "catch_clause"],
        // Never a `catch`: a capture the parse left outside its lambda hides in the function.
        "lambda_capture_initializer" => &["lambda_expression"],
        _ => &[],
    }
}

/// The nodes of `part` that declare names, in document order.
fn cpp_locals(part: Node<'_>) -> Vec<CppLocal<'_>> {
    let mut out = Vec::new();
    // The scope nodes around the node the walk is at.
    let mut open: Vec<Node<'_>> = Vec::new();
    let mask = *CPP_DECL_KINDS.get().expect("register_kinds");
    let mut climber = Climber::new(part, Vec::new());
    walk_kinds(Some(part), mask, |n| {
        while open.last().is_some_and(|s| n.start_byte() >= s.end_byte()) {
            open.pop();
        }
        let kind = n.kind();
        if matches!(
            kind,
            "declaration"
                | "parameter_declaration"
                | "for_range_loop"
                | "lambda_capture_initializer"
        ) {
            let kinds = cpp_scope_kinds(kind);
            let around = open.iter().rev().find(|s| kinds.contains(&s.kind()));
            let mut ups = [""; 3];
            if kind == "parameter_declaration" && around.is_some() {
                let above = climber.climb(n);
                ups.iter_mut().zip(above).for_each(|(at, p)| *at = p.kind());
            }
            out.push(CppLocal {
                node: n,
                ups,
                around: around.copied(),
            });
        }
        if CPP_BLOCKS.contains(&kind) || matches!(kind, "lambda_expression" | "catch_clause") {
            open.push(n);
        }
        true
    });
    out
}

/// D-1370: cuts a namespace path to the names that fit in `CPP_QUALIFIER_MAX` bytes: each function
/// and type in it holds a copy.
fn cpp_ns_fit(path: &mut Vec<String>) {
    let mut len = 0;
    let fit = path.iter().take_while(|name| {
        len += name.len() + 2;
        len <= CPP_QUALIFIER_MAX
    });
    let fit = fit.count();
    path.truncate(fit);
}

/// The nodes that open a block scope in a function body.
const CPP_BLOCKS: [&str; 6] = [
    "compound_statement",
    "for_statement",
    "for_range_loop",
    "if_statement",
    "while_statement",
    "switch_statement",
];

/// The lines `n` spans, as `Loc` holds them.
fn cpp_span(n: Node<'_>) -> (u32, u32) {
    (n.start_position().row + 2, n.end_position().row + 2)
}

/// The names a declarator binds, each with whether its type is the declared one: a structured
/// binding (`auto [a, b] = f();`) binds several names of types the declaration does not give.
fn cpp_bound_names(d: Node<'_>, src: &[u8]) -> Vec<(String, bool)> {
    // `auto [a, b] = f();` is an init declarator holding the binding, `auto& [a, b]` a reference.
    let mut cur = d;
    while cur.kind() != "structured_binding_declarator" {
        match cur.child_by_field_name("declarator") {
            Some(x) => cur = x,
            None => return vec![(cpp_field_name(d, src), true)],
        }
    }
    (0..cur.named_child_count())
        .filter_map(|i| cur.named_child(i))
        .filter(|c| c.kind() == "identifier")
        .map(|c| (node_text(c, src).into_owned(), false))
        .collect()
}

/// Whether the declarator is a prototype that returns a function pointer
/// (`void (*signal(int))(int);`), not a variable. A function pointer variable
/// (`void (*cb)(int) = f;`) has one function declarator, the prototype has a second inside the
/// parentheses.
fn cpp_returns_function_pointer(d: Node<'_>) -> bool {
    let (mut cur, mut calls) = (d, 0);
    loop {
        match cur.kind() {
            "function_declarator" => {
                calls += 1;
                if calls == 2 {
                    return true;
                }
            }
            "identifier" | "field_identifier" => return false,
            _ => {}
        }
        match cur
            .child_by_field_name("declarator")
            .or_else(|| first_named(cur))
        {
            Some(x) => cur = x,
            None => return false,
        }
    }
}

/// Go `cppTemplateParams`: returns outer plus the type parameter names of the
/// template_declaration n.
fn cpp_template_params(n: Node<'_>, outer: &HashSet<String>, src: &[u8]) -> HashSet<String> {
    let mut out = outer.clone();
    let Some(list) = n.child_by_field_name("parameters") else {
        return out;
    };
    for i in 0..list.named_child_count() {
        let Some(mut p) = list.named_child(i) else {
            continue;
        };
        // `int N`: a value, but `v<T, N>` reads it as a type name.
        if let Some(d) = p.child_by_field_name("declarator")
            && d.kind() == "identifier"
        {
            out.insert(node_text(d, src).into_owned());
            continue;
        }
        // `template <class> class TT`: the name is in the last child.
        if p.kind() == "template_template_parameter_declaration"
            && p.named_child_count() > 0
            && let Some(last) = p.named_child(p.named_child_count() - 1)
        {
            p = last;
        }
        if !p.kind().ends_with("type_parameter_declaration") {
            continue;
        }
        // `class T = Default`: the first type name is the parameter.
        for j in 0..p.named_child_count() {
            if let Some(c) = p.named_child(j)
                && c.kind() == "type_identifier"
            {
                out.insert(node_text(c, src).into_owned());
                break;
            }
        }
    }
    out
}

/// The signature of a method declaration or out-of-line definition, as one string to compare
/// (leading cv, return type, `*`/`&` of the declarator, the parameter types, then what follows
/// the parameter list: `const`, `&`, `noexcept`). Empty when the member cannot fold with its
/// counterpart: it is a template, a constructor, destructor or operator, is
/// pure (`= 0`), defaulted or deleted, or lies under a preprocessor conditional.
fn cpp_member_sig(
    m: Node<'_>,
    parent: Option<Node<'_>>,
    conditionals: &[Range<u32>],
    src: &[u8],
) -> String {
    let norm = |n: Node<'_>| gostd::strings::fields(&node_text(n, src)).join(" ");
    let Some(ty) = m.child_by_field_name("type") else {
        return String::new();
    };
    let mut parts: Vec<String> = Vec::new();
    for i in 0..m.child_count() {
        if let Some(c) = m.child(i) {
            match c.kind() {
                "type_qualifier" => parts.push(norm(c)),
                "=" | "default_method_clause" | "delete_method_clause" => return String::new(),
                _ => {}
            }
        }
    }
    if parent.is_some_and(|p| p.kind() == "template_declaration")
        || cpp_conditional(m, conditionals)
        || (m.kind() == "function_definition"
            && m.child_by_field_name("body")
                .is_none_or(|b| b.kind() != "compound_statement"))
    {
        return String::new();
    }
    parts.push(norm(ty));
    let mut d = m.child_by_field_name("declarator");
    while let Some(cur) = d
        && matches!(cur.kind(), "pointer_declarator" | "reference_declarator")
    {
        parts.push(cur.child(0).map_or_else(String::new, norm));
        d = cur
            .child_by_field_name("declarator")
            .or_else(|| first_named(cur));
    }
    let Some(f) = d.filter(|f| f.kind() == "function_declarator") else {
        return String::new();
    };
    let Some(params) = f.child_by_field_name("parameters") else {
        return String::new();
    };
    let mut name = f.child_by_field_name("declarator");
    while let Some(x) = name
        && x.kind() == "qualified_identifier"
    {
        name = x.child_by_field_name("name");
    }
    if !name.is_some_and(|x| matches!(x.kind(), "field_identifier" | "identifier")) {
        return String::new();
    }
    parts.push(cpp_param_types(params, src));
    for i in 0..f.child_count() {
        if let Some(c) = f.child(i)
            && c.start_byte() >= params.end_byte()
            && c.kind() != "virtual_specifier"
        {
            parts.push(norm(c));
        }
    }
    // `string` after a `using` is the `std::string` of the header.
    let sig = parts.join("\u{1f}");
    sig.replace("std :: ", "").replace("std::", "")
}

/// The tokens of a parameter list without the parameters' own names, their default values and
/// comments: `(const T &a, int = 3)` is `( const T & , int )`.
fn cpp_param_types(params: Node<'_>, src: &[u8]) -> String {
    let mut skip: HashSet<(u32, u32)> = HashSet::default();
    for i in 0..params.named_child_count() {
        let Some(p) = params.named_child(i) else {
            continue;
        };
        if let Some(v) = p.child_by_field_name("default_value") {
            skip.insert((v.start_byte(), v.end_byte()));
            for t in (0..p.child_count()).filter_map(|j| p.child(j)) {
                if t.kind() == "=" {
                    skip.insert((t.start_byte(), t.end_byte()));
                }
            }
        }
        let mut d = p.child_by_field_name("declarator");
        while let Some(x) = d {
            if x.kind() == "identifier" {
                skip.insert((x.start_byte(), x.end_byte()));
            }
            d = x
                .child_by_field_name("declarator")
                .or_else(|| first_named(x));
        }
    }
    let mut toks: Vec<String> = Vec::new();
    walk(Some(params), |n| {
        if n.kind() == "comment" || skip.contains(&(n.start_byte(), n.end_byte())) {
            return false;
        }
        if n.child_count() == 0 {
            toks.push(node_text(n, src).into_owned());
        }
        true
    });
    toks.join(" ")
}

/// The bytes, in order, of each outermost preprocessor conditional that is not the include guard
/// of its file (`#ifndef X` / `#define X` first in the file).
fn cpp_conditionals(root: Node<'_>, src: &[u8]) -> Vec<Range<u32>> {
    let mask = *CPP_IF_KINDS.get().expect("register_kinds");
    let mut out = Vec::new();
    walk_kinds(Some(root), mask, |a| {
        let guard = cpp_include_guard(a, src);
        if !guard {
            out.push(a.start_byte()..a.end_byte());
        }
        guard
    });
    out
}

/// Whether `n` lies in one of the [`cpp_conditionals`] `all`.
fn cpp_conditional(n: Node<'_>, all: &[Range<u32>]) -> bool {
    let i = all.partition_point(|r| r.end <= n.start_byte());
    all.get(i).is_some_and(|r| r.start <= n.start_byte())
}

fn cpp_include_guard(a: Node<'_>, src: &[u8]) -> bool {
    if a.kind() != "preproc_ifdef"
        || a.parent().is_none_or(|p| p.kind() != "translation_unit")
        || a.child(0).is_none_or(|c| c.kind() != "#ifndef")
    {
        return false;
    }
    let (Some(name), Some(def)) = (a.named_child(0), a.named_child(1)) else {
        return false;
    };
    def.kind() == "preproc_def"
        && def
            .child_by_field_name("name")
            .is_some_and(|d| node_text(d, src) == node_text(name, src))
}

/// Go `cppIsMethodDecl`: reports whether the declarator of a class member declares a method
/// (`T* m(int);`) and not a field or a function pointer (`T (*cb)(int);`).
fn cpp_is_method_decl(d: Option<Node<'_>>) -> bool {
    let mut d = d;
    while let Some(cur) = d
        && (cur.kind() == "pointer_declarator" || cur.kind() == "reference_declarator")
    {
        d = first_named(cur);
    }
    let Some(d) = d else { return false };
    if d.kind() != "function_declarator" {
        return false;
    }
    let inner = d.child_by_field_name("declarator");
    inner.is_none_or(|i| i.kind() != "parenthesized_declarator")
}

/// The member name inside a field declarator: pointers, references, arrays, initialisers and
/// function-pointer wrappers (`(*cb)(int)`) are stripped down to the `field_identifier`. A
/// pointer to member (`int (Q::*pmf)(int)`) is no field: the walk stops at the ERROR the
/// grammar makes of `Q::`, so no name comes back.
fn cpp_field_name(d: Node<'_>, src: &[u8]) -> String {
    let mut cur = d;
    loop {
        match cur.kind() {
            "field_identifier" | "identifier" => return node_text(cur, src).into_owned(),
            "ERROR" => return String::new(),
            "parenthesized_declarator" => match first_named(cur) {
                Some(x) => cur = x,
                None => return String::new(),
            },
            _ => match cur
                .child_by_field_name("declarator")
                .or_else(|| first_named(cur))
            {
                Some(x) => cur = x,
                None => return String::new(),
            },
        }
    }
}

/// Go `cppDeclaratorName`: descends a function_definition's declarator chain to its innermost
/// name, returning (scope, name). scope is non-empty only for out-of-line `Scope::name`
/// definitions, and is the qualifier just before the name (`Service` in `api::Service::Stop`).
/// A `reference_declarator` has no `declarator` field: its first named child is the next one.
fn cpp_declarator_name(n: Option<Node<'_>>, src: &[u8]) -> (String, String) {
    let mut n = n;
    while let Some(cur) = n {
        match cur.kind() {
            "function_declarator" | "parenthesized_declarator" => {
                n = cur.child_by_field_name("declarator")
            }
            "reference_declarator" | "pointer_declarator" => {
                n = cur
                    .child_by_field_name("declarator")
                    .or_else(|| first_named(cur))
            }
            "qualified_identifier" => {
                let mut q = cur;
                while let Some(x) = q.child_by_field_name("name")
                    && x.kind() == "qualified_identifier"
                {
                    q = x;
                }
                return (
                    cpp_name_text(q.child_by_field_name("scope"), src),
                    cpp_name_text(q.child_by_field_name("name"), src),
                );
            }
            "identifier" | "field_identifier" | "type_identifier" | "destructor_name"
            | "operator_name" => return (String::new(), node_text(cur, src).into_owned()),
            _ => return (String::new(), String::new()),
        }
    }
    (String::new(), String::new())
}

/// `("f", "<0>")` for the explicit specialization `template <> int f<0>() {..}` of a function
/// template. A qualified name is not one of these: it goes the way of an out-of-line definition.
/// Nor is one whose head has a parse error: an unknown macro before the return type makes the
/// grammar name it after the macro or the type.
/// Nor is a CUDA one: `cpp_blank` leaves its specifiers, and the misread they cause has its calls.
fn cpp_specialization(n: Node<'_>, parent: Node<'_>, src: &[u8]) -> Option<(String, String)> {
    let template = Some(parent).filter(|p| p.kind() == "template_declaration")?;
    if template
        .child_by_field_name("parameters")?
        .named_child_count()
        != 0
    {
        return None;
    }
    let body = n.child_by_field_name("body").map(|b| b.start_byte());
    if (0..n.child_count())
        .filter_map(|i| n.child(i))
        .any(|c| Some(c.start_byte()) != body && c.has_error())
    {
        return None;
    }
    let mut d = n.child_by_field_name("declarator")?;
    while matches!(d.kind(), "pointer_declarator" | "reference_declarator") {
        d = d
            .child_by_field_name("declarator")
            .or_else(|| first_named(d))?;
    }
    // `template <> class API Foo<int> {..}` parses alike, without the parameter list.
    let f = Some(d)
        .filter(|d| d.kind() == "function_declarator")?
        .child_by_field_name("declarator")
        .filter(|f| f.kind() == "template_function")?;
    if has_cuda_specifier(&src[template.start_byte() as usize..f.start_byte() as usize]) {
        return None;
    }
    let name = node_text(f.child_by_field_name("name")?, src).into_owned();
    let args = node_text(f.child_by_field_name("arguments")?, src);
    Some((name, gostd::strings::fields(&args).join(" ")))
}

/// The template type `n` with its arguments, in one spelling; `None` for any other name.
fn cpp_template_name(n: Option<Node<'_>>, src: &[u8]) -> Option<String> {
    let n = n.filter(|n| n.kind() == "template_type" && !n.has_error())?;
    Some(cpp_fold_spaces(&node_text(n, src)))
}

fn cpp_word(c: char) -> bool {
    c == '_' || gostd::unicode::is_letter(c) || gostd::unicode::is_number(c)
}

/// The one spelling of a type name: a space only between two words and after a comma.
pub(super) fn cpp_fold_spaces(name: &str) -> String {
    let (mut out, mut gap) = (String::new(), false);
    for c in name.chars() {
        if gostd::unicode::is_space(c) {
            gap = true;
            continue;
        }
        if out.ends_with(',') || gap && cpp_word(c) && out.ends_with(cpp_word) {
            out.push(' ');
        }
        out.push(c);
        gap = false;
    }
    out
}

/// The words of a type name (`n::K` is one) and each character between them.
pub(super) fn cpp_words(name: &str) -> impl Iterator<Item = &str> {
    let word = |c: char| c == ':' || cpp_word(c);
    name.split_inclusive(move |c| !word(c)).flat_map(move |s| {
        let end = s.trim_end_matches(|c| !word(c)).len();
        [&s[..end], &s[end..]].into_iter().filter(|s| !s.is_empty())
    })
}

/// The name of a type without its template arguments.
pub(super) fn cpp_base_name(name: &str) -> &str {
    name.split('<').next().unwrap_or(name)
}

/// The type `name` split after its qualifier: `n::` and `Box<n::K>`.
pub(super) fn cpp_split_qual(name: &str) -> (&str, &str) {
    let (mut depth, mut at) = (0, 0);
    for (i, c) in name.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            ':' if depth == 0 => at = i + 1,
            _ => {}
        }
    }
    name.split_at(at)
}

/// The whole qualifier of an out-of-line definition (`net::io` for `net::io::f`).
fn cpp_scope_chain(n: Option<Node<'_>>, src: &[u8]) -> String {
    let mut n = n;
    while let Some(cur) = n {
        match cur.kind() {
            "function_declarator" | "parenthesized_declarator" => {
                n = cur.child_by_field_name("declarator")
            }
            "reference_declarator" | "pointer_declarator" => {
                n = cur
                    .child_by_field_name("declarator")
                    .or_else(|| first_named(cur))
            }
            "qualified_identifier" => {
                let mut parts = Vec::new();
                let mut q = cur;
                loop {
                    parts.push(cpp_name_text(q.child_by_field_name("scope"), src));
                    match q.child_by_field_name("name") {
                        Some(x) if x.kind() == "qualified_identifier" => q = x,
                        _ => break,
                    }
                }
                return parts.join("::");
            }
            _ => break,
        }
    }
    String::new()
}

/// Go `cppNameText`: returns the simple text of a name node, unwrapping a nested
/// qualified_identifier down to its trailing component.
fn cpp_name_text(n: Option<Node<'_>>, src: &[u8]) -> String {
    let Some(n) = n else { return String::new() };
    match n.kind() {
        // D-150: `w.template Tick<int>()` names `Tick`.
        "dependent_name" => cpp_name_text(n.named_child(0), src),
        "qualified_identifier" | "template_type" | "template_function" | "template_method" => {
            cpp_name_text(n.child_by_field_name("name"), src)
        }
        _ => node_text(n, src).into_owned(),
    }
}

/// Go `cppCallKinds` (`cpp.go:399`).
static CPP_CALL_KINDS: OnceLock<u32> = OnceLock::new();
static CPP_USING_KINDS: OnceLock<u32> = OnceLock::new();
static CPP_LOCAL_KINDS: OnceLock<u32> = OnceLock::new();
static CPP_DECL_KINDS: OnceLock<u32> = OnceLock::new();
static CPP_ALIAS_KINDS: OnceLock<u32> = OnceLock::new();
static CPP_IF_KINDS: OnceLock<u32> = OnceLock::new();
static CPP_TYPE_KINDS: OnceLock<u32> = OnceLock::new();

/// Go `trimDelims`: strips a single leading open and trailing close delimiter if both are
/// present (e.g. `"foo.h"` -> foo.h, `<vector>` -> vector).
fn trim_delims(s: &str, open: u8, close: u8) -> &str {
    let b = s.as_bytes();
    if b.len() >= 2 && b[0] == open && b[b.len() - 1] == close {
        return &s[1..s.len() - 1];
    }
    s
}

/// Names this language's kinds in Go's init order and stores its masks (see `kinds`).
pub(super) fn register_kinds() {
    let _ = CPP_CALL_KINDS.set(arborist_grammars::cpp::language().kind_mask(&["call_expression"]));
    let _ = CPP_LOCAL_KINDS.set(arborist_grammars::cpp::language().kind_mask(&[
        "function_definition",
        "class_specifier",
        "struct_specifier",
        "union_specifier",
    ]));
    let _ = CPP_USING_KINDS.set(
        arborist_grammars::cpp::language()
            .kind_mask(&["using_declaration", "namespace_alias_definition"]),
    );
    // What `cpp_locals` collects, and the scope nodes around it.
    let _ = CPP_DECL_KINDS.set(arborist_grammars::cpp::language().kind_mask(&[
        "declaration",
        "parameter_declaration",
        "lambda_capture_initializer",
        "compound_statement",
        "for_statement",
        "for_range_loop",
        "if_statement",
        "while_statement",
        "switch_statement",
        "lambda_expression",
        "catch_clause",
    ]));
    let _ = CPP_ALIAS_KINDS.set(
        arborist_grammars::cpp::language().kind_mask(&["alias_declaration", "type_definition"]),
    );
    let _ = CPP_IF_KINDS.set(arborist_grammars::cpp::language().kind_mask(&[
        "preproc_if",
        "preproc_ifdef",
        "preproc_else",
        "preproc_elif",
        "preproc_elifdef",
    ]));
    let _ = CPP_TYPE_KINDS.set(arborist_grammars::cpp::language().kind_mask(&[
        "class_specifier",
        "struct_specifier",
        "union_specifier",
        "enum_specifier",
    ]));
}

#[cfg(test)]
#[path = "tests/cpp.rs"]
mod cpp_tests;

#[cfg(test)]
#[path = "tests/cpp_lookup.rs"]
mod cpp_lookup_tests;

#[cfg(test)]
#[path = "tests/cpp_recv_alias.rs"]
mod cpp_recv_alias_tests;

#[cfg(test)]
#[path = "tests/preproc.rs"]
mod preproc_tests;
