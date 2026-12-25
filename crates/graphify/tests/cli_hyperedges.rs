//! graph.json carries hyperedges and the cached semantic layer through `update` (#444, D-465,
//! D-466). No backend: the test writes the semantic cache as `build --semantic` leaves it.

mod common;

use common::{TempDir, graphify, write};

fn run(t: &TempDir, args: &[&str]) -> String {
    let out = graphify(args)
        .current_dir(t.join("."))
        .output()
        .expect("run graphify");
    assert!(out.status.success(), "{args:?}: {:?}", out.stderr);
    std::fs::read_to_string(t.join("graphify-out/graph.json")).expect("graph.json")
}

#[test]
fn update_keeps_hyperedges_and_drops_dead_members() {
    let t = TempDir::new();
    write(&t.join("doc.md"), "# Doc\n\ntext\n");
    write(&t.join("a.py"), "def a():\n    pass\n");
    // On disk, but out of the corpus: its hyperedge must go.
    write(&t.join(".graphifyignore"), "private.md\nsecret.md\n");
    write(&t.join("private.md"), "# Private\n");
    write(&t.join("secret.md"), "# Secret\n");
    let graph = run(&t, &["build", "."]);
    assert!(graph.contains(r#""id":"doc""#), "{graph}");

    write(
        &t.join("graphify-out/.graphify_semantic.json"),
        r#"{"doc":{"hash":"old","nodes":[{"id":"concept_flux","label":"Flux"}],
"edges":[{"source":"doc","target":"concept_flux","relation":"cites"}],
"hyperedges":[{"id":"cached","nodes":["concept_flux","gone"]}]}}"#,
    );
    // A hyperedge of another file, as upstream writes one, and one whose file is gone.
    let empty = r#""hyperedges":[]"#;
    assert!(graph.contains(empty), "{graph}");
    let prior = r#""hyperedges":[{"id":"prior","nodes":["a_py","gone"],"source_file":"a.py"},{"id":"deleted","nodes":["a_py"],"source_file":"x.py"},{"id":"ignored","nodes":["a_py"],"source_file":"private.md"},{"id":"sensitive","nodes":["a_py"],"source_file":"secret.md"}]"#;
    write(
        &t.join("graphify-out/graph.json"),
        &graph.replace(empty, prior),
    );

    write(&t.join("b.py"), "def b():\n    pass\n");
    let graph = run(&t, &["update", "."]);
    let want = r#""hyperedges":[{"confidence":"INFERRED","id":"cached","nodes":["concept_flux"],"source_file":"doc.md"},{"id":"prior","nodes":["a_py"],"source_file":"a.py"}]"#;
    assert!(graph.contains(want), "{graph}");

    let graph = run(&t, &["cluster-only", "."]);
    assert!(graph.contains(want), "{graph}");
    let report = std::fs::read_to_string(t.join("graphify-out/GRAPH_REPORT.md")).expect("report");
    assert!(report.contains("- **cached** — concept_flux"), "{report}");
}

// Two notes name one concept: `update` folds them, and a hyperedge of the folded id follows.
#[test]
fn update_moves_hyperedge_members_onto_the_surviving_concept() {
    let t = TempDir::new();
    write(&t.join("doc.md"), "# Doc\n\ntext\n");
    write(&t.join("other.md"), "# Other\n\ntext\n");
    run(&t, &["build", "."]);
    write(
        &t.join("graphify-out/.graphify_semantic.json"),
        r#"{"doc":{"hash":"old","nodes":[{"id":"concept_flux","label":"Flux Capacitor"}],
"edges":[{"source":"doc","target":"concept_flux","relation":"cites"}]},
"other":{"hash":"old","nodes":[{"id":"concept_flux_two","label":"flux capacitor"}],
"edges":[{"source":"other","target":"concept_flux_two","relation":"cites"}],
"hyperedges":[{"id":"h","nodes":["concept_flux_two","concept_flux"]}]}}"#,
    );
    let graph = run(&t, &["update", "."]);
    assert!(!graph.contains("concept_flux_two"), "{graph}");
    let want = r#""nodes":["concept_flux"],"source_file":"other.md""#;
    assert!(graph.contains(want), "{graph}");
}

// `update` says how many concepts it folded; `--no-dedup` folds none, also over a folded graph.
#[test]
fn update_no_dedup_keeps_both_concepts() {
    let t = TempDir::new();
    write(&t.join("doc.md"), "# Doc\n\ntext\n");
    run(&t, &["build", "."]);
    write(
        &t.join("graphify-out/.graphify_semantic.json"),
        r#"{"doc":{"hash":"old","nodes":[{"id":"concept_flux","label":"Flux Capacitor"},
{"id":"concept_flux_two","label":"flux capacitor"}],
"edges":[{"source":"doc","target":"concept_flux","relation":"cites"},
{"source":"doc","target":"concept_flux_two","relation":"cites"}]}}"#,
    );
    let update = |args: &[&str]| {
        let out = graphify(args)
            .current_dir(t.join("."))
            .output()
            .expect("run graphify");
        assert!(out.status.success(), "{args:?}: {:?}", out.stderr);
        String::from_utf8(out.stdout).expect("utf-8 stdout")
    };
    // The cache changed and no file did: `--force` makes `update` read it.
    let said = update(&["update", ".", "--force"]);
    assert!(
        said.contains("[graphify] Deduplicated 1 node(s) (1 exact).\n"),
        "{said}"
    );
    // No `--force`: the flag alone must defeat the nothing-changed shortcut.
    let said = update(&["update", ".", "--no-dedup"]);
    assert!(!said.contains("Deduplicated"), "{said}");
    let graph = std::fs::read_to_string(t.join("graphify-out/graph.json")).expect("graph.json");
    assert!(graph.contains("concept_flux_two"), "{graph}");
}

// #790: no cache, as in a clone that commits only graph.json: the layer is read from graph.json.
#[test]
fn update_keeps_the_concept_layer_without_a_cache() {
    let t = TempDir::new();
    write(&t.join("doc.md"), "# Doc\n\ntext\n");
    write(&t.join("gone.md"), "# Gone\n\ntext\n");
    run(&t, &["build", "."]);
    let cache = t.join("graphify-out/.graphify_semantic.json");
    write(
        &cache,
        r#"{"doc":{"hash":"old","nodes":[{"id":"concept_flux","label":"Flux"}],
"edges":[{"source":"doc","target":"concept_flux","relation":"cites"}],
"hyperedges":[{"id":"h","nodes":["concept_flux"]}]},
"gone":{"hash":"old","nodes":[{"id":"concept_old","label":"Old"}],
"edges":[{"source":"gone","target":"concept_old","relation":"cites"}]}}"#,
    );
    run(&t, &["update", ".", "--force"]);
    std::fs::remove_file(&cache).expect("remove the cache");
    std::fs::remove_file(t.join("gone.md")).expect("remove the note");
    write(&t.join("b.py"), "def b():\n    pass\n");

    let graph = run(&t, &["update", "."]);
    assert!(graph.contains(r#""id":"concept_flux""#), "{graph}");
    assert!(graph.contains(r#""target":"concept_flux""#), "{graph}");
    let want = r#""nodes":["concept_flux"],"source_file":"doc.md""#;
    assert!(graph.contains(want), "{graph}");
    // The concept of a deleted note goes with it.
    assert!(!graph.contains("concept_old"), "{graph}");
}

// #824: with no cache, one note of two carries the shared concept of graph.json. A new page takes
// its id: both notes' edges and the hyperedge still name the concept.
#[test]
fn update_moves_a_shared_concept_off_a_new_pages_id() {
    let t = TempDir::new();
    write(&t.join("doc.md"), "# Doc\n\ntext\n");
    write(&t.join("other.md"), "# Other\n\ntext\n");
    let graph = run(&t, &["build", "."]);
    let concept =
        r#""nodes":[{"id":"concept_flux","label":"Flux","file_type":"semantic_concept"},"#;
    let link = |s: &str| {
        format!(
            r#"{{"source":"{s}","target":"concept_flux","relation":"cites","confidence":"INFERRED"}},"#
        )
    };
    let links = format!(r#""links":[{}{}"#, link("doc"), link("other"));
    let hyper = r#""hyperedges":[{"id":"h","nodes":["concept_flux"],"source_file":"doc.md"}]"#;
    write(
        &t.join("graphify-out/graph.json"),
        &graph
            .replacen(r#""nodes":["#, concept, 1)
            .replacen(r#""links":["#, &links, 1)
            .replacen(r#""hyperedges":[]"#, hyper, 1),
    );

    write(&t.join("concept/flux.md"), "# Page\n");
    let graph = run(&t, &["update", "."]);
    assert!(!graph.contains(r#""target":"concept_flux","#), "{graph}");
    // The page's own heading is `concept_flux_page`.
    let targets = |prefix: &str| graph.matches(&format!(r#""target":"{prefix}"#)).count();
    let salted = targets("concept_flux_") - targets("concept_flux_page");
    assert_eq!(salted, 2, "{graph}");
    assert!(graph.contains(r#""nodes":["concept_flux_"#), "{graph}");
}

// #903: an older version cached `C++` and `C#` as `concept_c`. `update` gives each its id of now,
// from the cache and from a graph.json with no cache.
#[test]
fn update_splits_the_cached_concepts_c_cpp_and_csharp() {
    let t = TempDir::new();
    for (note, label) in [("one", "C"), ("two", "C++"), ("three", "C#")] {
        write(&t.join(&format!("{note}.md")), &format!("# {label}\n"));
    }
    let bare = run(&t, &["build", "."]);
    let entry = |note: &str, label: &str| {
        format!(
            r#""{note}":{{"hash":"old","nodes":[{{"id":"concept_c","label":"{label}"}}],
"edges":[{{"source":"{note}","target":"concept_c","relation":"cites"}}],
"hyperedges":[{{"id":"h_{note}","nodes":["concept_c"]}}]}}"#
        )
    };
    let cache = t.join("graphify-out/.graphify_semantic.json");
    let entries = [entry("one", "C"), entry("two", "C++"), entry("three", "C#")];
    write(&cache, &format!("{{{}}}", entries.join(",")));
    let graph = run(&t, &["update", ".", "--force"]);
    let check = |graph: &str, note: &str, id: &str| {
        for want in [
            format!(r#""id":"{id}""#),
            format!(r#""source":"{note}","target":"{id}""#),
            format!(r#""nodes":["{id}"],"source_file":"{note}.md""#),
        ] {
            assert!(graph.contains(&want), "{want} not in {graph}");
        }
    };
    check(&graph, "one", "concept_c");
    check(&graph, "two", "concept_cplusplus");
    check(&graph, "three", "concept_csharp");

    std::fs::remove_file(&cache).expect("remove the cache");
    let link = |note: &str| {
        format!(
            r#"{{"source":"{note}","target":"concept_c","relation":"cites","confidence":"INFERRED"}},"#
        )
    };
    let concept = r#""nodes":[{"id":"concept_c","label":"C++","file_type":"semantic_concept"},"#;
    let links = format!(r#""links":[{}{}"#, link("one"), link("two"));
    let hyper = |note: &str| {
        format!(r#"{{"id":"h_{note}","nodes":["concept_c"],"source_file":"{note}.md"}}"#)
    };
    let hypers = format!(r#""hyperedges":[{},{}]"#, hyper("one"), hyper("two"));
    write(
        &t.join("graphify-out/graph.json"),
        &bare
            .replacen(r#""nodes":["#, concept, 1)
            .replacen(r#""links":["#, &links, 1)
            .replacen(r#""hyperedges":[]"#, &hypers, 1),
    );
    let graph = run(&t, &["update", ".", "--force"]);
    check(&graph, "one", "concept_cplusplus");
    check(&graph, "two", "concept_cplusplus");
}

/// Upstream #5788: `--no-hulls`, else `viz_hulls` of `.graphifyrc`.
#[test]
fn export_html_hides_the_hulls_on_request() {
    let d = common::TempDir::new();
    d.write(
        "graphify-out/graph.json",
        r#"{"nodes":[{"id":"a","community":0},{"id":"b","community":0}],"links":[],"hyperedges":[{"id":"h","nodes":["a","b"]}]}"#,
    );
    let show = |args: &[&str]| {
        common::ok_in(d.path(), args, &[]);
        let html = std::fs::read_to_string(d.path().join("graphify-out/graph.html")).unwrap();
        html.contains("let showHulls = true;")
    };
    assert!(show(&["export", "html"]));
    assert!(!show(&["export", "html", "--no-hulls"]));
    d.write(".graphifyrc", "viz_hulls = off\n");
    assert!(!show(&["export", "html"]));
}
