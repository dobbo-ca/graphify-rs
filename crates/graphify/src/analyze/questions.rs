//! Port of upstream 0.9.126 `analyze.py` `suggest_questions` (#373); graphify-go has none.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use super::analyze::{is_concept_node, is_file_node, method_ids};
use crate::cluster::{node_community, scores};
use crate::extract::is_schema_id;
use crate::model::{Confidence, Graph, Relation, Text, is_value};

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
    communities: &BTreeMap<i64, Vec<Text>>,
    names: &BTreeMap<i64, String>,
    top_n: usize,
) -> Vec<Question> {
    let isolated = isolated_nodes(g);
    let cohesion = scores(g, communities);
    let between = bridge_scores(g, communities);
    questions_from(g, communities, names, top_n, &isolated, &cohesion, between)
}

/// What [`suggest_questions`] bridges on: none without an edge or a community to connect.
pub(crate) fn bridge_scores(g: &Graph, communities: &BTreeMap<i64, Vec<Text>>) -> Vec<f64> {
    if g.num_edges() == 0 || communities.is_empty() {
        return Vec::new();
    }
    betweenness(g)
}

/// [`suggest_questions`] from the analyses the report has already made, of the same graph and
/// communities: [`isolated_nodes`], [`scores`] and [`bridge_scores`].
pub(crate) fn questions_from(
    g: &Graph,
    communities: &BTreeMap<i64, Vec<Text>>,
    names: &BTreeMap<i64, String>,
    top_n: usize,
    isolated: &[&Text],
    cohesion: &BTreeMap<i64, f64>,
    between: Vec<f64>,
) -> Vec<Question> {
    let ids = g.node_ids();
    let methods = method_ids(g);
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

    if !between.is_empty() {
        let mut bridges: Vec<(&Text, f64)> =
            ids.iter().zip(between).filter(|(_, s)| *s > 0.0).collect();
        bridges.sort_by(|a, b| b.1.total_cmp(&a.1));
        let bridges = bridges
            .into_iter()
            .filter(|(id, _)| !is_file_node(g, id, &methods) && !is_concept_node(g, id));
        for (id, score) in bridges.take(3) {
            let cid = community.get(id).copied();
            let others: BTreeSet<i64> = g
                .neighbor_indexes(id)
                .iter()
                .filter(|&&n| !is_schema_id(&ids[n as usize]))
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

    let mut top: Vec<&Text> = ids.iter().collect();
    top.sort_by_cached_key(|id| Reverse(g.degree(id)));
    for id in top
        .into_iter()
        .filter(|id| !is_file_node(g, id, &methods))
        .take(5)
    {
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
        let score = cohesion[&cid];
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
pub fn isolated_nodes(g: &Graph) -> Vec<&Text> {
    let methods = method_ids(g);
    let mut not_contained: HashSet<&str> = HashSet::new();
    for e in g.edges() {
        if e.relation != Relation::CONTAINS {
            not_contained.extend([e.source.as_str(), e.target.as_str()]);
        }
    }
    g.node_ids()
        .iter()
        .filter(|id| {
            if g.degree(id) > 1 {
                return false;
            }
            let n = g.node(id).unwrap();
            let ast = n
                .source_location
                .strip_prefix('L')
                .is_some_and(|l| l.starts_with(|c: char| c.is_ascii_digit()));
            !is_file_node(g, id, &methods)
                && !is_concept_node(g, id)
                && !(ast && g.degree(id) == 1 && !not_contained.contains(id.as_str()))
                && n.file_type != "rationale"
                // D-265, D-340, D-390, D-391: always a leaf, so no sign of a missing edge.
                && !is_value(&n.attributes)
        })
        .collect()
}

/// The searches of [`betweenness`] that run at once. Each holds about 32 bytes per node, so a
/// machine with many cores must not have one for each.
const MAX_SEARCHES: usize = 8;

/// Normalized betweenness centrality by node position (Brandes, undirected, unweighted), as
/// networkx. Above [`SAMPLE_ABOVE`] nodes only [`SAMPLES`] sources are searched: evenly spaced
/// ones, where upstream draws them with Python's seeded generator (D-467).
fn betweenness(g: &Graph) -> Vec<f64> {
    let ids = g.node_ids();
    let n = ids.len();
    // No path goes through a SQL schema: it would be a way around each real bridge (D-972).
    let schema: Vec<bool> = ids.iter().map(|id| is_schema_id(id)).collect();
    let adj: Vec<Cow<'_, [u32]>> = (ids.iter().zip(&schema))
        .map(|(id, &own)| {
            let nbs = g.neighbor_indexes(id);
            if own || nbs.iter().any(|&w| schema[w as usize]) {
                let keep = |w: &&u32| !own && !schema[**w as usize];
                Cow::Owned(nbs.iter().filter(keep).copied().collect())
            } else {
                Cow::Borrowed(nbs)
            }
        })
        .collect();
    let k = if n > SAMPLE_ABOVE { SAMPLES } else { n };
    // Each search has its own state; the scores are added in the order of the sources, so the sums
    // do not depend on the threads. A small graph is not worth a thread.
    let workers = if n > SAMPLE_ABOVE {
        std::thread::available_parallelism().map_or(1, |w| w.get().min(MAX_SEARCHES))
    } else {
        1
    };
    let mut score = vec![0.0; n];
    let mut sampled = vec![false; n];
    let mut searches: Vec<Search> = (0..workers).map(|_| Search::new(n)).collect();
    let sources: Vec<usize> = (0..k).map(|i| i * n / k).collect();
    for batch in sources.chunks(workers) {
        if let [source] = batch {
            searches[0].run(*source, &adj);
        } else {
            std::thread::scope(|s| {
                for (search, &source) in searches.iter_mut().zip(batch) {
                    let adj = &adj;
                    s.spawn(move || search.run(source, adj));
                }
            });
        }
        for (search, &source) in searches.iter_mut().zip(batch) {
            sampled[source] = true;
            for v in search.queue.drain(..) {
                if v != source {
                    score[v] += search.at[v].delta;
                }
                search.at[v] = Visit::default();
            }
        }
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

/// What one search knows of a node: its distance + 1 (0 is not reached), the number of shortest
/// paths to it, and the dependency of the source on it.
#[derive(Clone, Default)]
struct Visit {
    dist: u32,
    paths: f64,
    delta: f64,
}

/// One breadth-first search of [`betweenness`], with the nodes it reached in order.
struct Search {
    at: Vec<Visit>,
    queue: Vec<usize>,
}

impl Search {
    fn new(n: usize) -> Search {
        Search {
            at: vec![Visit::default(); n],
            queue: Vec::new(),
        }
    }

    fn run(&mut self, source: usize, adj: &[Cow<'_, [u32]>]) {
        let Search { at, queue } = self;
        (at[source].dist, at[source].paths) = (1, 1.0);
        queue.push(source);
        let mut head = 0;
        while head < queue.len() {
            let v = queue[head];
            head += 1;
            let (next, paths) = (at[v].dist + 1, at[v].paths);
            for &w in adj[v].iter() {
                let to = &mut at[w as usize];
                if to.dist == 0 {
                    to.dist = next;
                    queue.push(w as usize);
                }
                if to.dist == next {
                    to.paths += paths;
                }
            }
        }
        // Farthest first: each node's dependency is complete before its predecessors read it.
        for &v in queue.iter().rev() {
            let (next, paths) = (at[v].dist + 1, at[v].paths);
            let mut delta = 0.0;
            for &w in adj[v].iter() {
                let from = &at[w as usize];
                if from.dist == next {
                    delta += paths / from.paths * (1.0 + from.delta);
                }
            }
            at[v].delta = delta;
        }
    }
}

#[cfg(test)]
mod betweenness_tests {
    use super::*;
    use crate::model::{Edge, Node};

    /// #371: on a line of nodes the score of a node is the count of (source, target) pairs on its
    /// two sides, whichever thread searched from the source.
    #[test]
    fn sampled_searches_add_up_on_a_line() {
        let n = SAMPLE_ABOVE + 234;
        let mut g = Graph::new();
        for i in 0..n {
            g.add_node(Node {
                id: i.to_string().into(),
                ..Node::default()
            });
        }
        for i in 1..n {
            g.add_edge(Edge {
                source: (i - 1).to_string().into(),
                target: i.to_string().into(),
                ..Edge::default()
            });
        }
        let sources: Vec<usize> = (0..SAMPLES).map(|i| i * n / SAMPLES).collect();
        for (v, score) in betweenness(&g).into_iter().enumerate() {
            let pairs: usize = (sources.iter())
                .map(|&s| match s.cmp(&v) {
                    std::cmp::Ordering::Less => n - 1 - v,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => v,
                })
                .sum();
            let others = SAMPLES - usize::from(sources.contains(&v));
            assert_eq!(score, pairs as f64 / (others * (n - 2)) as f64, "node {v}");
        }
    }
}
