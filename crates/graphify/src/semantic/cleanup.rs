//! Port of upstream `semantic_cleanup.validate_semantic_fragment` (0.9.126): the limits and the
//! id gate on untrusted semantic fragments (D-470).

use gostd::unicode::{is_letter, is_number};

use crate::model::{Edge, Node};

const MAX_BYTES: usize = 25 * 1024 * 1024;
const MAX_NODES: usize = 10_000;
pub const MAX_EDGES: usize = 100_000;
const MAX_ID_LENGTH: usize = 256;

/// The errors of one note's fragment; empty means valid.
pub(super) fn validate_fragment(nodes: &[Node], edges: &[Edge]) -> Vec<String> {
    let mut errors = Vec::new();
    let bytes: usize = nodes
        .iter()
        .map(|n| {
            let attrs: usize = n.attributes.iter().map(|(k, v)| k.len() + v.len()).sum();
            n.id.len() + n.label.len() + n.computed_name.len() + attrs
        })
        .sum();
    if bytes > MAX_BYTES {
        errors.push(format!("payload is {bytes} bytes; max is {MAX_BYTES}"));
    }
    if nodes.len() > MAX_NODES {
        errors.push(format!(
            "nodes has {} entries; max is {MAX_NODES}",
            nodes.len()
        ));
    }
    if edges.len() > MAX_EDGES {
        errors.push(format!(
            "edges has {} entries; max is {MAX_EDGES}",
            edges.len()
        ));
    }
    for (i, n) in nodes.iter().enumerate() {
        validate_id(&mut errors, || format!("nodes[{i}].id"), &n.id);
    }
    // An edge source is the note's own id (`sanitize`), not the model's text.
    for (i, e) in edges.iter().enumerate() {
        validate_id(&mut errors, || format!("edges[{i}].target"), &e.target);
    }
    errors
}

/// Whether [`validate_fragment`] takes `id`.
pub fn valid_id(id: &str) -> bool {
    let mut errors = Vec::new();
    validate_id(&mut errors, String::new, id);
    errors.is_empty()
}

fn validate_id(errors: &mut Vec<String>, field: impl Fn() -> String, id: &str) {
    if id.is_empty() {
        errors.push(format!("{} must not be empty", field()));
        return;
    }
    let chars = id.chars().count();
    if chars > MAX_ID_LENGTH {
        errors.push(format!(
            "{} is {chars} chars; max is {MAX_ID_LENGTH}",
            field()
        ));
    }
    if id.contains(['/', '\\']) || id.contains("..") {
        errors.push(format!(
            "{} must not contain path separators or '..'",
            field()
        ));
    }
    let ok = |c| is_letter(c) || is_number(c) || "_.:-".contains(c);
    if !id.chars().all(ok) {
        errors.push(format!("{} contains unsupported characters", field()));
    }
}
