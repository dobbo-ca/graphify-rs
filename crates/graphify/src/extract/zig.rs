//! Port of `zig.go`: functions, container types (struct/enum/union/opaque) plus their
//! methods, `@import` dependencies, and call edges out of a .zig file.
//!
//! Zig has no dedicated class/import statements: types are values bound by a `const`, e.g.
//! `const Foo = struct { ... }`, and imports are `const std = @import("std")`. So a top-level
//! definition is a variable_declaration whose value is a container declaration or an @import
//! builtin, and a method is a function_declaration nested inside a container body.

use std::sync::OnceLock;

use arborist::Node;

use super::builder::{Builder, line, node_text, parse_root, recv_text, walk, walk_kinds};
use super::extract::{Def, Result};
use super::golang::{field_text, unquote};
use super::lua::child_by_kind;
use crate::model::{Confidence, Edge, Relation};

/// Go `extractZig`: `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_zig(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, arborist_grammars::zig::language(), |root| {
        let mut b = Builder::new(rel);

        zig_top(&mut b, root, src);
        b.res
    })
}

/// The declarations under `parent`. Upstream's generic `walk` (`zig.py:86-155`) recurses into
/// every node but a function and a variable declaration: an `ERROR` node, a `comptime` or
/// `test` block, so `_ = @import("x.zig")` there is an import too.
fn zig_top(b: &mut Builder, parent: Node<'_>, src: &[u8]) {
    for i in 0..parent.child_count() {
        let Some(n) = parent.child(i) else { continue };
        match n.kind() {
            "function_declaration" => zig_func(b, n, src),
            "variable_declaration" => zig_var_decl(b, n, src),
            _ => zig_top(b, n, src),
        }
    }
}

/// Go `zigFunc`: records a top-level function definition and the calls in its body.
fn zig_func(b: &mut Builder, n: Node<'_>, src: &[u8]) {
    let name = field_text(n, "name", src);
    if name.is_empty() {
        return;
    }
    let id = b.id(&[&name]);
    b.def(&id, &name, &format!("{name}()"), line(n));
    zig_calls(b, n.child_by_field_name("body"), &id, src);
}

/// Go `zigVarDecl`: handles a `const`/`var` binding. If its value is a container declaration
/// it becomes a type (with nested methods); if its value is an `@import("...")` it becomes an
/// import.
fn zig_var_decl(b: &mut Builder, n: Node<'_>, src: &[u8]) {
    let name = zig_var_name(n, src);
    if name.is_empty() {
        return;
    }
    let Some(val) = zig_var_value(n) else {
        return;
    };
    match val.kind() {
        "struct_declaration" | "enum_declaration" | "union_declaration" | "opaque_declaration" => {
            // D-202: a type found past an `ERROR` has methods labelled `.name()` as upstream
            // writes them (no `labels differ`).
            let past_err = child_by_kind(n, "ERROR").is_some();
            zig_type(b, &name, val, past_err, src)
        }
        "error_set_declaration" => {
            // Upstream `zig.py:173-199`: the type plus a `case_of` member per identifier.
            let type_id = b.id(&[&name]);
            b.def(&type_id, &name, &name, line(n));
            for i in 0..val.child_count() {
                let Some(c) = val.child(i).filter(|c| c.kind() == "identifier") else {
                    continue;
                };
                let mname = node_text(c, src);
                if !mname.is_empty() {
                    b.enum_member(&type_id, &mname, line(c), false, false);
                }
            }
        }
        "builtin_function" => {
            let spec = zig_import_spec(val, src);
            if !spec.is_empty() {
                b.imp(&spec, line(n));
            }
        }
        _ => {}
    }
}

/// Go `zigType`: records a container type definition and each method (a function_declaration
/// directly inside the container body) scoped under it.
fn zig_type(b: &mut Builder, name: &str, container: Node<'_>, past_err: bool, src: &[u8]) {
    let type_id = b.id(&[name]);
    b.def(&type_id, name, name, line(container));

    // Upstream `zig.py:90-117`: the `container_field` members of an enum or tagged union
    // (`union(enum)`, `union(Tag)`: a `(` child) are cases; a bare union's or struct's are not.
    let cases = zig_has_cases(container);
    for i in 0..container.child_count() {
        let Some(m) = container.child(i) else {
            continue;
        };
        if cases && m.kind() == "container_field" {
            zig_case(b, &type_id, m, src);
            continue;
        }
        if m.kind() == "container_field" {
            zig_anon_cases(b, &type_id, m, src);
            continue;
        }
        if m.kind() == "variable_declaration" {
            // Upstream's recursion reaches a container nested in this one.
            zig_var_decl(b, m, src);
            continue;
        }
        if m.kind() != "function_declaration" {
            continue;
        }
        let mname = field_text(m, "name", src);
        if mname.is_empty() {
            continue;
        }
        let mid = b.id(&[name, &mname]);
        let owner = if past_err { "" } else { name };
        b.add_node(&mid, &format!("{owner}.{mname}()"), line(m));
        b.res.edges.push(Edge {
            source: (&type_id).into(),
            target: (&mid).into(),
            relation: Relation::METHOD,
            confidence: Confidence::EXTRACTED,
            source_file: b.src,
            source_location: line(m),
            ..Edge::default()
        });
        // Register under the bare method name so `x.method()` call sites resolve.
        b.res.defs.push(Def {
            id: (&mid).into(),
            name: mname.into(),
            file: (&b.file).into(),
            ..Def::default()
        });
        zig_calls(b, m.child_by_field_name("body"), &mid, src);
    }
}

/// Whether `container`'s `container_field`s are cases: an enum, or a tagged union
/// (`union(enum)`, `union(Tag)`: a `(` child). A bare union's or struct's are not.
fn zig_has_cases(container: Node<'_>) -> bool {
    container.kind() == "enum_declaration"
        || (container.kind() == "union_declaration"
            && (0..container.child_count())
                .any(|i| container.child(i).is_some_and(|c| c.kind() == "(")))
}

/// A case member `m` of the enum `type_id`.
fn zig_case(b: &mut Builder, type_id: &str, m: Node<'_>, src: &[u8]) {
    let mname = match m.child_by_field_name("name") {
        Some(n) => node_text(n, src).into_owned(),
        None => (0..m.child_count())
            .filter_map(|j| m.child(j))
            .find(|c| c.kind() == "identifier")
            .map(|c| node_text(c, src).into_owned())
            .unwrap_or_default(),
    };
    if !mname.is_empty() {
        b.enum_member(type_id, &mname, line(m), false, false);
    }
}

/// An anonymous enum in a field's type (`kind: enum { lo, hi }`): upstream's recursion reaches
/// its members with the enclosing container as parent, so they are cases of `type_id`.
fn zig_anon_cases(b: &mut Builder, type_id: &str, n: Node<'_>, src: &[u8]) {
    for i in 0..n.child_count() {
        let Some(c) = n.child(i) else { continue };
        if c.kind() == "enum_declaration" || c.kind() == "union_declaration" {
            if zig_has_cases(c) {
                for j in 0..c.child_count() {
                    if let Some(m) = c.child(j).filter(|m| m.kind() == "container_field") {
                        zig_case(b, type_id, m, src);
                    }
                }
            }
        } else {
            zig_anon_cases(b, type_id, c, src);
        }
    }
}

/// Go `zigVarName`: the bound name of a variable_declaration: the leading `identifier` child
/// (the `:` type and any alignment clauses come after it).
fn zig_var_name(n: Node<'_>, src: &[u8]) -> String {
    for i in 0..n.child_count() {
        let Some(c) = n.child(i) else { continue };
        if c.kind() == "identifier" {
            return node_text(c, src).into_owned();
        }
    }
    String::new()
}

/// Go `zigVarValue`: the value expression of a variable_declaration (the node after `=`),
/// skipping the name identifier, the `type` field, and the alignment/section metadata that can
/// precede it.
fn zig_var_value(n: Node<'_>) -> Option<Node<'_>> {
    let type_field = n.child_by_field_name("type");
    let mut seen_name = false;
    for i in 0..n.child_count() {
        let Some(c) = n.child(i) else { continue };
        if !c.is_named() {
            continue;
        }
        if type_field.is_some_and(|t| c.equals(t)) {
            continue;
        }
        match c.kind() {
            "identifier" => {
                if !seen_name {
                    seen_name = true;
                    continue;
                }
                return Some(c);
            }
            // D-202: upstream scans every child for the value (`zig.py:145-152`), so an `ERROR`
            // between the name and the value (`const Err\0r = error{ Foo };`) is no value.
            "byte_alignment" | "address_space" | "link_section" | "string" | "ERROR" => continue,
            _ => {}
        }
        return Some(c);
    }
    None
}

/// Go `zigImportSpec`: the imported path for an `@import("path")` builtin, or "" if the
/// builtin is something else.
fn zig_import_spec(bf: Node<'_>, src: &[u8]) -> String {
    let mut ident = None;
    let mut args = None;
    for i in 0..bf.child_count() {
        let Some(c) = bf.child(i) else { continue };
        match c.kind() {
            "builtin_identifier" => ident = Some(c),
            "arguments" => args = Some(c),
            _ => {}
        }
    }
    let (Some(ident), Some(args)) = (ident, args) else {
        return String::new();
    };
    if node_text(ident, src) != "@import" {
        return String::new();
    }
    let mut spec = String::new();
    walk(Some(args), |c| {
        if !spec.is_empty() {
            return false;
        }
        if c.kind() == "string" {
            spec = unquote(&node_text(c, src));
            return false;
        }
        true
    });
    spec
}

/// Go `zigCallKinds`.
static ZIG_CALL_KINDS: OnceLock<u32> = OnceLock::new();

/// Go `zigCalls`: walks a function body and records each call site, attributing it to
/// `caller_id`. Direct calls (`f()`) record the identifier; field/method calls (`x.f()`)
/// record the trailing member name.
fn zig_calls(b: &mut Builder, body: Option<Node<'_>>, caller_id: &str, src: &[u8]) {
    if body.is_none() {
        return;
    }
    let mask = *ZIG_CALL_KINDS.get().expect("register_kinds");
    walk_kinds(body, mask, |c| {
        let Some(func) = c.child_by_field_name("function") else {
            return true;
        };
        match func.kind() {
            "identifier" => b.call(caller_id, &node_text(func, src), line(c)),
            "field_expression" => {
                if let Some(m) = func.child_by_field_name("member") {
                    b.call_recv(
                        caller_id,
                        &node_text(m, src),
                        &recv_text(Some(func), Some(m), src),
                        line(c),
                    );
                }
            }
            _ => {}
        }
        true
    });
}

/// Names this language's kinds in Go's init order and stores its masks (see `kinds`).
pub(super) fn register_kinds() {
    let _ = ZIG_CALL_KINDS.set(arborist_grammars::zig::language().kind_mask(&["call_expression"]));
}

#[cfg(test)]
#[path = "tests/zig.rs"]
mod zig_tests;
