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
    let results = [file_from_bytes("a.blade.php", src.as_bytes())];
    let x = resolve(&results, &["a.blade.php".to_string()], 1);
    let labels: Vec<&str> = x.nodes.iter().map(|n| n.label.as_str()).collect();
    assert!(labels.contains(&"Volt"), "{labels:?}");
    assert!(labels.contains(&"contact"), "{labels:?}");
    assert!(
        x.nodes
            .iter()
            .all(|n| !n.id.is_empty() && n.id != "contact")
    );
    let includes = x.edges.iter().filter(|e| e.relation.as_str() == "includes");
    assert_eq!(includes.count(), 1);
}

/// A target is not a symbol: the edges between the other files are the same with it.
#[test]
fn blade_targets_bind_no_name() {
    let files = [
        ("contact.hpp", "class Contact {};\n"),
        (
            "sub.cpp",
            "class Sub : public Contact { Contact* c; void f() { save(); } };\n",
        ),
        ("s.js", "function save() {}\n"),
        (
            "a.blade.php",
            "@include('Contact')\n<button wire:click=\"save\"></button>\n",
        ),
    ];
    let edges = |files: &[(&str, &str)]| {
        let results: Vec<_> = (files.iter())
            .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
            .collect();
        let names: Vec<String> = files.iter().map(|(f, _)| f.to_string()).collect();
        let x = resolve(&results, &names, 1);
        let mut got: Vec<String> = (x.edges.iter())
            .filter(|e| !e.source_file.as_str().ends_with(".php"))
            .map(|e| format!("{} {} {}", e.source, e.relation.as_str(), e.target))
            .collect();
        got.sort();
        got
    };
    assert_eq!(edges(&files), edges(&files[..3]));
}
