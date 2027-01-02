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
        "step",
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
    // Class method under its type (D-200: plain label), with a method edge.
    assert!(
        has("Counter", "method", "step"),
        "expected Counter --method--> step"
    );
    // Same-file call inside a function body: compute -> add.
    assert!(
        has("compute()", "calls", "add()"),
        "expected compute --calls--> add"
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
    for want in ["alu.sv", "add()", "compute()", "Counter", "step", "alu"] {
        assert!(labels.contains(want), "missing node label {want:?}");
    }
    let id2label: BTreeMap<&str, &str> = res
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    assert!(
        res.edges.iter().any(|e| {
            e.relation.as_str() == "method"
                && id2label.get(e.source.as_str()) == Some(&"Counter")
                && id2label.get(e.target.as_str()) == Some(&"step")
        }),
        "expected Counter --method--> step"
    );
    assert!(
        res.imps.iter().any(|i| i.spec == "defs.svh"),
        "expected an import of defs.svh"
    );
}

/// D-200 (upstream `extractors/verilog.py`): a class method is a plain-labelled node; a
/// constructor is `new`; `extends`, `implements` and field, return and parameter types are edges.
#[test]
fn test_verilog_class_text_pass_d200() {
    kinds::register_kinds();
    let src = b"interface class Proc;\nendclass\nclass Cfg;\nendclass\nclass Pkt extends Base implements Proc;\n  rand Cfg c;\n  function new(Cfg c);\n  endfunction\n  task send(Cfg c);\n    Flag f;\n  endtask\nendclass\n";
    let res = super::extract_verilog("p.sv", src).expect("parse budget");
    let id2label: BTreeMap<&str, &str> = res
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    let has = |s: &str, r: &str, t: &str| {
        res.edges.iter().any(|e| {
            e.relation.as_str() == r
                && id2label.get(e.source.as_str()) == Some(&s)
                && id2label.get(e.target.as_str()) == Some(&t)
        })
    };
    for (s, r, t) in [
        ("p.sv", "defines", "Proc"),
        ("p.sv", "defines", "Pkt"),
        ("Pkt", "inherits", "Base"),
        ("Pkt", "implements", "Proc"),
        ("Pkt", "references", "Cfg"),
        ("Pkt", "method", "new"),
        ("Pkt", "method", "send"),
        ("new", "references", "Cfg"),
        ("send", "references", "Cfg"),
    ] {
        assert!(has(s, r, t), "missing {s} --{r}--> {t}");
    }
    assert!(
        !id2label.values().any(|l| *l == "Flag"),
        "a task local is no reference"
    );
    // Methods stay `Def`s so a lone `new` elsewhere in a corpus does not become unique.
    assert!(res.defs.iter().any(|d| d.name == "new"));
    assert!(res.defs.iter().any(|d| d.name == "send"));
}

/// D-200: class lines come from the raw text at the stripped-text char offset, across several
/// classes and multibyte comments.
#[test]
fn test_verilog_class_lines_multibyte_d200() {
    kinds::register_kinds();
    let src = "// h\u{e9}llo \u{4e16}\nclass A;\nendclass\n/* \u{e9}\n */\nclass B;\nendclass\n";
    let res = super::extract_verilog("l.sv", src.as_bytes()).expect("parse budget");
    let loc = |l: &str| {
        res.nodes
            .iter()
            .find(|n| n.label == l)
            .map(|n| n.source_location)
    };
    assert_ne!(loc("A"), loc("B"));
    assert!(loc("A").is_some());
}

/// D-200: a function (`name()`) and a task (`name`) in a module are nodes the module contains.
#[test]
fn test_verilog_module_subroutines_d200() {
    kinds::register_kinds();
    let src = b"module top;\n  function int add(input int a);\n    return a;\n  endfunction\n  task tick;\n  endtask\nendmodule\n";
    let res = super::extract_verilog("m.sv", src).expect("parse budget");
    let id2label: BTreeMap<&str, &str> = res
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    for want in ["add()", "tick"] {
        assert!(
            res.edges.iter().any(|e| e.relation.as_str() == "contains"
                && id2label.get(e.source.as_str()) == Some(&"top")
                && id2label.get(e.target.as_str()) == Some(&want)),
            "expected top --contains--> {want}"
        );
    }
}

/// #340: the file `defines` a module; a package, interface or program stays `contains` (upstream
/// has no node for them).
#[test]
fn test_verilog_file_defines_module() {
    kinds::register_kinds();
    let src = b"module top;\nendmodule\npackage p;\nendpackage\ninterface i;\nendinterface\nprogram g;\nendprogram\n";
    let res = super::extract_verilog("m.sv", src).expect("parse budget");
    for (want, rel) in [
        ("top", "defines"),
        ("p", "contains"),
        ("i", "contains"),
        ("g", "contains"),
    ] {
        let id = &res.nodes.iter().find(|n| n.label == want).expect(want).id;
        let got: Vec<&str> = res
            .edges
            .iter()
            .filter(|e| &e.target == id)
            .map(|e| e.relation.as_str())
            .collect();
        assert_eq!(got, [rel], "{want}");
    }
}

/// D-200: a bare markdown span naming a SystemVerilog class method (owner not cited) or top-level task still needs
/// evidence to bind, as it did when their labels ended in `()`.
#[test]
fn test_verilog_bare_span_needs_evidence_d200() {
    kinds::register_kinds();
    let files = [
        (
            "r.sv",
            "class my_reg;\n  function void build_fields();\n  endfunction\nendclass\ntask run;\nendtask\n",
        ),
        ("README.md", "Call `build_fields` before `run` runs.\n"),
    ];
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| crate::extract::file_from_bytes(rel, src.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(rel, _)| rel.to_string()).collect();
    let ext = resolve(&results, &names, 1);
    assert!(
        !ext.edges
            .iter()
            .any(|e| e.relation.as_str() == "references" && e.source_file.as_str() == "README.md"),
        "{:?}",
        ext.edges
    );
}

/// D-200: a field typed as the superclass adds no `references` edge beside the `inherits` edge.
#[test]
fn test_verilog_field_of_super_type_adds_no_reference_d200() {
    kinds::register_kinds();
    let src =
        b"class Base;\nendclass\nclass D extends Base;\n  protected Base m_parent;\nendclass\n";
    let res = super::extract_verilog("p.sv", src).expect("parse budget");
    let rels: Vec<_> = res
        .edges
        .iter()
        .map(|e| e.relation.as_str())
        .filter(|r| matches!(*r, "inherits" | "references"))
        .collect();
    assert_eq!(rels, ["inherits"]);
}

/// The edges of `files` as `source label relation target label`.
fn edges_of(files: &[(&str, &str)]) -> Vec<String> {
    crate::extract::tests::util::extract_all(files)
        .into_iter()
        .map(|(s, r, t)| format!("{s} {r} {t}"))
        .collect()
}

/// #933: the body of an `extern` method is the method's: the class keeps its name, and the calls of
/// the body are the method's.
#[test]
fn test_out_of_class_body_is_the_method() {
    kinds::register_kinds();
    let got = edges_of(&[(
        "pkg.sv",
        "package p;\nclass Base;\n  extern function int size();\n  extern task t(int n);\nendclass\nfunction int Base::size(); return helper(1); endfunction\ntask Base::t(int n); n = 1; endtask\nfunction void Gone::f(); helper(2); endfunction\nfunction int helper(int v); return v; endfunction\nendpackage\n",
    )]);
    assert_eq!(
        got,
        [
            "pkg.sv contains p",
            "pkg.sv contains helper()",
            "pkg.sv defines Base",
            "Base method size",
            "Base method t",
            "size calls helper()",
        ]
    );
}

/// #933: a module the grammar cannot parse still gives its tasks and functions, to the file; the
/// methods of a class there are not the file's.
#[test]
fn test_items_of_an_unparsed_module() {
    kinds::register_kinds();
    let got = edges_of(&[
        (
            "tb.sv",
            "module tb;\n  task drive(input int v); endtask\n  function int inc(int v); return v + 1; endfunction\n  initial begin\n    drive(3);\n  end\nendmodule\nclass K;\n  function void meth(int x); endfunction\nendclass\n",
        ),
        ("d.sv", "function int f(); return inc(1); endfunction\n"),
    ]);
    assert_eq!(
        got,
        [
            "tb.sv contains drive",
            "tb.sv contains inc()",
            "tb.sv defines K",
            "K method meth",
            "d.sv contains f()"
        ]
    );
}

/// #933: `do_it();` in a block is a call, no instance.
#[test]
fn test_task_call_is_no_instance() {
    kinds::register_kinds();
    let got = edges_of(&[(
        "f.sv",
        "module f(input logic clk);\n  sub u0(clk);\n  always_ff @(posedge clk) begin\n    if (clk) x <= 1;\n    else do_it();\n  end\n  task do_it; endtask\nendmodule\n",
    )]);
    assert_eq!(
        got,
        ["f.sv defines f", "f contains do_it", "f instantiates sub"]
    );
}

/// #357 (D-227): `import pkg::*;` gives `imports_from` from the enclosing module, or from the file
/// at file scope, to the package (upstream `extractors/verilog.py` `package_import_declaration`).
/// A package of the corpus is the target; another name is a stub.
#[test]
fn test_verilog_package_imports_d227() {
    kinds::register_kinds();
    let edges = crate::extract::tests::util::extract_all(&[
        ("pkg.sv", "package pkg; typedef int t; endpackage\n"),
        (
            "top.v",
            "module sub(input a); endmodule\nmodule top(input a); import pkg::*; sub u0(.a(a)); endmodule\n",
        ),
        (
            "cls.sv",
            "import pkg::*;\nimport other::x, pkg::t;\nclass Base; endclass\n",
        ),
    ]);
    let mut got: Vec<String> = edges
        .iter()
        .filter(|(_, r, _)| r == "imports_from")
        .map(|(s, _, t)| format!("{s} -> {t}"))
        .collect();
    got.sort();
    got.dedup();
    assert_eq!(
        got,
        ["cls.sv -> other", "cls.sv -> pkg", "top -> pkg"],
        "{edges:?}"
    );
    let mut results = Vec::new();
    for (f, src) in [
        ("pkg.sv", "package pkg; endpackage\n"),
        ("m.sv", "module m; import pkg::*; endmodule\n"),
    ] {
        results.push(crate::extract::file_from_bytes(f, src.as_bytes()));
    }
    let ext = resolve(&results, &["pkg.sv".into(), "m.sv".into()], 1);
    let e = ext
        .edges
        .iter()
        .find(|e| e.relation.as_str() == "imports_from")
        .expect("imports_from");
    assert_eq!(e.confidence, crate::model::Confidence::EXTRACTED);
}

/// Each child was found by a scan from the first one, and each field of a class read the class
/// from its start for its line and its references.
#[test]
fn many_children_and_fields_stay_fast() {
    let comments = format!("module m;\n{}endmodule\n", "// c\n".repeat(40_000));
    let fields = format!("class A;\n{}endclass\n", "  B b;\n".repeat(14_000));
    for (src, edges) in [(comments, 1), (fields, 14_001)] {
        let r = crate::extract::tests::util::extract_fast("a.sv", &src);
        assert_eq!(r.edges.len(), edges);
    }
}
