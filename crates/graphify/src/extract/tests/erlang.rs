//! Upstream `tests/test_erlang_extractor.py` (0.9.133).

use std::collections::HashMap;

use crate::extract::{file_from_bytes, resolve};

fn run(files: &[(&str, &str)]) -> (Vec<String>, Vec<(String, String, String)>) {
    let results: Vec<_> = (files.iter())
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(f, _)| (*f).to_string()).collect();
    let out = resolve(&results, &names, 1);
    let labels: HashMap<&str, &str> = (out.nodes.iter())
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    let name = |id: &str| (*labels.get(id).unwrap_or(&id)).to_string();
    let edges = (out.edges.iter())
        .map(|e| {
            let (s, t) = (name(&e.source), name(&e.target));
            (e.relation.as_str().to_string(), s, t)
        })
        .collect();
    let nodes = out.nodes.iter().map(|n| n.label.to_string()).collect();
    (nodes, edges)
}

fn has(edges: &[(String, String, String)], relation: &str, s: &str, t: &str) -> bool {
    edges
        .iter()
        .any(|e| e.0 == relation && e.1 == s && e.2 == t)
}

#[test]
fn erlang_functions_resolve_by_name_and_arity() {
    let (nodes, edges) = run(&[(
        "worker.erl",
        "-module(worker).\n-export([run/1]).\nrun(X) -> helper(X).\nhelper(X) -> X.\n\
         helper(X, Y) -> X + Y.\n",
    )]);
    for l in ["worker", "run/1", "helper/1", "helper/2"] {
        assert!(nodes.iter().any(|n| n == l), "{l}: {nodes:?}");
    }
    assert!(has(&edges, "calls", "run/1", "helper/1"), "{edges:?}");
    assert!(!has(&edges, "calls", "run/1", "helper/2"));
}

#[test]
fn erlang_attributes_includes_and_remote_calls() {
    let (nodes, edges) = run(&[
        (
            "src/worker.escript",
            "#!/usr/bin/env escript\n-module('worker').\n-behaviour(gen_server).\n\
             -behaviour(other).\n-include(\"worker.hrl\").\n-include(\"../include/common.hrl\").\n\
             -include_lib(\"stdlib/include/assert.hrl\").\n-export([run/1, 'quoted'/0]).\n\
             -record(state, {value}).\n-type result() :: ok | error.\n-define(DEFAULT, 1).\n\
             run(X) -> helper(X), other:go(X), other:go(X, X), io:format(\"x\").\n\
             helper(X) -> X.\n'quoted'() -> ok.\n",
        ),
        (
            "src/other.erl",
            "-module(other).\n-export([go/1]).\ngo(X) -> X.\n",
        ),
        ("src/worker.hrl", "-define(HEADER_VALUE, 2).\n"),
        ("include/common.hrl", "-define(COMMON, 1).\n"),
    ]);
    for l in [
        "worker",
        "other",
        "run/1",
        "helper/1",
        "quoted/0",
        "go/1",
        "state",
        "result/0",
        "DEFAULT",
        "HEADER_VALUE",
        "gen_server",
        "stdlib/include/assert.hrl",
    ] {
        assert!(nodes.iter().any(|n| n == l), "{l}: {nodes:?}");
    }
    assert!(!nodes.iter().any(|n| n.contains("format")), "{nodes:?}");
    assert!(has(&edges, "calls", "run/1", "helper/1"), "{edges:?}");
    assert!(has(&edges, "calls", "run/1", "go/1"), "{edges:?}");
    assert!(has(&edges, "exports", "worker", "run/1"), "{edges:?}");
    assert!(has(&edges, "exports", "worker", "quoted/0"), "{edges:?}");
    assert!(
        has(&edges, "implements", "worker", "gen_server"),
        "{edges:?}"
    );
    assert!(has(&edges, "implements", "worker", "other"), "{edges:?}");
    assert_eq!(
        nodes.iter().filter(|n| *n == "other").count(),
        1,
        "{nodes:?}"
    );
    for header in ["worker.hrl", "common.hrl"] {
        assert!(has(&edges, "imports_from", "worker", header), "{edges:?}");
    }
}

#[test]
fn erlang_local_fun_reference_respects_arity() {
    let (_, edges) = run(&[(
        "worker.erl",
        "-module(worker).\nrun() -> lists:map(fun helper/1, []), spawn(fun helper/0), \
         lists:foreach(fun(X) -> other(X) end, []).\nhelper(X) -> X.\nother(X) -> X.\n",
    )]);
    let indirect = edges.iter().filter(|e| e.0 == "indirect_call").count();
    assert_eq!(indirect, 1, "{edges:?}");
    assert!(
        has(&edges, "indirect_call", "run/0", "helper/1"),
        "{edges:?}"
    );
    assert!(!has(&edges, "calls", "run/0", "helper/1"));
    assert!(has(&edges, "calls", "run/0", "other/1"), "{edges:?}");
}

#[test]
fn erlang_malformed_tail_and_comments_make_no_phantoms() {
    let (nodes, _) = run(&[(
        "broken.erl",
        "-module(broken).\nvalid() -> ok.\n% ghost() -> ok.\ninvalid(\n",
    )]);
    assert!(nodes.iter().any(|n| n == "valid/0"), "{nodes:?}");
    assert!(!nodes.iter().any(|n| n == "ghost/0"));
}
