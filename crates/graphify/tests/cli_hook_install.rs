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

/// A `core.worktree` that names another repository takes neither the merge line nor the config.
#[test]
fn a_core_worktree_elsewhere_is_not_written() {
    let d = TempDir::new();
    let other = TempDir::new();
    git(d.path(), &["init", "-q"]);
    git(other.path(), &["init", "-q"]);
    git(d.path(), &["config", "core.hooksPath", ".git/hooks"]);
    let top = other.path().to_str().unwrap();
    git(d.path(), &["config", "core.worktree", top]);
    let config = common::read(&other.join(".git/config"));
    let r = run_in(d.path(), &["hook", "install"], &[]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(!other.join(".gitattributes").exists());
    assert_eq!(common::read(&other.join(".git/config")), config);
    assert!(common::read(&d.join(".gitattributes")).contains("merge=graphify"));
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
