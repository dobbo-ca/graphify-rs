//! Port of `java.go`: types (class/interface/enum/record/annotation), their methods, imports,
//! and call edges out of a .java file. Java has no top-level functions, so every method is scoped
//! under its enclosing type. Methods are registered under their bare name so `x.method()` call
//! sites resolve.

use crate::fasthash::{HashMap, HashSet};
use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::OnceLock;

use arborist::Node;
use gostd::strings::equal_fold;

use super::builder::{
    Builder, Climber, base_type_name, bind_type, kids, line, named_kids, node_text, parse_root,
    recv_text, walk, walk_kinds,
};
use super::extract::{CallText, Def, INDIRECT_RECV, Imp, Result};
use super::golang::field_text;
use super::lua::child_by_kind;
use super::python::set;
use super::resolve::{MD_BUILTIN_GLOBALS, NamesIn, contains, keep, text, unique};
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, File, Relation, Text, file_of};

/// D-1370: the anonymous classes around one that is a node, at most: the calls in each are read
/// again for the one around it.
const MAX_NEST: usize = 64;

/// D-242: the relation of the reference from an anonymous class to the type after its `new`. The
/// resolver takes it as the class's base and makes no edge; it also marks the node as anonymous.
pub(crate) const JAVA_ANON_BASE: &str = "java_anon_base";

/// The callee of a `new T()`, whose receiver is `#T`. A keyword, so no method has the name.
const JAVA_NEW: &str = "new";

/// Go `extractJava`: `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_java(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, arborist_grammars::java::language(), |root| {
        let mut b = Builder::new(rel);
        b.java_names = Rc::new(JavaNames::new(root, src));
        // Go `javaRets` (a map on the builder): method id -> declared return type.
        let mut rets: HashMap<String, String> = HashMap::default();

        java_walk(&mut b, &mut rets, root, src);
        b.flush_fields();
        for d in &b.res.defs {
            if let Some(t) = rets.remove(d.id.as_str())
                && !t.is_empty()
            {
                b.res.java_rets.push(format!("{} {}", d.id, t));
            }
        }
        // Upstream's nested types that have no node shadow namesakes.
        let mut seen: HashSet<String> = HashSet::default();
        let mask = *JAVA_SHADOW_KINDS.get().expect("register_kinds");
        let mut climber = Climber::new(root, Vec::new());
        walk_kinds(Some(root), mask, |n| {
            let ups = climber.climb(n);
            if ups.first().is_some_and(|p| p.kind() != "program") && !java_has_node(&ups) {
                let name = field_text(n, "name", src);
                if !name.is_empty() && !seen.contains(&name) {
                    b.res.java_rets.push(format!(" {name}"));
                    seen.insert(name);
                }
            }
            true
        });
        b.res
    })
}

/// Upstream's generic walk: a type, import or method found anywhere outside a type (an `ERROR`
/// node of a truncated or mutated file holds them) counts as at the top. A method there has no
/// owner, so it is a file-level function `name()` (a constructor too).
fn java_walk(b: &mut Builder, rets: &mut HashMap<String, String>, n: Node<'_>, src: &[u8]) {
    for c in kids(n) {
        match c.kind() {
            "class_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "record_declaration"
            | "annotation_type_declaration" => java_type(b, rets, c, None, src),
            "method_declaration" | "constructor_declaration" => java_function(b, rets, c, src),
            "import_declaration" => java_import(b, c, src),
            "package_declaration" if n.kind() == "program" => b.res.go_pkg = jvm_package(c, src),
            _ => java_walk(b, rets, c, src),
        }
    }
}

/// A method outside any type (see [`java_walk`]): `name()` under the file, with its calls and the
/// types of its parameters, return and annotations.
fn java_function(b: &mut Builder, rets: &mut HashMap<String, String>, m: Node<'_>, src: &[u8]) {
    let name = field_text(m, "name", src);
    if name.is_empty() {
        return;
    }
    let id = b.id(&[&name]);
    b.def(&id, &name, &format!("{name}()"), line(m));
    let skip = java_type_params(m, src, &HashSet::default());
    let anon = java_anon_classes(m.child_by_field_name("body"));
    java_calls(b, m.child_by_field_name("body"), &id, &anon, src);
    java_anon(b, rets, &id, &anon, &skip, src);
    let refs = b.res.type_refs.len();
    if let Some(ps) = m.child_by_field_name("parameters") {
        for i in 0..ps.named_child_count() {
            if let Some(p) = ps.named_child(i) {
                match p.kind() {
                    "formal_parameter" => {
                        java_type_refs(b, &id, p.child_by_field_name("type"), &skip, false, src)
                    }
                    "spread_parameter" => {
                        java_type_refs(b, &id, java_spread_type(p), &skip, false, src)
                    }
                    _ => {}
                }
            }
        }
    }
    java_type_refs(b, &id, m.child_by_field_name("type"), &skip, false, src);
    java_annotations(b, &id, m, &skip, src);
    // Upstream finds a type named like the function (`Size` in `size()`) under the function's own id.
    // D-189: a type the file imports by name gets no edge (upstream makes the full-name node).
    let kept = b.res.type_refs.split_off(refs);
    let imps = &b.res.imps;
    let keep = |t: &&crate::extract::extract::TypeRef| {
        !equal_fold(&t.name, &name)
            && !imps
                .iter()
                .any(|i| i.spec.rsplit('.').next() == Some(t.name.as_str()))
    };
    let kept: Vec<_> = kept.iter().filter(keep).cloned().collect();
    b.res.type_refs.extend(kept);
}

/// D-162: a nested type that [`java_type`] reads (a member of a type, however deep) has a node, so
/// it no longer shadows its namesakes.
fn java_has_node(ups: &[Node<'_>]) -> bool {
    let other = ups.iter().find(|x| {
        !matches!(
            x.kind(),
            "class_declaration"
                | "interface_declaration"
                | "enum_declaration"
                | "record_declaration"
                | "annotation_type_declaration"
                | "class_body"
                | "interface_body"
                | "enum_body"
                | "enum_body_declarations"
                | "annotation_type_body"
        )
    });
    other.is_some_and(|x| x.kind() == "program")
}

/// Go `javaShadowKinds` (`java.go:61`).
static JAVA_SHADOW_KINDS: OnceLock<u32> = OnceLock::new();

/// Go `javaType`: records a type definition and the methods/constructors in its body, scoping
/// each method under the type's name.
///
/// D-162: a type nested in `outer` (id, name) is keyed under the outer type's id, with a `contains`
/// edge from it and no def, so same-named nested types of two owners stay apart.
fn java_type(
    b: &mut Builder,
    rets: &mut HashMap<String, String>,
    n: Node<'_>,
    outer: Option<(&str, &str, &HashSet<String>)>,
    src: &[u8],
) {
    let name = field_text(n, "name", src);
    if name.is_empty() {
        return;
    }
    let type_id = if let Some((oid, _, _)) = outer {
        let id = b.child_id(oid, &name);
        b.add_node(&id, &name, line(n));
        b.res.edges.push(Edge {
            source: oid.into(),
            target: (&id).into(),
            relation: Relation::CONTAINS,
            confidence: Confidence::EXTRACTED,
            source_file: b.src,
            source_location: line(n),
            ..Edge::default()
        });
        id
    } else {
        let id = b.id(&[&name]);
        b.def(&id, &name, &name, line(n));
        id
    };
    // A nested type sees its owner's type parameters and nested types, its own name and its
    // siblings. A reference to one of those is marked: it binds that type or nothing.
    let mut own = HashSet::default();
    java_nested_types(n, src, &mut own);
    if outer.is_some() {
        own.insert(name.clone());
    }
    own.retain(|t| b.java_nested.insert(t.clone()));
    let skip = java_type_params(n, src, outer.map_or(&HashSet::default(), |o| o.2));
    java_supertypes(b, &type_id, n, &skip, src);
    java_annotations(b, &type_id, n, &skip, src);
    if n.kind() == "record_declaration" {
        java_record_components(b, &type_id, &name, n, &skip, src);
    }

    if let Some(body) = n.child_by_field_name("body") {
        java_body(b, rets, &type_id, &name, n, body, &skip, src);
    }
    for t in &own {
        b.java_nested.remove(t);
    }
}

/// The members of the `body` of the type or anonymous class `owner`.
#[allow(clippy::too_many_arguments)]
fn java_body(
    b: &mut Builder,
    rets: &mut HashMap<String, String>,
    type_id: &str,
    name: &str,
    owner: Node<'_>,
    body: Node<'_>,
    skip: &HashSet<String>,
    src: &[u8],
) {
    let declared = OnceCell::new();
    for m in kids(body) {
        match m.kind() {
            "method_declaration" | "constructor_declaration" => {
                java_member(b, rets, type_id, name, m, skip, src)
            }
            "field_declaration" | "constant_declaration" => {
                if m.kind() == "field_declaration" {
                    java_field_types(b, type_id, m, src);
                    java_lombok_getters(b, rets, (type_id, name), (owner, body), m, &declared, src);
                    java_type_refs(b, type_id, m.child_by_field_name("type"), skip, false, src);
                }
                // D-390: an anonymous class is named after its base, so its fields get no node.
                // D-242: and their calls are those of the method around it.
                if owner.kind() != "object_creation_expression" {
                    java_field_nodes(b, type_id, name, m, src);
                    java_init_calls(b, type_id, m, src);
                }
            }
            "static_initializer" | "block" if owner.kind() != "object_creation_expression" => {
                java_init_calls(b, type_id, m, src);
            }
            "annotation_type_element_declaration" => {
                java_type_refs(b, type_id, m.child_by_field_name("type"), skip, true, src)
            }
            "class_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "record_declaration"
            | "annotation_type_declaration" => {
                java_type(b, rets, m, Some((type_id, name, skip)), src)
            }
            "enum_constant" => java_enum_constant(b, rets, type_id, m, src),
            "enum_body_declarations" => {
                for j in 0..m.named_child_count() {
                    let Some(f) = m.named_child(j) else { continue };
                    match f.kind() {
                        // Upstream labels an enum's methods `.name()`, with no type before the dot.
                        "method_declaration" | "constructor_declaration" => {
                            java_member(b, rets, type_id, "", f, skip, src)
                        }
                        "field_declaration" => {
                            java_type_refs(
                                b,
                                type_id,
                                f.child_by_field_name("type"),
                                skip,
                                false,
                                src,
                            );
                            java_field_nodes(b, type_id, name, f, src);
                            java_init_calls(b, type_id, f, src);
                        }
                        "static_initializer" | "block" => java_init_calls(b, type_id, f, src),
                        "class_declaration"
                        | "interface_declaration"
                        | "enum_declaration"
                        | "record_declaration"
                        | "annotation_type_declaration" => {
                            java_type(b, rets, f, Some((type_id, name, skip)), src)
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

/// D-390: keeps each name a field or constant declaration `f` of the type `owner` declares.
fn java_field_nodes(b: &mut Builder, owner_id: &str, owner: &str, f: Node<'_>, src: &[u8]) {
    let kind = if f.kind() == "constant_declaration" {
        "const"
    } else {
        "field"
    };
    for i in 0..f.named_child_count() {
        if let Some(d) = f.named_child(i)
            && d.kind() == "variable_declarator"
        {
            b.field(owner_id, owner, &field_text(d, "name", src), kind, line(d));
        }
    }
}

/// graphify-rs-0gc.91 (D-105): records the declared type of each field of `owner_id` in
/// `java_rets` under the key `owner_id.name` (an id has no dot), so `Type.field.m()` can be typed.
fn java_field_types(b: &mut Builder, owner_id: &str, f: Node<'_>, src: &[u8]) {
    // One of no project type hides the field of its name in a base (D-566).
    let t = java_recv_type(f.child_by_field_name("type"), &b.java_names, src);
    for i in 0..f.named_child_count() {
        if let Some(d) = f.named_child(i)
            && d.kind() == "variable_declarator"
        {
            let name = field_text(d, "name", src);
            if !name.is_empty() {
                b.res.java_rets.push(format!("{owner_id}.{name} {t}"));
            }
        }
    }
}

/// Upstream's `^\s*import\s+lombok\s*\.\s*(?:Getter|\*)\s*;` (MULTILINE): whitespace, newlines
/// included, may sit between the tokens.
fn lombok_imported(src: &[u8]) -> bool {
    fn ws(s: &[u8]) -> &[u8] {
        let n = s
            .iter()
            .take_while(|b| b.is_ascii_whitespace() || **b == 0x0b)
            .count();
        &s[n..]
    }
    fn matches(s: &[u8]) -> Option<()> {
        let s = ws(s).strip_prefix(b"import")?;
        let t = ws(s);
        if t.len() == s.len() {
            return None;
        }
        let s = ws(t.strip_prefix(b"lombok")?).strip_prefix(b".")?;
        let s = ws(s);
        let s = s.strip_prefix(b"Getter").or_else(|| s.strip_prefix(b"*"))?;
        ws(s).starts_with(b";").then_some(())
    }
    // A blank line has nothing that the line after it does not have.
    src.split_inclusive(|b| *b == b'\n')
        .scan(0, |at, line| {
            Some((std::mem::replace(at, *at + line.len()), line))
        })
        .filter(|(_, line)| !ws(line).is_empty())
        .any(|(i, _)| matches(&src[i..]).is_some())
}

/// The `@Getter` annotation on `decl` when it is Lombok's: `@lombok.Getter`, or a bare `@Getter`
/// when the file imports `lombok.Getter` or `lombok.*`. `Some(true)` for `@Getter(AccessLevel.NONE)`.
fn lombok_getter(decl: Node<'_>, names: &JavaNames, src: &[u8]) -> Option<bool> {
    let imported = || *names.lombok.get_or_init(|| lombok_imported(src));
    for i in 0..decl.named_child_count() {
        let Some(mods) = decl.named_child(i).filter(|m| m.kind() == "modifiers") else {
            continue;
        };
        for j in 0..mods.named_child_count() {
            let Some(a) = mods.named_child(j) else {
                continue;
            };
            if a.kind() != "marker_annotation" && a.kind() != "annotation" {
                continue;
            }
            let raw = a.child_by_field_name("name").map(|n| node_text(n, src));
            match raw.as_deref() {
                Some("lombok.Getter") => {}
                Some("Getter") if imported() => {}
                _ => continue,
            }
            let none = a
                .child_by_field_name("arguments")
                .is_some_and(|x| node_text(x, src).contains("NONE"));
            return Some(none);
        }
    }
    None
}

/// Whether the member `m` has the modifier `static`.
fn java_static(m: Node<'_>) -> bool {
    (0..m.named_child_count())
        .filter_map(|i| m.named_child(i))
        .filter(|m| m.kind() == "modifiers")
        .any(|m| {
            (0..m.child_count())
                .filter_map(|i| m.child(i))
                .any(|c| c.kind() == "static")
        })
}

/// Upstream #5148 (D-135): Lombok `@Getter` writes `getX()` / `isX()` at compile time, so the
/// field gets the getter node a hand-written one would have, typed by the field. A field
/// annotation covers a static field, a class annotation instance fields only; a zero-argument
/// method of the same name (any case) in the class body suppresses it.
fn java_lombok_getters(
    b: &mut Builder,
    rets: &mut HashMap<String, String>,
    (type_id, type_name): (&str, &str),
    (owner, body): (Node<'_>, Node<'_>),
    f: Node<'_>,
    // The methods of `body` with no parameter, read at the first getter.
    declared: &OnceCell<HashSet<String>>,
    src: &[u8],
) {
    let on = match lombok_getter(f, &b.java_names, src) {
        Some(none) => !none,
        None => !java_static(f) && lombok_getter(owner, &b.java_names, src) == Some(false),
    };
    if !on {
        return;
    }
    let ty = f.child_by_field_name("type");
    let t = java_recv_type(ty, &b.java_names, src);
    let boolean = ty.is_some_and(|t| node_text(t, src) == "boolean");
    let declared = declared.get_or_init(|| {
        kids(body)
            .filter(|c| c.kind() == "method_declaration")
            .filter(|c| {
                c.child_by_field_name("parameters").is_some_and(|ps| {
                    !(0..ps.child_count())
                        .filter_map(|i| ps.child(i))
                        .any(|p| p.kind() == "formal_parameter" || p.kind() == "spread_parameter")
                })
            })
            .map(|c| gostd::strings::to_lower(&field_text(c, "name", src)))
            .collect()
    });
    for i in 0..f.named_child_count() {
        let Some(d) = f
            .named_child(i)
            .filter(|d| d.kind() == "variable_declarator")
        else {
            continue;
        };
        let field = field_text(d, "name", src);
        if field.is_empty() {
            continue;
        }
        let getter = if boolean
            && field.starts_with("is")
            && field[2..].starts_with(gostd::unicode::is_upper)
        {
            field
        } else {
            let mut cs = field.chars();
            let head: String = cs
                .next()
                .map(gostd::unicode::to_upper)
                .into_iter()
                .collect();
            format!(
                "{}{head}{}",
                if boolean { "is" } else { "get" },
                cs.as_str()
            )
        };
        if declared.contains(&gostd::strings::to_lower(&getter)) {
            continue;
        }
        let gid = b.child_id(type_id, &getter);
        if b.res.defs.iter().any(|d| d.id == gid) {
            continue;
        }
        rets.insert(format!("{gid}\0"), "0".to_string());
        b.res.java_ovl.push(format!("a {gid} 0"));
        b.add_node(&gid, &format!("{type_name}.{getter}()"), line(f));
        b.res.edges.push(Edge {
            source: type_id.into(),
            target: (&gid).into(),
            relation: Relation::METHOD,
            confidence: Confidence::EXTRACTED,
            source_file: b.src,
            source_location: line(f),
            ..Edge::default()
        });
        b.res.defs.push(Def {
            id: (&gid).into(),
            name: getter.into(),
            file: (&b.file).into(),
            ..Def::default()
        });
        bind_type(rets, &gid, &t);
    }
}

/// Go `javaMember`: records a method/constructor scoped under `owner_id` (a type or an enum
/// constant with an anonymous body), labelled `owner_name.method()`. It is registered under the
/// bare method name so `x.method()` call sites resolve.
fn java_member(
    b: &mut Builder,
    rets: &mut HashMap<String, String>,
    owner_id: &str,
    owner_name: &str,
    m: Node<'_>,
    skip: &HashSet<String>,
    src: &[u8],
) {
    let mname = field_text(m, "name", src);
    if mname.is_empty() {
        return;
    }
    let mut mid = b.child_id(owner_id, &mname);
    // D-128: the first overload keeps the plain id; a later one is keyed by arity and erased
    // signature. `java_ovl` lists each overloaded name's group (`m first id arity`).
    let (arity, sig) = java_signature(m, src);
    let is_static = java_static(m);
    let mut first_id = None;
    // ponytail: a scan of the file's defs per method; an index if a file with thousands of methods shows up
    if let Some(d) = b.res.defs.iter_mut().find(|d| d.id == mid) {
        let first = d.id;
        // D-394: the first overload stands for the group.
        d.is_static |= is_static;
        let key = format!("m {first} {first} ");
        if !b.res.java_ovl.iter().any(|s| s.starts_with(&key)) {
            let a = rets.get(&format!("{first}\0")).cloned().unwrap_or_default();
            b.res.java_ovl.push(format!("{key}{a}"));
        }
        mid = b.child_id(owner_id, &format!("{mname}({sig})"));
        b.res.java_ovl.push(format!("m {first} {mid} {arity}"));
        first_id = Some(first);
    } else {
        b.res.java_ovl.push(format!("a {mid} {arity}"));
    }
    rets.insert(format!("{mid}\0"), arity);
    b.add_node(&mid, &format!("{owner_name}.{mname}()"), line(m));
    b.res.edges.push(Edge {
        source: owner_id.into(),
        target: (&mid).into(),
        relation: Relation::METHOD,
        confidence: Confidence::EXTRACTED,
        source_file: b.src,
        source_location: line(m),
        ..Edge::default()
    });
    b.res.defs.push(Def {
        id: (&mid).into(),
        name: mname.into(),
        file: (&b.file).into(),
        is_static,
        ..Def::default()
    });
    let mut anon = java_anon_classes(m.child_by_field_name("body"));
    // D-1370: deeper anonymous classes have no node; their calls are this method's.
    if b.java_anon >= MAX_NEST {
        anon.clear();
    }
    java_calls(b, m.child_by_field_name("body"), &mid, &anon, src);
    if m.kind() == "method_declaration" {
        // Chain links type the first overload: it keeps agreement or clears.
        let ret = java_recv_type(m.child_by_field_name("type"), &b.java_names, src);
        bind_type(rets, &mid, &ret);
        if let Some(first) = &first_id {
            bind_type(rets, first, &ret);
        }
    }

    let skip = java_type_params(m, src, skip);
    if let Some(ps) = m.child_by_field_name("parameters") {
        for i in 0..ps.named_child_count() {
            // D-131: a varargs parameter references its element type.
            if let Some(p) = ps.named_child(i) {
                match p.kind() {
                    "formal_parameter" => {
                        java_type_refs(b, &mid, p.child_by_field_name("type"), &skip, false, src)
                    }
                    "spread_parameter" => {
                        java_type_refs(b, &mid, java_spread_type(p), &skip, false, src)
                    }
                    _ => {}
                }
            }
        }
    }
    java_type_refs(b, &mid, m.child_by_field_name("type"), &skip, false, src);
    java_annotations(b, &mid, m, &skip, src);
    java_anon(b, rets, &mid, &anon, &skip, src);
}

/// The outermost anonymous classes of a method body, in source order. Upstream stops at a nested
/// method and at a lambda.
fn java_anon_classes(body: Option<Node<'_>>) -> Vec<Node<'_>> {
    let mut out = Vec::new();
    let mut stack: Vec<Node<'_>> = body.into_iter().collect();
    while let Some(n) = stack.pop() {
        match n.kind() {
            "method_declaration" | "lambda_expression" => {}
            "object_creation_expression" if child_by_kind(n, "class_body").is_some() => out.push(n),
            _ => {
                let at = stack.len();
                stack.extend(kids(n));
                stack[at..].reverse();
            }
        }
    }
    out
}

/// The spans, in source order, of the methods, constructors and member types that [`java_body`]
/// reads in the anonymous class body `n`. Its other calls (field initialisers, initialiser blocks)
/// have no member to take them and stay the enclosing method's, as upstream.
fn java_member_spans(n: Node<'_>, out: &mut Vec<std::ops::Range<u32>>) {
    for c in kids(n) {
        if matches!(
            c.kind(),
            "method_declaration"
                | "constructor_declaration"
                | "class_declaration"
                | "interface_declaration"
                | "enum_declaration"
                | "record_declaration"
                | "annotation_type_declaration"
        ) {
            out.push(c.start_byte()..c.end_byte());
        }
    }
}

/// #368 (D-242): a node for each anonymous class of the method `method_id`, as upstream 0.9.126:
/// labelled with the type after `new`, contained by the method, no inherits or implements edge.
/// Its defs are `nested`: no name alone reaches them.
fn java_anon(
    b: &mut Builder,
    rets: &mut HashMap<String, String>,
    method_id: &str,
    anon: &[Node<'_>],
    skip: &HashSet<String>,
    src: &[u8],
) {
    for &n in anon {
        let (Some(t), Some(body)) = (
            n.child_by_field_name("type"),
            child_by_kind(n, "class_body"),
        ) else {
            continue;
        };
        let text = node_text(t, src);
        let label = gostd::strings::trim_space(&text);
        let loc = line(n);
        // A second one of the same type on the same line gets a salted id.
        let id = b.claim(
            make_id(&[method_id, &format!("object:{label}"), &loc.to_string()]),
            &format!("{method_id}\0{}", n.start_byte()),
        );
        b.add_node(&id, label, loc);
        b.res.edges.push(Edge {
            source: method_id.into(),
            target: (&id).into(),
            relation: Relation::CONTAINS,
            confidence: Confidence::EXTRACTED,
            source_file: b.src,
            source_location: loc,
            ..Edge::default()
        });
        // A member type in scope has no def: "-" binds no namesake of it, and marks the node.
        let base = base_type_name(label);
        let nested = skip.contains(&base) || b.java_nested.contains(&base);
        let base = if nested { "-" } else { &base };
        b.type_ref(&id, base, JAVA_ANON_BASE, loc);
        let defs = b.res.defs.len();
        let mut skip = skip.clone();
        java_nested_types(n, src, &mut skip);
        b.java_anon += 1;
        java_body(b, rets, &id, label, n, body, &skip, src);
        b.java_anon -= 1;
        for d in &mut b.res.defs[defs..] {
            d.nested = true;
        }
    }
}

/// The type node of a `spread_parameter`: its first child that is not modifiers or the name.
fn java_spread_type(p: Node<'_>) -> Option<Node<'_>> {
    (0..p.named_child_count())
        .filter_map(|j| p.named_child(j))
        .find(|c| c.kind() != "modifiers" && c.kind() != "variable_declarator")
}

/// D-128: a method's arity (`2`, or `2+` with a varargs last parameter) and its erased signature
/// (`2:int,String[]`): each parameter type without type arguments or spaces.
fn java_signature(m: Node<'_>, src: &[u8]) -> (String, String) {
    let mut types: Vec<String> = Vec::new();
    let mut varargs = false;
    if let Some(ps) = m.child_by_field_name("parameters") {
        for i in 0..ps.named_child_count() {
            let Some(p) = ps.named_child(i) else { continue };
            let spread = p.kind() == "spread_parameter";
            if p.kind() != "formal_parameter" && !spread {
                continue;
            }
            let t = p.child_by_field_name("type").or_else(|| {
                (0..p.named_child_count())
                    .filter_map(|j| p.named_child(j))
                    .find(|c| c.kind() != "modifiers" && c.kind() != "variable_declarator")
            });
            let mut depth = 0;
            let mut ty = String::new();
            for ch in t.map(|t| node_text(t, src)).unwrap_or_default().chars() {
                match ch {
                    '<' => depth += 1,
                    '>' => depth -= 1,
                    _ if depth == 0 && !gostd::unicode::is_space(ch) => ty.push(ch),
                    _ => {}
                }
            }
            if spread {
                varargs = true;
                ty.push_str("[]");
            }
            types.push(ty);
        }
    }
    let arity = format!("{}{}", types.len(), if varargs { "+" } else { "" });
    (arity, format!("{}:{}", types.len(), types.join(",")))
}

/// Go `javaEnumConstant`: records an enum constant as a `case_of` the enum type. A constant with
/// an anonymous class body (`MONDAY { void greet(){} }`) descends so the body's methods attach to
/// the constant rather than being dropped.
fn java_enum_constant(
    b: &mut Builder,
    rets: &mut HashMap<String, String>,
    type_id: &str,
    n: Node<'_>,
    src: &[u8],
) {
    let cname = field_text(n, "name", src);
    if cname.is_empty() {
        return;
    }
    let cid = b.child_id(type_id, &cname);
    b.add_node(&cid, &cname, line(n));
    b.res.edges.push(Edge {
        source: type_id.into(),
        target: (&cid).into(),
        relation: Relation::CASE_OF,
        confidence: Confidence::EXTRACTED,
        source_file: b.src,
        source_location: line(n),
        ..Edge::default()
    });
    // D-566: `Status.OK` is a `Status`.
    b.res.java_rets.push(format!("{type_id}.{cname} ="));
    if let Some(args) = n.child_by_field_name("arguments") {
        java_code_calls(b, type_id, n.parent(), args, src);
    }
    let none = HashSet::default();
    for i in 0..n.child_count() {
        let Some(body) = n.child(i) else { continue };
        if body.kind() != "class_body" {
            continue;
        }
        for m in kids(body) {
            match m.kind() {
                "method_declaration" | "constructor_declaration" => {
                    java_member(b, rets, &cid, &cname, m, &none, src)
                }
                "field_declaration" => {
                    java_type_refs(b, &cid, m.child_by_field_name("type"), &none, false, src)
                }
                _ => {}
            }
        }
    }
}

/// graphify-rs-0gc.24 (D-097): the dotted name of a `package` clause, kept in `Result::go_pkg`
/// (a Java or Kotlin file has no Go package).
pub(super) fn jvm_package(n: Node<'_>, src: &[u8]) -> String {
    (0..n.child_count())
        .filter_map(|i| n.child(i))
        .find(|c| {
            matches!(
                c.kind(),
                "scoped_identifier" | "qualified_identifier" | "identifier"
            )
        })
        .map(|c| node_text(c, src).into_owned())
        .unwrap_or_default()
}

/// Go `javaImport`: records the imported type or package path. A trailing `.*` (on-demand
/// import) is stripped to the package path.
fn java_import(b: &mut Builder, n: Node<'_>, src: &[u8]) {
    for i in 0..n.child_count() {
        let Some(c) = n.child(i) else { continue };
        if c.kind() == "scoped_identifier" || c.kind() == "identifier" {
            let text = node_text(c, src);
            let spec = text.strip_suffix(".*").unwrap_or(&text);
            b.imp(spec, line(n));
            // D-166: `w spec` marks an on-demand import (an `asterisk` child), which names no type.
            if (0..n.child_count()).any(|k| n.child(k).is_some_and(|c| c.kind() == "asterisk")) {
                b.res.java_ovl.push(format!("w {spec}"));
            }
            return;
        }
    }
}

/// Go `javaCallKinds` (`java.go:186`).
static JAVA_CALL_KINDS: OnceLock<u32> = OnceLock::new();

/// Go `javaCalls`: walks a method body and records each invocation and each `new T()`. Both direct
/// calls (`f()`) and object/method calls (`x.f()`) are recorded by the invoked name. Calls
/// in the methods of `anon` and of their member types belong to those (see
/// [`java_member_spans`]).
fn java_calls(
    b: &mut Builder,
    body: Option<Node<'_>>,
    caller_id: &str,
    anon: &[Node<'_>],
    src: &[u8],
) {
    let Some(body) = body else { return };
    let method = body.parent();
    let params = method.and_then(|m| m.child_by_field_name("parameters"));
    let from = (method.and_then(|m| m.parent()), params);
    java_calls_in(b, body, caller_id, anon, from, false, src);
}

/// D-566: the calls of the initializer `m` of the type `type_id` (the values of a field, or a
/// `{ }` block) are the type's.
fn java_init_calls(b: &mut Builder, type_id: &str, m: Node<'_>, src: &[u8]) {
    if !matches!(m.kind(), "field_declaration" | "constant_declaration") {
        return java_code_calls(b, type_id, m.parent(), m, src);
    }
    for i in 0..m.named_child_count() {
        let value = m
            .named_child(i)
            .and_then(|d| d.child_by_field_name("value"));
        if let Some(value) = value {
            java_code_calls(b, type_id, m.parent(), value, src);
        }
    }
}

/// The calls of `code`, which runs when the type `type_id` with the members `owner` is set up.
fn java_code_calls(
    b: &mut Builder,
    type_id: &str,
    owner: Option<Node<'_>>,
    code: Node<'_>,
    src: &[u8],
) {
    let anon = java_anon_classes(Some(code));
    java_calls_in(b, code, type_id, &anon, (owner, None), true, src);
}

/// [`java_calls`] of code with the parameters `params` in a type with the members `owner`. `init`:
/// the caller is a type, not a method, and a call whose receiver nothing types is dropped.
fn java_calls_in(
    b: &mut Builder,
    body: Node<'_>,
    caller_id: &str,
    anon: &[Node<'_>],
    (owner, params): (Option<Node<'_>>, Option<Node<'_>>),
    init: bool,
    src: &[u8],
) {
    let names = Rc::clone(&b.java_names);
    let fields = owner.and_then(|o| names.fields.get(&o.start_byte()));
    let mut scope = JavaScope {
        fields,
        own: java_own_receivers(fields, params, body, &names, src),
        names: &names,
        inherited: init,
    };
    let mask = *JAVA_CALL_KINDS.get().expect("register_kinds");
    let (locals, nested) = java_local_types(body, src);
    let mut skip = Vec::new();
    for body in anon.iter().filter_map(|n| child_by_kind(*n, "class_body")) {
        java_member_spans(body, &mut skip);
    }
    walk_kinds(Some(body), mask, |c| {
        if in_spans(&skip, c) {
            return true;
        }
        if c.kind() == "object_creation_expression" {
            // An anonymous class may be of an interface, which has no constructor (D-242).
            if child_by_kind(c, "class_body").is_none() && !(init && in_spans(&nested, c)) {
                let t = java_recv_type(c.child_by_field_name("type"), &names, src);
                if !t.is_empty() {
                    b.call_recv(caller_id, JAVA_NEW, &format!("#{t}"), line(c));
                }
            }
            return true;
        }
        if c.kind() == "method_reference" {
            scope.inherited = true;
            if let Some((recv, name)) = java_method_reference(c, src)
                && !in_spans(&nested, c)
                && let (chain, true) = java_chain(Some(recv), &scope, src, 0)
            {
                let recv = format!("{INDIRECT_RECV}#{chain}");
                b.call_recv(caller_id, &node_text(name, src), &recv, line(c));
            }
            scope.inherited = init;
            return true;
        }
        if let Some(name) = c.child_by_field_name("name") {
            let object = c.child_by_field_name("object");
            // Upstream binds no bare call to a builtin global's name (`set(x)`, `max(a, b)`).
            if object.is_none() && MD_BUILTIN_GLOBALS.contains(&&*node_text(name, src)) {
                return true;
            }
            // #931: a method of a local or an anonymous class around the call hides the caller's.
            let mut around = (locals.iter()).filter(|t| t.span.contains(&c.start_byte()));
            if object.is_none()
                && around
                    .clone()
                    .any(|t| t.methods.contains(&*node_text(name, src)))
            {
                return true;
            }
            let mut recv = recv_text(Some(c), Some(name), src);
            if init {
                // `Type.m()` is looked up as in a method.
                let of_type = object.is_some_and(|o| {
                    o.kind() == "identifier"
                        && java_upper(&recv)
                        && scope.typed(&recv).is_none()
                        && !names.bound(&recv, o.start_byte())
                });
                if in_spans(&nested, c) {
                    return true;
                }
                if !of_type {
                    recv = match object.map(|o| java_chain(Some(o), &scope, src, 0)) {
                        None => "#".to_string(),
                        Some((chain, true)) => format!("#{chain}"),
                        Some(_) => return true,
                    };
                }
            } else if let Some(obj) = object
                && !in_spans(&nested, c)
            {
                let k = obj.kind();
                if k == "identifier" {
                    // #366: a parameter, local or field typed by its declaration.
                    if let Some(t) = scope.typed(&node_text(obj, src)) {
                        recv = format!("#{t}");
                    }
                } else if k != "this"
                    && k != "super"
                    && let (chain, true) = java_chain(Some(obj), &scope, src, 0)
                {
                    recv = format!("#{chain}");
                }
            }
            let n = b.res.calls.len();
            b.call_recv(caller_id, &node_text(name, src), &recv, line(c));
            // D-128: the argument count picks the overload; a comment is a named child too.
            if b.res.calls.len() > n {
                let args = c.child_by_field_name("arguments");
                let argc = args.map_or(0, |a| {
                    (0..a.named_child_count())
                        .filter_map(|i| a.named_child(i))
                        .filter(|x| !x.kind().ends_with("comment"))
                        .count()
                });
                b.res.java_ovl.push(format!("c {n} {argc}"));
                if object.is_none() && around.any(|t| t.open) {
                    b.res.java_ovl.push(format!("l {n}"));
                }
            }
        }
        true
    });
}

/// Whether `n` starts in one of `spans`, which are in source order and apart.
fn in_spans(spans: &[std::ops::Range<u32>], n: Node<'_>) -> bool {
    let i = spans.partition_point(|r| r.end <= n.start_byte());
    spans.get(i).is_some_and(|r| r.start <= n.start_byte())
}

/// A local or an anonymous class: its bytes, the methods that it declares, and whether it can
/// inherit others.
struct LocalType {
    span: std::ops::Range<u32>,
    methods: HashSet<String>,
    open: bool,
}

/// The local types of `code`, and the spans, in source order, of the outermost type bodies in it:
/// upstream's caller there is the inner method.
fn java_local_types(code: Node<'_>, src: &[u8]) -> (Vec<LocalType>, Vec<std::ops::Range<u32>>) {
    let mut out = Vec::new();
    let mut nested: Vec<std::ops::Range<u32>> = Vec::new();
    walk(Some(code), |n| {
        let kind = n.kind();
        if matches!(kind, "class_body" | "enum_body" | "interface_body")
            && n.start_byte() > code.start_byte()
            && nested.last().is_none_or(|t| t.end <= n.start_byte())
        {
            nested.push(n.start_byte()..n.end_byte());
        }
        let body = match kind {
            "object_creation_expression" => child_by_kind(n, "class_body"),
            "class_declaration"
            | "record_declaration"
            | "enum_declaration"
            | "interface_declaration" => n.child_by_field_name("body"),
            _ => None,
        };
        if let Some(body) = body {
            let members = named_kids(body);
            out.push(LocalType {
                span: body.start_byte()..body.end_byte(),
                methods: members
                    .filter(|m| m.kind() == "method_declaration")
                    .map(|m| field_text(m, "name", src))
                    .collect(),
                open: n.kind() != "class_declaration"
                    || n.child_by_field_name("superclass").is_some()
                    || n.child_by_field_name("interfaces").is_some(),
            });
        }
        true
    });
    (out, nested)
}

/// #931: the calls of `r` in a local type that can inherit the method (`l` lines).
pub(crate) fn jvm_local_calls(r: &Result) -> HashSet<usize> {
    let lines = r.java_ovl.iter().filter_map(|s| s.strip_prefix("l "));
    lines.filter_map(|n| n.parse().ok()).collect()
}

/// Upstream `_java_method_reference`: the receiver and the name of `svc::run`; `None` for
/// `Type::new`.
fn java_method_reference<'t>(n: Node<'t>, src: &[u8]) -> Option<(Node<'t>, Node<'t>)> {
    let parts: Vec<Node<'t>> = named_kids(n)
        .filter(|c| !c.kind().ends_with("comment"))
        .collect();
    let [recv, .., name] = parts[..] else {
        return None;
    };
    (name.kind() == "identifier" && node_text(name, src) != "new").then_some((recv, name))
}

fn java_upper(name: &str) -> bool {
    name.starts_with(gostd::unicode::is_upper)
}

/// D-566: the bytes of the file in which each name that it binds is a variable: a field in its
/// type, a parameter in its method or lambda, a local in its block (a pattern variable, a loop
/// variable and the like are taken to reach all of the block around them).
#[derive(Default)]
pub(super) struct JavaNames {
    vars: HashMap<String, Vec<(u32, u32)>>,
    /// The bytes of the methods and types that each type parameter belongs to.
    type_vars: HashMap<String, Vec<(u32, u32)>>,
    /// See [`lombok_imported`].
    lombok: OnceCell<bool>,
    /// The declared types of the fields of each type, by the byte that its members start at. One
    /// of no project type is left out.
    fields: HashMap<u32, HashMap<String, String>>,
}

impl JavaNames {
    fn new(root: Node<'_>, src: &[u8]) -> Self {
        let mut out = JavaNames::default();
        // Each node with the block around it and the byte that its parent starts at.
        let mut stack = vec![(root, (root.start_byte(), root.end_byte()), 0)];
        while let Some((n, around, owner)) = stack.pop() {
            let mut inside = around;
            let mut names: Vec<Node<'_>> = Vec::new();
            let idents = |n: Node<'_>| n.kind() == "identifier";
            // The nodes around `n` come before it, so its type variables are all known here.
            if matches!(
                n.kind(),
                "class_declaration"
                    | "interface_declaration"
                    | "record_declaration"
                    | "method_declaration"
                    | "constructor_declaration"
            ) {
                for name in java_type_params(n, src, &HashSet::default()) {
                    let all = out.type_vars.entry(name).or_default();
                    all.push((n.start_byte(), n.end_byte()));
                }
            }
            if matches!(n.kind(), "field_declaration" | "constant_declaration") {
                let t = java_recv_type(n.child_by_field_name("type"), &out, src);
                if !t.is_empty() {
                    let all = out.fields.entry(owner).or_default();
                    let names = java_declarator_names(n, src);
                    all.extend(names.into_iter().map(|name| (name, t.clone())));
                }
            }
            match n.kind() {
                "class_body"
                | "interface_body"
                | "enum_body"
                | "annotation_type_body"
                | "record_declaration"
                | "method_declaration"
                | "constructor_declaration"
                | "compact_constructor_declaration"
                | "block"
                | "constructor_body" => inside = (n.start_byte(), n.end_byte()),
                "lambda_expression" => {
                    inside = (n.start_byte(), n.end_byte());
                    names.extend(n.child_by_field_name("parameters").filter(|p| idents(*p)));
                }
                "formal_parameter"
                | "variable_declarator"
                | "enhanced_for_statement"
                | "resource"
                | "catch_formal_parameter"
                | "instanceof_expression" => names.extend(n.child_by_field_name("name")),
                "inferred_parameters" | "record_pattern_component" | "type_pattern" => {
                    names.extend(named_kids(n).filter(|c| idents(*c)))
                }
                _ => {}
            }
            // The one parameter of a lambda holds in the lambda.
            let at = if n.kind() == "lambda_expression" {
                inside
            } else {
                around
            };
            for name in names {
                let all = out
                    .vars
                    .entry(node_text(name, src).into_owned())
                    .or_default();
                all.push(at);
            }
            stack.extend(kids(n).map(|c| (c, inside, n.start_byte())));
        }
        out
    }

    /// Whether `name` is a variable at the byte `at`.
    fn bound(&self, name: &str, at: u32) -> bool {
        in_scope(&self.vars, name, at)
    }

    /// Whether `name` is a type parameter of a method or type around the byte `at`.
    fn type_variable(&self, name: &str, at: u32) -> bool {
        in_scope(&self.type_vars, name, at)
    }
}

fn in_scope(names: &HashMap<String, Vec<(u32, u32)>>, name: &str, at: u32) -> bool {
    let spans = names.get(name).map_or(&[][..], Vec::as_slice);
    spans.iter().any(|(from, to)| *from <= at && at < *to)
}

/// What types a receiver: the fields of the type, what hides them ([`java_own_receivers`]) and the
/// names in scope.
struct JavaScope<'a> {
    fields: Option<&'a HashMap<String, String>>,
    own: HashMap<String, Option<String>>,
    names: &'a JavaNames,
    /// A name that nothing in the file binds is a field that the class inherits.
    inherited: bool,
}

impl JavaScope<'_> {
    /// The declared type of the receiver `x` or `this.x`.
    fn typed(&self, name: &str) -> Option<&String> {
        let field = |f: &str| self.fields.and_then(|all| all.get(f));
        if let Some(f) = name.strip_prefix("this.") {
            return field(f);
        }
        self.own
            .get(name)
            .map_or_else(|| field(name), Option::as_ref)
    }
}

/// D-128: the overload groups of `results` (first id -> `(id, parameters, varargs)` in order of
/// declaration) and the call index -> argument count of one file.
pub(crate) type Overloads = HashMap<String, Vec<(String, usize, bool)>>;

pub(crate) fn java_overloads(results: &[Cow<'_, Result>]) -> Overloads {
    let mut out = Overloads::default();
    for r in results {
        for s in &r.java_ovl {
            let mut p = s.split(' ');
            if let (Some("m"), Some(first), Some(id), Some(a)) =
                (p.next(), p.next(), p.next(), p.next())
            {
                let n = a.trim_end_matches('+').parse().unwrap_or(0);
                out.entry(first.to_string()).or_default().push((
                    id.to_string(),
                    n,
                    a.ends_with('+'),
                ));
            }
        }
    }
    out
}

/// D-242: method id (the first of an overload group) -> the parameter count and varargs of each of
/// its overloads.
pub(crate) fn java_arities(results: &[Cow<'_, Result>]) -> HashMap<String, Vec<(usize, bool)>> {
    let mut out: HashMap<String, Vec<(usize, bool)>> = HashMap::default();
    for s in results.iter().flat_map(|r| &r.java_ovl) {
        let p: Vec<&str> = s.split(' ').collect();
        if let ["a", id, a] | ["m", id, _, a] = p[..] {
            let n = a.trim_end_matches('+').parse().unwrap_or(0);
            out.entry(id.to_string())
                .or_default()
                .push((n, a.ends_with('+')));
        }
    }
    out
}

pub(crate) fn java_argc(r: &Result) -> HashMap<usize, usize> {
    r.java_ovl
        .iter()
        .filter_map(|s| {
            let mut p = s.split(' ');
            let (Some(t), Some(i), Some(n)) = (p.next(), p.next(), p.next()) else {
                return None;
            };
            if t != "c" {
                return None;
            }
            Some((i.parse().ok()?, n.parse().ok()?))
        })
        .collect()
}

/// D-128: the overload of the group of `tgt` that `argc` arguments fit: the first declared of an
/// exact count, else the first varargs one (upstream #5920); with none `tgt` stays.
pub(crate) fn java_pick(ovl: &Overloads, tgt: &str, argc: Option<usize>) -> String {
    let (Some(group), Some(n)) = (ovl.get(tgt), argc) else {
        return tgt.to_string();
    };
    let exact = group.iter().find(|(_, k, v)| !v && *k == n);
    exact
        .or_else(|| group.iter().find(|(_, k, v)| *v && n + 1 >= *k))
        .map_or_else(|| tgt.to_string(), |(id, _, _)| id.clone())
}

/// D-128: the ids of the later overloads of each group.
pub(crate) fn java_later(ovl: &Overloads) -> HashSet<String> {
    ovl.iter()
        .flat_map(|(first, g)| g.iter().map(|(id, _, _)| id).filter(move |id| *id != first))
        .cloned()
        .collect()
}

/// D-128: `results` without the defs of the later overloads, which no call binds by name (the
/// first overload stands for the group and [`java_pick`] moves the edge). `None` when none.
pub(crate) fn java_without_later<'a>(
    results: &[Cow<'a, Result>],
    later: &HashSet<String>,
) -> Option<Vec<Cow<'a, Result>>> {
    let has = |r: &Result| r.defs.iter().any(|d| later.contains(d.id.as_str()));
    if !results.iter().any(|r| has(r)) {
        return None;
    }
    let mut out = results.to_vec();
    for r in out.iter_mut().filter(|r| has(r)) {
        r.to_mut().defs.retain(|d| !later.contains(d.id.as_str()));
    }
    Some(out)
}

/// Go `javaChain`: encodes root then ".call" per call and ".:field" per field, enum constant or
/// nested type (D-566). #366: a root that the table of `scope` types is its type.
fn java_chain(
    n: Option<Node<'_>>,
    scope: &JavaScope<'_>,
    src: &[u8],
    depth: i32,
) -> (String, bool) {
    let none = (String::new(), false);
    let Some(n) = n else { return none };
    if depth > 16 {
        return none;
    }
    match n.kind() {
        "parenthesized_expression" => {
            if n.named_child_count() == 1 {
                return java_chain(n.named_child(0), scope, src, depth + 1);
            }
        }
        "object_creation_expression" | "cast_expression" => {
            let t = java_recv_type(n.child_by_field_name("type"), scope.names, src);
            let ok = !t.is_empty();
            return (t, ok);
        }
        // The type of `Box<String>::open` or `demo.Box<String>::open`.
        "type_identifier" | "scoped_type_identifier" | "generic_type" => {
            let t = java_recv_type(Some(n), scope.names, src);
            let ok = !t.is_empty();
            return (t, ok);
        }
        // graphify-rs-0gc.91 (D-105): `Type.field`, a static field read.
        "field_access" => {
            let (Some(o), Some(f)) = (
                n.child_by_field_name("object"),
                n.child_by_field_name("field"),
            ) else {
                return none;
            };
            // #366: `this.f`, a field of the class.
            if o.kind() == "this" {
                let f = node_text(f, src);
                if let Some(t) = scope.typed(&format!("this.{f}")) {
                    return (t.clone(), true);
                }
                let inherited = scope.inherited && !scope.names.bound(&f, n.start_byte());
                return (format!("this.:{f}"), inherited);
            }
            // D-566: `Type.CONST`, `pkg.Type`, `pkg.Type.CONST`: a variable of the first name
            // hides the type or package.
            let path = java_dotted(n, src);
            let Some(at) = path.iter().position(|s| java_upper(s)) else {
                return none;
            };
            if scope.typed(&path[0]).is_some() || scope.names.bound(&path[0], n.start_byte()) {
                return none;
            }
            let mut out = path[..=at].join("/");
            for s in &path[at + 1..] {
                out.push_str(".:");
                out.push_str(s);
            }
            return (out, true);
        }
        "this" | "super" => return (n.kind().to_string(), true),
        "identifier" => {
            let t = node_text(n, src).into_owned();
            if let Some(typed) = scope.typed(&t) {
                return (typed.clone(), true);
            }
            if scope.names.bound(&t, n.start_byte()) {
                return none;
            }
            if java_upper(&t) {
                let ok = !scope.names.type_variable(&t, n.start_byte());
                return (t, ok);
            }
            return (format!("this.:{t}"), scope.inherited);
        }
        "method_invocation" => {
            let Some(name) = n.child_by_field_name("name") else {
                return none;
            };
            let mut inner = String::new();
            if let Some(obj) = n.child_by_field_name("object") {
                let (s, ok) = java_chain(Some(obj), scope, src, depth + 1);
                if !ok {
                    return none;
                }
                inner = s;
            }
            return (format!("{inner}.{}", node_text(name, src)), true);
        }
        _ => {}
    }
    none
}

/// The names of the `field_access` `n` (`a.b.C`); empty when a part of it is no name.
fn java_dotted(mut n: Node<'_>, src: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    while n.kind() == "field_access" {
        let (Some(o), Some(f)) = (
            n.child_by_field_name("object"),
            n.child_by_field_name("field"),
        ) else {
            return Vec::new();
        };
        out.push(node_text(f, src).into_owned());
        n = o;
    }
    if n.kind() != "identifier" {
        return Vec::new();
    }
    out.push(node_text(n, src).into_owned());
    out.reverse();
    out
}

/// #366: upstream `_java_method_receiver_types`: the declared type of each name a receiver can be
/// in the code `body` with the parameters `params`, past the `fields` of its class: its parameters,
/// locals and typed lambda parameters shadow them, `None` for one that is dropped. A name bound to two types, or a
/// local or lambda parameter that differs from the field it shadows, is dropped: a call keeps no
/// lexical scope. So is a parameter of no project type (`String`, `int`, `T`, an array), and a
/// for-each, resource, catch or pattern variable of another type than its namesake (upstream keeps
/// the namesake's type for those). ponytail: fields of the class itself only; upstream also takes
/// the fields of in-repo bases (`_fields_up_chain`) and an unbound name as an inherited field.
fn java_own_receivers(
    fields: Option<&HashMap<String, String>>,
    params: Option<Node<'_>>,
    body: Node<'_>,
    names: &JavaNames,
    src: &[u8],
) -> HashMap<String, Option<String>> {
    let field = |name: &str| fields.and_then(|all| all.get(name));
    let mut own: HashMap<String, String> = HashMap::default();
    let mut ambiguous: HashSet<String> = HashSet::default();
    fn bind(own: &mut HashMap<String, String>, amb: &mut HashSet<String>, name: String, t: String) {
        if t.is_empty() || amb.contains(&name) {
            return;
        }
        if own.get(&name).is_some_and(|prev| *prev != t) {
            own.remove(&name);
            amb.insert(name);
        } else {
            own.insert(name, t);
        }
    }
    if let Some(ps) = params {
        for i in 0..ps.named_child_count() {
            let Some(p) = ps.named_child(i) else { continue };
            let (name, t) = java_param(p, names, src);
            if t.is_empty() {
                ambiguous.insert(name);
            } else {
                bind(&mut own, &mut ambiguous, name, t);
            }
        }
    }
    let mut stack = vec![body];
    let mut hiding: Vec<(String, String)> = Vec::new();
    while let Some(n) = stack.pop() {
        let mut locals = Vec::new();
        match n.kind() {
            "class_declaration"
            | "class_body"
            | "interface_declaration"
            | "record_declaration"
            | "enum_declaration"
            | "annotation_type_declaration" => continue,
            "lambda_expression" => locals = java_lambda_params(n, names, src),
            "local_variable_declaration" => {
                let t = java_recv_type(n.child_by_field_name("type"), names, src);
                locals = java_declarator_names(n, src)
                    .into_iter()
                    .map(|name| (name, t.clone()))
                    .collect();
            }
            // The name of a pattern is its last identifier. A `resource` without a name
            // (`try (r)`) uses a variable and declares none.
            "enhanced_for_statement"
            | "resource"
            | "catch_formal_parameter"
            | "instanceof_expression"
            | "type_pattern"
            | "record_pattern_component" => {
                let name = n.child_by_field_name("name").or_else(|| {
                    (0..n.named_child_count())
                        .rev()
                        .filter_map(|i| n.named_child(i))
                        .find(|c| c.kind() == "identifier" && n.kind().contains("pattern"))
                });
                if let Some(name) = name {
                    let t = match n.kind() {
                        "instanceof_expression" => n.child_by_field_name("right"),
                        // `A | B e` has no one type.
                        "catch_formal_parameter" => (0..n.named_child_count())
                            .filter_map(|i| n.named_child(i))
                            .find(|c| c.kind() == "catch_type" && c.named_child_count() == 1)
                            .and_then(|c| c.named_child(0)),
                        _ => n.child_by_field_name("type").or_else(|| n.named_child(0)),
                    };
                    hiding.push((
                        node_text(name, src).into_owned(),
                        java_recv_type(t, names, src),
                    ));
                }
            }
            _ => {}
        }
        let lambda = n.kind() == "lambda_expression";
        for (name, t) in locals {
            // A local that differs from the field it shadows, or an untyped lambda parameter.
            if (lambda && t.is_empty()) || field(&name).is_some_and(|f| *f != t) {
                own.remove(&name);
                ambiguous.insert(name);
            } else {
                bind(&mut own, &mut ambiguous, name, t);
            }
        }
        stack.extend(kids(n));
    }
    for (name, t) in hiding {
        let known = own.get(&name).or_else(|| field(&name));
        if known.is_some_and(|k| *k != t) {
            ambiguous.insert(name);
        }
    }
    let mut out: HashMap<String, Option<String>> =
        own.into_iter().map(|(name, t)| (name, Some(t))).collect();
    out.extend(ambiguous.into_iter().map(|name| (name, None)));
    out
}

/// The name of a parameter and its declared type: empty when that is no project type. `T... x`, an
/// array, names itself in a declarator.
fn java_param(p: Node<'_>, names: &JavaNames, src: &[u8]) -> (String, String) {
    if p.kind() == "spread_parameter" {
        let name = java_declarator_names(p, src).pop().unwrap_or_default();
        return (name, String::new());
    }
    let t = java_recv_type(p.child_by_field_name("type"), names, src);
    (field_text(p, "name", src), t)
}

/// The names of the `variable_declarator`s of a declaration.
fn java_declarator_names(d: Node<'_>, src: &[u8]) -> Vec<String> {
    (0..d.named_child_count())
        .filter_map(|i| d.named_child(i))
        .filter(|c| c.kind() == "variable_declarator")
        .map(|c| field_text(c, "name", src))
        .filter(|n| !n.is_empty())
        .collect()
}

/// Upstream `_java_lambda_parameters`: each parameter of a lambda and its declared type (empty
/// when untyped).
fn java_lambda_params(l: Node<'_>, names: &JavaNames, src: &[u8]) -> Vec<(String, String)> {
    let Some(ps) = l.child_by_field_name("parameters") else {
        return Vec::new();
    };
    let kids = || (0..ps.named_child_count()).filter_map(|i| ps.named_child(i));
    match ps.kind() {
        "identifier" => vec![(node_text(ps, src).into_owned(), String::new())],
        "inferred_parameters" => kids()
            .filter(|c| c.kind() == "identifier")
            .map(|c| (node_text(c, src).into_owned(), String::new()))
            .collect(),
        _ => kids()
            .filter(|c| matches!(c.kind(), "formal_parameter" | "spread_parameter"))
            .map(|p| java_param(p, names, src))
            .filter(|(n, _)| !n.is_empty())
            .collect(),
    }
}

/// Go `javaRecvType`: names a resolvable declared type.
fn java_recv_type(t: Option<Node<'_>>, names: &JavaNames, src: &[u8]) -> String {
    let Some(t) = t else { return String::new() };
    // D-162: a qualified type keeps its qualifier, joined by `/` (a `.` splits a chain).
    let mut qual = String::new();
    let name = match t.kind() {
        "type_identifier" => node_text(t, src).into_owned(),
        "scoped_type_identifier" => {
            let raw = node_text(t, src);
            qual = raw
                .split('.')
                .map(gostd::strings::trim_space)
                .collect::<Vec<_>>()
                .join("/");
            raw[raw.rfind('.').map_or(0, |i| i + 1)..].to_string()
        }
        "generic_type" => {
            for i in 0..t.child_count() {
                if let Some(c) = t.child(i)
                    && (c.kind() == "type_identifier" || c.kind() == "scoped_type_identifier")
                {
                    return java_recv_type(Some(c), names, src);
                }
            }
            return String::new();
        }
        _ => return String::new(),
    };
    if name.is_empty() || java_builtin().contains(name.as_str()) {
        return String::new();
    }
    if names.type_variable(&name, t.start_byte()) {
        return String::new();
    }
    if qual.is_empty() { name } else { qual }
}

/// Go `javaSupertypes`: records the declared parents of a type: `extends X` on a class is an
/// inherits edge, `implements I, J` are implements edges, and `extends` on an interface is
/// interface inheritance (inherits).
fn java_supertypes(
    b: &mut Builder,
    type_id: &str,
    n: Node<'_>,
    skip: &HashSet<String>,
    src: &[u8],
) {
    if let Some(sup) = n.child_by_field_name("superclass")
        && let Some(c) = sup.named_child(0)
    {
        java_base(b, type_id, c, "inherits", skip, src);
    }
    if let Some(ifs) = n.child_by_field_name("interfaces") {
        java_type_list(b, type_id, ifs, "implements", skip, src);
    }
    if n.kind() == "interface_declaration" {
        for i in 0..n.child_count() {
            if let Some(c) = n.child(i)
                && c.kind() == "extends_interfaces"
            {
                java_type_list(b, type_id, c, "inherits", skip, src);
            }
        }
    }
}

/// The dotted path of a type as written, without its type arguments.
pub(super) fn java_type_path(text: &str) -> String {
    let mut depth = 0;
    (text.chars())
        .filter(|c| {
            depth += i32::from(*c == '<') - i32::from(*c == '>');
            depth == 0 && *c != '>' && !gostd::unicode::is_space(*c)
        })
        .collect()
}

/// Go `javaBase`: records a parent type, and a references edge for each of its type arguments.
/// An unresolved parent gets a stub unless its name is a java.* builtin, which only binds to a
/// definition of the corpus.
fn java_base(
    b: &mut Builder,
    type_id: &str,
    t: Node<'_>,
    relation: &str,
    skip: &HashSet<String>,
    src: &[u8],
) {
    let text = node_text(t, src);
    let name = base_type_name(&text);
    // D-394, D-162: `q index path` keeps a base written `Outer<T>.Inner` or `pkg.Type`.
    let path = java_type_path(&text);
    if path.contains('.') {
        let at = b.res.type_refs.len();
        b.res.java_ovl.push(format!("q {at} {path}"));
    }
    if java_builtin().contains(name.as_str()) {
        b.type_ref(type_id, &name, relation, line(t));
    } else {
        b.ref_(type_id, &name, relation, false, line(t));
    }
    if t.kind() == "generic_type" {
        java_type_args(b, type_id, t, skip, src);
    }
}

/// Go `javaTypeList`: records every type named in the `type_list` under `n`.
fn java_type_list(
    b: &mut Builder,
    type_id: &str,
    n: Node<'_>,
    relation: &str,
    skip: &HashSet<String>,
    src: &[u8],
) {
    for i in 0..n.child_count() {
        let Some(list) = n.child(i) else { continue };
        if list.kind() != "type_list" {
            continue;
        }
        for j in 0..list.named_child_count() {
            if let Some(c) = list.named_child(j) {
                java_base(b, type_id, c, relation, skip, src);
            }
        }
    }
}

/// Go `javaBuiltin` (`java.go:344`, filled by its `init`): upstream's list of java.* type names
/// that give no reference.
pub(super) fn java_builtin() -> &'static HashSet<&'static str> {
    static BUILTIN: OnceLock<HashSet<&'static str>> = OnceLock::new();
    BUILTIN.get_or_init(|| {
        set(&[
            "Object",
            "String",
            "CharSequence",
            "StringBuilder",
            "StringBuffer",
            "Number",
            "Byte",
            "Short",
            "Integer",
            "Long",
            "Float",
            "Double",
            "Boolean",
            "Character",
            "Void",
            "Class",
            "Enum",
            "Record",
            "Math",
            "System",
            "Thread",
            "Runnable",
            "Comparable",
            "Iterable",
            "Cloneable",
            "AutoCloseable",
            "Appendable",
            "Readable",
            "Process",
            "ProcessBuilder",
            "Runtime",
            "Package",
            "ThreadLocal",
            "InheritableThreadLocal",
            "Throwable",
            "Exception",
            "RuntimeException",
            "Error",
            "IllegalArgumentException",
            "IllegalStateException",
            "NullPointerException",
            "IndexOutOfBoundsException",
            "ArrayIndexOutOfBoundsException",
            "ClassCastException",
            "NumberFormatException",
            "ArithmeticException",
            "UnsupportedOperationException",
            "InterruptedException",
            "CloneNotSupportedException",
            "SecurityException",
            "StackOverflowError",
            "OutOfMemoryError",
            "AssertionError",
            "Collection",
            "List",
            "ArrayList",
            "LinkedList",
            "Vector",
            "Stack",
            "Set",
            "HashSet",
            "LinkedHashSet",
            "TreeSet",
            "SortedSet",
            "NavigableSet",
            "EnumSet",
            "Map",
            "HashMap",
            "LinkedHashMap",
            "TreeMap",
            "SortedMap",
            "NavigableMap",
            "Hashtable",
            "EnumMap",
            "Properties",
            "Queue",
            "Deque",
            "ArrayDeque",
            "PriorityQueue",
            "Iterator",
            "ListIterator",
            "Comparator",
            "Optional",
            "OptionalInt",
            "OptionalLong",
            "OptionalDouble",
            "Collections",
            "Arrays",
            "Objects",
            "Date",
            "Calendar",
            "Random",
            "UUID",
            "Scanner",
            "StringJoiner",
            "StringTokenizer",
            "BitSet",
            "Spliterator",
            "Locale",
            "NoSuchElementException",
            "ConcurrentModificationException",
            "Stream",
            "IntStream",
            "LongStream",
            "DoubleStream",
            "Collector",
            "Collectors",
            "Function",
            "BiFunction",
            "Consumer",
            "BiConsumer",
            "Supplier",
            "Predicate",
            "BiPredicate",
            "UnaryOperator",
            "BinaryOperator",
            "IntFunction",
            "ToIntFunction",
            "ToLongFunction",
            "ToDoubleFunction",
            "Callable",
            "Future",
            "CompletableFuture",
            "CompletionStage",
            "Executor",
            "ExecutorService",
            "Executors",
            "ScheduledExecutorService",
            "TimeUnit",
            "ConcurrentHashMap",
            "ConcurrentMap",
            "CopyOnWriteArrayList",
            "BlockingQueue",
            "CountDownLatch",
            "Semaphore",
            "CyclicBarrier",
            "AtomicInteger",
            "AtomicLong",
            "AtomicBoolean",
            "AtomicReference",
            "Instant",
            "Duration",
            "Period",
            "LocalDate",
            "LocalTime",
            "LocalDateTime",
            "ZonedDateTime",
            "OffsetDateTime",
            "ZoneId",
            "ZoneOffset",
            "DayOfWeek",
            "Month",
            "Year",
            "Clock",
            "DateTimeFormatter",
            "IOException",
            "UncheckedIOException",
            "FileNotFoundException",
            "File",
            "InputStream",
            "OutputStream",
            "Reader",
            "Writer",
            "BufferedReader",
            "BufferedWriter",
            "InputStreamReader",
            "OutputStreamWriter",
            "FileReader",
            "FileWriter",
            "PrintStream",
            "PrintWriter",
            "ByteArrayInputStream",
            "ByteArrayOutputStream",
            "Serializable",
            "Closeable",
            "Path",
            "Paths",
            "Files",
            "BigDecimal",
            "BigInteger",
        ])
    })
}

/// Go `javaNestedTypes`: adds the names of the types nested in `n` to `out`. They have no node,
/// so a ref to one must not bind to a namesake elsewhere.
fn java_nested_types(n: Node<'_>, src: &[u8], out: &mut HashSet<String>) {
    // An anonymous class's body is a plain child.
    let body = n.child_by_field_name("body");
    if let Some(body) = body.or_else(|| child_by_kind(n, "class_body")) {
        // An enum's members after its constants are one level down.
        let decls = child_by_kind(body, "enum_body_declarations");
        for body in std::iter::once(body).chain(decls) {
            for c in named_kids(body) {
                if matches!(
                    c.kind(),
                    "class_declaration"
                        | "interface_declaration"
                        | "enum_declaration"
                        | "record_declaration"
                        | "annotation_type_declaration"
                ) {
                    out.insert(field_text(c, "name", src));
                    java_nested_types(c, src, out);
                }
            }
        }
    }
}

/// Go `javaTypeParams`: returns `skip` plus the type parameters `n` declares (Go's nil map is an
/// empty set).
fn java_type_params(n: Node<'_>, src: &[u8], skip: &HashSet<String>) -> HashSet<String> {
    let mut out = skip.clone();
    let Some(tp) = n.child_by_field_name("type_parameters") else {
        return out;
    };
    for i in 0..tp.named_child_count() {
        let Some(p) = tp.named_child(i) else { continue };
        for j in 0..p.named_child_count() {
            if let Some(id) = p.named_child(j)
                && id.kind() == "type_identifier"
            {
                out.insert(node_text(id, src).into_owned());
                break;
            }
        }
    }
    out
}

/// Go `javaTypeRefs`: records a references edge from `id` to each type `t` names, including type
/// arguments. Primitives, builtins and type parameters in `skip` give nothing; a qualified name
/// keeps its last segment, or all of it when `qual` is set.
fn java_type_refs(
    b: &mut Builder,
    id: &str,
    t: Option<Node<'_>>,
    skip: &HashSet<String>,
    qual: bool,
    src: &[u8],
) {
    let Some(t) = t else { return };
    match t.kind() {
        "integral_type" | "floating_point_type" | "boolean_type" | "void_type" => {}
        "type_identifier" => {
            let name = node_text(t, src);
            if !skip.contains(&*name) && !java_builtin().contains(&*name) {
                b.ref_(id, &name, "references", false, line(t));
                if b.java_nested.contains(&*name)
                    && let Some(r) = b.res.type_refs.last_mut()
                {
                    r.bare = true;
                }
            }
        }
        "scoped_type_identifier" => java_scoped(b, id, t, qual, src),
        "generic_type" => {
            for i in 0..t.named_child_count() {
                let Some(c) = t.named_child(i) else { continue };
                if c.kind() == "scoped_type_identifier" {
                    java_scoped(b, id, c, qual, src);
                    break;
                }
                if c.kind() == "type_identifier" {
                    java_type_refs(b, id, Some(c), skip, qual, src);
                    break;
                }
            }
            java_type_args(b, id, t, skip, src);
        }
        _ => {
            for i in 0..t.named_child_count() {
                java_type_refs(b, id, t.named_child(i), skip, qual, src);
            }
        }
    }
}

/// Go `javaScoped`.
fn java_scoped(b: &mut Builder, id: &str, t: Node<'_>, qual: bool, src: &[u8]) {
    let raw = node_text(t, src);
    let simple = &raw[raw.rfind('.').map_or(0, |i| i + 1)..];
    if java_builtin().contains(simple) {
        return;
    }
    if !qual {
        let suffix = format!(".{simple}");
        let q = raw.strip_suffix(suffix.as_str()).unwrap_or(&raw);
        b.ref_q(id, simple, "references", q, line(t));
        return;
    }
    b.ref_(id, &raw, "references", false, line(t));
}

/// Go `javaTypeArgs`: records the types in the type arguments of the generic_type `t`.
fn java_type_args(b: &mut Builder, id: &str, t: Node<'_>, skip: &HashSet<String>, src: &[u8]) {
    for i in 0..t.named_child_count() {
        if let Some(args) = t.named_child(i)
            && args.kind() == "type_arguments"
        {
            for j in 0..args.named_child_count() {
                java_type_refs(b, id, args.named_child(j), skip, false, src);
            }
        }
    }
}

/// Go `javaRecordComponents`: records the component types of a record.
fn java_record_components(
    b: &mut Builder,
    type_id: &str,
    name: &str,
    n: Node<'_>,
    skip: &HashSet<String>,
    src: &[u8],
) {
    let Some(ps) = n.child_by_field_name("parameters") else {
        return;
    };
    for i in 0..ps.named_child_count() {
        let Some(p) = ps.named_child(i) else { continue };
        match p.kind() {
            "formal_parameter" => {
                java_type_refs(b, type_id, p.child_by_field_name("type"), skip, false, src)
            }
            "spread_parameter" => java_type_refs(b, type_id, java_spread_type(p), skip, false, src),
            _ => {}
        }
        // D-390: each component is a private final field. A `...` one names it in a declarator.
        let d = (0..p.named_child_count())
            .filter_map(|j| p.named_child(j))
            .find(|c| c.kind() == "variable_declarator")
            .unwrap_or(p);
        b.field(type_id, name, &field_text(d, "name", src), "field", line(p));
    }
}

/// Upstream `_JAVA_ANNOTATION_NOISE` (#5920): the annotations that every Java file sees without an
/// import.
const JAVA_LANG_ANNOTATIONS: [&str; 5] = [
    "Override",
    "Deprecated",
    "SuppressWarnings",
    "FunctionalInterface",
    "SafeVarargs",
];

/// Go `javaAnnotations`: records the annotations in the modifiers of declaration `n`, and the
/// class literals in their arguments, once per name. A qualified annotation keeps its whole name.
fn java_annotations(b: &mut Builder, id: &str, n: Node<'_>, skip: &HashSet<String>, src: &[u8]) {
    let mut seen: HashSet<String> = HashSet::default();
    let before = b.res.type_refs.len();
    for i in 0..n.named_child_count() {
        let Some(mods) = n.named_child(i) else {
            continue;
        };
        if mods.kind() != "modifiers" {
            continue;
        }
        for j in 0..mods.named_child_count() {
            let Some(a) = mods.named_child(j) else {
                continue;
            };
            if a.kind() != "marker_annotation" && a.kind() != "annotation" {
                continue;
            }
            if let Some(nm) = a.child_by_field_name("name") {
                let text = node_text(nm, src).into_owned();
                if !seen.contains(&text) {
                    // One of `java.lang` binds a project annotation of its name, or nothing.
                    if JAVA_LANG_ANNOTATIONS
                        .contains(&text.strip_prefix("java.lang.").unwrap_or(&text))
                    {
                        b.type_ref(id, &text, "references", line(a));
                    } else {
                        b.ref_(id, &text, "references", false, line(a));
                    }
                    seen.insert(text);
                }
            }
            if let Some(args) = a.child_by_field_name("arguments") {
                java_class_literals(b, id, args, skip, &mut seen, src);
            }
        }
        break;
    }
    for r in &mut b.res.type_refs[before..] {
        r.context = "attribute".into();
    }
}

/// Go `javaClassLiterals`: records the types of the `T.class` under `n` not in `seen`.
fn java_class_literals(
    b: &mut Builder,
    id: &str,
    n: Node<'_>,
    skip: &HashSet<String>,
    seen: &mut HashSet<String>,
    src: &[u8],
) {
    if n.kind() == "class_literal" {
        if n.named_child_count() > 0 {
            let before = b.res.type_refs.len();
            java_type_refs(b, id, n.named_child(0), skip, true, src);
            // Drop what the declaration already references.
            for r in b.res.type_refs.split_off(before) {
                if seen.insert(r.name.to_string()) {
                    b.res.type_refs.push(r);
                }
            }
        }
        return;
    }
    for i in 0..n.named_child_count() {
        if let Some(c) = n.named_child(i) {
            java_class_literals(b, id, c, skip, seen, src);
        }
    }
}

/// Go `resolveJavaChains` (`java.go:564`): binds the calls `java_chain` encoded, as upstream
/// does. No Go map is ranged over: only slices, so the order of the returned edges is the
/// order of `chains`.
pub(crate) fn resolve_java_chains(
    results: &[Cow<'_, Result>],
    owner: &HashMap<Text, Text>,
    id_file: &HashMap<Text, Text>,
    methods: &NamesIn,
    supers: &HashMap<String, Vec<String>>,
    edged_super: &HashSet<String>,
    edges: &[Vec<Edge>],
) -> Vec<Edge> {
    let ovl = &java_overloads(results);
    struct ChainCall {
        c: CallText,
        file: File,
        argc: Option<usize>,
        /// A method reference.
        indirect: bool,
    }
    let mut chains: Vec<ChainCall> = Vec::new();
    for r in results {
        if !crate::langfamily::has_ext(&r.file, ".java") {
            continue;
        }
        let argc = if ovl.is_empty() {
            HashMap::default()
        } else {
            java_argc(r)
        };
        for (i, n) in r.calls.iter().enumerate() {
            let recv = r.call_text[n.recv as usize].as_str();
            let reference = recv.strip_prefix(INDIRECT_RECV);
            if let Some(chain) = reference.unwrap_or(recv).strip_prefix('#') {
                let mut c = r.call(n);
                c.recv = chain.to_string();
                chains.push(ChainCall {
                    c,
                    file: file_of(&r.file),
                    argc: argc.get(&i).copied(),
                    indirect: reference.is_some(),
                });
            }
        }
    }
    if chains.is_empty() {
        return Vec::new();
    }

    let mut rets: HashMap<String, String> = HashMap::default(); // method id -> declared return type
    let mut types: HashMap<String, Vec<String>> = HashMap::default(); // type name -> its definitions
    for r in results {
        for s in &r.java_rets {
            let (id, t) = s.split_once(' ').unwrap_or((s, ""));
            if !id.is_empty() {
                rets.insert(id.to_string(), t.to_string());
                types.insert(type_tail(t).to_string(), Vec::new());
            }
        }
    }
    for ch in &chains {
        let rest = ch.c.recv.as_str();
        let root = rest.split_once('.').map_or(rest, |(a, _)| a);
        types.insert(type_tail(root).to_string(), Vec::new());
    }
    // The types whose members a file with an initializer imports.
    for r in results
        .iter()
        .filter(|r| crate::langfamily::has_ext(&r.file, ".java"))
    {
        if r.calls.iter().any(|n| r.call_text[n.recv as usize] == "#") {
            let owners = r.imps.iter().filter_map(|i| i.spec.rsplit('.').nth(1));
            types.extend(owners.map(|t| (t.to_string(), Vec::new())));
        }
    }
    let mut parent: HashMap<&str, &str> = HashMap::default(); // nested type node -> its owner
    let mut node_label: HashMap<&str, &str> = HashMap::default();
    for r in results {
        for n in &r.nodes {
            node_label.insert(&n.id, &n.label);
        }
        // The file node is the first; it owns no type.
        let file_node = r.nodes.first().map_or("", |n| n.id.as_str());
        for e in r.edges.iter().filter(|e| e.relation == Relation::CONTAINS) {
            if e.source != file_node {
                parent.insert(&e.target, &e.source);
            }
        }
    }
    let mut node_file: HashMap<String, String> = HashMap::default(); // candidate type node -> its file
    let mut label: HashMap<String, String> = HashMap::default();
    // A Rust const is not a type; a nested Python or Kotlin class (D-235, D-394) is no rival
    // of a Java one; nor is an anonymous class (D-242), labelled with its base.
    let anon = results
        .iter()
        .flat_map(|r| &r.type_refs)
        .filter(|t| t.relation == JAVA_ANON_BASE)
        .map(|t| t.from_id.as_str());
    let consts: HashSet<&str> = results
        .iter()
        .flat_map(|r| &r.defs)
        .filter(|d| d.value && d.name.is_empty() || d.no_rival())
        .map(|d| d.id.as_str())
        .chain(anon)
        .collect();
    for r in results {
        for n in &r.nodes {
            if types.contains_key(n.label.as_str())
                && !consts.contains(n.id.as_str())
                && !n.label.is_empty()
                && !n.source_file.is_empty()
                && n.file_type == "code"
            {
                node_file.insert(n.id.to_string(), n.source_file.to_string());
                label.insert(n.id.to_string(), n.label.to_string());
            }
        }
    }
    // The types that each type extends or implements.
    let mut heritage: HashMap<&str, Vec<&str>> = HashMap::default();
    for p in edges {
        for e in p {
            if matches!(e.relation, Relation::INHERITS | Relation::IMPLEMENTS) {
                heritage.entry(&e.source).or_default().push(&e.target);
            }
            if e.relation != Relation::CONTAINS {
                continue;
            }
            if let Some(l) = label.get(e.target.as_str())
                && let Some(defs) = types.get_mut(l)
                && !contains(defs, &e.target)
            {
                defs.push(e.target.to_string());
            }
        }
    }
    for r in results {
        for s in &r.java_rets {
            if let Some(t) = s.strip_prefix(' ')
                && let Some(defs) = types.get_mut(t)
            {
                node_file.insert(format!("#{}", r.file), r.file.clone());
                defs.push(format!("#{}", r.file));
            }
        }
    }
    // D-166: a file's package and the type paths it imports (`a.b.*` as `a.b`).
    let file_pkg: HashMap<&str, &str> = results
        .iter()
        .map(|r| (r.file.as_str(), r.go_pkg.as_str()))
        .collect();
    let file_imps: HashMap<&str, Vec<&str>> = results
        .iter()
        .map(|r| {
            let mut specs: Vec<&str> = r.imps.iter().map(|i| i.spec.as_str()).collect();
            // An on-demand import (`w spec`) is not a single-type import of `spec`.
            for w in r.java_ovl.iter().filter_map(|s| s.strip_prefix("w ")) {
                if let Some(at) = specs.iter().position(|s| *s == w) {
                    specs.remove(at);
                }
            }
            (r.file.as_str(), specs)
        })
        .collect();
    // The labels of a type node and its owners, outermost first.
    let chain_of = |id: &str| -> Vec<&str> {
        let mut out = vec![node_label.get(id).copied().unwrap_or("")];
        let mut cur = id;
        while let Some(p) = parent.get(cur) {
            out.push(node_label.get(p).copied().unwrap_or(""));
            cur = p;
        }
        out.reverse();
        out
    };
    // The definitions of a type name in one file: a name such as `Builder` has many.
    let mut in_file: HashMap<(&str, &str), Vec<&String>> = HashMap::default();
    for (name, defs) in types.iter().filter(|(_, defs)| defs.len() > 1) {
        for id in defs {
            let file = node_file.get(id).map_or("", String::as_str);
            in_file.entry((name, file)).or_default().push(id);
        }
    }
    // #931: the types of a name and the package or type that declares them, for the names of more
    // than one definition.
    let mut declared: HashMap<(&str, String), Vec<&String>> = HashMap::default();
    for (name, defs) in types.iter().filter(|(_, defs)| defs.len() > 1) {
        for id in defs.iter().filter(|id| !id.starts_with('#')) {
            let file = node_file.get(id).map_or("", String::as_str);
            if crate::langfamily::of(file) != "jvm" {
                continue;
            }
            let chain = chain_of(id);
            let pkg = file_pkg.get(file).copied().unwrap_or("");
            let at = std::iter::once(pkg).chain(chain[..chain.len() - 1].iter().copied());
            let at: Vec<&str> = at.filter(|s| !s.is_empty()).collect();
            declared.entry((name, at.join("."))).or_default().push(id);
        }
    }
    let file_wild: HashMap<&str, BTreeSet<&str>> = results
        .iter()
        .map(|r| {
            let wild = r.java_ovl.iter().filter_map(|s| s.strip_prefix("w "));
            (r.file.as_str(), wild.collect())
        })
        .collect();
    // The one that `near_file` sees by its simple name: of its package, else of its wildcard imports.
    let by_scope = |name: &str, near_file: &str| -> String {
        let at = |of: &str| {
            let key = (name, of.to_string());
            declared.get(&key).map_or(&[][..], Vec::as_slice)
        };
        let own = at(file_pkg.get(near_file).copied().unwrap_or(""));
        if !own.is_empty() {
            return unique(own, |_| true);
        }
        let wild = file_wild.get(near_file).into_iter().flatten();
        let all: Vec<&String> = wild.flat_map(|w| at(w)).copied().collect();
        unique(&all, |_| true)
    };
    // A name defined twice is the near file's, else the one that the file sees.
    let find_type = |name: &str, near_file: &str| -> String {
        let all = types.get(type_tail(name)).map_or(&[][..], Vec::as_slice);
        // D-162: `Item/Builder` keeps the `Builder` nested in an `Item`, and, with none, the
        // namesakes it could not tell apart.
        let quals: Vec<&str> = name.split('/').rev().skip(1).collect();
        // D-166: a qualifier past the owners spells the package, and a single-type import of
        // the first name fixes the type it means (upstream #5185).
        let first = name.split('/').next().unwrap_or("");
        let want: Vec<&str> = file_imps
            .get(near_file)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .copied()
            .filter(|i| i.rsplit('.').next() == Some(first) && i.contains('.'))
            .collect();
        let depth = |id: &String| -> Option<usize> {
            let (mut cur, mut hit) = (id.as_str(), 0);
            for q in &quals {
                let Some(p) = parent.get(cur) else { break };
                if node_label.get(p) != Some(q) {
                    return None;
                }
                (cur, hit) = (p, hit + 1);
            }
            if id.starts_with('#') {
                return Some(hit);
            }
            let file = node_file.get(id).map_or("", String::as_str);
            let pkg = file_pkg.get(file).copied().unwrap_or("");
            let spare = quals[hit..]
                .iter()
                .rev()
                .copied()
                .collect::<Vec<_>>()
                .join(".");
            if !spare.is_empty() && spare != pkg {
                return None;
            }
            if !want.is_empty() && file != near_file {
                let chain = chain_of(id);
                let owner = chain[..chain.len() - hit].join(".");
                let fqn = if pkg.is_empty() {
                    owner
                } else {
                    format!("{pkg}.{owner}")
                };
                if !want.contains(&fqn.as_str()) {
                    return None;
                }
            }
            Some(hit)
        };
        // With no qualifier and no import each one fits, and the near file picks.
        let all: Vec<&String> = if all.len() > 1 && quals.is_empty() && want.is_empty() {
            match in_file.get(&(type_tail(name), near_file)) {
                Some(own) => own.clone(),
                None => return by_scope(name, near_file),
            }
        } else {
            all.iter().collect()
        };
        let fit: Vec<(String, usize)> = all
            .into_iter()
            .filter_map(|d| depth(d).map(|h| (d.clone(), h)))
            .collect();
        let best = fit.iter().map(|f| f.1).max().unwrap_or(0);
        let mut defs: Vec<String> = fit
            .into_iter()
            .filter(|f| f.1 == best)
            .map(|f| f.0)
            .collect();
        if defs.len() > 1 {
            defs = keep(&defs, |id| {
                node_file.get(id).map_or("", String::as_str) == near_file
            });
        }
        // A "#" def has no node to bind.
        // ponytail: an unqualified nested type binds only in its own file, not through an import.
        if defs.len() == 1
            && !defs[0].starts_with('#')
            && (!quals.is_empty()
                || !want.is_empty()
                || !parent.contains_key(defs[0].as_str())
                || node_file.get(&defs[0]).map_or("", String::as_str) == near_file)
        {
            return defs.swap_remove(0);
        }
        String::new()
    };
    // The class of a method, or the type itself that an initializer sets up.
    let class_of = |caller: &str| -> String {
        let class = text(owner, caller);
        if class.is_empty() || parent.contains_key(caller) {
            return caller.to_string();
        }
        class.to_string()
    };
    let mut children: HashMap<&str, Vec<&str>> = HashMap::default();
    for (id, p) in &parent {
        children.entry(p).or_default().push(id);
    }
    let nested_in = |t: &str, name: &str| -> Option<String> {
        let mut hit = (children.get(t)?.iter()).filter(|id| node_label.get(**id) == Some(&name));
        let first = hit.next()?;
        hit.next().is_none().then(|| first.to_string())
    };
    // #931: the type `name` that a type around `near`, the innermost first, declares or inherits: it
    // hides the types of the package and the imports. "" when two are inherited.
    let member_type = |name: &str, near: &str| -> Option<String> {
        let mut class = class_of(near);
        // Bounded so ids that own each other can't hang.
        for _ in 0..64 {
            let (mut level, mut seen) = (vec![class.as_str()], HashSet::default());
            while !level.is_empty() {
                let mut hits: Vec<&str> = (level.iter())
                    .filter_map(|t| children.get(t))
                    .flatten()
                    .copied()
                    .filter(|id| node_label.get(id) == Some(&name))
                    .collect();
                hits.sort();
                hits.dedup();
                if !hits.is_empty() {
                    let one = <[&str; 1]>::try_from(hits);
                    return Some(one.map_or(String::new(), |[id]| id.to_string()));
                }
                level = (level.iter())
                    .filter_map(|t| heritage.get(t))
                    .flatten()
                    .copied()
                    .filter(|t| seen.insert(*t))
                    .collect();
            }
            class = parent.get(class.as_str())?.to_string();
        }
        None
    };
    // The answer by name and near file: a name such as `Builder` has many definitions.
    let named: RefCell<HashMap<(String, String), String>> = RefCell::default();
    let type_named = |name: &str, near: &str| -> String {
        let near_file = text(id_file, near);
        if types.get(name).is_some_and(|defs| defs.len() > 1)
            && let Some(id) = member_type(name, near)
        {
            return id;
        }
        let mut named = named.borrow_mut();
        (named.entry((name.to_string(), near_file.to_string())))
            .or_insert_with(|| find_type(name, near_file))
            .clone()
    };
    let jvm_bases = |t: &str| -> Option<Vec<String>> {
        if edged_super.contains(t) {
            return None;
        }
        let bases = supers.get(t).cloned().unwrap_or_default();
        for b in &bases {
            // A type nested in a Java one has no def, so no file here.
            let file = text(id_file, b);
            let nested = file.is_empty() && parent.contains_key(b.as_str());
            if b == t || !nested && crate::langfamily::of(file) != "jvm" {
                return None;
            }
        }
        Some(bases)
    };
    // Exactly one declaration across the bases; `Some("")` when it is not known, `None` when there
    // is none.
    let method_of = |t: &str, name: &str| -> Option<String> {
        let mut hits: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::default();
        let mut frontier: Vec<String> = vec![t.to_string()];
        while let Some(nid) = frontier.pop() {
            if !seen.insert(nid.clone()) {
                continue;
            }
            if let Some(declared) = methods.get(nid.as_str()).and_then(|m| m.get(name))
                && !declared.is_empty()
            {
                for id in declared {
                    if !contains(&hits, id) {
                        hits.push(id.to_string());
                    }
                }
                continue;
            }
            let Some(bases) = jvm_bases(&nid) else {
                return Some(String::new());
            };
            frontier.extend(bases);
        }
        match hits.len() {
            0 => None,
            1 => hits.pop(),
            _ => Some(String::new()),
        }
    };
    let method_on = |t: &str, name: &str| method_of(t, name).unwrap_or_default();
    // D-566: the declared type of the field `name` of the class `t`, or of its nearest base with
    // one, and the class that declares it. An enum constant has the type "=".
    let field_on = |t: &str, name: &str| -> Option<(String, String)> {
        let mut seen: HashSet<String> = HashSet::default();
        let mut level = vec![t.to_string()];
        while !level.is_empty() {
            let mut next = Vec::new();
            for nid in level {
                if let Some(ty) = rets.get(&format!("{nid}.{name}")) {
                    return Some((ty.clone(), nid));
                }
                next.extend(jvm_bases(&nid).unwrap_or_default());
            }
            level = next
                .into_iter()
                .filter(|b| seen.insert(b.clone()))
                .collect();
        }
        None
    };
    let chain_type = |enc: &str, caller: &str| -> String {
        let links: Vec<&str> = enc.split('.').collect();
        let mut t = class_of(caller);
        match links[0] {
            "" | "this" => {}
            "super" => {
                let bases = jvm_bases(&t);
                t = String::new();
                if let Some(bases) = bases
                    && bases.len() == 1
                {
                    t = bases[0].clone();
                }
            }
            // An inherited field of the first name hides the package.
            root if (root.split_once('/'))
                .is_some_and(|(p, _)| !java_upper(p) && field_on(&t, p).is_some()) =>
            {
                return String::new();
            }
            root => t = type_named(root, caller),
        }
        for link in &links[1..] {
            if t.is_empty() {
                return String::new();
            }
            t = if let Some(name) = link.strip_prefix(':') {
                match field_on(&t, name) {
                    Some((ty, class)) if ty == "=" => class,
                    Some((ty, class)) => type_named(&ty, &class),
                    // `Outer.Inner.m()`: a link naming a type nested in `t`.
                    None => nested_in(&t, name).unwrap_or_default(),
                }
            } else {
                let m = method_on(&t, link);
                type_named(rets.get(&m).map_or("", String::as_str), &m)
            };
        }
        t
    };

    // D-566: a bare call in an initializer names a method of the type or its bases, else of the
    // types around it, else one that a static import names. What a base outside the corpus
    // declares is not known.
    let bare = |c: &CallText| -> String {
        // Bounded so ids that own each other can't hang.
        let mut class = class_of(&c.caller_id);
        for _ in 0..64 {
            if let Some(m) = method_of(&class, &c.callee) {
                return m;
            }
            class = text(owner, &class).to_string();
        }
        let file = text(id_file, &c.caller_id);
        let imps = file_imps.get(file).map_or(&[][..], Vec::as_slice);
        let mut hits = imps.iter().filter_map(|i| {
            let class = i.strip_suffix(c.callee.as_str())?.strip_suffix('.')?;
            let class = type_named(&class.replace('.', "/"), &c.caller_id);
            Some(method_on(&class, &c.callee)).filter(|m| !m.is_empty())
        });
        hits.next().unwrap_or_default()
    };

    let imps_of: HashMap<&str, &Vec<Imp>> =
        (results.iter().map(|r| (r.file.as_str(), &r.imps))).collect();
    // Whether `file` sees the JVM type `t`, found by the name `root`: of its package, imported, or
    // written with its package.
    let in_scope = |t: &str, root: &str, file: &str| -> bool {
        let tf = node_file.get(t).map_or("", String::as_str);
        let pkg = |f: &str| file_pkg.get(f).copied().unwrap_or("");
        let (own, first) = (pkg(tf), root.split('/').next().unwrap_or(""));
        crate::langfamily::of(tf) == "jvm"
            && (own == pkg(file)
                || !own.is_empty()
                    && (root.starts_with(&format!("{}/", own.replace('.', "/")))
                        || imps_of.get(file).is_some_and(|v| {
                            v.iter().any(|i| {
                                i.spec == own
                                    || i.spec.starts_with(&format!("{own}."))
                                        && i.spec.ends_with(&format!(".{first}"))
                            })
                        })))
    };

    let mut hits: Vec<(usize, String)> = Vec::new(); // chain index, target
    let mut pairs: HashMap<(String, String), bool> = HashMap::default(); // caller, target -> already linked
    for (i, ch) in chains.iter().enumerate() {
        let mut m = if ch.c.recv.is_empty() {
            bare(&ch.c)
        } else {
            let t = chain_type(&ch.c.recv, &ch.c.caller_id);
            if t.is_empty() {
                continue;
            }
            if ch.c.callee == JAVA_NEW {
                if t != ch.c.caller_id && in_scope(&t, &ch.c.recv, ch.file.as_str()) {
                    pairs.insert((ch.c.caller_id.clone(), t.clone()), false);
                    hits.push((i, t));
                }
                continue;
            }
            method_on(&t, &ch.c.callee)
        };
        // Nothing tells which overload a method reference means.
        if ch.indirect && ovl.get(&m).is_some_and(|g| g.len() > 1) {
            continue;
        }
        if !m.is_empty() {
            m = java_pick(ovl, &m, ch.argc);
        }
        if !m.is_empty() && m != ch.c.caller_id {
            pairs.insert((ch.c.caller_id.clone(), m.clone()), false);
            hits.push((i, m));
        }
    }
    if hits.is_empty() {
        return Vec::new();
    }
    let callers: HashSet<&str> = hits
        .iter()
        .map(|(i, _)| chains[*i].c.caller_id.as_str())
        .collect();
    for p in edges {
        for e in p {
            // A type also has a `method` edge to each of its methods.
            if !callers.contains(e.source.as_str()) || e.relation == Relation::METHOD {
                continue;
            }
            if let Some(v) = pairs.get_mut(&(e.source.to_string(), e.target.to_string())) {
                *v = true;
            }
        }
    }
    // One edge for a pair: a call goes before a method reference.
    hits.sort_by_key(|(i, _)| chains[*i].indirect);
    let mut out: Vec<Edge> = Vec::new();
    for (i, tgt) in &hits {
        let ch = &chains[*i];
        let k = (ch.c.caller_id.clone(), tgt.clone());
        if pairs.get(&k).copied().unwrap_or(false) {
            continue;
        }
        pairs.insert(k.clone(), true);
        // The source names the target of `m()`, `this.m()` and `super.m()`.
        let sure = !ch.indirect && matches!(ch.c.recv.as_str(), "" | "this" | "super");
        out.push(Edge {
            source: k.0.into(),
            target: k.1.into(),
            relation: if ch.indirect {
                Relation::INDIRECT_CALL
            } else {
                Relation::CALLS
            },
            confidence: if sure {
                Confidence::EXTRACTED
            } else {
                Confidence::INFERRED
            },
            confidence_score: if sure { 0.0 } else { 0.85 },
            source_file: ch.file,
            source_location: ch.c.loc,
            context: if ch.indirect { "method_reference" } else { "" },
            ..Edge::default()
        });
    }
    out
}

/// D-162: the type name of a possibly qualified `Outer/Inner` one.
fn type_tail(t: &str) -> &str {
    t.rsplit('/').next().unwrap_or(t)
}

/// Names this language's kinds in Go's init order and stores its masks (see `kinds`).
pub(super) fn register_kinds() {
    let l = arborist_grammars::java::language();
    let _ = JAVA_SHADOW_KINDS.set(l.kind_mask(&[
        "class_declaration",
        "interface_declaration",
        "enum_declaration",
        "record_declaration",
        "annotation_type_declaration",
    ]));
    let _ = JAVA_CALL_KINDS.set(l.kind_mask(&[
        "method_invocation",
        "method_reference",
        "object_creation_expression",
    ]));
}

#[cfg(test)]
#[path = "tests/java.rs"]
mod java_tests;

#[cfg(test)]
#[path = "tests/java_chain.rs"]
mod java_chain_tests;

#[cfg(test)]
#[path = "tests/jvm_calls.rs"]
mod jvm_calls_tests;
