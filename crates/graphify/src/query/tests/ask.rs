//! Port of `ask_test.go` (22 tests). `ask` ranks with `gostd::math::log` (plan R10,
//! graphify-rs-aa6.21, which lands before the code PR), so every test that runs `ask` waits for
//! graphify-rs-ihc.13 like the rest.

use std::collections::BTreeSet;

use super::{graph_json, link_json, load_json, load_str, node_json};
use crate::query::ask::{ScoredNode, pick_seeds, query_terms, score_query};
use crate::query::{Graph, Node, ask, path_edges};

/// Go `askGraph`: a rare identifier (authValidate) one hop from a common helper, plus an
/// unrelated noise node, so TF-IDF scoring and seed selection are exercised.
const ASK_GRAPH: &str = r#"{
  "directed": true, "multigraph": false, "graph": {},
  "nodes": [
    {"id":"auth_validate","label":"authValidate()","file_type":"code","source_file":"auth.go","source_location":"L10","community":0,"norm_label":"authvalidate()"},
    {"id":"auth_check","label":"checkToken()","file_type":"code","source_file":"auth.go","source_location":"L20","community":0,"norm_label":"checktoken()"},
    {"id":"util_log","label":"log()","file_type":"code","source_file":"util.go","source_location":"L1","community":1,"norm_label":"log()"},
    {"id":"noise","label":"unrelated()","file_type":"code","source_file":"other.go","source_location":"L1","community":2,"norm_label":"unrelated()"}
  ],
  "links": [
    {"source":"auth_validate","target":"auth_check","relation":"calls","confidence":"INFERRED"},
    {"source":"auth_check","target":"util_log","relation":"calls","confidence":"INFERRED"}
  ]
}"#;

/// Go `loadAsk`.
fn load_ask() -> Graph {
    load_str(ASK_GRAPH)
}

/// Go's `[]string{...}` of relations; `&[]` is Go `nil`.
fn rels(r: &[&str]) -> Vec<String> {
    r.iter().map(|s| s.to_string()).collect()
}

/// Go `scoredNode{score, id, labelLen}`.
fn sn(score: f64, id: &str, label_len: i64) -> ScoredNode {
    ScoredNode {
        score,
        id: id.to_string(),
        label_len,
    }
}

/// A graph whose `by_id` holds `nodes` (Go `&Graph{byID: map[string]*Node{...}}`); the nodes
/// are not in `g.nodes`' links, as in Go.
fn graph_by_id(nodes: &[(&str, &str)]) -> Graph {
    let mut g = Graph::default();
    for (i, &(id, norm_label)) in nodes.iter().enumerate() {
        g.nodes.push(Node {
            norm_label: norm_label.to_string(),
            ..Node::default()
        });
        g.by_id.insert(id.to_string(), i);
    }
    g
}

/// Go `firstNodeLine`: the first NODE line of rendered output.
fn first_node_line(out: &str) -> &str {
    out.split('\n')
        .find(|l| l.starts_with("NODE "))
        .unwrap_or("")
}

#[test]
fn test_ask_seeds_rare_identifier() {
    let g = load_ask();
    let out = ask(&g, "where is authValidate", false, 2, 2000, &[]);
    assert!(
        out.contains("Traversal: BFS depth=2"),
        "missing BFS header: {out:?}"
    );
    // authValidate is the dominant exact-ish match and must lead the output.
    assert!(
        first_node_line(&out).starts_with("NODE authValidate()"),
        "seed not rendered first, got:\n{out}"
    );
    // The unrelated noise node shares no query token and must not be pulled in.
    assert!(
        !out.contains("unrelated()"),
        "noise node leaked into result:\n{out}"
    );
}

#[test]
fn test_ask_traverses_to_neighbors() {
    let g = load_ask();
    let out = ask(&g, "authValidate", false, 2, 2000, &[]);
    // depth 2 from authValidate reaches checkToken (1 hop) and log (2 hops).
    for want in ["checkToken()", "log()"] {
        assert!(
            out.contains(want),
            "expected {want:?} in 2-hop traversal:\n{out}"
        );
    }
    assert!(
        out.contains("EDGE authValidate() --calls [INFERRED]--> checkToken()"),
        "expected rendered edge, got:\n{out}"
    );
}

#[test]
fn test_ask_no_match() {
    let g = load_ask();
    let out = ask(&g, "nonexistentxyz", false, 2, 2000, &[]);
    assert_eq!(out, "No matching nodes found.", "want no-match message");
}

#[test]
fn test_ask_dfs_mode() {
    let g = load_ask();
    let out = ask(&g, "authValidate", true, 2, 2000, &[]);
    assert!(
        out.contains("Traversal: DFS depth=2"),
        "missing DFS header: {out:?}"
    );
}

#[test]
fn test_ask_budget_truncates() {
    let g = load_ask();
    // A tiny budget forces the truncation branch.
    let out = ask(&g, "authValidate", false, 2, 5, &[]);
    assert!(
        out.contains("truncated"),
        "expected truncation marker with tiny budget:\n{out}"
    );
}

#[test]
fn test_query_terms_drops_short_and_punctuation() {
    let got = query_terms("Is an auth-token ok?");
    // "is", "an", "ok" are <=2 chars and dropped; "auth"/"token" survive, the hyphen splits the
    // compound, and the "?" is stripped.
    let want = ["auth", "token"];
    assert_eq!(got.len(), want.len(), "got {got:?}, want keys of {want:?}");
    for t in &got {
        assert!(
            want.contains(&t.as_str()),
            "unexpected term {t:?} in {got:?}"
        );
    }
}

#[test]
fn test_pick_seeds_gap_cutoff() {
    let scored = [sn(1000.0, "a", 1), sn(1.0, "b", 1), sn(0.9, "c", 1)];
    let seeds = pick_seeds(&Graph::default(), &scored, 3, 0.2);
    assert_eq!(seeds, ["a"], "gap cutoff failed");
}

/// Go `TestPickSeedsDedupsByLabel`: a swarm of homonymous nodes (three `GET` handlers) must not
/// fill every seed slot: dedup by normalized label seeds one representative and leaves room for
/// the distinct relevant node (#1766).
#[test]
fn test_pick_seeds_dedups_by_label() {
    let g = graph_by_id(&[
        ("get1", "get()"),
        ("get2", "get()"),
        ("get3", "get()"),
        ("users", "usersmodel()"),
    ]);
    let scored = [
        sn(1000.0, "get1", 5),
        sn(1000.0, "get2", 5),
        sn(1000.0, "get3", 5),
        sn(900.0, "users", 12),
    ];
    let seeds = pick_seeds(&g, &scored, 3, 0.2);
    assert_eq!(
        seeds.len(),
        2,
        "expected 2 seeds (one GET + users), got {seeds:?}"
    );
    let set: BTreeSet<&str> = seeds.iter().map(String::as_str).collect();
    assert!(
        set.contains("users"),
        "distinct users node must be seeded, got {seeds:?}"
    );
    let gets = ["get1", "get2", "get3"]
        .iter()
        .filter(|id| set.contains(*id))
        .count();
    assert_eq!(
        gets, 1,
        "exactly one GET homonym should be seeded, got {gets} in {seeds:?}"
    );
}

/// Go `TestPickSeedsDedupNormalizesCase`: case-variant homonyms (GET/Get/get) must collapse to
/// one seed: exercises normLabel's case-folding, not just exact-string equality.
#[test]
fn test_pick_seeds_dedup_normalizes_case() {
    let g = graph_by_id(&[
        ("h1", "GET()"),
        ("h2", "Get()"),
        ("h3", "get()"),
        ("u", "usersmodel()"),
    ]);
    let scored = [
        sn(1000.0, "h1", 5),
        sn(1000.0, "h2", 5),
        sn(1000.0, "h3", 5),
        sn(900.0, "u", 12),
    ];
    let seeds = pick_seeds(&g, &scored, 3, 0.2);
    assert_eq!(
        seeds.len(),
        2,
        "case-variant homonyms must collapse to one seed, got {seeds:?}"
    );
}

/// Go `TestPickSeedsKeepsLabellessDistinct`: label-less nodes must NOT collapse into a single
/// seed: they stay distinct via the id fallback (mirrors upstream `... or nid`).
#[test]
fn test_pick_seeds_keeps_labelless_distinct() {
    let g = graph_by_id(&[("n1", ""), ("n2", ""), ("n3", "")]);
    let scored = [
        sn(1000.0, "n1", 0),
        sn(1000.0, "n2", 0),
        sn(1000.0, "n3", 0),
    ];
    let seeds = pick_seeds(&g, &scored, 3, 0.2);
    assert_eq!(
        seeds.len(),
        3,
        "distinct label-less nodes must not be deduped to one; got {seeds:?}"
    );
}

/// Go `TestQueryTermsDropsStopwords`: question/filler stopwords (English and German/Romance) are
/// dropped so the content noun drives seeding (#1900).
#[test]
fn test_query_terms_drops_stopwords() {
    let got = query_terms("Wie funktioniert die Authentifizierung?");
    assert_eq!(got, ["authentifizierung"], "German stopwords not dropped");
    let got = query_terms("how does the cache work");
    assert_eq!(got, ["cache"], "English stopwords not dropped");
}

/// Go `TestQueryTermsAllStopwordsFallback`: an all-stopword query falls back to the unfiltered
/// searchable tokens so it still seeds on something.
#[test]
fn test_query_terms_all_stopwords_fallback() {
    let got = query_terms("wie funktioniert das");
    assert_eq!(
        got.len(),
        3,
        "all-stopword query should fall back to unfiltered terms, got {got:?}"
    );
}

/// Go `TestQueryTermsHandlesAccentedTokens`: accented tokens must be kept whole (Unicode-aware
/// tokenizer): an accented content noun survives while accented/ASCII stopwords around it drop.
#[test]
fn test_query_terms_handles_accented_tokens() {
    let got = query_terms("warum funktioniert die Größe nicht");
    assert_eq!(got, ["größe"], "accented content noun should survive whole");
}

#[test]
fn test_ask_emits_edge_between_seeds() {
    let g = load_ask();
    // Both endpoints are seeds, so the traversal itself records no edge between them; the
    // induced-edge pass must still emit it, exactly once.
    for dfs in [false, true] {
        let out = ask(&g, "authValidate checkToken", dfs, 1, 2000, &[]);
        let n = out
            .split('\n')
            .filter(|l| {
                l.starts_with("EDGE ") && l.contains("authValidate()") && l.contains("checkToken()")
            })
            .count();
        assert_eq!(
            n, 1,
            "dfs={dfs}: want 1 authValidate<->checkToken edge, got {n}:\n{out}"
        );
    }
}

/// Go `contextGraph`: authValidate has one `calls` neighbour and one `imports` neighbour so
/// relation filtering can be observed.
const CONTEXT_GRAPH: &str = r#"{
  "directed": true, "multigraph": false, "graph": {},
  "nodes": [
    {"id":"auth_validate","label":"authValidate()","file_type":"code","source_file":"auth.go","source_location":"L10","community":0,"norm_label":"authvalidate()"},
    {"id":"auth_check","label":"checkToken()","file_type":"code","source_file":"auth.go","source_location":"L20","community":0,"norm_label":"checktoken()"},
    {"id":"crypto_mod","label":"crypto","file_type":"code","source_file":"crypto.go","source_location":"L1","community":1,"norm_label":"crypto"}
  ],
  "links": [
    {"source":"auth_validate","target":"auth_check","relation":"calls","confidence":"INFERRED"},
    {"source":"auth_validate","target":"crypto_mod","relation":"imports","confidence":"EXPLICIT"}
  ]
}"#;

#[test]
fn test_ask_context_filter() {
    let g = load_str(CONTEXT_GRAPH);
    let unfiltered = ask(&g, "authValidate", false, 2, 2000, &[]);
    assert!(
        unfiltered.contains("checkToken()") && unfiltered.contains("crypto"),
        "expected both neighbours without a filter:\n{unfiltered}"
    );
    let out = ask(&g, "authValidate", false, 2, 2000, &rels(&["calls"]));
    assert!(
        out.contains("checkToken()"),
        "calls neighbour missing under --context calls:\n{out}"
    );
    assert!(
        !out.contains("crypto"),
        "imports neighbour leaked under --context calls:\n{out}"
    );
    let dfs = ask(&g, "authValidate", true, 2, 2000, &rels(&["calls"]));
    assert!(
        !dfs.contains("crypto"),
        "imports neighbour leaked under DFS --context calls:\n{dfs}"
    );
}

/// Go `TestAskMatchesAttributes`: a node's Terraform attributes feed the search text, so an
/// agent can ask "which resource runs t3.large" and land on the resource that sets it.
#[test]
fn test_ask_matches_attributes() {
    let src = r#"{
  "directed": true, "multigraph": false, "graph": {},
  "nodes": [
    {"id":"web","label":"aws_instance.web","file_type":"code","source_file":"main.tf","source_location":"L1","community":0,"norm_label":"aws_instance.web","attributes":{"instance_type":"t3.large"}},
    {"id":"db","label":"aws_instance.db","file_type":"code","source_file":"main.tf","source_location":"L9","community":0,"norm_label":"aws_instance.db","attributes":{"instance_type":"t3.micro"}}
  ],
  "links": []
}"#;
    let g = load_str(src);
    let out = ask(&g, "t3.large", false, 1, 2000, &[]);
    assert!(
        first_node_line(&out).starts_with("NODE aws_instance.web"),
        "attribute match did not seed aws_instance.web, got:\n{out}"
    );
}

/// D-421: `node_kind` is on every Markdown node, so no term of it scores one.
#[test]
fn test_ask_ignores_node_kind() {
    let src = r#"{
  "directed": true, "multigraph": false, "graph": {},
  "nodes": [
    {"id":"readme","label":"README.md","file_type":"document","source_file":"README.md","source_location":"L1","community":0,"norm_label":"readme.md","attributes":{"node_kind":"page"}}
  ],
  "links": []
}"#;
    let g = load_str(src);
    let out = ask(&g, "page", false, 1, 2000, &[]);
    assert!(!out.contains("NODE README.md"), "{out}");
}

#[test]
fn test_ask_stored_direction_and_site() {
    let g = load_json(&graph_json(
        &[
            node_json("m_py", "m.py", "m.py", "L1"),
            node_json("m_py_alpha", "alpha()", "m.py", "L1"),
            node_json("m_py_beta", "beta()", "m.py", "L5"),
        ],
        &[
            link_json(
                "m_py",
                "m_py_alpha",
                "contains",
                "EXTRACTED",
                "m.py",
                "L1",
                "",
            ),
            link_json(
                "m_py",
                "m_py_beta",
                "contains",
                "EXTRACTED",
                "m.py",
                "L5",
                "",
            ),
            link_json(
                "m_py_beta",
                "m_py_alpha",
                "calls",
                "INFERRED",
                "m.py",
                "L6",
                "",
            ),
        ],
    ));
    let want = "Traversal: BFS depth=2 | Start: ['beta()'] | 3 nodes found\n\nNODE beta() [src=m.py loc=L5 community=0]\nNODE m.py [src=m.py loc=L1 community=0]\nNODE alpha() [src=m.py loc=L1 community=0]\nEDGE m.py --contains [EXTRACTED]--> beta() at=m.py:L5\nEDGE beta() --calls [INFERRED]--> alpha() at=m.py:L6\nEDGE m.py --contains [EXTRACTED]--> alpha() at=m.py:L1";
    let got = ask(&g, "beta", false, 2, 2000, &[]);
    assert_eq!(got, want, "got:\n{got}\nwant:\n{want}");
}

#[test]
fn test_ask_parallel_relations() {
    let g = load_json(&graph_json(
        &[
            node_json("a_py", "a.py", "a.py", "L1"),
            node_json("a_py_alpha", "Alpha", "a.py", "L1"),
            node_json("a_py_make_alpha", "make_alpha()", "a.py", "L4"),
        ],
        &[
            link_json(
                "a_py",
                "a_py_alpha",
                "contains",
                "EXTRACTED",
                "a.py",
                "L1",
                "",
            ),
            link_json(
                "a_py",
                "a_py_make_alpha",
                "contains",
                "EXTRACTED",
                "a.py",
                "L4",
                "",
            ),
            link_json(
                "a_py_make_alpha",
                "a_py_alpha",
                "calls",
                "INFERRED",
                "a.py",
                "L5",
                "",
            ),
            link_json(
                "a_py_make_alpha",
                "a_py_alpha",
                "references",
                "EXTRACTED",
                "a.py",
                "L4",
                "",
            ),
        ],
    ));
    let want = "Traversal: BFS depth=2 | Start: ['make_alpha()'] | 3 nodes found\n\nNODE make_alpha() [src=a.py loc=L4 community=0]\nNODE Alpha [src=a.py loc=L1 community=0]\nNODE a.py [src=a.py loc=L1 community=0]\nEDGE a.py --contains [EXTRACTED]--> make_alpha() at=a.py:L4\nEDGE make_alpha() --calls [INFERRED]--> Alpha at=a.py:L5\nEDGE make_alpha() --references [EXTRACTED]--> Alpha at=a.py:L4\nEDGE a.py --contains [EXTRACTED]--> Alpha at=a.py:L1";
    let got = ask(&g, "make_alpha", false, 2, 2000, &[]);
    assert_eq!(got, want, "got:\n{got}\nwant:\n{want}");
    let got = ask(&g, "make_alpha", false, 2, 2000, &rels(&["calls"]));
    assert!(
        got.contains("2 nodes found")
            && got.ends_with("EDGE make_alpha() --calls [INFERRED]--> Alpha at=a.py:L5")
            && !got.contains("references"),
        "relation filter: {got}"
    );
}

#[test]
fn test_ask_mutual_context_self_loop() {
    let g = load_json(&graph_json(
        &[
            node_json("a", "alpha()", "m.py", "L1"),
            node_json("b", "bravo()", "m.py", "L1"),
        ],
        &[
            link_json(
                "a",
                "b",
                "calls",
                "EXTRACTED",
                "m.py",
                "L5",
                r#","context":"call""#,
            ),
            link_json("b", "a", "calls", "EXTRACTED", "m.py", "L9", ""),
            link_json("a", "b", "references", "EXTRACTED", "m.py", "L4", ""),
            link_json("a", "a", "calls", "EXTRACTED", "m.py", "L2", ""),
        ],
    ));
    let want = [
        "EDGE alpha() --calls [EXTRACTED context=call]--> bravo() at=m.py:L5",
        "EDGE bravo() --calls [EXTRACTED]--> alpha() at=m.py:L9",
        "EDGE alpha() --references [EXTRACTED]--> bravo() at=m.py:L4",
    ];
    let out = ask(&g, "alpha", false, 2, 2000, &[]);
    let got: Vec<&str> = out.split('\n').filter(|l| l.starts_with("EDGE ")).collect();
    assert_eq!(got, want, "got {got:?} want {want:?}");
}

#[test]
fn test_ask_hop_order() {
    let g = load_json(&graph_json(
        &[
            node_json("s", "zeta()", "m.py", "L1"),
            node_json("x", "xray()", "m.py", "L2"),
            node_json("h", "hub()", "m.py", "L3"),
            node_json("l1", "leaf1()", "m.py", "L4"),
            node_json("l2", "leaf2()", "m.py", "L5"),
            node_json("l3", "leaf3()", "m.py", "L6"),
        ],
        &[
            link_json("s", "x", "calls", "EXTRACTED", "m.py", "L1", ""),
            link_json("x", "h", "calls", "EXTRACTED", "m.py", "L2", ""),
            link_json("l1", "h", "calls", "EXTRACTED", "m.py", "L4", ""),
            link_json("l2", "h", "calls", "EXTRACTED", "m.py", "L5", ""),
            link_json("l3", "h", "calls", "EXTRACTED", "m.py", "L6", ""),
        ],
    ));
    let want = "Traversal: BFS depth=2 | Start: ['zeta()'] | 3 nodes found\n\nNODE zeta() [src=m.py loc=L1 community=0]\nNODE xray() [src=m.py loc=L2 community=0]\nNODE hub() [src=m.py loc=L3 community=0]\nEDGE zeta() --calls [EXTRACTED]--> xray() at=m.py:L1\nEDGE xray() --calls [EXTRACTED]--> hub() at=m.py:L2";
    let got = ask(&g, "zeta", false, 2, 2000, &[]);
    assert_eq!(got, want, "got:\n{got}\nwant:\n{want}");
}

#[test]
fn test_hub_threshold_counts_isolated_nodes() {
    let mut nodes = vec![
        node_json("seedling", "seedling", "m.py", "L1"),
        node_json("hubone", "hubone", "m.py", "L1"),
        node_json("hubtwo", "hubtwo", "m.py", "L1"),
        node_json("x1", "x1", "m.py", "L1"),
        node_json("x2", "x2", "m.py", "L1"),
    ];
    let mut links = vec![
        link_json("seedling", "hubtwo", "calls", "EXTRACTED", "", "", ""),
        link_json("hubone", "x1", "calls", "EXTRACTED", "", "", ""),
        link_json("hubone", "x2", "calls", "EXTRACTED", "", "", ""),
    ];
    for k in 0..52 {
        let id = format!("leaf{k}");
        nodes.push(node_json(&id, &id, "m.py", "L1"));
        links.push(link_json("hubone", &id, "calls", "EXTRACTED", "", "", ""));
        links.push(link_json("hubtwo", &id, "calls", "EXTRACTED", "", "", ""));
    }
    for k in 0..50 {
        let id = format!("iso{k}");
        nodes.push(node_json(&id, &id, "m.py", "L1"));
    }
    let g = load_json(&graph_json(&nodes, &links));
    let got = ask(&g, "seedling", false, 2, 2000, &[]);
    assert!(
        got.contains("| 2 nodes found"),
        "got header: {}",
        got.chars().take(120).collect::<String>()
    );
}

#[test]
fn test_hub_threshold_context_keeps_dangling_nodes() {
    let mut nodes = Vec::new();
    let mut links = Vec::new();
    let mut add = |id: &str| nodes.push(node_json(id, id, "m.py", "L1"));
    add("seedling");
    add("x");
    add("y");
    for k in 0..29 {
        add(&format!("lx{k}"));
    }
    for k in 0..40 {
        add(&format!("ly{k}"));
    }
    for k in 0..28 {
        add(&format!("pad{k}"));
    }
    let mut rel = |a: &str, b: &str, r: &str| {
        links.push(link_json(a, b, r, "EXTRACTED", "", "", ""));
    };
    rel("seedling", "x", "rela");
    rel("x", "seedling", "rela");
    for k in 0..29 {
        let id = format!("lx{k}");
        rel("x", &id, "rela");
        rel("x", &id, "rela");
    }
    for k in 0..40 {
        let id = format!("ly{k}");
        rel("y", &id, "rela");
        rel("y", &id, "rela");
    }
    rel("pad0", "ghost", "relb");
    let g = load_json(&graph_json(&nodes, &links));
    let got = ask(&g, "seedling", false, 2, 2000, &rels(&["rela"]));
    assert!(
        got.contains("| 2 nodes found"),
        "got header: {}",
        got.chars().take(120).collect::<String>()
    );
}

/// graphify-rs-0gc.51 (upstream #5080): the tail of `Class.method()` is what a query names, so
/// it outranks an unqualified-by-bonus twin with a shorter label.
#[test]
fn test_ask_qualified_tail_ranks_the_member() {
    let g = load_json(&graph_json(
        &[
            node_json("w", "WidgetFactoryImpl.sweep_state()", "src/w.py", "L1"),
            node_json("x", "x.y.z.w.v.sweep_state()", "src/x.py", "L1"),
        ],
        &[],
    ));
    let terms = query_terms("sweep state");
    let ranked = score_query(&g, &terms, None).ranked;
    assert_eq!(ranked[0].id, "w", "{ranked:?}");
}

/// graphify-rs-0gc.51: `get` and its forms are stopwords.
#[test]
fn test_query_terms_drop_get_forms() {
    assert_eq!(query_terms("getting got gets get authorize"), ["authorize"]);
}

/// graphify-rs-0gc.51: a node in a test file counts 0.3 unless the question names tests.
#[test]
fn test_ask_prefers_source_over_tests() {
    let g = load_json(&graph_json(
        &[
            node_json("a_test", "run_job()", "tests/test_job.py", "L1"),
            node_json("b_src", "run_job()", "src/job.py", "L1"),
        ],
        &[],
    ));
    let out = ask(&g, "run_job", false, 2, 2000, &[]);
    assert!(first_node_line(&out).contains("src/job.py"), "{out}");
    let out = ask(&g, "run_job tests", false, 2, 2000, &[]);
    assert!(first_node_line(&out).contains("tests/test_job.py"), "{out}");
}

/// graphify-rs-0gc.51: a doc-like node counts 0.3 unless the question names docs or
/// `--no-doc-demotion` is given.
#[test]
fn test_score_query_demotes_docs_with_an_opt_out() {
    let g = load_json(&graph_json(
        &[
            node_json("a_doc", "deploy()", "docs/deploy.md", "L1"),
            node_json("b_src", "deploy()", "src/main.py", "L1"),
        ],
        &[],
    ));
    let top = |q: (&str, bool)| {
        let terms = query_terms(q.0);
        score_query(&g, &terms, Some(q)).ranked[0].id.clone()
    };
    assert_eq!(top(("deploy", true)), "b_src");
    assert_eq!(top(("deploy", false)), "a_doc");
    assert_eq!(top(("deploy docs", true)), "a_doc");
}

/// graphify-rs-0gc.51: the answer lists the best-scoring file first, not the hop-and-degree order.
#[test]
fn test_ask_groups_the_answer_by_file() {
    let g = load_json(&graph_json(
        &[
            node_json("alpha", "alpha()", "b.py", "L1"),
            node_json("a_helper", "alpha_helper()", "a.py", "L1"),
            node_json("b_util", "alpha_util()", "b.py", "L9"),
        ],
        &[
            link_json("alpha", "a_helper", "calls", "EXTRACTED", "", "", ""),
            link_json("alpha", "b_util", "calls", "EXTRACTED", "", "", ""),
        ],
    ));
    let out = ask(&g, "alpha", false, 2, 2000, &[]);
    let (util, helper) = (out.find("alpha_util()"), out.find("alpha_helper()"));
    assert!(util < helper, "{out}");
}

/// Upstream `test_query_path_exclusions_apply_before_traversal`: a dropped node neither seeds
/// nor bridges, so `behind` (reachable only through `fixture`) leaves the answer too.
#[test]
fn test_ask_excluded_nodes_neither_seed_nor_bridge() {
    let g = load_json(&graph_json(
        &[
            node_json("entry", "entry", "src/entry.py", "L1"),
            node_json("fixture", "fixture", "pkg/tests/fixture.py", "L1"),
            node_json("behind", "behind", "src/behind.py", "L1"),
            node_json("tool", "tool", "tools/tool.py", "L1"),
        ],
        &[
            link_json("entry", "fixture", "calls", "EXTRACTED", "", "", ""),
            link_json("fixture", "behind", "calls", "EXTRACTED", "", "", ""),
            link_json("entry", "tool", "calls", "EXTRACTED", "", "", ""),
        ],
    ));
    let full = ask(&g, "entry", false, 3, 2000, &[]);
    assert!(
        full.contains("NODE behind") && full.contains("NODE tool"),
        "{full}"
    );
    let g = g.without_nodes(|n| {
        n.source_file.contains("/tests/") || n.source_file.starts_with("tools/")
    });
    let out = ask(&g, "entry", false, 3, 2000, &[]);
    assert!(out.contains("NODE entry"), "{out}");
    for gone in ["fixture", "behind", "tool"] {
        assert!(
            !out.contains(&format!("NODE {gone}")),
            "{gone} kept:\n{out}"
        );
    }
}

/// Upstream #445: an image's caption label must not outrank the code node the question names.
#[test]
fn test_ask_image_nodes_are_demoted() {
    let g = load_json(&graph_json(
        &[
            node_json("src", "validate_username()", "src/v.py", "L1"),
            r#"{"id":"img","label":"validate_username allows trailing newline golden render","file_type":"image","source_file":"gold/a.png","source_location":"L1","community":0}"#.to_string(),
        ],
        &[],
    ));
    let terms = query_terms("validate_username allows a trailing newline");
    let ranked = score_query(
        &g,
        &terms,
        Some(("validate_username allows a trailing newline", true)),
    )
    .ranked;
    assert_eq!(
        ranked[0].id,
        "src",
        "{:?}",
        ranked.iter().map(|s| (&s.id, s.score)).collect::<Vec<_>>()
    );
    let plain = score_query(
        &g,
        &terms,
        Some(("validate_username allows a trailing newline", false)),
    )
    .ranked;
    assert_eq!(plain[0].id, "img");
}

/// Upstream #5178, #5257: `--context` matches a relation by name, so heritage edges and a
/// `calls` edge a merge tagged `cross_repo` are reached, and an unrelated relation is not.
#[test]
fn test_ask_context_reaches_heritage_and_cross_repo_calls() {
    let g = load_json(&graph_json(
        &[
            node_json("a", "alpha()", "a.py", "L1"),
            node_json("b", "bravo()", "b.py", "L1"),
            node_json("c", "charlie()", "c.py", "L1"),
            node_json("d", "delta()", "d.py", "L1"),
        ],
        &[
            link_json("a", "b", "inherits", "EXTRACTED", "", "", ""),
            link_json(
                "a",
                "c",
                "calls",
                "EXTRACTED",
                "",
                "",
                r#","context":"cross_repo""#,
            ),
            link_json("a", "d", "references", "EXTRACTED", "", "", ""),
        ],
    ));
    let out = ask(&g, "alpha", false, 2, 2000, &rels(&["inherits", "calls"]));
    assert!(
        out.contains("bravo()") && out.contains("charlie()"),
        "{out}"
    );
    assert!(!out.contains("delta()"), "{out}");
}

/// #565: a heading spelled as the question does not hide the function `parse_config()`.
#[test]
fn test_ask_heading_does_not_hide_the_function() {
    let g = load_str(
        r#"{"nodes":[
        {"id":"doc","label":"Parse config","file_type":"document","source_file":"README.md","source_location":"L3","norm_label":"parse config"},
        {"id":"fn","label":"parse_config()","file_type":"code","source_file":"cfg.py","source_location":"L1","norm_label":"parse_config()"}
        ],"links":[]}"#,
    );
    let out = ask(&g, "parse config", false, 2, 2000, &[]);
    assert!(
        first_node_line(&out).starts_with("NODE parse_config()"),
        "{out}"
    );
}

/// #437: a NODE line names the community and lists the attributes, and neighbours are walked
/// in link order, as upstream.
#[test]
fn test_ask_node_line_and_link_order() {
    let g = load_str(&format!(
        r#"{{"nodes":[
        {{"id":"a","label":"alpha()","community":3,"community_name":"parser","attributes":{{"b":"{}","a":"x"}}}},
        {{"id":"b","label":"bravo()"}},
        {{"id":"z","label":"zulu()","community":4}}
        ],"links":[{{"source":"a","target":"z","relation":"calls"}},{{"source":"a","target":"b","relation":"calls"}}]}}"#,
        "y".repeat(70)
    ));
    let out = ask(&g, "alpha", false, 1, 2000, &[]);
    let line = format!(
        r#"NODE alpha() [src= loc= community=parser attrs={{a="x", b="{}...}}]"#,
        "y".repeat(56)
    );
    assert_eq!(first_node_line(&out), line, "{out}");
    assert!(out.contains("NODE zulu() [src= loc= community=4]"), "{out}");
    let edges: Vec<&str> = out.lines().filter(|l| l.starts_with("EDGE ")).collect();
    assert!(
        edges[0].ends_with("zulu()") && edges[1].ends_with("bravo()"),
        "{out}"
    );
}

#[test]
fn test_ask_prints_no_node_kind() {
    let mut g = load_ask();
    for n in &mut g.nodes {
        n.attributes
            .insert(crate::model::NODE_KIND.to_string(), "heading".to_string());
    }
    let out = ask(&g, "authValidate", false, 2, 2000, &[]);
    assert!(
        out.contains("authValidate") && !out.contains("node_kind"),
        "{out}"
    );
}

/// Upstream `tests/test_query_compound_seeds.py` (#6185): two adjacent words name the identifier
/// that fuses them, and a repeated word makes no pair that was not typed.
#[test]
fn test_ask_adjacent_words_name_a_compound_identifier() {
    let g = load_json(&graph_json(
        &[
            node_json("sr", "SelectionReport", "core/SelectionReport.kt", "L69"),
            node_json("sel", "Selection", "api/Filter.kt", "L28"),
            node_json("rep", "Report", "core/SourceInventory.kt", "L31"),
            node_json("mig", "Migration", "app/Migration.kt", "L3"),
        ],
        &[],
    ));
    let ranked = |g: &Graph, q: &str| score_query(g, &query_terms(q), Some((q, true))).ranked;
    let out = ranked(&g, "how does migration build the selection report");
    assert_eq!(out[0].id, "sr", "{out:?}");

    let g = load_json(&graph_json(
        &[
            node_json("ls", "LookupStore", "core/LookupStore.kt", "L1"),
            node_json("cache", "Cache", "core/Cache.kt", "L1"),
        ],
        &[],
    ));
    assert_eq!(ranked(&g, "lookup store")[0].id, "ls");
    assert_eq!(ranked(&g, "cache lookup cache store")[0].id, "cache");
}

/// #909: accented, Korean, voiced-kana, snake_case and unspaced Chinese questions find nodes.
#[test]
fn test_ask_folds_and_splits_the_question() {
    // norm_label as graph.json writes it: NFKD without marks
    let node = |id: &str, label: &str, norm: &str| {
        format!(
            r#"{{"id":"{id}","label":"{label}","norm_label":"{norm}","source_file":"k.md","source_location":"L1"}}"#
        )
    };
    let g = load_json(&graph_json(
        &[
            node("cafe", "Café Setup", "cafe setup"),
            node(
                "ko",
                "사용자 인증",
                "\u{1109}\u{1161}\u{110b}\u{116d}\u{11bc}\u{110c}\u{1161} \u{110b}\u{1175}\u{11ab}\u{110c}\u{1173}\u{11bc}",
            ),
            node("ja", "データ", "テ\u{30fc}タ"),
            node("cfg", "parseConfig()", "parseconfig()"),
            node("zh", "支付流程", "支付流程"),
        ],
        &[],
    ));
    for (q, label) in [
        ("café", "Café Setup"),
        ("사용자", "사용자 인증"),
        ("データ", "データ"),
        ("parse_config", "parseConfig()"),
        ("支付怎么处理", "支付流程"),
    ] {
        let out = ask(&g, q, false, 1, 2000, &[]);
        assert!(out.contains(&format!("NODE {label}")), "{q}: {out}");
    }
}

/// #909: context names and aliases filter, call words infer the filter, and it is dropped when
/// the seeds would keep no edge.
#[test]
fn test_ask_context_filters() {
    let ctx = |c: &str| format!(r#","context":"{c}""#);
    let g = load_json(&graph_json(
        &[
            node_json("h", "helper()", "a.py", "L1"),
            node_json("m", "main()", "b.py", "L1"),
            node_json("f", "b.py", "b.py", "L1"),
            node_json("x", "lonely()", "c.py", "L1"),
        ],
        &[
            link_json("m", "h", "calls", "EXTRACTED", "b.py", "L2", &ctx("call")),
            link_json(
                "f",
                "h",
                "imports",
                "EXTRACTED",
                "b.py",
                "L1",
                &ctx("import"),
            ),
            link_json("f", "x", "contains", "EXTRACTED", "c.py", "L1", ""),
        ],
    ));
    let run = |q: &str, r: &[&str]| ask(&g, q, false, 1, 2000, &rels(r));
    for (q, r, header) in [
        (
            "helper",
            &["call"][..],
            "Context: call (explicit) | 2 nodes",
        ),
        (
            "helper",
            &["imports"],
            "Context: import (explicit) | 2 nodes",
        ),
        (
            "who calls helper",
            &[],
            "Context: call (heuristic) | 2 nodes",
        ),
    ] {
        let out = run(q, r);
        assert!(out.contains(header), "{q} {r:?}: {out}");
    }
    assert!(run("helper", &["call"]).contains("[EXTRACTED context=call]--> helper()"));
    let none = run("helper", &["field"]);
    assert!(
        none.contains("Context: field (explicit, matched 0 edges)"),
        "{none}"
    );
    let fallback = run("who calls lonely", &[]);
    assert!(
        !fallback.contains("Context:") && fallback.contains("--contains"),
        "{fallback}"
    );
}

/// #909: a `_` word that is a node id, a directory or a value's name stays whole, a relation
/// word seeds nothing beside other words, and a filter only values pass reads them.
#[test]
fn test_ask_underscore_words_and_relation_words() {
    let g = load_json(&graph_json(
        &[
            node_json("src_a_run", "A.run()", "src/a.py", "L2"),
            node_json("run_a", "run_a()", "src/b.py", "L1"),
            node_json("core", "core()", "src/b.py", "L5"),
            node_json("pay", "charge()", "billing_core/pay.py", "L1"),
            node_json("rec", "Record", "model.py", "L1"),
            node_json("total", "calls_total()", "util.py", "L1"),
            node_json("conf", "Conf", "conf.py", "L1"),
            node_json("head", "Max Size", "g.md", "L1"),
            r#"{"id":"max","label":"MAX_SIZE","source_file":"conf.py","attributes":{"py_value":"var"}}"#
                .to_string(),
        ],
        &[link_json(
            "conf", "max", "defines", "EXTRACTED", "conf.py", "L2", "",
        )],
    ));
    let run = |q: &str, r: &[&str]| ask(&g, q, false, 1, 2000, &rels(r));
    for (q, start) in [
        ("src_a_run", "Start: ['A.run()']"),
        ("billing_core", "Start: ['charge()']"),
        ("who calls Record", "Start: ['Record']"),
        ("MAX_SIZE", "Start: ['MAX_SIZE']"),
    ] {
        let out = run(q, &[]);
        assert!(out.contains(start), "{q}: {out}");
    }
    let out = run("Conf", &["defines"]);
    assert!(
        out.contains("Context: defines (explicit) | 2 nodes"),
        "{out}"
    );
}

#[test]
fn test_query_terms_drop_short_ascii_pieces_of_a_mixed_token() {
    let got = query_terms("读取config文件");
    assert!(got.contains(&"读取".to_string()), "{got:?}");
    assert!(!got.iter().any(|t| t == "co" || t == "fi"), "{got:?}");
}

#[test]
fn test_ask_seeds_named_classes_beside_the_fused_identifier() {
    let nodes = [
        node_json("f", "UserService", "facade.py", "L1"),
        node_json("u", "User", "user.py", "L1"),
        node_json("s", "Service", "service.py", "L1"),
    ];
    let g = load_str(&graph_json(&nodes, &[]));
    let out = ask(&g, "how do User and Service relate", false, 2, 2000, &[]);
    let start = out.lines().find(|l| l.contains("Start:")).unwrap_or("");
    assert!(
        start.contains("'User',") && start.contains("'Service'"),
        "want both named classes seeded: {out}"
    );
}

/// D-972: a schema is no step of a path between its objects, and takes no seed from an object
/// that the question names with it.
#[test]
fn test_schema_is_no_step_and_no_seed_of_a_qualified_name() {
    let nodes = [
        node_json("sql:schema:dbo", "dbo", "s.sql", "L1"),
        node_json("t", "dbo.t", "t.sql", "L1"),
        node_json("v", "dbo.v", "v.sql", "L1"),
        node_json("w", "dbo.w", "w.sql", "L1"),
    ];
    let link = |from, to, relation| link_json(from, to, relation, "EXTRACTED", "s.sql", "L1", "");
    let links = [
        link("w", "v", "reads_from"),
        link("v", "t", "reads_from"),
        link("sql:schema:dbo", "t", "contains"),
        link("sql:schema:dbo", "v", "contains"),
        link("sql:schema:dbo", "w", "contains"),
    ];
    let g = load_str(&graph_json(&nodes, &links));
    let route = |from: &str, to: &str| -> Vec<String> {
        let r = path_edges(&g, from, to, 0, false).unwrap_or_default();
        r.nodes.into_iter().map(|n| n.label).collect()
    };
    assert_eq!(route("dbo.w", "dbo.t"), ["dbo.w", "dbo.v", "dbo.t"]);
    assert_eq!(route("dbo.t", "dbo.w"), [""; 0]);
    assert_eq!(route("dbo", "dbo.t"), ["dbo", "dbo.t"]);

    let start = |q: &str| {
        let out = ask(&g, q, false, 2, 2000, &[]);
        out.lines().next().unwrap_or("").to_string()
    };
    assert!(!start("what reads dbo.t").contains("'dbo'"));
    assert!(start("tables of the dbo schema").contains("'dbo'"));
}
