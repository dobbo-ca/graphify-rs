//! Port of `json.go`: config and manifest `.json` files become config-key nodes plus the
//! cross-file edges they show (`extends` chains, `$ref` schema refs, dependency imports). Data
//! JSON (fixtures, datasets, GeoJSON, API dumps) is skipped: recognition is by file name or a
//! top-level key probe; a malformed, oversized or non-config file gives an empty result.

use std::collections::HashSet;

use arborist::Node;
use arborist_grammars::json::language;

use super::builder::{line, node_text, parse_root};
use super::extract::Result;
use crate::idutil::{make_id, normalize_id};
use crate::model::{Confidence, Edge, Loc, file_of, rel as model_rel};
use crate::security::sanitize_label;

/// Go `jsonMaxBytes`: large fixture dumps and GeoJSON blobs are skipped.
const JSON_MAX_BYTES: usize = 1 << 20;
/// Go `jsonMaxPairs`, `jsonMaxDepth`: bounds of the walk.
const JSON_MAX_PAIRS: usize = 500;
const JSON_MAX_DEPTH: usize = 6;

/// Go `configJSONNames`: config and manifest basenames, matched lowercased.
const CONFIG_JSON_NAMES: [&str; 22] = [
    "package.json",
    "tsconfig.json",
    "jsconfig.json",
    "composer.json",
    "deno.json",
    "deno.jsonc",
    "bower.json",
    "manifest.json",
    "app.json",
    "now.json",
    "vercel.json",
    "angular.json",
    "nest-cli.json",
    "biome.json",
    "biome.jsonc",
    "renovate.json",
    ".babelrc",
    ".babelrc.json",
    ".eslintrc.json",
    ".prettierrc.json",
    ".prettierrc",
    "babel.config.json",
];

/// Go `configJSONKeys`: top-level keys that prove an object is a config or manifest. A `$ref` there
/// (Go: a config) is a schema construct (#924, upstream #2255).
const CONFIG_JSON_KEYS: [&str; 9] = [
    "dependencies",
    "devDependencies",
    "peerDependencies",
    "optionalDependencies",
    "bundleDependencies",
    "bundledDependencies",
    "extends",
    "$schema",
    "compilerOptions",
];

/// Go `depKeys`: blocks whose string values become imports.
const DEP_KEYS: [&str; 6] = [
    "dependencies",
    "devDependencies",
    "peerDependencies",
    "optionalDependencies",
    "bundleDependencies",
    "bundledDependencies",
];

/// Go `degenerateName` (`javascript.go:499`): a name that normalises to an empty id.
fn degenerate_name(name: &str) -> bool {
    normalize_id(name).is_empty()
}

/// The per-file output of Go `extractJSON`'s closures.
struct Out {
    rel: String,
    res: Result,
    seen_node: HashSet<String>,
    seen_edge: HashSet<(String, String, String)>,
    pair_count: usize,
}

impl Out {
    /// Go `addNode` (the closure): a node once per id, its label sanitised.
    fn add_node(&mut self, id: &str, label: &str, loc: Loc, file_type: &str) {
        if id.is_empty() || !self.seen_node.insert(id.to_string()) {
            return;
        }
        self.res.nodes.push(crate::model::Node {
            id: id.into(),
            label: sanitize_label(label).into(),
            file_type: file_type.into(),
            source_file: (&self.rel).into(),
            source_location: loc.to_string().into(),
            ..crate::model::Node::default()
        });
    }

    /// Go `addEdge` (the closure): an EXTRACTED edge once per (source, target, relation); none
    /// with an empty end or a self loop.
    fn add_edge(&mut self, src: &str, tgt: &str, relation: &str, loc: Loc) {
        if src.is_empty() || tgt.is_empty() || src == tgt {
            return;
        }
        if !self
            .seen_edge
            .insert((src.to_string(), tgt.to_string(), relation.to_string()))
        {
            return;
        }
        self.res.edges.push(Edge {
            source: src.into(),
            target: tgt.into(),
            relation: model_rel(relation),
            confidence: Confidence::EXTRACTED,
            source_file: file_of(&self.rel),
            source_location: loc,
            ..Edge::default()
        });
    }

    /// An `extends` of `ref_` by the node `nodes[from]`. The resolver binds a relative one to its
    /// file (#924); any other names a package, whose id is namespaced with "ref" so that it cannot
    /// collide with a code or file node.
    fn extends(&mut self, from: usize, r: &str, loc: Loc) {
        if r.starts_with("./") || r.starts_with("../") {
            let fact = format!("e\t{from}\t{}\t{r}", loc.0);
            self.res.json_refs.push(fact);
            return;
        }
        let ref_id = make_id(&["ref", r]);
        if !r.is_empty() && !ref_id.is_empty() {
            self.add_node(&ref_id, r, loc, "concept");
            let from = self.res.nodes[from].id;
            self.add_edge(&from, &ref_id, "extends", loc);
        }
    }

    /// Go `walkObject` (depth-bounded at 6, so the recursion stays shallow).
    fn walk_object(
        &mut self,
        obj: Node<'_>,
        src: &[u8],
        parent_id: &str,
        parent_key: &str,
        depth: usize,
    ) {
        if depth > JSON_MAX_DEPTH {
            return;
        }
        let stem = self.rel.clone();
        let file_id = make_id(&[&stem]);
        for i in 0..obj.child_count() {
            let Some(child) = obj.child(i) else { continue };
            if child.kind() != "pair" {
                continue;
            }
            if self.pair_count >= JSON_MAX_PAIRS {
                return;
            }
            self.pair_count += 1;
            let key = json_key_text(child, src);
            // A key with no identifier signal (empty, a JSONC `//` comment key) is noise (#1899).
            if degenerate_name(&key) {
                continue;
            }
            let loc = line(child);
            let mut key_parts: Vec<&str> = vec![&stem];
            if !parent_key.is_empty() {
                key_parts.push(parent_key);
            }
            key_parts.push(&key);
            let key_id = make_id(&key_parts);
            if key_id.is_empty() {
                continue;
            }
            self.add_node(&key_id, &key, loc, "code");
            self.add_edge(parent_id, &key_id, "contains", loc);
            let Some(val) = child.child_by_field_name("value") else {
                continue;
            };
            match val.kind() {
                "object" => self.walk_object(val, src, &key_id, &key, depth + 1),
                // tsconfig, eslint: each string element is a base. Another array has no edge but
                // the `contains` of its key (#924).
                "array" if key == "extends" => {
                    if let Some(at) = self.res.nodes.iter().position(|n| n.id == key_id) {
                        for r in json_strings(val, src) {
                            self.extends(at, &r, loc);
                        }
                    }
                }
                "string" => {
                    let v = json_string_content(val, src);
                    if v.is_empty() {
                        continue;
                    }
                    if key == "extends" {
                        self.extends(0, &v, loc);
                    } else if key == "$ref" {
                        let ref_id = make_id(&["ref", &v]);
                        if !ref_id.is_empty() {
                            self.add_edge(parent_id, &ref_id, "references", loc);
                        }
                    } else if DEP_KEYS.contains(&parent_key)
                        && !gostd::strings::trim_space(&v).is_empty()
                    {
                        // D-159 (B53, upstream #4569, #4572): the manifest imports the namespaced
                        // concept, the entry declares it and is relabelled `name@range`.
                        let dep_id = make_id(&["ref", &key]);
                        if !dep_id.is_empty() {
                            self.add_node(&dep_id, &key, loc, "concept");
                            self.add_edge(&file_id, &dep_id, "imports", loc);
                            self.add_edge(&key_id, &dep_id, "declares", loc);
                            let mut range = gostd::strings::fields(&v).join(" ");
                            if range.chars().count() > 40 {
                                range = range.chars().take(37).collect::<String>() + "...";
                            }
                            // add_node kept the first node under this id (the same key under two
                            // sibling blocks shares it): relabel only the one on this line.
                            let loc_s = loc.to_string();
                            if let Some(n) = self
                                .res
                                .nodes
                                .iter_mut()
                                .find(|n| n.id == key_id && n.source_location == loc_s)
                            {
                                n.label = sanitize_label(&format!("{key}@{range}")).into();
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// Go `extractJSON`: `None` when the parse budget stops the parse.
pub(crate) fn extract_json(rel: &str, src: &[u8]) -> Option<Result> {
    if src.len() > JSON_MAX_BYTES {
        return Some(Result::default());
    }
    parse_root(src, language(), |root| {
        let mut doc = Some(root);
        if root.kind() == "document" && root.child_count() > 0 {
            doc = root.child(0);
        }
        // A top-level array or scalar is data JSON, never a config.
        let Some(doc) = doc.filter(|d| d.kind() == "object") else {
            return Result::default();
        };
        if !is_config_json(rel, doc, src) {
            return Result::default();
        }
        let file_id = make_id(&[rel]);
        let mut out = Out {
            rel: rel.to_string(),
            res: Result::default(),
            seen_node: HashSet::from([file_id.clone()]),
            seen_edge: HashSet::new(),
            pair_count: 0,
        };
        out.res.nodes.push(crate::model::Node {
            id: (&file_id).into(),
            label: gostd::filepath::base(rel).into(),
            file_type: "code".into(),
            source_file: rel.into(),
            source_location: "L1".into(),
            ..crate::model::Node::default()
        });
        out.walk_object(doc, src, &file_id, "", 0);
        tsconfig_facts(doc, src, &mut out.res.json_refs);
        out.res
    })
}

/// #924: what the resolver needs to bind the exact `compilerOptions.paths` of a tsconfig, in the
/// form of [`Result::json_refs`].
fn tsconfig_facts(doc: Node<'_>, src: &[u8], out: &mut Vec<String>) {
    fn value_of<'t>(obj: Node<'t>, key: &str, src: &[u8]) -> Option<Node<'t>> {
        (0..obj.child_count())
            .filter_map(|i| obj.child(i))
            .filter(|c| c.kind() == "pair" && json_key_text(*c, src) == key)
            .find_map(|c| c.child_by_field_name("value"))
    }
    match value_of(doc, "extends", src) {
        Some(v) if v.kind() == "string" => {
            out.push(format!("x\t{}", json_string_content(v, src)));
        }
        // A later entry overrides an earlier one, so the last wins.
        Some(v) if v.kind() == "array" => {
            let last = json_strings(v, src).pop().unwrap_or_default();
            out.push(format!("x\t{last}"));
        }
        _ => {}
    }
    let Some(opts) = value_of(doc, "compilerOptions", src) else {
        return;
    };
    if let Some(base) = value_of(opts, "baseUrl", src).filter(|v| v.kind() == "string") {
        out.push(format!("b\t{}", json_string_content(base, src)));
    }
    let Some(paths) = value_of(opts, "paths", src) else {
        return;
    };
    for pair in (0..paths.child_count()).filter_map(|i| paths.child(i)) {
        let targets = pair
            .child_by_field_name("value")
            .filter(|v| pair.kind() == "pair" && v.kind() == "array");
        if let Some(v) = targets
            && !json_key_text(pair, src).contains('*')
        {
            let targets = json_strings(v, src).join("\t");
            out.push(format!("p\t{}\t{targets}", line(pair).0));
        }
    }
}

/// Go `isConfigJSON`: a config basename (or suffix), or a root object with a config key; a
/// JSON Schema document (`$schema` with `$defs`, `definitions` or `$id`) is not one.
fn is_config_json(rel: &str, obj: Node<'_>, src: &[u8]) -> bool {
    let name = gostd::strings::to_lower(&gostd::filepath::base(rel));
    if CONFIG_JSON_NAMES.contains(&name.as_str()) {
        return true;
    }
    if [
        ".eslintrc.json",
        ".prettierrc.json",
        ".babelrc.json",
        "tsconfig.json",
        "jsconfig.json",
    ]
    .iter()
    .any(|s| name.ends_with(s))
    {
        return true;
    }
    let mut root_keys = HashSet::new();
    for i in 0..obj.child_count() {
        if let Some(child) = obj.child(i).filter(|c| c.kind() == "pair") {
            root_keys.insert(json_key_text(child, src));
        }
    }
    let has = |k: &str| root_keys.contains(k);
    if has("$schema") && (has("$defs") || has("definitions") || has("$id")) {
        return false;
    }
    CONFIG_JSON_KEYS.iter().any(|k| has(k))
}

/// Go `jsonKeyText`: the string content of a pair's key, or `""`.
fn json_key_text(pair: Node<'_>, src: &[u8]) -> String {
    match pair.child_by_field_name("key") {
        None => String::new(),
        Some(k) if k.kind() == "string" => json_string_content(k, src),
        Some(k) => node_text(k, src).into_owned(),
    }
}

/// The non-empty strings of an array.
fn json_strings(array: Node<'_>, src: &[u8]) -> Vec<String> {
    (0..array.child_count())
        .filter_map(|i| array.child(i))
        .filter(|c| c.kind() == "string")
        .map(|c| json_string_content(c, src))
        .filter(|s| !s.is_empty())
        .collect()
}

/// Go `jsonStringContent`, now upstream's: the raw source text with the surrounding quotes
/// stripped, escapes left undecoded. Upstream asks for a `string_content` field the grammar does
/// not have (a node alias, not a field), so every string takes its `.strip('"\'')` fallback
/// (`extractors/json_config.py`: `_key_text` `:217-229`, values `:310-311`, extends items `:279-280`, root keys `:129-131`); `\\` stays two characters.
fn json_string_content(s: Node<'_>, src: &[u8]) -> String {
    node_text(s, src).trim_matches(['"', '\'']).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_keep_raw_escapes() {
        let src = br#"{"dependencies": {"I:\\games\\x": "1", "a\"b": "2", "\u0041z": "3"}}"#;
        let r = extract_json("package.json", src).unwrap();
        let labels: Vec<&str> = r.nodes.iter().map(|n| n.label.as_str()).collect();
        assert!(
            labels.iter().any(|l| l.starts_with("I:\\\\games\\\\x")),
            "{labels:?}"
        );
        assert!(labels.iter().any(|l| l.starts_with("a\\\"b")), "{labels:?}");
        assert!(
            labels.iter().any(|l| l.starts_with("\\u0041z")),
            "{labels:?}"
        );
    }
}
