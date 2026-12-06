//! Exit codes 3 (ambiguous) and 4 (no match) for `query`, `ask`, `explain` and `path`
//! (graphify-rs-0td.17), `ask --seed` (graphify-rs-0td.16), `explain --all`
//! (graphify-rs-0td.78) and the `ask --budget` TRUNCATED notice (graphify-rs-a9n.6).
//! Ported from upstream graphify 0.9.127 `tests/test_lookup_exit_codes.py`; the `--budget`
//! notice is `graphify/serve.py:1836`. graphify-go exits 1 (or 0 for `ask` and `query`) here.

#![allow(clippy::disallowed_methods)] // no graphify-go twin for the new flags

mod common;

use common::{Run, TempDir, run_in};

fn graph(d: &TempDir, nodes: &[(&str, &str, &str, &str)], links: &[(&str, &str, &str)]) {
    let ns: Vec<String> = nodes
        .iter()
        .map(|(id, label, file, loc)| {
            format!(
                r#"{{"id":"{id}","label":"{label}","file_type":"code","source_file":"{file}","source_location":"{loc}"}}"#
            )
        })
        .collect();
    let ls: Vec<String> = links
        .iter()
        .map(|(s, t, r)| {
            format!(
                r#"{{"source":"{s}","target":"{t}","relation":"{r}","confidence":"EXTRACTED"}}"#
            )
        })
        .collect();
    d.write(
        "graphify-out/graph.json",
        &format!(
            r#"{{"directed":false,"multigraph":false,"graph":{{}},"nodes":[{}],"links":[{}]}}"#,
            ns.join(","),
            ls.join(",")
        ),
    );
}

fn fixture() -> TempDir {
    let d = TempDir::new();
    graph(
        &d,
        &[
            ("src_a_alphaclient", "AlphaClient", "src/a.ts", "L1"),
            ("src_a_alphaclient_nonce", ".nonce()", "src/a.ts", "L2"),
            ("src_b_betaclient", "BetaClient", "src/b.ts", "L1"),
            ("src_b_betaclient_nonce", ".nonce()", "src/b.ts", "L2"),
            ("src_c_run", "run()", "src/c.ts", "L1"),
            ("src_d_island", "island()", "src/d.ts", "L1"),
        ],
        &[
            ("src_c_run", "src_b_betaclient", "calls"),
            ("src_b_betaclient", "src_b_betaclient_nonce", "method"),
            ("src_a_alphaclient", "src_a_alphaclient_nonce", "method"),
        ],
    );
    d
}

fn go(d: &TempDir, args: &[&str]) -> Run {
    run_in(d.path(), args, &[])
}

// ---------------------------------------------------------------- explain

#[test]
fn explain_answer_exits_zero() {
    let r = go(&fixture(), &["explain", "run()"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
}

#[test]
fn explain_ambiguous_exits_3() {
    let r = go(&fixture(), &["explain", ".nonce()"]);
    assert_eq!(r.code, Some(3));
    assert!(r.stderr.contains("is ambiguous"), "{}", r.stderr);
}

#[test]
fn explain_miss_exits_4() {
    for label in ["NoSuchSymbolXyz", "src/a.ts::NotThere"] {
        let r = go(&fixture(), &["explain", label]);
        assert_eq!(r.code, Some(4), "{label}");
        assert!(r.stderr.contains("no node matching"), "{}", r.stderr);
    }
}

// ---------------------------------------------------------------- path

#[test]
fn path_ambiguous_endpoint_exits_3() {
    let r = go(&fixture(), &["path", "run()", ".nonce()"]);
    assert_eq!(r.code, Some(3), "{}", r.stderr);
    assert!(r.stderr.contains("is ambiguous"), "{}", r.stderr);
}

#[test]
fn path_same_node_at_both_ends_exits_3() {
    let r = go(&fixture(), &["path", "run()", "src_c_run"]);
    assert_eq!(r.code, Some(3), "{}", r.stderr);
}

#[test]
fn path_missing_endpoint_exits_4() {
    for end in ["NoSuchSymbolXyz", "src/a.ts::NotThere"] {
        let r = go(&fixture(), &["path", "run()", end]);
        assert_eq!(r.code, Some(4), "{end}: {}", r.stderr);
        assert!(!r.stdout.contains("-->"), "{}", r.stdout);
    }
}

// ---------------------------------------------------------------- query, ask

#[test]
fn query_without_a_match_exits_4() {
    let r = go(&fixture(), &["query", "zzqqxx"]);
    assert_eq!(r.code, Some(4));
    assert_eq!(r.stdout, "no matches\n");
    assert_eq!(go(&fixture(), &["query", "run"]).code, Some(0));
}

#[test]
fn ask_without_a_match_exits_4() {
    let r = go(&fixture(), &["ask", "zzqqxx"]);
    assert_eq!(r.code, Some(4));
    assert_eq!(r.stdout, "No matching nodes found.\n");
    assert_eq!(go(&fixture(), &["ask", "run"]).code, Some(0));
}

#[test]
fn ask_unknown_flag_is_an_error() {
    let r = go(&fixture(), &["ask", "run", "--bogus"]);
    assert_eq!(r.code, Some(1));
    assert!(r.stderr.contains("unknown flag --bogus"), "{}", r.stderr);
}

// ---------------------------------------------------------------- ask --seed

#[test]
fn ask_seed_starts_the_traversal_at_the_node() {
    // The question matches nothing; the seed alone starts the walk.
    for args in [
        ["ask", "zzqq", "--seed", "run()"],
        ["ask", "zzqq", "--seed=run()", ""],
    ] {
        let args: Vec<&str> = args.iter().copied().filter(|a| !a.is_empty()).collect();
        let r = go(&fixture(), &args);
        assert_eq!(r.code, Some(0), "{args:?}: {}", r.stderr);
        assert!(r.stdout.contains("Start: [run()]"), "{}", r.stdout);
        assert!(r.stdout.contains("BetaClient"), "{}", r.stdout);
    }
}

#[test]
fn ask_seed_is_repeatable_and_reports_the_unresolved_ones() {
    let r = go(
        &fixture(),
        &[
            "ask",
            "zzqq",
            "--seed",
            "run()",
            "--seed",
            "island()",
            "--seed",
            "NoSuchXyz",
        ],
    );
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(
        r.stdout.contains("Start: [run(), island()]"),
        "{}",
        r.stdout
    );
    assert!(
        r.stdout.contains("Unresolved seeds (skipped): [NoSuchXyz]"),
        "{}",
        r.stdout
    );
}

#[test]
fn ask_seed_ambiguous_exits_3() {
    let r = go(&fixture(), &["ask", "anything", "--seed", ".nonce()"]);
    assert_eq!(r.code, Some(3), "{}", r.stdout);
    assert!(r.stderr.contains("is ambiguous"), "{}", r.stderr);
}

#[test]
fn ask_seed_nothing_resolves_exits_4() {
    let r = go(
        &fixture(),
        &["ask", "anything", "--seed", "NoSuchSymbolXyz"],
    );
    assert_eq!(r.code, Some(4));
    assert!(
        r.stdout
            .contains("No unique node match for --seed: NoSuchSymbolXyz"),
        "{}",
        r.stdout
    );
}

#[test]
fn ask_seed_without_a_value_is_an_error() {
    let r = go(&fixture(), &["ask", "anything", "--seed"]);
    assert_eq!(r.code, Some(1));
    assert!(
        r.stderr
            .contains("--seed needs a value (node id, label or file path)"),
        "{}",
        r.stderr
    );
}

// ---------------------------------------------------------------- ask --budget

fn chain(n: usize) -> TempDir {
    let d = TempDir::new();
    let owned: Vec<(String, String, String)> = (0..n)
        .map(|i| {
            (
                format!("n{i}"),
                format!("item{i}()"),
                format!("src/f{i}.go"),
            )
        })
        .collect();
    let nodes: Vec<(&str, &str, &str, &str)> = owned
        .iter()
        .map(|(i, l, f)| (i.as_str(), l.as_str(), f.as_str(), "L1"))
        .collect();
    let links: Vec<(&str, &str, &str)> = (1..n)
        .map(|i| (owned[0].0.as_str(), owned[i].0.as_str(), "calls"))
        .collect();
    graph(&d, &nodes, &links);
    d
}

#[test]
fn ask_budget_cut_says_so_and_names_the_budget_that_fits() {
    let d = chain(40);
    let r = go(&d, &["ask", "item0", "--budget", "40"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    let first = r.stdout.lines().next().unwrap();
    assert!(first.starts_with("[!] TRUNCATED: showing "), "{first}");
    assert!(first.contains(" nodes (~40-token budget)"), "{first}");
    assert_eq!(
        r.stdout.lines().nth(1),
        Some(""),
        "a blank line ends the notice"
    );
    // the notice names the budget that shows everything: follow it
    let fit = first
        .split("raise --budget to ")
        .nth(1)
        .and_then(|t| t.split(|c: char| !c.is_ascii_digit()).next())
        .unwrap_or_else(|| panic!("no budget in {first}"));
    let r = go(&d, &["ask", "item0", "--budget", fit]);
    assert!(!r.stdout.contains("TRUNCATED"), "{}", r.stdout);
    assert!(!r.stdout.contains("(truncated"), "{}", r.stdout);
}

#[test]
fn ask_within_budget_has_no_notice() {
    let r = go(&chain(5), &["ask", "item0"]);
    assert!(!r.stdout.contains("TRUNCATED"), "{}", r.stdout);
}

// ---------------------------------------------------------------- explain --all

fn hub(n: usize) -> TempDir {
    let d = TempDir::new();
    let mut owned: Vec<(String, String, String)> =
        vec![("hub".into(), "hub()".into(), "src/hub.go".into())];
    owned.extend((0..n).map(|i| {
        (
            format!("s{i}"),
            format!("spoke{i}()"),
            format!("src/s{i}.go"),
        )
    }));
    let nodes: Vec<(&str, &str, &str, &str)> = owned
        .iter()
        .map(|(i, l, f)| (i.as_str(), l.as_str(), f.as_str(), "L1"))
        .collect();
    let links: Vec<(&str, &str, &str)> = (0..n)
        .map(|i| ("hub", owned[i + 1].0.as_str(), "calls"))
        .collect();
    graph(&d, &nodes, &links);
    d
}

#[test]
fn explain_caps_at_20_connections_and_all_lifts_the_cap() {
    let d = hub(25);
    let capped = go(&d, &["explain", "hub()"]);
    assert!(
        capped.stdout.contains("5 more connections"),
        "{}",
        capped.stdout
    );
    assert!(!capped.stdout.contains("--all"), "default output is Go's");
    let all = go(&d, &["explain", "hub()", "--all"]);
    assert_eq!(all.code, Some(0), "{}", all.stderr);
    assert_eq!(all.stdout.matches("spoke").count(), 25, "{}", all.stdout);
    assert!(!all.stdout.contains("more connections"), "{}", all.stdout);
}
