//! Pascal and Delphi sources (upstream 0.9.126 `extractors/pascal.py` `_extract_pascal_regex`,
//! D-193): units, classes, routines, `uses` clauses and calls, by regex. Upstream falls back to
//! this when `tree-sitter-pascal` (an optional extra) is absent, which is the plain
//! `pip install graphifyy`; the grammar path is not ported.
//!
//! What upstream settles by scanning the disk (a `uses` unit, a base class by the `TFooBar` ->
//! `FooBar.pas` convention) is left to `pascal_resolve.rs`, which reads it from `Result::pas`:
//! `u\tmodule id\tline\tunit`, `b\tclass id\tline\tbase` and `c\tcaller id\tline\tcallee`.
//! Tests: `src/extract/tests/pascal.rs`.

use crate::fasthash::{HashMap, HashSet};
use std::cell::RefCell;
use std::ops::Range;
use std::sync::LazyLock;

use gostd::strings::{to_lower as lower, trim_space};

use super::builder::go_text;
use super::extract::{Result, to_utf8};
use super::pascal_forms::{PyRe, mask, py_regex};
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Node, Relation, file_of, line};

static MODULE: LazyLock<PyRe> =
    LazyLock::new(|| py_regex(r"(?i)\b(unit|program|library)\s+([A-Za-z_][\w.]*)\s*;"));
static USES: LazyLock<PyRe> = LazyLock::new(|| py_regex(r"(?is)\buses\b\s*([^;]+);"));
/// `_PAS_TYPE_HEADER_RE`: the name (1), the kind (2) and the bases (3).
/// Here and below a `(` or `<` ends at the first `)` or `>`, as upstream, also after a nested opener:
/// `Index: Integer = Low(Integer); ..`. Past eight of these it has no end, so that each of many
/// unclosed ones does not read the rest of the file.
const TYPE_HEADER_PAT: &str = r"(?i)\b([A-Za-z_]\w*)(?:\s*<[^>][^<>]*(?:<[^<>]*){0,8}>)?\s*=\s*(?:packed\s+)?(class|interface|record)\b(?:\s+(?:abstract|sealed)\b)?(?:\s*\(\s*([^()]*(?:\([^()]*){0,8})\s*\))?";
static TYPE_HEADER: LazyLock<PyRe> = LazyLock::new(|| py_regex(TYPE_HEADER_PAT));
/// `_PAS_NO_TYPE_BODY_RE`: a forward or one-line declaration, or `class of T` (1).
static NO_TYPE_BODY: LazyLock<PyRe> = LazyLock::new(|| {
    py_regex(r"(?i)^\s*(of\s+[A-Za-z_][\w.]*(?:\s*<[^>][^<>]*(?:<[^<>]*){0,8}>)?\s*)?;")
});
/// `_PAS_END_SEMI_RE`, and the hint directives and the `align` of a record, which upstream misses.
static END_SEMI: LazyLock<PyRe> = LazyLock::new(|| {
    py_regex(
        r"(?i)^end(?:\s+(?:deprecated(?:\s*'[^']*')?|platform|library|experimental|align\s+[^;]+))*\s*;",
    )
});
/// What follows the `record` of a generic constraint (`<T: record>`), which opens no body.
static CONSTRAINT: LazyLock<PyRe> = LazyLock::new(|| py_regex(r"^\s*[>,]"));
/// `_PAS_TYPE_BODY_RE`: a type header (1-3), another opener, an `end` (4) or a method (5). RE2 has
/// no lookbehind, so [`type_body`] tests the `&` of an escaped `&record` or `&end`.
static TYPE_BODY: LazyLock<PyRe> = LazyLock::new(|| {
    py_regex(&format!(
        "{TYPE_HEADER_PAT}{}",
        r"|\brecord\b|[:=]\s*(?:packed\s+)?object\b|\b(end)\b|\b(?:procedure|function|constructor|destructor|operator)\s+([A-Za-z_]\w*)(?:\s*\([^()]*(?:\([^()]*){0,8}\))?(?:\s*:\s*[\w<>,\s.]+)?\s*;"
    ))
});
static IMPL_HEADER: LazyLock<PyRe> = LazyLock::new(|| {
    py_regex(
        r"(?i)\b(?:procedure|function|constructor|destructor|operator)\s+([A-Za-z_]\w*(?:\.[A-Za-z_]\w*)?)(?:\s*<[^>][^<>]*(?:<[^<>]*){0,8}>)?(?:\s*\([^()]*(?:\([^()]*){0,8}\))?(?:\s*:\s*[\w<>,\s.]+)?\s*;",
    )
});
static BEGIN_END: LazyLock<PyRe> =
    LazyLock::new(|| py_regex(r"(?i)\b(begin|end|case|try|asm|record)\b"));
static CALL: LazyLock<PyRe> =
    LazyLock::new(|| py_regex(r"\b([A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*)\s*[(;]"));
static BEGIN: LazyLock<PyRe> = LazyLock::new(|| py_regex(r"(?i)\bbegin\b"));
static INTERFACE: LazyLock<PyRe> = LazyLock::new(|| py_regex(r"(?i)\binterface\b"));
static IMPLEMENTATION: LazyLock<PyRe> = LazyLock::new(|| py_regex(r"(?i)\bimplementation\b"));
static INIT_FINAL: LazyLock<PyRe> =
    LazyLock::new(|| py_regex(r"(?i)\b(initialization|finalization)\b"));
static IDENT: LazyLock<PyRe> = LazyLock::new(|| py_regex(r"^[A-Za-z_]\w*$"));
static UNIT_NAME: LazyLock<PyRe> = LazyLock::new(|| py_regex(r"^[A-Za-z_][\w.]*$"));
static IN_CLAUSE: LazyLock<PyRe> = LazyLock::new(|| py_regex(r"(?i)\s+in\s+"));

/// `_PAS_KEYWORDS`: words a `name(` or `name;` is not a call of.
const KEYWORDS: &[&str] = &[
    "begin",
    "end",
    "if",
    "then",
    "else",
    "while",
    "do",
    "for",
    "to",
    "downto",
    "repeat",
    "until",
    "case",
    "of",
    "try",
    "finally",
    "except",
    "with",
    "inherited",
    "result",
    "var",
    "const",
    "type",
    "nil",
    "true",
    "false",
    "exit",
    "break",
    "continue",
    "uses",
    "unit",
    "program",
    "library",
    "interface",
    "implementation",
    "initialization",
    "finalization",
    "procedure",
    "function",
    "constructor",
    "destructor",
    "operator",
    "class",
    "record",
    "object",
    "array",
    "string",
    "integer",
    "boolean",
    "real",
    "char",
    "writeln",
    "write",
    "readln",
    "read",
    "assigned",
    "length",
    "high",
    "low",
    "inc",
    "dec",
    "new",
    "dispose",
    "setlength",
    "copy",
    "pos",
    "trim",
    "format",
    "inttostr",
    "strtoint",
    "ord",
    "chr",
    "sizeof",
    "create",
    "free",
    "destroy",
];

/// The spans of `_PAS_TOKEN_RE` in the masked `text`: a string (first the Delphi 12 multiline
/// one), a `{}` or `(* *)` comment, a `//` comment. By hand: the regexp reads to the end of the
/// file again for each opener that nothing closes.
pub(super) fn tokens(text: &str) -> Vec<(usize, usize)> {
    let b = text.as_bytes();
    // `'''` after the blanks at `i`: its end.
    let quotes = |i: usize| {
        let blanks = b[i..].iter().take_while(|c| b" \t\r\x0c".contains(c));
        let end = i + blanks.count() + 3;
        (b.get(end - 3..end) == Some(b"'''")).then_some(end)
    };
    // The line breaks before the `'''` that closes a multiline string, and the ends of these.
    let mut closers: Vec<(usize, usize)> = Vec::new();
    if text.contains("'''") {
        let breaks = text.match_indices('\n');
        closers.extend(breaks.filter_map(|(i, _)| Some((i, quotes(i + 1)?))));
    }
    let multiline = |i: usize| {
        let rest = text[i..].strip_prefix("'''")?.as_bytes();
        let open = text.len() - rest.len();
        let open = open + rest.iter().take_while(|c| b" \t\r\x0c".contains(c)).count();
        let after = closers.partition_point(|c| c.0 <= open);
        closers.get(after).filter(|_| b.get(open) == Some(&b'\n'))
    };
    // A string ends on its line; with a `''` left open, at the last of these.
    let string = |i: usize| {
        let (mut j, mut pair) = (i + 1, None);
        loop {
            match b.get(j) {
                Some(b'\'') if b.get(j + 1) == Some(&b'\'') => {
                    pair = Some(j + 1);
                    j += 2;
                }
                Some(b'\'') => return Some(j + 1),
                Some(b'\n') | None => return pair,
                _ => j += 1,
            }
        }
    };
    let mut out = Vec::new();
    // No `}` or no `*)` is left.
    let (mut no_brace, mut no_star) = (false, false);
    let close = |from: usize, close: &str, none: &mut bool| {
        let end = (!*none).then(|| text[from..].find(close)).flatten();
        *none = end.is_none();
        end.map(|p| from + p + close.len())
    };
    let mut i = 0;
    while let Some(at) = text[i..].find(['\'', '{', '(', '/']) {
        i += at;
        let rest = &text[i..];
        let end = if rest.starts_with('\'') {
            multiline(i).map(|c| c.1).or_else(|| string(i))
        } else if rest.starts_with('{') {
            close(i, "}", &mut no_brace)
        } else if rest.starts_with("(*") {
            close(i + 2, "*)", &mut no_star)
        } else if rest.starts_with("//") {
            Some(i + rest.find('\n').unwrap_or(rest.len()))
        } else {
            None
        };
        out.extend(end.map(|end| (i, end)));
        i = end.unwrap_or(i + 1);
    }
    out
}

/// `_pascal_strip_comments`: comments and string contents blanked; newlines and the quotes kept.
fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (s, e) in tokens(&mask(text)) {
        out.push_str(&text[last..s]);
        let tok = &text[s..e];
        let blank = |t: &str, out: &mut String| {
            out.extend(t.chars().map(|c| if c == '\n' { '\n' } else { ' ' }));
        };
        if tok.starts_with('\'') {
            out.push('\'');
            blank(&tok[1..tok.len() - 1], &mut out);
            out.push('\'');
        } else {
            blank(tok, &mut out);
        }
        last = e;
    }
    out.push_str(&text[last..]);
    out
}

/// The text of group `g` of a match of `text`; empty when it did not take part. The match of a
/// masked text can end or start inside a white space of several bytes: the group has all of it.
pub(crate) fn grp<'a>(text: &'a str, m: &[Option<(usize, usize)>], g: usize) -> &'a str {
    let (a, b) = m.get(g).copied().flatten().unwrap_or_default();
    &text[text.floor_char_boundary(a)..text.ceil_char_boundary(b)]
}

/// Python `text[a:b]`: empty when `a >= b`.
fn sub(text: &str, a: usize, b: usize) -> &str {
    if a >= b { "" } else { &text[a..b] }
}

/// `_pascal_split_sections`: `(interface text, its offset, implementation text, its offset)`;
/// a file without both keywords is all implementation.
fn split_sections(text: &str) -> (&str, usize, &str, usize) {
    if let (Some((_, iface_off)), Some((impl_start, impl_off))) = (
        INTERFACE.find_string_index(text),
        IMPLEMENTATION.find_string_index(text),
    ) {
        let impl_end = INIT_FINAL
            .find_string_index(&text[impl_off..])
            .map_or(text.len(), |(s, _)| impl_off + s);
        return (
            sub(text, iface_off, impl_start),
            iface_off,
            sub(text, impl_off, impl_end),
            impl_off,
        );
    }
    ("", 0, text, 0)
}

/// `_pascal_split_uses`: the unit names of a `uses` list (`Foo in 'foo.pas'` is `Foo`).
fn split_uses(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    for chunk in s.split(',') {
        let chunk = trim_space(chunk);
        let name = IN_CLAUSE
            .find_string_index(chunk)
            .map_or(chunk, |(i, _)| &chunk[..i]);
        let name = trim_space(name).trim_matches(';');
        if !name.is_empty() && UNIT_NAME.match_string(name) {
            out.push(name.to_string());
        }
    }
    out
}

/// `_pascal_split_bases`: the names of an inheritance list, generics cut (`TList<T, U>`).
fn split_bases(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let (mut depth, mut buf) = (0i32, String::new());
    let mut push = |buf: &str| {
        let name = trim_space(buf);
        let name = name.find('<').map_or(name, |i| &name[..i]);
        if !name.is_empty() {
            out.push(name.to_string());
        }
    };
    for ch in s.chars() {
        match ch {
            '<' => {
                depth += 1;
                buf.push(ch);
            }
            '>' => {
                depth -= 1;
                buf.push(ch);
            }
            ',' if depth == 0 => {
                push(&buf);
                buf.clear();
            }
            _ => buf.push(ch),
        }
    }
    push(&buf);
    out.retain(|n| IDENT.match_string(n));
    out
}

/// The end of a type body, and the offset and the name's range of each method.
type TypeBody = (usize, Vec<(usize, Range<usize>)>);

/// `_pascal_type_body`: the end of the type body that starts at `start` of the masked `text`, and
/// the offset and the name's range of each method it declares, not those of a type nested in it.
/// `Err` with the bytes read for a body with no `end;` in the text, and for one with a second
/// header of `name`: the two branches of an `$IFDEF` share the body after them.
fn type_body(text: &str, start: usize, name: &str) -> std::result::Result<TypeBody, usize> {
    let mut depth = 1;
    let mut methods = Vec::new();
    let mut pos = start;
    while let Some(m) = TYPE_BODY.raw().find_submatch_index(&text.as_bytes()[pos..]) {
        let at = pos;
        let s = at + m[0].unwrap().0;
        pos = at + m[0].unwrap().1;
        if let Some((n, e)) = m[5] {
            if depth == 1 {
                methods.push((s, at + n..at + e));
            }
        } else if m[1].is_none() && text[..s].ends_with('&') {
            // An escaped identifier.
        } else if m[4].is_some() {
            depth -= 1;
            if depth == 0 {
                return match END_SEMI.raw().find_string_index(&text[s..]) {
                    Some((_, e)) => Ok((s + e, methods)),
                    None => Err(text[s..].find(';').map_or(text.len(), |e| s + e) - start),
                };
            }
        } else if m[1].is_some_and(|(a, b)| text[at + a..at + b].eq_ignore_ascii_case(name)) {
            return Err(pos - start);
        } else if !NO_TYPE_BODY.raw().match_string(&text[pos..])
            && !CONSTRAINT.raw().match_string(&text[pos..])
        {
            depth += 1;
        }
    }
    Err(text.len() - start)
}

/// The `begin` after which [`Blocks::body`] starts a body, and the place of its `end`.
struct Blocks(Vec<(usize, usize)>);

impl Blocks {
    /// The blocks of the masked `text`, in order; one with no `end` reaches the end of the text.
    fn new(text: &str) -> Blocks {
        let mut blocks = Vec::new();
        // The open blocks; `None` for one that no `begin` opens.
        let mut open: Vec<Option<usize>> = Vec::new();
        for (s, e) in BEGIN_END.raw().find_all_string_index(text, -1) {
            let word = &text[s..e];
            if word.eq_ignore_ascii_case("end") {
                if let Some(Some(i)) = open.pop() {
                    let (_, end): &mut (usize, usize) = &mut blocks[i];
                    *end = s;
                }
            } else if word.eq_ignore_ascii_case("begin") {
                open.push(Some(blocks.len()));
                blocks.push((e, text.len()));
            } else {
                open.push(None);
            }
        }
        Blocks(blocks)
    }

    /// `_pascal_find_body`: the balanced `begin ... end` after `start`; empty without a `begin`.
    fn body(&self, start: usize) -> Range<usize> {
        let i = self.0.partition_point(|b| b.0 <= start);
        self.0.get(i).map_or(0..0, |&(s, e)| s..e)
    }
}

/// The routine of an implementation header: its node, line, body, owner and lowercase name.
struct Rec {
    id: String,
    line: i64,
    body: Range<usize>,
    container: String,
    name: String,
}

/// How much of the bodies of a file is read more than once: a header with no `begin` of its own
/// (a `forward` one, or one around a nested routine) takes the next body, and a `begin` that never
/// closes reaches to the end of the file, as upstream.
const SHARED_BODIES: usize = 1 << 20;

/// Empties the bodies past [`SHARED_BODIES`], from the last routine back: of the headers that
/// share a body the nearest keeps it.
fn limit_bodies(recs: &mut [Rec]) {
    let (mut first, mut left) = (usize::MAX, SHARED_BODIES);
    for r in recs.iter_mut().rev().filter(|r| !r.body.is_empty()) {
        // What the headers below read of it.
        let again = r.body.end.saturating_sub(first.max(r.body.start));
        first = first.min(r.body.start);
        match left.checked_sub(again) {
            Some(n) => left = n,
            None => r.body = 0..0,
        }
    }
}

/// `_resolve_pascal_callee_factory`: the routine a call from a routine to `name` binds to inside
/// the file: a method of the caller's class, then of its ancestors, then a file-level routine,
/// then a name only one routine of the file has; none when it is ambiguous.
struct Callees {
    bases: HashMap<String, Vec<String>>,
    class_procs: HashMap<String, HashMap<String, Vec<String>>>,
    module_procs: HashMap<String, Vec<String>>,
    global_procs: HashMap<String, Vec<String>>,
    owner: HashMap<String, String>,
}

impl Callees {
    fn new(recs: &[Rec], edges: &[Edge], module_id: &str) -> Callees {
        let mut c = Callees {
            bases: HashMap::default(),
            class_procs: HashMap::default(),
            module_procs: HashMap::default(),
            global_procs: HashMap::default(),
            owner: HashMap::default(),
        };
        for e in edges.iter().filter(|e| e.relation == Relation::INHERITS) {
            c.bases
                .entry(e.source.to_string())
                .or_default()
                .push(e.target.to_string());
        }
        for r in recs {
            c.owner.insert(r.id.clone(), r.container.clone());
            c.global_procs
                .entry(r.name.clone())
                .or_default()
                .push(r.id.clone());
            if r.container == module_id {
                c.module_procs
                    .entry(r.name.clone())
                    .or_default()
                    .push(r.id.clone());
            } else {
                c.class_procs
                    .entry(r.container.clone())
                    .or_default()
                    .entry(r.name.clone())
                    .or_default()
                    .push(r.id.clone());
            }
        }
        c
    }

    /// The one candidate, none when there are several.
    fn one(c: Option<&Vec<String>>) -> Option<Option<String>> {
        let c = c.filter(|c| !c.is_empty())?;
        Some((c.len() == 1).then(|| c[0].clone()))
    }

    fn resolve(&self, caller: &str, name: &str) -> Option<String> {
        if let Some(owner) = self.owner.get(caller) {
            if let Some(r) = Self::one(self.class_procs.get(owner).and_then(|m| m.get(name))) {
                return r;
            }
            let mut seen: HashSet<&str> = HashSet::default();
            let mut queue: std::collections::VecDeque<&String> = self
                .bases
                .get(owner)
                .map_or_else(Default::default, |b| b.iter().collect());
            while let Some(base) = queue.pop_front() {
                if !seen.insert(base) {
                    continue;
                }
                if let Some(r) = Self::one(self.class_procs.get(base).and_then(|m| m.get(name))) {
                    return r;
                }
                if let Some(b) = self.bases.get(base) {
                    queue.extend(b);
                }
            }
        }
        if let Some(r) = Self::one(self.module_procs.get(name)) {
            return r;
        }
        let g = self.global_procs.get(name)?;
        (g.len() == 1).then(|| g[0].clone())
    }
}

/// `_read_source_text`: valid UTF-8 as is; a UTF-32 or UTF-16 file with a byte-order mark decoded;
/// anything else cp1252, then latin-1 (cp1252 leaves five bytes undefined).
pub(crate) fn source_text(src: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(src) {
        return s.to_string();
    }
    let u32s = |f: fn([u8; 4]) -> u32, skip: usize| {
        let (chunks, rest) = src[skip..].as_chunks::<4>();
        let s: Option<String> = chunks.iter().map(|&c| char::from_u32(f(c))).collect();
        s.filter(|_| rest.is_empty())
    };
    let utf32 = if src.starts_with(&[0xFF, 0xFE, 0, 0]) {
        u32s(u32::from_le_bytes, 4)
    } else if src.starts_with(&[0, 0, 0xFE, 0xFF]) {
        u32s(u32::from_be_bytes, 4)
    } else {
        None
    };
    if let Some(s) = utf32 {
        return s;
    }
    if src.starts_with(&[0xFF, 0xFE]) || src.starts_with(&[0xFE, 0xFF]) {
        return go_text(&to_utf8(src)).into_owned();
    }
    const CP1252: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž',
        '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}',
        'ž', 'Ÿ',
    ];
    let undefined = src
        .iter()
        .any(|b| matches!(b, 0x81 | 0x8d | 0x8f | 0x90 | 0x9d));
    src.iter()
        .map(|&b| match b {
            0x80..=0x9f if !undefined => CP1252[usize::from(b - 0x80)],
            _ => char::from(b),
        })
        .collect()
}

/// `_extract_pascal_regex`.
pub(crate) fn extract_pascal(rel: &str, src: &[u8]) -> Result {
    let raw = source_text(src).replace("\r\n", "\n").replace('\r', "\n");
    let src_file = file_of(rel);
    let mut res = Result {
        file: rel.to_string(),
        ..Result::default()
    };
    let seen: RefCell<HashSet<String>> = RefCell::default();
    let mut seen_edges: HashSet<(String, String, Relation)> = HashSet::default();
    let add_node = |res: &mut Result, id: &str, label: &str, n: i64| {
        if seen.borrow_mut().insert(id.to_string()) {
            res.nodes.push(Node {
                id: id.into(),
                label: label.into(),
                file_type: "code".into(),
                source_file: rel.into(),
                source_location: line(n).to_string().into(),
                ..Node::default()
            });
        }
    };
    let mut add_edge = |res: &mut Result, from: &str, to: &str, r: Relation, n: i64| {
        if seen_edges.insert((from.to_string(), to.to_string(), r)) {
            res.edges.push(Edge {
                source: from.into(),
                target: to.into(),
                relation: r,
                confidence: Confidence::EXTRACTED,
                source_file: src_file,
                source_location: line(n),
                ..Edge::default()
            });
        }
    };

    let file_id = make_id(&[rel]);
    add_node(&mut res, &file_id, &gostd::filepath::base(rel), 1);
    let stripped = strip_comments(&raw);
    let breaks: Vec<usize> = stripped.match_indices('\n').map(|(i, _)| i).collect();
    let lineno = |off: usize| breaks.partition_point(|&i| i < off) as i64 + 1;

    let mut module_id = file_id.clone();
    if let Some(m) = MODULE.find_submatch_index(&stripped) {
        let name = grp(&stripped, &m, 2);
        let n = lineno(m[0].unwrap().0);
        module_id = make_id(&[rel, name]);
        add_node(&mut res, &module_id, name, n);
        add_edge(&mut res, &file_id, &module_id, Relation::CONTAINS, n);
    }

    let (iface, iface_off, imp, imp_off) = split_sections(&stripped);

    for (text, off) in [(iface, iface_off), (imp, imp_off)] {
        for m in USES.find_all_submatch_index(text, -1) {
            let n = lineno(off + m[0].unwrap().0);
            for unit in split_uses(grp(text, &m, 1)) {
                res.pas.push(format!("u\t{module_id}\t{n}\t{unit}"));
            }
        }
    }

    // Types, from both sections. `impl_types` holds the spans of those in the implementation text:
    // a method declared there is no routine header.
    let masked = mask(&stripped);
    let mut impl_types: Vec<(usize, usize)> = Vec::new();
    let mut pos = 0;
    // What the types with no known end read: each to the end of the section, which is quadratic.
    let mut left = (1 << 18).max(8 * masked.len());
    loop {
        // A type of the interface, and its header, end before the implementation.
        let limit = if pos < imp_off { imp_off } else { masked.len() };
        let header = TYPE_HEADER.raw();
        let Some(m) = header.find_submatch_index(masked[pos..limit].as_bytes()) else {
            if limit == masked.len() {
                break;
            }
            pos = limit;
            continue;
        };
        let at = |g: usize| grp(&stripped[pos..], &m, g);
        let (hs, he) = (pos + m[0].unwrap().0, pos + m[0].unwrap().1);
        let suffix = NO_TYPE_BODY
            .raw()
            .find_submatch_index(masked[he..].as_bytes());
        if let Some(s) = suffix.as_ref().filter(|s| s[1].is_some()) {
            pos = he + s[0].unwrap().1;
            continue;
        }
        let type_name = at(1);
        let n = lineno(hs);
        let cls_id = make_id(&[rel, type_name]);
        add_node(&mut res, &cls_id, type_name, n);
        add_edge(&mut res, &module_id, &cls_id, Relation::CONTAINS, n);
        for base in split_bases(at(3)) {
            let same = make_id(&[rel, &base]);
            if seen.borrow().contains(&same) {
                add_edge(&mut res, &cls_id, &same, Relation::INHERITS, n);
            } else {
                res.pas.push(format!("b\t{cls_id}\t{n}\t{base}"));
            }
        }
        if let Some(s) = suffix {
            pos = he + s[0].unwrap().1;
            continue;
        }
        let body = if left == 0 {
            None
        } else {
            let body = type_body(&masked[..limit], he, type_name);
            body.inspect_err(|read| left = left.saturating_sub(*read))
                .ok()
        };
        if hs >= imp_off {
            // Of a body with no known end no line is known to be a routine header.
            let end = body.as_ref().map_or(limit, |b| b.0);
            impl_types.push((hs - imp_off, end - imp_off));
        }
        // The types after a body with no known end are read (upstream drops them).
        let (end, methods) = body.unwrap_or((he, Vec::new()));
        for (s, name) in methods {
            let name = &stripped[name];
            let mline = lineno(s);
            let method_id = make_id(&[&cls_id, name]);
            add_node(&mut res, &method_id, &format!("{name}()"), mline);
            add_edge(&mut res, &cls_id, &method_id, Relation::METHOD, mline);
        }
        pos = end;
    }

    // Implementation headers.
    let blocks = Blocks::new(&mask(imp));
    let mut recs: Vec<Rec> = Vec::new();
    for m in IMPL_HEADER.find_all_submatch_index(imp, -1) {
        let (s, e) = m[0].unwrap();
        if impl_types.iter().any(|&(a, b)| a <= s && s < b) {
            continue;
        }
        let qual = grp(imp, &m, 1);
        let n = lineno(imp_off + s);
        let (container, rel_kind, label, name) = match qual.split_once('.') {
            Some((cls, method)) => {
                let cls_id = make_id(&[rel, cls]);
                let known = seen.borrow().contains(&cls_id);
                (
                    if known { cls_id } else { module_id.clone() },
                    if known {
                        Relation::METHOD
                    } else {
                        Relation::CONTAINS
                    },
                    format!("{method}()"),
                    lower(method),
                )
            }
            None => (
                module_id.clone(),
                Relation::CONTAINS,
                format!("{qual}()"),
                lower(qual),
            ),
        };
        let id = make_id(&[rel, qual]);
        add_node(&mut res, &id, &label, n);
        add_edge(&mut res, &container, &id, rel_kind, n);
        recs.push(Rec {
            id,
            line: n,
            body: blocks.body(e),
            container,
            name,
        });
    }

    // Calls inside the file; a name it cannot place goes to `pascal_resolve` (`raw_calls`).
    let callees = Callees::new(&recs, &res.edges, &module_id);
    limit_bodies(&mut recs);
    let mut seen_calls: HashSet<(String, String)> = HashSet::default();
    for r in &recs {
        let body = &imp[r.body.clone()];
        let first = lineno(imp_off + r.body.start);
        for m in CALL.find_all_submatch_index(body, -1) {
            let s = m[0].unwrap().0;
            let name = grp(body, &m, 1);
            let name = lower(name.rsplit('.').next().unwrap_or(name));
            if KEYWORDS.contains(&name.as_str()) {
                continue;
            }
            let n = r.line + lineno(imp_off + r.body.start + s) - first;
            match callees.resolve(&r.id, &name) {
                Some(t) if t == r.id => {}
                Some(t) => {
                    if seen_calls.insert((r.id.clone(), t.clone())) {
                        add_edge(&mut res, &r.id, &t, Relation::CALLS, n);
                    }
                }
                None => res.pas.push(format!("c\t{}\t{n}\t{name}", r.id)),
            }
        }
    }
    res
}
