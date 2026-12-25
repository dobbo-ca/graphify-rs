//! Port of `merge.go`: the git merge driver for graph.json, the node and edge union of two files.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use gostd::json::{self, RawMessage, Value};

use super::query::{Error, edges_list, parsing, read_file};
use crate::export::hyperedge_source;
use crate::goerr::path_error;

/// Go `mergeMaxBytes`.
const MERGE_MAX_BYTES: u64 = 50 * 1024 * 1024;

/// Go `mergeMaxNodes`.
pub(super) const MERGE_MAX_NODES: usize = 100_000;

/// Go `rawGraph`: a graph.json with its nodes and links left as raw JSON. A nil-able Go slice
/// is an `Option`.
#[derive(Default)]
struct RawGraph {
    directed: bool,
    multigraph: bool,
    graph: RawMessage,
    nodes: Option<Vec<RawMessage>>,
    links: Option<Vec<RawMessage>>,
    /// Read when `links` is absent or `null`; never written.
    edges: RawMessage,
    hyperedges: RawMessage,
    built_at_commit: RawMessage,
}

gostd::json_fields!(decode RawGraph, "query.rawGraph", {
    directed => "directed",
    multigraph => "multigraph",
    graph => "graph",
    nodes => "nodes",
    links => "links",
    edges => "edges" omitempty,
    hyperedges => "hyperedges" omitempty,
    built_at_commit => "built_at_commit" omitempty,
});

/// Go `nodeKey`.
#[derive(Default)]
struct NodeKey {
    id: String,
}

gostd::json_fields!(decode NodeKey, "query.nodeKey", { id => "id" });

/// Go `linkKey`.
#[derive(Default)]
struct LinkKey {
    source: String,
    target: String,
    relation: String,
}

gostd::json_fields!(decode LinkKey, "query.linkKey", {
    source => "source",
    target => "target",
    relation => "relation",
});

/// One hyperedge: the bytes to write, and the value to compare.
type Hyperedge = (RawMessage, Value);

#[derive(Default)]
struct HyperSlot {
    hyperedges: RawMessage,
}

gostd::json_fields!(decode HyperSlot, "query.hyperSlot", { hyperedges => "hyperedges" });

fn encode<T: json::Marshal>(v: &T) -> Result<RawMessage, Error> {
    json::marshal(v)
        .map(RawMessage)
        .map_err(|e| Error::Other(e.to_string()))
}

fn decode_value(path: &Path, raw: &RawMessage) -> Result<Value, Error> {
    json::unmarshal(&raw.0).map_err(|e| parsing(path, &e))
}

fn absent(raw: &RawMessage) -> bool {
    raw.0.is_empty() || raw.0 == b"null"
}

/// The `graph` object, when it has a `hyperedges` slot.
fn hyperedge_attrs(path: &Path, graph: &RawMessage) -> Result<Option<Value>, Error> {
    let slot: HyperSlot = match json::unmarshal(&graph.0) {
        Ok(slot) => slot,
        // Not an object: there is no slot.
        Err(_) => return Ok(None),
    };
    if slot.hyperedges.0.is_empty() {
        return Ok(None);
    }
    decode_value(path, graph).map(Some)
}

/// The hyperedges of both slots of one file. A shape that cannot be read is an error, so git
/// reports a conflict and no data goes.
fn hyperedges(path: &Path, g: &RawGraph) -> Result<Vec<Hyperedge>, Error> {
    let slot: HyperSlot = json::unmarshal(&g.graph.0).unwrap_or_default();
    let mut out: Vec<Hyperedge> = Vec::new();
    for list in [&g.hyperedges, &slot.hyperedges] {
        if absent(list) {
            continue;
        }
        let raws: Vec<RawMessage> = json::unmarshal(&list.0).map_err(|e| parsing(path, &e))?;
        let had = out.len();
        for raw in raws {
            let value = decode_value(path, &raw)?;
            if !out[..had].iter().any(|(_, v)| *v == value) {
                out.push((raw, value));
            }
        }
    }
    Ok(out)
}

/// Upstream's identity (#3981): (id, source_file). One without an id is only itself.
fn hyper_key(h: &Value) -> Vec<u8> {
    let id = match h {
        Value::Object(m) => m
            .get("id")
            .filter(|v| matches!(v, Value::String(s) if !s.is_empty())),
        _ => None,
    };
    let id = id.map(|id| Value::Array(vec![id.clone(), Value::String(hyperedge_source(h).into())]));
    json::marshal(id.as_ref().unwrap_or(h)).unwrap_or_default()
}

fn by_key(list: &[Hyperedge]) -> HashMap<Vec<u8>, Vec<&Hyperedge>> {
    let mut out: HashMap<_, Vec<_>> = HashMap::new();
    for h in list {
        out.entry(hyper_key(&h.1)).or_default().push(h);
    }
    out
}

fn same(a: Option<&Vec<&Hyperedge>>, b: Option<&Vec<&Hyperedge>>) -> bool {
    let values = |x: Option<&Vec<&Hyperedge>>| {
        x.into_iter()
            .flatten()
            .map(|h| h.1.clone())
            .collect::<Vec<_>>()
    };
    values(a) == values(b)
}

/// The three-way union, key by key: the side that changed a key from the base wins, so a
/// deletion or an edit on one side holds. Where both changed it, current wins, but an edit beats
/// a deletion.
fn merge_hyperedges(
    base: &[Hyperedge],
    mine: Vec<Hyperedge>,
    theirs: Vec<Hyperedge>,
) -> Vec<RawMessage> {
    let (base, ours, other) = (by_key(base), by_key(&mine), by_key(&theirs));
    let mut out = Vec::new();
    let mut done = HashSet::new();
    for h in mine.iter().chain(&theirs) {
        let k = hyper_key(&h.1);
        if !done.insert(k.clone()) {
            continue;
        }
        let (b, c, o) = (base.get(&k), ours.get(&k), other.get(&k));
        let take = if same(c, b) || c.is_none() && !same(o, b) {
            o
        } else {
            c
        };
        out.extend(take.into_iter().flatten().map(|h| h.0.clone()));
    }
    out
}

/// Go `Merge`: writes the union of `current` and `other` to `current` (nodes by id, current
/// wins; edges by (source, target, relation); hyperedges three-way against `base`), or fails on
/// corrupt or oversized input.
pub fn merge(base: &Path, current: &Path, other: &Path) -> Result<(), Error> {
    let cur = load_raw_graph(current)?;
    let oth = load_raw_graph(other)?;

    let mut nodes = Vec::new();
    let mut seen_node = HashSet::new();
    for raw in [&cur.nodes, &oth.nodes].into_iter().flatten().flatten() {
        let k: NodeKey =
            json::unmarshal(&raw.0).map_err(|e| Error::Other(format!("parsing node: {e}")))?;
        if seen_node.insert(k.id) {
            nodes.push(raw.clone());
        }
    }
    if nodes.len() > MERGE_MAX_NODES {
        return Err(Error::Other(format!(
            "merged graph has {} nodes, exceeds {MERGE_MAX_NODES}-node cap",
            nodes.len()
        )));
    }

    let mut links = Vec::new();
    let mut seen_link = HashSet::new();
    let list = |path: &Path, g: &RawGraph| match &g.links {
        Some(links) => Ok(Some(links.clone())),
        None => edges_list::<Vec<RawMessage>>(&g.edges).map_err(|e| parsing(path, &e)),
    };
    let lists = [list(current, &cur)?, list(other, &oth)?];
    for raw in lists.iter().flatten().flatten() {
        let k: LinkKey =
            json::unmarshal(&raw.0).map_err(|e| Error::Other(format!("parsing link: {e}")))?;
        if seen_link.insert((k.source, k.target, k.relation)) {
            links.push(raw.clone());
        }
    }

    let (mine, theirs) = (hyperedges(current, &cur)?, hyperedges(other, &oth)?);
    let (mut graph, mut top) = (cur.graph, cur.hyperedges);
    if !mine.is_empty() || !theirs.is_empty() {
        // git hands an empty base for a file that both sides added.
        let base = match std::fs::metadata(base) {
            Ok(m) if m.len() > 0 => hyperedges(base, &load_raw_graph(base)?)?,
            _ => Vec::new(),
        };
        let union = merge_hyperedges(&base, mine, theirs);
        top = encode(&union)?;
        // A `graph.hyperedges` slot that current already has holds the same list.
        if let Some(mut attrs) = hyperedge_attrs(current, &graph)?
            && let Value::Object(m) = &mut attrs
        {
            m.insert("hyperedges".into(), decode_value(current, &top)?);
            graph = encode(&attrs)?;
        }
    }

    let out = RawGraph {
        directed: cur.directed,
        multigraph: cur.multigraph,
        graph,
        // Go appends to nil slices: none is `null`.
        nodes: (!nodes.is_empty()).then_some(nodes),
        links: (!links.is_empty()).then_some(links),
        edges: RawMessage::default(),
        hyperedges: top,
        built_at_commit: cur.built_at_commit,
    };
    let mut data = json::marshal_indent(&out, "", "  ").map_err(|e| Error::Other(e.to_string()))?;
    if !crate::export::pretty_json() {
        let mut c = Vec::with_capacity(data.len());
        json::compact(&mut c, &data, false).map_err(|e| Error::Other(e.to_string()))?;
        data = c;
    }
    std::fs::write(current, data)
        .map_err(|e| Error::Other(path_error("open", current, &e).to_string()))
}

/// Go `loadRawGraph`: rejects a file over the byte cap before parsing it.
fn load_raw_graph(path: &Path) -> Result<RawGraph, Error> {
    let size = std::fs::metadata(path)
        .map_err(|e| {
            Error::Other(format!(
                "cannot stat {}: {}",
                path.display(),
                path_error("stat", path, &e)
            ))
        })?
        .len();
    if size > MERGE_MAX_BYTES {
        return Err(Error::Other(format!(
            "graph file {} is {size} bytes, exceeds {MERGE_MAX_BYTES}-byte cap",
            path.display()
        )));
    }
    let data = read_file(path)?;
    json::unmarshal(&data).map_err(|e| parsing(path, &e))
}
