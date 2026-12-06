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
    assert!(r.stderr.contains("--ref"), "{}", r.stderr);
}
