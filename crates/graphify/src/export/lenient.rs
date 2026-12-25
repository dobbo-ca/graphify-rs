//! #911: a graph.json with a scalar of another JSON type, or with the legacy `_src`/`_tgt`
//! direction markers, read as upstream reads it through `json` and networkx.

use gostd::json::{self, Error, Unmarshal, Value};
use gostd::strings::trim_space;

use super::cypher::py_str;

const NODE_TEXT: &[&str] = &[
    "id",
    "label",
    "file_type",
    "source_file",
    "source_location",
    "community_name",
    "norm_label",
    "computed_name",
];
const LINK_TEXT: &[&str] = &[
    "source",
    "target",
    "relation",
    "confidence",
    "source_file",
    "source_location",
];

/// `json::unmarshal` of a graph or of its array of links. A file that does not decode as it is,
/// or that has direction markers, is repaired and decoded again; else the error is the first.
pub(crate) fn decode_graph<T: Unmarshal + Default + Send>(data: &[u8]) -> Result<T, Error> {
    let marked = data.windows(7).any(|w| w == b"\"_src\":");
    let typed = (!marked).then(|| json::unmarshal::<T>(data));
    if let Some(Ok(g)) = typed {
        return Ok(g);
    }
    let repaired = json::unmarshal::<Value>(data).ok().and_then(|mut doc| {
        match &mut doc {
            Value::Object(top) => {
                for (key, rows) in top.iter_mut() {
                    match key.as_str() {
                        "nodes" => repair(rows, NODE_TEXT, &["community"]),
                        "links" | "edges" => repair_links(rows),
                        _ => {}
                    }
                }
            }
            rows => repair_links(rows),
        }
        json::unmarshal::<T>(&json::marshal(&doc).ok()?).ok()
    });
    match repaired {
        Some(g) => Ok(g),
        None => typed.unwrap_or_else(|| json::unmarshal(data)),
    }
}

/// Upstream `restore_arc_direction`: the markers say which end is the source.
fn repair_links(rows: &mut Value) {
    if let Value::Array(a) = rows {
        for row in a {
            let Value::Object(m) = row else { continue };
            for (marker, end) in [("_src", "source"), ("_tgt", "target")] {
                if let Some(v) = m.get(marker).filter(|v| !py_str(v).is_empty()) {
                    let v = v.clone();
                    m.insert(end.to_string(), v);
                }
            }
        }
    }
    repair(rows, LINK_TEXT, &["weight", "confidence_score"]);
}

/// A number or boolean in a `text` field becomes its text, a numeric string in a `numbers`
/// field a number.
fn repair(rows: &mut Value, text: &[&str], numbers: &[&str]) {
    let Value::Array(a) = rows else { return };
    for row in a {
        let Value::Object(m) = row else { continue };
        for (k, v) in m.iter_mut() {
            if text.contains(&k.as_str()) && matches!(v, Value::Number(_) | Value::Bool(_)) {
                *v = Value::String(py_str(v));
            } else if numbers.contains(&k.as_str())
                && let Value::String(s) = v
                && let Ok(n) = trim_space(s).parse::<f64>()
                && n.is_finite()
            {
                *v = Value::Number(n);
            }
        }
    }
}
