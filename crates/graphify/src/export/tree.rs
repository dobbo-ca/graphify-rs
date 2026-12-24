//! Upstream graphify 0.9.126 `tree_html.py`: the D3 collapsible-tree view of `graph.json`
//! (`graphify tree`). Go has no twin.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use gostd::json::Value;
use gostd::strings::{to_lower, trim_space};

use super::export::{Error, mkdir_all, path_err, write_file};

/// Upstream `_HTML_TEMPLATE` with `svg_width` 6000, `svg_height` 8000 filled in.
const TEMPLATE: &str = include_str!("tree.html");

/// The most components of a `source_file`.
const MAX_DEPTH: usize = 1000;

type Fields = BTreeMap<String, Value>;

/// A tree node in an arena; `dir` marks the nodes `--max-children` truncates in [`finalise`].
struct Node {
    name: String,
    total: usize,
    children: Vec<usize>,
    dir: bool,
}

fn add(t: &mut Vec<Node>, name: String, total: usize, dir: bool) -> usize {
    t.push(Node {
        name,
        total,
        children: Vec::new(),
        dir,
    });
    t.len() - 1
}

fn more(t: &mut Vec<Node>, extra: usize, total: usize) -> usize {
    add(t, format!("(+{extra} more)"), total, false)
}

fn string<'a>(n: &'a Fields, key: &str) -> Option<&'a str> {
    match n.get(key) {
        Some(Value::String(s)) if !trim_space(s).is_empty() => Some(s),
        _ => None,
    }
}

/// `source_file`, else its first alias (`build._fold_node_aliases` order), trimmed.
fn source_file(n: &Fields) -> Option<&str> {
    ["source_file", "file", "path", "filepath", "src"]
        .iter()
        .find_map(|k| string(n, k))
        .map(trim_space)
}

/// `str(label)`, else `str(id)`, else `?`.
fn label(n: &Fields) -> String {
    let v = match n.get("label") {
        None | Some(Value::Null) => n.get("id"),
        v => v,
    };
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(f)) => f.to_string(),
        Some(Value::Bool(b)) => if *b { "True" } else { "False" }.to_string(),
        _ => "?".to_string(),
    }
}

/// `PurePosixPath(p).parts`.
fn parts(p: &str) -> Vec<&str> {
    // Exactly two leading slashes are an anchor of their own.
    let anchor = p.starts_with('/').then(|| {
        if p.starts_with("//") && !p.starts_with("///") {
            "//"
        } else {
            "/"
        }
    });
    anchor
        .into_iter()
        .chain(p.split('/').filter(|c| !c.is_empty() && *c != "."))
        .collect()
}

fn parent<'a, 'b>(p: &'a [&'b str]) -> &'a [&'b str] {
    match p {
        ["/" | "//"] => p,
        _ => &p[..p.len().saturating_sub(1)],
    }
}

fn join(p: &[&str]) -> String {
    match p {
        [] => ".".to_string(),
        [a @ ("/" | "//"), rest @ ..] => format!("{a}{}", rest.join("/")),
        _ => p.join("/"),
    }
}

fn common_root(paths: &[&str]) -> String {
    let mut all = paths.iter().map(|p| parent(&parts(p)).to_vec());
    let Some(mut common) = all.next() else {
        return String::new();
    };
    for p in all {
        let same = common.iter().zip(&p).take_while(|(a, b)| a == b).count();
        common.truncate(same);
    }
    if common.is_empty() {
        String::new()
    } else {
        join(&common)
    }
}

/// The directory node of `p`, made with its parents. `p` starts with `strip`, or is above it (a
/// source file that is the root itself). Directories are keyed by (parent, name), so a deep path
/// costs its length, not its square.
fn ensure_dir<'a>(
    t: &mut Vec<Node>,
    dirs: &mut HashMap<(usize, &'a str), usize>,
    root: usize,
    strip: &[&str],
    p: &[&'a str],
) -> usize {
    // The chain above the root has a key of its own, apart from the directories under it.
    let (rest, mut key) = if p.starts_with(strip) {
        (&p[strip.len()..], root)
    } else {
        (p, usize::MAX)
    };
    let mut up = root;
    // An anchor is not a directory.
    for &c in rest.iter().filter(|c| !c.starts_with('/')) {
        up = *dirs.entry((key, c)).or_insert_with(|| {
            let d = add(t, c.to_string(), 0, true);
            t[up].children.push(d);
            d
        });
        key = up;
    }
    up
}

/// One directory tree of `nodes` (`(source_file, node)`): its root, how many files sit under
/// `root`, how many files there are, and the first one.
fn attach_files<'a: 'r, 'r>(
    t: &mut Vec<Node>,
    nodes: &[(&'a str, &Fields)],
    root: &'r str,
    max: usize,
    name: Option<&str>,
) -> (usize, usize, usize, &'a str) {
    let root_parts = parts(root);
    let mut by_file: BTreeMap<&str, Vec<&Fields>> = BTreeMap::new();
    for &(src, n) in nodes {
        by_file.entry(src).or_default().push(n);
    }
    let name = name
        .filter(|s| !s.is_empty())
        .or(root_parts.last().copied().filter(|s| !s.starts_with('/')))
        .or(Some(root).filter(|s| !s.is_empty()))
        .unwrap_or("/");
    let root_node = add(t, name.to_string(), 0, true);
    let mut dirs = HashMap::new();
    let mut matched = 0;
    for (&src, syms) in &by_file {
        let p = parts(src);
        let under = p.starts_with(&root_parts) && src.starts_with('/') == root.starts_with('/');
        matched += usize::from(under);
        let dir = if under { parent(&p) } else { &root_parts };
        let dir = ensure_dir(t, &mut dirs, root_node, &root_parts, dir);

        let mut names: Vec<String> = syms
            .iter()
            .map(|n| (n, label(n)))
            // The file's own node repeats the file name.
            .filter(|(n, l)| {
                !(string(n, "file_type") == Some("code")
                    && crate::graph::is_file_node_label(l, src))
            })
            .map(|(_, l)| l)
            .collect();
        names.sort_by_cached_key(|l| (l.starts_with('_'), to_lower(l)));
        let extra = names.len().saturating_sub(max);
        names.truncate(max);
        let mut children: Vec<usize> = names.into_iter().map(|l| add(t, l, 1, false)).collect();
        if extra > 0 {
            children.push(more(t, extra, extra));
        }
        let file_name = p
            .last()
            .copied()
            .filter(|s| !s.starts_with('/'))
            .unwrap_or_default();
        let file = add(t, file_name.to_string(), children.len().max(1), false);
        t[file].children = children;
        t[dir].children.push(file);
    }
    let sample = by_file.keys().next().copied().unwrap_or_default();
    (root_node, matched, by_file.len(), sample)
}

/// Sorts the children (those with their own first), sums the leaf counts and truncates the
/// directories.
fn finalise(t: &mut Vec<Node>, i: usize, max: usize) -> usize {
    let mut kids = std::mem::take(&mut t[i].children);
    if kids.is_empty() {
        return t[i].total.max(1);
    }
    kids.sort_by_cached_key(|&c| (t[c].children.is_empty(), to_lower(&t[c].name)));
    let totals: Vec<usize> = kids.iter().map(|&c| finalise(t, c, max)).collect();
    let total = totals.iter().sum::<usize>().max(1);
    t[i].total = total;
    if t[i].dir && kids.len() > max {
        let extra = kids.len() - max;
        kids.truncate(max);
        kids.push(more(t, extra, totals[max..].iter().sum()));
    }
    t[i].children = kids;
    total
}

fn build_tree(
    graph: &Value,
    root: Option<&str>,
    max: usize,
    project: Option<&str>,
) -> Result<(Vec<Node>, usize), Error> {
    let nodes = match graph {
        Value::Object(g) => match g.get("nodes") {
            Some(Value::Array(a)) => a.as_slice(),
            _ => &[],
        },
        _ => &[],
    };
    let file_nodes: Vec<(&str, &Fields)> = nodes
        .iter()
        .filter_map(|n| match n {
            Value::Object(n) => source_file(n).map(|s| (s, n)),
            _ => None,
        })
        .collect();
    // The tree is sorted and written by recursion; upstream's `RecursionError` comes at about here.
    if file_nodes.iter().any(|n| parts(n.0).len() > MAX_DEPTH) {
        return Err(Error::Other(format!(
            "a source_file has more than {MAX_DEPTH} path components"
        )));
    }
    let mut t = Vec::new();
    if file_nodes.is_empty() {
        let root = add(&mut t, "(empty graph)".to_string(), 0, false);
        return Ok((t, root));
    }

    // Two or more `repo` tags (a merged graph) get one tree per repository.
    let mut groups: BTreeMap<&str, Vec<(&str, &Fields)>> = BTreeMap::new();
    let mut untagged = Vec::new();
    for &(src, n) in &file_nodes {
        match n.get("repo") {
            Some(Value::String(tag)) if !tag.is_empty() => {
                groups.entry(tag).or_default().push((src, n));
            }
            _ => untagged.push((src, n)),
        }
    }
    let paths = |g: &[(&str, &Fields)]| common_root(&g.iter().map(|n| n.0).collect::<Vec<_>>());

    let common;
    let (root_node, matched, files, sample) = if groups.len() < 2 {
        common = match root {
            Some(r) => r.to_string(),
            None => paths(&file_nodes),
        };
        attach_files(&mut t, &file_nodes, &common, max, project)
    } else {
        let name = project
            .filter(|s| !s.is_empty())
            .unwrap_or("(merged graph)");
        let top = add(&mut t, name.to_string(), 0, true);
        let (mut matched, mut files, mut sample) = (0, 0, "");
        let mut ordered: Vec<_> = groups.into_iter().collect();
        if !untagged.is_empty() {
            ordered.push(("(no repo)", untagged));
        }
        for (tag, group) in ordered {
            let group_root = match root {
                Some(r) => r.to_string(),
                None if group.iter().all(|n| !n.0.starts_with('/')) => String::new(),
                None => paths(&group),
            };
            let (repo, m, f, first) = attach_files(&mut t, &group, &group_root, max, Some(tag));
            t[top].children.push(repo);
            matched += m;
            files += f;
            if sample.is_empty() {
                sample = first;
            }
        }
        (top, matched, files, sample)
    };

    // A `--root` that matches nothing would flatten the whole tree.
    if let Some(r) = root
        && matched == 0
    {
        return Err(Error::Other(format!(
            "--root {r} matched 0 of {files} source files (source_file paths are stored repo-relative, e.g. '{sample}')"
        )));
    }
    finalise(&mut t, root_node, max);
    Ok((t, root_node))
}

/// `json.dumps(s)` with `ensure_ascii`, and `<` escaped so no string can leave the `<script>`.
fn json_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            ' '..='~' if c != '<' => out.push(c),
            _ => {
                for u in c.encode_utf16(&mut [0; 2]) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
        }
    }
    out.push('"');
}

fn json_tree(out: &mut String, t: &[Node], i: usize) {
    out.push_str("{\"name\":");
    json_string(out, &t[i].name);
    out.push_str(&format!(",\"total_count\":{},\"children\":[", t[i].total));
    for (n, &c) in t[i].children.iter().enumerate() {
        if n > 0 {
            out.push(',');
        }
        json_tree(out, t, c);
    }
    out.push_str("]}");
}

/// Python `html.escape`.
fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

fn emit_html(t: &[Node], root: usize) -> String {
    let name = escape_html(&t[root].name);
    let mut data = String::new();
    json_tree(&mut data, t, root);
    // One pass in template order, so a placeholder inside a graph string stays text.
    let mut html = String::new();
    let mut rest = TEMPLATE;
    for (mark, value) in [
        ("{title}", format!("{name} — graphify tree viewer")),
        ("{header}", format!("{name} — Knowledge Graph")),
        ("{data_json}", data),
    ] {
        if let Some((before, after)) = rest.split_once(mark) {
            html.push_str(before);
            html.push_str(&value);
            rest = after;
        }
    }
    html.push_str(rest);
    html
}

/// Writes the tree view of the graph at `graph` to `out`; returns the bytes written.
pub fn tree_from_json(
    graph: &Path,
    out: &Path,
    root: Option<&str>,
    max_children: usize,
    label: Option<&str>,
) -> Result<usize, Error> {
    crate::security::check_graph_file_size(graph).map_err(|e| Error::Other(e.to_string()))?;
    let data = std::fs::read(graph).map_err(|e| path_err("open", graph, &e))?;
    let value: Value = gostd::json::unmarshal(&data)
        .map_err(|e| Error::Other(format!("parsing {}: {e}", graph.display())))?;
    let (t, top) = build_tree(&value, root, max_children, label)?;
    let html = emit_html(&t, top);
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        mkdir_all(dir)?;
    }
    write_file(out, html.as_bytes())?;
    Ok(html.len())
}
