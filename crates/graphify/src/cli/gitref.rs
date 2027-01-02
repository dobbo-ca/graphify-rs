//! `--ref <rev>` (graphify-rs-a9n.5): the graph of another git revision, without a checkout.
//!
//! The revision's graph is built once, in a temporary checkout that is removed afterwards, and
//! cached in `graphify-out/refs/<sha>/top/graph.json` (or `.../dir/<hash of path>/`). A commit never changes, so the
//! sha and the scan root's path in the repository (`top`, or `dir/<hash of path>`) are the whole cache key; the file `version` there holds the graphify version that built it, and a
//! different version rebuilds. Source text and the call cross-check read the revision through
//! `git show` and `git grep`, so the working tree is never read.
//!
//! The repository's config is untrusted (D-440), so it takes no part in the checkout: the
//! temporary directory is a new repository that borrows the objects (`objects/info/alternates`).
//! No hook runs and no LFS object is fetched. A directory left by an interrupted run is removed
//! by the next run.
//!
//! No graphify-go or upstream twin: `parity/DIVERGENCES.md` D-085.

// These commands have no graphify-go twin, so Go's string semantics buy no parity here.
#![allow(clippy::disallowed_methods)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use super::githead::GIT_ENV;
use super::hook_guard::escapes;
use super::{Error, Out};
use crate::detect::{git_may_fetch, hardened_git, output_within};
use crate::fsutil::write_file_atomic;

const GIT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(30);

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
    let mut cmd = hardened_git(Path::new(repo));
    let out = output_within(cmd.args(args), GIT_TIMEOUT).map_err(|e| format!("run git: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Removes the temporary checkout, however the build ends.
struct Tree(PathBuf);

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Removes the `graphify-ref-<sha>-<pid>` directories that a run left behind (Ctrl-C skips the
/// `Drop`): those whose process is gone and whose lock is free. A live run's stays, also one in
/// another PID namespace, and so do all on a file system with no locks. No `git worktree prune`
/// for the ones an older graphify registered: it empties the target of a linked `.git/worktrees`,
/// and `git gc` forgets them anyway.
fn remove_stale() {
    for entry in fs::read_dir(std::env::temp_dir())
        .into_iter()
        .flatten()
        .flatten()
    {
        // only what this tool made: `graphify-ref-<12 hex>-<pid>`
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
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
        if pid == std::process::id().to_string()
            || pid_alive(pid)
            // not a link, and not a FIFO that would block the open
            || !entry.file_type().is_ok_and(|t| t.is_dir())
            || !fs::File::open(entry.path()).is_ok_and(|f| f.try_lock().is_ok())
        {
            continue;
        }
        let _ = fs::remove_dir_all(entry.path());
    }
}

/// Checks `sha` out in `dir`, a new repository of our own that borrows the objects of `repo`.
/// Git reads no config of `repo` for it, so nothing that config names can run (D-440): no filter,
/// hook, `core.fsmonitor` or remote. An object the revision lacks (a partial clone) is an error:
/// git itself only warns, and the graph of the files that are left must not be cached.
fn checkout(repo: &str, dir: &Path, sha: &str) -> Result<(), Error> {
    let fail = |e: String| Error::Msg(format!("--ref: checkout of {sha}: {e}"));
    let objects = git(repo, &["rev-parse", "--git-path", "objects"]).map_err(fail)?;
    let objects = fs::canonicalize(Path::new(repo).join(objects)).map_err(super::msg)?;
    let run = |args: &[&str]| {
        let mut cmd = hardened_git(dir);
        // the user's own `GIT_DIR` and its kin must not point these elsewhere
        for k in GIT_ENV {
            cmd.env_remove(k);
        }
        // no hook of the user's, no LFS download: the files are text for the scan
        let out = cmd
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "filter.lfs.smudge=",
                "-c",
                "filter.lfs.process=",
                "-c",
                "filter.lfs.required=false",
            ])
            .args(args)
            .env("GIT_LFS_SKIP_SMUDGE", "1")
            .stdin(Stdio::null())
            .output()
            .map_err(super::msg)?;
        let err = String::from_utf8_lossy(&out.stderr);
        if out.status.success() {
            return Ok(out.stdout);
        }
        Err(fail(err.trim().to_string()))
    };
    // `--template=`: no sample hooks and no template config
    let format = if sha.len() == 64 { "sha256" } else { "sha1" };
    run(&[
        "init",
        "-q",
        "--template=",
        &format!("--object-format={format}"),
    ])?;
    let info = dir.join(".git/objects/info");
    fs::create_dir_all(&info).map_err(super::msg)?;
    let mut line = objects.into_os_string().into_encoded_bytes();
    line.push(b'\n');
    fs::write(info.join("alternates"), line).map_err(super::msg)?;
    let listed = run(&["rev-list", "--objects", "--no-walk", "--missing=print", sha])?;
    let missing = listed
        .split(|&c| c == b'\n')
        .filter(|l| l.starts_with(b"?"))
        .count();
    if missing > 0 {
        return Err(fail(format!(
            "the repository lacks {missing} of its objects (a partial clone?); fetch them first"
        )));
    }
    run(&["checkout", "-q", "--detach", sha])?;
    // `checkout` can exit 0 and leave a file out (`A` beside `a/` on a case-insensitive disk).
    // Its `error:` lines are no test: some leave the file complete (`working-tree-encoding`).
    // Removed or another type: a directory in a file's place counts, content is not compared.
    let gone = run(&["diff-files", "-z", "--diff-filter=DT"])?;
    // `:<mode> <mode> <oid> <oid> <status>\0<path>\0` for each
    let mut parts = gone.split(|&c| c == 0);
    while let (Some(meta), Some(path)) = (parts.next(), parts.next()) {
        // A file in a link's place (`Util.c -> util.c` beside `util.c`) loses no source.
        if meta.starts_with(b":120000 ") && meta.ends_with(b"T") {
            continue;
        }
        return Err(fail(format!(
            "{} was not written",
            String::from_utf8_lossy(path)
        )));
    }
    Ok(())
}

/// A new directory only this user can write; an existing one (another user's, in a shared temp
/// directory, could hold a repository with its own config) is an error.
fn create_private(dir: &Path) -> std::io::Result<()> {
    let mut b = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)
}

/// Without a `kill` program to ask, a process that `/proc` does not rule out is alive.
#[cfg(unix)]
fn pid_alive(pid: &str) -> bool {
    let alive = Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status();
    pid.parse::<u32>().is_ok()
        && match alive {
            Ok(s) => s.success(),
            Err(_) => !Path::new("/proc/self").exists() || Path::new("/proc").join(pid).exists(),
        }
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
    if git_may_fetch(Path::new(&repo)) {
        return Err(Error::Msg(
            "--ref: a partial clone needs git 2.45 or newer, else git can run programs its config names"
                .to_string(),
        ));
    }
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
    // The out directory can be repository content: a committed link there is never followed out.
    if let Some(link) = cache
        .ancestors()
        .take_while(|a| a.starts_with(out_dir) && !a.as_os_str().is_empty())
        .find(|a| escapes(a))
    {
        return Err(Error::Msg(format!(
            "--ref: {} is a link that leaves its directory; not written",
            link.display()
        )));
    }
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
        "building graph for {rev} ({}) in a temporary checkout; cached in {}\n",
        &sha[..sha.len().min(7)],
        cache.display()
    )?;
    let dir = std::env::temp_dir().join(format!(
        "graphify-ref-{}-{}",
        &sha[..sha.len().min(12)],
        std::process::id()
    ));
    remove_stale();
    create_private(&dir).map_err(super::msg)?;
    let tree = Tree(dir.clone());
    // For the `remove_stale` of another run, as long as the file is open.
    let lock = fs::File::open(&dir).map_err(super::msg)?;
    let _ = lock.try_lock();
    checkout(&repo, &dir, &sha)?;
    let root = dir.join(prefix.trim_end_matches('/'));
    // A link committed on the way to the scan root must not lead the build out of the checkout.
    if let (Ok(real), Ok(top)) = (fs::canonicalize(&root), fs::canonicalize(&dir))
        && !real.starts_with(top)
    {
        return Err(Error::Msg(format!(
            "--ref: {} is a link out of the repository at {rev}",
            prefix.trim_end_matches('/')
        )));
    }
    if !root.is_dir() {
        return Err(Error::Msg(format!(
            "--ref: {} does not exist at {rev} ({}); run from a directory that is in both",
            prefix.trim_end_matches('/'),
            &sha[..sha.len().min(7)]
        )));
    }
    // A committed graphify-out, or a link in its place, must not take the build's writes.
    let built = root.join("graphify-out");
    if fs::symlink_metadata(&built).is_ok_and(|m| m.is_dir()) {
        fs::remove_dir_all(&built).map_err(super::msg)?;
    } else {
        let _ = fs::remove_file(&built);
    }
    let mut build = self_command()?;
    for k in GIT_ENV {
        build.env_remove(k);
    }
    let out = build
        .arg("build")
        .arg(".")
        // Only graph.json is kept.
        .arg("--no-viz")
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
    // Both writes rename over the target, so a committed link there is replaced, not followed.
    let data = fs::read(built.join("graph.json")).map_err(super::msg)?;
    write_file_atomic(&graph, &data, 0o644).map_err(super::msg)?;
    write_file_atomic(&stamp, super::main::VERSION.as_bytes(), 0o644).map_err(super::msg)?;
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
    let mut cmd = hardened_git(Path::new(&r.repo));
    cmd.arg("show").arg(format!("{}:{}{file}", r.sha, r.prefix));
    let out = output_within(&mut cmd, READ_TIMEOUT).ok()?;
    out.status.success().then_some(out.stdout)
}

/// `git grep` for the ERE `pattern` in the revision, over the files `globs` match (all when
/// empty): `(file under the scan root, line, text)`. `None` when git cannot run.
pub(super) fn grep(r: &Rev, pattern: &str, globs: &[&str]) -> Option<Vec<(String, u32, String)>> {
    let mut cmd = hardened_git(Path::new(&r.repo));
    cmd.args([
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
    let out = output_within(&mut cmd, READ_TIMEOUT).ok()?;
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
