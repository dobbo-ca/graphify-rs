//! Port of `hook_postcheckout_test.go` (1 test), then the upstream case of
//! `test_hook_chain_survives_skip.py` that holds for graphify-go v0.12.0.

use std::process::Command;

use super::maint_util::{git_run, install_ok, text};
use super::{MANAGED_GIT_HOOKS, POST_CHECKOUT_GUARDS};
use crate::testutil::TempDir;

fn read_hook(repo: &TempDir, h: &str) -> String {
    let p = repo.join(&format!(".git/hooks/{h}"));
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {h}: {e}"))
}

// The post-checkout hook must skip the rebuild when HEAD did not move or when only files were
// checked out; the other hooks do not look at those arguments.
#[test]
fn test_post_checkout_hook_guards() {
    let repo = TempDir::new();
    git_run(repo.path(), &["init"]);
    install_ok(repo.path());

    let got = read_hook(&repo, "post-checkout");
    assert!(
        got.contains(POST_CHECKOUT_GUARDS),
        "post-checkout is missing the guards:\n{got}"
    );
    for h in ["post-commit", "post-merge", "post-rewrite"] {
        let got = read_hook(&repo, h);
        assert!(!got.contains(POST_CHECKOUT_GUARDS), "{h}:\n{got}");
    }

    // The generated scripts must at least be valid shell.
    for h in MANAGED_GIT_HOOKS {
        let out = Command::new("/bin/sh")
            .arg("-n")
            .arg(repo.join(&format!(".git/hooks/{h}")))
            .output()
            .expect("run /bin/sh");
        assert!(
            out.status.success(),
            "{h} is not valid shell: {}: {}",
            out.status,
            text(out.stderr)
        );
    }
}

// ---- upstream `test_hook_chain_survives_skip.py` ----

// The chaining cases are in `hook_run.rs` (D-321). Reinstall recognises the block and rewrites it
// in place, leaving the same file.
#[test]
fn test_the_block_is_still_recognised_and_updated_in_place() {
    let repo = TempDir::new();
    git_run(repo.path(), &["init"]);
    install_ok(repo.path());
    let first = read_hook(&repo, "post-commit");
    install_ok(repo.path());
    assert_eq!(read_hook(&repo, "post-commit"), first);
}
