//! Port of upstream 0.9.126 `extractors/razor.py` (D-194): the regexp-based Razor extractor for
//! `.razor` and `.cshtml`. The `context` and `metadata` of an edge are not carried (the model has
//! no field for them).

use std::collections::HashSet;
use std::sync::LazyLock;

use gostd::regexp::Regexp;
use gostd::strings::trim_space;

use super::builder::{go_text, py_lines};
use super::extract::Result;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Loc, Node, Relation, file_of, line};

static USING: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r"^@using\s+(.+)"));
static INJECT: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"^@inject\s+([\w.<>\[\]]+)\s+(\w+)"));
static INHERITS: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"^@inherits\s+([\w.<>\[\]]+)"));
static IMPLEMENTS: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"^@implements\s+([\w.<>\[\]]+)"));
static MODEL: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"^@model\s+([\w.<>\[\]]+)"));
static PAGE: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r#"^@page\s+"([^"]+)""#));
static COMPONENT: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"<([A-Z][A-Za-z0-9]+)[\s/>]"));
/// `@code` is the Blazor spelling, `@functions` the Razor Pages and MVC one.
static CODE_BLOCK: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"@(?:code|functions)\s*\{"));
static METHOD: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::must_compile(
        r"(?:public|private|protected|internal|static|async|override|virtual|abstract)\s+[\p{L}\p{N}_<>\[\],\s]+\s+([\p{L}\p{N}_]+)\s*\(",
    )
});

const HTML_TAGS: [&str; 26] = [
    "DOCTYPE", "Html", "Head", "Body", "Div", "Span", "Table", "Form", "Input", "Button", "Select",
    "Option", "Label", "Textarea", "Script", "Style", "Link", "Meta", "Title", "Header", "Footer",
    "Nav", "Main", "Section", "Article", "Aside",
];

/// The per-file state of `extract_razor`: the result and the ids seen.
struct Razor<'a> {
    rel: &'a str,
    file_id: String,
    res: Result,
    seen: HashSet<String>,
}

impl Razor<'_> {
    fn node(&mut self, id: &str, label: &str, file_type: &str, source_file: &str, loc: Loc) {
        self.seen.insert(id.to_string());
        self.res.nodes.push(Node {
            id: id.to_string(),
            label: label.to_string(),
            file_type: file_type.to_string(),
            source_file: source_file.to_string(),
            source_location: loc.to_string(),
            ..Node::default()
        });
    }

    fn edge(&mut self, target: &str, relation: Relation, loc: Loc) {
        self.res.edges.push(Edge {
            source: self.file_id.clone(),
            target: target.to_string(),
            relation,
            confidence: Confidence::EXTRACTED,
            source_file: file_of(self.rel),
            source_location: loc,
            ..Edge::default()
        });
    }

    /// A node for `name` (once) and an edge from the file to it.
    fn add_ref(&mut self, name: &str, relation: Relation, n: i64) {
        let id = make_id(&[self.rel, name]);
        if id.is_empty() {
            return;
        }
        if !self.seen.contains(&id) {
            self.node(&id, name, "code", self.rel, line(n));
        }
        self.edge(&id, relation, line(n));
    }
}

/// `extract_razor`: directives, component references and the methods of `@code` and
/// `@functions` blocks. Every referenced name's id is file-qualified (upstream's colliding-id
/// pass), except an `@inject` type's, which has no source file.
pub(crate) fn extract_razor(rel: &str, src: &[u8]) -> Result {
    let text = go_text(src);
    let text: &str = &text;
    let stem = rel.strip_suffix(gostd::filepath::ext(rel)).unwrap_or(rel);
    let file_id = make_id(&[rel]);
    let mut r = Razor {
        rel,
        file_id: file_id.clone(),
        res: Result {
            file: rel.to_string(),
            ..Result::default()
        },
        seen: HashSet::new(),
    };
    r.node(
        &file_id,
        &gostd::filepath::base(rel),
        "code",
        rel,
        Loc::default(),
    );

    for (i, l) in py_lines(text).into_iter().enumerate() {
        let n = i as i64 + 1;
        if let Some(m) = USING.find_string_submatch(l) {
            let raw = trim_space(m[1].unwrap_or("")).trim_end_matches(';');
            let target = if let Some(s) = raw.strip_prefix("static ") {
                trim_space(s)
            } else if let Some((_, rhs)) = raw.split_once('=') {
                trim_space(rhs)
            } else {
                raw
            };
            if !target.is_empty() {
                let id = make_id(&[rel, target]);
                if !id.is_empty() {
                    if !r.seen.contains(&id) {
                        r.node(&id, target, "code", rel, line(n));
                    }
                    r.edge(&id, Relation::IMPORTS, line(n));
                }
            }
        } else if let Some(m) = INJECT.find_string_submatch(l) {
            let raw = trim_space(m[1].unwrap_or(""));
            let base = trim_space(raw.split('<').next().unwrap_or(""));
            let token = base.rsplit('.').next().unwrap_or("");
            if !token.is_empty() {
                // One node for a type, whatever file injects it: it has no source file to salt by.
                let id = make_id(&[token]);
                if !id.is_empty() {
                    if !r.seen.contains(&id) {
                        r.node(&id, token, "code", "", Loc::default());
                    }
                    r.edge(&id, Relation::REFERENCES, line(n));
                }
            }
        } else if let Some(m) = INHERITS.find_string_submatch(l) {
            r.add_ref(m[1].unwrap_or(""), Relation::INHERITS, n);
        } else if let Some(m) = IMPLEMENTS.find_string_submatch(l) {
            r.add_ref(m[1].unwrap_or(""), Relation::IMPLEMENTS, n);
        } else if let Some(m) = MODEL.find_string_submatch(l) {
            r.add_ref(m[1].unwrap_or(""), Relation::REFERENCES, n);
        } else if let Some(m) = PAGE.find_string_submatch(l) {
            let route = m[1].unwrap_or("");
            let id = make_id(&[rel, "route", route]);
            if !id.is_empty() && !r.seen.contains(&id) {
                r.node(&id, &format!("route:{route}"), "concept", rel, line(n));
                r.edge(&id, Relation::REFERENCES, Loc::default());
            }
        }
    }

    let nl = |end: usize| text[..end].matches('\n').count() as i64 + 1;
    for m in COMPONENT.find_all_submatch_index(text.as_bytes(), -1) {
        let (Some((start, _)), Some((s, e))) = (m[0], m[1]) else {
            continue;
        };
        let name = &text[s..e];
        if !HTML_TAGS.contains(&name) {
            r.add_ref(name, Relation::CALLS, nl(start));
        }
    }

    for m in CODE_BLOCK.find_all_string_index(text, -1) {
        let start = m.1;
        let mut depth = 1;
        let mut pos = start;
        for &c in &text.as_bytes()[start..] {
            if depth == 0 {
                break;
            }
            match c {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            pos += 1;
        }
        if depth != 0 {
            continue;
        }
        let block = &text[start..pos - 1];
        for mm in METHOD.find_all_submatch_index(block.as_bytes(), -1) {
            let (Some((ms, _)), Some((s, e))) = (mm[0], mm[1]) else {
                continue;
            };
            let name = &block[s..e];
            let id = make_id(&[stem, name]);
            if !id.is_empty() && !r.seen.contains(&id) {
                let loc = line(nl(start + ms));
                r.node(&id, name, "code", rel, loc);
                r.edge(&id, Relation::CONTAINS, Loc::default());
            }
        }
    }
    r.res
}
