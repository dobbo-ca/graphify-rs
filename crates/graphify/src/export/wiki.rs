//! Upstream 0.9.126 `to_wiki` (`wiki.py`): `index.md`, one article per community and one per
//! god node.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;

use gostd::filepath::{Walk, walk_dir};
use gostd::strings::{to_lower, to_upper, trim_space};
use gostd::xtext::norm::nfkc;

use super::cypher::text;
use super::export::{Error, path_err};
use super::view::View;
use crate::analyze::{GodNode, god_nodes_by};
use crate::fsutil::write_file_atomic;
use crate::model::{Edge, Graph, Node, Relation};
use crate::security::sanitize_label;

const FOOTER: &str =
    "---\n\n*Part of the graphify knowledge wiki. See [index](index.md) to navigate.*";

/// Upstream `_safe_filename`: a file name that is also the link destination. Separators and
/// control characters are replaced and edge dots stripped, so it stays in the wiki folder.
pub(super) fn safe_filename(name: &str) -> String {
    let s: String = name
        .chars()
        .filter(|c| !matches!(c, '(' | ')'))
        .map(|c| match c {
            '/' | ':' => '-',
            ' ' => '_',
            '<' | '>' | '"' | '\\' | '|' | '?' | '*' | '#' | '%' => '_',
            c if c.is_ascii_control() => '_',
            c => c,
        })
        .collect();
    let s = s.trim_matches(['.', ' ']);
    if s.is_empty() {
        return "unnamed".to_string();
    }
    // At most 200 bytes, on a character boundary.
    let cut = (0..=200.min(s.len()))
        .rev()
        .find(|&i| s.is_char_boundary(i))
        .unwrap_or(0);
    s[..cut].to_string()
}

/// Python `str.casefold` and a normal form, near enough to tell names apart on a filesystem
/// that ignores case and composes accents (APFS).
// ponytail: simple case mapping plus ß; take a full folding table if other names collide.
pub(super) fn fold(s: &str) -> String {
    nfkc(&to_lower(&to_upper(s))).replace('ß', "ss")
}

/// `base`, or `base_<first>`, `base_<first + 1>`, ... for the first name not `used` in any case.
/// `used` maps each folded name to the next number to try after it, so that many nodes of one
/// label do not each try the numbers of the ones before.
pub(super) fn unique(used: &mut HashMap<String, usize>, base: String, first: usize) -> String {
    let key = fold(&base);
    let Some(&next) = used.get(&key) else {
        used.insert(key, first);
        return base;
    };
    let mut n = next;
    loop {
        let name = format!("{base}_{n}");
        n += 1;
        let folded = fold(&name);
        if !used.contains_key(&folded) {
            used.extend([(folded, first), (key, n)]);
            return name;
        }
    }
}

/// `s` as Markdown text: no HTML tag, link or code span starts in it.
pub(crate) fn md(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '`' | '[' | ']' | '<') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `s` inside a code span, which it must not close.
pub(super) fn code(s: &str) -> String {
    s.replace('`', "'")
}

/// A label as Markdown text; an empty one by the name its page falls back to (upstream #6149).
fn shown(label: &str) -> String {
    md(if label.is_empty() { "unnamed" } else { label })
}

fn link(label: &str, slug: Option<&String>) -> String {
    let text = shown(label);
    match slug {
        Some(s) => format!("[{text}]({s}.md)"),
        None => text,
    }
}

/// Attribute `k` for a code span.
fn attr(row: &super::cypher::Row, k: &str) -> String {
    code(&sanitize_label(&text(row, k).unwrap_or_default()))
}

fn community_article(
    v: &View,
    cid: i64,
    member: &HashMap<usize, i64>,
    slugs: &BTreeMap<i64, String>,
) -> String {
    let nodes = &v.communities[&cid];
    let mut top = nodes.clone();
    top.sort_by_key(|&n| Reverse(v.degree(n)));
    top.truncate(25);
    // Counts in first-seen order, as a Python Counter keeps them.
    let mut cross: Vec<(i64, usize)> = Vec::new();
    let mut conf: HashMap<String, usize> = HashMap::new();
    let mut total = 0;
    for (_, nb, e, _) in v.incident(nodes) {
        let c = text(e, "confidence").unwrap_or_else(|| "EXTRACTED".to_string());
        *conf.entry(c).or_default() += 1;
        total += 1;
        if let Some(&other) = member.get(&nb)
            && other != cid
        {
            match cross.iter_mut().find(|(c, _)| *c == other) {
                Some((_, n)) => *n += 1,
                None => cross.push((other, 1)),
            }
        }
    }
    cross.sort_by_key(|&(_, n)| Reverse(n));

    let mut out = format!(
        "# {}\n\n> {} nodes · cohesion {:.2}\n\n## Key Concepts\n\n",
        shown(&v.community_name(cid)),
        nodes.len(),
        v.cohesion(nodes)
    );
    for &n in &top {
        let src = attr(&v.nodes[n], "source_file");
        let src = if src.is_empty() {
            src
        } else {
            format!(" — `{src}`")
        };
        out.push_str(&format!(
            "- **{}** ({} connections){src}\n",
            shown(&v.label(n)),
            v.degree(n)
        ));
    }
    if nodes.len() > top.len() {
        let more = nodes.len() - top.len();
        out.push_str(&format!(
            "- *... and {more} more nodes in this community*\n"
        ));
    }
    out.push_str("\n## Relationships\n\n");
    for &(other, n) in cross.iter().take(12) {
        let l = link(&v.community_name(other), slugs.get(&other));
        out.push_str(&format!("- {l} ({n} shared connections)\n"));
    }
    if cross.is_empty() {
        out.push_str("- No strong cross-community connections detected\n");
    }
    out.push('\n');
    let mut sources: Vec<String> = nodes
        .iter()
        .map(|&n| attr(&v.nodes[n], "source_file"))
        .filter(|s| !s.is_empty())
        .collect();
    sources.sort();
    sources.dedup();
    if !sources.is_empty() {
        out.push_str("## Source Files\n\n");
        for s in sources.iter().take(20) {
            out.push_str(&format!("- `{s}`\n"));
        }
        out.push('\n');
    }
    out.push_str("## Audit Trail\n\n");
    for c in ["EXTRACTED", "INFERRED", "AMBIGUOUS"] {
        let n = conf.get(c).copied().unwrap_or(0);
        let pct = (n as f64 / total.max(1) as f64 * 100.0).round_ties_even();
        out.push_str(&format!("- {c}: {n} ({pct}%)\n"));
    }
    out.push('\n');
    out.push_str(FOOTER);
    out
}

fn god_article(
    v: &View,
    node: usize,
    slugs: &BTreeMap<i64, String>,
    gods: &HashMap<usize, String>,
) -> String {
    let mut out = format!(
        "# {}\n\n> God node · {} connections · `{}`\n\n",
        shown(&v.label(node)),
        v.degree(node),
        attr(&v.nodes[node], "source_file")
    );
    if let Some((&c, _)) = v.communities.iter().find(|(_, ns)| ns.contains(&node)) {
        let l = link(&v.community_name(c), slugs.get(&c));
        out.push_str(&format!("**Community:** {l}\n\n"));
    }
    let mut found = v.incident(&[node]);
    found.sort_by_key(|&(_, nb, _, _)| Reverse(v.degree(nb)));
    let mut by_relation: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (_, nb, e, incoming) in found {
        let rel = text(e, "relation").map_or("related".to_string(), |r| sanitize_label(&r));
        let conf = attr(e, "confidence");
        let conf = if conf.is_empty() {
            conf
        } else {
            format!(" `{conf}`")
        };
        let dir = if incoming { " _(incoming)_" } else { "" };
        let l = link(&v.label(nb), gods.get(&nb));
        by_relation
            .entry(rel)
            .or_default()
            .push(format!("{l}{conf}{dir}"));
    }
    out.push_str("## Connections by Relation\n\n");
    for (rel, targets) in by_relation {
        out.push_str(&format!("### {}\n", md(&rel)));
        for t in targets.iter().take(20) {
            out.push_str(&format!("- {t}\n"));
        }
        if targets.len() > 20 {
            let more = targets.len() - 20;
            out.push_str(&format!(
                "- *…and {more} more `{}` connection(s) not listed (lowest-degree first to go)*\n",
                code(&rel)
            ));
        }
        out.push('\n');
    }
    out.push_str(FOOTER);
    out
}

/// Refuses an output folder that is a symbolic link: the export deletes and replaces files in it,
/// and a committed link could point it anywhere.
pub(super) fn output_dir(dir: &Path) -> Result<(), Error> {
    if fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(Error::Other(format!(
            "{} is a symbolic link; refusing to write into it",
            dir.display()
        )));
    }
    fs::create_dir_all(dir).map_err(|e| path_err("mkdir", dir, &e))
}

/// Writes `text` unless the file already holds it. A link at `path` is replaced, not followed.
pub(super) fn write_if_changed(path: &Path, text: &str) -> Result<(), Error> {
    let plain = fs::symlink_metadata(path).is_ok_and(|m| m.is_file());
    if plain && fs::read(path).is_ok_and(|old| old == text.as_bytes()) {
        return Ok(());
    }
    write_file_atomic(path, text.as_bytes(), 0o644).map_err(|e| Error::Other(e.to_string()))
}

/// The names of the `.md` files and links directly in `dir`.
pub(crate) fn md_files(dir: &Path) -> Result<Vec<String>, Error> {
    let (mut names, mut failed) = (Vec::new(), None);
    walk_dir(dir, |path, d, err| {
        if let Some(e) = err {
            failed = Some(path_err("read", path, e));
        }
        let Some(d) = d else {
            return Walk::Continue;
        };
        if d.file_type.is_dir() {
            return if path == dir {
                Walk::Continue
            } else {
                Walk::SkipDir
            };
        }
        if let Some(name) = d.name.to_str().filter(|n| n.ends_with(".md")) {
            names.push(name.to_string());
        }
        Walk::Continue
    })
    .map_err(|e| path_err("read", dir, &e))?;
    failed.map_or(Ok(names), Err)
}

/// Whether `path` is a page an export wrote: a regular file that ends in a graphify footer.
fn generated(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
        && fs::read_to_string(path).is_ok_and(|text| {
            let last = trim_space(&text).rsplit('\n').next().unwrap_or_default();
            last.starts_with("*Part of the graphify knowledge wiki.")
                || last.starts_with("*Generated by [graphify](")
        })
}

/// The god nodes of `export wiki`, ranked and counted by the degree the pages state: upstream
/// loads the graph with its own `directed` and `multigraph` flags (#911).
pub fn wiki_gods(json_path: &Path, labels: &Path) -> Result<Vec<GodNode>, Error> {
    let v = View::load(json_path, labels)?;
    let mut g = Graph::new();
    for (id, row) in v.ids.iter().zip(&v.nodes) {
        let field = |k: &str| text(row, k).unwrap_or_default();
        g.add_node(Node {
            id: id.into(),
            label: (&field("label")).into(),
            file_type: (&field("file_type")).into(),
            source_file: (&field("source_file")).into(),
            source_location: (&field("source_location")).into(),
            ..Default::default()
        });
    }
    // The links that make a method stub one; the degrees are the View's.
    for e in &v.edges {
        let field = |k: &str| text(e, k).unwrap_or_default();
        let relation = match field("relation").as_str() {
            "method" => Relation::METHOD,
            "contains" => Relation::CONTAINS,
            _ => continue,
        };
        g.add_edge(Edge {
            source: (&field("source")).into(),
            target: (&field("target")).into(),
            relation,
            ..Default::default()
        });
    }
    let index: HashMap<&str, usize> = v.ids.iter().map(String::as_str).zip(0..).collect();
    let degree = |id: &str| index.get(id).map_or(0, |&i| v.degree(i));
    Ok(god_nodes_by(&g, &degree, 10, 0))
}

/// `export wiki`: rewrites the pages of `dir`, which may hold the user's own: only a
/// [`generated`] one is removed or rewritten. Returns the number of articles written,
/// `index.md` not counted, and the page names left alone.
pub fn wiki_from_json(
    json_path: &Path,
    labels: &Path,
    dir: &Path,
    gods: &[GodNode],
) -> Result<(usize, Vec<String>), Error> {
    let mut v = View::load(json_path, labels)?;
    // Upstream `to_wiki`: a null or empty label names no community (#911).
    v.labels.retain(|_, name| !name.is_empty());
    if v.communities.is_empty() {
        return Err(Error::Other(
            "graph.json has no communities — refusing to export wiki to prevent data loss. Run `graphify cluster-only .` first."
                .to_string(),
        ));
    }
    output_dir(dir)?;
    // `index` belongs to the catalog.
    let mut used = HashMap::from([("index".to_string(), 2)]);
    let slugs: BTreeMap<i64, String> = v
        .communities
        .keys()
        .map(|&c| (c, unique(&mut used, safe_filename(&v.community_name(c)), 2)))
        .collect();
    let index_of: HashMap<&str, usize> = v
        .ids
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();
    let god_articles: Vec<(usize, String)> = gods
        .iter()
        .filter_map(|g| {
            let &i = index_of.get(g.id.as_str())?;
            Some((i, unique(&mut used, safe_filename(&g.label), 2)))
        })
        .collect();
    let god_slugs: HashMap<usize, String> = god_articles.iter().cloned().collect();

    let member: HashMap<usize, i64> = v
        .communities
        .iter()
        .flat_map(|(&c, ns)| ns.iter().map(move |&n| (n, c)))
        .collect();
    let mut pages: Vec<(String, String)> = slugs
        .iter()
        .map(|(&c, s)| {
            let article = community_article(&v, c, &member, &slugs);
            (format!("{s}.md"), article)
        })
        .collect();
    for (i, s) in &god_articles {
        let article = god_article(&v, *i, &slugs, &god_slugs);
        pages.push((format!("{s}.md"), article));
    }

    let mut index = format!(
        "# Knowledge Graph Index\n\n> Auto-generated by graphify. Start here — read community articles for context, then drill into god nodes for detail.\n\n**{} nodes · {} edges · {} communities**\n\n---\n\n## Communities\n(sorted by size, largest first)\n\n",
        v.nodes.len(),
        v.edges.len(),
        v.communities.len()
    );
    let mut by_size: Vec<_> = v.communities.iter().collect();
    by_size.sort_by_key(|(_, ns)| Reverse(ns.len()));
    for (c, ns) in by_size {
        let l = link(&v.community_name(*c), slugs.get(c));
        index.push_str(&format!("- {l} — {} nodes\n", ns.len()));
    }
    index.push('\n');
    if !gods.is_empty() {
        index.push_str(
            "## God Nodes\n(most connected concepts — the load-bearing abstractions)\n\n",
        );
        for g in gods {
            let slug = index_of.get(g.id.as_str()).and_then(|i| god_slugs.get(i));
            let l = link(&sanitize_label(&g.label), slug);
            index.push_str(&format!("- {l} — {} connections\n", g.degree));
        }
        index.push('\n');
    }
    index.push_str("---\n\n*Generated by [graphify](https://github.com/Graphify-Labs/graphify)*");
    pages.push(("index.md".to_string(), index));

    // Stale pages go first, a case-only rename among them, so each new name reaches the disk.
    let produced: HashSet<&str> = pages.iter().map(|(n, _)| n.as_str()).collect();
    for name in md_files(dir)? {
        let path = dir.join(&name);
        if !produced.contains(name.as_str()) && generated(&path) {
            fs::remove_file(&path).map_err(|e| path_err("remove", &path, &e))?;
        }
    }
    let (mut count, mut skipped) = (0, Vec::new());
    for (name, text) in &pages {
        let path = dir.join(name);
        if fs::symlink_metadata(&path).is_ok() && !generated(&path) {
            skipped.push(name.clone());
            continue;
        }
        write_if_changed(&path, text)?;
        count += usize::from(name != "index.md");
    }
    Ok((count, skipped))
}
