//! D-523, D-1320: `build`, `update`, `watch` and `cluster-only` write `graph.html` when it is
//! missing, and the pages graphify made follow graph.json (upstream `watch.py`, #375).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use super::main::rc_for;
use super::{Error, Out};
use crate::detect::dir_names;
use crate::export;
use crate::model::{Graph, Text};

/// A node limit: whether it is below 0, and its size. A number too large to hold is no limit.
pub(super) fn node_limit(v: &str) -> Option<(bool, usize)> {
    let v = gostd::strings::trim_space(v);
    let digits = v.strip_prefix(['+', '-']).unwrap_or(v);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let size = digits.parse().unwrap_or(usize::MAX);
    Some((v.starts_with('-') && size > 0, size))
}

/// Upstream `_viz_node_limit`: `GRAPHIFY_VIZ_NODE_LIMIT` when it is a number, 0 for a number
/// below 0. 0 is no page.
fn env_limit() -> Option<usize> {
    let v = std::env::var("GRAPHIFY_VIZ_NODE_LIMIT").ok()?;
    node_limit(&v).map(|(below, size)| if below { 0 } else { size })
}

/// The text of `path` when it is a regular file, not a link.
fn read_own(path: &Path) -> Option<String> {
    fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_file())
        .then(|| fs::read_to_string(path).ok())
        .flatten()
}

fn head(template: &str) -> &str {
    template.split("@@").next().unwrap_or_default()
}

/// Whether `page` starts and ends as a page of `template` does, with `footer` before that end.
/// Text that only quotes either is a user's own file.
fn ours(page: &str, template: &str, footer: &str) -> bool {
    let tail = template.rsplit("@@").next().unwrap_or_default();
    page.starts_with(head(template)) && page.strip_suffix(tail).is_some_and(|p| p.ends_with(footer))
}

/// The graph and communities graph.json was just written from.
pub(super) type Written<'a> = (&'a Graph, &'a BTreeMap<i64, Vec<Text>>);

/// Renders `graph.html` when it is missing or graphify's own. One of our own that is not to be
/// rendered (`html`, a limit of 0) or cannot be is removed, as it shows an older graph. A page
/// that cannot be written is a warning.
pub(super) fn graph_page(
    out_dir: &str,
    html: bool,
    no_hulls: bool,
    mem: Option<Written<'_>>,
    stderr: Out<'_>,
) -> Result<(), Error> {
    let dir = Path::new(out_dir);
    let (graph, labels) = (dir.join("graph.json"), dir.join(".graphify_labels.json"));
    let page = dir.join("graph.html");
    let missing =
        matches!(fs::symlink_metadata(&page), Err(e) if e.kind() == io::ErrorKind::NotFound);
    let old = read_own(&page);
    // A Canvas page keeps the limit it was made with.
    let kept = match &old {
        Some(p) if ours(p, export::HTML_LARGE_PAGE, "") => p[head(export::HTML_LARGE_PAGE).len()..]
            .split('"')
            .next()
            .and_then(|n| n.parse().ok()),
        Some(p) if ours(p, export::HTML_PAGE, "") => None,
        _ if missing && html => None,
        _ => return Ok(()),
    };
    drop(old);
    let limit = env_limit().or(kept).unwrap_or(export::MAX_NODES_FOR_VIZ);
    let done = (html && limit > 0).then(|| {
        // The flag wins over the rc key, as in `export html`.
        let hulls = if no_hulls {
            Some(false)
        } else {
            rc_for(&graph.to_string_lossy(), stderr).viz_hulls
        };
        mem.and_then(|(g, c)| export::html_from_graph(g, c, &graph, &labels, &page, limit, hulls))
            .unwrap_or_else(|| export::html_from_json(&graph, &labels, &page, limit, hulls))
    });
    match done {
        Some(Ok(export::Html::Full | export::Html::Aggregated { .. })) => Ok(()),
        Some(Err(e)) if missing => {
            // Best effort: the page never fails the run.
            let _ = w!(
                stderr,
                "[graphify] WARNING: {} not written: {e}\n",
                page.display()
            );
            Ok(())
        }
        _ if missing => Ok(()),
        // Turned off: the page may well show this graph.
        None if !html || limit == 0 => match fs::remove_file(&page) {
            Ok(()) => w!(
                stderr,
                "[graphify] removed {}: the page is turned off\n",
                page.display()
            ),
            Err(e) => w!(
                stderr,
                "[graphify] WARNING: {} cannot be removed: {e}\n",
                page.display()
            ),
        },
        done => remove(&page, done.and_then(Result::err), stderr),
    }
}

/// For a run that wrote no graph: writes a missing `graph.html`, and follows a changed
/// `GRAPHIFY_VIZ_NODE_LIMIT`. `nodes` and `communities` are those of graph.json, so that a run
/// with no page to make reads nothing.
pub(super) fn unchanged(
    out_dir: &str,
    nodes: i64,
    communities: i64,
    stderr: Out<'_>,
) -> Result<(), Error> {
    let (nodes, communities) = (nodes.max(0) as usize, communities.max(0) as usize);
    let max = export::MAX_NODES_FOR_VIZ;
    let limit = env_limit();
    let page = Path::new(out_dir).join("graph.html");
    let wanted = match fs::symlink_metadata(&page) {
        Err(_) => {
            let limit = limit.unwrap_or(max);
            limit > 0
                && communities > 0
                && (nodes <= limit || (2..=limit.max(max)).contains(&communities))
        }
        Ok(m) => match limit {
            Some(0) => true,
            // Over 5000 nodes the limit picks the Canvas page or the community view.
            Some(limit) if nodes > max && m.is_file() => {
                let want = head(export::HTML_LARGE_PAGE).as_bytes();
                // The head of a Canvas page, and room for the limit after it.
                let mut start = Vec::new();
                let read = fs::File::open(&page).and_then(|f| {
                    io::Read::read_to_end(
                        &mut io::Read::take(f, want.len() as u64 + 21),
                        &mut start,
                    )
                });
                let old: Option<usize> = read
                    .ok()
                    .and_then(|_| start.strip_prefix(want))
                    .and_then(|rest| rest.split(|&c| c == b'"').next())
                    .and_then(|n| std::str::from_utf8(n).ok()?.parse().ok());
                // The graph itself, or that of its communities.
                let large = |l: usize| nodes <= l || (communities > max && communities <= l);
                match old {
                    Some(old) => !large(limit) || (nodes <= old) != (nodes <= limit),
                    None => large(limit),
                }
            }
            _ => false,
        },
    };
    if wanted {
        graph_page(out_dir, true, false, None, stderr)?;
    }
    Ok(())
}

/// Brings the pages of `out_dir` up to date with its graph.json: [`graph_page`], and the
/// `*-callflow.html` pages graphify made, which are removed without `callflow`.
pub(super) fn refresh(
    out_dir: &str,
    html: bool,
    callflow: bool,
    no_hulls: bool,
    mem: Option<Written<'_>>,
    stderr: Out<'_>,
) -> Result<(), Error> {
    graph_page(out_dir, html, no_hulls, mem, stderr)?;
    callflow_pages(out_dir, callflow, stderr)
}

/// The `*-callflow.html` part of [`refresh`]: alone for a run that only moved the commit, which
/// `graph.html` does not name.
pub(super) fn callflow_pages(out_dir: &str, callflow: bool, stderr: Out<'_>) -> Result<(), Error> {
    let dir = Path::new(out_dir);
    let (graph, labels) = (dir.join("graph.json"), dir.join(".graphify_labels.json"));
    let pages = dir_names(dir)
        .into_iter()
        .filter(|n| n.as_encoded_bytes().ends_with(b"-callflow.html"))
        .map(|n| dir.join(n))
        .filter(|p| {
            read_own(p).is_some_and(|text| {
                ours(
                    &text,
                    export::CALLFLOW_PAGE,
                    " · graphify callflow-html</p>\n</div>\n",
                )
            })
        });
    for page in pages {
        // A lossy name would write another file: such a page is one that cannot be rendered.
        let done = page.to_str().filter(|_| callflow).map(|name| {
            let o = export::CallflowOptions {
                output: Some(name.to_string()),
                ..Default::default()
            };
            export::callflow_from_json(&graph, &labels, dir, &o)
        });
        if !matches!(done, Some(Ok(_))) {
            remove(&page, done.and_then(Result::err), stderr)?;
        }
    }
    Ok(())
}

fn remove(page: &Path, why: Option<export::Error>, stderr: Out<'_>) -> Result<(), Error> {
    let why = why.map_or_else(String::new, |e| format!(": {e}"));
    let page_name = page.display();
    match fs::remove_file(page) {
        Ok(()) => w!(
            stderr,
            "[graphify] removed {page_name}, which showed an older graph{why}\n"
        ),
        Err(e) => w!(
            stderr,
            "[graphify] WARNING: {page_name} shows an older graph and cannot be removed: {e}\n"
        ),
    }
}
