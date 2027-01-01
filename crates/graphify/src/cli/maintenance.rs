//! Port of `maintenance.go`: `hook` and `watch`.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use gostd::filepath::{abs, base, dir, eval_symlinks, is_abs, join, rel};
use gostd::strconv::quote;
use gostd::strings::{fields, trim_space};

use super::main::{
    activate_languages, ask_rc, cache_stamp, cmd_update, env_force, out_dir_for, read_scope,
    update_root,
};
use super::outfp::sig_of;
use super::semantic::{google_env, settle_google};
use super::{Error, Out, msg, path_error};
use crate::cache;
use crate::detect::{self, go_lossy, hardened_git, output_within};
use crate::fsutil::write_file_atomic;

/// Go `hookMarker`: the first line of graphify's block in a hook script.
const HOOK_MARKER: &str = "# graphify-managed hook";

/// D-321: the last line of the block, so the rest of a shared hook file stays the user's.
const HOOK_END: &str = "# graphify-managed hook end";

/// Go `mergeAttrLine`: wires `graphify-out/graph.json` to the union merge driver. The line for
/// the default `GRAPHIFY_OUT` (see `merge_attr_line`).
const MERGE_ATTR_LINE: &str = "graphify-out/graph.json merge=graphify";

/// Go `postCheckoutGuards`.
const POST_CHECKOUT_GUARDS: &str = "[ \"$1\" = \"$2\" ] && exit 0\n[ \"$3\" = \"0\" ] && exit 0\n";

/// D-117: sets `_gfy_root` at hook time (see `hook_script`).
const ROOT_SNIPPET: &str = "\
_gfy_root=
_gfy_gd=$(CDPATH= cd \"$(git rev-parse --git-dir 2>/dev/null)\" 2>/dev/null && pwd)
_gfy_cd=$(CDPATH= cd \"$(git rev-parse --git-common-dir 2>/dev/null)\" 2>/dev/null && pwd)
if [ -z \"${GIT_WORK_TREE:-}\" ] && [ -n \"$_gfy_gd\" ]; then
  if [ \"$_gfy_gd\" = \"$_gfy_cd\" ] && [ \"${_gfy_gd##*/}\" = \".git\" ]; then
    _gfy_root=${_gfy_gd%/*}
  elif [ -f \"$_gfy_gd/gitdir\" ]; then
    _gfy_wt=$(sed 1q \"$_gfy_gd/gitdir\")
    case $_gfy_wt in /*) _gfy_root=${_gfy_wt%/*} ;; esac
  fi
fi
[ -n \"$_gfy_root\" ] || _gfy_root=$(git rev-parse --show-toplevel)
";

/// D-320 (upstream `_HOOK_SCRIPT`): a rebase or merge in progress rebuilds at its end.
const COMMIT_GUARDS: &str = "\
[ -d \"$_gfy_gd/rebase-merge\" ] && exit 0
[ -d \"$_gfy_gd/rebase-apply\" ] && exit 0
[ -f \"$_gfy_gd/MERGE_HEAD\" ] && exit 0
_gfy_todo=$_gfy_gd/sequencer/todo
if [ -f \"$_gfy_todo\" ]; then
  # A range cherry-pick or revert rebuilds after its last step only. The first todo line must be
  # the commit just made: `git reset` can leave a stale sequencer/ behind.
  IFS= read -r _gfy_step < \"$_gfy_todo\"
  _gfy_subj=${_gfy_step#* }
  _gfy_subj=${_gfy_subj#* }
  _gfy_head=$(git log -1 --format=%s 2>/dev/null)
  case ${_gfy_step%% *} in
    pick) [ \"$_gfy_head\" = \"$_gfy_subj\" ] ;;
    revert) [ \"$_gfy_head\" = \"Revert \\\"$_gfy_subj\\\"\" ] ;;
    *) false ;;
  esac && [ \"$(grep -c . \"$_gfy_todo\")\" -gt 1 ] && exit 0
fi
";

/// D-320 (upstream `_CHECKOUT_SCRIPT`). A rebase with no commit to replay runs no post-rewrite,
/// so its checkout rebuilds (upstream skips it).
const CHECKOUT_STATE_GUARDS: &str = "\
grep -qE '^(pick|p|reword|r|edit|e|merge|m) ' \"$_gfy_gd/rebase-merge/git-rebase-todo\" 2>/dev/null && exit 0
[ -d \"$_gfy_gd/rebase-apply\" ] && exit 0
[ -f \"$_gfy_gd/MERGE_HEAD\" ] && exit 0
[ -f \"$_gfy_gd/CHERRY_PICK_HEAD\" ] && exit 0
";

/// D-320 (upstream `_MERGE_SCRIPT`): no `MERGE_HEAD` check, git deletes it after this hook.
const MERGE_GUARDS: &str = "\
[ -d \"$_gfy_gd/rebase-merge\" ] && exit 0
[ -d \"$_gfy_gd/rebase-apply\" ] && exit 0
[ -f \"$_gfy_gd/CHERRY_PICK_HEAD\" ] && exit 0
";

/// D-320 (upstream `_REWRITE_SCRIPT`): `amend` already ran post-commit. No `rebase-merge` check:
/// git removes that directory after this hook. Stdin (the rewritten commits) is left unread for
/// the user's commands below the block.
const REWRITE_GUARDS: &str = "[ \"${1:-}\" = \"rebase\" ] || exit 0\n";

/// D-320: the detached rebuild (`$1` graphify, `$2` the tree). One runs per output directory; a
/// hook that fires meanwhile leaves `.hook-pending` and the running one goes again. A lock whose
/// process is gone, or that is an hour old, is removed. The update runs at low priority and, D-1113,
/// stops itself after `GRAPHIFY_REBUILD_TIMEOUT` seconds; the lock is removed then too. Holds no
/// single quote: it is a single-quoted `sh -c` argument.
const RUNNER: &str = "\
g=$1
if [ ! -x \"$g\" ]; then
  g=$(command -v graphify)
  \"$g\" --help 2>/dev/null | grep -q -e \"--ref REV\" ||
    { echo \"graphify: $1 is gone and PATH has no graphify-rs: run graphify hook install again\"; exit 0; }
fi
o=${GRAPHIFY_OUT:-graphify-out}
true >\"$o/.hook-pending\"
while [ -e \"$o/.hook-pending\" ]; do
  if ! mkdir \"$o/.hook-lock\" 2>/dev/null; then
    p=$(cat \"$o/.hook-lock/pid\" 2>/dev/null)
    { [ -n \"$p\" ] && ! kill -0 \"$p\" 2>/dev/null; } ||
      [ -n \"$(find \"$o/.hook-lock\" -prune -mmin +60 2>/dev/null)\" ] || exit 0
    rm -rf \"$o/.hook-lock\" || exit 0
    continue
  fi
  echo $$ >\"$o/.hook-lock/pid\"
  rm -f \"$o/.hook-pending\"
  t=${GRAPHIFY_REBUILD_TIMEOUT:-600}
  case $t in *[!0-9]*) t=600 ;; esac
  GRAPHIFY_REBUILD_TIMEOUT=$t nice -n 10 \"$g\" update \"$2\" && ls graphify-out/memory/*.md >/dev/null 2>&1 && \"$g\" reflect
  rm -rf \"$o/.hook-lock\"
done
";

/// Go `managedGitHooks`, plus `post-rewrite` (D-320).
const MANAGED_GIT_HOOKS: [&str; 4] = ["post-commit", "post-merge", "post-checkout", "post-rewrite"];

const HOOK_USAGE: &str = "usage: graphify hook <install|uninstall|status> [path]";

/// A path as the Go string (plan R3).
fn s(p: &Path) -> String {
    go_lossy(p.as_os_str().as_encoded_bytes())
}

/// `git -C root`.
fn git(root: &str) -> Command {
    hardened_git(Path::new(root))
}

/// Runs a [`git`] command; D-440: it is stopped if the repository's config makes it hang.
fn run(c: &mut Command) -> io::Result<Output> {
    output_within(c, Duration::from_secs(10))
}

/// Go `*exec.ExitError` text.
fn exit_text(st: ExitStatus) -> String {
    st.code()
        .map_or_else(|| st.to_string(), |c| format!("exit status {c}"))
}

/// Go `os.Executable()`.
fn self_exe() -> Result<String, Error> {
    std::env::current_exe()
        .map(|p| s(&p))
        .map_err(|e| path_error("readlink", Path::new("/proc/self/exe"), &e))
}

/// `s` as one `sh` word that nothing expands.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// A hook line without its end.
fn line_text(l: &[u8]) -> &[u8] {
    let l = l.strip_suffix(b"\n").unwrap_or(l);
    l.strip_suffix(b"\r").unwrap_or(l)
}

/// The byte range of graphify's block: the `HOOK_MARKER` line through the `HOOK_END` line, or,
/// in a hook written before the block had an end, through its `update ... || true` line.
fn block_span(b: &[u8]) -> Option<(usize, usize)> {
    let (mut at, mut start, mut old, mut ours) = (0, None, None, false);
    for line in b.split_inclusive(|&c| c == b'\n') {
        let text = line_text(line);
        if start.is_none() && text == HOOK_MARKER.as_bytes() {
            start = Some(at);
        }
        at += line.len();
        let Some(s) = start else { continue };
        // A block of this format with its end line removed is damaged, not old.
        ours |= text == b"(";
        if text == HOOK_END.as_bytes() {
            return Some((s, at));
        }
        if !ours
            && old.is_none()
            && text.ends_with(b"|| true")
            && text.windows(8).any(|w| w == b" update ")
        {
            old = Some((s, at));
        }
    }
    old
}

/// Whether a line of `b` starts graphify's block.
fn has_marker(b: &[u8]) -> bool {
    b.split(|&c| c == b'\n')
        .any(|l| line_text(l) == HOOK_MARKER.as_bytes())
}

/// Whether `b` holds a block of the Python graphify (`# graphify-...hook-start`).
fn has_python_block(b: &[u8]) -> bool {
    b.split(|&c| c == b'\n')
        .map(line_text)
        .any(|l| l.starts_with(b"# graphify-") && l.ends_with(b"hook-start"))
}

/// Whether a `sh` block can be appended to this hook: no `#!` line (git and husky then run it
/// with `sh`), or a shell's.
fn is_shell(b: &[u8]) -> bool {
    if b.contains(&0) {
        return false;
    }
    // Launchers that are `sh` for one line and then another language (pip and uv, node, tclsh)
    // hand the file over with `exec ... "$0"`.
    let has = |l: &[u8], w: &[u8]| l.windows(w.len()).any(|x| x == w);
    // `"$0"` as its own word: `"$(dirname "$0")/x"` is a shell hook calling another script.
    if b.split(|&c| c == b'\n')
        .take(10)
        .any(|l| has(l, b"exec") && l.split(u8::is_ascii_whitespace).any(|w| w == b"\"$0\""))
    {
        return false;
    }
    let first = b.split(|&c| c == b'\n').next().unwrap_or_default();
    let Some(line) = first.strip_prefix(b"#!") else {
        return true;
    };
    let line = go_lossy(line);
    let mut words = fields(&line).into_iter().map(|w| w.rsplit('/').next());
    let mut name = words.next().flatten();
    if name == Some("env") {
        name = words
            .find(|w| !w.is_some_and(|w| w.starts_with('-')))
            .flatten();
    }
    matches!(name, Some("sh" | "bash" | "dash" | "zsh" | "ksh" | "ash"))
}

/// Any line that gives a `graph.json` to the merge driver, whatever `GRAPHIFY_OUT` it was
/// written for (upstream `_has_merge_attr`).
fn is_attr_line(line: &[u8]) -> bool {
    let line = go_lossy(line);
    trim_space(&line)
        .strip_suffix(" merge=graphify")
        .is_some_and(|p| {
            p.trim_end_matches(gostd::unicode::is_space)
                .trim_end_matches('"')
                .ends_with("graph.json")
        })
}

/// D-661: the `.gitattributes` line of `dir` for the graph under `out` (`GRAPHIFY_OUT`): a
/// relative one is under the directory the hooks update. `None` when it is outside `dir` or
/// holds a line break.
fn merge_attr_line(dir: &str, out: &str) -> Option<String> {
    let out = if is_abs(out) {
        rel(&real_path(dir), &real_path(out)).ok()?
    } else {
        join(&[out])
    };
    if out == ".." || out.starts_with("../") || out.contains(['\n', '\r']) {
        return None;
    }
    let path = if out == "." {
        "/graph.json".to_string()
    } else {
        format!("{out}/graph.json")
    };
    // The pattern is a glob; one with a space or a leading `"` or `#` is also C-quoted.
    let mut pat = String::new();
    for c in path.chars() {
        if matches!(c, '*' | '?' | '[' | '\\') || (c == '!' && pat.is_empty()) {
            pat.push('\\');
        }
        pat.push(c);
    }
    if pat.contains([' ', '\t']) || pat.starts_with(['"', '#']) {
        let body = pat.replace('\\', "\\\\").replace('"', "\\\"");
        pat = format!("\"{}\"", body.replace('\t', "\\t"));
    }
    Some(format!("{pat} merge=graphify"))
}

/// [`merge_attr_line`] for this process's `GRAPHIFY_OUT`.
fn current_attr_line(dir: &str) -> Option<String> {
    let out = crate::detect::graphify_out_env();
    let out = out.as_deref().unwrap_or(OsStr::new("graphify-out"));
    merge_attr_line(dir, out.to_str()?)
}

/// Go `os.WriteFile(path, data, perm)`: `perm` applies only when the file is created.
pub(super) fn write_file(path: &Path, data: &[u8], perm: u32) -> Result<(), Error> {
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(perm)
        .open(path)
        .map_err(|e| path_error("open", path, &e))?;
    f.write_all(data).map_err(|e| path_error("write", path, &e))
}

/// Writes a hook file through a rename, so a full disk or a kill leaves the user's old one. An
/// existing file keeps its mode; a read-only one is rewritten too, with a warning. The caller has
/// skipped symbolic links.
// The new file has its own inode: hard links, ACLs and the owner of the old one do not move to
// it. A write in place would keep them and could leave half a hook.
fn write_hook(path: &Path, data: &[u8], stderr: Out<'_>) -> Result<(), Error> {
    let old = fs::metadata(path).ok().map(|m| m.permissions());
    if old.as_ref().is_some_and(|p| p.readonly()) {
        w!(
            stderr,
            "  warning: {} is read-only; rewriting it\n",
            path.display()
        )?;
    }
    let mode = old.map_or(0o755, |p| p.mode());
    write_file_atomic(path, data, mode).map_err(msg)
}

/// [`write_file`] for the user's `.gitattributes`: through a rename, as [`write_hook`], so a write
/// that fails leaves the old rules. One that cannot be opened for writing stays an error.
fn write_attrs(path: &Path, data: &[u8]) -> Result<(), Error> {
    let mode = match OpenOptions::new().write(true).open(path) {
        Ok(f) => f.metadata().map_err(msg)?.permissions().mode(),
        Err(e) if e.kind() == ErrorKind::NotFound => 0o644,
        Err(e) => return Err(path_error("open", path, &e)),
    };
    write_file_atomic(path, data, mode).map_err(msg)
}

/// Go `filepath.Join` of two paths. A name that is not UTF-8 is joined as it is, not cleaned:
/// its raw bytes must reach the file system (#382).
pub(super) fn join_raw(base: &Path, p: &Path) -> PathBuf {
    match (base.to_str(), p.to_str()) {
        (Some(base), Some(p)) => join(&[base, p]).into(),
        _ => base.join(p),
    }
}

/// Go `os.MkdirAll(path, 0o755)`: stat, recurse on the parent (its error names the parent), then
/// `Mkdir`; a failed `Mkdir` of a path that is now a directory is not an error.
pub(super) fn mkdir_all(path: &Path) -> Result<(), Error> {
    if let Ok(m) = fs::metadata(path) {
        if m.is_dir() {
            return Ok(());
        }
        return Err(path_error("mkdir", path, &io::Error::from_raw_os_error(20)));
    }
    let b = path.as_os_str().as_bytes();
    let mut i = b.len();
    while i > 0 && b[i - 1] == b'/' {
        i -= 1;
    }
    while i > 0 && b[i - 1] != b'/' {
        i -= 1;
    }
    // Go's `i` is the index of the separator, or 0 when there is none.
    let parent = Path::new(OsStr::from_bytes(&b[..i.saturating_sub(1)]));
    if !parent.as_os_str().is_empty() {
        mkdir_all(parent)?;
    }
    match DirBuilder::new().mode(0o755).create(path) {
        Ok(()) => Ok(()),
        Err(_) if fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) => Ok(()),
        Err(e) => Err(path_error("mkdir", path, &e)),
    }
}

/// Go `cmdHook`: `hook install|uninstall|status [path]`.
pub fn cmd_hook(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let Some(sub) = args.first() else {
        return Err(Error::Msg(HOOK_USAGE.to_string()));
    };
    let root = args
        .get(1)
        .map_or_else(|| PathBuf::from("."), PathBuf::from);
    match sub.as_encoded_bytes() {
        b"install" => hook_install(&root, stdout, stderr),
        b"uninstall" => hook_uninstall(&root, stdout, stderr),
        b"status" => hook_status(&root, stdout, stderr),
        _ => Err(Error::Msg(HOOK_USAGE.to_string())),
    }
}

/// The flag of a pending semantic re-extraction: `watch` writes it, a `--semantic` run removes it
/// (D-493). A relative `GRAPHIFY_OUT` is under `root`, where upstream writes the flag, not under
/// the current directory as in `out_dir_for`. An absolute one replaces `root` in `join`.
pub(super) fn needs_update_path(root: &Path) -> PathBuf {
    let out = crate::detect::graphify_out_env();
    let out = out.as_deref().unwrap_or(OsStr::new("graphify-out"));
    root.join(out).join("needs_update")
}

/// Upstream `watch.py` `_notify_only`.
fn notify_only(root: &str, stdout: Out<'_>) -> Result<(), Error> {
    let flag = needs_update_path(Path::new(root));
    if let Some(dir) = flag.parent() {
        std::fs::create_dir_all(dir).map_err(msg)?;
    }
    // Atomic: a link committed as the flag is replaced, not written through.
    write_file_atomic(&flag, b"1", 0o644).map_err(msg)?;
    w!(
        stdout,
        "\n[graphify watch] New or changed files detected in {root}\n\
         [graphify watch] Non-code files changed - semantic re-extraction requires LLM.\n\
         [graphify watch] Run `graphify build --semantic --backend bedrock` there to update the graph.\n\
         [graphify watch] Flag written to {}\n",
        go_lossy(flag.as_os_str().as_encoded_bytes())
    )
}

/// Upstream `check-update` (`watch.py` `check_update`): reports the `needs_update` flag of
/// `<path>`'s out directory. Cron-safe: a pending update is not a failure.
pub(super) fn cmd_check_update(
    args: &[OsString],
    stdout: Out<'_>,
    stderr: Out<'_>,
) -> Result<(), Error> {
    let Some(arg) = args.first() else {
        w!(stderr, "Usage: graphify check-update <path>\n")?;
        return Err(Error::Exit(1));
    };
    // Python `Path("")` is `.`.
    let arg = if arg.is_empty() { OsStr::new(".") } else { arg };
    let path = std::fs::canonicalize(arg)
        .or_else(|_| std::path::absolute(arg))
        .map_err(msg)?;
    if needs_update_path(&path).exists() {
        let root = go_lossy(path.as_os_str().as_encoded_bytes());
        w!(
            stdout,
            "[graphify check-update] Pending non-code changes in {root}.\n\
             [graphify check-update] Run `graphify build --semantic --backend bedrock` there to apply semantic re-extraction.\n"
        )?;
    }
    Ok(())
}

/// Set while this process waits for another writer's lock: that time is not its rebuild's.
pub(super) static WAITING: AtomicBool = AtomicBool::new(false);

/// D-1113 (upstream `_rebuild_timeout`): ends the process with exit 1 after
/// `GRAPHIFY_REBUILD_TIMEOUT` seconds of work (`default` when unset or not a number, 0 for no
/// limit) unless the returned guard is dropped first; `on_stop` runs before the exit. A thread
/// cannot be stopped from outside, so the process is; outputs are replaced atomically, so each is
/// the old or the new one.
pub(super) fn rebuild_watchdog(
    default: u64,
    on_stop: impl FnOnce() + Send + 'static,
) -> Option<mpsc::Sender<()>> {
    let mut left = std::env::var("GRAPHIFY_REBUILD_TIMEOUT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default);
    if left == 0 {
        return None;
    }
    let secs = left;
    let (guard, rx) = mpsc::channel::<()>();
    thread::spawn(move || {
        while left > 0 {
            if rx.recv_timeout(Duration::from_secs(1)) != Err(mpsc::RecvTimeoutError::Timeout) {
                return;
            }
            left -= u64::from(!WAITING.load(Ordering::Relaxed));
        }
        // On a thread of its own: a full stderr pipe must not keep the process alive.
        let last = thread::spawn(move || {
            // a closed stderr loses only the line
            let _ = writeln!(
                io::stderr(),
                "graphify: rebuild exceeded {secs}s (GRAPHIFY_REBUILD_TIMEOUT); stopped"
            );
            on_stop();
        });
        for _ in 0..20 {
            if last.is_finished() {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        // D-1250: the exit runs no destructor of the write it stops
        let _held = crate::fsutil::abandon_temps();
        std::process::exit(1);
    });
    Some(guard)
}

/// Go `cmdWatch`: `watch [path]` (`args[0]`, default `.`).
pub fn cmd_watch(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    // #570, D-323: `watch` takes no option; Go watches a path named like one, or drops it.
    let no_viz = args.iter().any(|a| a == "--no-viz");
    let args: Vec<OsString> = args.iter().filter(|a| *a != "--no-viz").cloned().collect();
    let bad = args.iter().find(|a| a.as_encoded_bytes().starts_with(b"-"));
    if let Some(a) = bad {
        let a = go_lossy(a.as_encoded_bytes());
        w!(stderr, "error: unknown watch option: {a}\n")?;
        return Err(Error::Exit(2));
    }
    if args.len() > 1 {
        w!(stderr, "error: watch accepts at most one path argument\n")?;
        return Err(Error::Exit(2));
    }
    let arg = args
        .first()
        .map_or_else(String::new, |a| go_lossy(a.as_encoded_bytes()));
    let (root, mut first) = if arg.is_empty() {
        // Same root as the first update, so the report title holds.
        (update_root("", false, env_force(), stderr)?, Vec::new())
    } else {
        let root = update_root(&arg, true, env_force(), stderr)?;
        let first = vec![OsString::from(&root)];
        (root, first)
    };
    let flag = no_viz.then(|| OsString::from("--no-viz"));
    first.extend(flag.clone());
    // Before the first update, so that a document edited during it is flagged.
    let mut docs = HashMap::new();
    watch_tick(Path::new(&root), &mut docs, stderr)?;
    match cmd_update(&first, stdout, stderr) {
        // A refused write, already reported: keep watching.
        Err(Error::Exit(1)) => {}
        r => r?,
    }
    w!(stdout, "watching for changes (Ctrl-C to stop)…\n")?;
    // D-003: no signal handler (it needs FFI to libc), so SIGINT and SIGTERM end the process with
    // the default signal exit where Go prints "stopped" and exits 0. Go's ticker drops ticks while
    // an update runs; sleeping after each pass is the same poll.
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let non_code = match watch_tick(Path::new(&root), &mut docs, stderr) {
            Ok(Some(non_code)) => non_code,
            Ok(None) => continue,
            Err(e) => {
                w!(stderr, "graphify: {e}\n")?;
                continue;
            }
        };
        let at = root.clone();
        // a stopped rebuild must not lose the change that `notify_only` below records
        let limit = rebuild_watchdog(600, move || {
            if non_code {
                let _ = notify_only(&at, &mut io::stderr());
            }
        });
        let mut update = vec![OsString::from(&root)];
        update.extend(flag.clone());
        let done = cmd_update(&update, stdout, stderr);
        drop(limit);
        match done {
            Ok(()) | Err(Error::Exit(1)) => {}
            Err(Error::BrokenPipe) => return Err(Error::BrokenPipe),
            Err(e) => w!(stderr, "graphify: {e}\n")?,
        }
        // As upstream: after the rebuild, even a failed one.
        if non_code {
            match notify_only(&root, stdout) {
                Ok(()) => {}
                Err(Error::BrokenPipe) => return Err(Error::BrokenPipe),
                Err(e) => w!(stderr, "graphify: {e}\n")?,
            }
        }
    }
}

/// Go `gitPath`: `git rev-parse <arg>` in `root`, as an absolute path.
fn git_path(root: &str, arg: &[&str]) -> Result<String, Error> {
    let out = match run(git(root).arg("rev-parse").args(arg)) {
        Ok(o) if o.status.success() => o.stdout,
        _ => return Err(Error::Msg(format!("{root} is not a git repository"))),
    };
    let mut p = trim_space(&go_lossy(&out)).to_string();
    if !is_abs(&p) {
        p = join(&[root, &p]);
    }
    abs(Path::new(&p)).map(|a| s(&a)).map_err(msg)
}

/// The top of the work tree, if it belongs to this repository. D-442: its `core.worktree` can
/// name any directory (another repository, or one that holds this one), so the `.git` found
/// there must lead back to the same git directory.
fn own_top(root: &str) -> Option<String> {
    let top = git_path(root, &["--show-toplevel"]).ok()?;
    // The user's own `GIT_WORK_TREE` overrides `core.worktree`: that top is their choice, and
    // it needs no `.git` (a dotfiles repository).
    if std::env::var_os("GIT_WORK_TREE").is_some() {
        return Some(top);
    }
    let ours = git_path(root, &["--absolute-git-dir"]).ok()?;
    let mut ask = git(&top);
    // an exported `GIT_DIR` would answer for any directory
    for k in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"] {
        ask.env_remove(k);
    }
    let out = run(ask.args(["rev-parse", "--absolute-git-dir"]))
        .ok()
        .filter(|o| o.status.success())?;
    let theirs = go_lossy(&out.stdout);
    (real_path(trim_space(&theirs)) == real_path(&ours)).then_some(top)
}

/// Go `realPath`: `p` with the symlinks of its longest existing prefix resolved.
fn real_path(p: &str) -> String {
    let mut p = p.to_string();
    let mut rest = String::new();
    loop {
        if let Ok(r) = eval_symlinks(Path::new(&p)) {
            return join(&[&s(&r), &rest]);
        }
        let parent = dir(&p);
        if parent == p {
            return join(&[&p, &rest]);
        }
        rest = join(&[&base(&p), &rest]);
        p = parent;
    }
}

/// Go `resolveHooksDir`: `(dir, effective)`, where hooks are written and git's effective hooks dir.
fn resolve_hooks_dir(root: &Path) -> Result<(PathBuf, PathBuf), Error> {
    let root = s(root);
    let effective = git_path(&root, &["--git-path", "hooks"])?;
    let common = git_path(&root, &["--git-common-dir"])?;
    let mut dir = join(&[&common, "hooks"]);
    let abs_root = abs(Path::new(&root)).map_or_else(|_| String::new(), |a| s(&a));
    // The work tree, not a subdirectory the caller named: husky's directory is outside that.
    let top = own_top(&root).unwrap_or(abs_root);
    let inside = rel(&real_path(&top), &real_path(&effective))
        .is_ok_and(|r| r != ".." && !r.starts_with("../"));
    if inside || real_path(&effective) == real_path(&dir) {
        dir.clone_from(&effective);
    }
    let mut effective = effective;
    // Upstream `_user_hooks_dir`: husky 9 points core.hooksPath at `.husky/_`, wrappers it
    // rewrites; the user's hooks are one directory up.
    if dir == effective && base(&dir) == "_" {
        dir = self::dir(&dir);
        effective.clone_from(&dir);
    }
    Ok((PathBuf::from(dir), PathBuf::from(effective)))
}

/// Where a new block goes in the user's hook: under husky 8's `. .../husky.sh`, which runs the
/// whole hook a second time and honours `HUSKY=0`, else under the `#!` line.
fn insert_at(b: &[u8]) -> usize {
    let mut at = 0;
    for line in b.split_inclusive(|&c| c == b'\n').take(10) {
        at += line.len();
        let text = line_text(line).trim_ascii();
        if text.starts_with(b". ") && text.windows(8).any(|w| w == b"husky.sh") {
            return at;
        }
    }
    match b.iter().position(|&c| c == b'\n') {
        _ if !b.starts_with(b"#!") => 0,
        Some(i) => i + 1,
        None => b.len(),
    }
}

/// Go `hookScript`, D-320/D-321: the block `hook_install` puts in hook `h`. `self_` is Go's
/// `self`; `sub` is the directory to update, relative to the work tree (empty: all of it).
fn hook_script(h: &str, self_: &str, sub: &str, viz_limit: Option<usize>) -> String {
    // A number, so nothing to quote; a run's own variable wins.
    let viz = viz_limit.map_or_else(String::new, |n| {
        format!("export GRAPHIFY_VIZ_NODE_LIMIT=\"${{GRAPHIFY_VIZ_NODE_LIMIT:-{n}}}\"\n")
    });
    let (args, state) = match h {
        "post-commit" => ("", COMMIT_GUARDS),
        "post-merge" => ("", MERGE_GUARDS),
        "post-checkout" => (POST_CHECKOUT_GUARDS, CHECKOUT_STATE_GUARDS),
        _ => (REWRITE_GUARDS, ""),
    };
    // Root resolved at hook time: shared hooks serve every worktree.
    // D-117: with GIT_DIR exported from a subdirectory `--show-toplevel` echoes that subdirectory,
    // so derive the root from the git dir first: the parent of a primary `.git`, the dirname of a
    // linked worktree's `gitdir` file, else git's own answer.
    // The subshell keeps each `exit` inside the block.
    format!(
        r#"{HOOK_MARKER}
(
set +eu
[ "${{GRAPHIFY_SKIP_HOOK:-0}}" = "1" ] && exit 0
# GRAPHIFY_OUT is trimmed, and a blank value, `.` or `..` is no output directory, as graphify
# itself reads it.
if [ -n "${{GRAPHIFY_OUT:-}}" ]; then
  GRAPHIFY_OUT=${{GRAPHIFY_OUT#"${{GRAPHIFY_OUT%%[![:space:]]*}}"}}
  GRAPHIFY_OUT=${{GRAPHIFY_OUT%"${{GRAPHIFY_OUT##*[![:space:]]}}"}}
fi
case "${{GRAPHIFY_OUT:-}}" in *[!./[:space:]]*) ;; *) unset GRAPHIFY_OUT ;; esac
{viz}{args}{ROOT_SNIPPET}{state}_gfy_sub={sub}
cd "$_gfy_root${{_gfy_sub:+/$_gfy_sub}}" 2>/dev/null || exit 0
# Nothing to update until a graph was built here.
[ -d "${{GRAPHIFY_OUT:-graphify-out}}" ] || exit 0
[ -z "${{GIT_DIR:-}}" ] || GIT_DIR=$_gfy_gd
_gfy_log=${{GRAPHIFY_REBUILD_LOG:-$HOME/.cache/graphify-rebuild.log}}
mkdir -p "$(dirname "$_gfy_log")" 2>/dev/null
true >>"$_gfy_log" 2>/dev/null || _gfy_log=/dev/null
echo "graphify: updating the graph in the background (log: $_gfy_log)" >&2
nohup /bin/sh -c '{RUNNER}' graphify-hook {exe} "$PWD" >>"$_gfy_log" 2>&1 </dev/null 3>&- 4>&- 5>&- 6>&- 7>&- 8>&- 9>&- &
)
{HOOK_END}
"#,
        sub = sh_quote(sub),
        exe = sh_quote(self_),
    )
}

/// The `viz_node_limit` of the `.graphifyrc` at the top of the work tree; a file that cannot be
/// used is a warning and sets none.
fn rc_viz_limit(root: &Path, stderr: Out<'_>) -> Result<Option<usize>, Error> {
    let top = own_top(&s(root)).unwrap_or_else(|| s(root));
    match ask_rc(&join(&[&top, ".graphifyrc"])) {
        Ok(rc) => Ok(rc.viz_node_limit),
        Err(e) => {
            w!(stderr, "  warning: ignoring project settings: {e}\n")?;
            Ok(None)
        }
    }
}

/// `root` relative to the top of its work tree, so `hook install pkg` updates `pkg` (#384).
fn work_tree_prefix(root: &str) -> Result<String, Error> {
    let out = match run(git(root).args(["rev-parse", "--show-prefix"])) {
        Ok(o) if o.status.success() => o.stdout,
        // Inside `.git` there is no work tree, so no subdirectory of one.
        _ => return Ok(String::new()),
    };
    let p = String::from_utf8(out)
        .map_err(|_| Error::Msg(format!("{root}: the directory name is not UTF-8")))?;
    let p = p.strip_suffix('\n').unwrap_or(&p);
    Ok(p.strip_suffix('/').unwrap_or(p).to_string())
}

/// Go `hookInstall`. D-321: a hook the user already has gets the block under its `#!` line, so
/// an `exit` or `exec` of the user's cannot skip it.
fn hook_install(root: &Path, stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let (hooks_dir, effective) = resolve_hooks_dir(root)?;
    mkdir_all(&hooks_dir)?;
    let self_ = self_exe()?;
    // `.` is the default, so it names the whole work tree wherever the command runs.
    let sub = if root == Path::new(".") {
        String::new()
    } else {
        work_tree_prefix(&s(root))?
    };
    let viz = rc_viz_limit(root, stderr)?;
    let mut installed = Vec::new();
    for h in MANAGED_GIT_HOOKS {
        let block = hook_script(h, &self_, &sub, viz);
        let path = hooks_dir.join(h);
        // Before the read: writing through a link changes a file the user shares.
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) {
            w!(stderr, "  warning: {h} is a symbolic link — skipping\n")?;
            continue;
        }
        let new = match fs::read(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => format!("#!/bin/sh\n{block}").into_bytes(),
            // A hook that cannot be read must not be written over.
            Err(e) => return Err(path_error("open", &path, &e)),
            Ok(b) => {
                if let Some((from, to)) = block_span(&b) {
                    [&b[..from], block.as_bytes(), &b[to..]].concat()
                } else if has_marker(&b) {
                    w!(
                        stderr,
                        "  warning: {h} has a graphify block with no end line — skipping\n"
                    )?;
                    continue;
                } else if has_python_block(&b) {
                    w!(
                        stderr,
                        "  warning: {h} has a hook of the Python graphify — skipping (run its `hook uninstall` first)\n"
                    )?;
                    continue;
                } else if !is_shell(&b) {
                    w!(
                        stderr,
                        "  warning: {h} already exists and is not a shell script — skipping\n"
                    )?;
                    continue;
                } else {
                    w!(stdout, "adding to the existing {h} hook\n")?;
                    // husky runs its user hooks with `sh`, whatever their mode.
                    if !hooks_dir.join("_").is_dir()
                        && fs::metadata(&path).is_ok_and(|m| m.permissions().mode() & 0o111 == 0)
                    {
                        w!(
                            stderr,
                            "  warning: {h} is not executable, so git does not run it\n"
                        )?;
                    }
                    let at = insert_at(&b);
                    let mut new = b[..at].to_vec();
                    if at > 0 && !new.ends_with(b"\n") {
                        new.push(b'\n');
                    }
                    new.extend_from_slice(block.as_bytes());
                    new.extend_from_slice(&b[at..]);
                    new
                }
            }
        };
        write_hook(&path, &new, stderr)?;
        installed.push(h);
    }
    w!(
        stdout,
        "installed git hooks ({}) → {}\n",
        installed.join(", "),
        s(&hooks_dir)
    )?;
    if !sub.is_empty() {
        w!(stdout, "the hooks update {sub}\n")?;
    }
    if effective != hooks_dir {
        w!(
            stderr,
            "  warning: git uses core.hooksPath={}, so these hooks are inactive: call them from there, or run `git config core.hooksPath {}`\n",
            s(&effective),
            sh_quote(&s(&hooks_dir))
        )?;
    }

    // The union merge driver only takes effect once registered (#1902).
    match register_merge_driver(&s(root), &attr_dir(root)?, &self_) {
        Err(e) => w!(
            stderr,
            "  warning: could not register graph.json merge driver: {e}\n"
        ),
        Ok(()) => w!(stdout, "registered graph.json union merge driver\n"),
    }
}

/// Go's `%q` form of `<self>`, run as `merge-driver %O %A %B`. D-441: git runs it with `sh`, which
/// expands `$` and backticks inside double quotes, and git itself expands `%`; such a path is
/// single-quoted, with `%` doubled.
fn driver_command(self_: &str) -> String {
    let go = quote(self_.as_bytes()).to_string();
    let plain = go == format!("\"{self_}\"") && !self_.contains(['$', '`', '%']);
    let word = if plain {
        go
    } else {
        sh_quote(self_).replace('%', "%%")
    };
    // D-662: as in `RUNNER`, a `graphify` on PATH that is this port stands in for a moved one.
    format!(
        r#"g={word}; [ -x "$g" ] || {{ g=$(command -v graphify) && "$g" --help 2>/dev/null | grep -q -e "--ref REV"; }} || {{ echo "graphify: the merge driver binary is gone and PATH has no graphify-rs: run graphify hook install again" >&2; exit 1; }}; "$g" merge-driver %O %A %B"#
    )
}

/// D-442: the directory whose `.gitattributes` gets the merge line. `.`, the default, is the
/// top of the work tree wherever the command runs, as for the hooks (D-322); another argument
/// names the directory whose graph it covers.
fn attr_dir(root: &Path) -> Result<String, Error> {
    if root == Path::new(".")
        && let Some(top) = own_top(&s(root))
    {
        return Ok(top);
    }
    abs(root).map(|p| s(&p)).map_err(msg)
}

/// Go `registerMergeDriver`.
fn register_merge_driver(root: &str, attrs: &str, self_: &str) -> Result<(), Error> {
    git_config(
        root,
        "merge.graphify.name",
        "graphify graph.json union merge",
    )?;
    let driver = driver_command(self_);
    git_config(root, "merge.graphify.driver", &driver)?;
    ensure_merge_attr(attrs)
}

/// Go `ensureMergeAttr`: appends the merge line to `<root>/.gitattributes` unless present.
fn ensure_merge_attr(root: &str) -> Result<(), Error> {
    let Some(want) = current_attr_line(root) else {
        return Err(Error::Msg(format!(
            "GRAPHIFY_OUT is not a directory inside {root}; no .gitattributes line written"
        )));
    };
    let path = join(&[root, ".gitattributes"]);
    let path = Path::new(&path);
    // D-443: a committed link must not take the line to a file outside the repository.
    if fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink()) {
        return Err(Error::Msg(format!(
            "{} is a symbolic link; add `{want}` to it yourself",
            s(path)
        )));
    }
    // Go `os.ReadFile`: a failed open is "open", a failed read (a directory: EISDIR) is "read".
    let mut data = Vec::new();
    match fs::File::open(path) {
        Ok(mut f) => {
            f.read_to_end(&mut data)
                .map_err(|e| path_error("read", path, &e))?;
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(path_error("open", path, &e)),
    }
    let is = |l: &[u8], line: &str| trim_space(&go_lossy(l)) == line;
    if data.split(|&b| b == b'\n').any(|l| is(l, &want)) {
        return Ok(()); // already registered
    }
    // The default line of an earlier install, when no graph is there.
    if want != MERGE_ATTR_LINE && !Path::new(&join(&[root, "graphify-out/graph.json"])).exists() {
        let kept: Vec<&[u8]> = data
            .split(|&b| b == b'\n')
            .filter(|l| !is(l, MERGE_ATTR_LINE))
            .collect();
        data = kept.join(&b'\n');
    }
    if !data.is_empty() && !data.ends_with(b"\n") {
        data.push(b'\n');
    }
    data.extend_from_slice(want.as_bytes());
    data.push(b'\n');
    write_attrs(path, &data)
}

/// Go `gitConfig`: sets a local git config key in `root`'s repository.
fn git_config(root: &str, key: &str, value: &str) -> Result<(), Error> {
    let (err, out) = match run(git(root).args(["config", key, value])) {
        Ok(o) if o.status.success() => return Ok(()),
        Ok(o) => (exit_text(o.status), [o.stdout, o.stderr].concat()),
        Err(e) => (e.to_string(), Vec::new()),
    };
    Err(Error::Msg(format!(
        "git config {key}: {err}: {}",
        trim_space(&go_lossy(&out))
    )))
}

/// Go `hookUninstall`.
fn hook_uninstall(root: &Path, stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let (hooks_dir, _) = resolve_hooks_dir(root)?;
    for h in MANAGED_GIT_HOOKS {
        let path = hooks_dir.join(h);
        let Ok(existing) = fs::read(&path) else {
            continue; // no such hook — nothing to remove
        };
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) {
            w!(stderr, "  warning: {h} is a symbolic link — skipping\n")?;
            continue;
        }
        let Some((from, to)) = block_span(&existing) else {
            w!(
                stderr,
                "  warning: {h} was not written by graphify — skipping\n"
            )?;
            continue;
        };
        let rest = [&existing[..from], &existing[to..]].concat();
        if matches!(
            rest.trim_ascii(),
            b"" | b"#!/bin/sh" | b"#!/bin/bash" | b"#!/usr/bin/env sh" | b"#!/usr/bin/env bash"
        ) {
            fs::remove_file(&path).map_err(|e| path_error("remove", &path, &e))?;
            w!(stdout, "removed {h}\n")?;
        } else {
            write_hook(&path, &rest, stderr)?;
            w!(stdout, "removed graphify from {h}\n")?;
        }
    }
    let top = attr_dir(root)?;
    // An older install wrote the line where it ran, so that file is cleaned too.
    let here = abs(root).map(|p| s(&p)).map_err(msg)?;
    if here != top {
        remove_merge_attr(&here, stderr)?;
    }
    unregister_merge_driver(&s(root), &top, stderr)
}

/// Go `unregisterMergeDriver`: missing keys or lines are not an error.
fn unregister_merge_driver(root: &str, attrs: &str, stderr: Out<'_>) -> Result<(), Error> {
    for key in ["merge.graphify.name", "merge.graphify.driver"] {
        let _ = run(git(root).args(["config", "--unset", key]));
    }
    remove_merge_attr(attrs, stderr)
}

/// Removes the merge line from `<root>/.gitattributes`.
fn remove_merge_attr(root: &str, stderr: Out<'_>) -> Result<(), Error> {
    let path = join(&[root, ".gitattributes"]);
    let path = Path::new(&path);
    let Ok(data) = fs::read(path) else {
        return Ok(());
    };
    let mut kept: Vec<&[u8]> = Vec::new();
    let mut removed = false;
    for line in data.split(|&b| b == b'\n') {
        if is_attr_line(line) {
            removed = true;
            continue;
        }
        kept.push(line);
    }
    if !removed {
        return Ok(());
    }
    if fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink()) {
        w!(
            stderr,
            "  warning: .gitattributes is a symbolic link — skipping\n"
        )?;
        return Ok(());
    }
    let joined = kept.join(&b"\n"[..]);
    // Our line was the only content: remove the file rather than leave an empty one.
    if trim_space(&go_lossy(&joined)).is_empty() {
        if let Err(e) = fs::remove_file(path) {
            w!(
                stderr,
                "  warning: could not remove .gitattributes: {}\n",
                path_error("remove", path, &e)
            )?;
        }
        return Ok(());
    }
    if let Err(e) = write_attrs(path, &joined) {
        w!(stderr, "  warning: could not update .gitattributes: {e}\n")?;
    }
    Ok(())
}

/// Go `hookStatus`.
fn hook_status(root: &Path, stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let (hooks_dir, effective) = resolve_hooks_dir(root)?;
    let (hooks_dir, effective) = (s(&hooks_dir), s(&effective));
    let self_ = self_exe().unwrap_or_default();
    let viz = rc_viz_limit(root, stderr)?;
    for h in MANAGED_GIT_HOOKS {
        let mut state = "not installed".to_string();
        if let Ok(existing) = fs::read(join(&[&hooks_dir, h]))
            && let Some((from, to)) = block_span(&existing)
        {
            state = "installed".to_string();
            let block = &existing[from..to];
            // The subdirectory of `hook install <dir>` is not part of being up to date, and the
            // limit is checked on its own.
            const LIMIT: &[u8] = b"export GRAPHIFY_VIZ_NODE_LIMIT=\"${GRAPHIFY_VIZ_NODE_LIMIT:-";
            let installed = block
                .split(|&c| c == b'\n')
                .find_map(|l| l.strip_prefix(LIMIT))
                .map(|l| go_lossy(l).trim_end_matches(['}', '"']).to_string());
            let without_sub = |b: &[u8]| -> Vec<u8> {
                b.split(|&c| c == b'\n')
                    .filter(|l| !l.starts_with(b"_gfy_sub=") && !l.starts_with(LIMIT))
                    .collect::<Vec<_>>()
                    .join(&b'\n')
            };
            if let Some(want) = viz
                && installed.as_deref() != Some(want.to_string().as_str())
            {
                let has = installed.as_deref().unwrap_or("unset");
                state += &format!(
                    " (out of date: hook has limit {has}, .graphifyrc has {want}; run graphify hook install)"
                );
            } else if without_sub(block) != without_sub(hook_script(h, &self_, "", None).as_bytes())
            {
                state += " (out of date: run graphify hook install)";
            }
            if effective != hooks_dir {
                state += &format!(" (inactive: core.hooksPath={effective})");
            }
        }
        w!(stdout, "{h}: {state}\n")?;
    }
    w!(stdout, "merge-driver: {}\n", merge_driver_status(root))
}

/// Go `mergeDriverStatus`: `registered`, `partial` or `not registered`.
fn merge_driver_status(root: &Path) -> String {
    let attrs = attr_dir(root).unwrap_or_else(|_| s(root));
    let root = s(root);
    let driver = run(git(&root).args(["config", "--get", "merge.graphify.driver"]))
        .ok()
        .filter(|o| o.status.success())
        .map(|o| go_lossy(&o.stdout));
    let want = current_attr_line(&attrs);
    let attr = fs::read(join(&[&attrs, ".gitattributes"])).is_ok_and(|d| {
        d.split(|&b| b == b'\n')
            .any(|l| Some(trim_space(&go_lossy(l))) == want.as_deref())
    });
    // A driver for another binary may name one that is gone.
    let stale = driver
        .as_deref()
        .is_some_and(|d| self_exe().is_ok_and(|me| trim_space(d) != driver_command(&me)));
    match (driver.is_some(), attr) {
        (true, true) if stale => "registered (out of date: run graphify hook install)",
        (true, true) => "registered",
        (true, false) | (false, true) => "partial",
        (false, false) => "not registered",
    }
    .to_string()
}

/// Go `watchTick`: `Some` when a collected file differs from the cache on disk, or a document
/// from `docs`; the value says whether a document did. `docs` holds the document hashes (size
/// and time for one the walk only reads under `--semantic`) of the
/// last tick: any other `update` rewrites the cache, which would hide the change.
fn watch_tick(
    root: &Path,
    docs: &mut HashMap<String, Option<String>>,
    stderr: Out<'_>,
) -> Result<Option<bool>, Error> {
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    let out = out_dir_for(&s(root));
    activate_languages(&s(root), stderr)?;
    let mut rep = detect::collect_files_in_scope(root, workers, &read_scope(&out)).map_err(msg)?;
    settle_google(&out, google_env(), &mut rep.docs);
    let files = &rep.files;
    let prev = cache::load(
        Path::new(&join(&[&out, cache::FILE_NAME])),
        &cache_stamp(),
        workers,
    );
    let prev_stat = cache::load_stat(
        Path::new(&join(&[&out, cache::STAT_FILE_NAME])),
        &cache_stamp(),
    );
    let none = cache::StatEntry::default();
    let mut seen = HashSet::new();
    let (mut changed, mut non_code) = (false, false);
    let mut now = HashMap::new();
    for f in files {
        // filepath.ToSlash is the identity on unix.
        seen.insert(f.as_str());
        let ps = prev_stat.get(f);
        // The lossy name is only the cache key (D-008); I/O takes the raw path.
        let raw = rep.raw.get(f).map_or(Path::new(f), PathBuf::as_path);
        // An unreadable file that was collected counts as a change.
        let hash =
            cache::hash_file(&root.join(raw), ps.unwrap_or(&none), ps.is_some()).map(|(h, _, _)| h);
        changed |= hash
            .as_ref()
            .is_none_or(|h| prev.get(f).is_none_or(|e| e.hash != *h));
        // A saved query result under graphify-out is not the user's edit.
        if detect::is_document(f) && !f.starts_with("graphify-out/") {
            non_code |= docs.get(f) != Some(&hash);
            now.insert(f.clone(), hash);
        }
    }
    // Not in the cache, and some are large: a stat tells an edit.
    for f in &rep.docs {
        let raw = rep.raw.get(f).map_or(Path::new(f), PathBuf::as_path);
        let sig = Some(sig_of(&root.join(raw)));
        non_code |= docs.get(f) != Some(&sig);
        now.insert(f.clone(), sig);
    }
    changed |= docs.keys().any(|f| !now.contains_key(f));
    *docs = now;
    // A previously-graphed file was removed: no flag, the rebuild drops its nodes.
    changed |= prev.keys().any(|f| !seen.contains(f.as_str()));
    Ok((changed || non_code).then_some(non_code))
}

#[cfg(test)]
#[path = "tests/hook_mergedriver_status.rs"]
mod hook_mergedriver_status_tests;
#[cfg(test)]
#[path = "tests/hook_mergedriver.rs"]
mod hook_mergedriver_tests;
#[cfg(test)]
#[path = "tests/hook_postcheckout.rs"]
mod hook_postcheckout_tests;
#[cfg(test)]
#[path = "tests/hook_run.rs"]
mod hook_run_tests;
#[cfg(test)]
#[path = "tests/maint_util.rs"]
pub(crate) mod maint_util;
#[cfg(test)]
#[path = "tests/maintenance.rs"]
mod maintenance_tests;
