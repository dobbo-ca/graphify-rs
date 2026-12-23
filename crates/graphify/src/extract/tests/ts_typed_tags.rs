//! D-262 (#494): a tagged template with type arguments (`` sql<Row>`...` ``) calls its tag.
//! Upstream 0.9.126 `extractors/typescript_tags.py`.

use crate::extract::{file_from_bytes, resolve};
use crate::model::Extraction;

const LIB: (&str, &str) = ("lib.ts", "export function sql(...a: any[]) {}\n");

fn graph(app: &str, src: &str) -> Extraction {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = [LIB, (app, src)]
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    resolve(&results, &["lib.ts".to_string(), app.to_string()], 1)
}

/// The lines on which `f` of the file calls `sql`.
fn sql_calls(app: &str, body: &str) -> Vec<String> {
    let src =
        format!("import {{ sql, sql as q }} from './lib';\nexport function f() {{\n{body}\n}}\n");
    graph(app, &src)
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls" && e.target == "lib_ts_sql")
        .filter(|e| e.source.ends_with("_f"))
        .map(|e| e.source_location.to_string())
        .collect()
}

#[test]
fn typed_tags_call_the_tag() {
    for body in [
        "return sql<number>`x`;",
        "return sql<{ a: number }[]>`x`;",
        "return sql<() => void>`x`;",
        "return sql<Pick<P, 'a' | 'b'>>`x`;",
        "return sql<A, B>`x`;",
        "return sql<A | null> `x`;",
        "return sql<\n  A,\n  B\n>`x`;",
        "return q<A[]>`x`;",
        "return `a ${sql<A>`x`} b`;",
        "return `a<b> ${sql<A>`x`} <b>`;",
    ] {
        for app in ["app.ts", "app.tsx"] {
            assert_eq!(sql_calls(app, body), ["L3"], "{app}: {body}");
        }
    }
}

#[test]
fn other_angle_brackets_call_nothing() {
    for body in [
        "return `<b>hi</b>`;",
        "return `sql<b>`;",
        "return sql < b && b > `x`;",
        "return sql<b && b>`x`;",
        "return () => `x`;",
        "if (sql<b) { return c>`x`; }",
    ] {
        assert!(sql_calls("app.ts", body).is_empty(), "{body}");
    }
    let jsx = "return <p>sql<b>`x`</b></p>;";
    assert!(sql_calls("app.tsx", jsx).is_empty(), "{jsx}");
}

#[test]
fn javascript_is_left_alone() {
    assert!(sql_calls("app.js", "return sql<A>`x`;").is_empty());
}

#[test]
fn a_declaration_after_the_tag_keeps_its_line() {
    let g = graph(
        "app.ts",
        "import { sql } from './lib';\nconst a = sql<\n  { a: 'é' }[]\n>`x`;\nexport function after() {}\n",
    );
    let n = g.nodes.iter().find(|n| n.id == "app_ts_after");
    assert_eq!(
        n.map(|n| n.source_location.to_string()).as_deref(),
        Some("L5")
    );
}

// The import type inside the type arguments is an edge of the file already.
#[test]
fn an_import_type_in_the_arguments_keeps_its_edge() {
    let g = graph(
        "app.ts",
        "declare const tag: any;\nexport const a = tag<import('./lib').T>`x`;\n",
    );
    assert!(
        g.edges
            .iter()
            .any(|e| e.source == "app_ts" && e.target == "lib_ts"),
        "{:?}",
        g.edges
    );
}
