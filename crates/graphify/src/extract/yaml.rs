//! Port of upstream 0.9.126 `extractors/yaml_config.py` (D-173): `.yaml` and `.yml` config and
//! manifest files become a file node plus `contains` edges to their keys, read from the composed
//! node tree (keys as written, each with its own line, `<<` merges expanded). A multi-document
//! stream gets one node per document (`Kind name` for a k8s object). Data YAML (a data array, an
//! OpenAPI spec, a JSON Schema, a flat key/value bundle) and a malformed, oversized or scalar file
//! give an empty result, like `extract_json`.
//!
//! Not ported: the GitHub Actions `run:` steps parsed as bash (upstream #5565).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use yaml_rs::{Node, Value};

use super::extract::Result;
use crate::idutil::{make_id, normalize_id};
use crate::model::{Confidence, Edge, Loc, file_of, line, rel as model_rel};
use crate::security::sanitize_label;

/// Upstream `_YAML_MAX_BYTES`, `_MAX_PAIRS`, `_MAX_DEPTH`.
const YAML_MAX_BYTES: usize = 1 << 20;
const MAX_PAIRS: usize = 500;
const MAX_DEPTH: usize = 6;

/// Upstream `_CONFIG_YAML_NAMES`: config and manifest basenames, matched lowercased.
const CONFIG_YAML_NAMES: &[&str] = &[
    "values.yaml",
    "values.yml",
    "chart.yaml",
    "chart.yml",
    "docker-compose.yaml",
    "docker-compose.yml",
    "compose.yaml",
    "compose.yml",
    "kustomization.yaml",
    "kustomization.yml",
    "skaffold.yaml",
    "skaffold.yml",
    "serverless.yaml",
    "serverless.yml",
    "mkdocs.yaml",
    "mkdocs.yml",
    ".gitlab-ci.yml",
    ".gitlab-ci.yaml",
    ".pre-commit-config.yaml",
    "cloudbuild.yaml",
    "cloudbuild.yml",
    "pubspec.yaml",
    "environment.yml",
    "action.yml",
    "action.yaml",
    "catalog-info.yaml",
    ".travis.yml",
    "appveyor.yml",
    "azure-pipelines.yml",
];

/// Upstream `_CONFIG_YAML_KEYS`: top-level keys that signal a config or manifest.
const CONFIG_YAML_KEYS: &[&str] = &[
    "apiversion",
    "kind",
    "metadata",
    "spec",
    "services",
    "volumes",
    "networks",
    "jobs",
    "steps",
    "stages",
    "on",
    "workflows",
    "pipeline",
    "hosts",
    "tasks",
    "roles",
    "name",
    "version",
    "dependencies",
    "scripts",
    "resources",
    "provider",
    "functions",
];

/// One mapping pair: key text, key node, value node.
type KeyPair = (String, Rc<Node>, Rc<Node>);

/// Upstream `_mapping_pairs`: the pairs of the constructed dict, in its order. Keys come back as
/// written with their own line; `<<` merges are expanded first; a repeated key keeps its first
/// position and takes the last value and line. A non-scalar key is skipped.
fn mapping_pairs(node: &Node) -> Vec<KeyPair> {
    let Ok(flat) = node.flatten_mapping() else {
        return Vec::new();
    };
    let mut pairs: Vec<KeyPair> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for (k, v) in flat {
        let Some(text) = k.as_scalar().map(str::to_string) else {
            continue;
        };
        match at.get(&text) {
            Some(&i) => pairs[i] = (text, k, v),
            None => {
                at.insert(text.clone(), pairs.len());
                pairs.push((text, k, v));
            }
        }
    }
    pairs
}

/// Upstream `_is_config_yaml`. `keys` are the top-level keys as written, lowercased (`None` when
/// the document is not a mapping node).
fn is_config_yaml(rel: &str, data: &Value, keys: Option<&HashSet<String>>) -> bool {
    let rel = gostd::strings::to_lower(rel);
    let name = rel.rsplit('/').next().unwrap_or(&rel);
    if CONFIG_YAML_NAMES.contains(&name) {
        return true;
    }
    if format!("/{rel}").contains("/.github/workflows/") {
        return true;
    }
    if let Value::Seq(items) = data {
        // A top-level sequence is config only when it is an ansible-style list of plays.
        return items.iter().any(|item| {
            item.as_map().is_some_and(|m| {
                m.iter().any(|(k, _)| {
                    k.as_str().is_some_and(|k| {
                        ["hosts", "tasks", "roles"].contains(&gostd::strings::to_lower(k).as_str())
                    })
                })
            })
        });
    }
    let Value::Map(map) = data else {
        return false;
    };
    let Some(keys) = keys else {
        return false;
    };
    let has = |k: &str| keys.contains(k);
    if (has("openapi") || has("swagger")) && has("paths") {
        return false;
    }
    if has("$schema") && (has("$defs") || has("definitions") || has("$id")) {
        return false;
    }
    if CONFIG_YAML_KEYS.iter().any(|k| has(k)) {
        return true;
    }
    // A mapping with a nested value is config-like; a flat all-scalar one is a data bundle.
    map.iter()
        .any(|(_, v)| matches!(v, Value::Map(_) | Value::Seq(_)))
}

/// Upstream `_doc_label`: `Kind name` for a k8s object, `Kind`, else `doc N`.
fn doc_label(doc: &Value, index: usize) -> String {
    if let Some(kind) = doc
        .get("kind")
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty())
    {
        let name = doc
            .get("metadata")
            .and_then(|m| m.get("name"))
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty());
        return match name {
            Some(n) => format!("{kind} {n}"),
            None => kind.to_string(),
        };
    }
    format!("doc {index}")
}

/// The per-file output of upstream `extract_yaml`'s closures.
struct Out {
    rel: String,
    stem: String,
    res: Result,
    seen_node: HashSet<String>,
    seen_edge: HashSet<(String, String, String)>,
    pair_count: usize,
}

impl Out {
    fn add_node(&mut self, id: &str, label: &str, loc: Loc) {
        if id.is_empty() || !self.seen_node.insert(id.to_string()) {
            return;
        }
        self.res.nodes.push(crate::model::Node {
            id: id.to_string(),
            label: sanitize_label(label),
            file_type: "code".to_string(),
            source_file: self.rel.clone(),
            source_location: loc.to_string(),
            ..crate::model::Node::default()
        });
    }

    fn add_edge(&mut self, src: &str, tgt: &str, loc: Loc) {
        if src.is_empty() || tgt.is_empty() || src == tgt {
            return;
        }
        if !self
            .seen_edge
            .insert((src.to_string(), tgt.to_string(), "contains".to_string()))
        {
            return;
        }
        self.res.edges.push(Edge {
            source: src.to_string(),
            target: tgt.to_string(),
            relation: model_rel("contains"),
            confidence: Confidence::EXTRACTED,
            source_file: file_of(&self.rel),
            source_location: loc,
            ..Edge::default()
        });
    }

    /// Upstream `walk`: keys of a mapping, through nested mappings and sequences of them.
    fn walk(&mut self, node: &Node, parent_id: &str, parent_key: Option<&str>, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        if node.is_mapping() {
            for (key, key_node, val) in mapping_pairs(node) {
                if self.pair_count >= MAX_PAIRS {
                    return;
                }
                self.pair_count += 1;
                if normalize_id(&key).is_empty() {
                    continue;
                }
                let mut parts: Vec<&str> = vec![&self.stem];
                parts.extend(parent_key);
                parts.push(&key);
                let key_id = make_id(&parts);
                if key_id.is_empty() {
                    continue;
                }
                let loc = line(key_node.start.line as i64 + 1);
                self.add_node(&key_id, &key, loc);
                self.add_edge(parent_id, &key_id, loc);
                if val.is_mapping() || val.is_sequence() {
                    // Full key path, so equal keys under different parents keep their own ids.
                    let path = match parent_key {
                        Some(p) => format!("{p} {key}"),
                        None => key.clone(),
                    };
                    self.walk(&val, &key_id, Some(&path), depth + 1);
                }
            }
        } else if let Some(items) = node.items() {
            // Lists of scalars carry no key structure: recurse into structured items only.
            for item in items {
                if item.is_mapping() || item.is_sequence() {
                    self.walk(item, parent_id, parent_key, depth + 1);
                }
            }
        }
    }
}

/// Upstream `extract_yaml`. A file that does not parse (a `!!python/...` tag included), is over
/// 1 MiB, is a scalar document or is data YAML gives an empty result.
pub(crate) fn extract_yaml(rel: &str, src: &[u8]) -> Option<Result> {
    if src.len() > YAML_MAX_BYTES {
        return Some(Result::default());
    }
    let Ok(text) = std::str::from_utf8(src) else {
        return Some(Result::default());
    };
    let (Ok(docs), Ok(trees)) = (
        yaml_rs::load_all_permissive(text),
        yaml_rs::compose_all(text),
    ) else {
        return Some(Result::default());
    };
    let top_keys = |tree: &Node| {
        tree.is_mapping().then(|| {
            mapping_pairs(tree)
                .into_iter()
                .map(|(k, _, _)| gostd::strings::to_lower(&k))
                .collect()
        })
    };
    let config_docs: Vec<(&Value, &Rc<Node>)> = docs
        .iter()
        .zip(&trees)
        .filter(|(d, _)| matches!(d, Value::Map(_) | Value::Seq(_)))
        .filter(|(d, n)| is_config_yaml(rel, d, top_keys(n).as_ref()))
        .collect();
    if config_docs.is_empty() {
        return Some(Result::default());
    }

    // The path without its extension, every segment kept (`_file_stem`).
    let stem = match rel.rfind('.') {
        Some(i) if i > rel.rfind('/').map_or(0, |s| s + 1) => rel[..i].to_string(),
        _ => rel.to_string(),
    };
    let file_id = make_id(&[rel]);
    let mut out = Out {
        rel: rel.to_string(),
        stem,
        res: Result::default(),
        seen_node: HashSet::new(),
        seen_edge: HashSet::new(),
        pair_count: 0,
    };
    out.add_node(&file_id, &gostd::filepath::base(rel), line(1));
    let multi = config_docs.len() > 1;
    for (index, (doc, tree)) in config_docs.into_iter().enumerate() {
        if multi {
            // Each document stays distinct: a Deployment and a Service must not merge their
            // metadata. The keys' ids carry the document's index too (D-173), so two documents
            // with one label do not share key nodes.
            let label = doc_label(doc, index);
            let doc_prefix = format!("doc{index}");
            let mut doc_id = make_id(&[&out.stem, &doc_prefix, &label]);
            if doc_id.is_empty() {
                doc_id = make_id(&[&out.stem, &doc_prefix]);
            }
            if doc_id.is_empty() {
                continue;
            }
            let loc = line(tree.start.line as i64 + 1);
            out.add_node(&doc_id, &label, loc);
            out.add_edge(&file_id, &doc_id, loc);
            out.walk(tree, &doc_id, Some(&format!("{doc_prefix} {label}")), 1);
        } else {
            out.walk(tree, &file_id, None, 0);
        }
    }
    Some(out.res)
}
