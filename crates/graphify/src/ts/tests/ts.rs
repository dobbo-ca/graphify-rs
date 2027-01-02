//! graphify-go `internal/ts/ts_test.go`, and the plan's Task 14 tests.

use crate::ts::ts::limit_with;
use crate::ts::{MAX_DEPTH, budget, limit, parse, too_deep_line, with_budget};

#[test]
fn test_limit() {
    const CASES: [(usize, u32); 7] = [
        (0, 65536),
        (4096, 65536),
        (8192, 131072),
        (16384, 262144),
        (32768, 131072),
        (65536, 65536),
        (9 << 20, 65536),
    ];
    for (n, want) in CASES {
        assert_eq!(limit_with(65536, n), want, "limit({n})");
    }
    assert_eq!(
        limit_with(u32::MAX, 16384),
        u32::MAX,
        "limit(16384) at the largest budget"
    );
    assert_eq!(limit_with(0, 16384), 0, "limit(16384) with no budget");
}

/// `limit` and `budget` as the extractors call them: 1x at 4 KiB, 4x at 16 KiB, back to 1x
/// at 64 KiB; the default budget is 65,536 when `GRAPHIFY_PARSE_BUDGET` is not set.
#[test]
fn limit_scaling() {
    let b = budget();
    if std::env::var_os("GRAPHIFY_PARSE_BUDGET").is_none() {
        assert_eq!(b, 65536, "default budget");
    }
    assert_eq!(limit(4096), b, "4 KiB");
    assert_eq!(
        u64::from(limit(16384)),
        (u64::from(b) * 4).min(u64::from(u32::MAX)),
        "16 KiB"
    );
    assert_eq!(limit(65536), b, "64 KiB");
}

#[test]
fn parse_json_root_kind() {
    let kind = parse(b"{}", arborist_grammars::json::language(), |root| {
        root.kind()
    });
    assert_eq!(kind, Some("document"));
}

/// One thread's pooled parser across languages: `set_language` runs before every parse
/// (`ts.go:113`), so the second language's tree is its own.
#[test]
fn parse_reuses_the_parser_across_languages() {
    let json = arborist_grammars::json::language();
    let golang = arborist_grammars::golang::language();
    assert_eq!(parse(b"[1]", json, |r| r.kind()), Some("document"));
    assert_eq!(
        parse(b"package p\n", golang, |r| r.kind()),
        Some("source_file")
    );
    assert_eq!(
        parse(b"[1]", json, |r| r.to_sexp()),
        Some("(document (array (number)))".to_string())
    );
}

/// `with_budget` replaces the budget for this thread, nests, and `limit` scales it.
#[test]
fn with_budget_nests_and_scales() {
    let outer = budget();
    with_budget(100, || {
        assert_eq!(budget(), 100, "inside with_budget(100)");
        assert_eq!(limit(16384), 400, "limit(16384) scales the override");
        with_budget(0, || {
            assert_eq!(budget(), 0, "nested with_budget(0)");
            assert_eq!(limit(16384), 0, "no limit inside with_budget(0)");
        });
        assert_eq!(budget(), 100, "after the nested call");
    });
    assert_eq!(budget(), outer, "after with_budget");
}

/// The previous budget comes back when `f` panics.
#[test]
fn with_budget_restores_after_a_panic() {
    let outer = budget();
    let r = std::panic::catch_unwind(|| with_budget(7, || -> u32 { panic!("boom") }));
    assert!(r.is_err(), "the panic reaches the caller");
    assert_eq!(budget(), outer, "budget after the panic");
}

/// D-1362: a tree the walks of the extractors could overflow the stack with is not read.
#[test]
fn a_tree_has_a_depth_limit() {
    let json = arborist_grammars::json::language();
    let powershell = arborist_grammars::powershell::language();
    let n = MAX_DEPTH as usize;
    let nest = |n: usize| "[\n".repeat(n) + &"]".repeat(n);
    // The root and the two levels of the innermost `[ ]`.
    assert_eq!(parse(nest(n - 2).as_bytes(), json, |_| ()), Some(()));
    assert_eq!(too_deep_line(), None);
    assert_eq!(parse(nest(n + 5).as_bytes(), json, |_| ()), None);
    let line = too_deep_line().expect("a line");
    assert!(line.abs_diff(MAX_DEPTH) < 10, "{line}");
    // Another reason, and no old line with it.
    let go = b"package p\n\nfunc A() {\n\tif v, ok := m[\"a\"]; ok {\n\t}\n}\n";
    let golang = arborist_grammars::golang::language();
    assert_eq!(with_budget(2, || parse(go, golang, |_| ())), None);
    assert_eq!(too_deep_line(), None);
    // 15 levels for each `{ }`.
    let src = format!("$x = {}{}", "{".repeat(18_000), "}".repeat(18_000));
    assert_eq!(parse(src.as_bytes(), powershell, |_| ()), None);
    assert_eq!(too_deep_line(), Some(1));
}
