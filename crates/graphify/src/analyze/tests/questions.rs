//! Upstream `test_analyze.py`, the `suggest_questions` cases.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::{edge, node, node_ft};
use crate::analyze::suggest_questions;
use crate::model::{Confidence, Graph, JS_VALUE, MEMBER_VALUE, PY_VALUE, Text, rel};

#[test]
fn test_suggest_questions_single_category_uses_available_slots() {
    let mut g = Graph::new();
    let ids = ["0", "1", "2", "3", "4"];
    for id in ids {
        g.add_node(node(id, id, "example.py"));
    }
    for (i, a) in ids.iter().enumerate() {
        for b in &ids[i + 1..] {
            g.add_edge(edge(a, b, rel("uses"), Confidence::AMBIGUOUS));
        }
    }
    let c = BTreeMap::from([(0, ids.map(Text::from).to_vec())]);
    let q = suggest_questions(&g, &c, &BTreeMap::new(), 7);
    assert_eq!(q.len(), 7);
    assert!(q.iter().all(|q| q.kind == "ambiguous_edge"), "{q:?}");
}

#[test]
fn test_suggest_questions_empty_graph_keeps_no_signal() {
    let q = suggest_questions(&Graph::new(), &BTreeMap::new(), &BTreeMap::new(), 7);
    assert_eq!(q.len(), 1);
    assert_eq!((q[0].kind, q[0].question.as_str()), ("no_signal", ""));
}

#[test]
fn test_suggest_questions_excludes_rationale_nodes_from_isolated_count() {
    let mut g = Graph::new();
    g.add_node(node_ft("service", "Service", "code", "service.py"));
    g.add_node(node_ft(
        "reason",
        "Explains service",
        "rationale",
        "service.py",
    ));
    let q = suggest_questions(&g, &BTreeMap::new(), &BTreeMap::new(), 10);
    let isolated = q.iter().find(|q| q.kind == "isolated_nodes").unwrap();
    assert!(isolated.why.starts_with("1 weakly-connected node"));
    assert!(isolated.question.contains("`Service`"));
    assert!(!isolated.question.contains("Explains service"));
}

// D-265, D-340, D-390: value nodes are leaves by design.
#[test]
fn test_suggest_questions_excludes_value_nodes_from_isolated_count() {
    let mut g = Graph::new();
    g.add_node(node("config", "Config", "conf.py"));
    for (id, attr) in [
        ("host", PY_VALUE),
        ("port", JS_VALUE),
        ("size", MEMBER_VALUE),
    ] {
        let mut n = node(id, id, "conf.py");
        n.attributes.insert(attr.to_string(), "field".to_string());
        g.add_node(n);
        g.add_edge(edge("config", id, rel("defines"), Confidence::EXTRACTED));
    }
    let q = suggest_questions(&g, &BTreeMap::new(), &BTreeMap::new(), 10);
    assert!(q.iter().all(|q| q.kind != "isolated_nodes"), "{q:?}");
}

// One question per node pair (upstream's `nx.Graph`), whatever the relations and directions.
#[test]
fn test_suggest_questions_asks_once_per_ambiguous_pair() {
    let mut g = Graph::new();
    g.add_node(node("note", "note", "n.md"));
    g.add_node(node("c", "Concept", "n.md"));
    g.add_edge(edge("note", "c", rel("uses"), Confidence::AMBIGUOUS));
    g.add_edge(edge("note", "c", rel("cites"), Confidence::AMBIGUOUS));
    g.add_edge(edge("c", "note", rel("uses"), Confidence::AMBIGUOUS));
    let q = suggest_questions(&g, &BTreeMap::new(), &BTreeMap::new(), 10);
    assert_eq!(
        q.iter().filter(|q| q.kind == "ambiguous_edge").count(),
        1,
        "{q:?}"
    );
}

// A hub's INFERRED neighbours are counted in linear time: a scan per edge takes minutes here.
#[test]
fn test_suggest_questions_hub_with_many_inferred_neighbours() {
    const N: usize = 200_000;
    let mut g = Graph::new();
    g.add_node(node("hub", "a()", "a.py"));
    for i in 0..N {
        let id = format!("f{i}");
        g.add_node(node(&id, &id, "b.py"));
        g.add_edge(edge(&id, "hub", rel("calls"), Confidence::INFERRED));
    }
    g.add_edge(edge("f0", "hub", rel("uses"), Confidence::INFERRED));
    let start = Instant::now();
    let q = suggest_questions(&g, &BTreeMap::new(), &BTreeMap::new(), 10);
    let took = start.elapsed();
    assert!(
        q.iter()
            .any(|q| q.question.contains("the 200000 inferred relationships")),
        "{q:?}"
    );
    // Under qemu-user (the arm64 CI stage, which sets GRAPHIFY_TEST_RUNNER) the linear count
    // alone took 69 s (#575).
    let qemu = std::env::var_os("GRAPHIFY_TEST_RUNNER").is_some();
    let limit = Duration::from_secs(if qemu { 300 } else { 30 });
    assert!(took < limit, "{took:?}");
}
