//! `--ref <rev>`: lookups for another git revision without a checkout (graphify-rs-a9n.5).
//! The graph of the revision is built once in a temporary worktree and cached under
//! `graphify-out/refs/<sha>/`. Agents ran many `git grep ... origin/main` lookups instead.
//! Neither upstream 0.9.127 nor graphify-go has it.

#![allow(clippy::disallowed_methods)] // no graphify-go twin

mod common;

use std::path::Path;
use std::process::Command;

use common::{COMMIT, Run, TempDir, git, run_in};

const V1: &str = "package a\n\nfunc Old() int { return 1 }\n\nfunc Use() int { return Old() }\n";
const V2: &str = "package a\n\nfunc New() int { return 1 }\n\nfunc Use() int { return New() }\n";

/// A repository with two commits (`Old` at HEAD~1, `New` at HEAD) and a dirty working tree.
fn repo() -> TempDir {
    let d = TempDir::new();
    git(d.path(), &["init", "-q"]);
    // `git commit` detaches `git maintenance run --auto`, and since git 2.52 or so that runs
    // `worktree prune`: it could empty a linked `.git/worktrees` that a test makes right after.
    git(d.path(), &["config", "maintenance.auto", "false"]);
    d.write("a.go", V1);
    git(d.path(), &["add", "."]);
    let mut c = COMMIT.to_vec();
    c.extend(["-m", "v1"]);
    git(d.path(), &c);
    d.write("a.go", V2);
    git(d.path(), &["add", "."]);
    let mut c = COMMIT.to_vec();
    c.extend(["-m", "v2"]);
    git(d.path(), &c);
    d.write("a.go", "package a\n\n// uncommitted\nfunc Dirty() {}\n");
    d
}

fn go(d: &TempDir, args: &[&str]) -> Run {
    run_in(d.path(), args, &[])
}

fn sha(d: &Path, rev: &str) -> String {
    let o = Command::new("git")
        .args(["-C"])
        .arg(d)
        .args(["rev-parse", rev])
        .output()
        .unwrap();
    String::from_utf8(o.stdout).unwrap().trim().to_string()
}

#[test]
fn def_answers_for_another_revision_without_touching_the_checkout() {
    let d = repo();
    let r = go(&d, &["def", "Old", "--ref", "HEAD~1"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert_eq!(r.stdout, "a.go:3  func Old() int { return 1 }\n");
    assert_eq!(go(&d, &["def", "Old", "--ref", "HEAD"]).code, Some(4));
    assert_eq!(
        go(&d, &["def", "New", "--ref", "HEAD"]).stdout,
        "a.go:3  func New() int { return 1 }\n"
    );
    // the dirty working tree was neither read nor changed, and no worktree is left behind
    assert_eq!(
        common::read(&d.join("a.go")),
        "package a\n\n// uncommitted\nfunc Dirty() {}\n"
    );
    let wt = Command::new("git")
        .args(["-C"])
        .arg(d.path())
        .args(["worktree", "list"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8(wt.stdout).unwrap().lines().count(), 1);
    assert!(
        !d.join("graphify-out/graph.json").exists(),
        "no current graph needed"
    );
}

#[test]
fn the_graph_of_a_revision_is_built_once_and_cached_by_sha() {
    let d = repo();
    let first = go(&d, &["def", "Old", "--ref", "HEAD~1"]);
    assert!(
        first.stderr.contains("building graph for HEAD~1"),
        "{}",
        first.stderr
    );
    let cached = d.join(&format!(
        "graphify-out/refs/{}/top/graph.json",
        sha(d.path(), "HEAD~1")
    ));
    assert!(cached.exists(), "{}", cached.display());
    let second = go(&d, &["def", "Old", "--ref", "HEAD~1"]);
    assert_eq!(second.stdout, first.stdout);
    assert!(!second.stderr.contains("building"), "{}", second.stderr);
    // the same commit by another name reuses the cache
    let by_sha = go(&d, &["def", "Old", "--ref", &sha(d.path(), "HEAD~1")]);
    assert!(!by_sha.stderr.contains("building"), "{}", by_sha.stderr);
}

#[test]
fn show_and_callers_read_the_revision_not_the_working_tree() {
    let d = repo();
    let r = go(&d, &["show", "Old", "--ref", "HEAD~1"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(r.stdout.starts_with("a.go:3-"), "{}", r.stdout);
    assert!(
        r.stdout.contains("func Old() int { return 1 }"),
        "{}",
        r.stdout
    );
    let r = go(&d, &["callers", "Old", "--ref", "HEAD~1"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(r.stdout.contains("a.go:5  Use()"), "{}", r.stdout);
    assert!(r.stdout.contains("git grep agrees"), "{}", r.stdout);
}

#[test]
fn query_takes_ref_too() {
    let d = repo();
    let r = go(&d, &["query", "^Old", "--ref", "HEAD~1"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(r.stdout.contains("Old()"), "{}", r.stdout);
}

#[test]
fn a_bad_revision_or_a_graph_path_with_ref_is_an_error() {
    let d = repo();
    let r = go(&d, &["def", "Old", "--ref", "no-such-rev"]);
    assert_eq!(r.code, Some(1));
    assert!(
        r.stderr.contains("--ref: unknown revision no-such-rev"),
        "{}",
        r.stderr
    );
    let r = go(
        &d,
        &[
            "def",
            "Old",
            "--ref",
            "HEAD",
            "--graph",
            "graphify-out/graph.json",
        ],
    );
    assert_eq!(r.code, Some(1));
    assert!(r.stderr.contains("--ref and --graph"), "{}", r.stderr);
    let r = go(&d, &["def", "Old", "--ref"]);
    assert_eq!(r.code, Some(1));
    assert!(r.stderr.contains("--ref needs a value"), "{}", r.stderr);
}

#[test]
fn ref_outside_a_git_repository_is_an_error() {
    let d = TempDir::new();
    let r = go(&d, &["def", "Old", "--ref", "HEAD"]);
    assert_eq!(r.code, Some(1));
    assert!(
        r.stderr.contains("--ref needs a git repository"),
        "{}",
        r.stderr
    );
}

// ---------------------------------------------------------------- review of #212

fn exe(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn ref_runs_no_hook_and_leaves_the_current_graph_alone() {
    let d = repo();
    // a local hooksPath beats a global one, so a global setting cannot hide a regression
    git(d.path(), &["config", "core.hooksPath", ".git/hooks"]);
    let marker = TempDir::new();
    let mark = marker.join("hook-ran");
    exe(
        &d.join(".git/hooks/post-checkout"),
        &format!("#!/bin/sh\necho ran >> {}\n", mark.display()),
    );
    // a current graph, in a GRAPHIFY_OUT a hook would write to
    let out = marker.join("out");
    let env = [("GRAPHIFY_OUT", out.to_str().unwrap())];
    assert_eq!(run_in(d.path(), &["build", "."], &env).code, Some(0));
    let before = std::fs::read(out.join("graph.json")).unwrap();
    let r = run_in(d.path(), &["def", "Old", "--ref", "HEAD~1"], &env);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(!mark.exists(), "post-checkout ran");
    assert_eq!(std::fs::read(out.join("graph.json")).unwrap(), before);
    assert_eq!(run_in(d.path(), &["def", "Dirty"], &env).code, Some(0));
}

#[cfg(unix)]
#[test]
fn ref_runs_no_smudge_filter() {
    // git-lfs is a smudge filter named lfs: it must not run (it would download)
    let d = TempDir::new();
    git(d.path(), &["init", "-q"]);
    d.write(".gitattributes", "*.bin filter=lfs\n");
    d.write("big.bin", "data\n");
    d.write("a.go", V1);
    let marker = TempDir::new();
    let mark = marker.join("smudged");
    git(d.path(), &["config", "filter.lfs.clean", "cat"]);
    git(
        d.path(),
        &[
            "config",
            "filter.lfs.smudge",
            &format!("touch {}; cat", mark.display()),
        ],
    );
    git(d.path(), &["add", "."]);
    let mut c = COMMIT.to_vec();
    c.extend(["-m", "v1"]);
    git(d.path(), &c);
    let r = go(&d, &["def", "Old", "--ref", "HEAD"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(!mark.exists(), "the smudge filter ran");
}

#[cfg(unix)]
#[test]
fn ref_removes_a_checkout_an_interrupted_run_left() {
    let d = repo();
    // a dead pid that differs per test run, so a leftover of a failed run cannot collide
    let stale = std::env::temp_dir().join(format!(
        "graphify-ref-deadbeef0000-{}",
        4_000_000_000u32 - std::process::id()
    ));
    // Made in one rename: the `--ref` of a parallel test removes any dead run's directory.
    let made = TempDir::new();
    made.write("checkout/a.go", V1);
    std::fs::rename(made.join("checkout"), &stale).unwrap();
    // A run in another PID namespace: its pid names no process here, but it holds its lock.
    let locked = std::env::temp_dir().join(format!(
        "graphify-ref-deadbeef0001-{}",
        4_000_000_000u32 - std::process::id()
    ));
    std::fs::create_dir(made.join("live")).unwrap();
    let lock = std::fs::File::open(made.join("live")).unwrap();
    lock.try_lock().unwrap();
    std::fs::rename(made.join("live"), &locked).unwrap();
    let r = go(&d, &["def", "Old", "--ref", "HEAD~1"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(!stale.exists());
    assert!(
        std::fs::remove_dir(&locked).is_ok(),
        "the live checkout is gone"
    );
}

/// A liveness check that cannot run is no proof that the other run is dead.
#[cfg(unix)]
#[test]
fn ref_keeps_the_checkout_of_a_live_run_without_a_kill_program() {
    let d = repo();
    let t = TempDir::new();
    let path = std::env::var_os("PATH").unwrap();
    let git = std::env::split_paths(&path)
        .map(|p| p.join("git"))
        .find(|p| p.is_file())
        .unwrap();
    std::fs::create_dir(t.join("bin")).unwrap();
    std::os::unix::fs::symlink(git, t.join("bin/git")).unwrap();
    // this process is alive
    let live = format!("tmp/graphify-ref-deadbeef0000-{}", std::process::id());
    t.write(&format!("{live}/a.go"), V1);
    let r = run_in(
        d.path(),
        &["def", "Old", "--ref", "HEAD~1"],
        &[
            ("PATH", t.join("bin").to_str().unwrap()),
            ("TMPDIR", t.join("tmp").to_str().unwrap()),
        ],
    );
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(t.join(&live).join("a.go").exists());
}

#[test]
fn a_directory_that_is_not_in_the_revision_is_named() {
    let d = repo();
    d.write("newdir/n.go", "package n\n\nfunc N() {}\n");
    git(d.path(), &["add", "."]);
    let mut c = COMMIT.to_vec();
    c.extend(["-m", "v3"]);
    git(d.path(), &c);
    let r = run_in(&d.join("newdir"), &["def", "N", "--ref", "HEAD~1"], &[]);
    assert_eq!(r.code, Some(1));
    assert!(
        r.stderr.contains("--ref: newdir does not exist at HEAD~1"),
        "{}",
        r.stderr
    );
}

#[test]
fn ref_works_with_graphify_out_outside_the_repository() {
    let d = repo();
    let out = TempDir::new();
    let env = [("GRAPHIFY_OUT", out.join("o").to_str().unwrap().to_string())];
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let r = run_in(d.path(), &["def", "Old", "--ref", "HEAD~1"], &env);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
}

#[test]
fn ref_takes_a_commit_message_search() {
    let d = repo();
    let r = go(&d, &["def", "Old", "--ref", ":/v1"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
}

/// Removes its worktrees when dropped, so a failed assertion leaves none behind.
struct Worktrees(std::path::PathBuf, Vec<std::path::PathBuf>);

impl Drop for Worktrees {
    fn drop(&mut self) {
        for t in &self.1 {
            let _ = Command::new("git")
                .arg("-C")
                .arg(&self.0)
                .args(["worktree", "remove", "--force"])
                .arg(t)
                .output();
            let _ = std::fs::remove_dir_all(t);
        }
    }
}

#[cfg(unix)]
#[test]
fn ref_leaves_a_user_worktree_that_only_looks_like_ours() {
    let d = repo();
    let uwt = TempDir::new();
    // a dead pid in both names, so only the location and the name check keep them
    let dead = 4_000_000_000u32 - std::process::id();
    let theirs = [
        // the right name pattern in the wrong place
        uwt.join(&format!("graphify-ref-deadbeef0000-{dead}")),
        // the wrong name in the right place
        std::env::temp_dir().join(format!("graphify-ref-notes-{dead}")),
    ];
    let guard = Worktrees(d.path().to_path_buf(), theirs.to_vec());
    for t in &theirs {
        git(
            d.path(),
            &["worktree", "add", "--detach", t.to_str().unwrap(), "HEAD"],
        );
        std::fs::write(t.join("notes.txt"), "mine").unwrap();
    }
    let r = go(&d, &["def", "Old", "--ref", "HEAD~1"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    for t in &theirs {
        assert!(t.join("notes.txt").exists(), "{} was removed", t.display());
    }
    drop(guard);
}

#[test]
fn the_cache_is_per_scan_root_with_graphify_out_outside_the_repository() {
    // one GRAPHIFY_OUT, no current graph: the scan root is the working directory
    let d = TempDir::new();
    git(d.path(), &["init", "-q"]);
    d.write("a.go", "package a\n\nfunc Top() int { return Sub() }\n");
    d.write(
        "sub/s.go",
        "package s\n\nfunc Sub() int { return 1 }\n\nfunc Use() int { return Sub() }\n",
    );
    git(d.path(), &["add", "."]);
    let mut c = COMMIT.to_vec();
    c.extend(["-m", "v1"]);
    git(d.path(), &c);
    let out = TempDir::new();
    let out_dir = out.join("o");
    let env = [("GRAPHIFY_OUT", out_dir.to_str().unwrap())];
    let sub = run_in(&d.join("sub"), &["def", "Sub", "--ref", "HEAD"], &env);
    assert_eq!(sub.code, Some(0), "{}", sub.stderr);
    assert_eq!(sub.stdout, "s.go:3  func Sub() int { return 1 }\n");
    // the top, after `sub/` filled its entry
    let top = run_in(d.path(), &["def", "Top", "--ref", "HEAD"], &env);
    assert_eq!(top.code, Some(0), "{}", top.stderr);
    assert_eq!(top.stdout, "a.go:3  func Top() int { return Sub() }\n");
    let at = run_in(d.path(), &["def", "Sub", "--ref", "HEAD"], &env);
    assert_eq!(at.stdout, "sub/s.go:3  func Sub() int { return 1 }\n");
    // the same answers from a fresh cache at the top
    let fresh = TempDir::new();
    let fresh_out = fresh.join("o");
    let env2 = [("GRAPHIFY_OUT", fresh_out.to_str().unwrap())];
    let again = run_in(d.path(), &["callers", "Sub", "--ref", "HEAD"], &env2);
    let warm = run_in(d.path(), &["callers", "Sub", "--ref", "HEAD"], &env);
    assert_eq!(warm.stdout, again.stdout, "{}", warm.stdout);
    // and `sub/` again after the top
    let sub2 = run_in(&d.join("sub"), &["show", "Sub", "--ref", "HEAD"], &env);
    assert!(sub2.stdout.starts_with("s.go:3-"), "{}", sub2.stdout);
}

#[test]
fn a_directory_named_at_does_not_share_the_top_cache() {
    // `@` is a legal directory name: it must not be the key of the top
    let d = TempDir::new();
    git(d.path(), &["init", "-q"]);
    d.write("a.go", "package a\n\nfunc Top() int { return 1 }\n");
    d.write("@/s.go", "package s\n\nfunc At() int { return 2 }\n");
    git(d.path(), &["add", "."]);
    let mut c = COMMIT.to_vec();
    c.extend(["-m", "v1"]);
    git(d.path(), &c);
    for order in [[true, false], [false, true]] {
        let out = TempDir::new();
        let out_dir = out.join("o");
        let env = [("GRAPHIFY_OUT", out_dir.to_str().unwrap())];
        for at in order {
            let (cwd, name, want) = if at {
                (d.join("@"), "At", "s.go:3  func At() int { return 2 }\n")
            } else {
                (
                    d.path().to_path_buf(),
                    "Top",
                    "a.go:3  func Top() int { return 1 }\n",
                )
            };
            let r = run_in(&cwd, &["def", name, "--ref", "HEAD"], &env);
            assert_eq!(r.code, Some(0), "{order:?} {name}: {}", r.stderr);
            assert_eq!(r.stdout, want, "{order:?} {name}");
        }
    }
}

// ---------------------------------------------------------------- D-440: a hostile repository

/// #640: no program the repository's config names runs for `--ref`, and a committed
/// `graphify-out` link in the revision takes none of the build's writes (#633).
#[cfg(unix)]
#[test]
fn ref_runs_nothing_the_repository_config_names() {
    let d = TempDir::new();
    let marker = TempDir::new();
    let mark = marker.join("ran");
    let outside = TempDir::new();
    git(d.path(), &["init", "-q"]);
    d.write(".gitattributes", "*.go filter=evil\n");
    d.write("a.go", V1);
    std::os::unix::fs::symlink(outside.path(), d.join("graphify-out")).unwrap();
    git(d.path(), &["add", "."]);
    let mut c = COMMIT.to_vec();
    c.extend(["-m", "v1"]);
    git(d.path(), &c);
    std::fs::remove_file(d.join("graphify-out")).unwrap();
    let run = format!("touch {}; cat", mark.display());
    for (k, v) in [
        ("filter.evil.smudge", run.as_str()),
        ("core.fsmonitor", &run),
        ("hook.evil.command", &run),
        ("hook.evil.event", "post-checkout"),
        ("hook.evil.event", "reference-transaction"),
    ] {
        git(d.path(), &["config", "--add", k, v]);
    }
    // a global commit hook of the machine may have written there already
    let count = || std::fs::read_dir(outside.path()).unwrap().count();
    let before = count();
    let r = go(&d, &["def", "Old", "--ref", "HEAD"]);
    assert_eq!(r.code, Some(0), "{} {}", r.stdout, r.stderr);
    assert!(!mark.exists(), "a program of the repository ran");
    assert_eq!(count(), before);
}

/// #633: a `graphify-out` or `graphify-out/refs` link that leaves its directory is not written.
#[cfg(unix)]
#[test]
fn ref_does_not_write_through_a_link() {
    for link in ["graphify-out", "graphify-out/refs"] {
        let d = repo();
        let outside = TempDir::new();
        std::fs::create_dir_all(d.join(link).parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(outside.path(), d.join(link)).unwrap();
        let r = go(&d, &["def", "Old", "--ref", "HEAD~1"]);
        assert_eq!(r.code, Some(1), "{link}: {}", r.stderr);
        assert!(r.stderr.contains("leaves its directory"), "{}", r.stderr);
        assert_eq!(
            std::fs::read_dir(outside.path()).unwrap().count(),
            0,
            "{link}"
        );
    }
}

/// The `git diff` of a bare `affected` starts no clean filter or config hook.
#[cfg(unix)]
#[test]
fn affected_runs_nothing_the_repository_config_names() {
    let d = repo();
    let marker = TempDir::new();
    let mark = marker.join("ran");
    assert_eq!(go(&d, &["build", "."]).code, Some(0));
    d.write(".gitattributes", "*.go filter=a.b\n");
    let run = format!("touch {}; cat", mark.display());
    for (k, v) in [
        ("filter.a.b.clean", run.as_str()),
        ("core.fsmonitor", &run),
        ("hook.evil.command", &run),
        ("hook.evil.event", "post-index-change"),
    ] {
        git(d.path(), &["config", k, v]);
    }
    let r = go(&d, &["affected"]);
    assert!(
        r.stdout.contains("changed files (from git): a.go"),
        "{} {}",
        r.stdout,
        r.stderr
    );
    assert!(!mark.exists(), "a program of the repository ran");
}

/// An object the revision lacks (a partial clone) fails, and nothing is cached: `git checkout`
/// itself exits 0.
#[test]
fn ref_of_a_revision_with_a_missing_blob_is_an_error() {
    let d = repo();
    let blob = sha(d.path(), "HEAD~1:a.go");
    let object = d.join(".git/objects").join(&blob[..2]).join(&blob[2..]);
    std::fs::remove_file(object).unwrap();
    let r = go(&d, &["def", "Old", "--ref", "HEAD~1"]);
    assert_eq!(r.code, Some(1), "{}", r.stderr);
    assert!(r.stderr.contains("lacks 1 of its objects"), "{}", r.stderr);
    let cached = d.join("graphify-out/refs").join(sha(d.path(), "HEAD~1"));
    assert!(!cached.join("top/graph.json").exists());
}

/// A link committed at the scan root does not take the build, or its delete, outside.
#[cfg(unix)]
#[test]
fn ref_does_not_follow_a_link_at_the_scan_root() {
    let d = TempDir::new();
    let outside = TempDir::new();
    outside.write("graphify-out/keep", "mine");
    git(d.path(), &["init", "-q"]);
    std::os::unix::fs::symlink(outside.path(), d.join("sub")).unwrap();
    git(d.path(), &["add", "."]);
    let mut c = COMMIT.to_vec();
    c.extend(["-m", "link"]);
    git(d.path(), &c);
    std::fs::remove_file(d.join("sub")).unwrap();
    d.write("sub/a.go", V1);
    git(d.path(), &["add", "."]);
    let mut c = COMMIT.to_vec();
    c.extend(["-m", "dir"]);
    git(d.path(), &c);
    let r = run_in(&d.join("sub"), &["def", "Old", "--ref", "HEAD~1"], &[]);
    assert_eq!(r.code, Some(1), "{}", r.stderr);
    assert!(
        r.stderr.contains("link out of the repository"),
        "{}",
        r.stderr
    );
    assert_eq!(common::read(&outside.join("graphify-out/keep")), "mine");
}

/// `git worktree prune` would empty the target of a linked `.git/worktrees`.
#[cfg(unix)]
#[test]
fn ref_leaves_the_target_of_a_linked_worktrees_directory() {
    let d = repo();
    let outside = TempDir::new();
    outside.write("docs/f", "mine");
    std::os::unix::fs::symlink(outside.path(), d.join(".git/worktrees")).unwrap();
    let r = go(&d, &["def", "Old", "--ref", "HEAD~1"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert_eq!(common::read(&outside.join("docs/f")), "mine");
}

/// An `error:` line of a checkout that writes every file is no failure.
#[test]
fn ref_takes_a_revision_whose_checkout_only_complains() {
    let d = repo();
    d.write(".gitattributes", "*.go working-tree-encoding=NOPE\n");
    git(d.path(), &["add", ".gitattributes"]);
    let mut c = COMMIT.to_vec();
    c.extend(["-m", "attr"]);
    git(d.path(), &c);
    let r = go(&d, &["def", "New", "--ref", "HEAD"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
}

/// A case-insensitive disk cannot hold both `A` and `a/`, and the checkout still exits 0.
#[cfg(target_os = "macos")]
#[test]
fn ref_of_a_checkout_that_drops_a_file_is_an_error() {
    let d = repo();
    let blob = sha(d.path(), "HEAD:a.go");
    for name in ["A", "a/b.go"] {
        let entry = format!("100644,{blob},{name}");
        git(d.path(), &["update-index", "--add", "--cacheinfo", &entry]);
    }
    git(d.path(), &["rm", "-q", "--cached", "a.go"]);
    let mut c = COMMIT.to_vec();
    c.extend(["-m", "collide"]);
    git(d.path(), &c);
    let r = go(&d, &["def", "New", "--ref", "HEAD"]);
    assert_eq!(r.code, Some(1), "{}", r.stderr);
    assert!(r.stderr.contains("was not written"), "{}", r.stderr);
}

#[test]
fn a_subdirectory_named_like_a_cache_file_does_not_collide_with_its_parent() {
    let d = TempDir::new();
    git(d.path(), &["init", "-q"]);
    d.write("a/a.go", "package a\n\nfunc A() int { return 1 }\n");
    d.write(
        "a/graph.json/g.go",
        "package g\n\nfunc G() int { return 2 }\n",
    );
    d.write("a/version/v.go", "package v\n\nfunc V() int { return 3 }\n");
    git(d.path(), &["add", "."]);
    let mut c = COMMIT.to_vec();
    c.extend(["-m", "v1"]);
    git(d.path(), &c);
    let out = TempDir::new();
    let out_dir = out.join("o");
    let env = [("GRAPHIFY_OUT", out_dir.to_str().unwrap())];
    for (cwd, name) in [
        ("a", "A"),
        ("a/graph.json", "G"),
        ("a/version", "V"),
        ("a", "A"),
    ] {
        let r = run_in(&d.join(cwd), &["def", name, "--ref", "HEAD"], &env);
        assert_eq!(r.code, Some(0), "{cwd}: {}", r.stderr);
    }
}

/// `Util.c -> util.c` beside `util.c`: the file takes the link's place, and no source is lost.
#[cfg(target_os = "macos")]
#[test]
fn ref_takes_a_link_and_a_file_that_differ_only_in_case() {
    let d = repo();
    d.write("target", "util.go");
    git(d.path(), &["hash-object", "-w", "target"]);
    let link = sha_of_file(d.path(), "target");
    let blob = sha(d.path(), "HEAD:a.go");
    for entry in [
        format!("120000,{link},Util.go"),
        format!("100644,{blob},util.go"),
    ] {
        git(d.path(), &["update-index", "--add", "--cacheinfo", &entry]);
    }
    let mut c = COMMIT.to_vec();
    c.extend(["-m", "links"]);
    git(d.path(), &c);
    let r = go(&d, &["def", "New", "--ref", "HEAD"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
}

/// The id of the blob a file would be.
#[cfg(target_os = "macos")]
fn sha_of_file(d: &Path, file: &str) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(d)
        .args(["hash-object", file])
        .output()
        .unwrap();
    String::from_utf8(o.stdout).unwrap().trim().to_string()
}

/// The build of another revision keeps only graph.json, so it makes no page. The runner the
/// tests start graphify with records how it is run again.
#[cfg(unix)]
#[test]
fn the_build_of_a_revision_makes_no_page() {
    use std::os::unix::fs::PermissionsExt;
    // Under an emulator the variable is taken.
    if std::env::var_os("GRAPHIFY_TEST_RUNNER").is_some() {
        return;
    }
    let d = repo();
    let tools = TempDir::new();
    let runner = tools.write(
        "runner",
        "#!/bin/sh\necho \"$@\" >>\"$0.log\"\nexec \"$@\"\n",
    );
    std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o755)).unwrap();
    let env = [("GRAPHIFY_TEST_RUNNER", common::s(&runner))];
    let r = run_in(d.path(), &["def", "Old", "--ref", "HEAD~1"], &env);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    let log = common::read(&tools.join("runner.log"));
    assert!(log.contains(" build . --no-viz"), "{log}");
}
