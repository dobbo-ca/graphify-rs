//! D-1362: a source file nested too deep for the walks of the extractors must not abort the build.
//! It runs the binary, as a stack overflow cannot be caught.

#![allow(clippy::disallowed_methods)] // no graphify-go twin

mod common;

use common::{TempDir, ok_in, read};

#[test]
fn deep_files_are_skipped_and_the_others_read() {
    let d = TempDir::new();
    let n = 300_000;
    let files = [
        (
            "a.c",
            format!("void f() {}{}\n", "{".repeat(n), "}".repeat(n)),
        ),
        ("a.jl", format!("x = {}1{}\n", "(".repeat(n), ")".repeat(n))),
        (
            "a.js",
            format!("x = {}1{};\n", "[".repeat(n), "]".repeat(n)),
        ),
        ("a.py", format!("x = {}1{}\n", "(".repeat(n), ")".repeat(n))),
        ("a.rb", format!("x = {}1\n", "!".repeat(n))),
        ("a.rs", format!("const X: {}A = 1;\n", "&".repeat(n))),
        ("a.tf", format!("a = {}{}\n", "[".repeat(n), "]".repeat(n))),
        ("a.ts", format!("x = a{};\n", "!".repeat(n))),
    ];
    d.write("ok.js", "export function good() {}\n");
    files.iter().for_each(|(rel, src)| drop(d.write(rel, src)));
    let r = ok_in(d.path(), &["build", "."], &[]);
    let want: String = files
        .iter()
        .map(|(rel, _)| {
            format!(
                "  warning: skipped {rel} (the code at line 1 is more than 262144 levels deep)\n"
            )
        })
        .collect();
    assert_eq!(r.stderr, want);
    let graph = read(&d.join("graphify-out/graph.json"));
    assert!(graph.contains("\"good()\"") && graph.contains("\"a.rb\""));
    let report = read(&d.join("graphify-out/GRAPH_REPORT.md"));
    assert!(
        report.contains("\n- 8 file(s) skipped: nested too deep\n"),
        "{report}"
    );
}
