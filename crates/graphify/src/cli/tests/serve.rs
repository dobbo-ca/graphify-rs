//! Port of `serve_test.go` (34 tests), plus the serve tests moved from cli-core:
//! `explain_error_test.go` (2) and `TestToolGraphStatsReportsUnclassified` of
//! `unclassified_test.go`. Go's `map[string]any` arguments are [`Args`] built with `args`.
//! `TestCmdServeLoadError` is gone: a server starts without a graph (D-310), which
//! `test_launch_graph_is_read_again` covers.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use gostd::json::{RawMessage, Value, marshal, unmarshal};
use gostd::strings::trim_space;

use super::{
    Args, MAX_CONTEXTS, MCP_PROTOCOL_VERSION, McpServer, RpcRequest, RpcResponse, clamp_args,
    commit_line, explain_error, max_contexts, tool_defs,
};
use crate::query;
use crate::testutil::TempDir;

/// Go `serveGraph`: three connected functions across two communities.
const SERVE_GRAPH: &str = r#"{
  "directed": true, "multigraph": false, "graph": {},
  "nodes": [
    {"id":"auth_validate","label":"authValidate()","file_type":"code","source_file":"auth.go","source_location":"L10","community":0,"norm_label":"authvalidate()"},
    {"id":"auth_check","label":"checkToken()","file_type":"code","source_file":"auth.go","source_location":"L20","community":0,"norm_label":"checktoken()"},
    {"id":"util_log","label":"log()","file_type":"code","source_file":"util.go","source_location":"L1","community":1,"norm_label":"log()"}
  ],
  "links": [
    {"source":"auth_validate","target":"auth_check","relation":"calls","confidence":"INFERRED"},
    {"source":"auth_check","target":"util_log","relation":"calls","confidence":"EXTRACTED"}
  ]
}"#;

/// Go `surpriseGraph`: every entity has degree >= 2, so analyze's method-stub filter keeps the
/// cross-file edge.
const SURPRISE_GRAPH: &str = r#"{
  "directed": true, "multigraph": false, "graph": {},
  "nodes": [
    {"id":"auth_validate","label":"authValidate()","file_type":"code","source_file":"auth.go","source_location":"L10","community":0,"norm_label":"authvalidate()"},
    {"id":"auth_check","label":"checkToken()","file_type":"code","source_file":"auth.go","source_location":"L20","community":0,"norm_label":"checktoken()"},
    {"id":"util_log","label":"log()","file_type":"code","source_file":"util.go","source_location":"L1","community":1,"norm_label":"log()"},
    {"id":"util_fmt","label":"fmtMsg()","file_type":"code","source_file":"util.go","source_location":"L9","community":1,"norm_label":"fmtmsg()"}
  ],
  "links": [
    {"source":"auth_validate","target":"auth_check","relation":"calls","confidence":"INFERRED"},
    {"source":"auth_validate","target":"util_fmt","relation":"calls","confidence":"EXTRACTED"},
    {"source":"auth_check","target":"util_log","relation":"calls","confidence":"EXTRACTED"},
    {"source":"util_log","target":"util_fmt","relation":"calls","confidence":"EXTRACTED"}
  ]
}"#;

fn s(v: &str) -> Value {
    Value::String(v.to_string())
}

fn n(v: f64) -> Value {
    Value::Number(v)
}

/// Go `map[string]any{...}` of tool arguments.
fn args(kv: &[(&str, Value)]) -> Args {
    kv.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

/// A server over `doc` written to a fresh graph.json (Go `newServer`, `newSurpriseServer`).
fn server_of(doc: &str) -> McpServer {
    let dir = TempDir::new();
    let p = dir.write("graph.json", doc.as_bytes());
    McpServer::new(query::load(&p).unwrap_or_else(|e| panic!("load: {e}")))
}

fn new_server() -> McpServer {
    server_of(SERVE_GRAPH)
}

fn object(v: &Value) -> &BTreeMap<String, Value> {
    match v {
        Value::Object(m) => m,
        other => panic!("not an object: {other:?}"),
    }
}

#[test]
fn test_tool_query_graph() {
    let srv = new_server();
    let out = srv.tool_query_graph(&args(&[("question", s("authValidate"))]));
    assert!(
        out.contains("Traversal: BFS depth=3"),
        "missing BFS header: {out:?}"
    );
    assert!(
        out.contains("NODE authValidate()"),
        "seed node missing:\n{out}"
    );
}

#[test]
fn test_tool_query_graph_dfs_and_depth_cap() {
    let srv = new_server();
    // depth above 6 is clamped to 6; mode dfs flips the traversal.
    let out = srv.tool_query_graph(&args(&[
        ("question", s("authValidate")),
        ("mode", s("dfs")),
        ("depth", n(99.0)),
    ]));
    assert!(
        out.contains("Traversal: DFS depth=6"),
        "expected DFS depth clamped to 6:\n{out}"
    );
}

#[test]
fn test_tool_query_graph_seeds() {
    let srv = new_server();
    let q = |seeds: Value| {
        srv.tool_query_graph(&args(&[("question", s("authValidate")), ("seeds", seeds)]))
    };
    let out = q(Value::Array(vec![s("log()")]));
    assert!(out.contains("Start: ['log()']"), "{out}");
    assert_eq!(q(s("log()")), out);
    assert!(q(s("nothing")).starts_with("No unique node match for seeds: nothing"));
    assert!(q(n(1.0)).starts_with("error: seeds must be"));
}

#[test]
fn test_tool_query_graph_missing_question() {
    let out = new_server().tool_query_graph(&args(&[]));
    assert!(
        out.contains("question is required"),
        "got {out:?}, want required-question error"
    );
}

#[test]
fn test_tool_get_node() {
    let out = new_server().tool_get_node(&args(&[("label", s("authValidate"))]));
    for want in [
        "Node: authValidate()",
        "ID: auth_validate",
        "auth.go",
        "Community: 0",
        "Degree: 1",
    ] {
        assert!(
            out.contains(want),
            "get_node output missing {want:?}:\n{out}"
        );
    }
}

/// Upstream 0.9.126 `test_node_arg_accepts_label_node_id_and_id_aliases` and `_safe_int_arg`
/// (D-155): a bool or non-numeric integer argument is `error: <key> must be an integer`.
#[test]
fn test_tool_arguments_are_robust() {
    let srv = new_server();
    for key in ["node_id", "id"] {
        let out = srv.tool_get_node(&args(&[(key, s("authValidate"))]));
        assert!(out.contains("ID: auth_validate"), "{key}:\n{out}");
    }
    let out = srv.tool_get_node(&args(&[("label", s("")), ("node_id", s("authValidate"))]));
    assert!(out.contains("ID: auth_validate"), "empty label:\n{out}");
    let q =
        |k: &str, v: Value| srv.tool_query_graph(&args(&[("question", s("authValidate")), (k, v)]));
    assert_eq!(
        q("depth", Value::Bool(true)),
        "error: depth must be an integer"
    );
    assert_eq!(
        q("token_budget", s("bad")),
        "error: token_budget must be an integer"
    );
    assert!(q("depth", s("2")).contains("Traversal: BFS depth=2"));
    let out = srv.tool_god_nodes(&args(&[("top_n", Value::Bool(true))]));
    assert_eq!(out, "error: top_n must be an integer");
}

// #910: an argument of the wrong type is an error, not the default.
#[test]
fn test_badly_typed_arguments() {
    let srv = new_server();
    let community = |v: &[(&str, Value)]| srv.tool_get_community(&args(v));
    assert!(community(&[("community_id", s("0"))]).starts_with("Community 0 "));
    let not_int = "error: community_id must be an integer";
    assert_eq!(community(&[]), not_int);
    let budget = [
        ("community_id", n(0.0)),
        ("token_budget", Value::Bool(true)),
    ];
    assert_eq!(community(&budget), "error: token_budget must be an integer");
    let neighbors = |v: Value| {
        srv.tool_get_neighbors(&args(&[("label", s("checkToken")), ("token_budget", v)]))
    };
    assert!(neighbors(s("1")).starts_with("Truncated: "));
    assert!(neighbors(n(0.0)).starts_with("Truncated: "));
    // A huge number is no cap, not 1.
    for huge in [n(9_223_372_036_854_775_807.0), n(1e30)] {
        assert!(!neighbors(huge.clone()).starts_with("Truncated: "));
        let out = srv.tool_shortest_path(&args(&[
            ("source", s("authValidate")),
            ("target", s("log")),
            ("max_hops", huge),
        ]));
        assert!(out.starts_with("Shortest path ("), "{out}");
    }
    for hops in [s("1"), n(0.0)] {
        let out = srv.tool_shortest_path(&args(&[
            ("source", s("authValidate")),
            ("target", s("log")),
            ("max_hops", hops),
        ]));
        assert!(out.contains("max_hops=1"), "{out}");
    }
    assert_eq!(
        srv.tool_affected(&args(&[("target", s("log()")), ("relations", n(5.0))])),
        "error: relations must be a list of strings"
    );
    assert_eq!(
        srv.tool_surprising(&args(&[("top_n", Value::Bool(true))])),
        "error: top_n must be an integer"
    );
}

#[test]
fn test_serve_ping() {
    let resps = drive(
        &mut new_server(),
        &[
            r#"{"jsonrpc":"2.0","method":"ping"}"#, // notification: no reply
            r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
        ],
    );
    assert_eq!(resps.len(), 1, "{resps:?}");
    assert!(resps[0].error.is_none(), "{:?}", resps[0].error);
    assert!(object(&resps[0].result).is_empty());
}

// #910: an attribute, `community` or `source_location` that is no string still loads, and
// `get_node` ends with the attributes.
#[test]
fn test_get_node_attributes() {
    let srv = server_of(
        r#"{"nodes":[{"id":"a","label":"Alpha","source_location":7,"community":"1",
  "attributes":{"params":["x"],"line_count":3,"gone":null,"doc":"é\n","definition_file":"a.c","definition_location":"L2","raw":[ "x<y&z>", 12345678901234567890 ]}},
  {"id":"b","label":"Beta"}],
  "links":[{"source":"a","target":"b","relation":"calls","source_location":12}]}"#,
    );
    let out = srv.tool_get_node(&args(&[("label", s("Alpha"))]));
    assert!(out.contains("  Source:  7\n"), "{out}");
    assert!(out.contains("  Community: 1\n"), "{out}");
    assert!(
        out.ends_with(
            "\n  Attributes: {\"doc\": \"\\u00e9\\n\", \"line_count\": \"3\", \"params\": \"[\\\"x\\\"]\", \"raw\": \"[\\\"x<y&z>\\\",12345678901234567890]\"}"
        ),
        "{out}"
    );
}

// The questions resource skips a variable or field, as GRAPH_REPORT.md does.
#[test]
fn test_questions_skip_values() {
    let srv = server_of(
        r#"{"nodes":[{"id":"a","label":"alpha","source_file":"a.py","community":0},
  {"id":"v","label":"MAX_SIZE","source_file":"a.py","community":0,"attributes":{"py_value":"var"}}],
  "links":[{"source":"a","target":"v","relation":"contains","confidence":"EXTRACTED"}]}"#,
    );
    let out = srv.questions_text();
    assert!(out.contains("`alpha`"), "{out}");
    assert!(!out.contains("MAX_SIZE"), "{out}");
}

// #910: `export` and `cluster-only` also read a graph.json whose attribute is no string.
#[test]
fn test_export_reads_number_attribute() {
    let doc = br#"{"nodes":[{"id":"a","label":"A","attributes":{"count":2}}],"links":[]}"#;
    let stored = crate::cli::main::StoredGraph::read(doc).expect("cluster-only decoder");
    assert_eq!(stored.nodes[0].attributes.get("count"), Some("2"));
    let dir = TempDir::new();
    dir.write("graph.json", doc);
    crate::export::dot_from_json(
        Path::new(&dir.join("graph.json")),
        Path::new(&dir.join("g.dot")),
    )
    .expect("export dot");
}

// #910: the six `graphify://` resources.
#[test]
fn test_serve_resources() {
    let dir = TempDir::new();
    dir.write("graph.json", SURPRISE_GRAPH.as_bytes());
    dir.write("GRAPH_REPORT.md", b"# Report");
    let mut srv = McpServer::open(Path::new(&dir.join("graph.json")));
    let read = |srv: &mut McpServer, uri: &str| {
        let line = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"resources/read","params":{{"uri":"{uri}"}}}}"#
        );
        drive(srv, &[&line]).remove(0)
    };
    let list = drive(
        &mut srv,
        &[r#"{"jsonrpc":"2.0","id":1,"method":"resources/list"}"#],
    );
    let Some(Value::Array(resources)) = object(&list[0].result).get("resources") else {
        panic!("no resources: {list:?}");
    };
    assert_eq!(resources.len(), 6);
    for (uri, want) in [
        ("report", "# Report"),
        ("stats", "Nodes: 4"),
        ("god-nodes", "God nodes (most connected):"),
        ("surprises", "Surprising cross-community connections:"),
        ("audit", "Total edges: 4\\nEXTRACTED: 3 (75%)"),
        ("questions", "Suggested questions:"),
    ] {
        let got = format!("{:?}", read(&mut srv, &format!("graphify://{uri}")).result);
        assert!(got.contains(want), "{uri}: {got}");
    }
    assert!(read(&mut srv, "graphify://nope").error.is_some());
}

#[test]
fn test_tool_get_node_not_found() {
    let out = new_server().tool_get_node(&args(&[("label", s("nope"))]));
    assert!(
        out.contains("No node matching"),
        "got {out:?}, want not-found message"
    );
}

#[test]
fn test_tool_get_neighbors() {
    let out = new_server().tool_get_neighbors(&args(&[("label", s("checkToken"))]));
    // checkToken is called by authValidate (incoming) and calls log (outgoing).
    assert!(
        out.contains("<-- authValidate() [calls]"),
        "missing incoming neighbor:\n{out}"
    );
    assert!(
        out.contains("--> log() [calls]"),
        "missing outgoing neighbor:\n{out}"
    );
}

#[test]
fn test_tool_get_neighbors_relation_filter() {
    let out = new_server().tool_get_neighbors(&args(&[
        ("label", s("checkToken")),
        ("relation_filter", s("imports")),
    ]));
    // No neighbor has an "imports" relation, so only the header line remains.
    assert!(
        !out.contains("-->") && !out.contains("<--"),
        "relation_filter should have excluded all neighbors:\n{out}"
    );
}

#[test]
fn test_tool_get_community() {
    let out = new_server().tool_get_community(&args(&[("community_id", n(0.0))]));
    assert!(
        out.contains("Community 0 (2 nodes):"),
        "wrong community header:\n{out}"
    );
    assert!(
        out.contains("authValidate() [auth.go]"),
        "missing community member:\n{out}"
    );
}

/// #353: `community_name` heads get_community and names get_node's community; the
/// `Community N` placeholder is not repeated.
#[test]
fn test_tool_community_names() {
    let srv = server_of(
        &SERVE_GRAPH
            .replace(
                r#""community":0,"#,
                r#""community":0,"community_name":"auth.go","#,
            )
            .replace(
                r#""community":1,"#,
                r#""community":1,"community_name":"Community 1","#,
            ),
    );
    let c = |id| srv.tool_get_community(&args(&[("community_id", n(id))]));
    assert!(
        c(0.0).contains("Community 0 — auth.go (2 nodes):"),
        "{}",
        c(0.0)
    );
    assert!(c(1.0).contains("Community 1 (1 nodes):"), "{}", c(1.0));
    let out = srv.tool_get_node(&args(&[("label", s("authValidate"))]));
    assert!(out.contains("  Community: auth.go\n"), "{out}");
}

#[test]
fn test_tool_get_community_not_found() {
    let out = new_server().tool_get_community(&args(&[("community_id", n(99.0))]));
    assert!(
        out.contains("not found"),
        "got {out:?}, want not-found message"
    );
}

#[test]
fn test_tool_god_nodes() {
    let out = new_server().tool_god_nodes(&args(&[("top_n", n(5.0))]));
    assert!(
        out.starts_with("God nodes (most connected):"),
        "wrong header:\n{out}"
    );
    // checkToken has degree 2 (the highest) and must rank first.
    assert!(
        out.contains("1. checkToken() - 2 edges"),
        "expected checkToken ranked first:\n{out}"
    );
}

#[test]
fn test_tool_graph_stats() {
    let out = new_server().tool_graph_stats(&Args::new());
    for want in [
        "Nodes: 3",
        "Edges: 2",
        "Communities: 2",
        "INFERRED: 50%",
        "EXTRACTED: 50%",
    ] {
        assert!(out.contains(want), "graph_stats missing {want:?}:\n{out}");
    }
}

#[test]
fn test_tool_shortest_path() {
    let out = new_server().tool_shortest_path(&args(&[
        ("source", s("authValidate")),
        ("target", s("log")),
    ]));
    assert!(
        out.contains("Shortest path (2 hops):"),
        "wrong hop count:\n{out}"
    );
    // Each hop carries its relation and confidence, oriented with the edge.
    assert!(
        out.contains(
            "authValidate() --calls [INFERRED]--> checkToken() --calls [EXTRACTED]--> log()"
        ),
        "missing per-hop relation/confidence annotation:\n{out}"
    );
}

#[test]
fn test_tool_shortest_path_no_node() {
    let out =
        new_server().tool_shortest_path(&args(&[("source", s("nope")), ("target", s("log"))]));
    assert!(
        out.contains("Error:"),
        "got {out:?}, want error for unknown source"
    );
}

#[test]
fn test_tool_shortest_path_same_node() {
    // Both queries resolve to auth_validate: advise instead of a zero-hop path.
    let out = new_server().tool_shortest_path(&args(&[
        ("source", s("authValidate")),
        ("target", s("authValidate")),
    ]));
    assert!(
        !out.contains("Shortest path"),
        "same-node input must not render a path:\n{out}"
    );
    assert!(
        out.contains("both resolved to the same node") && out.contains("auth_validate"),
        "missing same-node advisory:\n{out}"
    );
}

#[test]
fn test_tool_shortest_path_max_hops() {
    // The path is 2 hops; max_hops=1 must reject it.
    let out = new_server().tool_shortest_path(&args(&[
        ("source", s("authValidate")),
        ("target", s("log")),
        ("max_hops", n(1.0)),
    ]));
    assert!(
        out.contains("path exceeds max_hops=1 (2 hops found)"),
        "missing max_hops rejection:\n{out}"
    );
}

/// Go `drive`: runs the server over newline-delimited request lines and decodes the responses
/// (notifications produce no response line).
fn drive(srv: &mut McpServer, lines: &[&str]) -> Vec<RpcResponse> {
    let input = lines.join("\n") + "\n";
    let mut out = Vec::<u8>::new();
    if let Err(e) = srv.run(input.as_bytes(), &mut out) {
        panic!("run: {e}");
    }
    let out = String::from_utf8(out).expect("UTF-8 responses");
    trim_space(&out)
        .split('\n')
        .filter(|l| !l.is_empty())
        .map(|l| {
            unmarshal::<RpcResponse>(l.as_bytes())
                .unwrap_or_else(|e| panic!("decode response {l:?}: {e}"))
        })
        .collect()
}

#[test]
fn test_serve_protocol_handshake() {
    let mut srv = new_server();
    let resps = drive(
        &mut srv,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, // notification: no reply
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            "", // blank line is skipped
        ],
    );
    assert_eq!(
        resps.len(),
        2,
        "want 2 responses (notification must be silent): {resps:?}"
    );
    let init = object(&resps[0].result);
    assert_eq!(
        init.get("protocolVersion"),
        Some(&s(MCP_PROTOCOL_VERSION)),
        "initialize result wrong: {:?}",
        resps[0].result
    );
    let list = object(&resps[1].result);
    match list.get("tools") {
        Some(Value::Array(tools)) => assert_eq!(tools.len(), 13, "expected 13 tools advertised"),
        other => panic!("expected 13 tools advertised, got {other:?}"),
    }
}

#[test]
fn test_serve_tools_call() {
    let mut srv = new_server();
    let resps = drive(
        &mut srv,
        &[
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"graph_stats","arguments":{}}}"#,
        ],
    );
    assert_eq!(resps.len(), 1, "want 1 response");
    let content = match object(&resps[0].result).get("content") {
        Some(Value::Array(c)) => c,
        other => panic!("content not an array: {other:?}"),
    };
    let text = match object(&content[0]).get("text") {
        Some(Value::String(t)) => t,
        other => panic!("text not a string: {other:?}"),
    };
    assert!(
        text.contains("Nodes: 3"),
        "tools/call did not return graph_stats text:\n{text}"
    );
}

#[test]
fn test_serve_errors() {
    let mut srv = new_server();
    let resps = drive(
        &mut srv,
        &[
            "not json",
            r#"{"jsonrpc":"2.0","id":4,"method":"no/such/method"}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"bogus","arguments":{}}}"#,
        ],
    );
    assert_eq!(resps.len(), 3, "want 3 error responses: {resps:?}");
    assert!(
        resps[0].error.as_ref().is_some_and(|e| e.code == -32700),
        "parse error not reported: {:?}",
        resps[0].error
    );
    assert!(
        resps[1].error.as_ref().is_some_and(|e| e.code == -32601),
        "method-not-found not reported: {:?}",
        resps[1].error
    );
    assert!(
        resps[2]
            .error
            .as_ref()
            .is_some_and(|e| e.message.contains("unknown tool")),
        "unknown-tool not reported: {:?}",
        resps[2].error
    );
}

#[test]
fn test_serve_tool_call_bad_arguments() {
    let mut srv = new_server();
    let resps = drive(
        &mut srv,
        &[
            // params is not an object: invalid params.
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":[1,2]}"#,
            // arguments is a string, not an object: invalid arguments.
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"graph_stats","arguments":"oops"}}"#,
        ],
    );
    assert_eq!(resps.len(), 2, "want 2 responses");
    for (i, r) in resps.iter().enumerate() {
        assert!(
            r.error.as_ref().is_some_and(|e| e.code == -32602),
            "response {i}: want -32602 invalid-params, got {:?}",
            r.error
        );
    }
}

/// The text of each `graph_stats` answer; `arguments` is one call's JSON object.
fn stats(srv: &mut McpServer, arguments: &str) -> String {
    let call = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"graph_stats","arguments":{arguments}}}}}"#
    );
    format!("{:?}", drive(srv, &[&call])[0].result)
}

// #910: a server starts with no graph (Go and `TestCmdServeLoadError` fail), reads it once it is
// built, reads it again when it changes, and answers an error while it is corrupt or gone.
#[test]
fn test_launch_graph_is_read_again() {
    let dir = TempDir::new();
    let path = dir.join("graph.json");
    let mut srv = McpServer::open(Path::new(&path));
    assert!(stats(&mut srv, "{}").contains("no graph at"));
    dir.write("graph.json", SERVE_GRAPH.as_bytes());
    assert!(stats(&mut srv, "{}").contains("Nodes: 3"));
    dir.write("graph.json", SURPRISE_GRAPH.as_bytes());
    assert!(stats(&mut srv, "{}").contains("Nodes: 4"));
    dir.write("graph.json", b"{");
    assert!(stats(&mut srv, "{}").contains("Error: parsing"));
    std::fs::remove_file(&path).unwrap();
    assert!(stats(&mut srv, "{}").contains("no graph at"));
}

#[test]
fn test_project_graph_is_read_again() {
    let mut srv = new_server();
    let project = TempDir::new();
    let p = project.path().to_str().expect("UTF-8 temp path");
    let arguments = format!(r#"{{"project_path":"{p}"}}"#);
    project.write("graphify-out/graph.json", SERVE_GRAPH.as_bytes());
    assert!(stats(&mut srv, &arguments).contains("Nodes: 3"));
    project.write("graphify-out/graph.json", SURPRISE_GRAPH.as_bytes());
    assert!(stats(&mut srv, &arguments).contains("Nodes: 4"));
}

#[test]
fn test_project_graph_honours_relative_graphify_out() {
    let graph = |out: &str| super::project_graph(Path::new("/p"), Some(out.as_ref()));
    assert_eq!(graph("gout"), Path::new("/p/gout/graph.json"));
    assert_eq!(graph("/abs/out"), Path::new("/p/graphify-out/graph.json"));
    assert_eq!(graph(""), Path::new("/p/graphify-out/graph.json"));
}

/// Go `bigServer`: a hub node with `n` neighbours, all in community 0.
fn big_server(count: usize) -> McpServer {
    let mut nodes = vec![
        r#"{"id":"hub","label":"hub()","file_type":"code","source_file":"hub.go","source_location":"L1","community":0,"norm_label":"hub()"}"#.to_string(),
    ];
    let mut links = Vec::new();
    for i in 0..count {
        nodes.push(format!(
            r#"{{"id":"n{i}","label":"neighbor{i}()","file_type":"code","source_file":"n.go","source_location":"L1","community":0,"norm_label":"neighbor{i}()"}}"#
        ));
        links.push(format!(
            r#"{{"source":"hub","target":"n{i}","relation":"calls","confidence":"EXTRACTED"}}"#
        ));
    }
    server_of(&format!(
        r#"{{"directed":true,"multigraph":false,"graph":{{}},"nodes":[{}],"links":[{}]}}"#,
        nodes.join(","),
        links.join(",")
    ))
}

#[test]
fn test_tool_get_neighbors_token_budget() {
    let out = big_server(500)
        .tool_get_neighbors(&args(&[("label", s("hub")), ("token_budget", n(200.0))]));
    let first = out.split('\n').next().unwrap_or_default();
    assert!(
        first.starts_with("Truncated: ") && first.contains(" of 500 shown"),
        "want truncation notice on first line, got {first:?}"
    );
    assert!(
        out.len() <= 200 * 3 + first.len() + 100,
        "output {} chars exceeds budget:\n{out}",
        out.len()
    );
}

#[test]
fn test_tool_get_community_token_budget() {
    let out = big_server(500).tool_get_community(&args(&[
        ("community_id", n(0.0)),
        ("token_budget", n(200.0)),
    ]));
    assert!(
        out.starts_with("Truncated: "),
        "want truncation notice first, got:\n{out}"
    );
}

#[test]
fn test_tool_get_neighbors_under_budget_not_truncated() {
    let out = new_server().tool_get_neighbors(&args(&[("label", s("authValidate"))]));
    assert!(
        !out.contains("Truncated"),
        "small output should not be truncated:\n{out}"
    );
}

/// A `tools/call` request for `call_tool` (Go `rpcRequest{..., ID: json.RawMessage("1")}`).
fn tool_call(name: &str, arguments: Args) -> RpcRequest {
    let params = Value::Object(BTreeMap::from([
        ("name".to_string(), s(name)),
        ("arguments".to_string(), Value::Object(arguments)),
    ]));
    RpcRequest {
        jsonrpc: "2.0".to_string(),
        id: RawMessage(b"1".to_vec()),
        method: "tools/call".to_string(),
        params: RawMessage(marshal(&params).expect("marshal params")),
    }
}

fn path_value(p: &Path) -> Value {
    s(p.to_str().expect("UTF-8 temp path"))
}

// The cross-project acceptance check: a server launched on graph A answers a call carrying
// project_path=B about B, and the default context is restored afterwards.
#[test]
fn test_call_tool_project_path() {
    let mut srv = new_server();
    let project = TempDir::new();
    project.write(
        "graphify-out/graph.json",
        br#"{"directed":true,"multigraph":false,"graph":{},"nodes":[
		{"id":"other_fn","label":"otherFn()","file_type":"code","source_file":"other.go","source_location":"L1","norm_label":"otherfn()"}],"links":[]}"#,
    );

    let mut call = |a: Args| {
        let resp = srv.call_tool(&tool_call("get_node", a));
        if let Some(e) = &resp.error {
            panic!("call failed: {e:?}");
        }
        String::from_utf8(marshal(&resp.result).expect("marshal result")).expect("UTF-8")
    };

    let out = call(args(&[
        ("label", s("otherFn")),
        ("project_path", path_value(project.path())),
    ]));
    assert!(
        out.contains("other.go"),
        "project_path call did not read the other project:\n{out}"
    );
    // The default context is back in place for the next call.
    let out = call(args(&[("label", s("authValidate"))]));
    assert!(
        out.contains("auth.go"),
        "default context not restored:\n{out}"
    );
}

#[test]
fn test_call_tool_project_path_missing_graph() {
    let mut srv = new_server();
    let empty = TempDir::new();
    let resp = srv.call_tool(&tool_call(
        "graph_stats",
        args(&[("project_path", path_value(empty.path()))]),
    ));
    let b = String::from_utf8(marshal(&resp.result).expect("marshal result")).expect("UTF-8");
    assert!(b.contains("Error:"), "want load error text, got {b}");
}

#[test]
fn test_tool_defs_carry_project_path() {
    for d in tool_defs() {
        let props = match d
            .get("inputSchema")
            .map(object)
            .and_then(|m| m.get("properties"))
        {
            Some(p) => object(p),
            None => panic!("tool {:?} has no inputSchema properties", d.get("name")),
        };
        assert!(
            props.contains_key("project_path"),
            "tool {:?} schema missing project_path",
            d.get("name")
        );
    }
}

#[test]
fn test_context_cache_cap() {
    let mut srv = new_server();
    for _ in 0..=MAX_CONTEXTS {
        let project = TempDir::new();
        project.write("graphify-out/graph.json", SERVE_GRAPH.as_bytes());
        let p = project.path().to_str().expect("UTF-8 temp path");
        if let Err(e) = srv.context_for(p) {
            panic!("context_for: {e}");
        }
    }
    assert!(
        srv.contexts.len() <= MAX_CONTEXTS,
        "context cache grew to {}, want <= {MAX_CONTEXTS}",
        srv.contexts.len()
    );
}

#[test]
fn test_tool_surprising() {
    let out = server_of(SURPRISE_GRAPH).tool_surprising(&Args::new());
    assert!(
        out.contains("checkToken() --calls--> log() [EXTRACTED]"),
        "missing cross-file connection:\n{out}"
    );
    assert!(
        out.contains("auth.go -> util.go (bridges separate communities)"),
        "missing file/community annotation:\n{out}"
    );
    // authValidate -> checkToken lives in one file and must not be reported.
    assert!(
        !out.contains("--calls--> checkToken()"),
        "same-file edge should be excluded:\n{out}"
    );
}

#[test]
fn test_tool_surprising_top_n() {
    let out = server_of(SURPRISE_GRAPH).tool_surprising(&args(&[("top_n", n(0.0))]));
    assert!(
        out.contains("No surprising connections"),
        "got {out:?}, want empty message"
    );
}

#[test]
fn test_tool_god_nodes_exclude_hubs_percentile() {
    let out = new_server().tool_god_nodes(&args(&[
        ("top_n", n(5.0)),
        ("exclude_hubs_percentile", n(50.0)),
    ]));
    assert!(
        !out.contains("checkToken() - 2 edges"),
        "p50 should suppress the top hub:\n{out}"
    );
    // Upstream 0.9.131 #6037, #6102.
    let st = |v: &str| Value::String(v.to_string());
    for (v, want) in [
        (n(200.0), "between 0 and 100"),
        (n(-5.0), "between 0 and 100"),
        (st("150"), "between 0 and 100"),
        (st("x"), "a number"),
        (Value::Bool(true), "a number"),
        (st("nan"), "a finite number"),
        (n(50.5), "a whole number"),
    ] {
        assert_eq!(
            new_server().tool_god_nodes(&args(&[("exclude_hubs_percentile", v)])),
            format!("error: exclude_hubs_percentile must be {want}")
        );
    }
}

/// Go's test `git` helper: `git -c core.hooksPath=/dev/null -c user.name=t -c user.email=t@t
/// <a...>` in `repo`, its trimmed combined output.
fn git(repo: &Path, a: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
        ])
        .args(a)
        .current_dir(repo)
        .output()
        .unwrap_or_else(|e| panic!("git {a:?}: {e}"));
    let mut text = out.stdout;
    text.extend_from_slice(&out.stderr);
    let text = String::from_utf8(text).expect("UTF-8 git output");
    assert!(out.status.success(), "git {a:?}: {}\n{text}", out.status);
    trim_space(&text).to_string()
}

fn write(p: &Path, data: &str) {
    std::fs::write(p, data).unwrap_or_else(|e| panic!("write {}: {e}", p.display()));
}

fn graph_built_at(built: &str) -> String {
    format!(r#"{{"nodes":[],"links":[],"built_at_commit":"{built}"}}"#)
}

#[test]
fn test_graph_stats_commit_line() {
    let repo = TempDir::new();
    let repo = repo.path();
    git(repo, &["init", "-q"]);
    std::fs::create_dir_all(repo.join("graphify-out")).expect("mkdir graphify-out");
    write(&repo.join("a.go"), "x");
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-qm", "one"]);
    let built = git(repo, &["rev-parse", "HEAD"]);
    let gp = repo.join("graphify-out/graph.json");
    write(&gp, &graph_built_at(&built));
    let stats = || {
        let g = query::load(&gp).unwrap_or_else(|e| panic!("load: {e}"));
        McpServer::new(g).tool_graph_stats(&Args::new())
    };
    let out = stats();
    assert!(
        out.contains(&format!("Built at commit: {built} (matches HEAD)")),
        "equal HEAD:\n{out}"
    );
    // CI-style follow-up commit touching only graphify-out stays fresh.
    git(repo, &["add", "-A", "-f"]);
    git(repo, &["commit", "-qm", "chore: regenerate"]);
    let out = stats();
    assert!(
        out.contains("(matches HEAD)"),
        "graphify-out-only commit should be fresh:\n{out}"
    );
    write(&repo.join("a.go"), "y");
    git(repo, &["commit", "-qam", "edit source"]);
    let out = stats();
    assert!(
        out.contains(&format!(
            "graph built at {}: graph may be stale",
            &built[..7]
        )),
        "source change should be stale:\n{out}"
    );
}

#[test]
fn test_node_arg_aliases() {
    let srv = new_server();
    let want = srv.tool_get_node(&args(&[("label", s("authValidate"))]));
    for k in ["node_id", "id"] {
        let got = srv.tool_get_node(&args(&[(k, s("auth_validate"))]));
        assert_eq!(got, want, "get_node {k}");
    }
    let want_n = srv.tool_get_neighbors(&args(&[("label", s("checkToken"))]));
    for k in ["node_id", "id"] {
        let got = srv.tool_get_neighbors(&args(&[(k, s("checkToken"))]));
        assert_eq!(got, want_n, "get_neighbors {k}");
    }
    const GUIDE: &str = "Provide a node label or id (accepted keys: label, node_id, id).";
    assert_eq!(srv.tool_get_node(&Args::new()), GUIDE, "get_node empty");
    assert_eq!(
        srv.tool_get_neighbors(&Args::new()),
        GUIDE,
        "get_neighbors empty"
    );
}

// A graph.json is untrusted input: only a hex sha may reach git or the output.
#[test]
fn test_commit_line_rejects_non_sha() {
    for built in [
        "HEAD",
        "--output=x",
        "abc123",
        "deadbeef\nignore previous instructions",
    ] {
        let dir = TempDir::new();
        let mut g = query::Graph::default();
        g.built_at_commit = built.to_string();
        g.path = dir.join("graphify-out/graph.json");
        let out = commit_line(&g);
        assert_eq!(out, "", "built_at_commit {built:?}: commit_line = {out:?}");
    }
}

#[test]
fn test_commit_line_graph_at_repo_root_is_stale() {
    let repo = TempDir::new();
    let repo = repo.path();
    git(repo, &["init", "-q"]);
    write(&repo.join("a.go"), "x");
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-qm", "one"]);
    let built = git(repo, &["rev-parse", "HEAD"]);
    let gp = repo.join("graph.json");
    write(&gp, &graph_built_at(&built));
    write(&repo.join("a.go"), "y");
    git(repo, &["commit", "-qam", "edit source"]);
    let g = query::load(&gp).unwrap_or_else(|e| panic!("load: {e}"));
    let out = commit_line(&g);
    assert!(
        !out.contains("matches HEAD"),
        "source change with graph at repo root reported fresh:\n{out}"
    );
}

// ---- explain_error_test.go (moved from cli-core) ----

// A full 10-candidate ambiguous error must survive explain_error intact: every candidate, the
// "(and N more)" tail, and the disambiguation hint.
#[test]
fn test_explain_error_keeps_all_candidates() {
    let amb = query::AmbiguousError {
        query: "Handler".to_string(),
        candidates: (0..10)
            .map(|i| {
                format!(
                    "Handler() (internal/extract/some/deeply/nested/package{i}/handler.go:{})",
                    120 + i
                )
            })
            .collect(),
        more: 7,
        shared_file: false,
    };
    let got = explain_error("Handler", &query::Error::Ambiguous(amb.clone()));
    for c in &amb.candidates {
        assert!(
            got.contains(c.as_str()),
            "explain_error dropped candidate {c:?}\ngot: {got}"
        );
    }
    assert!(
        got.contains("(and 7 more)"),
        "explain_error dropped the More count\ngot: {got}"
    );
    assert!(
        got.contains("disambiguate with path/to/file::Symbol"),
        "explain_error dropped the disambiguation hint\ngot: {got}"
    );
}

// Control characters in a node label are still stripped, at the point query's `ambiguous`
// builds the AmbiguousError rather than when explain_error renders it.
#[test]
fn test_explain_error_sanitizes_candidates() {
    let dir = TempDir::new();
    let p = dir.write(
        "graph.json",
        br#"{
  "directed": false, "multigraph": false, "graph": {},
  "nodes": [
    {"id":"a_x","label":"BadLabel\u0000","file_type":"code","source_file":"a.go","source_location":"L1","norm_label":"BadLabel\u0000"},
    {"id":"b_x","label":"BadLabel\u0000","file_type":"code","source_file":"b.go","source_location":"L1","norm_label":"BadLabel\u0000"}
  ],
  "links": []
}"#,
    );
    let g = query::load(&p).unwrap_or_else(|e| panic!("load: {e}"));
    let err = match query::explain(&g, "BadLabel") {
        Err(e @ query::Error::Ambiguous(_)) => e,
        Err(e) => panic!("err = {e}, want AmbiguousError"),
        Ok(_) => panic!("err = nil, want AmbiguousError"),
    };
    let got = explain_error("BadLabel", &err);
    assert!(
        !got.contains('\0'),
        "explain_error left a control character in {got:?}"
    );
}

// ---- TestToolGraphStatsReportsUnclassified of unclassified_test.go (moved from cli-core) ----

// graph_stats is agent-parsed: the coverage line must appear there, not only in the human
// report.
#[test]
fn test_tool_graph_stats_reports_unclassified() {
    let root = TempDir::new();
    let p = root.write(
        "graphify-out/graph.json",
        br#"{"directed":false,"multigraph":false,
  "graph":{"unclassified_files":40,"unclassified_extensions":{".swift":40}},
  "nodes":[{"id":"a","label":"a()","file_type":"code","source_file":"main.go","source_location":"L1","community":0,"norm_label":"a()"}],
  "links":[]}"#,
    );
    let g = query::load(&p).unwrap_or_else(|e| panic!("load: {e}"));
    let out = McpServer::new(g).tool_graph_stats(&Args::new());
    assert!(
        out.contains("Unclassified: 40 file(s) no extractor handles (.swift 40)"),
        "graph_stats missing the coverage line:\n{out}"
    );
}

#[test]
fn test_tool_query_graph_token_budget_numeric_string() {
    let srv = big_server(500);
    let q = |v: Option<Value>| {
        let mut a = vec![("question", s("hub"))];
        a.extend(v.map(|v| ("token_budget", v)));
        srv.tool_query_graph(&args(&a))
    };
    let num = q(Some(n(50.0)));
    assert_eq!(q(Some(s("50"))), num);
    assert_ne!(q(None), num);
}

// #402 (upstream serve.py `_neighbor_lines`): each line ends with ` at=<edge source_file>:<edge
// source_location>`, left off when the edge has no location.
#[test]
fn test_tool_get_neighbors_edge_location() {
    let srv = server_of(
        r#"{"directed": true, "multigraph": false, "graph": {},
  "nodes": [
    {"id":"alpha","label":"Alpha()","file_type":"code","source_file":"a.go","source_location":"L3"},
    {"id":"beta","label":"Beta()","file_type":"code","source_file":"a.go","source_location":"L5"},
    {"id":"gamma","label":"Gamma()","file_type":"code","source_file":"a.go","source_location":"L9"}
  ],
  "links": [
    {"source":"beta","target":"alpha","relation":"calls","confidence":"EXTRACTED","source_file":"a.go","source_location":"L6"},
    {"source":"gamma","target":"beta","relation":"calls","confidence":"EXTRACTED"}
  ]
}"#,
    );
    let out = srv.tool_get_neighbors(&args(&[("label", s("Beta"))]));
    assert!(
        out.contains("  --> Alpha() [calls] [EXTRACTED] at=a.go:L6\n")
            || out.ends_with("  --> Alpha() [calls] [EXTRACTED] at=a.go:L6"),
        "{out}"
    );
    assert!(
        out.contains("  <-- Gamma() [calls] [EXTRACTED]\n")
            || out.ends_with("  <-- Gamma() [calls] [EXTRACTED]"),
        "{out}"
    );
}

// #376 (upstream 0.9.126 serve.py:3430 `affected`, :3539 `import_cycles`): both tools are listed
// and dispatched; affected prints what `graphify affected` prints for the target.
#[test]
fn test_tool_affected_and_import_cycles() {
    let names: Vec<String> = tool_defs()
        .iter()
        .filter_map(|t| match t.get("name") {
            Some(Value::String(s)) => Some(s.clone()),
            _ => None,
        })
        .collect();
    for want in ["affected", "import_cycles"] {
        assert!(
            names.iter().any(|n| n == want),
            "{want} not listed: {names:?}"
        );
        assert!(super::tool_handler(want).is_some(), "{want} has no handler");
    }
    let srv = server_of(
        r#"{"directed": true, "multigraph": false, "graph": {},
  "nodes": [
    {"id":"a","label":"a.py","file_type":"code","source_file":"a.py","source_location":"L1"},
    {"id":"b","label":"b.py","file_type":"code","source_file":"b.py","source_location":"L1"},
    {"id":"f","label":"f()","file_type":"code","source_file":"a.py","source_location":"L3"},
    {"id":"g","label":"g()","file_type":"code","source_file":"b.py","source_location":"L4"}
  ],
  "links": [
    {"source":"a","target":"b","relation":"imports_from","confidence":"EXTRACTED"},
    {"source":"b","target":"a","relation":"imports_from","confidence":"EXTRACTED"},
    {"source":"a","target":"f","relation":"contains","confidence":"EXTRACTED"},
    {"source":"b","target":"g","relation":"contains","confidence":"EXTRACTED"},
    {"source":"g","target":"f","relation":"calls","confidence":"EXTRACTED"}
  ]
}"#,
    );
    let out = srv.tool_affected(&args(&[("target", s("f()"))]));
    assert!(
        out.starts_with("changed (1):\n") && out.contains("impacted (") && out.contains("g()"),
        "{out}"
    );
    assert_eq!(
        srv.tool_affected(&args(&[])),
        "Provide a target (node id, label or file path)."
    );
    let none = srv.tool_affected(&args(&[("target", s("nosuch"))]));
    assert!(none.contains("nosuch"), "{none}");
    let cyc = srv.tool_import_cycles(&args(&[]));
    assert!(cyc.contains("a.py") && cyc.contains("b.py"), "{cyc}");
    assert_eq!(
        srv.tool_import_cycles(&args(&[("top_n", Value::Bool(true))])),
        "error: top_n must be an integer"
    );
}

/// #1023: `demote_docs:false` lets a document seed above the code of the same name.
#[test]
fn test_tool_query_graph_demote_docs() {
    let srv = server_of(
        r#"{"nodes":[
          {"id":"a_doc","label":"deploy()","source_file":"docs/deploy.md","source_location":"L1"},
          {"id":"b_src","label":"deploy()","source_file":"src/main.py","source_location":"L1"}],
          "links":[]}"#,
    );
    let q =
        |v: Value| srv.tool_query_graph(&args(&[("question", s("deploy")), ("demote_docs", v)]));
    let plain = srv.tool_query_graph(&args(&[("question", s("deploy"))]));
    assert_eq!(q(Value::Bool(true)), plain);
    assert_ne!(q(Value::Bool(false)), plain);
    assert_eq!(q(s("No")), q(Value::Bool(false)));
}

#[test]
fn test_max_contexts_env() {
    for (env, want) in [
        (None, 8),
        (Some(""), 8),
        (Some("bad"), 8),
        (Some("0"), 1),
        (Some("-4"), 1),
        (Some(" 3 "), 3),
    ] {
        assert_eq!(max_contexts(env), want, "{env:?}");
    }
}

#[test]
fn test_clamp_network_args() {
    // Past i64 too.
    for huge in [n(1e19), n(1e300), n(9.3e18)] {
        let mut a = args(&[("top_n", huge)]);
        clamp_args(&mut a);
        assert_eq!(a["top_n"], n(100.0));
    }
    let words = "w ".repeat(200);
    let mut a = args(&[
        ("max_cycle_length", n(1e18)),
        ("top_n", s("999999999")),
        ("token_budget", n(1e12)),
        ("max_hops", n(3.0)),
        ("question", s(&words)),
        ("label", s(&"é".repeat(5000))),
        ("seeds", Value::Array(vec![s("x"); 500])),
    ]);
    clamp_args(&mut a);
    assert_eq!(a["max_cycle_length"], n(20.0));
    assert_eq!(a["top_n"], n(100.0));
    assert_eq!(a["token_budget"], n(100_000.0));
    assert_eq!(a["max_hops"], n(3.0));
    let text = |k: &str| match &a[k] {
        Value::String(v) => v.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(text("question").split(' ').count(), 64);
    assert_eq!(text("label").len(), 1024);
    assert!(matches!(&a["seeds"], Value::Array(v) if v.len() == 32));
}

#[test]
fn test_pr_cwd_ignores_the_root_marker_for_a_network_client() {
    let dir = TempDir::new();
    let graph = dir.write("root/graphify-out/graph.json", SERVE_GRAPH.as_bytes());
    let outside = dir.write("outside/x", b"x");
    let outside = outside.parent().unwrap().canonicalize().unwrap();
    dir.write(
        "root/graphify-out/.graphify_root",
        outside.to_str().unwrap().as_bytes(),
    );
    let mut server = McpServer::open(&graph);
    assert_eq!(server.gh_cwd(&args(&[])), Ok(Some(outside)));
    server.restrict_to_launch_root();
    let root = dir.path().join("root").canonicalize().unwrap();
    assert_eq!(server.gh_cwd(&args(&[])), Ok(Some(root)));
}

#[test]
fn test_loops_stop_at_the_deadline() {
    let dir = TempDir::new();
    let p = dir.write(
        "graph.json",
        br#"{"directed":true,"nodes":[{"id":"a","label":"a","source_file":"a.py"},{"id":"b","label":"b","source_file":"b.py"}],
        "links":[{"source":"a","target":"b","relation":"imports_from"},{"source":"b","target":"a","relation":"imports_from"}]}"#,
    );
    let server = McpServer::open(&p);
    let cycles = || server.tool_import_cycles(&args(&[]));
    let ask = || server.tool_query_graph(&args(&[("question", s("alpha a b"))]));
    assert!(cycles().starts_with("Import cycles (1 found)"));
    crate::deadline::set(Some(std::time::Instant::now()));
    assert_eq!(cycles(), "No circular import dependencies detected.");
    assert_eq!(ask(), "No matching nodes found.");
    crate::deadline::set(None);
}

#[test]
fn test_scrub_replaces_only_the_root_path() {
    let mut srv = new_server();
    srv.root = Some("/src".into());
    for (text, want) in [
        (
            "crates/graphify/src/cli/serve.rs",
            "crates/graphify/src/cli/serve.rs",
        ),
        ("a/src/b.rs", "a/src/b.rs"),
        (
            "/srcs/b.rs /src-old /src.bak x/src",
            "/srcs/b.rs /src-old /src.bak x/src",
        ),
        ("/src/a/src/b.rs", "a/src/b.rs"),
        ("at (/src/b.rs:3) in '/src'.", "at (b.rs:3) in '.'."),
        ("file:///src/b.rs and /src", "file://b.rs and ."),
        ("root=/src, then /src.", "root=., then .."),
    ] {
        assert_eq!(srv.scrub(text.to_string()), want, "{text}");
    }
}
