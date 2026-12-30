//! Port of `install.go`: `install [--uninstall]`, with the per-platform skill destinations of
//! upstream `install.py` (`_PLATFORM_CONFIG`, `_platform_skill_destination`), user scope only.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use super::maintenance::{join_raw, mkdir_all};
use super::{Error, Out, msg};
use crate::detect::go_lossy;
use crate::fsutil;

/// Each platform and its skill directory under `$HOME`, in upstream's order. `gemini` and
/// `cursor` install more than a skill (`platform.rs`); `cursor` has none.
const PLATFORMS: &[(&str, &str)] = &[
    ("claude", ".claude/skills/graphify"),
    ("codex", ".codex/skills/graphify"),
    ("opencode", ".config/opencode/skills/graphify"),
    ("kilo", ".config/kilo/skills/graphify"),
    ("aider", ".aider/graphify"),
    ("copilot", ".copilot/skills/graphify"),
    ("claw", ".openclaw/skills/graphify"),
    ("droid", ".factory/skills/graphify"),
    ("trae", ".trae/skills/graphify"),
    ("trae-cn", ".trae-cn/skills/graphify"),
    ("hermes", ".hermes/skills/graphify"),
    ("kiro", ".kiro/skills/graphify"),
    ("pi", ".pi/agent/skills/graphify"),
    ("codebuddy", ".codebuddy/skills/graphify"),
    ("antigravity", ".gemini/config/skills/graphify"),
    ("antigravity-windows", ".gemini/config/skills/graphify"),
    ("windows", ".claude/skills/graphify"),
    ("kimi", ".kimi/skills/graphify"),
    ("minimax", ".minimax/skills/graphify"),
    ("amp", ".config/agents/skills/graphify"),
    ("agents", ".agents/skills/graphify"),
    ("devin", ".config/devin/skills/graphify"),
    ("gemini", ".gemini/skills/graphify"),
    ("cursor", ""),
];

const USAGE: &str = "usage: graphify install [--uninstall] [--platform P]";

/// Go `cmdInstall`.
pub fn cmd_install(args: &[OsString], stdout: Out<'_>, _stderr: Out<'_>) -> Result<(), Error> {
    // Go `os.UserHomeDir` on unix.
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    // upstream `install()`: gemini and cursor are their own `<platform> install`
    if !args.iter().any(|a| a == "-h" || a == "--help")
        && let Ok((name @ ("gemini" | "cursor"), _, uninstall)) = usage(args)
    {
        let verb = if uninstall { "uninstall" } else { "install" };
        return super::platform::cmd_platform(name.as_bytes(), &[verb.into()], stdout);
    }
    let (home, config) = (var("HOME"), var("CLAUDE_CONFIG_DIR"));
    install_in(home.as_deref(), config.as_deref(), args, stdout)
}

/// Go `cmdInstall`'s argument check: the platform, its skill directory,
/// and whether to uninstall. `--platform P`, `--platform=P` and a bare `P`, as upstream.
fn usage(args: &[OsString]) -> Result<(&'static str, &'static str, bool), Error> {
    let bad = || msg(USAGE);
    let (mut platform, mut uninstall) = (None, false);
    let mut args = args.iter();
    while let Some(a) = args.next() {
        let a = a.to_str().ok_or_else(bad)?;
        let value = match a {
            "--uninstall" => {
                uninstall = true;
                continue;
            }
            "--platform" => args.next().and_then(|v| v.to_str()).ok_or_else(bad)?,
            _ => match a.strip_prefix("--platform=") {
                Some(v) => v,
                None if !a.starts_with('-') => a,
                None => return Err(bad()),
            },
        };
        // an empty value is no value, as upstream
        if !value.is_empty() && platform.replace(value).is_some_and(|p| p != value) {
            return Err(msg("specify the install platform only once"));
        }
    }
    let name = match platform.unwrap_or("claude") {
        "skills" => "agents",
        p => p,
    };
    let Some(&(name, dir)) = PLATFORMS.iter().find(|(p, _)| *p == name) else {
        return Err(msg(format!(
            "unknown platform {}; choose from: {}",
            gostd::strconv::quote(name.as_bytes()),
            platform_names()
        )));
    };
    Ok((name, dir, uninstall))
}

fn platform_names() -> String {
    let names: Vec<&str> = PLATFORMS.iter().map(|(p, _)| *p).collect();
    names.join(", ")
}

/// Removes a file graphify wrote, or a link, if it is there. Never a directory.
fn remove_own(path: &Path) -> Result<(), Error> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(msg(e)),
        _ => Ok(()),
    }
}

/// D-495: what upstream's install left beside SKILL.md. Its `references/` may hold the user's
/// files, so it is moved to a free name, never removed.
fn retire_upstream(skill_dir: &Path, stdout: Out<'_>) -> Result<(), Error> {
    let stamp = join_raw(skill_dir, Path::new(".graphify_version"));
    // upstream writes this stamp beside its `references/`: without it they are the user's
    if fs::symlink_metadata(&stamp).is_err() {
        return Ok(());
    }
    let references = join_raw(skill_dir, Path::new("references"));
    if fs::symlink_metadata(&references).is_ok() {
        let mut bak = join_raw(skill_dir, Path::new("references.bak"));
        let mut n = 0;
        loop {
            match fs::symlink_metadata(&bak) {
                Err(e) if e.kind() == ErrorKind::NotFound => break,
                Err(e) => return Err(msg(e)),
                Ok(_) => {}
            }
            n += 1;
            bak = join_raw(skill_dir, Path::new(&format!("references.bak.{n}")));
        }
        fs::rename(&references, &bak).map_err(msg)?;
        let bak = go_lossy(bak.as_os_str().as_encoded_bytes());
        w!(stdout, "previous references kept at {bak}\n")?;
    }
    remove_own(&stamp)
}

/// Go `cmdInstall` with `$HOME` and `$CLAUDE_CONFIG_DIR` given, so a test can give it a TempDir
/// (Go's `t.Setenv("HOME", ...)`; `std::env::set_var` is unsafe in edition 2024). The usage check
/// comes before any write.
pub(super) fn install_in(
    home: Option<&OsStr>,
    config: Option<&OsStr>,
    args: &[OsString],
    stdout: Out<'_>,
) -> Result<(), Error> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return w!(stdout, "{USAGE}\nPlatforms: {}\n", platform_names());
    }
    let (name, dir, uninstall) = usage(args)?;
    // D-251: $CLAUDE_CONFIG_DIR, where Claude Code then reads skills, as upstream 0.9.126.
    let skill_dir = match config.filter(|_| matches!(name, "claude" | "windows")) {
        Some(c) => join_raw(Path::new(c), Path::new("skills/graphify")),
        None => {
            let home = home.ok_or_else(|| msg("$HOME is not defined"))?;
            join_raw(Path::new(home), Path::new(dir))
        }
    };
    // Go `skillPath`.
    let path = join_raw(&skill_dir, Path::new("SKILL.md"));
    let shown = |p: &Path| go_lossy(p.as_os_str().as_encoded_bytes());
    let linked = fs::symlink_metadata(&skill_dir).is_ok_and(|m| m.is_symlink());
    // the closing line of the frontmatter is the first `---` after a newline
    let render = |base: &str| match name {
        "devin" => base.replacen(
            "\n---\n",
            &format!("\n{}---\n", crate::skills::DEVIN_FRONTMATTER),
            1,
        ),
        _ => base.to_string(),
    };
    let skill = render(crate::skills::GRAPHIFY);
    let released = |data: &[u8]| {
        crate::skills::OLD_GRAPHIFY
            .iter()
            .any(|old| data == render(old).as_bytes())
    };
    if uninstall {
        if linked {
            remove_own(&skill_dir)?;
        } else {
            // an edited SKILL.md stays, and what is beside it
            if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
                && let data = fs::read(&path).map_err(msg)?
                && data != skill.as_bytes()
                && !released(&data)
            {
                return w!(
                    stdout,
                    "{} is not the text this command writes; left as is\n",
                    shown(&path)
                );
            }
            remove_own(&path)?;
            retire_upstream(&skill_dir, stdout)?;
            match fs::remove_dir(&skill_dir) {
                Err(e) if e.kind() == ErrorKind::DirectoryNotEmpty => {
                    return w!(
                        stdout,
                        "removed {}; other files remain in {}\n",
                        shown(&path),
                        shown(&skill_dir)
                    );
                }
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(msg(e)),
                _ => {}
            }
        }
        return w!(stdout, "removed {}\n", shown(&skill_dir));
    }
    // D-496
    if linked {
        return Err(msg(format!(
            "{} is a symbolic link; not writing through it",
            shown(&skill_dir)
        )));
    }
    mkdir_all(&skill_dir)?;
    // a SKILL.md that differs may hold the user's edits: keep a copy (upstream #3144), and
    // never over an earlier one
    if let Some(m) = fs::symlink_metadata(&path).ok().filter(|m| m.is_file()) {
        let old = fs::read(&path).map_err(msg)?;
        if old != skill.as_bytes() && !released(&old) {
            let mut bak = join_raw(&skill_dir, Path::new("SKILL.md.bak"));
            let mut n = 0;
            // the first name that is free or already holds this text. Only a regular file of
            // the same length is read: a repository can ship a link to /dev/zero there
            loop {
                match fs::symlink_metadata(&bak) {
                    Err(e) if e.kind() == ErrorKind::NotFound => break,
                    // such as ENAMETOOLONG, which every later name would give too
                    Err(e) => return Err(msg(e)),
                    Ok(b) if b.is_file() && b.len() == old.len() as u64 => {
                        if fs::read(&bak).is_ok_and(|b| b == old) {
                            break;
                        }
                    }
                    Ok(_) => {}
                }
                n += 1;
                bak = join_raw(&skill_dir, Path::new(&format!("SKILL.md.bak.{n}")));
            }
            fsutil::write_file_atomic(&bak, &old, m.permissions().mode() & 0o777).map_err(msg)?;
            w!(stdout, "previous skill kept at {}\n", shown(&bak))?;
        }
    }
    retire_upstream(&skill_dir, stdout)?;
    // D-112: temp file + rename, so a symlink planted at SKILL.md is replaced, not written through.
    fsutil::write_file_atomic(&path, skill.as_bytes(), 0o644).map_err(msg)?;
    w!(stdout, "installed skill to {}\n", shown(&path))
}

#[cfg(test)]
#[path = "tests/install.rs"]
mod install_tests;
