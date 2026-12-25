//! Port of `query_test.go` (14 tests).

use super::{graph_json, link_json, load_json, load_str, node_json};
use crate::query::{Error, Graph, explain, path_edges, query};

const SAMPLE_GRAPH: &str = r#"{
  "directed": false, "multigraph": false, "graph": {},
  "nodes": [
    {"id":"x_a","label":"a()","file_type":"code","source_file":"x.go","source_location":"L1","community":0,"norm_label":"a()"},
    {"id":"x_b","label":"b()","file_type":"code","source_file":"x.go","source_location":"L5","community":0,"norm_label":"b()"},
    {"id":"y_c","label":"c()","file_type":"code","source_file":"y.go","source_location":"L1","community":1,"norm_label":"c()"}
  ],
  "links": [
    {"source":"x_a","target":"x_b","relation":"calls","confidence":"INFERRED"},
    {"source":"x_b","target":"y_c","relation":"calls","confidence":"INFERRED"}
  ]
}"#;

/// Go `loadSample`.
fn load_sample() -> Graph {
    load_str(SAMPLE_GRAPH)
}

#[test]
fn test_query_matches() {
    let g = load_sample();
    let m = query(&g, "a").unwrap_or_else(|e| panic!("{e}"));
    assert!(
        m.len() == 1 && m[0].label == "a()",
        "query a = {m:?}, want single a()"
    );
    assert_eq!(m[0].location, "x.go:1", "location");
}

#[test]
fn test_explain_neighbors() {
    let g = load_sample();
    let ex = explain(&g, "b()").unwrap_or_else(|e| panic!("{e}"));
    // b is called by a (incoming) and calls c (outgoing).
    let in_a = ex
        .neighbors
        .iter()
        .any(|n| n.label == "a()" && n.direction == "<-");
    let out_c = ex
        .neighbors
        .iter()
        .any(|n| n.label == "c()" && n.direction == "->");
    assert!(in_a && out_c, "neighbors wrong: {:?}", ex.neighbors);
}

#[test]
fn test_path_edges() {
    let g = load_sample();
    let res = path_edges(&g, "a()", "c()", 8, false).unwrap_or_else(|e| panic!("{e}"));
    assert!(
        res.nodes.len() == 3 && res.edges.len() == 2,
        "got {} nodes / {} edges, want 3 / 2",
        res.nodes.len(),
        res.edges.len()
    );
    for (i, e) in res.edges.iter().enumerate() {
        assert!(
            e.relation == "calls" && e.confidence == "INFERRED" && e.forward,
            "edge {i} = {e:?}, want forward calls/INFERRED"
        );
    }
    // Reversed query orients both hops backwards against the stored edges.
    let rev = path_edges(&g, "c()", "a()", 8, true).unwrap_or_else(|e| panic!("{e}"));
    for (i, e) in rev.edges.iter().enumerate() {
        assert!(!e.forward, "edge {i} should be backward: {e:?}");
    }
}

#[test]
fn test_path_directed_by_default() {
    let g = load_sample();
    // c -> a only exists against the direction of the stored call edges.
    let r = path_edges(&g, "c()", "a()", 8, false);
    assert!(
        matches!(r, Err(Error::NoDirectedPath(_))),
        "err = {r:?}, want ErrNoDirectedPath"
    );
    let res = path_edges(&g, "c()", "a()", 8, true).unwrap_or_else(|e| panic!("undirected: {e}"));
    assert!(
        res.nodes.len() == 3 && res.nodes[0].label == "c()" && res.nodes[2].label == "a()",
        "undirected path = {:?}, want c->b->a",
        res.nodes
    );
}

#[test]
fn test_path_edges_same_node() {
    let g = load_sample();
    match path_edges(&g, "a()", "a()", 8, false) {
        Err(Error::SameNode(same)) => assert_eq!(same.id, "x_a", "resolved ID"),
        r => panic!("err = {r:?}, want SameNodeError"),
    }
}

#[test]
fn test_path_edges_max_hops() {
    let g = load_sample();
    match path_edges(&g, "a()", "c()", 1, false) {
        Err(Error::MaxHops(over)) => assert!(
            over.max_hops == 1 && over.hops == 2,
            "got max={} hops={}, want max=1 hops=2",
            over.max_hops,
            over.hops
        ),
        r => panic!("err = {r:?}, want MaxHopsError"),
    }
}

const EDGE_LOC_GRAPH: &str = r#"{
  "directed": false, "multigraph": false, "graph": {},
  "nodes": [
    {"id":"a_caller","label":"zorkcaller()","file_type":"code","source_file":"a.go","source_location":"L3","community":0,"norm_label":"zorkcaller()"},
    {"id":"a_target","label":"zorktarget()","file_type":"code","source_file":"a.go","source_location":"L12","community":0,"norm_label":"zorktarget()"},
    {"id":"a_other","label":"zorkother()","file_type":"code","source_file":"a.go","source_location":"L20","community":0,"norm_label":"zorkother()"}
  ],
  "links": [
    {"source":"a_caller","target":"a_target","relation":"calls","confidence":"EXTRACTED","source_file":"a.go","source_location":"L8"},
    {"source":"a_other","target":"a_target","relation":"calls","confidence":"INFERRED"}
  ]
}"#;

#[test]
fn test_explain_uses_edge_call_site() {
    let g = load_str(EDGE_LOC_GRAPH);
    let ex = explain(&g, "zorktarget()").unwrap_or_else(|e| panic!("{e}"));
    let loc_of = |label: &str| {
        ex.neighbors
            .iter()
            .rfind(|n| n.label == label)
            .map_or("", |n| n.location.as_str())
    };
    // Edge carries the call site: cite it, not the caller's definition line (L3).
    assert_eq!(loc_of("zorkcaller()"), "a.go:8", "caller location");
    // Edge has no location: fall back to the neighbour node's own line.
    assert_eq!(loc_of("zorkother()"), "a.go:20", "fallback location");
}

/// Go `TestExplainNeighborsDegreeOrdered`: Explain returns the most connected neighbours first,
/// so a caller capping the list keeps the hubs.
#[test]
fn test_explain_neighbors_degree_ordered() {
    let g = load_sample();
    let ex = explain(&g, "b()").unwrap_or_else(|e| panic!("{e}"));
    for w in ex.neighbors.windows(2) {
        assert!(
            w[0].degree >= w[1].degree,
            "neighbors not degree-descending: {:?}",
            ex.neighbors
        );
    }
    for n in &ex.neighbors {
        assert_ne!(n.degree, 0, "neighbor {:?} has zero degree", n.label);
    }
}

const DUP_GRAPH: &str = r#"{
  "directed": false, "multigraph": false, "graph": {},
  "nodes": [
    {"id":"p_foo","label":"Foo()","file_type":"code","source_file":"pkg/p.go","source_location":"L3","norm_label":"Foo()"},
    {"id":"q_foo","label":"Foo()","file_type":"code","source_file":"pkg/q.go","source_location":"L9","norm_label":"Foo()"}
  ],
  "links": []
}"#;

/// Go `loadDup`.
fn load_dup() -> Graph {
    load_str(DUP_GRAPH)
}

#[test]
fn test_explain_ambiguous_label() {
    let g = load_dup();
    let err = match explain(&g, "Foo()") {
        Err(e) => e,
        Ok(ex) => panic!("got {ex:?}, want AmbiguousError"),
    };
    let Error::Ambiguous(amb) = &err else {
        panic!("err = {err:?}, want AmbiguousError");
    };
    assert_eq!(amb.candidates.len(), 2, "candidates = {:?}", amb.candidates);
    for want in ["pkg/p.go:3", "pkg/q.go:9"] {
        assert!(
            err.to_string().contains(want),
            "error {:?} missing candidate {want}",
            err.to_string()
        );
    }
}

#[test]
fn test_explain_path_qualifier_selects_one() {
    let g = load_dup();
    let ex = explain(&g, "pkg/q.go::Foo()").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ex.node.id, "q_foo", "node");
}

#[test]
fn test_path_edges_ambiguous() {
    let g = load_dup();
    let r = path_edges(&g, "Foo()", "pkg/q.go::Foo()", 0, false);
    assert!(
        matches!(r, Err(Error::Ambiguous(_))),
        "err = {r:?}, want AmbiguousError"
    );
}

const SUFFIX_GRAPH: &str = r#"{
  "directed": false, "multigraph": false, "graph": {},
  "nodes": [
    {"id":"h_new","label":"New()","file_type":"code","source_file":"pkg/x/req_handler.go","source_location":"L3","norm_label":"New()"}
  ],
  "links": []
}"#;

#[test]
fn test_resolve_empty_query_no_match() {
    let g = load_sample();
    let r = g.resolve("");
    assert!(
        matches!(r, Ok(None)),
        "resolve(\"\") = {r:?}, want (nil, nil)"
    );
}

#[test]
fn test_explain_path_qualifier_needs_boundary() {
    let g = load_str(SUFFIX_GRAPH);
    // "handler.go" is not a path-boundary suffix of "pkg/x/req_handler.go".
    assert!(
        explain(&g, "handler.go::New()").is_err(),
        "err = nil, want no-match error"
    );
    if let Err(e) = explain(&g, "x/req_handler.go::New()") {
        panic!("err = {e}, want match");
    }
}

#[test]
fn test_resolve_file_path_tier() {
    let body = r#"{"nodes":[
 {"id":"claude","label":"CLAUDE.md","file_type":"document","source_file":"CLAUDE.md","source_location":"L1"},
 {"id":"claude_claude_md","label":"CLAUDE.md","file_type":"heading","source_file":"CLAUDE.md","source_location":"L1"},
 {"id":"gloss","label":"Business Glossary","file_type":"glossary","source_file":"d/glossary.md","source_location":"L1"},
 {"id":"gloss_h","label":"Business Glossary","file_type":"heading","source_file":"d/glossary.md","source_location":"L8"},
 {"id":"top_py","label":"top.py","file_type":"code","source_file":"top.py","source_location":"L1"},
 {"id":"sub_top_py","label":"top.py","file_type":"code","source_file":"sub/top.py","source_location":"L1"}],"links":[]}"#;
    let g = load_str(body);
    const CASES: &[(&str, &str)] = &[
        ("./CLAUDE.md", "claude"),
        ("CLAUDE.md", "claude"),
        ("d/glossary.md", "gloss"),
        ("top.py", "top_py"),
        ("./top.py", "top_py"),
        ("sub/top.py", "sub_top_py"),
    ];
    for &(q, want) in CASES {
        let r = g.resolve(q);
        assert!(
            matches!(r, Ok(Some(n)) if n.id == want),
            "resolve({q:?}) = {r:?}; want {want}"
        );
    }
}

const LOOKUP_GRAPH: &str = r#"{
  "directed": false, "multigraph": false, "graph": {},
  "nodes": [
    {"id":"cache_redis","label":"Cache.redis()","file_type":"code","source_file":"cache.go","source_location":"L4"},
    {"id":"cache_lush","label":"Cache.flush()","file_type":"code","source_file":"cache.go","source_location":"L9"},
    {"id":"exp","label":"Exporter","file_type":"code","source_file":"exp.cs","source_location":"L1"},
    {"id":"exp_run","label":".Run()","file_type":"code","source_file":"exp.cs","source_location":"L2"},
    {"id":"exp_runall","label":".RunAll()","file_type":"code","source_file":"exp.cs","source_location":"L3"},
    {"id":"b_run","label":"Run()","file_type":"code","source_file":"b.go","source_location":"L1"},
    {"id":"c_run","label":"run()","file_type":"code","source_file":"c.go","source_location":"L1"}
  ],
  "links": [
    {"source":"exp","target":"exp_run","relation":"method","confidence":"EXTRACTED"},
    {"source":"exp","target":"exp_runall","relation":"method","confidence":"EXTRACTED"}
  ]
}"#;

/// graphify-rs-0gc.9 (B09, D-046): what `resolve` answers, `Err` text when it refuses.
fn lookup(q: &str) -> Result<Option<String>, String> {
    let g = load_str(LOOKUP_GRAPH);
    match g.resolve(q) {
        Ok(n) => Ok(n.map(|n| n.id.clone())),
        Err(e) => Err(e.to_string()),
    }
}

#[test]
fn test_resolve_member_tail_and_prefix() {
    for q in ["redis", "Cache.redis", "red", "Redis()"] {
        assert_eq!(lookup(q), Ok(Some("cache_redis".into())), "{q}");
    }
}

#[test]
fn test_resolve_substring_lists_candidates() {
    for q in ["edi", "lush"] {
        let e = lookup(q).expect_err(q);
        assert!(
            e.starts_with(&format!("no node matching {q:?}; candidates: ")),
            "{e}"
        );
        assert!(e.contains("Cache."), "{e}");
    }
}

#[test]
fn test_resolve_type_member() {
    assert_eq!(lookup("Exporter.Run"), Ok(Some("exp_run".into())));
    assert_eq!(lookup("exporter.runall"), Ok(Some("exp_runall".into())));
    // fails closed: no prefix, no bare tail
    assert_eq!(lookup("Exporter.RunA"), Ok(None));
    assert_eq!(lookup("Cache.Run"), Ok(None));
}

#[test]
fn test_resolve_prefers_exact_case() {
    assert_eq!(lookup("run()"), Ok(Some("c_run".into())));
    assert_eq!(lookup("Run()"), Ok(Some("b_run".into())));
    // no exact case among Run()/run()/.Run(): a tie
    assert!(lookup("RUN()").is_err());
}

#[test]
fn explain_basename_finds_both_qualified_file_nodes() {
    // D-179: colliding basenames carry `a/models.py` labels; `models.py` is still ambiguous
    // between the two file nodes, not "no node matching".
    let g = load_str(
        r#"{"directed":false,"multigraph":false,"graph":{},"nodes":[
        {"id":"fa","label":"a/models.py","file_type":"code","source_file":"a/models.py","source_location":"L1"},
        {"id":"fb","label":"b/models.py","file_type":"code","source_file":"b/models.py","source_location":"L1"}],
        "links":[]}"#,
    );
    let err = explain(&g, "models.py").expect_err("two files share the basename");
    assert!(matches!(err, Error::Ambiguous(_)), "err = {err:?}");
}

#[test]
fn null_and_empty_links() {
    for links in ["null", "[]"] {
        let g = load_str(&format!(
            r#"{{"nodes":[{{"id":"x_a","label":"a()"}},{{"id":"x_b","label":"b()"}}],"links":{links}}}"#
        ));
        let ex = explain(&g, "a()").unwrap_or_else(|e| panic!("{e}"));
        assert!(ex.neighbors.is_empty(), "{links}: {:?}", ex.neighbors);
        let r = path_edges(&g, "a()", "b()", 8, true);
        assert!(r.is_err(), "{links}: {r:?}");
    }
}

#[test]
fn without_nodes_rebuilds_the_lazy_indexes() {
    let g = load_sample();
    // Builds `adj` and `edge` on the full graph first.
    path_edges(&g, "a()", "c()", 8, false).unwrap_or_else(|e| panic!("{e}"));
    let g = g.without_nodes(|n| n.id == "y_c");
    let ex = explain(&g, "b()").unwrap_or_else(|e| panic!("{e}"));
    assert!(
        ex.neighbors.len() == 1 && ex.neighbors[0].degree == 1,
        "neighbors = {:?}",
        ex.neighbors
    );
}

/// #409: `pkg.mod.func`, `pkg.mod:func` and `path::Symbol` without `()`.
#[test]
fn a_dotted_python_name_resolves() {
    let g = load_str(
        r#"{"nodes":[
        {"id":"mod","label":"mod.py","file_type":"code","source_file":"src/pkg/mod.py","source_location":"L1"},
        {"id":"helper","label":"helper()","file_type":"code","source_file":"src/pkg/mod.py","source_location":"L1"},
        {"id":"w","label":"W","file_type":"code","source_file":"src/pkg/mod.py","source_location":"L4"},
        {"id":"run","label":".run()","file_type":"code","source_file":"src/pkg/mod.py","source_location":"L5"},
        {"id":"init","label":"boot()","file_type":"code","source_file":"src/pkg/__init__.py","source_location":"L1"},
        {"id":"other","label":"helper()","file_type":"code","source_file":"other.py","source_location":"L1"}
        ],"links":[]}"#,
    );
    let id = |s: &str| {
        explain(&g, s)
            .map(|e| e.node.id.clone())
            .map_err(|e| e.to_string())
    };
    for s in [
        "pkg.mod.helper",
        "pkg.mod:helper",
        "pkg.mod.helper()",
        "pkg/mod.py::helper",
        "mod.py::helper",
        "pkg/mod.py::helper()",
    ] {
        assert_eq!(id(s).as_deref(), Ok("helper"), "{s}");
    }
    assert_eq!(id("pkg.boot").as_deref(), Ok("init"));
    assert_eq!(id("pkg/mod.py::run").as_deref(), Ok("run"));
    // a method is no name of its module
    assert!(id("pkg.mod.run").is_err());
}

/// #409 review: the dotted Python form takes nothing from `Type.Member`, and prefers the
/// exact-case symbol.
#[test]
fn a_dotted_name_keeps_type_members_and_the_case() {
    let g = load_str(
        r#"{"nodes":[
        {"id":"cls","label":"Config","file_type":"code","source_file":"pkg/config.py","source_location":"L1"},
        {"id":"method","label":".load()","file_type":"code","source_file":"pkg/config.py","source_location":"L2"},
        {"id":"func","label":"load()","file_type":"code","source_file":"pkg/config.py","source_location":"L5"},
        {"id":"token_cls","label":"Token","file_type":"code","source_file":"pkg/mod.py","source_location":"L1"},
        {"id":"token_fn","label":"token()","file_type":"code","source_file":"pkg/mod.py","source_location":"L4"}
        ],"links":[{"source":"cls","target":"method","relation":"method"}]}"#,
    );
    for (q, want) in [
        ("Config.load", "method"),
        ("pkg.config.load", "func"),
        ("pkg.mod.token", "token_fn"),
        ("pkg.mod.token()", "token_fn"),
        ("pkg.mod.Token", "token_cls"),
        ("pkg/mod.py::token", "token_fn"),
    ] {
        let got = explain(&g, q).map(|e| e.node.id.clone());
        assert_eq!(got.map_err(|e| e.to_string()).as_deref(), Ok(want), "{q}");
    }
}

// #793: a link `context` of another JSON type does not stop the load.
#[test]
fn a_link_context_of_any_type_loads() {
    let g = load_str(
        r#"{"nodes":[{"id":"a","label":"a()"},{"id":"b","label":"b()"}],
            "links":[{"source":"a","target":"b","context":{"at":1}},
                     {"source":"b","target":"a","context":"call","confidence":"EXTRACTED"}]}"#,
    );
    assert_eq!(g.links[0].context.as_str(), "");
    assert_eq!(g.links[1].context.as_str(), "call");
}

/// #909: a `calls` link from a file beside its `contains` link does not close the way up.
#[test]
fn test_path_walks_up_contains_beside_a_call() {
    let g = load_json(&graph_json(
        &[
            node_json("user", "user()", "app.go", "L3"),
            node_json("helper", "helper()", "tool.go", "L5"),
            node_json("tool", "tool.go", "tool.go", "L1"),
        ],
        &[
            link_json("user", "helper", "calls", "INFERRED", "app.go", "L3", ""),
            link_json("tool", "helper", "calls", "EXTRACTED", "tool.go", "L3", ""),
            link_json(
                "tool",
                "helper",
                "contains",
                "EXTRACTED",
                "tool.go",
                "L5",
                "",
            ),
        ],
    ));
    let p = path_edges(&g, "user", "tool.go", 0, false).expect("path");
    assert_eq!(p.nodes.len(), 3, "{}", p.chain());
}

/// #909: `file::method`, a name written as words or without accents, and ids on a tie.
#[test]
fn test_resolve_scoped_method_words_and_ids() {
    let g = load_json(&graph_json(
        &[
            node_json("a_run", "A.run()", "src/a.py", "L2"),
            node_json("b_run", "B.run()", "src/b.py", "L2"),
            node_json("out", "write_out()", "src/config.py", "L1"),
            node_json("cafe", "Café Setup", "docs/zh.md", "L1"),
            node_json(
                "guard",
                "graph-first-guard.js",
                "src/graph-first-guard.js",
                "L1",
            ),
            node_json("app", "app_start()", "src/c.py", "L1"),
            node_json("put1", "Box.put()", "Box.java", "L2"),
            node_json("put2", "Box.put()", "Box.java", "L3"),
        ],
        &[],
    ));
    for (q, id) in [
        ("src/a.py::run", "a_run"),
        ("write out", "out"),
        ("cafe setup", "cafe"),
        ("graph first guard", "guard"),
        ("graph_first_guard.js", "guard"),
    ] {
        let got = g.resolve(q).expect(q).map(|n| n.id.as_str());
        assert_eq!(got, Some(id), "{q}");
    }
    assert!(!matches!(g.resolve("App.start"), Ok(Some(_))));
    let msg = explain(&g, "Box.put").expect_err("tie").to_string();
    assert!(
        msg.contains("Box.put() (Box.java:3, id put2); disambiguate with the exact node ID"),
        "{msg}"
    );
}

/// #909: the word tier gives way to a value or a Ruby constant of the very name, and a
/// `file::NAME` takes the exact spelling.
#[test]
fn test_resolve_values_and_constants_before_words() {
    let value = |id: &str, file: &str| {
        format!(
            r#"{{"id":"{id}","label":"MAX_SIZE","file_type":"code","source_file":"{file}","source_location":"L1","attributes":{{"py_value":"var"}}}}"#
        )
    };
    let g = load_json(&graph_json(
        &[
            value("v1", "src/config.py"),
            value("v2", "src/other.py"),
            node_json("top", "Limits.TOP_COUNT", "src/limits.rb", "L3"),
            node_json("con", "Limits.LIMIT", "src/limits.rb", "L2"),
            node_json("met", "Limits.limit()", "src/limits.rb", "L4"),
            node_json("h1", "Max Size", "docs/g.md", "L3"),
            node_json("h2", "Top Count", "docs/g.md", "L7"),
        ],
        &[
            link_json(
                "x",
                "top",
                "defines",
                "EXTRACTED",
                "src/limits.rb",
                "L3",
                "",
            ),
            link_json(
                "x",
                "con",
                "defines",
                "EXTRACTED",
                "src/limits.rb",
                "L2",
                "",
            ),
        ],
    ));
    assert!(matches!(g.resolve("MAX_SIZE"), Err(Error::Ambiguous(_))));
    for (q, id) in [
        ("TOP_COUNT", "top"),
        ("src/limits.rb::LIMIT", "con"),
        ("src/limits.rb::limit", "met"),
        ("max size", "h1"),
    ] {
        let got = g.resolve(q).expect(q).map(|n| n.id.as_str());
        assert_eq!(got, Some(id), "{q}");
    }
}
