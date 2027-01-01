//! Port of `analyze.go`: god nodes, surprising cross-file connections, and file-level import
//! cycles.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use gostd::strings;

use crate::detect::{SUPPORTED_EXTENSIONS, is_document};
use crate::extract::is_schema_id;
use crate::model::{Attributes, Confidence, Edge, Graph, Node, Relation, Text};

/// Go `g.Nodes[id]` on a missing id: the zero `Node`.
static ZERO_NODE: Node = Node {
    id: Text::EMPTY,
    label: Text::EMPTY,
    file_type: Text::EMPTY,
    source_file: Text::EMPTY,
    source_location: Text::EMPTY,
    computed_name: Text::EMPTY,
    attributes: Attributes::new(),
};

/// Go `g.Nodes[id]`.
fn node_of<'a>(g: &'a Graph, id: &str) -> &'a Node {
    g.node(id).unwrap_or(&ZERO_NODE)
}

/// Go `GodNode` (`analyze.go:18`): a highly-connected core abstraction.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GodNode {
    pub id: String,
    pub label: String,
    pub degree: i64,
}

gostd::json_fields!(GodNode, "analyze.GodNode", {
    id => "id",
    label => "label",
    degree => "degree",
});

/// Go `GodNodes` (`analyze.go:32`): the `top_n` most-connected real entities (file hubs, concept
/// nodes, generic JSON keys, and prose and media nodes excluded), optionally without nodes above
/// the degree percentile `exclude_hubs_percentile` (1-100; 0 keeps the historical ranking).
pub fn god_nodes(g: &Graph, top_n: i64, exclude_hubs_percentile: i64) -> Vec<GodNode> {
    god_nodes_by(g, &|id| g.degree(id), top_n, exclude_hubs_percentile)
}

/// #911: the networkx degree of each node over `links`, the ends of every link: a self-loop
/// counts 2, and so does each parallel link. `Graph::degree` counts distinct neighbours.
pub fn link_degrees<'a>(links: impl Iterator<Item = (&'a str, &'a str)>) -> HashMap<String, usize> {
    let mut degrees: HashMap<String, usize> = HashMap::new();
    for (source, target) in links {
        for end in [source, target] {
            *degrees.entry(end.to_string()).or_default() += 1;
        }
    }
    degrees
}

/// [`god_nodes`] with `degree` as the degree of a node: upstream ranks the graph as loaded.
pub fn god_nodes_by(
    g: &Graph,
    degree: &dyn Fn(&str) -> usize,
    top_n: i64,
    exclude_hubs_percentile: i64,
) -> Vec<GodNode> {
    let ids = g.node_ids();
    let (mut hub_threshold, mut has_threshold) = (0, false);
    if exclude_hubs_percentile > 0 && !ids.is_empty() {
        let mut degrees: Vec<i64> = ids.iter().map(|id| degree(id) as i64).collect();
        degrees.sort();
        // Go int arithmetic wraps; an out-of-range index panics in both languages.
        let mut idx = (degrees.len() as i64).wrapping_mul(exclude_hubs_percentile) / 100;
        if idx > 0 {
            idx -= 1;
        }
        if idx >= degrees.len() as i64 {
            idx = degrees.len() as i64 - 1;
        }
        hub_threshold = degrees[idx as usize];
        has_threshold = true;
    }
    let methods = method_ids(g);
    // The first topN of a stable sort by degree, without the sort: a node goes in behind every
    // kept node of its degree or more, so ties stay in id order.
    let top_n = top_n.max(1);
    let mut out: Vec<GodNode> = Vec::new();
    for id in ids {
        let d = degree(id) as i64;
        if out.len() as i64 >= top_n && out.last().is_some_and(|l| d <= l.degree) {
            continue;
        }
        if has_threshold && d > hub_threshold {
            continue;
        }
        if is_file_node_by(g, id, &methods, degree)
            || is_concept_node(g, id)
            || is_json_key_node(g, id)
        {
            continue;
        }
        // Upstream #6184: a changelog's title is not a code abstraction.
        let n = node_of(g, id);
        if n.is_heading() || matches!(n.file_type.as_str(), "document" | "paper" | "image") {
            continue;
        }
        let mut at = out.len();
        while at > 0 && out[at - 1].degree < d {
            at -= 1;
        }
        out.insert(
            at,
            GodNode {
                id: id.to_string(),
                label: n.label.to_string(),
                degree: d,
            },
        );
        out.truncate(top_n as usize);
    }
    out
}

/// Go `jsonNoiseLabels` (`analyze.go:78`): generic JSON keys (package.json, schemas) that
/// accumulate edges mechanically without naming an abstraction.
fn is_json_noise_label(s: &str) -> bool {
    matches!(
        s,
        "start"
            | "end"
            | "name"
            | "id"
            | "type"
            | "properties"
            | "value"
            | "key"
            | "data"
            | "items"
            | "title"
            | "description"
            | "version"
            | "dependencies"
            | "devdependencies"
            | "peerdependencies"
            | "optionaldependencies"
            | "bundleddependencies"
            | "bundledependencies"
    )
}

/// Go `isJSONKeyNode` (`analyze.go:87`): whether a node is a generic key inside a .json file.
pub(super) fn is_json_key_node(g: &Graph, id: &str) -> bool {
    let n = node_of(g, id);
    if !strings::to_lower(&n.source_file).ends_with(".json") {
        return false;
    }
    is_json_noise_label(&strings::to_lower(strings::trim_space(&n.label)))
}

/// Go `semanticRelations` (`analyze.go:97`): the LLM-inferred edge relations the enrichment stage
/// emits; `surprising` treats them as insights in their own right.
fn is_semantic_relation(s: &str) -> bool {
    matches!(
        s,
        "cites" | "conceptually_related_to" | "semantically_similar_to"
    )
}

/// Go `Surprise` (`analyze.go:104`): a non-obvious cross-file connection.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Surprise {
    pub source: String,
    pub target: String,
    pub relation: String,
    pub confidence: String,
    pub source_files: [String; 2],
    pub note: String,
}

/// The suffixes of upstream `CODE_EXTENSIONS` that no extractor here reads: a graph.json that
/// Python built has such files.
pub(crate) const UPSTREAM_CODE_EXTS: &[&str] = &[".ets", ".ino", ".sql"];

/// Upstream `_file_category`.
fn file_category(path: &str) -> &'static str {
    // The last dot of the whole path, unless the project declares the extension.
    let ext = path.rfind('.').map_or("", |i| &path[i..]);
    let ext = strings::to_lower(crate::langfamily::lang_ext(ext));
    match ext.as_str() {
        ".pdf" => "paper",
        ".png" | ".jpg" | ".jpeg" | ".gif" | ".webp" | ".svg" => "image",
        e if SUPPORTED_EXTENSIONS.contains(&e) && !is_document(path) => "code",
        e if UPSTREAM_CODE_EXTS.contains(&e) => "code",
        _ => "doc",
    }
}

/// Upstream `_top_level_dir`: the first path component, `.` for a file at the root.
fn top_level_dir(path: &str) -> &str {
    let mut p = path;
    while let Some(rest) = p.strip_prefix("./").or_else(|| p.strip_prefix(".\\")) {
        p = rest;
    }
    p.split_once(['/', '\\']).map_or(".", |(top, _)| top)
}

/// Upstream `_surprise_score`, with whether the edge bridges two communities. A concept has no
/// source file, so it earns no file-type or directory bonus: upstream drops concepts, and with
/// the bonuses they would take every place.
fn surprise_score(g: &Graph, nc: &BTreeMap<&str, i64>, e: &Edge) -> (i64, bool) {
    let (u, v) = (e.source.as_str(), e.target.as_str());
    let (a, b) = (node_of(g, u), node_of(g, v));
    let (su, sv) = (a.source_file.as_str(), b.source_file.as_str());
    let files = !su.is_empty() && !sv.is_empty();
    let cats = [file_category(su), file_category(sv)];
    // A guessed call across languages, or between code and prose, is resolver noise.
    let noise = e.confidence == Confidence::INFERRED
        && matches!(e.relation.as_str(), "calls" | "uses")
        && (crate::langfamily::cross(su, sv)
            || files && (cats == ["code", "doc"] || cats == ["doc", "code"]));
    let bridge = matches!((nc.get(u), nc.get(v)), (Some(x), Some(y)) if x != y);
    let mut score = match e.confidence.as_str() {
        _ if noise => 0,
        "AMBIGUOUS" => 3,
        "INFERRED" => 2,
        _ => 1,
    };
    if !noise {
        if files && cats[0] != cats[1] {
            score += 2;
        }
        // merge-graphs and global prefix each id with `repo::`; the model has no `repo` field.
        let repo = |id: &'_ str| id.split_once("::").map(|(r, _)| r.to_string());
        if files && (repo(u), top_level_dir(su)) != (repo(v), top_level_dir(sv)) {
            score += 2;
        }
        score += i64::from(bridge);
    }
    if e.relation.as_str() == "semantically_similar_to" {
        score = score * 3 / 2;
    }
    let (du, dv) = (g.degree(u), g.degree(v));
    if du.min(dv) <= 2 && du.max(dv) >= 5 {
        score += 1;
    }
    (score, bridge)
}

/// Upstream `surprising_connections`: up to `top_n` cross-file edges between real entities,
/// ranked by how non-obvious they are. Without one, edges that bridge two communities.
pub fn surprising(g: &Graph, c: &BTreeMap<i64, Vec<Text>>, top_n: i64) -> Vec<Surprise> {
    // Go `cluster.NodeCommunity`. Go ranges a map, so a node listed in two communities gets a
    // random one; here the largest community id wins (ascending order, last write).
    let mut nc: BTreeMap<&str, i64> = BTreeMap::new();
    for (cid, nodes) in c {
        for n in nodes {
            nc.insert(n.as_str(), *cid);
        }
    }
    let methods = method_ids(g);
    let structural = |e: &Edge| {
        e.relation == Relation::IMPORTS
            || e.relation == Relation::IMPORTS_FROM
            || e.relation == Relation::CONTAINS
            || e.relation == Relation::METHOD
    };

    // (score, whether it bridges two communities, edge): only the few that are shown get their text.
    let mut cands: Vec<(i64, bool, &Edge)> = Vec::new();
    for e in g.edges() {
        if structural(e) {
            continue;
        }
        let (u, v) = (e.source.as_str(), e.target.as_str());
        let (uf, vf) = (entity_loc(g, u), entity_loc(g, v));
        if uf.is_empty() || vf.is_empty() || uf == vf {
            continue;
        }
        // A semantic edge (LLM-inferred relation into a concept) is itself the insight: a prose
        // note linking to a concept is meaningful even when the note looks like a file hub (its
        // label is the file basename). So the file-hub exclusion, which suppresses mechanical
        // AST edges, is skipped for semantic edges; the extract-concept exclusion still applies.
        let sem = is_semantic_relation(e.relation.as_str());
        if is_concept_node(g, u) || is_concept_node(g, v) {
            continue;
        }
        if !sem && (is_file_node(g, u, &methods) || is_file_node(g, v, &methods)) {
            continue;
        }
        let (score, bridge) = surprise_score(g, &nc, e);
        cands.push((score, bridge, e));
    }
    // Go `sort.SliceStable` by score descending (`analyze.go:157`).
    cands.sort_by_key(|c| Reverse(c.0));
    let mut found: Vec<(&Edge, String)> = cands
        .into_iter()
        .map(|(_, bridge, e)| {
            let note = if bridge {
                "bridges separate communities"
            } else {
                ""
            };
            (e, note.to_string())
        })
        .collect();

    // Upstream `_cross_community_surprises`, one edge per pair of communities.
    if found.is_empty() {
        let mut bridges: Vec<(&Edge, i64, i64)> = g
            .edges()
            .iter()
            .filter(|e| !structural(e))
            .filter_map(|e| {
                let (x, y) = (*nc.get(e.source.as_str())?, *nc.get(e.target.as_str())?);
                let real =
                    !is_file_node(g, &e.source, &methods) && !is_file_node(g, &e.target, &methods);
                (x != y && real).then_some((e, x, y))
            })
            .collect();
        bridges.sort_by_key(|(e, ..)| match e.confidence.as_str() {
            "AMBIGUOUS" => 0,
            "INFERRED" => 1,
            "EXTRACTED" => 2,
            _ => 3,
        });
        let mut pairs = BTreeSet::new();
        found = bridges
            .into_iter()
            .filter(|&(_, x, y)| pairs.insert((x.min(y), x.max(y))))
            .map(|(e, x, y)| (e, format!("Bridges community {x} → community {y}")))
            .collect();
    }

    found
        .into_iter()
        .take(top_n.max(0) as usize)
        .map(|(e, note)| Surprise {
            source: node_of(g, &e.source).label.to_string(),
            target: node_of(g, &e.target).label.to_string(),
            relation: e.relation.as_str().to_string(),
            confidence: e.confidence.as_str().to_string(),
            source_files: [entity_loc(g, &e.source), entity_loc(g, &e.target)].map(Cow::into_owned),
            note,
        })
        .collect()
}

/// Go `Cycle` (`analyze.go:169`): a circular file-level import dependency.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cycle {
    pub files: Vec<String>,
}

/// Go `ImportCycles` (`analyze.go:176`): circular dependencies in the file-level import graph
/// built from imports_from edges, at most `max_len` files long, deduplicated by rotation,
/// shortest first, at most `top_n`. As upstream, each length is searched in turn, so longer
/// cycles never crowd out shorter ones, and each cycle starts at its smallest filename.
///
/// Go ranges the map `raw` twice (to collect names, then to fill `adj`/`radj`); `raw` is a
/// `BTreeMap` here. The names are sorted and deduplicated and each `adj` row is sorted, so only
/// the order of a `radj` row could differ, and it only feeds the reverse BFS, whose distances
/// do not depend on queue order within a level.
pub fn import_cycles(g: &Graph, max_len: i64, top_n: i64) -> Vec<Cycle> {
    let mut raw: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for e in g.edges() {
        // Type-only imports are erased at compile time, so they cannot form a runtime cycle
        // (upstream find_import_cycles skips them too). Deferred imports run late.
        if e.relation != Relation::IMPORTS_FROM || e.type_only() || e.deferred() {
            continue;
        }
        let (uf, vf) = (
            node_of(g, &e.source).source_file.as_str(),
            node_of(g, &e.target).source_file.as_str(),
        );
        if uf.is_empty() || vf.is_empty() || uf == vf {
            continue;
        }
        raw.entry(uf).or_default().push(vf);
    }
    // Files become ints in sorted order, so int order is name order.
    let mut names: Vec<&str> = Vec::with_capacity(raw.len());
    for (s, vs) in &raw {
        names.push(*s);
        names.extend(vs);
    }
    names.sort();
    names.dedup();
    let idx: BTreeMap<&str, usize> = names.iter().enumerate().map(|(i, s)| (*s, i)).collect();
    let n = names.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut radj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (s, vs) in &raw {
        let u = idx[s];
        for v in vs {
            adj[u].push(idx[v]);
        }
        adj[u].sort();
        adj[u].dedup();
        for &v in &adj[u] {
            radj[v].push(u);
        }
    }
    let comp = scc(&adj);

    // No cycle is longer than its strongly connected component.
    let mut size = vec![0i64; n];
    for &c in &comp {
        size[c as usize] += 1;
    }
    let longest = size.iter().copied().max().unwrap_or(0).min(max_len);

    let mut cycles: Vec<Cycle> = Vec::new();
    let mut visited = vec![false; n];
    let mut dist = vec![0usize; n]; // edges back to start, valid when stamp matches
    let mut stamp = vec![0usize; n];
    let mut pass = 0;
    let mut queue: Vec<usize> = Vec::new();
    let mut path: Vec<usize> = Vec::new();
    let full = |found: usize| found as i64 >= top_n;
    for len in 2..=longest {
        for start in 0..n {
            if full(cycles.len()) || crate::deadline::passed() {
                return cycles;
            }
            if size[comp[start] as usize] < len {
                continue;
            }
            // Reverse BFS inside the start's component: a cycle never leaves it.
            pass += 1;
            queue.clear();
            queue.push(start);
            stamp[start] = pass;
            dist[start] = 0;
            let mut h = 0;
            while h < queue.len() {
                let v = queue[h];
                h += 1;
                if dist[v] as i64 >= len {
                    continue;
                }
                for &u in &radj[v] {
                    if u < start && comp[u] == comp[start] && stamp[u] != pass {
                        stamp[u] = pass;
                        dist[u] = dist[v] + 1;
                        queue.push(u);
                    }
                }
            }
            if queue.len() == 1 {
                continue;
            }
            visited[start] = true;
            path.clear();
            path.push(start);
            // Go's recursive `dfs(start)` run on an explicit stack of (node, next neighbour
            // index) frames; when a frame is exhausted the parent un-marks it (`path.pop`,
            // `visited = false`). Neighbours are scanned in `adj` order.
            let mut frames: Vec<(usize, usize)> = vec![(start, 0)];
            let mut steps = 0u32;
            while let Some(&(cur, i)) = frames.last() {
                // Not every step: a step is a few instructions.
                steps = steps.wrapping_add(1);
                if full(cycles.len()) || steps.is_multiple_of(1024) && crate::deadline::passed() {
                    return cycles;
                }
                if i == adj[cur].len() {
                    frames.pop();
                    if !frames.is_empty() {
                        path.pop();
                        visited[cur] = false;
                    }
                    continue;
                }
                if let Some(f) = frames.last_mut() {
                    f.1 += 1;
                }
                let nb = adj[cur][i];
                if nb == start {
                    if path.len() as i64 == len {
                        let at = (0..path.len()).min_by_key(|&i| path[i]).unwrap_or(0);
                        cycles.push(Cycle {
                            files: path[at..]
                                .iter()
                                .chain(&path[..at])
                                .map(|&p| names[p].to_string())
                                .collect(),
                        });
                    }
                    continue;
                }
                // The start is the largest file of its cycle, so each rotation is found once.
                // Skip nodes that cannot close the cycle within len.
                if nb > start
                    || visited[nb]
                    || stamp[nb] != pass
                    || (path.len() + dist[nb]) as i64 > len
                {
                    continue;
                }
                visited[nb] = true;
                path.push(nb);
                frames.push((nb, 0));
            }
            visited[start] = false;
        }
    }
    cycles
}

/// Go `scc` (`analyze.go:286`): Tarjan's algorithm with an explicit stack; it returns a component
/// id per node. Go's version is already iterative, so this is a direct port.
fn scc(adj: &[Vec<usize>]) -> Vec<i64> {
    let n = adj.len();
    let mut comp = vec![-1i64; n];
    let mut low = vec![0usize; n];
    let mut num = vec![0usize; n];
    let mut st: Vec<usize> = Vec::new();
    let (mut cnt, mut nc) = (0usize, 0i64);
    for r in 0..n {
        if num[r] != 0 {
            continue;
        }
        cnt += 1;
        num[r] = cnt;
        low[r] = cnt;
        st.push(r);
        let mut call: Vec<(usize, usize)> = vec![(r, 0)];
        while let Some(&(v, i)) = call.last() {
            if i < adj[v].len() {
                let w = adj[v][i];
                if let Some(f) = call.last_mut() {
                    f.1 += 1;
                }
                if num[w] == 0 {
                    cnt += 1;
                    num[w] = cnt;
                    low[w] = cnt;
                    st.push(w);
                    call.push((w, 0));
                } else if comp[w] == -1 && num[w] < low[v] {
                    low[v] = num[w];
                }
                continue;
            }
            call.pop();
            match call.last() {
                Some(&(p, _)) if low[v] < low[p] => low[p] = low[v],
                _ => {}
            }
            if low[v] == num[v] {
                while let Some(w) = st.pop() {
                    comp[w] = nc;
                    if w == v {
                        break;
                    }
                }
                nc += 1;
            }
        }
    }
    comp
}

/// The nodes a `method` edge points at, and those a type `contains` under its own name
/// (`Type.name()`, a Go interface method).
pub(crate) fn method_ids(g: &Graph) -> HashSet<&str> {
    let owned = |e: &Edge| {
        let (owner, member) = (node_of(g, &e.source), node_of(g, &e.target));
        let rest = member.label.strip_prefix(owner.label.as_str());
        rest.is_some_and(|r| r.starts_with('.'))
    };
    g.edges()
        .iter()
        .filter(|e| {
            e.relation == Relation::METHOD
                // `schema.f()` is no method of its schema (D-972).
                || e.relation == Relation::CONTAINS && !is_schema_id(&e.source) && owned(e)
        })
        .map(|e| e.target.as_str())
        .collect()
}

/// Go `isFileNode` (`analyze.go:341`), with the [`method_ids`]: a method is labelled
/// `Type.name()`, and upstream leaves methods out. A bare `name()` (Pascal, Elixir) stays.
pub(super) fn is_file_node(g: &Graph, id: &str, methods: &HashSet<&str>) -> bool {
    is_file_node_by(g, id, methods, &|id| g.degree(id))
}

fn is_file_node_by(
    g: &Graph,
    id: &str,
    methods: &HashSet<&str>,
    degree: &dyn Fn(&str) -> usize,
) -> bool {
    let n = node_of(g, id);
    if n.label.is_empty() {
        return false;
    }
    // A schema holds its objects as a file does (D-972).
    if is_schema_id(id) {
        return true;
    }
    if !n.source_file.is_empty() && crate::graph::is_file_node_label(&n.label, &n.source_file) {
        return true;
    }
    let method = |name: &str| name.starts_with('.') || methods.contains(id) && name.contains('.');
    if n.label.strip_suffix("()").is_some_and(method) {
        return true;
    }
    // The edge of its schema makes no function a real entity.
    let in_schema = || {
        let ids = g.node_ids();
        (g.neighbor_indexes(id).iter()).any(|&w| is_schema_id(&ids[w as usize]))
    };
    if n.label.ends_with("()") && (degree(id) <= 1 || degree(id) == 2 && in_schema()) {
        return true;
    }
    false
}

/// The test of upstream `report.py` `_real_node` (#3148): not a docstring, a concept, a file
/// hub or a method stub. A node without a source file is a concept there.
pub(crate) fn is_real_node(g: &Graph, id: &str, methods: &HashSet<&str>) -> bool {
    let n = node_of(g, id);
    n.file_type != "rationale"
        && !n.source_file.is_empty()
        && !is_concept_node(g, id)
        && !is_file_node(g, id, methods)
}

/// Go `semanticEntityTypes` (`analyze.go:364`): LLM-derived node file_types that, despite having
/// no source file, are meaningful abstractions.
fn is_semantic_entity_type(s: &str) -> bool {
    matches!(s, "semantic_concept" | "rationale")
}

/// Go `entityLoc` (`analyze.go:373`): a "where" key for the surprising-connection cross-file
/// check. For a normal node that is its source file; for a semantic entity (which has none) it is
/// the node id, so a note-to-concept edge is treated as cross-location.
fn entity_loc<'g>(g: &'g Graph, id: &str) -> Cow<'g, str> {
    let n = node_of(g, id);
    if !n.source_file.is_empty() {
        return Cow::Borrowed(&n.source_file);
    }
    if is_semantic_entity_type(&n.file_type) {
        return Cow::Owned(format!("concept:{id}"));
    }
    Cow::Borrowed("")
}

/// Go `isConceptNode` (`analyze.go:384`).
pub(super) fn is_concept_node(g: &Graph, id: &str) -> bool {
    let n = node_of(g, id);
    if is_semantic_entity_type(&n.file_type) {
        return false;
    }
    let src = n.source_file.as_str();
    if src.is_empty() {
        return true;
    }
    let base = src.rfind('/').map_or(src, |i| &src[i + 1..]);
    !base.contains('.')
}
