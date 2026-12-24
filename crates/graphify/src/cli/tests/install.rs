//! Port of `install_test.go` (2 tests), then the upstream case of `test_install.py` that holds for
//! graphify-go v0.12.0. Go's `t.Setenv("HOME", home)` is `install_in(home/.claude, ..)`: no test touches
//! the real `$HOME`.

use super::install_in;
use crate::cli::maintenance::maint_util::{args, must};
use crate::testutil::TempDir;

fn dest(home: &TempDir) -> std::path::PathBuf {
    home.join(".claude/skills/graphify/SKILL.md")
}

#[test]
fn test_install_skill_idempotent_and_uninstall() {
    let home = TempDir::new();
    let dest = dest(&home);
    let mut out = Vec::<u8>::new();

    for _ in 0..2 {
        // re-running is a no-op
        must("install", install_in(&home.join(".claude"), &[], &mut out));
        let got = std::fs::read_to_string(&dest)
            .unwrap_or_else(|e| panic!("read {}: {e}", dest.display()));
        assert!(
            got.contains("name: graphify"),
            "installed skill missing frontmatter: {:?}",
            got.chars().take(80).collect::<String>()
        );
    }

    must(
        "uninstall",
        install_in(&home.join(".claude"), &args(&["--uninstall"]), &mut out),
    );
    let dir = dest.parent().unwrap();
    assert!(!dir.exists(), "skill dir still present after uninstall");
    // uninstall removes only the graphify skill, leaving ~/.claude/skills intact
    assert!(home.join(".claude/skills").exists(), "skills dir removed");
}

#[test]
fn test_install_rejects_unknown_args() {
    let home = TempDir::new();
    let mut out = Vec::<u8>::new();
    assert!(
        install_in(&home.join(".claude"), &args(&["--nope"]), &mut out).is_err(),
        "expected error for unknown arg"
    );
}

// ---- upstream `test_install.py` ----

#[test]
fn test_install_default_claude() {
    let home = TempDir::new();
    must(
        "install",
        install_in(&home.join(".claude"), &[], &mut Vec::<u8>::new()),
    );
    assert!(dest(&home).exists());
}

// D-112: a symlink planted at SKILL.md is replaced, not written through (Go os.WriteFile follows it).
#[test]
fn test_install_does_not_write_through_symlink() {
    let home = TempDir::new();
    let dest = dest(&home);
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    let victim = home.join("victim");
    std::fs::write(&victim, "keep").unwrap();
    std::os::unix::fs::symlink(&victim, &dest).unwrap();
    let mut out = Vec::<u8>::new();
    must("install", install_in(&home.join(".claude"), &[], &mut out));
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
    assert!(
        !std::fs::symlink_metadata(&dest)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        std::fs::read_to_string(&dest)
            .unwrap()
            .contains("name: graphify")
    );
}

/// #382: a Claude directory that is not UTF-8 is used as its bytes, not as its U+FFFD form. APFS
/// refuses such a name, so only the wrong directory is asserted absent.
#[test]
fn test_install_keeps_non_utf8_claude_dir() {
    use std::os::unix::ffi::OsStrExt;
    let root = TempDir::new();
    let claude = root.path().join(std::ffi::OsStr::from_bytes(b"c\xff"));
    let _ = install_in(&claude, &[], &mut Vec::new());
    assert!(!root.path().join("c\u{fffd}").exists());
    // with no skill there, `--uninstall` succeeds
    let no_skill = root.path().join(std::ffi::OsStr::from_bytes(b"d\xff"));
    must(
        "uninstall",
        install_in(&no_skill, &args(&["--uninstall"]), &mut Vec::new()),
    );
}
