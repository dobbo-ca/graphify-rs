//! Port of `stream_test.go` (1 test). No upstream file tests the streamed writer.

use std::collections::BTreeMap;

use crate::cluster::{label_communities_by_hub, node_community};
use crate::export::export::{
    JsonGraph, has_parallel_links, to_json_link, to_json_node, write_json,
};
use crate::model::{Attributes, Edge, Graph, Node, Text, conf, file_of, line, rel};

/// Go `wholeJSON`: the pre-streaming encoder, one MarshalIndent of the document.
fn whole_json(g: &Graph, communities: &BTreeMap<i64, Vec<Text>>, commit: &str) -> Vec<u8> {
    let nc = node_community(communities);
    let names = label_communities_by_hub(g, communities);
    let mut out = JsonGraph {
        hyperedges: Some(Vec::new()),
        built_at_commit: commit.to_string(),
        ..JsonGraph::default()
    };
    for (ext, n) in &g.unclassified {
        out.graph.unclassified_exts.insert(ext.clone(), *n);
        out.graph.unclassified_files += *n;
    }
    out.multigraph = has_parallel_links(g.edges());
    let nodes: Vec<_> = g
        .node_ids()
        .iter()
        .map(|id| {
            let mut jn = to_json_node(g.node(id).expect("node of node_ids"), &nc);
            if let Some(c) = jn.community {
                jn.community_name.clone_from(&names[&c]);
            }
            jn
        })
        .collect();
    out.nodes = Some(nodes);
    let links: Vec<_> = g.edges().iter().map(to_json_link).collect();
    out.links = Some(links);
    gostd::json::marshal_indent(&out, "", "  ").expect("MarshalIndent")
}

/// Go `streamGraph`: n nodes and m edges whose fields cover what the encoder treats specially:
/// HTML and control characters, non-ASCII, invalid UTF-8, omitempty fields, attribute maps (nil,
/// empty, multi-key) and weights. A Go string with an invalid UTF-8 byte (`\xff`, `\x80`) is a
/// `String` with U+FFFD (plan R3); both encoders write it as `EF BF BD`.
fn stream_graph(n: usize, m: usize) -> (Graph, BTreeMap<i64, Vec<Text>>) {
    let labels = [
        "plain",
        "<b>&amp;</b>",
        "naïve café",
        "日本語   sep",
        "tab\there\nnl",
        "quote\"back\\slash",
        "bad\u{FFFD}utf8",
        "\"nodes\": null,",
        "del\x7f",
        "sep\u{2028}\u{2029}",
        "a&b",
        "a<b",
        "a>b",
        "a\\b",
        "a\"b",
        "a\x1fb",
        "a\u{FFFD}b",
    ];
    let mut g = Graph::new();
    let mut communities: BTreeMap<i64, Vec<Text>> = BTreeMap::new();
    for i in 0..n {
        let mut node = Node {
            id: format!("n{i}").into(),
            label: labels[i % labels.len()].into(),
            file_type: "code".into(),
            source_file: "a/ü.go".into(),
            ..Node::default()
        };
        match i % 4 {
            1 => {
                node.source_location = format!("L{i}").into();
                node.attributes = Attributes::new();
            }
            2 => {
                node.computed_name = format!("computed {}", labels[(i + 1) % labels.len()]).into();
                node.attributes = Attributes::from_iter([
                    ("z".to_string(), "<1>".to_string()),
                    ("a".to_string(), "é".to_string()),
                    ("\"nodes\": null,".to_string(), "x".to_string()),
                ]);
            }
            _ => {}
        }
        if !i.is_multiple_of(3) {
            communities.entry((i % 5) as i64).or_default().push(node.id);
        }
        g.add_node(node);
    }
    let rels = ["calls", "imports", "contains", "rel<é>"];
    let confs = ["EXTRACTED", "INFERRED", "AMBIGUOUS", "OTHER"];
    for i in 0..m {
        let mut e = Edge {
            source: format!("n{}", i % n).into(),
            target: format!("n{}", (i * 7 + 1) % n).into(),
            relation: rel(&format!("{}{}", rels[i % rels.len()], i / n)),
            confidence: conf(confs[i % 4]),
            ..Edge::default()
        };
        match i % 3 {
            0 => e.set_type_only(i.is_multiple_of(2)), // no location
            1 => {
                e.source_file = file_of("b/日.py");
                e.source_location = line(9);
                e.weight = 0.1 + (i as f64) / 3.0;
                e.set_type_only(i.is_multiple_of(2));
                e.set_deferred(i % 2 == 1);
            }
            _ => {
                e.confidence_score = 1e-7 * (i as f64);
                if i.is_multiple_of(5) {
                    e.confidence_score = 1e21 * ((i + 1) as f64);
                    e.weight = -1e-7;
                }
            }
        }
        g.add_edge(e);
    }
    (g, communities)
}

#[test]
fn test_write_json_matches_marshal_indent() {
    // Go forces chunk boundaries with `jsonChunk = 8` and runs on GOMAXPROCS workers; here both
    // are arguments, and the worker counts below cover one worker and a batch of several.
    const CHUNK: usize = 8;
    let mut cases = vec![(0, 0), (1, 0), (1, 1), (2, 1)];
    // 300 crosses a batch of chunks on up to 37 CPUs.
    for n in [7, 8, 9, 15, 16, 17, 100, 300] {
        for m in [0, 1, 7, 8, 9, 16, 17, 100, 300] {
            cases.push((n, m));
        }
    }
    // Go's nil map and empty map both leave the key out; a Rust map cannot be nil.
    let unclassified = [
        BTreeMap::new(),
        BTreeMap::from([(".x\"y".to_string(), 2), (".<a>".to_string(), 1)]),
    ];
    for (nodes, edges) in cases {
        let (mut g, communities) = if nodes == 0 {
            (Graph::new(), BTreeMap::new())
        } else {
            stream_graph(nodes, edges)
        };
        for unc in &unclassified {
            for commit in ["", "abc123"] {
                g.unclassified = unc.clone();
                let want = whole_json(&g, &communities, commit);
                for workers in [1, 4] {
                    let mut got = Vec::new();
                    write_json(&mut got, &g, &communities, commit, workers, CHUNK, false)
                        .expect("writeJSON");
                    let text = std::str::from_utf8(&got).expect("graph.json is UTF-8");
                    assert!(
                        !text.contains(r#""source_location": """#)
                            && text
                                .matches("\"source_location\": \"L9\",\n      \"weight\"")
                                .count()
                                == (edges + 1) / 3,
                        "nodes={nodes} edges={edges}: a type-only edge changed a location\n got: {text}"
                    );
                    assert!(
                        got == want,
                        "nodes={nodes} edges={edges} unclassified={unc:?} commit={commit:?} workers={workers}: streamed output differs\n got: {text}\nwant: {}",
                        std::str::from_utf8(&want).expect("graph.json is UTF-8")
                    );
                }
            }
        }
    }
}

/// D-172: compact output equals `Compact` of the indented document, for any chunking.
#[test]
fn test_write_json_compact_is_whitespace_stripped_pretty() {
    let (mut g, communities) = stream_graph(20, 30);
    g.unclassified = BTreeMap::from([(".a \"b\\\" c".to_string(), 2)]);
    let write = |workers, chunk, compact| {
        let mut out = Vec::new();
        write_json(
            &mut out,
            &g,
            &communities,
            "abc 123",
            workers,
            chunk,
            compact,
        )
        .expect("writeJSON");
        out
    };
    let pretty = write(2, 8, false);
    let mut want = Vec::new();
    gostd::json::compact(&mut want, &pretty, false).expect("compact");
    assert!(want.len() < pretty.len() && !want.contains(&b'\n'));
    for (workers, chunk) in [(1, 1), (1, 512), (4, 3), (4, 8)] {
        assert!(
            write(workers, chunk, true) == want,
            "workers={workers} chunk={chunk}: compact output differs"
        );
    }
}

// D-172: GRAPHIFY_PRETTY_JSON parses like GRAPHIFY_FORCE (1, true, yes; trimmed, any case).
#[test]
fn test_pretty_flag_parses_like_env_force() {
    use crate::export::export::pretty_flag;
    for v in ["1", "true", "YES", " Yes "] {
        assert!(pretty_flag(v), "{v:?} should enable");
    }
    for v in ["", "0", "false", "no", "2", "on"] {
        assert!(!pretty_flag(v), "{v:?} should not enable");
    }
}
