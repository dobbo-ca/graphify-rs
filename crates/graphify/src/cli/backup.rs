//! Upstream `export.py` `backup_if_protected`: a dated copy of a graph that cost model calls or
//! hand work, before a run replaces it (#1028, D-1291).

use std::fs;
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use gostd::json::Value;

use super::main::read_file;
use super::save_result::civil_from_days;
use super::semantic::has_layer;
use super::{Error, Out, msg};
use crate::fsutil::{remove_stale_temps, write_file_atomic};

/// Upstream `_BACKUP_ARTIFACTS`.
const ARTIFACTS: [&str; 7] = [
    "graph.json",
    "GRAPH_REPORT.md",
    ".graphify_labels.json",
    ".graphify_analysis.json",
    "manifest.json",
    ".graphify_semantic_marker",
    "cost.json",
];

/// A regular file, not a link: the out directory can be repository content, and a copy of a
/// link's target would put a file from elsewhere into it.
fn is_file(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_file())
}

/// A community name that is not the default `Community <id>`.
fn curated(labels: &Path) -> bool {
    if !is_file(labels) {
        return false;
    }
    let Some(Value::Object(ref m)) = read_file(labels)
        .ok()
        .and_then(|b| gostd::json::unmarshal::<Value>(&b).ok())
    else {
        return false;
    };
    m.iter()
        .any(|(k, v)| !matches!(v, Value::String(s) if *s == format!("Community {k}")))
}

fn same_content(a: &Path, b: &Path) -> bool {
    let len = |p: &Path| {
        fs::symlink_metadata(p)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len())
    };
    len(a).is_some()
        && len(a) == len(b)
        && matches!((read_file(a), read_file(b)), (Ok(x), Ok(y)) if x == y)
}

/// Through a rename: a link at `to` is replaced, not written through.
fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    write_file_atomic(to, &read_file(from)?, 0o644)
}

/// Copies the artifacts of `out` into `to`: how many, and the names that were not copied.
fn copy(out: &Path, to: &Path) -> io::Result<(usize, Vec<&'static str>)> {
    // Not `create_dir_all`: a link at the dated name must not be followed.
    match fs::create_dir(to) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    if !fs::symlink_metadata(to)?.is_dir() {
        return Err(io::Error::other(format!(
            "{} is not a directory",
            to.display()
        )));
    }
    // Of a copy that was killed.
    remove_stale_temps(to);
    let (mut copied, mut failed) = (0, Vec::new());
    for name in ARTIFACTS {
        let src = out.join(name);
        if !is_file(&src) {
            continue;
        }
        match copy_file(&src, &to.join(name)) {
            Ok(()) => copied += 1,
            Err(_) => failed.push(name),
        }
    }
    Ok((copied, failed))
}

/// Why the graph of `out_dir` is copied before a new one replaces it: it has a semantic layer
/// or named communities. Asked before the run writes anything there.
pub(super) fn protected(out_dir: &str) -> Option<&'static str> {
    let out = Path::new(out_dir);
    if std::env::var_os("GRAPHIFY_NO_BACKUP").is_some_and(|v| !v.is_empty())
        || !is_file(&out.join("graph.json"))
    {
        return None;
    }
    let curated = curated(&out.join(".graphify_labels.json"));
    // graphify-rs writes no marker: its semantic layer is the cache or the concept nodes.
    let semantic = out.join(".graphify_semantic_marker").exists() || has_layer(out_dir);
    match (semantic, curated) {
        (true, true) => Some("semantic+curated"),
        (true, false) => Some("semantic"),
        (false, true) => Some("curated"),
        (false, false) => None,
    }
}

/// Copies the artifacts of `out` to `<out>/<YYYY-MM-DD>/`. A failure warns, and so does not
/// stop the write: nothing here is an error, a closed pipe included.
fn backup(out: &Path, reason: &str, stdout: Out<'_>, stderr: Out<'_>) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    let day = format!("{y:04}-{m:02}-{d:02}");
    let to = out.join(&day);
    // Today's copy holds every artifact as it is now: nothing to do.
    if fs::symlink_metadata(&to).is_ok_and(|m| m.is_dir())
        && ARTIFACTS.iter().all(|n| {
            let src = out.join(n);
            !is_file(&src) || same_content(&src, &to.join(n))
        })
    {
        return;
    }
    let _ = match copy(out, &to) {
        Ok((copied, failed)) if failed.is_empty() => w!(
            stdout,
            "[graphify] backed up {reason} graph ({copied} files) -> {day}/\n"
        ),
        Ok((_, failed)) => w!(
            stderr,
            "[graphify] warning: backup incomplete - could not copy {} -> {day}/ - continuing with overwrite\n",
            failed.join(", ")
        ),
        Err(e) => w!(
            stderr,
            "[graphify] warning: backup failed ({e}) - continuing with overwrite\n"
        ),
    };
}

/// Writes graph.json of `out_dir` with `write`. For a [`protected`] one the new graph is made
/// beside it first, and the artifacts are copied only if it differs.
pub(super) fn replace_graph(
    out_dir: &str,
    reason: Option<&str>,
    write: impl FnOnce(&Path) -> Result<(), Error>,
    stdout: Out<'_>,
    stderr: Out<'_>,
) -> Result<(), Error> {
    let out = Path::new(out_dir);
    let graph = out.join("graph.json");
    let Some(reason) = reason else {
        return write(&graph);
    };
    let next = out.join(".graph.json.next");
    // One that a killed run left is no graph to compare with.
    let _ = fs::remove_file(&next);
    write(&next)?;
    if !same_content(&next, &graph) {
        backup(out, reason, stdout, stderr);
    }
    fs::rename(&next, &graph).map_err(msg)
}
