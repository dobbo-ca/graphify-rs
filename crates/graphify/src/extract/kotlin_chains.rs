//! D-1201 (upstream 0.9.138 `_kotlin_factory_method`): `Builder.make().run()` binds the `run`
//! of the type that `make` declares it returns. Only what this file declares is read. An
//! overloaded or unknown step, a missing return type and a hidden object name bind nothing.

use arborist::Node;

use std::rc::Rc;

use super::builder::node_text;
use super::golang::field_text;
use super::kotlin::{kt_children, kt_first, kt_nav_name, kt_rebinds, kt_type_path, kt_upper};
use super::kotlin_calls::KtNames;
use crate::fasthash::{HashMap, HashSet};

/// The most calls of one chain that are followed, as `java_chain`.
const DEPTH: u32 = 16;

struct Method {
    decl: u32,
    companion: bool,
    /// The return type as written, `None` when none is or it is not a plain name.
    ret: Option<String>,
}

struct Type {
    span: (u32, u32),
    /// The span of the type around.
    around: Option<(u32, u32)>,
    object: bool,
    bases: Vec<String>,
    methods: HashMap<String, Vec<Method>>,
}

/// The most types that a lookup visits, as the resolver bounds an `inherits` chain.
const TYPES: usize = 64;

/// What `this` and a bare name mean at a call.
#[derive(Clone, Copy, Default)]
struct Here {
    /// The type around; none in an anonymous object or an extension function.
    own: Option<usize>,
    /// No companion object and no scope function takes `this` from the type.
    this: bool,
}

/// The type parameters around a node: one set for each declaration that has some, so that the
/// nodes below share it.
#[derive(Default)]
struct Generics {
    names: HashSet<String>,
    around: Option<Rc<Generics>>,
}

impl Generics {
    fn has(&self, name: &str) -> bool {
        std::iter::successors(Some(self), |g| g.around.as_deref()).any(|g| g.names.contains(name))
    }
}

/// The types of one file.
#[derive(Default)]
pub(crate) struct KtChains {
    types: Vec<Type>,
    by_name: HashMap<String, Vec<usize>>,
    aliases: HashMap<String, String>,
    /// Each call by its bytes: `Node::parent` walks down from the root (#371).
    here: HashMap<(u32, u32), Here>,
}

/// What the call site sees.
pub(super) struct Site<'a, 't> {
    pub(super) names: &'a KtNames,
    /// The declared type of a property of the types around.
    pub(super) property: &'a dyn Fn(&str) -> Option<String>,
    pub(super) call: Node<'t>,
}

/// The plain name of a written type: `T` and `T?`, not `a.T` or a function type.
fn plain(mut t: Node<'_>, src: &[u8]) -> Option<String> {
    if t.kind() == "nullable_type" {
        t = t.named_child(0)?;
    }
    // `kt_type_path` drops a package, so a `.` is looked for in what is written.
    let simple = t.kind() == "user_type" && !kt_children(t).iter().any(|c| c.kind() == ".");
    simple.then(|| kt_type_path(t, src))
}

/// The names of the type parameters of `n`.
fn type_params(n: Node<'_>, src: &[u8]) -> Vec<String> {
    let list = kt_first(n, "type_parameters")
        .into_iter()
        .flat_map(kt_children);
    list.filter_map(|p| kt_first(p, "identifier"))
        .map(|p| node_text(p, src).into_owned())
        .collect()
}

fn method(m: Node<'_>, companion: bool, generic: &Generics, src: &[u8]) -> Method {
    let kids = kt_children(m);
    let colon = kids.iter().position(|c| c.kind() == ":");
    let ret = colon
        .and_then(|i| kids[i + 1..].iter().find(|c| c.is_named()))
        .and_then(|t| plain(*t, src))
        .filter(|t| !generic.has(t) && !type_params(m, src).contains(t));
    Method {
        decl: m.start_byte(),
        companion,
        ret,
    }
}

impl KtChains {
    pub(super) fn new(root: Node<'_>, src: &[u8]) -> Self {
        let mut out = KtChains::default();
        // A node, the span of the type around it, its type parameters, what `this` means and the
        // byte of the nearest call.
        let start = Here {
            own: None,
            this: true,
        };
        let mut stack = vec![(root, None, Rc::<Generics>::default(), start, None)];
        while let Some((n, around, generic, mut here, mut call)) = stack.pop() {
            let (mut inner, mut params) = (around, generic);
            match n.kind() {
                "call_expression" => {
                    out.here.insert((n.start_byte(), n.end_byte()), here);
                    call = Some(n.start_byte());
                }
                "object_literal" => here = Here::default(),
                "companion_object" => here.this = false,
                // In an extension function `this` and a bare name can be the receiver's.
                "function_declaration" if kt_children(n).iter().any(|c| c.kind() == ".") => {
                    here = Here::default();
                }
                "lambda_literal" => {
                    let head = call.map(|at| &src[at as usize..n.start_byte() as usize]);
                    here.this &= !head.is_some_and(kt_rebinds);
                }
                "class_declaration" | "object_declaration" => {
                    let span = (n.start_byte(), n.end_byte());
                    let names: HashSet<String> = type_params(n, src).into_iter().collect();
                    if !names.is_empty() {
                        let around = Some(params);
                        params = Rc::new(Generics { names, around });
                    }
                    here = Here {
                        own: Some(out.types.len()),
                        this: true,
                    };
                    let mut t = Type {
                        span,
                        around,
                        object: n.kind() == "object_declaration",
                        bases: Vec::new(),
                        methods: HashMap::default(),
                    };
                    let specs = kt_first(n, "delegation_specifiers");
                    for s in specs.into_iter().flat_map(kt_children) {
                        if s.kind() != "delegation_specifier" {
                            continue;
                        }
                        let ty = kt_first(s, "user_type")
                            .or_else(|| kt_first(s.named_child(0)?, "user_type"));
                        // A base that is no plain name is one the file does not have.
                        t.bases
                            .push(ty.and_then(|ty| plain(ty, src)).unwrap_or_default());
                    }
                    let body = kt_first(n, "class_body").or_else(|| kt_first(n, "enum_class_body"));
                    for m in body.into_iter().flat_map(kt_children) {
                        let (members, companion) = match m.kind() {
                            "function_declaration" => (vec![m], false),
                            "companion_object" => {
                                let body = kt_first(m, "class_body");
                                (body.into_iter().flat_map(kt_children).collect(), true)
                            }
                            _ => continue,
                        };
                        for f in members {
                            if f.kind() != "function_declaration" {
                                continue;
                            }
                            // An extension declared in a type is a method of another one.
                            if kt_children(f).iter().any(|c| c.kind() == ".") {
                                continue;
                            }
                            (t.methods.entry(field_text(f, "name", src)).or_default())
                                .push(method(f, companion, &params, src));
                        }
                    }
                    let name = field_text(n, "name", src);
                    out.by_name.entry(name).or_default().push(out.types.len());
                    out.types.push(t);
                    inner = Some(span);
                }
                "type_alias" => {
                    let kids = kt_children(n);
                    let eq = kids.iter().position(|c| c.kind() == "=");
                    let to = eq
                        .and_then(|i| kids[i + 1..].iter().find(|c| c.is_named()))
                        .and_then(|t| plain(*t, src));
                    let name = kt_first(n, "identifier").map(|c| node_text(c, src).into_owned());
                    out.aliases.extend(name.zip(to));
                }
                _ => {}
            }
            stack.extend(
                kt_children(n)
                    .into_iter()
                    .map(|c| (c, inner, params.clone(), here, call)),
            );
        }
        out
    }

    /// The one type that `name` means at the byte `at`: top-level, or nested in a type around.
    fn named(&self, name: &str, at: u32) -> Option<usize> {
        let mut name = name;
        for _ in 0..DEPTH {
            match self.aliases.get(name) {
                Some(to) => name = to,
                None => break,
            }
        }
        match self.by_name.get(name)?.as_slice() {
            [t] => (self.types[*t].around)
                .is_none_or(|(from, to)| from <= at && at < to)
                .then_some(*t),
            _ => None,
        }
    }

    /// The one method `name` of `t`, or of the nearest base that has it. `companion` asks for one
    /// of the companion object only, `Some(false)` for one of an instance only.
    fn lookup(&self, t: usize, name: &str, companion: Option<bool>) -> Option<&Method> {
        let mut level = vec![t];
        let mut visited = 0;
        for _ in 0..DEPTH {
            visited += level.len();
            let hits: Vec<&Method> = level
                .iter()
                .filter_map(|&t| self.types[t].methods.get(name))
                .flatten()
                .filter(|m| companion.is_none_or(|c| m.companion == c))
                .take(2)
                .collect();
            match hits.as_slice() {
                [m] => return Some(m),
                [] => {}
                _ => return None,
            }
            let mut next = Vec::new();
            for &t in &level {
                if self.types[t].bases.len() > TYPES {
                    return None;
                }
                for base in &self.types[t].bases {
                    // A base outside the file can have the method: nothing further out counts.
                    let base = self.named(base, self.types[t].span.0)?;
                    if !next.contains(&base) {
                        next.push(base);
                    }
                }
            }
            if next.is_empty() || visited + next.len() > TYPES {
                return None;
            }
            level = next;
        }
        None
    }

    fn here(&self, call: Node<'_>) -> Here {
        let at = (call.start_byte(), call.end_byte());
        self.here.get(&at).copied().unwrap_or_default()
    }

    /// The type that the call `n` returns.
    fn result(&self, n: Node<'_>, site: &Site<'_, '_>, depth: u32, src: &[u8]) -> Option<usize> {
        if depth >= DEPTH || n.kind() != "call_expression" {
            return None;
        }
        let f = n.child(0)?;
        let m = match f.kind() {
            "identifier" => {
                let name = node_text(f, src);
                if site.names.binds(&name, site.call) || site.names.in_lambda(site.call) {
                    return None;
                }
                self.lookup(self.here(n).own?, &name, None)?
            }
            "navigation_expression" => {
                let name = node_text(kt_nav_name(f)?, src);
                let q = f.named_child(0)?;
                let (t, companion) = match q.kind() {
                    "call_expression" => (self.result(q, site, depth + 1, src)?, Some(false)),
                    "this_expression" => {
                        let here = self.here(n);
                        let own = here
                            .own
                            .filter(|_| here.this && node_text(q, src) == "this");
                        (own?, Some(false))
                    }
                    "identifier" => {
                        let head = node_text(q, src);
                        let typed = match site.names.receiver(&head, site.call) {
                            Some(t) => Some(t.to_string()),
                            None if site.names.binds(&head, site.call) => return None,
                            None => (site.property)(&head),
                        };
                        match typed {
                            Some(t) => (self.named(&t, n.start_byte())?, Some(false)),
                            None if kt_upper(&head) => {
                                let t = self.named(&head, n.start_byte())?;
                                // An object's own members, else the companion's.
                                (t, Some(!self.types[t].object))
                            }
                            None => return None,
                        }
                    }
                    _ => return None,
                };
                self.lookup(t, &name, companion)?
            }
            _ => return None,
        };
        self.named(m.ret.as_deref()?, m.decl)
    }

    /// The byte of the declaration of the method `name` that runs on the result of the call
    /// `recv`.
    pub(super) fn target(
        &self,
        recv: Node<'_>,
        name: &str,
        site: &Site<'_, '_>,
        src: &[u8],
    ) -> Option<u32> {
        let t = self.result(recv, site, 0, src)?;
        Some(self.lookup(t, name, Some(false))?.decl)
    }
}
