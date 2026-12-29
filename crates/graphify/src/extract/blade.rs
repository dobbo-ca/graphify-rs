//! #976: upstream 0.9.137 `extractors/blade.py`: the layout a Laravel Blade template extends, the
//! partials it includes, the Livewire components it uses and the methods `wire:click` binds. The
//! PHP of the file is read too. Each target has an id of its own namespace (D-542).

use std::sync::LazyLock;

use gostd::regexp::Regexp;

use super::builder::Builder;
use super::extract::Result;
use crate::fasthash::HashSet;
use crate::idutil::{make_id, salt_id};
use crate::model::{Confidence, Edge, Loc, Node, rel};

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

/// Notes what the template syntax names in `out`, what the PHP extractor read. [`bind`] makes
/// the nodes: a target made before the names of the corpus bind would bind them to itself.
pub(crate) fn add_blade(out: &mut Result, src: &[u8]) {
    let text = crate::detect::go_lossy(src);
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
            if !make_id(&[name]).is_empty() {
                out.blade_refs.push(format!("{relation}\t{name}"));
            }
        }
    }
}

/// The nodes and edges of the targets [`add_blade`] noted.
pub(crate) fn bind(
    results: &[std::borrow::Cow<'_, Result>],
    nodes: &mut Vec<Vec<Node>>,
    edges: &mut Vec<Vec<Edge>>,
) {
    let mut add_nodes = Vec::new();
    let mut add_edges = Vec::new();
    for r in results.iter().filter(|r| !r.blade_refs.is_empty()) {
        let label = gostd::filepath::base(&r.file);
        // The file node, whatever id it has now.
        let Some(file_id) = (nodes.iter().flatten())
            .find(|n| n.source_file == r.file && n.label == label)
            .map(|n| n.id)
        else {
            continue;
        };
        let mut b = Builder::new(&r.file);
        let mut seen = HashSet::default();
        for (relation, name) in r.blade_refs.iter().filter_map(|f| f.split_once('\t')) {
            let Some(&(_, relation)) = PATTERNS.iter().find(|p| p.1 == relation) else {
                continue;
            };
            let key = make_id(&[name]);
            // Salted: the plain id of a name is that of a root page or a file.
            let id = salt_id(&make_id(&["blade", &key]), &format!("blade\0{key}"));
            // Upstream gives these nodes and edges no location.
            b.add_node(&id, name, Loc(0));
            if seen.insert((id.clone(), relation)) {
                add_edges.push(Edge {
                    source: file_id,
                    target: id.into(),
                    relation: rel(relation),
                    confidence: Confidence::EXTRACTED,
                    source_file: b.src,
                    ..Edge::default()
                });
            }
        }
        let own = b.file_id.clone();
        add_nodes.extend(b.res.nodes.into_iter().filter(|n| n.id != own));
    }
    nodes.push(add_nodes);
    edges.push(add_edges);
}

#[cfg(test)]
#[path = "tests/blade.rs"]
mod blade_tests;
