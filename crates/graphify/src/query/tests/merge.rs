//! Port of `merge_test.go` (7 tests).

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use crate::query::merge::MERGE_MAX_NODES;
use crate::query::{Graph, load, merge};
use crate::testutil::TempDir;

/// Go `writeFile`: `content` at `<tmp>/g.json`; the temp dir is kept alive by the caller.
fn write_file(content: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new();
    let p = dir.write("g.json", content.as_bytes());
    (dir, p)
}

/// Go `loadMerged`: reads back the JSON Merge wrote to current. Go decodes it with
/// `json.Unmarshal` into a `Graph`; `load` does that plus the size check and the indexes.
fn load_merged(path: &Path) -> Graph {
    load(path).unwrap_or_else(|e| panic!("merged output is not valid graph.json: {e}"))
}

#[test]
fn test_merge_unions_nodes_and_edges() {
    let (_c, current) = write_file(
        r#"{"directed":true,"multigraph":false,"graph":{},
"nodes":[
 {"id":"a","label":"a()"},
 {"id":"b","label":"b()"}
],
"links":[
 {"source":"a","target":"b","relation":"calls","confidence":"INFERRED"}
]}"#,
    );
    let (_o, other) = write_file(
        r#"{"directed":true,"multigraph":false,"graph":{},
"nodes":[
 {"id":"b","label":"b()"},
 {"id":"c","label":"c()"}
],
"links":[
 {"source":"b","target":"c","relation":"calls","confidence":"INFERRED"}
]}"#,
    );

    merge(Path::new(""), &current, &other).unwrap_or_else(|e| panic!("{e}"));
    let g = load_merged(&current);
    assert_eq!(g.nodes.len(), 3, "nodes, want 3 (a, b deduped, c)");
    assert_eq!(g.links.len(), 2, "links, want 2");
}

/// D-172: merge writes compact JSON unless `GRAPHIFY_PRETTY_JSON` is set.
#[test]
fn test_merge_driver_compact_output() {
    let doc = r#"{"directed":true,"multigraph":false,"graph":{},
"nodes":[
 {"id":"a","label":"a b()"}
],
"links":[]}"#;
    let (_c, current) = write_file(doc);
    let (_o, other) = write_file(doc);
    merge(Path::new(""), &current, &other).unwrap_or_else(|e| panic!("{e}"));
    let out = fs::read_to_string(&current).expect("read");
    assert!(
        out.starts_with(
            r#"{"directed":true,"multigraph":false,"graph":{},"nodes":[{"id":"a","label":"a b()"#
        ),
        "{out}"
    );
    assert!(!out.contains('\n'), "{out}");
}

#[test]
fn test_merge_keeps_both_directions_and_relations() {
    // a->b calls and b->a calls are distinct edges; a->b calls and a->b imports are also
    // distinct. None should collapse.
    let (_c, current) = write_file(
        r#"{"directed":true,"multigraph":false,"graph":{},
"nodes":[{"id":"a","label":"a()"},{"id":"b","label":"b()"}],
"links":[{"source":"a","target":"b","relation":"calls","confidence":"INFERRED"}]}"#,
    );
    let (_o, other) = write_file(
        r#"{"directed":true,"multigraph":false,"graph":{},
"nodes":[{"id":"a","label":"a()"},{"id":"b","label":"b()"}],
"links":[
 {"source":"b","target":"a","relation":"calls","confidence":"INFERRED"},
 {"source":"a","target":"b","relation":"imports","confidence":"INFERRED"},
 {"source":"a","target":"b","relation":"calls","confidence":"INFERRED"}
]}"#,
    );

    merge(Path::new(""), &current, &other).unwrap_or_else(|e| panic!("{e}"));
    let g = load_merged(&current);
    // a->b calls (deduped), b->a calls, a->b imports = 3.
    assert_eq!(
        g.links.len(),
        3,
        "links, want 3 (direction- and relation-aware dedup)"
    );
}

#[test]
fn test_merge_preserves_node_attributes() {
    let (_c, current) = write_file(
        r#"{"directed":true,"multigraph":false,"graph":{},
"nodes":[{"id":"a","label":"a()","community":2,"confidence_score":0.5}],
"links":[]}"#,
    );
    let (_o, other) =
        write_file(r#"{"directed":true,"multigraph":false,"graph":{},"nodes":[],"links":[]}"#);
    merge(Path::new(""), &current, &other).unwrap_or_else(|e| panic!("{e}"));
    let data = fs::read_to_string(&current).expect("read merged");
    for want in [r#""community":2"#, r#""confidence_score":0.5"#] {
        assert!(
            data.contains(want),
            "merged output lost attribute {want:?}:\n{data}"
        );
    }
}

#[test]
fn test_merge_preserves_provenance_and_hyperedges() {
    // built_at_commit and hyperedges are top-level fields the canonical writer emits and the
    // spec promises to preserve. They must survive a merge.
    let (_c, current) = write_file(
        r#"{"directed":true,"multigraph":false,"graph":{},
"nodes":[{"id":"a","label":"a()"}],"links":[],
"hyperedges":[{"id":"h1"}],"built_at_commit":"abc123"}"#,
    );
    let (_o, other) = write_file(
        r#"{"directed":true,"multigraph":false,"graph":{},
"nodes":[{"id":"b","label":"b()"}],"links":[],
"hyperedges":[],"built_at_commit":"def456"}"#,
    );
    merge(Path::new(""), &current, &other).unwrap_or_else(|e| panic!("{e}"));
    let data = fs::read_to_string(&current).expect("read merged");
    for want in [
        r#""hyperedges":["#,
        r#""id":"h1""#,
        r#""built_at_commit":"abc123""#,
    ] {
        assert!(
            data.contains(want),
            "merged output lost top-level field {want:?}:\n{data}"
        );
    }
}

#[test]
fn test_merge_rejects_corrupt_input() {
    let (_c, current) = write_file(r#"{"directed":true,"nodes":[],"links":[]}"#);
    let (_o, other) = write_file("{not json");
    assert!(
        merge(Path::new(""), &current, &other).is_err(),
        "expected error on corrupt other graph, got nil"
    );
}

#[test]
fn test_merge_missing_file() {
    let (_c, current) = write_file(r#"{"directed":true,"nodes":[],"links":[]}"#);
    let missing = TempDir::new();
    assert!(
        merge(Path::new(""), &current, &missing.join("nope.json")).is_err(),
        "expected error on missing other graph, got nil"
    );
}

#[test]
fn test_merge_rejects_too_many_nodes() {
    let mut b = String::from(r#"{"directed":true,"multigraph":false,"graph":{},"nodes":["#);
    for i in 0..=MERGE_MAX_NODES {
        if i > 0 {
            b.push(',');
        }
        write!(b, r#"{{"id":"n{i}","label":"n"}}"#).expect("write to String");
    }
    b.push_str(r#"],"links":[]}"#);
    let (_c, current) = write_file(&b);
    let (_o, other) = write_file(r#"{"directed":true,"nodes":[],"links":[]}"#);
    match merge(Path::new(""), &current, &other) {
        Err(e) if e.to_string().contains("node cap") => {}
        r => panic!("expected node-cap error, got {r:?}"),
    }
}

/// #725, upstream #2484 and #3981: all of current's hyperedges stay, and other's are added by
/// (id, source_file); a `graph.hyperedges` slot, which Python writes, is read and kept in step.
#[test]
fn test_merge_unions_hyperedges() {
    let mine = r#"{"id":"h1","label":"mine","source_file":"a.md"},{"id":"h1","nodes":["x"],"source_file":"b.md"},{"id":"h1","nodes":["y"],"source_file":"b.md"}"#;
    let new = r#"{"id":"h1","source_file":"c.md"},{"id":"h2"}"#;
    let (_c, current) = write_file(&format!(
        r#"{{"nodes":[],"links":[],"graph":{{"hyperedges":[{mine}]}},"hyperedges":[{mine}]}}"#
    ));
    let (_o, other) = write_file(&format!(
        r#"{{"nodes":[],"links":[],
"graph":{{"hyperedges":[{{"id":"h1","label":"theirs","source_file":"a.md"}},{new}]}}}}"#
    ));
    merge(Path::new(""), &current, &other).unwrap_or_else(|e| panic!("{e}"));
    let data = fs::read_to_string(&current).expect("read merged");
    let compact = data.replace([' ', '\n'], "");
    let union = format!(r#""hyperedges":[{mine},{new}]"#);
    assert_eq!(compact.matches(&union).count(), 2, "{data}");
}

// The base tells a deletion from an addition, and which side edited.
#[test]
fn test_merge_hyperedges_three_way() {
    let file = |list: &str| {
        write_file(&format!(
            r#"{{"nodes":[],"links":[],"hyperedges":[{list}]}}"#
        ))
    };
    let (_b, base) = file(r#"{"id":"gone"},{"id":"cut"},{"id":"edit","v":1},{"id":"kept","v":1}"#);
    let (_c, current) = file(r#"{"id":"cut"},{"id":"edit","v":1}"#);
    let (_o, other) = file(r#"{"id":"gone"},{"id":"edit","v":2},{"id":"kept","v":2}"#);
    merge(&base, &current, &other).unwrap_or_else(|e| panic!("{e}"));
    let data = fs::read_to_string(&current).expect("read merged");
    let compact = data.replace([' ', '\n'], "");
    // Each side's deletion holds; other's edit wins; an edit beats a deletion.
    let want = r#""hyperedges":[{"id":"edit","v":2},{"id":"kept","v":2}]"#;
    assert!(compact.contains(want), "{data}");
}

// Both slots are read, and a shape that cannot be read is a conflict, not a silent loss.
#[test]
fn test_merge_hyperedges_reads_every_slot_or_fails() {
    let (_c, current) = write_file(
        r#"{"nodes":[],"links":[],"graph":{"hyperedges":[]},"hyperedges":[{"id":"h1"}]}"#,
    );
    let (_o, other) = write_file(
        r#"{"nodes":[],"links":[],"graph":{"hyperedges":[{"id":"h3"}]},"hyperedges":[{"id":"h2"}]}"#,
    );
    merge(Path::new(""), &current, &other).unwrap_or_else(|e| panic!("{e}"));
    let data = fs::read_to_string(&current).expect("read merged");
    let compact = data.replace([' ', '\n'], "");
    let want = r#""hyperedges":[{"id":"h1"},{"id":"h2"},{"id":"h3"}]"#;
    assert_eq!(compact.matches(want).count(), 2, "{data}");

    for bad in [r#"{"h1":{}}"#, "[1e400]"] {
        let text = format!(r#"{{"nodes":[],"links":[],"hyperedges":{bad}}}"#);
        let (_c, current) = write_file(&text);
        assert!(merge(Path::new(""), &current, &other).is_err(), "{bad}");
        assert_eq!(fs::read_to_string(&current).expect("read"), text);
    }
}

// D-663: a list with nothing in it is `[]`, which the Python readers need.
#[test]
fn test_merge_driver_writes_empty_lists() {
    let doc = r#"{"directed":false,"multigraph":false,"graph":{},"nodes":[],"links":[]}"#;
    let (_c, current) = write_file(doc);
    let (_o, other) = write_file(doc);
    merge(Path::new(""), &current, &other).unwrap_or_else(|e| panic!("{e}"));
    let out = fs::read_to_string(&current).expect("read");
    assert!(out.contains(r#""nodes":[],"links":[]"#), "{out}");
}
