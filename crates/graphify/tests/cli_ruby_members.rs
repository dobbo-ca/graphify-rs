//! D-266 (#562): Ruby constants and `attr_*` names answer a lookup only when nothing else does.

#![allow(clippy::disallowed_methods)] // no graphify-go twin

mod common;

use common::{TempDir, run_in};
use graphify::query::{ask, load};

#[test]
fn a_ruby_member_answers_only_when_nothing_else_does() {
    let d = TempDir::new();
    d.write(
        "a.rb",
        "class Repo\n  LIMIT = 5\n  attr_reader :go\n  attr_reader :only\n  Names = 1\nend\nclass Rate\n  RATE = 2\nend\n",
    );
    d.write(
        "b.rb",
        "def go\n  Repo.new\nend\ndef limit; go; end\ndef names; end\n",
    );
    let run = |args: &[&str]| run_in(d.path(), args, &[]);
    let ok = |args: &[&str]| {
        let r = run(args);
        assert_eq!(r.code, Some(0), "{args:?}: {} {}", r.stdout, r.stderr);
        r.stdout
    };
    ok(&["build", "."]);

    // the names that had an answer keep it
    let out = ok(&["def", "go"]);
    assert!(
        out.starts_with("b.rb:1") && out.lines().count() == 1,
        "{out}"
    );
    let out = ok(&["callers", "go"]);
    assert!(out.contains("b.rb:4  limit()"), "{out}");
    let out = ok(&["explain", "go"]);
    assert!(out.contains("go()"), "{out}");
    let out = ok(&["explain", "limit"]);
    assert!(out.contains("limit()"), "{out}");
    // a prefix, too
    let out = ok(&["explain", "Rep"]);
    assert!(out.contains("Repo") && !out.contains("ambiguous"), "{out}");
    ok(&["path", "limit", "Rat", "--undirected"]);
    ok(&["affected", "names"]);

    // the others now have one
    let out = ok(&["def", "LIMIT"]);
    assert!(out.contains("a.rb:2  LIMIT = 5"), "{out}");
    let out = ok(&["def", "Repo.go"]);
    assert!(out.contains("a.rb:3"), "{out}");
    let out = ok(&["explain", "Repo.only"]);
    assert!(out.contains("Repo.only"), "{out}");
    assert_eq!(ok(&["show", "RATE"]), "a.rb:8-8\n  RATE = 2\n");
    let out = ok(&["callers", "Repo"]);
    assert!(out.contains("b.rb:2  go()"), "{out}");
}

// `ask NAME` keeps the start node it had: a member never ties with it or takes its place.
// A qualified name also seeds its owner after it, as upstream 0.9.133 (#876, compound words).
#[test]
fn ask_does_not_count_a_ruby_member_as_a_tie() {
    let d = TempDir::new();
    d.write(
        "a.rb",
        "module App\n  class Conf\n    STYLE_TO_LINK = 1\n    ONLY_HERE = 2\n    def style_to_link; end\n  end\n  class Other\n    attr_reader :style_to_link\n  end\nend\n",
    );
    let run = |args: &[&str]| run_in(d.path(), args, &[]);
    run(&["build", "."]);
    for q in [
        "style_to_link",
        "App::Conf.style_to_link",
        "where is style_to_link set",
    ] {
        let r = run(&["ask", q]);
        assert_eq!(r.code, Some(0), "{q}: {}", r.stderr);
        assert!(
            r.stdout.contains("Start: ['App::Conf.style_to_link()'")
                && !r.stdout.contains("STYLE_TO_LINK"),
            "{q}: {}",
            r.stdout
        );
    }
    let r = run(&["ask", "ONLY_HERE"]);
    assert!(
        r.stdout.contains("Start: ['App::Conf.ONLY_HERE'] |"),
        "{}",
        r.stdout
    );
}

// The members of a class do not make it a hub that `ask` stops at.
#[test]
fn ruby_members_move_no_ask_answer() {
    let d = TempDir::new();
    let consts: String = (0..60).map(|i| format!("  K{i} = {i}\n")).collect();
    d.write(
        "a.rb",
        &format!(
            "class Conf\n{consts}  attr_reader :only_attr\n  def load_it; end\n  def store_it; end\nend\n"
        ),
    );
    let run = |args: &[&str]| run_in(d.path(), args, &[]);
    run(&["build", "."]);
    for (args, start) in [
        (
            &["ask", "load_it"][..],
            "Start: ['Conf.load_it()'] | 4 nodes",
        ),
        (
            &["ask", "--seed", "load_it", "x"],
            "Start: ['Conf.load_it()'] | 4 nodes",
        ),
        // the whole graph, when nothing else matches or the seed is a member
        (&["ask", "only_attr"], "Start: ['Conf.only_attr'] |"),
        (&["ask", "--seed", "K7", "load_it"], "Start: ['Conf.K7'] |"),
    ] {
        let r = run(args);
        assert!(r.stdout.contains(start), "{args:?}: {}", r.stdout);
    }
    // the MCP `query_graph`
    let g = load(&d.path().join("graphify-out/graph.json")).unwrap();
    let out = ask(&g, "load_it", false, 3, 2000, &[]);
    assert!(out.contains("| 4 nodes"), "{out}");
}

// A name with only substring candidates keeps them, unless a member is spelled exactly so.
#[test]
fn explain_keeps_the_candidates_of_a_class_name() {
    let d = TempDir::new();
    d.write(
        "a.rb",
        "module App\n  module Sched\n    class Poller; end\n    class Manager; end\n  end\n  class Launcher\n    attr_reader :poller, :managers\n  end\nend\n",
    );
    let run = |args: &[&str]| run_in(d.path(), args, &[]);
    run(&["build", "."]);
    for (q, class) in [
        ("Poller", "App::Sched::Poller"),
        ("Manager", "App::Sched::Manager"),
    ] {
        for args in [&["explain", q][..], &["path", q, "App::Launcher"]] {
            let r = run(args);
            assert_eq!(r.code, Some(4), "{args:?}: {}", r.stdout);
            assert!(r.stderr.contains(class), "{args:?}: {}", r.stderr);
        }
    }
    let r = run(&["explain", "poller"]);
    assert!(r.stdout.contains("App::Launcher.poller"), "{}", r.stdout);
}

// A script known only by its shebang makes no member nodes: a lookup could not tell them.
#[test]
fn a_shebang_script_makes_no_member_nodes() {
    let d = TempDir::new();
    d.write(
        "tool",
        "#!/usr/bin/env ruby\nclass Tool\n  attr_reader :go\n  LIMIT = 1\nend\n",
    );
    d.write(
        "lib.rb",
        "class Repo; end\ndef go; end\ndef limit; go; end\n",
    );
    let run = |args: &[&str]| run_in(d.path(), args, &[]);
    run(&["build", "."]);
    assert!(run(&["def", "Tool"]).stdout.contains("tool:2"));
    let r = run(&["callers", "go"]);
    assert!(
        r.stdout.contains("lib.rb:3  limit()"),
        "{}{}",
        r.stdout,
        r.stderr
    );
    assert_eq!(run(&["def", "go"]).stdout.lines().count(), 1);
    for args in [["affected", "go"], ["explain", "go"]] {
        assert_eq!(run(&args).code, Some(0), "{args:?}");
    }
}

// The `defines` lines come last, so they push no method out of the capped list.
#[test]
fn explain_lists_ruby_members_last() {
    let d = TempDir::new();
    let consts: String = (0..30).map(|i| format!("  A{i} = {i}\n")).collect();
    d.write(
        "a.rb",
        &format!("class Conf\n{consts}  def m0; end\n  def m1; end\nend\n"),
    );
    let run = |args: &[&str]| run_in(d.path(), args, &[]);
    run(&["build", "."]);
    let out = run(&["explain", "Conf"]).stdout;
    assert!(out.contains("m0()") && out.contains("m1()"), "{out}");
}
