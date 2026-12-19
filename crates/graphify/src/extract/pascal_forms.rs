//! Delphi `.dfm` and Lazarus `.lfm` forms (upstream 0.9.126 `extractors/pascal_forms.py`,
//! D-193): a component tree from `object Name: TClass ... end` blocks, by regex.
//! Tests: `src/extract/tests/pascal.rs`.

use std::collections::HashSet;
use std::sync::LazyLock;

use gostd::regexp::Regexp;

use super::builder::go_text;
use super::extract::Result;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Loc, Node, Relation, file_of, line};

/// Python `re` on `str`: `\w` is `[\p{L}\p{N}_]` and `\s` is Unicode white space (NBSP, U+2000..,
/// the `\x1c`..`\x1f` separators), where RE2 reads both as ASCII. Rewrites each, inside a
/// bracket class too, then compiles. `\b` stays RE2's ASCII word boundary.
pub(crate) fn py_regex(pat: &str) -> Regexp {
    const W: &str = r"\p{L}\p{N}_";
    const S: &str = r"\t-\r\x1c-\x1f \x{85}\x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}";
    let (mut out, mut in_class, mut esc) = (String::new(), false, false);
    for c in pat.chars() {
        let (open, close) = if in_class { ("", "") } else { ("[", "]") };
        if esc {
            match c {
                'w' => out.push_str(&format!("{open}{W}{close}")),
                's' => out.push_str(&format!("{open}{S}{close}")),
                _ => {
                    out.push('\\');
                    out.push(c);
                }
            }
        } else if c != '\\' {
            match c {
                '[' => in_class = true,
                ']' => in_class = false,
                _ => {}
            }
            out.push(c);
        }
        esc = !esc && c == '\\';
    }
    Regexp::must_compile(&out)
}

/// `obj_re`: `object Name: TClass`, `inherited` and `inline` too.
static OBJ: LazyLock<Regexp> =
    LazyLock::new(|| py_regex(r"(?i)^\s*(?:object|inherited|inline)\s+\w+\s*:\s*(\w+)"));
/// `event_re`: `OnClick = Handler`.
static EVENT: LazyLock<Regexp> = LazyLock::new(|| py_regex(r"(?i)^\s*On\w+\s*=\s*(\w+)"));
/// `end_re`.
static END: LazyLock<Regexp> = LazyLock::new(|| py_regex(r"(?i)^\s*end\s*$"));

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
/// stream), which upstream skips with an empty result.
pub(crate) fn extract_form(rel: &str, src: &[u8], binary: bool) -> Result {
    if binary {
        return Result::default();
    }
    let text = go_text(src);
    let mut res = Result {
        file: rel.to_string(),
        ..Result::default()
    };
    let file_id = make_id(&[rel]);
    let mut seen: HashSet<String> = HashSet::new();
    let mut seen_edges: HashSet<(String, String, Relation)> = HashSet::new();
    let src_file = file_of(rel);
    let mut add_node = |res: &mut Result, id: &str, label: &str, n: i64| {
        if seen.insert(id.to_string()) {
            res.nodes.push(Node {
                id: id.to_string(),
                label: label.to_string(),
                file_type: "code".to_string(),
                source_file: rel.to_string(),
                source_location: line(n).to_string(),
                ..Node::default()
            });
        }
    };
    let mut add_edge = |res: &mut Result, from: &str, to: &str, relation: Relation, loc: Loc| {
        if seen_edges.insert((from.to_string(), to.to_string(), relation)) {
            res.edges.push(Edge {
                source: from.to_string(),
                target: to.to_string(),
                relation,
                confidence: Confidence::EXTRACTED,
                source_file: src_file,
                source_location: loc,
                ..Edge::default()
            });
        }
    };
    add_node(&mut res, &file_id, &gostd::filepath::base(rel), 1);
    // The nesting of the object...end blocks.
    let mut stack: Vec<String> = vec![file_id];
    for (i, l) in splitlines(&text).into_iter().enumerate() {
        let n = i as i64 + 1;
        if let Some(m) = OBJ.find_string_submatch(l) {
            let class = m[1].unwrap_or_default();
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
        if let Some(m) = EVENT.find_string_submatch(l)
            && stack.len() > 1
        {
            let handler = m[1].unwrap_or_default();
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
