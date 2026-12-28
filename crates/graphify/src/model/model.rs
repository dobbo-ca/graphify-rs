//! Port of `model.go`: Node, Edge, Extraction and the assembled Graph.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::mem::take;

use gostd::json::{
    self, DecodeState, EncodeState, Error as JsonError, Marshal, RawMessage, Unmarshal, Value,
    write_field,
};

use super::code::{Confidence, File, LOC_DEFERRED, LOC_FLAGS, LOC_TYPE_ONLY, Loc, Relation};
use super::{Attributes, Text};
use crate::fasthash;

/// D-265: the attribute of a Python variable, field or Enum member (`var`, `field`, `member`). No
/// name lookup lets one tie with another node.
pub const PY_VALUE: &str = "py_value";

/// D-340: as [`PY_VALUE`], for a JS/TS module-level const or let that nothing else makes a node.
pub const JS_VALUE: &str = "js_value";

/// D-390, D-391: the same mark for a Java field, constant or record component (`field`, `const`)
/// and a C# field, constant or event (`field`, `const`, `event`).
pub const MEMBER_VALUE: &str = "member_value";

/// A node marked [`PY_VALUE`], [`JS_VALUE`] or [`MEMBER_VALUE`], by its attributes.
pub fn is_value(attributes: &Attributes) -> bool {
    [PY_VALUE, JS_VALUE, MEMBER_VALUE]
        .iter()
        .any(|k| attributes.contains_key(k))
}

/// Go `model.Node`. JSON keys: `id`, `label`, `file_type`, `source_file`,
/// `source_location` (omitempty), `computed_name` (omitempty), `attributes` (omitempty).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub id: Text,
    pub label: Text,
    pub file_type: Text,
    pub source_file: Text,
    pub source_location: Text,
    pub computed_name: Text,
    /// A Terraform block's literal key/value pairs, a C++ member's `definition_file` (D-260), or
    /// [`PY_VALUE`], [`JS_VALUE`] or [`MEMBER_VALUE`].
    pub attributes: Attributes,
}

/// The attribute of a Markdown node: `page` or `heading` (D-421).
pub const NODE_KIND: &str = "node_kind";

impl Node {
    /// A node of the manifest pass: a package (D-420) or the stub of an external dependency.
    pub fn is_package(&self) -> bool {
        self.file_type == "package" || self.attributes.get("type").is_some_and(|t| t == "package")
    }

    /// A Markdown heading. A graph.json of an older version says so in `file_type`.
    pub fn is_heading(&self) -> bool {
        self.file_type == "heading"
            || self
                .attributes
                .get(NODE_KIND)
                .is_some_and(|k| k == "heading")
    }
}

/// A graph.json node's `attributes`, lenient where Python reads any JSON value (#910): a value
/// that is no string is its JSON text, compacted, with characters and digits as written; a `null`
/// one is left out, as is an `attributes` that is no object.
pub(crate) fn read_attributes(
    d: &mut DecodeState<'_>,
    out: &mut Attributes,
) -> Result<(), JsonError> {
    let mut raw = RawMessage::default();
    d.value(&mut raw)?;
    if !raw.0.starts_with(b"{") {
        return Ok(());
    }
    for (k, v) in json::unmarshal::<BTreeMap<String, RawMessage>>(&raw.0)? {
        let text: String = match v.0.first() {
            None | Some(b'n') => continue,
            Some(b'"') => json::unmarshal(&v.0)?,
            Some(_) => {
                let mut c = Vec::new();
                json::compact(&mut c, &v.0, false)?;
                crate::detect::go_lossy(&c)
            }
        };
        out.insert(k, text);
    }
    Ok(())
}

gostd::json_fields!(decode Node, "model.Node", {
    id => "id",
    label => "label",
    file_type => "file_type",
    source_file => "source_file",
    source_location => "source_location" omitempty,
    computed_name => "computed_name" omitempty,
    attributes => "attributes" omitempty = read_attributes,
});

/// Go `model.Edge`. The type-only and deferred flags live in bits 30 and 29 of
/// `source_location`; read them with the methods. JSON keys: `source`, `target`, `relation`,
/// `confidence`, `type_only`, `deferred`, `source_file`, `source_location`, `weight`,
/// `confidence_score` (Go `Edge.MarshalJSON`, `model.go:75`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edge {
    pub source: Text,
    pub target: Text,
    pub relation: Relation,
    pub confidence: Confidence,
    pub source_file: File,
    pub source_location: Loc,
    pub weight: f64,
    pub confidence_score: f64,
    /// D-424: upstream's `context`, where the extraction knows it; see [`context_of`].
    pub context: &'static str,
    /// What few edges have, behind one pointer (#764). `None` when all of it is empty, so that
    /// `==` holds; read it with [`Edge::predicates`] and [`Edge::also_seen`].
    pub extra: Option<Box<EdgeExtra>>,
}

/// [`Edge::extra`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EdgeExtra {
    /// #872: upstream's `declared_predicates` of a Markdown reference, each as `predicate L3`,
    /// joined by a space. Set when the reference is resolved; graph.json alone holds it.
    pub predicates: Text,
    /// Upstream's `also_seen`: the other lines of a Python caller that calls the same target.
    /// [`Graph::add_edge`] fills it; only graph.json holds it.
    pub also_seen: Vec<Loc>,
}

/// The `context` values [`Edge`] holds; any other text is no context.
pub fn context_of(s: &str) -> &'static str {
    [
        "argument",
        "attribute",
        "binding_command",
        "binding_converter",
        "binding_path",
        "call",
        "collection",
        "command",
        "communitytoolkit_observable_property",
        "communitytoolkit_relay_command",
        "constructor",
        "copybook_perform",
        "decorator",
        "dependency",
        "derives",
        "event",
        "event impl",
        "export",
        "external_base_may_hide",
        "field",
        "form class",
        "generic_arg",
        "generic_interface",
        "go_to",
        "macro_argument_call",
        "map",
        "package",
        "parameter_type",
        "partial_type_call",
        "perform_range",
        "property_read",
        "re-export",
        "remote_call",
        "sourced_call",
        "return_type",
        "script_invocation",
        "submodule_import",
        "type",
        "type_bound",
        "type_bound_procedure",
        "type_constraint",
        "use",
        "variable_type",
        "view_model",
        "x_class",
    ]
    .into_iter()
    .find(|c| *c == s)
    .unwrap_or("")
}

/// Keeps the lines of `dup` on `kept`, the edge it repeats. Only for a Python call, as upstream:
/// its other extractors give one call edge for each caller and target.
fn note_call_site(kept: &mut Edge, dup: &Edge) {
    let file = kept.source_file;
    if kept.relation != Relation::CALLS
        || dup.source_file != file
        || !matches!(crate::langfamily::lang_ext(file.as_str()), ".py" | ".pyi")
    {
        return;
    }
    for loc in std::iter::once(dup.loc()).chain(dup.also_seen().iter().copied()) {
        if loc.0 != 0 && loc != kept.loc() {
            let seen = &mut kept.extra.get_or_insert_default().also_seen;
            if let Err(i) = seen.binary_search(&loc) {
                seen.insert(i, loc);
            }
        }
    }
}

impl Edge {
    /// [`EdgeExtra::predicates`], empty for none.
    pub fn predicates(&self) -> &str {
        self.extra.as_deref().map_or("", |x| &x.predicates)
    }

    /// [`EdgeExtra::also_seen`], empty for none.
    pub fn also_seen(&self) -> &[Loc] {
        self.extra.as_deref().map_or(&[], |x| &x.also_seen)
    }

    /// Go `Edge.Loc`: the location without the flag bits.
    pub fn loc(&self) -> Loc {
        Loc(self.source_location.0 & !LOC_FLAGS)
    }

    /// Go `Edge.TypeOnly`: an import erased at compile time (TypeScript `import type`).
    pub fn type_only(&self) -> bool {
        self.source_location.0 & LOC_TYPE_ONLY != 0
    }

    /// Go `Edge.SetTypeOnly`.
    pub fn set_type_only(&mut self, on: bool) {
        self.set_flag(LOC_TYPE_ONLY, on);
    }

    /// Go `Edge.Deferred`: an `import()` edge, which cannot form a static import cycle.
    pub fn deferred(&self) -> bool {
        self.source_location.0 & LOC_DEFERRED != 0
    }

    /// Go `Edge.SetDeferred`.
    pub fn set_deferred(&mut self, on: bool) {
        self.set_flag(LOC_DEFERRED, on);
    }

    fn set_flag(&mut self, bit: u32, on: bool) {
        self.source_location.0 &= !bit;
        if on {
            self.source_location.0 |= bit;
        }
    }
}

/// Go `Edge.MarshalJSON`: the flags as `type_only` and `deferred`, the location without them.
impl Marshal for Edge {
    fn marshal_json(&self, e: &mut EncodeState) -> Result<(), JsonError> {
        let (type_only, deferred, loc) = (self.type_only(), self.deferred(), self.loc());
        let mut first = true;
        write_field(e, &mut first, "source", &self.source, false)?;
        write_field(e, &mut first, "target", &self.target, false)?;
        write_field(e, &mut first, "relation", &self.relation, false)?;
        write_field(e, &mut first, "confidence", &self.confidence, false)?;
        write_field(e, &mut first, "type_only", &type_only, !type_only)?;
        write_field(e, &mut first, "deferred", &deferred, !deferred)?;
        write_field(
            e,
            &mut first,
            "source_file",
            &self.source_file,
            self.source_file.0 == 0,
        )?;
        write_field(e, &mut first, "source_location", &loc, loc.0 == 0)?;
        write_field(e, &mut first, "weight", &self.weight, self.weight == 0.0)?;
        write_field(
            e,
            &mut first,
            "confidence_score",
            &self.confidence_score,
            self.confidence_score == 0.0,
        )?;
        e.write_raw(b"}");
        Ok(())
    }
}

/// Go's struct decoding of `Edge`: any key case, the last duplicate wins, a `null` or an absent
/// key leaves the value. `type_only` and `deferred` set the flag bits (Go `typeOnlyJSON`,
/// `deferredJSON`), and `source_location` keeps them (Go `Loc.UnmarshalText`).
impl Unmarshal for Edge {
    const GO_TYPE: &'static str = "model.Edge";

    fn unmarshal_json(&mut self, d: &mut DecodeState<'_>) -> Result<(), JsonError> {
        const KEYS: [&str; 12] = [
            "source",
            "target",
            "relation",
            "confidence",
            "type_only",
            "deferred",
            "source_file",
            "source_location",
            "weight",
            "confidence_score",
            "context",
            "also_seen",
        ];
        d.read_struct(&KEYS, |d, key| match key {
            "source" => d.value(&mut self.source),
            "target" => d.value(&mut self.target),
            "relation" => d.value(&mut self.relation),
            "confidence" => d.value(&mut self.confidence),
            "type_only" => {
                let mut on = self.type_only();
                d.value(&mut on)?;
                self.set_type_only(on);
                Ok(())
            }
            "deferred" => {
                let mut on = self.deferred();
                d.value(&mut on)?;
                self.set_deferred(on);
                Ok(())
            }
            "source_file" => d.value(&mut self.source_file),
            "source_location" => d.value(&mut self.source_location),
            "weight" => d.value(&mut self.weight),
            "context" => {
                // #818: as `query::load`, any JSON value is accepted; all but a string is none.
                let mut c = crate::query::Context(self.context.to_string());
                d.value(&mut c)?;
                self.context = context_of(&c);
                Ok(())
            }
            "also_seen" => {
                let mut sites: Vec<CallSite> = Vec::new();
                d.value(&mut sites)?;
                // No key sets `predicates`.
                self.extra = (!sites.is_empty()).then(|| {
                    Box::new(EdgeExtra {
                        also_seen: sites.into_iter().map(|s| s.source_location).collect(),
                        ..EdgeExtra::default()
                    })
                });
                Ok(())
            }
            _ => d.value(&mut self.confidence_score),
        })
    }
}

/// An entry of `also_seen`; its file is the edge's own.
#[derive(Default)]
struct CallSite {
    source_location: Loc,
}

gostd::json_fields!(decode CallSite, "model.CallSite", {
    source_location => "source_location",
});

/// Go `model.Extraction`: one extractor's output for one file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Extraction {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

gostd::json_fields!(decode Extraction, "model.Extraction", {
    nodes => "nodes",
    edges => "edges",
});

/// Go `model.NoNode`: in `src`, tells [`Graph::add_edges_at`] to skip an edge.
pub const NO_NODE: u32 = u32::MAX;

/// Go `model.Graph`: the full directed edge list plus an undirected neighbour set. Nodes are
/// looked up by id with [`Graph::node`] and iterated in insertion order with
/// [`Graph::node_ids`].
#[derive(Debug, Default)]
pub struct Graph {
    /// By position, as `order`.
    pub(super) nodes: Vec<Node>,
    pub(super) edges: Vec<Edge>,
    /// Undirected neighbours by node position, no repeats.
    pub(super) adj: Vec<Vec<u32>>,
    /// Node pairs already in `adj`.
    pub(super) pairs: fasthash::HashSet<u64>,
    /// Edges already stored, by (source position, target position, relation code).
    pub(super) seen: fasthash::HashMap<(u32, u32, u32), u32>,
    /// The same for ids that contain NUL, by the joined key of v0.10.1.
    pub(super) seen_s: HashSet<String>,
    /// Node id -> position in `order`.
    pub(super) index: fasthash::HashMap<Text, u32>,
    /// Node insertion order.
    pub(super) order: Vec<Text>,
    /// Go `Graph.Unclassified`: per lowercased extension, files the walk saw but no extractor handles.
    pub unclassified: BTreeMap<String, i64>,
    /// Go `Graph.OverBudget`: files whose parse the budget stopped.
    pub over_budget: i64,
    /// The `.dart` files among [`Graph::over_budget`]: their limit is fixed (D-482).
    pub over_budget_dart: i64,
    /// Upstream `partial_extraction` (#6182): a file that lost symbols to a syntax error, with the
    /// line of the error and how many symbols it kept.
    pub partial: BTreeMap<String, (u32, usize)>,
    /// Upstream `G.graph["hyperedges"]`: objects whose `nodes` are node ids (#444).
    pub hyperedges: Vec<Value>,
}

/// Go `pairKey`.
fn pair_key(a: u32, b: u32) -> u64 {
    let (a, b) = if a > b { (b, a) } else { (a, b) };
    (u64::from(a) << 32) | u64::from(b)
}

impl Graph {
    /// Go `model.New`.
    pub fn new() -> Graph {
        Graph::default()
    }

    /// Upstream's member check (`build.py`): a member that is no node is dropped, and so is a
    /// hyperedge left with none. Sorted, as `export.py` writes them.
    pub fn set_hyperedges(&mut self, hyperedges: Vec<Value>) {
        let mut kept: Vec<(Vec<u8>, Value)> = hyperedges
            .into_iter()
            .filter_map(|mut h| {
                let Value::Object(m) = &mut h else {
                    return None;
                };
                if let Some(Value::Array(members)) = m.get_mut("nodes") {
                    members.retain(
                        |v| matches!(v, Value::String(id) if self.index.contains_key(id.as_str())),
                    );
                    if members.is_empty() {
                        return None;
                    }
                }
                Some((gostd::json::marshal(&h).ok()?, h))
            })
            .collect();
        kept.sort_by(|a, b| a.0.cmp(&b.0));
        self.hyperedges = kept.into_iter().map(|(_, h)| h).collect();
    }

    /// Go `Graph.Reserve`: room for `n` nodes (fresh node tables, as Go's `make`).
    pub fn reserve(&mut self, n: usize) {
        self.nodes = Vec::with_capacity(n);
        self.index = fasthash::HashMap::with_capacity_and_hasher(n, Default::default());
        self.order = Vec::with_capacity(n);
        self.adj = Vec::with_capacity(n);
    }

    /// Go `Graph.AddNode`: insert or overwrite (last write wins, as `nx.add_node`).
    pub fn add_node(&mut self, n: Node) {
        if let Some(&i) = self.index.get(n.id.as_str()) {
            self.nodes[i as usize] = n;
            return;
        }
        self.index.insert(n.id, self.order.len() as u32);
        self.order.push(n.id);
        self.adj.push(Vec::new());
        self.nodes.push(n);
    }

    /// Go `Graph.AddEdge`: a directed edge between existing nodes; exact (source, target,
    /// relation) duplicates are ignored, both directions and other relations kept.
    pub fn add_edge(&mut self, e: Edge) {
        let Some(&src) = self.index.get(e.source.as_str()) else {
            return;
        };
        let Some(&tgt) = self.index.get(e.target.as_str()) else {
            return;
        };
        if self.store(e, src, tgt).0 {
            self.link(src, tgt);
        }
    }

    /// Go `Graph.AddEdgesAt`: adds `edges[i]` for each `i` of `order`, as `add_edge` would after
    /// setting its endpoints to the ids of the nodes at `src[i]` and `tgt[i]`; `src[i] ==
    /// NO_NODE` skips it. The neighbour lists are linked in `order` first, as Go's goroutine
    /// does; a NUL-key collision relinks them from the kept edges.
    pub fn add_edges_at(&mut self, edges: Vec<Edge>, order: &[i32], src: &[u32], tgt: &[u32]) {
        self.edges.reserve(order.len());
        // The neighbour lists are apart from the edges, so another thread links them.
        let mut links = Graph {
            pairs: take(&mut self.pairs),
            adj: take(&mut self.adj),
            ..Graph::default()
        };
        let mut collided = false;
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for &i in order {
                    let i = i as usize;
                    if src[i] != NO_NODE {
                        links.link(src[i], tgt[i]);
                    }
                }
            });
            let mut edges: Vec<Option<Edge>> = edges.into_iter().map(Some).collect();
            for &i in order {
                let i = i as usize;
                if src[i] == NO_NODE {
                    continue;
                }
                let Some(mut e) = edges[i].take() else {
                    continue;
                };
                let (s, t) = (src[i], tgt[i]);
                if e.source != self.order[s as usize] || e.target != self.order[t as usize] {
                    e.source = self.order[s as usize];
                    e.target = self.order[t as usize];
                    let (keep, by_string) = self.store(e, s, t);
                    collided |= !keep && by_string;
                    continue;
                }
                let (dup, by_string) = self.dup(&e, s, t);
                if !dup {
                    self.edges.push(e);
                } else if by_string {
                    collided = true;
                }
            }
        });
        (self.pairs, self.adj) = (links.pairs, links.adj);
        if collided {
            self.pairs.clear();
            for a in &mut self.adj {
                a.clear();
            }
            for k in 0..self.edges.len() {
                let (s, t) = (
                    self.index[self.edges[k].source.as_str()],
                    self.index[self.edges[k].target.as_str()],
                );
                self.link(s, t);
            }
        }
    }

    /// Go `store`: appends `e` unless an edge with its source, target and relation is there;
    /// `.1` reports that the verdict came from the joined key.
    fn store(&mut self, e: Edge, src: u32, tgt: u32) -> (bool, bool) {
        let (dup, by_string) = self.dup(&e, src, tgt);
        if dup {
            return (false, by_string);
        }
        self.edges.push(e);
        (true, false)
    }

    /// Go `dup`: whether an edge with `e`'s source, target and relation is there, recording
    /// `e`'s if not. Ids or a relation that hold NUL use the old joined key, which let such
    /// edges collide.
    fn dup(&mut self, e: &Edge, src: u32, tgt: u32) -> (bool, bool) {
        let rel = e.relation.as_str();
        if e.source.contains('\0') || e.target.contains('\0') || rel.contains('\0') {
            let k = format!("{}\0{}\0{rel}", e.source, e.target);
            return (!self.seen_s.insert(k), true);
        }
        match self.seen.entry((src, tgt, e.relation.0)) {
            Entry::Vacant(v) => {
                // The caller pushes `e` next.
                v.insert(self.edges.len() as u32);
                (false, false)
            }
            Entry::Occupied(at) => {
                let at = *at.get() as usize;
                note_call_site(&mut self.edges[at], e);
                (true, false)
            }
        }
    }

    /// Go `link`: makes `src` and `tgt` neighbours.
    fn link(&mut self, src: u32, tgt: u32) {
        if self.pairs.insert(pair_key(src, tgt)) {
            self.adj[src as usize].push(tgt);
            if src != tgt {
                self.adj[tgt as usize].push(src);
            }
        }
    }

    /// Go `Graph.HasEdge`: whether an undirected edge connects `a` and `b`.
    pub fn has_edge(&self, a: &str, b: &str) -> bool {
        match (self.index.get(a), self.index.get(b)) {
            (Some(&i), Some(&j)) => self.pairs.contains(&pair_key(i, j)),
            _ => false,
        }
    }

    /// Go `Graph.Degree`: the number of distinct neighbours.
    pub fn degree(&self, id: &str) -> usize {
        self.neighbor_indexes(id).len()
    }

    /// Go `Graph.Neighbors`: neighbour ids, sorted.
    pub fn neighbors(&self, id: &str) -> Vec<String> {
        let mut ns: Vec<String> = self
            .neighbor_indexes(id)
            .iter()
            .map(|&n| self.order[n as usize].to_string())
            .collect();
        ns.sort();
        ns
    }

    /// Go `Graph.Index`: a node's position in [`Graph::node_ids`].
    pub fn index(&self, id: &str) -> Option<u32> {
        self.index.get(id).copied()
    }

    /// Go `Graph.NeighborIndexes`: neighbour positions, in no particular order.
    pub fn neighbor_indexes(&self, id: &str) -> &[u32] {
        match self.index.get(id) {
            Some(&i) => &self.adj[i as usize],
            None => &[],
        }
    }

    /// Go `Graph.NodeIDs`: all node ids in insertion order.
    pub fn node_ids(&self) -> &[Text] {
        &self.order
    }

    /// Go `g.Nodes[id]`.
    pub fn node(&self, id: &str) -> Option<&Node> {
        self.index(id).map(|i| self.node_at(i))
    }

    /// The node at a position of [`Graph::index`].
    pub fn node_at(&self, i: u32) -> &Node {
        &self.nodes[i as usize]
    }

    /// Go `g.Nodes[id]`, for writing.
    pub fn node_mut(&mut self, id: &str) -> Option<&mut Node> {
        self.index(id).map(|i| &mut self.nodes[i as usize])
    }

    /// Go `Graph.NumNodes`.
    pub fn num_nodes(&self) -> usize {
        self.nodes.len()
    }

    /// Go `Graph.NumEdges`.
    pub fn num_edges(&self) -> usize {
        self.edges.len()
    }

    /// Go `Graph.Edges`: every stored edge in insertion order.
    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }
}
