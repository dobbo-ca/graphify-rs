//! graphify-go `internal/extract/verilog_test.go`.

use std::collections::{BTreeMap, BTreeSet};

use crate::extract::{file, kinds, resolve};
use crate::model::Extraction;
use crate::testutil::testdata;

/// Go `File` on each file of `testdata/extract/<proj>`, then `Resolve` (GOMAXPROCS workers).
fn extract_proj(proj: &str, files: &[&str]) -> Extraction {
    kinds::register_kinds();
    let root = testdata().join("extract").join(proj);
    let results: Vec<_> = files
        .iter()
        .map(|f| file(&root, f).unwrap_or_else(|e| panic!("File({f}): {e}")))
        .collect();
    let files: Vec<String> = files.iter().map(|f| f.to_string()).collect();
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    resolve(&results, &files, workers)
}

#[test]
fn test_extract_verilog() {
    let ext = extract_proj("verilogproj", &["rtl/alu.sv"]);

    let labels: BTreeSet<&str> = ext.nodes.iter().map(|n| n.label.as_str()).collect();
    let id2label: BTreeMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    for want in [
        "alu.sv",
        "add()",
        "compute()",
        "Counter",
        "Counter.step()",
        "alu",
        "defs.svh",
    ] {
        assert!(labels.contains(want), "missing node label {want:?}");
    }

    let has = |src: &str, rel: &str, tgt: &str| {
        ext.edges.iter().any(|e| {
            e.relation.as_str() == rel
                && id2label.get(e.source.as_str()) == Some(&src)
                && id2label.get(e.target.as_str()) == Some(&tgt)
        })
    };
    // Class method scoped under its type, with a contains edge.
    assert!(
        has("Counter", "contains", "Counter.step()"),
        "expected Counter --contains--> Counter.step()"
    );
    // Same-file call inside a function body: compute -> add.
    assert!(
        has("compute()", "calls", "add()"),
        "expected compute --calls--> add"
    );
    // Same-file call inside a method body: Counter.step -> compute.
    assert!(
        has("Counter.step()", "calls", "compute()"),
        "expected Counter.step --calls--> compute"
    );
    // `include "defs.svh"` recorded as an external import.
    assert!(
        has("alu.sv", "imports", "defs.svh"),
        "expected alu.sv --imports--> defs.svh"
    );
}

/// What `extractVerilog` records for `alu.sv` before `Resolve`: nodes, the class `contains` edge
/// and the `include` import (calls and import edges are resolved later).
#[test]
fn test_extract_verilog_unresolved() {
    kinds::register_kinds();
    let src = std::fs::read(testdata().join("extract/verilogproj/rtl/alu.sv")).unwrap();
    let res = super::extract_verilog("rtl/alu.sv", &src).expect("parse budget");

    let labels: BTreeSet<&str> = res.nodes.iter().map(|n| n.label.as_str()).collect();
    for want in [
        "alu.sv",
        "add()",
        "compute()",
        "Counter",
        "Counter.step()",
        "alu",
    ] {
        assert!(labels.contains(want), "missing node label {want:?}");
    }
    let id2label: BTreeMap<&str, &str> = res
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    assert!(
        res.edges.iter().any(|e| {
            e.relation.as_str() == "contains"
                && id2label.get(e.source.as_str()) == Some(&"Counter")
                && id2label.get(e.target.as_str()) == Some(&"Counter.step()")
        }),
        "expected Counter --contains--> Counter.step()"
    );
    assert!(
        res.imps.iter().any(|i| i.spec == "defs.svh"),
        "expected an import of defs.svh"
    );
}

/// D-113 (graphify-rs-0gc.57): a class constructor `function new(...)` becomes `Pkt.new()`.
#[test]
fn test_verilog_class_constructor_new_d113() {
    kinds::register_kinds();
    let src = b"class Cfg;\nendclass\nclass Pkt;\n  int x;\n  function new(Cfg c);\n    x = 1;\n  endfunction\n  task send(Cfg c);\n    int tmp;\n    tmp = 1;\n  endtask\nendclass\n";
    let res = super::extract_verilog("p.sv", src).expect("parse budget");
    let labels: BTreeSet<&str> = res.nodes.iter().map(|n| n.label.as_str()).collect();
    for want in ["Pkt", "Pkt.new()", "Pkt.send()"] {
        assert!(labels.contains(want), "missing node label {want:?}");
    }
    assert!(
        !labels.contains("Cfg.new()"),
        "constructor named after a port type"
    );
}

/// D-113: `c = new();` constructs a class; it must not bind to a `Pkt.new()` constructor.
#[test]
fn test_verilog_new_call_not_a_call_edge_d113() {
    kinds::register_kinds();
    let src = b"class Cfg;\nendclass\nclass Pkt;\n  function new(Cfg c);\n  endfunction\n  task send(Cfg c);\n    c = new();\n  endtask\nendclass\n";
    let res = super::extract_verilog("p.sv", src).expect("parse budget");
    assert!(
        !res.call_text.iter().any(|t| t == "new"),
        "constructor call recorded as a call: {:?}",
        res.call_text
    );
}
