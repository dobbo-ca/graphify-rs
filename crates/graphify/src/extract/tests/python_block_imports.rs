//! #659, D-367: a module-level import under a block binds its receiver.

use crate::extract::{file_from_bytes, resolve};
use crate::model::Relation;

/// (target file, target label, confidence) of every `calls` edge of `a.py`.
fn calls(head: &str) -> Vec<(String, String, String)> {
    crate::extract::kinds::register_kinds();
    let helper = "def helper():\n    pass\n";
    let src = format!("{head}\ndef f():\n    m.helper()\n");
    let srcs = [("b.py", helper), ("c.py", helper), ("a.py", &src)];
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    let ext = resolve(&results, &files, 1);
    let node = |id: &str| ext.nodes.iter().find(|n| n.id == id);
    (ext.edges.iter())
        .filter(|e| e.relation == Relation::CALLS)
        .filter_map(|e| {
            let t = node(&e.target)?;
            Some((
                t.source_file.to_string(),
                t.label.to_string(),
                e.confidence.to_string(),
            ))
        })
        .collect()
}

#[test]
fn test_import_under_a_block_binds_its_receiver() {
    let want = [("b.py".into(), "helper()".into(), "EXTRACTED".into())];
    for head in [
        "if x:\n    import b as m\n",
        "if x:\n    pass\nelse:\n    import b as m\n",
        "try:\n    import b as m\nexcept ImportError:\n    raise\n",
        "with x:\n    import b as m\n",
        "for i in x:\n    import b as m\n",
        "while x:\n    import b as m\n",
        "match x:\n    case 1:\n        import b as m\n",
        "if x:\n    import b as m\nelse:\n    import b as m\n",
    ] {
        assert_eq!(calls(head), want, "{head}");
    }
}

#[test]
fn test_except_none_fallback_keeps_the_calls() {
    let want = [("b.py".into(), "helper()".into(), "EXTRACTED".into())];
    for head in [
        "try:\n    import b as m\nexcept ImportError:\n    m = None\n",
        "try:\n    import b as m\nexcept:\n    m = None\n",
    ] {
        assert_eq!(calls(head), want, "{head}");
    }
    for head in [
        "import b as m\nm = None\n",
        "try:\n    import b as m\nexcept ImportError:\n    m = Stub()\n",
    ] {
        assert_eq!(calls(head), [], "{head}");
    }
}

#[test]
fn test_except_none_fallback_adds_no_external_or_table_edge() {
    crate::extract::kinds::register_kinds();
    let helper = "def helper():\n    pass\n";
    for (head, call) in [
        ("numpy as m", "def f():\n    m.helper()\n"),
        ("b as m", "T = {\"a\": m.helper}\n"),
    ] {
        let src = format!("try:\n    import {head}\nexcept ImportError:\n    m = None\n\n{call}");
        let results = [
            file_from_bytes("a.py", src.as_bytes()),
            file_from_bytes("b.py", helper.as_bytes()),
        ];
        let ext = resolve(&results, &["a.py".to_string(), "b.py".to_string()], 1);
        let n = (ext.edges.iter())
            .filter(|e| [Relation::CALLS, Relation::INDIRECT_CALL].contains(&e.relation));
        assert_eq!(n.count(), 0, "{head}");
    }
}

#[test]
fn test_two_bindings_or_a_class_body_bind_nothing() {
    for head in [
        "if x:\n    import b as m\nelse:\n    import c as m\n",
        "if x:\n    import b as m\nm = 1\n",
        "class K:\n    import b as m\n",
        "for m in x:\n    import b as m\n",
    ] {
        assert_eq!(calls(head), [], "{head}");
    }
}

#[test]
fn test_external_module_under_a_block_has_no_edge() {
    crate::extract::kinds::register_kinds();
    for head in [
        "if x:\n    import numpy as m\n",
        "import os as m\nif x:\n    import os as m\n",
    ] {
        let src = format!("{head}\ndef f():\n    m.helper()\n");
        let results = [file_from_bytes("a.py", src.as_bytes())];
        let ext = resolve(&results, &["a.py".to_string()], 1);
        let n = ext.edges.iter().filter(|e| e.relation == Relation::CALLS);
        assert_eq!(n.count(), 0, "{head}");
    }
}
