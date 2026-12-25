//! A graph.json as upstream's `export wiki|obsidian|html|svg` sees it: the `nx.Graph` (or `DiGraph`)
//! with its communities and their names.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use gostd::json::{Value, marshal_indent};

use super::cypher::{Row, py_str, read_graph, text};
use super::export::{Error, write_file};
use super::formats::read_object;
use crate::model::Text;
use crate::security::sanitize_label;

pub(super) struct View {
    pub(super) ids: Vec<String>,
    pub(super) nodes: Vec<Row>,
    pub(super) edges: Vec<Row>,
    pub(super) directed: bool,
    /// The `(neighbor, edge)` of each node, in insertion order. Of a directed graph the
    /// outgoing ones; `ins` holds the incoming.
    out: Vec<Vec<(usize, usize)>>,
    ins: Vec<Vec<(usize, usize)>>,
    /// The members of each community, in node order.
    pub(super) communities: BTreeMap<i64, Vec<usize>>,
    /// The names from the labels file, else from the nodes' `community_name`.
    pub(super) labels: BTreeMap<i64, String>,
    /// The `hyperedges` of the graph, at the top or under `graph`.
    pub(super) hyperedges: Vec<Value>,
}

impl View {
    /// `labels` is `.graphify_labels.json`; a missing file leaves the names in graph.json.
    pub(super) fn load(json_path: &Path, labels: &Path) -> Result<View, Error> {
        let (top, rows, links) = read_graph(json_path)?;
        let flag = |k: &str| matches!(top.get(k), Some(Value::Bool(true)));
        let (directed, multigraph) = (flag("directed"), flag("multigraph"));
        let mut v = View {
            ids: Vec::new(),
            nodes: Vec::new(),
            edges: Vec::new(),
            directed,
            out: Vec::new(),
            ins: Vec::new(),
            communities: BTreeMap::new(),
            labels: BTreeMap::new(),
            hyperedges: match top.get("hyperedges").or_else(|| match top.get("graph") {
                Some(Value::Object(g)) => g.get("hyperedges"),
                _ => None,
            }) {
                Some(Value::Array(a)) => a.clone(),
                _ => Vec::new(),
            },
        };
        let mut index = HashMap::new();
        for n in rows {
            let id = n.get("id").map(py_str).unwrap_or_default();
            let i = v.node(&mut index, id);
            v.nodes[i].extend(n);
        }
        // A graph that is not a multigraph keeps one edge per pair, the last one's attributes.
        let mut pairs: HashMap<(usize, usize), usize> = HashMap::new();
        for e in links {
            let end = |k: &str| e.get(k).map(py_str).unwrap_or_default();
            let (s, t) = (end("source"), end("target"));
            let (s, t) = (v.node(&mut index, s), v.node(&mut index, t));
            let key = if directed {
                (s, t)
            } else {
                (s.min(t), s.max(t))
            };
            if !multigraph && let Some(&at) = pairs.get(&key) {
                v.edges[at].extend(e);
                continue;
            }
            let at = v.edges.len();
            pairs.insert(key, at);
            v.edges.push(e);
            v.out[s].push((t, at));
            if directed {
                v.ins[t].push((s, at));
            } else if s != t {
                v.out[t].push((s, at));
            }
        }
        for (i, n) in v.nodes.iter().enumerate() {
            if let Some(c) = text(n, "community").and_then(|c| c.parse().ok()) {
                v.communities.entry(c).or_default().push(i);
            }
        }
        if labels.exists() {
            v.labels = read_object(labels)?
                .iter()
                .filter_map(|(k, name)| Some((k.parse().ok()?, py_str(name))))
                .collect();
        } else {
            for (&c, members) in &v.communities {
                let name = members
                    .iter()
                    .find_map(|&i| text(&v.nodes[i], "community_name"));
                if let Some(name) = name {
                    v.labels.insert(c, name);
                }
            }
        }
        Ok(v)
    }

    /// The index of node `id`, added when new (an edge may name a node the list lacks).
    fn node(&mut self, index: &mut HashMap<String, usize>, id: String) -> usize {
        *index.entry(id).or_insert_with_key(|id| {
            self.ids.push(id.clone());
            self.nodes.push(Row::new());
            self.out.push(Vec::new());
            self.ins.push(Vec::new());
            self.nodes.len() - 1
        })
    }

    /// The `(neighbor, edge)` pairs of node `i`, outgoing ones only when the graph is directed.
    pub(super) fn neighbors(&self, i: usize) -> &[(usize, usize)] {
        &self.out[i]
    }

    pub(super) fn degree(&self, i: usize) -> usize {
        // networkx counts a self-loop twice.
        let loops = self.out[i].iter().filter(|(n, _)| *n == i).count();
        self.out[i].len() + self.ins[i].len() + if self.directed { 0 } else { loops }
    }

    /// Upstream `_incident_edges`: `(node, neighbor, edge, incoming)`, each edge once.
    pub(super) fn incident(&self, nodes: &[usize]) -> Vec<(usize, usize, &Row, bool)> {
        let selected: HashSet<usize> = nodes.iter().copied().collect();
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        for &n in nodes {
            for &(nb, e) in &self.out[n] {
                if seen.insert(e) {
                    found.push((n, nb, &self.edges[e], false));
                }
            }
        }
        for &n in nodes {
            for &(nb, e) in &self.ins[n] {
                if !selected.contains(&nb) && seen.insert(e) {
                    found.push((n, nb, &self.edges[e], true));
                }
            }
        }
        found
    }

    /// The label of node `i` on one line, its id when it has none.
    pub(super) fn label(&self, i: usize) -> String {
        sanitize_label(&text(&self.nodes[i], "label").unwrap_or_else(|| self.ids[i].clone()))
    }

    /// The name of community `c` on one line.
    pub(super) fn community_name(&self, c: i64) -> String {
        match self.labels.get(&c) {
            Some(l) => sanitize_label(l),
            None => format!("Community {c}"),
        }
    }

    /// Upstream `cohesion_score`: the share of possible pairs inside `nodes` that are linked.
    pub(super) fn cohesion(&self, nodes: &[usize]) -> f64 {
        let n = nodes.len();
        if n <= 1 {
            return 1.0;
        }
        let inside: HashSet<usize> = nodes.iter().copied().collect();
        let pairs: HashSet<(usize, usize)> = nodes
            .iter()
            .flat_map(|&a| self.out[a].iter().map(move |&(b, _)| (a, b)))
            .filter(|(a, b)| a != b && inside.contains(b))
            .map(|(a, b)| (a.min(b), a.max(b)))
            .collect();
        pairs.len() as f64 / (n * (n - 1) / 2) as f64
    }
}

/// Upstream `watch.py` (`label_still_applies`, #2298): drops from the labels file each name
/// whose community changed, so a new community does not take a deleted one's name (#911). A name
/// stays when the members shared by the old and the new community of its id are a strict
/// majority of both. Its signature in the `.sig` sidecar goes with it. Returns the ids dropped.
pub fn prune_labels(
    labels: &Path,
    old: &BTreeMap<String, i64>,
    new: &BTreeMap<i64, Vec<Text>>,
) -> Result<usize, Error> {
    // Without the old communities nothing says which names are stale.
    if old.is_empty() || !labels.exists() {
        return Ok(0);
    }
    let mut was: HashMap<i64, usize> = HashMap::new();
    for &c in old.values() {
        *was.entry(c).or_default() += 1;
    }
    let applies = |c: &i64| {
        new.get(c).is_some_and(|now| {
            let shared = now.iter().filter(|&id| old.get(id.as_str()) == Some(c));
            let shared = shared.count();
            shared * 2 > now.len() && shared * 2 > was.get(c).copied().unwrap_or(0)
        })
    };
    let mut names = read_object(labels)?;
    let stale: Vec<String> = names
        .keys()
        .filter(|k| k.parse().is_ok_and(|c| !applies(&c)))
        .cloned()
        .collect();
    if stale.is_empty() {
        return Ok(0);
    }
    let sig = labels.with_file_name(format!(
        "{}.sig",
        labels.file_name().unwrap_or_default().to_string_lossy()
    ));
    // A `.sig` that does not parse is left: upstream reads it as none.
    let mut sigs = read_object(&sig).unwrap_or_default();
    for k in &stale {
        names.remove(k);
        sigs.remove(k);
    }
    let write = |path: &Path, m: BTreeMap<String, Value>| {
        let mut data = marshal_indent(&Value::Object(m), "", "  ").map_err(Error::Json)?;
        data.push(b'\n');
        write_file(path, &data)
    };
    // Labels first, as upstream: a signature that trails reads as stale.
    write(labels, names)?;
    if sig.exists() && !sigs.is_empty() {
        write(&sig, sigs)?;
    }
    Ok(stale.len())
}
