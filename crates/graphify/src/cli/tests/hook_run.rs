//! D-320..D-322: the installed hooks run under real git in temporary repositories, with a stub in
//! place of graphify that records its arguments. `core.hooksPath` is set in each repository, so no
//! hook of the machine runs.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use super::maint_util::{git_run, install_ok, status_ok, text, uninstall_ok, write_exec};
use super::{HOOK_END, HOOK_MARKER, MANAGED_GIT_HOOKS, hook_install, hook_script};
use crate::testutil::TempDir;

const STARTED: &str = "updating the graph in the background";

struct Repo {
    tmp: TempDir,
    root: PathBuf,
}

impl Repo {
    fn new() -> Repo {
        let tmp = TempDir::new();
        let root = std::fs::canonicalize(tmp.path()).unwrap().join("r");
        std::fs::create_dir(&root).unwrap();
        git_run(&root, &["init", "-q", "-b", "main"]);
        git_run(&root, &["config", "user.email", "a@b.c"]);
        git_run(&root, &["config", "user.name", "t"]);
        let hooks = root.join(".git/hooks");
        git_run(
            &root,
            &["config", "core.hooksPath", hooks.to_str().unwrap()],
        );
        Repo { tmp, root }
    }

    /// The hooks named, running a stub.
    fn stub_hooks(&self, which: &[&str], sub: &str) {
        let stub = self.tmp.join("stub.sh");
        write_exec(&stub, b"#!/bin/sh\necho \"$1 $2\" >>\"$0.out\"\n");
        for h in which {
            let block = hook_script(h, stub.to_str().unwrap(), sub);
            write_exec(
                &self.root.join(".git/hooks").join(h),
                format!("#!/bin/sh\n{block}").as_bytes(),
            );
        }
    }

    /// Runs `git args` in `dir`; the number of rebuilds its hooks started.
    fn git_at(&self, dir: &Path, args: &[&str], skip: &str) -> usize {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GRAPHIFY_REBUILD_LOG", self.tmp.join("log"))
            .env("GRAPHIFY_SKIP_HOOK", skip)
            .env_remove("GRAPHIFY_OUT")
            .env("GIT_EDITOR", "true")
            .output()
            .expect("run git");
        let err = text(out.stderr);
        assert!(out.status.success(), "git {args:?}: {err}");
        err.matches(STARTED).count()
    }

    fn git(&self, args: &[&str]) -> usize {
        self.git_at(&self.root, args, "0")
    }

    fn commit_file(&self, name: &str, content: &str) -> usize {
        std::fs::write(self.root.join(name), content).unwrap();
        self.git(&["add", name]);
        self.git(&["commit", "-qm", name])
    }

    fn graph_dir(&self, dir: &Path) {
        std::fs::create_dir_all(dir.join("graphify-out")).unwrap();
    }

    /// What the detached stub recorded, once it has.
    fn recorded(&self) -> String {
        let out = self.tmp.join("stub.sh.out");
        wait(|| std::fs::read_to_string(&out).is_ok_and(|s| s.ends_with('\n')));
        std::fs::read_to_string(&out).unwrap()
    }
}

fn wait(mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < end, "timed out");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn commit_rebuilds_in_background_only_with_a_graph_and_no_skip() {
    let r = Repo::new();
    r.stub_hooks(&["post-commit", "post-rewrite"], "");
    assert_eq!(r.commit_file("a", "1"), 0, "no graph yet");
    r.graph_dir(&r.root);
    std::fs::write(r.root.join("a"), "2").unwrap();
    assert_eq!(
        r.git_at(&r.root, &["commit", "-qam", "skip"], "1"),
        0,
        "GRAPHIFY_SKIP_HOOK=1"
    );
    assert_eq!(r.commit_file("a", "3"), 1);
    assert_eq!(r.recorded(), format!("update {}\n", r.root.display()));
    assert_eq!(
        r.git(&["commit", "--amend", "-qm", "m"]),
        1,
        "post-commit only"
    );
}

#[test]
fn sequences_rebuild_once() {
    let r = Repo::new();
    r.graph_dir(&r.root);
    r.stub_hooks(&["post-commit", "post-rewrite", "post-merge"], "");
    r.commit_file("a", "a");
    r.git(&["switch", "-qc", "f"]);
    for f in ["b", "c", "d"] {
        r.commit_file(f, f);
    }
    r.git(&["switch", "-q", "main"]);
    r.commit_file("e", "e");

    assert_eq!(r.git(&["cherry-pick", "f~2", "f~1", "f"]), 1, "range pick");
    assert_eq!(r.git(&["revert", "--no-edit", "HEAD", "HEAD~1"]), 1);
    r.git(&["reset", "-q", "--hard", "HEAD~5"]);

    for backend in ["--apply", "--merge"] {
        r.git(&["switch", "-qC", "g", "f"]);
        assert_eq!(r.git(&["rebase", "-q", backend, "main"]), 1, "{backend}");
    }

    r.git(&["switch", "-q", "main"]);
    assert_eq!(r.git(&["merge", "--no-ff", "--no-edit", "f"]), 1, "merge");
}

#[test]
fn a_linked_worktree_rebuilds_only_its_own_graph() {
    let r = Repo::new();
    r.graph_dir(&r.root);
    r.stub_hooks(&MANAGED_GIT_HOOKS, "");
    r.commit_file("a", "a");
    let wt = r.root.parent().unwrap().join("wt");
    assert_eq!(r.git(&["worktree", "add", "-q", wt.to_str().unwrap()]), 0);
    let commit = ["commit", "--allow-empty", "-qm", "w"];
    assert_eq!(r.git_at(&wt, &commit, "0"), 0);
    r.graph_dir(&wt);
    assert_eq!(r.git_at(&wt, &commit, "0"), 1);
    wait(|| std::fs::read_to_string(r.tmp.join("stub.sh.out")).is_ok_and(|s| s.contains("/wt\n")));
}

#[test]
fn a_dead_lock_does_not_stop_the_rebuild() {
    let r = Repo::new();
    let lock = r.root.join("graphify-out/.hook-lock");
    std::fs::create_dir_all(&lock).unwrap();
    // No process has this id: above the kernel limits of Linux and macOS.
    std::fs::write(lock.join("pid"), "99999999").unwrap();
    r.stub_hooks(&["post-commit"], "");
    assert_eq!(r.commit_file("a", "a"), 1);
    assert!(r.recorded().starts_with("update "));
    wait(|| !lock.exists());
}

#[test]
fn subdirectory_install_updates_that_directory() {
    let r = Repo::new();
    // Nothing in the name may expand.
    let name = "p $(touch pwned) `x` 'q'";
    let pkg = r.root.join(name);
    std::fs::create_dir(&pkg).unwrap();
    r.graph_dir(&pkg);
    r.stub_hooks(&["post-commit"], name);
    assert_eq!(r.commit_file("a", "a"), 1);
    assert_eq!(r.recorded(), format!("update {}\n", pkg.display()));
    assert!(!r.root.join("pwned").exists() && !pkg.join("pwned").exists());

    install_ok(&pkg);
    let hook = std::fs::read_to_string(r.root.join(".git/hooks/post-commit")).unwrap();
    assert!(
        hook.contains(r"_gfy_sub='p $(touch pwned) `x` '\''q'\'''"),
        "{hook}"
    );
    assert!(!status_ok(&r.root).contains("out of date"));
}

#[test]
fn a_user_hook_keeps_its_commands_and_status() {
    let r = Repo::new();
    let path = r.root.join(".git/hooks/post-commit");
    let user = "#!/bin/sh\necho user >>\"$(dirname \"$0\")/ran\"\nfalse\n";
    write_exec(&path, user.as_bytes());
    let out = install_ok(&r.root);
    assert!(
        out.contains("appending to the existing post-commit hook"),
        "{out}"
    );
    install_ok(&r.root);
    let got = std::fs::read_to_string(&path).unwrap();
    assert!(got.starts_with(user), "{got}");
    assert_eq!(got.matches(HOOK_MARKER).count(), 2, "start and end: {got}");

    let st = Command::new("/bin/sh")
        .arg(&path)
        .current_dir(&r.root)
        .status()
        .unwrap();
    assert_eq!(st.code(), Some(1), "the status of the user's last command");
    assert!(r.root.join(".git/hooks/ran").exists());

    // A line another tool adds after the block survives uninstall.
    std::fs::write(&path, format!("{got}echo later\n")).unwrap();
    assert!(uninstall_ok(&r.root).contains("removed graphify from post-commit"));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!("{user}echo later\n")
    );
    assert!(status_ok(&r.root).contains("post-commit: not installed"));
    assert!(!r.root.join(".git/hooks/post-rewrite").exists());
}

#[test]
fn hooks_that_cannot_take_a_shell_block_are_left_alone() {
    let r = Repo::new();
    let py = r.root.join(".git/hooks/post-commit");
    write_exec(&py, b"#!/usr/bin/env python3\nprint(1)\n");
    let damaged = r.root.join(".git/hooks/post-merge");
    let text_ = format!("#!/bin/sh\necho a\n{HOOK_MARKER}\necho b\n");
    write_exec(&damaged, text_.as_bytes());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    hook_install(&r.root, &mut out, &mut err).unwrap();
    assert_eq!(
        std::fs::read_to_string(&py).unwrap(),
        "#!/usr/bin/env python3\nprint(1)\n"
    );
    assert_eq!(std::fs::read_to_string(&damaged).unwrap(), text_);
    let err = text(err);
    assert!(
        err.contains("post-commit already exists") && err.contains("no end line"),
        "{err}"
    );
}

#[test]
fn an_old_whole_file_hook_is_replaced_and_removed() {
    let r = Repo::new();
    let path = r.root.join(".git/hooks/post-commit");
    write_exec(
        &path,
        format!("#!/bin/sh\n{HOOK_MARKER}\nexec x update .\n").as_bytes(),
    );
    assert!(status_ok(&r.root).contains("post-commit: installed (out of date"));
    install_ok(&r.root);
    let got = std::fs::read_to_string(&path).unwrap();
    assert!(
        got.ends_with(&format!("{HOOK_END}\n")) && !got.contains("exec x"),
        "{got}"
    );
    write_exec(
        &path,
        format!("#!/bin/sh\n{HOOK_MARKER}\nexec x update .\n").as_bytes(),
    );
    uninstall_ok(&r.root);
    assert!(!path.exists());
}

#[test]
fn husky_hooks_go_to_the_user_directory() {
    let r = Repo::new();
    std::fs::create_dir_all(r.root.join(".husky/_")).unwrap();
    git_run(&r.root, &["config", "core.hooksPath", ".husky/_"]);
    install_ok(&r.root);
    assert!(r.root.join(".husky/post-commit").exists());
    assert!(!r.root.join(".husky/_/post-commit").exists());
    let status = status_ok(&r.root);
    assert!(status.contains("post-commit: installed\n"), "{status}");
}
