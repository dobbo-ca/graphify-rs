//! Port of `merge.go`: the git merge driver for graph.json, the node and edge union of two files.

use std::collections::HashSet;
use std::path::Path;

use gostd::json::{self, RawMessage, Value};

use super::query::{Error, parsing, read_file};
use crate::export::{hyperedge_source, read_hyperedges};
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
    hyperedges: RawMessage,
    built_at_commit: RawMessage,
}

gostd::json_fields!(decode RawGraph, "query.rawGraph", {
    directed => "directed",
    multigraph => "multigraph",
    graph => "graph",
    nodes => "nodes",
    links => "links",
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

/// Go `Merge`: writes the union of `current` and `other` to `current` (nodes by id, current
/// wins; edges by (source, target, relation); hyperedges by (id, source_file)), or fails on
/// corrupt or oversized input.
pub fn merge(current: &Path, other: &Path) -> Result<(), Error> {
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
    for raw in [&cur.links, &oth.links].into_iter().flatten().flatten() {
        let k: LinkKey =
            json::unmarshal(&raw.0).map_err(|e| Error::Other(format!("parsing link: {e}")))?;
        if seen_link.insert((k.source, k.target, k.relation)) {
            links.push(raw.clone());
        }
    }

    // Upstream `merge-graphs` (#2484): both sides' hyperedges, written to the top level and to a
    // `graph.hyperedges` slot that current already has. All of current's stay; one of other's is
    // dropped when current has its (id, source_file), upstream's identity (#3981).
    let key = |h: &Value| {
        let id = match h {
            Value::Object(m) => m
                .get("id")
                .filter(|v| matches!(v, Value::String(s) if !s.is_empty())),
            _ => None,
        };
        let id =
            id.map(|id| Value::Array(vec![id.clone(), Value::String(hyperedge_source(h).into())]));
        // One without an id is only a duplicate of an equal one.
        json::marshal(id.as_ref().unwrap_or(h)).map_err(|e| Error::Other(e.to_string()))
    };
    let mut hyperedges = read_hyperedges(current);
    let have = hyperedges
        .iter()
        .map(key)
        .collect::<Result<HashSet<_>, _>>()?;
    for h in read_hyperedges(other) {
        if !have.contains(&key(&h)?) {
            hyperedges.push(h);
        }
    }
    let (mut graph, mut top) = (cur.graph, cur.hyperedges);
    if !hyperedges.is_empty() {
        let raw = |v: &Value| {
            json::marshal(v)
                .map(RawMessage)
                .map_err(|e| Error::Other(e.to_string()))
        };
        let union = Value::Array(hyperedges);
        top = raw(&union)?;
        if let Ok(mut attrs) = json::unmarshal::<Value>(&graph.0)
            && let Value::Object(m) = &mut attrs
            && m.contains_key("hyperedges")
        {
            m.insert("hyperedges".into(), union);
            graph = raw(&attrs)?;
        }
    }

    let out = RawGraph {
        directed: cur.directed,
        multigraph: cur.multigraph,
        graph,
        // Go appends to nil slices: none is `null`.
        nodes: (!nodes.is_empty()).then_some(nodes),
        links: (!links.is_empty()).then_some(links),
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
