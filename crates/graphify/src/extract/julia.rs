//! Port of upstream 0.9.126 `extractors/julia.py` (D-186): modules, structs, abstract types,
//! functions (long, short, operator, `Base.f`, functor), macros, `@enum`, imports (`import`/`using`)
//! and call edges out of a .jl file. Julia has no classes: a function is a node of its own
//! named by its bare name (methods of one generic function share it, whatever module holds
//! them), and its label keeps the qualifier as written (`Base.copy()`).

use std::sync::OnceLock;

use arborist::Node;
use arborist_grammars::julia;

use super::builder::{Builder, line, node_text, parse_root};
use super::extract::{Def, Result};
use crate::model::{Confidence, Edge, Loc, Relation, rel};

/// Go `juliaCallKinds` (`julia.go:237`), named by [`register_kinds`].
static CALL_KINDS: OnceLock<u32> = OnceLock::new();

/// Names this language's kinds in Go's init order and stores its masks (see `kinds`).
pub(super) fn register_kinds() {
    CALL_KINDS.get_or_init(|| julia::language().kind_mask(&["call_expression"]));
}

/// Go `extractJulia`: `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_julia(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, julia::language(), |root| {
        let mut b = Builder::new(rel);
        let mut j = Julia {
            b: &mut b,
            src,
            bodies: Vec::new(),
            import_text: (0, 0, false),
        };
        let file_id = j.b.file_id.clone();
        j.walk(root, &file_id);
        // `julia.py:491-501`: the calls of each definition, after the whole file is walked.
        for (id, n, short) in std::mem::take(&mut j.bodies) {
            if short {
                j.calls(n, &id);
            } else {
                for c in kids(n).into_iter().filter(|c| c.kind() != "signature") {
                    j.calls(c, &id);
                }
            }
        }
        b.res
    })
}

fn kids(n: Node<'_>) -> Vec<Node<'_>> {
    let mut v = Vec::new();
    n.children(&mut v);
    v
}

fn first_of<'t>(n: Node<'t>, kinds: &[&str]) -> Option<Node<'t>> {
    kids(n).into_iter().find(|c| kinds.contains(&c.kind()))
}

struct Julia<'a, 't> {
    b: &'a mut Builder,
    src: &'a [u8],
    /// (definition id, body node, body is a short function's right side).
    bodies: Vec<(String, Node<'t>, bool)>,
    /// Where the text [`Julia::imports`] read last starts and ends, and whether it holds `.:`.
    import_text: (usize, usize, bool),
}

impl<'t> Julia<'_, 't> {
    fn text(&self, n: Node<'_>) -> String {
        node_text(n, self.src).into_owned()
    }

    fn edge(&mut self, from: &str, to: &str, relation: Relation, loc: Loc) {
        self.b.res.edges.push(Edge {
            source: from.into(),
            target: to.into(),
            relation,
            confidence: Confidence::EXTRACTED,
            source_file: self.b.src,
            source_location: loc,
            ..Edge::default()
        });
    }

    /// A definition of `name` inside `scope`: node once per id (`add_node`, `julia.py:34`), a
    /// `defines` edge from `scope` each time, and a [`Def`] for call resolution on first sight.
    fn define(&mut self, scope: &str, id: &str, name: &str, label: &str, loc: Loc) {
        let new = !self.b.seen.contains(id);
        self.b.add_node(id, label, loc);
        // `julia.py:285-441`: every definition edge is `defines`.
        self.edge(scope, id, rel("defines"), loc);
        if new {
            self.b.res.defs.push(Def {
                id: id.into(),
                name: name.into(),
                file: (&self.b.file).into(),
                ..Def::default()
            });
        }
    }

    /// `julia.py:92-105`: a type name, unwrapping a parametric head (`Box{T}`).
    fn type_name(&self, n: Option<Node<'_>>) -> Option<String> {
        let n = n?;
        match n.kind() {
            "identifier" => Some(self.text(n)),
            "parametrized_type_expression" => first_of(n, &["identifier"]).map(|i| self.text(i)),
            _ => None,
        }
    }

    /// `julia.py:107-133`: (name, supertype) of a `type_head`.
    fn type_head_names(&self, head: Node<'_>) -> (Option<String>, Option<String>) {
        if let Some(bin) = first_of(head, &["binary_expression"]) {
            let ops: Vec<_> = kids(bin)
                .into_iter()
                .filter(|c| matches!(c.kind(), "identifier" | "parametrized_type_expression"))
                .collect();
            return match ops.first() {
                Some(&f) => (
                    self.type_name(Some(f)),
                    if ops.len() >= 2 {
                        self.type_name(ops.last().copied())
                    } else {
                        None
                    },
                ),
                None => (None, None),
            };
        }
        let name = first_of(head, &["identifier", "parametrized_type_expression"]);
        (self.type_name(name), None)
    }

    /// `julia.py:135-163`: the type parameters a head declares (`{T}`, `{T<:Number}`).
    fn type_head_params(&self, head: Node<'_>) -> Vec<String> {
        let mut pte = None;
        for c in kids(head) {
            if c.kind() == "parametrized_type_expression" {
                pte = Some(c);
                break;
            }
            if c.kind() == "binary_expression" {
                pte = first_of(c, &["parametrized_type_expression"]);
                break;
            }
        }
        let Some(curly) = pte.and_then(|p| first_of(p, &["curly_expression"])) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for c in kids(curly) {
            match c.kind() {
                "identifier" => out.push(self.text(c)),
                "binary_expression" => {
                    if let Some(i) = first_of(c, &["identifier"]) {
                        out.push(self.text(i));
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// `julia.py:165-173`: the `call_expression` at or under `where`/`::T` wrappers.
    fn unwrap_call(n: Option<Node<'t>>) -> Option<Node<'t>> {
        let mut n = n;
        while let Some(x) = n {
            if !matches!(x.kind(), "where_expression" | "typed_expression") {
                break;
            }
            n = x.child(0);
        }
        n.filter(|x| x.kind() == "call_expression")
    }

    /// `julia.py:175-190`: bare name of a functor receiver (`Box`, `Box{T}`, `Mod.Box`).
    fn functor_type_name(&self, n: Option<Node<'_>>) -> Option<String> {
        let mut n = n;
        while let Some(x) = n {
            match x.kind() {
                "identifier" => return Some(self.text(x)),
                "parametrized_type_expression" => n = x.child(0),
                "field_expression" => n = x.child(x.child_count().checked_sub(1)?),
                _ => return None,
            }
        }
        None
    }

    /// `julia.py:192-224`: (bare name, label) of a method definition's callee: `foo`, `+`,
    /// `Base.show` (label keeps the qualifier), `Base.:+`, and functors `(c::Circle)(x)`.
    fn def_name(&self, call: Option<Node<'_>>) -> Option<(String, String)> {
        let callee = call?.child(0)?;
        match callee.kind() {
            "identifier" | "operator" => {
                let t = self.text(callee);
                Some((t.clone(), t))
            }
            "field_expression" => {
                let mut last = callee.child(callee.child_count().checked_sub(1)?);
                if last.is_some_and(|l| l.kind() == "quote_expression") {
                    last = first_of(last?, &["operator", "identifier"]);
                }
                let last = last.filter(|l| matches!(l.kind(), "identifier" | "operator"))?;
                Some((self.text(last), self.text(callee)))
            }
            "parenthesized_expression" => {
                let typed = first_of(callee, &["typed_expression", "unary_typed_expression"])?;
                let t = typed.child(typed.child_count().checked_sub(1)?);
                let tname = self.functor_type_name(t).filter(|t| !t.is_empty())?;
                Some((format!("{tname}#call"), format!("({tname})")))
            }
            _ => None,
        }
    }

    /// `julia.py:226-236`: (bare name, label) from a `signature` node.
    fn signature_name(&self, sig: Node<'t>) -> Option<(String, String)> {
        for c in kids(sig) {
            if let Some(call) = Self::unwrap_call(Some(c)) {
                return self.def_name(Some(call));
            }
        }
        None
    }

    /// `julia.py:68-90`: the node a type annotation or supertype names: a type of the corpus,
    /// else a leaf stub (`ensure_named_node`).
    fn type_ref(&mut self, from: &str, name: &str, relation: &str, loc: Loc) {
        self.b.ref_(from, name, relation, false, loc);
    }

    fn walk(&mut self, n: Node<'t>, scope: &str) {
        let loc = line(n);
        match n.kind() {
            // `julia.py:277-288`. The file, not the enclosing module, defines it (quirk).
            "module_definition" => {
                if let Some(name) = first_of(n, &["identifier"]) {
                    let name = self.text(name);
                    let id = self.b.id(&[&name]);
                    self.b.def(&id, &name, &name, loc);
                    for c in kids(n) {
                        self.walk(c, &id);
                    }
                }
            }
            // `julia.py:290-320`
            "struct_definition" => {
                let Some(head) = first_of(n, &["type_head"]) else {
                    return;
                };
                let (Some(name), sup) = self.type_head_names(head) else {
                    return;
                };
                let id = self.b.id(&[&name]);
                self.define(scope, &id, &name, &name, loc);
                if let Some(sup) = sup {
                    self.type_ref(&id, &sup, "inherits", loc);
                }
                let params = self.type_head_params(head);
                // The grammar here wraps the fields in a `block`; upstream's does not.
                let fields = kids(n).into_iter().flat_map(|c| {
                    if c.kind() == "block" {
                        kids(c)
                    } else {
                        vec![c]
                    }
                });
                for c in fields.filter(|c| c.kind() == "typed_expression") {
                    let ids: Vec<_> = kids(c)
                        .into_iter()
                        .filter(|x| x.kind() == "identifier")
                        .collect();
                    if ids.len() >= 2 {
                        let t = self.text(ids[ids.len() - 1]);
                        if !params.contains(&t) {
                            self.type_ref(&id, &t, "references", line(c));
                            if let Some(r) = self.b.res.type_refs.last_mut() {
                                r.context = "field".into();
                            }
                        }
                    }
                }
            }
            // `julia.py:321-339`
            "abstract_definition" => {
                if let Some(head) = first_of(n, &["type_head"])
                    && let (Some(name), sup) = self.type_head_names(head)
                {
                    let id = self.b.id(&[&name]);
                    self.define(scope, &id, &name, &name, loc);
                    if let Some(sup) = sup {
                        self.type_ref(&id, &sup, "inherits", loc);
                    }
                }
            }
            // `julia.py:341-354`
            "function_definition" => {
                if let Some(sig) = first_of(n, &["signature"])
                    && let Some((name, label)) = self.signature_name(sig)
                {
                    let id = self.b.id(&[&name]);
                    self.define(scope, &id, &name, &format!("{label}()"), loc);
                    self.bodies.push((id, n, false));
                }
            }
            // `julia.py:359-370`: a macro is `@name`, with no parentheses.
            "macro_definition" => {
                if let Some(sig) = first_of(n, &["signature"])
                    && let Some((name, _)) = self.signature_name(sig)
                {
                    let id = self.b.plain_id(&[&format!("@{name}")]);
                    self.define(scope, &id, &name, &format!("@{name}"), loc);
                    self.bodies.push((id, n, false));
                }
            }
            "macrocall_expression" => {
                let mac = first_of(n, &["macro_identifier"])
                    .and_then(|m| first_of(m, &["identifier"]))
                    .map(|i| self.text(i));
                if mac.as_deref() == Some("enum") {
                    self.enum_def(n, scope);
                    return;
                }
                for c in kids(n) {
                    self.walk(c, scope);
                }
            }
            // `julia.py:432-446`: `f(x) = expr`, and the `where` form.
            "assignment" => {
                let ch = kids(n);
                let lhs = ch.first().copied();
                if let Some((name, label)) = self.def_name(Self::unwrap_call(lhs)) {
                    let id = self.b.id(&[&name]);
                    self.define(scope, &id, &name, &format!("{label}()"), loc);
                    if ch.len() >= 3 {
                        self.bodies.push((id, ch[ch.len() - 1], true));
                    }
                }
            }
            "using_statement" | "import_statement" => self.imports(n, scope),
            _ => {
                for c in kids(n) {
                    self.walk(c, scope);
                }
            }
        }
    }

    /// `julia.py:372-430`: `@enum Name a b c` and its block / valued / typed forms.
    fn enum_def(&mut self, n: Node<'t>, scope: &str) {
        let mut args: Vec<Node<'t>> = Vec::new();
        if let Some(list) = first_of(n, &["macro_argument_list"]) {
            for c in kids(list) {
                match c.kind() {
                    "identifier" | "typed_expression" | "assignment" => args.push(c),
                    // The grammar here wraps the members in a `block`; upstream's does not.
                    "compound_statement" => {
                        for x in kids(c) {
                            let inner = if x.kind() == "block" {
                                kids(x)
                            } else {
                                vec![x]
                            };
                            args.extend(
                                inner
                                    .into_iter()
                                    .filter(|x| matches!(x.kind(), "identifier" | "assignment")),
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
        let ident = |x: Node<'t>| {
            if x.kind() == "identifier" {
                Some(x)
            } else {
                first_of(x, &["identifier"])
            }
        };
        let Some(ty) = args.first().copied().and_then(ident) else {
            return;
        };
        let name = self.text(ty);
        let id = self.b.id(&[&name]);
        self.define(scope, &id, &name, &name, line(n));
        for m in &args[1..] {
            if let Some(m) = ident(*m) {
                let mn = self.text(m);
                self.b.enum_member(&id, &mn, line(m), false, false);
            }
        }
    }

    /// `julia.py:448-484`: one `imports` edge per module named, from the enclosing module (the
    /// file at top level), to a node labelled by the module name.
    fn imports(&mut self, n: Node<'t>, scope: &str) {
        let loc = line(n);
        // A quoted operator (`Base.:+`, `Base.:(==)`) parses as one `scoped_identifier` upstream,
        // but this grammar leaves it as ERROR nodes whose shape depends on what follows, so a
        // statement with `.:` is read from its text (see `import_len`). That text is read once: a
        // second statement in it has no names of its own. An ERROR can hold the word of the next
        // statement (`Base.:+; using A`), which is then a part of `n`, so it is read here too.
        let start = n.start_byte() as usize;
        let (from, to, mut op) = self.import_text;
        if !(from..to).contains(&start) {
            let (mut at, mut loc) = (start, loc);
            op = false;
            let end = loop {
                let end = at + import_len(&self.src[at..]);
                let text = std::str::from_utf8(&self.src[at..end]).unwrap_or_default();
                op |= text.contains(".:");
                if !op {
                    break end;
                }
                for name in op_import_names(text) {
                    self.import_node(scope, &name, loc);
                }
                let next = end + next_statement(&self.src[end..]);
                if next >= n.end_byte() as usize || !starts_import(&self.src[next..]) {
                    break end;
                }
                loc.0 += self.src[at..next].iter().filter(|&&b| b == b'\n').count() as u32;
                at = next;
            };
            self.import_text = (start, end, op);
        }
        if op {
            return;
        }
        // The grammar here has no `scoped_identifier`: `Base.Threads` is an `import_path` like
        // the relative `..Sibling` is. Upstream names the first by its text; a relative path
        // wraps a `scoped_identifier` when dotted (`..A.B`), which has no name, so only the
        // single-segment `..Sibling` is named, by its identifier.
        let mod_name = |s: &Self, x: Node<'_>| match x.kind() {
            "import_path" if s.text(x).starts_with('.') => {
                let ids: Vec<_> = kids(x)
                    .into_iter()
                    .filter(|c| c.kind() == "identifier")
                    .collect();
                if ids.len() == 1 {
                    Some(s.text(ids[0]))
                } else {
                    None
                }
            }
            "import_path" | "identifier" | "scoped_identifier" => Some(s.text(x)),
            _ => None,
        };
        const PATH: [&str; 3] = ["identifier", "scoped_identifier", "import_path"];
        for c in kids(n) {
            let name = if PATH.contains(&c.kind()) {
                mod_name(self, c)
            } else if c.kind() == "selected_import" {
                let from = first_of(c, &PATH).and_then(|p| mod_name(self, p));
                if from.as_deref() == Some("Base") {
                    let names = kids(c).into_iter().skip(1);
                    for x in names.filter(|x| x.kind() == "identifier") {
                        let x = self.text(x).to_string();
                        self.b.res.jl_base.push(x);
                    }
                }
                from
            } else {
                None
            };
            if let Some(name) = name.filter(|m| !m.is_empty()) {
                self.import_node(scope, &name, loc);
            }
        }
    }

    fn import_node(&mut self, scope: &str, name: &str, loc: Loc) {
        if let Some(x) = name.strip_prefix("Base.") {
            self.b.res.jl_base.push(x.to_string());
        }
        // Upstream's id is `make_id(name)`, which a same-named definition (`using Foo` and
        // `foo`) or the import of another file would share; here it is the file's.
        let id = self.b.plain_id(&["import", name]);
        self.b.add_node(&id, name, loc);
        self.edge(scope, &id, Relation::IMPORTS, loc);
    }

    /// A receiver, broadcast or pipe call: upstream targets `make_id(stem, name)`, so it only
    /// ever resolves to a definition of this file, never across the corpus.
    fn same_file_call(&mut self, caller: &str, name: &str, loc: Loc) {
        let target = self.b.plain_id(&[name]);
        let dup = self
            .b
            .res
            .edges
            .iter()
            .any(|e| e.source == caller && e.target == target && e.relation == Relation::CALLS);
        if self.b.seen.contains(&target) && !dup {
            self.edge(caller, &target, Relation::CALLS, loc);
        }
    }

    /// `julia.py:238-272`: the calls under `n`, none inside a nested function definition.
    fn calls(&mut self, n: Node<'t>, caller: &str) {
        if matches!(
            n.kind(),
            "function_definition" | "short_function_definition"
        ) {
            return;
        }
        let ch = kids(n);
        let loc = line(n);
        match n.kind() {
            "call_expression" if !ch.is_empty() => {
                let callee = ch[0];
                match callee.kind() {
                    "identifier" => {
                        let name = self.text(callee);
                        self.b.call(caller, &name, loc);
                    }
                    "field_expression" if callee.child_count() >= 3 => {
                        let last = callee.child(callee.child_count() - 1).unwrap_or(callee);
                        let name = self.text(last);
                        self.same_file_call(caller, &name, loc);
                    }
                    _ => {}
                }
            }
            "broadcast_call_expression" if !ch.is_empty() && ch[0].kind() == "identifier" => {
                let name = self.text(ch[0]);
                self.same_file_call(caller, &name, loc);
            }
            "binary_expression"
                if ch.len() == 3
                    && matches!(self.text(ch[1]).as_str(), "|>" | ".|>")
                    && ch[2].kind() == "identifier" =>
            {
                let name = self.text(ch[2]);
                self.same_file_call(caller, &name, loc);
            }
            _ => {}
        }
        for c in ch {
            self.calls(c, caller);
        }
    }
}

#[cfg(test)]
#[path = "tests/julia.rs"]
mod julia_tests;

/// `src` starts with the word `import` or `using`.
fn starts_import(src: &[u8]) -> bool {
    let rest = (src.strip_prefix(b"import")).or_else(|| src.strip_prefix(b"using"));
    rest.is_some_and(|r| !r.first().is_some_and(|&b| is_ident(b)))
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'!' || b >= 0x80
}

/// The length of the import statement `src` starts with: to a `;` outside parentheses, a comment,
/// the end of the line or the next statement of its kind (`if a import B else using C end`).
fn import_len(src: &[u8]) -> usize {
    let mut depth = 0i32;
    let end = (1..src.len()).find(|&i| {
        let b = src[i];
        depth += i32::from(b == b'(') - i32::from(b == b')');
        matches!(b, b'\n' | b'#')
            || (b == b';' && depth <= 0)
            || (matches!(b, b'i' | b'u')
                && !is_ident(src[i - 1])
                && !matches!(src[i - 1], b'.' | b':' | b'@')
                && starts_import(&src[i..]))
    });
    end.unwrap_or(src.len())
}

/// The length of the space, `;` and comments `src` starts with.
fn next_statement(src: &[u8]) -> usize {
    let mut comment = false;
    let end = src.iter().position(|&b| {
        comment = b == b'#' || (comment && b != b'\n');
        !(comment || b == b';' || b.is_ascii_whitespace())
    });
    end.unwrap_or(src.len())
}

/// The module names of a `using`/`import` line holding a quoted operator, as upstream's
/// `scoped_identifier` items give them (`julia.py:448-484`): each comma item `Mod.Path` or
/// `Mod.Path.:op` / `Mod.Path.:(op)` is named by its text; a relative item (`..Rel`) is named by
/// its single identifier, and by nothing when dotted further or quoting an operator; a
/// `Mod: a, b` selection names only `Mod`.
fn op_import_names(line: &str) -> Vec<String> {
    let body = gostd::strings::trim_space(line);
    let body = ["import", "using"]
        .iter()
        .find_map(|k| body.strip_prefix(k))
        .unwrap_or(body);
    let body = body.split('#').next().unwrap_or_default();
    // Split on top-level commas; a `:` not after `.` starts a selection list.
    let (mut items, mut cur, mut depth, mut prev) = (Vec::new(), String::new(), 0i32, ' ');
    for ch in body.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                items.push(std::mem::take(&mut cur));
                prev = ch;
                continue;
            }
            ':' if depth == 0 && prev != '.' => {
                items.push(std::mem::take(&mut cur));
                return named(items.into_iter().take(1));
            }
            _ => {}
        }
        cur.push(ch);
        prev = ch;
    }
    items.push(cur);
    named(items.into_iter())
}

fn named(items: impl Iterator<Item = String>) -> Vec<String> {
    items
        .filter_map(|it| {
            let it = gostd::strings::trim_space(&it);
            // `A as B` makes none (D-186); another word (`else`, `end`) is not of the statement.
            let from = it.rfind(')').unwrap_or(0);
            let space = it[from..].find(gostd::unicode::is_space);
            let (it, rest) = it.split_at(space.map_or(it.len(), |i| from + i));
            if it.is_empty() || gostd::strings::trim_space(rest).starts_with("as ") {
                return None;
            }
            if it.starts_with('.') {
                let rest = it.trim_start_matches('.');
                return (!rest.contains('.') && !rest.contains(':') && !rest.is_empty())
                    .then(|| rest.to_string());
            }
            Some(it.to_string())
        })
        .collect()
}
