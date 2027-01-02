//! Port of `query.go`: load a graph.json, find nodes by name, explain a node and its neighbours,
//! and find the shortest dependency path between two nodes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use gostd::json::{
    DecodeState, EncodeState, Error as JsonError, Marshal, RawMessage, Unmarshal, Value,
};
use gostd::regexp::Regexp;
use gostd::strconv::quote;
use gostd::strings::{equal_fold, to_lower};

use super::affected::normalize_seed;
use super::ask::{fold, search_tokens};
use crate::extract::is_schema_id;
use crate::security::{check_graph_file_size, sanitize_label};

/// Go `ErrNoDirectedPath`: a directed search found no route ([`Error::NoDirectedPath`] starts
/// with it); callers add their own "retry undirected" hint.
pub const ERR_NO_DIRECTED_PATH: &str = "no directed path";

/// The errors of this module. `Display` is Go's text byte for byte (plan R6).
#[derive(Debug)]
pub enum Error {
    /// Go `*SameNodeError`.
    SameNode(SameNodeError),
    /// Go `*MaxHopsError`.
    MaxHops(MaxHopsError),
    /// Go `*AmbiguousError`.
    Ambiguous(AmbiguousError),
    /// Go `fmt.Errorf("%w between %q and %q", ErrNoDirectedPath, ...)`: the whole text
    /// (`errors.Is(err, ErrNoDirectedPath)` is a match on this variant).
    NoDirectedPath(String),
    /// No route, direction ignored.
    NoPath(String),
    /// Any other Go error text: `parsing <path>: <json err>`, `open <path>: <errno>`, the
    /// security size cap, `no node matching "x"`, a regexp compile error, the merge caps.
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::SameNode(e) => e.fmt(f),
            Error::MaxHops(e) => e.fmt(f),
            Error::Ambiguous(e) => e.fmt(f),
            Error::NoDirectedPath(s) | Error::NoPath(s) | Error::Other(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

/// Go `Graph`: a loaded graph.json (`query.go:20-33`), with the lookup tables `load` builds.
#[derive(Clone, Debug, Default)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub links: Vec<Link>,
    /// Go `Attrs` (json `graph`).
    pub attrs: GraphAttrs,
    pub built_at_commit: String,
    /// Go `Path`: the file `load` read, for git lookups.
    pub path: PathBuf,
    /// Go `byID`: node id to its index in `nodes` (the last node with an id wins, as in Go).
    pub(super) by_id: BTreeMap<String, usize>,
    /// Go `adj`: undirected adjacency of every link's endpoints.
    pub(super) adj: OnceLock<BTreeMap<String, BTreeSet<String>>>,
    /// Go `edge`: directed (source, target) to the indexes in `links` of its links, in link
    /// order (Go keeps the first; parallel relations are kept for B62, D-121).
    pub(super) edge: OnceLock<BTreeMap<(String, String), Vec<usize>>>,
}

/// Go's struct decoding of `Graph` (json `nodes`, `links`, `graph`, `built_at_commit`; `Path`
/// is `json:"-"` and the lookup tables are unexported).
impl Unmarshal for Graph {
    const GO_TYPE: &'static str = "query.Graph";

    fn unmarshal_json(&mut self, d: &mut DecodeState<'_>) -> Result<(), JsonError> {
        // A file with `edges` and no `links` (or `"links": null`) has its links there.
        let (mut has_links, mut edges) = (false, RawMessage::default());
        d.read_struct(
            &["nodes", "links", "edges", "graph", "built_at_commit", "-"],
            |d, key| match key {
                "nodes" => d.value(&mut self.nodes),
                "links" => {
                    has_links = !d.peek_null();
                    d.value(&mut self.links)
                }
                "edges" => d.value(&mut edges),
                "graph" => d.value(&mut self.attrs),
                _ => d.value(&mut self.built_at_commit),
            },
        )?;
        if !has_links && let Some(links) = edges_list(&edges)? {
            self.links = links;
        }
        Ok(())
    }
}

/// The `edges` key of a graph.json, the older name of `links`. Callers parse it only when
/// `links` is absent or `null`: beside a `links` list it may hold anything.
pub(crate) fn edges_list<T: Unmarshal + Default + Send>(
    edges: &RawMessage,
) -> Result<Option<T>, JsonError> {
    if edges.0.is_empty() {
        return Ok(None);
    }
    crate::export::decode_graph(&edges.0).map(Some)
}

/// Go `GraphAttrs`: graph.json's graph-level counters.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphAttrs {
    pub unclassified_files: i64,
    pub unclassified_exts: BTreeMap<String, i64>,
}

gostd::json_fields!(decode GraphAttrs, "query.GraphAttrs", {
    unclassified_files => "unclassified_files",
    unclassified_exts => "unclassified_extensions",
});

/// Go `Node`: a graph.json node.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub id: String,
    pub label: String,
    pub file_type: String,
    pub source_file: String,
    pub source_location: String,
    /// Go `*int`: `None` for a missing or `null` community.
    pub community: Option<i64>,
    /// The community's hub label (#353); empty in an older graph.json.
    pub community_name: String,
    pub norm_label: String,
    pub computed_name: String,
    pub attributes: crate::model::Attributes,
    /// Of a file node: `{error_line, symbols_extracted}` when a syntax error lost symbols.
    pub partial_extraction: Value,
    /// The repo a node of a merged or global graph is from (`merge-graphs`).
    pub repo: String,
}

impl Node {
    /// D-260: where a C++ member folded into its declaration is defined, as `(file, location)`;
    /// `source_file` is then the header.
    pub fn definition(&self) -> Option<(&str, &str)> {
        let file = self.attributes.get("definition_file")?;
        let loc = self.attributes.get("definition_location")?;
        Some((file, loc))
    }

    /// D-420: a package node of the manifest pass: a `code` node that names no code symbol.
    pub(crate) fn is_package(&self) -> bool {
        self.attributes.get("type").is_some_and(|t| t == "package")
    }

    /// A Markdown heading (D-421). A graph.json of an older version says so in `file_type`.
    pub(crate) fn is_heading(&self) -> bool {
        self.file_type == "heading"
            || self
                .attributes
                .get(crate::model::NODE_KIND)
                .is_some_and(|k| k == "heading")
    }

    /// D-265, D-340, D-390, D-391: a Python variable, field or Enum member, a JS/TS const that is
    /// no definition, or a Java or C# field. It answers a name only when no other node does.
    pub(crate) fn is_value(&self) -> bool {
        crate::model::is_value(&self.attributes)
    }
}

gostd::json_fields!(Node, "query.Node", {
    id => "id",
    label => "label",
    file_type => "file_type",
    source_file => "source_file",
    source_location => "source_location",
    community => "community",
    community_name => "community_name",
    norm_label => "norm_label",
    computed_name => "computed_name",
    attributes => "attributes",
    partial_extraction => "partial_extraction",
    repo => "repo",
});

/// A `source_location` of a node or link: a string, or a number as its text.
fn read_location(d: &mut DecodeState<'_>, out: &mut String) -> Result<(), JsonError> {
    let mut v = Value::default();
    d.value(&mut v)?;
    match &v {
        Value::String(s) => out.clone_from(s),
        Value::Number(n) => *out = n.to_string(),
        _ => {}
    }
    Ok(())
}

/// Go's struct decoding of `Node`, lenient where Python reads any JSON value (#910): a number is a
/// `source_location`, a numeric string or whole float a `community`, and an attribute that is no
/// string is its compact JSON text, a `null` one left out.
impl Unmarshal for Node {
    const GO_TYPE: &'static str = "query.Node";

    fn unmarshal_json(&mut self, d: &mut DecodeState<'_>) -> Result<(), JsonError> {
        let keys = [
            "id",
            "label",
            "file_type",
            "source_file",
            "source_location",
            "community",
            "community_name",
            "norm_label",
            "computed_name",
            "attributes",
            "partial_extraction",
            "repo",
        ];
        d.read_struct(&keys, |d, key| match key {
            "id" => d.value(&mut self.id),
            "label" => d.value(&mut self.label),
            "file_type" => d.value(&mut self.file_type),
            "source_file" => d.value(&mut self.source_file),
            "community_name" => d.value(&mut self.community_name),
            "norm_label" => d.value(&mut self.norm_label),
            "computed_name" => d.value(&mut self.computed_name),
            "partial_extraction" => d.value(&mut self.partial_extraction),
            "repo" => d.value(&mut self.repo),
            "source_location" => read_location(d, &mut self.source_location),
            "attributes" => crate::model::read_attributes(d, &mut self.attributes),
            _ => {
                let mut v = Value::default();
                d.value(&mut v)?;
                match (key, &v) {
                    ("community", Value::String(s)) => self.community = s.parse().ok(),
                    ("community", Value::Number(n)) => {
                        self.community = (n.fract() == 0.0).then_some(*n as i64);
                    }
                    _ => {}
                }
                Ok(())
            }
        })
    }
}

/// Go `Link`: a graph.json edge.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Link {
    pub source: String,
    pub target: String,
    pub relation: String,
    pub confidence: String,
    pub confidence_score: f64,
    pub source_file: String,
    pub source_location: String,
    /// An import erased at compile time (`import type`): no runtime cycle.
    pub type_only: bool,
    /// An `import()` edge: no static cycle.
    pub deferred: bool,
    /// Upstream's `context`, so that an update keeps it.
    pub context: Context,
    /// The other lines of a repeated Python call (`model::Edge::also_seen`).
    pub also_seen: Vec<CallSite>,
}

/// An entry of a link's `also_seen`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CallSite {
    pub source_location: String,
}

gostd::json_fields!(decode CallSite, "query.CallSite", {
    source_location => "source_location",
});

/// #845: a Rust construction `Point(1, 2)`: a `references` edge, and a call to every command
/// that asks for calls.
pub(crate) fn is_construction(relation: &str, context: &str) -> bool {
    relation == "references" && context == "constructor"
}

/// Whether the edge is a call.
pub(crate) fn is_call(relation: &str, context: &str) -> bool {
    matches!(relation, "calls" | "indirect_call") || is_construction(relation, context)
}

impl Link {
    /// Every location the edge was seen at: its own, then each `also_seen`.
    pub(crate) fn locations(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.source_location.as_str())
            .chain(self.also_seen.iter().map(|s| s.source_location.as_str()))
    }

    /// The `method` edge from a class to the constructor it writes (D-1270).
    pub(crate) fn is_constructor(&self) -> bool {
        self.relation == "method" && self.context.as_str() == "constructor"
    }

    pub(crate) fn is_call(&self) -> bool {
        is_call(&self.relation, &self.context)
    }

    /// Whether a filter on the relations `want` keeps the edge: a construction also answers
    /// to `calls`.
    pub(crate) fn matches(&self, want: impl Fn(&str) -> bool) -> bool {
        want(&self.relation) || (is_construction(&self.relation, &self.context) && want("calls"))
    }
}

/// A link's `context`. Python reads a graph with any JSON value there; all but a string is none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Context(pub String);

impl std::ops::Deref for Context {
    type Target = String;
    fn deref(&self) -> &String {
        &self.0
    }
}

impl Marshal for Context {
    fn marshal_json(&self, e: &mut EncodeState) -> Result<(), JsonError> {
        self.0.marshal_json(e)
    }
    fn is_empty_value(&self) -> bool {
        self.0.is_empty()
    }
}

impl Unmarshal for Context {
    const GO_TYPE: &'static str = "string";
    fn unmarshal_json(&mut self, d: &mut DecodeState<'_>) -> Result<(), JsonError> {
        let mut v = Value::default();
        d.value(&mut v)?;
        if let Value::String(s) = &v {
            self.0.clone_from(s);
        }
        Ok(())
    }
}

gostd::json_fields!(decode Link, "query.Link", {
    source => "source",
    target => "target",
    relation => "relation",
    confidence => "confidence",
    confidence_score => "confidence_score",
    source_file => "source_file",
    source_location => "source_location" = read_location,
    type_only => "type_only",
    deferred => "deferred",
    context => "context",
    also_seen => "also_seen",
});

impl Graph {
    /// Go `Graph.UnclassifiedSummary`: the files no extractor handled, with the three biggest
    /// extensions; `""` when there were none.
    pub fn unclassified_summary(&self) -> String {
        if self.attrs.unclassified_files == 0 {
            return String::new();
        }
        let counts = &self.attrs.unclassified_exts;
        let mut exts: Vec<&String> = counts.keys().collect();
        gostd::sort::slice(&mut exts, |a, b| {
            let (x, y) = (counts[*a], counts[*b]);
            if x != y {
                return x > y;
            }
            a < b
        });
        exts.truncate(3);
        let line = format!(
            "Unclassified: {} file(s) no extractor handles",
            self.attrs.unclassified_files
        );
        if exts.is_empty() {
            return line;
        }
        let parts: Vec<String> = exts
            .iter()
            .map(|e| format!("{} {}", sanitize_label(e), counts[*e]))
            .collect();
        format!("{line} ({})", parts.join(", "))
    }

    /// Go `g.byID[id]`.
    pub(super) fn node(&self, id: &str) -> Option<&Node> {
        self.by_id.get(id).map(|&i| &self.nodes[i])
    }

    /// Go `g.edge[[2]string{a, b}]`.
    fn edge_of(&self, a: &str, b: &str) -> Option<&Link> {
        self.edges_of(a, b).next()
    }

    /// Every link from `a` to `b`, in link order.
    fn edges_of(&self, a: &str, b: &str) -> impl Iterator<Item = &Link> {
        self.edge
            .get_or_init(|| {
                let mut m: BTreeMap<_, Vec<usize>> = BTreeMap::new();
                for (i, l) in self.links.iter().enumerate() {
                    m.entry((l.source.clone(), l.target.clone()))
                        .or_default()
                        .push(i);
                }
                m
            })
            .get(&(a.to_string(), b.to_string()))
            .into_iter()
            .flatten()
            .map(|&i| &self.links[i])
    }

    /// Go `Graph.resolve`: by exact id, then `path::Symbol`, then source file path, then exact
    /// (case-insensitive) label, then the label without `()`, its member tail or `Type.Member`
    /// (graphify-rs-0gc.9, D-046; the exact-case spelling wins a tie), then a case-insensitive
    /// prefix. More than one match at a tier is [`Error::Ambiguous`]. A substring never
    /// resolves: it is a "no node matching ...; candidates: ..." error, and no hit at all is
    /// `Ok(None)`. Every tier leaves out the Python values (D-265); they are asked after it, but
    /// for one whose exact-case name `s` is: that goes before a mere prefix.
    ///
    /// D-266: a Ruby constant or `attr_*` name counts only when nothing else resolves, so it ties
    /// with no other node; when others have `s` as a substring, only one spelled exactly so.
    pub(super) fn resolve<'a>(&'a self, s: &str) -> Result<Option<&'a Node>, Error> {
        let late = self.ruby_members();
        let first = self.resolve_without(s, &late);
        if late.is_empty() || matches!(first, Ok(Some(_)) | Err(Error::Ambiguous(_))) {
            return first;
        }
        let tail = member_tail(member_name(s));
        if first.is_err()
            && !late.iter().any(|&id| {
                id == s
                    || (self.node(id)).is_some_and(|n| member_tail(member_name(&n.label)) == tail)
            })
        {
            return first;
        }
        match self.resolve_without(s, &HashSet::new()) {
            Err(Error::Other(_)) if first.is_err() => first,
            r => r,
        }
    }

    /// The nodes of Ruby constants and `attr_*` names: what a `defines` edge of Ruby ends on.
    pub(crate) fn ruby_members(&self) -> HashSet<&str> {
        self.links
            .iter()
            .filter(|l| l.relation == "defines" && crate::langfamily::of(&l.source_file) == "ruby")
            .map(|l| l.target.as_str())
            .collect()
    }

    /// [`Graph::resolve`] over the nodes not in `skip`.
    fn resolve_without<'a>(
        &'a self,
        s: &str,
        skip: &HashSet<&str>,
    ) -> Result<Option<&'a Node>, Error> {
        let nodes = || (self.nodes.iter()).filter(|n| !skip.contains(n.id.as_str()));
        if let Some(n) = self.node(s).filter(|n| !skip.contains(n.id.as_str())) {
            return Ok(Some(n));
        }
        if let Some(i) = s.rfind("::")
            && i > 0
            && i + 2 < s.len()
        {
            let (path, sym) = (&s[..i], &s[i + 2..]);
            let mut hits = in_file(nodes(), path, sym, false);
            if hits.is_empty() {
                // a bare method name, `a.py::run` of `A.run()`; only here (D-380). A skipped
                // Ruby member counts when it alone is spelled so: `LIMIT` is no `limit()`.
                let all = self.nodes.iter().filter(|n| !is_file_label(n));
                hits = in_file(all, path, sym, true);
                let kept = |n: &&Node| !skip.contains(n.id.as_str());
                let exact = hits
                    .iter()
                    .any(|n| member_tail(member_name(&n.label)) == member_name(sym));
                if !exact || hits.iter().any(kept) {
                    hits.retain(kept);
                }
            }
            if let Some(r) = one_of(s, hits)? {
                return Ok(Some(r));
            }
        }
        let low = to_lower(s);
        if low.is_empty() {
            return Ok(None);
        }
        let p = to_lower(&normalize_seed(s));
        if !p.is_empty() {
            let suffix = format!("/{p}");
            let (mut exact_files, mut suffix_files) = (Vec::new(), Vec::new());
            for n in nodes() {
                let sf = to_lower(&n.source_file);
                if sf == p {
                    exact_files.push(n);
                } else if p.contains('/') && sf.ends_with(&suffix) {
                    suffix_files.push(n);
                }
            }
            let mut files = file_nodes(&exact_files);
            if files.is_empty() {
                files = file_nodes(&suffix_files);
            }
            if !files.is_empty() {
                if files.len() > 1 {
                    return Err(Error::Ambiguous(ambiguous(s, &files, files.len())));
                }
                return Ok(Some(files[0]));
            }
        }
        // Tier 0: the whole label; hits differing only by case yield to the exact-case one.
        let (values, named): (Vec<&Node>, Vec<&Node>) = nodes().partition(|n| n.is_value());
        let whole = |pool: &[&'a Node]| {
            let exact = pool.iter().copied().filter(|n| to_lower(&n.label) == low);
            one_of(s, prefer_case(exact.collect(), |n| n.label == s))
        };
        if let Some(r) = whole(&named)? {
            return Ok(Some(r));
        }
        // Tier 1: the label without `()`/leading `.`, its member tail, or `Type.Member`.
        let q = member_name(s);
        let lq = to_lower(q);
        let suffix = format!("/{lq}");
        // A file name beats a same-shaped `Type.Member`: `config.json` is never `Config.Json`.
        if q.contains('.') {
            let in_file: Vec<&Node> = nodes()
                .filter(|n| {
                    let sf = to_lower(&n.source_file);
                    sf == lq || sf.ends_with(&suffix)
                })
                .collect();
            if !in_file.is_empty() {
                let files = file_nodes(&in_file);
                if files.len() > 1 {
                    return Err(Error::Ambiguous(ambiguous(s, &files, files.len())));
                }
                return Ok(files.first().copied());
            }
        }
        let chain = q.contains('.').then(|| self.parents());
        let (quals, mem) = match q.rsplit_once('.') {
            Some((a, b)) => (a.split('.').rev().map(to_lower).collect::<Vec<_>>(), b),
            None => (Vec::new(), q),
        };
        let lmem = to_lower(mem);
        let sym = |n: &&Node| !n.label.is_empty() && !is_file_label(n);
        let is_member = |n: &&Node| {
            let ns = member_name(&n.label);
            if to_lower(ns) == lq {
                return true;
            }
            let Some(parents) = &chain else {
                return to_lower(member_tail(ns)) == lq;
            };
            if to_lower(member_tail(ns)) != lmem {
                return false;
            }
            let mut cur = n.id.as_str();
            quals.iter().all(|want| {
                let Some(p) = parents.get(cur) else {
                    return false;
                };
                cur = p.id.as_str();
                to_lower(member_name(&p.label)) == *want
            })
        };
        let spelled = |n: &Node| {
            member_name(&n.label) == q
                || (chain.is_none() && member_tail(member_name(&n.label)) == q)
        };
        let member = |pool: &[&'a Node]| {
            let hits = pool.iter().copied().filter(sym).filter(is_member);
            one_of(s, prefer_case(hits.collect(), spelled))
        };
        if let Some(r) = member(&named)? {
            return Ok(Some(r));
        }
        let mut exact = values.iter().filter(|n| spelled(n));
        if let (Some(n), None) = (exact.next(), exact.next()) {
            return Ok(Some(n));
        }
        // Then the label's words, folded as `norm_label` is: `write out` is `write_out()`,
        // `cafe setup` is `Café Setup`, and a file also answers without its extension. A dotted
        // or `::` query names only a file this way: `App.start` is no `app_start()`. A value or
        // a skipped Ruby member of this very name is asked first: `MAX_SIZE` is no `Max Size`.
        let held = self.nodes.iter().any(|n| {
            (n.is_value() || skip.contains(n.id.as_str()))
                && (to_lower(&n.label) == low || (sym(&n) && is_member(&n)))
        });
        let want = search_tokens(&fold(s));
        let file_only = s.contains('.') || s.contains("::");
        for stem in [false, true] {
            if held || want.is_empty() || (stem && (file_only || want.len() < 2)) {
                break;
            }
            let hits = named.iter().copied().filter(|n| {
                let file = is_file_label(n);
                let label = match n.label.rsplit_once('.') {
                    _ if !stem => n.label.as_str(),
                    Some((head, _)) if file => head,
                    _ => return false,
                };
                (file || !file_only) && search_tokens(&fold(label)) == want
            });
            if let Some(r) = one_of(s, hits.collect())? {
                return Ok(Some(r));
            }
        }
        // Tier 2: a case-insensitive prefix of the label or its tail. A `Type.Member` query that
        // missed fails closed.
        let prefix = |pool: &[&'a Node]| {
            let pre = pool.iter().copied().filter(sym).filter(|n| {
                let ns = to_lower(member_name(&n.label));
                ns.starts_with(&lq) || to_lower(member_tail(&ns)).starts_with(&lq)
            });
            one_of(s, pre.collect())
        };
        if chain.is_none()
            && let Some(r) = prefix(&named)?
        {
            return Ok(Some(r));
        }
        if let Some(r) = whole(&values)? {
            return Ok(Some(r));
        }
        if let Some(r) = member(&values)? {
            return Ok(Some(r));
        }
        if chain.is_none()
            && let Some(r) = prefix(&values)?
        {
            return Ok(Some(r));
        }
        // D-380: `pkg.mod.func` or `pkg.mod:func` is `func` of `pkg/mod.py`, else of
        // `pkg/mod/__init__.py`, unless a node has the whole of `s` as its label. It is asked
        // after `Type.Member`: `Config.load` is the method, not `load()` of `config.py`.
        if let Some((module, sym)) = py_qualified(s) {
            let lq = to_lower(member_name(s));
            if !nodes().any(|n| to_lower(member_name(&n.label)) == lq) {
                let module = module.replace('.', "/");
                for file in [format!("{module}.py"), format!("{module}/__init__.py")] {
                    // a method (`.run()`) is no name of its module
                    let top = nodes().filter(|n| !n.label.starts_with('.'));
                    if let Some(r) = one_of(s, in_file(top, &file, sym, false))? {
                        return Ok(Some(r));
                    }
                }
            }
        }
        // A substring never resolves: list what it hits.
        let mut subs = Vec::new();
        let mut total = 0;
        for n in nodes() {
            if to_lower(&n.label).contains(&low) || to_lower(&n.id).contains(&low) {
                total += 1;
                if subs.len() < MAX_CANDIDATES {
                    subs.push(n);
                }
            }
        }
        if total == 0 {
            return Ok(None);
        }
        let a = ambiguous(s, &subs, total);
        let more = if a.more > 0 {
            format!(" (and {} more)", a.more)
        } else {
            String::new()
        };
        Err(Error::Other(format!(
            "{}; candidates: {}{more}",
            quote_no_node(s),
            a.candidates.join(", ")
        )))
    }

    /// The owner of each member node, by its `method`, `case_of`, `defines` or `contains` edge
    /// from a non-file node (the first edge wins).
    fn parents(&self) -> HashMap<&str, &Node> {
        let mut m = HashMap::new();
        for l in &self.links {
            if !matches!(
                l.relation.as_str(),
                "method" | "case_of" | "defines" | "contains"
            ) {
                continue;
            }
            if let Some(p) = self.node(&l.source)
                && !p.label.is_empty()
                && !is_file_label(p)
            {
                m.entry(l.target.as_str()).or_insert(p);
            }
        }
        m
    }

    /// Go `Graph.bfsPath`, layered (B62, D-121): the shortest routes of node ids from `a_id` to
    /// `b_id` (both included), following edge direction unless `undirected`. Go keeps the first
    /// route found; this keeps every route, up to [`MAX_ROUTES`] + 1, the first being Go's.
    /// None is listed when they have more hops than a positive `max_hops`.
    fn bfs_routes(
        &self,
        a_id: &str,
        b_id: &str,
        max_hops: i64,
        undirected: bool,
    ) -> Result<Vec<Vec<String>>, MaxHopsError> {
        let mut dist: HashMap<&str, usize> = HashMap::from([(a_id, 0)]);
        let mut preds: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut queue = VecDeque::from([a_id]);
        while let Some(cur) = queue.pop_front() {
            let d = dist[cur];
            if dist.get(b_id).is_some_and(|&db| d >= db) {
                break;
            }
            // BTreeSet: already in sort.Strings order.
            for nb in self.adj().get(cur).into_iter().flatten() {
                // D-972: a schema holds unrelated objects, so it is an end of a path, not a step.
                if is_schema_id(nb) && nb != b_id {
                    continue;
                }
                if !undirected && self.edge_of(cur, nb).is_none() {
                    // contains is walkable upward so symbols reach their file (D-167: not method,
                    // as upstream)
                    if !self.edges_of(nb, cur).any(|l| l.relation == "contains") {
                        continue;
                    }
                }
                match dist.get(nb.as_str()) {
                    None => {
                        dist.insert(nb, d + 1);
                        preds.entry(nb).or_default().push(cur);
                        queue.push_back(nb);
                    }
                    Some(&dn) if dn == d + 1 => preds.entry(nb).or_default().push(cur),
                    Some(_) => {}
                }
            }
        }
        let Some(&hops) = dist.get(b_id) else {
            return Ok(Vec::new());
        };
        let hops = hops as i64;
        if max_hops > 0 && hops > max_hops {
            return Err(MaxHopsError { max_hops, hops });
        }
        Ok(collect_routes(&preds, a_id, b_id))
    }
}

/// Go `Load`: reads and indexes the graph.json at `path` (size cap, BOM strip, `parsing <path>:
/// <err>`).
pub fn load(path: &Path) -> Result<Graph, Error> {
    check_graph_file_size(path).map_err(|e| Error::Other(e.to_string()))?;
    let data = read_file(path)?;
    // Strip a UTF-8 BOM: some editors/Windows tooling prepend one and encoding/json rejects it
    // outright.
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data);
    let mut g: Graph = crate::export::decode_graph(data).map_err(|e| parsing(path, &e))?;
    g.path = path.to_path_buf();
    g.reindex();
    Ok(g)
}

impl Graph {
    /// Builds `by_id` from `nodes` and drops `adj` and `edge`, which are built again on use.
    fn reindex(&mut self) {
        self.by_id.clear();
        self.adj.take();
        self.edge.take();
        for (i, n) in self.nodes.iter().enumerate() {
            self.by_id.insert(n.id.clone(), i);
        }
    }

    /// Go `g.adj`, built on first use: `query`, `def` and `callers` never read it.
    pub(super) fn adj(&self) -> &BTreeMap<String, BTreeSet<String>> {
        self.adj.get_or_init(|| {
            let mut m: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for l in &self.links {
                m.entry(l.source.clone())
                    .or_default()
                    .insert(l.target.clone());
                m.entry(l.target.clone())
                    .or_default()
                    .insert(l.source.clone());
            }
            m
        })
    }

    /// The graph without the nodes `drop` accepts and the links touching them, so a dropped node
    /// neither seeds nor bridges a traversal (upstream `query --no-tests` / `--exclude`).
    pub fn without_nodes(&self, drop: impl Fn(&Node) -> bool) -> Graph {
        let gone: BTreeSet<&str> = self
            .nodes
            .iter()
            .filter(|n| drop(n))
            .map(|n| n.id.as_str())
            .collect();
        let mut g = self.clone();
        g.nodes.retain(|n| !gone.contains(n.id.as_str()));
        g.links
            .retain(|l| !gone.contains(l.source.as_str()) && !gone.contains(l.target.as_str()));
        g.reindex();
        g
    }
}

/// Go `os.ReadFile`, its error as Go's `*PathError` text.
pub(super) fn read_file(path: &Path) -> Result<Vec<u8>, Error> {
    std::fs::read(path)
        .map_err(|e| Error::Other(crate::goerr::path_error("open", path, &e).to_string()))
}

/// Go `fmt.Errorf("parsing %s: %w", path, err)`.
pub(super) fn parsing(path: &Path, e: &JsonError) -> Error {
    Error::Other(format!("parsing {}: {e}", path.display()))
}

/// Go `Match`: a node found by [`query`].
#[derive(Clone, Debug, PartialEq)]
pub struct Match {
    pub id: String,
    pub label: String,
    pub location: String,
}

/// Go `Query`: the nodes whose label, id or norm_label match `(?i)` + `pattern`, sorted by label
/// (`sort.Slice`: `gostd::sort::slice`).
pub fn query(g: &Graph, pattern: &str) -> Result<Vec<Match>, Error> {
    query_where(g, pattern, &|_| true)
}

/// [`query`] over the nodes `keep` accepts (`--no-docs`, `--no-tests`).
pub fn query_where(
    g: &Graph,
    pattern: &str,
    keep: &dyn Fn(&Node) -> bool,
) -> Result<Vec<Match>, Error> {
    let re = Regexp::compile(&format!("(?i){pattern}")).map_err(|e| Error::Other(e.to_string()))?;
    let mut out: Vec<Match> = g
        .nodes
        .iter()
        .filter(|n| {
            keep(n)
                && (re.match_string(&n.label)
                    || re.match_string(&n.id)
                    || re.match_string(&n.norm_label))
        })
        .map(|n| Match {
            id: n.id.clone(),
            label: n.label.clone(),
            location: loc(n),
        })
        .collect();
    gostd::sort::slice(&mut out, |a, b| a.label < b.label);
    Ok(out)
}

impl Graph {
    /// D-1270: constructor id -> the class that writes it. A query on the class counts the calls
    /// of its constructor.
    pub(crate) fn constructor_classes(&self) -> HashMap<&str, &str> {
        (self.links.iter())
            .filter(|l| l.is_constructor())
            .map(|l| (l.target.as_str(), l.source.as_str()))
            .collect()
    }
}

/// Go `Neighbor`: an adjacent node in one direction; `degree` is the neighbour's own undirected
/// degree and `file` its source file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Neighbor {
    pub id: String,
    pub label: String,
    pub relation: String,
    pub direction: String,
    pub location: String,
    pub file: String,
    pub degree: i64,
    /// The edge's confidence tag, `INFERRED 0.85` or a bare `EXTRACTED` (B62, D-121).
    pub confidence: String,
    /// The edge's own `source_file` and `source_location` (MCP `get_neighbors` ` at=`, #402).
    pub edge_file: String,
    pub edge_location: String,
    /// [`is_construction`]: a `relation_filter` on `calls` keeps it.
    pub construction: bool,
}

/// Go `Explanation`: a node plus its neighbours.
#[derive(Clone, Debug, PartialEq)]
pub struct Explanation {
    pub node: Node,
    pub neighbors: Vec<Neighbor>,
}

/// Whether `n` is a Markdown heading, the only node `section` can read.
pub fn is_section_node(n: &Node) -> bool {
    let ext = crate::langfamily::lang_ext(&n.source_file).to_ascii_lowercase();
    n.is_heading()
        && matches!(
            ext.as_str(),
            ".md" | ".mdx" | ".qmd" | ".markdown" | ".skill"
        )
}

/// The node a `section` query names: [`Graph::resolve`], retried over the heading nodes alone so a
/// code symbol of the same name cannot hide a heading (an exact node id still wins).
pub fn resolve_section<'g>(g: &'g Graph, q: &str) -> Result<&'g Node, Error> {
    let first = g.resolve(q);
    if let Ok(Some(n)) = &first
        && (n.id == q || is_section_node(n))
    {
        return Ok(n);
    }
    let mut view = Graph::default();
    for (i, n) in g.nodes.iter().filter(|n| is_section_node(n)).enumerate() {
        view.by_id.insert(n.id.clone(), i);
        view.nodes.push(n.clone());
    }
    match view.resolve(q) {
        Ok(Some(n)) => return g.node(&n.id).ok_or_else(|| no_node(q)),
        Err(e @ Error::Ambiguous(_)) => return Err(e),
        _ => {}
    }
    first?.ok_or_else(|| no_node(q))
}

/// Go `Explain`: the node `id` resolves to and its neighbours, most connected first.
pub fn explain(g: &Graph, id: &str) -> Result<Explanation, Error> {
    let Some(n) = g.resolve(id)? else {
        return Err(no_node(id));
    };
    let ruby = g.ruby_members();
    let is_value = |id: &str| ruby.contains(id) || g.node(id).is_some_and(Node::is_value);
    let class_of = g.constructor_classes();
    let constructs =
        |l: &Link| l.is_call() && class_of.get(l.target.as_str()) == Some(&n.id.as_str());
    let mut nbrs = Vec::new();
    for l in &g.links {
        let (other, dir) = if n.id == l.source {
            (&l.target, "->")
        } else if n.id == l.target || constructs(l) {
            (&l.source, "<-")
        } else {
            continue;
        };
        let (mut label, mut location, mut file) = (other.clone(), String::new(), String::new());
        if let Some(o) = g.node(other) {
            (label, location, file) = (o.label.clone(), loc(o), o.source_file.clone());
        }
        // Prefer the traversed edge's own call site over the neighbour's definition line: "who
        // calls this and where" wants the call site.
        let el = edge_loc(l);
        if !el.is_empty() {
            location = el;
        }
        nbrs.push(Neighbor {
            id: other.clone(),
            label,
            relation: l.relation.clone(),
            construction: is_construction(&l.relation, &l.context),
            direction: dir.to_string(),
            location,
            file,
            degree: g
                .adj()
                .get(other)
                .map_or(0, |s| s.iter().filter(|id| !is_value(id)).count() as i64),
            confidence: conf_tag(l),
            edge_file: l.source_file.clone(),
            edge_location: l.source_location.clone(),
        });
    }
    // Most-connected neighbours first; (relation, label, direction) breaks ties.
    gostd::sort::slice(&mut nbrs, |a, b| {
        if a.degree != b.degree {
            a.degree > b.degree
        } else if a.relation != b.relation {
            a.relation < b.relation
        } else if a.label != b.label {
            a.label < b.label
        } else {
            a.direction < b.direction
        }
    });
    // D-265, D-266: a Python value or Ruby member takes no line of the capped list.
    nbrs.sort_by_key(|n| is_value(&n.id));
    Ok(Explanation {
        node: n.clone(),
        neighbors: nbrs,
    })
}

/// Go `fmt.Errorf("no node matching %q", s)`.
fn no_node(s: &str) -> Error {
    Error::Other(quote_no_node(s))
}

fn quote_no_node(s: &str) -> String {
    format!("no node matching {}", quote(s.as_bytes()))
}

/// A label as a symbol: no trailing `()`, no leading `.`.
fn member_name(s: &str) -> &str {
    let s = gostd::strings::trim_space(s);
    s.strip_suffix("()").unwrap_or(s).trim_start_matches('.')
}

/// The part after the last `.`.
fn member_tail(s: &str) -> &str {
    s.rsplit('.').next().unwrap_or(s)
}

/// The nodes named `sym`, with or without `()` or a leading `.`, in the source file `path` or
/// a file whose path ends in it. A label spelled as `sym` goes first. With `tail`, `sym` names
/// the member tail: `run` is `A.run()`.
fn in_file<'a>(
    nodes: impl Iterator<Item = &'a Node>,
    path: &str,
    sym: &str,
    tail: bool,
) -> Vec<&'a Node> {
    fn name(label: &str, tail: bool) -> &str {
        let m = member_name(label);
        if tail { member_tail(m) } else { m }
    }
    let (path, whole) = (to_lower(path), to_lower(sym));
    let (suffix, low) = (format!("/{path}"), member_name(&whole));
    let at = |f: &str| {
        let sf = to_lower(f);
        sf == path || sf.ends_with(&suffix)
    };
    let hits: Vec<&Node> = nodes
        .filter(|n| {
            to_lower(name(&n.label, tail)) == low
                && (at(&n.source_file) || n.definition().is_some_and(|d| at(d.0)))
        })
        .collect();
    let bare = member_name(sym);
    prefer_named(prefer_case(hits, |n| name(&n.label, tail) == bare))
}

/// The module and symbol of a dotted Python name: `a.b.sym` or `a.b:sym`, `()` optional.
fn py_qualified(s: &str) -> Option<(&str, &str)> {
    let s = gostd::strings::trim_space(s);
    let s = s.strip_suffix("()").unwrap_or(s);
    let (module, sym) = s.rsplit_once(':').or_else(|| s.rsplit_once('.'))?;
    use gostd::unicode::{is_letter, is_number};
    let ident = |p: &str| {
        let mut c = p.chars();
        c.next().is_some_and(|f| is_letter(f) || f == '_')
            && c.all(|c| is_letter(c) || is_number(c) || c == '_')
    };
    (module.split('.').all(ident) && ident(sym)).then_some((module, sym))
}

/// Of several hits, the ones passing `exact` when any do (hits differing only by case).
fn prefer_case(hits: Vec<&Node>, exact: impl Fn(&Node) -> bool) -> Vec<&Node> {
    if hits.len() > 1 && hits.iter().any(|n| exact(n)) {
        return hits.into_iter().filter(|n| exact(n)).collect();
    }
    hits
}

/// D-265: `hits` without the Python values, unless they are all there is.
pub(crate) fn prefer_named(mut hits: Vec<&Node>) -> Vec<&Node> {
    if hits.iter().any(|n| !n.is_value()) {
        hits.retain(|n| !n.is_value());
    }
    hits
}

/// The lone hit, `None` for no hit, [`Error::Ambiguous`] for a tie.
fn one_of<'a>(s: &str, hits: Vec<&'a Node>) -> Result<Option<&'a Node>, Error> {
    match hits.len() {
        0 => Ok(None),
        1 => Ok(Some(hits[0])),
        n => Err(Error::Ambiguous(ambiguous(s, &hits, n))),
    }
}

/// Go `PathEdge`: the edge traversed to reach a path step. A pair with parallel links joins
/// their relations (sorted) and confidence tags with `/`, forward links preferred (B62, D-121).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PathEdge {
    pub relation: String,
    pub confidence: String,
    pub forward: bool,
    /// The links behind this step, for [`PathResult::confidence_line`].
    pub links: Vec<Link>,
}

/// Go `PathResult`: `edges[i]` joins `nodes[i]` to `nodes[i + 1]`. `routes` is how many
/// equal-length routes there were (capped, see `capped`); the one returned is the weakest.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PathResult {
    pub nodes: Vec<Node>,
    pub edges: Vec<PathEdge>,
    pub routes: usize,
    pub capped: bool,
}

/// Enough equal-length routes to find the weakest without enumerating an exponential number.
const MAX_ROUTES: usize = 256;

/// Upstream `_CONFIDENCE_RANK`; anything else is 0, "unknown".
fn conf_rank(c: &str) -> u8 {
    match c {
        "EXTRACTED" => 3,
        "INFERRED" => 2,
        "AMBIGUOUS" => 1,
        _ => 0,
    }
}

/// A usable score: EXTRACTED is 1.0 by definition and a missing score reads 0 (D-121).
fn score_of(l: &Link) -> Option<f64> {
    let s = l.confidence_score;
    (l.confidence != "EXTRACTED" && s.is_finite() && s > 0.0).then_some(s)
}

/// Upstream `_confidence_tag`: `INFERRED 0.75` for a scored non-EXTRACTED link, else the bare
/// confidence.
fn conf_tag(l: &Link) -> String {
    match score_of(l) {
        Some(s) => format!("{} {s:.2}", l.confidence),
        None => l.confidence.clone(),
    }
}

/// Sorted distinct non-empty `parts` joined with `/`.
fn join_distinct(parts: impl Iterator<Item = String>) -> String {
    let set: BTreeSet<String> = parts.filter(|p| !p.is_empty()).collect();
    set.into_iter().collect::<Vec<_>>().join("/")
}

/// Weakest-first key of a link at 1-based hop `hop`: (rank, no score, score, hop). Scores are
/// positive and finite, so their bits order like the numbers.
type Key = (u8, bool, u64, usize);

fn link_key(l: &Link, hop: usize) -> Key {
    let s = score_of(l);
    (
        conf_rank(&l.confidence),
        s.is_none(),
        s.map_or(0, f64::to_bits),
        hop,
    )
}

impl PathResult {
    /// Upstream `_path_weakest`: the weakest link of the path and its key.
    fn weakest(&self) -> Option<(Key, Link)> {
        let mut best: Option<(Key, Link)> = None;
        for (i, e) in self.edges.iter().enumerate() {
            let none = [Link::default()];
            let links = if e.links.is_empty() {
                &none[..]
            } else {
                &e.links[..]
            };
            for l in links {
                let k = link_key(l, i + 1);
                if best.as_ref().is_none_or(|(b, _)| k < *b) {
                    best = Some((k, l.clone()));
                }
            }
        }
        best
    }

    /// Upstream `_path_confidence_line`, then `(weakest of N equal-length routes)` when several
    /// routes tie; `""` for a path with no hops.
    pub fn confidence_line(&self) -> String {
        let Some((k, l)) = self.weakest() else {
            return String::new();
        };
        let rel = if l.relation.is_empty() {
            "related"
        } else {
            &l.relation
        };
        let mut s = if k.0 == 0 {
            format!(
                "Path confidence: unknown (hop {}: {rel} has no confidence tag)",
                k.3
            )
        } else {
            let score = if k.1 {
                String::new()
            } else {
                format!(", score {}", l.confidence_score)
            };
            format!(
                "Path confidence: {} (weakest hop {}: {rel}{score})",
                l.confidence, k.3
            )
        };
        if self.routes > 1 {
            let n = if self.capped {
                "256+".to_string()
            } else {
                self.routes.to_string()
            };
            s += &format!(" (weakest of {n} equal-length routes)");
        }
        s
    }

    /// Go `renderPathChain`: the path as `a --calls [INFERRED 0.85]--> b`, with `<--rel--` for
    /// a hop whose stored edge points against the direction of travel. One renderer for the CLI
    /// and MCP (B62).
    pub fn chain(&self) -> String {
        let label_or_id =
            |n: &Node| sanitize_label(if n.label.is_empty() { &n.id } else { &n.label });
        let mut b = label_or_id(&self.nodes[0]);
        for (i, e) in self.edges.iter().enumerate() {
            let next = label_or_id(&self.nodes[i + 1]);
            let conf = if e.confidence.is_empty() {
                String::new()
            } else {
                format!(" [{}]", e.confidence)
            };
            if e.forward {
                b += &format!(" --{}{conf}--> {next}", e.relation);
            } else {
                b += &format!(" <--{}{conf}-- {next}", e.relation);
            }
        }
        b
    }
}

/// Go `SameNodeError`.
#[derive(Clone, Debug, PartialEq)]
pub struct SameNodeError {
    pub from: String,
    pub to: String,
    pub id: String,
}

impl fmt::Display for SameNodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} and {} both resolved to the same node {}; use a more specific label or the exact node ID",
            quote(self.from.as_bytes()),
            quote(self.to.as_bytes()),
            quote(self.id.as_bytes())
        )
    }
}

/// Go `MaxHopsError`.
#[derive(Clone, Debug, PartialEq)]
pub struct MaxHopsError {
    pub max_hops: i64,
    pub hops: i64,
}

impl fmt::Display for MaxHopsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "path exceeds max_hops={} ({} hops found)",
            self.max_hops, self.hops
        )
    }
}

/// Go `AmbiguousError`: `candidates` is `"label (file:line, id x)"` per match, capped at 10,
/// `more` the matches left out, `shared_file` whether two matches are in one source file, so a
/// path cannot tell them apart. Query and candidates are already sanitized.
#[derive(Clone, Debug, PartialEq)]
pub struct AmbiguousError {
    pub query: String,
    pub candidates: Vec<String>,
    pub more: i64,
    pub shared_file: bool,
}

impl fmt::Display for AmbiguousError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} is ambiguous, matches: {}",
            quote(self.query.as_bytes()),
            self.candidates.join(", ")
        )?;
        if self.more > 0 {
            write!(f, " (and {} more)", self.more)?;
        }
        f.write_str(if self.shared_file {
            "; disambiguate with the exact node ID"
        } else {
            "; disambiguate with path/to/file::Symbol or the exact node ID"
        })
    }
}

/// Go `maxCandidates`.
const MAX_CANDIDATES: usize = 10;

/// Go `ambiguous`: `total` is the number of matches before capping.
pub(super) fn ambiguous(s: &str, hits: &[&Node], total: usize) -> AmbiguousError {
    let mut e = AmbiguousError {
        query: sanitize_label(s),
        candidates: Vec::new(),
        more: 0,
        shared_file: false,
    };
    let mut files = HashSet::new();
    e.shared_file = hits
        .iter()
        .any(|n| !n.source_file.is_empty() && !files.insert(n.source_file.as_str()));
    for n in hits {
        if e.candidates.len() == MAX_CANDIDATES {
            break;
        }
        let at = loc(n);
        let mut l = sanitize_label(&at);
        // Two repos of a merged graph that would read the same: name the repo too.
        if !n.repo.is_empty()
            && (hits.iter()).any(|m| m.id != n.id && m.label == n.label && loc(m) == at)
        {
            l = format!("{}/{l}", sanitize_label(&n.repo));
        }
        if !l.is_empty() {
            l += ", ";
        }
        // the id is outside the label's cut: it is the one retry that always works
        e.candidates.push(format!(
            "{} ({l}id {})",
            sanitize_label(&n.label),
            sanitize_label(&n.id)
        ));
    }
    if total > MAX_CANDIDATES {
        e.more = (total - MAX_CANDIDATES) as i64;
    }
    e
}

/// A file node: the label is the basename (Go, any case) or the qualified form D-179 gives
/// colliding basenames.
fn is_file_label(n: &Node) -> bool {
    equal_fold(&n.label, &gostd::path::base(&n.source_file))
        || crate::graph::is_file_node_label(&n.label, &n.source_file)
}

/// Go `fileNodes`: the file-level node of nodes sharing a source file (labelled with the
/// basename, non-heading preferred), else the lone non-heading node at L1.
fn file_nodes<'g>(in_: &[&'g Node]) -> Vec<&'g Node> {
    let mut lab: Vec<&Node> = Vec::new();
    let mut top: Vec<&Node> = Vec::new();
    for &n in in_ {
        if is_file_label(n) {
            lab.push(n);
        }
        if !n.is_heading() && n.source_location == "L1" {
            top.push(n);
        }
    }
    if lab.len() > 1 {
        let non_head: Vec<&Node> = lab.iter().copied().filter(|n| !n.is_heading()).collect();
        if !non_head.is_empty() {
            lab = non_head;
        }
    }
    if lab.is_empty() && top.len() == 1 {
        return top;
    }
    lab
}

/// Go `PathEdges`: the shortest path from `from` to `to`, following edge direction unless
/// `undirected` (a `contains` edge is walkable upward); `max_hops > 0` caps it. Of several
/// equal-length routes the weakest is returned (B62, D-121).
pub fn path_edges(
    g: &Graph,
    from: &str,
    to: &str,
    max_hops: i64,
    undirected: bool,
) -> Result<PathResult, Error> {
    let Some(a) = g.resolve(from)? else {
        return Err(no_node(from));
    };
    let Some(b) = g.resolve(to)? else {
        return Err(no_node(to));
    };
    if a.id == b.id {
        return Err(Error::SameNode(SameNodeError {
            from: from.to_string(),
            to: to.to_string(),
            id: a.id.clone(),
        }));
    }
    let mut routes = g
        .bfs_routes(&a.id, &b.id, max_hops, undirected)
        .map_err(Error::MaxHops)?;
    if routes.is_empty() {
        return Err(no_path_err(a, b, undirected));
    }
    let capped = routes.len() > MAX_ROUTES;
    routes.truncate(MAX_ROUTES);
    let n = routes.len();
    // min_by_key keeps the first of equals, which is Go's route.
    let mut best = routes
        .iter()
        .map(|ids| g.path_result(ids))
        .min_by_key(|r| r.weakest().map(|(k, _)| k))
        .unwrap_or_default();
    best.routes = n;
    best.capped = capped;
    Ok(best)
}

impl Graph {
    /// The nodes and hops of the route `ids`.
    fn path_result(&self, ids: &[String]) -> PathResult {
        let nodes = ids
            .iter()
            .map(|id| {
                self.node(id).cloned().unwrap_or_else(|| Node {
                    id: id.clone(),
                    ..Node::default()
                })
            })
            .collect();
        let edges = ids
            .windows(2)
            .map(|w| {
                let (u, v) = (&w[0], &w[1]);
                let fwd: Vec<&Link> = self.edges_of(u, v).collect();
                if fwd.is_empty() {
                    path_edge(self.edges_of(v, u).collect(), false)
                } else {
                    path_edge(fwd, true)
                }
            })
            .collect();
        PathResult {
            nodes,
            edges,
            ..PathResult::default()
        }
    }
}

fn path_edge(ls: Vec<&Link>, forward: bool) -> PathEdge {
    let rel = join_distinct(ls.iter().map(|l| l.relation.clone()));
    PathEdge {
        relation: if rel.is_empty() && !ls.is_empty() {
            "related".to_string()
        } else {
            rel
        },
        confidence: join_distinct(ls.iter().map(|l| conf_tag(l))),
        forward,
        links: ls.into_iter().cloned().collect(),
    }
}

/// Every route from `a` to `b` down `preds`, in depth-first order, up to [`MAX_ROUTES`] + 1. Not
/// by recursion, one call per hop: a route can have as many hops as the graph has nodes.
fn collect_routes(preds: &HashMap<&str, Vec<&str>>, a: &str, b: &str) -> Vec<Vec<String>> {
    let preds_of = |n: &str| preds.get(n).into_iter().flatten();
    let mut out = Vec::new();
    // From `b` up to the current node, and the predecessors not tried yet of each.
    let mut tail = vec![b];
    let mut open = vec![preds_of(b)];
    while let Some(untried) = open.last_mut() {
        match untried.next() {
            Some(&p) if p == a => {
                let route = tail.iter().rev().map(|s| s.to_string());
                out.push(std::iter::once(a.to_string()).chain(route).collect());
                if out.len() > MAX_ROUTES {
                    break;
                }
            }
            Some(&p) => {
                tail.push(p);
                open.push(preds_of(p));
            }
            None => {
                tail.pop();
                open.pop();
            }
        }
    }
    out
}

/// Go `noPathErr`.
fn no_path_err(a: &Node, b: &Node, undirected: bool) -> Error {
    let (qa, qb) = (quote(a.label.as_bytes()), quote(b.label.as_bytes()));
    if undirected {
        return Error::NoPath(format!("no path between {qa} and {qb}"));
    }
    Error::NoDirectedPath(format!("{ERR_NO_DIRECTED_PATH} between {qa} and {qb}"))
}

/// Go `edgeLoc`: the call site an edge was extracted from, if it has one.
fn edge_loc(l: &Link) -> String {
    if l.source_location.is_empty() || l.source_file.is_empty() {
        return String::new();
    }
    let line = l
        .source_location
        .strip_prefix('L')
        .unwrap_or(&l.source_location);
    format!("{}:{line}", l.source_file)
}

/// Go `loc`.
pub(super) fn loc(n: &Node) -> String {
    if n.source_file.is_empty() {
        return String::new();
    }
    if n.source_location.is_empty() {
        return n.source_file.clone();
    }
    let line = n
        .source_location
        .strip_prefix('L')
        .unwrap_or(&n.source_location);
    format!("{}:{line}", n.source_file)
}
