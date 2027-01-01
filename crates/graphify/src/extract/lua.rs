//! Port of `lua.go`. Filled by graphify-rs-ihc.39.
//!
//! Functions, table fields (`function M.f()` / `function M:f()`), requires, and call edges
//! out of a .lua file. Upstream 0.9.126 (`extractors/engine.py`, `_LUA_CONFIG` in `extract.py`)
//! treats every `function_declaration` alike: a node labelled `<name text>()` (`M:f()`, `M.f()`,
//! `a.b.c()`), contained by the file, with no type node and no `method` edge (D-183).
//! `require "m"` records an import. Calls are recorded by the called name and resolved by
//! `resolve`.

use crate::fasthash::HashSet;
use std::sync::OnceLock;

use arborist::Node;
use arborist_grammars::lua;
use gostd::unicode::is_space;

use super::builder::{Builder, line, node_text, parse_root, short_text, walk, walk_kinds};
use super::extract::Result;
use super::markdown::MAX_PATH;
use crate::idutil::normalize_id;

/// Go `luaCallKinds` (`lua.go:137`): the mask of `function_call`.
static LUA_CALL_KINDS: OnceLock<u32> = OnceLock::new();

/// Go `extractLua`: `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_lua(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, lua::language(), |root| {
        let mut b = Builder::new(rel);
        // engine.py:12705 `label_to_nid`: the labels a `self:m()` call may name, whole file.
        // Upstream emits every `function_declaration` not inside another one (D-183), so the walk
        // recurses through blocks and call arguments but stops at a declaration.
        let mut labels = HashSet::default();
        // #926: the names of `local f` declarations, which a later `function f()` fills.
        let mut locals = HashSet::default();
        walk(Some(root), |n| {
            if n.kind() == "variable_declaration" {
                let text = node_text(n, src);
                let names = text.trim_start_matches("local").split('=').next();
                let names = names.into_iter().flat_map(|s| s.split(','));
                locals.extend(names.map(|s| gostd::strings::trim_space(s).to_string()));
            }
            if n.kind() != "function_declaration" {
                return true;
            }
            if let Some(name) = n.child_by_field_name("name") {
                labels.insert(node_text(name, src).into_owned());
            }
            false
        });
        let file_id = b.file_id.clone();
        // The `local` declarations around the walk: end, and the first `require`, once read.
        let mut decls: Vec<(Node<'_>, Option<String>)> = Vec::new();
        walk(Some(root), |n| match n.kind() {
            "function_declaration" => {
                lua_func(&mut b, n, src, &labels);
                false
            }
            // `local x = require "m"` and other file-level calls belong to the file node.
            "function_call" => {
                while decls
                    .last()
                    .is_some_and(|d| d.0.end_byte() <= n.start_byte())
                {
                    decls.pop();
                }
                lua_call(
                    &mut b,
                    n,
                    &file_id,
                    None,
                    &HashSet::default(),
                    decls.last_mut(),
                    src,
                );
                true
            }
            "variable_declaration" => {
                while decls
                    .last()
                    .is_some_and(|d| d.0.end_byte() <= n.start_byte())
                {
                    decls.pop();
                }
                decls.push((n, None));
                true
            }
            _ => true,
        });
        for d in b.res.defs.iter_mut() {
            d.private |= locals.contains(d.name.as_str());
        }
        b.res
    })
}

/// Names this language's kinds in Go's init order and stores its masks (see `kinds`).
pub(super) fn register_kinds() {
    LUA_CALL_KINDS.get_or_init(|| lua::language().kind_mask(&["function_call"]));
}

/// Go `luaFunc`: a `function ...() ... end` declaration. engine.py:11785-11830: the node is
/// `make_id(stem, name text)` labelled `<name text>()` and contained by the file, whether the
/// name is `f`, `M.f`, `M:f` or `a.b:c`.
fn lua_func(b: &mut Builder, n: Node<'_>, src: &[u8], labels: &HashSet<String>) {
    let Some(name) = n.child_by_field_name("name") else {
        return;
    };
    let body = n.child_by_field_name("body");
    let text = node_text(name, src).into_owned();

    let id = match name.kind() {
        "identifier" => b.id(&[&text]),
        "dot_index_expression" | "method_index_expression" => {
            // engine.py:2499-2525: `M:f` and `M.f` name one field; the leaf decides
            // public/underscore, so the id is keyed by (table, leaf).
            let Some((table, leaf)) = text.rsplit_once(['.', ':']) else {
                return;
            };
            b.id(&[table, leaf])
        }
        _ => return,
    };
    // engine.py:11618: a name that normalizes to nothing is skipped.
    if normalize_id(&text).is_empty() {
        return;
    }
    b.def(&id, &text, &format!("{text}()"), line(n));
    if let Some(d) = b.res.defs.last_mut() {
        d.private = n.child(0).is_some_and(|c| c.kind() == "local");
    }
    // engine.py:12705: `lua_self_table[nid]`: the label up to its last `:` (else `.`).
    let table = text
        .rsplit_once(':')
        .or_else(|| text.rsplit_once('.'))
        .map(|(t, _)| t.to_string());
    lua_calls(b, body, &id, table.as_deref(), labels, src);
}

/// D-181 (upstream `engine.py:9828` and `extract.py:1876-1891` at 0.9.126): the module name
/// upstream mints for a `require` where it differs from the call's own string. Upstream's
/// walker does not enter a function declaration, so a `require` in one makes no edge (empty
/// name); a `require` inside a `local ... =` declaration is read by a regex over the whole
/// declaration, which takes the first `require` of it, and a `require` statement the same way
/// over itself (`require(p .. ".x")` is `p`). `None`: the call's own string.
/// A longer name than [`MAX_PATH`] is none (empty): each `require` of a declaration copies it.
fn lua_upstream(
    b: &Builder,
    c: Node<'_>,
    caller_id: &str,
    decl: Option<&mut (Node<'_>, Option<String>)>,
    src: &[u8],
) -> Option<String> {
    if caller_id != b.file_id {
        return Some(String::new());
    }
    let Some((n, first)) = decl else {
        return lua_first_require(&node_text(c, src));
    };
    let first = first.get_or_insert_with(|| {
        let name = lua_first_require(&node_text(*n, src));
        name.filter(|name| name.len() <= MAX_PATH)
            .unwrap_or_default()
    });
    Some(first.clone())
}

/// Upstream's `require\s*[\('"]\s*['"]?([^'")\s]+)`: the first module name it finds in `text`.
fn lua_first_require(text: &str) -> Option<String> {
    let mut rest = text;
    while let Some(i) = rest.find("require") {
        rest = &rest[i + "require".len()..];
        let t = rest.trim_start_matches(is_space);
        let Some(t) = t.strip_prefix(['(', '\'', '"']) else {
            continue;
        };
        let t = t.trim_start_matches(is_space);
        let t = t.strip_prefix(['\'', '"']).unwrap_or(t);
        let end = t
            .find(|ch: char| ch == '\'' || ch == '"' || ch == ')' || is_space(ch))
            .unwrap_or(t.len());
        if end > 0 {
            return Some(t[..end].to_string());
        }
    }
    None
}

/// Go `luaSimpleName`: the bare identifier name of a variable / identifier node, unwrapping the
/// `variable` wrapper (Go's recursion, as a loop). Non-identifier targets return "".
fn lua_simple_name(mut n: Option<Node<'_>>, src: &[u8]) -> String {
    while let Some(c) = n {
        match c.kind() {
            "identifier" => return node_text(c, src).into_owned(),
            "variable" => n = first_named(c),
            _ => break,
        }
    }
    String::new()
}

/// Go `luaCalls`: records each call site under `body`,
/// attributing them to `caller_id`.
fn lua_calls(
    b: &mut Builder,
    body: Option<Node<'_>>,
    caller_id: &str,
    table: Option<&str>,
    labels: &HashSet<String>,
    src: &[u8],
) {
    let mask = *LUA_CALL_KINDS
        .get()
        .expect("kinds::register_kinds was not called");
    walk_kinds(body, mask, |cv| {
        lua_call(b, cv, caller_id, table, labels, None, src);
        true
    });
}

/// Go `luaCall`: one function_call. `require "m"` / `require("m")` is an import; everything else
/// records the callee: the identifier for `f()`, the method for `o:f()`, and (engine.py:13800,
/// `call_accessor_node_types` holds only `method_index_expression`) the whole name text for
/// `m.f()` / `a.b.c()`, which so binds only to a node labelled exactly `m.f()`.
fn lua_call(
    b: &mut Builder,
    c: Node<'_>,
    caller_id: &str,
    table: Option<&str>,
    labels: &HashSet<String>,
    decl: Option<&mut (Node<'_>, Option<String>)>,
    src: &[u8],
) {
    let Some(name) = c.child_by_field_name("name") else {
        return;
    };
    let mut callee = lua_callee_name(name, src);
    // Upstream: a statement is an import only for the bare name (`_lua_is_require_call`), but
    // the regex over a `local` declaration takes `x.require("m")` too.
    let bare = matches!(name.kind(), "identifier" | "variable");
    if callee == "require" && (bare || decl.is_some()) {
        let spec = lua_require_spec(c, src);
        if !spec.is_empty() {
            b.imp(&spec, line(c));
            if let Some(up) = lua_upstream(b, c, caller_id, decl, src)
                && let Some(imp) = b.res.imps.last_mut()
            {
                imp.up = vec![up];
            }
        }
        return;
    }
    // D-202: upstream draws a `calls` edge only from a function body (`engine.py:13800`), so a call
    // at file level (`main()` below its definition) makes none.
    if caller_id == b.file_id {
        return;
    }
    if name.kind() == "dot_index_expression" {
        callee = short_text(node_text(name, src).into_owned());
        b.call(caller_id, &callee, line(c));
        return;
    }
    let mut recv = name
        .child_by_field_name("table")
        .map_or_else(String::new, |t| short_text(node_text(t, src).into_owned()));
    // engine.py:13886: `self:m()` in a method is a call of the sibling `T:m`, else `T.m`.
    if let (true, "self", Some(t)) = (
        name.kind() == "method_index_expression" && !callee.is_empty(),
        recv.as_str(),
        table,
    ) {
        let dot = format!("{t}.{callee}");
        callee = format!("{t}:{callee}");
        if !labels.contains(&callee) && labels.contains(&dot) {
            callee = dot;
        }
        recv.clear();
    }
    b.call_recv(caller_id, &callee, &recv, line(c));
}

/// Go `luaCalleeName`: the trailing simple name of a call target.
fn lua_callee_name(name: Node<'_>, src: &[u8]) -> String {
    let f = match name.kind() {
        "variable" | "identifier" => return lua_simple_name(Some(name), src),
        "dot_index_expression" => name.child_by_field_name("field"),
        "method_index_expression" => name.child_by_field_name("method"),
        _ => None,
    };
    f.map_or_else(String::new, |f| node_text(f, src).into_owned())
}

/// Go `luaRequireSpec`: the string literal passed to require, for both `require("m")` and
/// `require "m"`.
fn lua_require_spec(c: Node<'_>, src: &[u8]) -> String {
    let mut spec = String::new();
    walk(c.child_by_field_name("arguments"), |n| {
        if !spec.is_empty() {
            return false;
        }
        if n.kind() == "string_content" {
            spec = node_text(n, src).into_owned();
            return false;
        }
        true
    });
    spec
}

// Shared tree helpers, used by c/golang/java/js/cpp.

/// Go `childByKind` (`lua.go:223`): the first direct child of `n` with the given kind.
pub(crate) fn child_by_kind<'t>(n: arborist::Node<'t>, kind: &str) -> Option<arborist::Node<'t>> {
    (0..n.child_count())
        .filter_map(|i| n.child(i))
        .find(|c| c.kind() == kind)
}

/// Go `firstNamed` (`lua.go:233`): the first named child of `n`.
pub(crate) fn first_named(n: arborist::Node<'_>) -> Option<arborist::Node<'_>> {
    (0..n.child_count())
        .filter_map(|i| n.child(i))
        .find(|c| c.is_named())
}

#[cfg(test)]
#[path = "tests/lua.rs"]
mod lua_tests;

#[cfg(test)]
#[path = "tests/lua_helpers.rs"]
mod lua_helpers_tests;
