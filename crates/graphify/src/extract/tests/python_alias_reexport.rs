//! D-366 (#391): a type alias, a from-import through a re-export, and `(ns).M`.

use crate::extract::{file_from_bytes, resolve};

/// (relation, target file, target label) of every edge out of the file `from`.
fn edges(srcs: &[(&str, &str)], from: &str) -> Vec<(String, String, String)> {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    let ext = resolve(&results, &files, 1);
    ext.edges
        .iter()
        .filter(|e| e.source_file.to_string() == from)
        .filter(|e| ["references", "inherits", "calls"].contains(&&*e.relation.to_string()))
        .filter_map(|e| {
            let t = ext.nodes.iter().find(|n| n.id == e.target)?;
            Some((
                e.relation.to_string(),
                t.source_file.to_string(),
                t.label.to_string(),
            ))
        })
        .collect()
}

const N: &str = "class N:\n    def go(self):\n        pass\n";

#[test]
fn test_type_alias_is_no_class_of_another_file() {
    let a = "from typing import Dict\n\nN = Dict[str, int]\n\ndef f(x: N):\n    pass\n";
    let c = "from a import N\n\ndef g(x: N):\n    pass\n";
    for from in ["a.py", "c.py"] {
        let got = edges(&[("a.py", a), ("b.py", N), ("c.py", c)], from);
        assert!(got.iter().all(|e| e.1 != "b.py"), "{from}: {got:?}");
    }
    // A value that can be the class keeps the binding.
    let a = "N = get_model()\n\ndef f(x: N):\n    pass\n";
    let got = edges(&[("a.py", a), ("b.py", N)], "a.py");
    assert_eq!(got, [("references".into(), "b.py".into(), "N".into())]);
}

#[test]
fn test_from_import_through_a_re_export_is_not_a_namesake_beside() {
    let main = "from pkg import N\n\nclass K(N):\n    pass\n\ndef f(x: N):\n    x.go()\n";
    let got = edges(
        &[
            ("pkg/__init__.py", "from .impl import N\n"),
            ("pkg/impl.py", N),
            ("app/other.py", N),
            ("app/main.py", main),
        ],
        "app/main.py",
    );
    assert!(
        !got.is_empty() && got.iter().all(|e| e.1 == "pkg/impl.py"),
        "{got:?}"
    );
    // An import from outside the corpus names no class beside the file.
    let main = "from extlib import N\n\ndef f(x: N):\n    pass\n";
    let got = edges(
        &[("app/other.py", N), ("far/x.py", N), ("app/main.py", main)],
        "app/main.py",
    );
    assert!(got.iter().all(|e| e.1 != "app/other.py"), "{got:?}");
}

#[test]
fn test_parenthesised_qualifier() {
    let main = "import ns\n\ndef f(x: (ns).N):\n    pass\n";
    let got = edges(
        &[("ns.py", N), ("far/x.py", N), ("main.py", main)],
        "main.py",
    );
    assert_eq!(got, [("references".into(), "ns.py".into(), "N".into())]);
}

#[test]
fn test_import_with_a_fallback_or_a_sibling_alias_keeps_its_class() {
    let main = "from types import N\ntry:\n    from fast import N\nexcept ImportError:\n    from extlib import N\n\ndef f(x: N):\n    pass\n";
    let got = edges(
        &[("app/fast.py", N), ("far/n.py", N), ("app/main.py", main)],
        "app/main.py",
    );
    assert_eq!(
        got,
        [("references".into(), "app/fast.py".into(), "N".into())]
    );
    let main = "from pkg import N, kinds\n\ndef f(x: N):\n    pass\n";
    let got = edges(
        &[
            ("pkg/__init__.py", "from .impl import N\n"),
            ("pkg/impl.py", N),
            (
                "pkg/kinds.py",
                "from typing import Union\nN = Union[int, str]\n",
            ),
            ("main.py", main),
        ],
        "main.py",
    );
    assert_eq!(
        got,
        [("references".into(), "pkg/impl.py".into(), "N".into())]
    );
}

#[test]
fn test_call_qualifier_and_quoted_alias() {
    let main = "def get_ns():\n    pass\n\ndef f(x: get_ns().N):\n    pass\n";
    let got = edges(&[("far/x.py", N), ("main.py", main)], "main.py");
    assert!(got.iter().all(|e| e.0 != "references"), "{got:?}");
    let a = "import b\nfrom typing import Optional\n\nN = Optional['b.N | None']\n\ndef f(x: N):\n    pass\n";
    let got = edges(&[("a.py", a), ("b.py", N)], "a.py");
    assert_eq!(got, [("references".into(), "b.py".into(), "N".into())]);
}

#[test]
fn test_class_passed_on_by_assignment_keeps_its_reference() {
    let main = "from pkg.types import N\n\ndef f(x: N):\n    pass\n";
    let got = edges(
        &[
            ("pkg/_impl.py", N),
            ("pkg/types.py", "from pkg import _impl\nN = _impl.N\n"),
            ("far/x.py", N),
            ("pkg/main.py", main),
        ],
        "pkg/main.py",
    );
    assert_eq!(
        got,
        [("references".into(), "pkg/_impl.py".into(), "N".into())]
    );
}
