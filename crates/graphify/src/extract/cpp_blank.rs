//! D-140 (graphify-rs-0gc.78; upstream 0.9.126 #5550, #5551, #5581): the byte-length preserving
//! rewrites `extract_cpp` runs before parsing, beyond Go `blankCppExportMacros`: export macros
//! (`class API X`, `MYLIB_EXPORT int f();`) are blanked only in code, not in comments, strings or
//! raw strings, and a closed `/* */` inside a `#define` is blanked. Port of upstream
//! `_cpp_comment_and_literal_spans`, `_normalize_cpp_export_macros` (declaration half) and
//! `_normalize_cpp_directive_comments`. Newlines and line-splice backslashes are never touched.

use std::ops::Range;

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

/// `(?:u8|u|U|L)?R"delim(` at `i`: where the body starts and the delimiter.
fn raw_open(s: &[u8], i: usize) -> Option<(usize, Range<usize>)> {
    let rest = &s[i..];
    let skip = [&b"u8R\""[..], b"uR\"", b"UR\"", b"LR\"", b"R\""]
        .iter()
        .find(|p| rest.starts_with(p))?
        .len();
    let d0 = i + skip;
    let d1 = d0
        + s[d0..]
            .iter()
            .take_while(|c| !b" ()\\\t\x0b\x0c\r\n".contains(c))
            .count();
    (d1 - d0 <= 16 && s.get(d1) == Some(&b'(')).then_some((d1 + 1, d0..d1))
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
    Quote,
    Raw(Range<usize>),
    /// A directive line; the range is its name.
    Directive(Range<usize>),
}

/// The next token of upstream `_CPP_CONDITIONAL_TOKEN_RE` at or after `from`: `(start, end,
/// kind)`. A raw string ends at its opening; a block comment at its end or the end of the source.
fn next_tok(s: &[u8], from: usize) -> Option<(usize, usize, Kind)> {
    for i in from..s.len() {
        let c = s[i];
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
            && let Some(e) = quote_end(s, i)
        {
            return Some((i, e, Kind::Quote));
        }
        if i == 0 || s[i - 1] == b'\n' {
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
    let mut i = 0;
    while i < t.len() {
        let c = t[i];
        let tok = if let Some((open, d)) = raw_open(t, i) {
            raw_close(t, open, &t[d]).map(|e| (e, Kind::Quote))
        } else if c == b'"' || c == b'\'' {
            quote_end(t, i).map(|e| (e, Kind::Quote))
        } else if c.is_ascii_digit() && (i == 0 || !is_word(t[i - 1])) {
            Some((number_end(t, i), Kind::Num))
        } else if c == b'/' && t.get(i + 1) == Some(&b'/') {
            Some((line_end(t, i + 2), Kind::Line))
        } else if c == b'/' && t.get(i + 1) == Some(&b'*') {
            block_end(t, i).map(|e| (e, Kind::Block))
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
    let mut pos = 0;
    while let Some((start, end, kind)) = next_tok(s, pos) {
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
                    if !inside.iter().any(|&(a, b)| a <= at && at < b) {
                        pos = block_end(s, start + at).unwrap_or(s.len());
                        spans.push((start + at, pos));
                        break;
                    }
                    k = at + 2;
                }
            }
            Kind::Num => {}
            Kind::Quote => {
                // A literal across a bare line break is no literal: read on after its quote.
                let t = &s[start..end];
                let mut bad = false;
                let mut p = 0;
                while p < t.len() {
                    match t[p] {
                        b'\r' if t.get(p + 1) == Some(&b'\n') => {
                            bad |= p == 0 || t[p - 1] != b'\\';
                            p += 1;
                        }
                        b'\r' => bad = true,
                        b'\n' => bad |= p == 0 || t[p - 1] != b'\\',
                        _ => {}
                    }
                    p += 1;
                }
                if bad {
                    pos = start + 1;
                } else {
                    spans.push((start, end));
                }
            }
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

/// Blanks an export macro that leads a free-function or variable declaration (#5550):
/// `MYLIB_EXPORT uint64_t f(int);`, `extern FOO_API int n;`. Only names ending in `EXPORT` or
/// `_API` with a non-empty prefix match: `DWORD WINAPI run()` has the same shape the other way
/// round. `None` when nothing is blanked.
pub(crate) fn blank_decl_macros(src: &[u8]) -> Option<Vec<u8>> {
    let mut out: Option<Vec<u8>> = None;
    let mut ex = Excluded::new(src);
    let mut i = 0;
    while i < src.len() {
        if !is_word(src[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < src.len() && is_word(src[i]) {
            i += 1;
        }
        let w = &src[start..i];
        let pre = if w.ends_with(b"EXPORT") {
            w.len() - 6
        } else if w.ends_with(b"_API") {
            w.len() - 4
        } else {
            continue;
        };
        if pre == 0
            || !w[0].is_ascii_uppercase()
            || !w
                .iter()
                .all(|&c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
        {
            continue;
        }
        let ws = src[i..]
            .iter()
            .take_while(|c| b" \t\r\n".contains(c))
            .count();
        if ws == 0
            || !src
                .get(i + ws)
                .is_some_and(|&c| c == b'_' || c == b':' || c.is_ascii_alphabetic())
        {
            continue;
        }
        // `#define MYLIB_API ...` stays.
        let ls = src[..start]
            .iter()
            .rposition(|&c| c == b'\n')
            .map_or(0, |p| p + 1);
        if src[ls..start].trim_ascii_start().starts_with(b"#") {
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
    let mut pos = 0;
    while let Some((start, end, kind)) = next_tok(src, pos) {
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
