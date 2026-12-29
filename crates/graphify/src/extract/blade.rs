//! #976: upstream 0.9.137 `extractors/blade.py`: the layout a Laravel Blade template extends, the
//! partials it includes, the Livewire components it uses and the methods `wire:click` binds. Each
//! target is a node of the template's own, under the id of its name.

use std::sync::LazyLock;

use gostd::regexp::Regexp;

use super::builder::Builder;
use super::extract::Result;
use crate::fasthash::HashSet;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Loc, rel};

/// The pattern of each relation, in upstream's order.
static PATTERNS: LazyLock<[(Regexp, &str); 4]> = LazyLock::new(|| {
    [
        (r#"@extends\(['"]([^'"]+)['"]"#, "extends"),
        (r#"@include\(['"]([^'"]+)['"]"#, "includes"),
        (r"<livewire:([\w.\-]+)", "uses_component"),
        // An event modifier (`wire:click.prevent=`) is part of the attribute.
        (r#"wire:click(?:\.\w+)*=["']([^"']+)["']"#, "binds_method"),
    ]
    .map(|(pattern, relation)| (Regexp::must_compile(pattern), relation))
});

pub(crate) fn extract_blade(rel_path: &str, src: &[u8]) -> Result {
    let mut b = Builder::new(rel_path);
    let text = crate::detect::go_lossy(src);
    let file_id = b.file_id.clone();
    let mut seen = HashSet::default();
    // Upstream gives these nodes and edges no location.
    for (pattern, relation) in PATTERNS.iter() {
        for m in pattern.find_all_string_submatch(&text, -1) {
            let Some(mut name) = m[1] else { continue };
            if *relation == "binds_method" {
                // The method name alone: no arguments, and `$set` or `$refresh` is
                // Livewire's own, not a method of the component.
                let raw = gostd::strings::trim_space(name);
                let end = raw
                    .find(|c: char| {
                        !(gostd::unicode::is_letter(c) || gostd::unicode::is_number(c) || c == '_')
                    })
                    .unwrap_or(raw.len());
                if !raw.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
                    continue;
                }
                name = &raw[..end];
            }
            let id = match *relation {
                "extends" | "includes" => make_id(&[&name.replace('.', "/")]),
                _ => make_id(&[name]),
            };
            b.add_node(&id, name, Loc(0));
            if seen.insert((id.clone(), *relation)) {
                b.res.edges.push(Edge {
                    source: (&file_id).into(),
                    target: id.into(),
                    relation: rel(relation),
                    confidence: Confidence::EXTRACTED,
                    source_file: b.src,
                    ..Edge::default()
                });
            }
        }
    }
    b.res
}

#[cfg(test)]
#[path = "tests/blade.rs"]
mod blade_tests;
