//! `graphify <platform> install|uninstall` (#445; upstream 0.9.126 `install.py`): the user skill,
//! and the rules file, `## graphify` section, hook or plugin of one agent, the project ones in
//! the current directory. As `claude install` (`claude.rs`), everything is read and checked
//! before the first write, and only our own text is changed or removed (D-498, D-499).

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use super::claude::{
    File, Hook, SEARCH_HOOK, edit_plugins, edit_section, edit_settings, plugin_entries, resolve,
};
use super::{Error, Out, install, msg, path_error};
use crate::detect::go_lossy;

/// What a platform gets in the project (`Command` in `$HOME`).
enum Item {
    /// The `## graphify` section of an instructions file.
    Section(&'static str),
    /// A file that is wholly ours.
    Own(&'static str, &'static str, &'static [&'static str]),
    /// Kilo's global `/graphify` command, under `$HOME`.
    Command,
    /// A hook in a settings file.
    Settings(&'static str, &'static Hook),
    /// A hook only upstream writes: removed, never added.
    Stale(&'static str, &'static Hook),
    /// Kilo's plugin and its entry in `.kilo/kilo.json`.
    KiloPlugin,
    /// The `opencode.json` entry of older upstream releases: removed (upstream #3732).
    OpenCodeEntry,
}

use Item::{Command, KiloPlugin, OpenCodeEntry, Own, Section, Settings, Stale};

/// Where the skill goes.
enum Skill {
    None,
    /// `install --platform` of this name.
    User(&'static str),
    /// `.kiro/skills` under the current directory.
    Kiro,
}

const GEMINI_HOOK: Hook = Hook {
    events: &["BeforeTool"],
    entry: r#"{"matcher":"read_file|list_directory","hooks":[{"type":"command","command":"graphify hook-guard gemini"}]}"#,
    words: &["hook-guard", "gemini"],
    // Gemini CLI has `"enabled": true` there
    other_members: true,
};

/// Upstream's Codex hook does nothing (its guidance is AGENTS.md), and graphify-rs has no
/// `hook-check`: one that upstream installed is only taken out.
const CODEX_HOOK: Hook = Hook {
    events: &["PreToolUse"],
    entry: "",
    words: &["hook-check"],
    other_members: false,
};

const AGENTS: Item = Section("AGENTS.md");
const KILO_PLUGIN_PATH: &str = ".kilo/plugins/graphify.js";

fn spec(name: &[u8]) -> Option<(Skill, &'static [Item])> {
    Some(match name {
        b"aider" | b"claw" | b"droid" | b"trae" | b"trae-cn" | b"hermes" => {
            (Skill::None, &[AGENTS])
        }
        b"codex" => (
            Skill::None,
            &[AGENTS, Stale(".codex/hooks.json", &CODEX_HOOK)],
        ),
        b"opencode" => (
            Skill::None,
            &[
                AGENTS,
                Own(
                    ".opencode/plugins/graphify.js",
                    include_str!("../skills/platform/opencode-plugin.js"),
                    &[],
                ),
                OpenCodeEntry,
            ],
        ),
        b"kilo" => (Skill::User("kilo"), &[Command, AGENTS, KiloPlugin]),
        b"amp" => (Skill::User("amp"), &[AGENTS]),
        b"agents" | b"skills" => (Skill::User("agents"), &[AGENTS]),
        b"copilot" => (Skill::User("copilot"), &[]),
        b"devin" => (Skill::User("devin"), &[]),
        b"pi" => (Skill::User("pi"), &[]),
        b"vscode" => (
            Skill::User("copilot"),
            &[Section(".github/copilot-instructions.md")],
        ),
        b"codebuddy" => (
            Skill::User("codebuddy"),
            &[
                Section("CODEBUDDY.md"),
                Settings(".codebuddy/settings.json", &SEARCH_HOOK),
            ],
        ),
        b"gemini" => (
            Skill::User("gemini"),
            &[
                Section("GEMINI.md"),
                Settings(".gemini/settings.json", &GEMINI_HOOK),
            ],
        ),
        b"antigravity" => (
            Skill::User("antigravity"),
            &[
                Own(
                    ".agents/rules/graphify.md",
                    include_str!("../skills/platform/antigravity-rules.md"),
                    crate::skills::OLD_ANTIGRAVITY_RULES,
                ),
                Own(
                    ".agents/workflows/graphify.md",
                    include_str!("../skills/platform/antigravity-workflow.md"),
                    &[],
                ),
            ],
        ),
        b"cursor" => (
            Skill::None,
            &[Own(
                ".cursor/rules/graphify.mdc",
                include_str!("../skills/platform/cursor.mdc"),
                crate::skills::OLD_CURSOR,
            )],
        ),
        b"kiro" => (
            Skill::Kiro,
            &[Own(
                ".kiro/steering/graphify.md",
                include_str!("../skills/platform/kiro-steering.md"),
                crate::skills::OLD_KIRO,
            )],
        ),
        _ => return None,
    })
}

pub fn is_command(name: &[u8]) -> bool {
    spec(name).is_some()
}

pub fn cmd_platform(name: &[u8], args: &[OsString], stdout: Out<'_>) -> Result<(), Error> {
    let cwd = std::env::current_dir().map_err(msg)?;
    let var = |n| std::env::var_os(n).filter(|v| !v.is_empty());
    platform_in(
        &cwd,
        var("HOME").as_deref(),
        var("CLAUDE_CONFIG_DIR").as_deref(),
        name,
        args,
        stdout,
    )
}

/// The new content of a file that is wholly ours; one that differs from our text, and from each
/// released one in `old`, is the user's.
fn edit_own(
    f: &File,
    text: &str,
    old: &[&str],
    install: bool,
    stdout: Out<'_>,
) -> Result<Option<Option<Vec<u8>>>, Error> {
    Ok(match &f.data {
        None => install.then(|| Some(text.into())),
        Some(d) if d == text.as_bytes() => (!install).then_some(None),
        Some(d) if old.iter().any(|o| d == o.as_bytes()) => Some(install.then(|| text.into())),
        Some(_) => {
            w!(
                stdout,
                "{} is not the text this command writes; left as is\n",
                f.path.display()
            )?;
            None
        }
    })
}

fn holds(f: &File, text: &str) -> bool {
    f.data
        .as_deref()
        .is_some_and(|d| go_lossy(d).contains(text))
}

/// `file://` and the path, percent-encoded as Python `Path.as_uri`.
fn file_uri(p: &Path) -> String {
    let mut uri = String::from("file://");
    for &c in p.as_os_str().as_bytes() {
        if c.is_ascii_alphanumeric() || b"/_.-~".contains(&c) {
            uri.push(char::from(c));
        } else {
            uri.push_str(&format!("%{c:02X}"));
        }
    }
    uri
}

fn platform_in(
    cwd: &Path,
    home: Option<&OsStr>,
    config: Option<&OsStr>,
    name: &[u8],
    args: &[OsString],
    stdout: Out<'_>,
) -> Result<(), Error> {
    let shown = go_lossy(name);
    let usage = || msg(format!("usage: graphify {shown} <install|uninstall>"));
    let install = match args {
        [a] if a == "install" => true,
        [a] if a == "uninstall" => false,
        _ => return Err(usage()),
    };
    let (skill, items) = spec(name).ok_or_else(usage)?;
    let home = Path::new(home.ok_or_else(|| msg("$HOME is not defined"))?);
    let real = |p: &Path| resolve(p).map_err(|e| path_error("resolve", p, &e));
    // no file may lead into Claude Code's user-global configuration
    let mut configs = vec![real(&home.join(".claude"))?];
    if let Some(dir) = config {
        configs.push(real(&cwd.join(dir))?);
    }
    let project = real(cwd)?;
    let open = |p: &str| File::open(project.join(p), &project, &configs);

    // Each change, and whether to keep a backup of the old file.
    let mut changes: Vec<(File, Option<Vec<u8>>, bool)> = Vec::new();
    let mut add = |f: File, new: Option<Option<Vec<u8>>>, backup: bool| {
        if let Some(new) = new {
            changes.push((f, new, backup));
        }
    };
    for item in items {
        match *item {
            Section(p) => {
                let f = open(p)?;
                let new = edit_section(&f, install, stdout)?;
                add(f, new, false);
            }
            Own(p, text, old) => {
                let f = open(p)?;
                let new = edit_own(&f, text, old, install, stdout)?;
                add(f, new, false);
            }
            Command => {
                // linked parents are followed, as for the skill (D-496); a linked file is not
                let dir = real(&home.join(".config/kilo/command"))?;
                let f = File::open(dir.join("graphify.md"), &dir, &configs)?;
                let text = include_str!("../skills/platform/kilo-command.md");
                let new = edit_own(&f, text, &[], install, stdout)?;
                add(f, new, false);
            }
            Settings(p, hook) => {
                let f = open(p)?;
                let new = edit_settings(&f, hook, install)?;
                add(f, new, true);
            }
            Stale(p, hook) => {
                // on install too: the hook runs a command graphify-rs does not have
                let f = open(p)?;
                let new = edit_settings(&f, hook, false)?;
                add(f, new, true);
            }
            KiloPlugin => {
                // an existing kilo.jsonc is edited in place; one with comments is refused
                let (json, jsonc) = (".kilo/kilo.json", ".kilo/kilo.jsonc");
                let only_jsonc = !project.join(json).exists() && project.join(jsonc).exists();
                let target = if only_jsonc { jsonc } else { json };
                let uri = file_uri(&project.join(KILO_PLUGIN_PATH));
                let plugin = open(KILO_PLUGIN_PATH)?;
                let text = include_str!("../skills/platform/kilo-plugin.js");
                // never register a plugin this command did not write (D-499)
                let foreign = plugin.data.as_deref().is_some_and(|d| d != text.as_bytes());
                // uninstall takes the entry out of whichever config has it
                let names = if install {
                    &[target][..]
                } else {
                    &[json, jsonc]
                };
                for name in names {
                    let settings = open(name)?;
                    let tail = format!("/{KILO_PLUGIN_PATH}");
                    let entries = plugin_entries(&settings);
                    // a moved project's entry may be another project's: name it, keep it.
                    // Quoted: the repository chose these bytes
                    for old in entries
                        .iter()
                        .flatten()
                        .filter(|s| **s != uri && s.starts_with("file://") && s.ends_with(&tail))
                    {
                        w!(
                            stdout,
                            "{} lists {}, not this project's path; remove it by hand if the project moved\n",
                            settings.path.display(),
                            gostd::strconv::quote(old.as_bytes())
                        )?;
                    }
                    if install && foreign {
                        let ours = "plugins/graphify.js";
                        // a config with comments has no entries to read: look at its text
                        let listed = match &entries {
                            Some(e) => e.iter().any(|s| s.ends_with(ours)),
                            None => holds(&settings, ours),
                        };
                        let already = if listed {
                            format!("; it already lists a {ours}")
                        } else {
                            String::new()
                        };
                        w!(
                            stdout,
                            "not adding {KILO_PLUGIN_PATH} to {}{already}\n",
                            settings.path.display()
                        )?;
                    } else if entries.is_none() && holds(&settings, &uri) {
                        // comments: registered already, or for the user to take out (D-499)
                        let what = if install {
                            "check that its plugin list holds"
                        } else {
                            "remove from its plugin list by hand"
                        };
                        w!(
                            stdout,
                            "{} is not plain JSON, left as is; {what} \"{uri}\"\n",
                            settings.path.display()
                        )?;
                    } else if install || holds(&settings, &uri) {
                        let new = edit_plugins(&settings, &uri, install)?;
                        add(settings, new, true);
                    } else if entries.is_none() && holds(&settings, &tail) {
                        // comments: the moved project's entry cannot be read out to name it
                        w!(
                            stdout,
                            "{} is not plain JSON, left as is; remove any {tail} entry from its plugin list by hand\n",
                            settings.path.display()
                        )?;
                    }
                }
                let new = edit_own(&plugin, text, &[], install, stdout)?;
                add(plugin, new, false);
            }
            OpenCodeEntry => {
                let f = open(".opencode/opencode.json")?;
                let entry = ".opencode/plugins/graphify.js";
                if holds(&f, &format!("\"{entry}\"")) {
                    // OpenCode takes comments here, the edit does not: say what to remove
                    match edit_plugins(&f, entry, false) {
                        Ok(new) => add(f, new, true),
                        Err(_) => w!(
                            stdout,
                            "{} is not plain JSON or lists it too often, left as is; remove \"{entry}\" from its plugin list by hand\n",
                            f.path.display()
                        )?,
                    }
                }
            }
        }
    }
    for (f, ..) in &changes {
        f.writable()?;
    }

    // The skill goes first: a refusal there leaves the project as it was.
    let skill = match skill {
        Skill::None => None,
        Skill::User(platform) => Some((home.as_os_str(), platform)),
        Skill::Kiro => {
            // refuses a link that leads out of the project
            open(".kiro/skills/graphify/SKILL.md")?;
            Some((project.as_os_str(), "kiro"))
        }
    };
    if let Some((at, platform)) = skill {
        let mut args = vec![OsString::from(platform)];
        if !install {
            args.push("--uninstall".into());
        }
        install::install_in(Some(at), None, &args, stdout)?;
    }
    // upstream `_warn_shadowing_agents_skill`
    let shadow = home.join(".agents/skills/graphify/SKILL.md");
    if install && name == b"gemini" && shadow.exists() {
        w!(
            stdout,
            "note: Gemini CLI loads {} ahead of this install; if an older `graphify install --platform gemini` wrote it, delete that folder\n",
            shadow.display()
        )?;
    }

    for (f, new, backup) in changes {
        match new {
            Some(new) => {
                if backup {
                    f.backup()?;
                }
                f.write(&new)?;
                w!(stdout, "updated {}\n", f.path.display())?;
            }
            None => {
                f.delete()?;
                w!(stdout, "removed {}\n", f.path.display())?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/platform.rs"]
mod platform_tests;
