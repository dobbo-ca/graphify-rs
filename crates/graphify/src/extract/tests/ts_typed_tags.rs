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

/// Every edge of `src`, and every node, as text.
fn all(app: &str, src: &str) -> Vec<String> {
    let g = graph(app, src);
    let mut out: Vec<String> = g.nodes.iter().map(|n| n.id.to_string()).collect();
    out.extend(
        g.edges
            .iter()
            .map(|e| format!("{} {} {}", e.source, e.relation.as_str(), e.target)),
    );
    out
}

// A backtick in JSX text follows a tag, not type arguments.
#[test]
fn jsx_text_keeps_the_code_around_it() {
    let head = "function Foo(p: any) { return p; }\nfunction h() {}\n";
    let after = "export function After() { h(); }\n";
    for body in [
        "export const App = () => <p>\n  <b>Name</b>`a`\n</p>;\nexport function B() { h(); return <p>Run<Foo a={h()}>`q`</Foo></p>; }\n",
        "export const App = () => <p><b>a</b>`a`</p>;\nexport function B() { h(); return <p>use f(x)<Foo>`q`</Foo></p>; }\n",
        "export function B() { h(); return <p>Run<Foo<string>>`q`</Foo ></p>; }\n",
        "export function B() { h(); return <p>Run<Foo\n>`q`</\nFoo></p>; }\n",
        "export function B() { h(); return <p>Run<Foo />`q`<>`r`</></p>; }\n",
    ] {
        let got = all("app.tsx", &format!("{head}{body}{after}"));
        for want in [
            "app_tsx_b",
            "app_tsx contains app_tsx_after",
            "app_tsx_b calls app_tsx_foo",
            "app_tsx_b calls app_tsx_h",
            "app_tsx_after calls app_tsx_h",
        ] {
            assert!(got.iter().any(|g| g == want), "{want}: {body}\n{got:?}");
        }
    }
}

// `a<b` and a later `` c > `x` `` are two comparisons: what lies between stays.
#[test]
fn code_between_two_comparisons_stays() {
    let head = "declare const a: number, b: number, c: string\nfunction helper() {}\n";
    for (body, wants) in [
        (
            "const lt = a<b\nexport function mid() { helper() }\nexport class K { m() { helper() } }\nconst gt = c > `x`\n",
            &[
                "app_ts_mid calls app_ts_helper",
                "app_ts_k_m calls app_ts_helper",
            ][..],
        ),
        (
            "export const isEarly = (a: number, b: number) => a<b\nexport function mid() { helper() }\nexport const isLate = (d: string) => d > `2020`\n",
            &[
                "app_ts_mid calls app_ts_helper",
                "app_ts contains app_ts_islate",
            ][..],
        ),
        (
            "export class C {\n  p = a<b\n  m() { helper() }\n  q = c > `x`\n}\n",
            &["app_ts_c_m calls app_ts_helper"][..],
        ),
        (
            "export function mid() { h(a<helper(), c>`x`) }\n",
            &["app_ts_mid calls app_ts_helper"][..],
        ),
        (
            "export function mid() { let i = 0\n while (i<b) { helper() }\n return c >`x` }\n",
            &["app_ts_mid calls app_ts_helper"][..],
        ),
    ] {
        let got = all("app.ts", &format!("{head}{body}"));
        for want in wants {
            assert!(got.iter().any(|g| g == want), "{want}: {body}\n{got:?}");
        }
    }
}

// A tag beside text that only looks like one still counts.
#[test]
fn a_tag_beside_jsx_text_still_calls() {
    let body = "const a = sql<number>`x`;\nreturn <p>Run<b>`q`</b><i>a</i>`r`{a}</p>;";
    assert_eq!(sql_calls("app.tsx", body), ["L3"]);
}
