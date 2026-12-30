//! Port of `install_test.go` (2 tests), then the upstream case of `test_install.py` that holds for
//! graphify-go v0.12.0. Go's `t.Setenv("HOME", home)` is `install_in(home/.claude, ..)`: no test touches
//! the real `$HOME`.

use crate::cli::maintenance::maint_util::{args, must};
use crate::testutil::TempDir;
use std::ffi::OsString;
use std::path::Path;

/// The `claude` platform with its directory given.
fn install_in(claude: &Path, a: &[OsString], out: &mut Vec<u8>) -> Result<(), crate::cli::Error> {
    super::install_in(None, Some(claude.as_os_str()), a, out)
}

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

/// #445: `--platform` copies the skill where upstream's table puts it, under `$HOME`.
#[test]
fn test_install_platform() {
    let home = TempDir::new();
    let run = |a: &[&str]| {
        // a Claude directory moves only the Claude skill
        super::install_in(
            Some(home.path().as_os_str()),
            Some(home.join("cfg").as_os_str()),
            &args(a),
            &mut Vec::new(),
        )
    };
    for (a, dir) in [
        (&["--platform", "codex"][..], ".codex/skills/graphify"),
        (&["--platform=amp"][..], ".config/agents/skills/graphify"),
        (&["skills"][..], ".agents/skills/graphify"),
        (&["--platform", "windows"][..], "cfg/skills/graphify"),
        (&["pi"][..], ".pi/agent/skills/graphify"),
        (&["antigravity"][..], ".gemini/config/skills/graphify"),
        (&["aider"][..], ".aider/graphify"),
        (&["claw"][..], ".openclaw/skills/graphify"),
        (&["droid"][..], ".factory/skills/graphify"),
        (&["opencode"][..], ".config/opencode/skills/graphify"),
        // a repeated or empty value is accepted, as upstream
        (
            &["--platform=", "kiro", "--platform", "kiro"][..],
            ".kiro/skills/graphify",
        ),
    ] {
        must("install", run(a));
        let skill = home.join(dir).join("SKILL.md");
        assert_eq!(
            std::fs::read_to_string(&skill).unwrap(),
            crate::skills::GRAPHIFY
        );
        must("uninstall", run(&[a, &["--uninstall"]].concat()));
        assert!(!home.join(dir).exists(), "{dir} still present");
    }
    for bad in [
        &["--platform", "nope"][..],
        &["--platform"],
        &["codex", "amp"],
    ] {
        assert!(run(bad).is_err(), "{bad:?}");
    }
    must("devin", run(&["devin"]));
    let devin =
        std::fs::read_to_string(home.join(".config/devin/skills/graphify/SKILL.md")).unwrap();
    let (front, body) = devin.split_once("\n---\n").unwrap();
    assert!(front.ends_with("  - model"), "{front}");
    assert!(crate::skills::GRAPHIFY.ends_with(body));
}

/// An edited SKILL.md is kept as `.bak`, upstream's `references/` as `references.bak[.N]`, and
/// other files stay.
#[test]
fn test_install_keeps_user_files() {
    let home = TempDir::new();
    let claude = home.join(".claude");
    let dir = claude.join("skills/graphify");
    std::fs::create_dir_all(dir.join("references")).unwrap();
    for (name, text) in [
        ("SKILL.md", "MY EDITS"),
        (".graphify_version", "0.9.126"),
        ("references/hooks.md", "x"),
        ("notes.md", "mine"),
    ] {
        std::fs::write(dir.join(name), text).unwrap();
    }
    let read = |n: &str| std::fs::read_to_string(dir.join(n)).unwrap();
    for _ in 0..2 {
        must("install", install_in(&claude, &[], &mut Vec::new()));
        assert_eq!(read("SKILL.md.bak"), "MY EDITS");
    }
    assert!(!dir.join("references").exists() && !dir.join(".graphify_version").exists());
    assert_eq!(read("references.bak/hooks.md"), "x");
    std::fs::create_dir(dir.join("references")).unwrap();
    std::fs::write(dir.join("references/mine.md"), "mine").unwrap();
    std::fs::write(dir.join(".graphify_version"), "0.9.126").unwrap();
    must(
        "uninstall",
        install_in(&claude, &args(&["--uninstall"]), &mut Vec::new()),
    );
    assert!(!dir.join("SKILL.md").exists());
    assert_eq!(read("references.bak/hooks.md"), "x");
    assert_eq!(read("references.bak.1/mine.md"), "mine");
    assert_eq!(read("notes.md"), "mine");
    assert_eq!(read("SKILL.md.bak"), "MY EDITS");
}

/// D-495: an edited SKILL.md survives `--uninstall`, an earlier backup survives the next install,
/// and `references/` without upstream's stamp is the user's.
#[test]
fn test_install_never_drops_user_text() {
    let home = TempDir::new();
    let claude = home.join(".claude");
    let dir = claude.join("skills/graphify");
    std::fs::create_dir_all(dir.join("references")).unwrap();
    std::fs::write(dir.join("references/mine.md"), "mine").unwrap();
    let read = |n: &str| std::fs::read_to_string(dir.join(n)).unwrap();
    let run = |a: &[&str]| must("run", install_in(&claude, &args(a), &mut Vec::<u8>::new()));
    for text in ["FIRST", "SECOND", "SECOND"] {
        std::fs::write(dir.join("SKILL.md"), text).unwrap();
        run(&[]);
    }
    assert_eq!(read("SKILL.md.bak"), "FIRST");
    assert_eq!(read("SKILL.md.bak.1"), "SECOND");
    assert!(!dir.join("SKILL.md.bak.2").exists());
    std::fs::write(dir.join("SKILL.md"), "EDITED").unwrap();
    run(&["--uninstall"]);
    assert_eq!(read("SKILL.md"), "EDITED");
    assert_eq!(read("references/mine.md"), "mine");
}

/// D-495: a backup name that is a link is passed over, never read: a repository can point it at
/// /dev/zero.
#[test]
fn test_install_passes_over_a_linked_backup_name() {
    let home = TempDir::new();
    let claude = home.join(".claude");
    let dir = claude.join("skills/graphify");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("SKILL.md"), "MY EDITS").unwrap();
    std::os::unix::fs::symlink("/dev/zero", dir.join("SKILL.md.bak")).unwrap();
    must("install", install_in(&claude, &[], &mut Vec::new()));
    assert!(dir.join("SKILL.md.bak").is_symlink());
    let bak = std::fs::read_to_string(dir.join("SKILL.md.bak.1")).unwrap();
    assert_eq!(bak, "MY EDITS");
}

/// D-496: nothing is written or removed through a linked skill directory.
#[test]
fn test_install_refuses_linked_skill_dir() {
    let home = TempDir::new();
    let claude = home.join(".claude");
    let (out, link) = (home.join("out"), claude.join("skills/graphify"));
    std::fs::create_dir_all(&out).unwrap();
    std::fs::create_dir_all(claude.join("skills")).unwrap();
    std::fs::write(out.join("SKILL.md"), "keep").unwrap();
    std::os::unix::fs::symlink(&out, &link).unwrap();
    assert!(install_in(&claude, &[], &mut Vec::new()).is_err());
    must(
        "uninstall",
        install_in(&claude, &args(&["--uninstall"]), &mut Vec::new()),
    );
    assert!(std::fs::symlink_metadata(&link).is_err());
    assert_eq!(
        std::fs::read_to_string(out.join("SKILL.md")).unwrap(),
        "keep"
    );
}

#[test]
fn test_install_help_lists_platforms() {
    let mut out = Vec::new();
    must(
        "help",
        super::install_in(None, None, &args(&["--help"]), &mut out),
    );
    assert!(String::from_utf8(out).unwrap().contains("codex, opencode"));
}

/// D-1111: a released SKILL.md is ours: replaced with no backup, and uninstall removes it.
#[test]
fn test_install_upgrades_and_removes_a_released_skill() {
    let devin = |s: &str| {
        let keys = format!("\n{}---\n", crate::skills::DEVIN_FRONTMATTER);
        s.replacen("\n---\n", &keys, 1)
    };
    let old = crate::skills::OLD_GRAPHIFY[0];
    for (platform, dir, old) in [
        ("claude", ".claude/skills/graphify", old.to_string()),
        ("devin", ".config/devin/skills/graphify", devin(old)),
    ] {
        let home = TempDir::new();
        let dir = home.join(dir);
        let run = |a: &[&str]| {
            let h = Some(home.path().as_os_str());
            must("run", super::install_in(h, None, &args(a), &mut Vec::new()));
        };
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), &old).unwrap();
        run(&["--uninstall", "--platform", platform]);
        assert!(!dir.exists(), "{platform}: the old skill stays");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), &old).unwrap();
        run(&["--platform", platform]);
        let new = std::fs::read_to_string(dir.join("SKILL.md")).unwrap();
        assert!(new.contains("graphify callers"));
        assert!(!dir.join("SKILL.md.bak").exists());
    }
}
