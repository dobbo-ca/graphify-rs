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

/// D-991: a behaviour is a module of that very name, never a record, and two names with one id
/// (`my-beh`, `my_beh`) are two behaviours.
#[test]
fn erlang_behaviour_is_the_module_of_that_name() {
    let (nodes, edges) = run(&[
        ("a.erl", "-module('my-beh').\n"),
        ("b.erl", "-module(my_beh).\n-record(application, {}).\n"),
        ("c.erl", "-module(c).\n-behaviour('my-beh').\n"),
        (
            "d.erl",
            "-module(d).\n-behaviour(my_beh).\n-behaviour(application).\n",
        ),
        ("e.erl", "-module(e).\n-behaviour('My_Beh').\n"),
    ]);
    assert!(has(&edges, "implements", "c", "my-beh"), "{edges:?}");
    assert!(has(&edges, "implements", "d", "my_beh"), "{edges:?}");
    assert!(has(&edges, "implements", "e", "My_Beh"), "{edges:?}");
    // The record, and the behaviour that no module of the corpus declares.
    let n = nodes.iter().filter(|n| *n == "application").count();
    assert_eq!(n, 2, "{nodes:?}");
}

#[test]
fn erlang_names_of_macros_and_punctuation_and_arities_with_underscores() {
    let (nodes, edges) = run(&[
        (
            "a.erl",
            "-module('!').\n-export([f/1_0]).\n-record(?R, {a}).\n\
             f(A, B, C, D, E, F, G, H, I, J) -> 'b':g().\nh() -> fun f/1_0.\n",
        ),
        ("b.erl", "-module(b).\ng() -> '!':h().\n"),
    ]);
    assert!(nodes.iter().any(|n| n == "?R"), "{nodes:?}");
    assert!(has(&edges, "exports", "!", "f/10"), "{edges:?}");
    assert!(has(&edges, "indirect_call", "h/0", "f/10"), "{edges:?}");
    assert!(has(&edges, "calls", "g/0", "h/0"), "{edges:?}");
}

/// D-992: without the limit each of these takes minutes. Closed doc strings are no such text.
#[test]
fn erlang_endless_quotes_are_not_parsed() {
    for src in ["\"".repeat(200_000), "x \"\"\"\n".repeat(60_000)] {
        let r = file_from_bytes("a.erl", src.as_bytes());
        assert!(r.over_budget && r.nodes.len() == 1);
    }
    let src = "-doc \"\"\"\na\n\"\"\".\nf() -> \"\".\n".repeat(10_000);
    let r = file_from_bytes("a.erl", src.as_bytes());
    assert!(!r.over_budget && r.nodes.len() == 2);
}

/// Each call of a chain kept the text of the chain before it.
#[test]
fn a_long_remote_chain_keeps_little_text() {
    let n = 2_000;
    let src = format!(
        "-module(a).\nf() -> {}x{}.\n",
        "(".repeat(n),
        "):f()".repeat(n)
    );
    let r = crate::extract::tests::util::extract_fast("a.erl", &src);
    let kept: usize = r.call_text.iter().map(String::len).sum();
    assert!(kept < 2 << 20, "{kept}");
}
