//! `merge-graphs` and `global` (#446): upstream 0.9.126 `cli.py`, `global_graph.py` and the
//! `build.py` helpers they call. Unlike `merge` (the git driver), these prefix every node id
//! with its repo tag. No cross-repo linking passes (D-489).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use gostd::json::{self, Value};

use super::query::{Error, parsing, read_file};
use crate::cli::save_result::civil_from_days;
use crate::fsutil::write_file_atomic;

type Attrs = BTreeMap<String, Value>;

/// networkx `Graph`: undirected, one edge per endpoint pair; for a `multigraph` input, one per
/// direction, `relation` and `key`. An edge keeps its direction (upstream's `_src`/`_tgt`) as the
/// order of its two ids.
#[derive(Default)]
struct Simple {
    graph: Attrs,
    ids: Vec<String>,
    nodes: HashMap<String, Attrs>,
    edges: Vec<(String, String, Attrs)>,
    pairs: HashMap<(String, String, String), usize>,
    multi: bool,
}

impl Simple {
    fn add_node(&mut self, id: &str, attrs: Attrs) {
        if !self.nodes.contains_key(id) {
            self.ids.push(id.to_string());
        }
        self.nodes.entry(id.to_string()).or_default().extend(attrs);
    }

    fn add_edge(&mut self, u: String, v: String, attrs: Attrs) {
        self.add_node(&u, Attrs::new());
        self.add_node(&v, Attrs::new());
        let key = self.key(&u, &v, &attrs);
        match self.pairs.get(&key) {
            Some(&i) => {
                let e = &mut self.edges[i];
                (e.0, e.1) = (u, v);
                e.2.extend(attrs);
            }
            None => {
                self.pairs.insert(key, self.edges.len());
                self.edges.push((u, v, attrs));
            }
        }
    }

    fn key(&self, u: &str, v: &str, attrs: &Attrs) -> (String, String, String) {
        let (mut a, mut b) = (u.to_string(), v.to_string());
        let mut kind = String::new();
        if self.multi {
            let k = attrs.get("key").and_then(id_text).unwrap_or_default();
            kind = format!("{}\0{k}", text(attrs, "relation"));
        } else if a > b {
            std::mem::swap(&mut a, &mut b);
        }
        (a, b, kind)
    }

    /// Keeps parallel links from here on: a `multigraph` input joins this graph.
    fn make_multi(&mut self) {
        self.multi = true;
        self.pairs = self
            .edges
            .iter()
            .enumerate()
            .map(|(i, (u, v, a))| (self.key(u, v, a), i))
            .collect();
    }
}

fn object(v: Option<&Value>) -> Attrs {
    match v {
        Some(Value::Object(m)) => m.clone(),
        _ => Attrs::new(),
    }
}

fn array(v: Option<&Value>) -> &[Value] {
    match v {
        Some(Value::Array(a)) => a,
        _ => &[],
    }
}

fn text<'a>(m: &'a Attrs, k: &str) -> &'a str {
    match m.get(k) {
        Some(Value::String(s)) => s,
        _ => "",
    }
}

fn int(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) if n.fract() == 0.0 => Some(*n),
        _ => None,
    }
}

fn string(s: impl Into<String>) -> Value {
    Value::String(s.into())
}

/// A node id. Another writer's numeric one reads as its text.
fn id_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn read_json(path: &Path) -> Result<Attrs, Error> {
    crate::security::check_graph_file_size(path).map_err(|e| Error::Other(e.to_string()))?;
    let v: Value = json::unmarshal(&read_file(path)?).map_err(|e| parsing(path, &e))?;
    match &v {
        Value::Object(m) => Ok(m.clone()),
        _ => Err(Error::Other(format!(
            "parsing {}: not a JSON object",
            path.display()
        ))),
    }
}

fn load(path: &Path) -> Result<Simple, Error> {
    let doc = read_json(path)?;
    let bad = |what: &str| Error::Other(format!("parsing {}: {what}", path.display()));
    let mut g = Simple {
        graph: object(doc.get("graph")),
        ..Simple::default()
    };
    if !g.graph.contains_key("hyperedges")
        && let Some(h @ Value::Array(_)) = doc.get("hyperedges")
    {
        g.graph.insert("hyperedges".to_string(), h.clone());
    }
    for n in array(doc.get("nodes")) {
        let mut attrs = object(Some(n));
        let Some(id) = attrs.remove("id").as_ref().and_then(id_text) else {
            return Err(bad("a node without an id"));
        };
        g.add_node(&id, attrs);
    }
    // `--no-cluster` graphs of other writers say `edges`.
    let links = doc.get("links").filter(|v| !matches!(v, Value::Null));
    let links = array(links.or_else(|| doc.get("edges")));
    g.multi = matches!(doc.get("multigraph"), Some(Value::Bool(true)));
    for l in links {
        let mut attrs = object(Some(l));
        let mut end = |mark: &str, key: &str| {
            let (marked, plain) = (attrs.remove(mark), attrs.remove(key));
            marked
                .or(plain)
                .as_ref()
                .and_then(id_text)
                .ok_or_else(|| bad("a link without a source and target"))
        };
        let (u, v) = (end("_src", "source")?, end("_tgt", "target")?);
        // A false flag is not proof: `merge-driver` copies it over parallel links (D-116).
        if !g.multi && g.pairs.contains_key(&g.key(&u, &v, &attrs)) {
            g.make_multi();
        }
        g.add_edge(u, v, attrs);
    }
    Ok(g)
}

/// Upstream `prefix_graph_for_global`: ids become `tag::id`, except those of `external` stubs.
fn prefixed(mut g: Simple, tag: &str, community_offset: f64) -> Simple {
    let external: HashSet<String> = g
        .nodes
        .iter()
        .filter(|(_, a)| matches!(a.get("external"), Some(Value::Bool(true))))
        .map(|(id, _)| id.clone())
        .collect();
    let has: HashSet<String> = g.ids.iter().cloned().collect();
    let rename = |id: &str| {
        if has.contains(id) && !external.contains(id) {
            format!("{tag}::{id}")
        } else {
            id.to_string()
        }
    };
    let mut h = Simple {
        graph: std::mem::take(&mut g.graph),
        multi: g.multi,
        ..Simple::default()
    };
    for id in &g.ids {
        let mut attrs = g.nodes.remove(id).unwrap_or_default();
        if !external.contains(id) {
            attrs.insert("repo".to_string(), string(tag));
            attrs
                .entry("local_id".to_string())
                .or_insert_with(|| string(id.as_str()));
        }
        // A stub too (upstream skips it): its raw number is another input's community.
        if community_offset != 0.0
            && let Some(c) = int(attrs.get("community"))
        {
            attrs.insert("local_community".to_string(), Value::Number(c));
            attrs.insert("community".to_string(), Value::Number(c + community_offset));
        }
        h.add_node(&rename(id), attrs);
    }
    for (u, v, attrs) in g.edges {
        h.add_edge(rename(&u), rename(&v), attrs);
    }
    if let Some(Value::Array(list)) = h.graph.get("hyperedges") {
        let list = list
            .iter()
            .map(|he| {
                let Value::Object(m) = he else {
                    return he.clone();
                };
                let mut m = m.clone();
                if let Some(Value::Array(members)) = m.get("nodes") {
                    let members = members
                        .iter()
                        .map(|n| match id_text(n) {
                            Some(s) if has.contains(&s) => string(rename(&s)),
                            _ => n.clone(),
                        })
                        .collect();
                    m.insert("nodes".to_string(), Value::Array(members));
                }
                if let Some(id) = m.get("id").and_then(id_text).filter(|s| !s.is_empty()) {
                    m.insert("id".to_string(), string(format!("{tag}::{id}")));
                }
                Value::Object(m)
            })
            .collect();
        h.graph.insert("hyperedges".to_string(), Value::Array(list));
    }
    h
}

/// networkx `node_link_data`, plus the top-level `hyperedges` slot when `hyperedges` is given.
/// `markers` adds `_src`/`_tgt`: upstream reloads the global graph without restoring direction
/// from `source`/`target`, so without them its next save reverses links.
fn save(path: &Path, g: &Simple, hyperedges: Option<Value>, markers: bool) -> Result<(), Error> {
    let nodes = g.ids.iter().map(|id| {
        let mut a = g.nodes[id].clone();
        a.insert("id".to_string(), string(id.as_str()));
        Value::Object(a)
    });
    let links = g.edges.iter().map(|(u, v, attrs)| {
        let mut a = attrs.clone();
        a.insert("source".to_string(), string(u.as_str()));
        a.insert("target".to_string(), string(v.as_str()));
        if markers {
            a.insert("_src".to_string(), string(u.as_str()));
            a.insert("_tgt".to_string(), string(v.as_str()));
        }
        Value::Object(a)
    });
    let mut pairs = HashSet::new();
    let parallel = g
        .edges
        .iter()
        .any(|(u, v, _)| !pairs.insert(if u <= v { (u, v) } else { (v, u) }));
    let mut doc = Attrs::from([
        ("directed".to_string(), Value::Bool(false)),
        ("multigraph".to_string(), Value::Bool(parallel)),
        ("graph".to_string(), Value::Object(g.graph.clone())),
        ("nodes".to_string(), Value::Array(nodes.collect())),
        ("links".to_string(), Value::Array(links.collect())),
    ]);
    if let Some(h) = hyperedges {
        doc.insert("hyperedges".to_string(), h);
    }
    write_json(path, &Value::Object(doc), crate::export::pretty_json())
}

fn write_json(path: &Path, v: &Value, indent: bool) -> Result<(), Error> {
    let data = if indent {
        json::marshal_indent(v, "", "  ")
    } else {
        json::marshal(v)
    }
    .map_err(|e| Error::Other(e.to_string()))?;
    write_file_atomic(path, &data, 0o644).map_err(|e| Error::Other(e.to_string()))
}

/// Upstream `distinct_repo_tags`: the name of each graph's `graphify-out/..` directory, widened
/// with its parent and then numbered until no two graphs share a tag.
pub fn distinct_repo_tags(paths: &[PathBuf]) -> Vec<String> {
    let name = |p: Option<&Path>| {
        // pathlib names a trailing `..` as itself; `file_name` has none for it.
        p.and_then(|p| p.components().next_back())
            .and_then(|c| match c {
                Component::Normal(_) | Component::ParentDir => c.as_os_str().to_str(),
                _ => None,
            })
            .unwrap_or_default()
            .to_string()
    };
    let dirs: Vec<Option<&Path>> = paths
        .iter()
        .map(|p| p.parent().and_then(Path::parent))
        .collect();
    let or_repo = |s: String| if s.is_empty() { "repo".to_string() } else { s };
    let mut tags: Vec<String> = dirs.iter().map(|d| or_repo(name(*d))).collect();
    if tags.iter().collect::<HashSet<_>>().len() != tags.len() {
        tags = dirs
            .iter()
            .map(|d| {
                let (own, parent) = (name(*d), name(d.and_then(Path::parent)));
                if own.is_empty() || parent.is_empty() {
                    or_repo(own)
                } else {
                    format!("{parent}_{own}")
                }
            })
            .collect();
    }
    let mut seen: HashMap<String, usize> = HashMap::new();
    tags.into_iter()
        .map(|t| {
            let n = seen.entry(t.clone()).or_insert(0);
            *n += 1;
            if *n == 1 { t } else { format!("{t}-{n}") }
        })
        .collect()
}

/// What [`merge_graphs`] wrote.
pub struct Merged {
    pub nodes: usize,
    pub edges: usize,
    /// External nodes that several inputs share.
    pub unified: usize,
    /// Nodes that got their `previous` community back.
    pub restored: usize,
}

/// Upstream `merge-graphs`: the graphs at `paths`, tagged [`distinct_repo_tags`], as one graph
/// at `out`. `previous` is an earlier merged graph whose communities the nodes take back.
pub fn merge_graphs(
    paths: &[PathBuf],
    out: &Path,
    previous: Option<&Path>,
) -> Result<Merged, Error> {
    let mut community = HashMap::new();
    if let Some(p) = previous {
        let doc = read_json(p).map_err(|e| {
            Error::Other(format!(
                "--previous file is not readable JSON: {} ({e})",
                p.display()
            ))
        })?;
        for n in array(doc.get("nodes")) {
            let n = object(Some(n));
            if let Some(c) = int(n.get("community"))
                && !text(&n, "id").is_empty()
            {
                community.insert(text(&n, "id").to_string(), c);
            }
        }
    }
    let graphs = paths
        .iter()
        .map(|p| load(p))
        .collect::<Result<Vec<_>, _>>()?;
    let total: usize = graphs.iter().map(|g| g.ids.len()).sum();
    let mut merged = Simple {
        multi: graphs.iter().any(|g| g.multi),
        ..Simple::default()
    };
    let (mut hyperedges, mut seen) = (Vec::new(), HashSet::new());
    let mut offset = 0.0_f64;
    for (g, tag) in graphs.into_iter().zip(distinct_repo_tags(paths)) {
        let mut h = prefixed(g, &tag, offset);
        for he in array(h.graph.get("hyperedges")) {
            let id = text(&object(Some(he)), "id").to_string();
            if !id.is_empty() && seen.insert(id) {
                hyperedges.push(he.clone());
            }
        }
        h.graph.remove("hyperedges");
        merged.graph.append(&mut h.graph);
        for id in &h.ids {
            let attrs = h.nodes.remove(id).unwrap_or_default();
            if let Some(c) = int(attrs.get("community")) {
                offset = offset.max(c + 1.0);
            }
            merged.add_node(id, attrs);
        }
        for (u, v, attrs) in h.edges {
            merged.add_edge(u, v, attrs);
        }
    }
    let mut restored = 0;
    if previous.is_some() {
        for (id, attrs) in &mut merged.nodes {
            match community.get(id) {
                Some(c) => {
                    attrs.insert("community".to_string(), Value::Number(*c));
                    restored += 1;
                }
                None => {
                    attrs.remove("community");
                }
            }
        }
    }
    if !hyperedges.is_empty() {
        merged
            .graph
            .insert("hyperedges".to_string(), Value::Array(hyperedges.clone()));
    }
    // A link at `out` is replaced, not followed: a repository can commit one in graphify-out
    // (D-450; upstream writes through it).
    save(out, &merged, Some(Value::Array(hyperedges)), false)?;
    Ok(Merged {
        nodes: merged.ids.len(),
        edges: merged.edges.len(),
        unified: total.saturating_sub(merged.ids.len()),
        restored,
    })
}

/// The global graph in `dir` (`~/.graphify`): one graph of many repos and its manifest.
pub struct Global {
    pub dir: PathBuf,
}

/// What [`Global::add`] did.
pub struct Added {
    /// The source graph has not changed since the last add.
    pub skipped: bool,
    pub nodes_added: usize,
    pub nodes_removed: usize,
}

impl Global {
    pub fn graph_path(&self) -> PathBuf {
        self.dir.join("global-graph.json")
    }

    /// Where to write a store file: through a user's symlink, as upstream `_atomic_replace`.
    fn target(path: PathBuf) -> PathBuf {
        std::fs::canonicalize(&path).unwrap_or(path)
    }

    fn manifest_path(&self) -> PathBuf {
        self.dir.join("global-manifest.json")
    }

    /// The manifest's `repos` map.
    pub fn repos(&self, warn: &mut dyn Write) -> BTreeMap<String, Value> {
        object(self.manifest(warn).get("repos"))
    }

    /// Upstream `_load_manifest`: the whole object, so that an add or remove keeps its other keys.
    /// A file that does not parse is moved aside, not overwritten; a malformed repo entry is
    /// dropped alone.
    fn manifest(&self, warn: &mut dyn Write) -> Attrs {
        let fresh = || {
            Attrs::from([
                ("version".to_string(), Value::Number(1.0)),
                ("repos".to_string(), Value::Object(Attrs::new())),
            ])
        };
        let path = self.manifest_path();
        if !path.exists() {
            return fresh();
        }
        let read = read_json(&path).and_then(|m| match m.get("repos") {
            Some(Value::Object(r)) => Ok((r.clone(), m)),
            _ => Err(Error::Other(
                "expected a manifest object with a repos map".to_string(),
            )),
        });
        match read {
            Ok((mut repos, mut manifest)) => {
                repos.retain(|name, info| {
                    let ok = matches!(info, Value::Object(_));
                    if !ok {
                        let _ = writeln!(
                            warn,
                            "[graphify global] dropped malformed repo entry {name} from {}",
                            path.display()
                        );
                    }
                    ok
                });
                manifest.insert("repos".to_string(), Value::Object(repos));
                manifest
            }
            Err(e) => {
                let mut backup = path.clone().into_os_string();
                backup.push(format!(".corrupt.{}", now().as_secs()));
                let backup = PathBuf::from(backup);
                let moved = match std::fs::rename(&path, &backup) {
                    Ok(()) => format!("moved to {}", backup.display()),
                    Err(r) => format!("could not be backed up ({r})"),
                };
                let _ = writeln!(
                    warn,
                    "[graphify global] manifest at {} failed to parse ({e}); {moved}; starting fresh.",
                    path.display()
                );
                fresh()
            }
        }
    }

    fn save_repos(&self, mut manifest: Attrs, repos: Attrs) -> Result<(), Error> {
        manifest.insert("repos".to_string(), Value::Object(repos));
        let path = Self::target(self.manifest_path());
        write_json(&path, &Value::Object(manifest), true)
    }

    fn graph(&self) -> Result<Simple, Error> {
        let path = self.graph_path();
        if !path.exists() {
            return Ok(Simple::default());
        }
        load(&path)
    }

    /// Upstream `global_add`: replaces the nodes tagged `tag` with those of the graph at
    /// `source`. A node with no `source_file` joins the global one of the same label.
    pub fn add(&self, source: &Path, tag: &str, warn: &mut dyn Write) -> Result<Added, Error> {
        if !source.exists() {
            return Err(Error::Other(format!(
                "graph not found: {}",
                source.display()
            )));
        }
        let manifest = self.manifest(warn);
        let mut repos = object(manifest.get("repos"));
        crate::security::check_graph_file_size(source).map_err(|e| Error::Other(e.to_string()))?;
        let hash: String = gostd::sha256::sum256(&read_file(source)?)[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let resolved = std::fs::canonicalize(source)
            .unwrap_or_else(|_| source.to_path_buf())
            .to_string_lossy()
            .into_owned();
        let existing = object(repos.get(tag));
        let was = text(&existing, "source_path");
        if !was.is_empty() && was != resolved {
            let _ = writeln!(
                warn,
                "[graphify global] warning: repo tag '{tag}' previously pointed to '{was}', now \
                 updating to '{resolved}'. Use --as <tag> to give it a different name."
            );
        }
        if text(&existing, "source_hash") == hash {
            return Ok(Added {
                skipped: true,
                nodes_added: 0,
                nodes_removed: 0,
            });
        }
        let loaded = load(source)?;
        let mut src = prefixed(loaded, tag, 0.0);
        let mut g = self.graph()?;
        let removed = prune(&mut g, tag);
        if src.multi {
            g.make_multi();
        }

        let sourceless = |a: &Attrs| text(a, "source_file").is_empty();
        let external: HashMap<&str, &String> = g
            .ids
            .iter()
            .filter(|id| sourceless(&g.nodes[*id]))
            .map(|id| (text(&g.nodes[id], "label"), id))
            .filter(|(label, _)| !label.is_empty())
            .collect();
        let mut remap: HashMap<String, String> = src
            .ids
            .iter()
            .filter(|id| sourceless(&src.nodes[*id]))
            .filter_map(|id| {
                let to = external.get(text(&src.nodes[id], "label"))?;
                Some((id.clone(), (*to).clone()))
            })
            .collect();
        let added = src.ids.len() - remap.len();
        let edge_count = src.edges.len();
        let marked = |a: &Attrs| matches!(a.get("external"), Some(Value::Bool(true)));
        for id in &src.ids {
            if remap.contains_key(id) {
                continue;
            }
            let mut attrs = src.nodes.remove(id).unwrap_or_default();
            // An `external` stub keeps its bare id, which a stub `prune` kept for another
            // repo's link may hold under another label: the incoming one takes the prefix.
            if marked(&attrs)
                && g.nodes
                    .get(id)
                    .is_some_and(|a| !marked(a) && text(a, "label") != text(&attrs, "label"))
            {
                let to = format!("{tag}::{id}");
                attrs.insert("repo".to_string(), string(tag));
                attrs.insert("local_id".to_string(), string(id.as_str()));
                g.add_node(&to, attrs);
                remap.insert(id.clone(), to);
            } else {
                g.add_node(id, attrs);
            }
        }
        let to = |id: String| remap.get(&id).cloned().unwrap_or(id);
        for (u, v, attrs) in src.edges {
            let (u, v) = (to(u), to(v));
            // No self-loop from the remapping.
            if u != v {
                g.add_edge(u, v, attrs);
            }
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| Error::Other(e.to_string()))?;
        save(&Self::target(self.graph_path()), &g, None, true)?;

        let entry = Attrs::from([
            ("added_at".to_string(), string(timestamp())),
            ("source_path".to_string(), string(resolved)),
            ("node_count".to_string(), Value::Number(added as f64)),
            ("edge_count".to_string(), Value::Number(edge_count as f64)),
            ("source_hash".to_string(), string(hash)),
        ]);
        repos.insert(tag.to_string(), Value::Object(entry));
        self.save_repos(manifest, repos)?;
        Ok(Added {
            skipped: false,
            nodes_added: added,
            nodes_removed: removed,
        })
    }

    /// Upstream `global_remove`: the count of nodes pruned.
    pub fn remove(&self, tag: &str, warn: &mut dyn Write) -> Result<usize, Error> {
        let manifest = self.manifest(warn);
        let mut repos = object(manifest.get("repos"));
        if repos.remove(tag).is_none() {
            return Err(Error::Other(format!(
                "\"repo '{tag}' not in global graph\""
            )));
        }
        let mut g = self.graph()?;
        let removed = prune(&mut g, tag);
        std::fs::create_dir_all(&self.dir).map_err(|e| Error::Other(e.to_string()))?;
        save(&Self::target(self.graph_path()), &g, None, true)?;
        self.save_repos(manifest, repos)?;
        Ok(removed)
    }
}

/// Upstream `prune_repo_from_graph`: drops the nodes tagged `tag` and their edges. A stub of
/// `tag` (no `source_file`) that another node's link reaches is shared: it stays, in the form of
/// upstream's external nodes (no prefix, no `repo`). It keeps the prefix if a node of another
/// label has the bare id. It and an `external` node go with the last link to them.
fn prune(g: &mut Simple, tag: &str) -> usize {
    let own = |a: &Attrs| matches!(a.get("repo"), Some(Value::String(r)) if r == tag);
    let mut next: HashMap<&str, Vec<&str>> = HashMap::new();
    for (u, v, _) in &g.edges {
        next.entry(u).or_default().push(v);
        next.entry(v).or_default().push(u);
    }
    let mut stack: Vec<&str> = g
        .ids
        .iter()
        .map(String::as_str)
        .filter(|id| !own(&g.nodes[*id]))
        .collect();
    let mut live: HashSet<&str> = stack.iter().copied().collect();
    while let Some(n) = stack.pop() {
        for &m in next.get(n).into_iter().flatten() {
            if text(&g.nodes[m], "source_file").is_empty() && live.insert(m) {
                stack.push(m);
            }
        }
    }
    let prefix = format!("{tag}::");
    let names: HashMap<String, String> = live
        .into_iter()
        .map(|id| {
            let to = match id.strip_prefix(&prefix) {
                Some(local)
                    if own(&g.nodes[id])
                        && g.nodes
                            .get(local)
                            .is_none_or(|a| text(a, "label") == text(&g.nodes[id], "label")) =>
                {
                    local
                }
                _ => id,
            };
            (id.to_string(), to.to_string())
        })
        .collect();

    let mut removed = g.ids.len() - names.len();
    let mut kept = Simple {
        graph: std::mem::take(&mut g.graph),
        multi: g.multi,
        ..Simple::default()
    };
    for id in std::mem::take(&mut g.ids) {
        let mut attrs = g.nodes.remove(&id).unwrap_or_default();
        let Some(to) = names.get(&id) else { continue };
        if own(&attrs) {
            for k in ["repo", "local_id", "local_community"] {
                attrs.remove(k);
            }
        }
        kept.add_node(to, attrs);
    }
    let mut lost = HashSet::new();
    for (u, v, attrs) in std::mem::take(&mut g.edges) {
        match (names.get(&u), names.get(&v)) {
            (Some(u), Some(v)) => kept.add_edge(u.clone(), v.clone(), attrs),
            (u, v) => lost.extend(u.into_iter().chain(v).cloned()),
        }
    }
    // A stub, `external` or kept by an earlier prune, goes when this one takes its last link
    // (upstream keeps it).
    for (u, v, _) in &kept.edges {
        lost.remove(u);
        lost.remove(v);
    }
    let nodes = &kept.nodes;
    lost.retain(|id| {
        let a = &nodes[id];
        !a.contains_key("repo") && text(a, "source_file").is_empty()
    });
    removed += lost.len();
    kept.ids.retain(|id| !lost.contains(id));
    kept.nodes.retain(|id, _| !lost.contains(id));
    *g = kept;
    removed
}

fn now() -> std::time::Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

/// Python `datetime.now(timezone.utc).isoformat()`.
fn timestamp() -> String {
    let t = now();
    let secs = t.as_secs();
    let (y, mo, d) = civil_from_days((secs / 86_400) as i64);
    let (h, mi, s) = (secs % 86_400 / 3600, secs % 3600 / 60, secs % 60);
    format!(
        "{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{:06}+00:00",
        t.subsec_micros()
    )
}
