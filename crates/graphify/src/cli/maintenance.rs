//! Port of `maintenance.go`: `hook` and `watch`.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;

use gostd::filepath::{abs, base, dir, eval_symlinks, is_abs, join, rel};
use gostd::strconv::quote;
use gostd::strings::trim_space;

use super::main::{cache_stamp, cmd_update, env_force, out_dir_for, update_root};
use super::{Error, Out, msg, path_error};
use crate::cache;
use crate::detect::{self, go_lossy};

/// Go `hookMarker`: tags hook scripts graphify wrote.
const HOOK_MARKER: &str = "# graphify-managed hook";

/// Go `mergeAttrLine`: wires `graphify-out/graph.json` to the union merge driver.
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

/// Upstream `hooks.py` (#356): after the rebuild, refresh LESSONS.md when saved outcomes exist.
const REFLECT_SNIPPET: &str =
    " && cd \"$_gfy_root\" && ls graphify-out/memory/*.md >/dev/null 2>&1 && ";

/// Go `managedGitHooks`.
const MANAGED_GIT_HOOKS: [&str; 3] = ["post-commit", "post-merge", "post-checkout"];

const HOOK_USAGE: &str = "usage: graphify hook <install|uninstall|status> [path]";

/// A path as the Go string (plan R3).
fn s(p: &Path) -> String {
    go_lossy(p.as_os_str().as_encoded_bytes())
}

/// `git -C root`.
fn git(root: &str) -> Command {
    let mut c = Command::new("git");
    c.arg("-C").arg(root);
    c
}

/// Go `cmd.Run()` with no stdio set: all three are the null device.
fn quiet(c: &mut Command) -> &mut Command {
    c.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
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

/// Go `strings.Contains(string(b), hookMarker)`.
fn has_marker(b: &[u8]) -> bool {
    b.windows(HOOK_MARKER.len())
        .any(|w| w == HOOK_MARKER.as_bytes())
}

/// Go `strings.TrimSpace(line) == mergeAttrLine`.
fn is_attr_line(line: &[u8]) -> bool {
    trim_space(&go_lossy(line)) == MERGE_ATTR_LINE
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

/// Go `os.RemoveAll`: `Remove` (unlink, then rmdir) first; a missing path is not an error; else
/// the parent is opened and the entry removed from it.
pub(super) fn remove_all(path: &str) -> Result<(), Error> {
    if path.is_empty() {
        return Ok(());
    }
    let p = Path::new(path);
    let e = match fs::remove_file(p) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    let e = match fs::remove_dir(p) {
        Ok(()) => return Ok(()),
        // Go `Remove`: the rmdir error, unless it is ENOTDIR.
        Err(e1) if e1.raw_os_error() != Some(20) => e1,
        Err(_) => e,
    };
    if e.kind() == ErrorKind::NotFound {
        return Ok(());
    }
    // Go `splitPath`.
    let t = path.trim_end_matches('/');
    let t = if t.is_empty() { &path[..1] } else { t };
    let (parent, base) = match t.rfind('/') {
        Some(0) => ("/", &t[1..]),
        Some(i) => (&t[..i], &t[i + 1..]),
        None => (".", t),
    };
    let f = match fs::File::open(parent) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(path_error("open", Path::new(parent), &e)),
    };
    // unlinkat on a parent that is not a directory fails with ENOTDIR.
    if f.metadata().is_ok_and(|m| !m.is_dir()) {
        return Err(path_error(
            "unlinkat",
            Path::new(&format!("{parent}/{base}")),
            &io::Error::from_raw_os_error(20),
        ));
    }
    match fs::remove_dir_all(p) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(path_error("unlinkat", p, &e)),
        _ => Ok(()),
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
        b"status" => hook_status(&root, stdout),
        _ => Err(Error::Msg(HOOK_USAGE.to_string())),
    }
}

/// Go `cmdWatch`: `watch [path]` (`args[0]`, default `.`).
pub fn cmd_watch(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let arg = args
        .first()
        .map_or_else(String::new, |a| go_lossy(a.as_encoded_bytes()));
    let (root, first) = if arg.is_empty() {
        // Same root as the first update, so the report title holds.
        (update_root("", false, env_force(), stderr)?, Vec::new())
    } else {
        let root = update_root(&arg, true, env_force(), stderr)?;
        let first = vec![OsString::from(&root)];
        (root, first)
    };
    cmd_update(&first, stdout, stderr)?;
    w!(stdout, "watching for changes (Ctrl-C to stop)…\n")?;
    // D-003: no signal handler (it needs FFI to libc), so SIGINT and SIGTERM end the process with
    // the default signal exit where Go prints "stopped" and exits 0. Go's ticker drops ticks while
    // an update runs; sleeping after each pass is the same poll.
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let changed = match watch_tick(Path::new(&root)) {
            Ok(c) => c,
            Err(e) => {
                w!(stderr, "graphify: {e}\n")?;
                continue;
            }
        };
        if changed {
            match cmd_update(&[OsString::from(&root)], stdout, stderr) {
                Ok(()) => {}
                Err(Error::BrokenPipe) => return Err(Error::BrokenPipe),
                Err(e) => w!(stderr, "graphify: {e}\n")?,
            }
        }
    }
}

/// Go `gitPath`: `git rev-parse <arg>` in `root`, as an absolute path.
fn git_path(root: &str, arg: &[&str]) -> Result<String, Error> {
    let out = match git(root).arg("rev-parse").args(arg).output() {
        Ok(o) if o.status.success() => o.stdout,
        _ => return Err(Error::Msg(format!("{root} is not a git repository"))),
    };
    let mut p = trim_space(&go_lossy(&out)).to_string();
    if !is_abs(&p) {
        p = join(&[root, &p]);
    }
    abs(Path::new(&p)).map(|a| s(&a)).map_err(msg)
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
    let inside = rel(&real_path(&abs_root), &real_path(&effective))
        .is_ok_and(|r| r != ".." && !r.starts_with("../"));
    if inside || real_path(&effective) == real_path(&dir) {
        dir.clone_from(&effective);
    }
    Ok((PathBuf::from(dir), PathBuf::from(effective)))
}

/// Go `hookScript`: the exact text `hook_install` writes for hook `h`; `self_` is Go's `self`.
fn hook_script(h: &str, self_: &str) -> String {
    // Root resolved at hook time: shared hooks serve every worktree.
    // D-117: with GIT_DIR exported from a subdirectory `--show-toplevel` echoes that subdirectory,
    // so derive the root from the git dir first: the parent of a primary `.git`, the dirname of a
    // linked worktree's `gitdir` file, else git's own answer.
    let body = format!(
        "{ROOT_SNIPPET}{exe} update \"$_gfy_root\" >/dev/null 2>&1{REFLECT_SNIPPET}{exe} reflect >/dev/null 2>&1 || true\n",
        exe = quote(self_.as_bytes())
    );
    if h == "post-checkout" {
        return format!("#!/bin/sh\n{HOOK_MARKER}\n{POST_CHECKOUT_GUARDS}{body}");
    }
    format!("#!/bin/sh\n{HOOK_MARKER}\n{body}")
}

/// Go `hookInstall`.
fn hook_install(root: &Path, stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let (hooks_dir, _) = resolve_hooks_dir(root)?;
    mkdir_all(&hooks_dir)?;
    let self_ = self_exe()?;
    let abs_root = abs(root).map_err(msg)?;
    let mut installed = Vec::new();
    for h in MANAGED_GIT_HOOKS {
        let script = hook_script(h, &self_);
        let path = hooks_dir.join(h);
        if fs::read(&path).is_ok_and(|b| !has_marker(&b)) {
            w!(
                stderr,
                "  warning: {h} already exists and was not written by graphify — skipping\n"
            )?;
            continue;
        }
        write_file(&path, script.as_bytes(), 0o755)?;
        installed.push(h);
    }
    w!(
        stdout,
        "installed git hooks ({}) → {}\n",
        installed.join(", "),
        s(&hooks_dir)
    )?;

    // The union merge driver only takes effect once registered (#1902).
    match register_merge_driver(&s(&abs_root), &self_) {
        Err(e) => w!(
            stderr,
            "  warning: could not register graph.json merge driver: {e}\n"
        ),
        Ok(()) => w!(stdout, "registered graph.json union merge driver\n"),
    }
}

/// Go `registerMergeDriver`.
fn register_merge_driver(root: &str, self_: &str) -> Result<(), Error> {
    git_config(
        root,
        "merge.graphify.name",
        "graphify graph.json union merge",
    )?;
    let driver = format!("{} merge-driver %O %A %B", quote(self_.as_bytes()));
    git_config(root, "merge.graphify.driver", &driver)?;
    ensure_merge_attr(root)
}

/// Go `ensureMergeAttr`: appends the merge line to `<root>/.gitattributes` unless present.
fn ensure_merge_attr(root: &str) -> Result<(), Error> {
    let path = join(&[root, ".gitattributes"]);
    let path = Path::new(&path);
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
    if data.split(|&b| b == b'\n').any(is_attr_line) {
        return Ok(()); // already registered
    }
    if !data.is_empty() && !data.ends_with(b"\n") {
        data.push(b'\n');
    }
    data.extend_from_slice(MERGE_ATTR_LINE.as_bytes());
    data.push(b'\n');
    write_file(path, &data, 0o644)
}

/// Go `gitConfig`: sets a local git config key in `root`'s repository.
fn git_config(root: &str, key: &str, value: &str) -> Result<(), Error> {
    let (err, out) = match git(root).args(["config", key, value]).output() {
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
        if !has_marker(&existing) {
            w!(
                stderr,
                "  warning: {h} was not written by graphify — skipping\n"
            )?;
            continue;
        }
        fs::remove_file(&path).map_err(|e| path_error("remove", &path, &e))?;
        w!(stdout, "removed {h}\n")?;
    }
    unregister_merge_driver(&s(root), stderr)
}

/// Go `unregisterMergeDriver`: missing keys or lines are not an error.
fn unregister_merge_driver(root: &str, stderr: Out<'_>) -> Result<(), Error> {
    for key in ["merge.graphify.name", "merge.graphify.driver"] {
        let _ = quiet(git(root).args(["config", "--unset", key])).status();
    }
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
    if let Err(e) = write_file(path, &joined, 0o644) {
        w!(stderr, "  warning: could not update .gitattributes: {e}\n")?;
    }
    Ok(())
}

/// Go `hookStatus`.
fn hook_status(root: &Path, stdout: Out<'_>) -> Result<(), Error> {
    let (hooks_dir, effective) = resolve_hooks_dir(root)?;
    let (hooks_dir, effective) = (s(&hooks_dir), s(&effective));
    let self_ = self_exe().unwrap_or_default();
    for h in MANAGED_GIT_HOOKS {
        let mut state = "not installed".to_string();
        if let Ok(existing) = fs::read(join(&[&hooks_dir, h]))
            && has_marker(&existing)
        {
            state = "installed".to_string();
            if existing != hook_script(h, &self_).as_bytes() {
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
    let root = s(root);
    let driver = quiet(git(&root).args(["config", "--get", "merge.graphify.driver"]))
        .status()
        .is_ok_and(|st| st.success());
    let attr = fs::read(join(&[&root, ".gitattributes"]))
        .is_ok_and(|d| d.split(|&b| b == b'\n').any(is_attr_line));
    match (driver, attr) {
        (true, true) => "registered",
        (true, false) | (false, true) => "partial",
        (false, false) => "not registered",
    }
    .to_string()
}

/// Go `watchTick`: whether any collected file differs from the cache on disk.
fn watch_tick(root: &Path) -> Result<bool, Error> {
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    let rep = detect::collect_files_report(root, workers).map_err(msg)?;
    let files = &rep.files;
    let out = out_dir_for(&s(root));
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
    for f in files {
        // filepath.ToSlash is the identity on unix.
        seen.insert(f.as_str());
        let ps = prev_stat.get(f);
        // The lossy name is only the cache key (D-008); I/O takes the raw path.
        let raw = rep.raw.get(f).map_or(Path::new(f), PathBuf::as_path);
        let Some((h, _, _)) = cache::hash_file(&root.join(raw), ps.unwrap_or(&none), ps.is_some())
        else {
            return Ok(true); // unreadable now but collected — treat as a change
        };
        if prev.get(f).is_none_or(|e| e.hash != h) {
            return Ok(true);
        }
    }
    // A previously-graphed file was removed.
    Ok(prev.keys().any(|f| !seen.contains(f.as_str())))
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
#[path = "tests/maint_util.rs"]
pub(crate) mod maint_util;
#[cfg(test)]
#[path = "tests/maintenance.rs"]
mod maintenance_tests;
