//! What a Kotlin call site says (#864): the names a function binds, which hide a member of the
//! name, and the arguments of a call, which pick the overload it means (D-564).
//!
//! `Node::parent` descends from the root, so nothing here asks it of each call or function.

use std::collections::{HashMap, HashSet};

use arborist::Node;

use super::builder::node_text;
use super::extract::Result;
use super::kotlin::{KT_BUILTIN, kt_children, kt_first, kt_receiver_type};

/// What a type as written says, without `?` and parentheses.
#[derive(Clone)]
enum KtType {
    /// The dotted name of a type, without type arguments.
    Name(String),
    /// A function type and the names of its input types, `None` for one that has no name.
    Fun(Vec<Option<String>>),
    /// Another one, or a function type with a receiver: `T.(Int) -> Unit` may have it implicit or
    /// as the first argument.
    Other,
}

impl KtType {
    fn of(mut t: Node<'_>, src: &[u8]) -> KtType {
        while matches!(t.kind(), "nullable_type" | "parenthesized_type")
            && let Some(inner) = t.named_child(0)
        {
            t = inner;
        }
        if t.kind() == "user_type" {
            return KtType::Name(path(t, src));
        }
        let kids = kt_children(t);
        let inputs = kids.iter().find(|c| c.kind() == "function_type_parameters");
        let Some(inputs) = inputs.filter(|_| !kids.iter().any(|c| c.kind() == ".")) else {
            return KtType::Other;
        };
        let name = |slot: Node<'_>| {
            let mut t = match slot.kind() {
                "parameter" => after(slot, ":")?,
                _ => slot,
            };
            if t.kind() == "nullable_type" {
                t = t.named_child(0)?;
            }
            (t.kind() == "user_type").then(|| path(t, src))
        };
        let inputs = kt_children(*inputs).into_iter();
        KtType::Fun(inputs.filter(|s| meant(*s)).map(name).collect())
    }
}

/// The top-level types of a file, whether each is a `fun interface`, and its type aliases.
#[derive(Default)]
pub(super) struct KtFile {
    types: HashMap<String, bool>,
    aliases: HashMap<String, KtType>,
}

impl KtFile {
    pub(super) fn new(root: Node<'_>, src: &[u8]) -> KtFile {
        let mut out = KtFile::default();
        for n in kt_children(root) {
            let name = || kt_first(n, "identifier").map(|c| node_text(c, src).into_owned());
            match n.kind() {
                "class_declaration" | "object_declaration" => {
                    let sam = kt_children(n).iter().any(|c| c.kind() == "fun");
                    out.types.extend(name().map(|name| (name, sam)));
                }
                "type_alias" => {
                    let t = after(n, "=").map(|t| KtType::of(t, src));
                    out.aliases.extend(name().zip(t));
                }
                _ => {}
            }
        }
        out
    }

    /// The type that `name` stands for behind the aliases of the file: `None` when they do not end.
    fn behind(&self, name: &str) -> Option<KtType> {
        let mut t = KtType::Name(name.to_string());
        for _ in 0..16 {
            match &t {
                KtType::Name(n) if self.aliases.contains_key(n) => t = self.aliases[n].clone(),
                _ => return Some(t),
            }
        }
        None
    }
}

/// What a name stands for in a part of a function.
enum Bound {
    /// A parameter or local: its type, [`kt_receiver_type`] of that, and whether it is a literal.
    Var(Option<KtType>, String, bool),
    /// A local function.
    Fun,
    /// A method that a type written in the function declares.
    Member,
}

/// A binding and the bytes of the file it holds for.
struct Bind {
    from: u32,
    to: u32,
    what: Bound,
}

/// The names that a function, and the functions and types written in it, bind.
#[derive(Default)]
pub(super) struct KtNames {
    binds: HashMap<String, Vec<Bind>>,
    /// The type parameters.
    generic: HashSet<String>,
    /// The bytes of the outermost lambdas, in order.
    lambdas: Vec<(u32, u32)>,
}

/// Whether `n` is no token and no comment.
fn meant(n: Node<'_>) -> bool {
    n.is_named() && !n.kind().ends_with("comment")
}

/// The type or expression after the token `sep` of `n`.
fn after<'t>(n: Node<'t>, sep: &str) -> Option<Node<'t>> {
    let mut kids = kt_children(n).into_iter();
    kids.find(|c| c.kind() == sep)?;
    kids.find(|c| meant(*c))
}

impl KtNames {
    pub(super) fn new<'t>(fun: Node<'t>, src: &[u8]) -> Self {
        let mut out = KtNames::default();
        // A node, what is around it, the place its names hold from and its property.
        let mut stack = vec![(fun, fun, None, None)];
        while let Some((n, scope, from, property)) = stack.pop() {
            let mut bind = |name: Option<Node<'t>>, from, to, what| {
                if let Some(name) = name {
                    let name = node_text(name, src).into_owned();
                    let all: &mut Vec<_> = out.binds.entry(name).or_default();
                    all.push(Bind { from, to, what });
                }
            };
            let var = |t: Option<Node<'_>>, literal| {
                let ty = t.map(|t| KtType::of(t, src));
                Bound::Var(ty, kt_receiver_type(t, src), literal)
            };
            let in_type = matches!(scope.kind(), "class_body" | "enum_class_body");
            // What is around the children, and for the names that `n` declares.
            let (mut around, mut at, mut prop) = (n, None, None);
            match n.kind() {
                "property_declaration" | "when_subject" => {
                    // A property of a type is seen in all of it.
                    let from = if in_type {
                        scope.start_byte()
                    } else {
                        n.end_byte()
                    };
                    (around, at, prop) = (scope, Some(from), Some(n));
                }
                "multi_variable_declaration" => (around, at) = (scope, from),
                "lambda_parameters" | "function_value_parameters" => around = scope,
                "variable_declaration" | "parameter" => {
                    let init = property.and_then(|p| after(p, "="));
                    let literal = init.is_some_and(|i| kt_literal(i, src).is_some());
                    let from = from.unwrap_or(n.end_byte());
                    let what = var(after(n, ":"), literal);
                    bind(kt_first(n, "identifier"), from, scope.end_byte(), what);
                }
                "catch_block" => {
                    let what = var(after(n, ":"), false);
                    let name = kt_first(n, "identifier");
                    bind(name, n.start_byte(), n.end_byte(), what);
                }
                "type_parameter" => {
                    let name = kt_first(n, "identifier").map(|c| node_text(c, src).into_owned());
                    out.generic.extend(name);
                }
                "lambda_literal" => out.lambdas.push((n.start_byte(), n.end_byte())),
                "function_declaration" if n != fun => {
                    let name = n.child_by_field_name("name");
                    if in_type {
                        bind(name, scope.start_byte(), scope.end_byte(), Bound::Member);
                    } else {
                        bind(name, n.start_byte(), scope.end_byte(), Bound::Fun);
                    }
                }
                _ => {}
            }
            // The parameters of a function type are no names.
            for c in kt_children(n) {
                if c.kind() != "function_type" {
                    let name = c.kind().ends_with("variable_declaration");
                    stack.push((c, around, at.filter(|_| name), prop.filter(|_| name)));
                }
            }
        }
        out.lambdas.sort();
        let mut end = 0;
        out.lambdas.retain(|l| {
            let outermost = l.0 >= end;
            end = end.max(l.1);
            outermost
        });
        out
    }

    /// Whether `c` is in a lambda, which can have a receiver of its own.
    pub(super) fn in_lambda(&self, c: Node<'_>) -> bool {
        let i = self.lambdas.partition_point(|l| l.1 <= c.start_byte());
        self.lambdas.get(i).is_some_and(|l| l.0 <= c.start_byte())
    }

    /// The innermost binding of `name` that `ok` holds for at the byte `at`.
    // ponytail: a scan of the bindings of one name; sort them if a generated file has thousands
    fn at(&self, name: &str, at: u32, ok: impl Fn(&Bound) -> bool) -> Option<&Bind> {
        (self.binds.get(name)?.iter())
            .filter(|b| b.from <= at && at < b.to && ok(&b.what))
            .max_by_key(|b| b.from)
    }

    /// Whether something that the function writes binds `name` at `c`.
    pub(super) fn binds(&self, name: &str, c: Node<'_>) -> bool {
        self.at(name, c.start_byte(), |_| true).is_some()
    }

    /// The type and receiver type of the parameter or local `name` at `c`.
    fn var(&self, name: &str, c: Node<'_>) -> Option<(Option<&KtType>, &str)> {
        let var = |b: &Bound| matches!(b, Bound::Var(..));
        match &self.at(name, c.start_byte(), var)?.what {
            Bound::Var(t, recv, _) => Some((t.as_ref(), recv)),
            _ => None,
        }
    }

    /// The type a call on the parameter or local `name` at `c` binds as, "" for none.
    pub(super) fn receiver(&self, name: &str, c: Node<'_>) -> Option<&str> {
        self.var(name, c).map(|(_, recv)| recv)
    }

    /// Whether the bare call `c` of `name` in `fun` calls, or may call, a value or function that a
    /// function binds, or a method of a type written in `fun`, and so no declaration of the name.
    /// `outer` holds the type parameters around `fun`.
    pub(super) fn hides(
        &self,
        name: &str,
        (c, lambdas): (Node<'_>, usize),
        fun: Node<'_>,
        file: &KtFile,
        outer: &HashSet<String>,
        src: &[u8],
    ) -> bool {
        let Some(b) = self.at(name, c.start_byte(), |_| true) else {
            return false;
        };
        let t = match &b.what {
            Bound::Fun => return true,
            Bound::Member => return fun.start_byte() < b.from || b.to < fun.end_byte(),
            Bound::Var(None, _, literal) => return !literal,
            Bound::Var(Some(KtType::Name(n)), ..) => file.behind(n),
            Bound::Var(Some(t), ..) => Some(t.clone()),
        };
        match t {
            // Another type can be an alias of a function type, or have an `invoke`.
            Some(KtType::Name(n)) => !KT_BUILTIN.contains(n.as_str()),
            Some(KtType::Fun(inputs)) => {
                // The name of an input type, when the file tells it.
                let plain = |name: &str| {
                    if self.generic.contains(name) || outer.contains(name) {
                        return None;
                    }
                    match file.behind(name)? {
                        KtType::Name(n) => Some(n.strip_prefix("kotlin.").unwrap_or(&n).into()),
                        _ => None,
                    }
                };
                self.accepts(&inputs, (c, lambdas), &file.types, plain, src)
            }
            Some(KtType::Other) | None => true,
        }
    }

    /// Upstream `_kotlin_callback_inputs`: whether a function of `inputs` can take the arguments of
    /// `c`. What the file does not tell is a yes: no edge then.
    fn accepts(
        &self,
        inputs: &[Option<String>],
        (c, lambdas): (Node<'_>, usize),
        types: &HashMap<String, bool>,
        plain: impl Fn(&str) -> Option<String>,
        src: &[u8],
    ) -> bool {
        let (args, lambdas) = call_args(c, lambdas, src);
        if args.len() + lambdas != inputs.len() {
            return false;
        }
        inputs.iter().enumerate().all(|(i, want)| {
            let arg = args.get(i);
            // A function value has no named arguments and no `vararg`.
            if arg.is_some_and(|(name, value)| !name.is_empty() || value.is_none()) {
                return false;
            }
            let Some(want) = want.as_deref().and_then(&plain) else {
                return true;
            };
            if !LITERALS.contains(&want.as_str()) && !types.contains_key(&want) {
                return true;
            }
            let value = arg.and_then(|a| a.1).map(unwrapped);
            let Some(value) = value.filter(|v| v.kind() != "lambda_literal") else {
                // A `fun interface` takes a lambda.
                return types.get(&want) == Some(&true);
            };
            if let Some((t, _)) = kt_literal(value, src) {
                return fits(t, &want);
            }
            let is = match self.var(&node_text(value, src), c) {
                Some((Some(KtType::Name(n)), _)) => plain(n),
                _ => None,
            };
            is.is_none_or(|is| is == want || !LITERALS.contains(&is.as_str()))
        })
    }
}

/// The dotted name of a `user_type`, without type arguments.
fn path(t: Node<'_>, src: &[u8]) -> String {
    let names = kt_children(t).into_iter();
    let names = names.filter(|c| c.kind() == "identifier");
    names
        .map(|c| node_text(c, src))
        .collect::<Vec<_>>()
        .join(".")
}

/// `n` without its parentheses and labels.
fn unwrapped(mut n: Node<'_>) -> Node<'_> {
    while matches!(
        n.kind(),
        "parenthesized_expression" | "labeled_expression" | "annotated_expression"
    ) && let Some(c) = kt_children(n).into_iter().rfind(|c| meant(*c))
    {
        n = c;
    }
    n
}

/// The types a literal can have.
const LITERALS: [&str; 9] = [
    "Int", "Long", "Short", "Byte", "Double", "Float", "String", "Char", "Boolean",
];

/// Whether a literal of the type `lit` can be a `want`, one of [`LITERALS`].
fn fits(lit: &str, want: &str) -> bool {
    lit == want || lit == "Int" && matches!(want, "Long" | "Short" | "Byte")
}

/// The type of the literal `n`, and the value of an `Int`.
fn kt_literal(n: Node<'_>, src: &[u8]) -> Option<(&'static str, Option<i128>)> {
    let text = node_text(n, src);
    match n.kind() {
        "string_literal" | "multiline_string_literal" => Some(("String", None)),
        "character_literal" => Some(("Char", None)),
        "boolean_literal" => Some(("Boolean", None)),
        "identifier" if matches!(&*text, "true" | "false") => Some(("Boolean", None)),
        "float_literal" if text.ends_with(['f', 'F']) => Some(("Float", None)),
        "float_literal" => Some(("Double", None)),
        "number_literal" => {
            let digits = text.replace('_', "").to_ascii_lowercase();
            if digits.trim_end_matches('l').ends_with('u') {
                return None;
            }
            let value = if let Some(hex) = digits.strip_prefix("0x") {
                i128::from_str_radix(hex, 16)
            } else if let Some(bits) = digits.strip_prefix("0b") {
                i128::from_str_radix(bits, 2)
            } else {
                digits.parse()
            };
            // One with an `L`, or past the range of `Int`.
            Some(match value {
                Ok(v) if v <= i128::from(i32::MAX) => ("Int", Some(v)),
                _ => ("Long", None),
            })
        }
        "unary_expression" if matches!(n.child(0)?.kind(), "-" | "+") => {
            let number = n
                .child_by_field_name("argument")
                .or_else(|| n.named_child(0))?;
            let minus = n.child(0)?.kind() == "-";
            match kt_literal(number, src)? {
                ("Int", Some(v)) => Some(("Int", Some(if minus { -v } else { v }))),
                (t @ ("Long" | "Float" | "Double"), v) => Some((t, v)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The call that `n` adds a trailing lambda to (`f(1)` of `f(1) { }`).
pub(super) fn lambda_call<'t>(n: Node<'t>) -> Option<Node<'t>> {
    let call = n.child(0).filter(|c| c.kind() == "call_expression")?;
    let lambda = n.child(1).is_some_and(|c| c.kind() == "annotated_lambda");
    (lambda && n.child_count() == 2).then_some(call)
}

/// The arguments in the parentheses of the call `c`, each its name or "" and its value (`None` for
/// a spread), and the number of trailing lambdas, `lambdas` of them added around it.
fn call_args<'t>(
    c: Node<'t>,
    mut lambdas: usize,
    src: &[u8],
) -> (Vec<(String, Option<Node<'t>>)>, usize) {
    let mut args = Vec::new();
    for k in kt_children(c) {
        match k.kind() {
            "annotated_lambda" => lambdas += 1,
            "value_arguments" => {
                for a in kt_children(k) {
                    if a.kind() != "value_argument" {
                        continue;
                    }
                    let kids = kt_children(a);
                    let spread = |x: &Node<'_>| matches!(x.kind(), "*" | "spread_expression");
                    args.push(if kids.iter().any(spread) {
                        (String::new(), None)
                    } else if let [name, eq, value, ..] = kids[..]
                        && eq.kind() == "="
                    {
                        (node_text(name, src).into_owned(), Some(value))
                    } else {
                        let value = kids.iter().find(|x| x.is_named()).copied();
                        (String::new(), value.or(Some(a)))
                    });
                }
            }
            _ => {}
        }
    }
    (args, lambdas)
}

/// The arguments of a call.
pub(crate) struct KtCall {
    /// Only the functions of a companion are in scope.
    pub(super) companion: bool,
    /// The call is in a lambda.
    in_lambda: bool,
    lambdas: usize,
    /// The name or "", the type of a literal, `*` for a spread, or "", and the value of an `Int`.
    args: Vec<(String, String, Option<i128>)>,
}

impl KtCall {
    pub(super) fn in_lambda(&self) -> bool {
        self.in_lambda
    }
}

/// The line of `Result::java_ovl` for the call `c`, number `i`: `c`, the number, `c` when only
/// functions of a companion are in scope and `l` when in a lambda, the trailing lambdas, then `name:type` of each argument,
/// `Int=5` for a known value.
pub(super) fn call_line(
    i: usize,
    (c, lambdas): (Node<'_>, usize),
    (companion, in_lambda): (bool, bool),
    src: &[u8],
) -> String {
    let (args, lambdas) = call_args(c, lambdas, src);
    let companion = if companion { "c" } else { "" };
    let in_lambda = if in_lambda { "l" } else { "" };
    let mut s = format!("c\t{i}\t{companion}{in_lambda}\t{lambdas}");
    for (name, value) in args {
        s += &format!("\t{name}:");
        match value.map(|v| kt_literal(v, src)) {
            None => s.push('*'),
            Some(Some((t, Some(v)))) => s += &format!("{t}={v}"),
            Some(Some((t, None))) => s += t,
            Some(None) => {}
        }
    }
    s
}

/// The calls of one file by number.
pub(crate) fn kt_file_calls(r: &Result) -> HashMap<usize, KtCall> {
    let lines = r.java_ovl.iter().filter_map(|s| s.strip_prefix("c\t"));
    let parse = |s: &str| {
        let mut p = s.split('\t');
        let i = p.next()?.parse().ok()?;
        let flags = p.next()?;
        let lambdas = p.next()?.parse().ok()?;
        let args = p.filter_map(|a| {
            let (name, t) = a.rsplit_once(':')?;
            let (t, v) = t.split_once('=').unwrap_or((t, ""));
            Some((name.to_string(), t.to_string(), v.parse().ok()))
        });
        let args = args.collect();
        Some((
            i,
            KtCall {
                companion: flags.contains('c'),
                in_lambda: flags.contains('l'),
                lambdas,
                args,
            },
        ))
    };
    lines.filter_map(parse).collect()
}

/// The parameters of a Kotlin method.
#[derive(Default)]
pub(crate) struct KtSig {
    companion: bool,
    /// An `override`: it repeats no default of its base.
    overrides: bool,
    /// The type parameters of the method and its type, sorted.
    generic: Vec<String>,
    /// The type an extension function extends.
    receiver: String,
    /// `r` for one that a call must give, `o` for one with a default, `v` for a `vararg`; then its
    /// name and type.
    params: Vec<(char, String, String)>,
}

impl KtSig {
    pub(super) fn of(m: Node<'_>, companion: bool, generic: HashSet<String>, src: &[u8]) -> KtSig {
        let text = |n: Option<Node<'_>>| {
            let text = n
                .map(|n| node_text(n, src).into_owned())
                .unwrap_or_default();
            gostd::strings::fields(&text).concat()
        };
        let mut sig = KtSig {
            companion,
            overrides: kt_first(m, "modifiers").is_some_and(|l| {
                kt_children(l)
                    .iter()
                    .any(|c| node_text(*c, src) == "override")
            }),
            generic: generic.into_iter().collect(),
            ..KtSig::default()
        };
        sig.generic.sort();
        let kids = kt_children(m);
        if let Some(dot) = kids.iter().position(|c| c.kind() == ".") {
            sig.receiver = text(dot.checked_sub(1).map(|i| kids[i]));
        }
        let mut vararg = false;
        for p in kt_first(m, "function_value_parameters")
            .into_iter()
            .flat_map(kt_children)
        {
            match p.kind() {
                "parameter_modifiers" => {
                    vararg = kt_children(p)
                        .iter()
                        .any(|c| node_text(*c, src) == "vararg");
                }
                "parameter" => {
                    let kind = if vararg { 'v' } else { 'r' };
                    let name = text(kt_first(p, "identifier"));
                    sig.params.push((kind, name, text(after(p, ":"))));
                    vararg = false;
                }
                // The default follows the parameter.
                "=" => {
                    if let Some(p) = sig.params.last_mut().filter(|p| p.0 == 'r') {
                        p.0 = 'o';
                    }
                }
                _ => {}
            }
        }
        sig
    }

    /// What tells the overloads of one name apart, as upstream `_kotlin_function_signature`.
    pub(super) fn key(&self) -> String {
        let types: Vec<_> = (self.params.iter())
            .map(|(k, _, t)| {
                if *k == 'v' {
                    format!("vararg {t}")
                } else {
                    t.clone()
                }
            })
            .collect();
        format!(
            "{}{}{}{}",
            if self.companion { "companion " } else { "" },
            self.receiver,
            if self.receiver.is_empty() { "" } else { "." },
            types.join(","),
        )
    }

    /// The parameter count as Java writes it (D-128): `2`, or `2+` with a `vararg`.
    pub(super) fn arity(&self) -> String {
        let more = self.params.iter().any(|p| p.0 == 'v');
        format!("{}{}", self.params.len(), if more { "+" } else { "" })
    }

    /// The line of `Result::java_ovl` for the method `id`.
    pub(super) fn line(&self, id: &str) -> String {
        let mut s = format!("s\t{id}\t");
        s.extend(self.companion.then_some('c'));
        s.extend(self.overrides.then_some('o'));
        for t in &self.generic {
            s += &format!("<{t}");
        }
        s += &format!("\t{}", self.receiver);
        for (kind, name, t) in &self.params {
            s += &format!("\t{kind}{name}:{t}");
        }
        s
    }

    /// The id and signature that `line` wrote.
    pub(super) fn parse(line: &str) -> Option<(&str, KtSig)> {
        let mut p = line.strip_prefix("s\t")?.split('\t');
        let id = p.next()?;
        let mut generic = p.next()?.split('<').map(str::to_string);
        let flags = generic.next()?;
        let receiver = p.next()?.to_string();
        let params = p.filter_map(|p| {
            let (name, t) = p.get(1..)?.split_once(':')?;
            Some((p.chars().next()?, name.to_string(), t.to_string()))
        });
        let sig = KtSig {
            companion: flags.contains('c'),
            overrides: flags.contains('o'),
            generic: generic.collect(),
            receiver,
            params: params.collect(),
        };
        Some((id, sig))
    }

    /// Whether the `override` `m` can implement this method of an interface: the same types, or
    /// with `generic` any type for a type parameter.
    fn implemented_by(&self, m: &KtSig, generic: bool) -> bool {
        let same = |a: &str, b: &str| a == b || generic && self.can_be(a, b);
        self.params.len() == m.params.len()
            && same(&self.receiver, &m.receiver)
            && (self.params.iter().zip(&m.params))
                .all(|(a, b)| (a.0 == 'v') == (b.0 == 'v') && same(&a.2, &b.2))
    }

    /// Whether the type `t` is `other` for some types of its type parameters, by the text before
    /// the first and after the last of them.
    fn can_be(&self, t: &str, other: &str) -> bool {
        let mut span: Option<(usize, usize)> = None;
        let word = |c| gostd::unicode::is_letter(c) || gostd::unicode::is_number(c) || c == '_';
        for w in t.split(|c| !word(c)) {
            if self.generic.iter().any(|g| g == w) {
                let at = w.as_ptr().addr() - t.as_ptr().addr();
                span = Some((span.map_or(at, |s| s.0), at + w.len()));
            }
        }
        span.is_some_and(|(from, to)| {
            other.len() > from + t.len() - to
                && other.starts_with(&t[..from])
                && other.ends_with(&t[to..])
        })
    }

    /// Whether `call` can call it.
    pub(crate) fn fits(&self, call: &KtCall) -> bool {
        self.bind(call, self.overrides).is_some()
    }

    /// Upstream `_kotlin_bind_args`: the parameter that each argument of `call` lands on, or `None`
    /// when it cannot take them. `free` asks for no argument.
    fn bind(&self, call: &KtCall, free: bool) -> Option<Vec<usize>> {
        let n = self.params.len();
        let vararg = self.params.iter().position(|p| p.0 == 'v').unwrap_or(n);
        let mut bound = vec![false; n];
        let mut out = Vec::new();
        let mut pos = 0;
        for (name, t, _) in &call.args {
            let i = if name.is_empty() {
                // A named argument in its own position lets positional ones follow it.
                while pos < vararg && bound[pos] {
                    pos += 1;
                }
                let i = pos;
                pos += usize::from(pos < vararg);
                // Only a `vararg` takes a spread.
                if i >= n || (t == "*" && i != vararg) {
                    return None;
                }
                i
            } else {
                let i = self.params.iter().position(|p| p.1 == *name)?;
                if bound[i] {
                    return None;
                }
                i
            };
            bound[i] = true;
            out.push(i);
        }
        if call.lambdas > 0 {
            let last = n.checked_sub(1)?;
            // A lambda is no `Int` or `String`; another type can be a function type.
            if call.lambdas > 1 || (bound[last] && last != vararg) || self.basic(last).is_some() {
                return None;
            }
            bound[last] = true;
        }
        let missing = |(p, bound): (&(char, String, String), &bool)| p.0 == 'r' && !bound;
        (free || !self.params.iter().zip(&bound).any(missing)).then_some(out)
    }

    /// The type of the parameter `i` when it is one of [`LITERALS`].
    fn basic(&self, i: usize) -> Option<&str> {
        let t = self.params[i].2.trim_end_matches('?');
        let t = t.strip_prefix("kotlin.").unwrap_or(t);
        LITERALS.contains(&t).then_some(t)
    }

    /// Whether the literals of `call` can be, or with `exact` are, of the types of the parameters.
    fn takes_literals(&self, call: &KtCall, exact: bool) -> bool {
        let slots = self.bind(call, false).unwrap_or_default();
        (slots.iter().zip(&call.args)).all(|(&i, (_, lit, value))| {
            let Some(want) = self.basic(i).filter(|_| LITERALS.contains(&lit.as_str())) else {
                return true;
            };
            let bits = match want {
                "Byte" => 7,
                "Short" => 15,
                "Int" => 31,
                _ => 63,
            };
            (if exact { lit == want } else { fits(lit, want) })
                && value.is_none_or(|v| (-(1i128 << bits)..1i128 << bits).contains(&v))
        })
    }
}

/// D-564: the overload of `group`, in order of declaration, that `call` means, and whether only that
/// one can be meant; `None` when it can call none.
pub(crate) fn kt_pick<'a>(group: &[(&'a str, &KtSig)], call: &KtCall) -> Option<(&'a str, bool)> {
    // The functions of the class come before those of its companion, which are the only ones in
    // scope inside it.
    let (near, far): (Vec<_>, Vec<_>) = group
        .iter()
        .partition(|(_, s)| s.companion == call.companion);
    let far = if call.companion && !near.is_empty() {
        Vec::new()
    } else {
        far
    };
    [near, far].into_iter().find_map(|pool| {
        let mut fit = pool;
        fit.retain(|(_, s)| s.bind(call, false).is_some());
        // Each rule holds only when an overload meets it. The last: Kotlin takes the one that
        // needs no default.
        let rules: [&dyn Fn(&KtSig) -> bool; 3] = [
            &|s| s.takes_literals(call, false),
            &|s| s.takes_literals(call, true),
            &|s| s.params.len() == call.args.len() + call.lambdas,
        ];
        for rule in rules {
            if fit.len() > 1 && fit.iter().any(|(_, s)| rule(s)) {
                fit.retain(|(_, s)| rule(s));
            }
        }
        fit.first().map(|(id, _)| (*id, fit.len() == 1))
    })
}

/// D-564: whether the bare `call` is of a method of the overload `group` of the type around it. In
/// a lambda it can be one of the lambda's receiver.
pub(crate) fn kt_own<'a>(group: impl Iterator<Item = &'a KtSig>, call: &KtCall) -> bool {
    let mut group = group.filter(|s| s.companion || !call.companion);
    !call.in_lambda && group.any(|s| s.bind(call, false).is_some())
}

/// D-564: the methods `declared` of an interface and the methods `candidates` of its implementer,
/// all of one name, that implement them. One of each is a pair, as for other languages; of
/// overloads only an `override` is one, of the same signature, else of the one that fits when the
/// interface has type parameters.
pub(super) fn kt_overrides<'a>(
    declared: &'a [String],
    candidates: &'a [String],
    sigs: &HashMap<String, KtSig>,
) -> Vec<(&'a String, &'a String)> {
    if let ([d], [c]) = (declared, candidates) {
        return vec![(d, c)];
    }
    let mut pairs: Vec<(&String, &String)> = Vec::new();
    for generic in [false, true] {
        let mut found = Vec::new();
        for d in declared.iter().filter(|d| pairs.iter().all(|p| p.0 != *d)) {
            let Some(sig) = sigs.get(d).filter(|s| !s.companion) else {
                continue;
            };
            let mut hits = candidates.iter().filter(|c| {
                pairs.iter().all(|p| p.1 != *c)
                    && (sigs.get(*c)).is_some_and(|m| {
                        m.overrides && !m.companion && sig.implemented_by(m, generic)
                    })
            });
            if let (Some(c), None) = (hits.next(), hits.next()) {
                found.push((d, c));
            }
        }
        // Two methods of the interface on one of the implementer: neither is certain.
        let once = |c| found.iter().filter(|p| p.1 == c).count() == 1;
        pairs.extend(found.iter().filter(|p| once(p.1)));
    }
    pairs
}

/// The signatures of the Kotlin methods of `results`.
pub(crate) fn kt_sigs<'a>(results: impl Iterator<Item = &'a Result>) -> HashMap<String, KtSig> {
    results
        .flat_map(|r| &r.java_ovl)
        .filter_map(|s| KtSig::parse(s))
        .map(|(id, sig)| (id.to_string(), sig))
        .collect()
}

/// D-564: the Kotlin types written with `class`.
pub(crate) fn kt_classes<'a>(results: impl Iterator<Item = &'a Result>) -> HashSet<&'a str> {
    results
        .flat_map(|r| &r.java_ovl)
        .filter_map(|s| s.strip_prefix("t\t"))
        .collect()
}
