//! `graphify claude install|uninstall` (#354, D-251): the cases of upstream
//! `test_settings_merge.py`, `test_install_hook_identity.py` and `test_install_roundtrip.py` that
//! apply. Every run has `HOME`, `CLAUDE_CONFIG_DIR` and the cwd inside a TempDir.

mod common;

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use common::{Run, TempDir, graphify, write};

const OURS: &str = r#"{"matcher":"Bash|Grep","hooks":[{"type":"command","command":"graphify hook-guard search","timeout":10}]}"#;

/// A fixture: `home`, `home/.claude` (the config dir) and `proj`.
struct Fx(TempDir);

impl Fx {
    fn new() -> Fx {
        let t = TempDir::new();
        std::fs::create_dir_all(t.join("home/.claude")).expect("home");
        std::fs::create_dir_all(t.join("proj")).expect("proj");
        Fx(t)
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn settings(&self) -> PathBuf {
        self.p("proj/.claude/settings.json")
    }

    fn run_at(&self, cwd: &str, config: &str, args: &[&str]) -> Run {
        let out = graphify(args)
            .current_dir(self.p(cwd))
            .env("HOME", self.p("home"))
            .env("CLAUDE_CONFIG_DIR", self.p(config))
            .env_remove("GRAPHIFY_OUT")
            .output()
            .expect("run graphify");
        Run {
            code: out.status.code(),
            stdout: String::from_utf8(out.stdout).expect("stdout is UTF-8"),
            stderr: String::from_utf8(out.stderr).expect("stderr is UTF-8"),
        }
    }

    fn claude(&self, sub: &str) -> Run {
        let r = self.run_at("proj", "home/.claude", &["claude", sub]);
        assert_eq!(r.code, Some(0), "claude {sub}: {:?}", r.stderr);
        r
    }
}

/// The number of entries of a directory; their order does not matter.
#[allow(clippy::disallowed_methods)]
fn entries(dir: &Path) -> usize {
    std::fs::read_dir(dir).expect("dir").count()
}

fn get(p: &Path) -> Option<Vec<u8>> {
    std::fs::read(p).ok()
}

fn text(p: &Path) -> String {
    common::read(p)
}

fn valid_json(p: &Path) -> bool {
    let b = std::fs::read(p).expect("read settings");
    gostd::json::valid(b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&b))
}

#[test]
fn install_then_uninstall_returns_every_byte() {
    let settings: &[Option<&str>] = &[
        None,
        Some("{}"),
        Some("{}\n"),
        Some("{\n}\n"),
        Some("{\"hooks\":{}}"),
        Some("{\"hooks\": {\n  }}\n"),
        Some("{\"hooks\":{\"PreToolUse\":[]}}\n"),
        Some("{\n  \"hooks\": {\n    \"PreToolUse\": [\n    ]\n  }\n}\n"),
        Some("{\n    \"theme\": \"dark\",\n    \"model\": \"x\"\n}\n"),
        Some("{\r\n  \"theme\": \"dark\",\r\n  \"hooks\": {\r\n    \"Stop\": []\r\n  }\r\n}\r\n"),
        Some("\u{feff}{\n\t\"name\": \"café \\u00e9 — 日本\"\n}\n"),
        Some("{\"big\": 12345678901234567890, \"z\": 1, \"a\": 2}"),
        // A user hook in a group with our matcher.
        Some(
            "{\n  \"hooks\": {\n    \"PreToolUse\": [\n      {\n        \"matcher\": \"Bash|Grep\",\n        \"hooks\": [\n          {\"type\": \"command\", \"command\": \"echo mine\"}\n        ]\n      }\n    ]\n  }\n}\n",
        ),
        // A user hook naming graphify-out/ (upstream deletes it).
        Some(
            r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"[ -f graphify-out/graph.json ] && echo my-own-hook"}]}]}}"#,
        ),
    ];
    let md: &[Option<&str>] = &[
        None,
        Some("# Mine\n\n- a rule\n"),
        Some("# Mine\n\n\n"),
        Some("no newline at the end"),
        Some("\u{feff}# café\r\n\r\ntext\r\n"),
        Some("\u{feff}# x"),
    ];
    for (i, s) in settings.iter().enumerate() {
        let m = md[i % md.len()];
        let f = Fx::new();
        if let Some(s) = s {
            write(&f.settings(), s);
        }
        if let Some(m) = m {
            write(&f.p("proj/CLAUDE.md"), m);
        }
        f.claude("install");
        let installed = text(&f.settings());
        assert!(valid_json(&f.settings()), "case {i}: {installed}");
        assert_eq!(installed.matches("graphify hook-guard search").count(), 1);
        let claude = text(&f.p("proj/CLAUDE.md"));
        assert!(claude.contains("## graphify"), "case {i}: {claude:?}");

        f.claude("install");
        assert_eq!(text(&f.settings()), installed, "case {i}: second install");
        assert_eq!(text(&f.p("proj/CLAUDE.md")), claude, "case {i}");

        f.claude("uninstall");
        assert_eq!(
            get(&f.settings()),
            s.map(|s| s.as_bytes().to_vec()),
            "case {i}: settings.json; installed was {installed:?}"
        );
        assert_eq!(
            get(&f.p("proj/CLAUDE.md")),
            m.map(|m| m.as_bytes().to_vec()),
            "case {i}: CLAUDE.md"
        );
        if s.is_none() {
            assert!(!f.p("proj/.claude").exists(), "case {i}");
        }
    }
    for m in md {
        let f = Fx::new();
        if let Some(m) = m {
            write(&f.p("proj/CLAUDE.md"), m);
        }
        f.claude("install");
        f.claude("uninstall");
        assert_eq!(
            get(&f.p("proj/CLAUDE.md")),
            m.map(|m| m.as_bytes().to_vec()),
            "{m:?}"
        );
    }
}

#[test]
fn install_splices_and_keeps_every_other_byte() {
    let f = Fx::new();
    let before = "{\n    \"z\": 12345678901234567890,\n    \"hooks\": {\n        \"PreToolUse\": [\n            {\"matcher\": \"Edit\", \"hooks\": []}\n        ]\n    }\n}\n";
    write(&f.settings(), before);
    f.claude("install");
    let at = before.find("\n            {").expect("group");
    let want = format!("{}\n            {OURS},{}", &before[..at], &before[at..]);
    assert_eq!(text(&f.settings()), want);
}

#[test]
fn symlinked_files_stay_links_and_modes_stay() {
    let f = Fx::new();
    write(&f.p("proj/dot/settings.json"), "{\n  \"a\": 1\n}\n");
    write(&f.p("proj/dot/CLAUDE.md"), "");
    std::fs::set_permissions(
        f.p("proj/dot/settings.json"),
        PermissionsExt::from_mode(0o600),
    )
    .expect("chmod");
    std::fs::create_dir_all(f.p("proj/.claude")).expect("dir");
    symlink(f.p("proj/dot/settings.json"), f.settings()).expect("link");
    symlink(f.p("proj/dot/CLAUDE.md"), f.p("proj/CLAUDE.md")).expect("link");
    for sub in ["install", "uninstall"] {
        f.claude(sub);
        for p in [f.settings(), f.p("proj/CLAUDE.md")] {
            let m = std::fs::symlink_metadata(&p).expect("meta");
            assert!(m.file_type().is_symlink(), "{sub}: {}", p.display());
        }
        let mode = std::fs::metadata(f.p("proj/dot/settings.json"))
            .expect("meta")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(text(&f.p("proj/dot/settings.json")), "{\n  \"a\": 1\n}\n");
    assert_eq!(text(&f.p("proj/dot/CLAUDE.md")), "");
}

#[test]
fn a_linked_instructions_file_is_emptied_not_left_dangling() {
    let f = Fx::new();
    write(&f.p("proj/AGENTS.md"), "");
    symlink(f.p("proj/AGENTS.md"), f.p("proj/CLAUDE.md")).expect("link");
    f.claude("install");
    f.claude("uninstall");
    assert_eq!(text(&f.p("proj/CLAUDE.md")), "");
}

#[test]
fn uninstall_removes_only_our_entries() {
    let f = Fx::new();
    let keep = [
        r#"{"type":"command","command":"[ -f graphify-out/graph.json ] && graphify hook-guard search"}"#,
        r#"{"type":"command","command":"~/.claude/hooks/graphify-nudge.sh"}"#,
        r#"{"type":"command","command":"my-graphify hook-guard search"}"#,
        r#"{"type":"command","command":"graphify update ."}"#,
        r#"{"type":"prompt","command":"graphify hook-guard search"}"#,
        r#""a plain string""#,
        r#"{"type":"command","command":"graphify hook-guard search && ./my-audit.sh"}"#,
        r#"{"type":"command","command":"graphify hook-guard search; ./my-audit.sh"}"#,
        r#"{"type":"command","command":"graphify hook-guard search | tee -a my.log"}"#,
        r#"{"type":"command","command":"graphify hook-guard search>log"}"#,
        r#"{"type":"command","command":"graphify hook-guard search\n./my-audit.sh"}"#,
        r#"{"type":"command","command":"graphify hook-guard search --strict extra"}"#,
        r#"{"type":"command","command":"x;/graphify hook-guard search"}"#,
        r#"{"type":"command","command":"A=/graphify hook-guard search"}"#,
        r#"{"type":"command","command":"\"$(x)/graphify\" hook-guard search"}"#,
        r#"{"type":"command","command":"\"graphify\"hook-guard search"}"#,
        r#"{"type":"command","command":"graphify hook-guard read"}"#,
    ];
    write(
        &f.settings(),
        &format!(
            r#"{{"hooks":{{"PreToolUse":["x",{{"matcher":"Read","hooks":[{{"type":"command","command":"\"/a b/graphify\" hook-guard search --strict"}},{},{{"type":"command","command":"/usr/bin/graphify hook-guard search"}}]}},{OURS}],"SessionStart":[{{"matcher":"compact","hooks":[{{"type":"command","command":"graphify hook-guard search"}}]}}]}}}}"#,
            keep.join(",")
        ),
    );
    f.claude("uninstall");
    let after = text(&f.settings());
    assert_eq!(
        after,
        format!(
            r#"{{"hooks":{{"PreToolUse":["x",{{"matcher":"Read","hooks":[{}]}}]}}}}"#,
            keep.join(",")
        )
    );
}

#[test]
fn uninstall_keeps_what_the_user_added_later() {
    let f = Fx::new();
    write(&f.p("proj/CLAUDE.md"), "# Mine\n");
    f.claude("install");
    let ours = r#"{"type":"command","command":"graphify hook-guard search","timeout":10}"#;
    let s = text(&f.settings()).replace(ours, &format!("{ours},{{\"command\":\"mine\"}}"));
    std::fs::write(f.settings(), s).expect("edit");
    let md = text(&f.p("proj/CLAUDE.md")) + "my later note\n";
    std::fs::write(f.p("proj/CLAUDE.md"), md).expect("edit");
    f.claude("uninstall");
    let s = text(&f.settings());
    assert!(s.contains("\"mine\"") && !s.contains("hook-guard"), "{s}");
    assert_eq!(text(&f.p("proj/CLAUDE.md")), "# Mine\nmy later note\n");
}

#[test]
fn a_graphify_section_it_did_not_write_is_left_alone() {
    let f = Fx::new();
    let md = "## graphify\n\nmy own words\n";
    write(&f.p("proj/CLAUDE.md"), md);
    for sub in ["install", "uninstall"] {
        let r = f.claude(sub);
        assert!(r.stdout.contains("left as is"), "{}", r.stdout);
        assert_eq!(text(&f.p("proj/CLAUDE.md")), md);
    }
}

#[test]
fn instructions_file_follows_claude_code() {
    // AGENTS.md when no CLAUDE.md-style file blocks it.
    let f = Fx::new();
    write(&f.p("proj/AGENTS.md"), "# agents\n");
    write(&f.p("home/.claude/CLAUDE.md"), "user memory\n");
    f.claude("install");
    let md = text(&f.p("proj/AGENTS.md"));
    assert!(md.contains("`graphify ask \"<question>\"`"), "{md}");
    assert!(!md.contains("query \"<question>\"") && !md.contains("wiki"));
    assert!(!f.p("proj/CLAUDE.md").exists());
    f.claude("uninstall");
    assert_eq!(text(&f.p("proj/AGENTS.md")), "# agents\n");

    for blocker in [
        "CLAUDE.md",
        "proj/CLAUDE.local.md",
        "proj/.claude/CLAUDE.md",
    ] {
        let f = Fx::new();
        write(&f.p("proj/AGENTS.md"), "# agents\n");
        write(&f.p(blocker), "x\n");
        f.claude("install");
        assert_eq!(text(&f.p("proj/AGENTS.md")), "# agents\n", "{blocker}");
        let target = match blocker {
            "proj/.claude/CLAUDE.md" => blocker,
            _ => "proj/CLAUDE.md",
        };
        assert!(text(&f.p(target)).contains("## graphify"), "{blocker}");
    }
}

#[test]
fn a_refusal_changes_nothing() {
    let bad = [
        "",
        "{ not json",
        "{\n  // jsonc\n  \"a\": 1\n}\n",
        "{\"a\": 1,}",
        "[]",
        "\"x\"",
        "{\"hooks\": \"oops\"}",
        "{\"hooks\": []}",
        "{\"hooks\": {\"PreToolUse\": {}}}",
        "{\"hooks\": {\"Stop\": 1}}",
        "{\"hooks\": {}, \"h\\u006foks\": {}}",
        "{\"hooks\": {\"PreToolUse\": [], \"PreToolUse\": []}}",
        "{\"hooks\": {\"PreToolUse\": [{\"hooks\": [], \"hooks\": [{\"type\": \"command\", \"command\": \"graphify hook-guard search\"}]}]}}",
    ];
    for s in bad {
        for sub in ["install", "uninstall"] {
            let f = Fx::new();
            write(&f.settings(), s);
            let md = "# Mine\n\n## graphify\n";
            write(&f.p("proj/AGENTS.md"), md);
            let r = f.run_at("proj", "home/.claude", &["claude", sub]);
            assert_eq!(r.code, Some(1), "{sub} {s:?}: {}", r.stdout);
            assert!(r.stderr.contains("settings.json"), "{}", r.stderr);
            assert_eq!(text(&f.settings()), s);
            assert_eq!(text(&f.p("proj/AGENTS.md")), md);
            assert!(!f.p("proj/CLAUDE.md").exists());
            let n = entries(&f.p("proj/.claude"));
            assert_eq!(n, 1, "{sub} {s:?}");
        }
    }
}

#[test]
fn the_user_global_config_is_never_touched() {
    let global = "{\"a\":1}\n";
    let refused = |f: &Fx, cwd: &str, config: &str| {
        for sub in ["install", "uninstall"] {
            let r = f.run_at(cwd, config, &["claude", sub]);
            assert_eq!(r.code, Some(1), "{cwd} {config} {sub}: {}", r.stdout);
            assert!(r.stderr.contains("user-global"), "{}", r.stderr);
        }
    };

    // Run from $HOME, with CLAUDE_CONFIG_DIR elsewhere.
    let f = Fx::new();
    write(&f.p("home/.claude/settings.json"), global);
    refused(&f, "home", "cfg");
    assert_eq!(text(&f.p("home/.claude/settings.json")), global);
    assert!(!f.p("home/CLAUDE.md").exists());
    // From inside the config directory.
    refused(&f, "home/.claude", "cfg");
    assert!(!f.p("home/.claude/CLAUDE.md").exists());
    assert!(!f.p("home/.claude/.claude").exists());

    // $CLAUDE_CONFIG_DIR is <cwd>/.claude, not yet made.
    let f = Fx::new();
    refused(&f, "proj", "proj/.claude");
    assert!(!f.p("proj/.claude").exists() && !f.p("proj/CLAUDE.md").exists());

    // <cwd>/.claude links to the config directory.
    let f = Fx::new();
    write(&f.p("cfg/settings.json"), global);
    symlink(f.p("cfg"), f.p("proj/.claude")).expect("link");
    refused(&f, "proj", "cfg");
    assert_eq!(text(&f.p("cfg/settings.json")), global);

    // A project file links to a global one.
    for (link, target) in [
        ("proj/.claude/settings.json", "home/.claude/settings.json"),
        ("proj/CLAUDE.md", "home/.claude/CLAUDE.md"),
    ] {
        let f = Fx::new();
        write(&f.p(target), global);
        std::fs::create_dir_all(f.p("proj/.claude")).expect("dir");
        symlink(f.p(target), f.p(link)).expect("link");
        refused(&f, "proj", "cfg");
        assert_eq!(text(&f.p(target)), global, "{link}");
    }

    // A dangling link is refused: its target is unknown.
    let f = Fx::new();
    std::fs::create_dir_all(f.p("proj/.claude")).expect("dir");
    symlink(f.p("nowhere"), f.settings()).expect("link");
    let r = f.run_at("proj", "home/.claude", &["claude", "install"]);
    assert_eq!(r.code, Some(1), "{}", r.stdout);
    assert!(!f.p("nowhere").exists() && !f.p("proj/CLAUDE.md").exists());
}

#[test]
fn the_backup_is_written_once() {
    let f = Fx::new();
    let bak = f.p("proj/.claude/settings.json.graphify-bak");
    f.claude("install");
    assert!(!bak.exists(), "no backup of a file that did not exist");
    let f = Fx::new();
    let bak2 = f.p("proj/.claude/settings.json.graphify-bak");
    write(&f.settings(), "{\"a\":1}");
    f.claude("install");
    assert_eq!(text(&bak2), "{\"a\":1}");
    f.claude("uninstall");
    write(&f.settings(), "{\"a\":2}");
    f.claude("install");
    f.claude("uninstall");
    assert_eq!(text(&bak2), "{\"a\":1}");
}

#[test]
fn usage_errors_write_nothing() {
    let f = Fx::new();
    for args in [
        &["claude"][..],
        &["claude", "x"],
        &["claude", "install", "--project"],
    ] {
        let r = f.run_at("proj", "home/.claude", args);
        assert_eq!(r.code, Some(1), "{args:?}");
        assert!(r.stderr.contains("usage: graphify claude"), "{}", r.stderr);
    }
    assert_eq!(entries(&f.p("proj")), 0);
}

#[test]
fn install_skill_honours_claude_config_dir() {
    let f = Fx::new();
    let r = f.run_at("proj", "cfg", &["install"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(f.p("cfg/skills/graphify/SKILL.md").is_file());
    assert!(!f.p("home/.claude/skills").exists());
    let r = f.run_at("proj", "cfg", &["install", "--uninstall"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(!f.p("cfg/skills/graphify").exists());
}

/// Seeded xorshift: the same files on every run.
#[test]
fn any_line_endings_round_trip() {
    const PARTS: [&str; 9] = ["a", "é", " ", "# h", "\r", "\n", "\r\n", "\n\n", "\u{feff}"];
    let mut seed = 0x354_u64;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut cases: Vec<String> = [
        "",
        "a\r\nb\n",
        "a\r\nb\n\n",
        "a\nb\r",
        "\n",
        "\r",
        "\u{feff}",
    ]
    .map(String::from)
    .to_vec();
    for _ in 0..300 {
        cases.push((0..next(9)).map(|_| PARTS[next(9) as usize]).collect());
    }
    let f = Fx::new();
    for (i, m) in cases.iter().enumerate() {
        let md = f.p(["proj/CLAUDE.md", "proj/AGENTS.md"][i % 2]);
        std::fs::write(&md, m).expect("write");
        f.claude("install");
        assert!(text(&md).contains("## graphify"), "case {i}: {m:?}");
        f.claude("uninstall");
        assert_eq!(get(&md), Some(m.as_bytes().to_vec()), "case {i}: {m:?}");
        std::fs::remove_file(&md).expect("remove");
    }
}

/// Exit 1, `real` named, and every file as it was.
fn refused_naming(f: &Fx, cwd: &str, sub: &str, real: &str, files: &[&str]) {
    let before: Vec<_> = files.iter().map(|p| get(&f.p(p))).collect();
    let r = f.run_at(cwd, "home/.claude", &["claude", sub]);
    assert_eq!(r.code, Some(1), "{sub} {real}: {}", r.stdout);
    let real = std::fs::canonicalize(f.p(real)).expect("real");
    assert!(
        r.stderr.contains(real.to_str().expect("UTF-8")),
        "{sub}: {} lacks {}",
        r.stderr,
        real.display()
    );
    let after: Vec<_> = files.iter().map(|p| get(&f.p(p))).collect();
    assert_eq!(before, after, "{sub}");
}

#[test]
fn a_link_out_of_the_project_is_refused() {
    for (link, to, target) in [
        ("proj/CLAUDE.md", "home/.zshrc", "home/.zshrc"),
        ("proj/AGENTS.md", "other.md", "other.md"),
        ("proj/.claude/settings.json", "other.json", "other.json"),
        ("proj/.claude", "other", "other"),
        // Anywhere under the config directory.
        (
            "proj/CLAUDE.md",
            "home/.claude/rules/x.md",
            "home/.claude/rules/x.md",
        ),
        (
            "proj/.claude/settings.json",
            "home/.claude/a/s.json",
            "home/.claude/a/s.json",
        ),
        ("proj/.claude", "home/.claude/sub", "home/.claude/sub"),
    ] {
        for sub in ["install", "uninstall"] {
            // Uninstall never asks for a settings.json.
            let f = Fx::new();
            if link == "proj/.claude" {
                std::fs::create_dir_all(f.p(to)).expect("dir");
            } else {
                write(&f.p(to), "{}\n");
                std::fs::create_dir_all(f.p(link).parent().expect("parent")).expect("dir");
            }
            symlink(f.p(to), f.p(link)).expect("link");
            refused_naming(&f, "proj", sub, target, &[to]);
            assert!(!f.p("proj/.claude/settings.json.graphify-bak").exists());
            if link == "proj/.claude" {
                assert_eq!(entries(&f.p(to)), 0);
            }
        }
    }

    // A relative link out, as a repository would commit it.
    let f = Fx::new();
    write(&f.p("home/.zshrc"), "export A=1\n");
    symlink("../home/.zshrc", f.p("proj/CLAUDE.md")).expect("link");
    refused_naming(&f, "proj", "install", "home/.zshrc", &["home/.zshrc"]);
    assert!(!f.p("proj/.claude").exists());

    // The global CLAUDE.md is a link to a dotfiles AGENTS.md, and the run is there.
    let f = Fx::new();
    write(&f.p("home/dotfiles/AGENTS.md"), "global\n");
    symlink(
        f.p("home/dotfiles/AGENTS.md"),
        f.p("home/.claude/CLAUDE.md"),
    )
    .expect("link");
    for sub in ["install", "uninstall"] {
        refused_naming(
            &f,
            "home/dotfiles",
            sub,
            "home/dotfiles/AGENTS.md",
            &["home/dotfiles/AGENTS.md"],
        );
    }
}

#[test]
fn a_relative_config_dir_is_resolved_against_the_cwd() {
    for config in [".claude", "x/../.claude", "./.claude/"] {
        let f = Fx::new();
        let out = graphify(&["claude", "install"])
            .current_dir(f.p("proj"))
            .env("HOME", f.p("home"))
            .env("CLAUDE_CONFIG_DIR", config)
            .output()
            .expect("run graphify");
        assert_eq!(out.status.code(), Some(1), "{config}");
        assert_eq!(entries(&f.p("proj")), 0, "{config}");
    }
}

#[test]
fn an_unwritable_target_leaves_both_alone() {
    let mode = |p: &Path, m: u32| {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).expect("chmod")
    };
    // root (CI runs in docker) writes a read-only file, so the case cannot happen.
    let probe = Fx::new();
    write(&probe.p("ro"), "");
    mode(&probe.p("ro"), 0o444);
    if std::fs::OpenOptions::new()
        .write(true)
        .open(probe.p("ro"))
        .is_ok()
    {
        return;
    }
    // (what is made read-only, its mode, the mode to restore)
    for (path, ro, rw) in [
        ("proj", 0o555, 0o755),
        ("proj/.claude", 0o555, 0o755),
        ("proj/CLAUDE.md", 0o444, 0o644),
        ("proj/.claude/settings.json", 0o444, 0o644),
    ] {
        let f = Fx::new();
        write(&f.settings(), "{}");
        write(&f.p("proj/CLAUDE.md"), "# Mine\n");
        mode(&f.p(path), ro);
        let r = f.run_at("proj", "home/.claude", &["claude", "install"]);
        mode(&f.p(path), rw);
        assert_eq!(r.code, Some(1), "{path}: {}", r.stdout);
        assert_eq!(text(&f.settings()), "{}", "{path}");
        assert_eq!(text(&f.p("proj/CLAUDE.md")), "# Mine\n", "{path}");
        assert_eq!(entries(&f.p("proj/.claude")), 1, "{path}");
        assert_eq!(entries(&f.p("proj")), 2, "{path}");
    }
}

// D-1111: a released section in a file that install would not pick now is upgraded too.
#[test]
fn install_upgrades_a_released_section_in_another_file() {
    let d = TempDir::new();
    let home = TempDir::new();
    d.write("CLAUDE.md", "@AGENTS.md\n");
    d.write(
        "AGENTS.md",
        include_str!("../src/skills/released/section.md"),
    );
    let env = [("HOME", home.path().to_str().unwrap())];
    let r = common::run_in(d.path(), &["claude", "install"], &env);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    for name in ["CLAUDE.md", "AGENTS.md"] {
        assert!(text(&d.join(name)).contains("graphify callers"), "{name}");
    }
}
