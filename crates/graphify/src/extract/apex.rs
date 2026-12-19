//! Port of upstream 0.9.126 `extractors/apex.py` (D-194): the regexp-based Apex extractor for
//! `.cls` and `.trigger`. A `.cls` is Apex whatever it holds (upstream has no VB or TeX check).

use std::collections::HashSet;
use std::sync::LazyLock;

use gostd::regexp::Regexp;
use gostd::strings::trim_space;

use super::builder::{go_text, py_lines};
use super::extract::Result;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Node, Relation, file_of, line, rel as rel_of};

const ACCESS: &str = r"(?:public|private|protected|global|webService)?";
const SHARING: &str = r"(?:\s+(?:with|without|inherited)\s+sharing)?";
const MOD: &str = r"(?:\s+(?:abstract|virtual|override|static|final|transient|testMethod))?";
const ANNOTATION: &str = r"(?:\s*@\w+(?:\s*\([^)]*\))?\s*)*";
/// A return type base token plus one optional generic group (`Database.QueryLocator`,
/// `Map<String, Object>`); the group excludes `;{}()=` so an initialised declaration is no method.
const RETTYPE: &str = r"[\w.\[\]]+(?:\s*<[^;{}()=]*>)?";

/// `s` with Python's Unicode `\w` for RE2's ASCII one (a `\w` in a class too).
fn uni(s: &str) -> String {
    s.replace(r"[\w", r"[\p{L}\p{N}_")
        .replace(r"\w", r"[\p{L}\p{N}_]")
}

fn re(s: String) -> Regexp {
    Regexp::must_compile(&uni(&format!("(?i)^{s}")))
}

static CLS: LazyLock<Regexp> = LazyLock::new(|| {
    re(format!(
        r"{ANNOTATION}\s*{ACCESS}{SHARING}{MOD}\s*class\s+(\w+)(?:\s+extends\s+(\w+))?(?:\s+implements\s+([\w,\s]+))?\s*\{{?"
    ))
});
static IFACE: LazyLock<Regexp> = LazyLock::new(|| {
    re(format!(
        r"{ANNOTATION}\s*{ACCESS}{SHARING}{MOD}\s*interface\s+(\w+)(?:\s+extends\s+([\w,\s]+))?\s*\{{?"
    ))
});
static ENUM: LazyLock<Regexp> = LazyLock::new(|| {
    re(format!(
        r"{ANNOTATION}\s*{ACCESS}{SHARING}{MOD}\s*enum\s+(\w+)\s*\{{?"
    ))
});
static TRIGGER: LazyLock<Regexp> =
    LazyLock::new(|| re(r"\s*trigger\s+(\w+)\s+on\s+(\w+)\s*\(".to_string()));
static METHOD: LazyLock<Regexp> = LazyLock::new(|| {
    re(format!(
        r"{ANNOTATION}\s*{ACCESS}{MOD}\s*(?:static\s+)?{RETTYPE}\s+(\w+)\s*\([^)]*\)\s*(?:throws\s+\w+\s*)?\{{?"
    ))
});
static ANNOTATION_NAME: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(&uni(r"(?i)@(\w+)")));
static SOQL: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(&uni(r"(?i)\[\s*SELECT\b[^\]]+FROM\s+(\w+)")));
static DML: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::must_compile(&uni(
        r"(?i)(?:^|[^\p{L}\p{N}_])(insert|update|delete|upsert|merge|undelete)\s+\w",
    ))
});

const CONTROL_FLOW: [&str; 22] = [
    "if",
    "else",
    "for",
    "while",
    "do",
    "switch",
    "try",
    "catch",
    "finally",
    "return",
    "throw",
    "new",
    "void",
    "null",
    "true",
    "false",
    "this",
    "super",
    "class",
    "interface",
    "enum",
    "trigger",
];

fn is_control(name: &str) -> bool {
    let l = gostd::strings::to_lower(name);
    l == "on" || CONTROL_FLOW.contains(&l.as_str())
}

/// The per-file state of `extract_apex`: the result and the ids seen.
struct Apex<'a> {
    rel: &'a str,
    res: Result,
    seen: HashSet<String>,
}

impl Apex<'_> {
    fn node(&mut self, id: &str, label: &str, n: i64) {
        if self.seen.insert(id.to_string()) {
            self.res.nodes.push(Node {
                id: id.to_string(),
                label: label.to_string(),
                file_type: "code".to_string(),
                source_file: self.rel.to_string(),
                source_location: line(n).to_string(),
                ..Node::default()
            });
        }
    }

    fn edge(&mut self, src: &str, tgt: &str, relation: Relation, n: i64, confidence: Confidence) {
        self.res.edges.push(Edge {
            source: src.to_string(),
            target: tgt.to_string(),
            relation,
            confidence,
            source_file: file_of(self.rel),
            source_location: line(n),
            ..Edge::default()
        });
    }

    /// A parent type: this file's own `stem_name`, else the name (file-qualified, see
    /// [`extract_apex`]), else a new node.
    fn parent(&mut self, stem: &str, name: &str, n: i64) -> String {
        let mut id = make_id(&[stem, name]);
        if !self.seen.contains(&id) {
            id = make_id(&[self.rel, name]);
        }
        if !self.seen.contains(&id) {
            self.node(&id, name, n);
        }
        id
    }
}

/// `extract_apex`: classes, interfaces, enums, methods, triggers and the SOQL and DML they use.
/// Upstream gives a bare id (`account`, `dml_insert`) shared by two files a per-file one
/// (`<file>_account`), so every such id is made file-qualified here.
pub(crate) fn extract_apex(rel: &str, src: &[u8]) -> Result {
    let text = go_text(src);
    let stem = rel.strip_suffix(gostd::filepath::ext(rel)).unwrap_or(rel);
    let file_id = make_id(&[rel]);
    let mut a = Apex {
        rel,
        res: Result {
            file: rel.to_string(),
            ..Result::default()
        },
        seen: HashSet::new(),
    };
    a.node(&file_id, &gostd::filepath::base(rel), 1);

    let mut cur: Option<String> = None;
    let mut pending: Vec<String> = Vec::new();
    for (i, line_text) in py_lines(&text).into_iter().enumerate() {
        let n = i as i64 + 1;
        let stripped = trim_space(line_text);

        if stripped.starts_with('@') {
            for m in ANNOTATION_NAME.find_all_string_submatch(stripped, -1) {
                pending.push(gostd::strings::to_lower(m[1].unwrap_or("")));
            }
            continue;
        }

        if let Some(m) = TRIGGER.find_string_submatch(stripped) {
            let (name, sobject) = (m[1].unwrap_or(""), m[2].unwrap_or(""));
            let id = make_id(&[stem, name]);
            a.node(&id, name, n);
            a.edge(&file_id, &id, Relation::CONTAINS, n, Confidence::EXTRACTED);
            let sob = make_id(&[rel, sobject]);
            a.node(&sob, sobject, n);
            a.edge(&id, &sob, rel_of("uses"), n, Confidence::INFERRED);
            cur = Some(id);
            pending.clear();
            continue;
        }

        if let Some(m) = CLS.find_string_submatch(stripped) {
            let name = m[1].unwrap_or("");
            if is_control(name) {
                pending.clear();
                continue;
            }
            let id = make_id(&[stem, name]);
            a.node(&id, name, n);
            a.edge(&file_id, &id, Relation::CONTAINS, n, Confidence::EXTRACTED);
            if let Some(base) = m[2] {
                let base = trim_space(base);
                let b = a.parent(stem, base, n);
                a.edge(&id, &b, rel_of("extends"), n, Confidence::INFERRED);
            }
            if let Some(list) = m[3] {
                for iface in list.split(',') {
                    let iface = trim_space(iface);
                    if !iface.is_empty() {
                        let b = a.parent(stem, iface, n);
                        a.edge(&id, &b, Relation::IMPLEMENTS, n, Confidence::INFERRED);
                    }
                }
            }
            cur = Some(id);
            pending.clear();
            continue;
        }

        if let Some(m) = IFACE.find_string_submatch(stripped) {
            let name = m[1].unwrap_or("");
            if is_control(name) {
                pending.clear();
                continue;
            }
            let id = make_id(&[stem, name]);
            a.node(&id, name, n);
            let owner = cur.clone().unwrap_or_else(|| file_id.clone());
            a.edge(&owner, &id, Relation::CONTAINS, n, Confidence::EXTRACTED);
            if let Some(list) = m[2] {
                for parent in list.split(',') {
                    let parent = trim_space(parent);
                    if !parent.is_empty() {
                        let b = a.parent(stem, parent, n);
                        a.edge(&id, &b, rel_of("extends"), n, Confidence::INFERRED);
                    }
                }
            }
            pending.clear();
            continue;
        }

        if let Some(m) = ENUM.find_string_submatch(stripped) {
            let name = m[1].unwrap_or("");
            if is_control(name) {
                pending.clear();
                continue;
            }
            let id = make_id(&[stem, name]);
            a.node(&id, name, n);
            let owner = cur.clone().unwrap_or_else(|| file_id.clone());
            a.edge(&owner, &id, Relation::CONTAINS, n, Confidence::EXTRACTED);
            pending.clear();
            continue;
        }

        if let Some(owner) = cur.clone()
            && let Some(m) = METHOD.find_string_submatch(stripped)
        {
            let name = m[1].unwrap_or("");
            if !is_control(name) {
                let id = make_id(&[&owner, name]);
                a.node(&id, &format!(".{name}()"), n);
                a.edge(&owner, &id, Relation::METHOD, n, Confidence::EXTRACTED);
                if pending
                    .iter()
                    .any(|p| p == "auraenabled" || p == "invocablemethod")
                {
                    a.edge(&file_id, &id, Relation::CONTAINS, n, Confidence::INFERRED);
                }
                pending.clear();
                continue;
            }
        }

        pending.clear();
        let owner = cur.clone().unwrap_or_else(|| file_id.clone());
        for m in SOQL.find_all_string_submatch(line_text, -1) {
            let sobject = m[1].unwrap_or("");
            let sob = make_id(&[rel, sobject]);
            a.node(&sob, sobject, n);
            a.edge(&owner, &sob, rel_of("uses"), n, Confidence::INFERRED);
        }
        for m in DML.find_all_string_submatch(line_text, -1) {
            let op = gostd::strings::to_lower(m[1].unwrap_or(""));
            let id = make_id(&[rel, &format!("dml_{op}")]);
            a.node(&id, &op, n);
            a.edge(&owner, &id, rel_of("uses"), n, Confidence::INFERRED);
        }
    }
    a.res
}
