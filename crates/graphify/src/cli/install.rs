//! Port of `install.go`: `install [--uninstall]`.

use std::ffi::OsString;
use std::path::Path;

use super::maintenance::{join_raw, mkdir_all, remove_all};
use super::{Error, Out, msg};
use crate::detect::go_lossy;
use crate::fsutil;

/// Go `cmdInstall`.
pub fn cmd_install(args: &[OsString], stdout: Out<'_>, _stderr: Out<'_>) -> Result<(), Error> {
    usage(args)?;
    // D-251: $CLAUDE_CONFIG_DIR, where Claude Code then reads skills, as upstream 0.9.126.
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return install_in(Path::new(&dir), args, stdout);
    }
    // Go `os.UserHomeDir` on unix.
    let home = std::env::var_os("HOME").unwrap_or_default();
    if home.is_empty() {
        return Err(Error::Msg("$HOME is not defined".to_string()));
    }
    install_in(&Path::new(&home).join(".claude"), args, stdout)
}

/// Go `cmdInstall`'s argument check.
fn usage(args: &[OsString]) -> Result<(), Error> {
    if args.len() > 1 || args.first().is_some_and(|a| a != "--uninstall") {
        return Err(Error::Msg(
            "usage: graphify install [--uninstall]".to_string(),
        ));
    }
    Ok(())
}

/// Go `cmdInstall` with the Claude directory given, so a test can give it a TempDir
/// (Go's `t.Setenv("HOME", ...)`; `std::env::set_var` is unsafe in edition 2024).
/// `cmd_install` is this with `$CLAUDE_CONFIG_DIR` or `$HOME/.claude`; the usage check comes
/// before any write.
fn install_in(claude: &Path, args: &[OsString], stdout: Out<'_>) -> Result<(), Error> {
    usage(args)?;
    // Go `skillPath`.
    let path = join_raw(claude, Path::new("skills/graphify/SKILL.md"));
    let skill_dir = path.parent().unwrap_or(claude);
    let shown = |p: &Path| go_lossy(p.as_os_str().as_encoded_bytes());
    if !args.is_empty() {
        match skill_dir.to_str() {
            Some(d) => remove_all(d)?,
            // a missing directory is removed already, as for `remove_all`
            None => std::fs::remove_dir_all(skill_dir)
                .or_else(|e| match e.kind() {
                    std::io::ErrorKind::NotFound => Ok(()),
                    _ => Err(e),
                })
                .map_err(msg)?,
        }
        return w!(stdout, "removed {}\n", shown(skill_dir));
    }
    mkdir_all(skill_dir)?;
    // D-112: temp file + rename, so a symlink planted at SKILL.md is replaced, not written through.
    fsutil::write_file_atomic(&path, crate::skills::GRAPHIFY.as_bytes(), 0o644).map_err(msg)?;
    w!(stdout, "installed skill to {}\n", shown(&path))
}

#[cfg(test)]
#[path = "tests/install.rs"]
mod install_tests;
