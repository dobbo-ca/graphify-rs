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
        .map_or(id.to_string(), |n| n.label.clone())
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
    // The inherited self-call is INFERRED here, as in a layout with no `src/` (Go).
    assert!(has("DbApiHook.strip_sql_string()", "INFERRED"), "{c:?}");
    assert!(has("free_fn()", "EXTRACTED"), "{c:?}");
    assert!(
        ext.edges.iter().any(|e| e.relation == Relation::INHERITS),
        "{:?}",
        ext.edges
    );
    assert!(
        ext.edges
            .iter()
            .any(|e| e.relation == Relation::IMPORTS_FROM
                && e.source.contains("presto")
                && e.target.contains("sql"))
    );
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

#[test]
fn test_loose_or_stdlib_named_src_module_is_not_bound() {
    // `src/logging/handlers.py` is stdlib-named; `src/helpers.py` has no namespace dir.
    let ext = resolve_py(&[
        ("pkg/src/logging/handlers.py", "def h():\n    return 1\n"),
        (
            "app.py",
            "from logging.handlers import h\n\n\ndef run():\n    return h()\n",
        ),
    ]);
    assert!(
        !ext.edges
            .iter()
            .any(|e| e.relation == Relation::IMPORTS_FROM && e.target.contains("handlers")),
        "{:?}",
        ext.edges
    );
}
