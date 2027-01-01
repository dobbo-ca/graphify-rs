//! D-320..D-322: the installed hooks run under real git in temporary repositories, with a stub in
//! place of graphify that records its arguments. `core.hooksPath` is set in each repository, so no
//! hook of the machine runs.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use super::maint_util::{git_run, install_ok, status_ok, text, uninstall_ok, write_exec};
use super::{
    HOOK_END, HOOK_MARKER, MANAGED_GIT_HOOKS, block_span, driver_command, hook_install, hook_script,
};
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
            let block = hook_script(h, stub.to_str().unwrap(), sub, None);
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

    // The apply backend checks out before `rebase-apply` exists, so its post-checkout also
    // rebuilds; without that hook the one rebuild is post-rewrite's.
    r.git(&["switch", "-qC", "g", "f"]);
    assert_eq!(r.git(&["rebase", "-q", "--apply", "main"]), 1, "--apply");
    r.stub_hooks(&["post-checkout"], "");
    r.git(&["switch", "-qC", "g", "f"]);
    assert_eq!(r.git(&["rebase", "-q", "--merge", "main"]), 1, "--merge");
    // Nothing to replay: no post-rewrite, so the checkout rebuilds.
    for backend in ["--apply", "--merge"] {
        r.git(&["switch", "-qC", "h", "main~1"]);
        assert_eq!(
            r.git(&["rebase", "-q", backend, "main"]),
            1,
            "behind {backend}"
        );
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
fn the_commit_does_not_wait_and_a_busy_rebuild_runs_again() {
    let r = Repo::new();
    r.graph_dir(&r.root);
    let stub = r.tmp.join("stub.sh");
    let go = r.tmp.join("go");
    // Holds the first rebuild until the test makes `go`.
    write_exec(
        &stub,
        b"#!/bin/sh\necho \"$1\" >>\"$0.out\"\nwhile [ ! -e \"${0%/*}/go\" ]; do sleep 0.02; done\n",
    );
    let block = hook_script("post-commit", stub.to_str().unwrap(), "", None);
    write_exec(
        &r.root.join(".git/hooks/post-commit"),
        format!("#!/bin/sh\n{block}").as_bytes(),
    );
    assert_eq!(r.commit_file("a", "1"), 1);
    assert_eq!(r.recorded(), "update\n");
    // Two commits while it runs make one more rebuild.
    r.commit_file("a", "2");
    r.commit_file("a", "3");
    std::fs::write(go, "").unwrap();
    let lock = r.root.join("graphify-out/.hook-lock");
    let pending = r.root.join("graphify-out/.hook-pending");
    wait(|| !lock.exists() && !pending.exists() && r.recorded().lines().count() >= 2);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(r.recorded(), "update\nupdate\n");
}

// husky 8's user hook sources husky.sh, which runs the hook again with `sh -e` and honours HUSKY=0.
#[test]
fn a_husky_8_hook_rebuilds_once_and_not_under_husky_0() {
    let r = Repo::new();
    let husky = r.root.join(".husky");
    std::fs::create_dir_all(husky.join("_")).unwrap();
    std::fs::write(
        husky.join("_/husky.sh"),
        "if [ -z \"$husky_skip_init\" ]; then\n  [ \"${HUSKY-}\" = \"0\" ] && exit 0\n  \
         export husky_skip_init=1\n  sh -e \"$0\" \"$@\"\n  exit $?\nfi\n",
    )
    .unwrap();
    git_run(&r.root, &["config", "core.hooksPath", ".husky"]);
    let hook = husky.join("post-commit");
    let user = "#!/usr/bin/env sh\n. \"$(dirname -- \"$0\")/_/husky.sh\"\n\necho user\n";
    write_exec(&hook, user.as_bytes());
    install_ok(&r.root);
    r.graph_dir(&r.root);
    let run = |husky: &str| {
        let out = Command::new("/bin/sh")
            .arg(&hook)
            .current_dir(&r.root)
            .env("HUSKY", husky)
            .env("GRAPHIFY_REBUILD_LOG", r.tmp.join("log"))
            .env("GRAPHIFY_SKIP_HOOK", "0")
            .env_remove("husky_skip_init")
            .env_remove("GRAPHIFY_OUT")
            .output()
            .unwrap();
        assert!(out.status.success());
        text(out.stderr).matches(STARTED).count()
    };
    assert_eq!(run("1"), 1);
    assert_eq!(run("0"), 0);
    uninstall_ok(&r.root);
    assert_eq!(std::fs::read_to_string(&hook).unwrap(), user);
}

#[test]
fn a_shell_hook_that_calls_a_script_next_to_it_gets_the_block() {
    let r = Repo::new();
    let path = r.root.join(".git/hooks/post-commit");
    let user = "#!/bin/sh\nexec \"$(dirname \"$0\")/../../scripts/post-commit\" \"$@\"\n";
    write_exec(&path, user.as_bytes());
    install_ok(&r.root);
    let got = std::fs::read_to_string(&path).unwrap();
    assert!(got.contains(HOOK_END), "{got}");
}

// A rename puts the new text in place: the old file is never truncated, and its mode stays.
#[test]
fn a_hook_is_replaced_not_truncated_and_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt;
    let r = Repo::new();
    let path = r.root.join(".git/hooks/post-commit");
    write_exec(&path, b"#!/bin/sh\necho mine\n");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    for (i, run) in [install_ok as fn(&Path) -> String, uninstall_ok]
        .into_iter()
        .enumerate()
    {
        let before = r.tmp.join(&format!("before{i}"));
        std::fs::hard_link(&path, &before).unwrap();
        let old = std::fs::read_to_string(&path).unwrap();
        run(&r.root);
        assert_eq!(std::fs::read_to_string(&before).unwrap(), old);
        assert_ne!(std::fs::read_to_string(&path).unwrap(), old);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}

#[test]
fn a_padded_graphify_out_is_trimmed() {
    let r = Repo::new();
    std::fs::create_dir(r.root.join("gout")).unwrap();
    r.stub_hooks(&["post-commit"], "");
    let out = Command::new("/bin/sh")
        .arg(r.root.join(".git/hooks/post-commit"))
        .current_dir(&r.root)
        .env("GRAPHIFY_REBUILD_LOG", r.tmp.join("log"))
        .env("GRAPHIFY_SKIP_HOOK", "0")
        .env("GRAPHIFY_OUT", " gout\t")
        .output()
        .unwrap();
    assert!(text(out.stderr).contains(STARTED));
    assert!(r.recorded().starts_with("update "));
    wait(|| !r.root.join("gout/.hook-lock").exists());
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
    // Ends the script itself: a block after it would never run.
    let user = "#!/bin/sh\necho user >>\"$(dirname \"$0\")/ran\"\nexit 3\n";
    write_exec(&path, user.as_bytes());
    let out = install_ok(&r.root);
    assert!(
        out.contains("adding to the existing post-commit hook"),
        "{out}"
    );
    install_ok(&r.root);
    let got = std::fs::read_to_string(&path).unwrap();
    assert!(
        got.starts_with(&format!("#!/bin/sh\n{HOOK_MARKER}\n")),
        "{got}"
    );
    assert!(got.ends_with(&user["#!/bin/sh\n".len()..]), "{got}");
    assert_eq!(got.matches(HOOK_MARKER).count(), 2, "start and end: {got}");

    r.graph_dir(&r.root);
    let out = Command::new("/bin/sh")
        .arg(&path)
        .current_dir(&r.root)
        .env("GRAPHIFY_REBUILD_LOG", r.tmp.join("log"))
        .env("GRAPHIFY_SKIP_HOOK", "0")
        .env_remove("GRAPHIFY_OUT")
        .output()
        .unwrap();
    assert!(text(out.stderr).contains(STARTED));
    assert_eq!(out.status.code(), Some(3), "the status of the user's hook");
    assert!(r.root.join(".git/hooks/ran").exists());

    assert!(uninstall_ok(&r.root).contains("removed graphify from post-commit"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), user);
    assert!(status_ok(&r.root).contains("post-commit: not installed"));
    assert!(!r.root.join(".git/hooks/post-rewrite").exists());
}

#[test]
fn hooks_that_cannot_take_a_shell_block_are_left_alone() {
    let r = Repo::new();
    let hooks = r.root.join(".git/hooks");
    let kept = [
        (
            "post-commit",
            "#!/usr/bin/env python3\nprint(1)\n".to_string(),
        ),
        (
            "post-merge",
            format!("#!/bin/sh\necho a\n{HOOK_MARKER}\necho b\n"),
        ),
        (
            "post-rewrite",
            "#!/bin/sh\n\'\'\'exec\' python \"$0\"\n\' \'\'\'\nprint(1)\n".to_string(),
        ),
    ];
    for (h, body) in &kept {
        write_exec(&hooks.join(h), body.as_bytes());
    }
    // The end line removed: a later `update ... || true` of the user's must not end the block.
    let cut = hook_script("post-commit", "x", "", None).replace(&format!("{HOOK_END}\n"), "");
    assert_eq!(
        block_span(format!("#!/bin/sh\n{cut}npm update x || true\n").as_bytes()),
        None
    );
    // A link to another of the hooks: writing through it would replace that one's block.
    std::os::unix::fs::symlink("post-merge", hooks.join("post-checkout")).unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    hook_install(&r.root, &mut out, &mut err).unwrap();
    for (h, body) in &kept {
        assert_eq!(
            &std::fs::read_to_string(hooks.join(h)).unwrap(),
            body,
            "{h}"
        );
    }
    let err = text(err);
    for want in [
        "post-commit already exists",
        "no end line",
        "post-rewrite already exists",
        "post-checkout is a symbolic link",
    ] {
        assert!(err.contains(want), "{want}: {err}");
    }
}

#[test]
fn an_old_whole_file_hook_is_replaced_and_removed() {
    let r = Repo::new();
    let path = r.root.join(".git/hooks/post-commit");
    let old = format!(
        "#!/bin/sh\n{HOOK_MARKER}\nexec x update . >/dev/null 2>&1 || true\ngit lfs post-commit\n"
    );
    write_exec(&path, old.as_bytes());
    assert!(status_ok(&r.root).contains("post-commit: installed (out of date"));
    install_ok(&r.root);
    let got = std::fs::read_to_string(&path).unwrap();
    assert!(!got.contains("exec x"), "{got}");
    assert!(
        got.ends_with(&format!("{HOOK_END}\ngit lfs post-commit\n")),
        "{got}"
    );
    write_exec(&path, old.as_bytes());
    uninstall_ok(&r.root);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "#!/bin/sh\ngit lfs post-commit\n"
    );
}

#[test]
fn husky_hooks_go_to_the_user_directory() {
    let r = Repo::new();
    std::fs::create_dir_all(r.root.join(".husky/_")).unwrap();
    std::fs::create_dir(r.root.join("pkg")).unwrap();
    git_run(&r.root, &["config", "core.hooksPath", ".husky/_"]);
    // From a subdirectory too.
    install_ok(&r.root.join("pkg"));
    assert!(r.root.join(".husky/post-commit").exists());
    assert!(!r.root.join(".husky/_/post-commit").exists());
    assert!(!r.root.join(".git/hooks/post-commit").exists());
    let status = status_ok(&r.root);
    assert!(status.contains("post-commit: installed\n"), "{status}");
}

/// #604 (D-441): `sh` and git expand nothing in the graphify path of the merge driver.
#[test]
fn merge_driver_path_is_not_expanded() {
    assert!(driver_command("/o/graph ify").starts_with("g=\"/o/graph ify\"; "));
    let tmp = TempDir::new();
    let path = "/x/$(touch ran)`touch ran`$HOME%A/graphify";
    let driver = driver_command(path);
    let (word, _) = driver
        .strip_prefix("g=")
        .and_then(|d| d.split_once("; [ -x "))
        .expect("g=<word>;");
    // git turns `%%` back into `%` before `sh` sees the command
    let out = Command::new("sh")
        .arg("-c")
        .arg(format!("printf %s {}", word.replace("%%", "%")))
        .current_dir(tmp.path())
        .output()
        .expect("sh");
    assert_eq!(out.stdout, path.as_bytes());
    assert!(!tmp.join("ran").exists());
}

/// The driver says why it fails; a silent exit 1 reads to git as a plain conflict.
#[test]
fn merge_driver_reports_a_missing_binary() {
    let driver = driver_command("/gone/graphify");
    assert!(!driver.replace("%O %A %B", "").contains('%'), "{driver}");
    let out = Command::new("/bin/sh")
        .arg("-c")
        .arg(driver.replace("%O %A %B", "o a b"))
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("sh");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(out.stderr).contains("run graphify hook install again"));
}

#[test]
fn a_moved_graphify_is_looked_up_on_path() {
    let r = Repo::new();
    r.graph_dir(&r.root);
    let gone = r.tmp.join("gone/graphify");
    let block = hook_script("post-commit", gone.to_str().unwrap(), "", None);
    write_exec(
        &r.root.join(".git/hooks/post-commit"),
        format!("#!/bin/sh\n{block}").as_bytes(),
    );
    let bin = r.tmp.join("bin");
    std::fs::create_dir(&bin).unwrap();
    write_exec(
        &bin.join("graphify"),
        b"#!/bin/sh\n[ \"$1\" = --help ] && { echo '--ref REV'; exit; }\necho \"$1\" >>\"$0.out\"\n",
    );
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let ok = Command::new("git")
        .arg("-C")
        .arg(&r.root)
        .args(["commit", "-q", "--allow-empty", "-m", "c"])
        .env("PATH", path)
        .env("GRAPHIFY_REBUILD_LOG", r.tmp.join("log"))
        .env_remove("GRAPHIFY_OUT")
        .status()
        .expect("run git");
    assert!(ok.success());
    let out = bin.join("graphify.out");
    wait(|| std::fs::read_to_string(&out).is_ok_and(|s| s == "update\n"));
}

#[test]
fn hook_install_warns_when_hooks_path_points_elsewhere() {
    let r = Repo::new();
    let other = TempDir::new();
    git_run(
        &r.root,
        &["config", "core.hooksPath", other.path().to_str().unwrap()],
    );
    let (mut out, mut err) = (Vec::new(), Vec::new());
    hook_install(&r.root, &mut out, &mut err).unwrap();
    assert!(text(err).contains("so these hooks are inactive"));
}

// D-1112, D-1113: the rebuild runs at low priority and with a time limit, and a failed one (as
// the watchdog's exit) leaves no lock.
#[test]
fn the_rebuild_is_niced_limited_and_frees_its_lock() {
    let r = Repo::new();
    let stub = r.tmp.join("stub.sh");
    write_exec(
        &stub,
        b"#!/bin/sh\necho \"$GRAPHIFY_REBUILD_TIMEOUT\" >>\"$0.out\"\nexit 1\n",
    );
    let block = hook_script("post-commit", stub.to_str().unwrap(), "", None);
    write_exec(
        &r.root.join(".git/hooks/post-commit"),
        format!("#!/bin/sh\n{block}").as_bytes(),
    );
    assert!(block.contains("nice -n 10 \"$g\" update"), "{block}");
    r.graph_dir(&r.root);
    assert_eq!(r.commit_file("a", "1"), 1);
    assert_eq!(r.recorded(), "600\n");
    wait(|| !r.root.join("graphify-out/.hook-lock").exists());
    // a value that is not a number counts as unset
    std::fs::remove_file(r.tmp.join("stub.sh.out")).unwrap();
    let out = Command::new("git")
        .arg("-C")
        .arg(&r.root)
        .args(["commit", "--allow-empty", "-qm", "b"])
        .env("GRAPHIFY_REBUILD_LOG", r.tmp.join("log"))
        .env("GRAPHIFY_REBUILD_TIMEOUT", "10m")
        .env_remove("GRAPHIFY_OUT")
        .output()
        .expect("run git");
    assert!(out.status.success());
    assert_eq!(r.recorded(), "600\n");
    wait(|| !r.root.join("graphify-out/.hook-lock").exists());
}
