//! Port of `formats.go`: GraphML, DOT and CSV from a graph.json.

use std::fs::File;
use std::io::Write;
use std::path::Path;

use gostd::csv::Writer;
use std::collections::{BTreeMap, BTreeSet};

use gostd::json::{Value, marshal, unmarshal};
use gostd::strconv::format_float;
use gostd::xml::{HEADER, Node, marshal_indent};

use super::cypher::{arc, py_str, read_graph, text};
use super::export::{Error, JsonGraph, path_err, write_file};
use super::lenient::decode_graph;
use crate::fsutil::write_atomic;
use crate::query::edges_list;
use crate::security::{check_graph_file_size, sanitize_label};

// Additional export formats derived from a built graph.json. They read the canonical artifact
// rather than rebuilding, so `graphify export <format>` reflects exactly what was committed.
// GraphML and CSV use the stdlib encoders for correct escaping; DOT is small enough to format
// directly.

/// Go `readGraphJSON` (`formats.go:18`).
pub(super) fn read_graph_json(path: &Path) -> Result<JsonGraph, Error> {
    let mut g = decode_graph::<JsonGraph>(&read_bytes(path)?).map_err(Error::Json)?;
    if g.links.is_none() {
        g.links = edges_list(&g.edges).map_err(Error::Json)?;
    }
    Ok(g)
}

/// Go `os.ReadFile`: an open error is "open <path>", anything after it "read <path>" (a
/// directory opens and fails at the read with EISDIR).
fn read_bytes(path: &Path) -> Result<Vec<u8>, Error> {
    // #739, D-451: a huge graph.json is refused before it is read and parsed, as upstream does.
    check_graph_file_size(path).map_err(|e| Error::Other(e.to_string()))?;
    let mut f = File::open(path).map_err(|e| path_err("open", path, &e))?;
    let mut data = Vec::new();
    std::io::Read::read_to_end(&mut f, &mut data).map_err(|e| path_err("read", path, &e))?;
    Ok(data)
}

/// graph.json as its top-level object, every attribute kept (empty when it is not an object).
pub(super) fn read_object(path: &Path) -> Result<BTreeMap<String, Value>, Error> {
    let mut doc = unmarshal::<Value>(&read_bytes(path)?).map_err(Error::Json)?;
    Ok(match &mut doc {
        Value::Object(m) => std::mem::take(m),
        _ => BTreeMap::new(),
    })
}

/// The objects of the array `k` of [`read_object`].
pub(super) fn rows(top: &BTreeMap<String, Value>, k: &str) -> Vec<BTreeMap<String, Value>> {
    match top.get(k) {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| match v {
                Value::Object(m) => Some(m.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

// --- GraphML ---

/// An element with attributes and text, as Go's `gmlData`, `gmlKey` and the like marshal.
fn element(name: &str, attrs: &[(&str, &str)], chardata: &str, children: Vec<Node>) -> Node {
    Node {
        name: name.to_string(),
        attrs: attrs
            .iter()
            .map(|&(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        chardata: chardata.to_string(),
        children,
    }
}

/// Go `gmlData{Key: key, Val: val}`.
fn gml_data(key: &str, val: &str) -> Node {
    element("data", &[("key", key)], val, Vec::new())
}

/// The GraphML `attr.type` of one value of key `k`: `boolean`, a number type, else `string`
/// (null is empty text, a non-scalar JSON text).
// ponytail: a decoded number has lost Python's int/float split, so only `community` is `int`;
// read the raw number text if another integer attribute appears.
fn gml_type(k: &str, v: &Value) -> &'static str {
    match v {
        Value::Bool(_) => "boolean",
        Value::Number(_) if k == "community" => "int",
        Value::Number(_) => "double",
        _ => "string",
    }
}

/// Upstream `_graphml_safe`: the text of a value; null is "", a non-scalar is JSON.
pub(super) fn gml_text(v: &Value, ty: &str) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) if ty == "int" => format!("{}", *n as i64),
        // Python's float repr: `1.0`, not Go's `1`.
        Value::Number(n) if n.fract() == 0.0 && n.abs() < 1e16 => format!("{n:.1}"),
        Value::Number(n) => format_float(*n, b'g'),
        Value::String(s) => s.clone(),
        other => String::from_utf8(marshal(other).unwrap_or_default()).unwrap_or_default(),
    }
}

/// The `key` elements of one scope (`for`) and its data per element: every attribute but `skip`
/// and `_`-prefixed ones, by name, each with the id `prefix` + name.
fn gml_scope(
    objs: &[&BTreeMap<String, Value>],
    skip: &[&str],
    for_: &str,
    prefix: &str,
    keys: &mut Vec<Node>,
) -> Vec<Vec<Node>> {
    // As networkx, a key per name and type, so one null or text leaves the numbers numbers.
    let mut types: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for o in objs {
        for (k, v) in o.iter() {
            if !k.starts_with('_') && !skip.contains(&k.as_str()) {
                types.entry(k).or_default().insert(gml_type(k, v));
            }
        }
    }
    let id_of = |k: &str, ty: &str| match types[k].len() {
        1 => format!("{prefix}{k}"),
        _ => format!("{prefix}{k}_{ty}"),
    };
    for (k, ty) in types
        .iter()
        .flat_map(|(k, t)| t.iter().map(move |ty| (k, ty)))
    {
        let id = id_of(k, ty);
        let attrs = [
            ("id", id.as_str()),
            ("for", for_),
            ("attr.name", k),
            ("attr.type", ty),
        ];
        keys.push(element("key", &attrs, "", Vec::new()));
    }
    objs.iter()
        .map(|o| {
            types
                .keys()
                .filter_map(|k| {
                    let v = o.get(*k)?;
                    let ty = gml_type(k, v);
                    Some(gml_data(&id_of(k, ty), &gml_text(v, ty)))
                })
                .collect()
        })
        .collect()
}

/// Go `GraphMLFromJSON` (`formats.go:69`), writing every attribute as upstream 0.9.126
/// `to_graphml` does (#404): nodes, edges and the `graph` object (plus `hyperedges` when
/// non-empty), minus `_`-prefixed keys; `community` is -1 when unassigned.
pub fn graphml_from_json(json_path: &Path, out_path: &Path) -> Result<(), Error> {
    let (top, mut nodes, links) = read_graph(json_path)?;
    for n in &mut nodes {
        if matches!(n.get("community"), None | Some(Value::Null)) {
            n.insert("community".to_string(), Value::Number(-1.0));
        }
    }
    let mut graph_attrs = match top.get("graph") {
        Some(Value::Object(m)) => m.clone(),
        _ => BTreeMap::new(),
    };
    if let Some(Value::Array(h)) = top.get("hyperedges")
        && !h.is_empty()
    {
        graph_attrs.insert("hyperedges".to_string(), Value::Array(h.clone()));
    }
    let mut keys = Vec::new();
    let node_refs: Vec<_> = nodes.iter().collect();
    let node_data = gml_scope(&node_refs, &["id"], "node", "", &mut keys);
    let link_refs: Vec<_> = links.iter().collect();
    let link_data = gml_scope(&link_refs, &["source", "target"], "edge", "e_", &mut keys);
    let mut graph_data = gml_scope(&[&graph_attrs], &[], "graph", "g_", &mut keys);
    let mut graph = graph_data.pop().unwrap_or_default();
    for (n, data) in nodes.iter().zip(node_data) {
        let id = n.get("id").map(py_str).unwrap_or_default();
        graph.push(element("node", &[("id", &id)], "", data));
    }
    for (e, data) in links.iter().zip(link_data) {
        let (src, tgt) = arc(e);
        let attrs = [("source", src.as_str()), ("target", tgt.as_str())];
        graph.push(element("edge", &attrs, "", data));
    }
    keys.push(element("graph", &[("edgedefault", "directed")], "", graph));
    let doc = element(
        "graphml",
        &[("xmlns", "http://graphml.graphdrawing.org/xmlns")],
        "",
        keys,
    );
    let mut out = HEADER.as_bytes().to_vec();
    out.extend(marshal_indent(&doc, "", "  "));
    out.push(b'\n');
    write_file(out_path, &out)
}

// --- DOT (Graphviz) ---

/// Go `DOTFromJSON` (`formats.go:113`).
pub fn dot_from_json(json_path: &Path, out_path: &Path) -> Result<(), Error> {
    let g = read_graph_json(json_path)?;
    let mut b = String::new();
    b.push_str("digraph graphify {\n");
    b.push_str("  node [shape=box];\n");
    for n in g.nodes.as_deref().unwrap_or_default() {
        let label = if sanitize_label(&n.label).is_empty() {
            &n.id
        } else {
            &n.label
        };
        b.push_str(&format!(
            "  {} [label={}];\n",
            dot_quote(&n.id),
            dot_quote(label)
        ));
    }
    for e in g.links.as_deref().unwrap_or_default() {
        b.push_str(&format!(
            "  {} -> {} [label={}];\n",
            dot_quote(&e.source),
            dot_quote(&e.target),
            dot_quote(&e.relation)
        ));
    }
    b.push_str("}\n");
    write_file(out_path, b.as_bytes())
}

/// Go `dotQuote` (`formats.go:133`): `s` as a DOT double-quoted ID, escaping quotes and
/// backslashes and flattening newlines.
fn dot_quote(s: &str) -> String {
    let mut q = String::with_capacity(s.len() + 2);
    q.push('"');
    for c in s.chars() {
        match c {
            '\\' => q.push_str("\\\\"),
            '"' => q.push_str("\\\""),
            '\n' => q.push_str("\\n"),
            '\r' => {}
            c => q.push(c),
        }
    }
    q.push('"');
    q
}

// --- CSV ---

/// Go `CSVFromJSON` (`formats.go:141`).
pub fn csv_from_json(json_path: &Path, nodes_path: &Path, edges_path: &Path) -> Result<(), Error> {
    // Untyped, so a missing confidence_score is an empty cell, not 0 (#911).
    let (_, nodes, links) = read_graph(json_path)?;
    write_csv(
        nodes_path,
        &[
            "id",
            "label",
            "file_type",
            "source_file",
            "source_location",
            "community",
        ],
        |w| {
            for n in &nodes {
                let cell = |k| text(n, k).unwrap_or_default();
                w.write(&[
                    &cell("id"),
                    &cell("label"),
                    &cell("file_type"),
                    &cell("source_file"),
                    &cell("source_location"),
                    &cell("community"),
                ])?;
            }
            Ok(())
        },
    )?;
    write_csv(
        edges_path,
        &[
            "source",
            "target",
            "relation",
            "confidence",
            "confidence_score",
        ],
        |w| {
            for e in &links {
                let (source, target) = arc(e);
                let cell = |k| text(e, k).unwrap_or_default();
                w.write(&[
                    &source,
                    &target,
                    &cell("relation"),
                    &cell("confidence"),
                    &match e.get("confidence_score") {
                        Some(Value::Number(n)) => format_float(*n, b'g'),
                        _ => cell("confidence_score"),
                    },
                ])?;
            }
            Ok(())
        },
    )
}

/// Go `writeCSV` (`formats.go:173`).
fn write_csv(
    path: &Path,
    header: &[&str],
    rows: impl FnOnce(&mut Writer<&mut dyn Write>) -> std::io::Result<()>,
) -> Result<(), Error> {
    // through a rename, as `write_file` (#728)
    write_atomic(path, 0o644, |f| {
        let mut w = Writer::new(f);
        w.write(header)
            .and_then(|()| rows(&mut w))
            .and_then(|()| w.flush())
    })
    .map_err(|e| Error::Other(e.to_string()))
}
