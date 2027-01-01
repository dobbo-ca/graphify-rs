//! D-195: upstream 0.9.126 `extract_groovy` (`extract.py:3492`): types, their methods and
//! constructors, imports and call edges out of a .groovy/.gradle file, and the Spock fallback
//! (`_extract_spock_fallback`). Upstream parses with tree-sitter-groovy, which arborist has no
//! grammar for, so this reads the Java-shaped surface of the source by scanning: a comment- and
//! string-masked copy, brace matching, and the declaration shapes the grammar accepts. What the
//! grammar's error recovery makes of a malformed or script-style file (a top-level `def`, `void`
//! after a `def`, a closure read as a call) is not reproduced.

use crate::fasthash::{HashMap, HashSet};
use std::cell::RefCell;
use std::sync::LazyLock;

use gostd::regexp::Regexp;
use gostd::strings::trim_space;

use super::builder::{Builder, base_type_name};
use super::extract::{Def, Result};
use super::java::java_builtin;
use super::resolve::MD_BUILTIN_GLOBALS;
use crate::model::{Confidence, Edge, Loc, Relation, line};

/// Upstream `_SPOCK_FEATURE_RE`: a `def "feature"()` that the grammar cannot parse.
static SPOCK_RE: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r#"(?m)^\s*def\s+["']"#));
static CLASS_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"^\s*(?:[\w@]+\s+)*class\s+(\w+)"));
static FEATURE_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r#"^\s*def\s+(?:"([^"]+)"|'([^']+)')\s*\("#));
static PLAIN_RE: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r"^\s*def\s+(\w+)\s*\("));

const MODS: &[&str] = &[
    "public",
    "private",
    "protected",
    "static",
    "final",
    "abstract",
    "synchronized",
    "native",
    "transient",
    "volatile",
    "strictfp",
    "default",
    "sealed",
];

/// Statement words that open a parenthesis without calling anything.
const NOT_CALLS: &[&str] = &[
    "if",
    "while",
    "for",
    "switch",
    "catch",
    "synchronized",
    "return",
    "new",
    "super",
    "this",
    "assert",
    "throw",
    "def",
];

/// `extract_groovy`: the Spock fallback when the file has a `def "feature"()`, else the scan.
pub(crate) fn extract_groovy(rel: &str, src: &[u8]) -> Option<Result> {
    let text = crate::detect::go_lossy(src);
    // Upstream reads the file as text, which drops a UTF-8 byte order mark.
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut b = Builder::new(rel);
    let masked = mask(text.as_bytes());
    let (ends, opens) = brackets(&masked);
    let g = G {
        starts: std::iter::once(0)
            .chain(
                masked
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| **c == b'\n')
                    .map(|(i, _)| i + 1),
            )
            .collect(),
        ends,
        opens,
        m: &masked,
        calls: RefCell::default(),
    };
    if SPOCK_RE.match_string(text) {
        g.imports_only(&mut b);
        spock(&mut b, text);
    } else {
        g.scan(&mut b, 0, masked.len(), None, &mut Pending::default());
        g.resolve_calls(&mut b);
    }
    Some(b.res)
}

/// The text with comments and string contents blanked (newlines and delimiters kept), so a
/// brace or parenthesis in either never counts. As to the grammar, a `"` string ends at the first
/// quote in its `${...}`; the code in the `${...}` of a slashy string stays.
fn mask(s: &[u8]) -> Vec<u8> {
    let mut o = s.to_vec();
    let blank = |o: &mut [u8], a: usize, z: usize| {
        for c in &mut o[a..z] {
            if *c != b'\n' {
                *c = b' ';
            }
        }
    };
    // The end of the string around `i`, with all its `${...}`: no slashy string starts before it.
    let mut inside = 0;
    // The texts of that string when it is a slashy one, the next one last.
    let mut texts: Vec<Text> = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let c = s[i];
        if let Some(t) = texts.pop_if(|t| t.from <= i) {
            i = i.max(t.next);
        } else if let Some(z) = comment_end(s, i) {
            blank(&mut o, i, z);
            i = z;
        } else if c == b'\'' || c == b'"' {
            let triple = s[i..].starts_with(&[c, c, c]);
            let q = if triple { 3 } else { 1 };
            let mut j = i + q;
            while j < s.len() {
                if s[j] == b'\\' {
                    j += 2;
                } else if s[j..].starts_with(&[c].repeat(q)) || (!triple && s[j] == b'\n') {
                    break;
                } else {
                    j += 1;
                }
            }
            let j = j.min(s.len());
            if c == b'"' && i >= inside && find(&s[..j], i + q, b"${").is_some() {
                inside = string_end(s, i, &s[i..i + q]).map_or(s.len(), |(z, _)| z);
            }
            blank(&mut o, i + q, j);
            i = (j + q).min(s.len());
        } else if i >= inside
            && let Some(open) = slashy_open(s, i)
            && slashy_can_start(&o[..i])
        {
            // A slashy or dollar slashy string, which can be on many lines.
            if let Some((z, t)) = string_end(s, i, open) {
                for t in &t {
                    blank(&mut o, t.from, t.to);
                }
                texts = t;
                texts.reverse();
                inside = z;
            } else {
                inside = s.len();
            }
        } else {
            i += 1;
        }
    }
    o
}

/// The end of the comment that starts at `i`.
fn comment_end(s: &[u8], i: usize) -> Option<usize> {
    if s[i..].starts_with(b"//") {
        Some(find(s, i, b"\n").unwrap_or(s.len()))
    } else if s[i..].starts_with(b"/*") {
        Some(find(s, i + 2, b"*/").map_or(s.len(), |p| p + 2))
    } else {
        None
    }
}

/// The `/` or `$/` at `i`.
fn slashy_open(s: &[u8], i: usize) -> Option<&[u8]> {
    let n = if s[i] == b'$' { 2 } else { 1 };
    s.get(i..i + n).filter(|o| o.ends_with(b"/"))
}

/// A part of a slashy string outside its `${...}`, and where to read on after it.
struct Text {
    from: usize,
    to: usize,
    next: usize,
}

/// The index after the string that `open` starts at `i`, past the strings nested in its `${...}`,
/// and the texts of the slashy strings in it. `None` when it has no end.
fn string_end<'a>(s: &'a [u8], i: usize, open: &'a [u8]) -> Option<(usize, Vec<Text>)> {
    let mut texts = Vec::new();
    // What starts each string and block that is open.
    let mut stack = vec![open];
    let (mut from, mut j) = (i, i + open.len());
    while let Some(&top) = stack.last() {
        let rest = s.get(j..).filter(|r| !r.is_empty())?;
        let c = rest[0];
        if top == b"{" {
            let open = match c {
                b'\'' | b'"' if rest.starts_with(&[c, c, c]) => Some(&rest[..3]),
                b'\'' | b'"' | b'{' => Some(&rest[..1]),
                _ => slashy_open(s, j).filter(|_| slashy_can_start(&s[..j])),
            };
            if let Some(z) = comment_end(s, j) {
                j = z;
            } else if let Some(open) = open {
                stack.push(open);
                from = j;
                j += open.len();
            } else {
                j += 1;
                if c == b'}' {
                    stack.pop();
                    from = j;
                }
            }
            continue;
        }
        // In a slashy string only a `/` (or `$`) is escaped.
        let (close, escape): (&[u8], bool) = match top {
            b"/" => (top, rest.starts_with(b"\\/")),
            b"$/" => (b"/$", rest.starts_with(b"$/") || rest.starts_with(b"$$")),
            _ => (top, c == b'\\'),
        };
        let code = c == b'$' && rest.get(1) == Some(&b'{') && top[0] != b'\'';
        let next = if escape {
            j += 2;
            continue;
        } else if code {
            stack.push(&rest[1..2]);
            j
        } else if rest.starts_with(close) {
            stack.pop();
            j + close.len()
        } else if c == b'\n' && matches!(top, b"'" | b"\"") {
            stack.pop();
            j
        } else {
            j += 1;
            continue;
        };
        if top.ends_with(b"/") {
            texts.push(Text { from, to: j, next });
        }
        j = if code { j + 2 } else { next };
    }
    Some((j, texts))
}

/// Whether a `/` or `$/` after `before` starts a string. Groovy's lexer takes it as an operator
/// after an operand.
// ponytail: after a name it is a division, also in `split /,/`, which Groovy does not read either
fn slashy_can_start(before: &[u8]) -> bool {
    let before = before.trim_ascii_end();
    let word = before.iter().rposition(|c| !is_id(*c)).map_or(0, |i| i + 1);
    match before.last() {
        None => true,
        Some(c) if is_id(*c) => matches!(
            &before[word..],
            b"return" | b"in" | b"case" | b"assert" | b"else"
        ),
        Some(c) => {
            b"(,=~:[{!&|?;+-<>".contains(c) && !before.ends_with(b"++") && !before.ends_with(b"--")
        }
    }
}

/// For each bracket `({[<` of the masked text `m` the index after the one that closes it (the end
/// of the text when none does), and the place of each `{`. A kind of bracket counts only itself.
fn brackets(m: &[u8]) -> (Vec<usize>, Vec<usize>) {
    let mut ends = vec![m.len(); m.len()];
    let mut opens = Vec::new();
    let mut stacks: [Vec<usize>; 4] = Default::default();
    for (i, c) in m.iter().enumerate() {
        if let Some(k) = b"({[<".iter().position(|o| o == c) {
            stacks[k].push(i);
            if *c == b'{' {
                opens.push(i);
            }
        } else if let Some(k) = b")}]>".iter().position(|o| o == c)
            && let Some(open) = stacks[k].pop()
        {
            ends[open] = i + 1;
        }
    }
    (ends, opens)
}

fn find(s: &[u8], from: usize, pat: &[u8]) -> Option<usize> {
    s.get(from..)?
        .windows(pat.len())
        .position(|w| w == pat)
        .map(|p| p + from)
}

fn is_id(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80
}

/// What a statement leaves for the next: a field without initializer or semicolon that the
/// grammar merges into a following constructor (its line becomes the constructor's).
#[derive(Default)]
struct Pending {
    bare_field: Option<i64>,
    /// A top-level `def` method (or one with an untyped parameter) is an error to the grammar,
    /// and recovery swallows the declaration after it.
    swallow: bool,
}

/// The enclosing type of a member.
struct Owner {
    id: String,
    name: String,
    iface: bool,
    /// An enum body before its `;`: members are constants.
    consts: bool,
}

struct G<'a> {
    m: &'a [u8],
    starts: Vec<usize>,
    /// See [`brackets`].
    ends: Vec<usize>,
    opens: Vec<usize>,
    /// Each call as `(caller id, callee, location)`, resolved against the file's labels at the end.
    calls: RefCell<Vec<(String, String, Loc)>>,
}

impl G<'_> {
    fn ln(&self, off: usize) -> i64 {
        self.starts.partition_point(|&s| s <= off) as i64
    }

    fn ws(&self, mut i: usize) -> usize {
        while i < self.m.len() && self.m[i].is_ascii_whitespace() {
            i += 1;
        }
        i
    }

    fn id_at(&self, i: usize) -> Option<(usize, usize)> {
        let c = *self.m.get(i)?;
        if !(c.is_ascii_alphabetic() || c == b'_' || c == b'$' || c >= 0x80) {
            return None;
        }
        let mut e = i;
        while e < self.m.len() && is_id(self.m[e]) {
            e += 1;
        }
        Some((i, e))
    }

    fn word(&self, i: usize) -> &str {
        self.id_at(i).map_or("", |(s, e)| {
            std::str::from_utf8(&self.m[s..e]).unwrap_or("")
        })
    }

    fn text(&self, a: usize, z: usize) -> String {
        // An open bracket with no close can give an end before the start.
        let z = z.min(self.m.len());
        crate::detect::go_lossy(&self.m[a.min(z)..z])
    }

    /// The index after the bracket that closes the one at `i`, or the end of the file.
    fn close(&self, i: usize) -> usize {
        self.ends[i]
    }

    /// A dotted name: `a.b.C`.
    fn qualified(&self, i: usize) -> Option<usize> {
        let (_, mut e) = self.id_at(i)?;
        while self.m.get(e) == Some(&b'.') && self.id_at(e + 1).is_some() {
            e = self.id_at(e + 1)?.1;
        }
        Some(e)
    }

    /// A type: a dotted name, type arguments, array brackets.
    fn ty(&self, i: usize) -> Option<usize> {
        let mut e = self.qualified(i)?;
        if self.m.get(e) == Some(&b'<') {
            e = self.close(e);
        }
        while self.m.get(e) == Some(&b'[') && self.m.get(e + 1) == Some(&b']') {
            e += 2;
        }
        Some(e)
    }

    /// The end of a statement that is no declaration: its line, or what a bracket spans.
    fn skip_stmt(&self, mut i: usize, end: usize) -> usize {
        while i < end {
            match self.m[i] {
                b'(' | b'{' | b'[' => i = self.close(i),
                b'\n' | b';' => return i + 1,
                _ => i += 1,
            }
        }
        end
    }

    fn imports_only(&self, b: &mut Builder) {
        self.scan_imports(b, 0, self.m.len());
    }

    fn scan_imports(&self, b: &mut Builder, a: usize, z: usize) {
        for &s in self.starts.iter().filter(|&&s| s >= a && s < z) {
            let i = self.ws(s);
            if self.word(i) == "import" {
                self.import(b, i);
            }
        }
    }

    fn import(&self, b: &mut Builder, i: usize) -> usize {
        let mut j = self.ws(i + 6);
        if self.word(j) == "static" {
            j = self.ws(j + 6);
        }
        let Some(e) = self.qualified(j) else {
            return i + 6;
        };
        let spec = self.text(j, e);
        let loc = line(self.ln(i));
        b.imp(&spec, loc);
        e
    }

    fn scan(&self, b: &mut Builder, a: usize, z: usize, owner: Option<&Owner>, pend: &mut Pending) {
        let mut pos = a;
        let mut owner_consts = owner.is_some_and(|o| o.consts);
        while pos < z {
            let start = self.ws(pos);
            if start >= z {
                break;
            }
            let first = self.ln(start);
            let mut i = start;
            let mut anns: Vec<(String, i64)> = Vec::new();
            let mut mods: Vec<&str> = Vec::new();
            loop {
                if self.m.get(i) == Some(&b'@') && self.word(i + 1) != "interface" {
                    let Some(e) = self.qualified(i + 1) else {
                        break;
                    };
                    anns.push((self.text(i + 1, e), self.ln(i)));
                    i = self.ws(e);
                    if self.m.get(i) == Some(&b'(') {
                        i = self.ws(self.close(i));
                    }
                } else if let Some(&w) = MODS.iter().find(|w| self.word(i) == **w) {
                    mods.push(w);
                    i = self.ws(i + w.len());
                } else {
                    break;
                }
            }
            // Modifiers or annotations can be the last thing in the file.
            if i >= self.m.len() {
                break;
            }
            let kw = self.word(i);
            if owner.is_none() && mods.is_empty() && anns.is_empty() && kw == "import" {
                pos = self.import(b, i);
                continue;
            }
            if owner.is_none() && kw == "package" {
                if let Some(e) = self.qualified(self.ws(i + 7)) {
                    b.res.go_pkg = self.text(self.ws(i + 7), e);
                }
                pos = self.skip_stmt(i, z);
                continue;
            }
            if matches!(kw, "class" | "interface" | "enum") {
                pos = self.type_decl(b, i, z, owner, first, &anns);
                pend.bare_field = None;
                continue;
            }
            if let Some(end) = self.member(b, i, z, owner, first, &mods, pend, &mut owner_consts) {
                pos = end;
                continue;
            }
            pend.bare_field = self.bare_field(i, z).then_some(first);
            pos = self.skip_stmt(i, z);
        }
    }

    /// `[mods] Type name` and nothing else on its line, no `;`: a field the grammar leaves open.
    fn bare_field(&self, i: usize, z: usize) -> bool {
        let Some(e) = self.ty(i) else { return false };
        if self.word(i) == "def" {
            return false;
        }
        let j = self.ws(e);
        let Some((_, ne)) = self.id_at(j) else {
            return false;
        };
        if self.m[e..j].contains(&b'\n') {
            return false;
        }
        let mut k = ne;
        while k < z && matches!(self.m[k], b' ' | b'\t' | b'\r') {
            k += 1;
        }
        k >= z || self.m[k] == b'\n'
    }

    /// A method or constructor at `i` (after its modifiers). `None` when it is neither.
    #[allow(clippy::too_many_arguments)]
    fn member(
        &self,
        b: &mut Builder,
        i: usize,
        z: usize,
        owner: Option<&Owner>,
        first: i64,
        mods: &[&str],
        pend: &mut Pending,
        consts: &mut bool,
    ) -> Option<usize> {
        let mut j = i;
        if self.m[j] == b'<' {
            j = self.ws(self.close(j));
        }
        let (name, name_end, typed, ctor) = match (self.id_at(j), owner) {
            (Some((s, e)), Some(o))
                if self.m.get(self.ws(e)) == Some(&b'(') && self.text(s, e) == o.name =>
            {
                (self.text(s, e), e, false, true)
            }
            _ => {
                let te = self.ty(j)?;
                let ns = self.ws(te);
                let (s, e) = self.id_at(ns)?;
                (self.text(s, e), e, self.word(j) != "def", false)
            }
        };
        let p = self.ws(name_end);
        if self.m.get(p) != Some(&b'(') || NOT_CALLS.contains(&name.as_str()) {
            return None;
        }
        let mut k = self.ws(self.close(p));
        if self.word(k) == "throws" {
            while k < z && self.m[k] != b'{' && self.m[k] != b'\n' {
                k += 1;
            }
            k = self.ws(k);
        }
        let body = (self.m.get(k) == Some(&b'{')).then(|| (k, self.close(k)));
        let bodiless_ok = owner.is_some_and(|o| o.iface) || mods.contains(&"abstract");
        if body.is_none() && !bodiless_ok {
            return None;
        }
        let end = body.map_or(k, |(_, e)| e);
        if owner.is_none() {
            let untyped = split_top(&self.text(p + 1, self.close(p) - 1))
                .iter()
                .any(|a| gostd::strings::fields(a.split('=').next().unwrap_or("")).len() == 1);
            if !typed || untyped || pend.swallow {
                pend.swallow = !typed || untyped;
                return Some(end);
            }
        }
        // A constructor right after a bare field starts at that field.
        let loc = line(if ctor {
            pend.bare_field.unwrap_or(first)
        } else {
            first
        });
        pend.bare_field = None;
        let Some(o) = owner else {
            let id = b.id(&[&name]);
            b.def(&id, &name, &format!("{name}()"), loc);
            self.calls(b, &id, body);
            return Some(end);
        };
        if *consts {
            // An enum body without a `;`: upstream reads the method as one more constant.
            let id = b.child_id(&o.id, &name);
            self.edge_node(b, &o.id, &id, &name, Relation::CASE_OF, loc);
            return Some(end);
        }
        let id = b.child_id(&o.id, &name);
        method_node(b, &o.id, &id, &name, loc);
        b.res.defs.push(Def {
            id: (&id).into(),
            name: name.into(),
            file: (&b.file).into(),
            is_static: mods.contains(&"static"),
            ..Def::default()
        });
        self.calls(b, &id, body);
        Some(end)
    }

    /// A call per `name(` and `.name {` in the body, as upstream's `method_invocation`.
    fn calls(&self, b: &mut Builder, caller: &str, body: Option<(usize, usize)>) {
        let Some((a, z)) = body else { return };
        let mut i = a + 1;
        while i < z {
            let Some((s, e)) = self.id_at(i) else {
                i += 1;
                continue;
            };
            i = e;
            if is_id(self.m[s - 1]) {
                continue;
            }
            let w = std::str::from_utf8(&self.m[s..e]).unwrap_or("");
            let prev = self.m[..s].iter().rev().find(|c| !c.is_ascii_whitespace());
            let dotted = prev == Some(&b'.');
            let call = match self.m.get(self.ws(e)) {
                Some(b'(') => true,
                Some(b'{') => dotted,
                _ => false,
            };
            if !call
                || NOT_CALLS.contains(&w)
                || prev == Some(&b'@')
                || self.prev_word(s) == "new"
                || (!dotted && MD_BUILTIN_GLOBALS.contains(&w))
            {
                continue;
            }
            self.calls
                .borrow_mut()
                .push((caller.to_string(), w.to_string(), line(self.ln(s))));
        }
    }

    /// Upstream's same-file resolution: a callee is the last node of the file whose label (without
    /// `.` and `()`) is its name, one edge per pair; the rest wait for the corpus.
    fn resolve_calls(&self, b: &mut Builder) {
        let cases: HashSet<&str> = b
            .res
            .edges
            .iter()
            .filter(|e| e.relation == Relation::CASE_OF)
            .map(|e| e.target.as_str())
            .collect();
        let by_label: HashMap<String, String> = b
            .res
            .nodes
            .iter()
            .filter(|n| !cases.contains(n.id.as_str()))
            .map(|n| {
                let l = n.label.trim_matches(['(', ')']).trim_start_matches('.');
                (l.to_string(), n.id.to_string())
            })
            .collect();
        let mut pairs = HashSet::default();
        for (caller, callee, loc) in self.calls.take() {
            match by_label.get(&callee) {
                Some(t) => {
                    if pairs.insert((caller.clone(), t.clone())) {
                        edge(b, &caller, t, Relation::CALLS, loc);
                    }
                }
                None => b.call(&caller, &callee, loc),
            }
        }
    }

    /// The word before `s` when `s` follows it with only blanks between, else `""`.
    fn prev_word(&self, s: usize) -> &str {
        let mut e = s;
        while e > 0 && self.m[e - 1].is_ascii_whitespace() {
            e -= 1;
        }
        let mut a = e;
        while a > 0 && is_id(self.m[a - 1]) {
            a -= 1;
        }
        if a == e || e == s {
            return "";
        }
        std::str::from_utf8(&self.m[a..e]).unwrap_or("")
    }

    fn edge_node(
        &self,
        b: &mut Builder,
        from: &str,
        id: &str,
        label: &str,
        rel: Relation,
        loc: Loc,
    ) {
        b.add_node(id, label, loc);
        edge(b, from, id, rel, loc);
    }

    /// A class, interface or enum, its supertypes, annotations and body. Returns its end.
    fn type_decl(
        &self,
        b: &mut Builder,
        i: usize,
        z: usize,
        outer: Option<&Owner>,
        first: i64,
        anns: &[(String, i64)],
    ) -> usize {
        let kind = self.word(i);
        let Some((ns, ne)) = self.id_at(self.ws(i + kind.len())) else {
            return self.skip_stmt(i, z);
        };
        let name = self.text(ns, ne);
        // The name of a type can be the last thing in an unclosed body, past `z`.
        let next = self.opens.partition_point(|&o| o < ne);
        let Some(bs) = self.opens.get(next).copied().filter(|&o| o < z) else {
            return self.skip_stmt(i, z);
        };
        let end = self.close(bs);
        let loc = line(first);
        let id = match outer {
            Some(o) => {
                let id = b.child_id(&o.id, &name);
                self.edge_node(b, &o.id, &id, &name, Relation::CONTAINS, loc);
                id
            }
            None => {
                let id = b.id(&[&name]);
                b.def(&id, &name, &name, loc);
                id
            }
        };
        // A type argument naming the type itself is a self reference, which draws no edge.
        let mut skip = HashSet::from_iter([name.clone()]);
        let mut h = self.ws(ne);
        if self.m.get(h) == Some(&b'<') {
            let e = self.close(h);
            for p in split_top(&self.text(h + 1, e - 1)) {
                skip.insert(base_type_name(
                    gostd::strings::fields(p).first().copied().unwrap_or(""),
                ));
            }
            h = e;
        }
        self.supertypes(b, &id, h, bs, loc, &skip);
        let mut seen = HashSet::default();
        for (a, l) in anns {
            if seen.insert(a.clone()) {
                stub(b, &id, a, "references", "attribute", line(*l));
            }
        }
        let o = Owner {
            id,
            name,
            iface: kind == "interface",
            consts: kind == "enum",
        };
        if o.consts {
            self.enum_body(b, &o, bs + 1, end.saturating_sub(1));
        } else {
            self.scan(
                b,
                bs + 1,
                end.saturating_sub(1),
                Some(&o),
                &mut Pending::default(),
            );
        }
        end
    }

    /// `extends X` / `implements A, B` between `a` and the body at `z`.
    fn supertypes(
        &self,
        b: &mut Builder,
        id: &str,
        a: usize,
        z: usize,
        loc: Loc,
        skip: &HashSet<String>,
    ) {
        let h = self.text(a, z);
        let mut rest = h.as_str();
        let mut at = a;
        while let Some(p) = rest.find(|c: char| gostd::unicode::is_letter(c)) {
            rest = &rest[p..];
            at += p;
            let w: String = rest
                .chars()
                .take_while(|c| gostd::unicode::is_letter(*c) || gostd::unicode::is_number(*c))
                .collect();
            let rel = match w.as_str() {
                "extends" => "inherits",
                "implements" => "implements",
                _ => {
                    rest = &rest[w.len()..];
                    at += w.len();
                    continue;
                }
            };
            let from = at + w.len();
            let to = (from..z)
                .find(|&p| {
                    ["extends", "implements", "permits"]
                        .iter()
                        .any(|k| self.m[p..].starts_with(k.as_bytes()))
                })
                .unwrap_or(z);
            let list = self.text(from, to);
            for t in split_top(&list) {
                self.supertype(b, id, trim_space(t), rel, loc, skip);
            }
            rest = &rest[w.len()..];
            at += w.len();
        }
    }

    fn supertype(
        &self,
        b: &mut Builder,
        id: &str,
        t: &str,
        rel: &str,
        loc: Loc,
        skip: &HashSet<String>,
    ) {
        let name = base_type_name(t);
        if name.is_empty() {
            return;
        }
        if java_builtin().contains(name.as_str()) {
            b.type_ref(id, &name, rel, loc);
        } else {
            stub(b, id, &name, rel, "", loc);
        }
        for arg in type_args(t) {
            self.type_ref(b, id, trim_space(arg), loc, skip, 1);
        }
    }

    /// A reference to a type argument and to the arguments inside it, `depth` levels down.
    fn type_ref(
        &self,
        b: &mut Builder,
        id: &str,
        t: &str,
        loc: Loc,
        skip: &HashSet<String>,
        depth: usize,
    ) {
        let t = trim_space(t.trim_start_matches('?'));
        let t = trim_space(
            t.strip_prefix("extends")
                .or_else(|| t.strip_prefix("super"))
                .unwrap_or(t),
        );
        let name = base_type_name(t);
        if !name.is_empty() && !skip.contains(&name) && !java_builtin().contains(name.as_str()) {
            stub(b, id, &name, "references", "generic_arg", loc);
        }
        // Each level reads the text of all the levels in it.
        if depth == TYPE_ARGS_DEPTH {
            return;
        }
        for arg in type_args(t) {
            self.type_ref(b, id, trim_space(arg), loc, skip, depth + 1);
        }
    }

    /// Constants up to a `;` (or the end of the comma list), then the members of the body.
    fn enum_body(&self, b: &mut Builder, o: &Owner, a: usize, z: usize) {
        let mut i = a;
        let mut semi = None;
        while i < z {
            match self.m[i] {
                b';' => {
                    semi = Some(i);
                    break;
                }
                b'(' | b'{' => i = self.close(i),
                _ => i += 1,
            }
        }
        let stop = semi.unwrap_or(z);
        let mut i = a;
        loop {
            let s = self.ws(i);
            let Some((cs, ce)) = self.id_at(s).filter(|_| s < stop) else {
                break;
            };
            let name = self.text(cs, ce);
            let id = b.child_id(&o.id, &name);
            self.edge_node(b, &o.id, &id, &name, Relation::CASE_OF, line(self.ln(cs)));
            i = self.ws(ce);
            if self.m.get(i) == Some(&b'(') {
                i = self.ws(self.close(i));
            }
            if self.m.get(i) == Some(&b'{') {
                i = self.ws(self.close(i));
            }
            if self.m.get(i) != Some(&b',') {
                break;
            }
            i += 1;
        }
        let body = Owner {
            id: o.id.clone(),
            name: o.name.clone(),
            iface: false,
            consts: semi.is_none(),
        };
        self.scan(
            b,
            semi.map_or(i.min(z), |s| s + 1),
            z,
            Some(&body),
            &mut Pending::default(),
        );
    }
}

/// How many levels of type arguments have references. Real code has a few.
const TYPE_ARGS_DEPTH: usize = 64;

/// The type arguments of the type `t`, none when its first `<` is not before its last `>`.
fn type_args(t: &str) -> Vec<&str> {
    match (t.find('<'), t.rfind('>')) {
        (Some(a), Some(z)) if a < z => split_top(&t[a + 1..z]),
        _ => Vec::new(),
    }
}

/// `a, Map<K, V>, b` split at the commas outside `<>`.
fn split_top(s: &str) -> Vec<&str> {
    let (mut d, mut from, mut out) = (0i32, 0, Vec::new());
    for (i, c) in s.char_indices() {
        match c {
            '<' => d += 1,
            '>' => d -= 1,
            ',' if d == 0 => {
                out.push(&s[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[from..]);
    out
}

/// A method node `.name()` once per id, and its `method` edge: an overload moves the edge to its
/// own line (upstream keeps the last of the duplicate edges).
fn method_node(b: &mut Builder, owner: &str, id: &str, name: &str, loc: Loc) {
    method_edge(b, owner, id, &format!(".{name}()"), loc);
}

fn method_edge(b: &mut Builder, owner: &str, id: &str, label: &str, loc: Loc) {
    if b.seen.contains(id) {
        if let Some(e) = b
            .res
            .edges
            .iter_mut()
            .find(|e| e.relation == Relation::METHOD && e.source == owner && e.target == id)
        {
            e.source_location = loc;
        }
    } else {
        b.add_node(id, label, loc);
        edge(b, owner, id, Relation::METHOD, loc);
    }
}

/// A reference whose stub, as upstream's, has the bare name's id, so an `import` of the same name
/// is that node.
fn stub(b: &mut Builder, from: &str, name: &str, relation: &str, context: &'static str, loc: Loc) {
    let n = b.res.type_refs.len();
    b.ref_(from, name, relation, false, loc);
    if let Some(t) = b.res.type_refs.get_mut(n) {
        t.bare = true;
        t.context = context.into();
    }
}

fn edge(b: &mut Builder, from: &str, to: &str, rel: Relation, loc: Loc) {
    b.res.edges.push(Edge {
        source: from.into(),
        target: to.into(),
        relation: rel,
        confidence: Confidence::EXTRACTED,
        source_file: b.src,
        source_location: loc,
        ..Edge::default()
    });
}

/// Upstream `_extract_spock_fallback`: the classes, `def "feature"()` and `def name()` methods
/// found line by line (comments and strings are not skipped).
fn spock(b: &mut Builder, text: &str) {
    let mut cur: Option<String> = None;
    for (n, l) in text_lines(text).into_iter().enumerate() {
        let loc = line(n as i64 + 1);
        if let Some(c) = CLASS_RE.find_string_submatch(l) {
            let name = c[1].unwrap_or_default();
            let id = b.id(&[name]);
            b.def(&id, name, name, loc);
            cur = Some(id);
            continue;
        }
        let Some(owner) = cur.clone() else { continue };
        if let Some(f) = FEATURE_RE.find_string_submatch(l) {
            let name = f[1].or(f[2]).unwrap_or_default();
            let id = b.child_id(&owner, name);
            method_edge(b, &owner, &id, &format!("\"{name}\""), loc);
        } else if let Some(p) = PLAIN_RE.find_string_submatch(l) {
            let name = p[1].unwrap_or_default();
            if !matches!(name, "if" | "while" | "for" | "switch" | "catch") {
                let id = b.child_id(&owner, name);
                method_node(b, &owner, &id, name, loc);
            }
        }
    }
}

/// Python `str.splitlines()`: the breaks it knows besides `\n`.
pub(super) fn text_lines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut from = 0;
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if matches!(
            c,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        ) {
            out.push(&s[from..i]);
            from = i + c.len_utf8();
            if c == '\r' && it.peek().is_some_and(|(_, n)| *n == '\n') {
                it.next();
                from += 1;
            }
        }
    }
    if from < s.len() {
        out.push(&s[from..]);
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_cut_off_file_does_not_panic() {
        for src in [
            "static",
            "@A\n",
            "public @A(",
            "def f(",
            "class C { void m(",
            "record R(",
        ] {
            let _ = super::extract_groovy("a.groovy", src.as_bytes());
        }
    }
}
