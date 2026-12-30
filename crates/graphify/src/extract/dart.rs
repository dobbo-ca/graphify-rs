//! Port of upstream 0.9.126 `extractors/dart.py`: the regexp-based extractor for `.dart`.
//! Tests: `src/extract/tests/dart.rs`.
//!
//! D-482: `part of` and a relative URI name a file by path alone ([`bind_files`] settles both
//! against the corpus). The bare-name stubs are rewired by `razor::rewire_injects`.

use crate::fasthash::{HashMap, HashSet};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use gostd::strings::trim_space;
use gostd::unicode::{is_letter, is_number};

use super::extract::Result;
use super::pascal::{grp, source_text};
use super::pascal_forms::{PyRe, mask, py_regex};
use crate::idutil::{make_id, normalize_id, salt_id};
use crate::model::{Confidence, Edge, Node, Relation, file_of, line, rel as rel_of};

macro_rules! re {
    ($($name:ident = $pat:expr;)*) => {
        $(static $name: LazyLock<PyRe> = LazyLock::new(|| py_regex($pat));)*
    };
}

re! {
    PART_OF = r#"(?m)^\s*part\s+of\s+['"]([^'"]+)['"]"#;
    CLASS = r"(?m)^\s*(?:(?:abstract|sealed|base|interface|final|mixin)\s+)*(?:class|mixin|enum|extension\s+type)\s+(\w+)";
    EXTENDS = r"^\s*(extends|on)\s+([a-zA-Z0-9_.]+)";
    COMMA_TYPE = r"^\s*,\s*([a-zA-Z0-9_.]+)";
    WITH = r"^\s*with\s+";
    IMPLEMENTS = r"^\s*implements\s+";
    BLOC_ON = r"\bon<(\w+)>\s*\(";
    EMIT = r"\b(?:emit|yield)\s*\(?\s*(?:const\s+)?([A-Z]\w*)\b";
    BLOC_ADD = r"\b(?:\w*[Bb]loc\w*|context\.read<\w+>\(\))\.add\(\s*(?:const\s+)?([A-Z]\w*)\b";
    REF_WATCH = r"\bref\.(?:watch|read|listen)\s*\(\s*(\w+)\b";
    BLOC_WIDGET = r"\bBloc(?:Builder|Listener|Consumer|Provider|Selector)\s*<\s*([a-zA-Z0-9_]+)\b";
    LOOKUP = r"\b(?:read|watch|select|of)\s*<([a-zA-Z0-9_]+)>";
    ANNOTATION = r"@(\w+)";
    FUNC = r"(?m)^\s*(?:factory\s+|static\s+|async\s+|external\s+|abstract\s+)?(?:\([^)]+\)|[a-zA-Z0-9_<>,.?]+)(?:\s+[a-zA-Z0-9_<>,.?]+){0,3}\s+(\w+)\s*\(";
    TYPEDEF = r"(?m)^\s*typedef\s+(\w+)\s*(?:<([^>]+)>)?\s*=\s*([^;]+);";
    LEGACY_TYPEDEF = r"(?m)^[ \t]*typedef[ \t]+(?:[\w<>,.?]+(?:\([^()\n]*\)[\w<>,.?]*)?[ \t]+)*?(\w+)[ \t]*(?:<[^>\n]+>)?[ \t]*\(";
    // RE2 has no `(?!Function\b)`: the parse that reads `Function(..)` as part of the return type.
    LEGACY_FUNCTION = r"^[ \t]*typedef[ \t]+(?:[\w<>,.?]+(?:\([^()\n]*\)[\w<>,.?]*)?[ \t]+)*?Function[\w<>,.?]*\([^()\n]*\)[\w<>,.?]*[ \t]+(?:[\w<>,.?]+(?:\([^()\n]*\)[\w<>,.?]*)?[ \t]+)*?(\w+)[ \t]*(?:<[^>\n]+>)?[ \t]*\(";
    NAMED_TYPE = r"(?s)^([\w.]+)\s*(?:<.*>)?\s*\??$";
    EXTENSION = r"(?m)^\s{0,4}extension\s+(?:(\w+)\s*(?:<[^>]+>)?\s+)?on\s+(\w+)";
    GENERIC_DECL = r"\b\w+\s*<([^>\n;]+)>\s*\(";
    VAR = r"(?m)^\s{0,2}(?:late\s+)?(?:(?:final|const|var)\s+)?(?:\([^)]+\)\s+|([a-zA-Z0-9_<>,.?]+(?:\s+[a-zA-Z0-9_<>,.?]+){0,3})\s+)?(?:(\w+)|(?:\w+\s*)?\(([^)]+)\))\s*(?:=|$|;)";
    VAR_KEYWORD = r"^\s*(?:late|final|const|var)\b";
    TYPEDEF_LINE = r"^\s*typedef\b";
    ANGLE_ENTRY = r"(?m)^\s*(?:typedef|extension)\s+\w+\s*<";
    METHOD = r"(?m)^\s{0,2}(?:factory\s+|static\s+|async\s+|external\s+|abstract\s+)?(?:\([^)]+\)|[a-zA-Z0-9_<>,.?]+)(?:\s+[a-zA-Z0-9_<>,.?]+){0,3}\s+(\w+(?:\.\w+)?)\s*\(";
    NAV_PATH = r#"\b(?:go|push|goNamed|pushNamed|replace|replaceNamed)\s*\(\s*(?:context\s*,\s*)?['"]([a-zA-Z0-9_/?=&%-]+)['"]"#;
    NAV_CONST = r"\b(?:go|push|goNamed|pushNamed|replace|replaceNamed)\s*\(\s*(?:context\s*,\s*)?([A-Z][a-zA-Z0-9_]*\.[a-zA-Z0-9_]+)";
    NAV_OBJECT = r"\b(?:push|replace)\s*\(\s*(?:context\s*,\s*)?.*?\b([A-Z]\w*(?:Route|Screen|Page))\b";
    GENERIC_CALL = r"\b\w+<([a-zA-Z0-9_.]+(?:<[a-zA-Z0-9_.,\s<>]+>)?)\s*>\s*\(";
    TYPE_PARAM = r"^\s*(?:covariant\s+)?([A-Za-z_]\w*)";
    DECL_BODY = r"^\s*(?:(?:async|sync)\*?\s*)?(?:\{|=>)";
    // A `class`, `mixin`, `enum` or `extension` before the `{` of a type body.
    TYPE_BODY = r"(?:^|[^\w$])(?:(?:class|mixin|enum)\s+[\w$]|extension(?:\s+[\w$]|\s*<))";
    DECL_PREFIX = r"(?:typedef|class|mixin|enum|extension\s+type)\s+$";
    EXPR_PREFIX = r"(?:\b(?:return|await|throw|yield|new|const|else)|[.=(\[,:?&|!+\-*/])$";
}

/// The quoted default URI (`'..'` or `".."`, groups 1 and 2) and the `if (...)` alternatives.
const CONDITION: &str = r#"if\s*\(\s*[\w.]+\s*(?:==\s*(?:'[^']*'|"[^"]*")\s*)?\)\s*"#;
static BRANCH: LazyLock<PyRe> =
    LazyLock::new(|| py_regex(&format!(r#"{CONDITION}(?:'([^'"]+)'|"([^'"]+)")"#)));
static DIRECTIVES: LazyLock<[PyRe; 2]> = LazyLock::new(|| {
    ["import", "export"].map(|kind| {
        py_regex(&format!(
            r#"(?m)^\s*{kind}\s+(?:'([^'"]+)'|"([^'"]+)")((?:\s*{CONDITION}(?:'[^']*'|"[^"]*"))*)"#
        ))
    })
});

const BUILTINS: [&str; 8] = [
    "String", "int", "double", "bool", "num", "dynamic", "Object", "void",
];
const CONTAINERS: [&str; 6] = ["String", "List", "Map", "Set", "Future", "Stream"];
const KEYWORDS: [&str; 6] = ["if", "for", "while", "switch", "catch", "return"];

/// The words no type can be named: in a function body, one before a name starts a statement.
const NON_TYPE_WORDS: &str = "assert break case catch class const continue default do else enum \
    extends false final finally for if in is new null rethrow return super switch this throw true \
    try var void while with abstract as covariant deferred export extension external factory get \
    implements import interface late library mixin operator part required set static typedef \
    await yield";

/// Whether the `ty` of a typed local of a function body names a type.
fn names_a_type(ty: &str) -> bool {
    let word = ty.split('<').next().unwrap_or("");
    let word = trim_space(word.rsplit('.').next().unwrap_or("")).trim_end_matches('?');
    word.starts_with(|c: char| c == '_' || is_letter(c))
        && word
            .chars()
            .all(|c| c == '_' || is_letter(c) || is_number(c))
        && !NON_TYPE_WORDS.split(' ').any(|w| w == word)
}

/// A builtin scalar or collection: no type of the corpus.
fn is_collection_or_builtin(name: &str) -> bool {
    BUILTINS.contains(&name) || matches!(name, "List" | "Map" | "Set")
}

fn is_emitted(name: &str) -> bool {
    !CONTAINERS.contains(&name) && name != "Object"
}

fn type_params(raw: &str) -> HashSet<String> {
    let (mut angle, mut paren, mut from) = (0, 0, 0);
    let mut parts = Vec::new();
    for (i, c) in raw.bytes().enumerate() {
        match c {
            b'<' => angle += 1,
            b'>' if angle > 0 => angle -= 1,
            b'(' => paren += 1,
            b')' if paren > 0 => paren -= 1,
            b',' if angle == 0 && paren == 0 => {
                parts.push(&raw[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&raw[from..]);
    parts
        .iter()
        .filter_map(|p| {
            let m = TYPE_PARAM.find_submatch_index(p)?;
            Some(grp(p, &m, 1).to_string())
        })
        .collect()
}

/// Splits at the commas outside `<...>`; the parts trimmed, the empty ones dropped.
fn split_types(text: &str) -> Vec<&str> {
    let (mut depth, mut from) = (0i32, 0);
    let mut parts = Vec::new();
    for (i, c) in text.bytes().enumerate() {
        match c {
            b'<' => depth += 1,
            b'>' => depth -= 1,
            b',' if depth == 0 => {
                parts.push(&text[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[from..]);
    parts
        .iter()
        .map(|p| trim_space(p))
        .filter(|p| !p.is_empty())
        .collect()
}

/// The index just after the `)` that matches the one at `open`.
fn matching_paren(text: &[u8], open: usize) -> Option<usize> {
    let (mut depth, mut dq, mut sq, mut escape) = (0i32, false, false, false);
    for (i, &c) in text.iter().enumerate().skip(open) {
        match c {
            _ if escape => escape = false,
            b'\\' => escape = true,
            b'"' if !sq => dq = !dq,
            b'\'' if !dq => sq = !sq,
            b'(' if !dq && !sq => depth += 1,
            b')' if !dq && !sq => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// The index just after the `}` that matches the first `{` from `start`, else the length.
fn matching_brace(text: &[u8], start: usize) -> usize {
    let n = text.len();
    let Some(first) = text[start..].iter().position(|&c| c == b'{') else {
        return n;
    };
    let (mut count, mut dq, mut sq, mut escape) = (1, false, false, false);
    let mut i = start + first + 1;
    while i < n {
        let c = text[i];
        if escape {
            escape = false;
        } else if c == b'\\' {
            escape = true;
        } else if (text[i..].starts_with(b"\"\"\"") && !sq)
            || (text[i..].starts_with(b"'''") && !dq)
        {
            let quote = &text[i..i + 3];
            match text[i + 3..].windows(3).position(|w| w == quote) {
                Some(at) => i += at + 6,
                None => i = n,
            }
            continue;
        } else if c == b'"' && !sq {
            dq = !dq;
        } else if c == b'\'' && !dq {
            sq = !sq;
        } else if !dq && !sq {
            if c == b'{' {
                count += 1;
            } else if c == b'}' {
                count -= 1;
                if count == 0 {
                    return i + 1;
                }
            }
        }
        i += 1;
    }
    n
}

/// The end of the `<..>` or `(..)` that opens at `open`, and whether it closes.
fn balanced(text: &str, open: usize, pair: [u8; 2]) -> (usize, bool) {
    let mut depth = 1;
    let mut i = open + 1;
    let b = text.as_bytes();
    while i < b.len() && depth > 0 {
        if b[i] == pair[0] {
            depth += 1;
        } else if b[i] == pair[1] {
            depth -= 1;
        }
        i += 1;
    }
    (i, depth == 0)
}

/// The generic arguments at the start of `text`, and what follows them.
fn generic_args(text: &str) -> (Option<&str>, &str) {
    if !trim_space(text).starts_with('<') {
        return (None, text);
    }
    let open = text.find('<').unwrap_or(0);
    match balanced(text, open, *b"<>") {
        (end, true) => (Some(&text[open + 1..end - 1]), &text[end..]),
        _ => (None, text),
    }
}

/// The first `n` characters of `text`.
fn head(text: &str, n: usize) -> &str {
    text.char_indices().nth(n).map_or(text, |(i, _)| &text[..i])
}

/// The last bytes of `prefix` without its trailing white space, which stays as one blank.
/// The patterns for a prefix end at `$`: a longer look makes a minified line quadratic.
fn tail_of(prefix: &str) -> String {
    let trimmed = prefix.trim_end_matches(gostd::unicode::is_space);
    let mut from = trimmed.len().saturating_sub(64);
    while !trimmed.is_char_boundary(from) {
        from += 1;
    }
    let blank = if trimmed.len() < prefix.len() {
        " "
    } else {
        ""
    };
    format!("{}{blank}", &trimmed[from..])
}

/// The comments: the matches that open with `/` of upstream's alternation of `"""..."""`,
/// `'''...'''`, `"..."`, `'...'`, `/*...*/` and `//...`. By hand: the pattern reads to the end of
/// the file at every string after an unclosed `/*`.
pub(crate) fn comments(s: &[u8]) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    // What is known not to close: any `/*`, any triple quote, and each quote before `dead`.
    let (mut no_block, mut no_triple, mut dead) = (false, [false; 2], [0; 2]);
    let mut i = 0;
    while i < s.len() {
        match (s[i], s.get(i + 1)) {
            (q @ (b'"' | b'\''), _) => {
                let k = usize::from(q == b'\'');
                if s[i..].starts_with(&[q; 3]) && !no_triple[k] {
                    if let Some(end) = triple_end(s, i + 3, q) {
                        i = end;
                        continue;
                    }
                    no_triple[k] = true;
                }
                if i >= dead[k] {
                    match string_end(s, i + 1, q) {
                        Ok(end) => {
                            i = end;
                            continue;
                        }
                        Err(at) => dead[k] = at,
                    }
                }
            }
            (b'/', Some(b'/')) => {
                let end = s[i..].iter().position(|&c| c == b'\n');
                let end = end.map_or(s.len(), |n| i + n);
                found.push((i, end));
                i = end;
                continue;
            }
            (b'/', Some(b'*')) if !no_block => {
                if let Some(n) = s[i + 2..].windows(2).position(|w| w == b"*/") {
                    found.push((i, i + n + 4));
                    i += n + 4;
                    continue;
                }
                no_block = true;
            }
            _ => {}
        }
        i += 1;
    }
    found
}

/// The end of the string that `q` closes from `from`, else where the search stopped: the end of
/// the text, or a `\` before a newline.
fn string_end(s: &[u8], from: usize, q: u8) -> std::result::Result<usize, usize> {
    let mut i = from;
    while i < s.len() {
        match s[i] {
            c if c == q => return Ok(i + 1),
            b'\\' if matches!(s.get(i + 1), None | Some(b'\n')) => return Err(i),
            b'\\' => i += 2,
            _ => i += 1,
        }
    }
    Err(s.len())
}

/// The end of the triple-quoted string from `from`: the first unescaped `qqq`, else (as the
/// pattern backtracks) the last escaped one.
fn triple_end(s: &[u8], from: usize, q: u8) -> Option<usize> {
    let (mut i, mut escaped) = (from, None);
    while i < s.len() {
        if s[i..].starts_with(&[q; 3]) {
            return Some(i + 3);
        }
        if s[i] == b'\\' && !matches!(s.get(i + 1), None | Some(b'\n')) {
            if s[i + 1..].starts_with(&[q; 3]) {
                escaped = Some(i + 4);
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    escaped
}

/// `code` with every string literal blanked, same offsets. By a stack: `${...}` nests strings.
fn without_strings(src: &str) -> String {
    let code = src.as_bytes();
    let mut out = code.to_vec();
    // Each open string: its quote, 1 or 3 of them, raw, and the braces open in its `${`.
    let mut open: Vec<(u8, usize, bool, usize)> = Vec::new();
    let mut i = 0;
    while i < code.len() {
        let c = code[i];
        let string = open.last().copied();
        let mut next = i + 1;
        if let Some((q, len, raw, 0)) = string {
            if c == b'\\' && !raw {
                next = i + 2;
            } else if code[i..].starts_with(&[q; 3][..len]) {
                next = i + len;
                open.pop();
            } else if c == b'\n' && len == 1 {
                // Left open: the newline ends it, and is read again outside.
                open.pop();
                continue;
            } else if !raw && code[i..].starts_with(b"${") {
                next = i + 2;
                if let Some(s) = open.last_mut() {
                    s.3 = 1;
                }
            }
        } else if c == b'"' || c == b'\'' {
            let len = if code[i..].starts_with(&[c; 3]) { 3 } else { 1 };
            let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$';
            let raw = i > 0 && code[i - 1] == b'r' && !(i > 1 && ident(code[i - 2]));
            next = i + len;
            open.push((c, len, raw, 0));
        } else if let Some(s) = open.last_mut() {
            match c {
                b'{' => s.3 += 1,
                b'}' => s.3 -= 1,
                _ => {}
            }
        }
        if string.is_some() || !open.is_empty() {
            let end = next.min(code.len());
            out[i..end].fill(b' ');
        }
        i = next;
    }
    // A string is blanked whole, so no character is cut.
    String::from_utf8(out).unwrap_or_default()
}

/// The outermost `{...}` that are no type bodies, in order: what they hold are statements, though
/// a top-level function's sit at a declaration's indent. None if the brackets do not balance, so
/// that the indent alone decides.
fn body_spans(masked: &str) -> Vec<(usize, usize)> {
    let code = without_strings(masked);
    let mut spans = Vec::new();
    // Each open brace: whether a type body, and the `(` and `[` open around it.
    let mut stack: Vec<(bool, usize)> = Vec::new();
    // `boundary`: just past the last `;`, or `{` or `}` outside parentheses.
    let (mut bodies, mut from, mut boundary, mut parens) = (0, 0, 0, 0);
    for (i, c) in code.bytes().enumerate() {
        match c {
            b'(' | b'[' => parens += 1,
            b')' | b']' if parens == 0 => return Vec::new(),
            b')' | b']' => parens -= 1,
            b';' => boundary = i + 1,
            b'{' => {
                // Each search starts after the last one ended, so together they are linear.
                let is_type =
                    parens == 0 && bodies == 0 && TYPE_BODY.raw().match_string(&code[boundary..i]);
                if !is_type {
                    if bodies == 0 {
                        from = i;
                    }
                    bodies += 1;
                }
                stack.push((is_type, parens));
                if parens == 0 {
                    boundary = i + 1;
                }
                parens = 0;
            }
            b'}' => {
                let Some((is_type, outer)) = stack.pop().filter(|_| parens == 0) else {
                    return Vec::new();
                };
                parens = outer;
                if !is_type {
                    bodies -= 1;
                    if bodies == 0 {
                        spans.push((from, i + 1));
                    }
                }
                if parens == 0 {
                    boundary = i + 1;
                }
            }
            _ => {}
        }
    }
    if stack.is_empty() && parens == 0 {
        spans
    } else {
        Vec::new()
    }
}

/// What the line-anchored patterns may re-read: a `[^)]+` or `[^>]+` they enter stays alive past
/// the matches behind it, and each of those reads on to the closer. So the sum, over the brackets
/// they can enter, of the bytes to the closer: a `(` where only a declaration's words stand since
/// a line indented at most 2 (or after such a `(..)`), and the `<` of a `typedef` or `extension`.
/// No other bracket counts.
fn rereads(masked: &[u8]) -> usize {
    let len = masked.len();
    let at = |close: u8| -> Vec<usize> { (0..len).filter(|&i| masked[i] == close).collect() };
    let (parens, angles) = (at(b')'), at(b'>'));
    let span = |closers: &[usize], from| next_at(closers, from).unwrap_or(len) - from;
    let mut sum = ANGLE_ENTRY
        .raw()
        .find_all_submatch_index(masked, -1)
        .iter()
        .map(|m| span(&angles, m[0].unwrap_or_default().1))
        .fold(0, usize::saturating_add);
    // `live`: the patterns may stand before a `(`; `entered`: they are inside one.
    let (mut live, mut entered) = (true, false);
    for (i, &c) in masked.iter().enumerate() {
        match c {
            b'\n' => {
                let indent = masked[i + 1..].iter().take(3);
                live |= indent.take_while(|&&c| c == b' ' || c == b'\t').count() <= 2;
            }
            b'(' if live => {
                sum = sum.saturating_add(span(&parens, i));
                (live, entered) = (false, true);
            }
            b')' if entered => (live, entered) = (true, false),
            b'_' | b'<' | b'>' | b',' | b'.' | b'?' | b' ' | b'\t' | b'\x0c' => {}
            _ if c.is_ascii_alphanumeric() => {}
            _ => live = false,
        }
    }
    sum
}

/// The first of the sorted offsets `at` that is not before `from`.
fn next_at(at: &[usize], from: usize) -> Option<usize> {
    at.get(at.partition_point(|&i| i < from)).copied()
}

fn offsets(text: &str, pat: impl Fn(char) -> bool) -> Vec<usize> {
    text.match_indices(pat).map(|(i, _)| i).collect()
}

/// `path` of `part of` or a relative URI, against the directory of `rel`.
fn library_path(rel: &str, path: &str) -> String {
    gostd::filepath::join(&[&gostd::filepath::dir(rel), path])
}

struct Dart<'a> {
    rel: &'a str,
    /// The file without its comments, and its [`mask`] (same offsets) for the regexps.
    text: String,
    masked: String,
    newlines: Vec<usize>,
    /// The offsets of each `;`, each `{` or `;`, each `=>` and each `)`: searched once, as a
    /// search per declaration is quadratic when there is none ahead.
    semis: Vec<usize>,
    stops: Vec<usize>,
    arrows: Vec<usize>,
    parens: Vec<usize>,
    /// [`body_spans`].
    bodies: Vec<(usize, usize)>,
    res: Result,
    seen: HashSet<String>,
    /// The extents of each type parameter; [`Dart::index_type_spans`] sorts them.
    type_spans: HashMap<String, Vec<(usize, usize)>>,
    /// The bytes the bracket matchers walked, and the most they may.
    scanned: usize,
    budget: usize,
}

type Groups = Vec<Option<(usize, usize)>>;

impl Dart<'_> {
    fn line_at(&self, offset: usize) -> i64 {
        self.newlines.partition_point(|&i| i < offset) as i64 + 1
    }

    /// Every match of `re` in `from..to`, with offsets into the whole text.
    fn find(&self, re: &PyRe, from: usize, to: usize) -> Vec<Groups> {
        let mut all = re
            .raw()
            .find_all_submatch_index(&self.masked.as_bytes()[from..to], -1);
        for g in all.iter_mut().flat_map(|m| m.iter_mut()).flatten() {
            *g = (g.0 + from, g.1 + from);
        }
        all
    }

    fn all(&self, re: &PyRe) -> Vec<Groups> {
        self.find(re, 0, self.masked.len())
    }

    fn get(&self, m: &Groups, g: usize) -> String {
        grp(&self.text, m, g).to_string()
    }

    fn start(m: &Groups, g: usize) -> usize {
        m.get(g).copied().flatten().map_or(0, |s| s.0)
    }

    fn node(&mut self, id: &str, label: &str, file_type: &str, source_file: &str, n: Option<i64>) {
        if self.seen.insert(id.to_string()) {
            self.res.nodes.push(Node {
                id: id.into(),
                label: label.into(),
                file_type: file_type.into(),
                source_file: source_file.into(),
                source_location: n.map(|n| line(n).to_string()).unwrap_or_default().into(),
                ..Node::default()
            });
        }
    }

    /// A name the file does not declare: a node with no source file.
    fn stub(&mut self, name: &str) -> String {
        let id = make_id(&[name]);
        self.node(&id, name, "code", "", None);
        id
    }

    fn edge(&mut self, source: &str, target: &str, relation: Relation, n: i64) {
        self.res.edges.push(Edge {
            source: source.into(),
            target: target.into(),
            relation,
            confidence: Confidence::EXTRACTED,
            confidence_score: 1.0,
            weight: 1.0,
            source_file: file_of(self.rel),
            source_location: line(n),
            ..Edge::default()
        });
    }

    /// A declaration of this file, which `file_id` defines.
    fn define(&mut self, file_id: &str, id: &str, label: &str, n: i64) {
        let rel = self.rel;
        self.node(id, label, "code", rel, Some(n));
        self.edge(file_id, id, rel_of("defines"), n);
    }

    /// `ref.watch(p)` and the like: an edge from `from` to the stub of each captured name.
    fn refs(
        &mut self,
        re: &PyRe,
        body: (usize, usize),
        from: &str,
        relation: Relation,
        keep: impl Fn(&str) -> bool,
    ) {
        for m in self.find(re, body.0, body.1) {
            let name = self.get(&m, 1);
            if keep(&name) {
                let id = self.stub(&name);
                let n = self.line_at(Self::start(&m, 1));
                self.edge(from, &id, relation, n);
            }
        }
    }

    fn type_span(&mut self, from: usize, to: usize, params: HashSet<String>) {
        for name in params {
            self.type_spans.entry(name).or_default().push((from, to));
        }
    }

    /// Sorts each name's extents, each end raised to the furthest so far.
    fn index_type_spans(&mut self) {
        for spans in self.type_spans.values_mut() {
            spans.sort();
            let mut max = 0;
            for (_, to) in spans {
                max = max.max(*to);
                *to = max;
            }
        }
    }

    fn active_type_params(&self, offset: usize, name: &str) -> bool {
        self.type_spans.get(name).is_some_and(|spans| {
            let i = spans.partition_point(|&(from, _)| from <= offset);
            i > 0 && offset < spans[i - 1].1
        })
    }

    /// Where the body of the declaration at `start` opens: the first `{`, unless a `;` or (for
    /// `arrow`) a `=>` comes first.
    fn body(&self, start: usize, arrow: bool) -> Option<usize> {
        let brace = next_at(&self.stops, start)?;
        let arrowed = arrow && next_at(&self.arrows, start).is_some_and(|a| a < brace);
        (self.text.as_bytes()[brace] == b'{' && !arrowed).then_some(brace)
    }

    fn in_body(&self, offset: usize) -> bool {
        let i = self.bodies.partition_point(|&(from, _)| from < offset);
        i > 0 && offset < self.bodies[i - 1].1
    }

    /// [`matching_brace`], or nothing once the budget is spent.
    /// ponytail: unclosed braces make every body run to the end of the file, which is
    /// quadratic; real bodies add up to a few times the file, far below the budget.
    fn block_end(&mut self, from: usize) -> Option<usize> {
        if self.scanned > self.budget {
            return None;
        }
        let end = matching_brace(self.text.as_bytes(), from);
        self.scanned += end - from;
        Some(end)
    }

    /// [`matching_paren`], charged to the same budget.
    fn paren_end(&mut self, open: usize) -> Option<usize> {
        if self.scanned > self.budget {
            return None;
        }
        let end = matching_paren(self.text.as_bytes(), open);
        self.scanned += end.unwrap_or(self.text.len()) - open;
        end
    }

    /// Whether the `name<TypeArgs>(` at `from..to` starts a declaration rather than an invocation.
    fn is_generic_declaration(&mut self, from: usize, to: usize) -> bool {
        let line_start = self.newlines.partition_point(|&i| i < from);
        let line_start = line_start
            .checked_sub(1)
            .map_or(0, |i| self.newlines[i] + 1);
        let prefix = tail_of(&self.text[line_start..from]);
        if DECL_PREFIX.match_string(&prefix) {
            return true;
        }
        let prefix = trim_space(&prefix);
        if prefix.ends_with('.') {
            return false;
        }
        let Some(after) = self.paren_end(to - 1) else {
            return false;
        };
        // The masked tail: `match_string` would mask the rest of the file at every match.
        if DECL_BODY.raw().match_string(&self.masked[after..]) {
            return true;
        }
        self.text[after..]
            .trim_start_matches(gostd::unicode::is_space)
            .starts_with(';')
            && !prefix.is_empty()
            && !EXPR_PREFIX.match_string(prefix)
    }

    /// 1. Classes, mixins and enums, their supertypes and what their bodies use.
    fn classes(&mut self, stem: &str, file_id: &str) {
        for m in self.all(&CLASS) {
            let name = self.get(&m, 1);
            let n = self.line_at(Self::start(&m, 1));
            let class_id = make_id(&[stem, &name]);
            self.define(file_id, &class_id, &name, n);

            let (start, end) = m[0].unwrap_or_default();
            let after = head(&self.text[end..], 500).to_string();
            let mut rest = after.as_str();
            let mut params = HashSet::default();
            if rest
                .trim_start_matches(gostd::unicode::is_space)
                .starts_with('<')
            {
                let open = rest.find('<').unwrap_or(0);
                let (i, closed) = balanced(rest, open, *b"<>");
                if closed {
                    params = type_params(&rest[open + 1..i - 1]);
                }
                rest = &rest[i..];
            }
            if rest
                .trim_start_matches(gostd::unicode::is_space)
                .starts_with('(')
            {
                let open = rest.find('(').unwrap_or(0);
                rest = &rest[balanced(rest, open, *b"()").0..];
            }
            let cut = rest.find('{').or_else(|| rest.find(';'));
            let mut header = &rest[..cut.unwrap_or(rest.len())];

            let mut bases: Vec<(&str, Option<&str>)> = Vec::new();
            if let Some(e) = EXTENDS.find_submatch_index(header) {
                let on = grp(header, &e, 1) == "on";
                let base = grp(header, &e, 2);
                let (generics, tail) = generic_args(&header[e[0].unwrap_or_default().1..]);
                header = tail;
                bases.push((base, generics));
                while on && let Some(c) = COMMA_TYPE.find_submatch_index(header) {
                    let base = grp(header, &c, 1);
                    let (generics, tail) = generic_args(&header[c[0].unwrap_or_default().1..]);
                    header = tail;
                    bases.push((base, generics));
                }
            }
            let mut mixins = Vec::new();
            if let Some((_, end)) = WITH.find_string_index(header) {
                let tail = &header[end..];
                let (list, next) = tail.split_at(tail.find("implements").unwrap_or(tail.len()));
                mixins = split_types(list);
                header = next;
            }
            let interfaces = IMPLEMENTS
                .find_string_index(header)
                .map_or_else(Vec::new, |(_, end)| split_types(&header[end..]));

            for (base, generics) in bases {
                let id = self.stub(base);
                self.edge(&class_id, &id, Relation::INHERITS, n);
                for arg in generics.map_or_else(Vec::new, split_types) {
                    let arg = trim_space(arg.split('<').next().unwrap_or(""));
                    if !arg.is_empty() && !BUILTINS.contains(&arg) && !params.contains(arg) {
                        let id = self.stub(arg);
                        self.edge(&class_id, &id, Relation::REFERENCES, n);
                    }
                }
            }
            for (list, relation) in [
                (mixins, rel_of("mixes_in")),
                (interfaces, Relation::IMPLEMENTS),
            ] {
                for t in list {
                    let id = self.stub(trim_space(t.split('<').next().unwrap_or("")));
                    self.edge(&class_id, &id, relation, n);
                }
            }

            let Some(brace) = self.body(start, false) else {
                continue;
            };
            let Some(end) = self.block_end(start) else {
                return;
            };
            let body = (brace, end);
            if !params.is_empty() {
                self.type_span(body.0, body.1, params.clone());
            }
            let id = class_id.as_str();
            self.refs(&BLOC_ON, body, id, Relation::CALLS, |_| true);
            self.refs(&EMIT, body, id, Relation::CALLS, is_emitted);
            self.refs(&BLOC_ADD, body, id, Relation::CALLS, is_emitted);
            self.refs(&REF_WATCH, body, id, Relation::REFERENCES, |_| true);
            self.refs(&BLOC_WIDGET, body, id, Relation::REFERENCES, |t| {
                !BUILTINS.contains(&t)
            });
            self.refs(&LOOKUP, body, id, Relation::REFERENCES, |t| {
                !BUILTINS.contains(&t) && !params.contains(t)
            });
        }
    }

    /// 2. An annotation configures the next declaration.
    fn annotations(&mut self, stem: &str) {
        let mut used = 0;
        for am in self.all(&ANNOTATION) {
            // Upstream's optional `(..)`, by a search for the `)`: in the pattern it is
            // quadratic on many unclosed `@a(`.
            let (start, mut from) = am[0].unwrap_or_default();
            if start < used {
                continue;
            }
            if self.text[from..].starts_with('(')
                && let Some(close) = next_at(&self.parens, from)
            {
                from = close + 1;
            }
            used = from;
            let annotation = self.get(&am, 1);
            if matches!(
                annotation.as_str(),
                "override" | "deprecated" | "required" | "protected" | "mustCallSuper"
            ) {
                continue;
            }
            let to = from + head(&self.text[from..], 300).len();
            let class = self.find(&CLASS, from, to).into_iter().next();
            let func = self.find(&FUNC, from, to).into_iter().next();
            let at = |m: &Option<Groups>| m.as_ref().map_or(to, |m| Self::start(m, 0));
            let (class_at, func_at) = (at(&class), at(&func));
            let is_class = class.is_some() && (func.is_none() || class_at < func_at);
            let Some(m) = (if is_class { class } else { func }) else {
                continue;
            };
            let between = &self.text[from..class_at.min(func_at)];
            if between.contains([';', '}', '{']) {
                continue;
            }
            let name = self.get(&m, 1);
            let target = make_id(&[stem, &name]);
            let n = self.line_at(Self::start(&am, 1));
            let lower = gostd::strings::to_lower(&annotation);
            let id = make_id(&["annotation", &lower]);
            self.node(&id, &format!("@{annotation}"), "concept", "", None);
            self.edge(&target, &id, rel_of("configures"), n);
            if lower == "riverpod" {
                let mut provider = name.clone();
                if is_class && !provider.is_empty() {
                    let first = provider.remove(0);
                    provider.insert_str(0, &gostd::strings::to_lower(&first.to_string()));
                }
                provider.push_str("Provider");
                let id = make_id(&[&provider]);
                let rel = self.rel;
                self.node(&id, &provider, "concept", rel, Some(n));
                self.edge(&target, &id, rel_of("defines"), n);
            }
        }
    }

    /// 2.5. Typedefs, both forms; only an alias of a plain named type references it.
    fn typedefs(&mut self, stem: &str, file_id: &str) {
        if !self.text.contains("typedef") {
            return;
        }
        for (re, legacy) in [(&TYPEDEF, false), (&LEGACY_TYPEDEF, true)] {
            for mut m in self.all(re) {
                if legacy && self.get(&m, 1) == "Function" {
                    let start = Self::start(&m, 0);
                    let end = self.text[start..]
                        .find('\n')
                        .map_or(self.text.len(), |i| start + i);
                    match self.find(&LEGACY_FUNCTION, start, end).pop() {
                        Some(other) if self.get(&other, 1) != "Function" => m = other,
                        _ => continue,
                    }
                }
                let name = self.get(&m, 1);
                let n = self.line_at(Self::start(&m, 1));
                let id = make_id(&[stem, &name]);
                if self.seen.contains(&id) {
                    continue;
                }
                self.define(file_id, &id, &name, n);
                if legacy {
                    continue;
                }
                let params = type_params(&self.get(&m, 2));
                let value = self.get(&m, 3);
                let value = trim_space(&value);
                let Some(named) = NAMED_TYPE.find_submatch_index(value) else {
                    continue;
                };
                let ty = grp(value, &named, 1).rsplit('.').next().unwrap_or("");
                if !ty.is_empty()
                    && !is_collection_or_builtin(ty)
                    && ty != "Function"
                    && !params.contains(ty)
                {
                    let target = self.stub(ty);
                    self.edge(&id, &target, Relation::REFERENCES, n);
                }
            }
        }
    }

    /// 3. Extensions, named or `extension on T`.
    fn extensions(&mut self, stem: &str, file_id: &str) {
        for m in self.all(&EXTENSION) {
            let name = self.get(&m, 1);
            let on = self.get(&m, 2);
            let n = self.line_at(Self::start(&m, 2));
            let (id, label) = if name.is_empty() {
                let id = make_id(&[stem, &format!("{stem}_anonymous_extension")]);
                (id, format!("Extension on {on}"))
            } else {
                (make_id(&[stem, &name]), name)
            };
            self.define(file_id, &id, &label, n);
            let target = self.stub(&on);
            self.edge(&id, &target, rel_of("extends"), n);
        }
    }

    /// The type parameters of each generic declaration, over its extent.
    fn generic_declarations(&mut self) {
        for m in self.all(&GENERIC_DECL) {
            let (from, to) = m[0].unwrap_or_default();
            if !self.is_generic_declaration(from, to) {
                continue;
            }
            let params = type_params(&self.get(&m, 1));
            let Some(after) = self.paren_end(to - 1) else {
                continue;
            };
            if params.is_empty() {
                continue;
            }
            let block = DECL_BODY
                .raw()
                .find_string_index(&self.masked[after..])
                .is_some_and(|(_, end)| self.masked[after..after + end].ends_with('{'));
            let end = if block {
                let Some(end) = self.block_end(after) else {
                    return;
                };
                end
            } else {
                next_at(&self.semis, after).map_or(self.text.len(), |i| i + 1)
            };
            self.type_span(from, end, params);
        }
    }

    /// 4. Top-level and member variables.
    fn variables(&mut self, stem: &str, file_id: &str) {
        for m in self.all(&VAR) {
            let (start, end) = m[0].unwrap_or_default();
            let whole = &self.text[start..end];
            let ty = self.get(&m, 1);
            if (!VAR_KEYWORD.match_string(whole) && ty.is_empty())
                || TYPEDEF_LINE.match_string(whole)
            {
                continue;
            }
            let name = self.get(&m, 2);
            // A local is no declaration of the file; its type is still one the file uses.
            let local = self.in_body(Self::start(&m, if name.is_empty() { 3 } else { 2 }));
            if local && (name.is_empty() || !names_a_type(&ty)) {
                continue;
            }
            if !name.is_empty() {
                if KEYWORDS.contains(&name.as_str()) {
                    continue;
                }
                let n = self.line_at(Self::start(&m, 2));
                if !local {
                    self.define(file_id, &make_id(&[stem, &name]), &name, n);
                }
                if !ty.is_empty() && !is_collection_or_builtin(&ty) {
                    let clean = ty.split('<').next().unwrap_or("");
                    let clean = trim_space(clean.rsplit('.').next().unwrap_or(""));
                    if !self.active_type_params(Self::start(&m, 1), clean) {
                        let id = self.stub(clean);
                        self.edge(file_id, &id, Relation::REFERENCES, n);
                    }
                }
                continue;
            }
            let n = self.line_at(Self::start(&m, 3));
            for name in self.get(&m, 3).split(',') {
                let name = trim_space(name.rsplit(':').next().unwrap_or(""));
                let mut chars = name.chars();
                if chars
                    .next()
                    .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
                    && chars.all(|c| c == '_' || is_letter(c) || is_number(c))
                    && !KEYWORDS.contains(&name)
                {
                    self.define(file_id, &make_id(&[stem, name]), name, n);
                }
            }
        }
    }

    /// 5. Top-level and member functions, and what their bodies use.
    fn methods(&mut self, stem: &str, file_id: &str) {
        let mut found: Vec<(usize, usize, String)> = Vec::new();
        for m in self.all(&METHOD) {
            let (start, end) = m[0].unwrap_or_default();
            // The second: a statement, e.g. `return f(x);`.
            if TYPEDEF_LINE.match_string(&self.text[start..end]) || self.in_body(Self::start(&m, 1))
            {
                continue;
            }
            let raw = self.get(&m, 1);
            let name = raw.rsplit('.').next().unwrap_or("");
            if KEYWORDS.contains(&name)
                || matches!(name, "void" | "dynamic" | "final" | "const" | "get" | "set")
                || name.starts_with(|c: char| c.is_ascii_uppercase())
            {
                continue;
            }
            found.push((start, Self::start(&m, 1), name.to_string()));
        }
        // `_dispose` and `dispose` fold to one id: a unique public name keeps it, every other
        // spelling is salted (D-040). A private `_Upper` is a constructor call, in no group.
        let mut groups: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
        for (_, _, name) in &found {
            let private_type = name.starts_with('_')
                && name
                    .trim_start_matches('_')
                    .starts_with(|c: char| c.is_ascii_uppercase());
            if !normalize_id(name).is_empty() && !private_type {
                groups
                    .entry(make_id(&[stem, name]))
                    .or_default()
                    .insert(name);
            }
        }
        // The one public spelling of each group that several spellings share.
        let keepers: HashMap<&str, Option<&str>> = groups
            .iter()
            .filter(|(_, names)| names.len() > 1)
            .map(|(id, names)| {
                let mut public = names.iter().filter(|s| !s.starts_with('_'));
                let keeper = public.next().filter(|_| public.next().is_none());
                (id.as_str(), keeper.copied())
            })
            .collect();
        for (start, at, name) in &found {
            let n = self.line_at(*at);
            let mut id = make_id(&[stem, name]);
            if let Some(keeper) = keepers.get(id.as_str())
                && *keeper != Some(name.as_str())
            {
                id = salt_id(&id, name);
            }
            self.define(file_id, &id, name, n);
            let Some(brace) = self.body(*start, true) else {
                continue;
            };
            let Some(end) = self.block_end(*start) else {
                return;
            };
            let body = (brace, end);
            self.refs(&REF_WATCH, body, &id, Relation::REFERENCES, |_| true);
            self.refs(&BLOC_ADD, body, &id, Relation::CALLS, is_emitted);
            for m in self.find(&LOOKUP, body.0, body.1) {
                let t = self.get(&m, 1);
                if !BUILTINS.contains(&t.as_str()) && !self.active_type_params(brace, &t) {
                    let target = self.stub(&t);
                    let n = self.line_at(Self::start(&m, 1));
                    self.edge(&id, &target, Relation::REFERENCES, n);
                }
            }
            for re in [&NAV_PATH, &NAV_CONST] {
                for m in self.find(re, body.0, body.1) {
                    let route = self.get(&m, 1);
                    let target =
                        make_id(&["route", &route.replace(['/', '?', '=', '&', '.'], "_")]);
                    let label = if std::ptr::eq(re, &NAV_PATH) {
                        format!("Route {route}")
                    } else {
                        route
                    };
                    self.node(&target, &label, "concept", "", None);
                    let n = self.line_at(Self::start(&m, 1));
                    self.edge(&id, &target, rel_of("navigates"), n);
                }
            }
            self.refs(&NAV_OBJECT, body, &id, rel_of("navigates"), |_| true);
        }
    }

    /// 6. Imports and exports, with every configurable URI.
    fn directives(&mut self, file_id: &str) {
        for (re, relation) in DIRECTIVES
            .iter()
            .zip([Relation::IMPORTS, rel_of("exports")])
        {
            for m in self.all(re) {
                // Group 1 or 2 is the default URI, group 3 the `if (...)` branches.
                let quoted = if m[1].is_some() { 1 } else { 2 };
                let mut uris = vec![(self.get(&m, quoted), Self::start(&m, quoted))];
                let (from, to) = m[3].unwrap_or_default();
                for b in self.find(&BRANCH, from, to) {
                    let g = if b[1].is_some() { 1 } else { 2 };
                    uris.push((self.get(&b, g), Self::start(&b, g)));
                }
                for (uri, at) in uris {
                    // A URI with no scheme is a path: the bare `foo.dart` would be the id of
                    // the root's file.
                    let id = if uri.contains(':') {
                        self.stub(&uri)
                    } else {
                        // A path above the root is no file of the corpus, and its `..`
                        // would be lost in the id of one.
                        let path = library_path(self.rel, &uri);
                        let id = if path.starts_with("../") {
                            make_id(&["outside", &path])
                        } else {
                            make_id(&[&path])
                        };
                        self.node(&id, &uri, "code", "", None);
                        id
                    };
                    let n = self.line_at(at);
                    self.edge(file_id, &id, relation, n);
                }
            }
        }
    }

    /// 7. `name<Type>()` invocations: GetIt, Riverpod, Provider and other type lookups.
    fn type_lookups(&mut self, file_id: &str) {
        for m in self.all(&GENERIC_CALL) {
            let (from, to) = m[0].unwrap_or_default();
            if self.is_generic_declaration(from, to) {
                continue;
            }
            let ty = self.get(&m, 1);
            let ty = trim_space(ty.rsplit('.').next().unwrap_or(""));
            let ty = trim_space(ty.split('<').next().unwrap_or(""));
            if !is_collection_or_builtin(ty)
                && !matches!(ty, "Future" | "Stream")
                && !self.active_type_params(Self::start(&m, 1), ty)
            {
                let id = self.stub(ty);
                let n = self.line_at(Self::start(&m, 1));
                self.edge(file_id, &id, Relation::REFERENCES, n);
            }
        }
    }
}

/// `extract_dart`.
pub(crate) fn extract_dart(rel: &str, src: &[u8]) -> Result {
    let src = source_text(src).replace("\r\n", "\n").replace('\r', "\n");
    // Blank each comment to the newlines it spanned; string literals stay as they are.
    let masked = mask(&src);
    let (mut text, mut clean, mut last) = (String::new(), String::new(), 0);
    for (from, to) in comments(masked.as_bytes()) {
        let newlines = "\n".repeat(src[from..to].matches('\n').count());
        for (out, s) in [(&mut text, src.as_str()), (&mut clean, &masked)] {
            out.push_str(&s[last..from]);
            out.push_str(&newlines);
        }
        last = to;
    }
    text.push_str(&src[last..]);
    clean.push_str(&masked[last..]);

    let own_id = make_id(&[rel]);
    let mut d = Dart {
        rel,
        newlines: offsets(&text, |c| c == '\n'),
        semis: offsets(&text, |c| c == ';'),
        stops: offsets(&text, |c| c == '{' || c == ';'),
        arrows: text.match_indices("=>").map(|(i, _)| i).collect(),
        parens: offsets(&text, |c| c == ')'),
        bodies: body_spans(&clean),
        text,
        masked: clean,
        res: Result {
            file: rel.to_string(),
            ..Result::default()
        },
        seen: HashSet::default(),
        type_spans: HashMap::default(),
        scanned: 0,
        budget: 0,
    };
    d.budget = (1 << 20).max(8 * d.text.len());
    d.node(&own_id, &gostd::filepath::base(rel), "code", rel, None);
    // Before any pattern runs over the whole text.
    if rereads(d.masked.as_bytes()) > (1 << 24).max(8 * d.text.len()) {
        d.res.over_budget = true;
        return d.res;
    }

    // A `part of` file's declarations belong to its library: the library's ids and file node.
    let mut library = None;
    if let Some(m) = d.all(&PART_OF).first() {
        let parent = d.get(m, 1);
        if parent.ends_with(".dart") {
            let path = library_path(rel, &parent);
            if path != rel && !path.starts_with("../") {
                library = Some((path, d.line_at(Dart::start(m, 1))));
            }
        }
    }
    let stem = library
        .as_ref()
        .map_or(rel, |(p, _)| p.as_str())
        .to_string();
    let file_id = make_id(&[&stem]);

    d.classes(&stem, &file_id);
    d.annotations(&stem);
    d.typedefs(&stem, &file_id);
    d.extensions(&stem, &file_id);
    d.generic_declarations();
    d.index_type_spans();
    d.variables(&stem, &file_id);
    d.methods(&stem, &file_id);
    d.directives(&file_id);
    d.type_lookups(&file_id);

    if d.scanned > d.budget {
        d.res.nodes.retain(|n| n.id == own_id);
        d.res.edges.clear();
        d.res.over_budget = true;
        return d.res;
    }

    if let Some((_, n)) = library {
        let held: Vec<Edge> = d
            .res
            .edges
            .iter()
            .filter(|e| e.source == file_id && e.relation == rel_of("defines"))
            .map(|e| Edge {
                source: (&own_id).into(),
                relation: Relation::CONTAINS,
                ..e.clone()
            })
            .collect();
        d.edge(&file_id, &own_id, rel_of("includes"), n);
        d.res.edges.extend(held);
    }
    d.res
}

/// D-482: a relative URI of a file in the corpus is that file, and a part whose library is not
/// in the corpus is the source of its own edges.
pub(crate) fn bind_files(
    results: &[Cow<'_, Result>],
    nodes: &mut [Vec<Node>],
    edges: &mut [Vec<Edge>],
) {
    let is_dart = |f: &str| crate::langfamily::lang_ext(f).eq_ignore_ascii_case(".dart");
    let files: HashSet<String> = results
        .iter()
        .filter(|r| is_dart(&r.file))
        .map(|r| make_id(&[&r.file]))
        .collect();
    for part in nodes {
        part.retain(|n| !(n.source_file.is_empty() && files.contains(n.id.as_str())));
    }
    // Each orphan part's file, with the id of the library it lacks and its own.
    let orphans: HashMap<String, (String, String)> = edges
        .iter()
        .flatten()
        .filter(|e| {
            is_dart(e.source_file.as_str())
                && e.relation == rel_of("includes")
                && !files.contains(e.source.as_str())
        })
        .map(|e| {
            let file = e.source_file.to_string();
            let own = make_id(&[&file]);
            (file, (e.source.to_string(), own))
        })
        .collect();
    if orphans.is_empty() {
        return;
    }
    for part in edges {
        part.retain_mut(|e| {
            let Some((library, own)) = orphans.get(e.source_file.as_str()) else {
                return true;
            };
            if e.source == *library {
                // The `contains` copy of a `defines` takes its place.
                if e.relation == rel_of("includes") || e.relation == rel_of("defines") {
                    return false;
                }
                e.source = own.into();
            } else if e.source == *own && e.relation == Relation::CONTAINS {
                e.relation = rel_of("defines");
            }
            true
        });
    }
}
