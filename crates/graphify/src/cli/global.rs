//! `merge-graphs` and `global` (#446): the arguments and messages of upstream 0.9.126 `cli.py`.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use super::maintenance::mkdir_all;
use super::{Error, Out};
use crate::query::{self, Global, distinct_repo_tags};

/// `error: <e>` on stderr and exit 1, upstream's way to fail here.
fn fail(stderr: Out<'_>, e: impl std::fmt::Display) -> Error {
    match w!(stderr, "error: {e}\n") {
        Ok(()) => Error::Exit(1),
        Err(e) => e,
    }
}

fn usage(stderr: Out<'_>, line: &str) -> Error {
    match w!(stderr, "Usage: graphify {line}\n") {
        Ok(()) => Error::Exit(1),
        Err(e) => e,
    }
}

/// `merge-graphs <g1> <g2> [...] [--out F] [--previous F]`.
pub fn cmd_merge_graphs(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let (mut paths, mut out, mut previous) = (Vec::new(), None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let value = it.as_slice().first().map(PathBuf::from);
        match (a.to_str(), value) {
            (Some("--out"), Some(v)) => out = Some(v),
            (Some("--previous"), Some(v)) => previous = Some(v),
            _ => {
                paths.push(PathBuf::from(a));
                continue;
            }
        }
        it.next();
    }
    if paths.len() < 2 {
        return Err(usage(
            stderr,
            "merge-graphs <graph1.json> <graph2.json> [...] [--out merged.json] [--previous previous-merged-graph.json]",
        ));
    }
    let out = out.unwrap_or_else(|| {
        let dir = std::env::var_os("GRAPHIFY_OUT").filter(|v| !v.is_empty());
        PathBuf::from(dir.unwrap_or_else(|| "graphify-out".into())).join("merged-graph.json")
    });
    if let Some(p) = previous.as_deref().filter(|p| !p.exists()) {
        return Err(fail(
            stderr,
            format_args!("--previous file not found: {}", p.display()),
        ));
    }
    if let Some(p) = paths.iter().find(|p| !p.exists()) {
        return Err(fail(stderr, format_args!("not found: {}", p.display())));
    }
    let tags = distinct_repo_tags(&paths);
    let naive: std::collections::HashSet<_> = paths
        .iter()
        .map(|p| p.parent().and_then(Path::parent).and_then(Path::file_name))
        .collect();
    if naive.len() != paths.len() {
        w!(
            stdout,
            "  note: repo dir names collide; using distinct tags: {}\n",
            tags.join(", ")
        )?;
    }
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        mkdir_all(dir)?;
    }
    let m = query::merge_graphs(&paths, &out, previous.as_deref()).map_err(|e| fail(stderr, e))?;
    if let Some(p) = &previous {
        w!(
            stdout,
            "  restored the previous merged community on {} node(s) from {}\n",
            m.restored,
            p.display()
        )?;
    }
    if m.unified > 0 {
        w!(
            stdout,
            "  unified {} external node(s) shared across repos\n",
            m.unified
        )?;
    }
    w!(
        stdout,
        "Merged {} graphs -> {} nodes, {} edges\nWritten to: {}\n",
        paths.len(),
        m.nodes,
        m.edges,
        out.display()
    )
}

/// `global <add|remove|list|path>`.
pub fn cmd_global(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let sub = args.first().and_then(|a| a.to_str()).unwrap_or("");
    if !matches!(sub, "add" | "remove" | "list" | "path") {
        return Err(usage(stderr, "global [add|remove|list|path]"));
    }
    let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) else {
        return Err(fail(stderr, "$HOME is not defined"));
    };
    let global = Global {
        dir: PathBuf::from(home).join(".graphify"),
    };
    let rest = &args[1..];
    // `add` and `remove` read and rewrite two files: one of them at a time.
    let _lock = if matches!(sub, "add" | "remove") {
        mkdir_all(&global.dir)?;
        super::main::lock_out(&global.dir.to_string_lossy(), stderr)?
    } else {
        None
    };
    match sub {
        "add" => {
            let (mut source, mut tag) = (None, None);
            let mut it = rest.iter();
            while let Some(a) = it.next() {
                if a == "--as" && !it.as_slice().is_empty() {
                    tag = it.next().map(|t| t.to_string_lossy().into_owned());
                } else if source.is_none() {
                    source = Some(PathBuf::from(a));
                }
            }
            let Some(source) = source else {
                return Err(usage(stderr, "global add <graph.json> [--as <repo-tag>]"));
            };
            let tag = tag.filter(|t| !t.is_empty()).unwrap_or_else(|| {
                // Past a `..` the lexical parent is not the repo directory: resolve it.
                let abs = if source.components().any(|c| c == Component::ParentDir) {
                    std::fs::canonicalize(&source)
                } else {
                    std::path::absolute(&source)
                }
                .unwrap_or_else(|_| source.clone());
                distinct_repo_tags(&[abs]).remove(0)
            });
            let added = global
                .add(&source, &tag, &mut *stderr)
                .map_err(|e| fail(stderr, e))?;
            if added.skipped {
                w!(
                    stdout,
                    "'{tag}' unchanged since last add - global graph not modified.\n"
                )
            } else {
                w!(
                    stdout,
                    "Added '{tag}' to global graph: +{} nodes, -{} pruned. Global: {}\n",
                    added.nodes_added,
                    added.nodes_removed,
                    global.graph_path().display()
                )
            }
        }
        "remove" => {
            // An explicitly empty tag is still addressable.
            let Some(tag) = rest.first().map(|t| t.to_string_lossy()) else {
                return Err(usage(stderr, "global remove <repo-tag>"));
            };
            let removed = global
                .remove(&tag, &mut *stderr)
                .map_err(|e| fail(stderr, e))?;
            w!(
                stdout,
                "Removed '{tag}' from global graph ({removed} nodes pruned).\n"
            )
        }
        "list" => {
            let repos = global.repos(&mut *stderr);
            if repos.is_empty() {
                return w!(
                    stdout,
                    "Global graph is empty. Use 'graphify global add' to add a project.\n"
                );
            }
            w!(stdout, "Global graph: {}\n", global.graph_path().display())?;
            for (tag, info) in &repos {
                let gostd::json::Value::Object(info) = info else {
                    continue;
                };
                let count = match info.get("node_count") {
                    Some(gostd::json::Value::Number(n)) => n.to_string(),
                    _ => "?".to_string(),
                };
                let day: String = match info.get("added_at") {
                    Some(gostd::json::Value::String(s)) => s.chars().take(10).collect(),
                    _ => "?".to_string(),
                };
                w!(stdout, "  {tag}: {count} nodes, added {day}\n")?;
            }
            Ok(())
        }
        _ => w!(stdout, "{}\n", global.graph_path().display()),
    }
}
