//! Upstream 0.9.126 `to_html` (`exporters/html.py`): `graph.html`, a vis-network page.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use gostd::json::{Value, marshal};

use super::cypher::{py_str, text};
use super::export::Error;
use super::formats::read_object;
use super::obsidian::COLORS;
use super::view::View;
use crate::cluster::{label_communities_by_hub, node_community};
use crate::detect::graphify_out_name;
use crate::fsutil::write_file_atomic;
use crate::model::{Graph, Text};
use crate::reflect::{Lesson, load_overlay, py_float};
use crate::security::{check_graph_file_size, sanitize_label};

/// The upstream page, its `@@name@@` slots at the odd positions of a split on `@@`.
pub(crate) const HTML_PAGE: &str = include_str!("graph.html");

/// The most nodes the vis-network page draws (upstream `MAX_NODES_FOR_VIZ`); above it, a
/// higher limit selects the Canvas page.
pub const MAX_NODES_FOR_VIZ: usize = 5000;

/// From this many hyperedges on, the page starts with their hulls hidden (upstream
/// `_HULL_AUTO_HIDE_THRESHOLD`).
const HULL_AUTO_HIDE: usize = 500;

/// What [`html_from_json`] did.
#[derive(Debug, PartialEq)]
pub enum Html {
    /// One page node per graph node.
    Full,
    /// Over the limit: one page node per community.
    Aggregated { nodes: usize, edges: usize },
    /// Over the limit with fewer than two communities: nothing written.
    Skipped,
}

struct Node {
    id: String,
    label: String,
    community: i64,
    community_name: String,
    source_file: String,
    file_type: String,
    degree: usize,
    members: Option<usize>,
    lesson: Option<Lesson>,
}

struct Edge {
    from: String,
    to: String,
    title: String,
    confidence: String,
}

fn s(v: impl Into<String>) -> Value {
    Value::String(v.into())
}

fn n(v: usize) -> Value {
    Value::Number(v as f64)
}

fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Object(fields.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

pub(super) fn color(community: i64) -> String {
    format!("#{:06X}", COLORS[community.rem_euclid(10) as usize])
}

/// JSON for a `<script>` element: `marshal` writes every `<` as `\u003c`, so no value can
/// close the element or open a comment.
fn script_json(v: Vec<Value>) -> Result<String, Error> {
    let b = marshal(&Value::Array(v)).map_err(Error::Json)?;
    String::from_utf8(b).map_err(|e| Error::Other(e.to_string()))
}

pub(super) fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

/// The path from the output folder on, so the page does not hold the host's directories.
pub(super) fn title(out: &Path) -> String {
    let parts: Vec<_> = out.iter().map(|p| p.to_string_lossy()).collect();
    let name = graphify_out_name();
    let from = parts
        .iter()
        .rposition(|p| *p == name || p.starts_with("graphify-out"))
        .unwrap_or(parts.len().saturating_sub(1));
    parts[from..].join("/")
}

/// Upstream's marks of a node with an entry in `.graphify_learning.json`: a ring by its status,
/// and the lesson under the label in the tooltip.
fn mark(node: &mut BTreeMap<String, Value>, label: &str, e: &Lesson) {
    let mut set = |k: &str, v| node.insert(k.into(), v);
    set("learning_status", s(e.status.as_str()));
    set("learning_stale", Value::Bool(e.stale));
    let uses = e.uses;
    let (ring, mut lesson) = match e.status.as_str() {
        "preferred" => (
            Some("#22c55e"),
            format!(
                "Lesson: preferred source ({uses} useful, score={})",
                py_float(e.score)
            ),
        ),
        "contested" => (
            Some("#f59e0b"),
            format!("Lesson: contested (useful {uses} / dead-end {})", e.neg),
        ),
        status => (None, format!("Lesson: {status} ({uses} useful)")),
    };
    if e.stale {
        lesson.push_str(" [code changed — re-verify]");
    }
    set("title", s(format!("{label}\n{}", sanitize_label(&lesson))));
    let Some(ring) = ring else { return };
    let (ring, dashes) = if e.stale {
        ("#9ca3af", Value::Array(vec![n(4), n(4)]))
    } else {
        (ring, Value::Bool(false))
    };
    set("borderWidth", n(3));
    set("shapeProperties", object([("borderDashes", dashes)]));
    if let Some(Value::Object(color)) = node.get_mut("color") {
        color.insert("border".into(), s(ring));
        if let Some(Value::Object(highlight)) = color.get_mut("highlight") {
            highlight.insert("border".into(), s(ring));
        }
    }
}

fn render(
    out: &Path,
    nodes: &[Node],
    edges: &[Edge],
    legend: &BTreeMap<i64, (String, usize)>,
    hyperedges: Vec<Value>,
    hulls: Option<bool>,
) -> Result<(), Error> {
    let show_hulls = hulls.unwrap_or(hyperedges.len() < HULL_AUTO_HIDE);
    let hulls_control = if hyperedges.is_empty() {
        String::new()
    } else {
        format!(
            "\n      <label><input type=\"checkbox\" id=\"hulls-cb\"{} onchange=\"toggleHulls(this.checked)\">Hulls</label>",
            if show_hulls { " checked" } else { "" }
        )
    };
    let max_degree = nodes.iter().map(|x| x.degree).max().unwrap_or(0).max(1);
    let max_members = nodes
        .iter()
        .filter_map(|x| x.members)
        .max()
        .unwrap_or(0)
        .max(1);
    let js_nodes = nodes.iter().map(|x| {
        let c = color(x.community);
        let (size, font) = match x.members {
            Some(m) => (m as f64 / max_members as f64, 12),
            // Only high-degree nodes show their label; the others on hover.
            None => (
                x.degree as f64 / max_degree as f64,
                if x.degree as f64 >= max_degree as f64 * 0.15 {
                    12
                } else {
                    0
                },
            ),
        };
        let mut v = object([
            ("id", s(x.id.as_str())),
            ("label", s(x.label.as_str())),
            (
                "color",
                object([
                    ("background", s(c.as_str())),
                    ("border", s(c.as_str())),
                    (
                        "highlight",
                        object([("background", s("#ffffff")), ("border", s(c.as_str()))]),
                    ),
                ]),
            ),
            (
                "size",
                Value::Number(((10.0 + 30.0 * size) * 10.0).round_ties_even() / 10.0),
            ),
            ("font", object([("size", n(font)), ("color", s("#ffffff"))])),
            // A string: vis-network sets it as `innerText`, never as HTML.
            ("title", s(x.label.as_str())),
            ("community", Value::Number(x.community as f64)),
            ("community_name", s(x.community_name.as_str())),
            ("source_file", s(x.source_file.as_str())),
            ("file_type", s(x.file_type.as_str())),
            ("degree", n(x.degree)),
        ]);
        if let Value::Object(o) = &mut v {
            if let Some(m) = x.members {
                o.insert("member_count".into(), n(m));
            }
            if let Some(e) = &x.lesson {
                mark(o, &x.label, e);
            }
        }
        v
    });
    let js_edges = edges.iter().map(|e| {
        let sure = e.confidence == "EXTRACTED";
        object([
            ("from", s(e.from.as_str())),
            ("to", s(e.to.as_str())),
            ("title", s(e.title.as_str())),
            ("dashes", Value::Bool(!sure)),
            ("width", n(if sure { 2 } else { 1 })),
            (
                "color",
                object([("opacity", Value::Number(if sure { 0.7 } else { 0.35 }))]),
            ),
            ("confidence", s(e.confidence.as_str())),
        ])
    });
    // The page puts a legend label in `innerHTML`: it alone is HTML-escaped.
    let js_legend = legend.iter().map(|(&c, (name, count))| {
        object([
            ("cid", Value::Number(c as f64)),
            ("color", s(color(c))),
            ("label", s(escape(name))),
            ("count", n(*count)),
        ])
    });
    let slots = [
        ("title", escape(&sanitize_label(&title(out)))),
        (
            "stats",
            format!(
                "{} nodes &middot; {} edges &middot; {} communities",
                nodes.len(),
                edges.len(),
                legend.len()
            ),
        ),
        ("nodes", script_json(js_nodes.collect())?),
        ("edges", script_json(js_edges.collect())?),
        ("legend", script_json(js_legend.collect())?),
        ("hyperedges", script_json(hyperedges)?),
        ("show_hulls", show_hulls.to_string()),
        ("hulls_control", hulls_control),
    ];
    // One pass over the template: a label holding `@@edges@@` stays a label.
    let mut page = String::new();
    for (i, part) in HTML_PAGE.split("@@").enumerate() {
        if i % 2 == 0 {
            page.push_str(part);
        } else if let Some((_, v)) = slots.iter().find(|(k, _)| *k == part) {
            page.push_str(v);
        }
    }
    // A linked graph.html is replaced, not written through.
    write_file_atomic(out, page.as_bytes(), 0o644).map_err(|e| Error::Other(e.to_string()))
}

/// The page over `limit` nodes: one page node per community. `member`: the community of each
/// node id that has one; `ends`: those of the two ends of each link. `None`: the Canvas page of
/// the communities, which needs the View `v`.
#[allow(clippy::too_many_arguments)]
fn aggregated(
    v: Option<&View>,
    legend: &BTreeMap<i64, (String, usize)>,
    member: &HashMap<&str, i64>,
    ends: impl Iterator<Item = (Option<i64>, Option<i64>)>,
    hyperedges: &[Value],
    out: &Path,
    limit: usize,
    hulls: Option<bool>,
) -> Option<Result<Html, Error>> {
    let mut links: BTreeMap<(i64, i64), usize> = BTreeMap::new();
    for end in ends {
        if let (Some(a), Some(b)) = end
            && a != b
        {
            *links.entry((a.min(b), a.max(b))).or_default() += 1;
        }
    }
    if legend.len() <= 1 {
        return Some(Ok(Html::Skipped));
    }
    let most = limit.max(MAX_NODES_FOR_VIZ);
    if legend.len() > most {
        return Some(Err(Error::Other(format!(
            "graph has {} communities - too large for HTML viz (limit: {most})",
            legend.len()
        ))));
    }
    // In one pass: a scan of the links for each community is quadratic.
    let mut degrees: BTreeMap<i64, usize> = BTreeMap::new();
    for &(a, b) in links.keys() {
        *degrees.entry(a).or_default() += 1;
        *degrees.entry(b).or_default() += 1;
    }
    let nodes: Vec<Node> = legend
        .iter()
        .map(|(&c, (name, count))| Node {
            id: c.to_string(),
            label: name.clone(),
            community: c,
            community_name: name.clone(),
            source_file: String::new(),
            file_type: String::new(),
            degree: degrees.get(&c).copied().unwrap_or(0),
            members: Some(*count),
            lesson: None,
        })
        .collect();
    let edges: Vec<Edge> = links
        .iter()
        .map(|(&(a, b), &w)| Edge {
            from: a.to_string(),
            to: b.to_string(),
            title: format!("{w} cross-community edges [AGGREGATED]"),
            confidence: "AGGREGATED".to_string(),
        })
        .collect();
    let hyperedges = hyperedges
        .iter()
        .filter_map(|h| {
            let Value::Object(h) = h else { return None };
            let Some(Value::Array(ids)) = h.get("nodes") else {
                return None;
            };
            let mut seen = BTreeSet::new();
            let of: Vec<Value> = ids
                .iter()
                .filter_map(|id| member.get(py_str(id).as_str()))
                .filter(|&&c| seen.insert(c))
                .map(|c| s(c.to_string()))
                .collect();
            if of.len() < 2 {
                return None;
            }
            let label = text(h, "label")
                .unwrap_or_else(|| text(h, "relation").unwrap_or_default().replace('_', " "));
            Some(object([
                ("id", s(text(h, "id").unwrap_or_default())),
                ("label", s(label)),
                ("nodes", Value::Array(of)),
            ]))
        })
        .collect();
    // More communities than the vis page draws, within the limit: their graph is the
    // Canvas page, as upstream.
    let done = if nodes.len() > MAX_NODES_FOR_VIZ {
        super::html_large::render_communities(v?, legend, &links, hyperedges, out, limit, hulls)
    } else {
        render(out, &nodes, &edges, legend, hyperedges, hulls)
    };
    Some(done.map(|()| Html::Aggregated {
        nodes: nodes.len(),
        edges: edges.len(),
    }))
}

/// [`html_from_json`] from the graph that graph.json was just written from, so a build does not
/// read it again. The same bytes. `None`: only graph.json gives this page (one node per graph
/// node, the Canvas page, or a graph.json over the size cap, which is refused there).
#[allow(clippy::too_many_arguments)]
pub fn html_from_graph(
    g: &Graph,
    communities: &BTreeMap<i64, Vec<Text>>,
    json_path: &Path,
    labels: &Path,
    out: &Path,
    limit: usize,
    hulls: Option<bool>,
) -> Option<Result<Html, Error>> {
    if g.num_nodes() <= limit || check_graph_file_size(json_path).is_err() {
        return None;
    }
    let of = node_community(communities);
    let member: HashMap<&str, i64> = g
        .node_ids()
        .iter()
        .filter_map(|id| Some((id.as_str(), *of.get(id.as_str())?)))
        .collect();
    let mut counts: BTreeMap<i64, usize> = BTreeMap::new();
    for &c in member.values() {
        *counts.entry(c).or_default() += 1;
    }
    let names = if labels.exists() {
        match read_object(labels) {
            Ok(m) => m
                .iter()
                .filter_map(|(k, name)| Some((k.parse().ok()?, py_str(name))))
                .collect(),
            Err(e) => return Some(Err(e)),
        }
    } else {
        label_communities_by_hub(g, communities)
    };
    // As `View::community_name`; graph.json leaves out an empty `community_name`.
    let name = |c: i64| match names.get(&c).filter(|n| !n.is_empty() || labels.exists()) {
        Some(n) => sanitize_label(n),
        None => format!("Community {c}"),
    };
    let legend: BTreeMap<i64, (String, usize)> = counts
        .into_iter()
        .map(|(c, count)| (c, (name(c), count)))
        .collect();
    // As `text()` of graph.json: a link end of "" is none.
    let of_end = |id: &str| member.get(id).filter(|_| !id.is_empty()).copied();
    let ends = g
        .edges()
        .iter()
        .map(|e| (of_end(e.source.as_str()), of_end(e.target.as_str())));
    aggregated(
        None,
        &legend,
        &member,
        ends,
        &g.hyperedges,
        out,
        limit,
        hulls,
    )
}

/// `export html`: over `limit` nodes, the page shows communities and the links between them.
/// A graph over [`MAX_NODES_FOR_VIZ`] within a higher `limit` is the Canvas page.
/// `hulls`: whether it starts with the hyperedges drawn; `None` decides by their number.
pub fn html_from_json(
    json_path: &Path,
    labels: &Path,
    out: &Path,
    limit: usize,
    hulls: Option<bool>,
) -> Result<Html, Error> {
    let v = View::load(json_path, labels)?;
    let mut community = vec![0i64; v.nodes.len()];
    for (&c, members) in &v.communities {
        for &i in members {
            community[i] = c;
        }
    }
    let legend: BTreeMap<i64, (String, usize)> = v
        .communities
        .iter()
        .map(|(&c, m)| (c, (v.community_name(c), m.len())))
        .collect();

    if v.nodes.len() > limit {
        let member: HashMap<&str, i64> = v
            .communities
            .iter()
            .flat_map(|(&c, m)| m.iter().map(move |&i| (i, c)))
            .map(|(i, c)| (v.ids[i].as_str(), c))
            .collect();
        let ends = v.edges.iter().map(|e| {
            let end = |k: &str| member.get(text(e, k)?.as_str()).copied();
            (end("source"), end("target"))
        });
        let done = aggregated(
            Some(&v),
            &legend,
            &member,
            ends,
            &v.hyperedges,
            out,
            limit,
            hulls,
        );
        return done.expect("the View draws the Canvas page");
    }

    if v.nodes.len() > MAX_NODES_FOR_VIZ {
        let lessons = load_overlay(json_path, None);
        super::html_large::render(&v, &community, &lessons, None, out, limit, hulls)?;
        return Ok(Html::Full);
    }

    let attr = |i: usize, k: &str| sanitize_label(&text(&v.nodes[i], k).unwrap_or_default());
    let mut lessons = load_overlay(json_path, None);
    let nodes: Vec<Node> = (0..v.nodes.len())
        .map(|i| Node {
            id: v.ids[i].clone(),
            label: v.label(i),
            community: community[i],
            community_name: v.community_name(community[i]),
            source_file: attr(i, "source_file"),
            file_type: attr(i, "file_type"),
            degree: v.degree(i),
            members: None,
            lesson: lessons.remove(&v.ids[i]),
        })
        .collect();
    let edges: Vec<Edge> = v
        .edges
        .iter()
        .map(|e| {
            let get = |k: &str| text(e, k).unwrap_or_default();
            // `_src`/`_tgt` keep the direction an undirected graph loses.
            let end = |k: &str, or: &str| text(e, k).unwrap_or_else(|| get(or));
            let confidence = text(e, "confidence").unwrap_or_else(|| "EXTRACTED".to_string());
            Edge {
                from: end("_src", "source"),
                to: end("_tgt", "target"),
                title: sanitize_label(&format!("{} [{confidence}]", get("relation"))),
                confidence,
            }
        })
        .collect();
    render(out, &nodes, &edges, &legend, v.hyperedges.clone(), hulls)?;
    Ok(Html::Full)
}
