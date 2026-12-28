//! Port of `build.go`: deterministic edge order, id-normalisation of edge endpoints, dangling
//! and cross-language phantom edges dropped, provenance kept on an id collision.

use std::collections::{HashMap, HashSet};

use crate::idutil::normalize_id;
use crate::langfamily;
use crate::model::{Confidence, Edge, Extraction, Graph, NO_NODE, Node, Relation, Text};

/// Go `graph.Build`.
pub fn build(ext: Extraction) -> Graph {
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    build_parts(vec![ext.nodes], vec![ext.edges], workers)
}

/// Go `graph.BuildParts`: [`build`] for an extraction left in parts (`extract::resolve_parts`);
/// `workers` is Go's GOMAXPROCS (plan R5).
pub fn build_parts(nodes: Vec<Vec<Node>>, parts: Vec<Vec<Edge>>, workers: usize) -> Graph {
    let n_nodes = nodes.iter().map(Vec::len).sum();
    let edges: Vec<Edge> = parts.into_iter().flatten().collect();
    // The order only reads the edges, so it is sorted while the nodes go in.
    let (order, (mut g, src, tgt)) = std::thread::scope(|s| {
        let order = s.spawn(|| edge_order(&edges, workers));
        let placed = place(nodes, n_nodes, &edges);
        let order = order.join();
        (
            order.unwrap_or_else(|e| std::panic::resume_unwind(e)),
            placed,
        )
    });
    g.add_edges_at(edges, &order, &src, &tgt);
    disambiguate_file_labels(&mut g);
    g
}

/// The graph of `nodes`, and each edge's endpoint positions in it; `NO_NODE` as the source marks
/// an edge to leave out.
fn place(nodes: Vec<Vec<Node>>, n_nodes: usize, edges: &[Edge]) -> (Graph, Vec<u32>, Vec<u32>) {
    let mut g = Graph::new();
    g.reserve(n_nodes);
    for n in nodes.into_iter().flatten() {
        add_node_keeping_provenance(&mut g, n);
    }

    // A normalised form of every node id maps back to the real id, so an edge endpoint that
    // differs only in punctuation or case still connects. A later id wins, as Go's map does.
    let norm_to_at: HashMap<String, u32> = (0..)
        .zip(g.node_ids())
        .map(|(i, id)| (normalize_id(id), i))
        .collect();
    let at = |id: &str| {
        g.index(id)
            .or_else(|| norm_to_at.get(&normalize_id(id)).copied())
    };

    let (mut src, mut tgt) = (vec![NO_NODE; edges.len()], vec![0u32; edges.len()]);
    for (i, e) in edges.iter().enumerate() {
        let (Some(s_at), Some(t_at)) = (at(&e.source), at(&e.target)) else {
            continue; // a dangling edge to an external or stdlib node: expected
        };
        let (s, t) = (g.node_at(s_at), g.node_at(t_at));
        let component =
            || langfamily::component(&s.source_file) || langfamily::component(&t.source_file);
        let cross = || langfamily::cross(&s.source_file, &t.source_file) && !component();
        // Upstream `build.py`: an INFERRED call also goes when one family is unknown.
        let call_cross = || {
            has_ext(&s.source_file)
                && has_ext(&t.source_file)
                && langfamily::of(&s.source_file) != langfamily::of(&t.source_file)
                && !component()
        };
        // A guess of another .NET language at a VB name is one too; a VB caller's INFERRED calls
        // are the VB resolver's own, which binds one C# target (upstream `_vbnet_resolved`).
        let into_vb = || {
            let vb = |f: &str| langfamily::lang_ext(f).eq_ignore_ascii_case(".vb");
            vb(&t.source_file) && !vb(&s.source_file) && has_ext(&s.source_file)
        };
        // D-481: a `.toc` `require` of a Lua file is no phantom.
        let toc_lua = || {
            gostd::filepath::ext(&s.source_file) == ".toc"
                && langfamily::of(&t.source_file) == "lua"
        };
        // D-484: a Robot call names a bare id, so only a Robot keyword can be its target, and no
        // other language calls one. A Robot `Library` import does name a Python file.
        let robot = |file: &str| langfamily::of(file) == "robot";
        let phantom = match e.relation {
            Relation::CALLS => {
                robot(&s.source_file) != robot(&t.source_file)
                    || (e.confidence == Confidence::INFERRED && (call_cross() || into_vb()))
            }
            // The same guard for EXTRACTED imports and references: an unresolved `import time`
            // must not bind by bare stem onto a `time.ts` across a language boundary (#1749).
            // A non-code endpoint has no family, so config/manifest/md -> code edges stay.
            // A `.liquid` file legitimately places assets of other languages: its extractor emits
            // only file-verified edges (D-483).
            Relation::IMPORTS => {
                cross()
                    && !toc_lua()
                    && langfamily::of(&s.source_file) != "liquid"
                    && !robot(&s.source_file)
            }
            Relation::IMPORTS_FROM | Relation::REFERENCES => {
                cross() && langfamily::of(&s.source_file) != "liquid" && !robot(&s.source_file)
            }
            _ => false,
        };
        if phantom {
            continue;
        }
        (src[i], tgt[i]) = (s_at, t_at);
    }
    (g, src, tgt)
}

/// Whether `file` has an extension, as Python `Path.suffix` reads it (`.env` has none).
fn has_ext(file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file);
    let ext = gostd::filepath::ext(name);
    !ext.is_empty() && ext.len() < name.len()
}

/// Upstream `build._is_file_node_label` (0.9.126 `build.py:1030-1041`): the label is the bare
/// basename of `source_file`, or a slash-delimited suffix of it.
pub(crate) fn is_file_node_label(label: &str, source_file: &str) -> bool {
    if label.is_empty() || source_file.is_empty() {
        return false;
    }
    // `/` and `\\` of the path both match a `/` of the label.
    let (sf, l) = (source_file.as_bytes(), label.as_bytes());
    let Some(at) = sf.len().checked_sub(l.len()) else {
        return false;
    };
    let same = |(&s, &l): (&u8, &u8)| (if s == b'\\' { b'/' } else { s }) == l;
    (at == 0 || matches!(sf[at - 1], b'/' | b'\\')) && sf[at..].iter().zip(l).all(same)
}

/// Upstream `_file_label_reassignments` / `_disambiguate_file_node_labels` (0.9.126
/// `build.py:1092-1141`, run last in `build_from_json` `:2602`, #2032): file nodes whose
/// basename is shared by two or more distinct source files take the shortest trailing path
/// suffix no other file of that basename group shares. Labels only; ids never change.
fn disambiguate_file_labels(g: &mut Graph) {
    let mut groups: HashMap<String, Vec<(Text, String)>> = HashMap::new();
    for id in g.node_ids() {
        let Some(n) = g.node(id) else { continue };
        if is_file_node_label(&n.label, &n.source_file) {
            let sf = n.source_file.replace('\\', "/");
            let base = sf.rsplit('/').next().unwrap_or_default().to_string();
            groups.entry(base).or_default().push((*id, sf));
        }
    }
    for members in groups.into_values() {
        let distinct: HashSet<&str> = members.iter().map(|(_, sf)| sf.as_str()).collect();
        if distinct.len() < 2 {
            continue;
        }
        let parts = |sf: &str| -> Vec<String> {
            sf.split('/')
                .filter(|p| !p.is_empty())
                .map(String::from)
                .collect()
        };
        let mut counts: HashMap<Vec<String>, usize> = HashMap::new();
        for sf in &distinct {
            let p = parts(sf);
            for k in 1..=p.len() {
                *counts.entry(p[p.len() - k..].to_vec()).or_default() += 1;
            }
        }
        for (id, sf) in &members {
            let p = parts(sf);
            let label = (1..=p.len())
                .map(|k| &p[p.len() - k..])
                .find(|s| counts[*s] == 1)
                .map_or_else(|| p.join("/"), |s| s.join("/"));
            if let Some(n) = g.node_mut(id) {
                n.label = label.into();
            }
        }
    }
}

/// Go `edgeOrder`: the indexes of `edges` in the order a stable sort by (source, target,
/// relation text) leaves them. The index is the last key, so the order is total and one sort
/// gives what Go's per-CPU sorts and pairwise merges give.
// ponytail: one thread; Go sorts runs per CPU and merges them (P4, if profiling asks for it).
pub(super) fn edge_order(edges: &[Edge], workers: usize) -> Vec<i32> {
    let _ = workers;
    let mut order: Vec<i32> = (0..edges.len() as i32).collect();
    order.sort_by(|&i, &j| {
        let (a, b) = (&edges[i as usize], &edges[j as usize]);
        a.source
            .cmp(&b.source)
            .then_with(|| a.target.cmp(&b.target))
            .then_with(|| a.relation.as_str().cmp(b.relation.as_str()))
            .then(i.cmp(&j))
    });
    order
}

/// Go `addNodeKeepingProvenance`: on an id collision keep the record that has provenance (an
/// external import node with no source file must not erase the real file:line node); when both
/// name the same source file, the incoming one takes any attribute it left empty.
fn add_node_keeping_provenance(g: &mut Graph, mut n: Node) {
    let Some(prev) = g.node(&n.id) else {
        g.add_node(n);
        return;
    };
    if n.source_file.is_empty() && !prev.source_file.is_empty() {
        return;
    }
    if n.source_file == prev.source_file {
        for (field, old) in [
            (&mut n.label, &prev.label),
            (&mut n.file_type, &prev.file_type),
            (&mut n.source_location, &prev.source_location),
            (&mut n.computed_name, &prev.computed_name),
        ] {
            if field.is_empty() {
                field.clone_from(old);
            }
        }
    }
    g.add_node(n);
}
