//! Upstream `test_analyze.py`, the `suggest_questions` cases.

use std::collections::BTreeMap;

use super::{edge, node, node_ft};
use crate::analyze::suggest_questions;
use crate::model::{Confidence, Graph, JS_VALUE, PY_VALUE, rel};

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
    let c = BTreeMap::from([(0, ids.map(String::from).to_vec())]);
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

// D-265, D-340: value nodes are leaves by design.
#[test]
fn test_suggest_questions_excludes_value_nodes_from_isolated_count() {
    let mut g = Graph::new();
    g.add_node(node("config", "Config", "conf.py"));
    for (id, attr) in [("host", PY_VALUE), ("port", JS_VALUE)] {
        let mut n = node(id, id, "conf.py");
        n.attributes.insert(attr.to_string(), "field".to_string());
        g.add_node(n);
        g.add_edge(edge("config", id, rel("defines"), Confidence::EXTRACTED));
    }
    let q = suggest_questions(&g, &BTreeMap::new(), &BTreeMap::new(), 10);
    assert!(q.iter().all(|q| q.kind != "isolated_nodes"), "{q:?}");
}
