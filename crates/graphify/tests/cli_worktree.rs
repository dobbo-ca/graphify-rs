//! D-310: the graph a command uses in a linked git worktree.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use common::{COMMIT, TempDir, git, ok_in, read, run_in, s};

/// A repository with one commit, and a linked worktree at `wt` where `Alpha` is two lines lower.
fn repo(base: &TempDir, wt: &str, graph: bool) -> PathBuf {
    let main = base.join("repo");
    base.write("repo/sub/a.go", "package a\n\nfunc Alpha() {}\n");
    base.write("repo/.gitignore", "graphify-out/\n.claude/\n");
    git(&main, &["init"]);
    git(&main, &["add", "."]);
    git(&main, &[&COMMIT[..], &["-m", "a"]].concat());
    if graph {
        ok_in(&main, &["build", "."], &[]);
    }
    let wt = base.join(wt);
    git(&main, &["worktree", "add", "--detach", s(&wt)]);
    common::write(&wt.join("sub/a.go"), "package a\n\n\n\nfunc Alpha() {}\n");
    wt
}

fn built(wt: &Path) -> bool {
    wt.join("graphify-out/graph.json").exists()
}

// A worktree beside the repository, and one inside it, answer for their own sources; the main
// worktree's graph is not touched.
#[test]
fn a_worktree_of_a_graphed_repository_builds_its_own_graph() {
    for at in ["wt", "repo/.claude/worktrees/wt"] {
        let base = TempDir::new();
        let wt = repo(&base, at, true);
        let main = base.join("repo/graphify-out/graph.json");
        let before = read(&main);
        let r = ok_in(&wt.join("sub"), &["query", "Alpha"], &[]);
        assert!(r.stdout.contains("sub/a.go:5"), "{at}: {}", r.stdout);
        assert!(r.stderr.contains("building"), "{at}: {}", r.stderr);
        assert!(built(&wt), "{at}");
        assert!(!wt.join("sub/graphify-out").exists(), "{at}");
        assert_eq!(before, read(&main), "{at}");
        let r = ok_in(&wt, &["query", "Alpha"], &[]);
        assert_eq!(r.stderr, "", "{at}: built twice");
    }
}

#[test]
fn update_and_export_build_the_worktree_graph() {
    for (dir, args) in [
        ("sub", &["update"][..]),
        ("", &["update", "sub"]),
        ("", &["export", "dot"]),
        ("", &["god-nodes"]),
        ("", &["tree"]),
        ("sub", &["affected", "a.go"]),
    ] {
        let base = TempDir::new();
        let wt = repo(&base, "repo/.claude/worktrees/wt", true);
        let main = base.join("repo/graphify-out/graph.json");
        let before = read(&main);
        ok_in(&wt.join(dir), args, &[]);
        assert!(built(&wt), "{args:?}");
        assert!(!wt.join("sub/graphify-out").exists(), "{args:?}");
        assert_eq!(before, read(&main), "{args:?}");
    }
}

#[test]
fn bad_arguments_build_nothing() {
    let base = TempDir::new();
    let wt = repo(&base, "wt", true);
    for args in [
        &["query", "("][..],
        &["query", "--bogus", "Alpha"],
        &["ask", "--budget", "x", "q"],
        &["explain", "a", "b"],
        &["path", "a"],
        &["def"],
        &["def", "--bogus", "Alpha"],
        &["god-nodes", "--top", "0"],
        &["section"],
        &["cycles", "--top", "x"],
        &["affected", "--depth", "x"],
        &["affected", "--depth=x", "a.go"],
        &["affected", "--depth"],
        &["affected", "--bogus"],
        &["tree", "--max-children", "-1"],
        &["explain", "--graph"],
        &["explain", "--bogus"],
        &["path", "a", "--bogus"],
        &["export", "bogus"],
        &["export", "dot", "nowhere"],
        &["serve", "a", "b"],
        &["update", "--bogus"],
        &["update", "nowhere"],
    ] {
        let r = run_in(&wt, args, &[]);
        assert_ne!(r.code, Some(0), "{args:?}: {}", r.stdout);
        assert!(!built(&wt), "{args:?}: {}", r.stderr);
    }
}

// Nothing is built for a repository with no graph, or with GRAPHIFY_OUT set.
#[test]
fn no_graph_is_built_without_one_in_the_main_worktree() {
    let base = TempDir::new();
    let wt = repo(&base, "repo/.claude/worktrees/wt", false);
    for args in [&["query", "Alpha"][..], &["validate"], &["export", "dot"]] {
        let r = run_in(&wt, args, &[]);
        assert_eq!(r.code, Some(1), "{args:?}");
        assert!(
            r.stderr.contains("graphify build`"),
            "{args:?}: {}",
            r.stderr
        );
        assert!(!wt.join("graphify-out").exists(), "{args:?}");
    }

    let base = TempDir::new();
    let wt = repo(&base, "wt", true);
    let out = base.join("out");
    let r = run_in(&wt, &["query", "Alpha"], &[("GRAPHIFY_OUT", s(&out))]);
    assert_eq!(r.code, Some(1), "{}", r.stdout);
    assert!(!out.exists() && !wt.join("graphify-out").exists());
}

// `--ref` answers from a subdirectory before the worktree has a graph, and builds none.
#[test]
fn ref_works_in_a_subdirectory_of_a_graphless_worktree() {
    let base = TempDir::new();
    let wt = repo(&base, "wt", true);
    for args in [&["def", "Alpha"][..], &["query", "Alpha"]] {
        let r = ok_in(&wt.join("sub"), &[args, &["--ref", "HEAD"]].concat(), &[]);
        assert!(r.stdout.contains("a.go:3"), "{args:?}: {}", r.stdout);
    }
    assert!(!built(&wt) && !wt.join("sub/graphify-out").exists());
}

// From the main checkout, `update <nested worktree>` builds the worktree, not main.
#[test]
fn update_of_a_nested_worktree_leaves_the_main_graph() {
    for arg in [".claude/worktrees/wt", ".claude/worktrees/wt/sub"] {
        let base = TempDir::new();
        let wt = repo(&base, "repo/.claude/worktrees/wt", true);
        let main = base.join("repo/graphify-out/graph.json");
        let before = read(&main);
        ok_in(&base.join("repo"), &["update", arg], &[]);
        assert!(built(&wt), "{arg}");
        assert_eq!(before, read(&main), "{arg}");
    }
}

// A symlink into a worktree, and a worktree whose repository moved, do not reach main's graph.
#[cfg(unix)]
#[test]
fn a_symlink_or_a_moved_repository_does_not_read_the_main_graph() {
    let base = TempDir::new();
    let wt = repo(&base, "wt", true);
    let link = base.join("repo/link");
    std::os::unix::fs::symlink(wt.join("sub"), &link).unwrap();
    let r = ok_in(&link, &["query", "Alpha"], &[("PWD", s(&link))]);
    assert!(r.stdout.contains("sub/a.go:5"), "{}", r.stdout);

    let base = TempDir::new();
    repo(&base, "repo/.claude/worktrees/wt", true);
    std::fs::rename(base.join("repo"), base.join("moved")).unwrap();
    let r = run_in(
        &base.join("moved/.claude/worktrees/wt"),
        &["query", "Alpha"],
        &[],
    );
    assert_eq!(r.code, Some(1), "{}", r.stdout);
}

// The MCP server builds the worktree a tool call names.
#[test]
fn mcp_project_path_builds_the_worktree_graph() {
    let base = TempDir::new();
    let wt = repo(&base, "wt", true);
    let call = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"graph_stats","arguments":{{"project_path":"{}"}}}}}}"#,
        s(&wt)
    );
    let mut child = common::graphify(&["serve"])
        .current_dir(base.join("repo"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{call}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(built(&wt), "{:?}", out.stdout);
}

// `update <path>` keeps the graph the worktree already has, through a symlink and from main.
#[cfg(unix)]
#[test]
fn update_keeps_the_graph_a_worktree_has() {
    let base = TempDir::new();
    let wt = repo(&base, "repo/.claude/worktrees/wt", true);
    ok_in(&wt, &["build", "."], &[]);
    let link = base.join("link");
    std::os::unix::fs::symlink(base.join("repo"), &link).unwrap();
    let linked = link.join(".claude/worktrees/wt");
    ok_in(&linked, &["update", "sub"], &[("PWD", s(&linked))]);
    ok_in(
        &base.join("repo"),
        &["update", ".claude/worktrees/wt/sub"],
        &[],
    );
    assert!(!wt.join("sub/graphify-out").exists());
}

// A link committed on the branch must not send the automatic build's writes out of the worktree.
#[cfg(unix)]
#[test]
fn a_link_out_of_the_worktree_stops_the_automatic_build() {
    use std::os::unix::fs::symlink;
    let base = TempDir::new();
    let wt = repo(&base, "wt", true);
    let victim = base.join("victim");
    base.write("victim", "keep\n");
    std::fs::create_dir(base.join("elsewhere")).unwrap();
    let out = wt.join("graphify-out");
    for (link, target) in [
        (out.join(".graphify_root"), victim.clone()),
        (out.join("cache"), base.join("elsewhere")),
        (out.join(".graphify_root"), base.join("missing")),
        (out.clone(), base.join("elsewhere")),
    ] {
        let _ = std::fs::remove_dir_all(&out);
        if link != out {
            std::fs::create_dir(&out).unwrap();
        }
        symlink(&target, &link).unwrap();
        let r = run_in(&wt, &["query", "Alpha"], &[]);
        assert_eq!(r.code, Some(1), "{link:?}: {}", r.stdout);
        assert!(r.stderr.contains("leaves the worktree"), "{}", r.stderr);
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep\n");
        assert!(!base.join("missing").exists() && !built(&wt), "{link:?}");
        let written = std::fs::metadata(base.join("elsewhere/graph.json"));
        assert!(written.is_err(), "{link:?}");
    }
}

// `build` replaces a linked root marker instead of writing its target.
#[cfg(unix)]
#[test]
fn build_does_not_write_through_a_linked_marker() {
    let base = TempDir::new();
    base.write("repo/a.go", "package a\n\nfunc Alpha() {}\n");
    base.write("victim", "keep\n");
    std::fs::create_dir(base.join("repo/graphify-out")).unwrap();
    let marker = base.join("repo/graphify-out/.graphify_root");
    std::os::unix::fs::symlink(base.join("victim"), &marker).unwrap();
    ok_in(&base.join("repo"), &["build", "."], &[]);
    assert_eq!(std::fs::read(base.join("victim")).unwrap(), b"keep\n");
}

// A graph in a directory that holds the worktrees of a bare repository is still the one
// `update <subdirectory of a worktree>` refreshes from there.
#[test]
fn update_from_the_parent_of_a_bare_repository_layout_keeps_its_graph() {
    let base = TempDir::new();
    repo(&base, "seed", false);
    let holder = base.join("holder");
    std::fs::create_dir(&holder).unwrap();
    git(
        &base.join("repo"),
        &["clone", "--bare", ".", s(&holder.join(".bare"))],
    );
    let wt = holder.join("wt");
    git(
        &holder.join(".bare"),
        &["worktree", "add", "--detach", s(&wt)],
    );
    base.write("holder/h.go", "package h\n\nfunc Holder() {}\n");
    ok_in(&holder, &["build", "."], &[]);
    ok_in(&holder, &["update", "wt/sub"], &[]);
    assert!(!wt.join("sub/graphify-out").exists() && !built(&wt));
}
