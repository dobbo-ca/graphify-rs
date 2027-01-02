//! Port of `main.go`: the command dispatch and the build, update and query-side commands.
//! Bead graphify-rs-ihc.20 (plan Task 20). The `cmd_*`
//! signatures are shared API.
//!
//! The query-side commands (`query`, `ask`, `explain`, `path`, `god-nodes`, `affected`, `diff`,
//! `merge-driver`, `validate`) read the graph through the `query` package (graphify-rs-ihc.13);
//! `path` and `god-nodes` use `renderPathChain` and `modelOf` of `serve.go`, ported here.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufRead, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gostd::filepath::{abs, clean, dir, eval_symlinks, is_abs, join, rel};
use gostd::json::Value;
use gostd::regexp::Regexp;
use gostd::strconv::{atoi, quote};
use gostd::strings::trim_space;

use super::githead::{git_head, linked_common_dir};
use super::lookup::Filter;
use super::maintenance::{WAITING, needs_update_path};
use super::outfp::{
    move_commit, out_flags, out_fp, outputs_current, same_files, sig_of, start_stat_check,
};
use super::semantic::{
    Hyper, NOT_EXPORTED, SemanticOpts, enrich, export_google, google_env, has_layer,
    keep as semantic_keep, settle_google,
};
use super::{Error, Out, msg, path_error, querylog};
use crate::cache::{self, Cache, Entry, Hashes, Output, StatEntry, StatIndex};
use crate::cluster::Knobs;
use crate::detect::{
    self, Scope, WalkReport, git_may_fetch, go_lossy, hardened_git, output_within,
};
use crate::extract::{self, Result as ExtractResult};
use crate::langfamily;
use crate::model::{Graph, Text};
use crate::{STACK_BYTES, analyze, cluster, export, fsutil, graph, query, report, security, ts};

/// Go `version`: build metadata, injected at release time (Go `-ldflags`) from `GRAPHIFY_VERSION`.
pub(crate) const VERSION: &str = match option_env!("GRAPHIFY_VERSION") {
    Some(v) => v,
    None => "dev",
};

/// Go `commit`.
pub(crate) const COMMIT: &str = match option_env!("GRAPHIFY_COMMIT") {
    Some(v) => v,
    None => "none",
};

/// Go `date`.
pub(crate) const DATE: &str = match option_env!("GRAPHIFY_DATE") {
    Some(v) => v,
    None => "unknown",
};

/// Go `rootFileName`: the sidecar in the out directory that records the scanned tree.
pub(crate) const ROOT_FILE_NAME: &str = ".graphify_root";

/// Go `bigFile`: the size from which a file is parsed ahead of the rest.
pub(crate) const BIG_FILE: usize = 256 << 10;

/// Go `bigInFlight`: how many bytes of large files parse at once. A file over it parses alone.
pub(crate) const BIG_IN_FLIGHT: usize = 8 << 20;

/// Go `parseFile`'s type: the per-file parse `assemble` runs (a variable in Go so a test can
/// watch what parses side by side; a parameter of [`assemble_with`] here).
/// `'a` lets a test's closure borrow local state (a bare `dyn` alias would be `'static`).
pub(crate) type ParseFn<'a> = dyn Fn(&str, &[u8]) -> ExtractResult + Sync + 'a;

/// The worker count of every fan-out: Go's GOMAXPROCS, which is `runtime.NumCPU()` (plan R5).
fn workers() -> usize {
    thread::available_parallelism().map_or(1, |n| n.get())
}

/// A joined thread's value; its panic goes on.
fn joined<T>(r: thread::Result<T>) -> T {
    r.unwrap_or_else(|p| std::panic::resume_unwind(p))
}

/// A thread with [`STACK_BYTES`] of stack, for work that parses or walks (plan hazard "Stack
/// depth").
fn spawn_big<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> JoinHandle<T> {
    thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(f)
        .unwrap_or_else(|e| panic!("start a thread: {e}"))
}

/// The Go strings of the arguments (plan R3).
pub(super) fn strs(args: &[OsString]) -> Vec<String> {
    args.iter()
        .map(|a| go_lossy(a.as_encoded_bytes()))
        .collect()
}

/// A path as the Go string (plan R3).
fn path_str(p: &Path) -> String {
    go_lossy(p.as_os_str().as_encoded_bytes())
}

/// Go `os.Getenv`.
fn getenv(k: &str) -> String {
    std::env::var_os(k).map_or_else(String::new, |v| go_lossy(v.as_encoded_bytes()))
}

/// [`detect::graphify_out_env`] as a string, empty for none.
fn env_out() -> String {
    detect::graphify_out_env().map_or_else(String::new, |v| go_lossy(v.as_encoded_bytes()))
}

/// Go `os.Getwd`.
fn getwd() -> io::Result<String> {
    abs(Path::new(".")).map(|p| path_str(&p))
}

/// How long a `git` over the repository may take.
const GIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Whether a `filepath.Rel` result leaves its base (`..` or `../...`).
fn escapes(rel: &str) -> bool {
    rel == ".." || rel.starts_with("../")
}

/// Go `outDir`: the graphify-out directory of the read commands. `GRAPHIFY_OUT` wins; else the
/// first ancestor of the cwd holding `graphify-out/graph.json`; else `graphify-out`. The walk
/// ends at the top of a linked git worktree, as a graph above it is of another checkout; with no
/// graph there, this is the directory the first read builds (D-310).
pub(crate) fn out_dir() -> String {
    let v = env_out();
    if !v.is_empty() {
        return v;
    }
    let Ok(mut d) = getwd().map(physical_in_worktree) else {
        return "graphify-out".to_string();
    };
    loop {
        let cand = join(&[&d, "graphify-out"]);
        if fs::metadata(join(&[&cand, "graph.json"])).is_ok() {
            return cand;
        }
        if linked_common_dir(&d).is_some() {
            return worktree_root(".").map_or_else(
                || "graphify-out".to_string(),
                |r| join(&[&r, "graphify-out"]),
            );
        }
        let parent = dir(&d);
        if parent == d {
            return "graphify-out".to_string();
        }
        d = parent;
    }
}

/// The physical path of `d` when a symlink leads it into a linked worktree, so that it does not
/// reach the graph around the link; else `d`.
fn physical_in_worktree(d: String) -> String {
    let real =
        |p: &str| eval_symlinks(Path::new(p)).map_or_else(|_| p.to_string(), |p| path_str(&p));
    let r = real(&d);
    match linked_top(&r) {
        Some((top, _)) if linked_top(&d).is_none_or(|(t, _)| real(&t) != top) => r,
        _ => d,
    }
}

/// The top and common git dir of the linked worktree that holds `d`.
fn linked_top(d: &str) -> Option<(String, String)> {
    let mut top = d.to_string();
    loop {
        if let Some(c) = linked_common_dir(&top) {
            return Some((top, c));
        }
        let parent = dir(&top);
        if parent == top {
            return None;
        }
        top = parent;
    }
}

/// D-310: the directory to build for `from`, a directory in a linked git worktree: the nearest
/// one, from `from` up to the worktree's top, whose counterpart in the main worktree has a graph.
/// Only the existence of that graph is checked; it is never read. `None` with `GRAPHIFY_OUT` set,
/// outside a linked worktree, or when the main worktree has no graph (graphify is opt-in per
/// repository) or does not exist (a bare repository).
pub(super) fn worktree_root(from: &str) -> Option<String> {
    let from = physical_in_worktree(path_str(&abs(Path::new(from)).ok()?));
    if !env_out().is_empty() || !Path::new(&from).is_dir() {
        return None;
    }
    let (top, common) = linked_top(&from)?;
    let main = common.strip_suffix("/.git")?;
    let mut d = from;
    loop {
        let sub = rel(&top, &d).ok()?;
        if fs::metadata(join(&[main, &sub, "graphify-out", "graph.json"])).is_ok() {
            return Some(d);
        }
        if d == top {
            return None;
        }
        d = dir(&d);
    }
}

/// [`worktree_root`] when that is `d` itself, for a command that names its directory.
pub(super) fn worktree_to_build(d: &str) -> Option<String> {
    let real = |p: &str| fs::canonicalize(p).ok();
    worktree_root(d).filter(|r| real(r) == real(d))
}

/// D-310: builds the graph of the worktree directory `root`; its warnings go to `stderr`, its
/// summary nowhere (stdout is the answer of the command that asked, or the MCP stream).
pub(super) fn build_worktree(root: &str, stderr: Out<'_>) -> Result<(), Error> {
    // A read must not write where a link committed on the branch points.
    let out = join(&[root, "graphify-out"]);
    let top = linked_top(root).map_or_else(|| root.to_string(), |(t, _)| t);
    if let Some(link) = fs::canonicalize(&top)
        .ok()
        .and_then(|top| link_out_of(Path::new(&out), &top))
    {
        return Err(Error::Msg(format!(
            "not building {out}: {} is a link that leaves the worktree; remove it, or run `graphify build`",
            path_str(&link)
        )));
    }
    // Best effort: a closed stderr must not stop the build the answer needs.
    let _ = w!(
        stderr,
        "[graphify] no graph in this git worktree yet; building {}\n",
        join(&[root, "graphify-out"])
    );
    // `.` titles the report as `graphify build` there does.
    let arg = if getwd().is_ok_and(|wd| wd == root) {
        "."
    } else {
        root
    };
    let built = cmd_build(&[arg.into()], &mut io::sink(), stderr);
    // A parallel first query can win the race; only the graph matters.
    if fs::metadata(join(&[root, "graphify-out", "graph.json"])).is_ok() {
        return Ok(());
    }
    built
}

/// The first link at or below `p` whose target is not inside `top`, a dangling one included. A
/// link to a directory inside `top` is looked into.
fn link_out_of(p: &Path, top: &Path) -> Option<PathBuf> {
    link_out_past(p, top, &mut BTreeSet::new())
}

/// [`link_out_of`]; `seen` holds the link targets that were looked into.
#[allow(clippy::disallowed_methods)] // any such link refuses, in any order
fn link_out_past(p: &Path, top: &Path, seen: &mut BTreeSet<PathBuf>) -> Option<PathBuf> {
    let m = fs::symlink_metadata(p).ok()?;
    if m.is_symlink() {
        let Some(to) = fs::canonicalize(p).ok().filter(|t| t.starts_with(top)) else {
            return Some(p.to_path_buf());
        };
        if !seen.insert(to.clone()) {
            return None;
        }
        return link_out_past(&to, top, seen);
    }
    if !m.is_dir() {
        return None;
    }
    fs::read_dir(p)
        .ok()?
        .flatten()
        .find_map(|e| link_out_past(&e.path(), top, seen))
}

/// [`link_out_of`] of `out`, the output directory in `dir`, or a link that leaves `dir` on the way
/// to it (`GRAPHIFY_OUT=build/graph`). A `..` of the user's own `GRAPHIFY_OUT` is no link.
fn link_out_to(dir: &str, out: &str) -> Option<PathBuf> {
    let top = fs::canonicalize(dir).ok()?;
    let inside = |p: &Path| fs::canonicalize(p).is_ok_and(|p| p.starts_with(&top));
    let mut at = PathBuf::from(dir);
    for c in Path::new(out).strip_prefix(dir).ok()?.components() {
        let in_dir = inside(&at);
        at.push(c);
        if in_dir && at.is_symlink() && !inside(&at) {
            return Some(at);
        }
    }
    link_out_of(Path::new(out), &top)
}

/// The error of a read command with no graph at `graph`.
pub(super) fn no_graph(graph: &str) -> Error {
    Error::Msg(format!("no graph at {graph} — run `graphify build` first"))
}

/// D-310: called by a command before it reads `graph`, after it has checked its arguments. When
/// `graph` is the default one and is missing, builds it in a linked worktree of a graphed
/// repository, else says how to make it. `loose` holds the arguments the command would look up as
/// names: one that starts with `-` is a mistyped flag, refused before a build.
pub(super) fn ensure_graph(graph: &str, loose: &[String], stderr: Out<'_>) -> Result<(), Error> {
    if fs::metadata(graph).is_ok() || graph != default_graph_path() {
        return Ok(());
    }
    let Some(root) = worktree_root(".") else {
        return Err(no_graph(graph));
    };
    if let Some(a) = loose.iter().find(|a| a.len() > 1 && a.starts_with('-')) {
        return Err(Error::Msg(format!("unknown flag {a}")));
    }
    build_worktree(&root, stderr)
}

/// Go `outDirFor`: the out directory of a command that takes a root. `GRAPHIFY_OUT` wins, else
/// the root's own graphify-out; it never walks upward.
pub(crate) fn out_dir_for(root: &str) -> String {
    let v = env_out();
    if !v.is_empty() {
        return v;
    }
    join(&[root, "graphify-out"])
}

/// The output directory of `build --out <dir>`: the `GRAPHIFY_OUT` name, else `graphify-out`, in
/// `dir`. An absolute `GRAPHIFY_OUT` wins, as upstream.
pub(super) fn out_dir_under(dir: &str) -> String {
    let v = env_out();
    let name = if v.is_empty() { "graphify-out" } else { &v };
    path_str(&Path::new(dir).join(name))
}

/// Upstream `_BUILD_CONFIG_FILENAME`: the options of `build` that later runs must keep, beside
/// graph.json, in upstream's form. Besides upstream's keys, `out` is true for a graph that
/// `--out` wrote outside the scanned tree.
const BUILD_FILE_NAME: &str = ".graphify_build.json";

type BuildConfig = BTreeMap<String, Value>;

/// The saved options in `out_dir`; empty when there are none or they cannot be read. The file can
/// be repository content, so it must be a regular one of a sane size: [`write_scope`] copies the
/// keys it does not know, and must not copy them from the target of a link.
fn read_build_config(out_dir: &str) -> BuildConfig {
    let path = join(&[out_dir, BUILD_FILE_NAME]);
    if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= 1 << 20) {
        return BuildConfig::new();
    }
    let v = fs::read(&path)
        .ok()
        .and_then(|b| gostd::json::unmarshal::<Value>(&b).ok());
    match v {
        Some(Value::Object(ref m)) => m.clone(),
        _ => BuildConfig::new(),
    }
}

/// Upstream `_read_build_excludes` and `_read_build_gitignore`: the scope that every rebuild of
/// the graph in `out_dir` keeps.
pub(super) fn read_scope(out_dir: &str) -> Scope {
    let config = read_build_config(out_dir);
    let excludes = match config.get("excludes") {
        Some(Value::Array(a)) => a.as_slice(),
        _ => &[],
    };
    Scope {
        excludes: (excludes.iter())
            .filter_map(|v| match v {
                Value::String(s) if !s.is_empty() => Some(s.clone()),
                _ => None,
            })
            .collect(),
        no_gitignore: matches!(config.get("gitignore"), Some(Value::Bool(false))),
    }
}

/// Upstream `_write_build_config`: an option that is not given keeps its saved value.
fn write_scope(out_dir: &str, opts: &BuildOpts) -> Result<(), Error> {
    let old = read_build_config(out_dir);
    let new_dir = !opts.excludes.is_empty() || opts.no_gitignore || opts.out.is_some();
    if new_dir {
        fs::create_dir_all(out_dir).map_err(|e| path_error("mkdir", Path::new(out_dir), &e))?;
    }
    let mut config = old.clone();
    if !opts.excludes.is_empty() {
        let set = opts.excludes.iter().cloned().map(Value::String).collect();
        config.insert("excludes".to_string(), Value::Array(set));
    }
    if opts.no_gitignore {
        config.insert("gitignore".to_string(), Value::Bool(false));
    }
    config.remove("out");
    if opts.out.is_some() && !same_path(out_dir, &out_dir_for(&opts.root)) {
        config.insert("out".to_string(), Value::Bool(true));
    }
    if config == old {
        return Ok(());
    }
    let data = gostd::json::marshal(&Value::Object(config)).map_err(msg)?;
    // Atomic: a link committed as the file is replaced, not written through.
    fsutil::write_file_atomic(Path::new(&join(&[out_dir, BUILD_FILE_NAME])), &data, 0o644)
        .map_err(msg)
}

/// Whether two paths name one existing file or directory.
fn same_path(a: &str, b: &str) -> bool {
    fs::canonicalize(a).is_ok_and(|a| fs::canonicalize(b).is_ok_and(|b| a == b))
}

/// Upstream `activate_language_overrides`: the `language.<ext>=` lines of `<root>/.graphifyrc`
/// hold for this run. As upstream, a file with an error counts for nothing, and is warned about
/// once.
pub(super) fn activate_languages(root: &str, stderr: Out<'_>) -> Result<(), Error> {
    static WARNED: Mutex<String> = Mutex::new(String::new());
    let path = join(&[root, ".graphifyrc"]);
    let (languages, warning) = match ask_rc(&path) {
        Ok(rc) => (rc.languages, String::new()),
        Err(e) => (BTreeMap::new(), e),
    };
    langfamily::set_declared(languages.into_iter().collect());
    let mut warned = WARNED.lock().unwrap_or_else(PoisonError::into_inner);
    if !warning.is_empty() && *warned != warning {
        w!(
            stderr,
            "[graphify] warning: ignoring .graphifyrc: {warning}\n"
        )?;
    }
    *warned = warning;
    Ok(())
}

/// Go `defaultGraphPath`.
pub(super) fn default_graph_path() -> String {
    join(&[&out_dir(), "graph.json"])
}

/// Go `scanRoot`.
fn scan_root(stderr: Out<'_>) -> Result<String, Error> {
    Ok(scan_root_marked(stderr)?.0)
}

/// Go `scanRootMarked`: the source tree the resolved graph was built from, and whether it came
/// from a trusted absolute marker (not the out directory's parent fallback).
fn scan_root_marked(stderr: Out<'_>) -> Result<(String, bool), Error> {
    let out = out_dir();
    let base = dir(&out);
    let mut rec = read_root_marker(&join(&[&out, ROOT_FILE_NAME]));
    if rec.is_empty() {
        return Ok((base, false));
    }
    let is_abs_rec = is_abs(&rec);
    if !is_abs_rec {
        rec = join(&[&base, &rec]);
    }
    if !root_usable(&rec, &base) {
        w!(
            stderr,
            "warning: ignoring {ROOT_FILE_NAME} recording {} (not a directory containing the current directory, or outside the git work tree)\n",
            quote(rec.as_bytes())
        )?;
        return Ok((base, false));
    }
    Ok((rec, is_abs_rec))
}

/// Go `readRootMarker`: the recorded scan root, at most 4096 bytes read; `""` when missing.
pub(super) fn read_root_marker(path: &str) -> String {
    let Ok(f) = File::open(path) else {
        return String::new();
    };
    let mut b = Vec::new();
    if f.take(4096).read_to_end(&mut b).is_err() {
        return String::new();
    }
    let s = go_lossy(&b);
    let s = s.strip_prefix('\u{feff}').unwrap_or(&s);
    // A directory name can end in white space (#545): that exact one first.
    let line = s.strip_suffix('\n').unwrap_or(s);
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line != line.trim_end_matches(gostd::unicode::is_space) && Path::new(line).is_dir() {
        return line.to_string();
    }
    trim_space(s).to_string()
}

/// Go `rootUsable`: whether a recorded scan root may be trusted.
pub(super) fn root_usable(rec: &str, base: &str) -> bool {
    if !fs::metadata(rec).is_ok_and(|m| m.is_dir()) {
        return false;
    }
    if clean(rec) == clean(base) {
        return true;
    }
    let Ok(cwd) = getwd() else {
        return false;
    };
    // A marker shipped in a clone must not widen the scan above it.
    if let Some(top) = git_toplevel(&cwd) {
        let real = eval_symlinks(Path::new(rec)).map_or_else(|_| String::new(), |p| path_str(&p));
        if !rel(&top, &real).is_ok_and(|r| !escapes(&r)) {
            return false;
        }
    }
    rel(rec, &cwd).is_ok_and(|r| !escapes(&r))
}

/// Go `gitPath(root, "--show-toplevel")` (`maintenance.go:59`), `None` where Go errors.
fn git_toplevel(root: &str) -> Option<String> {
    let mut cmd = hardened_git(Path::new(root));
    cmd.args(["rev-parse", "--show-toplevel"]);
    let out = output_within(&mut cmd, GIT_TIMEOUT)
        .ok()
        .filter(|o| o.status.success())?;
    let mut p = trim_space(&go_lossy(&out.stdout)).to_string();
    if !is_abs(&p) {
        p = join(&[root, &p]);
    }
    abs(Path::new(&p)).ok().map(|p| path_str(&p))
}

/// Go `assembleStats`: how an assemble run used the cache. `warnings` are the
/// `  warning: skipped <file>` lines Go prints from its workers, in file order here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AssembleStats {
    pub parsed: i64,
    pub reused: i64,
    pub dropped: i64,
    pub warnings: Vec<String>,
}

/// Go `assemble`: one result per file in `files` order, re-parsing only files whose hash differs
/// from `prev` (`None`: Go's nil cache, a cold build, which parses the large files first).
/// `raw` is [`WalkReport::raw`]: the on-disk path of each non-UTF-8 name (D-008).
/// `workers` is Go's `runtime.NumCPU()` (R5).
pub(crate) fn assemble(
    root: &Path,
    files: &[String],
    raw: &HashMap<String, PathBuf>,
    prev: Option<&Cache>,
    prev_stat: &StatIndex,
    workers: usize,
) -> (Vec<ExtractResult>, Hashes, StatIndex, AssembleStats) {
    assemble_with(
        root,
        files,
        raw,
        prev,
        prev_stat,
        workers,
        &extract::file_from_bytes,
    )
}

/// One file's outcome in [`assemble_with`] (Go `slot`).
enum Slot {
    /// Not read: the warning line.
    Skipped(String),
    /// The cache entry, the stat entry, and whether the entry was reused.
    Done(Box<Entry>, StatEntry, bool),
}

/// Go `bigGate`: holds the large files back to [`BIG_IN_FLIGHT`] source bytes in flight.
#[derive(Default)]
struct BigGate {
    held: Mutex<usize>,
    free: Condvar,
}

impl BigGate {
    /// Go `bigGate.enter`; dropping the guard is `leave`.
    fn enter(&self, n: usize) -> BigHeld<'_> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        while *held > 0 && *held + n > BIG_IN_FLIGHT {
            held = self.free.wait(held).unwrap_or_else(PoisonError::into_inner);
        }
        *held += n;
        BigHeld(self, n)
    }
}

/// `n` bytes inside a [`BigGate`], released on drop (Go `bigGate.leave`).
struct BigHeld<'a>(&'a BigGate, usize);

impl Drop for BigHeld<'_> {
    fn drop(&mut self) {
        *self.0.held.lock().unwrap_or_else(PoisonError::into_inner) -= self.1;
        self.0.free.notify_all();
    }
}

/// Upstream `count_words`: the whitespace-separated words of a file, counted in place.
fn count_words(mut b: &[u8]) -> i64 {
    let (mut words, mut in_word) = (0, false);
    while !b.is_empty() {
        let (r, size) = gostd::utf8::decode_rune(b);
        b = &b[size..];
        let space = gostd::unicode::is_space(r);
        words += i64::from(!space && !in_word);
        in_word = !space;
    }
    words
}

/// Go `os.ReadFile` with Go's error text (`open <path>: ...` or `read <path>: ...`).
pub(super) fn read_file(p: &Path) -> io::Result<Vec<u8>> {
    let mut f = File::open(p).map_err(|e| crate::goerr::path_error("open", p, &e))?; // nosemgrep: rust.actix.path-traversal.tainted-path.tainted-path -- local CLI, the path is the caller's own argument
    let mut b = Vec::new();
    f.read_to_end(&mut b)
        .map_err(|e| crate::goerr::path_error("read", p, &e))?;
    Ok(b)
}

/// [`assemble`] with Go's `parseFile` given: `assemble` is this with `extract::file_from_bytes`.
///
/// Go's goroutines read two channels: the large files (buffered) and the rest (fed in file
/// order); worker 0 drains the large files first, the others the rest first. Here each lane is
/// a list with a shared cursor, and the workers are scoped threads of [`STACK_BYTES`]. The
/// results land by index, so they do not depend on `workers` (plan Review Focus 2).
pub(crate) fn assemble_with(
    root: &Path,
    files: &[String],
    raw: &HashMap<String, PathBuf>,
    prev: Option<&Cache>,
    prev_stat: &StatIndex,
    workers: usize,
    parse: &ParseFn<'_>,
) -> (Vec<ExtractResult>, Hashes, StatIndex, AssembleStats) {
    extract::set_scan(root, files);
    let workers = workers.min(files.len()).max(1);
    // Cold build only: an update parses few files and already stats each.
    let big = if prev.is_none() {
        large_first(root, files, raw)
    } else {
        Vec::new()
    };
    let mut is_big = vec![false; files.len()];
    for &i in &big {
        is_big[i] = true;
    }
    let rest: Vec<usize> = (0..files.len()).filter(|&i| !is_big[i]).collect();
    let lanes = [
        (&rest[..], AtomicUsize::new(0)),
        (&big[..], AtomicUsize::new(0)),
    ];
    let gate = BigGate::default();
    let root_s = path_str(root);
    let no_stat = StatEntry::default();

    let one = |i: usize| -> Slot {
        let key = &files[i];
        // D-008: a non-UTF-8 name is read through its raw path. Go keys both caches by the raw
        // name, which never equals the lossy key read back from JSON, so such a file misses.
        let raw_key = raw.get(key);
        let (ps, ps_ok) = match raw_key {
            Some(_) => (&no_stat, false),
            // An entry with no word count is read again, to count it.
            None => prev_stat
                .get(key)
                .map_or((&no_stat, false), |p| (p, p.words.is_some())),
        };
        let path = root.join(raw_key.map_or(Path::new(key), PathBuf::as_path));
        let Some((h, mut stat, src)) = cache::hash_file(&path, ps, ps_ok) else {
            return Slot::Skipped(format!("  warning: skipped {key}\n"));
        };
        // Counted from the bytes just read; a file the stat fastpath skipped keeps its count.
        if let Some(b) = &src {
            stat.words = Some(count_words(b));
        }
        // A XAML result also reads the C# files of its project (`xaml::deps_digest`).
        let deps = extract::deps_digest(key);
        let h = if deps.is_empty() {
            h
        } else {
            cache::hash_bytes(format!("{h}\n{deps}").as_bytes())
        };
        if raw_key.is_none()
            && let Some(e) = prev.and_then(|p| p.get(key))
            && e.hash == h
        {
            return Slot::Done(Box::new(e.clone()), stat, true);
        }
        // Not a cache hit, so it must parse. If the stat fastpath skipped the read, read now.
        let src = match src {
            Some(b) => b,
            None => match read_file(
                &raw_key.map_or_else(|| PathBuf::from(join(&[&root_s, key])), |r| root.join(r)),
            ) {
                Ok(b) => b,
                Err(e) => return Slot::Skipped(format!("  warning: skipped {key} ({e})\n")),
            },
        };
        let held = is_big[i].then(|| gate.enter(src.len()));
        let result = parse(key.as_str(), src.as_slice());
        drop(held);
        Slot::Done(Box::new(Entry { hash: h, result }), stat, false)
    };

    let mut slots: Vec<Option<Slot>> = (0..files.len()).map(|_| None).collect();
    thread::scope(|s| {
        let (one, lanes) = (&one, &lanes);
        let handles: Vec<_> = (0..workers)
            .map(|w| {
                // One worker starts on the large files while the rest start on the others; the
                // gate keeps their parsers from adding up side by side.
                let order = if w == 0 { [1, 0] } else { [0, 1] };
                thread::Builder::new()
                    .stack_size(STACK_BYTES)
                    .spawn_scoped(s, move || {
                        let mut done = Vec::new();
                        for l in order {
                            let (idx, next) = &lanes[l];
                            while let Some(&i) = idx.get(next.fetch_add(1, Ordering::Relaxed)) {
                                done.push((i, one(i)));
                            }
                        }
                        done
                    })
                    .unwrap_or_else(|e| panic!("start an assemble worker: {e}"))
            })
            .collect();
        for h in handles {
            for (i, slot) in joined(h.join()) {
                slots[i] = Some(slot);
            }
        }
    });

    // Room for the Cargo and manifest results: a growing vector holds its old block too (#764).
    let mut results = Vec::with_capacity(files.len() + 2);
    let mut new_cache = Hashes::new();
    let mut new_stat = StatIndex::new();
    let mut stats = AssembleStats::default();
    for (key, slot) in files.iter().zip(slots) {
        match slot {
            None => {}
            Some(Slot::Skipped(w)) => stats.warnings.push(w),
            Some(Slot::Done(entry, stat, reused)) => {
                new_cache.insert(key.clone(), (entry.hash, results.len()));
                results.push(entry.result);
                // Skip files hash_file could not stat (empty hash) so the index keeps only
                // entries that can match on a later run.
                if !stat.hash.is_empty() {
                    new_stat.insert(key.clone(), stat);
                }
                if reused {
                    stats.reused += 1;
                } else {
                    stats.parsed += 1;
                }
            }
        }
    }
    if let Some(prev) = prev {
        // Go's new cache holds a non-UTF-8 file under its raw name, so its lossy key is dropped.
        stats.dropped = prev
            .keys()
            .filter(|f| !new_cache.contains_key(*f) || raw.contains_key(*f))
            .count() as i64;
    }
    (results, new_cache, new_stat, stats)
}

/// Go `largeFirst`: the indexes of the files of [`BIG_FILE`] bytes or more, largest first.
pub(crate) fn large_first(
    root: &Path,
    files: &[String],
    raw: &HashMap<String, PathBuf>,
) -> Vec<usize> {
    // As cache.HashFile: more stat threads only add time in the kernel.
    const WORKERS: usize = 4;
    let mut sizes = vec![0u64; files.len()];
    thread::scope(|s| {
        let handles: Vec<_> = (0..WORKERS)
            .map(|w| {
                s.spawn(move || {
                    (w..files.len())
                        .step_by(WORKERS)
                        .map(|i| {
                            let f = raw
                                .get(&files[i])
                                .map_or(Path::new(&files[i]), PathBuf::as_path);
                            (i, fs::metadata(root.join(f)).map_or(0, |m| m.len()))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        for h in handles {
            for (i, n) in joined(h.join()) {
                sizes[i] = n;
            }
        }
    });
    let mut big: Vec<usize> = (0..files.len())
        .filter(|&i| sizes[i] >= BIG_FILE as u64)
        .collect();
    big.sort_by_key(|&i| std::cmp::Reverse(sizes[i]));
    big
}

/// Go `cacheStamp`: `cache::stamp(VERSION)` plus `-b<parse budget>`, and the declared languages:
/// the same bytes give other facts under another extractor.
pub(crate) fn cache_stamp() -> String {
    let mut stamp = format!("{}-b{}", cache::stamp(VERSION), ts::budget());
    for (ext, to) in langfamily::all_declared() {
        stamp.push_str(&format!("-l{ext}={to}"));
    }
    stamp
}

/// The cache encode of [`write_outputs`], running beside the build (Go's `saved` channel).
struct PendingCache(Option<JoinHandle<Result<(), cache::Error>>>);

impl PendingCache {
    /// Go `<-saved`.
    fn wait(&mut self) -> Result<(), Error> {
        match self.0.take() {
            Some(h) => joined(h.join()).map_err(msg),
            None => Ok(()),
        }
    }
}

/// One writer of the outputs at a time: the hooks' detached `update` overlaps a manual one, and
/// both use the one pending cache file (upstream watch.py flocks its rebuild). The lock is on the
/// directory, so it leaves no file, and ends when the result is dropped. `None` when there is no
/// directory yet. A file system with no locks writes unlocked.
pub(super) fn lock_out(out_dir: &str, stderr: Out<'_>) -> Result<Option<fs::File>, Error> {
    let Ok(dir) = fs::File::open(out_dir) else {
        return Ok(None);
    };
    if let Err(fs::TryLockError::WouldBlock) = dir.try_lock() {
        w!(
            stderr,
            "[graphify] waiting for another graphify process that is using {out_dir}\n"
        )?;
        WAITING.store(true, Ordering::Relaxed);
        let _ = dir.lock();
        WAITING.store(false, Ordering::Relaxed);
    }
    fsutil::remove_stale_temps(Path::new(out_dir));
    Ok(Some(dir))
}

/// [`lock_out`] that does not wait: `None` also when another process holds the lock.
fn try_lock_out(out_dir: &str) -> Option<fs::File> {
    let dir = fs::File::open(out_dir).ok()?;
    match dir.try_lock() {
        Err(fs::TryLockError::WouldBlock) => None,
        _ => {
            fsutil::remove_stale_temps(Path::new(out_dir));
            Some(dir)
        }
    }
}

/// Whether `dir` is still the directory at `path`: a lock on a removed one guards nothing.
fn still_at(dir: &fs::File, path: &str) -> bool {
    match (dir.metadata(), fs::metadata(path)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

/// The lock on the directory now at `out_dir`: `held`, else a new one.
pub(crate) fn lock_current(
    held: Option<fs::File>,
    out_dir: &str,
    stderr: Out<'_>,
) -> Result<Option<fs::File>, Error> {
    match held.filter(|dir| still_at(dir, out_dir)) {
        Some(dir) => Ok(Some(dir)),
        None => lock_out(out_dir, stderr),
    }
}

/// The graph and communities [`write_outputs`] wrote.
type Written = (Graph, BTreeMap<i64, Vec<Text>>);

/// Gives the free pages of the heap back to the kernel. The worker threads allocate the results
/// in their own glibc arenas, which the later stages do not reuse: without this call the peak RSS
/// of a build of a large corpus is up to 23% higher (#764).
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
fn trim_heap() {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> std::ffi::c_int;
    }
    // SAFETY: the declaration is that of glibc's `int malloc_trim(size_t)`, and this cfg is glibc
    // only. It takes no pointer, is thread-safe, and only releases memory that is already free.
    unsafe { malloc_trim(0) };
}

/// Only glibc has `malloc_trim`.
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn trim_heap() {}

/// Go `writeOutputs`: resolves `results` into a graph and writes graph.json, GRAPH_REPORT.md, the
/// cache and the stat sidecar under the out directory of `root`. A refused shrink is a warning
/// on `stderr` and `Ok(None)`, with nothing written. `workers` is the fan-out of the build (R5).
#[allow(clippy::too_many_arguments)] // Go's parameter list
pub(crate) fn write_outputs(
    root: &str,
    walk: &WalkReport,
    results: Vec<ExtractResult>,
    new_cache: Hashes,
    new_stat: StatIndex,
    sem: &SemanticOpts,
    force: bool,
    no_cluster: bool,
    // `--no-viz`: no graph.html, and ours is removed.
    no_viz: bool,
    knobs: Knobs,
    keep_cache: bool,
    flags: &str,
    workers: usize,
    // The [`lock_out`] the caller took before its scan, so an older scan cannot write last.
    held: Option<fs::File>,
    stdout: Out<'_>,
    stderr: Out<'_>,
) -> Result<Option<Written>, Error> {
    let files = &walk.files;
    let out_dir = sem.out_dir(root);
    fs::create_dir_all(&out_dir).map_err(|e| path_error("mkdir", Path::new(&out_dir), &e))?;
    // A first build has no directory before its scan, so it locks only here.
    let _lock = lock_current(held, &out_dir, stderr)?;
    let cache_path = join(&[&out_dir, cache::FILE_NAME]);
    let pending = format!("{cache_path}.pending");
    // Taken now: the cache encode below takes new_cache.
    let skipped = skipped_files(files, &new_cache);
    let mut over_budget = 0;
    let mut over_budget_dart = 0;
    let mut too_deep = 0;
    for r in &results {
        if r.over_budget {
            over_budget += 1;
            // D-482: the Dart limit is fixed, `GRAPHIFY_PARSE_BUDGET` does not lift it.
            if gostd::filepath::ext(&r.file).eq_ignore_ascii_case(".dart") {
                over_budget_dart += 1;
                w!(
                    stderr,
                    "  warning: skipped {} (unclosed brackets past the Dart extractor's fixed limit)\n",
                    r.file
                )?;
                continue;
            }
            if r.error_line > 0 {
                too_deep += 1;
                w!(
                    stderr,
                    "  warning: skipped {} (the code at line {} is more than {} levels deep)\n",
                    r.file,
                    r.error_line,
                    ts::MAX_DEPTH
                )?;
                continue;
            }
            w!(
                stderr,
                "  warning: skipped {} (parser made no progress, GRAPHIFY_PARSE_BUDGET={}; 0 turns the limit off)\n",
                r.file,
                ts::budget()
            )?;
        }
    }
    let partial: BTreeMap<String, (u32, usize)> = results
        .iter()
        .filter(|r| r.error_line > 0 && !r.over_budget)
        .map(|r| {
            let kept = r.nodes.len().saturating_sub(1);
            (r.file.clone(), (r.error_line, kept))
        })
        .collect();
    if !partial.is_empty() {
        let shown: Vec<String> = partial
            .iter()
            .take(5)
            .map(|(file, (line, kept))| match kept {
                0 => format!("{file} (error region at line {line}, no symbols extracted)"),
                n => format!("{file} (error region at line {line}, {n} symbol(s) extracted)"),
            })
            .collect();
        let more = match partial.len() {
            n @ 6.. => format!(" (+{} more)", n - 5),
            _ => String::new(),
        };
        w!(
            stderr,
            "  warning: {} file(s) had syntax errors and may be partially extracted: {}{more}\n",
            partial.len(),
            shown.join(", ")
        )?;
    }
    let manifests_read: Vec<String> = results
        .iter()
        .flat_map(|r| r.manifests_read.iter().cloned())
        .collect();
    let results = Arc::new(results);
    // The cache is encoded beside resolve, build and cluster; the file is only moved into place after
    // graph.json and the report are written, and a run that writes nothing drops it.
    let mut saved = PendingCache(if keep_cache {
        None
    } else {
        let (pending, results) = (pending.clone(), Arc::clone(&results));
        Some(thread::spawn(move || {
            let saved =
                cache::save_results(Path::new(&pending), &cache_stamp(), &new_cache, &results);
            // Where this outlasts resolve, the results are freed here, after the trim below.
            drop(results);
            trim_heap();
            saved
        }))
    });
    let (mut nodes, mut edges) = extract::resolve_parts(&results, files, workers);
    let embeds: Vec<_> = (results.iter())
        .flat_map(|r| r.md_refs.iter().filter(|m| m.embed).cloned())
        .collect();
    drop(results);
    trim_heap();
    let drop_cache = |saved: &mut PendingCache| {
        let _ = saved.wait();
        let _ = fs::remove_file(&pending);
    };
    let force = force || env_force();
    let graph_path = join(&[&out_dir, "graph.json"]);
    // The graph.json on disk, for the shrink guard and for the ids `update` (`sem.keep`) keeps.
    let labels_path = join(&[&out_dir, ".graphify_labels.json"]);
    let mut old = (!force || sem.keep || Path::new(&labels_path).exists())
        .then(|| export::read_shrink_guard(Path::new(&graph_path)))
        .flatten();
    // Upstream carries the hyperedges of files this run does not re-read semantically.
    let mut carried = export::read_hyperedges(Path::new(&graph_path));
    let mut hyper = Hyper::default();
    if let Some(guard) = &mut old {
        guard.docs = walk.docs.iter().cloned().collect();
    }
    // Before `enrich`, which writes the semantic cache.
    let protected = super::backup::protected(&out_dir);
    if sem.enabled {
        let ext;
        (ext, hyper) = match enrich(
            root,
            &walk.raw,
            &walk.docs,
            extract::join(nodes, edges),
            sem,
            stdout,
            stderr,
        ) {
            Ok(out) => out,
            Err(e) => {
                drop_cache(&mut saved);
                return Err(e);
            }
        };
        (nodes, edges) = (vec![ext.nodes], vec![ext.edges]);
    } else if sem.keep {
        let ext;
        let joined = extract::join(nodes, edges);
        (ext, hyper) = semantic_keep(root, &walk.raw, &walk.docs, joined, &out_dir);
        (nodes, edges) = (vec![ext.nodes], vec![ext.edges]);
    }
    // #1015: the image nodes exist only now.
    extract::bind_embeds(&embeds, &nodes, &mut edges);
    // Only the semantic layer makes nodes that dedup may fold (D-471). `update` replays it from
    // the cache, so it folds it as `build --semantic` did.
    let mut folded = HashMap::new();
    if (sem.enabled || sem.keep) && !sem.no_dedup {
        let exact;
        (folded, exact) = graph::dedup(&mut nodes, &mut edges);
        if !folded.is_empty() {
            let counts: Vec<String> = [(exact, "exact"), (folded.len() - exact, "fuzzy")]
                .iter()
                .filter(|(n, _)| *n > 0)
                .map(|(n, pass)| format!("{n} {pass}"))
                .collect();
            w!(
                stdout,
                "[graphify] Deduplicated {} node(s) ({}).\n",
                folded.len(),
                counts.join(", ")
            )?;
        }
    }
    let mut g = graph::build_parts(nodes, edges, workers);
    g.unclassified = walk.skipped_exts.clone();
    g.over_budget = over_budget;
    g.over_budget_dart = over_budget_dart;
    g.too_deep = too_deep;
    g.partial = partial;
    carried.retain(|h| {
        let source = export::hyperedge_source(h);
        source.is_empty()
            || (!hyper.sources.contains(source)
                && !export::walk_excluded(&[&walk.ignored, &walk.pruned], source)
                // The walk lists a sensitive file as neither ignored nor collected.
                && !detect::is_sensitive(source)
                && Path::new(root).join(source).is_file())
    });
    graph::remap_members(&mut carried, &hyper.respelled);
    carried.append(&mut hyper.hyperedges);
    graph::remap_members(&mut carried, &hyper.salted);
    graph::remap_members(&mut carried, &folded);
    g.set_hyperedges(carried);
    // --no-cluster writes the raw extraction: every node lands with no community.
    let communities = if no_cluster {
        BTreeMap::new()
    } else {
        let mut communities = cluster::cluster_with(&g, knobs);
        // Upstream `watch.py`: `update` keeps the community ids it had; `extract` does not.
        if sem.keep
            && let Some(old) = &old
        {
            communities = cluster::remap_to_previous(&communities, &old.communities());
        }
        communities
    };
    // As after resolve: the threads of build and cluster keep their free pages (#764).
    trim_heap();
    let commit = git_head(Path::new(root));

    // Anti-shrink guard first, before any output is written: on a refused shrink every output
    // is left as it is, so graphify-out stays consistent.
    if !force
        && let Some(guard) = &old
        // `files`: one processed this run (a skipped one is refused first) may lose every node.
        && let Err(e) = guard.check(
            &g,
            &skipped,
            root,
            &[&walk.ignored, &walk.pruned, files, &manifests_read],
        )
    {
        drop_cache(&mut saved);
        // A shrink/unverifiable refusal is a fail-safe, not a build failure.
        return match e {
            export::Error::GraphShrink(_) | export::Error::GraphUnverifiable(_) => {
                w!(stderr, "[graphify] WARNING: {e}\n")?;
                Ok(None)
            }
            e => Err(msg(e)),
        };
    }
    // The report only reads the graph, so it is made while graph.json is encoded.
    let (mut res, md) = thread::scope(|s| {
        let md = thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(s, || {
                let corpus = report::Corpus {
                    files: files.len(),
                    words: new_stat.values().filter_map(|e| e.words).sum::<i64>() as usize,
                    unclassified: walk.unclassified.clone(),
                    unclassified_warning: walk.unclassified_warning(),
                    ..Default::default()
                };
                report::generate_excluding(
                    &g,
                    &communities,
                    root,
                    &commit,
                    &corpus,
                    knobs.exclude_hubs,
                )
            })
            .unwrap_or_else(|e| panic!("start the report thread: {e}"));
        let res = export::to_json(
            &g,
            &communities,
            Path::new(&graph_path),
            &commit,
            true,
            workers,
            |next| super::backup::before_replace(&out_dir, protected, next, stdout, stderr),
        )
        .map_err(msg);
        (res, joined(md.join()))
    });
    let json_sig = sig_of(Path::new(&graph_path));
    let md = md + &crate::reflect::report_section(Path::new(&graph_path), Path::new(root));
    let report_path = join(&[&out_dir, "GRAPH_REPORT.md"]);
    if res.is_ok() {
        res = fsutil::write_file_atomic(Path::new(&report_path), md.as_bytes(), 0o644).map_err(msg);
    }
    let report_sig = sig_of(Path::new(&report_path));
    if let Err(e) = saved.wait()
        && res.is_ok()
    {
        res = Err(e);
    }
    if res.is_ok() && !keep_cache {
        res = fs::rename(&pending, &cache_path).map_err(|e| {
            msg(crate::goerr::link_error(
                "rename",
                Path::new(&pending),
                Path::new(&cache_path),
                &e,
            ))
        });
    }
    if let Err(e) = res {
        let _ = fs::remove_file(&pending);
        return Err(e);
    }
    // A changed output means another run raced this one. Over-budget warnings must repeat each
    // update.
    let out = (!sem.enabled
        && sem.out.is_none()
        && over_budget == 0
        && sig_of(Path::new(&graph_path)) == json_sig
        && sig_of(Path::new(&report_path)) == report_sig)
        .then(|| Output {
            fp: out_fp(root, walk, &commit, flags),
            nodes: g.num_nodes() as i64,
            edges: g.num_edges() as i64,
            communities: communities.len() as i64,
            commit: commit.clone(),
        });
    if let Some(old) = old.as_ref().filter(|_| !no_cluster) {
        prune_labels(&labels_path, &old.communities(), &communities, stderr)?;
    }
    // Still under the lock. No page shows a graph with no community. Before the stat sidecar: a
    // run stopped here is not current, so the next one renders again.
    let html = !no_cluster && !no_viz;
    let mem = Some((&g, &communities));
    super::pages::refresh(&out_dir, html, !no_cluster, false, mem, stderr)?;
    cache::save_stat(
        Path::new(&join(&[&out_dir, cache::STAT_FILE_NAME])),
        &cache_stamp(),
        &new_stat,
        out.as_ref(),
    )
    .map_err(msg)?;
    // Record the scanned tree, absolute, so `update` from a subdirectory (or with a relocated
    // GRAPHIFY_OUT) refreshes this graph.
    let abs_root = abs(Path::new(root)).map_or_else(|_| root.to_string(), |p| path_str(&p));
    let marker = join(&[&out_dir, ROOT_FILE_NAME]);
    // Atomic: a link committed as the marker is replaced, not written through.
    fsutil::write_file_atomic(
        Path::new(&marker),
        format!("{abs_root}\n").as_bytes(),
        0o644,
    )
    .map_err(|e| path_error("open", Path::new(&marker), &e))?;
    // D-493: only a semantic run that read every note settles what `watch` flagged.
    // An unread document has no node, or no note, so `hyper.failed` cannot see it.
    let unread = || {
        !walk.walk_errors.is_empty()
            || files
                .iter()
                .filter(|f| detect::is_document(f))
                .chain(&walk.docs)
                .any(|f| {
                    let rel = walk.raw.get(f).map_or(Path::new(f), PathBuf::as_path);
                    // A shortcut the opt-out leaves unread waits for no run.
                    rel != Path::new(NOT_EXPORTED)
                        && fs::File::open(Path::new(root).join(rel)).is_err()
                })
    };
    if sem.enabled && !hyper.failed && !unread() {
        // A link is removed, not followed; with no flag there is nothing to do.
        let _ = fs::remove_file(needs_update_path(Path::new(
            sem.out.as_deref().unwrap_or(root),
        )));
    }
    Ok(Some((g, communities)))
}

/// Go `envForce`: `GRAPHIFY_FORCE` set to 1, true or yes (any case, spaces trimmed).
pub(super) fn env_force() -> bool {
    matches!(
        gostd::strings::to_lower(trim_space(&getenv("GRAPHIFY_FORCE"))).as_str(),
        "1" | "true" | "yes"
    )
}

/// Go `skippedFiles`: the files of the walk with no entry in `new_cache` (they failed to process
/// this run).
fn skipped_files(files: &[String], new_cache: &Hashes) -> BTreeSet<String> {
    files
        .iter()
        .filter(|f| !new_cache.contains_key(*f))
        .cloned()
        .collect()
}

/// Go `warnWalkReport`: a warning per unreadable directory, and a note counting the files with
/// no extractor.
/// `scope` is the scope of the walk.
fn warn_walk_report(rep: &WalkReport, scope: &Scope, stderr: Out<'_>) -> Result<(), Error> {
    let declared = langfamily::all_declared();
    if !declared.is_empty() {
        let shown: Vec<String> = (declared.iter())
            .map(|(ext, to)| format!("{} -> {to}", ext.escape_debug()))
            .collect();
        w!(
            stderr,
            "[graphify] language overrides (.graphifyrc): {}\n",
            shown.join(", ")
        )?;
    }
    for we in &rep.walk_errors {
        w!(
            stderr,
            "[graphify] WARNING: could not scan {we}; its files are missing from this run's enumeration.\n"
        )?;
    }
    if rep.skipped > 0 {
        w!(
            stderr,
            "[graphify] note: {} file(s) skipped (no extractor for their type).\n",
            rep.skipped
        )?;
    }
    if let Some(warning) = rep.unclassified_warning() {
        w!(stderr, "[graphify] warning: {warning}\n")?;
    }
    if !rep.ignored.is_empty() {
        let mut ignored: Vec<&str> = rep.ignored.iter().map(String::as_str).collect();
        ignored.sort();
        let shown: Vec<String> = ignored.iter().take(3).map(|p| format!("'{p}'")).collect();
        let more = match ignored.len() {
            0..=3 => String::new(),
            n => format!(" (+{} more)", n - 3),
        };
        let rules = match (scope.no_gitignore, scope.excludes.is_empty()) {
            (false, true) => ".gitignore and .graphifyignore",
            (false, false) => ".gitignore, .graphifyignore and the saved --exclude patterns",
            (true, true) => ".graphifyignore",
            (true, false) => ".graphifyignore and the saved --exclude patterns",
        };
        w!(
            stderr,
            "[graphify] {} path(s) ignored by ignore rules (pruned directories count once): {}{more}\n[graphify] Review {rules} if source is missing.\n",
            ignored.len(),
            shown.join(", ")
        )?;
    }
    Ok(())
}

/// The end of a `build` or `update` whose write was refused: exit 1, as upstream.
fn not_written(out_dir: &str, stderr: Out<'_>) -> Result<(), Error> {
    let graph = join(&[out_dir, "graph.json"]);
    w!(
        stderr,
        "graphify: graph.json not written; {graph} is unchanged\n"
    )?;
    Err(Error::Exit(1))
}

/// The error of a walk that found nothing.
fn no_files(root: &str) -> Error {
    Error::Msg(format!("no supported source files found under {root}"))
}

/// Go `cmdBuild`: `build [path] [--cargo] [--no-manifests] [--force] [--no-cluster]
/// [--no-dedup] [--semantic --backend X] [--resolution X] [--exclude-hubs P]`, and upstream's
/// `[--exclude PATTERN]... [--no-gitignore] [--out DIR]`.
pub fn cmd_build(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    cmd_build_with(args, workers(), stdout, stderr)
}

/// [`cmd_build`] with the worker count given (`cmd_build` passes `available_parallelism`), so a
/// test can build with 1 and with n workers (R5, Go's GOMAXPROCS tests).
pub(crate) fn cmd_build_with(
    args: &[OsString],
    workers: usize,
    stdout: Out<'_>,
    stderr: Out<'_>,
) -> Result<(), Error> {
    reject_update_args("build", args, stderr)?;
    let opts = parse_build_opts(args)?;
    let root = &opts.root;
    let sem = opts.semantic_opts();
    let out_dir = sem.out_dir(root);
    // As in `build_worktree`: no write where a link committed in DIR points.
    if let Some(d) = &opts.out
        && !is_abs(&env_out())
        && let Some(link) = link_out_to(d, &out_dir)
    {
        return Err(Error::Msg(format!(
            "not building {out_dir}: {} is a link that leaves {d}",
            path_str(&link)
        )));
    }
    let held = lock_out(&out_dir, stderr)?;
    activate_languages(root, stderr)?;
    // A given list replaces the saved one, as upstream.
    let mut scope = read_scope(&out_dir);
    scope.no_gitignore |= opts.no_gitignore;
    if !opts.excludes.is_empty() {
        scope.excludes.clone_from(&opts.excludes);
    }
    let mut rep = detect::collect_files_in_scope(Path::new(root), workers, &scope).map_err(msg)?;
    // Held to the end: the notes of the shortcuts are read from it.
    let _exports = if opts.semantic {
        let google = opts.google_workspace || google_env();
        let (docs, raw) = (&mut rep.docs, &mut rep.raw);
        let exports = export_google(root, &out_dir, google, docs, raw, stderr)?;
        rep.count_docs_as_read();
        exports
    } else {
        settle_google(&out_dir, google_env(), &mut rep.docs);
        None
    };
    let files = &rep.files;
    warn_walk_report(&rep, &scope, stderr)?;
    if files.is_empty() && !(opts.semantic && !rep.docs.is_empty()) {
        return Err(no_files(root));
    }
    write_scope(&out_dir, &opts)?;
    let mut manifests = start_manifests(root, opts.no_manifests, &scope);
    let (mut results, new_cache, new_stat, stats) = assemble(
        Path::new(root),
        files,
        &rep.raw,
        None,
        &StatIndex::new(),
        workers,
    );
    for w in &stats.warnings {
        w!(stderr, "{w}")?;
    }
    if opts.cargo {
        results = with_cargo(root, results, &scope)?;
    }
    let results = manifests.append(results)?;
    let flags = out_flags(
        opts.no_manifests,
        opts.cargo,
        opts.no_cluster,
        opts.no_dedup,
        opts.knobs,
        &results,
    );
    let Some((g, communities)) = write_outputs(
        root,
        &rep,
        results,
        new_cache,
        new_stat,
        &sem,
        opts.force,
        opts.no_cluster,
        opts.no_viz,
        opts.knobs,
        false,
        &flags,
        workers,
        held,
        stdout,
        stderr,
    )?
    else {
        return not_written(&out_dir, stderr);
    };
    w!(
        stdout,
        "built graph: {} files · {} nodes · {} edges · {} communities → {}\n",
        files.len(),
        g.num_nodes(),
        g.num_edges(),
        communities.len(),
        out_dir
    )
}

/// Go `buildOpts`: the parsed build/update arguments.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct BuildOpts {
    pub root: String,
    /// An explicit path argument was given (vs the `.` default).
    pub root_set: bool,
    pub cargo: bool,
    pub no_manifests: bool,
    pub semantic: bool,
    pub backend: String,
    /// `--max-concurrency`, for `--semantic`.
    pub max_concurrency: Option<usize>,
    /// `--google-workspace`: the `.gdoc`, `.gsheet` and `.gslides` shortcuts are exported.
    pub google_workspace: bool,
    pub force: bool,
    pub no_cluster: bool,
    pub no_dedup: bool,
    pub no_viz: bool,
    pub knobs: Knobs,
    /// `--exclude`, one pattern each.
    pub excludes: Vec<String>,
    pub no_gitignore: bool,
    /// `--code-only` of `build`: no model call, and the semantic layer stays (D-1290).
    pub code_only: bool,
    /// `--out` (`--output`).
    pub out: Option<String>,
}

/// The value of `--resolution` or `--exclude-hubs` (`flag`) into `knobs`.
fn set_knob(knobs: &mut Knobs, flag: &str, v: &str) -> Result<(), &'static str> {
    let n = v.parse::<f64>().unwrap_or(f64::NAN);
    if flag == "--resolution" {
        if !(n.is_finite() && n > 0.0) {
            return Err("--resolution must be a number above 0");
        }
        knobs.resolution = Some(n);
    } else {
        // Upstream takes a float percentile; analyze::god_nodes takes Go's int (#410).
        if !(n.fract() == 0.0 && (1.0..=100.0).contains(&n)) {
            return Err("--exclude-hubs must be a whole percentile, 1-100");
        }
        knobs.exclude_hubs = n as i64;
    }
    Ok(())
}

/// The flag and the value of `--exclude`, `--out` or `--output` at `args[*i]`; `None` in the pair
/// when the value is missing. `*i` moves past a separate value.
fn scope_flag<'a>(args: &'a [String], i: &mut usize) -> Option<(&'a str, Option<&'a str>)> {
    let (flag, v) = match args[*i].split_once('=') {
        Some((f, v)) => (f, Some(v)),
        None => (args[*i].as_str(), None),
    };
    if !matches!(flag, "--exclude" | "--out" | "--output") {
        return None;
    }
    let v = v.or_else(|| {
        *i += 1;
        args.get(*i).map(String::as_str)
    });
    Some((flag, v))
}

/// `--resolution` or `--exclude-hubs` at `args[*i]`, as `--flag V` or `--flag=V`: the flag and
/// its value (`""` when missing), `*i` moved past a separate value.
fn knob_flag<'a>(args: &'a [String], i: &mut usize) -> Option<(&'a str, &'a str)> {
    let (flag, v) = match args[*i].split_once('=') {
        Some((f, v)) => (f, Some(v)),
        None => (args[*i].as_str(), None),
    };
    if !matches!(flag, "--resolution" | "--exclude-hubs") {
        return None;
    }
    let v = v.unwrap_or_else(|| {
        *i += 1;
        args.get(*i).map_or("", String::as_str)
    });
    Some((flag, v))
}

impl BuildOpts {
    /// Go `buildOpts.semanticOpts`.
    fn semantic_opts(&self) -> SemanticOpts {
        SemanticOpts {
            enabled: self.semantic,
            backend: self.backend.clone(),
            keep: self.code_only,
            no_dedup: self.no_dedup,
            out: self.out.clone(),
            max_concurrency: self.max_concurrency,
        }
    }
}

/// Go `parseBuildOpts` returning both of Go's values: the options parsed so far and the error.
fn parse_build_opts_partial(args: &[OsString]) -> (BuildOpts, Option<Error>) {
    let args = strs(args);
    let mut opts = BuildOpts {
        root: ".".to_string(),
        ..BuildOpts::default()
    };
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if let Some((flag, v)) = knob_flag(&args, &mut i) {
            if let Err(e) = set_knob(&mut opts.knobs, flag, v) {
                return (opts, Some(Error::Msg(e.to_string())));
            }
            i += 1;
            continue;
        }
        if let Some((flag, v)) = scope_flag(&args, &mut i) {
            let Some(v) = v.filter(|v| !v.is_empty()) else {
                return (opts, Some(Error::Msg(format!("{flag} requires a value"))));
            };
            if flag == "--exclude" {
                opts.excludes.push(v.to_string());
            } else {
                opts.out = Some(v.to_string());
            }
            i += 1;
            continue;
        }
        match a {
            "--no-gitignore" => opts.no_gitignore = true,
            "--code-only" => opts.code_only = true,
            "--cargo" => opts.cargo = true,
            "--no-manifests" => opts.no_manifests = true,
            "--force" => opts.force = true,
            "--no-cluster" => opts.no_cluster = true,
            "--no-dedup" => opts.no_dedup = true,
            "--no-viz" => opts.no_viz = true,
            "--semantic" => opts.semantic = true,
            "--google-workspace" => opts.google_workspace = true,
            _ if a == "--max-concurrency" || a.starts_with("--max-concurrency=") => {
                let v = match a.split_once('=') {
                    Some((_, v)) => Some(v),
                    None => {
                        i += 1;
                        args.get(i).map(String::as_str)
                    }
                };
                // Upstream `max(1, n)`.
                let Some(n) = v.and_then(|v| v.parse::<i64>().ok()) else {
                    let e = "--max-concurrency requires an integer (e.g. --max-concurrency 4)";
                    return (opts, Some(Error::Msg(e.to_string())));
                };
                opts.max_concurrency = Some(n.max(1) as usize);
            }
            "--backend" => {
                let Some(v) = args.get(i + 1) else {
                    let e = "--backend requires a value (e.g. --backend bedrock)";
                    return (opts, Some(Error::Msg(e.to_string())));
                };
                opts.backend = v.clone();
                i += 1;
            }
            _ => {
                if let Some(v) = a.strip_prefix("--backend=") {
                    opts.backend = v.to_string();
                } else {
                    opts.root = a.to_string();
                    opts.root_set = true;
                }
            }
        }
        i += 1;
    }
    if opts.semantic && opts.backend.is_empty() {
        let e = "--semantic requires an explicit --backend (e.g. --backend bedrock)";
        return (opts, Some(Error::Msg(e.to_string())));
    }
    if opts.code_only && opts.semantic {
        let e = "--code-only cannot be used with --semantic";
        return (opts, Some(Error::Msg(e.to_string())));
    }
    if opts.google_workspace && !opts.semantic {
        let e = "--google-workspace requires --semantic";
        return (opts, Some(Error::Msg(e.to_string())));
    }
    (opts, None)
}

/// Go `parseBuildOpts`: `--semantic` without `--backend` is an error.
pub(crate) fn parse_build_opts(args: &[OsString]) -> Result<BuildOpts, Error> {
    match parse_build_opts_partial(args) {
        (_, Some(e)) => Err(e),
        (opts, None) => Ok(opts),
    }
}

/// Go `parseBuildArgs`: `(root, cargo, no_manifests, force, no_cluster)`.
#[allow(dead_code)] // as in Go, only its test (`cargo_test.go`) calls it
pub(crate) fn parse_build_args(args: &[OsString]) -> (String, bool, bool, bool, bool) {
    let (o, _) = parse_build_opts_partial(args);
    (o.root, o.cargo, o.no_manifests, o.force, o.no_cluster)
}

/// Go `withCargo`: the Cargo pass's result appended to `results`.
fn with_cargo(
    root: &str,
    mut results: Vec<ExtractResult>,
    scope: &Scope,
) -> Result<Vec<ExtractResult>, Error> {
    results.push(extract::introspect_cargo_in(Path::new(root), scope).map_err(msg)?);
    Ok(results)
}

/// Go `startManifests`: the package-manifest pass, on a thread while the caller parses; `None`
/// with `--no-manifests`.
struct Manifests {
    run: Option<JoinHandle<Result<ExtractResult, String>>>,
    done: Option<Result<ExtractResult, String>>,
}

fn start_manifests(root: &str, skip: bool, scope: &Scope) -> Manifests {
    let (root, scope) = (root.to_string(), scope.clone());
    let run = (!skip).then(|| {
        spawn_big(move || {
            let root = Path::new(&root);
            let files = detect::collect_manifests_in(root, &scope).map_err(|e| e.to_string())?;
            Ok(extract::introspect_manifests(root, &files))
        })
    });
    Manifests { run, done: None }
}

impl Manifests {
    /// The func Go's `startManifests` returns: waits for the pass and appends its result. It
    /// may be called more than once (`update`'s no-change check, then the full path).
    fn append(&mut self, mut results: Vec<ExtractResult>) -> Result<Vec<ExtractResult>, Error> {
        if let Some(h) = self.run.take() {
            self.done = Some(joined(h.join()));
        }
        match &self.done {
            None => Ok(results),
            Some(Ok(r)) => {
                results.push(r.clone());
                Ok(results)
            }
            Some(Err(e)) => Err(Error::Msg(e.clone())),
        }
    }
}

/// D-243: whether scanning `root` can replace the graph in `GRAPHIFY_OUT`: `root` owns that
/// directory, an absolute `.graphify_root` names it or a directory inside it, or an indexed
/// file is unchanged there. Names alone never count.
fn is_graph_tree(out: &str, root: &str) -> bool {
    let Ok(here) = fs::canonicalize(root) else {
        return true; // the walk reports it
    };
    let rec = read_root_marker(&join(&[out, ROOT_FILE_NAME]));
    if is_abs(&rec) && fs::canonicalize(&rec).is_ok_and(|r| r.starts_with(&here)) {
        return true;
    }
    // Resolved before its parent is taken: `..`, `.` and a symlink are not where they look.
    // A relative value with `..` can also resolve alike from `root` and the cwd yet lie
    // outside `root`.
    let owns = fs::canonicalize(clean(out)).is_ok_and(|o| {
        o.parent() == Some(here.as_path())
            || !is_abs(out)
                && o != here
                && o.starts_with(&here)
                && fs::canonicalize(join(&[root, out])).is_ok_and(|r| r == o)
    });
    if owns {
        return true;
    }
    cache::load_stat_any(Path::new(&join(&[out, cache::STAT_FILE_NAME])))
        .iter()
        .any(|(f, e)| {
            let p = here.join(f);
            e.size > 0
                && fs::metadata(&p).is_ok_and(|m| m.is_file() && m.len() == e.size as u64)
                && cache::hash_file(&p, &StatEntry::default(), false)
                    .is_some_and(|(h, now, _)| h == e.hash && now.mtime_ns == e.mtime_ns)
        })
}

/// Go `updateRoot`: the tree `update` really scans (`watch` polls the same root).
pub(crate) fn update_root(
    root: &str,
    root_set: bool,
    force: bool,
    stderr: Out<'_>,
) -> Result<String, Error> {
    let picked = pick_root(root, root_set, stderr)?;
    // D-243: scan roots can share `GRAPHIFY_OUT`, and a wrong one would delete its graph.
    let out = env_out();
    if force
        || out.is_empty()
        || fs::metadata(join(&[&out, "graph.json"])).is_err()
        || is_graph_tree(&out, &picked)
    {
        return Ok(picked);
    }
    let scanned = abs(Path::new(&picked)).map_or_else(|_| picked.clone(), |p| path_str(&p));
    Err(Error::Msg(format!(
        "cannot tell that {} was built from {scanned} ({ROOT_FILE_NAME} records {}); nothing was written. Run `graphify build <root of that tree>` once, or pass --force to replace it with the graph of {scanned}",
        join(&[&out, "graph.json"]),
        quote(read_root_marker(&join(&[&out, ROOT_FILE_NAME])).as_bytes()),
    )))
}

/// The root Go picks, before the D-243 check.
fn pick_root(root: &str, root_set: bool, stderr: Out<'_>) -> Result<String, Error> {
    if !root_set {
        // No explicit target: update the graph the read commands would load.
        let sr = scan_root(stderr)?;
        // Build titles the cwd ".", so update does too.
        if getwd().is_ok_and(|wd| clean(&sr) == wd) {
            return Ok(".".to_string());
        }
        return Ok(sr);
    }
    // A mistyped path must not update or build the tree around it.
    if !root.is_empty() && !Path::new(root).exists() {
        w!(stderr, "error: path not found: {root}\n")?;
        return Err(Error::Exit(1));
    }
    // With no graph yet, a file must not build the tree around it (D-310).
    if !Path::new(root).is_dir() && fs::metadata(default_graph_path()).is_err() {
        return Ok(root.to_string());
    }
    if fs::metadata(join(&[root, "graphify-out", "graph.json"])).is_err() {
        // An explicit path inside the recorded scan root must not fork a partial graph or
        // shrink the repo one.
        let (mut sr, marked) = scan_root_marked(stderr)?;
        // With GRAPHIFY_OUT the parent fallback is not a scan root.
        if !env_out().is_empty() && !marked {
            sr = root.to_string();
        }
        // D-385: a path outside the cwd's graph takes the graph of its own tree (#613).
        if env_out().is_empty()
            && Path::new(root).is_dir()
            && let Ok(a) = abs(Path::new(root))
            && let a = physical_in_worktree(path_str(&a))
            && (fs::metadata(default_graph_path()).is_err()
                || rel(&sr, &a).is_ok_and(|r| escapes(&r)))
            && let Some(t) = graphed_above(&a)
        {
            return Ok(t);
        }
        // D-310: a linked worktree below the scan root is another checkout, not a part of it.
        // It takes its own graph above `root`, else the one `build` would make; with neither, the
        // scan root holds the worktree (a bare repository's layout) and is updated as before.
        if let Ok(a) = abs(Path::new(root))
            && let a = physical_in_worktree(path_str(&a))
            && let Some((top, _)) = linked_top(&a)
            && rel(&sr, &top).is_ok_and(|r| r != "." && !escapes(&r))
            && let Some(t) = std::iter::successors(Some(a.clone()), |d| (*d != top).then(|| dir(d)))
                .find(|d| fs::metadata(join(&[d, "graphify-out", "graph.json"])).is_ok())
                .or_else(|| worktree_root(&a))
        {
            return Ok(if t == a { root.to_string() } else { t });
        }
        if let Ok(a) = abs(Path::new(root))
            && let Ok(r) = rel(&sr, &physical_in_worktree(path_str(&a)))
            && !escapes(&r)
        {
            // The scan root itself keeps the title build gave it.
            return Ok(if r == "." { root.to_string() } else { sr });
        }
    }
    Ok(root.to_string())
}

/// The nearest directory above `d` with a graph, in the same git repository: the walk ends at
/// the first directory, `d` included, that holds `.git`.
fn graphed_above(d: &str) -> Option<String> {
    let mut d = d.to_string();
    while fs::symlink_metadata(join(&[&d, ".git"])).is_err() {
        let parent = dir(&d);
        if parent == d {
            break;
        }
        d = parent;
        if fs::metadata(join(&[&d, "graphify-out", "graph.json"])).is_ok() {
            return Some(d);
        }
    }
    None
}

/// Upstream `update` (cli.py:2779-2797): an unknown option or a second path exits 2 (#412);
/// Go takes either as the root. The `build` flags Go's update accepts stay valid, and `build`
/// is held to the same (#570, D-323).
fn reject_update_args(cmd: &str, args: &[OsString], stderr: Out<'_>) -> Result<(), Error> {
    let args = strs(args);
    let mut paths = 0;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if let Some((flag, v)) = knob_flag(&args, &mut i) {
            // Checked here: `update` drops the errors of its option parse.
            if let Err(e) = set_knob(&mut Knobs::default(), flag, v) {
                w!(stderr, "error: {e}\n")?;
                return Err(Error::Exit(2));
            }
            i += 1;
            continue;
        }
        if cmd == "build"
            && (a == "--no-gitignore"
                || a == "--google-workspace"
                || a == "--code-only"
                || scope_flag(&args, &mut i).is_some())
        {
            i += 1;
            continue;
        }
        match a {
            // #842: `update` replays the semantic cache and calls no model. Taking the flags
            // and exiting 0 reads as a stage that ran.
            _ if cmd == "update"
                && (a == "--semantic" || a == "--backend" || a.starts_with("--backend=")) =>
            {
                let why = "update runs no semantic stage; use `graphify build --semantic`";
                w!(stderr, "error: unknown update option: {a} ({why})\n")?;
                return Err(Error::Exit(2));
            }
            "--cargo" | "--no-manifests" | "--force" | "--no-cluster" | "--no-dedup"
            | "--semantic" | "--no-viz" => {}
            "--backend" => i += 1,
            _ if a.starts_with("--backend=") => {}
            "--max-concurrency" if cmd != "update" => i += 1,
            _ if cmd != "update" && a.starts_with("--max-concurrency=") => {}
            _ if a.starts_with('-') => {
                // D-664: the scope flags are for `build`, as upstream.
                let hint = match a.split('=').next().unwrap_or_default() {
                    "--exclude" | "--no-gitignore" => {
                        " (`graphify build` takes it, and update keeps it)"
                    }
                    "--out" | "--output" => " (set GRAPHIFY_OUT to the output directory)",
                    _ => "",
                };
                w!(stderr, "error: unknown {cmd} option: {a}{hint}\n")?;
                return Err(Error::Exit(2));
            }
            _ => paths += 1,
        }
        if paths > 1 {
            w!(stderr, "error: {cmd} accepts at most one path argument\n")?;
            return Err(Error::Exit(2));
        }
        i += 1;
    }
    Ok(())
}

/// Go `cmdUpdate`: `update [path]` with the `build` flags.
pub fn cmd_update(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let workers = workers();
    // `--history` is update's own: taken out before the options that `build` shares.
    let history = args.iter().any(|a| a == "--history");
    let args: Vec<OsString> = args.iter().filter(|a| *a != "--history").cloned().collect();
    let args = args.as_slice();
    reject_update_args("update", args, stderr)?;
    let (opts, _) = parse_build_opts_partial(args);
    let (cargo, no_manifests, force, no_cluster, no_dedup) = (
        opts.cargo,
        opts.no_manifests,
        opts.force,
        opts.no_cluster,
        opts.no_dedup,
    );
    let root = update_root(&opts.root, opts.root_set, force || env_force(), stderr)?;
    let out_dir = out_dir_for(&root);
    let rec = read_root_marker(&join(&[&out_dir, ROOT_FILE_NAME]));
    // The tree around the output is not the one `build --out` read.
    if !(force || env_force())
        && matches!(
            read_build_config(&out_dir).get("out"),
            Some(Value::Bool(true))
        )
        && !same_path(&rec, &root)
    {
        return Err(Error::Msg(format!(
            "{out_dir} holds the graph of {}, written by `build --out`; nothing was written. Run `graphify build` with that path and --out again, or `graphify update` with that path and GRAPHIFY_OUT set to {out_dir}",
            quote(rec.as_bytes())
        )));
    }
    activate_languages(&root, stderr)?;
    // Does not wait here: a run with nothing to write needs no lock.
    let mut held = try_lock_out(&out_dir);
    let (mut manifests, rep, scope) = loop {
        let scope = read_scope(&out_dir);
        // Started here so the walk and the cache load hide it.
        let check = start_stat_check(&root, !cargo && !force && !env_force(), workers);
        let mut manifests = start_manifests(&root, no_manifests, &scope);
        let mut rep =
            detect::collect_files_in_scope(Path::new(&root), workers, &scope).map_err(msg)?;
        settle_google(&out_dir, google_env(), &mut rep.docs);
        let files = &rep.files;
        // A tree of documents only is updated when there is a layer to keep. With a graph and a
        // complete walk, an empty tree empties it; the shrink guard still decides.
        if files.is_empty()
            && !(!rep.docs.is_empty() && has_layer(&out_dir))
            && !(rep.walk_errors.is_empty()
                && fs::metadata(join(&[&out_dir, "graph.json"])).is_ok())
        {
            warn_walk_report(&rep, &scope, stderr)?;
            return Err(no_files(&root));
        }
        let (prev_stat, out) = check.map(|h| joined(h.join())).unwrap_or_default();
        if let Some(out) = &out
            && same_files(files, &prev_stat)
            // Fall through on a manifest error: the full path reports it.
            && let Ok(mres) = manifests.append(Vec::new())
            && let flags = out_flags(no_manifests, cargo, no_cluster, no_dedup, opts.knobs, &mres)
            && (outputs_current(&root, &rep, out, &flags)
                // this one writes, so only under the lock
                || (held.as_ref().is_some_and(|d| still_at(d, &out_dir))
                    // The call-flow page names the commit too.
                    && move_commit(&root, &rep, out, &prev_stat, &flags, || {
                        super::pages::callflow_pages(&out_dir, !no_cluster, stderr).is_ok()
                    })))
        {
            warn_walk_report(&rep, &scope, stderr)?;
            // Only under the lock: without it another writer is at work, and makes the page.
            if held.as_ref().is_some_and(|d| still_at(d, &out_dir)) {
                if opts.no_viz {
                    super::pages::graph_page(&out_dir, false, false, None, stderr)?;
                } else if !no_cluster {
                    super::pages::unchanged(&out_dir, out.nodes, out.communities, stderr)?;
                }
            }
            w!(
                stdout,
                "updated graph: {} files (0 reparsed, {} reused, 0 removed) · {} nodes · {} edges · {} communities → {}\n",
                files.len(),
                files.len(),
                out.nodes,
                out.edges,
                out.communities,
                out_dir
            )?;
            if history {
                drop(held);
                super::history::add_build(&root, &out_dir, stdout, stderr)?;
            }
            return Ok(());
        }
        // Something to write: wait for the other writer, then scan again, so that an older scan
        // cannot write last.
        if held.is_none() {
            held = lock_out(&out_dir, stderr)?;
            if held.is_some() {
                continue;
            }
        }
        warn_walk_report(&rep, &scope, stderr)?;
        break (manifests, rep, scope);
    };
    let files = &rep.files;
    let cache_path = join(&[&out_dir, cache::FILE_NAME]);
    let mut prev = Some(cache::load(Path::new(&cache_path), &cache_stamp(), workers));
    if cache::stale(Path::new(&cache_path), &cache_stamp()) {
        w!(
            stderr,
            "[graphify] note: the cache was written by another graphify version or with other settings; rebuilding it once.\n"
        )?;
    }
    let stat_path = join(&[&out_dir, cache::STAT_FILE_NAME]);
    let mut prev_stat = cache::load_stat(Path::new(&stat_path), &cache_stamp());
    // --force / GRAPHIFY_FORCE means a full re-scan: drop the caches so every file is re-read
    // and re-parsed.
    if force || env_force() {
        (prev, prev_stat) = (None, StatIndex::new());
    }
    let (mut results, new_cache, new_stat, stats) = assemble(
        Path::new(&root),
        files,
        &rep.raw,
        prev.as_ref(),
        &prev_stat,
        workers,
    );
    for w in &stats.warnings {
        w!(stderr, "{w}")?;
    }
    if cargo {
        results = with_cargo(&root, results, &scope)?;
    }
    let results = manifests.append(results)?;
    // Nothing parsed and nothing dropped: every entry came from the cache file and the file has
    // no other, so encoding it again would write the same.
    let keep_cache = prev.is_some() && stats.parsed == 0 && stats.dropped == 0;
    drop(prev);
    let flags = out_flags(
        no_manifests,
        cargo,
        no_cluster,
        no_dedup,
        opts.knobs,
        &results,
    );
    let Some((g, communities)) = write_outputs(
        &root,
        &rep,
        results,
        new_cache,
        new_stat,
        &SemanticOpts {
            keep: true,
            no_dedup,
            ..SemanticOpts::default()
        },
        force,
        no_cluster,
        opts.no_viz,
        opts.knobs,
        keep_cache,
        &flags,
        workers,
        held,
        stdout,
        stderr,
    )?
    else {
        return not_written(&out_dir_for(&root), stderr);
    };
    w!(
        stdout,
        "updated graph: {} files ({} reparsed, {} reused, {} removed) · {} nodes · {} edges · {} communities → {}\n",
        files.len(),
        stats.parsed,
        stats.reused,
        stats.dropped,
        g.num_nodes(),
        g.num_edges(),
        communities.len(),
        out_dir_for(&root)
    )?;
    if history {
        super::history::add_build(&root, &out_dir_for(&root), stdout, stderr)?;
    }
    Ok(())
}

/// The nodes and links of a graph.json as the model has them, weights included.
#[derive(Default)]
pub(crate) struct StoredGraph {
    pub(crate) nodes: Vec<crate::model::Node>,
    pub(crate) links: Option<Vec<crate::model::Edge>>,
    /// The older name of `links`; [`StoredGraph::read`] parses it into an absent `links`.
    edges: gostd::json::RawMessage,
}

gostd::json_fields!(decode StoredGraph, "cli.storedGraph", {
    nodes => "nodes",
    links => "links",
    edges => "edges" omitempty,
});

impl StoredGraph {
    pub(crate) fn read(data: &[u8]) -> Result<Self, gostd::json::Error> {
        let mut g: Self = export::decode_graph(data)?;
        if g.links.is_none() {
            g.links = query::edges_list(&g.edges)?;
        }
        Ok(g)
    }
}

/// Upstream `cluster-only` (cli.py, without its LLM labels):
/// `cluster-only [path] [--graph path] [--resolution X] [--exclude-hubs P]` clusters graph.json
/// again and keeps the community ids it had (#1027).
pub fn cmd_cluster_only(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let args = strs(args);
    let (mut root, mut graph, mut knobs) = (None, None, Knobs::default());
    let (mut i, mut no_viz, mut no_hulls) = (0, false, false);
    while i < args.len() {
        let a = args[i].as_str();
        if let Some((flag, v)) = knob_flag(&args, &mut i) {
            set_knob(&mut knobs, flag, v).map_err(msg)?;
        } else if let (Some(v), "--graph") = (args.get(i + 1), a) {
            graph = Some(v.clone());
            i += 1;
        } else if let Some(v) = a.strip_prefix("--graph=") {
            graph = Some(v.to_string());
        } else if a == "--no-viz" {
            no_viz = true;
        } else if a == "--no-hulls" {
            no_hulls = true;
        } else if a == "--no-label" {
            // Upstream's switch for what this command never does.
        } else if a.starts_with('-') || root.is_some() {
            w!(
                stderr,
                "usage: graphify cluster-only [path] [--graph path] [--resolution X] [--exclude-hubs P] [--no-viz] [--no-hulls]\n"
            )?;
            return Err(Error::Exit(2));
        } else {
            root = Some(a.to_string());
        }
        i += 1;
    }
    let root = root.unwrap_or_else(|| ".".to_string());
    // Upstream: beside a `--graph` inside an out directory of the configured name (#1747), else
    // under `path`.
    let own = out_dir_for(&root);
    let out_dir = match &graph {
        Some(g) if Path::new(&dir(g)).file_name() == Path::new(&own).file_name() => dir(g),
        _ => own,
    };
    let graph = graph.unwrap_or_else(|| join(&[&out_dir, "graph.json"]));
    if fs::metadata(&graph).is_err() {
        return Err(Error::Msg(format!(
            "no graph found at {graph}; run graphify build first"
        )));
    }
    fs::create_dir_all(&out_dir).map_err(|e| path_error("mkdir", Path::new(&out_dir), &e))?;
    // The one-writer lock of `write_outputs`.
    let _lock = lock_out(&out_dir, stderr)?;
    activate_languages(&root, stderr)?;
    let old = query_load(&graph)?;
    let data = fs::read(&graph).map_err(|e| path_error("open", Path::new(&graph), &e))?;
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data);
    let stored = StoredGraph::read(data).map_err(msg)?;
    let doc: gostd::json::Value = gostd::json::unmarshal(data).map_err(msg)?;
    let mut g = Graph::new();
    for n in stored.nodes {
        g.add_node(n);
    }
    for e in stored.links.unwrap_or_default() {
        g.add_edge(e);
    }
    g.unclassified = old.attrs.unclassified_exts.clone();
    g.set_hyperedges(export::read_hyperedges(Path::new(&graph)));
    let mut communities = cluster::cluster_with(&g, knobs);
    let previous: BTreeMap<String, i64> = old
        .nodes
        .iter()
        .filter_map(|n| Some((n.id.clone(), n.community?)))
        .collect();
    if !previous.is_empty() {
        communities = cluster::remap_to_previous(&communities, &previous);
    }
    let commit = &old.built_at_commit;
    // As upstream: cluster-only walks no file.
    let corpus = report::Corpus {
        warning: Some("cluster-only mode — file stats not available"),
        ..Default::default()
    };
    let md =
        report::generate_excluding(&g, &communities, &root, commit, &corpus, knobs.exclude_hubs);
    let graph_path = join(&[&out_dir, "graph.json"]);
    // Upstream #479: a smaller `--graph` never replaces a larger graph.json. Before the copy:
    // a refused run must leave the last one.
    export::guard_no_shrink(Path::new(&graph_path), g.num_nodes()).map_err(msg)?;
    let protected = super::backup::protected(&out_dir);
    export::write_communities(doc, &g, &communities, Path::new(&graph_path), |next| {
        super::backup::before_replace(&out_dir, protected, next, stdout, stderr);
    })
    .map_err(msg)?;
    let md = md + &crate::reflect::report_section(Path::new(&graph_path), Path::new(&root));
    let report_path = join(&[&out_dir, "GRAPH_REPORT.md"]);
    fsutil::write_file_atomic(Path::new(&report_path), md.as_bytes(), 0o644).map_err(msg)?;
    let labels_path = join(&[&out_dir, ".graphify_labels.json"]);
    prune_labels(&labels_path, &previous, &communities, stderr)?;
    super::pages::refresh(&out_dir, !no_viz, true, no_hulls, None, stderr)?;
    w!(
        stdout,
        "re-clustered graph: {} nodes · {} edges · {} communities → {out_dir}\n",
        g.num_nodes(),
        g.num_edges(),
        communities.len()
    )
}

/// #911: drops the names of communities that changed from the default labels file.
fn prune_labels(
    labels: &str,
    old: &BTreeMap<String, i64>,
    new: &BTreeMap<i64, Vec<crate::model::Text>>,
    stderr: Out<'_>,
) -> Result<(), Error> {
    match export::prune_labels(Path::new(labels), old, new) {
        Ok(0) => Ok(()),
        Ok(n) => w!(
            stderr,
            "[graphify] removed {n} name(s) of changed communities from {labels}\n"
        ),
        Err(e) => w!(
            stderr,
            "[graphify] WARNING: {labels} was not checked: {e}\n"
        ),
    }
}

/// Go `query.Load`.
fn query_load(path: &str) -> Result<query::Graph, Error> {
    query::load(Path::new(path)).map_err(msg)
}

/// Go `locOf`.
fn loc_of(n: &query::Node) -> String {
    if n.source_file.is_empty() {
        return "(external)".to_string();
    }
    format!("{} {}", n.source_file, n.source_location)
}

/// Go `json.NewEncoder(os.Stdout)` with `SetIndent("", "  ")`, then `Encode(v)`.
pub(super) fn encode_indented(stdout: Out<'_>, v: &impl gostd::json::Marshal) -> Result<(), Error> {
    let mut buf = Vec::new();
    let mut enc = gostd::json::Encoder::new(&mut buf);
    enc.set_indent("", "  ");
    enc.encode(v).map_err(msg)?;
    // The encoder writes valid UTF-8.
    w!(stdout, "{}", go_lossy(&buf))
}

/// Exit code of a lookup refusal: 3 ambiguous, 4 no match (graphify-rs-0td.17, upstream
/// `EXIT_AMBIGUOUS` and `EXIT_NOT_FOUND`). A refusal that is not one of these is `None`.
fn refusal(e: &query::Error) -> Option<i32> {
    match e {
        query::Error::Ambiguous(_) | query::Error::SameNode(_) => Some(3),
        query::Error::Other(s) if s.starts_with("no node matching") => Some(4),
        _ => None,
    }
}

/// `e` as a command error: a refusal prints `graphify: <e>` and exits 3 or 4, anything else is
/// the usual exit 1.
pub(super) fn lookup_err(e: query::Error, stderr: Out<'_>) -> Error {
    let Some(code) = refusal(&e) else {
        return msg(e);
    };
    match w!(stderr, "graphify: {e}\n") {
        Err(e) => e,
        Ok(()) => Error::Exit(code),
    }
}

/// Go `cmdQuery`: `query <pattern> [--no-docs] [--no-tests]` (`run` checks an argument is
/// there). The flags may come before the pattern; any other `--flag` is an error. No match exits 4.
pub fn cmd_query(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let (mut docs, mut tests) = (None, None);
    let (mut pattern, mut rev) = (None, None);
    let mut flags = true;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let a = go_lossy(a.as_encoded_bytes());
        match a.as_str() {
            // `--` ends the flags: a pattern may start with `--`
            "--" if flags => flags = false,
            "--ref" if flags => {
                let v = it.next().map(|v| go_lossy(v.as_encoded_bytes()));
                rev = Some(v.ok_or_else(|| Error::Msg("--ref needs a value".to_string()))?);
            }
            "--no-docs" if flags => docs = Some(false),
            "--docs" if flags => docs = Some(true),
            "--no-tests" if flags => tests = Some(false),
            "--tests" if flags => tests = Some(true),
            _ if flags && a.starts_with("--") => {
                return Err(Error::Msg(format!("unknown flag {a}")));
            }
            _ if pattern.is_none() => pattern = Some(a),
            _ => {}
        }
    }
    let Some(pattern) = pattern else {
        w!(
            stderr,
            "usage: graphify query <pattern> [--no-docs] [--no-tests]\n"
        )?;
        return Err(Error::Exit(2));
    };
    let current = default_graph_path();
    // D-310: a bad pattern stops here, before a worktree build.
    Regexp::compile(&format!("(?i){pattern}")).map_err(msg)?;
    if rev.is_none() {
        ensure_graph(&current, &[], stderr)?;
    }
    let filter = Filter::load(&current, docs, tests, stderr)?;
    let path = match &rev {
        Some(r) => super::lookup::ref_graph_path(r, stderr)?,
        None => current,
    };
    let g = load_graph_at(path)?;
    let matches = query::query_where(&g, &pattern, &|n| filter.keep(n)).map_err(msg)?;
    if matches.is_empty() {
        w!(stdout, "no matches\n")?;
        if !filter.is_all() {
            let all = query::query_where(&g, &pattern, &|_| true).map_err(msg)?;
            if !all.is_empty() {
                w!(
                    stdout,
                    "note: {} match(es) hidden by --no-docs, --no-tests or .graphifyrc; pass --docs or --tests to show them\n",
                    all.len()
                )?;
            }
        }
        return Err(Error::Exit(4));
    }
    for m in &matches {
        w!(stdout, "{:<40} {}\n", m.label, m.location)?;
    }
    Ok(())
}

/// Go `strconv.Atoi` of a `--budget` value: a positive integer.
fn ask_budget(s: &str) -> Result<i64, Error> {
    let n = atoi(s).map_err(|_| Error::Msg("--budget must be an integer".to_string()))?;
    if n <= 0 {
        return Err(Error::Msg(
            "--budget must be a positive integer".to_string(),
        ));
    }
    Ok(n)
}

/// Defaults from the graph root's `.graphifyrc` (upstream `rcfile.load_graphifyrc`):
/// for `ask`, `query_budget`, `query_depth` (1-6) and `demote_docs` (alias `query_demote_docs`);
/// for `export html`, `viz_hulls`. A bad line drops the whole file with a warning, as upstream; other keys are ignored.
#[derive(Default)]
pub(super) struct AskRc {
    budget: Option<i64>,
    depth: Option<i64>,
    demote_docs: Option<bool>,
    /// `export html`: whether the page starts with the hyperedges drawn.
    pub(super) viz_hulls: Option<bool>,
    /// The `GRAPHIFY_VIZ_NODE_LIMIT` that `hook install` puts in the hooks.
    pub(super) viz_node_limit: Option<usize>,
    /// `language.<ext>=`: a lowercased extension and the one its files are read as.
    languages: BTreeMap<String, &'static str>,
}

/// Upstream `paths.graph_root_for`: an absolute `.graphify_root` marker beside the graph that
/// names an existing directory, else the graph's directory minus a trailing relative
/// `GRAPHIFY_OUT` (default `graphify-out`), else the graph's own directory.
pub(super) fn graph_root_for(graph_path: &str) -> String {
    let gdir = dir(graph_path);
    let rec = read_root_marker(&join(&[&gdir, ROOT_FILE_NAME]));
    if is_abs(&rec)
        && let Ok(r) = fs::canonicalize(&rec)
        && r.is_dir()
    {
        return path_str(&r);
    }
    let mut out = env_out();
    if out.is_empty() {
        out = "graphify-out".to_string();
    }
    let parts: Vec<&str> = out
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    if !parts.is_empty() && !is_abs(&out) && !parts.contains(&"..") {
        let mut root = gdir.clone();
        for want in parts.iter().rev() {
            if root.rsplit('/').next() != Some(want) {
                return gdir;
            }
            root = dir(&root);
        }
        return root;
    }
    gdir
}

/// [`ask_rc`] of the root of the graph at `graph_path`; a file it cannot read is a warning.
pub(super) fn rc_for(graph_path: &str, stderr: Out<'_>) -> AskRc {
    let rc_path = join(&[&graph_root_for(graph_path), ".graphifyrc"]);
    ask_rc(&rc_path).unwrap_or_else(|e| {
        let _ = w!(
            stderr,
            "warning: ignoring project settings in {rc_path}: {e}\n"
        );
        AskRc::default()
    })
}

/// The text of the `.graphifyrc` at `path`, "" when there is none. The repository may not be the
/// user's own: a link out of it is not read, as the warnings quote the line at fault.
pub(super) fn read_rc(path: &str) -> Result<String, String> {
    // A FIFO must not hold up the build.
    if !Path::new(path).is_file() {
        return Ok(String::new());
    }
    if fs::canonicalize(path)
        .is_ok_and(|p| !fs::canonicalize(dir(path)).is_ok_and(|root| p.starts_with(root)))
    {
        return Err(format!("{path} is a link that leaves the project"));
    }
    Ok(fs::read(path).map_or_else(|_| String::new(), |b| go_lossy(&b)))
}

pub(super) fn ask_rc(path: &str) -> Result<AskRc, String> {
    let mut rc = AskRc::default();
    let text = read_rc(path)?;
    let (mut demote, mut alias) = (None, None);
    for (n, raw) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = trim_space(raw);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            return Err(format!(
                "Invalid line {} in {path}: {raw:?} (expected key=value)",
                n + 1
            ));
        };
        let (key, val) = (trim_space(key), trim_space(val));
        let bad = |want: &str| {
            format!(
                "Invalid {key} in {path} at line {}: {val:?}. Must be {want}.",
                n + 1
            )
        };
        match key {
            // Only `hook install` and `hook status` use it; a bad value counts as for them.
            "viz_node_limit" => match super::pages::node_limit(val) {
                Some((false, v)) => rc.viz_node_limit = Some(v),
                _ => return Err(bad("a non-negative integer")),
            },
            "query_budget" => match val.parse::<i64>() {
                Ok(v) if v > 0 => rc.budget = Some(v),
                _ => return Err(bad("a positive integer")),
            },
            "query_depth" => match val.parse::<i64>() {
                Ok(v) if (1..=6).contains(&v) => rc.depth = Some(v),
                _ => return Err(bad("an integer from 1 to 6")),
            },
            "demote_docs" | "query_demote_docs" | "viz_hulls" => {
                let v = match val.to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" | "on" => true,
                    "false" | "0" | "no" | "off" => false,
                    _ => return Err(bad("true or false")),
                };
                match key {
                    "demote_docs" => demote = Some(v),
                    "viz_hulls" => rc.viz_hulls = Some(v),
                    _ => alias = Some(v),
                }
            }
            _ => {
                let Some(ext) = key.strip_prefix("language.").map(trim_space) else {
                    continue;
                };
                if ext.is_empty() || ext.contains(gostd::unicode::is_space) {
                    return Err(format!(
                        "Invalid language key in {path} at line {}: {key:?} (expected language.<ext>=<language>)",
                        n + 1
                    ));
                }
                let to = detect::parse_language(val)
                    .map_err(|e| format!("Invalid {key:?} in {path} at line {}: {e}", n + 1))?;
                let ext = gostd::strings::to_lower(ext);
                let dot = if ext.starts_with('.') { "" } else { "." };
                rc.languages.insert(format!("{dot}{ext}"), to);
            }
        }
    }
    rc.demote_docs = demote.or(alias);
    Ok(rc)
}

fn ask_depth(s: &str) -> Result<i64, Error> {
    match atoi(s) {
        Ok(n) if (1..=6).contains(&n) => Ok(n),
        _ => Err(Error::Msg(
            "--depth must be an integer from 1 to 6".to_string(),
        )),
    }
}

/// Go `cmdAsk`: `ask "<question>" [--dfs] [--budget N] [--depth N] [--context REL] [--seed X]...
/// [--no-tests] [--exclude REGEX]... [--graph path]`. `--no-tests` and `--exclude` (a regex on a
/// node's source file) drop the nodes before seeding and traversal, as upstream `query`. Any other flag is ignored, as Go and upstream do.
///
/// The flags may come before the question (#564; Go and upstream take the first argument as the
/// question). `--` ends them. A flag `ask` does not know before a question, or no question at
/// all, is the usage; an unknown flag that is alone stays the question.
pub fn cmd_ask(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    const USAGE: &str = r#"usage: graphify ask "<question>" [--dfs] [--budget N] [--depth N] [--context call|import|REL] [--seed X]... [--no-tests] [--exclude REGEX]... [--graph path]"#;
    let args = strs(args);
    // One word, up to any `=`: `--depth flag parsing` is a question.
    let is_flag = |a: &str| {
        let name = a.split('=').next().unwrap_or(a);
        name.starts_with('-') && !name.contains(gostd::unicode::is_space)
    };
    let mut question = args.first().filter(|a| !is_flag(a));
    let mut unknown = None;
    let (mut dfs, mut budget, mut relations, mut seeds) = (false, None, Vec::new(), Vec::new());
    let (mut depth, mut demote_docs) = (None, None);
    let (mut no_tests, mut exclusions) = (false, Vec::new());
    let mut graph_path = default_graph_path();
    let rest = &args[usize::from(question.is_some())..];
    let mut i = 0;
    while i < rest.len() {
        let a = rest[i].as_str();
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v)),
            _ => (a, None),
        };
        if a == "--dfs" {
            dfs = true;
        } else if a == "--no-tests" {
            no_tests = true;
        } else if flag == "--exclude" {
            let pat = match inline {
                Some(v) => v.to_string(),
                None if i + 1 < rest.len() && !rest[i + 1].starts_with("--") => {
                    i += 1;
                    rest[i].clone()
                }
                None => String::new(),
            };
            if pat.is_empty() {
                return Err(Error::Msg(
                    "--exclude needs a source path regex".to_string(),
                ));
            }
            exclusions.push(
                Regexp::compile(&pat)
                    .map_err(|e| Error::Msg(format!("invalid --exclude regex: {e}")))?,
            );
        } else if matches!(a, "--no-doc-demotion" | "--no-demote-docs") {
            demote_docs = Some(false);
        } else if matches!(a, "--demote-docs" | "--doc-demotion") {
            demote_docs = Some(true);
        } else if matches!(
            flag,
            "--budget" | "--depth" | "--context" | "--seed" | "--graph"
        ) {
            let v = match inline {
                Some(v) => Some(v.to_string()),
                None if i + 1 < rest.len() => {
                    i += 1;
                    Some(rest[i].clone())
                }
                None => None,
            };
            match (flag, v) {
                ("--seed", None) => {
                    return Err(Error::Msg(
                        "--seed needs a value (node id, label or file path)".to_string(),
                    ));
                }
                // as Go and upstream: a flag with no value, and any other flag, is ignored
                (_, None) => {}
                ("--budget", Some(v)) => budget = Some(ask_budget(&v)?),
                ("--depth", Some(v)) => depth = Some(ask_depth(&v)?),
                ("--context", Some(v)) => relations.push(v),
                ("--seed", Some(v)) => seeds.push(v),
                (_, Some(v)) => graph_path = v,
            }
        } else if question.is_none() {
            if a == "--" {
                i += 1;
                question = rest.get(i);
            } else if is_flag(a) {
                unknown = unknown.or(Some(&rest[i]));
            } else {
                question = Some(&rest[i]);
            }
            if let (Some(_), Some(u)) = (question, unknown) {
                return Err(Error::Msg(format!("unknown flag {u}\n{USAGE}")));
            }
        }
        i += 1;
    }
    let Some(question) = question.or(unknown.filter(|u| args.first() == Some(*u))) else {
        return Err(Error::Msg(USAGE.to_string()));
    };
    if graph_path != default_graph_path() {
        graph_path = safe_graph_path(&graph_path)?;
    }
    ensure_graph(&graph_path, &[], stderr)?;
    let mut g = query_load(&graph_path)?;
    if no_tests || !exclusions.is_empty() {
        g = g.without_nodes(|n| {
            let src = n.source_file.replace('\\', "/");
            (no_tests && super::lookup::is_test_path(&src))
                || exclusions.iter().any(|x| x.match_string(&src))
        });
    }
    let rc = rc_for(&graph_path, stderr);
    let depth = depth.or(rc.depth).unwrap_or(2);
    let budget = budget.or(rc.budget).unwrap_or(2000);
    let demote_docs = demote_docs.or(rc.demote_docs).unwrap_or(true);
    let started = Instant::now();
    let out = query::ask_cli(
        &g,
        question,
        dfs,
        depth,
        budget,
        &relations,
        &seeds,
        demote_docs,
    )
    .map_err(|e| lookup_err(e, stderr))?;
    // Upstream names the graph and its size first (#435, serve.py:2132): relative under the
    // cwd, absolute otherwise.
    let shown = match (abs(Path::new(&graph_path)), getwd()) {
        (Ok(a), Ok(wd)) => {
            let a = path_str(&a);
            rel(&wd, &a).ok().filter(|r| !escapes(r)).unwrap_or(a)
        }
        _ => graph_path.clone(),
    };
    let graph = format!("Graph: {shown} ({} nodes) | Traversal: ", g.nodes.len());
    let out = out.replacen("Traversal: ", &graph, 1);
    let mut extra = querylog::traversal(dfs, depth, budget, started);
    extra.push(("demote_docs", Value::Bool(demote_docs)));
    if !seeds.is_empty() {
        let seeds = seeds.iter().cloned().map(Value::String).collect();
        extra.push(("seeds", Value::Array(seeds)));
    }
    let corpus = Path::new(&graph_path);
    querylog::log_query("query", question, corpus, Some(&out), None, extra);
    w!(stdout, "{out}\n")?;
    if out == "No matching nodes found." || out.starts_with(query::NO_SEED_MATCH) {
        return Err(Error::Exit(4));
    }
    Ok(())
}

/// A graph path typed on the command line (`--graph`, `diff`, `validate`): any regular file, as
/// upstream (D-600); `query_load` applies the size cap. No MCP client's path comes here.
fn safe_graph_path(path: &str) -> Result<String, Error> {
    let abs = abs(Path::new(path)).map_or_else(|_| path.to_string(), |p| path_str(&p));
    if !fs::metadata(&abs).is_ok_and(|m| m.is_file()) {
        return Err(Error::Msg(format!("graph file not found: {abs}")));
    }
    Ok(abs)
}

/// Go `cmdExplain`: `explain <node> [--graph path]`.
pub fn cmd_explain(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let mut args = strs(args);
    let n = args.len();
    args.retain(|a| a != "--all");
    let all = args.len() != n;
    let (positionals, graph_path) = parse_graph_flag(args);
    if positionals.len() != 1 {
        return Err(Error::Msg(
            "usage: graphify explain <node> [--all] [--graph path]".to_string(),
        ));
    }
    ensure_graph(&graph_path, &positionals, stderr)?;
    let g = load_graph_at(graph_path)?;
    let ex = query::explain(&g, &positionals[0]).map_err(|e| lookup_err(e, stderr))?;
    w!(
        stdout,
        "{}  [{}]\n  {}\n",
        ex.node.label,
        ex.node.file_type,
        loc_of(&ex.node)
    )?;
    if let Some((file, loc)) = ex.node.definition() {
        w!(stdout, "  defined in {file} {loc}\n")?;
    }
    if let Some(line) = crate::reflect::explain_line(&g.path, &ex.node.id) {
        w!(stdout, "{line}\n")?;
    }
    // D-383: upstream's header fields.
    let n = &ex.node;
    w!(stdout, "  ID: {}\n", security::sanitize_label(&n.id))?;
    let community = match n.community {
        _ if !n.community_name.is_empty() => security::sanitize_label(&n.community_name),
        Some(c) => c.to_string(),
        None => String::new(),
    };
    if !community.is_empty() {
        w!(stdout, "  Community: {community}\n")?;
    }
    w!(stdout, "  Degree: {}\n", ex.neighbors.len())?;
    for line in if all {
        explain_lines_cap(&ex.neighbors, usize::MAX)
    } else {
        explain_lines(&ex.neighbors)
    } {
        w!(stdout, "{line}\n")?;
    }
    let (q, n) = (&positionals[0], ex.neighbors.len());
    querylog::log_query("explain", q, &g.path, None, Some(n), Vec::new());
    Ok(())
}

/// Go `explainConnCap`: how many connections `explain` lists in full.
pub(crate) const EXPLAIN_CONN_CAP: usize = 20;

/// Go `explainFileCap`: how many (direction, file) groups `explain` lists.
const EXPLAIN_FILE_CAP: usize = 20;

/// Go `explainLines`: the first [`EXPLAIN_CONN_CAP`] neighbours in full, then the rest folded
/// into (direction, source file) counts (`main.go:976-1016`).
pub(crate) fn explain_lines(nbrs: &[query::Neighbor]) -> Vec<String> {
    explain_lines_cap(nbrs, EXPLAIN_CONN_CAP)
}

/// [`explain_lines`] with the full-connection cap `cap` (`--all` is `usize::MAX`).
fn explain_lines_cap(nbrs: &[query::Neighbor], cap: usize) -> Vec<String> {
    if nbrs.is_empty() {
        return vec!["  (no connections)".to_string()];
    }
    let (head, tail) = nbrs.split_at(nbrs.len().min(cap));
    let mut out: Vec<String> = head
        .iter()
        .map(|n| {
            let conf = if n.confidence.is_empty() {
                String::new()
            } else {
                format!(" [{}]", n.confidence)
            };
            format!(
                "  {} {:<12} {:<32} {}{conf}",
                n.direction, n.relation, n.label, n.location
            )
        })
        .collect();
    if tail.is_empty() {
        return out;
    }
    let mut counts: BTreeMap<(&str, &str), i64> = BTreeMap::new();
    for n in tail {
        let file = if n.file.is_empty() {
            "(unknown file)"
        } else {
            n.file.as_str()
        };
        *counts.entry((n.direction.as_str(), file)).or_default() += 1;
    }
    let mut keys: Vec<(&str, &str)> = counts.keys().copied().collect();
    gostd::sort::slice(&mut keys, |a, b| {
        if counts[a] != counts[b] {
            return counts[a] > counts[b];
        }
        if a.1 != b.1 {
            return a.1 < b.1;
        }
        a.0 < b.0
    });
    out.push(format!(
        "  ... {} more connections (--all lists all {}). Grouped by file:",
        tail.len(),
        nbrs.len()
    ));
    let shown = &keys[..keys.len().min(EXPLAIN_FILE_CAP)];
    for k in shown {
        out.push(format!("    {} {:<48} {}", k.0, k.1, counts[k]));
    }
    let rest = keys.len() - shown.len();
    if rest > 0 {
        out.push(format!("    ... and {rest} more files"));
    }
    out
}

/// Go `modelOf` (`serve.go:113`): a `model::Graph` of the loaded graph.json, for
/// `analyze::god_nodes`.
pub(super) fn model_of(g: &query::Graph) -> Graph {
    let mut m = Graph::new();
    for n in &g.nodes {
        m.add_node(crate::model::Node {
            id: (&n.id).into(),
            label: (&n.label).into(),
            file_type: (&n.file_type).into(),
            source_file: (&n.source_file).into(),
            source_location: (&n.source_location).into(),
            ..Default::default()
        });
    }
    for l in &g.links {
        let mut e = crate::model::Edge {
            source: (&l.source).into(),
            target: (&l.target).into(),
            relation: crate::model::rel(&l.relation),
            confidence: crate::model::conf(&l.confidence),
            ..Default::default()
        };
        e.set_type_only(l.type_only);
        e.set_deferred(l.deferred);
        e.context = crate::model::context_of(&l.context);
        m.add_edge(e);
    }
    m
}

/// Go `cmdPath`: `path <from> <to> [--undirected] [--graph path]`.
pub fn cmd_path(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let mut args = strs(args);
    let n = args.len();
    args.retain(|a| a != "--undirected");
    let undirected = args.len() != n;
    // Upstream (#414, cli.py:2555-2578): --directed is the default; with --undirected it is an
    // error.
    let m = args.len();
    args.retain(|a| a != "--directed");
    if undirected && args.len() != m {
        let e = "--directed and --undirected are mutually exclusive";
        return Err(Error::Msg(e.to_string()));
    }
    let (positionals, graph_path) = parse_graph_flag(args);
    if positionals.len() != 2 {
        return Err(Error::Msg(
            "usage: graphify path <from> <to> [--directed|--undirected] [--graph path]".to_string(),
        ));
    }
    ensure_graph(&graph_path, &positionals, stderr)?;
    let g = load_graph_at(graph_path)?;
    let res = match query::path_edges(&g, &positionals[0], &positionals[1], 0, undirected) {
        // D-384: no route is an answer, on stdout with exit 0, as upstream (cli.py:2860-2868).
        Err(e @ (query::Error::NoDirectedPath(_) | query::Error::NoPath(_))) => {
            let (kind, hint) = match e {
                query::Error::NoDirectedPath(_) => (
                    "directed path",
                    " Re-run with --undirected to search ignoring edge direction.",
                ),
                _ => ("path", ""),
            };
            let (from, to) = (&positionals[0], &positionals[1]);
            return w!(
                stdout,
                "No {kind} found between '{from}' and '{to}'.{hint}\n"
            );
        }
        r => r.map_err(|e| lookup_err(e, stderr))?,
    };
    // Upstream's header (cli.py:2714), as the MCP `shortest_path` tool prints it.
    let hops = res.edges.len();
    w!(stdout, "Shortest path ({hops} hops):\n  {}\n", res.chain())?;
    w!(stdout, "{}\n", res.confidence_line())?;
    let q = format!("{} -> {}", positionals[0], positionals[1]);
    querylog::log_query("path", &q, &g.path, None, Some(hops), Vec::new());
    Ok(())
}

/// Go `cmdGodNodes`: `god-nodes [--top N] [--graph path] [--json]`.
pub fn cmd_god_nodes(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let (positionals, graph_path) = parse_graph_flag(strs(args));
    let (mut top, mut as_json, mut hubs) = (10, false, 0);
    let mut i = 0;
    while i < positionals.len() {
        let a = positionals[i].as_str();
        let hub_val = if let (Some(v), "--exclude-hubs") = (positionals.get(i + 1), a) {
            i += 1;
            Some(v.as_str())
        } else {
            a.strip_prefix("--exclude-hubs=")
        };
        if let Some(v) = hub_val {
            // Upstream takes a float percentile; analyze::god_nodes takes Go's int (#410).
            hubs = match v.parse::<f64>() {
                Ok(p) if p.fract() == 0.0 && (0.0..=100.0).contains(&p) => p as i64,
                _ => {
                    let e = "--exclude-hubs must be a number (percentile 0-100)";
                    return Err(Error::Msg(e.to_string()));
                }
            };
            i += 1;
            continue;
        }
        let val = if a == "--json" {
            as_json = true;
            i += 1;
            continue;
        } else if let (Some(v), "--top") = (positionals.get(i + 1), a) {
            i += 1;
            v.as_str()
        } else if let Some(v) = a.strip_prefix("--top=") {
            v
        } else {
            return Err(Error::Msg(
                "usage: graphify god-nodes [--top N] [--exclude-hubs P] [--graph path] [--json]"
                    .to_string(),
            ));
        };
        match atoi(val) {
            Ok(n) if n >= 1 => top = n,
            _ => {
                return Err(Error::Msg("--top must be a positive integer".to_string()));
            }
        }
        i += 1;
    }
    ensure_graph(&graph_path, &[], stderr)?;
    let g = load_graph_at(graph_path)?;
    // Upstream ranks by the degree of the graph loaded as directed (#911).
    let ends = g
        .links
        .iter()
        .map(|l| (l.source.as_str(), l.target.as_str()));
    let degrees = analyze::link_degrees(ends);
    let degree = |id: &str| degrees.get(id).copied().unwrap_or(0);
    let gods = analyze::god_nodes_by(&model_of(&g), &degree, top, hubs);
    if as_json {
        return encode_indented(stdout, &gods);
    }
    if gods.is_empty() {
        return w!(stdout, "no god nodes (graph has no non-file entities)\n");
    }
    w!(stdout, "God nodes (most connected):\n")?;
    for (i, n) in gods.iter().enumerate() {
        // Upstream's text row (cli.py:2450), as the MCP tool prints it.
        w!(
            stdout,
            "  {}. {} - {} edges\n",
            i + 1,
            security::sanitize_label(&n.label),
            n.degree
        )?;
    }
    Ok(())
}

/// Go `parseGraphFlag`: the positionals and the `--graph` path (default `default_graph_path`).
pub(super) fn parse_graph_flag(args: Vec<String>) -> (Vec<String>, String) {
    let mut graph_path = default_graph_path();
    let mut positionals = Vec::new();
    let mut args = args.into_iter();
    while let Some(a) = args.next() {
        // A trailing `--graph` has no value and is a positional, as in Go.
        if a == "--graph"
            && let Some(v) = args.next()
        {
            graph_path = v;
        } else if let Some(v) = a.strip_prefix("--graph=") {
            graph_path = v.to_string();
        } else {
            positionals.push(a);
        }
    }
    (positionals, graph_path)
}

/// Go `loadGraphAt`: the check of a path other than the default, then the load.
pub(super) fn load_graph_at(graph_path: String) -> Result<query::Graph, Error> {
    let graph_path = if graph_path != default_graph_path() {
        safe_graph_path(&graph_path)?
    } else {
        graph_path
    };
    query_load(&graph_path)
}

/// Go `cmdExtract`: `extract <file>` (`run` checks the file is there).
pub fn cmd_extract(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let file = go_lossy(args[0].as_encoded_bytes());
    let (mut root, mut name) = (".".to_string(), file.clone());
    let d = dir(&file);
    if d != "." {
        (root, name) = (d, gostd::filepath::base(&file));
    }
    activate_languages(&root, stderr)?;
    let r = extract::file(Path::new(&root), &name).map_err(msg)?;
    let ext = extract::resolve(&[r], &[name], workers());
    for n in &ext.nodes {
        w!(
            stdout,
            "node  {:<40} {} {}\n",
            n.label,
            n.source_file,
            n.source_location
        )?;
    }
    for e in &ext.edges {
        w!(
            stdout,
            "edge  {:<12} {} -> {}\n",
            e.relation.as_str(),
            e.source,
            e.target
        )?;
    }
    Ok(())
}

/// Go `cmdExport`: `export <graphml|dot|csv|okf|neo4j|falkordb|wiki|obsidian> [path]` (`run` checks the format is there).
/// Upstream's `--graph PATH` (#412) reads that graph.json and writes beside it.
/// `neo4j|falkordb --push URI [--user U] [--password P]` loads a running database instead.
pub fn cmd_export(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let args = strs(args);
    let format = args[0].as_str();
    // D-1330: a help flag where an option can stand prints usage and runs nothing.
    let help = |a: &str| matches!(a, "--help" | "-h" | "-?");
    if help(format) {
        return super::usage(stdout);
    }
    // An option before the format would make its value the folder, which is printed back.
    if format.starts_with('-') {
        let name = format.split('=').next().unwrap_or_default();
        w!(stderr, "error: unknown export option: {name}\n")?;
        return Err(Error::Exit(2));
    }
    let (mut root, mut graph) = (".", None);
    let (mut push, mut user, mut password) = (None, None, None);
    let (mut labels, mut vault) = (None, None);
    let (mut limit, mut no_viz, mut no_hulls) = (export::MAX_NODES_FOR_VIZ, false, false);
    let mut flow = export::CallflowOptions::default();
    let mut rest = args[1..].iter();
    while let Some(a) = rest.next() {
        if help(a) {
            return super::usage(stdout);
        }
        if format == "callflow-html" && callflow_flag(&mut flow, a, &mut rest)? {
            continue;
        }
        if a == "--node-limit" {
            let v = rest.next().and_then(|v| v.parse().ok());
            limit = v.ok_or_else(|| Error::Msg("--node-limit must be an integer".to_string()))?;
        } else if a == "--no-viz" {
            no_viz = true;
        } else if a == "--no-hulls" {
            no_hulls = true;
        } else if a == "--dir" {
            vault = rest.next().cloned();
        } else if a == "--labels" {
            labels = rest.next().cloned();
        } else if a == "--push" {
            push = rest.next().cloned();
        } else if a == "--user" {
            user = rest.next().cloned();
        } else if a == "--password" {
            password = rest.next().cloned();
        } else if let Some(v) = a.strip_prefix("--push=") {
            push = Some(v.to_string());
        } else if let Some(v) = a.strip_prefix("--user=") {
            user = Some(v.to_string());
        } else if let Some(v) = a.strip_prefix("--password=") {
            password = Some(v.to_string());
        } else if a == "--graph" {
            graph = rest.next().cloned();
        } else if let Some(v) = a.strip_prefix("--graph=") {
            graph = Some(v.to_string());
        } else if a.starts_with('-') {
            // By name only: the value may be a password, and a folder is printed back.
            let name = a.split('=').next().unwrap_or_default();
            w!(stderr, "error: unknown export option: {name}\n")?;
            return Err(Error::Exit(2));
        } else if root == "." {
            root = a;
        }
    }
    // As upstream, `callflow-html` also takes graph.json or its folder by position.
    if format == "callflow-html" && graph.is_none() && root != "." {
        let inside = join(&[root, "graph.json"]);
        if root.ends_with(".json") {
            graph = Some(root.to_string());
        } else if Path::new(&inside).exists() {
            graph = Some(inside);
        }
    }
    let (out_dir, json_path) = match graph {
        Some(g) => {
            let dir = Path::new(&g).parent().map_or(String::new(), path_str);
            (if dir.is_empty() { ".".to_string() } else { dir }, g)
        }
        None => {
            let out_dir = out_dir_for(root);
            let json_path = join(&[&out_dir, "graph.json"]);
            // D-310: only for the directory named, as `out_dir_for` never walks upward.
            if matches!(
                format,
                "graphml"
                    | "dot"
                    | "csv"
                    | "okf"
                    | "neo4j"
                    | "falkordb"
                    | "wiki"
                    | "obsidian"
                    | "html"
                    | "svg"
                    | "callflow-html"
            ) && fs::metadata(&json_path).is_err()
                && let Some(d) = worktree_to_build(root)
            {
                build_worktree(&d, stderr)?;
            }
            (out_dir, json_path)
        }
    };
    if fs::metadata(&json_path).is_err() {
        return Err(no_graph(&json_path));
    }
    let jp = Path::new(&json_path);
    let labels = labels.unwrap_or_else(|| join(&[&out_dir, ".graphify_labels.json"]));
    let labels = Path::new(&labels);
    match format {
        "graphml" => {
            let out = join(&[&out_dir, "graph.graphml"]);
            export::graphml_from_json(jp, Path::new(&out)).map_err(msg)?;
            w!(stdout, "wrote {out}\n")
        }
        "dot" => {
            let out = join(&[&out_dir, "graph.dot"]);
            export::dot_from_json(jp, Path::new(&out)).map_err(msg)?;
            w!(stdout, "wrote {out}\n")
        }
        "csv" => {
            let nodes = join(&[&out_dir, "graph.nodes.csv"]);
            let edges = join(&[&out_dir, "graph.edges.csv"]);
            export::csv_from_json(jp, Path::new(&nodes), Path::new(&edges)).map_err(msg)?;
            w!(stdout, "wrote {nodes} and {edges}\n")
        }
        "neo4j" | "falkordb" if push.is_some() => {
            let neo4j = format == "neo4j";
            let (name, var) = if neo4j {
                ("Neo4j", "NEO4J_PASSWORD")
            } else {
                ("FalkorDB", "FALKORDB_PASSWORD")
            };
            // The environment keeps the password off the command line.
            let password = password
                .or_else(|| std::env::var(var).ok())
                .filter(|p| !p.is_empty());
            let (uri, user) = (push.unwrap_or_default(), user.as_deref());
            let sent = if neo4j {
                export::push_to_neo4j(jp, &uri, user, password.as_deref())
            } else {
                export::push_to_falkordb(jp, &uri, user, password.as_deref())
            };
            let (nodes, edges) = sent.map_err(msg)?;
            w!(stdout, "Pushed to {name}: {nodes} nodes, {edges} edges\n")
        }
        "neo4j" | "falkordb" => {
            let out = join(&[&out_dir, "cypher.txt"]);
            export::cypher_from_json(jp, Path::new(&out)).map_err(msg)?;
            if format == "neo4j" {
                w!(
                    stdout,
                    "cypher.txt written - import with: cypher-shell < {out}\n"
                )
            } else {
                w!(
                    stdout,
                    "cypher.txt written ({out}) - statements are OpenCypher. FalkorDB's GRAPH.QUERY runs one statement at a time (no bulk script import), so load a graph with: graphify export falkordb --push falkordb://localhost:6379\n"
                )
            }
        }
        "wiki" => {
            let wiki = join(&[&out_dir, "wiki"]);
            let gods = export::wiki_gods(jp, labels).map_err(msg)?;
            let (n, skipped) =
                export::wiki_from_json(jp, labels, Path::new(&wiki), &gods).map_err(msg)?;
            if !skipped.is_empty() {
                w!(
                    stderr,
                    "[graphify] WARNING: skipped {} file(s) graphify did not create: {}\n",
                    skipped.len(),
                    skipped[..skipped.len().min(5)].join(", ")
                )?;
            }
            w!(
                stdout,
                "Wiki: {n} articles written to {wiki}/\n  {wiki}/index.md  ->  agent entry point\n"
            )
        }
        "obsidian" => {
            let named = vault.is_some();
            let vault = vault.unwrap_or_else(|| join(&[&out_dir, "obsidian"]));
            let done =
                export::obsidian_from_json(jp, labels, Path::new(&vault), named).map_err(msg)?;
            if done.pruned > 0 {
                w!(
                    stderr,
                    "[graphify] pruned {} note(s) for nodes no longer in the graph\n",
                    done.pruned
                )?;
            }
            let n = done.skipped.len();
            if n > 0 {
                let more = match n.saturating_sub(5) {
                    0 => String::new(),
                    m => format!(" (+{m} more)"),
                };
                w!(
                    stderr,
                    "[graphify] WARNING: skipped {n} pre-existing file(s) graphify did not create, to avoid overwriting your notes: {}{more}. Export into an empty directory (or the default graphify-out/obsidian) to get the full vault.\n",
                    done.skipped[..n.min(5)].join(", ")
                )?;
            }
            w!(
                stdout,
                "Obsidian vault: {} notes in {vault}/\nCanvas: {vault}/graph.canvas\nOpen {vault}/ as a vault in Obsidian.\n",
                done.notes
            )
        }
        "html" => {
            let out = join(&[&out_dir, "graph.html"]);
            if no_viz {
                match fs::remove_file(&out) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(msg(e)),
                    _ => return w!(stdout, "--no-viz: skipped graph.html\n"),
                }
            }
            let hulls = if no_hulls {
                Some(false)
            } else {
                rc_for(&json_path, stderr).viz_hulls
            };
            match export::html_from_json(jp, labels, Path::new(&out), limit, hulls).map_err(msg)? {
                export::Html::Full => w!(
                    stdout,
                    "graph.html written - open in any browser, no server needed\n"
                ),
                export::Html::Aggregated { nodes, edges } => w!(
                    stdout,
                    "graph.html written (aggregated: {nodes} community nodes, {edges} cross-community edges)\nTip: run `graphify export obsidian` for full node-level detail.\n"
                ),
                export::Html::Skipped => w!(
                    stdout,
                    "Single community - aggregated view not useful. Skipping graph.html.\n"
                ),
            }
        }
        "svg" => {
            let out = join(&[&out_dir, "graph.svg"]);
            export::svg_from_json(jp, labels, Path::new(&out)).map_err(msg)?;
            w!(
                stdout,
                "graph.svg written - embeds in Obsidian, Notion, GitHub READMEs\n"
            )
        }
        "callflow-html" => {
            let done =
                export::callflow_from_json(jp, labels, Path::new(&out_dir), &flow).map_err(msg)?;
            if done.nodes >= 5000 {
                w!(
                    stderr,
                    "WARNING: Large graph -- Mermaid rendering may be slow. Consider --max-sections 5.\n"
                )?;
            }
            let out = done.path.display();
            w!(
                stdout,
                "Loaded: {} nodes, {} edges, {} sections\nGraph: {json_path}\nCall-flow HTML written: {out}\n  Sections: {}  |  Mermaid diagrams: {}  |  Call tables: {}\n  Diagrams use Mermaid init directives plus interactive zoom/pan controls.\ncallflow HTML written - open in any browser: {out}\n",
                done.nodes,
                done.edges,
                done.sections,
                done.headings,
                done.diagrams,
                done.tables
            )
        }
        "okf" => {
            let bundle = join(&[&out_dir, "okf"]);
            export::okf_from_json(jp, Path::new(&bundle)).map_err(msg)?;
            w!(stdout, "wrote OKF bundle to {bundle}\n")
        }
        _ => Err(Error::Msg(format!(
            "unknown export format {} (want: graphml, dot, csv, okf, neo4j, falkordb, wiki, obsidian, html, svg, callflow-html)",
            quote(format.as_bytes())
        ))),
    }
}

/// The `export callflow-html` flag `a` and its value; `false` when `a` is not one.
fn callflow_flag<'a>(
    o: &mut export::CallflowOptions,
    a: &str,
    rest: &mut impl Iterator<Item = &'a String>,
) -> Result<bool, Error> {
    let number = |v: String| {
        v.parse::<usize>()
            .map_err(|_| Error::Msg(format!("{a} must be a whole number")))
    };
    let mut value = || {
        rest.next()
            .cloned()
            .ok_or_else(|| Error::Msg(format!("{a} needs a value")))
    };
    match a {
        "--report" => o.report = Some(value()?),
        "--sections" => o.sections = Some(value()?),
        "--output" => o.output = Some(value()?),
        "--lang" => o.lang = value()?,
        "--max-sections" => o.max_sections = number(value()?)?,
        "--max-diagram-nodes" => o.max_diagram_nodes = number(value()?)?,
        "--max-diagram-edges" => o.max_diagram_edges = number(value()?)?,
        "--diagram-scale" => {
            o.diagram_scale = value()?
                .parse()
                .map_err(|_| Error::Msg(format!("{a} must be a number")))?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// Upstream `tree` (0.9.126 `cli.py`): a D3 collapsible-tree HTML of graph.json.
pub(super) fn cmd_tree(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let args = strs(args);
    let (mut graph, mut out, mut root, mut label) = (None, None, None, None);
    let mut max = 200;
    let int =
        |flag: &str, v: &str| atoi(v).map_err(|_| Error::Msg(format!("{flag} must be an integer")));
    let mut i = 0;
    while i < args.len() {
        let at = i;
        // `--flag=value` (upstream 0.9.129 for `--graph`, D-1100 for the others).
        let (flag, value) = match args[i].split_once('=') {
            Some((flag, v)) if flag.starts_with("--") => {
                i += 1;
                (flag, Some(v))
            }
            _ => {
                i += 2;
                (args[i - 2].as_str(), args.get(i - 1).map(String::as_str))
            }
        };
        match (flag, value) {
            ("--graph", Some(v)) => graph = Some(v.to_string()),
            ("--output", Some(v)) => out = Some(v.to_string()),
            ("--root", Some(v)) => root = Some(v),
            ("--label", Some(v)) => label = Some(v),
            ("--max-children", Some(v)) => max = int(flag, v)?,
            // Accepted and unused, as upstream.
            ("--top-k-edges", Some(v)) => {
                int(flag, v)?;
            }
            ("-h" | "--help", _) => {
                return w!(
                    stdout,
                    "Usage: graphify tree [--graph PATH] [--output HTML]\n  \
                     --graph PATH         path to graph.json (default graphify-out/graph.json)\n  \
                     --output HTML        output path (default GRAPH_TREE.html beside the graph)\n  \
                     --root PATH          filesystem root (default: longest common dir of all source_files)\n  \
                     --max-children N     cap visible children per node (default 200)\n  \
                     --top-k-edges N      ignored\n  \
                     --label NAME         project label shown in the page header\n"
                );
            }
            // An unknown argument is skipped alone, in either form.
            _ => i = at + 1,
        }
    }
    let max = usize::try_from(max)
        .map_err(|_| Error::Msg("--max-children must be nonnegative".to_string()))?;
    let graph = graph.unwrap_or_else(default_graph_path);
    ensure_graph(&graph, &[], stderr)?;
    if !Path::new(&graph).is_file() {
        return Err(no_graph(&graph));
    }
    let out = out.unwrap_or_else(|| join(&[&dir(&graph), "GRAPH_TREE.html"]));
    let size = export::tree_from_json(Path::new(&graph), Path::new(&out), root, max, label)
        .map_err(msg)?;
    let full = abs(Path::new(&out)).map_or_else(|_| out.clone(), |p| path_str(&p));
    w!(
        stdout,
        "wrote {out} ({:.1} KB)\nopen with: xdg-open {out}  (or file://{full})\n",
        size as f64 / 1024.0
    )
}

/// Go `readPathList`: the non-blank, space-trimmed lines of `r` (`affected -`), a name that git
/// C-quoted (`core.quotePath`) as it is.
pub(crate) fn read_path_list(r: impl BufRead) -> Vec<String> {
    r.split(b'\n')
        .map_while(Result::ok)
        .map(|line| super::prs::unquote(trim_space(&go_lossy(&line))))
        .filter(|p| !p.is_empty())
        .collect()
}

/// Go `cmdAffected`:`affected [file...|-] [--depth N] [--relation R]`.
pub fn cmd_affected(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let args = strs(args);
    let (mut files, mut relations, mut depth) = (Vec::new(), Vec::new(), 0);
    let (mut seeds, mut names) = (Vec::new(), Vec::new());
    let mut from_stdin = false;
    let depth_of =
        |s: &str| atoi(s).map_err(|_| Error::Msg("--depth must be an integer".to_string()));
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let next = args.get(i + 1);
        let (flag, inline) = a.split_once('=').map_or((a, None), |(f, v)| (f, Some(v)));
        if flag == "--depth" || flag == "--relation" {
            let v = inline.or_else(|| {
                i += 1;
                next.map(String::as_str)
            });
            let Some(v) = v.filter(|v| !v.is_empty()) else {
                return Err(Error::Msg(format!("{flag} requires a value")));
            };
            if flag == "--relation" {
                relations.push(v.to_string());
            } else {
                depth = depth_of(v)?;
                if depth < 1 {
                    return Err(Error::Msg("--depth must be >= 1".to_string()));
                }
            }
        } else if a == "-" {
            from_stdin = true;
            files.extend(read_path_list(io::stdin().lock()));
        } else {
            names.push(args[i].clone());
        }
        i += 1;
    }
    // Stdin and git are read before the graph: with nothing to do, a worktree is not built.
    if files.is_empty() && names.is_empty() && git_changed_files(".", false).is_empty() {
        return Err(Error::Msg(
            "no files given and no uncommitted changes detected (usage: graphify affected [file...|-] [--depth N] [--relation R])"
                .to_string(),
        ));
    }
    let graph = default_graph_path();
    ensure_graph(&graph, &names, stderr)?;
    let g = query_load(&graph)?;
    files = super::lookup::graph_files(&g, files);
    let listed = files.len();
    for a in &names {
        // exit 3 ambiguous, 4 no match
        let mut err = Vec::new();
        match super::lookup::affected_seed(&g, a, &mut files, &mut seeds, &mut err) {
            // D-1101: a `--word` that names nothing (a CSS `--color` does) is a mistyped option.
            Err(Error::Exit(super::lookup::EXIT_NOT_FOUND)) if a.starts_with("--") => {
                return Err(Error::Msg(format!("unknown option {a}")));
            }
            r => {
                w!(stderr, "{}", go_lossy(&err))?;
                r?;
            }
        }
    }
    // A mistyped name beside one that matches would leave the report silently short.
    for f in super::lookup::unknown_files(&g, &files[listed..]) {
        w!(stderr, "not found: {f}\n")?;
    }
    if files.is_empty() && seeds.is_empty() {
        // Relative to the scan root, as `source_file` is: it may be below the git top.
        files = git_changed_files(&super::lookup::source_root(&graph), true);
        if files.is_empty() {
            return Err(Error::Msg(
                "no files given and no uncommitted changes detected (usage: graphify affected [file...|-] [--depth N] [--relation R])"
                    .to_string(),
            ));
        }
        let listed = super::prs::clean(&files.join(", "));
        w!(stdout, "changed files (from git): {listed}\n")?;
    }
    let opts = query::AffectedOptions { depth, relations };
    let report = affected_text(&g, &files, &seeds, &opts);
    // A mistyped name is no "nothing is impacted"; a list from stdin or git may name deleted files.
    if !names.is_empty() && !from_stdin && report == NO_CHANGED_NODES {
        w!(stderr, "not found: {NO_CHANGED_NODES}")?;
        return Err(Error::Exit(super::lookup::EXIT_NOT_FOUND));
    }
    w!(stdout, "{report}")
}

const NO_CHANGED_NODES: &str = "no graph nodes are defined in those files\n";

/// The `changed`/`impacted` report of `affected` (also the MCP `affected` tool, #376).
pub(super) fn affected_text(
    g: &query::Graph,
    files: &[String],
    seeds: &[String],
    opts: &query::AffectedOptions,
) -> String {
    let res = query::affected_seeds(g, files, seeds, opts);
    if res.changed.is_empty() {
        return NO_CHANGED_NODES.to_string();
    }
    let mut out = String::new();
    for (title, ns) in [("changed", &res.changed), ("impacted", &res.impacted)] {
        out += &format!("{title} ({}):\n", ns.len());
        for n in ns {
            out += &format!("  {:<40} {}\n", n.label, loc_of(n));
        }
    }
    out
}

/// Go `cmdDiff`: `diff <old.json> <new.json> [--json]`.
pub fn cmd_diff(args: &[OsString], stdout: Out<'_>, _stderr: Out<'_>) -> Result<(), Error> {
    let mut as_json = false;
    let mut paths = Vec::new();
    for a in strs(args) {
        if a == "--json" {
            as_json = true;
        } else {
            paths.push(a);
        }
    }
    if paths.len() != 2 {
        return Err(Error::Msg(
            "usage: graphify diff <old.json> <new.json> [--json]".to_string(),
        ));
    }
    for p in &mut paths {
        *p = safe_graph_path(p)?;
    }
    let old_g = query_load(&paths[0])?;
    let new_g = query_load(&paths[1])?;
    let res = query::diff(&old_g, &new_g);
    if as_json {
        return encode_indented(stdout, &res);
    }
    w!(stdout, "{}\n", res.summary)?;
    for (title, ns) in [
        ("new nodes", &res.new_nodes),
        ("removed nodes", &res.removed_nodes),
    ] {
        if !ns.is_empty() {
            w!(stdout, "{title} ({}):\n", ns.len())?;
            for n in ns {
                w!(stdout, "  {}\n", n.label)?;
            }
        }
    }
    for (title, es) in [
        ("new edges", &res.new_edges),
        ("removed edges", &res.removed_edges),
    ] {
        if !es.is_empty() {
            w!(stdout, "{title} ({}):\n", es.len())?;
            for e in es {
                w!(stdout, "  {} -{}-> {}\n", e.source, e.relation, e.target)?;
            }
        }
    }
    Ok(())
}

/// Go `cmdMergeDriver`: `merge-driver <base> <current> <other>`.
pub fn cmd_merge_driver(
    args: &[OsString],
    _stdout: Out<'_>,
    _stderr: Out<'_>,
) -> Result<(), Error> {
    if args.len() < 3 {
        return Err(Error::Msg(
            "usage: graphify merge-driver <base> <current> <other>".to_string(),
        ));
    }
    let [base, current, other] = [0, 1, 2].map(|i| Path::new(&args[i]));
    query::merge(base, current, other).map_err(msg)
}

/// Go `cmdValidate`: `validate [graph.json | --graph path]`.
pub fn cmd_validate(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let mut args = strs(args);
    // A bare path is `--graph path`.
    if args.len() == 1 && !args[0].starts_with('-') {
        args.insert(0, "--graph".to_string());
    }
    let graph = match args.as_slice() {
        [] => default_graph_path(),
        [flag, p] if flag == "--graph" => safe_graph_path(p)?,
        [a] if a.starts_with("--graph=") => safe_graph_path(&a["--graph=".len()..])?,
        _ => {
            return Err(Error::Msg(
                "usage: graphify validate [graph.json | --graph path]".to_string(),
            ));
        }
    };
    ensure_graph(&graph, &[], stderr)?;
    let (issues, nodes, links, unclassified) = query::validate(Path::new(&graph)).map_err(msg)?;
    let res = validate_report(&issues, nodes, links, &mut *stdout);
    // Go defers this Println: it follows the report, error or not.
    if !unclassified.is_empty() {
        w!(stdout, "{unclassified}\n")?;
    }
    res
}

/// The body of Go `cmdValidate` after `query.Validate`, up to its deferred print.
fn validate_report(
    issues: &[String],
    nodes: i64,
    links: i64,
    stdout: Out<'_>,
) -> Result<(), Error> {
    if issues.is_empty() {
        return w!(
            stdout,
            "graph OK: {nodes} nodes · {links} edges, no issues\n"
        );
    }
    w!(
        stdout,
        "graph has {} issue(s) across {nodes} nodes · {links} edges:\n",
        issues.len()
    )?;
    for is in issues {
        w!(stdout, "  - {is}\n")?;
    }
    Err(Error::Msg(format!("{} validation issue(s)", issues.len())))
}

/// Go `gitChangedFiles`: the files that differ from HEAD in the working tree; none if git fails.
/// The repository is untrusted (D-440): no filter or hook runs, and a submodule is not entered.
fn git_changed_files(root: &str, relative: bool) -> Vec<String> {
    let dir = Path::new(root);
    let Some(off) = programs_off(dir).filter(|_| !git_may_fetch(dir)) else {
        return Vec::new();
    };
    let mut cmd = hardened_git(dir);
    cmd.args(off).args([
        "diff",
        "--name-only",
        // not C-quoted
        "-z",
        "--no-ext-diff",
        "--ignore-submodules=dirty",
        "HEAD",
    ]);
    if relative {
        cmd.arg("--relative");
    }
    let Ok(out) = output_within(&mut cmd, GIT_TIMEOUT) else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    out.stdout
        .split(|&b| b == 0)
        .filter(|l| !l.is_empty())
        .map(go_lossy)
        .collect()
}

/// The `-c` arguments that turn off each configured filter and hook, so `git diff` starts none
/// (`core.hooksPath` does not reach a hook defined in config); `None` if they cannot be listed
/// or one has a name that `-c` cannot carry.
fn programs_off(dir: &Path) -> Option<Vec<String>> {
    let mut cmd = hardened_git(dir);
    cmd.args([
        "config",
        "-z",
        "--name-only",
        "--get-regexp",
        r"^(filter|hook)\.",
    ]);
    let out = output_within(&mut cmd, GIT_TIMEOUT).ok()?;
    // 1 is no match.
    if !matches!(out.status.code(), Some(0 | 1)) {
        return None;
    }
    let mut set = vec!["core.hooksPath=/dev/null".to_string()];
    for key in out.stdout.split(|&c| c == 0).filter(|k| !k.is_empty()) {
        let (name, _) = std::str::from_utf8(key).ok()?.rsplit_once('.')?;
        if name.contains('=') {
            return None;
        }
        if name.starts_with("filter.") {
            set.extend(
                ["clean=", "smudge=", "process=", "required=false"].map(|v| format!("{name}.{v}")),
            );
        } else {
            set.push(format!("{name}.enabled=false"));
        }
    }
    Some(
        set.into_iter()
            .flat_map(|v| ["-c".to_string(), v])
            .collect(),
    )
}

#[cfg(test)]
#[path = "tests/affected_stdin.rs"]
mod affected_stdin_tests;
#[cfg(test)]
#[path = "tests/ask.rs"]
mod ask_tests;
#[cfg(test)]
#[path = "tests/budget.rs"]
mod budget_tests;
#[cfg(test)]
#[path = "tests/cargo.rs"]
mod cargo_tests;
#[cfg(test)]
#[path = "tests/core.rs"]
mod core_tests;
#[cfg(test)]
#[path = "tests/core_util.rs"]
pub(crate) mod core_util;
#[cfg(test)]
#[path = "tests/incr_equals_full.rs"]
mod incr_equals_full_tests;
#[cfg(test)]
#[path = "tests/largefirst.rs"]
mod largefirst_tests;
#[cfg(test)]
#[path = "tests/nocluster.rs"]
mod nocluster_tests;
#[cfg(test)]
#[path = "tests/semantic.rs"]
mod semantic_tests;
#[cfg(test)]
#[path = "tests/update.rs"]
mod update_tests;
#[cfg(test)]
#[path = "tests/upstream_out_dir_evidence.rs"]
mod upstream_out_dir_evidence_tests;
#[cfg(test)]
#[path = "tests/upstream_update.rs"]
mod upstream_update_tests;
#[cfg(test)]
#[path = "tests/walk_warn.rs"]
mod walk_warn_tests;
