//! Port of upstream 0.9.126 `tests/test_markdown_sections.py` (the section read path and path
//! scoped resolution) and `tests/test_cycles_cli.py` (D-147).

use super::{cmd_cycles, cycles_report, read_section};
use crate::query::{self, Node, resolve_section};
use crate::testutil::TempDir;
use std::ffi::OsString;

const DOC: &str = "---\ntitle: Payments\ntoken: ghp_abcdefghijklmnopqrstuvwxyz0123456789\n---\n# Payments\nIntro text.\n\n## Retry policy\nRetries 3 times with backoff.\n\n```\n# not a heading\n```\n### Limits\nMax 30s.\n\n\n## Refunds\nRefunds take 5 days.\n\n";

fn heading(file: &str, label: &str, line: usize) -> Node {
    Node {
        id: format!("{file}:{label}:{line}"),
        label: label.to_string(),
        file_type: "heading".to_string(),
        source_file: file.to_string(),
        source_location: format!("L{line}"),
        ..Node::default()
    }
}

fn write(dir: &TempDir, name: &str, text: &str) {
    dir.write(name, text.as_bytes());
}

/// The heading `label` of `src` as the extractor indexed it.
fn indexed(src: &str, file: &str, label: &str, nth: usize) -> Node {
    let h: Vec<_> = crate::extract::markdown_headings(src)
        .into_iter()
        .filter(|h| h.2 == label)
        .collect();
    heading(file, label, h[nth].0)
}

fn read(dir: &TempDir, label: &str) -> String {
    read_section(&indexed(DOC, "design.md", label, 0), dir.path(), 8000).unwrap()
}

fn fixture() -> TempDir {
    let d = TempDir::new();
    write(&d, "design.md", DOC);
    d
}

#[test]
fn test_section_runs_to_next_heading_of_same_or_shallower_level() {
    let d = fixture();
    let s = read(&d, "Retry policy");
    // Includes its Limits subsection and the fenced `#` line, stops before Refunds, and drops
    // the blank lines in between.
    assert!(
        s.starts_with("Section: Retry policy  [design.md:L8-L15]\n\n## Retry policy\n"),
        "{s}"
    );
    assert!(
        s.contains("# not a heading") && s.ends_with("Max 30s."),
        "{s}"
    );
    assert!(!s.contains("Refunds"), "{s}");
}

#[test]
fn test_last_sections_run_to_end_of_file() {
    let d = fixture();
    assert!(read(&d, "Refunds").starts_with("Section: Refunds  [design.md:L18-L19]"));
    assert!(
        read(&d, "Payments").starts_with("Section: Payments  [design.md:L5-L19]\n\n# Payments")
    );
    assert!(!read(&d, "Payments").contains("ghp_"));
}

#[test]
fn test_edit_inside_a_section_after_indexing_is_returned_whole() {
    let d = fixture();
    let node = indexed(DOC, "design.md", "Retry policy", 0);
    write(
        &d,
        "design.md",
        &DOC.replace("Max 30s.", "Max 30s.\nJitter 10%.\nCap 5 retries."),
    );
    let s = read_section(&node, d.path(), 8000).unwrap();
    assert!(!s.contains("Note:") && s.ends_with("Cap 5 retries."), "{s}");
}

#[test]
fn test_heading_moved_by_an_edit_above_it_is_still_found() {
    let d = fixture();
    let node = indexed(DOC, "design.md", "Refunds", 0);
    write(
        &d,
        "design.md",
        &DOC.replace("Intro text.", "Intro text.\nmore\nmore"),
    );
    let s = read_section(&node, d.path(), 8000).unwrap();
    assert!(
        s.starts_with("Section: Refunds  [design.md:L20-L21]\nNote: The heading moved"),
        "{s}"
    );
    assert!(s.contains("\n\n## Refunds\n"), "{s}");
}

#[test]
fn test_removed_heading_is_refused() {
    let d = fixture();
    let node = indexed(DOC, "design.md", "Refunds", 0);
    write(&d, "design.md", "# Payments\n");
    let e = read_section(&node, d.path(), 8000).unwrap_err();
    assert!(e.contains("graphify update"), "{e}");
}

#[test]
fn test_truncates_at_max_chars() {
    let d = fixture();
    let s = read_section(&indexed(DOC, "design.md", "Payments", 0), d.path(), 10).unwrap();
    assert!(
        s.contains("Note: Truncated; read design.md lines 5-19"),
        "{s}"
    );
    assert!(s.ends_with("\n\n# Payments"), "{s:?}");
}

#[test]
fn test_secrets_in_a_section_are_redacted() {
    let d = TempDir::new();
    let src = "# Setup\nexport GH=ghp_abcdefghijklmnopqrstuvwxyz0123456789\n";
    write(&d, "x.md", src);
    let s = read_section(&indexed(src, "x.md", "Setup", 0), d.path(), 8000).unwrap();
    assert!(
        !s.contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789"),
        "{s}"
    );
}

#[test]
fn test_control_characters_are_stripped_but_tabs_kept() {
    let d = TempDir::new();
    let src = "# T\nok\x1b[31mred\tkept\n";
    write(&d, "x.md", src);
    let s = read_section(&indexed(src, "x.md", "T", 0), d.path(), 8000).unwrap();
    assert!(!s.contains('\x1b') && s.contains("\tkept"), "{s:?}");
}

#[test]
fn test_path_outside_the_project_is_refused() {
    let d = TempDir::new();
    std::fs::create_dir(d.join("proj")).unwrap();
    write(&d, "secret.md", "# s\nkey\n");
    let node = heading("../secret.md", "s", 1);
    let e = read_section(&node, &d.join("proj"), 8000).unwrap_err();
    assert!(e.contains("outside"), "{e}");
}

#[test]
fn test_code_node_is_refused() {
    let d = TempDir::new();
    let node = Node {
        label: "fn".to_string(),
        file_type: "code".to_string(),
        source_file: "x.py".to_string(),
        source_location: "L1".to_string(),
        ..Node::default()
    };
    let e = read_section(&node, d.path(), 8000).unwrap_err();
    assert!(e.contains("not a Markdown"), "{e}");
}

#[test]
fn test_same_titled_headings_after_an_edit_above_are_refused_not_guessed() {
    let d = TempDir::new();
    let src = "# A\n### Example\none\n# B\n### Example\ntwo\n";
    write(&d, "api.md", src);
    let second = indexed(src, "api.md", "Example", 1);
    write(&d, "api.md", &format!("new\nlines\n{src}"));
    let e = read_section(&second, d.path(), 8000).unwrap_err();
    assert!(e.contains("graphify update"), "{e}");
}

#[test]
fn test_every_extracted_heading_is_readable() {
    for text in [
        DOC.to_string(),
        "---\nnote: |\n  ```\n---\n# Hidden\nx\n".to_string(),
        "# Step\t1\nbody\n".to_string(),
        format!("# {}\nbody\n", "L".repeat(300)),
    ] {
        let d = TempDir::new();
        write(&d, "d.md", &text);
        for (line, _, title) in crate::extract::markdown_headings(&text) {
            let s = read_section(&heading("d.md", &title, line), d.path(), 8000).unwrap();
            assert!(!s.contains("Note:"), "{s}");
        }
    }
}

fn two_file_graph() -> query::Graph {
    let mut g = query::Graph::default();
    for f in ["README.md", "docs/api.md", "docs/openapi.md"] {
        g.nodes.push(heading(f, "Installation", 3));
    }
    reindex(g)
}

/// Rebuilds the id index the way `load` does (the test graphs are not read from disk).
fn reindex(g: query::Graph) -> query::Graph {
    let d = TempDir::new();
    let mut j = String::from("{\"nodes\":[");
    j.push_str(
        &g.nodes
            .iter()
            .map(|n| {
                format!(
                    "{{\"id\":\"{}\",\"label\":\"{}\",\"file_type\":\"{}\",\"source_file\":\"{}\",\"source_location\":\"{}\"}}",
                    n.id, n.label, n.file_type, n.source_file, n.source_location
                )
            })
            .collect::<Vec<_>>()
            .join(","),
    );
    j.push_str("],\"links\":[]}");
    write(&d, "g.json", &j);
    query::load(&d.join("g.json")).unwrap()
}

#[test]
fn test_path_scoped_query_picks_one_of_several_same_named_headings() {
    let g = two_file_graph();
    for (q, want) in [
        ("docs/api.md::Installation", "docs/api.md"),
        ("api.md::Installation", "docs/api.md"),
        ("README.md::Installation", "README.md"),
    ] {
        assert_eq!(resolve_section(&g, q).unwrap().source_file, want, "{q}");
    }
}

#[test]
fn test_bare_ambiguous_heading_points_at_the_path_scoped_form() {
    let e = resolve_section(&two_file_graph(), "Installation").unwrap_err();
    assert!(matches!(e, query::Error::Ambiguous(_)), "{e}");
}

#[test]
fn test_heading_wins_over_a_code_symbol_of_the_same_name() {
    let mut g = two_file_graph();
    let code = |id: &str, label: &str, file: &str| Node {
        id: id.to_string(),
        label: label.to_string(),
        file_type: "code".to_string(),
        source_file: file.to_string(),
        source_location: "L1".to_string(),
        ..Node::default()
    };
    g.nodes.push(code("cls", "Installation", "setup.py"));
    g.nodes.push(code("cfg", "Config", "x.py"));
    g.nodes.push(Node {
        id: "cfg_h".to_string(),
        ..heading("README.md", "Config", 9)
    });
    let g = reindex(g);
    assert_eq!(resolve_section(&g, "Config").unwrap().id, "cfg_h");
}

// ---- cycles -------------------------------------------------------------------------------

/// Upstream `_write_cycle_graph`: a.py <-> b.py and b.py -> c.py -> d.py -> b.py.
fn cycle_graph(edges: &[(&str, &str)]) -> query::Graph {
    let d = TempDir::new();
    let nodes: Vec<String> = ["a", "b", "c", "d"]
        .iter()
        .map(|n| format!("{{\"id\":\"{n}\",\"label\":\"{n}.py\",\"file_type\":\"code\",\"source_file\":\"{n}.py\"}}"))
        .collect();
    let links: Vec<String> = edges
        .iter()
        .map(|(s, t)| format!("{{\"source\":\"{s}\",\"target\":\"{t}\",\"relation\":\"imports_from\",\"confidence\":\"EXTRACTED\"}}"))
        .collect();
    let j = format!(
        "{{\"nodes\":[{}],\"links\":[{}]}}",
        nodes.join(","),
        links.join(",")
    );
    write(&d, "graph.json", &j);
    query::load(&d.join("graph.json")).unwrap()
}

const CYCLES: [(&str, &str); 5] = [("a", "b"), ("b", "a"), ("b", "c"), ("c", "d"), ("d", "b")];

#[test]
fn test_cycles_cli_text_output() {
    let out = cycles_report(&cycle_graph(&CYCLES), 5, 20, false).unwrap();
    assert_eq!(
        out,
        "Import cycles (2 found):\n  1. a.py -> b.py -> a.py (length 2)\n  2. b.py -> c.py -> d.py -> b.py (length 3)"
    );
}

#[test]
fn test_cycles_cli_empty_graph() {
    let out = cycles_report(&cycle_graph(&[("a", "b")]), 5, 20, false).unwrap();
    assert_eq!(out, "No circular import dependencies detected.");
}

#[test]
fn test_cycles_cli_max_length_and_top() {
    let g = cycle_graph(&CYCLES);
    let out = cycles_report(&g, 2, 20, false).unwrap();
    assert!(
        out.contains("Import cycles (1 found):") && out.contains("length 2"),
        "{out}"
    );
    assert!(!out.contains("length 3"), "{out}");
    let out = cycles_report(&g, 5, 1, false).unwrap();
    assert!(out.contains("Import cycles (1 found):"), "{out}");
}

#[test]
fn test_cycles_cli_json() {
    let out = cycles_report(&cycle_graph(&CYCLES), 5, 20, true).unwrap();
    assert!(
        out.starts_with(
            "[\n  {\n    \"cycle\": [\n      \"a.py\",\n      \"b.py\"\n    ],\n    \"length\": 2,\n    \"why\": \"circular dependency\"\n  },"
        ),
        "{out}"
    );
}

#[test]
fn test_cycles_cli_top_zero_returns_no_cycles() {
    let g = cycle_graph(&CYCLES);
    assert_eq!(
        cycles_report(&g, 5, 0, false).unwrap(),
        "No circular import dependencies detected."
    );
    assert_eq!(cycles_report(&g, 5, 0, true).unwrap(), "[]");
}

#[test]
fn test_cycles_cli_type_only_import_is_no_cycle() {
    let d = TempDir::new();
    let j = r#"{"nodes":[{"id":"a","label":"a.ts","source_file":"a.ts"},{"id":"b","label":"b.ts","source_file":"b.ts"}],
      "links":[{"source":"a","target":"b","relation":"imports_from"},{"source":"b","target":"a","relation":"imports_from","type_only":true}]}"#;
    write(&d, "graph.json", j);
    let g = query::load(&d.join("graph.json")).unwrap();
    assert_eq!(
        cycles_report(&g, 5, 20, false).unwrap(),
        "No circular import dependencies detected."
    );
}

#[test]
fn test_cycles_cli_rejects_invalid_bounds() {
    let run = |a: &[&str]| {
        let args: Vec<OsString> = a.iter().map(OsString::from).collect();
        cmd_cycles(&args, &mut Vec::new(), &mut Vec::new())
            .unwrap_err()
            .to_string()
    };
    assert!(run(&["--top", "-1"]).contains("--top must be >= 0"));
    assert!(run(&["--max-length", "0"]).contains("--max-length must be >= 1"));
    assert!(run(&["--max-length=x"]).contains("--max-length must be an integer"));
    // Upstream 0.9.131 #6050.
    for f in ["--top", "--max-length", "--graph"] {
        assert_eq!(run(&[f]), format!("{f} requires a value"));
    }
}

#[test]
fn test_relative_graph_path_roots_at_the_project() {
    assert_eq!(
        super::super::lookup::source_root("graphify-out/graph.json"),
        "."
    );
}

#[test]
fn test_markdown_extension_headings_are_sections() {
    // Every extension the extractor sends to the Markdown extractor is readable.
    for f in ["a.md", "a.mdx", "a.markdown", "a.skill"] {
        assert!(query::is_section_node(&heading(f, "x", 1)), "{f}");
    }
}

#[test]
fn test_two_file_cycle_listed_first_among_many_longer_cycles() {
    // Upstream test_import_cycles_shortest_first: a dense 4x4 ring (256 four-file cycles) plus a
    // two-file cycle whose files sort after it.
    let mut nodes = Vec::new();
    let mut links = Vec::new();
    let mut add = |n: &str| {
        nodes.push(format!(
            "{{\"id\":\"{n}\",\"label\":\"{n}\",\"file_type\":\"code\",\"source_file\":\"{n}\"}}"
        ))
    };
    let mut edge = |s: &str, t: &str| {
        links.push(format!(
            "{{\"source\":\"{s}\",\"target\":\"{t}\",\"relation\":\"imports_from\",\"confidence\":\"EXTRACTED\"}}"
        ))
    };
    for l in 0..4 {
        for i in 0..4 {
            add(&format!("pkg/l{l}_{i}.py"));
            for j in 0..4 {
                edge(
                    &format!("pkg/l{l}_{i}.py"),
                    &format!("pkg/l{}_{j}.py", (l + 1) % 4),
                );
            }
        }
    }
    for n in ["zz/a.py", "zz/b.py"] {
        add(n);
    }
    edge("zz/a.py", "zz/b.py");
    edge("zz/b.py", "zz/a.py");
    let d = TempDir::new();
    write(
        &d,
        "graph.json",
        &format!(
            "{{\"nodes\":[{}],\"links\":[{}]}}",
            nodes.join(","),
            links.join(",")
        ),
    );
    let g = query::load(&d.join("graph.json")).unwrap();
    let out = cycles_report(&g, 5, 20, false).unwrap();
    assert!(
        out.contains("1. zz/a.py -> zz/b.py -> zz/a.py (length 2)"),
        "{out}"
    );
}
