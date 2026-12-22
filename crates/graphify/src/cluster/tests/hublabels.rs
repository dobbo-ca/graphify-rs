//! Upstream `test_community_hub_labels.py`, the 6 `label_communities_by_hub` cases (#353).

use super::{calls, communities};
use crate::cluster::label_communities_by_hub;
use crate::model::{Graph, Node};

fn graph(nodes: &[(&str, &str)], edges: &[(&str, &str)]) -> Graph {
    let mut g = Graph::new();
    for (id, label) in nodes {
        g.add_node(Node {
            id: (*id).to_string(),
            label: (*label).to_string(),
            ..Node::default()
        });
    }
    for (s, t) in edges {
        g.add_edge(calls(s, t));
    }
    g
}

#[test]
fn test_labels_by_highest_degree_hub() {
    let g = graph(
        &[("a", "log_action()"), ("b", "b()"), ("c", "c()")],
        &[("a", "b"), ("a", "c")],
    );
    let labels = label_communities_by_hub(&g, &communities(&[(0, &["a", "b", "c"])]));
    assert_eq!(labels[&0], "log_action");
}

#[test]
fn test_tie_breaks_by_node_id() {
    let g = graph(&[("z", "z()"), ("a", "a()")], &[("z", "a")]);
    for members in [["z", "a"], ["a", "z"]] {
        let labels = label_communities_by_hub(&g, &communities(&[(0, &members)]));
        assert_eq!(labels[&0], "a");
    }
}

#[test]
fn test_absent_members_and_empty_names_fall_back() {
    let g = graph(&[("a", " () ")], &[]);
    let labels =
        label_communities_by_hub(&g, &communities(&[(5, &["ghost1", "ghost2"]), (6, &["a"])]));
    assert_eq!(labels[&5], "Community 5");
    assert_eq!(labels[&6], "Community 6");
}

#[test]
fn test_node_without_label_uses_id() {
    let g = graph(
        &[("hub", ""), ("x", ""), ("y", "")],
        &[("hub", "x"), ("hub", "y")],
    );
    let labels = label_communities_by_hub(&g, &communities(&[(0, &["x", "hub", "y"])]));
    assert_eq!(labels[&0], "hub");
}

#[test]
fn test_each_community_gets_its_own_hub() {
    let g = graph(
        &[
            ("h1", "auth()"),
            ("a1", "a1()"),
            ("a2", "a2()"),
            ("h2", "billing()"),
            ("b1", "b1()"),
            ("b2", "b2()"),
        ],
        &[("h1", "a1"), ("h1", "a2"), ("h2", "b1"), ("h2", "b2")],
    );
    let labels = label_communities_by_hub(
        &g,
        &communities(&[(0, &["h1", "a1", "a2"]), (1, &["h2", "b1", "b2"])]),
    );
    assert_eq!(labels[&0], "auth");
    assert_eq!(labels[&1], "billing");
}
