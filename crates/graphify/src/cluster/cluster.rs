//! Port of `cluster.go`: Louvain, oversized-community split, and stable community ids.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Mutex, PoisonError};
use std::thread;

use gostd::strings::trim_space;

use super::louvain::{modularize, modularize_weighted};
use crate::extract::is_schema_id;
use crate::model::{Confidence, Graph, Text};

/// Go `maxCommunityFraction` (cluster.go:14): communities larger than this share of the graph are
/// split.
const MAX_COMMUNITY_FRACTION: f64 = 0.25;
/// Go `minSplitSize` (cluster.go:15): ...but only if they have at least this many nodes.
const MIN_SPLIT_SIZE: i64 = 10;
/// Upstream `_COHESION_SPLIT_THRESHOLD`: communities below this cohesion are split again...
const COHESION_SPLIT_THRESHOLD: f64 = 0.05;
/// ...if they have at least this many nodes (upstream `_COHESION_SPLIT_MIN_SIZE`).
const COHESION_SPLIT_MIN_SIZE: usize = 50;
/// Go `seed` (cluster.go:16).
pub(super) const SEED: u64 = 42;

/// The `--resolution` and `--exclude-hubs` settings of a run (#413).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Knobs {
    /// Above 1.0 gives more, smaller communities; `None` is 1.0.
    pub resolution: Option<f64>,
    /// Nodes above this degree percentile (1-100) are hubs; 0 is off.
    pub exclude_hubs: i64,
}

/// Go `Cluster` (cluster.go:20): partitions `g` into communities, `communityID -> sorted node IDs`.
pub fn cluster(g: &Graph) -> BTreeMap<i64, Vec<Text>> {
    cluster_with(g, Knobs::default())
}

/// [`cluster`] with upstream's `resolution` and `exclude_hubs_percentile`.
pub fn cluster_with(g: &Graph, knobs: Knobs) -> BTreeMap<i64, Vec<Text>> {
    if g.num_nodes() == 0 {
        return BTreeMap::new();
    }
    let resolution = knobs.resolution.unwrap_or(1.0);
    let weak = weak_pairs(g);
    // A SQL schema holds objects of unrelated files: it joins a community, but shapes none (D-972).
    let ids: Vec<Text> = (g.node_ids().iter())
        .filter(|id| !is_schema_id(id))
        .copied()
        .collect();
    let groups = if knobs.exclude_hubs > 0 && !ids.is_empty() {
        without_hubs(g, &weak, &ids, knobs.exclude_hubs, resolution)
    } else {
        louvain(g, &weak, &ids, resolution)
    };

    // Split any community that dominates the graph.
    let mut max_size = MIN_SPLIT_SIZE;
    let frac = (ids.len() as f64 * MAX_COMMUNITY_FRACTION) as i64;
    if frac > max_size {
        max_size = frac;
    }
    let last = split_where(g, &weak, groups, |nodes| nodes.len() as i64 > max_size);
    // Upstream's second pass, once: a hub such as a README can hold unrelated parts together.
    let mut split = split_where(g, &weak, last, |nodes| {
        nodes.len() >= COHESION_SPLIT_MIN_SIZE && cohesion(g, nodes) < COHESION_SPLIT_THRESHOLD
    });
    if ids.len() < g.num_nodes() {
        let schemas: Vec<bool> = g.node_ids().iter().map(|id| is_schema_id(id)).collect();
        join_neighbours(g, &mut split, &[&schemas]);
    }
    reindex_by_size(split)
}

/// The node position pairs, lower first, that only AMBIGUOUS edges link. They count half in the
/// partition (upstream `ambiguous_scale=0.5`, #4199).
fn weak_pairs(g: &Graph) -> HashSet<(u32, u32)> {
    let pair = |e: &crate::model::Edge| {
        let (a, b) = (g.index(&e.source)?, g.index(&e.target)?);
        Some((a.min(b), a.max(b)))
    };
    let (weak, strong): (Vec<_>, Vec<_>) = g
        .edges()
        .iter()
        .partition(|e| e.confidence == Confidence::AMBIGUOUS);
    let mut out: HashSet<(u32, u32)> = weak.into_iter().filter_map(pair).collect();
    if !out.is_empty() {
        for p in strong.into_iter().filter_map(pair) {
            out.remove(&p);
        }
    }
    out
}

/// Go `louvain` (cluster.go:44): Louvain over the induced subgraph on `node_set`, as string-ID
/// groups. An edge of a `weak` pair weighs 0.5, any other 1.
pub(super) fn louvain(
    g: &Graph,
    weak: &HashSet<(u32, u32)>,
    node_set: &[Text],
    resolution: f64,
) -> Vec<Vec<Text>> {
    // Position in node_set of each graph node, -1 outside it.
    let mut local = vec![-1i64; g.num_nodes()];
    for (i, id) in node_set.iter().enumerate() {
        if let Some(at) = g.index(id) {
            local[at as usize] = i as i64;
        }
    }
    // Neighbor order is free: modularize gives the same result for any order.
    let mut adj: Vec<Vec<i64>> = vec![Vec::new(); node_set.len()];
    for (i, id) in node_set.iter().enumerate() {
        for &nb in g.neighbor_indexes(id) {
            let j = local[nb as usize];
            if j >= 0 && j != i as i64 {
                adj[i].push(j);
            }
        }
    }

    let groups = if weak.is_empty() {
        modularize(&adj, resolution)
    } else {
        // Position in the graph of each node of node_set that has a neighbour.
        let at: Vec<u32> = node_set
            .iter()
            .map(|id| g.index(id).unwrap_or(u32::MAX))
            .collect();
        let w = adj
            .iter()
            .enumerate()
            .flat_map(|(i, row)| {
                let at = &at;
                row.iter().map(move |&j| {
                    let (a, b) = (at[i], at[j as usize]);
                    if weak.contains(&(a.min(b), a.max(b))) {
                        0.5
                    } else {
                        1.0
                    }
                })
            })
            .collect();
        modularize_weighted(&adj, w, resolution)
    };
    groups
        .into_iter()
        .map(|comm| comm.into_iter().map(|n| node_set[n as usize]).collect())
        .collect()
}

/// Upstream `cluster()` with `exclude_hubs_percentile` (cluster.py, #919): hubs stay out of the
/// partition and join the community most of their neighbours are in, as do the nodes whose only
/// neighbours are hubs.
fn without_hubs(
    g: &Graph,
    weak: &HashSet<(u32, u32)>,
    nodes: &[Text],
    percentile: i64,
    resolution: f64,
) -> Vec<Vec<Text>> {
    let ids = g.node_ids();
    let degree = |id: &Text| {
        let nbs = g.neighbor_indexes(id).iter();
        g.degree(id) - nbs.filter(|&&n| is_schema_id(&ids[n as usize])).count()
    };
    let mut degrees: Vec<usize> = nodes.iter().map(degree).collect();
    degrees.sort();
    // The formula of `analyze::god_nodes`.
    let at = (degrees.len() * percentile.min(100) as usize / 100).saturating_sub(1);
    let hub: Vec<bool> = (ids.iter())
        .map(|id| degree(id) > degrees[at] && !is_schema_id(id))
        .collect();
    // `neighbor_indexes` are positions in `ids`.
    let stranded: Vec<bool> = (0..ids.len())
        .map(|i| {
            let mut nbs = (g.neighbor_indexes(&ids[i]).iter())
                .map(|&n| n as usize)
                .filter(|&n| n != i && !is_schema_id(&ids[n]));
            !hub[i] && !is_schema_id(&ids[i]) && nbs.clone().next().is_some() && nbs.all(|n| hub[n])
        })
        .collect();
    let kept: Vec<Text> = (0..ids.len())
        .filter(|&i| !hub[i] && !stranded[i] && !is_schema_id(&ids[i]))
        .map(|i| ids[i])
        .collect();
    let mut groups = louvain(g, weak, &kept, resolution);
    // Hubs first, so every neighbour of a stranded node is placed.
    join_neighbours(g, &mut groups, &[&hub, &stranded]);
    groups
}

/// Puts the nodes of each set, by position and in id order, in the group that most of their
/// neighbours are in, or in one of their own.
fn join_neighbours(g: &Graph, groups: &mut Vec<Vec<Text>>, sets: &[&Vec<bool>]) {
    let ids = g.node_ids();
    let mut community: Vec<Option<usize>> = vec![None; ids.len()];
    for (c, nodes) in groups.iter().enumerate() {
        for id in nodes {
            community[g.index(id).expect("node of node_ids") as usize] = Some(c);
        }
    }
    for set in sets {
        let mut order: Vec<usize> = (0..ids.len()).filter(|&i| set[i]).collect();
        order.sort_by_key(|&i| &ids[i]);
        for i in order {
            let mut votes: BTreeMap<usize, usize> = BTreeMap::new();
            for &n in g.neighbor_indexes(&ids[i]) {
                if let Some(c) = community[n as usize].filter(|_| n as usize != i) {
                    *votes.entry(c).or_default() += 1;
                }
            }
            // Most votes, then the lowest community.
            let best = votes.into_iter().min_by_key(|&(c, v)| (Reverse(v), c));
            let c = best.map_or(groups.len(), |(c, _)| c);
            if c == groups.len() {
                groups.push(Vec::new());
            }
            groups[c].push(ids[i]);
            community[i] = Some(c);
        }
    }
}

/// Go `splitOversized` (cluster.go:79): a second Louvain pass on a community's subgraph. If it
/// doesn't break apart (or has no internal edges), the community is returned unchanged so the
/// caller doesn't lose nodes.
fn split_oversized(g: &Graph, weak: &HashSet<(u32, u32)>, nodes: Vec<Text>) -> Vec<Vec<Text>> {
    let sub = louvain(g, weak, &nodes, 1.0);
    if sub.len() <= 1 {
        return vec![nodes];
    }
    sub
}

/// [`split_oversized`] on each group `wanted` picks, the others kept, in group order. The threads
/// take the next group in turn: each split is a Louvain run with its own seeded generator.
fn split_where(
    g: &Graph,
    weak: &HashSet<(u32, u32)>,
    groups: Vec<Vec<Text>>,
    wanted: impl Fn(&[Text]) -> bool + Sync,
) -> Vec<Vec<Text>> {
    let workers = thread::available_parallelism().map_or(1, |n| n.get());
    let mut parts: Vec<Vec<Vec<Text>>> = groups.into_iter().map(|nodes| vec![nodes]).collect();
    let queue = Mutex::new(parts.iter_mut());
    thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
                    let Some(part) = next else { break };
                    if wanted(&part[0]) {
                        let nodes = std::mem::take(&mut part[0]);
                        *part = split_oversized(g, weak, nodes);
                    }
                }
            });
        }
    });
    parts.into_iter().flatten().collect()
}

/// Go `reindexBySize` (cluster.go:89): sorts communities by descending size (lexical tie-break on
/// sorted member IDs) and assigns sequential IDs, making the mapping reproducible.
fn reindex_by_size(mut groups: Vec<Vec<Text>>) -> BTreeMap<i64, Vec<Text>> {
    for g in &mut groups {
        g.sort();
    }
    // Go `sort.SliceStable` with `len desc, less`. Slice `Ord` is `less` (lexicographic, shorter
    // prefix first), and the lengths are equal whenever it is reached.
    groups.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    groups
        .into_iter()
        .enumerate()
        .map(|(i, g)| (i as i64, g))
        .collect()
}

/// Upstream `label_communities_by_hub` (cluster.py:458, #353): each community is named after its
/// highest-degree member that is no SQL schema (ties: lowest id), a trailing `()` removed; `Community N` if nameless.
pub fn label_communities_by_hub(
    g: &Graph,
    communities: &BTreeMap<i64, Vec<Text>>,
) -> BTreeMap<i64, String> {
    communities
        .iter()
        .map(|(&cid, nodes)| {
            let hub = nodes
                .iter()
                .filter_map(|id| g.node(id))
                .min_by_key(|n| (is_schema_id(&n.id), Reverse(g.degree(&n.id)), &n.id));
            let label = hub.map_or("", |n| {
                let l = if n.label.is_empty() { &n.id } else { &n.label };
                trim_space(l)
            });
            let name = match label.strip_suffix("()").unwrap_or(label) {
                "" => format!("Community {cid}"),
                l => l.to_string(),
            };
            (cid, name)
        })
        .collect()
}

/// Go `less` (cluster.go:106): lexicographic order on string slices.
fn less(a: &[Text], b: &[Text]) -> bool {
    a < b
}

/// Go `RemapToPrevious` (cluster.go:121; dead code in Go, ported for its tests): relabels
/// `communities` so their ids stay stable against `prev_node_community`. Greedily matches each new
/// community to the previous one that overlaps it most (one-to-one), then gives fresh ids to the
/// unmatched ones in size-desc, lexical order.
pub fn remap_to_previous(
    communities: &BTreeMap<i64, Vec<Text>>,
    prev_node_community: &BTreeMap<String, i64>,
) -> BTreeMap<i64, Vec<Text>> {
    if communities.is_empty() {
        return BTreeMap::new();
    }

    let new_sets: BTreeMap<i64, BTreeSet<&str>> = communities
        .iter()
        .map(|(cid, nodes)| (*cid, nodes.iter().map(|n| n.as_str()).collect()))
        .collect();
    struct Overlap {
        count: i64,
        old_cid: i64,
        new_cid: i64,
    }
    let mut overlaps: Vec<Overlap> = Vec::new();
    // Upstream: one pass over the members counts only the pairs that share a node.
    for (&new_cid, new_nodes) in &new_sets {
        let mut counts: BTreeMap<i64, i64> = BTreeMap::new();
        for node in new_nodes {
            if let Some(&old_cid) = prev_node_community.get(*node) {
                *counts.entry(old_cid).or_default() += 1;
            }
        }
        overlaps.extend(counts.into_iter().map(|(old_cid, count)| Overlap {
            count,
            old_cid,
            new_cid,
        }));
    }
    gostd::sort::slice(&mut overlaps, |a, b| {
        if a.count != b.count {
            return a.count > b.count;
        }
        if a.old_cid != b.old_cid {
            return a.old_cid < b.old_cid;
        }
        a.new_cid < b.new_cid
    });

    let mut new_to_final: BTreeMap<i64, i64> = BTreeMap::new();
    let mut used_old_ids: BTreeSet<i64> = BTreeSet::new();
    let mut matched_new_ids: BTreeSet<i64> = BTreeSet::new();
    for o in &overlaps {
        if used_old_ids.contains(&o.old_cid) || matched_new_ids.contains(&o.new_cid) {
            continue;
        }
        new_to_final.insert(o.new_cid, o.old_cid);
        used_old_ids.insert(o.old_cid);
        matched_new_ids.insert(o.new_cid);
    }

    // Go ranges the map `communities` here (random order); ascending id is the deterministic
    // choice. It only matters for ties, i.e. two communities with identical sorted members.
    let mut unmatched: Vec<i64> = communities
        .keys()
        .copied()
        .filter(|cid| !matched_new_ids.contains(cid))
        .collect();
    gostd::sort::slice(&mut unmatched, |&i, &j| {
        let (a, b) = (&communities[&i], &communities[&j]);
        if a.len() != b.len() {
            return a.len() > b.len();
        }
        less(&sorted_copy(a), &sorted_copy(b))
    });
    let mut next_id = 0i64;
    for new_cid in unmatched {
        while used_old_ids.contains(&next_id) {
            next_id += 1;
        }
        new_to_final.insert(new_cid, next_id);
        used_old_ids.insert(next_id);
        next_id += 1;
    }

    let mut remapped = BTreeMap::new();
    for (new_cid, nodes) in communities {
        remapped.insert(new_to_final[new_cid], sorted_copy(nodes));
    }
    remapped
}

/// Go `sortedCopy` (cluster.go:211): a lexically sorted copy of `nodes`, leaving the input intact.
fn sorted_copy(nodes: &[Text]) -> Vec<Text> {
    let mut out = nodes.to_vec();
    out.sort();
    out
}

/// Go `Cohesion` (cluster.go:219): the ratio of actual intra-community edges to the maximum
/// possible.
pub fn cohesion(g: &Graph, nodes: &[Text]) -> f64 {
    let n = nodes.len();
    if n <= 1 {
        return 1.0;
    }
    let in_set: BTreeSet<u32> = nodes.iter().filter_map(|id| g.index(id)).collect();
    let ids = g.node_ids();
    let mut actual = 0i64;
    for id in nodes {
        for &nb in g.neighbor_indexes(id) {
            if in_set.contains(&nb) && *id < ids[nb as usize] {
                actual += 1;
            }
        }
    }
    actual as f64 / (n as f64 * (n - 1) as f64 / 2.0)
}

/// Go `NodeCommunity` (cluster.go:243): inverts communities into node ID -> community ID. Go
/// ranges the map in random order, so a node listed in two communities gets either id; here the
/// highest community id wins (BTreeMap order). `cluster` never produces such a node.
pub fn node_community(c: &BTreeMap<i64, Vec<Text>>) -> HashMap<Text, i64> {
    let mut m = HashMap::new();
    for (cid, nodes) in c {
        for n in nodes {
            m.insert(*n, *cid);
        }
    }
    m
}

/// Go `Scores` (cluster.go:254): each community's cohesion.
pub fn scores(g: &Graph, c: &BTreeMap<i64, Vec<Text>>) -> BTreeMap<i64, f64> {
    c.iter()
        .map(|(cid, nodes)| (*cid, cohesion(g, nodes)))
        .collect()
}
