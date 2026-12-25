//! Port of `php.go`: functions, types (class/interface/trait/enum + methods), `use` imports, and
//! call edges out of a .php file. Top-level functions and types become definitions; methods are
//! nested under their type. Calls are recorded by the called name and resolved against the corpus
//! by `resolve`.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use arborist::Node;
use gostd::strings::to_lower;

use super::builder::{Builder, line, node_text, parse_root, recv_text, walk_kinds};
use super::extract::{Def, Result};
use super::golang::field_text;
use super::javascript::TS_TYPED_RECV;
use crate::model::{Confidence, Edge, Loc, Relation, rel};

/// Per-file state of the closure and constant passes (B45, B46).
#[derive(Default)]
struct Cx {
    /// The `{closure#N}` ordinal, counted per file in document order.
    closures: u32,
    /// `Scope::MEMBER` accesses: (source id, scope class name, line). Resolved against the
    /// file's own types once the whole file is read.
    consts: Vec<(String, String, Loc)>,
    /// #347: the class a receiver name (`$g`, `$this->g`) is written down as, first in the file
    /// wins (upstream `_php_receiver_type_table`).
    recv_types: HashMap<String, String>,
}

/// Go `extractPHP`: `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_php(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, arborist_grammars::php::language(), |root| {
        let mut b = Builder::new(rel);
        let mut cx = Cx::default();
        php_recv_types(root, &mut cx.recv_types, src);
        php_items(&mut b, &mut cx, root, src);
        php_const_edges(&mut b, cx);
        b.res
    })
}

/// Go `phpItems`: handles each statement directly under `n` (the program root or a
/// namespace_definition body), going into braced namespace blocks. Go recurses into a namespace
/// body in the middle of its loop; the explicit stack keeps that order. Any other statement is
/// searched for closures (B45).
fn php_items(b: &mut Builder, cx: &mut Cx, n: Node<'_>, src: &[u8]) {
    let mut stack: Vec<(Node<'_>, u32)> = vec![(n, 0)];
    while let Some(top) = stack.last_mut() {
        let (p, i) = *top;
        if i >= p.child_count() {
            stack.pop();
            continue;
        }
        top.1 += 1;
        let Some(c) = p.child(i) else { continue };
        match c.kind() {
            // D-198: upstream's generic walk reaches what tree-sitter left in an `ERROR` node (a
            // truncated or mutated file). A method there has no type, so it is a function.
            "function_definition" | "method_declaration" => php_func(b, cx, c, src),
            "ERROR" => stack.push((c, 0)),
            "class_declaration"
            | "interface_declaration"
            | "trait_declaration"
            | "enum_declaration" => php_type(b, cx, c, src),
            "namespace_use_declaration" => php_use(b, c, src),
            "namespace_definition" => {
                if let Some(body) = c.child_by_field_name("body") {
                    stack.push((body, 0));
                }
            }
            _ => php_closures(b, cx, Some(c), "", src),
        }
    }
}

/// Go `phpFunc`.
fn php_func(b: &mut Builder, cx: &mut Cx, n: Node<'_>, src: &[u8]) {
    let name = field_text(n, "name", src);
    if name.is_empty() {
        return;
    }
    let id = b.id(&[&name]);
    b.def(&id, &name, &format!("{name}()"), line(n));
    php_signature(b, cx, &id, "", n, src);
    let body = n.child_by_field_name("body");
    php_calls(b, cx, body, &id, "", src);
    php_closures(b, cx, body, "", src);
}

/// Go `phpType`: records a class/interface/trait/enum and the methods in its body, scoping each
/// method under the type's name.
fn php_type(b: &mut Builder, cx: &mut Cx, n: Node<'_>, src: &[u8]) {
    let name = field_text(n, "name", src);
    if name.is_empty() {
        return;
    }
    let type_id = b.id(&[&name]);
    b.def(&type_id, &name, &name, line(n));
    php_bases(b, &type_id, n, src);

    let Some(body) = n.child_by_field_name("body") else {
        return;
    };
    for i in 0..body.child_count() {
        let Some(m) = body.child(i) else { continue };
        if m.kind() == "property_declaration" {
            php_type_refs(b, &type_id, m.child_by_field_name("type"), src);
        }
        if matches!(m.kind(), "const_declaration" | "property_declaration") {
            php_consts(cx, &type_id, Some(m), src);
        }
        if m.kind() == "enum_case" {
            // Upstream `_php_extra_walk` (`engine.py:8108-8116`): a node per PHP 8.1 enum case.
            let cname = field_text(m, "name", src);
            if !cname.is_empty() {
                b.enum_member(&type_id, &cname, line(m), false, true);
            }
            continue;
        }
        if m.kind() != "method_declaration" {
            continue;
        }
        let mname = field_text(m, "name", src);
        if mname.is_empty() {
            continue;
        }
        let mid = b.id(&[&name, &mname]);
        b.add_node(&mid, &format!("{name}.{mname}()"), line(m));
        b.res.edges.push(Edge {
            source: (&type_id).into(),
            target: (&mid).into(),
            relation: Relation::METHOD,
            confidence: Confidence::EXTRACTED,
            source_file: b.src,
            source_location: line(m),
            ..Edge::default()
        });
        // Register under the bare method name so `$x->method()` call sites resolve.
        b.res.defs.push(Def {
            id: (&mid).into(),
            name: mname.into(),
            file: (&b.file).into(),
            ..Def::default()
        });
        php_signature(b, cx, &mid, &type_id, m, src);
        let mbody = m.child_by_field_name("body");
        php_calls(b, cx, mbody, &mid, "", src);
        php_closures(b, cx, mbody, &name, src);
    }
}

/// Go `phpUse`: records the qualified path of each clause in a `use` declaration as an import
/// (e.g. `use App\Models\User;` records App\Models\User).
fn php_use(b: &mut Builder, n: Node<'_>, src: &[u8]) {
    for i in 0..n.child_count() {
        let Some(c) = n.child(i) else { continue };
        if c.kind() != "namespace_use_clause" {
            continue;
        }
        for j in 0..c.child_count() {
            let Some(nm) = c.child(j) else { continue };
            if nm.kind() == "qualified_name" || nm.kind() == "name" {
                b.imp(&node_text(nm, src), line(n));
                break;
            }
        }
    }
}

/// Go `phpConstructs`: language constructs that parse like calls.
fn php_construct(name: &str) -> bool {
    matches!(
        name,
        "array" | "die" | "empty" | "eval" | "exit" | "isset" | "list" | "unset"
    )
}

/// Go `phpCallKinds` (`php.go:117`).
static PHP_CALL_KINDS: OnceLock<u32> = OnceLock::new();

/// The kinds `php_closures` looks for (B45).
static PHP_CLOSURE_KINDS: OnceLock<u32> = OnceLock::new();

/// B45: a node for every `function () {}` and `fn () =>` under `n`, in document order, with the
/// calls of its body (a nested closure's excepted) credited to it. A closure passed to a routing
/// call is named `VERB /path`, any other `{closure#N}`; both are labelled `name()`.
fn php_closures(b: &mut Builder, cx: &mut Cx, n: Option<Node<'_>>, owner: &str, src: &[u8]) {
    let mask = *PHP_CLOSURE_KINDS.get().expect("register_kinds");
    walk_kinds(n, mask, |c| {
        let name = php_route_name(c, src).unwrap_or_else(|| {
            cx.closures += 1;
            format!("{{closure#{}}}", cx.closures)
        });
        let id = b.id(&[&name]);
        if !b.seen.contains(&id) {
            b.def(&id, &name, &format!("{name}()"), line(c));
        }
        php_signature(b, cx, &id, "", c, src);
        php_calls(b, cx, c.child_by_field_name("body"), &id, owner, src);
        true
    });
}

/// The text of the first string child of `n`, without its quotes.
fn php_str_child(n: Node<'_>, src: &[u8]) -> Option<String> {
    (0..n.child_count())
        .filter_map(|i| n.child(i))
        .find(|c| matches!(c.kind(), "string" | "encapsed_string"))
        .map(|c| node_text(c, src).trim_matches(['\'', '"']).to_string())
}

/// B45, upstream `_php_get_route_name`: `VERB /path` for a closure that is an argument of a
/// routing call (get, post, put, patch, delete, options, any, match, map) whose path, a string
/// before the closure starting with `/`, is joined with the prefixes of the calls around it
/// (`group('/api', function () {...})`). `None` for any other closure.
fn php_route_name(closure: Node<'_>, src: &[u8]) -> Option<String> {
    let mut prefixes: Vec<String> = Vec::new();
    let mut verb: Option<String> = None;
    let mut curr = closure.parent();
    while let Some(n) = curr {
        match n.kind() {
            "function_definition" | "method_declaration" | "class_declaration" => break,
            "argument" => {
                if let Some(args) = n.parent().filter(|p| p.kind() == "arguments")
                    && let Some(call) = args.parent().filter(|c| {
                        matches!(
                            c.kind(),
                            "member_call_expression"
                                | "function_call_expression"
                                | "scoped_call_expression"
                        )
                    })
                {
                    let callee = call
                        .child_by_field_name("name")
                        .or_else(|| call.child_by_field_name("function"));
                    let method = callee
                        .map(|c| to_lower(&node_text(c, src)))
                        .unwrap_or_default();
                    // Only an argument before the closure can be the path.
                    let mut path = None;
                    for i in 0..args.child_count() {
                        let Some(sib) = args.child(i) else { continue };
                        if sib.kind() == n.kind()
                            && sib.start_byte() == n.start_byte()
                            && sib.end_byte() == n.end_byte()
                        {
                            break;
                        }
                        path = match sib.kind() {
                            "argument" => php_str_child(sib, src),
                            "string" | "encapsed_string" => {
                                Some(node_text(sib, src).trim_matches(['\'', '"']).to_string())
                            }
                            _ => None,
                        };
                        if path.is_some() {
                            break;
                        }
                    }
                    if verb.is_none() {
                        match path {
                            Some(p)
                                if p.starts_with('/')
                                    && matches!(
                                        method.as_str(),
                                        "get"
                                            | "post"
                                            | "put"
                                            | "patch"
                                            | "delete"
                                            | "options"
                                            | "any"
                                            | "match"
                                            | "map"
                                    ) =>
                            {
                                verb = Some(method.to_ascii_uppercase());
                                prefixes.push(p);
                            }
                            _ => return None,
                        }
                    } else if let Some(p) = path.filter(|p| !p.is_empty()) {
                        prefixes.push(if p.starts_with('/') {
                            p
                        } else {
                            format!("/{p}")
                        });
                    }
                    // A fluent chain on the same statement (`$r->prefix('/a')->group(...)`).
                    let mut fluent = call.child_by_field_name("object");
                    while let Some(f) = fluent
                        && f.kind() == "member_call_expression"
                    {
                        if let Some(fargs) = f.child_by_field_name("arguments") {
                            for i in 0..fargs.child_count() {
                                if let Some(a) = fargs.child(i)
                                    && a.kind() == "argument"
                                    && let Some(p) = php_str_child(a, src).filter(|p| !p.is_empty())
                                {
                                    prefixes.push(if p.starts_with('/') {
                                        p
                                    } else {
                                        format!("/{p}")
                                    });
                                }
                            }
                        }
                        fluent = f.child_by_field_name("object");
                    }
                    curr = call.parent();
                    continue;
                }
            }
            // A closure inside a route closure that is not itself a route.
            "anonymous_function" | "arrow_function" if verb.is_none() => return None,
            _ => {}
        }
        curr = n.parent();
    }
    let verb = verb?;
    // The innermost path comes first; the outermost prefix goes first in the name.
    let parts: Vec<&str> = prefixes
        .iter()
        .rev()
        .map(|p| p.trim_matches('/'))
        .filter(|p| !p.is_empty())
        .collect();
    Some(format!("{verb} /{}", parts.join("/")))
}

/// B46: the class a `Scope::MEMBER` names, `None` for `self`/`static`/`parent` (a
/// `relative_scope`) and for a scope that is not a name (`$obj::X`).
fn php_const_scope(n: Node<'_>, src: &[u8]) -> Option<String> {
    let first = n.named_child(0)?;
    matches!(first.kind(), "name" | "qualified_name").then(|| php_last(first, src))
}

/// B46: records each `Scope::MEMBER` under `n` (a class const or property initialiser, or a
/// parameter default) as a reference from `from`.
fn php_consts(cx: &mut Cx, from: &str, n: Option<Node<'_>>, src: &[u8]) {
    let mask = *PHP_CALL_KINDS.get().expect("register_kinds");
    walk_kinds(n, mask, |c| {
        if c.kind() == "class_constant_access_expression"
            && let Some(name) = php_const_scope(c, src)
        {
            cx.consts.push((from.to_string(), name, line(c)));
        }
        true
    });
}

/// B46: an EXTRACTED `references_constant` edge for each recorded `Scope::MEMBER` whose scope
/// is a type of this file (matched without case). No stub is made for any other scope, and a
/// type does not reference itself.
fn php_const_edges(b: &mut Builder, cx: Cx) {
    let mut by_label: HashMap<String, String> = HashMap::new();
    for n in &b.res.nodes {
        by_label
            .entry(to_lower(&n.label))
            .or_insert_with(|| n.id.to_string());
    }
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for (from, name, loc) in cx.consts {
        let Some(to) = by_label.get(&to_lower(&name)) else {
            continue;
        };
        if *to == from || !seen.insert((from.clone(), to.clone())) {
            continue;
        }
        b.res.edges.push(Edge {
            source: from.into(),
            target: to.into(),
            relation: rel("references_constant"),
            confidence: Confidence::EXTRACTED,
            source_file: b.src,
            source_location: loc,
            ..Edge::default()
        });
    }
}

/// Go `phpCalls`: walks a function/method body and records each call site. Direct calls (`f()`),
/// method calls (`$x->f()`, `$x?->f()`), and static calls (`C::f()`) all record the trailing
/// simple name. A closure is its own caller (B45), so its body is left to `php_closures`; a
/// `Scope::MEMBER` is a reference from the caller (B46). `owner` is the type enclosing a closure
/// caller: a `$this`/`self`/`static` receiver is recorded as that type, since the closure has no
/// type of its own for the resolver to look up.
fn php_calls(
    b: &mut Builder,
    cx: &mut Cx,
    body: Option<Node<'_>>,
    caller_id: &str,
    owner: &str,
    src: &[u8],
) {
    if body.is_none() {
        return;
    }
    let mask = *PHP_CALL_KINDS.get().expect("register_kinds");
    walk_kinds(body, mask, |c| {
        match c.kind() {
            "anonymous_function" | "arrow_function" => return false,
            "class_constant_access_expression" => {
                if let Some(name) = php_const_scope(c, src) {
                    cx.consts.push((caller_id.to_string(), name, line(c)));
                }
            }
            "function_call_expression" => {
                if let Some(f) = c.child_by_field_name("function") {
                    let name = php_name(f, src);
                    if !php_construct(&to_lower(&name)) {
                        // `\json_encode()` in a namespaced `json_encode` is the global one.
                        if f.kind() == "qualified_name" {
                            b.res.no_recursion.push(format!("{caller_id}\0{name}"));
                        }
                        b.call(caller_id, &name, line(c));
                    }
                }
            }
            "member_call_expression"
            | "nullsafe_member_call_expression"
            | "scoped_call_expression" => {
                if let Some(nm) = c.child_by_field_name("name")
                    && nm.kind() == "name"
                {
                    let mut recv = recv_text(Some(c), Some(nm), src);
                    if !owner.is_empty() && matches!(recv.as_str(), "$this" | "self" | "static") {
                        recv = owner.to_string();
                    }
                    // #347: `$g->m()` or `$this->g->m()` with `g` written down as one class.
                    if c.kind() != "scoped_call_expression"
                        && let Some(t) = php_recv_key(c.child_by_field_name("object"), src)
                            .and_then(|k| cx.recv_types.get(&k))
                    {
                        recv = format!("{TS_TYPED_RECV}{t}\0{recv}");
                    }
                    b.call_recv(caller_id, &node_text(nm, src), &recv, line(c));
                }
            }
            _ => {}
        }
        true
    });
}

/// #347: the receiver-type table: a typed property, a promoted constructor parameter, a typed
/// parameter, and `$g = new Greeter()`. One class only: `?T` is `T`; a union, an intersection or
/// a primitive names none. Flat over the file, first in document order wins.
fn php_recv_types(root: Node<'_>, table: &mut HashMap<String, String>, src: &[u8]) {
    let var = |n: Option<Node<'_>>| {
        n.filter(|n| n.kind() == "variable_name")
            .and_then(|n| kids(n).find(|c| c.kind() == "name"))
            .map(|c| node_text(c, src).into_owned())
    };
    let class = |n: Node<'_>| {
        let n = if n.kind() == "optional_type" {
            kids(n).find(|c| c.is_named())?
        } else {
            n
        };
        if n.kind() != "named_type" {
            return None;
        }
        kids(n)
            .find(|c| matches!(c.kind(), "name" | "qualified_name"))
            .map(|c| php_tail(&node_text(c, src)))
    };
    let declared = |n: Node<'_>| kids(n).find_map(&class);
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        match n.kind() {
            "property_declaration" => {
                if let Some(t) = declared(n) {
                    for e in kids(n).filter(|e| e.kind() == "property_element") {
                        if let Some(v) = var(kids(e).find(|c| c.kind() == "variable_name")) {
                            table.entry(v).or_insert_with(|| t.clone());
                        }
                    }
                }
            }
            "property_promotion_parameter" | "simple_parameter" => {
                if let (Some(v), Some(t)) = (
                    var(kids(n).find(|c| c.kind() == "variable_name")),
                    declared(n),
                ) {
                    table.entry(v).or_insert(t);
                }
            }
            "assignment_expression" => {
                if let Some(r) = n
                    .child_by_field_name("right")
                    .filter(|r| r.kind() == "object_creation_expression")
                    && let (Some(v), Some(t)) = (
                        var(n.child_by_field_name("left")),
                        kids(r)
                            .find(|c| matches!(c.kind(), "name" | "qualified_name"))
                            .map(|c| php_tail(&node_text(c, src))),
                    )
                {
                    table.entry(v).or_insert(t);
                }
            }
            _ => {}
        }
        let at = stack.len();
        stack.extend(kids(n));
        stack[at..].reverse();
    }
}

/// The children of `n`.
fn kids<'t>(n: Node<'t>) -> impl Iterator<Item = Node<'t>> {
    (0..n.child_count()).filter_map(move |i| n.child(i))
}

/// The last segment of a PHP name: `Greeter` for `App\Greeter`.
fn php_tail(s: &str) -> String {
    s.rsplit('\\').next().unwrap_or(s).to_string()
}

/// #347: the table key of a receiver: `g` for `$g` and for `$this->g`; `None` for a longer chain
/// or any other receiver.
fn php_recv_key(o: Option<Node<'_>>, src: &[u8]) -> Option<String> {
    let name = |n: Node<'_>| {
        kids(n)
            .find(|c| c.kind() == "name")
            .map(|c| node_text(c, src).into_owned())
    };
    let o = o?;
    match o.kind() {
        "variable_name" => name(o).filter(|v| v != "this"),
        "member_access_expression" => {
            let inner = o.child_by_field_name("object")?;
            if inner.kind() != "variable_name" || name(inner)? != "this" {
                return None;
            }
            o.child_by_field_name("name")
                .filter(|n| n.kind() == "name")
                .map(|n| node_text(n, src).into_owned())
        }
        _ => None,
    }
}

/// Go `phpName`: the simple callee name for a function call target, taking the trailing segment
/// of qualified/relative names (e.g. "add" for `App\Math\add`).
fn php_name(n: Node<'_>, src: &[u8]) -> String {
    match n.kind() {
        "name" => node_text(n, src).into_owned(),
        "qualified_name" | "relative_name" => {
            let mut last = String::new();
            for i in 0..n.child_count() {
                if let Some(c) = n.child(i)
                    && c.kind() == "name"
                {
                    last = node_text(c, src).into_owned();
                }
            }
            last
        }
        _ => String::new(),
    }
}

/// Go `phpBases`: records extends as inherits, implements, and trait use as mixes_in.
fn php_bases(b: &mut Builder, type_id: &str, n: Node<'_>, src: &[u8]) {
    for i in 0..n.named_child_count() {
        let Some(c) = n.named_child(i) else { continue };
        match c.kind() {
            "base_clause" => php_base(b, type_id, c, "inherits", src),
            "class_interface_clause" => php_base(b, type_id, c, "implements", src),
            _ => {}
        }
    }
    if let Some(body) = n.child_by_field_name("body") {
        for i in 0..body.named_child_count() {
            if let Some(c) = body.named_child(i)
                && c.kind() == "use_declaration"
            {
                php_base(b, type_id, c, "mixes_in", src);
            }
        }
    }
}

/// The `base` closure of Go `phpBases`: each name in `list` is a `rel` of `type_id`.
fn php_base(b: &mut Builder, type_id: &str, list: Node<'_>, rel: &str, src: &[u8]) {
    for i in 0..list.named_child_count() {
        if let Some(c) = list.named_child(i)
            && (c.kind() == "name" || c.kind() == "qualified_name")
        {
            b.ref_q(
                type_id,
                &php_last(c, src),
                rel,
                &php_qual(c, src),
                line(list),
            );
        }
    }
}

/// Go `phpSignature`: records the parameter and return types of a function. A promoted
/// constructor parameter is also a field of `owner_id`. A `Scope::MEMBER` in a parameter
/// default is outside the body: B46 records it from `owner_id`, or from `id` when there is none.
fn php_signature(b: &mut Builder, cx: &mut Cx, id: &str, owner_id: &str, n: Node<'_>, src: &[u8]) {
    if let Some(params) = n.child_by_field_name("parameters") {
        for i in 0..params.named_child_count() {
            let Some(p) = params.named_child(i) else {
                continue;
            };
            match p.kind() {
                "simple_parameter" | "variadic_parameter" => {}
                // a promoted parameter is a field of the class (upstream `context`)
                "property_promotion_parameter" => {
                    let before = b.res.type_refs.len();
                    php_type_refs(b, owner_id, p.child_by_field_name("type"), src);
                    for r in &mut b.res.type_refs[before..] {
                        r.context = "field".into();
                    }
                }
                _ => continue,
            }
            php_consts(
                cx,
                if owner_id.is_empty() { id } else { owner_id },
                Some(p),
                src,
            );
            php_type_refs(b, id, p.child_by_field_name("type"), src);
        }
    }
    php_type_refs(b, id, n.child_by_field_name("return_type"), src);
}

/// Go `phpTypeRefs`: records a reference from `id` to each class `t` names. Builtin types give
/// nothing; D-201: `self` is a name like any other (upstream `_php_collect_type_refs`), Go skipped
/// it; `static` and `parent` still give nothing. Go recurses into the named children; the
/// explicit stack visits them in the same preorder.
fn php_type_refs(b: &mut Builder, id: &str, t: Option<Node<'_>>, src: &[u8]) {
    let Some(t) = t else { return };
    if id.is_empty() {
        return;
    }
    let mut stack = vec![t];
    while let Some(t) = stack.pop() {
        match t.kind() {
            "primitive_type" => {}
            "name" | "qualified_name" => {
                let name = php_last(t, src);
                if !matches!(to_lower(&name).as_str(), "static" | "parent") {
                    b.ref_q(id, &name, "references", &php_qual(t, src), line(t));
                }
            }
            _ => {
                for i in (0..t.named_child_count()).rev() {
                    if let Some(c) = t.named_child(i) {
                        stack.push(c);
                    }
                }
            }
        }
    }
}

/// Go `phpQual`: the namespace a qualified name is written with, or "".
fn php_qual(n: Node<'_>, src: &[u8]) -> String {
    let t = node_text(n, src);
    let end = t.rfind('\\').map_or(0, |i| i + 1);
    t[..end].trim_matches('\\').to_string()
}

/// Go `phpLast`: the last segment of a possibly qualified name.
fn php_last(n: Node<'_>, src: &[u8]) -> String {
    let t = node_text(n, src);
    let start = t.rfind('\\').map_or(0, |i| i + 1);
    t[start..].to_string()
}

/// Names this language's kinds in Go's init order and stores its masks (see `kinds`).
pub(super) fn register_kinds() {
    let _ = PHP_CALL_KINDS.set(arborist_grammars::php::language().kind_mask(&[
        "function_call_expression",
        "member_call_expression",
        "nullsafe_member_call_expression",
        "scoped_call_expression",
        "class_constant_access_expression",
        "anonymous_function",
        "arrow_function",
    ]));
    let _ = PHP_CLOSURE_KINDS.set(
        arborist_grammars::php::language().kind_mask(&["anonymous_function", "arrow_function"]),
    );
}

#[cfg(test)]
#[path = "tests/php.rs"]
mod php_tests;
