//! Port of `maintenance_test.go` (6 tests), then the upstream cases of `test_hooks.py` that hold
//! for graphify-go v0.12.0 (the basic install, uninstall and status behaviour of the three hooks).

use std::path::Path;

use super::maint_util::{
    git_run, hook_args, install_ok, is_exec, must, status_ok, text, uninstall_ok, write_exec,
};
use super::{
    HOOK_END, HOOK_MARKER, MANAGED_GIT_HOOKS, cmd_hook, hook_install, hook_script, watch_tick,
};
use crate::cli::main::{cmd_build, cmd_update};
use crate::testutil::TempDir;

const FOREIGN: &[u8] = b"#!/bin/sh\necho mine\n";

fn hook_file(root: &TempDir, h: &str) -> std::path::PathBuf {
    root.join(&format!(".git/hooks/{h}"))
}

fn init(root: &TempDir) {
    git_run(root.path(), &["init"]);
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

#[test]
fn test_hook_install() {
    let root = TempDir::new();
    init(&root);
    // A pre-existing, non-graphify hook keeps its commands (D-321).
    let foreign = hook_file(&root, "post-merge");
    write_exec(&foreign, FOREIGN);

    let (mut out, mut err) = (Vec::<u8>::new(), Vec::<u8>::new());
    must(
        "hook install",
        cmd_hook(&hook_args("install", root.path()), &mut out, &mut err),
    );

    let pc = hook_file(&root, "post-commit");
    let data =
        std::fs::read_to_string(&pc).unwrap_or_else(|e| panic!("post-commit not written: {e}"));
    assert!(
        data.contains(HOOK_MARKER) && data.contains("update"),
        "post-commit missing marker or update call:\n{data}"
    );
    assert!(is_exec(&pc), "post-commit is not executable");
    assert!(
        std::fs::read(&foreign).unwrap().ends_with(b"\necho mine\n"),
        "foreign post-merge hook was overwritten"
    );
}

#[test]
fn test_hook_install_rejects_non_repo() {
    let root = TempDir::new();
    let (mut out, mut err) = (Vec::<u8>::new(), Vec::<u8>::new());
    assert!(
        cmd_hook(&hook_args("install", root.path()), &mut out, &mut err).is_err(),
        "expected error installing hooks outside a git repo"
    );
}

#[test]
fn test_hook_uninstall() {
    let root = TempDir::new();
    init(&root);
    let (mut out, mut err) = (Vec::<u8>::new(), Vec::<u8>::new());
    must(
        "hook install",
        cmd_hook(&hook_args("install", root.path()), &mut out, &mut err),
    );
    // A foreign hook (no marker) must survive uninstall.
    let foreign = hook_file(&root, "post-merge");
    write_exec(&foreign, FOREIGN);

    must(
        "hook uninstall",
        cmd_hook(&hook_args("uninstall", root.path()), &mut out, &mut err),
    );
    assert!(
        !hook_file(&root, "post-commit").exists(),
        "post-commit hook was not removed"
    );
    assert_eq!(
        std::fs::read(&foreign).unwrap(),
        FOREIGN,
        "foreign post-merge hook was removed"
    );

    // Uninstall is idempotent: a second run on an already-clean repo succeeds.
    must(
        "second uninstall",
        cmd_hook(&hook_args("uninstall", root.path()), &mut out, &mut err),
    );
}

#[test]
fn test_hook_status() {
    let root = TempDir::new();
    init(&root);

    let mut out = Vec::<u8>::new();
    let mut err = Vec::<u8>::new();
    must(
        "hook status",
        cmd_hook(&hook_args("status", root.path()), &mut out, &mut err),
    );
    let got = text(out);
    assert!(
        got.contains("post-commit: not installed"),
        "before install, want post-commit not installed:\n{got}"
    );

    must(
        "hook install",
        cmd_hook(
            &hook_args("install", root.path()),
            &mut Vec::<u8>::new(),
            &mut err,
        ),
    );
    let mut out = Vec::<u8>::new();
    must(
        "hook status",
        cmd_hook(&hook_args("status", root.path()), &mut out, &mut err),
    );
    let got = text(out);
    assert!(
        got.contains("post-commit: installed"),
        "after install, want post-commit installed:\n{got}"
    );
}

#[test]
fn test_hook_unknown_subcommand() {
    let root = TempDir::new();
    let (mut out, mut err) = (Vec::<u8>::new(), Vec::<u8>::new());
    let bogus = hook_args("bogus", root.path());
    assert!(
        cmd_hook(&bogus, &mut out, &mut err).is_err(),
        "expected error for unknown hook subcommand"
    );
    assert!(
        cmd_hook(&[], &mut out, &mut err).is_err(),
        "expected error for missing hook subcommand"
    );
}

// Go calls `cmdBuild([]string{root})` and `cmdUpdate([]string{root})` (maintenance_test.go:140,
// :153). It needs `.go` extraction: the golang grammar (graphify-rs-ihc.24).
#[test]
fn test_watch_tick() {
    let root = TempDir::new();
    let write = |rel: &str, content: &str| {
        root.write(rel, content.as_bytes());
    };
    let root_arg = [root.path().as_os_str().to_owned()];
    let (mut out, mut err) = (Vec::<u8>::new(), Vec::<u8>::new());
    let mut docs = std::collections::HashMap::new();
    let mut tick = || must("watch_tick", watch_tick(root.path(), &mut docs));
    write("a.go", "package p\n\nfunc A() {}\n");
    must("build", cmd_build(&root_arg, &mut out, &mut err));

    let changed = tick();
    assert_eq!(changed, None, "no edit");

    write("a.go", "package p\n\nfunc A() {}\n\nfunc B() {}\n");
    let code = tick();
    assert_eq!(code, Some(false), "edited file: a change, all code");

    must("update", cmd_update(&root_arg, &mut out, &mut err));
    write("c.go", "package p\n\nfunc C() {}\n");
    let code = tick();
    assert_eq!(code, Some(false), "added file");
    write("n.md", "# N\n");
    assert_eq!(tick(), Some(true), "added document");
    must("update", cmd_update(&root_arg, &mut out, &mut err));
    assert_eq!(tick(), None, "no edit since the last tick");
    write("n.md", "# N\n\n## More\n");
    // As a commit hook does: the cache has the new document before the tick.
    must("update", cmd_update(&root_arg, &mut out, &mut err));
    assert_eq!(tick(), Some(true), "edited document, then update");
    write("t.txt", "one\n");
    assert_eq!(tick(), Some(true), "added text document");
    assert_eq!(tick(), None, "no edit to the text document");
    write("t.txt", "one two\n");
    assert_eq!(tick(), Some(true), "edited text document");
    std::fs::remove_file(root.path().join("t.txt")).expect("remove");
    assert_eq!(tick(), Some(false), "removed text document");
}

#[test]
fn hook_script_quotes_exe_path() {
    // D-320: one single-quoted `sh` word, so `$`, backticks and quotes in the path stay text.
    let exe = "/tmp/a $(b) `c` 'd'/é/graphify";
    for h in MANAGED_GIT_HOOKS {
        let got = hook_script(h, exe, "");
        let want = r#"graphify-hook '/tmp/a $(b) `c` '\''d'\''/é/graphify' "$PWD""#;
        assert!(got.contains(want), "{h}: {got}");
    }
}

// ---- upstream `test_hooks.py` ----

#[test]
fn test_install_creates_hook() {
    let root = TempDir::new();
    init(&root);
    let result = install_ok(root.path());
    let hook = hook_file(&root, "post-commit");
    assert!(hook.exists());
    assert!(read(&hook).contains(HOOK_MARKER));
    assert!(result.contains("installed"), "{result}");
}

#[test]
fn test_install_is_executable() {
    let root = TempDir::new();
    init(&root);
    install_ok(root.path());
    assert!(is_exec(&hook_file(&root, "post-commit")));
}

// Reinstall rewrites the block in place (it prints "installed git hooks" again, not
// "already installed"); the block still appears once.
#[test]
fn test_install_idempotent() {
    let root = TempDir::new();
    init(&root);
    install_ok(root.path());
    install_ok(root.path());
    let hook = hook_file(&root, "post-commit");
    assert_eq!(read(&hook).matches(HOOK_END).count(), 1);
}

#[test]
fn test_uninstall_removes_hook() {
    let root = TempDir::new();
    init(&root);
    install_ok(root.path());
    let result = uninstall_ok(root.path());
    assert!(!hook_file(&root, "post-commit").exists());
    assert!(result.contains("removed post-commit"), "{result}");
}

// Go prints nothing for a hook that is absent.
#[test]
fn test_uninstall_no_hook() {
    let root = TempDir::new();
    init(&root);
    let result = uninstall_ok(root.path());
    assert!(!result.contains("removed"), "{result}");
}

#[test]
fn test_status_installed() {
    let root = TempDir::new();
    init(&root);
    install_ok(root.path());
    assert!(status_ok(root.path()).contains("installed"));
}

#[test]
fn test_status_not_installed() {
    let root = TempDir::new();
    init(&root);
    assert!(status_ok(root.path()).contains("not installed"));
}

// Go's error text is `<root> is not a git repository` (upstream: RuntimeError "No git repository").
#[test]
fn test_no_git_repo_raises() {
    let root = TempDir::new();
    let (mut out, mut err) = (Vec::<u8>::new(), Vec::<u8>::new());
    let e = hook_install(&root.join("not_a_repo"), &mut out, &mut err).unwrap_err();
    assert!(e.to_string().contains("is not a git repository"), "{e}");
}

#[test]
fn test_install_creates_post_checkout_hook() {
    let root = TempDir::new();
    init(&root);
    install_ok(root.path());
    let hook = hook_file(&root, "post-checkout");
    assert!(hook.exists());
    assert!(read(&hook).contains(HOOK_MARKER));
}

#[test]
fn test_install_post_checkout_is_executable() {
    let root = TempDir::new();
    init(&root);
    install_ok(root.path());
    assert!(is_exec(&hook_file(&root, "post-checkout")));
}

#[test]
fn test_uninstall_removes_post_checkout_hook() {
    let root = TempDir::new();
    init(&root);
    install_ok(root.path());
    uninstall_ok(root.path());
    assert!(!hook_file(&root, "post-checkout").exists());
}

#[test]
fn test_install_creates_post_merge_hook() {
    let root = TempDir::new();
    init(&root);
    install_ok(root.path());
    let hook = hook_file(&root, "post-merge");
    assert!(hook.exists());
    assert!(read(&hook).contains(HOOK_MARKER));
}

#[test]
fn test_install_post_merge_is_executable() {
    let root = TempDir::new();
    init(&root);
    install_ok(root.path());
    assert!(is_exec(&hook_file(&root, "post-merge")));
}

#[test]
fn test_uninstall_removes_post_merge_hook() {
    let root = TempDir::new();
    init(&root);
    install_ok(root.path());
    uninstall_ok(root.path());
    assert!(!hook_file(&root, "post-merge").exists());
}

#[test]
fn test_status_shows_both_hooks() {
    let root = TempDir::new();
    init(&root);
    install_ok(root.path());
    let result = status_ok(root.path());
    assert!(result.contains("post-commit"));
    assert!(result.contains("post-checkout"));
    assert!(result.matches("installed").count() >= 2, "{result}");
}

#[test]
fn test_status_shows_post_merge_hook() {
    let root = TempDir::new();
    init(&root);
    install_ok(root.path());
    assert!(status_ok(root.path()).contains("post-merge: installed"));

    uninstall_ok(root.path());
    assert!(status_ok(root.path()).contains("post-merge: not installed"));
}

// ---- Go os.MkdirAll / os.RemoveAll / os.ReadFile error paths (a regular file stands where a
// directory is expected, so the triggers hold for root too) ----

#[test]
fn test_mkdir_all_go_errors() {
    use super::mkdir_all;
    let root = TempDir::new();
    let f = root.write("f", b"x");
    let want = format!("mkdir {}: not a directory", f.display());
    assert_eq!(mkdir_all(&f).unwrap_err().to_string(), want);
    // the error names the parent that is a file, not the requested path
    assert_eq!(mkdir_all(&f.join("a/b")).unwrap_err().to_string(), want);
    let deep = root.join("p/q/r");
    must("mkdir_all", mkdir_all(&deep));
    must("mkdir_all again", mkdir_all(&deep));
    assert!(deep.is_dir());
}

#[test]
fn test_remove_all_go_semantics() {
    use super::remove_all;
    let root = TempDir::new();
    let f = root.write("f", b"x");
    must(
        "missing",
        remove_all(&format!("{}/nope", root.path().display())),
    );
    must("regular file", remove_all(f.to_str().unwrap()));
    assert!(!f.exists());
    let g = root.write("g", b"x");
    let gs = g.to_str().unwrap();
    assert_eq!(
        remove_all(&format!("{gs}/x")).unwrap_err().to_string(),
        format!("unlinkat {gs}/x: not a directory")
    );
    assert_eq!(
        remove_all(&format!("{gs}/x/y")).unwrap_err().to_string(),
        format!("open {gs}/x: not a directory")
    );
    root.write("d/e/h", b"x");
    must("tree", remove_all(root.join("d").to_str().unwrap()));
    assert!(!root.join("d").exists());
}

#[test]
fn test_ensure_merge_attr_read_error_is_read() {
    use super::ensure_merge_attr;
    let root = TempDir::new();
    std::fs::create_dir(root.join(".gitattributes")).unwrap();
    let r = root.path().to_str().unwrap();
    assert_eq!(
        ensure_merge_attr(r).unwrap_err().to_string(),
        format!("read {r}/.gitattributes: is a directory")
    );
}

// ---- D-117 (graphify-rs-0gc.68): the hook roots the rebuild under an exported GIT_DIR ----

/// Runs the installed post-commit hook of `repo` from `cwd` with `git_dir` exported, using a stub
/// executable that records its second argument; returns that root.
fn hook_root(repo: &TempDir, hook: &Path, cwd: &Path, git_dir: &Path) -> String {
    let stub = repo.join("stub.sh");
    write_exec(&stub, b"#!/bin/sh\nprintf %s \"$2\" > \"$0.out\"\n");
    let exe = stub.to_str().unwrap_or_else(|| panic!("utf8 path"));
    let block = hook_script("post-commit", exe, "");
    write_exec(hook, format!("#!/bin/sh\n{block}").as_bytes());
    let _ = std::fs::remove_file(repo.join("stub.sh.out"));
    let st = std::process::Command::new("/bin/sh")
        .arg(hook)
        .current_dir(cwd)
        .env("GIT_DIR", git_dir)
        .env("GRAPHIFY_REBUILD_LOG", repo.join("log"))
        .env_remove("GRAPHIFY_OUT")
        .env_remove("GRAPHIFY_SKIP_HOOK")
        .status()
        .unwrap_or_else(|e| panic!("run hook: {e}"));
    assert!(st.success(), "hook exit {st}");
    // The hook starts the rebuild detached.
    let out = repo.join("stub.sh.out");
    for _ in 0..1000 {
        if std::fs::metadata(&out).is_ok_and(|m| m.len() > 0) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    read(&out)
}

fn canon(p: &Path) -> std::path::PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|e| panic!("canonicalize {}: {e}", p.display()))
}

#[test]
fn hook_roots_at_top_under_exported_git_dir() {
    let repo = TempDir::new();
    init(&repo);
    git_run(repo.path(), &["config", "user.email", "a@b.c"]);
    git_run(repo.path(), &["config", "user.name", "t"]);
    git_run(repo.path(), &["commit", "--allow-empty", "-m", "x"]);
    std::fs::create_dir(repo.join("graphify-out")).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let sub = repo.join("sub");
    std::fs::create_dir_all(&sub).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let hook = repo.join("hook.sh");

    // Primary checkout: GIT_DIR exported, cwd in sub/ (show-toplevel would say sub).
    let got = hook_root(&repo, &hook, &sub, &repo.join(".git"));
    assert_eq!(canon(Path::new(&got)), canon(repo.path()));

    // Linked worktree: the worktree, not the main checkout.
    let wt = repo.join("wt");
    git_run(repo.path(), &["worktree", "add", "-q", "wt"]);
    std::fs::create_dir(wt.join("graphify-out")).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let wsub = wt.join("sub");
    std::fs::create_dir_all(&wsub).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let got = hook_root(&repo, &hook, &wsub, &repo.join(".git/worktrees/wt"));
    assert_eq!(canon(Path::new(&got)), canon(&wt));
}

// #642: a read-only hook is rewritten with a warning, and keeps its mode.
#[test]
fn a_read_only_hook_is_rewritten_with_a_warning() {
    use std::os::unix::fs::PermissionsExt;
    let root = TempDir::new();
    init(&root);
    let hook = hook_file(&root, "post-commit");
    write_exec(&hook, FOREIGN);
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o555)).expect("chmod");
    for sub in ["install", "uninstall"] {
        let (mut out, mut err) = (Vec::<u8>::new(), Vec::<u8>::new());
        must(
            sub,
            cmd_hook(&hook_args(sub, root.path()), &mut out, &mut err),
        );
        let err = text(err);
        assert!(err.contains("post-commit is read-only"), "{sub}: {err}");
        let mode = std::fs::metadata(&hook).expect("stat").permissions().mode();
        assert_eq!(mode & 0o777, 0o555);
    }
    assert_eq!(read(&hook).as_bytes(), FOREIGN);
    // the warning stops nothing: the other hooks are installed too
    install_ok(root.path());
    for h in MANAGED_GIT_HOOKS {
        assert!(read(&hook_file(&root, h)).contains(HOOK_MARKER), "{h}");
    }
}
