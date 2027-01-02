//! `graphify clone` (#415): upstream `_clone_repo` (`cli.py`). No graphify-go twin.

// No graphify-go twin, so Go's string semantics buy no parity here.
#![allow(clippy::disallowed_methods)]

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use gostd::regexp::Regexp;

use super::githead::GIT_ENV;
use super::{Error, Out, msg};
use crate::detect::{go_lossy, hardened_git};
use crate::extract::builder::py_space;

const USAGE: &str = "Usage: graphify clone <github-url> [--branch <branch>] [--out <dir>]";

/// The `core.*` and `extensions.*` keys that `git clone` writes, and the one that the Git LFS
/// filter writes during its checkout. None of them runs a command.
const CLONE_KEYS: [&str; 10] = [
    "core.repositoryformatversion",
    "core.filemode",
    "core.bare",
    "core.logallrefupdates",
    "core.ignorecase",
    "core.precomposeunicode",
    "core.symlinks",
    "extensions.objectformat",
    "extensions.refstorage",
    "lfs.repositoryformatversion",
];

/// True for a key that a clone writes. `clone.defaultRemoteName` names the remote,
/// `branch.autoSetupRebase` adds `rebase`, and Git LFS records the auth mode of its server.
fn clone_key(k: &str) -> bool {
    let named = |section: &str, vars: &[&str]| {
        k.strip_prefix(section)
            .and_then(|r| r.rsplit_once('.'))
            .is_some_and(|(_, var)| vars.contains(&var))
    };
    CLONE_KEYS.contains(&k)
        || named("remote.", &["url", "fetch"])
        || named("branch.", &["remote", "merge", "rebase"])
        || named("lfs.", &["access"])
}

/// `owner` and `repo` of a GitHub URL with no trailing `/` or `.git`: upstream's anchored pattern.
/// D-460: the user part holds no `?` or `#`, at which curl ends the host before the `@`.
fn owner_repo(url: &str) -> Option<(&str, &str)> {
    // Python's `\s` holds more than Go's: `\x0b`, U+00A0 and the like.
    if url.contains(py_space) {
        return None;
    }
    let m = Regexp::must_compile(
        r"\A(?:https?://(?:[^/@\s?#]+@)?(?:www\.)?github\.com/|(?:git@)?github\.com:|ssh://(?:git@)?github\.com/)([A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?)/([A-Za-z0-9._-]+)\z",
    )
    .find_string_submatch(url)?;
    let (owner, repo) = (m[1]?, m[2]?);
    (repo != "." && repo != "..").then_some((owner, repo))
}

/// The first symbolic link under `dir`, or a directory that cannot be listed. git opens
/// `FETCH_HEAD`, the reflogs and more through such a link, so a pull would write its target.
fn symlink_under(dir: &Path) -> Option<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Some(dir.to_path_buf());
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return Some(dir.to_path_buf());
        };
        let found = match entry.file_type() {
            Ok(t) if t.is_dir() => symlink_under(&entry.path()),
            Ok(t) if !t.is_symlink() => None,
            _ => Some(entry.path()),
        };
        if found.is_some() {
            return found;
        }
    }
    None
}

/// Why `dest` must not be pulled (D-461): its git directory is not the plain one of a clone, or
/// its config holds a key that `git clone` does not write. `git config --file` runs nothing.
fn unsafe_clone(dest: &Path) -> Option<String> {
    let git_dir = dest.join(".git");
    let plain = git_dir.symlink_metadata().is_ok_and(|m| m.is_dir());
    if !plain || git_dir.join("commondir").symlink_metadata().is_ok() {
        return Some("it has no plain .git directory".to_string());
    }
    if let Some(p) = symlink_under(&git_dir) {
        let p = p.strip_prefix(dest).unwrap_or(&p).display();
        return Some(format!("{p} is a symbolic link or cannot be read"));
    }
    let out = Command::new("git")
        .args(["config", "--no-includes", "--name-only", "--list", "-z"])
        .arg("--file")
        .arg(git_dir.join("config"))
        .output();
    let Ok(out) = out else {
        return Some("git did not run".to_string());
    };
    if !out.status.success() {
        return Some("git cannot read .git/config".to_string());
    }
    String::from_utf8_lossy(&out.stdout)
        .split_terminator('\0')
        .find(|k| !clone_key(k))
        .map(|k| format!(".git/config sets {k}, which a clone does not write"))
}

/// Upstream `elif cmd == "clone"` and `_clone_repo`.
pub(super) fn cmd_clone(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let Some((url, mut rest)) = args.split_first() else {
        w!(stderr, "{USAGE}\n")?;
        return Err(Error::Exit(1));
    };
    let (mut branch, mut out_dir) = (None, None);
    while let Some((arg, tail)) = rest.split_first() {
        rest = tail;
        let arg = arg.as_encoded_bytes();
        let end = arg.iter().position(|&c| c == b'=').unwrap_or(arg.len());
        let slot = match &arg[..end] {
            b"--branch" => &mut branch,
            b"--out" => &mut out_dir,
            // Not which one: it can hold a token, as a URL can.
            _ => return Err(msg(format!("unknown argument after the URL\n{USAGE}"))),
        };
        *slot = Some(if let Some(value) = arg.get(end + 1..) {
            OsStr::from_bytes(value)
        } else if let Some((value, tail)) = rest.split_first() {
            rest = tail;
            value
        } else {
            return Err(msg(format!("{} needs a value", go_lossy(arg))));
        });
    }

    let url = url.to_string_lossy();
    let url = url.trim_end_matches('/');
    let git_url = if url.ends_with(".git") {
        url.to_string()
    } else {
        format!("{url}.git")
    };
    let url = url.strip_suffix(".git").unwrap_or(url);
    let Some((owner, repo)) = owner_repo(url) else {
        // Not the URL: it can hold a token.
        return Err(msg("not a recognised GitHub URL"));
    };
    let branch = branch.filter(|b| !b.is_empty());
    if let Some(b) = branch
        && b.as_encoded_bytes().starts_with(b"-")
    {
        return Err(msg(format!("invalid branch name: {b:?}")));
    }
    let dest = match out_dir {
        Some(d) if d.is_empty() => PathBuf::from("."),
        Some(d) => PathBuf::from(d),
        None => {
            let home = std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .ok_or_else(|| msg("$HOME is not defined"))?;
            Path::new(&home)
                .join(".graphify/repos")
                .join(owner)
                .join(repo)
        }
    };
    let shown = dest.display();

    if dest.exists() {
        w!(
            stdout,
            "Repo already cloned at {shown} - pulling latest...\n"
        )?;
        if let Some(why) = unsafe_clone(&dest) {
            w!(stderr, "warning: not pulling {shown}: {why}\n")?;
        } else {
            let mut cmd = hardened_git(&dest);
            for k in GIT_ENV {
                cmd.env_remove(k);
            }
            // Pinned, so git never discovers a parent repository. No hook of the clone runs, no
            // submodule's config is read, and `ext::` and the other remote helpers stay shut.
            cmd.env("GIT_ALLOW_PROTOCOL", "file:git:http:https:ssh")
                .args(["--git-dir=.git", "--work-tree=."])
                .args(["-c", "core.hooksPath=/dev/null"])
                .args(["-c", "submodule.recurse=false"])
                .args(["-c", "diff.ignoreSubmodules=all"])
                .arg("pull");
            if let Some(b) = branch {
                cmd.args(["origin", "--"]).arg(b);
            }
            let out = cmd.output().map_err(|e| msg(format!("run git: {e}")))?;
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr);
                w!(stderr, "warning: git pull failed:\n{err}\n")?;
            }
        }
    } else {
        if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(msg)?;
        }
        w!(stdout, "Cloning {url} -> {shown} ...\n")?;
        let _ = stdout.flush();
        let mut cmd = Command::new("git");
        cmd.args(["clone", "--depth", "1"]);
        if let Some(b) = branch {
            cmd.arg("--branch").arg(b);
        }
        cmd.arg("--").arg(git_url).arg(&dest);
        let out = cmd.output().map_err(|e| msg(format!("run git: {e}")))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(msg(format!("git clone failed:\n{err}")));
        }
    }

    w!(stdout, "Ready at: {shown}\n{shown}\n")
}
