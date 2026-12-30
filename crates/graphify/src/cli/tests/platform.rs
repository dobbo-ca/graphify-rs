//! #445: `<platform> install|uninstall`. The project and `$HOME` are TempDirs.

use super::platform_in;
use crate::cli::maintenance::maint_util::{args, must, names};
use crate::testutil::TempDir;
use std::fs;
use std::path::{Path, PathBuf};

const NAMES: [&str; 21] = [
    "aider",
    "codex",
    "opencode",
    "claw",
    "droid",
    "trae",
    "trae-cn",
    "hermes",
    "kilo",
    "amp",
    "agents",
    "skills",
    "copilot",
    "devin",
    "pi",
    "vscode",
    "codebuddy",
    "gemini",
    "antigravity",
    "cursor",
    "kiro",
];

fn run(project: &TempDir, home: &TempDir, name: &str, verb: &str) -> Result<(), crate::cli::Error> {
    platform_in(
        project.path(),
        Some(home.path().as_os_str()),
        None,
        name.as_bytes(),
        &args(&[verb]),
        &mut Vec::<u8>::new(),
    )
}

/// Every file below `dir` with its bytes, sorted.
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    for path in names(dir).unwrap().iter().map(|n| dir.join(n)) {
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            found.push((path.clone(), fs::read(path).unwrap()));
        }
    }
    found
}

#[test]
fn test_platform_install_twice_then_uninstall_leaves_the_user_files() {
    for name in NAMES {
        let (project, home) = (TempDir::new(), TempDir::new());
        for (path, text) in [
            ("AGENTS.md", "# mine\n"),
            ("GEMINI.md", "no final newline"),
            (".gemini/settings.json", "{\"theme\": \"x\"}\n"),
            (".codebuddy/settings.json", "{\n  \"hooks\": {}\n}\n"),
            (".kilo/kilo.json", "{\"plugin\": [\"mine\"]}\n"),
        ] {
            let at = project.join(path);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            fs::write(at, text).unwrap();
        }
        let before = files(project.path());
        must("install", run(&project, &home, name, "install"));
        let once = (files(project.path()), files(home.path()));
        assert!(
            once.0 != before || !once.1.is_empty(),
            "{name}: nothing installed"
        );
        must("again", run(&project, &home, name, "install"));
        let twice = (files(project.path()), files(home.path()));
        assert_eq!(twice, once, "{name}: not idempotent");
        must("uninstall", run(&project, &home, name, "uninstall"));
        let mut after = files(project.path());
        after.retain(|(p, _)| !p.to_string_lossy().ends_with(".graphify-bak"));
        assert_eq!(after, before, "{name}: uninstall");
        assert_eq!(files(home.path()), [], "{name}: left in $HOME");
    }
}

#[test]
fn test_platform_keeps_what_it_did_not_write() {
    let (project, home) = (TempDir::new(), TempDir::new());
    let put = |path: &str, text: &str| {
        let at = project.join(path);
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        fs::write(&at, text).unwrap();
        at
    };
    let rule = put(".cursor/rules/graphify.mdc", "mine");
    for verb in ["install", "uninstall"] {
        must(verb, run(&project, &home, "cursor", verb));
        assert_eq!(fs::read_to_string(&rule).unwrap(), "mine");
    }
    // a hooks file that cannot be read safely stops the whole install
    put(".gemini/settings.json", "// jsonc\n{}");
    assert!(run(&project, &home, "gemini", "install").is_err());
    assert!(!project.join("GEMINI.md").exists());
    assert_eq!(files(home.path()), []);
    // upstream's Codex hook goes, the user's stays
    let entry = |c: &str| format!(r#"{{"hooks":[{{"type":"command","command":"{c}"}}]}}"#);
    let (mine, theirs) = (entry("mine"), entry("/usr/bin/graphify hook-check"));
    let hooks = put(
        ".codex/hooks.json",
        &format!(r#"{{"hooks":{{"PreToolUse":[{mine},{theirs}]}}}}"#),
    );
    must("codex", run(&project, &home, "codex", "uninstall"));
    let left = fs::read_to_string(&hooks).unwrap();
    assert!(
        left.contains("mine") && !left.contains("hook-check"),
        "{left}"
    );
}

/// Upstream's leftovers go: the Codex hook on install, the OpenCode entry either way, and every
/// Kilo registration wherever it is.
#[test]
fn test_platform_removes_stale_entries() {
    let (project, home) = (TempDir::new(), TempDir::new());
    let put = |path: &str, text: &str| {
        let at = project.join(path);
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        fs::write(&at, text).unwrap();
        at
    };
    let hooks = put(
        ".codex/hooks.json",
        r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"graphify hook-check"}]}]}}"#,
    );
    must("codex", run(&project, &home, "codex", "install"));
    assert!(!fs::read_to_string(&hooks).unwrap().contains("hook-check"));

    let config = put(
        ".opencode/opencode.json",
        r#"{"plugins":["mine",".opencode/plugins/graphify.js"]}"#,
    );
    must("opencode", run(&project, &home, "opencode", "install"));
    assert_eq!(
        fs::read_to_string(&config).unwrap(),
        r#"{"plugins":["mine"]}"#
    );

    let jsonc = put(".kilo/kilo.jsonc", "{\"plugin\": []}\n");
    must("kilo", run(&project, &home, "kilo", "install"));
    let text = fs::read_to_string(&jsonc).unwrap();
    let uri = &text[text.find("file://").unwrap()..text.find(".js\"").unwrap() + 3];
    let json = put(
        ".kilo/kilo.json",
        &format!(r#"{{"plugin":["{uri}","mine","{uri}"]}}"#),
    );
    must("kilo", run(&project, &home, "kilo", "uninstall"));
    for f in [json, jsonc] {
        let left = fs::read_to_string(f).unwrap();
        assert!(!left.contains("graphify.js"), "{left}");
    }
}

/// A linked `~/.config` that leads out of `$HOME` does not stop the Kilo command.
#[test]
fn test_platform_kilo_follows_a_linked_config_dir() {
    let (project, home, elsewhere) = (TempDir::new(), TempDir::new(), TempDir::new());
    std::os::unix::fs::symlink(elsewhere.path(), home.join(".config")).unwrap();
    must("install", run(&project, &home, "kilo", "install"));
    assert!(elsewhere.join("kilo/command/graphify.md").exists());
}

/// Another member of `hooks` need not be an array (D-499).
#[test]
fn test_platform_gemini_accepts_a_non_array_hooks_member() {
    let (project, home) = (TempDir::new(), TempDir::new());
    let text = "{\"hooks\": {\"enabled\": true}}\n";
    fs::create_dir_all(project.join(".gemini")).unwrap();
    let settings = project.join(".gemini/settings.json");
    fs::write(&settings, text).unwrap();
    must("install", run(&project, &home, "gemini", "install"));
    assert!(
        fs::read_to_string(&settings)
            .unwrap()
            .contains("hook-guard")
    );
    must("uninstall", run(&project, &home, "gemini", "uninstall"));
    assert_eq!(fs::read_to_string(&settings).unwrap(), text);
}

/// Kilo gets no entry for a plugin file that is not ours, and another path's entry is named.
#[test]
fn test_platform_kilo_entries() {
    let (project, home) = (TempDir::new(), TempDir::new());
    let plugin = project.join(".kilo/plugins/graphify.js");
    let config = project.join(".kilo/kilo.json");
    fs::create_dir_all(project.join(".kilo/plugins")).unwrap();
    fs::write(&plugin, "theirs").unwrap();
    must("install", run(&project, &home, "kilo", "install"));
    assert!(!config.exists());

    fs::remove_file(&plugin).unwrap();
    let old = "file:///gone/.kilo/plugins/graphify.js";
    fs::write(&config, format!(r#"{{"plugin":["{old}"]}}"#)).unwrap();
    for verb in ["install", "uninstall"] {
        let mut out = Vec::new();
        must(
            verb,
            platform_in(
                project.path(),
                Some(home.path().as_os_str()),
                None,
                b"kilo",
                &args(&[verb]),
                &mut out,
            ),
        );
        assert!(String::from_utf8(out).unwrap().contains(old), "{verb}");
        assert!(fs::read_to_string(&config).unwrap().contains(old));
    }
}

/// A config entry is printed escaped, a plugin it lists is not called unregistered, and a config
/// with comments is still reported on uninstall.
#[test]
fn test_platform_kilo_messages() {
    let (project, home) = (TempDir::new(), TempDir::new());
    fs::create_dir_all(project.join(".kilo/plugins")).unwrap();
    let kilo = |verb: &str| {
        let mut out = Vec::new();
        must(
            verb,
            platform_in(
                project.path(),
                Some(home.path().as_os_str()),
                None,
                b"kilo",
                &args(&[verb]),
                &mut out,
            ),
        );
        String::from_utf8(out).unwrap()
    };
    fs::write(project.join(".kilo/plugins/graphify.js"), "theirs").unwrap();
    let config = project.join(".kilo/kilo.json");
    assert!(!kilo("install").contains("already lists"));
    let hostile = r#"{"plugin":["file:///\u001b[2J\n/.kilo/plugins/graphify.js"]}"#;
    fs::write(&config, hostile).unwrap();
    for verb in ["install", "uninstall"] {
        let out = kilo(verb);
        assert!(!out.contains('\u{1b}'), "{out:?}");
        assert!(out.contains(r"\x1b[2J\n"), "{out:?}");
    }
    fs::write(&config, r#"{"plugin":["./plugins/graphify.js"]}"#).unwrap();
    let out = kilo("install");
    assert!(out.contains("already lists a plugins/graphify.js"), "{out}");

    fs::remove_file(&config).unwrap();
    let jsonc = "// c\n{\"plugin\":[\"file:///old/.kilo/plugins/graphify.js\"]}";
    fs::write(project.join(".kilo/kilo.jsonc"), jsonc).unwrap();
    assert!(kilo("uninstall").contains("remove any /.kilo/plugins/graphify.js entry"));
    assert_eq!(
        fs::read_to_string(project.join(".kilo/kilo.jsonc")).unwrap(),
        jsonc
    );

    // this project's own entry in a config the user has since commented
    fs::remove_file(project.join(".kilo/plugins/graphify.js")).unwrap();
    fs::remove_file(project.join(".kilo/kilo.jsonc")).unwrap();
    fs::write(project.join(".kilo/kilo.jsonc"), "{}").unwrap();
    kilo("install");
    let own = fs::read_to_string(project.join(".kilo/kilo.jsonc")).unwrap();
    let own = format!("// c\n{own}");
    fs::write(project.join(".kilo/kilo.jsonc"), &own).unwrap();
    assert!(kilo("install").contains("check that its plugin list holds"));
    assert!(kilo("uninstall").contains("remove from its plugin list by hand"));
    assert!(!project.join(".kilo/plugins/graphify.js").exists());
    assert_eq!(
        fs::read_to_string(project.join(".kilo/kilo.jsonc")).unwrap(),
        own
    );
}

/// The repository chooses the number of entries, and each removal parses the file again.
#[test]
fn test_platform_refuses_endless_entries() {
    let (project, home) = (TempDir::new(), TempDir::new());
    let file = project.join(".opencode/opencode.json");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let many = |n: usize| {
        let list = vec![r#"".opencode/plugins/graphify.js""#; n].join(",");
        format!(r#"{{"plugin":[{list}],"a":1}}"#)
    };
    fs::write(&file, many(101)).unwrap();
    must("install", run(&project, &home, "opencode", "install"));
    assert_eq!(fs::read_to_string(&file).unwrap(), many(101));
    fs::write(&file, many(100)).unwrap();
    must("install", run(&project, &home, "opencode", "install"));
    assert!(!fs::read_to_string(&file).unwrap().contains("graphify"));

    let entry = r#"{"type":"command","command":"graphify hook-check"}"#;
    let list = vec![entry; 101].join(",");
    let hooks = format!(r#"{{"hooks":{{"PreToolUse":[{{"hooks":[{list}]}}]}}}}"#);
    fs::create_dir_all(project.join(".codex")).unwrap();
    fs::write(project.join(".codex/hooks.json"), &hooks).unwrap();
    let err = run(&project, &home, "codex", "install").unwrap_err();
    assert!(err.to_string().contains("more than 100"), "{err}");
    assert_eq!(
        fs::read_to_string(project.join(".codex/hooks.json")).unwrap(),
        hooks
    );
}

// D-1111: what v0.6.0 wrote is still ours: install replaces it, uninstall removes it.
#[test]
fn test_platform_upgrades_and_removes_the_released_texts() {
    use crate::skills::{OLD_ANTIGRAVITY_RULES, OLD_CURSOR, OLD_KIRO, OLD_SECTIONS};
    for (name, path, old) in [
        (
            "antigravity",
            ".agents/rules/graphify.md",
            OLD_ANTIGRAVITY_RULES,
        ),
        ("cursor", ".cursor/rules/graphify.mdc", OLD_CURSOR),
        ("kiro", ".kiro/steering/graphify.md", OLD_KIRO),
        ("codex", "AGENTS.md", OLD_SECTIONS),
    ] {
        let (project, home) = (TempDir::new(), TempDir::new());
        let at = project.join(path);
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        fs::write(&at, old[0]).unwrap();
        must("uninstall", run(&project, &home, name, "uninstall"));
        assert!(!at.exists(), "{name}: the old text stays");
        fs::write(&at, old[0]).unwrap();
        must("install", run(&project, &home, name, "install"));
        let new = fs::read_to_string(&at).unwrap();
        assert!(new.contains("graphify callers"), "{name}: {new}");
        must("uninstall", run(&project, &home, name, "uninstall"));
        assert!(!at.exists(), "{name}: the new text stays");
    }
}

// An old section between the user's lines, whatever the line endings and the final newline, is
// upgraded in place, and uninstall gives the user's bytes back.
#[test]
fn test_platform_upgrades_an_old_section_in_place() {
    let old = crate::skills::OLD_SECTIONS[0];
    for (before, after) in [("# mine\n\n", "\n## more\n"), ("# mine\n\n", ""), ("", "")] {
        for nl in ["\n", "\r\n"] {
            let (project, home) = (TempDir::new(), TempDir::new());
            let at = project.join("AGENTS.md");
            let text = format!("{before}{old}{after}").replace('\n', nl);
            // without its final newline when nothing follows
            let text = match (before, after) {
                ("# mine\n\n", "") => text.strip_suffix(nl).unwrap().to_string(),
                _ => text,
            };
            fs::write(&at, &text).unwrap();
            must("install", run(&project, &home, "codex", "install"));
            let new = fs::read_to_string(&at).unwrap();
            assert!(new.contains("graphify callers"), "{new}");
            assert_eq!(new.matches("## graphify").count(), 1, "{new}");
            assert!(new.starts_with(&before.replace('\n', nl)), "{new}");
            assert!(new.ends_with(nl) == text.ends_with(nl), "{new:?}");
            fs::write(&at, &text).unwrap();
            must("uninstall", run(&project, &home, "codex", "uninstall"));
            let left = fs::read_to_string(&at).unwrap_or_default();
            let mine = match (before, after) {
                ("", "") => String::new(),
                (_, "") => "# mine".to_string(),
                _ => format!("# mine\n{after}"),
            };
            assert_eq!(left, mine.replace('\n', nl));
        }
    }
}
