//! `reflect` (#356, upstream `reflect.py`): LESSONS.md, the `.graphify_learning.json` overlay and
//! its readers (`explain`, `ask`, GRAPH_REPORT.md).

mod common;

use std::path::Path;

use common::{Run, TempDir, git, ok_in, run_in, s, write};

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

#[cfg(unix)]
#[test]
fn reflect_ignores_a_symlinked_memory_doc() {
    let dir = TempDir::new();
    memory(&dir, "real", "2999-01-01", "useful", "");
    let outside = dir.join("outside.md");
    std::fs::rename(dir.join("graphify-out/memory/real.md"), &outside).unwrap();
    memory(&dir, "kept", "2999-01-01", "useful", "");
    std::os::unix::fs::symlink(&outside, dir.join("graphify-out/memory/link.md")).unwrap();
    let r = go(dir.path(), &["reflect"]);
    assert!(r.stdout.starts_with("Reflected 1 memories"), "{}", r.stdout);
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

/// D-660: a line break in a saved question cannot start a heading in GRAPH_REPORT.md.
#[test]
fn report_dead_end_question_is_one_line() {
    let dir = TempDir::new();
    let cwd = dir.path();
    write(&dir.join("m.py"), "def Foo():\n    pass\n");
    go(
        cwd,
        &[
            "save-result",
            "--question",
            "q\n## Injected\n- x",
            "--answer",
            "a",
            "--outcome",
            "dead_end",
        ],
    );
    go(cwd, &["build", "."]);
    let report = read(&dir, "graphify-out/GRAPH_REPORT.md");
    assert!(report.contains("- \"q ## Injected - x\""), "{report}");
}

#[test]
fn reflect_with_graphify_out_reads_what_save_result_wrote() {
    let dir = TempDir::new();
    let cwd = dir.path();
    let env = [("GRAPHIFY_OUT", "gout")];
    let go = |args: &[&str]| ok_in(cwd, args, &env);
    write(&dir.join("m.py"), "def Foo():\n    pass\n");
    go(&["build", "."]);
    for (q, outcome) in [("q1", "useful"), ("q2", "useful"), ("q3", "dead_end")] {
        go(&[
            "save-result",
            "--question",
            q,
            "--answer",
            "a",
            "--outcome",
            outcome,
            "--nodes",
            "Foo()",
        ]);
    }
    let r = go(&["reflect"]);
    assert_eq!(
        r.stdout,
        "Reflected 3 memories (2 useful, 1 dead ends, 0 corrected) -> gout/reflections/LESSONS.md\n"
    );
    let r = go(&["explain", "Foo()"]);
    assert!(r.stdout.contains("\n  Lesson: "), "{}", r.stdout);
    write(&dir.join("m.py"), "def Foo():\n    return 1\n");
    go(&["update", "."]);
    let report = read(&dir, "gout/GRAPH_REPORT.md");
    assert!(report.contains("- \"q3\" -> `Foo()`"), "{report}");
    git(cwd, &["init", "-q"]);
    go(&["hook", "install"]);
    let hook = read(&dir, ".git/hooks/post-commit");
    assert!(hook.contains("ls graphify-out/memory/*.md"), "{hook}");
}

#[test]
fn update_marks_stale_against_the_tree_it_scanned() {
    let dir = TempDir::new();
    let cwd = dir.path();
    let src = "def Foo():\n    pass\n";
    write(&dir.join("m.py"), src);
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
            ],
        );
    }
    go(cwd, &["reflect"]);
    // A copied project: the marker still names the tree it was copied from.
    let old = TempDir::new();
    write(&old.join("m.py"), src);
    write(
        &dir.join("graphify-out/.graphify_root"),
        &format!("{}\n", s(old.path())),
    );
    write(&dir.join("m.py"), "def Foo():\n    return 1\n");
    go(cwd, &["update", "."]);
    let report = read(&dir, "graphify-out/GRAPH_REPORT.md");
    assert!(report.contains(" _(code changed — re-verify)_"), "{report}");
}

/// A write that fails (here: a file size limit) leaves no partial LESSONS.md for `--if-stale` to
/// take as current.
#[cfg(unix)]
#[test]
fn reflect_if_stale_repairs_a_failed_write() {
    let dir = TempDir::new();
    for i in 0..40 {
        memory(&dir, &format!("question{i}"), "2999-01-01", "dead_end", "");
    }
    let cmd = common::graphify(&["reflect"]);
    let out = std::process::Command::new("sh")
        .args(["-c", "trap '' XFSZ; ulimit -f 1; exec \"$@\"", "sh"])
        .arg(cmd.get_program())
        .args(cmd.get_args())
        .current_dir(dir.path())
        .output()
        .expect("run sh");
    assert_eq!(out.status.code(), Some(1), "{out:?}");

    let r = go(dir.path(), &["reflect", "--if-stale"]);
    let md = read(&dir, "graphify-out/reflections/LESSONS.md");
    assert!(
        md.contains("- 0 useful · 40 dead ends") && md.contains("question39"),
        "{}{md}",
        r.stdout
    );
}

/// The rename keeps the mode of the files it replaces, and new ones follow the umask.
#[cfg(unix)]
#[test]
fn reflect_keeps_modes_and_follows_the_umask() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new();
    write(&dir.join("m.py"), "def foo():\n    pass\n");
    go(dir.path(), &["build", "."]);
    memory(&dir, "q", "2999-01-01", "useful", "\"foo()\"");
    let files = [
        "graphify-out/reflections/LESSONS.md",
        "graphify-out/.graphify_learning.json",
    ];
    let reflect = |umask: &str| {
        let cmd = common::graphify(&["reflect"]);
        let out = std::process::Command::new("sh")
            .args(["-c", &format!("umask {umask}; exec \"$@\""), "sh"])
            .arg(cmd.get_program())
            .args(cmd.get_args())
            .current_dir(dir.path())
            .output()
            .expect("run sh");
        assert!(out.status.success(), "{out:?}");
        files.map(|f| {
            let m = std::fs::metadata(dir.join(f)).expect(f);
            m.permissions().mode() & 0o777
        })
    };
    assert_eq!(reflect("077"), [0o600; 2], "new, private umask");
    assert_eq!(reflect("022"), [0o600; 2], "existing");
    for f in files {
        std::fs::remove_file(dir.join(f)).expect(f);
    }
    assert_eq!(reflect("022"), [0o644; 2], "new");
}
