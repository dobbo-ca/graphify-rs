//! D-140 (graphify-rs-0gc.78; upstream 0.9.126 #5550, #5551, #5581): the byte-length preserving
//! rewrites `extract_cpp` runs before parsing, beyond Go `blankCppExportMacros`: export macros
//! (`class API X`, `MYLIB_EXPORT int f();`) are blanked only in code, not in comments, strings or
//! raw strings, and a closed `/* */` inside a `#define` is blanked. Port of upstream
//! `_cpp_comment_and_literal_spans`, `_normalize_cpp_export_macros` (declaration half) and
//! `_normalize_cpp_directive_comments`. Newlines and line-splice backslashes are never touched.

use std::ops::Range;

use crate::fasthash::HashMap;

fn is_word(c: u8) -> bool {
    c == b'_' || c.is_ascii_alphanumeric()
}

/// End of `//(?:\\\r?\n|[^\r\n])*` read from `j`: the rest of a line, over splices.
fn line_end(s: &[u8], mut j: usize) -> usize {
    while j < s.len() {
        match s[j] {
            b'\\' if s.get(j + 1) == Some(&b'\n') => j += 2,
            b'\\' if s[j + 1..].starts_with(b"\r\n") => j += 3,
            b'\r' | b'\n' => break,
            _ => j += 1,
        }
    }
    j
}

/// End of the `"..."` or `'...'` literal opening at `i`, escapes included; `None` if unclosed.
fn quote_end(s: &[u8], i: usize) -> Option<usize> {
    let q = s[i];
    let mut j = i + 1;
    while j < s.len() {
        match s[j] {
            b'\\' => j += 2,
            c if c == q => return Some(j + 1),
            _ => j += 1,
        }
    }
    None
}

/// The ends of the literals. Asked for quotes in order, it reads the text once: a quote that is
/// before the close found last for its kind is an escaped one, so that is its close too.
#[derive(Default)]
struct Quotes([Close; 2]);

#[derive(Default)]
struct Close {
    /// `usize::MAX` for none.
    end: usize,
    /// The last bare line break before `end`, 0 for none.
    bare: usize,
}

impl Quotes {
    /// [`quote_end`], and whether the literal has a bare line break in it.
    fn end(&mut self, s: &[u8], i: usize) -> Option<(usize, bool)> {
        let close = &mut self.0[usize::from(s[i] == b'"')];
        if close.end <= i + 1 {
            let end = quote_end(s, i);
            let bare = |p: &usize| match s[*p] {
                b'\r' => s[p + 1] != b'\n' || s[p - 1] != b'\\',
                b'\n' => !matches!(s[p - 1], b'\r' | b'\\'),
                _ => false,
            };
            *close = Close {
                end: end.unwrap_or(usize::MAX),
                bare: end
                    .and_then(|end| (i + 1..end).rev().find(bare))
                    .unwrap_or(0),
            };
        }
        (close.end != usize::MAX).then_some((close.end, close.bare > i))
    }
}

/// End of the number read from `i`: `1'000`, `0x1.8p3`.
fn number_end(s: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    while j < s.len() {
        if s[j] == b'.' || is_word(s[j]) {
            j += 1;
        } else if s[j] == b'\'' && s.get(j + 1).is_some_and(|&c| is_word(c)) {
            j += 2;
        } else {
            break;
        }
    }
    j
}

/// The first place of `needle`, which is not empty, in `hay`. `windows(n).position` calls
/// `memcmp` at every byte when the length is not a constant: this looks for the first byte alone.
pub(crate) fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let mut i = 0;
    loop {
        i += hay[i..].iter().position(|&b| b == needle[0])?;
        if hay[i..].starts_with(needle) {
            return Some(i);
        }
        i += 1;
    }
}

/// `(?:u8|u|U|L)?R"delim(` at `i`: where the body starts and the delimiter.
fn raw_open(s: &[u8], i: usize) -> Option<(usize, Range<usize>)> {
    let rest = &s[i..];
    // a prefix ends at the first quote
    let quote = rest.iter().take(4).position(|&c| c == b'"')?;
    if !matches!(&rest[..quote], b"R" | b"u8R" | b"uR" | b"UR" | b"LR") {
        return None;
    }
    let d0 = i + quote + 1;
    // one more than a delimiter can have
    let len = s[d0..]
        .iter()
        .take(17)
        .take_while(|&&c| is_delim(c))
        .count();
    let d1 = d0 + len;
    (d1 - d0 <= 16 && s.get(d1) == Some(&b'(')).then_some((d1 + 1, d0..d1))
}

/// Whether a raw string can have `c` in its delimiter.
fn is_delim(c: u8) -> bool {
    !b" ()\\\t\x0b\x0c\r\n".contains(&c)
}

/// End of a raw string whose body starts at `from`; `None` if unclosed.
fn raw_close(s: &[u8], from: usize, delim: &[u8]) -> Option<usize> {
    let mut close = b")".to_vec();
    close.extend_from_slice(delim);
    close.push(b'"');
    s[from..]
        .windows(close.len())
        .position(|w| w == close)
        .map(|p| from + p + close.len())
}

/// The last place of each `)delim"` in `s`, by its delimiter.
fn raw_closes(s: &[u8]) -> HashMap<&[u8], usize> {
    let mut last = HashMap::default();
    for p in (0..s.len()).filter(|&p| s[p] == b')') {
        let text = &s[p + 1..];
        let len = text.iter().take(17).take_while(|&&c| is_delim(c)).count();
        for q in (0..len).filter(|&q| text[q] == b'"') {
            last.insert(&text[..q], p);
        }
    }
    last
}

fn block_end(s: &[u8], i: usize) -> Option<usize> {
    s[i + 2..]
        .windows(2)
        .position(|w| w == b"*/")
        .map(|p| i + 2 + p + 2)
}

#[derive(Clone)]
enum Kind {
    Line,
    Block,
    Num,
    /// Whether the literal has a bare line break in it.
    Quote(bool),
    Raw(Range<usize>),
    /// A directive line; the range is its name.
    Directive(Range<usize>),
}

/// The next token of upstream `_CPP_CONDITIONAL_TOKEN_RE` at or after `from`: `(start, end,
/// kind)`. A raw string ends at its opening; a block comment at its end or the end of the source.
fn next_tok(s: &[u8], from: usize, quotes: &mut Quotes) -> Option<(usize, usize, Kind)> {
    for i in from..s.len() {
        let c = s[i];
        let line_start = i == 0 || s[i - 1] == b'\n';
        // No token starts at another byte, but for a directive at the start of a line.
        if !line_start
            && !matches!(
                c,
                b'/' | b'0'..=b'9' | b'"' | b'\'' | b'u' | b'U' | b'L' | b'R'
            )
        {
            continue;
        }
        if c == b'/' && s.get(i + 1) == Some(&b'/') {
            return Some((i, line_end(s, i + 2), Kind::Line));
        }
        if c == b'/' && s.get(i + 1) == Some(&b'*') {
            return Some((i, block_end(s, i).unwrap_or(s.len()), Kind::Block));
        }
        if c.is_ascii_digit() && (i == 0 || !is_word(s[i - 1])) {
            return Some((i, number_end(s, i), Kind::Num));
        }
        if let Some((open, d)) = raw_open(s, i) {
            return Some((i, open, Kind::Raw(d)));
        }
        if (c == b'"' || c == b'\'')
            && let Some((e, bare)) = quotes.end(s, i)
        {
            return Some((i, e, Kind::Quote(bare)));
        }
        if line_start {
            let mut j = i;
            while j < s.len() && b" \t\x0b\x0c".contains(&s[j]) {
                j += 1;
            }
            if s.get(j) != Some(&b'#') {
                continue;
            }
            j += 1;
            while j < s.len() && b" \t".contains(&s[j]) {
                j += 1;
            }
            let w = j;
            if s.get(j)
                .is_some_and(|&c| c == b'_' || c.is_ascii_alphabetic())
            {
                while j < s.len() && is_word(s[j]) {
                    j += 1;
                }
                return Some((i, line_end(s, j), Kind::Directive(w..j)));
            }
        }
    }
    None
}

/// Upstream `_CPP_DIRECTIVE_COMMENT_RE` over the text of one directive: literals, numbers,
/// `//` comments and closed `/* */` comments, as `(start, end, kind)`.
fn directive_toks(t: &[u8]) -> Vec<(usize, usize, Kind)> {
    let mut out = Vec::new();
    let mut quotes = Quotes::default();
    // What was found to have no close has none further on either. For raw strings this is
    // `raw_closes`, read when the first one has none.
    let mut open_block = false;
    let mut closes: Option<HashMap<&[u8], usize>> = None;
    let mut i = 0;
    while i < t.len() {
        let c = t[i];
        let tok = if let Some((open, d)) = raw_open(t, i) {
            let delim = &t[d];
            let closed = |m: &HashMap<&[u8], usize>| m.get(delim).is_some_and(|&p| p >= open);
            let end = if closes.as_ref().is_none_or(closed) {
                raw_close(t, open, delim)
            } else {
                None
            };
            if end.is_none() {
                closes.get_or_insert_with(|| raw_closes(t));
            }
            end.map(|e| (e, Kind::Quote(false)))
        } else if c == b'"' || c == b'\'' {
            quotes.end(t, i).map(|(e, _)| (e, Kind::Quote(false)))
        } else if c.is_ascii_digit() && (i == 0 || !is_word(t[i - 1])) {
            Some((number_end(t, i), Kind::Num))
        } else if c == b'/' && t.get(i + 1) == Some(&b'/') {
            Some((line_end(t, i + 2), Kind::Line))
        } else if c == b'/' && t.get(i + 1) == Some(&b'*') && !open_block {
            let end = block_end(t, i);
            open_block = end.is_none();
            end.map(|e| (e, Kind::Block))
        } else {
            None
        };
        match tok {
            Some((e, k)) => {
                out.push((i, e, k));
                i = e;
            }
            None => i += 1,
        }
    }
    out
}

/// Sorted, merged spans of the comments and literals in `s`.
fn comment_and_literal_spans(s: &[u8]) -> Vec<(usize, usize)> {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut quotes = Quotes::default();
    let mut pos = 0;
    while let Some((start, end, kind)) = next_tok(s, pos, &mut quotes) {
        pos = end;
        match kind {
            Kind::Raw(d) => {
                pos = raw_close(s, end, &s[d]).unwrap_or(s.len());
                spans.push((start, pos));
            }
            Kind::Directive(_) => {
                let text = &s[start..end];
                let mut inside: Vec<(usize, usize)> = Vec::new();
                for (a, b, k) in directive_toks(text) {
                    if !matches!(k, Kind::Num) {
                        inside.push((a, b));
                        spans.push((start + a, start + b));
                    }
                }
                let mut k = 0;
                while let Some(p) = text[k..].windows(2).position(|w| w == b"/*") {
                    let at = k + p;
                    let next = inside.partition_point(|&(_, b)| b <= at);
                    if inside.get(next).is_none_or(|&(a, _)| at < a) {
                        pos = block_end(s, start + at).unwrap_or(s.len());
                        spans.push((start + at, pos));
                        break;
                    }
                    k = at + 2;
                }
            }
            Kind::Num => {}
            // A literal across a bare line break is no literal: read on after its quote.
            Kind::Quote(true) => pos = start + 1,
            Kind::Quote(false) => spans.push((start, end)),
            Kind::Line | Kind::Block => spans.push((start, end)),
        }
    }
    spans.sort();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (a, b) in spans {
        match merged.last_mut() {
            Some(l) if a <= l.1 => l.1 = l.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    merged
}

/// Lazily computed spans of a source, to ask whether an offset is in a comment or literal.
pub(crate) struct Excluded<'a> {
    src: &'a [u8],
    spans: Option<Vec<(usize, usize)>>,
}

impl<'a> Excluded<'a> {
    pub(crate) fn new(src: &'a [u8]) -> Self {
        Excluded { src, spans: None }
    }

    pub(crate) fn has(&mut self, at: usize) -> bool {
        let src = self.src;
        let spans = self
            .spans
            .get_or_insert_with(|| comment_and_literal_spans(src));
        let i = spans.partition_point(|&(a, _)| a <= at);
        i > 0 && at < spans[i - 1].1
    }
}

/// Qt's QML registration macros, after `QML_`.
const QML_MACROS: [&[u8]; 21] = [
    b"ADDED_IN_MINOR_VERSION",
    b"ANONYMOUS",
    b"ATTACHED",
    b"CONSTRUCTIBLE_VALUE",
    b"CUSTOMPARSER",
    b"ELEMENT",
    b"EXTENDED",
    b"EXTENDED_NAMESPACE",
    b"FOREIGN",
    b"FOREIGN_NAMESPACE",
    b"IMPLEMENTS_INTERFACES",
    b"INTERFACE",
    b"NAMED_ELEMENT",
    b"NAMESPACE_EXTENDED",
    b"REMOVED_IN_MINOR_VERSION",
    b"SEQUENTIAL_CONTAINER",
    b"SINGLETON",
    b"STRUCTURED_VALUE",
    b"UNAVAILABLE",
    b"UNCREATABLE",
    b"VALUE_TYPE",
];

/// The length of the QML macro that stands alone at the start of `line`, with its indent, its
/// argument list and a `;`.
fn qml_macro_len(line: &[u8]) -> Option<usize> {
    let blank = |mut i: usize| {
        while matches!(line.get(i), Some(b' ' | b'\t')) {
            i += 1;
        }
        i
    };
    let start = blank(0);
    let rest = line[start..].strip_prefix(b"QML_")?;
    let word = rest.iter().take_while(|&&c| is_word(c)).count();
    if !QML_MACROS.contains(&&rest[..word]) {
        return None;
    }
    let mut end = start + 4 + word;
    // One argument list on the line, with no nested parentheses outside strings.
    let open = blank(end);
    if line.get(open) == Some(&b'(') {
        let mut i = open + 1;
        loop {
            match line.get(i)? {
                b')' => break,
                b'(' => return None,
                b'"' => {
                    i += 1;
                    while *line.get(i)? != b'"' {
                        i += if line[i] == b'\\' { 2 } else { 1 };
                    }
                }
                _ => {}
            }
            i += 1;
        }
        end = i + 1;
    }
    let semi = blank(end);
    if line.get(semi) == Some(&b';') {
        end = semi + 1;
    }
    let tail = &line[blank(end)..];
    (matches!(tail, b"" | b"\r") || tail.starts_with(b"//") || tail.starts_with(b"/*"))
        .then_some(end)
}

/// Blanks Qt's `QML_*` registration macros (upstream #6339): with no `;` after them the grammar
/// can lose the enclosing class. `None` when nothing is blanked.
pub(crate) fn blank_qml_macros(src: &[u8]) -> Option<Vec<u8>> {
    let mut out: Option<Vec<u8>> = None;
    let mut ex = Excluded::new(src);
    let mut at = 0;
    for line in src.split(|&c| c == b'\n') {
        if let Some(len) = qml_macro_len(line)
            && !ex.has(at)
        {
            out.get_or_insert_with(|| src.to_vec())[at..at + len].fill(b' ');
        }
        at += line.len() + 1;
    }
    out
}

/// The execution and memory space specifiers of CUDA, which the C++ grammar reads as a type or as
/// the name of a field (`__device__ __forceinline__ int id()` was a field `__forceinline__`).
const CUDA_SPECIFIERS: [&[u8]; 8] = [
    b"__host__",
    b"__device__",
    b"__global__",
    b"__shared__",
    b"__constant__",
    b"__managed__",
    b"__noinline__",
    b"__forceinline__",
];

/// The statement around a specifier. Asked for places in order, it reads the text once.
#[derive(Default)]
struct Statement {
    /// The place asked for last.
    at: usize,
    /// Whether the statement has a `template <>` before `at`.
    template: bool,
}

impl Statement {
    /// Whether the statement that `start` is in the middle of has a `template <>` before it.
    fn in_specialization(&mut self, src: &[u8], start: usize) -> bool {
        let mut text = &src[self.at..start];
        if let Some(i) = text.iter().rposition(|c| b";{}".contains(c)) {
            text = &text[i + 1..];
            self.template = false;
        }
        self.at = start;
        self.template |= (0..text.len()).any(|i| {
            text[i..].strip_prefix(b"template").is_some_and(|t| {
                t.trim_ascii_start()
                    .strip_prefix(b"<")
                    .is_some_and(|t| t.trim_ascii_start().starts_with(b">"))
            })
        });
        self.template
    }
}

/// Whether `text` has one of the `CUDA_SPECIFIERS` as a word.
pub(super) fn has_cuda_specifier(text: &[u8]) -> bool {
    text.split(|c| !(c.is_ascii_alphanumeric() || *c == b'_'))
        .any(|w| CUDA_SPECIFIERS.contains(&w))
}

/// The declarator after a specifier. Asked for places in order, it reads the text once.
#[derive(Default)]
struct Declarator {
    /// The next of `(;{}`.
    end: usize,
    /// The next `operator` before `end`, or `end`.
    operator: usize,
    conversion: bool,
}

impl Declarator {
    /// Whether the declarator that starts at `at` is `operator T`, not `operator+` or `f`.
    fn is_conversion(&mut self, src: &[u8], at: usize) -> bool {
        let past = at >= self.end;
        if past {
            let end = src[at..].iter().position(|c| b"(;{}".contains(c));
            self.end = end.map_or(src.len(), |n| at + n);
        }
        if past || at > self.operator {
            let head = &src[at..self.end];
            let op = find(head, b"operator");
            self.operator = at + op.unwrap_or(head.len());
            self.conversion = op.is_some_and(|op| {
                let name = &head[op + 8..];
                let ty = name.trim_ascii_start();
                ty.len() < name.len() && ty.first().is_some_and(|&c| is_word(c) || c == b':')
            });
        }
        self.conversion
    }
}

/// Blanks an export macro that leads a free-function or variable declaration (#5550), and the
/// `CUDA_SPECIFIERS` of a declaration or lambda:
/// `MYLIB_EXPORT uint64_t f(int);`, `extern FOO_API int n;`. Only names ending in `EXPORT` or
/// `_API` with a non-empty prefix match: `DWORD WINAPI run()` has the same shape the other way
/// round. `None` when nothing is blanked.
pub(crate) fn blank_decl_macros(src: &[u8]) -> Option<Vec<u8>> {
    let mut out: Option<Vec<u8>> = None;
    let mut ex = Excluded::new(src);
    let (mut stmt, mut ahead) = (Statement::default(), Declarator::default());
    // Whether the line has only blanks so far, and whether it starts with a `#`.
    let (mut blank, mut directive) = (true, false);
    let mut i = 0;
    while i < src.len() {
        let c = src[i];
        if !is_word(c) {
            if c == b'\n' {
                (blank, directive) = (true, false);
            } else if blank && !c.is_ascii_whitespace() {
                (blank, directive) = (false, c == b'#');
            }
            i += 1;
            continue;
        }
        blank = false;
        let start = i;
        while i < src.len() && is_word(src[i]) {
            i += 1;
        }
        let w = &src[start..i];
        let cuda = CUDA_SPECIFIERS.contains(&w);
        let pre = if w.ends_with(b"EXPORT") {
            w.len() - 6
        } else if w.ends_with(b"_API") {
            w.len() - 4
        } else if cuda {
            0
        } else {
            continue;
        };
        if !cuda
            && (pre == 0
                || !w[0].is_ascii_uppercase()
                || !w
                    .iter()
                    .all(|&c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_'))
        {
            continue;
        }
        let ws = src[i..]
            .iter()
            .take_while(|c| b" \t\r\n".contains(c))
            .count();
        // `[=] __device__ (int i) {}` and `__device__ ~T();`, but not `__attribute__((__noinline__))`.
        if ws == 0
            || !src.get(i + ws).is_some_and(|&c| {
                c == b'_' || c == b':' || c.is_ascii_alphabetic() || cuda && b"~(".contains(&c)
            })
        {
            continue;
        }
        // `#define MYLIB_API ...` stays.
        if directive {
            continue;
        }
        // `class MODULE_API var{1};` names a type: the class rule decided what that word is.
        let from = start.saturating_sub(64);
        let t = src[from..start].trim_ascii_end();
        if t.len() < start - from
            && ["class", "struct", "union", "enum"].iter().any(|k| {
                let kp = from + t.len().wrapping_sub(k.len());
                t.ends_with(k.as_bytes()) && (kp == 0 || !is_word(src[kp - 1]))
            })
        {
            continue;
        }
        if ex.has(start) {
            continue;
        }
        // An explicit specialization (`template <> __device__ ns::T f<0>()`) and a conversion
        // (`__device__ operator float()`) keep them: the function has a node only by the way the
        // grammar misreads it with one.
        if cuda && (stmt.in_specialization(src, start) || ahead.is_conversion(src, i)) {
            continue;
        }
        out.get_or_insert_with(|| src.to_vec())[start..i].fill(b' ');
    }
    out
}

/// Blanks the closed `/* */` comments inside `#define` directives, keeping newlines and the
/// backslash of a line splice. `None` when nothing changes.
pub(crate) fn blank_define_comments(src: &[u8]) -> Option<Vec<u8>> {
    if !src.windows(2).any(|w| w == b"/*") {
        return None;
    }
    let mut out: Option<Vec<u8>> = None;
    let mut quotes = Quotes::default();
    let mut pos = 0;
    while let Some((start, end, kind)) = next_tok(src, pos, &mut quotes) {
        pos = end;
        match kind {
            Kind::Raw(d) => pos = raw_close(src, end, &src[d]).unwrap_or(src.len()),
            Kind::Directive(w) if &src[w.clone()] == b"define" => {
                let pre = &src[start.saturating_sub(3)..start];
                if pre.ends_with(b"\\\n") || pre.ends_with(b"\\\r\n") {
                    continue;
                }
                let text = &src[start..end];
                for (a, b, k) in directive_toks(text) {
                    if !matches!(k, Kind::Block) {
                        continue;
                    }
                    let o = out.get_or_insert_with(|| src.to_vec());
                    for p in start + a..start + b {
                        let splice = src[p] == b'\\'
                            && (src[p + 1..].starts_with(b"\n")
                                || src[p + 1..].starts_with(b"\r\n"));
                        if !matches!(src[p], b'\r' | b'\n') && !splice {
                            o[p] = b' ';
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// One `#if` .. `#endif` group: its branches as `(start, end)` byte ranges, its directive lines,
/// and the `(group, branch)` it sits in.
struct CondGroup {
    start: usize,
    branches: Vec<(usize, usize)>,
    directives: Vec<(usize, usize)>,
    parent: Option<(usize, usize)>,
    has_else: bool,
}

const COND_GROUP_LIMIT: usize = 128;
const COND_VIEW_LIMIT: usize = 32;

fn blank_range(v: &mut [u8], a: usize, b: usize) {
    for c in &mut v[a..b] {
        if *c != b'\r' && *c != b'\n' {
            *c = b' ';
        }
    }
}

/// Upstream `_cpp_conditional_groups`, plus `s` with comments, literals and directives blanked.
/// `None` for unbalanced directives or too many groups.
fn cond_groups(s: &[u8]) -> Option<(Vec<CondGroup>, Vec<u8>)> {
    let mut code = s.to_vec();
    let mut groups: Vec<CondGroup> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut quotes = Quotes::default();
    let mut pos = 0;
    while let Some((start, end, kind)) = next_tok(s, pos, &mut quotes) {
        pos = end;
        let end = match &kind {
            Kind::Raw(d) => {
                pos = raw_close(s, end, &s[d.clone()]).unwrap_or(s.len());
                pos
            }
            _ => end,
        };
        blank_range(&mut code, start, end);
        let Kind::Directive(w) = kind else { continue };
        if s[..start].ends_with(b"\\\n") || s[..start].ends_with(b"\\\r\n") {
            continue;
        }
        let word = &s[w];
        if !matches!(
            word,
            b"if" | b"ifdef" | b"ifndef" | b"elif" | b"else" | b"endif"
        ) {
            continue;
        }
        if matches!(word, b"if" | b"ifdef" | b"ifndef") {
            if groups.len() >= COND_GROUP_LIMIT {
                return None;
            }
            groups.push(CondGroup {
                start,
                branches: vec![(end, end)],
                directives: vec![(start, end)],
                parent: stack.last().map(|&g| (g, groups[g].branches.len() - 1)),
                has_else: false,
            });
            stack.push(groups.len() - 1);
            continue;
        }
        let g = &mut groups[*stack.last()?];
        if g.has_else && word != b"endif" {
            return None;
        }
        g.branches.last_mut()?.1 = start;
        g.directives.push((start, end));
        if word == b"endif" {
            if !g.has_else {
                g.branches.push((start, start));
            }
            stack.pop();
        } else {
            g.branches.push((end, end));
            g.has_else = word == b"else";
        }
    }
    stack.is_empty().then_some((groups, code))
}

/// Upstream `_cpp_expression_conditional_groups`: the groups whose `#if` sits inside parentheses,
/// brackets or an initializer-like brace, read from the code with comments and directives blanked.
fn cond_expression_groups(code: &[u8], groups: &[CondGroup]) -> Vec<bool> {
    let mut selected = vec![false; groups.len()];
    let mut stack: Vec<bool> = Vec::new();
    let (mut i, mut statement) = (0, 0);
    let mut previous: &[u8] = b"";
    for (gi, g) in groups.iter().enumerate() {
        while i < g.start {
            let c = code[i];
            if c.is_ascii_whitespace() {
                i += 1;
                continue;
            }
            let t = if is_word(c) && !c.is_ascii_digit() {
                let n = code[i..].iter().take_while(|&&c| is_word(c)).count();
                &code[i..i + n]
            } else {
                &code[i..i + 1]
            };
            match t {
                b"(" | b"[" => stack.push(t == b"("),
                b"{" => {
                    let prefix = &code[statement..i];
                    let ident = previous == b">"
                        || previous == b"]"
                        || previous
                            .first()
                            .is_some_and(|&p| is_word(p) && !p.is_ascii_digit());
                    let expr = matches!(previous, b"=" | b"return" | b"co_return")
                        || (matches!(previous, b"," | b"{") && stack.last() == Some(&true))
                        || (ident
                            && !matches!(previous, b"else" | b"try" | b"do")
                            && !has_scope_keyword(prefix));
                    statement = i + 1;
                    stack.push(expr);
                }
                b")" | b"]" | b"}" => {
                    stack.pop();
                    if t == b"}" {
                        statement = i + 1;
                    }
                }
                b";" => statement = i + 1,
                _ => {}
            }
            previous = t;
            i += t.len();
        }
        selected[gi] = stack.last() == Some(&true) || g.parent.is_some_and(|(p, _)| selected[p]);
    }
    selected
}

/// `\b(?:namespace|class|struct|enum|union|extern)\b` in `s`.
fn has_scope_keyword(s: &[u8]) -> bool {
    let mut i = 0;
    while i < s.len() {
        if is_word(s[i]) {
            let n = s[i..].iter().take_while(|&&c| is_word(c)).count();
            if matches!(
                &s[i..i + n],
                b"namespace" | b"class" | b"struct" | b"enum" | b"union" | b"extern"
            ) {
                return true;
            }
            i += n;
        } else {
            i += 1;
        }
    }
    false
}

/// graphify-rs-0gc.32 (upstream `_recover_cpp_conditional_initializers`): one copy of `s` per
/// branch of each `#if` that splits an argument or initializer list, the directives and the
/// other branches of that group blanked (offsets kept). Branch-wise syntax only: the first view
/// takes every first branch, then each branch of each such group is taken once. `None` when no
/// group is such a group, or the group or view limit is passed. Each view comes with the start
/// byte of every selected group active in it, for the parse-tree check upstream makes.
pub(crate) fn cond_views(s: &[u8]) -> Option<Vec<(Vec<u8>, Vec<usize>)>> {
    let (groups, code) = cond_groups(s)?;
    let sel = cond_expression_groups(&code, &groups);
    let mut choices: Vec<Vec<usize>> = vec![vec![0; groups.len()]];
    for gi in (0..groups.len()).filter(|&i| sel[i]) {
        for b in 0..groups[gi].branches.len() {
            let mut c = choices[0].clone();
            c[gi] = b;
            let mut cur = &groups[gi];
            while let Some((p, pb)) = cur.parent {
                c[p] = pb;
                cur = &groups[p];
            }
            if !choices.contains(&c) {
                choices.push(c);
            }
            if choices.len() > COND_VIEW_LIMIT {
                return None;
            }
        }
    }
    if !sel.contains(&true) {
        return None;
    }
    Some(
        choices
            .iter()
            .map(|c| {
                let mut v = s.to_vec();
                for gi in (0..groups.len()).filter(|&i| sel[i]) {
                    for &(a, b) in &groups[gi].directives {
                        blank_range(&mut v, a, b);
                    }
                    for (bi, &(a, b)) in groups[gi].branches.iter().enumerate() {
                        if bi != c[gi] {
                            blank_range(&mut v, a, b);
                        }
                    }
                }
                let active = (0..groups.len())
                    .filter(|&gi| {
                        let mut cur = &groups[gi];
                        while let Some((p, pb)) = cur.parent {
                            if sel[p] && c[p] != pb {
                                return false;
                            }
                            cur = &groups[p];
                        }
                        sel[gi]
                    })
                    .map(|gi| groups[gi].start)
                    .collect();
                (v, active)
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ends that `Quotes` keeps against a scan from each quote.
    #[test]
    fn quotes_read_once_end_where_each_one_does() {
        let mut rng = crate::testutil::Rng::new(1);
        for _ in 0..20_000 {
            let s: Vec<u8> = (0..rng.intn(14))
                .map(|_| b"\\\\''\"\r\na"[rng.intn(8)])
                .collect();
            let mut quotes = Quotes::default();
            for (i, _) in s.iter().enumerate().filter(|(_, c)| b"'\"".contains(c)) {
                let want = quote_end(&s, i).map(|end| {
                    let text = str::from_utf8(&s[i..end]).unwrap();
                    let text = text.replace("\\\r\n", "x").replace("\\\n", "x");
                    (end, text.contains(['\r', '\n']))
                });
                assert_eq!(quotes.end(&s, i), want, "{s:?} at {i}");
            }
        }
    }

    /// The closes that `raw_closes` keeps against a scan from each opening.
    #[test]
    fn a_raw_string_is_closed_when_its_last_close_is_after_it() {
        let mut rng = crate::testutil::Rng::new(1);
        for _ in 0..20_000 {
            let s: Vec<u8> = (0..rng.intn(24))
                .map(|_| b"RR\"\"\"(())a "[rng.intn(11)])
                .collect();
            let closes = raw_closes(&s);
            for i in 0..s.len() {
                if let Some((open, d)) = raw_open(&s, i) {
                    let last = closes.get(&s[d.clone()]);
                    assert_eq!(
                        last.is_some_and(|&p| p >= open),
                        raw_close(&s, open, &s[d]).is_some(),
                        "{s:?} at {i}"
                    );
                }
            }
        }
    }

    #[test]
    fn find_and_raw_open_give_the_first_match() {
        for (hay, needle) in [
            ("classclass", "class"),
            ("clas class", "class"),
            ("ccclass", "class"),
            ("clas", "class"),
            ("", "c"),
        ] {
            assert_eq!(find(hay.as_bytes(), needle.as_bytes()), hay.find(needle));
        }
        for open in ["R\"(", "u8R\"(", "uR\"(", "UR\"(", "LR\"("] {
            let at = raw_open(open.as_bytes(), 0).map(|(body, _)| body);
            assert_eq!(at, Some(open.len()), "{open}");
        }
        for no in ["\"(", "u8\"(", "xR\"(", "u8LR\"(", "R(\"", "R"] {
            assert!(raw_open(no.as_bytes(), 0).is_none(), "{no}");
        }
    }
}
