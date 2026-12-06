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
        "graphify-out/refs/{}/graph.json",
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
fn ref_removes_a_worktree_an_interrupted_run_left() {
    let d = repo();
    let stale = std::env::temp_dir().join("graphify-ref-deadbeef0000-99999999");
    git(
        d.path(),
        &[
            "worktree",
            "add",
            "--detach",
            stale.to_str().unwrap(),
            "HEAD",
        ],
    );
    let r = go(&d, &["def", "Old", "--ref", "HEAD~1"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    let o = Command::new("git")
        .arg("-C")
        .arg(d.path())
        .args(["worktree", "list"])
        .output()
        .unwrap();
    let list = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(!list.contains("graphify-ref-"), "{list}");
    assert!(!stale.exists());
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
