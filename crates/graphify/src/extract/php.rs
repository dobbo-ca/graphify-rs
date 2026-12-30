//! Port of `php.go`: functions, types (class/interface/trait/enum + methods), `use` imports, and
//! call edges out of a .php file. Top-level functions and types become definitions; methods are
//! nested under their type. Calls are recorded by the called name and resolved against the corpus
//! by `resolve`.

use crate::fasthash::{HashMap, HashSet};
use std::sync::OnceLock;

use arborist::Node;
use gostd::strings::{fields, to_lower, trim_space};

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
    /// #347, #869: the class of a `$g` or `$this->g` receiver, by the end byte of its node.
    recv_types: HashMap<u32, String>,
    /// #869: the namespace read last, and its class imports: the lower-case local name to the
    /// full one.
    ns: String,
    uses: HashMap<String, String>,
}

impl Cx {
    /// The full name of the class written as `name`, without a leading `\`.
    fn full_name(&self, name: &str) -> String {
        if let Some(full) = name.strip_prefix('\\') {
            return full.to_string();
        }
        let first = name.find('\\').unwrap_or(name.len());
        match self.uses.get(&to_lower(&name[..first])) {
            Some(full) => format!("{full}{}", &name[first..]),
            None if self.ns.is_empty() => name.to_string(),
            None => format!("{}\\{name}", self.ns),
        }
    }

    /// #927: the full name of the class written as `name`, with a leading `\\` when a `use` or a
    /// qualifier spells it out: it is that class or none of the corpus. A plain name is the class
    /// of its namespace, else a guess is left to the resolver.
    fn class_ref(&self, name: &str) -> String {
        let full = self.full_name(name);
        if name.contains('\\') || self.uses.contains_key(&to_lower(name)) {
            format!("\\{full}")
        } else {
            full
        }
    }

    /// The class imports of a `use` declaration, from its text: `use A\B, C as D;`,
    /// `use A\{B, C as D};`.
    fn import(&mut self, text: &str) {
        let text = text.trim_start_matches(|c: char| c.is_ascii_alphabetic());
        let text = trim_space(text).trim_end_matches(';');
        let text = trim_space(text).trim_end_matches('}');
        let (prefix, list) = text.split_once('{').unwrap_or(("", text));
        // `use function f;` imports no class.
        let class = |s: &str| !matches!(to_lower(s).as_str(), "function" | "const");
        if !fields(prefix).into_iter().all(class) {
            return;
        }
        for clause in list.split(',') {
            let words: Vec<&str> = fields(clause);
            let (name, local) = match words[..] {
                [name] => (name, name.rsplit('\\').next().unwrap_or(name)),
                [name, as_, local] if to_lower(as_) == "as" => (name, local),
                _ => continue,
            };
            let full = format!("{}{name}", trim_space(prefix));
            let full = full.trim_start_matches('\\').to_string();
            self.uses.insert(to_lower(local), full);
        }
    }
}

/// Go `extractPHP`: `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_php(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, arborist_grammars::php::language(), |root| {
        let mut b = Builder::new(rel);
        let mut cx = Cx {
            recv_types: php_recv_types(root, src),
            ..Cx::default()
        };
        php_items(&mut b, &mut cx, root, src);
        php_const_edges(&mut b, cx);
        b.res
    })
}

/// Go `phpItems`: handles each statement directly under `n` (the program root or a
/// namespace_definition body), going into braced namespace blocks. Go recurses into a namespace
/// body in the middle of its loop; the explicit stack keeps that order. Any other statement is
/// searched for closures (B45) and for the declarations in it (#927).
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
            "function_definition" | "method_declaration" => php_func(b, cx, c, false, src),
            "ERROR" => stack.push((c, 0)),
            "class_declaration"
            | "interface_declaration"
            | "trait_declaration"
            | "enum_declaration" => php_type(b, cx, c, false, src),
            "namespace_use_declaration" => {
                cx.import(&node_text(c, src));
                php_use(b, c, src);
            }
            "namespace_definition" => {
                cx.ns = field_text(c, "name", src);
                cx.uses.clear();
                if let Some(body) = c.child_by_field_name("body") {
                    stack.push((body, 0));
                }
            }
            _ => php_closures(b, cx, Some(c), None, src),
        }
    }
}

/// Go `phpFunc`. `cond`: see `Def::inner`.
fn php_func(b: &mut Builder, cx: &mut Cx, n: Node<'_>, cond: bool, src: &[u8]) {
    let name = field_text(n, "name", src);
    if name.is_empty() {
        return;
    }
    let id = b.id(&[&name]);
    b.def(&id, &name, &format!("{name}()"), line(n));
    if let Some(d) = b.res.defs.last_mut() {
        d.mods = cx.ns.as_str().into();
        (d.func, d.inner) = (true, cond);
    }
    php_signature(b, cx, &id, "", n, src);
    let body = n.child_by_field_name("body");
    php_calls(b, cx, body, &id, None, src);
    php_closures(b, cx, body, None, src);
}

/// Go `phpType`: records a class/interface/trait/enum and the methods in its body, scoping each
/// method under the type's name. `cond`: see `Def::inner`.
fn php_type(b: &mut Builder, cx: &mut Cx, n: Node<'_>, cond: bool, src: &[u8]) {
    let name = field_text(n, "name", src);
    if name.is_empty() {
        return;
    }
    let type_id = b.id(&[&name]);
    b.def(&type_id, &name, &name, line(n));
    if let Some(d) = b.res.defs.last_mut() {
        d.mods = cx.ns.as_str().into();
        d.inner = cond;
    }
    php_bases(b, cx, &type_id, n, src);

    let Some(body) = n.child_by_field_name("body") else {
        return;
    };
    for i in 0..body.child_count() {
        let Some(m) = body.child(i) else { continue };
        if m.kind() == "property_declaration" {
            php_type_refs(b, cx, &type_id, m.child_by_field_name("type"), src);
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
        php_calls(b, cx, mbody, &mid, None, src);
        php_closures(b, cx, mbody, Some((&name, m)), src);
    }
}

/// Go `phpUse`: records the qualified path of each clause in a `use` declaration as an import
/// (e.g. `use App\Models\User;` records App\Models\User).
fn php_use(b: &mut Builder, n: Node<'_>, src: &[u8]) {
    let other = |n: Node<'_>| kids(n).any(|c| matches!(c.kind(), "function" | "const"));
    for i in 0..n.child_count() {
        let Some(c) = n.child(i) else { continue };
        if c.kind() != "namespace_use_clause" {
            continue;
        }
        let class = !other(n) && !other(c);
        for j in 0..c.child_count() {
            let Some(nm) = c.child(j) else { continue };
            if nm.kind() == "qualified_name" || nm.kind() == "name" {
                b.imp(&node_text(nm, src), line(n));
                // #927: `use function f` names no class.
                if let Some(im) = b.res.imps.last_mut().filter(|_| !class) {
                    im.binds = vec!["function".into()];
                }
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

const PHP_TYPES: [&str; 4] = [
    "class_declaration",
    "interface_declaration",
    "trait_declaration",
    "enum_declaration",
];

/// The kinds `php_closures` looks for (B45).
static PHP_CLOSURE_KINDS: OnceLock<u32> = OnceLock::new();

/// B45: a node for every `function () {}` and `fn () =>` under `n`, in document order, with the
/// calls of its body (a nested closure's excepted) credited to it. A closure passed to a routing
/// call is named `VERB /path`, any other `{closure#N}`; both are labelled `name()`. `owner` is the
/// class and the method around them. #927: a function or a type declared there (`if
/// (!function_exists('f')) { function f() {} }`) is one of the file.
fn php_closures(
    b: &mut Builder,
    cx: &mut Cx,
    n: Option<Node<'_>>,
    owner: Option<(&str, Node<'_>)>,
    src: &[u8],
) {
    let mask = *PHP_CLOSURE_KINDS.get().expect("register_kinds");
    let mut rebinds = None;
    walk_kinds(n, mask, |c| {
        match c.kind() {
            "function_definition" => {
                php_func(b, cx, c, true, src);
                return false;
            }
            k if PHP_TYPES.contains(&k) => {
                php_type(b, cx, c, true, src);
                return false;
            }
            _ => {}
        }
        let name = php_route_name(c, src).unwrap_or_else(|| {
            cx.closures += 1;
            format!("{{closure#{}}}", cx.closures)
        });
        let id = b.id(&[&name]);
        if !b.seen.contains(&id) {
            b.def(&id, &name, &format!("{name}()"), line(c));
        }
        php_signature(b, cx, &id, "", c, src);
        let scope = owner.and_then(|(name, method)| {
            let rebinds = rebinds.get_or_insert_with(|| php_rebinds(method, src));
            php_scope(name, c, method, rebinds, src)
        });
        php_calls(b, cx, c.child_by_field_name("body"), &id, scope, src);
        true
    });
}

/// The type around a closure and which receivers name it there (#869).
struct Owner<'a> {
    name: &'a str,
    /// `$this`
    this: bool,
    /// `static`
    late: bool,
    /// `self` and `parent`
    class: bool,
}

/// #869: what a closure of `method` sees of the type `name`. It has no `$this` when the method,
/// the closure or one around it is `static`; what rebinds one around it rebinds it too. In a trait
/// `self`, `static` and `parent` name the class that uses it. `None` when another class or
/// function is between them.
fn php_scope<'a>(
    name: &'a str,
    closure: Node<'_>,
    method: Node<'_>,
    rebinds: &Rebinds,
    src: &[u8],
) -> Option<Owner<'a>> {
    let is_static = |n: Node<'_>| kids(n).any(|c| c.kind() == "static_modifier");
    let mut this = !is_static(method);
    let mut rebound = Rebound::No;
    let mut at = Some(closure);
    while let Some(n) = at.filter(|n| n.start_byte() != method.start_byte()) {
        match n.kind() {
            "anonymous_function" | "arrow_function" => {
                this &= !is_static(n);
                rebound = rebound.max(rebinds.of(n, src));
            }
            "anonymous_class"
            | "class_declaration"
            | "trait_declaration"
            | "enum_declaration"
            | "interface_declaration"
            | "function_definition" => return None,
            _ => {}
        }
        at = n.parent();
    }
    let in_trait = method
        .parent()
        .and_then(|b| b.parent())
        .is_some_and(|t| t.kind() == "trait_declaration");
    Some(Owner {
        name,
        this: this && rebound == Rebound::No,
        late: !in_trait && rebound == Rebound::No,
        class: !in_trait && rebound != Rebound::Scope,
    })
}

/// #869: what a call does to a closure.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Rebound {
    #[default]
    No,
    /// `$fn->bindTo($obj)`, `Closure::bind($fn, $obj)`: another `$this` and `static`.
    This,
    /// Another class too: a scope argument, `$fn->call($obj)`, `macro('x', $fn)`.
    Scope,
}

/// The values a method may rebind.
// ponytail: by variable name, whatever the order; upstream `_php_closure_rebinding` follows each
// use of the variable, and keeps a closure that also runs unbound.
#[derive(Default)]
struct Rebinds {
    /// A closure written in place, by its first byte.
    direct: HashMap<u32, Rebound>,
    vars: HashMap<String, Rebound>,
    /// The strongest one of a value that may be any closure of the method.
    any: Rebound,
}

impl Rebinds {
    /// What happens to `closure` itself.
    fn of(&self, closure: Node<'_>, src: &[u8]) -> Rebound {
        let direct = self.direct.get(&closure.start_byte()).copied();
        let mut p = closure.parent();
        while let Some(n) = p.filter(|n| n.kind() == "parenthesized_expression") {
            p = n.parent();
        }
        let held = p.map_or(Rebound::No, |p| match p.kind() {
            // Run, handed to a call or returned: no variable of the method holds it.
            "argument"
            | "return_statement"
            | "arrow_function"
            | "function_call_expression"
            | "member_call_expression"
            | "nullsafe_member_call_expression"
            | "expression_statement" => Rebound::No,
            "assignment_expression" => {
                let var = p.child_by_field_name("left").and_then(|l| php_var(l, src));
                let of = var.and_then(|v| self.vars.get(&v).copied());
                of.unwrap_or_default().max(self.any)
            }
            _ => self.any,
        });
        direct.unwrap_or_default().max(held)
    }
}

/// `n` without the parentheses around it.
fn php_unwrap(mut n: Node<'_>) -> Node<'_> {
    while n.kind() == "parenthesized_expression"
        && let Some(inner) = n.named_child(0)
    {
        n = inner;
    }
    n
}

/// #869: the calls of `method` that rebind a closure.
fn php_rebinds(method: Node<'_>, src: &[u8]) -> Rebinds {
    let mask = *PHP_CALL_KINDS.get().expect("register_kinds");
    let mut out = Rebinds::default();
    let mut found: Vec<(Rebound, Node<'_>)> = Vec::new();
    walk_kinds(Some(method), mask, |c| {
        let callee = c
            .child_by_field_name("name")
            .or_else(|| c.child_by_field_name("function"));
        let name = to_lower(&callee.map_or_else(Default::default, |n| node_text(n, src)));
        let args: Vec<Node<'_>> = c
            .child_by_field_name("arguments")
            .map_or_else(Vec::new, |a| {
                kids(a).filter(|a| a.kind() == "argument").collect()
            });
        let plain = args.iter().all(|a| {
            a.child_by_field_name("name").is_none()
                && !kids(*a).any(|k| k.kind() == "variadic_unpacking")
        });
        let copy = |most: usize| {
            if plain && args.len() <= most {
                Rebound::This
            } else {
                Rebound::Scope
            }
        };
        // The value of an argument is its last child, after a name.
        fn value<'t>(a: &Node<'t>) -> Option<Node<'t>> {
            a.named_child(a.named_child_count().checked_sub(1)?)
        }
        let object = || c.child_by_field_name("object").map(php_unwrap);
        match name.trim_start_matches('\\') {
            "macro" => found.extend(
                args.iter()
                    .filter_map(value)
                    .map(|v| (Rebound::Scope, php_unwrap(v))),
            ),
            "bind" if c.kind() == "scoped_call_expression" => {
                // `Closure::bind($fn, $obj)`; an alias of `Closure` is not told from another class.
                let most = if plain { 1 } else { args.len() };
                let first = args.iter().take(most).filter_map(value);
                found.extend(first.map(|v| (copy(2), php_unwrap(v))));
            }
            "bindto" => found.extend(object().map(|o| (copy(1), o))),
            "call" => found.extend(object().map(|o| (Rebound::Scope, o))),
            _ => {}
        }
        true
    });
    if found.is_empty() {
        return out;
    }
    // The variables that may hold any value: assigned one, or a parameter of a closure.
    let mut open: HashSet<String> = HashSet::default();
    let mut stack: Vec<Node<'_>> = kids(method)
        .filter(|c| c.kind() != "formal_parameters")
        .collect();
    while let Some(n) = stack.pop() {
        let mut held: Vec<Node<'_>> = Vec::new();
        match n.kind() {
            "assignment_expression" | "reference_assignment_expression" => {
                // What a `new` makes and a closure written there are known.
                let known = n.child_by_field_name("right").map(php_unwrap);
                if !known.is_some_and(|r| {
                    matches!(
                        r.kind(),
                        "object_creation_expression" | "anonymous_function" | "arrow_function"
                    )
                }) {
                    held.extend(n.child_by_field_name("left"));
                }
            }
            "foreach_statement" => held.extend(
                kids(n)
                    .skip_while(|c| c.kind() != "as")
                    .take_while(|c| c.kind() != ")"),
            ),
            "simple_parameter" | "variadic_parameter" => held.extend(kids(n)),
            _ => {}
        }
        while let Some(h) = held.pop() {
            match php_var(h, src) {
                Some(v) => {
                    open.insert(v);
                }
                None => held.extend(kids(h)),
            }
        }
        stack.extend(kids(n));
    }
    for (how, v) in found {
        match v.kind() {
            "anonymous_function" | "arrow_function" => {
                let e = out.direct.entry(v.start_byte()).or_default();
                *e = how.max(*e);
            }
            "variable_name" => {
                let Some(name) = php_var(v, src) else {
                    continue;
                };
                if open.contains(&name) {
                    out.any = out.any.max(how);
                }
                let e = out.vars.entry(name).or_default();
                *e = how.max(*e);
            }
            "subscript_expression" => out.any = out.any.max(how),
            _ => {}
        }
    }
    out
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
    let mut by_label: HashMap<String, String> = HashMap::default();
    for n in &b.res.nodes {
        by_label
            .entry(to_lower(&n.label))
            .or_insert_with(|| n.id.to_string());
    }
    let mut seen: HashSet<(String, String)> = HashSet::default();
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
/// simple name. A closure is its own caller (B45), and so is a function declared in the body
/// (#927), so theirs are left to `php_closures`; a
/// `Scope::MEMBER` is a reference from the caller (B46). `owner` is the type enclosing a closure
/// caller: a `$this`/`self`/`static`/`parent` receiver that names it is
/// recorded with that type, since the closure has no type of its own for the resolver to look up.
fn php_calls(
    b: &mut Builder,
    cx: &mut Cx,
    body: Option<Node<'_>>,
    caller_id: &str,
    owner: Option<Owner<'_>>,
    src: &[u8],
) {
    if body.is_none() {
        return;
    }
    let mask = *PHP_CALL_KINDS.get().expect("register_kinds");
    // The bytes of the body of the outermost anonymous class the walk is in.
    let mut anon = 0..0;
    walk_kinds(body, mask, |c| {
        match c.kind() {
            "anonymous_class" => {
                if !anon.contains(&c.start_byte())
                    && let Some(body) = kids(c).find(|k| k.kind() == "declaration_list")
                {
                    anon = body.start_byte()..body.end_byte();
                }
            }
            "anonymous_function" | "arrow_function" | "function_definition" => return false,
            k if PHP_TYPES.contains(&k) => return false,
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
                    // D-1240: a method of an anonymous class has no node, so the method around
                    // it gets the call: the class that these name there is not sure.
                    if anon.contains(&c.start_byte())
                        && matches!(recv.as_str(), "$this" | "self" | "static" | "parent")
                    {
                        let name = node_text(nm, src);
                        b.res
                            .no_recursion
                            .push(format!("{caller_id}\0{name}\0anon"));
                    }
                    // The resolver looks in the type, for `parent` in its bases.
                    if let Some(o) = &owner
                        && match recv.as_str() {
                            "$this" => o.this,
                            "static" => o.late,
                            "self" | "parent" => o.class,
                            _ => false,
                        }
                    {
                        recv = format!("{TS_TYPED_RECV}{}\0{recv}", cx.full_name(o.name));
                    } else if c.child_by_field_name("scope").is_some_and(|s| {
                        // #927: `Foo::m()`.
                        matches!(s.kind(), "name" | "qualified_name")
                    }) && !matches!(
                        to_lower(&recv).as_str(),
                        "self" | "static" | "parent"
                    ) {
                        recv = format!("{TS_TYPED_RECV}{}\0{recv}", cx.class_ref(&recv));
                    }
                    // #347: `$g->m()` or `$this->g->m()` with `g` written down as one class.
                    if c.kind() != "scoped_call_expression"
                        && let Some(t) = c
                            .child_by_field_name("object")
                            .and_then(|o| cx.recv_types.get(&o.end_byte()))
                    {
                        recv = format!("{TS_TYPED_RECV}{}\0{recv}", cx.class_ref(t));
                    }
                    b.call_recv(caller_id, &node_text(nm, src), &recv, line(c));
                }
            }
            // #869: `new Foo()` calls the class; `new $c`, `new self` and `new class {}` name none.
            "object_creation_expression" => {
                if let Some(t) = kids(c).find(|k| matches!(k.kind(), "name" | "qualified_name")) {
                    let full = cx.full_name(&node_text(t, src));
                    let (ns, name) = full.rsplit_once('\\').unwrap_or(("", &full));
                    if !matches!(to_lower(name).as_str(), "self" | "static" | "parent") {
                        b.type_ref(caller_id, name, "calls", line(c));
                        if let Some(r) = b.res.type_refs.last_mut() {
                            r.qual = ns.into();
                        }
                    }
                }
            }
            _ => {}
        }
        true
    });
}

/// A type by name; `None` is a name bound to two types, or to a value of no known type.
type Types = HashMap<String, Option<String>>;

/// One PHP variable scope: a function, a method, a closure, an arrow function or the file.
#[derive(Default)]
struct Scope {
    /// The scope around a closure or an arrow function.
    parent: Option<usize>,
    arrow: bool,
    vars: Types,
    params: HashSet<String>,
    uses: HashSet<String>,
    ref_uses: HashSet<String>,
}

/// The property types of a class: the declared ones, else what its own methods assign.
#[derive(Default)]
struct Props {
    declared: Types,
    /// The untyped, `private`, non-static ones: only this class body can write them.
    untyped: HashSet<String>,
    /// A property, the class of a `new` or a variable, and the scope of the write.
    assigned: Vec<(String, Option<String>, Option<String>, usize)>,
    /// A trait, or a class that uses one: its code writes properties unseen here.
    closed: bool,
}

/// `_php_bind`: two different bindings of one name make it untyped.
fn php_bind(table: &mut Types, name: String, ty: Option<String>) {
    if name == "this" {
        return;
    }
    let e = table.entry(name).or_insert_with(|| ty.clone());
    if *e != ty {
        *e = None;
    }
}

/// The bare name of a `variable_name`: `g` for `$g`.
fn php_var(n: Node<'_>, src: &[u8]) -> Option<String> {
    (n.kind() == "variable_name")
        .then(|| kids(n).find(|c| c.kind() == "name"))?
        .map(|c| node_text(c, src).into_owned())
}

/// `_php_property_name`: `(p, is $this)` for `$x->p` and `$x?->p`.
fn php_prop(n: Node<'_>, src: &[u8]) -> Option<(String, bool)> {
    if !PHP_MEMBER_ACCESS.contains(&n.kind()) {
        return None;
    }
    let field = n.child_by_field_name("name")?;
    let this = n
        .child_by_field_name("object")
        .and_then(|o| php_var(o, src))
        .is_some_and(|v| v == "this");
    (field.kind() == "name").then(|| (node_text(field, src).into_owned(), this))
}

const PHP_MEMBER_ACCESS: [&str; 2] = [
    "member_access_expression",
    "nullsafe_member_access_expression",
];

/// `_php_first_declared_type`: the class the type of a property or a parameter names. One class
/// only: `?T` is `T`; a union, an intersection or a primitive names none.
fn php_declared(n: Node<'_>, src: &[u8]) -> Option<String> {
    kids(n).find_map(|c| {
        let c = if c.kind() == "optional_type" {
            kids(c).find(|c| c.is_named())?
        } else {
            c
        };
        (c.kind() == "named_type")
            .then(|| kids(c).find(|c| matches!(c.kind(), "name" | "qualified_name")))?
            .map(|c| node_text(c, src).into_owned())
    })
}

/// `_php_new_class_name`: `Foo` for `new Foo(...)`.
fn php_new_class(n: Node<'_>, src: &[u8]) -> Option<String> {
    (n.kind() == "object_creation_expression")
        .then(|| kids(n).find(|c| matches!(c.kind(), "name" | "qualified_name")))?
        .map(|c| node_text(c, src).into_owned())
        .filter(|t| !matches!(to_lower(t).as_str(), "self" | "static" | "parent"))
}

/// What [`php_recv_types`] reads off the file.
#[derive(Default)]
struct RecvTypes {
    scopes: Vec<Scope>,
    classes: Vec<Props>,
    /// The properties the file writes other than by `$this->p = ...` in a class body.
    foreign: HashSet<String>,
    /// Whether it writes a property by a computed name (`$this->$k = $v`).
    dynamic: bool,
}

impl RecvTypes {
    /// Everything that a destructuring or a `foreach` target writes is untyped.
    fn untype(&mut self, n: Node<'_>, scope: usize, src: &[u8]) {
        let mut stack = vec![n];
        while let Some(n) = stack.pop() {
            if let Some(v) = php_var(n, src) {
                php_bind(&mut self.scopes[scope].vars, v, None);
                continue;
            }
            self.foreign.extend(php_prop(n, src).map(|p| p.0));
            stack.extend(kids(n).filter(|c| c.is_named()));
        }
    }

    /// `left = right`; no `right` for `.=` and `=&`.
    fn write(
        &mut self,
        left: Option<Node<'_>>,
        right: Option<Node<'_>>,
        (scope, class): (usize, Option<usize>),
        src: &[u8],
    ) {
        let Some(left) = left else { return };
        let new = right.and_then(|r| php_new_class(r, src));
        if left.kind() == "variable_name" {
            if let Some(v) = php_var(left, src) {
                php_bind(&mut self.scopes[scope].vars, v, new);
            }
        } else if matches!(left.kind(), "list_literal" | "array_creation_expression") {
            self.untype(left, scope, src);
        } else if let Some((prop, this)) = php_prop(left, src) {
            match (class, right) {
                (Some(class), Some(right)) if this => {
                    let var = php_var(right, src);
                    self.classes[class].assigned.push((prop, new, var, scope));
                }
                _ => {
                    self.foreign.insert(prop);
                }
            }
        } else {
            self.dynamic |= PHP_MEMBER_ACCESS.contains(&left.kind());
        }
    }

    /// A parameter or a `use` clause of the callable whose scope is `at`.
    fn signature(&mut self, n: Node<'_>, at: usize, class: Option<usize>, src: &[u8]) {
        match n.kind() {
            "formal_parameters" => {
                for p in kids(n) {
                    let Some(name) = kids(p).find_map(|c| php_var(c, src)) else {
                        continue;
                    };
                    self.scopes[at].params.insert(name.clone());
                    // `Foo ...$xs` is an array.
                    let promoted = p.kind() == "property_promotion_parameter";
                    if promoted || p.kind() == "simple_parameter" {
                        let ty = php_declared(p, src);
                        if let Some(class) = class.filter(|_| promoted) {
                            let declared = &mut self.classes[class].declared;
                            php_bind(declared, name.clone(), ty.clone());
                        }
                        php_bind(&mut self.scopes[at].vars, name, ty);
                    }
                }
            }
            "anonymous_function_use_clause" => {
                for v in kids(n) {
                    let by_ref = v.kind() == "by_ref";
                    let name = php_var(v, src).or_else(|| kids(v).find_map(|c| php_var(c, src)));
                    if let Some(name) = name {
                        if by_ref {
                            self.scopes[at].ref_uses.insert(name.clone());
                        }
                        self.scopes[at].uses.insert(name);
                    }
                }
            }
            _ => {}
        }
    }

    fn property(&mut self, n: Node<'_>, class: usize, src: &[u8]) {
        let ty = php_declared(n, src);
        let private = kids(n)
            .any(|c| c.kind() == "visibility_modifier" && node_text(c, src) == "private")
            && !kids(n).any(|c| c.kind() == "static_modifier");
        for e in kids(n).filter(|e| e.kind() == "property_element") {
            let Some(name) = kids(e).find_map(|c| php_var(c, src)) else {
                continue;
            };
            if ty.is_some() {
                php_bind(&mut self.classes[class].declared, name, ty.clone());
            } else if private {
                self.classes[class].untyped.insert(name);
            }
        }
    }

    /// The type of a variable: an arrow function sees the variables around it, a closure those of
    /// its `use` clause.
    fn var(&self, scope: usize, name: &str) -> Option<&String> {
        let mut at = scope;
        let mut own: Vec<Option<&String>> = Vec::new();
        let outer = loop {
            let s = &self.scopes[at];
            let up = s
                .parent
                .filter(|_| !s.params.contains(name) && (s.arrow || s.uses.contains(name)));
            let ty = s.vars.get(name).map(Option::as_ref);
            let Some(up) = up else {
                break ty.flatten();
            };
            own.extend(ty);
            at = up;
        };
        // A write in a scope inside must agree with the type it took over.
        outer.filter(|t| own.iter().all(|o| *o == Some(t)))
    }

    fn prop(&self, class: usize, name: &str) -> Option<String> {
        let c = &self.classes[class];
        if let Some(t) = c.declared.get(name) {
            return t.clone();
        }
        if c.closed || !c.untyped.contains(name) || self.foreign.contains(name) || self.dynamic {
            return None;
        }
        let mut writes = c.assigned.iter().filter(|a| a.0 == name).map(|a| {
            let var = || self.var(a.3, a.2.as_ref()?).cloned();
            a.1.clone().or_else(var)
        });
        let first = writes.next()?;
        first.filter(|t| writes.all(|w| w.as_ref() == Some(t)))
    }
}

/// #347, #869 (upstream `_php_receiver_types_at_calls`): the class of each `$g` and `$this->g`
/// receiver, by the end byte of its node. A variable is typed by the bindings of its own function
/// (a typed parameter, `$g = new Greeter()`), a property by its declaration, a promoted parameter,
/// or, when it is an untyped `private` one that nothing else can write, by what the class assigns
/// to it. A name bound to two types or to another value has none, whatever the order.
fn php_recv_types(root: Node<'_>, src: &[u8]) -> HashMap<u32, String> {
    let mut t = RecvTypes {
        scopes: vec![Scope::default()],
        ..RecvTypes::default()
    };
    let mut calls: Vec<(u32, String, bool, usize, Option<usize>)> = Vec::new();
    let mut stack: Vec<(Node<'_>, usize, Option<usize>)> = vec![(root, 0, None)];
    while let Some((n, mut scope, class)) = stack.pop() {
        let field = |f: &str| n.child_by_field_name(f);
        match n.kind() {
            "class_declaration"
            | "trait_declaration"
            | "enum_declaration"
            | "interface_declaration"
            | "anonymous_class" => {
                let uses = kids(n)
                    .filter(|c| c.kind() == "declaration_list")
                    .any(|b| kids(b).any(|c| c.kind() == "use_declaration"));
                t.classes.push(Props {
                    closed: uses || n.kind() == "trait_declaration",
                    ..Props::default()
                });
                let own = Some(t.classes.len() - 1);
                let at = stack.len();
                // The arguments of `new class($this->p) {}` run in the method around it.
                stack.extend(kids(n).map(|c| {
                    let args = c.kind() == "arguments";
                    (c, scope, if args { class } else { own })
                }));
                stack[at..].reverse();
                continue;
            }
            k @ ("function_definition"
            | "method_declaration"
            | "anonymous_function"
            | "arrow_function") => {
                let closure = matches!(k, "anonymous_function" | "arrow_function");
                t.scopes.push(Scope {
                    parent: closure.then_some(scope),
                    arrow: k == "arrow_function",
                    ..Scope::default()
                });
                scope = t.scopes.len() - 1;
                for c in kids(n) {
                    t.signature(c, scope, class, src);
                }
            }
            "property_declaration" => {
                if let Some(class) = class {
                    t.property(n, class, src);
                }
            }
            "assignment_expression" => t.write(field("left"), field("right"), (scope, class), src),
            "augmented_assignment_expression" => t.write(field("left"), None, (scope, class), src),
            "reference_assignment_expression" => {
                t.write(field("left"), None, (scope, class), src);
                // `$r = &$this->p`: a later write to `$r` writes `p`.
                if let Some(r) = field("right") {
                    t.untype(r, scope, src);
                }
            }
            // `[&$this->p]`, and `fill($this->p)`, which may take it by reference.
            "by_ref" | "argument" => {
                for mut c in kids(n).filter(|c| c.is_named()) {
                    while c.kind() == "parenthesized_expression"
                        && let Some(inner) = c.named_child(0)
                    {
                        c = inner;
                    }
                    t.foreign.extend(php_prop(c, src).map(|p| p.0));
                }
            }
            "foreach_statement" => {
                for c in kids(n)
                    .skip_while(|c| c.kind() != "as")
                    .take_while(|c| c.kind() != ")")
                    .filter(|c| c.is_named())
                {
                    t.untype(c, scope, src);
                }
            }
            "catch_clause" | "global_declaration" | "static_variable_declaration" => {
                for v in kids(n).filter_map(|c| php_var(c, src)) {
                    php_bind(&mut t.scopes[scope].vars, v, None);
                }
            }
            "member_call_expression" | "nullsafe_member_call_expression" => {
                if let Some(o) = field("object") {
                    if let Some(v) = php_var(o, src).filter(|v| v != "this") {
                        calls.push((o.end_byte(), v, false, scope, class));
                    } else if let Some((p, true)) = php_prop(o, src) {
                        calls.push((o.end_byte(), p, true, scope, class));
                    }
                }
            }
            _ => {}
        }
        let at = stack.len();
        stack.extend(kids(n).map(|c| (c, scope, class)));
        stack[at..].reverse();
    }
    // A `use (&$v)` closure writes the `$v` around it, innermost first.
    for i in (0..t.scopes.len()).rev() {
        let Some(up) = t.scopes[i].parent else {
            continue;
        };
        for v in std::mem::take(&mut t.scopes[i].ref_uses) {
            if let Some(ty) = t.scopes[i].vars.get(&v).cloned() {
                php_bind(&mut t.scopes[up].vars, v, ty);
            }
        }
    }
    let ty = |name: &str, prop: bool, scope: usize, class: Option<usize>| {
        if prop {
            t.prop(class?, name)
        } else {
            t.var(scope, name).cloned()
        }
    };
    calls
        .iter()
        .filter_map(|(at, name, prop, scope, class)| Some((*at, ty(name, *prop, *scope, *class)?)))
        .collect()
}

/// The children of `n`.
fn kids<'t>(n: Node<'t>) -> impl Iterator<Item = Node<'t>> {
    (0..n.child_count()).filter_map(move |i| n.child(i))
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
fn php_bases(b: &mut Builder, cx: &Cx, type_id: &str, n: Node<'_>, src: &[u8]) {
    for i in 0..n.named_child_count() {
        let Some(c) = n.named_child(i) else { continue };
        match c.kind() {
            "base_clause" => php_base(b, cx, type_id, c, "inherits", src),
            "class_interface_clause" => php_base(b, cx, type_id, c, "implements", src),
            _ => {}
        }
    }
    if let Some(body) = n.child_by_field_name("body") {
        for i in 0..body.named_child_count() {
            if let Some(c) = body.named_child(i)
                && c.kind() == "use_declaration"
            {
                php_base(b, cx, type_id, c, "mixes_in", src);
            }
        }
    }
}

/// The `base` closure of Go `phpBases`: each name in `list` is a `rel` of `type_id`.
fn php_base(b: &mut Builder, cx: &Cx, type_id: &str, list: Node<'_>, rel: &str, src: &[u8]) {
    for i in 0..list.named_child_count() {
        if let Some(c) = list.named_child(i)
            && (c.kind() == "name" || c.kind() == "qualified_name")
        {
            b.ref_q(
                type_id,
                &php_last(c, src),
                rel,
                &cx.class_ref(&node_text(c, src)),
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
                    php_type_refs(b, cx, owner_id, p.child_by_field_name("type"), src);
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
            php_type_refs(b, cx, id, p.child_by_field_name("type"), src);
        }
    }
    php_type_refs(b, cx, id, n.child_by_field_name("return_type"), src);
}

/// Go `phpTypeRefs`: records a reference from `id` to each class `t` names. Builtin types give
/// nothing; D-201: `self` is a name like any other (upstream `_php_collect_type_refs`), Go skipped
/// it; `static` and `parent` still give nothing. Go recurses into the named children; the
/// explicit stack visits them in the same preorder.
fn php_type_refs(b: &mut Builder, cx: &Cx, id: &str, t: Option<Node<'_>>, src: &[u8]) {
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
                    let class = cx.class_ref(&node_text(t, src));
                    b.ref_q(id, &name, "references", &class, line(t));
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
        "object_creation_expression",
        "function_definition",
        "class_declaration",
        "interface_declaration",
        "trait_declaration",
        "enum_declaration",
        "anonymous_class",
    ]));
    let _ = PHP_CLOSURE_KINDS.set(arborist_grammars::php::language().kind_mask(&[
        "anonymous_function",
        "arrow_function",
        "function_definition",
        "class_declaration",
        "interface_declaration",
        "trait_declaration",
        "enum_declaration",
    ]));
}

#[cfg(test)]
#[path = "tests/php.rs"]
mod php_tests;
