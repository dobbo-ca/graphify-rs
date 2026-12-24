//! D-363 (#390): a package's `__init__.py` re-exports what it imports. #389 (6): a re-export chain
//! has no hop limit.

use crate::extract::{file_from_bytes, resolve};
use crate::model::{Extraction, Relation};

fn resolve_py(srcs: &[(&str, &str)]) -> Extraction {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    resolve(&results, &files, 1)
}

/// The source file of the target of every `relation` edge out of the file `from`.
fn targets(ext: &Extraction, from: &str, relation: Relation) -> Vec<String> {
    let mut v: Vec<String> = ext
        .edges
        .iter()
        .filter(|e| e.relation == relation && e.source_file.to_string() == from)
        .filter_map(|e| ext.nodes.iter().find(|n| n.id == e.target))
        .map(|n| n.source_file.to_string())
        .collect();
    v.sort();
    v
}

#[test]
fn test_init_re_exports_the_modules_it_imports_from() {
    let init = "from .core import a, b\nfrom .other import c\nfrom . import sub\nfrom ext import z\n\ndef f():\n    from .lazy import d\n";
    let ext = resolve_py(&[
        ("pkg/__init__.py", init),
        ("pkg/core.py", "def a():\n    pass\n\ndef b():\n    pass\n"),
        ("pkg/other.py", "c = 1\n"),
        ("pkg/sub.py", ""),
        ("pkg/lazy.py", "def d():\n    pass\n"),
        ("pkg/use.py", "from .core import a\n"),
    ]);
    assert_eq!(
        targets(&ext, "pkg/__init__.py", Relation::RE_EXPORTS),
        ["pkg/core.py", "pkg/other.py"]
    );
    assert!(targets(&ext, "pkg/use.py", Relation::RE_EXPORTS).is_empty());
}

#[test]
fn test_re_export_chain_of_any_length_and_a_cycle() {
    let mut srcs: Vec<(String, String)> = (0..12)
        .map(|i| {
            (
                format!("m{i}.py"),
                format!("from m{} import go\n", i + 1),
            )
        })
        .collect();
    srcs.push(("m12.py".into(), "def go():\n    pass\n".into()));
    srcs.push(("far/other.py".into(), "def go():\n    pass\n".into()));
    srcs.push(("main.py".into(), "from m0 import go\n".into()));
    srcs.push(("c0.py".into(), "from c1 import x\n".into()));
    srcs.push(("c1.py".into(), "from c0 import x\n".into()));
    srcs.push(("cyc.py".into(), "from c0 import x\n".into()));
    let srcs: Vec<(&str, &str)> = srcs.iter().map(|(f, s)| (&f[..], &s[..])).collect();
    let ext = resolve_py(&srcs);
    assert!(
        targets(&ext, "main.py", Relation::IMPORTS).contains(&"m12.py".to_string()),
        "{:?}",
        targets(&ext, "main.py", Relation::IMPORTS)
    );
    assert!(targets(&ext, "cyc.py", Relation::IMPORTS).is_empty());
}
