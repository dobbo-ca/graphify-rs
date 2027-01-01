//! Port of upstream 0.9.126 `extractors/razor.py` (D-194): the regexp-based Razor extractor for
//! `.razor` and `.cshtml`. The `context` and `metadata` of an edge are not carried (the model has
//! no field for them).

use crate::fasthash::{HashMap, HashSet};
use std::borrow::Cow;
use std::sync::LazyLock;

use gostd::regexp::Regexp;
use gostd::strings::trim_space;

use super::builder::{go_text, py_lines};
use super::csharp_resolve::CsIndex;
use super::extract::Result;
use crate::idutil::label_name;
use crate::idutil::make_id;
use crate::langfamily;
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

/// The per-file state of `extract_razor`: the result and the ids seen, from the id upstream gives
/// a node (`make_id(name)`, shared by every directive that names it) to the id it has here.
struct Razor<'a> {
    rel: &'a str,
    file_id: String,
    res: Result,
    seen: HashMap<String, String>,
}

impl Razor<'_> {
    fn node(&mut self, id: &str, label: &str, file_type: &str, source_file: &str, loc: Loc) {
        self.res.nodes.push(Node {
            id: id.into(),
            label: label.into(),
            file_type: file_type.into(),
            source_file: source_file.into(),
            source_location: loc.to_string().into(),
            ..Node::default()
        });
    }

    fn edge(&mut self, target: &str, relation: Relation, loc: Loc) {
        self.res.edges.push(Edge {
            source: (&self.file_id).into(),
            target: target.into(),
            relation,
            confidence: Confidence::EXTRACTED,
            source_file: file_of(self.rel),
            source_location: loc,
            ..Edge::default()
        });
    }

    /// The node of `bare` (made by `make`, once) and an edge from the file to it.
    fn reach(&mut self, bare: String, relation: Relation, loc: Loc, make: impl FnOnce(&mut Self)) {
        if !self.seen.contains_key(&bare) {
            make(self);
        }
        let id = self.seen[&bare].clone();
        self.edge(&id, relation, loc);
    }

    /// A node for `name` (once) and an edge from the file to it.
    fn add_ref(&mut self, name: &str, relation: Relation, n: i64) {
        let bare = make_id(&[name]);
        if bare.is_empty() {
            return;
        }
        self.reach(bare.clone(), relation, line(n), |r| {
            let id = make_id(&[r.rel, name]);
            r.node(&id, name, "code", r.rel, line(n));
            r.seen.insert(bare, id);
        });
    }
}

/// `extract_razor`: directives, component references and the methods of `@code` and
/// `@functions` blocks. Every referenced name's id is file-qualified (upstream's colliding-id
/// pass), except an `@inject` type's, which has no source file.
pub(crate) fn extract_razor(rel: &str, src: &[u8]) -> Result {
    // Upstream reads the file with universal newlines: `\r\n` and a lone `\r` are `\n`.
    let text = go_text(src).replace("\r\n", "\n").replace('\r', "\n");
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
        seen: HashMap::from_iter([(file_id.clone(), file_id.clone())]),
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
                let bare = make_id(&[target]);
                if !bare.is_empty() {
                    r.reach(bare.clone(), Relation::IMPORTS, line(n), |r| {
                        let id = make_id(&[rel, target]);
                        r.node(&id, target, "code", rel, line(n));
                        r.seen.insert(bare, id);
                    });
                }
            }
        } else if let Some(m) = INJECT.find_string_submatch(l) {
            let raw = trim_space(m[1].unwrap_or(""));
            let base = trim_space(raw.split('<').next().unwrap_or(""));
            let (qual, token) = base.rsplit_once('.').unwrap_or(("", base));
            if !token.is_empty() {
                r.res.razor_injects.push(format!("{n} {token} {qual}"));
                // One node for a type, whatever file injects it: it has no source file to salt by.
                let bare = make_id(&[token]);
                if !bare.is_empty() {
                    r.reach(bare.clone(), Relation::REFERENCES, line(n), |r| {
                        r.node(&bare, token, "code", "", Loc::default());
                        r.seen.insert(bare.clone(), bare.clone());
                    });
                    if let Some(e) = r.res.edges.last_mut() {
                        e.context = "field";
                    }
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
            let bare = make_id(&["route", route]);
            if !bare.is_empty() && !r.seen.contains_key(&bare) {
                let id = make_id(&[rel, "route", route]);
                r.node(&id, &format!("route:{route}"), "concept", rel, line(n));
                r.seen.insert(bare, id.clone());
                r.edge(&id, Relation::REFERENCES, Loc::default());
            }
        }
    }

    let breaks: Vec<usize> = text.match_indices('\n').map(|(i, _)| i).collect();
    let nl = |end: usize| breaks.partition_point(|&i| i < end) as i64 + 1;
    for m in COMPONENT.find_all_submatch_index(text.as_bytes(), -1) {
        let (Some((start, _)), Some((s, e))) = (m[0], m[1]) else {
            continue;
        };
        let name = &text[s..e];
        if !HTML_TAGS.contains(&name) {
            r.add_ref(name, Relation::CALLS, nl(start));
        }
    }

    let blocks = CODE_BLOCK.find_all_string_index(text, -1);
    // The end of each block.
    let mut ends = vec![None; blocks.len()];
    // The open braces, each with the block it opens, and the next block.
    let (mut open, mut next) = (Vec::new(), 0);
    let from = blocks.first().map_or(text.len(), |b| b.0);
    for (i, &c) in text.as_bytes().iter().enumerate().skip(from) {
        if c == b'{' {
            let opens = blocks.get(next).is_some_and(|b| b.1 == i + 1);
            open.push(opens.then_some(next));
            next += usize::from(opens);
        } else if c == b'}'
            && let Some(Some(block)) = open.pop()
        {
            ends[block] = Some(i);
        }
    }
    let mut read = 0;
    for (&(_, start), end) in blocks.iter().zip(ends) {
        // A block in one that was read has no method more.
        let Some(end) = end.filter(|&end| end > read) else {
            continue;
        };
        read = end;
        let block = &text[start..end];
        for mm in METHOD.find_all_submatch_index(block.as_bytes(), -1) {
            let (Some((ms, _)), Some((s, e))) = (mm[0], mm[1]) else {
                continue;
            };
            let name = &block[s..e];
            let id = make_id(&[stem, name]);
            if !id.is_empty() && !r.seen.contains_key(&id) {
                let loc = line(nl(start + ms));
                r.node(&id, name, "code", rel, loc);
                r.seen.insert(id.clone(), id.clone());
                r.edge(&id, Relation::CONTAINS, Loc::default());
            }
        }
    }
    r.res.edges = one_per_pair(std::mem::take(&mut r.res.edges));
    r.res
}

/// #489: upstream runs its C# resolvers on Razor files too. A `@using` of a namespace the corpus
/// declares imports that namespace's node, and an `@inject` type binds the one `.cs` type of its
/// qualifier, else of the global namespace and the file's usings.
pub(crate) fn bind_csharp(
    results: &[Cow<'_, Result>],
    cs: &CsIndex<'_>,
    nodes: &mut [Vec<Node>],
    edges: &mut [Vec<Edge>],
) {
    let razor = |f: &str| matches!(langfamily::lang_ext(f), ".razor" | ".cshtml");
    // (file, name) -> the line and qualifier of each `@inject` of that name. The file holds one
    // edge to the stub for all of them, or only the `calls` of a `<Name>` tag.
    let mut injects: HashMap<(&str, &str), Vec<(i64, &str)>> = HashMap::default();
    for r in results {
        for e in &r.razor_injects {
            let mut p = e.splitn(3, ' ');
            if let (Some(at), Some(name), Some(q)) = (p.next(), p.next(), p.next()) {
                let at = at.parse().unwrap_or(0);
                injects.entry((&r.file, name)).or_default().push((at, q));
            }
        }
    }
    // No edge of a Razor file: nothing to retarget.
    if !edges
        .iter()
        .flatten()
        .any(|e| razor(e.source_file.as_str()))
    {
        return;
    }
    let by_id: HashMap<&str, &Node> = nodes.iter().flatten().map(|n| (n.id.as_str(), n)).collect();
    let mut usings: HashMap<&str, Vec<&str>> = HashMap::default();
    for e in edges.iter().flatten() {
        if e.relation == Relation::IMPORTS
            && razor(e.source_file.as_str())
            && let Some(n) = by_id.get(e.target.as_str())
        {
            usings
                .entry(e.source_file.as_str())
                .or_default()
                .push(&n.label);
        }
    }
    // The one `.cs` type that `name` of the file `f` means with the qualifier `q`.
    let bind = |f: &str, name: &str, q: &str| {
        let scopes = if q.is_empty() {
            std::iter::once("")
                .chain(usings.get(f).into_iter().flatten().copied())
                .collect()
        } else {
            vec![q]
        };
        let hits: HashSet<&str> = scopes
            .iter()
            .filter_map(|ns| cs.type_in(ns, name, f))
            .collect();
        let mut hits = hits.into_iter();
        match (hits.next(), hits.next()) {
            (Some(one), None) => Some(one.to_string()),
            _ => None,
        }
    };
    // (file, old target) -> new target
    let mut remap: HashMap<(&str, &str), String> = HashMap::default();
    // The `references` edges of the bound `@inject` lines, and the (file, stub) pairs whose
    // every line is bound.
    let mut added: Vec<Vec<Edge>> = vec![Vec::new(); edges.len()];
    let mut bound: HashSet<(String, String)> = HashSet::default();
    for (p, part) in edges.iter().enumerate() {
        for e in part {
            let f = e.source_file.as_str();
            if !razor(f) {
                continue;
            }
            let Some(n) = by_id.get(e.target.as_str()) else {
                continue;
            };
            if e.relation == Relation::IMPORTS {
                let ns = make_id(&["csharp_namespace", &n.label]);
                if by_id.contains_key(ns.as_str()) {
                    remap.insert((f, &n.id), ns);
                }
            } else if !n.source_file.is_empty() {
                continue;
            } else if let Some(lines) = injects.get(&(f, n.label.as_str())) {
                let mut all = true;
                for &(at, q) in lines {
                    let Some(to) = bind(f, &n.label, q) else {
                        all = false;
                        continue;
                    };
                    let edge = Edge {
                        target: to.into(),
                        relation: Relation::REFERENCES,
                        source_location: line(at),
                        ..e.clone()
                    };
                    // One edge per pair, at the last line of the type.
                    match added[p]
                        .iter_mut()
                        .find(|a| a.source == edge.source && a.target == edge.target)
                    {
                        Some(a) => a.source_location = edge.source_location,
                        None => added[p].push(edge),
                    }
                }
                if all {
                    bound.insert((f.to_string(), n.id.to_string()));
                }
            } else if e.relation == Relation::REFERENCES
                && let Some(to) = bind(f, &n.label, "")
            {
                remap.insert((f, &n.id), to);
            }
        }
    }
    let remap: HashMap<(String, String), String> = remap
        .into_iter()
        .map(|((f, from), to)| ((f.to_string(), from.to_string()), to))
        .collect();
    drop(usings);
    drop(by_id);
    if remap.is_empty() && added.iter().all(Vec::is_empty) {
        return;
    }
    for (part, new) in edges.iter_mut().zip(added) {
        part.retain(|e| {
            e.relation != Relation::REFERENCES
                || !bound.contains(&(e.source_file.as_str().to_string(), e.target.to_string()))
        });
        part.extend(new);
    }
    for e in edges.iter_mut().flatten() {
        let key = (e.source_file.as_str().to_string(), e.target.to_string());
        if let Some(to) = remap.get(&key) {
            e.target = to.into();
        }
    }
    let used: HashSet<&str> = edges
        .iter()
        .flatten()
        .flat_map(|e| [e.source.as_str(), e.target.as_str()])
        .collect();
    let old: HashSet<&str> = remap
        .keys()
        .chain(&bound)
        .map(|(_, from)| from.as_str())
        .collect();
    for p in nodes.iter_mut() {
        p.retain(|n| !old.contains(n.id.as_str()) || used.contains(n.id.as_str()));
    }
}

/// Upstream's stub rewire (`extract.py:5740-5870`) for an `@inject` type, which is a node with no
/// source file: an edge of a Razor file onto it follows to the one type-like node of the corpus
/// with the same label (`_is_type_like_definition`), unless that node is of another language
/// family or a `.cs` file (`is_csharp_scoped_edge`). A stub no edge names any more is dropped.
/// ponytail: a type-like node of a case-insensitive language and a unique top-level function are
/// no candidates (upstream's two fallbacks).
/// The same pass binds the bare-name stubs of Dart files (`dart.rs`).
pub(crate) fn rewire_injects(nodes: &mut [Vec<Node>], edges: &mut [Vec<Edge>]) {
    let razor = |f: &str| {
        let ext = gostd::strings::to_lower(langfamily::lang_ext(f));
        matches!(ext.as_str(), ".razor" | ".cshtml" | ".dart")
    };
    let stubs: HashMap<&str, &str> = nodes
        .iter()
        .flatten()
        .filter(|n| n.source_file.is_empty())
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    let named: HashSet<&str> = edges
        .iter()
        .flatten()
        .filter(|e| razor(e.source_file.as_str()))
        .map(|e| e.target.as_str())
        .filter(|t| stubs.contains_key(t))
        .collect();
    if named.is_empty() {
        return;
    }
    // Only the names of the stubs are looked up.
    let names: HashSet<String> = named.iter().map(|&id| label_name(stubs[id])).collect();
    let mut real: HashMap<String, Vec<&Node>> = HashMap::default();
    for n in nodes.iter().flatten() {
        let l = n.label.as_str();
        if n.file_type == "code"
            && !n.is_package()
            && !n.source_file.is_empty()
            && !langfamily::is_yaml(&n.source_file)
            && !l.ends_with(')')
            && !l.starts_with('.')
            && !l.contains('.')
        {
            let k = label_name(l);
            if names.contains(&k) {
                real.entry(k).or_default().push(n);
            }
        }
    }
    let remap: HashMap<String, (String, String)> = named
        .iter()
        .filter_map(
            |&id| match real.get(&label_name(stubs[id])).map(Vec::as_slice) {
                Some([one]) if one.id != id => Some((
                    id.to_string(),
                    (one.id.to_string(), one.source_file.to_string()),
                )),
                _ => None,
            },
        )
        .collect();
    drop(real);
    if remap.is_empty() {
        return;
    }
    for e in edges.iter_mut().flatten() {
        let f = e.source_file.as_str();
        if !razor(f) {
            continue;
        }
        if let Some((to, to_file)) = remap.get(e.target.as_str())
            && langfamily::lang_ext(to_file) != ".cs"
            && !langfamily::cross(f, to_file)
        {
            e.target = to.into();
        }
    }
    // What no edge names any more.
    let mut gone: HashSet<&str> = remap.keys().map(String::as_str).collect();
    for e in edges.iter().flatten() {
        gone.remove(e.source.as_str());
        gone.remove(e.target.as_str());
    }
    for p in nodes.iter_mut() {
        p.retain(|n| !(n.source_file.is_empty() && gone.contains(n.id.as_str())));
    }
}

/// Upstream's `build_from_json` keeps one edge per pair of nodes. The edges of a pair go in the
/// order of their relation names; a later one replaces the stored one, but a `references` never
/// replaces another relation, and an edge with no line never replaces one with a line of the same
/// relation. The survivor stands at the place of the first.
fn one_per_pair(edges: Vec<Edge>) -> Vec<Edge> {
    let mut sorted: Vec<&Edge> = edges.iter().collect();
    sorted.sort_by(|a, b| (&a.target, a.relation.as_str()).cmp(&(&b.target, b.relation.as_str())));
    let mut kept: HashMap<&str, &Edge> = HashMap::default();
    for e in sorted {
        let keep_old = kept.get(e.target.as_str()).is_some_and(|old| {
            (e.relation == Relation::REFERENCES && old.relation != Relation::REFERENCES)
                || (old.relation == e.relation
                    && old.source_location != Loc::default()
                    && e.source_location == Loc::default())
        });
        if !keep_old {
            kept.insert(&e.target, e);
        }
    }
    let mut done: HashSet<&str> = HashSet::default();
    edges
        .iter()
        .filter(|e| done.insert(&e.target))
        .map(|e| kept[e.target.as_str()].clone())
        .collect()
}
