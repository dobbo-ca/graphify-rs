//! Upstream `export.py` `backup_if_protected`: a dated copy of a graph that cost model calls or
//! hand work, before a run replaces it (#1028, D-1291).

use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use gostd::json::Value;

use super::save_result::civil_from_days;
use super::semantic::has_layer;
use super::{Error, Out};
use crate::fsutil::write_atomic;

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
    let Some(Value::Object(ref m)) = fs::read(labels)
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
        && matches!((fs::read(a), fs::read(b)), (Ok(x), Ok(y)) if x == y)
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
    let (mut copied, mut failed) = (0, Vec::new());
    for name in ARTIFACTS {
        let src = out.join(name);
        if !is_file(&src) {
            continue;
        }
        // Through a rename: a link at the destination is replaced, not written through.
        let done = File::open(&src).and_then(|mut f| {
            write_atomic(&to.join(name), 0o644, |w| io::copy(&mut f, w).map(|_| ()))
        });
        match done {
            Ok(()) => copied += 1,
            Err(_) => failed.push(name),
        }
    }
    Ok((copied, failed))
}

/// Copies the artifacts of `out_dir` to `<out_dir>/<YYYY-MM-DD>/` when its graph.json has a
/// semantic layer or named communities. A failure warns and never stops the write.
pub(super) fn backup_if_protected(
    out_dir: &str,
    stdout: Out<'_>,
    stderr: Out<'_>,
) -> Result<(), Error> {
    let out = Path::new(out_dir);
    let graph = out.join("graph.json");
    if std::env::var_os("GRAPHIFY_NO_BACKUP").is_some_and(|v| !v.is_empty()) || !is_file(&graph) {
        return Ok(());
    }
    let curated = curated(&out.join(".graphify_labels.json"));
    // graphify-rs writes no marker: its semantic layer is the cache or the concept nodes.
    let semantic = out.join(".graphify_semantic_marker").exists() || has_layer(out_dir);
    let reason = match (semantic, curated) {
        (true, true) => "semantic+curated",
        (true, false) => "semantic",
        (false, true) => "curated",
        (false, false) => return Ok(()),
    };
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    let day = format!("{y:04}-{m:02}-{d:02}");
    let to = out.join(&day);
    // Today's copy is complete and of this graph: nothing to do.
    if fs::symlink_metadata(&to).is_ok_and(|m| m.is_dir())
        && same_content(&graph, &to.join("graph.json"))
        && ARTIFACTS
            .iter()
            .all(|n| !is_file(&out.join(n)) || is_file(&to.join(n)))
    {
        return Ok(());
    }
    match copy(out, &to) {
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
    }
}
