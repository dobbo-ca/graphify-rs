//! `export callflow-html`.

use std::fs;

use crate::export::{CallflowOptions, callflow_from_json};
use crate::testutil::TempDir;

#[test]
fn callflow_escapes_every_name_and_reads_the_whole_graph() {
    let d = TempDir::new();
    let p = |n: &str| d.path().join(n);
    let bad = "x\\n</div></script><img src=x onerror=alert(1)>--->&lt;b%%{init}@@body@@";
    fs::write(
        p("graph.json"),
        format!(
            r#"{{"built_at_commit":"{bad}","graph":{{"project_name":"{bad}"}},
            "nodes":[{{"id":"{bad}","label":"{bad}","community":0,"source_file":"{bad}","file_type":"{bad}"}},
            {{"id":"b","label":"Callee","community":1}}],
            "links":[{{"source":"b","target":"{bad}","_src":"{bad}","_tgt":"b","relation":"calls","confidence":"{bad}"}},
            {{"source":"{bad}","target":"{bad}","relation":"{bad}"}}],
            "hyperedges":[{{"id":"{bad}","label":"{bad}","relation":"{bad}","nodes":["{bad}","b"]}}]}}"#
        ),
    )
    .unwrap();
    fs::write(p("labels.json"), format!(r#"{{"0":"{bad}"}}"#)).unwrap();
    fs::write(p("GRAPH_REPORT.md"), "## Summary\n- <img src=r>\n").unwrap();
    let o = CallflowOptions {
        lang: "\"><img>".to_string(),
        ..CallflowOptions::default()
    };
    let done = callflow_from_json(&p("graph.json"), &p("labels.json"), d.path(), &o).unwrap();
    assert!(done.path.starts_with(d.path()));
    let html = fs::read_to_string(&done.path).unwrap();
    assert!(!html.contains("<img") && !html.contains("<!--"), "{html}");
    assert_eq!(html.matches("</script>").count(), 2);
    assert!(html.contains("&lt;img src=x"));
    // A label cannot open a Mermaid directive, and an entity in it is not decoded to markup.
    for diagram in html.split("<div class=\"mermaid\">").skip(1) {
        let diagram = &diagram[..diagram.find("</div>").unwrap()];
        assert_eq!(diagram.matches("%%{").count(), 1, "{diagram}");
        assert!(!diagram.contains("&lt;"));
    }
    assert!(html.contains("＆lt;b"));
    // `b` is called from another section, in the direction `_src`/`_tgt` give.
    let row = &html[html.find("<td><code>Callee</code><br>").unwrap()..];
    assert!(row[..row.find("</tr>").unwrap()].contains("No direct outbound edge"));
    assert!(!row[..row.find("</tr>").unwrap()].contains("External entry"));
    assert_eq!((done.diagrams, done.tables), (3, 2));
}

#[test]
fn callflow_names_sections_by_community_name_without_a_labels_file() {
    let d = TempDir::new();
    let p = |n: &str| d.path().join(n);
    fs::write(
        p("graph.json"),
        r#"{"nodes":[{"id":"a","label":"Alpha","community":0,"community_name":"InvoiceLedger"},
        {"id":"b","label":"Beta","community":1,"community_name":"Warehouse"}],
        "links":[{"source":"a","target":"b","relation":"calls"}]}"#,
    )
    .unwrap();
    let o = CallflowOptions::default();
    let done = callflow_from_json(&p("graph.json"), &p("labels.json"), d.path(), &o).unwrap();
    let html = fs::read_to_string(&done.path).unwrap();
    assert!(
        html.contains("InvoiceLedger") && html.contains("Warehouse"),
        "{html}"
    );
}

#[test]
fn callflow_keeps_a_community_named_overview() {
    let d = TempDir::new();
    let p = |n: &str| d.path().join(n);
    fs::write(
        p("graph.json"),
        r#"{"nodes":[{"id":"a","label":"Overview","community":0,"community_name":"Overview"},
        {"id":"b","label":"Beta","community":1,"community_name":"Warehouse"}],
        "links":[{"source":"a","target":"b","relation":"calls"}]}"#,
    )
    .unwrap();
    let o = CallflowOptions::default();
    let done = callflow_from_json(&p("graph.json"), &p("labels.json"), d.path(), &o).unwrap();
    let html = fs::read_to_string(&done.path).unwrap();
    assert_eq!(done.tables, 2);
    // Upstream #6096: Mermaid refuses a diagram over 50000 characters by default.
    assert!(html.contains("maxTextSize: 250000,"));
    assert!(html.contains("\"maxTextSize\": 250000, "));
    assert!(
        html.contains("<td><code>Overview</code><br>") && html.contains("Architecture Overview"),
        "{html}"
    );
}
