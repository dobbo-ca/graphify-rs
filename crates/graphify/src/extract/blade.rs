//! #976: upstream 0.9.137 `extractors/blade.py`: the layout a Laravel Blade template extends, the
//! partials it includes, the Livewire components it uses and the methods `wire:click` binds. The
//! PHP of the file is read too. Each target has an id of its own namespace (D-542).

use std::sync::LazyLock;

use gostd::regexp::Regexp;

use super::builder::Builder;
use super::extract::Result;
use crate::fasthash::HashSet;
use crate::idutil::{make_id, salt_id};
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

/// Adds what the template syntax names to `out`, what the PHP extractor read.
pub(crate) fn add_blade(out: &mut Result, rel_path: &str, src: &[u8]) {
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
            let key = make_id(&[name]);
            if key.is_empty() {
                continue;
            }
            // Salted: the plain id of a name is that of a root page or a file.
            let id = salt_id(&make_id(&["blade", &key]), &format!("blade\0{key}"));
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
    let have: HashSet<_> = out.nodes.iter().map(|n| n.id).collect();
    out.nodes
        .extend(b.res.nodes.into_iter().filter(|n| !have.contains(&n.id)));
    out.edges.extend(b.res.edges);
}

#[cfg(test)]
#[path = "tests/blade.rs"]
mod blade_tests;
