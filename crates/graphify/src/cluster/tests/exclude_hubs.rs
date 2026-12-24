//! Upstream `test_cluster_exclude_hubs.py` (#413).

use std::collections::BTreeMap;

use crate::cluster::{Knobs, cluster, cluster_with, node_community};
use crate::model::{Edge, Graph, Node};

/// Two 4-cliques, a hub H joined to all of A and to b1, and three leaves joined to H only.
/// Degrees: H=8, A=4, b1=4, B=3, leaves=1, so percentile 90 excludes exactly H.
fn graph(extra_nodes: &[&str], extra_edges: &[(&str, &str)]) -> Graph {
    let mut g = Graph::new();
    let (a, b) = (["a1", "a2", "a3", "a4"], ["b1", "b2", "b3", "b4"]);
    for id in (a.iter().chain(&b).chain(&["H", "l1", "l2", "l3"])).chain(extra_nodes) {
        g.add_node(Node {
            id: (*id).to_string(),
            ..Default::default()
        });
    }
    let mut edges: Vec<(&str, &str)> = Vec::new();
    for group in [a, b] {
        for (i, u) in group.iter().enumerate() {
            edges.extend(group[i + 1..].iter().map(|v| (*u, *v)));
        }
    }
    edges.extend(["a1", "a2", "a3", "a4", "b1", "l1", "l2", "l3"].map(|v| ("H", v)));
    edges.extend_from_slice(extra_edges);
    for (u, v) in edges {
        g.add_edge(Edge {
            source: u.to_string(),
            target: v.to_string(),
            ..Default::default()
        });
    }
    g
}

fn at(g: &Graph, exclude_hubs: i64) -> BTreeMap<i64, Vec<String>> {
    cluster_with(
        g,
        Knobs {
            exclude_hubs,
            ..Default::default()
        },
    )
}

#[test]
fn exclude_hubs_keeps_hub_only_neighbours_with_their_hub() {
    let g = graph(&["lonely", "solo"], &[("l1", "l1"), ("solo", "solo")]);
    let got = at(&g, 90);
    let nc = node_community(&got);
    assert_eq!(nc.len(), g.num_nodes(), "{got:?}");
    for leaf in ["l1", "l2", "l3"] {
        assert_eq!(nc[leaf], nc["H"], "{got:?}");
    }
    // A true isolate and a node with only a self-loop keep their own community.
    for alone in ["lonely", "solo"] {
        assert!(got.values().any(|n| n == &[alone]), "{got:?}");
    }
    assert_eq!(got.values().filter(|n| n.len() == 1).count(), 2, "{got:?}");
}

#[test]
fn exclude_hubs_without_hubs_is_unchanged() {
    let g = graph(&[], &[]);
    assert_eq!(at(&g, 100), cluster(&g));
}

#[test]
fn a_higher_resolution_gives_more_communities() {
    let g = graph(&[], &[]);
    let fine = cluster_with(
        &g,
        Knobs {
            resolution: Some(20.0),
            ..Default::default()
        },
    );
    assert!(fine.len() > cluster(&g).len(), "{fine:?}");
}
