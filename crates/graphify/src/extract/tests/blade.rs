//! Upstream `test_blade_extractor.py`, on the whole pipeline.

use crate::extract::{file_from_bytes, resolve};

#[test]
fn blade_extends_include_livewire_and_wire_click() {
    let page = r#"@extends('layouts.app')
@include("partials.nav")
<livewire:user.profile />
<button wire:click.prevent="save(1)">s</button>
<button wire:click="$refresh">r</button>
"#;
    let files = [
        ("resources/views/a.blade.php", page),
        ("resources/views/b.blade.php", "@include('partials.nav')\n"),
    ];
    let results: Vec<_> = files
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(f, _)| f.to_string()).collect();
    let x = resolve(&results, &names, 1);
    let label = |id: &str| {
        let node = x.nodes.iter().find(|n| n.id == id);
        node.map_or_else(|| format!("?{id}"), |n| n.label.to_string())
    };
    let mut got: Vec<String> = x
        .edges
        .iter()
        .map(|e| {
            let relation = e.relation.as_str();
            format!("{} {relation} {}", label(&e.source), label(&e.target))
        })
        .collect();
    got.sort();
    assert_eq!(
        got,
        [
            "a.blade.php binds_method save",
            "a.blade.php extends layouts.app",
            "a.blade.php includes partials.nav",
            "a.blade.php uses_component user.profile",
            "b.blade.php includes partials.nav",
        ]
    );
}

/// D-542: the PHP of the file is read, no target takes the id of a page, and a name with no word
/// character is no node.
#[test]
fn blade_keeps_the_php_and_takes_no_id() {
    let src = "<?php\nuse App\\Models\\User;\nclass Volt { function save() {} }\n?>\n@include('contact')\n@include('...')\n<livewire:---/>\n";
    let r = file_from_bytes("a.blade.php", src.as_bytes());
    let labels: Vec<&str> = r.nodes.iter().map(|n| n.label.as_str()).collect();
    assert!(labels.contains(&"Volt"), "{labels:?}");
    assert!(labels.contains(&"contact"), "{labels:?}");
    assert!(
        r.nodes
            .iter()
            .all(|n| !n.id.is_empty() && n.id != "contact")
    );
    assert_eq!(
        r.edges
            .iter()
            .filter(|e| e.relation.as_str() == "includes")
            .count(),
        1
    );
}
