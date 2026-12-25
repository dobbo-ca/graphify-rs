//! Cases of upstream `tests/test_dedup.py` for the label passes, over semantic entities.

use crate::graph::dedup;
use crate::model::{Edge, Node, Relation};

pub(super) fn node(id: &str, label: &str, file_type: &str, source_file: &str) -> Node {
    Node {
        id: id.into(),
        label: label.into(),
        file_type: file_type.into(),
        source_file: source_file.into(),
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
    parts[0].iter().map(|n| n.id.to_string()).collect()
}

#[test]
fn test_one_entity_label_is_one_node_and_edges_follow() {
    let mut rich = entity("rate_limiting", "rate limiting!");
    rich.computed_name = "why".into();
    let mut nodes = [vec![entity("limit_a", "Rate Limiting"), rich]];
    let edge = |s: &str, t: &str| Edge {
        source: s.into(),
        target: t.into(),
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
    // Nor near-duplicate headings of one file: they never reach the fuzzy pass.
    let headings = [
        node("x_one", "Semantic Extraction Pipeline", "heading", "a.md"),
        node("y_two", "Semantic Extracton Pipeline", "heading", "a.md"),
    ];
    assert_eq!(left(&headings).len(), 2);
}

#[test]
fn test_near_duplicate_labels_merge_and_siblings_stay_apart() {
    let pair = |a: &str, b: &str| left(&[entity("x_one", a), entity("y_two", b)]).len();
    for (a, b) in [
        ("GraphExtractor", "Graph Extractor"),
        (
            "Semantic Extraction Pipeline",
            "Semantic Extracton Pipeline",
        ),
    ] {
        assert_eq!(pair(a, b), 1, "{a} / {b}");
    }
    for (a, b) in [
        ("getActiveSession", "getActiveSessions"),
        ("ADR 0011 storage decision", "ADR 0013 storage decision"),
        ("Asset Contribution Flow", "Asset Consumption Flow"),
        ("cortex a55", "cortex a57"),
        ("Extractor", "Extractors"),
        ("synchronous writer", "asynchronous writer"),
    ] {
        assert_eq!(pair(a, b), 2, "{a} / {b}");
    }
}

/// Upstream merges these: a stopword is exempt, one letter is a typo, and an added word is not
/// seen.
#[test]
fn test_opposite_and_one_word_longer_labels_stay_apart() {
    for (a, b) in [
        ("CURLINFO_HEADER_OUT", "CURLINFO_HEADER_IN"),
        ("CURL_RTSPREQ_SET_PARAMETER", "CURL_RTSPREQ_GET_PARAMETER"),
        ("Copy buffer to cache", "Copy buffer from cache"),
        ("CURLOPT_SSL_VERIFYPEER", "CURLOPT_DOH_SSL_VERIFYPEER"),
        ("SessionGetCookie", "SessionSetCookie"),
        ("AutoScalingScaleInCooldown", "AutoScalingScaleOutCooldown"),
        (
            "ApplicationLoadBalancerInboundRule",
            "ApplicationLoadBalancerOutboundRule",
        ),
        (
            "PostgresConnectionPoolMinSize",
            "PostgresConnectionPoolMaxSize",
        ),
        ("HTTPGetRequestHandler", "HTTPSetRequestHandler"),
        (
            "Employee onboarding checklist process",
            "Employer onboarding checklist process",
        ),
    ] {
        let nodes = [entity("x_one", a), entity("y_two", b)];
        assert_eq!(left(&nodes).len(), 2, "{a} / {b}");
    }
}

#[test]
fn test_an_overlong_label_is_not_compared() {
    let title = "alpha beta gamma delta ".repeat(14);
    let nodes = [
        entity("x_one", &format!("{title}extraction")),
        entity("y_two", &format!("{title}extracton")),
    ];
    assert_eq!(left(&nodes).len(), 2);
}

/// #903: a `+` or `#` on the end of a word is part of the name.
#[test]
fn test_cpp_and_csharp_labels_stay_apart() {
    for (a, b, want) in [
        ("C#12 language features", "C 12 language features", 2),
        (
            "Issue#12 language features",
            "Issue 12 language features",
            1,
        ),
        ("C++ templates", "C# templates", 2),
        ("C templates", "C# templates", 2),
        ("Kubernetes+ cluster setup", "Kubernetes cluster setup", 2),
        ("C++ templates", "c++ Templates", 1),
        ("Ctrl+Shift handling", "Ctrl-Shift handling", 1),
        ("#release notes", "release notes", 1),
    ] {
        let nodes = [entity("x_one", a), entity("y_two", b)];
        assert_eq!(left(&nodes).len(), want, "{a} / {b}");
    }
}
