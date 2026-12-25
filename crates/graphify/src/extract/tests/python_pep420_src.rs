//! Upstream `tests/test_src_layout_import_resolution.py` (eaa4aba, #4929): PEP 420 namespace
//! packages under several `src/` roots.

use crate::extract::{file_from_bytes, resolve};
use crate::model::{Extraction, Relation};

const BASE: &str = "class DbApiHook:\n    def strip_sql_string(self, sql):\n        return sql\n\n\ndef free_fn():\n    return 1\n";
const SUB: &str = "from airflow.sql.hooks.sql import DbApiHook, free_fn\n\n\nclass PrestoHook(DbApiHook):\n    def get_records(self, sql):\n        free_fn()\n        return self.strip_sql_string(sql)\n";

fn resolve_py(srcs: &[(&str, &str)]) -> Extraction {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    resolve(&results, &files, workers)
}

fn label(ext: &Extraction, id: &str) -> String {
    ext.nodes
        .iter()
        .find(|n| n.id == id)
        .map_or(id.to_string(), |n| n.label.to_string())
}

fn node_id(ext: &Extraction, label: &str, file: &str) -> String {
    ext.nodes
        .iter()
        .find(|n| n.label == label && n.source_file == file)
        .unwrap_or_else(|| panic!("no node {label} in {file}"))
        .id
        .to_string()
}

// (source label, target label, confidence) of every calls edge.
fn calls(ext: &Extraction) -> Vec<(String, String, String)> {
    ext.edges
        .iter()
        .filter(|e| e.relation == Relation::CALLS)
        .map(|e| {
            (
                label(ext, &e.source),
                label(ext, &e.target),
                e.confidence.as_str().to_string(),
            )
        })
        .collect()
}

#[test]
fn test_namespace_distributions_under_src_resolve_across_each_other() {
    let ext = resolve_py(&[
        ("pkgsql/src/airflow/sql/hooks/sql.py", BASE),
        ("pkgpresto/src/airflow/presto/hooks/presto.py", SUB),
    ]);
    let c = calls(&ext);
    let has = |t: &str, conf: &str| {
        c.iter()
            .any(|(s, g, k)| s == "PrestoHook.get_records()" && g == t && k == conf)
    };
    // D-361: the base is imported, so the inherited self-call is EXTRACTED, as upstream.
    assert!(has("DbApiHook.strip_sql_string()", "EXTRACTED"), "{c:?}");
    assert!(has("free_fn()", "EXTRACTED"), "{c:?}");
    let sql = "pkgsql/src/airflow/sql/hooks/sql.py";
    let hook = node_id(&ext, "DbApiHook", sql);
    let sub = node_id(
        &ext,
        "PrestoHook",
        "pkgpresto/src/airflow/presto/hooks/presto.py",
    );
    let inh: Vec<_> = ext
        .edges
        .iter()
        .filter(|e| e.relation == Relation::INHERITS)
        .map(|e| {
            (
                e.source.to_string(),
                e.target.to_string(),
                e.confidence.as_str(),
            )
        })
        .collect();
    assert_eq!(inh, [(sub, hook, "EXTRACTED")]);
    let file = node_id(&ext, "sql.py", sql);
    let imp: Vec<_> = ext
        .edges
        .iter()
        .filter(|e| e.relation == Relation::IMPORTS_FROM)
        .map(|e| e.target)
        .collect();
    assert_eq!(imp, [file]);
}

#[test]
fn test_namespace_module_under_two_src_roots_stays_unresolved() {
    let ext = resolve_py(&[
        ("a/src/airflow/sql/hooks/sql.py", BASE),
        ("b/src/airflow/sql/hooks/sql.py", BASE),
        ("c/src/airflow/presto/hooks/presto.py", SUB),
    ]);
    let c = calls(&ext);
    assert!(
        !c.iter()
            .any(|(_, t, _)| t == "DbApiHook.strip_sql_string()"),
        "{c:?}"
    );
    assert!(
        !c.iter()
            .any(|(_, t, k)| t == "free_fn()" && k == "EXTRACTED"),
        "{c:?}"
    );
}

/// An `imports_from` edge into a corpus file (D-181: an unbound import is an edge to a stub with
/// no source file, which names no file).
fn imports_from(ext: &Extraction, target: &str) -> bool {
    ext.edges.iter().any(|e| {
        e.relation == Relation::IMPORTS_FROM
            && e.target.contains(target)
            && in_corpus(ext, &e.target)
    })
}

fn in_corpus(ext: &Extraction, id: &str) -> bool {
    ext.nodes
        .iter()
        .any(|n| n.id == id && !n.source_file.is_empty())
}

#[test]
fn test_stdlib_named_src_module_is_not_bound() {
    let ext = resolve_py(&[
        ("pkg/src/logging/handlers.py", "def h():\n    return 1\n"),
        (
            "app.py",
            "from logging.handlers import h\n\n\ndef run():\n    return h()\n",
        ),
    ]);
    assert!(!imports_from(&ext, "handlers"), "{:?}", ext.edges);
}

#[test]
fn test_loose_src_module_is_not_bound() {
    // `src/helpers.py` has no namespace directory, so a bare `import helpers` is not it.
    let ext = resolve_py(&[
        ("pkg/src/helpers.py", "def h():\n    return 1\n"),
        ("app.py", "import helpers\n\n\ndef run():\n    return 1\n"),
    ]);
    assert!(!imports_from(&ext, "helpers"), "{:?}", ext.edges);
}

#[test]
fn test_regular_package_copy_makes_namespace_module_ambiguous() {
    // `other/airflow/sql/hooks/sql.py` spells the same dotted module through `__init__.py`s.
    let ext = resolve_py(&[
        ("pkgsql/src/airflow/sql/hooks/sql.py", BASE),
        ("other/airflow/__init__.py", ""),
        ("other/airflow/sql/__init__.py", ""),
        ("other/airflow/sql/hooks/__init__.py", ""),
        ("other/airflow/sql/hooks/sql.py", BASE),
        ("pkgpresto/src/airflow/presto/hooks/presto.py", SUB),
    ]);
    assert!(
        !ext.edges
            .iter()
            .any(|e| e.relation == Relation::IMPORTS_FROM
                && e.source.contains("presto")
                && e.target.contains("sql")
                && in_corpus(&ext, &e.target)),
        "{:?}",
        ext.edges
    );
}

/// #905: a regular package under `src/` is the module its `__init__.py` chain spells, so an import
/// ends on its file and a call the module does not answer has no edge.
#[test]
fn test_import_of_a_regular_package_under_src_lands_on_its_file() {
    for (import, relation, target) in [
        ("import pkg.tc as q", Relation::IMPORTS_FROM, "tc.py"),
        ("import pkg.tc", Relation::IMPORTS_FROM, "tc.py"),
        ("from pkg.tc import x as q", Relation::IMPORTS_FROM, "tc.py"),
        ("import pkg as q", Relation::IMPORTS_FROM, "__init__.py"),
    ] {
        let run = format!("{import}\n\n\ndef run():\n    q.f()\n    pkg.tc.f()\n");
        let ext = resolve_py(&[
            ("src/pkg/__init__.py", ""),
            ("src/pkg/tc.py", "x = 1\n"),
            ("app/main.py", &run),
        ]);
        assert_eq!(calls(&ext), [], "{import}");
        let out: Vec<_> = (ext.edges.iter())
            .filter(|e| e.source.contains("main") && e.relation != Relation::CONTAINS)
            .map(|e| (e.relation, label(&ext, &e.target)))
            .collect();
        assert_eq!(out, [(relation, target.to_string())], "{import}");
    }
}
