//! Port of graphify-go `internal/graph/build_test.go`.

use crate::graph::build;
use crate::model::{Confidence, Edge, Extraction, Node, Relation};

fn node(id: &str, label: &str, file_type: &str, source_file: &str) -> Node {
    Node {
        id: id.into(),
        label: label.into(),
        file_type: file_type.into(),
        source_file: source_file.into(),
        ..Node::default()
    }
}

fn edge(source: &str, target: &str, relation: Relation, confidence: Confidence) -> Edge {
    Edge {
        source: source.into(),
        target: target.into(),
        relation,
        confidence,
        ..Edge::default()
    }
}

#[test]
fn test_build_drops_dangling_and_cross_lang_calls() {
    let ext = Extraction {
        nodes: vec![
            node("a", "a()", "code", "x.go"),
            node("b", "b()", "code", "y.ts"),
            node("c", "c()", "code", "z.go"),
        ],
        edges: vec![
            edge("a", "c", Relation::CALLS, Confidence::INFERRED), // same family, kept
            edge("a", "b", Relation::CALLS, Confidence::INFERRED), // cross-language, dropped
            edge("a", "ghost", Relation::CALLS, Confidence::EXTRACTED), // dangling, dropped
        ],
    };
    let g = build(ext);
    assert_eq!(g.num_nodes(), 3);
    assert!(
        g.has_edge("a", "c"),
        "same-language inferred call a->c was dropped"
    );
    assert!(
        !g.has_edge("a", "b"),
        "cross-language inferred call a->b should be dropped"
    );
    assert_eq!(g.num_edges(), 1, "only a->c");
}

#[test]
fn test_build_drops_cross_lang_imports_keeps_concept() {
    let ext = Extraction {
        nodes: vec![
            node("worker", "worker.rb", "code", "backend/worker.rb"),
            node("time_ts", "time.ts", "code", "src/time.ts"),
            node("util_ts", "util.ts", "code", "src/util.ts"),
            node("pkg", "package.json", "concept", "package.json"),
        ],
        edges: vec![
            // cross-language (ruby -> jsts), EXTRACTED: phantom, dropped
            edge(
                "worker",
                "time_ts",
                Relation::IMPORTS_FROM,
                Confidence::EXTRACTED,
            ),
            // same family (jsts -> jsts): kept
            edge(
                "time_ts",
                "util_ts",
                Relation::IMPORTS,
                Confidence::EXTRACTED,
            ),
            // concept (empty family) -> code: kept
            edge(
                "pkg",
                "time_ts",
                Relation::REFERENCES,
                Confidence::EXTRACTED,
            ),
        ],
    };
    let g = build(ext);
    assert!(
        !g.has_edge("worker", "time_ts"),
        "cross-language imports_from should be dropped"
    );
    assert!(
        g.has_edge("time_ts", "util_ts"),
        "same-family import was dropped"
    );
    assert!(
        g.has_edge("pkg", "time_ts"),
        "concept->code reference should be kept"
    );
}

/// Upstream #2391/#5490: a type's `contains` edge and its member's usage edge back share a node
/// pair. Upstream's undirected graph keeps one; this graph keeps both, so the membership edge
/// always survives and no `also_seen` or score of one relation can land on another's edge.
#[test]
fn test_build_keeps_method_edge_beside_opposite_usage_edge() {
    let ext = Extraction {
        nodes: vec![node("a", "A", "", "x.php"), node("m", ".m()", "", "x.php")],
        edges: vec![
            edge("a", "m", Relation::CONTAINS, Confidence::EXTRACTED),
            edge("m", "a", Relation::CALLS, Confidence::EXTRACTED),
        ],
    };
    let g = build(ext);
    assert_eq!(g.num_edges(), 2, "membership and usage both kept");
}

#[test]
fn test_build_keeps_both_directions() {
    let ext = Extraction {
        nodes: vec![node("a", "a()", "", "x.go"), node("b", "b()", "", "x.go")],
        edges: vec![
            edge("a", "b", Relation::CALLS, Confidence::INFERRED),
            edge("b", "a", Relation::CALLS, Confidence::INFERRED),
        ],
    };
    assert_eq!(build(ext).num_edges(), 2, "both directions kept");
}

#[test]
fn test_build_keeps_provenance_on_id_collision() {
    let mut doc = node("model", "Model Doc", "concept", "model.md");
    doc.source_location = "L1".into();
    let ext = Extraction {
        // the external concept node for `import model` comes after the per-file nodes
        nodes: vec![doc, node("model", "model", "concept", "")],
        edges: vec![],
    };
    let g = build(ext);
    let n = g.node("model").unwrap();
    assert!(
        n.source_file == "model.md" && n.label == "Model Doc" && n.source_location == "L1",
        "collision erased provenance: {n:?}"
    );
}

#[test]
fn test_build_fills_missing_attributes_from_same_file() {
    let mut first = node("a", "a()", "code", "x.go");
    first.source_location = "L7".into();
    let ext = Extraction {
        nodes: vec![first, node("a", "a()", "", "x.go")],
        edges: vec![],
    };
    let g = build(ext);
    let n = g.node("a").unwrap();
    assert!(
        n.file_type == "code" && n.source_location == "L7",
        "same-file re-add lost attributes: {n:?}"
    );
}

#[test]
fn test_build_keeps_component_edges() {
    let ext = Extraction {
        nodes: vec![
            node("app", "App.vue", "code", "App.vue"),
            node("util", "util.py", "code", "util.py"),
        ],
        edges: vec![edge(
            "app",
            "util",
            Relation::IMPORTS_FROM,
            Confidence::EXTRACTED,
        )],
    };
    assert!(
        build(ext).has_edge("app", "util"),
        "component -> python import was dropped"
    );
}

fn labels_of(nodes: Vec<Node>) -> Vec<String> {
    let ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
    let g = build(Extraction {
        nodes,
        edges: vec![],
    });
    ids.iter()
        .map(|i| g.node(i).unwrap().label.clone())
        .collect()
}

#[test]
fn colliding_basename_takes_parent_folder_label() {
    let l = labels_of(vec![
        node("a", "language.go", "code", "bash/language.go"),
        node("b", "language.go", "code", "c/language.go"),
        node("c", "main.go", "code", "cmd/x/check/main.go"),
        node("d", "main.go", "code", "main.go"),
    ]);
    assert_eq!(
        l,
        [
            "bash/language.go",
            "c/language.go",
            "check/main.go",
            "main.go"
        ]
    );
}

#[test]
fn collision_grows_until_unique_and_leaves_unique_names_bare() {
    let l = labels_of(vec![
        node("a", "index.ts", "code", "a/b/index.ts"),
        node("b", "index.ts", "code", "c/b/index.ts"),
        node("c", "index.ts", "code", "x/index.ts"),
        node("d", "only.ts", "code", "a/only.ts"),
        node("e", "README.md", "document", "a/README.md"),
        node("f", "README.md", "document", "b/README.md"),
        node("g", "readme.md", "document", "c/readme.md"),
    ]);
    assert_eq!(
        l,
        [
            "a/b/index.ts",
            "c/b/index.ts",
            "x/index.ts",
            "only.ts",
            "a/README.md",
            "b/README.md",
            "readme.md"
        ]
    );
}

#[test]
fn same_source_file_twice_and_non_file_labels_do_not_collide() {
    let l = labels_of(vec![
        node("a", "x.go", "code", "p/x.go"),
        node("b", "x.go", "code", "p/x.go"),
        node("c", "run()", "code", "p/x.go"),
        node("d", "run()", "code", "q/x.go"),
    ]);
    assert_eq!(l, ["x.go", "x.go", "run()", "run()"]);
}

#[test]
fn already_qualified_label_is_recomputed_from_source_file() {
    let l = labels_of(vec![
        node("a", "bash/language.go", "code", "bash/language.go"),
        node("b", "language.go", "code", "c/language.go"),
    ]);
    assert_eq!(l, ["bash/language.go", "c/language.go"]);
}

// #794: upstream drops an INFERRED call between a known family and an unknown one.
#[test]
fn test_build_drops_inferred_calls_to_an_unknown_extension() {
    let ext = Extraction {
        nodes: vec![
            node("py", "f()", "code", "a.py"),
            node("pyi", "g()", "code", "a.pyi"),
            node("x1", "h()", "code", "b.xyz"),
            node("x2", "i()", "code", "c.xyz"),
            node("bare", "j()", "code", "bin/run"),
        ],
        edges: vec![
            edge("py", "x1", Relation::CALLS, Confidence::INFERRED), // dropped
            edge("x1", "py", Relation::CALLS, Confidence::INFERRED), // dropped
            edge("py", "pyi", Relation::CALLS, Confidence::INFERRED),
            edge("x1", "x2", Relation::CALLS, Confidence::INFERRED),
            edge("py", "bare", Relation::CALLS, Confidence::INFERRED),
            edge("py", "x2", Relation::CALLS, Confidence::EXTRACTED),
        ],
        ..Extraction::default()
    };
    let g = build(ext);
    assert_eq!(g.num_edges(), 4);
    assert!(!g.has_edge("py", "x1"));
}
