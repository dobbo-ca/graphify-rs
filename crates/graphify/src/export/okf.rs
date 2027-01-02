//! Port of `okf.go`: the Open Knowledge Format bundle.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use gostd::filepath;
use gostd::json::{Value, marshal};
use gostd::path;
use gostd::sort;
use gostd::strconv::quote;
use gostd::strings::trim_space;

use super::export::{Error, JsonGraph, JsonNode, mkdir_all, path_err, write_file};
use super::formats::{read_graph_json, read_object};
use super::wiki::unique;
use crate::idutil::make_id;
use crate::security::sanitize_label;

/// The files of the last export, so that the next removes those it no longer writes (#911).
const MANIFEST: &str = ".graphify_okf_manifest.json";

/// The longest directory of a concept. No longer path can be made (`PATH_MAX`), and the plan lists
/// each of its ancestors, which takes the square of its length.
const MAX_DIR: usize = 4096;

/// The most bytes in the names of all directories of a bundle, each from the root. A million source
/// files stay below it; some hundred nodes just under [`MAX_DIR`] would take all memory.
const MAX_PLAN: usize = 256 << 20;

// --- OKF (Open Knowledge Format) bundle ---
//
// `okf_from_json` serializes the graph at a graph.json as an Open Knowledge Format bundle under
// an output directory: one markdown concept document per node (YAML frontmatter + a "# Relations"
// section of bundle-relative links), plus an index.md at each directory level. The bundle is
// human- and agent-friendly, SDK-free, and byte-stable across rebuilds (nodes, edges, and
// directory entries are sorted), so it diffs cleanly. Only graph metadata is emitted, never
// source file bodies.
//
// Concept paths mirror the source tree: a node from src/a.go lands at /src/a.go/<id>.md, and
// cross-links use the absolute, bundle-relative form (leading "/", ".md" suffix) recommended by
// the OKF spec section 5.1.

/// Go `concept` (`okf.go:31`): one node placed at its bundle-relative path (no leading slash, no
/// .md suffix in id; "link" is the absolute form used inside relation lists).
#[derive(Clone)]
struct Concept<'a> {
    node: &'a JsonNode,
    /// Bundle-relative directory, e.g. "src/a.go" ("" = root).
    dir: String,
    /// File name without extension, e.g. "src_a_go_add".
    file: String,
}

impl Concept<'_> {
    /// Go `concept.link` (`okf.go:37`).
    fn link(&self) -> String {
        format!("/{}.md", path::join(&[&self.dir, &self.file]))
    }
}

/// Go `OKFFromJSON` (`okf.go:42`).
pub fn okf_from_json(json_path: &Path, out_dir: &Path) -> Result<(), Error> {
    let mut g = read_graph_json(json_path)?;
    add_link_ends(&mut g);
    // Go's error here is os.Getwd's `*os.SyscallError`: "getwd: <errno>".
    let abs_out = filepath::abs(out_dir)
        .map_err(|e| Error::Other(format!("getwd: {}", crate::goerr::errno_text(&e))))?;
    mkdir_in_bundle(&abs_out, &abs_out)?;

    // Place every node at a bundle path derived from its source file, then index by ID so
    // relation links can resolve endpoints.
    let nodes = g.nodes.as_deref().unwrap_or_default();
    let mut concepts: Vec<Concept> = Vec::with_capacity(nodes.len());
    let mut by_id: HashMap<&str, Concept> = HashMap::with_capacity(nodes.len());
    // Each node its own file (#911): `index` is the listing, and two ids can give one name.
    // Names are given in id order, so they do not move with the order of graph.json.
    let mut by_name: Vec<&JsonNode> = nodes.iter().collect();
    by_name.sort_by(|a, b| a.id.cmp(&b.id));
    let mut used: HashMap<String, HashMap<String, usize>> = HashMap::new();
    for n in by_name {
        let dir = concept_dir(&n.source_file);
        if dir.len() > MAX_DIR {
            return Err(Error::Other(format!(
                "export okf: the source_file of node {} has more than {MAX_DIR} bytes",
                quote(n.id.as_bytes())
            )));
        }
        let mut base = make_id(&[&n.id]);
        if base.is_empty() {
            base = "unnamed".to_string();
        }
        let taken = used
            .entry(dir.clone())
            .or_insert_with(|| HashMap::from([("index".to_string(), 2)]));
        let c = Concept {
            node: n,
            dir,
            file: unique(taken, base, 2),
        };
        concepts.push(c.clone());
        by_id.insert(&n.id, c);
    }
    sort::slice(&mut concepts, |a, b| a.file < b.file);

    // Group edges by node so each concept lists its own relations (both directions), mirroring
    // `graphify explain`.
    let rels = relations_by_node(&g, &by_id);

    let mut dirs = BTreeSet::from([String::new()]);
    let mut plan = 0;
    for c in &concepts {
        let mut d = c.dir.as_str();
        // A directory that is listed has its ancestors listed.
        while dirs.insert(d.to_string()) {
            plan += d.len();
            if plan > MAX_PLAN {
                return Err(Error::Other(format!(
                    "export okf: the directories of the bundle have more than {MAX_PLAN} bytes of names"
                )));
            }
            d = parent_dir(d);
        }
    }
    sweep(&abs_out, &dirs, &concepts)?;

    for c in &concepts {
        let body = concept_doc(
            c,
            rels.get(c.node.id.as_str())
                .map(Vec::as_slice)
                .unwrap_or_default(),
        );
        let full = safe_join(&abs_out, &c.dir, &format!("{}.md", c.file))?;
        mkdir_in_bundle(&abs_out, full.parent().unwrap_or(Path::new(".")))?;
        write_file(&full, body.as_bytes())?;
    }

    write_indexes(&abs_out, &dirs, &concepts)
}

/// A node for each link end the node list lacks, as networkx makes one.
fn add_link_ends(g: &mut JsonGraph) {
    let nodes = g.nodes.get_or_insert_default();
    let mut known: HashSet<String> = nodes.iter().map(|n| n.id.clone()).collect();
    for e in g.links.as_deref().unwrap_or_default() {
        for id in [&e.source, &e.target] {
            if !id.is_empty() && known.insert(id.clone()) {
                nodes.push(JsonNode {
                    id: id.clone(),
                    ..Default::default()
                });
            }
        }
    }
}

/// Removes the files an earlier export wrote and this one will not, with the directories that
/// leaves empty, then records what this one writes. A file the user added is in no manifest,
/// and nothing below a symbolic link is touched (D-450).
fn sweep(out: &Path, dirs: &BTreeSet<String>, concepts: &[Concept]) -> Result<(), Error> {
    let planned: BTreeSet<String> = concepts
        .iter()
        .map(|c| path::join(&[&c.dir, &format!("{}.md", c.file)]))
        .chain(dirs.iter().map(|d| path::join(&[d, "index.md"])))
        .collect();
    let manifest = out.join(MANIFEST);
    let old = read_object(&manifest).unwrap_or_default();
    let before = match old.get("files") {
        Some(Value::Array(a)) => a.as_slice(),
        _ => &[],
    };
    let stale = before.iter().filter_map(|f| match f {
        // Only a plain path to a page, so an edited manifest names nothing outside.
        Value::String(s)
            if s.ends_with(".md")
                && Path::new(s)
                    .components()
                    .all(|c| matches!(c, Component::Normal(_)))
                && !planned.contains(s) =>
        {
            Some(out.join(s))
        }
        _ => None,
    });
    for file in stale {
        let mut inside = file.ancestors().skip(1).take_while(|a| *a != out);
        if inside.any(Path::is_symlink) {
            continue;
        }
        match fs::remove_file(&file) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                return Err(path_err("remove", &file, &e));
            }
            _ => {}
        }
        for dir in file.ancestors().skip(1).take_while(|a| *a != out) {
            if fs::remove_dir(dir).is_err() {
                break;
            }
        }
    }
    let files = planned.into_iter().map(Value::String).collect();
    let doc = Value::Object(BTreeMap::from([("files".to_string(), Value::Array(files))]));
    write_file(&manifest, &marshal(&doc).map_err(Error::Json)?)
}

/// `mkdir_all(dir)` for a directory of the bundle `out`, refused when `out` or a directory
/// below it on the way is a symbolic link: the files would land where the link leads (#728,
/// D-450).
fn mkdir_in_bundle(out: &Path, dir: &Path) -> Result<(), Error> {
    let mut inside = dir.ancestors().take_while(|a| a.starts_with(out));
    if let Some(link) = inside.find(|a| a.is_symlink()) {
        return Err(Error::Other(format!(
            "export okf: {} is a symbolic link; remove it and run again",
            link.display()
        )));
    }
    mkdir_all(dir)
}

/// Go `relation` (`okf.go:97`): one edge as seen from a node: its direction marker, relation
/// name, and the absolute bundle link to the other endpoint.
struct Relation {
    rel: String,
    dir: &'static str,
    label: String,
    link: String,
}

/// Go `relationsByNode` (`okf.go:101`).
fn relations_by_node<'a>(
    g: &'a JsonGraph,
    by_id: &HashMap<&str, Concept>,
) -> BTreeMap<&'a str, Vec<Relation>> {
    let mut out: BTreeMap<&str, Vec<Relation>> = BTreeMap::new();
    let mut add = |from: &'a str, rel: &str, dir: &'static str, other: &str| {
        let Some(c) = by_id.get(other) else {
            return;
        };
        out.entry(from).or_default().push(Relation {
            rel: rel.to_string(),
            dir,
            label: label_of(c.node),
            link: c.link(),
        });
    };
    for e in g.links.as_deref().unwrap_or_default() {
        add(&e.source, &e.relation, "->", &e.target);
        add(&e.target, &e.relation, "<-", &e.source);
    }
    for r in out.values_mut() {
        sort::slice(r, |a, b| {
            if a.rel != b.rel {
                return a.rel < b.rel;
            }
            if a.dir != b.dir {
                return a.dir < b.dir;
            }
            a.link < b.link
        });
    }
    out
}

/// Go `conceptDoc` (`okf.go:134`): renders one node as an OKF concept document: YAML frontmatter
/// (with the required `type` field) followed by a "# Source" line and a grouped "# Relations"
/// section.
fn concept_doc(c: &Concept, rels: &[Relation]) -> String {
    let n = c.node;
    let kind = if n.file_type.is_empty() {
        "concept"
    } else {
        n.file_type.as_str()
    };
    let mut desc = format!("degree {}", rels.len());
    if let Some(comm) = n.community {
        desc = format!("community {comm}, {desc}");
    }
    let mut resource = n.source_file.clone();
    if !n.source_location.is_empty() {
        resource.push(':');
        resource.push_str(&n.source_location);
    }

    let mut b = String::new();
    b.push_str("---\n");
    let _ = writeln!(b, "type: {}", yaml_string(kind));
    let _ = writeln!(b, "title: {}", yaml_string(&label_of(n)));
    let _ = writeln!(b, "description: {}", yaml_string(&desc));
    if !resource.is_empty() {
        let _ = writeln!(b, "resource: {}", yaml_string(&sanitize_label(&resource)));
    }
    b.push_str("tags:\n");
    if let Some(comm) = n.community {
        let _ = writeln!(b, "  - {}", yaml_string(&format!("community:{comm}")));
    }
    b.push_str("---\n\n");

    let _ = write!(b, "# {}\n\n", label_of(n));
    if !resource.is_empty() {
        let _ = write!(b, "# Source\n\n{}\n\n", sanitize_label(&resource));
    }

    b.push_str("# Relations\n\n");
    if rels.is_empty() {
        b.push_str("_none_\n");
        return b;
    }
    let mut last_rel = "";
    for r in rels {
        if r.rel != last_rel {
            if !last_rel.is_empty() {
                b.push('\n');
            }
            let _ = write!(b, "## {}\n\n", r.rel);
            last_rel = &r.rel;
        }
        let _ = writeln!(b, "- {} [{}]({})", r.dir, r.label, r.link);
    }
    b
}

/// Go `writeIndexes` (`okf.go:190`): writes an index.md at every directory level for progressive
/// disclosure (OKF section 6): each lists the child concepts and subdirectories at that level
/// with their descriptions.
fn write_indexes(
    abs_out: &Path,
    dirs: &BTreeSet<String>,
    concepts: &[Concept],
) -> Result<(), Error> {
    let mut child_concepts: HashMap<&str, Vec<&Concept>> = HashMap::new();
    for c in concepts {
        child_concepts.entry(&c.dir).or_default().push(c);
    }
    let mut child_dirs: HashMap<&str, Vec<&str>> = HashMap::new();
    for d in dirs {
        if d.is_empty() {
            continue;
        }
        child_dirs.entry(parent_dir(d)).or_default().push(d);
    }

    for d in dirs {
        let mut b = String::new();
        let title = if d.is_empty() { "/" } else { d.as_str() };
        let _ = write!(b, "# {title}\n\n");

        let mut subs = child_dirs.remove(d.as_str()).unwrap_or_default();
        subs.sort();
        for sub in subs {
            let _ = writeln!(b, "- [{}](/{sub}/index.md)", path::base(sub));
        }

        let mut cs: Vec<&Concept> = child_concepts.get(d.as_str()).cloned().unwrap_or_default();
        sort::slice(&mut cs, |a, b| a.file < b.file);
        for c in cs {
            let _ = writeln!(
                b,
                "- [{}]({}) - {}",
                label_of(c.node),
                c.link(),
                concept_description(c.node)
            );
        }

        let full = safe_join(abs_out, d, "index.md")?;
        mkdir_in_bundle(abs_out, full.parent().unwrap_or(Path::new(".")))?;
        write_file(&full, b.as_bytes())?;
    }
    Ok(())
}

/// The name a page shows for `n`: its label on one line, its id when that is empty.
fn label_of(n: &JsonNode) -> String {
    let label = sanitize_label(&n.label);
    if label.is_empty() {
        sanitize_label(&n.id)
    } else {
        label
    }
}

/// Go `conceptDescription` (`okf.go:239`).
fn concept_description(n: &JsonNode) -> String {
    match n.community {
        Some(c) => format!("community {c}"),
        None => n.file_type.clone(),
    }
}

/// Go `conceptDir` (`okf.go:248`): maps a source file to a bundle-relative directory by
/// sanitising each path segment with idutil. An empty source file places the node at the root.
pub(super) fn concept_dir(src: &str) -> String {
    let src = trim_space(src);
    if src.is_empty() {
        return String::new();
    }
    let kept: Vec<String> = src
        .split('/')
        .map(|p| make_id(&[p]))
        .filter(|id| !id.is_empty())
        .collect();
    kept.join("/")
}

/// Go `parentDir` (`okf.go:263`).
fn parent_dir(d: &str) -> &str {
    d.rfind('/').map_or("", |i| &d[..i])
}

/// Go `safeJoin` (`okf.go:274`): joins bundle-relative parts under `base` and verifies the
/// result stays inside `base` (defence against path traversal), mirroring the containment check
/// in internal/security.
pub(super) fn safe_join(base: &Path, dir: &str, name: &str) -> Result<PathBuf, Error> {
    let base = base.to_string_lossy();
    let base: &str = &base;
    let full = filepath::join(&[base, dir, name]);
    match filepath::rel(base, &full) {
        Ok(rel) if rel != ".." && !rel.starts_with("../") => Ok(PathBuf::from(full)),
        _ => Err(Error::Other(format!(
            "OKF path {} escapes bundle root {base}",
            quote(filepath::join(&[dir, name]).as_bytes())
        ))),
    }
}

/// Go `yamlString` (`okf.go:285`): quotes a frontmatter scalar so colons, leading markers, and
/// other YAML-significant characters can't break the document.
fn yaml_string(s: &str) -> String {
    let mut q = String::with_capacity(s.len() + 2);
    q.push('"');
    for c in s.chars() {
        if matches!(c, '\\' | '"') {
            q.push('\\');
        }
        q.push(c);
    }
    q.push('"');
    q
}
