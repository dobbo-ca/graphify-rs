//! A graph.json as upstream's `export wiki|obsidian|html|svg` sees it: the `nx.Graph` (or `DiGraph`)
//! with its communities and their names.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use gostd::json::{Encoder, Value};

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
        View::from_rows(top, rows, links, labels)
    }

    /// [`View::load`] of a document already in parts.
    pub(super) fn from_rows(
        top: Row,
        rows: Vec<Row>,
        links: Vec<Row>,
        labels: &Path,
    ) -> Result<View, Error> {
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
/// goes to the new community that shares with its old one a strict majority of both, whatever
/// its id now is. After a graph without communities, a name goes to the community with its saved
/// signature; without a `.sig` all names stay if the community count is the same, else none.
/// Its signature in the `.sig` sidecar goes with it, rewritten from the members it has now
/// (upstream writes the current ones). Returns the number of names dropped.
pub fn prune_labels(
    labels: &Path,
    old: &BTreeMap<String, i64>,
    new: &BTreeMap<i64, Vec<Text>>,
) -> Result<usize, Error> {
    if !labels.exists() {
        return Ok(0);
    }
    let names = read_object(labels)?;
    let sig = labels.with_file_name(format!(
        "{}.sig",
        labels.file_name().unwrap_or_default().to_string_lossy()
    ));
    // A `.sig` that does not parse is left: upstream reads it as none.
    let sigs = read_object(&sig).ok();
    // The new id of each old one.
    let mut moved: HashMap<i64, i64> = HashMap::new();
    if !old.is_empty() {
        let mut was: HashMap<i64, usize> = HashMap::new();
        for &c in old.values() {
            *was.entry(c).or_default() += 1;
        }
        for (&k, now) in new {
            let mut shared: HashMap<i64, usize> = HashMap::new();
            for c in now.iter().filter_map(|id| old.get(id.as_str())) {
                *shared.entry(*c).or_default() += 1;
            }
            moved.extend(
                shared
                    .into_iter()
                    .filter(|&(c, n)| n * 2 > now.len() && n * 2 > was[&c])
                    .map(|(c, _)| (c, k)),
            );
        }
    } else if let Some(saved) = sigs.as_ref().filter(|s| !s.is_empty()) {
        let current: HashMap<String, i64> = new.iter().map(|(&k, m)| (member_sig(m), k)).collect();
        for (c, v) in saved {
            if let (Ok(c), Value::String(v)) = (c.parse(), v)
                && let Some(&k) = current.get(v)
            {
                moved.insert(c, k);
            }
        }
    } else if names.len() == new.len() {
        return Ok(0);
    }
    let ids = || names.keys().filter_map(|k| k.parse::<i64>().ok());
    let unchanged = ids().all(|c| moved.get(&c) == Some(&c));
    if unchanged && old.is_empty() {
        return Ok(0);
    }
    let dropped = ids().filter(|c| !moved.contains_key(c)).count();
    let remap = |m: BTreeMap<String, Value>| -> BTreeMap<String, Value> {
        m.into_iter()
            .filter_map(|(k, v)| match k.parse::<i64>() {
                Ok(c) => moved.get(&c).map(|n| (n.to_string(), v)),
                Err(_) => Some((k, v)),
            })
            .collect()
    };
    let write = |path: &Path, m: BTreeMap<String, Value>| {
        let mut data = Vec::new();
        let mut enc = Encoder::new(&mut data);
        enc.set_indent("", "  ");
        // As upstream: the names the user wrote keep their `<`, `>` and `&`.
        enc.set_escape_html(false);
        enc.encode(&Value::Object(m)).map_err(Error::Json)?;
        write_file(path, &data)
    };
    // With the old communities, a kept name's signature is that of its members now: a stale one
    // would drop the name after the next unclustered graph.
    let new_sigs = sigs.as_ref().map(|s| {
        if old.is_empty() {
            return remap(s.clone());
        }
        let current = |c: &i64| Value::String(member_sig(&new[c]));
        ids()
            .filter_map(|c| moved.get(&c))
            .map(|n| (n.to_string(), current(n)))
            .collect()
    });
    // Labels first, as upstream: a signature that trails reads as stale.
    if !unchanged {
        write(labels, remap(names))?;
    }
    if let Some(m) = new_sigs
        && Some(&m) != sigs.as_ref()
    {
        write(&sig, m)?;
    }
    Ok(dropped)
}

/// Upstream `cluster.py` `community_member_sigs`.
fn member_sig(members: &[Text]) -> String {
    let mut ids: Vec<&str> = members.iter().map(|m| m.as_str()).collect();
    ids.sort();
    let raw: String = ids.iter().flat_map(|id| [id, "\0"]).collect();
    gostd::sha256::sum256(raw.as_bytes())[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
