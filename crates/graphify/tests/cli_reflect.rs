//! `reflect` (#356, upstream `reflect.py`): LESSONS.md, the `.graphify_learning.json` overlay and
//! its readers (`explain`, `ask`, GRAPH_REPORT.md).

mod common;

use std::path::Path;

use common::{Run, TempDir, run_in, write};

fn go(cwd: &Path, args: &[&str]) -> Run {
    let r = run_in(cwd, args, &[]);
    assert_eq!(r.code, Some(0), "{args:?}: stderr {:?}", r.stderr);
    r
}

fn read(dir: &TempDir, rel: &str) -> String {
    std::fs::read_to_string(dir.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
}

fn memory(dir: &TempDir, name: &str, date: &str, outcome: &str, nodes: &str) {
    write(
        &dir.join(&format!("graphify-out/memory/{name}.md")),
        &format!(
            "---\ndate: \"{date}\"\nquestion: \"{name} \\\"q\\\"\"\noutcome: \"{outcome}\"\ncorrection: \"use x\"\nsource_nodes: [{nodes}]\n---\n"
        ),
    );
}

#[test]
fn reflect_writes_lessons_overlay_and_readers_show_it() {
    let dir = TempDir::new();
    let cwd = dir.path();
    write(
        &dir.join("m.py"),
        "def Foo():\n    pass\n\ndef bar():\n    Foo()\n\ndef baz():\n    bar()\n",
    );
    go(cwd, &["build", "."]);
    for q in ["q1", "q2"] {
        go(
            cwd,
            &[
                "save-result",
                "--question",
                q,
                "--answer",
                "a",
                "--outcome",
                "useful",
                "--nodes",
                "Foo()",
                "gone()",
            ],
        );
    }
    // bar: an old useful outweighed by a new dead end. baz: seen once.
    memory(&dir, "old", "2020-01-01T00:00:00Z", "useful", "\"bar()\"");
    memory(
        &dir,
        "new",
        "2999-01-01T00:00:00.5+00:00",
        "dead_end",
        "\"bar()\"",
    );
    memory(&dir, "once", "2999-01-01", "useful", "\"baz()\"");
    memory(&dir, "fix", "", "corrected", "");

    let r = go(cwd, &["reflect"]);
    assert_eq!(
        r.stdout,
        "Reflected 6 memories (4 useful, 1 dead ends, 1 corrected) -> graphify-out/reflections/LESSONS.md\n"
    );
    let md = read(&dir, "graphify-out/reflections/LESSONS.md");
    for want in [
        "from 6 session memories",
        "- 4 useful · 1 dead ends · 1 corrected · 0 unmarked",
        "corroborated by ≥2 useful results; start here.\n\n- `Foo()` (2× useful)\n",
        "- `baz()` (1× useful)",
        "- `bar()` — 1× useful, 1× dead end/corrected → recency leans **dead end** (latest 2999-01-01)",
        "- \"new \"q\"\" — `bar()`",
        "- \"fix \"q\"\" → use x",
        "## By topic\n\n### ",
    ] {
        assert!(md.contains(want), "LESSONS.md lacks {want:?}:\n{md}");
    }
    assert!(
        !md.contains("gone()"),
        "a cited node not in the graph:\n{md}"
    );

    let side = read(&dir, "graphify-out/.graphify_learning.json");
    for want in [
        "\"status\": \"preferred\"",
        "\"verdict\": \"dead end\"",
        "\"q\": \"q2\"",
    ] {
        assert!(side.contains(want), "overlay lacks {want:?}:\n{side}");
    }

    let r = go(cwd, &["explain", "Foo()"]);
    assert!(
        r.stdout
            .contains("  m.py L1\n  Lesson: preferred source (start here) — 2 useful, score="),
        "{}",
        r.stdout
    );
    let r = go(cwd, &["explain", "bar()"]);
    assert!(
        r.stdout
            .contains("  Lesson: contested (useful 1 / dead-end 1)\n"),
        "{}",
        r.stdout
    );
    let r = go(cwd, &["explain", "baz()"]);
    assert!(
        r.stdout
            .contains("  Lesson: tentative — 1 useful, score=1.0\n"),
        "{}",
        r.stdout
    );
    let r = go(cwd, &["ask", "Foo"]);
    assert!(r.stdout.contains(" learning=preferred]"), "{}", r.stdout);

    let r = go(cwd, &["reflect", "--if-stale"]);
    assert!(
        r.stdout.starts_with("Lessons already up to date -> "),
        "{}",
        r.stdout
    );

    // The report picks the overlay up on the next update; the changed file marks it stale.
    write(
        &dir.join("m.py"),
        "def Foo():\n    return 1\n\ndef bar():\n    Foo()\n\ndef baz():\n    bar()\n",
    );
    go(cwd, &["update", "."]);
    let report = read(&dir, "graphify-out/GRAPH_REPORT.md");
    for want in [
        "\n## Work-memory lessons\n\n**Preferred sources**",
        "- `Foo()` (2× useful, score=",
        " _(code changed — re-verify)_\n",
        "- \"new \"q\"\" -> `bar()`",
    ] {
        assert!(report.contains(want), "report lacks {want:?}:\n{report}");
    }
    let r = go(cwd, &["explain", "Foo()"]);
    assert!(
        r.stdout.contains(" [code changed since — re-verify]\n"),
        "{}",
        r.stdout
    );
    let r = go(cwd, &["ask", "Foo"]);
    assert!(
        r.stdout.contains(" learning=preferred:stale]"),
        "{}",
        r.stdout
    );

    // Flags: one result is enough to prefer.
    go(
        cwd,
        &[
            "reflect",
            "--min-corroboration=1",
            "--half-life-days",
            "0",
            "--out",
            "l.md",
        ],
    );
    assert!(read(&dir, "l.md").contains("- `baz()` (1× useful)"));
    assert!(!read(&dir, "l.md").contains("**Tentative**"));
}

#[test]
fn reflect_without_graph_or_memory() {
    let dir = TempDir::new();
    go(dir.path(), &["reflect"]);
    let md = read(&dir, "graphify-out/reflections/LESSONS.md");
    assert!(
        md.ends_with("## Lessons\n\n_No marked outcomes yet._\n"),
        "{md}"
    );
    assert!(!dir.join("graphify-out/.graphify_learning.json").exists());
}
