//! Port of `cmd/graphify/semantic_test.go` (2 tests).

use super::core_util::{read_graph, write_tree};
use super::{cmd_build, parse_build_opts};
use crate::cli::maintenance::maint_util::args;
use crate::cli::semantic::layer_of;
use crate::semantic::{Cache, Note};
use crate::testutil::TempDir;

#[test]
fn test_parse_build_args_semantic() {
    // (args, root, semantic, backend, want_err)
    type Case = (
        &'static [&'static str],
        &'static str,
        bool,
        &'static str,
        bool,
    );
    const CASES: [Case; 5] = [
        (&[], ".", false, "", false),
        (
            &["--semantic", "--backend", "bedrock"],
            ".",
            true,
            "bedrock",
            false,
        ),
        (
            &["path", "--semantic", "--backend=bedrock"],
            "path",
            true,
            "bedrock",
            false,
        ),
        // --semantic with no --backend errors
        (&["--semantic"], ".", true, "", true),
        // backend without semantic is inert (semantic off)
        (&["--backend", "bedrock"], ".", false, "bedrock", false),
    ];
    for (a, root, semantic, backend, want_err) in CASES {
        let got = parse_build_opts(&args(a));
        assert_eq!(got.is_err(), want_err, "parse_build_opts({a:?}) = {got:?}");
        let Ok(opts) = got else { continue };
        assert!(
            opts.root == root && opts.semantic == semantic && opts.backend == backend,
            "parse_build_opts({a:?}) = {opts:?}, want root={root:?} semantic={semantic} backend={backend:?}"
        );
    }
}

// A build WITHOUT --semantic produces byte-identical graph.json across runs (the
// deterministic-core invariant the semantic stage must never disturb).
#[test]
// cli test (ihc.20): needs resolve
fn test_build_off_is_deterministic() {
    let root = TempDir::new();
    write_tree(
        root.path(),
        &[
            ("a.md", "# A\n\nSee [B](b.md).\n"),
            (
                "b.md",
                "# B\n\nIsolated note about deployment bake times.\n",
            ),
        ],
    );
    let graph_path = root.join("graphify-out/graph.json");
    let r = root.path().to_str().expect("UTF-8 temp path");
    let (mut out, mut err) = (Vec::<u8>::new(), Vec::<u8>::new());
    if let Err(e) = cmd_build(&args(&[r]), &mut out, &mut err) {
        panic!("build 1: {e}");
    }
    let first = read_graph(&graph_path);
    if let Err(e) = cmd_build(&args(&[r]), &mut out, &mut err) {
        panic!("build 2: {e}");
    }
    let second = read_graph(&graph_path);
    assert!(
        first == second,
        "build without --semantic is not deterministic across runs"
    );
}

/// graph.json nodes and links, and the notes `update` finds, for [`layer_of`].
fn layer(nodes: &str, links: &str, notes: &[(&str, &str)]) -> Cache {
    let graph = format!(r#"{{"nodes":[{nodes}],"links":[{links}]}}"#);
    let notes: Vec<Note> = notes
        .iter()
        .map(|(id, file)| Note {
            id: id.to_string(),
            file: file.to_string(),
            content: String::new(),
        })
        .collect();
    layer_of(graph.as_bytes(), &notes.iter().collect::<Vec<_>>())
}

const CONCEPT: &str = r#"{"id":"concept_flux","label":"Flux","file_type":"semantic_concept"}"#;

// #790: an id can change owner between runs, so the layer follows the file.
#[test]
fn test_stored_layer_follows_the_file_not_the_id() {
    let nodes = format!(
        r#"{CONCEPT},{{"id":"docs_foo","file_type":"document","source_file":"foo.mdx"}},
{{"id":"old","file_type":"document","source_file":"gone.md"}}"#
    );
    let link = |s: &str| {
        format!(
            r#"{{"source":"{s}","target":"concept_flux","relation":"cites","confidence":"INFERRED"}}"#
        )
    };
    let links = format!("{},{}", link("docs_foo"), link("old"));
    // foo.md took `docs_foo`, and a new note took the id of the deleted one.
    let notes = [
        ("docs_foo", "foo.md"),
        ("foo_mdx", "foo.mdx"),
        ("old", "new.md"),
    ];
    let out = layer(&nodes, &links, &notes);
    assert_eq!(out.keys().collect::<Vec<_>>(), ["foo_mdx"]);
    assert_eq!(out["foo_mdx"].edges[0].source, "foo_mdx");
}

// #790: one concept node per graph, not one per link; a concept that a real node shadowed keeps
// its edge.
#[test]
fn test_stored_layer_gives_each_concept_once() {
    let nodes = format!(
        r#"{CONCEPT},{{"id":"a","file_type":"document","source_file":"a.md"}},
{{"id":"b","file_type":"document","source_file":"b.md"}},
{{"id":"concept_x","file_type":"code","source_file":"concept/x.md"}}"#
    );
    let link = |s: &str, t: &str| {
        format!(r#"{{"source":"{s}","target":"{t}","relation":"cites","confidence":"INFERRED"}}"#)
    };
    let links = [
        link("a", "concept_flux"),
        link("a", "concept_flux"),
        link("b", "concept_flux"),
        link("b", "concept_x"),
        // An id no fragment may hold: left out, or `a` is refused and the concept goes with it.
        link("a", "bad/id"),
    ]
    .join(",");
    let out = layer(&nodes, &links, &[("a", "a.md"), ("b", "b.md")]);
    let count = |id: &str| (out[id].nodes.len(), out[id].edges.len());
    assert_eq!((count("a"), count("b")), ((1, 2), (0, 2)));
}
