//! Cases of upstream `tests/test_dedup.py` for the label passes, over semantic entities.

use crate::graph::dedup;
use crate::model::{Edge, Node, Relation};

pub(super) fn node(id: &str, label: &str, file_type: &str, source_file: &str) -> Node {
    Node {
        id: id.to_string(),
        label: label.to_string(),
        file_type: file_type.to_string(),
        source_file: source_file.to_string(),
        ..Node::default()
    }
}

/// A node as the semantic stage emits it.
pub(super) fn entity(id: &str, label: &str) -> Node {
    node(id, label, "semantic_concept", "")
}

/// The ids left after `dedup`.
pub(super) fn left(nodes: &[Node]) -> Vec<String> {
    let mut parts = [nodes.to_vec()];
    dedup(&mut parts, &mut []);
    parts[0].iter().map(|n| n.id.clone()).collect()
}

#[test]
fn test_one_entity_label_is_one_node_and_edges_follow() {
    let mut rich = entity("rate_limiting", "rate limiting!");
    rich.computed_name = "why".to_string();
    let mut nodes = [vec![entity("limit_a", "Rate Limiting"), rich]];
    let edge = |s: &str, t: &str| Edge {
        source: s.to_string(),
        target: t.to_string(),
        relation: Relation::CONTAINS,
        ..Edge::default()
    };
    let mut edges = [vec![
        edge("note", "limit_a"),
        edge("limit_a", "rate_limiting"),
    ]];
    dedup(&mut nodes, &mut edges);
    // The record with more content wins; the self-loop the merge made is gone.
    assert_eq!(nodes[0].len(), 1);
    assert_eq!(nodes[0][0].id, "rate_limiting");
    assert_eq!(edges[0], [edge("note", "rate_limiting")]);
    // Upstream's entropy gate keeps short generic labels apart.
    assert_eq!(left(&[entity("a", "API"), entity("b", "API")]).len(), 2);
}

/// Repeated headings, pages, code and stubs are each their own node: `section` and
/// `path::label` reach every one.
#[test]
fn test_extractor_nodes_are_never_folded() {
    for (ft, a, b) in [
        ("heading", "CHANGELOG.md", "CHANGELOG.md"),
        ("concept", "a/index.md", "b/index.md"),
        ("rationale", "a.py", "a.py"),
        ("code", "a.rs", "a.rs"),
        ("concept", "", ""),
    ] {
        let nodes = [
            node("x_one", "Graph Extractor", ft, a),
            node("y_two", "Graph Extractor", ft, b),
        ];
        assert_eq!(left(&nodes).len(), 2, "{ft} {a}");
    }
}
