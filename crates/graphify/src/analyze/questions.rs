//! Port of upstream 0.9.126 `analyze.py` `suggest_questions` (#373); graphify-go has none.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use super::analyze::{is_concept_node, is_file_node};
use crate::cluster::{cohesion, node_community};
use crate::model::{Confidence, Graph, JS_VALUE, PY_VALUE, Relation};

/// Upstream samples the betweenness sources above this many nodes, and takes this many.
const SAMPLE_ABOVE: usize = 1000;
const SAMPLES: usize = 100;

/// One suggested question. `kind` is upstream's `type`; the question is empty for `no_signal`.
#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub kind: &'static str,
    pub question: String,
    pub why: String,
}

/// Upstream `suggest_questions`: up to `top_n` questions from ambiguous edges, bridge nodes,
/// inferred edges, weakly connected nodes and low-cohesion communities, one of each kind in turn.
/// `names` holds the community labels.
pub fn suggest_questions(
    g: &Graph,
    communities: &BTreeMap<i64, Vec<String>>,
    names: &BTreeMap<i64, String>,
    top_n: usize,
) -> Vec<Question> {
    let ids = g.node_ids();
    let node = |id: &str| g.node(id).unwrap();
    let label = |id: &str| g.node(id).unwrap().label.as_str();
    let community = node_community(communities);
    let name = |cid: i64| {
        names
            .get(&cid)
            .cloned()
            .unwrap_or_else(|| format!("Community {cid}"))
    };
    // By kind, in the order of upstream's passes.
    let mut kinds: [Vec<Question>; 5] = Default::default();
    let mut ask = |kind: usize, name: &'static str, question: String, why: String| {
        kinds[kind].push(Question {
            kind: name,
            question,
            why,
        });
    };

    // One question per pair, as upstream's `nx.Graph` holds one edge per pair.
    let mut asked: HashSet<(&str, &str)> = HashSet::new();
    for e in g.edges() {
        let (s, t) = (e.source.as_str(), e.target.as_str());
        if e.confidence == Confidence::AMBIGUOUS && asked.insert((s.min(t), s.max(t))) {
            ask(
                0,
                "ambiguous_edge",
                format!(
                    "What is the exact relationship between `{}` and `{}`?",
                    label(&e.source),
                    label(&e.target)
                ),
                format!(
                    "Edge tagged AMBIGUOUS (relation: {}) - confidence is low.",
                    e.relation
                ),
            );
        }
    }

    if g.num_edges() > 0 {
        let scores = betweenness(g);
        let mut bridges: Vec<(&String, f64)> = ids
            .iter()
            .zip(scores)
            .filter(|(id, s)| *s > 0.0 && !is_file_node(g, id) && !is_concept_node(g, id))
            .collect();
        bridges.sort_by(|a, b| b.1.total_cmp(&a.1));
        for (id, score) in bridges.into_iter().take(3) {
            let cid = community.get(id).copied();
            let others: BTreeSet<i64> = g
                .neighbor_indexes(id)
                .iter()
                .filter_map(|&n| community.get(&ids[n as usize]).copied())
                .filter(|&c| Some(c) != cid)
                .collect();
            if others.is_empty() {
                continue;
            }
            let others: Vec<String> = others
                .into_iter()
                .map(|c| format!("`{}`", name(c)))
                .collect();
            ask(
                1,
                "bridge_node",
                format!(
                    "Why does `{}` connect `{}` to {}?",
                    label(id),
                    cid.map_or_else(|| "unknown".to_string(), name),
                    others.join(", ")
                ),
                format!(
                    "High betweenness centrality ({score:.3}) - this node is a cross-community bridge."
                ),
            );
        }
    }

    let mut top: Vec<&String> = ids.iter().filter(|id| !is_file_node(g, id)).collect();
    top.sort_by_key(|id| Reverse(g.degree(id)));
    for id in top.into_iter().take(5) {
        // The neighbours an INFERRED edge reaches, each once, in edge order.
        let mut others: Vec<&str> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for e in g.edges() {
            if e.confidence != Confidence::INFERRED {
                continue;
            }
            let other = if e.source == *id {
                &e.target
            } else if e.target == *id {
                &e.source
            } else {
                continue;
            };
            if seen.insert(other) {
                others.push(other);
            }
        }
        if others.len() >= 2 {
            let (n, l) = (others.len(), label(id));
            ask(
                2,
                "verify_inferred",
                format!(
                    "Are the {n} inferred relationships involving `{l}` (e.g. with `{}` and `{}`) actually correct?",
                    label(others[0]),
                    label(others[1])
                ),
                format!(
                    "`{l}` has {n} INFERRED edges - model-reasoned connections that need verification."
                ),
            );
        }
    }

    let isolated = isolated_nodes(g);
    if !isolated.is_empty() {
        let semantic = ids
            .iter()
            .any(|id| matches!(node(id).file_type.as_str(), "document" | "paper" | "image"));
        let reason = if semantic {
            "possible documentation gaps or missing edges"
        } else {
            "possible missing edges"
        };
        let shown: Vec<String> = isolated
            .iter()
            .take(3)
            .map(|id| format!("`{}`", label(id)))
            .collect();
        ask(
            3,
            "isolated_nodes",
            format!(
                "What connects {} to the rest of the system?",
                shown.join(", ")
            ),
            format!(
                "{} weakly-connected nodes found - {reason}.",
                isolated.len()
            ),
        );
    }

    for (&cid, nodes) in communities {
        let score = cohesion(g, nodes);
        if score < 0.15 && nodes.len() >= 5 {
            ask(
                4,
                "low_cohesion",
                format!(
                    "Should `{}` be split into smaller, more focused modules?",
                    name(cid)
                ),
                format!(
                    "Cohesion score {score:?} - nodes in this community are weakly interconnected."
                ),
            );
        }
    }

    let longest = kinds.iter().map(Vec::len).max().unwrap_or(0);
    if longest == 0 {
        return vec![Question {
            kind: "no_signal",
            question: String::new(),
            why: "Not enough signal to generate questions. This usually means the corpus has no AMBIGUOUS edges, no bridge nodes, no INFERRED relationships, and all communities are tightly cohesive. Add more files to extract richer edges.".to_string(),
        }];
    }
    (0..longest)
        .flat_map(|row| kinds.iter().filter_map(move |k| k.get(row)))
        .take(top_n)
        .cloned()
        .collect()
}

/// Upstream's weakly connected nodes, for this question and the report's Knowledge Gaps: at
/// most one connection, and not a file, concept, rationale or value node, nor a declaration
/// whose only edge is its file's `contains`.
pub fn isolated_nodes(g: &Graph) -> Vec<&String> {
    let mut not_contained: BTreeSet<&str> = BTreeSet::new();
    for e in g.edges() {
        if e.relation != Relation::CONTAINS {
            not_contained.extend([e.source.as_str(), e.target.as_str()]);
        }
    }
    g.node_ids()
        .iter()
        .filter(|id| {
            let n = g.node(id).unwrap();
            let ast = n
                .source_location
                .strip_prefix('L')
                .is_some_and(|l| l.starts_with(|c: char| c.is_ascii_digit()));
            g.degree(id) <= 1
                && !is_file_node(g, id)
                && !is_concept_node(g, id)
                && !(ast && g.degree(id) == 1 && !not_contained.contains(id.as_str()))
                && n.file_type != "rationale"
                // D-265, D-340: always a leaf, so no sign of a missing edge.
                && !n.attributes.contains_key(PY_VALUE)
                && !n.attributes.contains_key(JS_VALUE)
        })
        .collect()
}

/// Normalized betweenness centrality by node position (Brandes, undirected, unweighted), as
/// networkx. Above [`SAMPLE_ABOVE`] nodes only [`SAMPLES`] sources are searched: evenly spaced
/// ones, where upstream draws them with Python's seeded generator (D-467).
fn betweenness(g: &Graph) -> Vec<f64> {
    let ids = g.node_ids();
    let n = ids.len();
    let adj: Vec<&[u32]> = ids.iter().map(|id| g.neighbor_indexes(id)).collect();
    let k = if n > SAMPLE_ABOVE { SAMPLES } else { n };
    let mut score = vec![0.0; n];
    let mut sampled = vec![false; n];
    let (mut dist, mut paths, mut delta) = (vec![usize::MAX; n], vec![0.0; n], vec![0.0; n]);
    let mut queue = Vec::with_capacity(n);
    for i in 0..k {
        let source = i * n / k;
        sampled[source] = true;
        dist[source] = 0;
        paths[source] = 1.0;
        queue.push(source);
        let mut head = 0;
        while head < queue.len() {
            let v = queue[head];
            head += 1;
            for &w in adj[v] {
                let w = w as usize;
                if dist[w] == usize::MAX {
                    dist[w] = dist[v] + 1;
                    queue.push(w);
                }
                if dist[w] == dist[v] + 1 {
                    paths[w] += paths[v];
                }
            }
        }
        // Farthest first: each node's dependency is complete before its predecessors read it.
        for &v in queue.iter().rev() {
            for &w in adj[v] {
                let w = w as usize;
                if dist[w] == dist[v] + 1 {
                    delta[v] += paths[v] / paths[w] * (1.0 + delta[w]);
                }
            }
            if v != source {
                score[v] += delta[v];
            }
        }
        for &v in &queue {
            (dist[v], paths[v], delta[v]) = (usize::MAX, 0.0, 0.0);
        }
        queue.clear();
    }
    if n > 2 {
        for (i, s) in score.iter_mut().enumerate() {
            // A sampled source cannot lie on a path from itself.
            let sources = if k == n {
                n - 1
            } else if sampled[i] {
                k - 1
            } else {
                k
            };
            *s /= (sources * (n - 2)) as f64;
        }
    }
    score
}
