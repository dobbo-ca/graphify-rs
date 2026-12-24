//! Added tests (plan Task 13, Review Focus 1, R3): non-UTF-8 file names.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

use super::{WORKERS, collect, collect_env, collected, put};
use crate::detect::detect::{Env, collect_files_report_in};
use crate::detect::{collect_files, go_lossy};
use crate::testutil::TempDir;

/// Review Focus 1: a file named `b"\xff.py"` is collected as `"\u{FFFD}.py"` (R3), in the byte
/// order of the original names (`z` 0x7A sorts before 0xFF). macOS (APFS) refuses a name that is
/// not UTF-8, so the test has nothing to walk there.
#[test]
fn non_utf8_file_name_walk() {
    let root = TempDir::new();
    if std::fs::write(root.path().join(OsStr::from_bytes(b"\xff.py")), "x = 1\n").is_err() {
        return; // the filesystem refuses non-UTF-8 names (APFS)
    }
    std::fs::write(root.join("z.py"), "x = 1\n").expect("write");
    let files = collect_files(root.path()).expect("CollectFiles");
    assert_eq!(files, ["z.py", "\u{FFFD}.py"]);
}

/// R3: `go_lossy` gives one U+FFFD per byte Go's `for range` reads as `RuneError` of width 1,
/// and differs from `String::from_utf8_lossy` on a truncated sequence.
#[test]
#[allow(clippy::disallowed_methods)] // from_utf8_lossy: the one call R7 allows, as the contrast
fn go_lossy_rune_by_rune() {
    const CASES: &[(&str, &[u8], &str)] = &[
        ("truncated 2-byte", b"\xc3", "\u{FFFD}"),
        ("truncated 3-byte", b"\xe2\x82\x41", "\u{FFFD}\u{FFFD}A"),
        (
            "truncated 4-byte",
            b"\xf0\x9f\x98",
            "\u{FFFD}\u{FFFD}\u{FFFD}",
        ),
        ("overlong 2-byte", b"\xc0\xaf", "\u{FFFD}\u{FFFD}"),
        (
            "overlong 3-byte",
            b"\xe0\x80\xaf",
            "\u{FFFD}\u{FFFD}\u{FFFD}",
        ),
        ("surrogate", b"\xed\xa0\x80", "\u{FFFD}\u{FFFD}\u{FFFD}"),
        ("lone continuation", b"\x80", "\u{FFFD}"),
        ("ff", b"\xff", "\u{FFFD}"),
        ("valid 2-byte", "é".as_bytes(), "é"),
        ("valid 4-byte", "😀".as_bytes(), "😀"),
    ];
    for &(name, input, want) in CASES {
        assert_eq!(go_lossy(input), want, "{name}");
    }
    assert_ne!(
        go_lossy(b"\xe2\x82\x41"),
        String::from_utf8_lossy(b"\xe2\x82\x41"),
        "go_lossy must replace each bad byte, not each maximal subpart"
    );
}

/// D-331: `.hg` and `.svn` are walked as upstream does, and a submodule's `.git` file does not
/// prune it.
#[test]
fn hg_svn_and_submodules_are_walked() {
    let t = TempDir::new();
    put(t.path(), ".hg/x.go", "package x\n");
    put(t.path(), ".svn/y.go", "package y\n");
    put(t.path(), "sub/.git", "gitdir: ../.git/modules/sub\n");
    put(t.path(), "sub/z.go", "package z\n");
    let got = collected(t.path());
    for f in [".hg/x.go", ".svn/y.go", "sub/z.go"] {
        assert!(got.contains(f), "{f}: {got:?}");
    }
}

/// D-332: what `graphify install --project` writes is left out; the same bare names elsewhere
/// and the project's own `skills/graphify` stay. The walk records what it left out (D-122).
#[test]
fn installed_graphify_files_are_not_indexed() {
    let t = TempDir::new();
    let installed = [
        ".claude/skills/graphify/SKILL.md",
        ".pi/agent/skills/graphify/SKILL.md",
        ".config/kilo/skills/graphify/SKILL.md",
        ".aider/graphify/SKILL.md",
        ".kiro/steering/graphify.md",
        ".opencode/plugins/graphify.js",
    ];
    let own = [
        "docs/graphify.md",
        "src/plugins/graphify.js",
        "skills/graphify/SKILL.md",
        ".claude/skills/mine/SKILL.md",
    ];
    for f in installed.iter().chain(&own) {
        put(t.path(), f, "# x\n");
    }
    let rep = collect_files_report_in(t.path(), WORKERS, &Env::process()).expect("walk");
    let got: BTreeSet<&str> = rep.files.iter().map(String::as_str).collect();
    assert_eq!(got, BTreeSet::from(own), "{:?}", rep.pruned);
    for f in [
        ".kiro/steering/graphify.md",
        ".opencode/plugins/graphify.js",
    ] {
        assert!(rep.pruned.iter().any(|p| p == f), "{f}: {:?}", rep.pruned);
    }
}

/// D-333: only the directory `$GRAPHIFY_OUT` names is pruned, not every one with its base name.
#[test]
fn graphify_out_name_elsewhere_is_source() {
    let t = TempDir::new();
    put(t.path(), "artifacts/gen/a.go", "package a\n");
    put(t.path(), "adapter/gen/b.go", "package b\n");
    let env = Env {
        graphify_out: Some("artifacts/gen".into()),
        ..Env::process()
    };
    assert_eq!(collect_env(t.path(), &env), ["adapter/gen/b.go"]);
}

/// D-334: a symlinked `graphify-out/memory` is scanned when its target is under the root.
#[cfg(unix)]
#[test]
fn symlinked_memory_dir_is_scanned() {
    use std::os::unix::fs::symlink;
    let t = TempDir::new();
    let outside = TempDir::new();
    let root = t.join("repo");
    put(&root, "notes/q.md", "# q\n");
    put(outside.path(), "o.md", "# o\n");
    std::fs::create_dir_all(root.join("graphify-out")).expect("mkdir");
    let memory = root.join("graphify-out/memory");
    symlink(root.join("notes"), &memory).expect("symlink");
    let got = collected(&root);
    assert!(got.contains("graphify-out/memory/q.md"), "{got:?}");
    for bad in [outside.path().to_path_buf(), root.clone()] {
        std::fs::remove_file(&memory).expect("rm");
        symlink(&bad, &memory).expect("symlink");
        assert_eq!(collected(&root), BTreeSet::from(["notes/q.md".to_string()]));
    }
}

/// `git -C dir args` with the machine's own config shut out.
fn run_git(dir: &std::path::Path, args: &[&str]) {
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .status()
        .expect("git")
        .success();
    assert!(ok, "git {args:?}");
}

/// D-335: a `#` comment after whitespace and leading spaces are not part of a pattern.
#[test]
fn inline_comment_and_indent_in_ignore_lines() {
    let t = TempDir::new();
    put(
        t.path(),
        ".graphifyignore",
        "data/  # big data\n   lead/\na#b.go\n\\#c.go\n",
    );
    for f in [
        "data/z.py",
        "lead/y.py",
        "keep/k.py",
        "a#b.go",
        "#c.go",
        "a",
    ] {
        put(t.path(), f, "x = 1\n");
    }
    assert_eq!(
        collected(t.path()),
        BTreeSet::from(["keep/k.py".to_string()])
    );
}

/// D-336: `core.excludesFile` replaces the default file, and ranks below `.gitignore`.
#[test]
fn core_excludes_file_is_honoured() {
    let t = TempDir::new();
    let repo = t.join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir");
    run_git(&repo, &["init", "-q"]);
    run_git(&repo, &["config", "core.excludesFile", "../rules"]);
    put(t.path(), "rules", "a.py\nb.py\n");
    put(t.path(), "cfg/git/ignore", "c.py\n");
    put(&repo, ".gitignore", "!b.py\n");
    for f in ["a.py", "b.py", "c.py"] {
        put(&repo, f, "x = 1\n");
    }
    let env = Env {
        config_home: Some(t.join("cfg")),
        ..Env::process()
    };
    assert_eq!(collect_env(&repo, &env), ["b.py", "c.py"]);
}

/// D-337: git's rules do not drop a tracked file; `.graphifyignore` does. An untracked file
/// beside a tracked one in an ignored directory stays out.
#[test]
fn tracked_files_survive_gitignore() {
    let t = TempDir::new();
    run_git(t.path(), &["init", "-q"]);
    put(t.path(), ".gitignore", "keep.go\ndir/\nno.go\n*.tmp.go\n");
    put(t.path(), ".graphifyignore", "no.go\n");
    for f in [
        "keep.go",
        "dir/sub/x.go",
        "dir/sub/untracked.go",
        "dir/other/y.go",
        "no.go",
        "lib/a.tmp.go",
        "lib/b.tmp.go",
    ] {
        put(t.path(), f, "package x\n");
    }
    run_git(
        t.path(),
        &[
            "add",
            "-f",
            "keep.go",
            "dir/sub/x.go",
            "no.go",
            "lib/a.tmp.go",
        ],
    );
    assert_eq!(
        collect(t.path()),
        ["dir/sub/x.go", "keep.go", "lib/a.tmp.go"]
    );
    // A root below the repository's: the index paths are relative to it.
    assert_eq!(collect(&t.join("lib")), ["a.tmp.go"]);
}
