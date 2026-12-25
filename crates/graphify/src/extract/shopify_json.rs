//! D-483: upstream 0.9.126 `extractors/shopify_theme_json.py`, the sections and blocks a
//! theme's templates, section groups and `settings_data.json` place, and the settings and
//! `t:` keys of `settings_schema.json`. Placement edges follow sorted key order, at line 1.

use super::builder::Builder;
use super::extract::Result;
use super::liquid::{Json, Out, decode, parse_json, strip_json_comments, theme_of};
use super::xaml::active_scan;
use crate::model::{Relation, line};

const MAX_JSON_BYTES: usize = 1024 * 1024;
const MAX_DEPTH: usize = 32;

/// App blocks (`shopify://` and `@app`) are no theme files.
fn block_type(entry: &Json) -> Option<&str> {
    entry
        .get("type")?
        .str()
        .filter(|t| !t.starts_with("shopify://") && !t.starts_with('@'))
        .filter(|t| !t.is_empty() && !t.contains(['/', '\\', '\0']) && !t.contains(".."))
}

/// The values of an object by sorted key.
fn sorted(object: Option<&Json>) -> Vec<&Json> {
    let Some(Json::Obj(o, _)) = object else {
        return Vec::new();
    };
    let mut entries: Vec<&(String, Json)> = o.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries.into_iter().map(|(_, v)| v).collect()
}

fn walk_blocks(out: &mut Out, blocks: Option<&Json>, depth: usize) {
    if depth > MAX_DEPTH {
        return;
    }
    for entry in sorted(blocks) {
        if let Some(block) = block_type(entry) {
            // Only a type with a file: others may be section-local.
            let target = out.theme.join(&format!("blocks/{block}.liquid"));
            if out.theme.is_file(&target) {
                out.block_edge(block, 1);
            }
        }
        walk_blocks(out, entry.get("blocks"), depth + 1);
    }
}

fn place_sections(out: &mut Out, data: &Json) {
    for entry in sorted(data.get("sections")) {
        let Some(section) = block_type(entry) else {
            continue;
        };
        // `_blocks` is a section type Shopify provides.
        if section != "_blocks" {
            let target = out.theme.join(&format!("sections/{section}.liquid"));
            out.file_edge(Relation::IMPORTS, "section", section, &target, 1);
        }
        walk_blocks(out, entry.get("blocks"), 0);
    }
}

pub(super) fn extract_theme_json(rel: &str, raw: &[u8]) -> Result {
    let Some(theme) = active_scan().and_then(|s| theme_of(&s, rel)) else {
        return Builder::new(rel).res;
    };
    let local = theme.local(rel).to_string();
    let schema = local == "config/settings_schema.json";
    let mut out = Out::new(rel, theme.clone());
    if raw.len() > MAX_JSON_BYTES && !schema {
        return out.b.res;
    }
    let src = decode(raw);
    let Some(data) = parse_json(&strip_json_comments(&src)) else {
        return out.b.res;
    };
    if schema {
        out.schema_keys(&data, &src, 1);
        for (id, at) in theme.settings().into_iter().flatten() {
            let node = out.setting(id, *at);
            out.b.contains(&node, line(*at));
        }
    } else if local == "config/settings_data.json" {
        place_sections_of(&mut out, data.get("current"));
        for preset in sorted(data.get("presets")) {
            place_sections_of(&mut out, Some(preset));
        }
    } else {
        place_sections(&mut out, &data);
    }
    out.b.res
}

fn place_sections_of(out: &mut Out, scope: Option<&Json>) {
    if let Some(scope) = scope {
        place_sections(out, scope);
    }
}
