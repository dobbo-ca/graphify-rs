//! Where `hook install` writes `.gitattributes` (#605, #668, D-442, D-443).

mod common;

use common::{TempDir, git, run_in};

#[test]
fn a_bare_install_from_a_subdirectory_wires_the_top_of_the_work_tree() {
    let d = TempDir::new();
    git(d.path(), &["init", "-q"]);
    // keep the hooks of the machine out of it
    git(d.path(), &["config", "core.hooksPath", ".git/hooks"]);
    d.write("src/a.go", "package a\n");
    let src = d.join("src");
    // a line an older install left in the subdirectory
    d.write(
        "src/.gitattributes",
        "graphify-out/graph.json merge=graphify\n",
    );
    let r = run_in(&src, &["hook", "install"], &[]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(common::read(&d.join(".gitattributes")).contains("merge=graphify"));
    let status = run_in(&src, &["hook", "status"], &[]);
    assert!(
        status.stdout.contains("merge-driver: registered"),
        "{}",
        status.stdout
    );
    let r = run_in(&src, &["hook", "uninstall"], &[]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(!d.join(".gitattributes").exists());
    assert!(!src.join(".gitattributes").exists());
}

/// A `core.worktree` that names another repository, or one that holds this one, gets no merge
/// line, config or hook, also with a `core.hooksPath` inside it; and uninstall leaves its line.
#[test]
fn a_core_worktree_elsewhere_is_not_written() {
    let line = "graphify-out/graph.json merge=graphify\n";
    for ancestor in [false, true] {
        let other = TempDir::new();
        git(other.path(), &["init", "-q"]);
        let apart = TempDir::new();
        let d = if ancestor {
            other.join("vendor/h")
        } else {
            apart.path().to_path_buf()
        };
        std::fs::create_dir_all(&d).unwrap();
        git(&d, &["init", "-q"]);
        let top = std::fs::canonicalize(other.path()).unwrap();
        let hooks = top.join(".git/hooks");
        git(&d, &["config", "core.worktree", top.to_str().unwrap()]);
        git(&d, &["config", "core.hooksPath", hooks.to_str().unwrap()]);
        other.write(".gitattributes", line);
        let config = common::read(&other.join(".git/config"));
        for verb in ["install", "uninstall"] {
            let r = run_in(&d, &["hook", verb], &[]);
            assert_eq!(r.code, Some(0), "{verb}: {}", r.stderr);
            assert_eq!(common::read(&other.join(".gitattributes")), line, "{verb}");
            assert_eq!(common::read(&other.join(".git/config")), config, "{verb}");
            assert!(!hooks.join("post-commit").exists(), "{verb}");
        }
    }
}

/// #668: a committed `.gitattributes` link is not written through.
#[cfg(unix)]
#[test]
fn a_linked_gitattributes_is_left_alone() {
    let d = TempDir::new();
    let outside = TempDir::new();
    let line = "graphify-out/graph.json merge=graphify\n";
    git(d.path(), &["init", "-q"]);
    git(d.path(), &["config", "core.hooksPath", ".git/hooks"]);
    std::os::unix::fs::symlink(outside.join("victim"), d.join(".gitattributes")).unwrap();
    for (before, verb) in [("keep\n", "install"), (line, "uninstall")] {
        outside.write("victim", before);
        let r = run_in(d.path(), &["hook", verb], &[]);
        assert_eq!(r.code, Some(0), "{}", r.stderr);
        assert!(r.stderr.contains("symbolic link"), "{verb}: {}", r.stderr);
        assert_eq!(common::read(&outside.join("victim")), before, "{verb}");
    }
}

/// A work tree the user names with `GIT_DIR` and `GIT_WORK_TREE` has no `.git`, and is still
/// the top from a subdirectory.
#[test]
fn an_exported_work_tree_is_the_top() {
    let home = TempDir::new();
    let dot = TempDir::new();
    let git_dir = dot.join("dotfiles");
    git(dot.path(), &["init", "-q", "--bare", "dotfiles"]);
    let hooks = home.join(".githooks");
    git(&git_dir, &["config", "core.bare", "false"]);
    git(
        &git_dir,
        &["config", "core.hooksPath", hooks.to_str().unwrap()],
    );
    home.write("sub/a.go", "package a\n");
    let env = [
        ("GIT_DIR", git_dir.to_str().unwrap()),
        ("GIT_WORK_TREE", home.path().to_str().unwrap()),
    ];
    let r = run_in(&home.join("sub"), &["hook", "install"], &env);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(hooks.join("post-commit").exists(), "{}", r.stdout);
    assert!(common::read(&home.join(".gitattributes")).contains("merge=graphify"));
}

/// D-664: `update` names what takes a scope flag of `build`.
#[test]
fn an_upstream_scope_flag_gets_a_hint() {
    let d = TempDir::new();
    let r = run_in(d.path(), &["update", ".", "--no-gitignore"], &[]);
    assert_eq!(r.code, Some(2));
    assert!(r.stderr.contains("graphify build"), "{}", r.stderr);
}

/// The merge line names the graph `build` writes, however `GRAPHIFY_OUT` is spelled.
#[test]
fn the_merge_line_reads_graphify_out_as_build_does() {
    for (value, out) in [(".", "graphify-out"), (" gout ", "gout")] {
        let d = TempDir::new();
        git(d.path(), &["init", "-q"]);
        git(d.path(), &["config", "core.hooksPath", ".git/hooks"]);
        let r = run_in(d.path(), &["hook", "install"], &[("GRAPHIFY_OUT", value)]);
        assert_eq!(r.code, Some(0), "{}", r.stderr);
        let attrs = common::read(&d.join(".gitattributes"));
        assert_eq!(
            gostd::strings::trim_space(&attrs),
            format!("{out}/graph.json merge=graphify")
        );
    }
}

/// D-1323: `viz_node_limit` of `.graphifyrc` reaches the hooks, and `hook status` sees a change.
#[test]
fn hook_install_puts_the_viz_limit_of_the_rc_in_the_hooks() {
    let d = TempDir::new();
    git(d.path(), &["init", "-q"]);
    git(d.path(), &["config", "core.hooksPath", ".git/hooks"]);
    let hook = || common::read(&d.join(".git/hooks/post-commit"));
    let run = |verb: &str| {
        let r = run_in(d.path(), &["hook", verb], &[]);
        assert_eq!(r.code, Some(0), "{verb}: {}", r.stderr);
        r
    };
    let stale = |limit: &str| {
        let out = run("status").stdout;
        assert!(
            out.contains(&format!(
                "post-commit: installed (out of date: hook has limit {limit}"
            )),
            "{out}"
        );
    };
    run("install");
    assert!(!hook().contains("GRAPHIFY_VIZ_NODE_LIMIT"));
    d.write(".graphifyrc", "viz_node_limit = 0\n");
    stale("unset");
    run("install");
    assert!(
        hook().contains(r#"export GRAPHIFY_VIZ_NODE_LIMIT="${GRAPHIFY_VIZ_NODE_LIMIT:-0}""#),
        "{}",
        hook()
    );
    assert!(run("status").stdout.contains("post-commit: installed\n"));
    d.write(".graphifyrc", "viz_node_limit = 9000\n");
    stale("0");
    // With no key, as upstream, the line in the hook is not a difference.
    d.write(".graphifyrc", "");
    assert!(run("status").stdout.contains("post-commit: installed\n"));
    d.write(".graphifyrc", "viz_node_limit = -1\n");
    assert!(run("install").stderr.contains("non-negative integer"));
    assert!(!hook().contains("GRAPHIFY_VIZ_NODE_LIMIT"));
}

/// A write that fails (here a file size limit, as a full disk) leaves the user's rules.
#[cfg(unix)]
#[test]
fn a_failed_write_keeps_the_users_gitattributes() {
    let d = TempDir::new();
    git(d.path(), &["init", "-q"]);
    git(d.path(), &["config", "core.hooksPath", ".git/hooks"]);
    let rules = "*.bin filter=lfs\ngraphify-out/graph.json merge=graphify\n";
    d.write(".gitattributes", rules);
    let run = common::graphify(&["hook", "uninstall"]);
    let out = std::process::Command::new("sh")
        .args(["-c", r#"trap "" XFSZ; ulimit -f 0; exec "$@""#, "sh"])
        .arg(run.get_program())
        .args(run.get_args())
        .current_dir(d.path())
        .output()
        .unwrap();
    assert_eq!(common::read(&d.join(".gitattributes")), rules, "{out:?}");
}
