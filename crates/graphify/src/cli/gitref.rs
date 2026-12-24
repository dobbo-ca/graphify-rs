//! `--ref <rev>` (graphify-rs-a9n.5): the graph of another git revision, without a checkout.
//!
//! The revision's graph is built once, in a temporary worktree that is removed afterwards, and
//! cached in `graphify-out/refs/<sha>/top/graph.json` (or `.../dir/<hash of path>/`). A commit never changes, so the
//! sha and the scan root's path in the repository (`top`, or `dir/<hash of path>`) are the whole cache key; the file `version` there holds the graphify version that built it, and a
//! different version rebuilds. Source text and the call cross-check read the revision through
//! `git show` and `git grep`, so the working tree is never read.
//!
//! The temporary worktree runs no hook (`core.hooksPath` is off, so a `post-checkout` hook
//! cannot rebuild or overwrite the current graph) and fetches no LFS object (the smudge
//! filter is off). A worktree left by an interrupted run is removed by the next run.
//!
//! No graphify-go or upstream twin: `parity/DIVERGENCES.md` D-085.

// These commands have no graphify-go twin, so Go's string semantics buy no parity here.
#![allow(clippy::disallowed_methods)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::{Error, Out};

/// Where a revision's graph and sources are.
pub(super) struct Rev {
    /// `graphify-out/refs/<sha>/top/graph.json`, or under `dir/<hash>`.
    pub graph_path: String,
    /// The repository's top directory.
    pub repo: String,
    pub sha: String,
    /// The scan root's path inside the repository (`""` for the top), with a trailing `/`.
    pub prefix: String,
}

fn git(repo: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        // a hook of the repository must not see (and write to) this graph
        .env_remove("GRAPHIFY_OUT")
        .output()
        .map_err(|e| format!("run git: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Removes the temporary worktree, however the build ends.
struct Tree<'a> {
    repo: &'a str,
    dir: PathBuf,
}

impl Drop for Tree<'_> {
    fn drop(&mut self) {
        let dir = self.dir.to_string_lossy().to_string();
        let _ = git(self.repo, &["worktree", "remove", "--force", &dir]);
        let _ = fs::remove_dir_all(&self.dir);
        let _ = git(self.repo, &["worktree", "prune"]);
    }
}

/// Removes the worktrees of `graphify-ref-<sha>-<pid>` that a run left behind (Ctrl-C skips
/// the `Drop`): those whose process is gone. A live run's worktree stays.
fn remove_stale(repo: &str) {
    let Ok(list) = git(repo, &["worktree", "list", "--porcelain"]) else {
        return;
    };
    let tmp = fs::canonicalize(std::env::temp_dir()).ok();
    for dir in list.lines().filter_map(|l| l.strip_prefix("worktree ")) {
        // only what this tool made: `<temp dir>/graphify-ref-<12 hex>-<pid>`
        let path = Path::new(dir);
        let in_tmp = path
            .parent()
            .and_then(|p| fs::canonicalize(p).ok())
            .is_some_and(|p| Some(p) == tmp);
        let Some(pid) = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|_| in_tmp)
            .and_then(|n| n.strip_prefix("graphify-ref-"))
            .and_then(|n| n.split_once('-'))
            .filter(|(sha, pid)| {
                sha.len() == 12
                    && sha.bytes().all(|b| b.is_ascii_hexdigit())
                    && !pid.is_empty()
                    && pid.bytes().all(|b| b.is_ascii_digit())
            })
            .map(|(_, pid)| pid)
        else {
            continue;
        };
        if pid == std::process::id().to_string() || pid_alive(pid) {
            continue;
        }
        let _ = git(repo, &["worktree", "remove", "--force", dir]);
        let _ = fs::remove_dir_all(dir);
    }
    let _ = git(repo, &["worktree", "prune"]);
}

#[cfg(unix)]
fn pid_alive(pid: &str) -> bool {
    pid.parse::<u32>().is_ok()
        && Command::new("kill")
            .args(["-0", pid])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
}

/// Not checked off Unix: the worktree stays (a later `git worktree prune` takes it).
#[cfg(not(unix))]
fn pid_alive(_pid: &str) -> bool {
    true
}

/// The graph of `rev`, built if it is not cached. `out_dir` is the graphify-out directory the
/// cache goes in, `scan_root` the directory the current graph was built from.
pub(super) fn open(
    rev: &str,
    out_dir: &str,
    scan_root: &str,
    stderr: Out<'_>,
) -> Result<Rev, Error> {
    // the scan root, else the working directory (GRAPHIFY_OUT can sit outside the repository)
    let (here, repo) = [scan_root, "."]
        .into_iter()
        .filter(|d| !d.is_empty())
        .find_map(|d| {
            git(d, &["rev-parse", "--show-toplevel"])
                .ok()
                .map(|r| (d, r))
        })
        .ok_or_else(|| Error::Msg("--ref needs a git repository".to_string()))?;
    // `:/text` names a commit by its message and takes no `^{commit}`
    let spec = if rev.starts_with(":/") {
        rev.to_string()
    } else {
        format!("{rev}^{{commit}}")
    };
    let sha = git(&repo, &["rev-parse", "--verify", "--quiet", &spec])
        .map_err(|_| Error::Msg(format!("--ref: unknown revision {rev}")))?;
    // The scan root inside the repository, so a graph of a subdirectory stays one of it.
    let prefix = match (fs::canonicalize(here), fs::canonicalize(&repo)) {
        (Ok(h), Ok(r)) => h
            .strip_prefix(&r)
            .ok()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| format!("{}/", p.to_string_lossy().replace('\\', "/")))
            .unwrap_or_default(),
        _ => String::new(),
    };
    // the graph of `sub/` is not the graph of the top: the scan root is part of the key. It is
    // hashed to one component, so no path can collide with the top or with the files of a
    // parent's entry (`graph.json`, `version`).
    let scan = prefix.trim_end_matches('/');
    let base = Path::new(out_dir).join("refs").join(&sha);
    let cache = if scan.is_empty() {
        base.join("top")
    } else {
        base.join("dir")
            .join(crate::cache::hash_bytes(scan.as_bytes()))
    };
    let graph = cache.join("graph.json");
    let stamp = cache.join("version");
    let rev_out = |graph: &Path| Rev {
        graph_path: graph.to_string_lossy().to_string(),
        repo: repo.clone(),
        sha: sha.clone(),
        prefix: prefix.clone(),
    };
    if graph.exists() && fs::read_to_string(&stamp).is_ok_and(|v| v == super::main::VERSION) {
        return Ok(rev_out(&graph));
    }
    w!(
        stderr,
        "building graph for {rev} ({}) in a temporary worktree; cached in {}\n",
        &sha[..sha.len().min(7)],
        cache.display()
    )?;
    let dir = std::env::temp_dir().join(format!(
        "graphify-ref-{}-{}",
        &sha[..sha.len().min(12)],
        std::process::id()
    ));
    let dir_s = dir.to_string_lossy().to_string();
    remove_stale(&repo);
    let tree = Tree {
        repo: &repo,
        dir: dir.clone(),
    };
    // no hook, no LFS download: the files are text for the scan, so a pointer file is enough
    let added = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "filter.lfs.smudge=",
            "-c",
            "filter.lfs.process=",
            "-c",
            "filter.lfs.required=false",
            "worktree",
            "add",
            "--detach",
            "--force",
            &dir_s,
            &sha,
        ])
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .env_remove("GRAPHIFY_OUT")
        .output()
        .map_err(super::msg)?;
    if !added.status.success() {
        return Err(Error::Msg(format!(
            "--ref: git worktree add: {}",
            String::from_utf8_lossy(&added.stderr).trim()
        )));
    }
    let root = dir.join(prefix.trim_end_matches('/'));
    if !root.is_dir() {
        return Err(Error::Msg(format!(
            "--ref: {} does not exist at {rev} ({}); run from a directory that is in both",
            prefix.trim_end_matches('/'),
            &sha[..sha.len().min(7)]
        )));
    }
    let out = self_command()?
        .arg("build")
        .arg(".")
        .current_dir(&root)
        .env_remove("GRAPHIFY_OUT")
        .stdout(Stdio::null())
        .output()
        .map_err(super::msg)?;
    if !out.status.success() {
        return Err(Error::Msg(format!(
            "--ref: build of {rev} failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    fs::create_dir_all(&cache).map_err(super::msg)?;
    let part = cache.join(format!("graph.json.{}", std::process::id()));
    fs::copy(root.join("graphify-out/graph.json"), &part).map_err(super::msg)?;
    fs::rename(&part, &graph).map_err(super::msg)?;
    fs::write(&stamp, super::main::VERSION).map_err(super::msg)?;
    drop(tree);
    Ok(rev_out(&graph))
}

/// A command that runs this executable again. Under qemu-user (the arm64 CI stage) a guest binary
/// cannot be exec'd directly (no binfmt_misc in BuildKit), so `GRAPHIFY_TEST_RUNNER`, the emulator
/// the tests already use to start graphify, is put in front, as in `tests/common`.
fn self_command() -> Result<Command, Error> {
    let exe = std::env::current_exe().map_err(super::msg)?;
    let runner = std::env::var("GRAPHIFY_TEST_RUNNER").unwrap_or_default();
    // Space-separated; clippy.toml bans split_whitespace.
    let mut parts = runner.split(' ').filter(|p| !p.is_empty());
    Ok(match parts.next() {
        Some(emu) => {
            let mut c = Command::new(emu);
            c.args(parts).arg(exe);
            c
        }
        None => Command::new(exe),
    })
}

/// The text of `file` (a path under the scan root) at the revision; `None` if it has none.
pub(super) fn show(r: &Rev, file: &str) -> Option<Vec<u8>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(&r.repo)
        .arg("show")
        .arg(format!("{}:{}{file}", r.sha, r.prefix))
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

/// `git grep` for the ERE `pattern` in the revision, over the files `globs` match (all when
/// empty): `(file under the scan root, line, text)`. `None` when git cannot run.
pub(super) fn grep(r: &Rev, pattern: &str, globs: &[&str]) -> Option<Vec<(String, u32, String)>> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(&r.repo).args([
        "grep", "-I", "-n", "--null", "-E", "-e", pattern, &r.sha, "--",
    ]);
    if r.prefix.is_empty() {
        cmd.args(globs);
        if globs.is_empty() {
            cmd.arg(".");
        }
    } else {
        for g in globs {
            cmd.arg(format!("{}{g}", r.prefix));
        }
        if globs.is_empty() {
            cmd.arg(&r.prefix);
        }
    }
    let out = cmd.output().ok()?;
    // git grep exits 1 for no match; anything else is a failure.
    if !matches!(out.status.code(), Some(0 | 1)) {
        return None;
    }
    let lead = format!("{}:{}", r.sha, r.prefix);
    let mut hits = Vec::new();
    for raw in String::from_utf8_lossy(&out.stdout).lines() {
        let mut parts = raw.splitn(3, '\0');
        let (Some(name), Some(line), Some(text)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let (Some(file), Ok(line)) = (name.strip_prefix(&lead), line.parse::<u32>()) else {
            continue;
        };
        hits.push((file.to_string(), line, text.to_string()));
    }
    Some(hits)
}
