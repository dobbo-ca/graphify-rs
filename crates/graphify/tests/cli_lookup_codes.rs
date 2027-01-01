//! Exit codes 3 (ambiguous) and 4 (no match) for `query`, `ask`, `explain` and `path`
//! (graphify-rs-0td.17), `ask --seed` (graphify-rs-0td.16), `explain --all`
//! (#492) and the `ask --budget` TRUNCATED notice (graphify-rs-a9n.6).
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
fn ask_ignores_flags_it_does_not_know_as_go_and_upstream_do() {
    // base, Go and upstream `cli.py:2275-2330` ignore these: `--depth`, `--no-tests`, a flag
    // with no value, a valueless flag written with `=`
    let base = go(&fixture(), &["ask", "run"]);
    for extra in [
        vec!["--bogus"],
        vec!["--depth", "3"],
        vec!["--no-tests"],
        vec!["--budget"],
        vec!["--context"],
        vec!["--dfs=1"],
    ] {
        let mut args = vec!["ask", "run"];
        args.extend(&extra);
        let r = go(&fixture(), &args);
        assert_eq!(r.code, Some(0), "{extra:?}: {}", r.stderr);
        if extra != ["--depth", "3"] && extra != ["--dfs=1"] {
            assert_eq!(r.stdout, base.stdout, "{extra:?}");
        }
    }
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
        assert!(r.stdout.contains("Start: ['run()']"), "{}", r.stdout);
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
        r.stdout.contains("Start: ['run()', 'island()']"),
        "{}",
        r.stdout
    );
    assert!(
        r.stdout
            .contains(" nodes found | Unresolved seeds (skipped): ['NoSuchXyz']\n"),
        "{}",
        r.stdout
    );
}

#[test]
fn ask_seed_ambiguous_is_skipped_when_another_seed_resolves() {
    // upstream `serve.py:2044-2058` skips a seed that does not resolve and refuses only when
    // none does: a tie or a substring that matches several nodes is such a seed
    for tie in [".nonce()", "lient"] {
        let r = go(
            &fixture(),
            &["ask", "zzqq", "--seed", "run()", "--seed", tie],
        );
        assert_eq!(r.code, Some(0), "{tie}: {}{}", r.stdout, r.stderr);
        assert!(r.stdout.contains("Start: ['run()']"), "{}", r.stdout);
        assert!(
            r.stdout
                .contains(&format!("| Unresolved seeds (skipped): ['{tie}']")),
            "{}",
            r.stdout
        );
    }
}

#[test]
fn ask_seed_only_ambiguous_exits_4() {
    let r = go(&fixture(), &["ask", "anything", "--seed", ".nonce()"]);
    assert_eq!(r.code, Some(4), "{}", r.stdout);
    assert!(
        r.stdout
            .contains("No unique node match for --seed: .nonce()"),
        "{}",
        r.stdout
    );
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
    // the notice names the budget that shows every node: follow it
    let fit = first
        .split("raise --budget to ")
        .nth(1)
        .and_then(|t| t.split(|c: char| !c.is_ascii_digit()).next())
        .unwrap_or_else(|| panic!("no budget in {first}"));
    let r = go(&d, &["ask", "item0", "--budget", fit]);
    assert!(
        r.stdout.starts_with("[!] TRUNCATED: showing all 40 nodes"),
        "{}",
        r.stdout
    );
}

#[test]
fn ask_budget_notice_names_the_node_only_budget() {
    // the smallest budget that keeps every node line, not the nodes-plus-edges length
    let d = chain(40);
    let r = go(&d, &["ask", "item0", "--budget", "40"]);
    let first = r.stdout.lines().next().unwrap();
    let fit: usize = first
        .split("raise --budget to ")
        .nth(1)
        .and_then(|t| t.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|t| t.parse().ok())
        .unwrap();
    let all = go(&d, &["ask", "item0", "--budget", "100000"]);
    let edges_fit = all.stdout.len().div_ceil(3);
    assert!(fit < edges_fit, "{fit} should be under {edges_fit}");
    let at = go(&d, &["ask", "item0", "--budget", &fit.to_string()]);
    assert!(at.stdout.contains("showing all 40 nodes"), "{}", at.stdout);
    let below = go(&d, &["ask", "item0", "--budget", &(fit - 1).to_string()]);
    assert!(below.stdout.contains(" of 40 nodes"), "{}", below.stdout);
}

#[test]
fn ask_budget_too_small_for_one_line_returns_the_full_answer() {
    // no edge lines were cut: upstream `serve.py:1873-1885` prints `[i] Complete answer ...`
    let r = go(
        &fixture(),
        &["ask", "island", "--budget", "5", "--context", "nothing"],
    );
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    let first = r.stdout.lines().next().unwrap();
    assert!(
        first.starts_with("[i] Complete answer over budget"),
        "{first}"
    );
    assert!(!r.stdout.contains("TRUNCATED"), "{}", r.stdout);
    assert!(!r.stdout.contains("(truncated"), "{}", r.stdout);
    assert!(r.stdout.contains("NODE island()"), "{}", r.stdout);
    assert!(r.stdout.contains("src/d.ts"), "{}", r.stdout);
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
    assert!(capped.stdout.contains("(--all lists all 25)"), "D-383");
    let all = go(&d, &["explain", "hub()", "--all"]);
    assert_eq!(all.code, Some(0), "{}", all.stderr);
    assert_eq!(all.stdout.matches("spoke").count(), 25, "{}", all.stdout);
    assert!(!all.stdout.contains("more connections"), "{}", all.stdout);
}

// ---------------------------------------------------------------- affected (D-047)

#[test]
fn affected_symbol_seed_lists_callers() {
    for seed in ["BetaClient", "src/b.ts::BetaClient", "src/b.ts:BetaClient"] {
        let r = go(&fixture(), &["affected", seed]);
        assert_eq!(r.code, Some(0), "{seed}: {}", r.stderr);
        assert!(r.stdout.contains("changed (1):"), "{seed}: {}", r.stdout);
        assert!(r.stdout.contains("impacted (1):"), "{seed}: {}", r.stdout);
        assert!(r.stdout.contains("run()"), "{seed}: {}", r.stdout);
    }
}

#[test]
fn affected_file_seed_unchanged() {
    let r = go(&fixture(), &["affected", "src/b.ts"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(r.stdout.contains("run()"), "{}", r.stdout);
}

#[test]
fn affected_deleted_file_is_skipped_not_a_symbol() {
    let r = go(&fixture(), &["affected", "src/b.ts", "src/gone.ts"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(r.stdout.contains("run()"), "{}", r.stdout);
}

#[test]
fn affected_ambiguous_exits_3() {
    let r = go(&fixture(), &["affected", ".nonce()"]);
    assert_eq!(r.code, Some(3));
    assert!(r.stderr.contains("ambiguous"), "{}", r.stderr);
}

#[test]
fn affected_not_found_exits_4() {
    let r = go(&fixture(), &["affected", "nosuch"]);
    assert_eq!(r.code, Some(4));
    assert!(r.stderr.contains("not found"), "{}", r.stderr);
}

// ---------------------------------------------------------------- ask: qualified names
// graphify-rs-0gc.65

fn nonce_fixture() -> TempDir {
    let d = TempDir::new();
    graph(
        &d,
        &[
            ("src_a_nonce", "A.nonce()", "src/a.ts", "L2"),
            ("src_b_nonce", "B.nonce()", "src/b.ts", "L2"),
        ],
        &[],
    );
    d
}

#[test]
fn ask_member_name_of_two_nodes_exits_3() {
    let r = go(&nonce_fixture(), &["ask", "nonce"]);
    assert_eq!(r.code, Some(3), "{}", r.stderr);
    assert!(r.stderr.contains("is ambiguous"), "{}", r.stderr);
}

#[test]
fn ask_qualified_name_seeds_one_node() {
    let r = go(&nonce_fixture(), &["ask", "A.nonce()"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(r.stdout.contains("Start: ['A.nonce()'] |"), "{}", r.stdout);
}

/// A chain `alpha - bravo - charlie - delta`: `--depth` and `.graphifyrc` `query_depth` decide
/// how far the traversal from `alpha` reaches (graphify-rs-0gc.64).
fn chain_fixture() -> TempDir {
    let d = TempDir::new();
    graph(
        &d,
        &[
            ("n_alpha", "alpha()", "src/a.ts", "L1"),
            ("n_bravo", "bravo()", "src/b.ts", "L1"),
            ("n_charlie", "charlie()", "src/c.ts", "L1"),
            ("n_delta", "delta()", "src/d.ts", "L1"),
        ],
        &[
            ("n_alpha", "n_bravo", "calls"),
            ("n_bravo", "n_charlie", "calls"),
            ("n_charlie", "n_delta", "calls"),
        ],
    );
    d
}

#[test]
fn ask_depth_flag_widens_and_narrows() {
    let d = chain_fixture();
    let deep = go(&d, &["ask", "alpha", "--depth", "3"]);
    assert!(deep.stdout.contains("delta()"), "{}", deep.stdout);
    let eq = go(&d, &["ask", "alpha", "--depth=3"]);
    assert_eq!(eq.stdout, deep.stdout);
    let shallow = go(&d, &["ask", "alpha", "--depth", "1"]);
    assert!(!shallow.stdout.contains("charlie()"), "{}", shallow.stdout);
    let default = go(&d, &["ask", "alpha"]);
    assert!(default.stdout.contains("charlie()"), "{}", default.stdout);
    assert!(!default.stdout.contains("delta()"), "{}", default.stdout);
}

#[test]
fn ask_depth_out_of_range_errors() {
    let d = chain_fixture();
    for v in ["7", "0", "x"] {
        let r = go(&d, &["ask", "alpha", "--depth", v]);
        assert_eq!(r.code, Some(1), "{v}: {}", r.stdout);
        assert!(
            r.stderr.contains("--depth must be an integer from 1 to 6"),
            "{}",
            r.stderr
        );
    }
}

#[test]
fn ask_graphifyrc_defaults_and_flag_wins() {
    let d = chain_fixture();
    d.write(".graphifyrc", "\u{feff}# ask defaults\nquery_depth = 3\n");
    let rc = go(&d, &["ask", "alpha"]);
    assert!(rc.stdout.contains("delta()"), "{}", rc.stdout);
    let flag = go(&d, &["ask", "alpha", "--depth", "1"]);
    assert!(!flag.stdout.contains("charlie()"), "{}", flag.stdout);
    d.write(".graphifyrc", "query_budget = 1\n");
    let budget = go(&d, &["ask", "alpha"]);
    assert!(
        budget.stdout.contains("the budget is ~1."),
        "{}",
        budget.stdout
    );
    let over = go(&d, &["ask", "alpha", "--budget", "2000"]);
    assert!(!over.stdout.contains("the budget is"), "{}", over.stdout);
}

#[test]
fn ask_graphifyrc_bad_value_warns_and_is_ignored() {
    let d = chain_fixture();
    d.write(".graphifyrc", "query_depth = 9\n");
    let r = go(&d, &["ask", "alpha"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(
        r.stderr.contains("warning: ignoring project settings"),
        "{}",
        r.stderr
    );
    assert!(!r.stdout.contains("delta()"), "{}", r.stdout);
}

#[test]
fn ask_graphifyrc_follows_upstream_graph_root() {
    let d = chain_fixture();
    // a graph outside graphify-out reads the .graphifyrc beside it, not the grandparent's
    d.write(
        "graphify-out/sub/graph.json",
        &std::fs::read_to_string(d.path().join("graphify-out/graph.json")).unwrap(),
    );
    d.write(".graphifyrc", "query_depth = 3\n");
    let g = d.path().join("graphify-out/sub/graph.json");
    let g = g.to_str().unwrap();
    let r = go(&d, &["ask", "alpha", "--graph", g]);
    assert!(!r.stdout.contains("delta()"), "{}{}", r.stdout, r.stderr);
    d.write("graphify-out/sub/.graphifyrc", "query_depth = 3\n");
    let r = go(&d, &["ask", "alpha", "--graph", g]);
    assert!(r.stdout.contains("delta()"), "{}{}", r.stdout, r.stderr);
    // an absolute .graphify_root marker beside the graph wins
    std::fs::remove_file(d.path().join("graphify-out/sub/.graphifyrc")).unwrap();
    d.write(
        "graphify-out/sub/.graphify_root",
        d.path().to_str().unwrap(),
    );
    let r = go(&d, &["ask", "alpha", "--graph", g]);
    assert!(r.stdout.contains("delta()"), "{}{}", r.stdout, r.stderr);
}

/// #1016: a bad or missing value of a flag is an error, not a symbol name or "nothing impacted".
#[test]
fn affected_flags() {
    let t = common::TempDir::new();
    t.write("a.py", "def a():\n    pass\n");
    common::ok_in(t.path(), &["build", "."], &[]);
    for (flags, says) in [
        (&["--depth"][..], "--depth requires a value"),
        (&["--depth="], "--depth requires a value"),
        (&["--relation"], "--relation requires a value"),
        (&["--relation="], "--relation requires a value"),
        (&["--relation", ""], "--relation requires a value"),
        (&["--depth", "0"], "--depth must be >= 1"),
        (&["--depth=-1"], "--depth must be >= 1"),
        (&["--dept=1"], "unknown option --dept=1"),
        // A slash in the value does not make it a deleted file.
        (&["--graph=o/g.json"], "unknown option --graph=o/g.json"),
    ] {
        let args = [&["affected", "a.py"][..], flags].concat();
        let r = common::run_in(t.path(), &args, &[]);
        assert_eq!(r.code, Some(1), "{flags:?}: {}", r.stderr);
        assert!(r.stderr.contains(says), "{flags:?}: {}", r.stderr);
    }
    common::ok_in(t.path(), &["affected", "a.py", "--depth", "1"], &[]);
    common::ok_in(t.path(), &["extract", "a.py"], &[]);
}

/// #1055 (D-1290): a directory as the command, or as the argument of `extract`, is built.
#[test]
fn a_directory_is_built() {
    for args in [
        &["src", "--code-only"][..],
        &["extract", "src", "--code-only"],
        &["build", "src", "--code-only"],
    ] {
        let t = common::TempDir::new();
        t.write("src/a.py", "def a():\n    pass\n");
        let r = common::ok_in(t.path(), args, &[]);
        assert!(r.stdout.contains("built graph: 1 files"), "{}", r.stdout);
        assert!(t.path().join("src/graphify-out/graph.json").is_file());
    }
    // A command name wins over a directory of the same name.
    let t = common::TempDir::new();
    t.write("version/a.py", "def a():\n    pass\n");
    let r = common::ok_in(t.path(), &["version"], &[]);
    assert!(r.stdout.starts_with("graphify "), "{}", r.stdout);
    assert!(!t.path().join("version/graphify-out").exists());
}

/// D-1290: `--code-only` keeps the semantic layer, and is refused with `--semantic`.
#[test]
fn code_only_keeps_the_semantic_layer() {
    let t = common::TempDir::new();
    t.write("a.py", "def a():\n    pass\n");
    t.write("n.md", "# Flux\n");
    t.write(
        "out/graphify-out/.graphify_semantic.json",
        r#"{"n":{"hash":"h","file":"n.md","nodes":[{"id":"concept_flux","label":"Flux","file_type":"concept"}],"edges":[{"source":"n","target":"concept_flux","relation":"mentions","confidence":"INFERRED"}]}}"#,
    );
    let args = ["build", ".", "--out", "out", "--code-only"];
    common::ok_in(t.path(), &args, &[]);
    let graph = std::fs::read_to_string(t.path().join("out/graphify-out/graph.json")).unwrap();
    assert!(graph.contains("concept_flux"), "{graph}");
    let args = [
        "build",
        ".",
        "--code-only",
        "--semantic",
        "--backend",
        "bedrock",
    ];
    let r = common::run_in(t.path(), &args, &[]);
    assert_eq!(r.code, Some(1), "{}", r.stderr);
    assert!(
        r.stderr.contains("cannot be used with --semantic"),
        "{}",
        r.stderr
    );
}
