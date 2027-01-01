//! Upstream 0.9.139 `exporters/html_large.py`: the self-contained Canvas `graph.html` of a graph
//! over [`super::MAX_NODES_FOR_VIZ`] nodes. No force simulation, no library, no request.
//!
//! No string of the graph reaches the page as markup: labels travel in the base64 payload, the
//! other strings as JSON that escapes `<`, and the script shows them with `textContent`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use gostd::json::{Value, marshal};

use super::cypher::{Row, py_str, text};
use super::export::Error;
use super::html::{color, escape, title};
use super::view::View;
use crate::fsutil::write_file_atomic;
use crate::reflect::Lesson;
use crate::security::sanitize_label;

/// The page, its `@@name@@` slots at the odd positions of a split on `@@`. The first slot is the
/// node limit it was made with, which a refresh keeps.
pub(crate) const HTML_LARGE_PAGE: &str = include_str!("graph_large.html");

/// World units between nodes; the camera fits them to the window.
const SPACING: f64 = 10.0;
const PAD: f64 = 2.0 * SPACING;
const GOLDEN_ANGLE: f64 = 2.399963229728653;

/// Upstream's cut: more hyperedges than this, or more members in all, and none is drawn.
const MAX_HYPEREDGES: usize = 200;
const MAX_HYPEREDGE_MEMBERS: usize = 5000;

fn s(v: impl Into<String>) -> Value {
    Value::String(v.into())
}

fn n(v: usize) -> Value {
    Value::Number(v as f64)
}

fn object<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Object(fields.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

/// `1234567` as `1,234,567`.
fn grouped(v: usize) -> String {
    let d = v.to_string();
    let mut out = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The strings of one column, each stored once; id 0 is "".
struct Table {
    values: Vec<Value>,
    ids: HashMap<String, u32>,
}

impl Table {
    fn new() -> Table {
        Table {
            values: vec![s("")],
            ids: HashMap::from([(String::new(), 0)]),
        }
    }

    fn id(&mut self, v: String) -> u32 {
        *self.ids.entry(v).or_insert_with_key(|v| {
            self.values.push(s(v.as_str()));
            (self.values.len() - 1) as u32
        })
    }

    /// For a `Uint16Array`: the strings past 65535 read as "".
    fn short_id(&mut self, v: String) -> u16 {
        u16::try_from(self.id(v)).unwrap_or(0)
    }
}

/// Upstream `_large_layout`: the communities, largest first, shelf-packed as squares, the members
/// of each on a golden-angle spiral. `groups` holds the members by community, in that order.
fn layout(groups: &[&Vec<usize>], nodes: usize) -> Vec<(f32, f32)> {
    let sides: Vec<f64> = groups
        .iter()
        .map(|m| 2.0 * SPACING * (m.len() as f64).sqrt() + PAD)
        .collect();
    let area: f64 = sides.iter().map(|s| s * s).sum();
    let row = (40.0 * SPACING).max(area.sqrt() * 1.15);
    let (mut x, mut y, mut height) = (0.0f64, 0.0f64, 0.0f64);
    let mut at = vec![(0.0, 0.0); nodes];
    for (members, side) in groups.iter().zip(sides) {
        if x > 0.0 && x + side > row {
            (x, y, height) = (0.0, y + height + PAD, 0.0);
        }
        let (cx, cy) = (x + side / 2.0, y + side / 2.0);
        for (i, &node) in members.iter().enumerate() {
            let (radius, angle) = if members.len() == 1 {
                (0.0, 0.0)
            } else {
                (
                    SPACING * 0.72 * (i as f64 + 0.5).sqrt(),
                    i as f64 * GOLDEN_ANGLE,
                )
            };
            at[node] = (
                (cx + radius * angle.cos()) as f32,
                (cy + radius * angle.sin()) as f32,
            );
        }
        x += side + PAD;
        height = height.max(side);
    }
    at
}

fn learning_code(e: Option<&Lesson>) -> u8 {
    let Some(e) = e else { return 0 };
    let code = match e.status.to_ascii_lowercase().as_str() {
        "preferred" => 1,
        "contested" => 2,
        "" => 0,
        _ => 3,
    };
    code | if e.stale { 4 } else { 0 }
}

/// The sections of upstream's `GFY1` payload, little-endian, each at its alignment.
struct Payload {
    bytes: Vec<u8>,
    sections: BTreeMap<String, Value>,
}

impl Payload {
    fn add<const N: usize>(
        &mut self,
        name: &str,
        align: usize,
        values: impl IntoIterator<Item = [u8; N]>,
    ) {
        while !self.bytes.len().is_multiple_of(align) {
            self.bytes.push(0);
        }
        self.sections.insert(name.into(), n(self.bytes.len()));
        for v in values {
            self.bytes.extend_from_slice(&v);
        }
    }
}

fn hyperedges(v: &View, index: &HashMap<&str, usize>) -> (Vec<Value>, bool) {
    let (mut out, mut total) = (Vec::new(), 0);
    for h in &v.hyperedges {
        let Value::Object(h) = h else { continue };
        let Some(Value::Array(ids)) = h.get("nodes") else {
            continue;
        };
        let mut seen = BTreeSet::new();
        let members: Vec<Value> = ids
            .iter()
            .filter_map(|id| index.get(py_str(id).as_str()))
            .filter(|&&i| seen.insert(i))
            .map(|&i| n(i))
            .collect();
        if members.len() < 2 {
            continue;
        }
        total += members.len();
        if out.len() == MAX_HYPEREDGES || total > MAX_HYPEREDGE_MEMBERS {
            return (Vec::new(), true);
        }
        let label = text(h, "label")
            .filter(|l| !l.is_empty())
            .or_else(|| text(h, "relation"))
            .unwrap_or_default();
        out.push(object([
            ("label", s(sanitize_label(&label).replace('_', " "))),
            ("nodes", Value::Array(members)),
        ]));
    }
    (out, false)
}

fn json(v: &Value) -> Result<String, Error> {
    let b = marshal(v).map_err(Error::Json)?;
    String::from_utf8(b).map_err(|e| Error::Other(e.to_string()))
}

/// The Canvas page of the graph of the communities of `v`: one node each, its legend row
/// counting the members (upstream `member_counts`).
pub(super) fn render_communities(
    v: &View,
    legend: &BTreeMap<i64, (String, usize)>,
    links: &BTreeMap<(i64, i64), usize>,
    hyperedges: Vec<Value>,
    out: &Path,
    limit: usize,
    hulls: Option<bool>,
) -> Result<(), Error> {
    let nodes = legend
        .iter()
        .map(|(c, (name, _))| {
            Row::from([
                ("id".into(), s(c.to_string())),
                ("label".into(), s(name.as_str())),
                ("community".into(), n(*c as usize)),
                ("community_name".into(), s(name.as_str())),
            ])
        })
        .collect();
    let edges = links
        .iter()
        .map(|(&(a, b), &w)| {
            Row::from([
                ("source".into(), s(a.to_string())),
                ("target".into(), s(b.to_string())),
                ("relation".into(), s(format!("{w} cross-community edges"))),
                ("confidence".into(), s("AGGREGATED")),
            ])
        })
        .collect();
    let top = Row::from([("hyperedges".into(), Value::Array(hyperedges))]);
    // A path that never exists: the names are those of the rows.
    let mut meta = View::from_rows(top, nodes, edges, Path::new(""))?;
    let community: Vec<i64> = legend.keys().copied().collect();
    // A name of the labels file wins for its community, as in the legend of `v`.
    meta.labels = v.labels.clone();
    let counts: BTreeMap<i64, usize> = legend.iter().map(|(&c, &(_, n))| (c, n)).collect();
    render(
        &meta,
        &community,
        &BTreeMap::new(),
        Some(&counts),
        out,
        limit,
        hulls,
    )
}

/// Writes the Canvas page of `v`, whose node `i` is in `community[i]`, made with `limit`.
/// `counts` replaces the member counts of the legend; `hulls` off leaves the hyperedges out.
pub(super) fn render(
    v: &View,
    community: &[i64],
    lessons: &BTreeMap<String, Lesson>,
    counts: Option<&BTreeMap<i64, usize>>,
    out: &Path,
    limit: usize,
    hulls: Option<bool>,
) -> Result<(), Error> {
    let total = v.nodes.len();
    let mut members: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for (i, &c) in community.iter().enumerate() {
        members.entry(c).or_default().push(i);
    }
    // Upstream orders equal sizes, and numbers the legend, by the id as text.
    let mut ids: Vec<i64> = members.keys().chain(v.labels.keys()).copied().collect();
    ids.sort_by_cached_key(i64::to_string);
    ids.dedup();
    let dense: HashMap<i64, u32> = ids.iter().zip(0..).map(|(&c, i)| (c, i)).collect();
    let mut groups: Vec<(&i64, &Vec<usize>)> = members.iter().collect();
    groups.sort_by_cached_key(|(c, m)| (std::cmp::Reverse(m.len()), c.to_string()));
    let positions = layout(&groups.iter().map(|g| g.1).collect::<Vec<_>>(), total);

    let attr = |i: usize, k: &str| sanitize_label(&text(&v.nodes[i], k).unwrap_or_default());
    let (mut sources, mut types, mut relations) = (Table::new(), Table::new(), Table::new());
    let (mut source_ids, mut type_ids, mut learning) = (Vec::new(), Vec::new(), Vec::new());
    let (mut offsets, mut blob) = (vec![0u32], Vec::new());
    for i in 0..total {
        let label = v.label(i);
        let label = if label.is_empty() { &v.ids[i] } else { &label };
        blob.extend_from_slice(label.as_bytes());
        offsets.push(blob.len() as u32);
        source_ids.push(sources.id(attr(i, "source_file")));
        type_ids.push(types.short_id(attr(i, "file_type")));
        learning.push(learning_code(lessons.get(&v.ids[i])));
    }

    let index: HashMap<&str, usize> = v.ids.iter().map(String::as_str).zip(0..).collect();
    let (mut from, mut to, mut relation, mut confidence) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for e in &v.edges {
        // `_src`/`_tgt` keep the direction an undirected graph loses.
        let end = |k: &str, or: &str| {
            let at = |k| text(e, k).and_then(|id| index.get(id.as_str()).copied());
            at(k).or_else(|| at(or))
        };
        let (Some(a), Some(b)) = (end("_src", "source"), end("_tgt", "target")) else {
            continue;
        };
        from.push(a as u32);
        to.push(b as u32);
        relation.push(relations.short_id(sanitize_label(&text(e, "relation").unwrap_or_default())));
        let c = text(e, "confidence").unwrap_or_else(|| "EXTRACTED".to_string());
        confidence.push(match c.to_ascii_uppercase().as_str() {
            "EXTRACTED" => 0u8,
            "INFERRED" => 1,
            _ => 2,
        });
    }

    let mut legend: Vec<(usize, u32, i64)> = ids
        .iter()
        .map(|c| {
            let count = counts.and_then(|m| m.get(c).copied());
            let count = count.unwrap_or_else(|| members.get(c).map_or(0, Vec::len));
            (count, dense[c], *c)
        })
        .collect();
    legend.sort_by_key(|&(count, at, _)| (std::cmp::Reverse(count), at));
    let communities = legend.len();
    let legend = legend
        .into_iter()
        .map(|(count, at, c)| {
            object([
                ("cid", n(at as usize)),
                ("communityId", s(c.to_string())),
                ("color", s(color(i64::from(at)))),
                ("label", s(v.community_name(c))),
                ("count", n(count)),
            ])
        })
        .collect();

    let edges = from.len();
    let mut p = Payload {
        bytes: b"GFY1".to_vec(),
        sections: BTreeMap::new(),
    };
    p.bytes.extend_from_slice(&(total as u32).to_le_bytes());
    p.bytes.extend_from_slice(&(edges as u32).to_le_bytes());
    p.add(
        "positions",
        4,
        positions
            .iter()
            .flat_map(|&(x, y)| [x.to_le_bytes(), y.to_le_bytes()]),
    );
    p.add(
        "community",
        4,
        community.iter().map(|c| dense[c].to_le_bytes()),
    );
    p.add(
        "degree",
        4,
        (0..total).map(|i| (v.degree(i) as u32).to_le_bytes()),
    );
    p.add("source", 4, source_ids.iter().map(|i| i.to_le_bytes()));
    p.add("file_type", 2, type_ids.iter().map(|i| i.to_le_bytes()));
    p.add("learning", 1, learning.iter().map(|&c| [c]));
    p.add("label_offsets", 4, offsets.iter().map(|o| o.to_le_bytes()));
    p.add("label_blob", 1, blob.iter().map(|&b| [b]));
    p.add("edge_src", 4, from.iter().map(|i| i.to_le_bytes()));
    p.add("edge_tgt", 4, to.iter().map(|i| i.to_le_bytes()));
    p.add("edge_relation", 2, relation.iter().map(|i| i.to_le_bytes()));
    p.add("edge_confidence", 1, confidence.iter().map(|&c| [c]));

    // The page has no control for them: off is not drawn.
    let (hyper, omitted) = match hulls {
        Some(false) => (Vec::new(), false),
        _ => hyperedges(v, &index),
    };
    // `marshal` writes every `<` as `\u003c`: no value can close the element.
    let meta = json(&object([
        ("version", n(1)),
        ("renderer", s("canvas-large")),
        ("node_count", n(total)),
        ("edge_count", n(edges)),
        ("community_count", n(communities)),
        ("sections", Value::Object(p.sections)),
        ("label_blob_len", n(blob.len())),
        ("sources", Value::Array(sources.values)),
        ("file_types", Value::Array(types.values)),
        ("relations", Value::Array(relations.values)),
        ("legend", Value::Array(legend)),
        ("hyperedges", Value::Array(hyper)),
        ("hyperedges_omitted", Value::Bool(omitted)),
    ]))?;
    let stats = format!(
        "{} nodes &middot; {} edges &middot; {} communities<br><span id=\"render-note\">Canvas renderer &middot; binary payload{}</span>",
        grouped(total),
        grouped(edges),
        grouped(communities),
        if omitted {
            " &middot; hyperedges omitted"
        } else {
            ""
        }
    );
    let slots = [
        ("limit", limit.to_string()),
        ("title", escape(&sanitize_label(&title(out)))),
        ("nodes", grouped(total)),
        ("edges", grouped(edges)),
        ("stats", stats),
        ("meta", meta),
        ("payload", bedrock::base64(&p.bytes)),
    ];
    let mut page = String::new();
    for (i, part) in HTML_LARGE_PAGE.split("@@").enumerate() {
        if i % 2 == 0 {
            page.push_str(part);
        } else if let Some((_, v)) = slots.iter().find(|(k, _)| *k == part) {
            page.push_str(v);
        }
    }
    // A linked graph.html is replaced, not written through.
    write_file_atomic(out, page.as_bytes(), 0o644).map_err(|e| Error::Other(e.to_string()))
}
