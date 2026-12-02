//! Port of `install.go`: `install [--uninstall]`.

use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::Path;

use gostd::filepath::{dir, join};

use super::maintenance::{mkdir_all, write_file};
use super::{Error, Out, path_error};
use crate::detect::go_lossy;

/// Go `cmdInstall`.
pub fn cmd_install(args: &[OsString], stdout: Out<'_>, _stderr: Out<'_>) -> Result<(), Error> {
    usage(args)?;
    // Go `os.UserHomeDir` on unix.
    let home = std::env::var_os("HOME").unwrap_or_default();
    if home.is_empty() {
        return Err(Error::Msg("$HOME is not defined".to_string()));
    }
    install_in(Path::new(&home), args, stdout)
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

/// Go `cmdInstall` with `os.UserHomeDir()` replaced by `home`, so a test can give it a TempDir
/// (Go's `t.Setenv("HOME", ...)`; `std::env::set_var` is unsafe in edition 2024).
/// `cmd_install` is this with `$HOME`; the usage check comes before any write.
fn install_in(home: &Path, args: &[OsString], stdout: Out<'_>) -> Result<(), Error> {
    usage(args)?;
    // Go `skillPath`.
    let home = go_lossy(home.as_os_str().as_encoded_bytes());
    let path = join(&[&home, ".claude", "skills", "graphify", "SKILL.md"]);
    let skill_dir = dir(&path);
    if !args.is_empty() {
        // Go `os.RemoveAll`: a missing directory is not an error.
        match std::fs::remove_dir_all(&skill_dir) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                return Err(path_error("unlinkat", Path::new(&skill_dir), &e));
            }
            _ => {}
        }
        return w!(stdout, "removed {skill_dir}\n");
    }
    mkdir_all(Path::new(&skill_dir))?;
    write_file(Path::new(&path), crate::skills::GRAPHIFY.as_bytes(), 0o644)?;
    w!(stdout, "installed skill to {path}\n")
}

#[cfg(test)]
#[path = "tests/install.rs"]
mod install_tests;
