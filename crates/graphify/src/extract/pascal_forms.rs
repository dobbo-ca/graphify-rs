//! Delphi `.dfm` and Lazarus `.lfm` forms (upstream 0.9.126 `extractors/pascal_forms.py`,
//! D-193): a component tree from `object Name: TClass ... end` blocks, by regex.
//! Tests: `src/extract/tests/pascal.rs`.

use crate::fasthash::HashSet;
use std::borrow::Cow;
use std::sync::LazyLock;

use gostd::regexp::Regexp;
use gostd::unicode::{is_letter, is_number};

use super::builder::go_text;
use super::extract::Result;
use super::pascal::grp;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Loc, Node, Relation, file_of, line};

/// Python `re` on `str`: `\w` is a Unicode letter, number or `_`, `\s` is Unicode white space
/// (NBSP, U+2000.., the `\x0b` and `\x1c`..`\x1f` separators) and `\b` follows `\w`, where RE2
/// reads all three as ASCII. The text is masked for the match: each non-ASCII word character
/// becomes `0` bytes (a word character no identifier start accepts) and each white space ` `, byte for byte, so the offsets are those of the
/// original text.
pub(crate) struct PyRe(Regexp);

pub(crate) fn py_regex(pat: &str) -> PyRe {
    PyRe(Regexp::must_compile(pat))
}

pub(crate) fn mask(s: &str) -> Cow<'_, str> {
    if s.bytes()
        .all(|c| c < 0x80 && !matches!(c, 0x0b | 0x1c..=0x1f))
    {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let ascii_ok = c.is_ascii() && !matches!(c, '\x0b' | '\x1c'..='\x1f');
        let fill = if ascii_ok {
            None
        } else if is_letter(c) || is_number(c) {
            Some('0')
        } else if matches!(c, '\x0b' | '\x1c'..='\x1f' | '\u{85}' | '\u{a0}' | '\u{1680}'
            | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}'
            | '\u{3000}')
        {
            Some(' ')
        } else {
            None
        };
        match fill {
            Some(f) => out.extend(std::iter::repeat_n(f, c.len_utf8())),
            None => out.push(c),
        }
    }
    Cow::Owned(out)
}

type Groups = Vec<Option<(usize, usize)>>;

impl PyRe {
    /// The regexp itself, for text already passed through [`mask`] (masked once, matched often).
    pub(crate) fn raw(&self) -> &Regexp {
        &self.0
    }
    pub(crate) fn match_string(&self, s: &str) -> bool {
        self.0.match_string(&mask(s))
    }
    pub(crate) fn find_string_index(&self, s: &str) -> Option<(usize, usize)> {
        self.0.find_string_index(&mask(s))
    }
    pub(crate) fn find_all_string_index(&self, s: &str, n: isize) -> Vec<(usize, usize)> {
        self.0.find_all_string_index(&mask(s), n)
    }
    pub(crate) fn find_submatch_index(&self, s: &str) -> Option<Groups> {
        self.0.find_submatch_index(mask(s).as_bytes())
    }
    pub(crate) fn find_all_submatch_index(&self, s: &str, n: isize) -> Vec<Groups> {
        self.0.find_all_submatch_index(mask(s).as_bytes(), n)
    }
}

/// `obj_re`: `object Name: TClass`, `inherited` and `inline` too.
static OBJ: LazyLock<PyRe> =
    LazyLock::new(|| py_regex(r"(?i)^\s*(?:object|inherited|inline)\s+\w+\s*:\s*(\w+)"));
/// `event_re`: `OnClick = Handler`.
static EVENT: LazyLock<PyRe> = LazyLock::new(|| py_regex(r"(?i)^\s*On\w+\s*=\s*(\w+)"));
/// `end_re`.
static END: LazyLock<PyRe> = LazyLock::new(|| py_regex(r"(?i)^\s*end\s*$"));

/// Python `str.splitlines()`.
pub(crate) fn splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        let mut end = i + c.len_utf8();
        if !matches!(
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
            continue;
        }
        if c == '\r' && it.next_if(|&(_, n)| n == '\n').is_some() {
            end += 1;
        }
        out.push(&s[start..i]);
        start = end;
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// `extract_delphi_form`, `extract_lazarus_form`: the form file node, a node per component
/// class (contained by its parent component) and a node per event handler (`Name()`, referenced
/// by the component). `binary`: a `.dfm` that starts with the bytes `FF 0A` (a binary resource
/// stream), which upstream skips with an empty result. `lfm`: a `.lfm`, decoded as source text.
pub(crate) fn extract_form(rel: &str, src: &[u8], binary: bool, lfm: bool) -> Result {
    if binary {
        return Result::default();
    }
    // `.lfm` is read as source text (cp1252 or a byte-order mark understood); `.dfm` with bad
    // bytes replaced.
    let text = if lfm {
        Cow::Owned(super::pascal::source_text(src))
    } else {
        go_text(src)
    };
    let mut res = Result {
        file: rel.to_string(),
        ..Result::default()
    };
    let file_id = make_id(&[rel]);
    let mut seen: HashSet<String> = HashSet::default();
    let mut seen_edges: HashSet<(String, String, Relation)> = HashSet::default();
    let src_file = file_of(rel);
    let mut add_node = |res: &mut Result, id: &str, label: &str, n: i64| {
        if seen.insert(id.to_string()) {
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
    let mut add_edge = |res: &mut Result, from: &str, to: &str, relation: Relation, loc: Loc| {
        if seen_edges.insert((from.to_string(), to.to_string(), relation)) {
            res.edges.push(Edge {
                source: from.into(),
                target: to.into(),
                relation,
                confidence: Confidence::EXTRACTED,
                source_file: src_file,
                source_location: loc,
                context: if relation == Relation::REFERENCES {
                    "event"
                } else {
                    ""
                },
                ..Edge::default()
            });
        }
    };
    add_node(&mut res, &file_id, &gostd::filepath::base(rel), 1);
    // The nesting of the object...end blocks.
    let mut stack: Vec<String> = vec![file_id];
    for (i, l) in splitlines(&text).into_iter().enumerate() {
        let n = i as i64 + 1;
        if let Some(m) = OBJ.find_submatch_index(l) {
            let class = grp(l, &m, 1);
            let id = make_id(&[rel, class]);
            add_node(&mut res, &id, class, n);
            add_edge(
                &mut res,
                &stack[stack.len() - 1],
                &id,
                Relation::CONTAINS,
                line(n),
            );
            stack.push(id);
            continue;
        }
        if let Some(m) = EVENT.find_submatch_index(l)
            && stack.len() > 1
        {
            let handler = grp(l, &m, 1);
            let id = make_id(&[rel, handler]);
            add_node(&mut res, &id, &format!("{handler}()"), n);
            add_edge(
                &mut res,
                &stack[stack.len() - 1],
                &id,
                Relation::REFERENCES,
                line(n),
            );
            continue;
        }
        if END.match_string(l) && stack.len() > 1 {
            stack.pop();
        }
    }
    res
}
