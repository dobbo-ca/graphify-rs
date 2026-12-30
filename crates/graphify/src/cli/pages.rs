//! D-523: the pages a user once exported follow graph.json (upstream `watch.py`, #375).

use std::fs;
use std::path::Path;

use super::main::rc_for;
use super::{Error, Out};
use crate::detect::dir_names;
use crate::export;

/// A regular file, not a link, that starts and ends as a page of `template` does, with `footer`
/// before that end. Text that only quotes either is a user's own file.
fn ours(path: &Path, template: &str, footer: &str) -> bool {
    let head = template.split("@@").next().unwrap_or_default();
    let tail = template.rsplit("@@").next().unwrap_or_default();
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
        && fs::read_to_string(path).is_ok_and(|page| {
            page.starts_with(head) && page.strip_suffix(tail).is_some_and(|p| p.ends_with(footer))
        })
}

/// Renders again the pages of `out_dir` that graphify made. One that is not to be rendered
/// (`html`, `callflow`) or cannot be is removed, as it shows an older graph.
pub(super) fn refresh(
    out_dir: &str,
    html: bool,
    callflow: bool,
    no_hulls: bool,
    stderr: Out<'_>,
) -> Result<(), Error> {
    let dir = Path::new(out_dir);
    let (graph, labels) = (dir.join("graph.json"), dir.join(".graphify_labels.json"));
    let page = dir.join("graph.html");
    if ours(&page, export::HTML_PAGE, "") {
        let done = html.then(|| {
            // The flag wins over the rc key, as in `export html`.
            let hulls = if no_hulls {
                Some(false)
            } else {
                rc_for(&graph.to_string_lossy(), stderr).viz_hulls
            };
            export::html_from_json(&graph, &labels, &page, export::MAX_NODES_FOR_VIZ, hulls)
        });
        if !matches!(
            done,
            Some(Ok(export::Html::Full | export::Html::Aggregated { .. }))
        ) {
            remove(&page, done.and_then(Result::err), stderr)?;
        }
    }
    let pages = dir_names(dir)
        .into_iter()
        .filter(|n| n.as_encoded_bytes().ends_with(b"-callflow.html"))
        .map(|n| dir.join(n))
        .filter(|p| {
            ours(
                p,
                export::CALLFLOW_PAGE,
                " · graphify callflow-html</p>\n</div>\n",
            )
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
