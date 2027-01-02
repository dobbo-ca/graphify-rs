//! `export html`.

use std::fs;

use super::to_json_at;
use crate::export::{Html, html_from_graph, html_from_json};
use crate::model::{Edge, Graph, Node, Relation};
use crate::testutil::TempDir;

#[test]
fn html_keeps_hostile_names_out_of_the_markup() {
    let d = TempDir::new();
    let p = |n: &str| d.path().join(n);
    let bad = "</script><img src=x onerror=alert(1)><!--@@edges@@";
    fs::write(
        p("graph.json"),
        format!(
            r#"{{"nodes":[{{"id":"{bad}","label":"{bad}","community":0,"community_name":"{bad}","source_file":"{bad}","file_type":"{bad}"}},
            {{"id":"b","label":"b","community":1}}],
            "links":[{{"source":"{bad}","target":"b","relation":"{bad}","confidence":"{bad}"}}],
            "hyperedges":[{{"id":"{bad}","label":"{bad}","nodes":["{bad}","b"]}}]}}"#
        ),
    )
    .unwrap();
    let out = p("graph.html");
    let page = |limit| {
        let done = html_from_json(&p("graph.json"), &p("none"), &out, limit, None).unwrap();
        (done, fs::read_to_string(&out).unwrap())
    };
    for (limit, want) in [
        (5000, Html::Full),
        (1, Html::Aggregated { nodes: 2, edges: 1 }),
    ] {
        let (done, html) = page(limit);
        assert_eq!(done, want);
        assert!(!html.contains("<img") && !html.contains("<!--"));
        assert_eq!(html.matches("</script>").count(), 4);
        // The legend label goes to `innerHTML`: escaped before it is JSON.
        assert!(html.contains(r"\u0026lt;/script"));
    }
}

/// The overlay that `reflect` writes beside graph.json rings its nodes; the others stay as they
/// are.
#[test]
fn html_marks_the_nodes_with_a_lesson() {
    let d = TempDir::new();
    let p = |n: &str| d.path().join(n);
    fs::write(
        p("graph.json"),
        r#"{"nodes":[{"id":"a","label":"a"},{"id":"b","label":"b"},{"id":"c","label":"c"},{"id":"d","label":"d"}],"links":[]}"#,
    )
    .unwrap();
    let page = || {
        html_from_json(&p("graph.json"), &p("none"), &p("graph.html"), 5000, None).unwrap();
        let html = fs::read_to_string(p("graph.html")).unwrap();
        let line = html.lines().find(|l| l.starts_with("const RAW_NODES = "));
        line.unwrap().to_string()
    };
    assert!(!page().contains("learning"));
    fs::write(
        p(".graphify_learning.json"),
        r#"{"nodes":{"a":{"status":"preferred","uses":3,"score":2},
"b":{"status":"contested","uses":1,"neg":2,"source_file":"gone.py"},
"c":{"status":"tentative","uses":1}}}"#,
    )
    .unwrap();
    let nodes = page();
    for want in [
        r#""title":"a\nLesson: preferred source (3 useful, score=2.0)""#,
        r##""border":"#22c55e""##,
        r#""title":"b\nLesson: contested (useful 1 / dead-end 2) [code changed — re-verify]""#,
        r##""border":"#9ca3af""##,
        r#""shapeProperties":{"borderDashes":[4,4]}"#,
        r#""title":"c\nLesson: tentative (1 useful)""#,
        r#""title":"d""#,
    ] {
        assert!(nodes.contains(want), "{want} not in {nodes}");
    }
    assert_eq!(nodes.matches(r#""borderWidth":3"#).count(), 2, "{nodes}");
}

/// Upstream `test_html_theme.py` (#5788, #6073): the Hulls box and the legend groups.
#[test]
fn html_hulls_toggle_and_legend_groups() {
    let d = TempDir::new();
    let p = |n: &str| d.path().join(n);
    let page = |hyperedges: usize, hulls| {
        let h = vec![r#"{"id":"h","label":"H","nodes":["a","b"]}"#; hyperedges].join(",");
        let g = format!(
            r#"{{"nodes":[{{"id":"a","community":0}},{{"id":"b","community":1}}],"links":[],"hyperedges":[{h}]}}"#
        );
        fs::write(p("graph.json"), g).unwrap();
        html_from_json(&p("graph.json"), &p("none"), &p("o.html"), 5000, hulls).unwrap();
        fs::read_to_string(p("o.html")).unwrap()
    };
    let on = r#"id="hulls-cb" checked onchange="toggleHulls(this.checked)""#;
    let off = r#"id="hulls-cb" onchange="toggleHulls(this.checked)""#;
    for (n, hulls, control, show) in [
        (1, None, on, "true"),
        (1, Some(false), off, "false"),
        (500, None, off, "false"),
        (500, Some(true), on, "true"),
    ] {
        let html = page(n, hulls);
        assert!(html.contains(control), "{n} {hulls:?}");
        assert!(html.contains(&format!("let showHulls = {show};")));
    }
    let html = page(0, None);
    assert!(!html.contains(r#"id="hulls-cb""#) && !html.contains("@@"));
    assert!(html.contains("enableLegendGrouping(legendEl, toggleAllCommunities);"));
    assert!(html.contains(r"label.split(/\s+/, 2)"));
}

/// D-1321: over 5000 nodes within a higher limit the page is the Canvas one. No string of the
/// graph is markup in it, and its script asks nothing of a network and parses no HTML.
#[test]
fn a_large_graph_within_the_limit_is_a_canvas_page() {
    let d = TempDir::new();
    let p = |n: &str| d.path().join(n);
    let bad = "</script><img src=x onerror=alert(1)><!--@@payload@@";
    let mut nodes: Vec<String> = (0..5000)
        .map(|i| format!(r#"{{"id":"n{i}","label":"n{i}","community":{}}}"#, i % 3))
        .collect();
    nodes.push(format!(
        r#"{{"id":"{bad}","label":"{bad}","community":0,"community_name":"{bad}","source_file":"{bad}","file_type":"{bad}"}}"#
    ));
    fs::write(
        p("graph.json"),
        format!(
            r#"{{"nodes":[{}],"links":[{{"source":"{bad}","target":"n1","relation":"{bad}","confidence":"{bad}"}}],
            "hyperedges":[{{"id":"h","label":"{bad}","nodes":["{bad}","n1"]}}]}}"#,
            nodes.join(",")
        ),
    )
    .unwrap();
    let out = p("graph.html");
    let page = |limit| {
        let done = html_from_json(&p("graph.json"), &p("none"), &out, limit, None).unwrap();
        (done, fs::read_to_string(&out).unwrap())
    };
    let (done, html) = page(6000);
    assert_eq!(done, Html::Full);
    assert!(html.contains(r#"data-graphify-node-limit="6000""#));
    assert!(html.contains("5,001 nodes &middot; 1 edges &middot; 3 communities"));
    assert!(!html.contains("<img") && !html.contains("<!--"));
    assert_eq!(html.matches("</script>").count(), 4);
    assert!(html.contains(r"\u003c/script\u003e"));
    for no in [
        "innerHTML",
        "outerHTML",
        "insertAdjacent",
        "document.write",
        "eval(",
        "fetch(",
        "XMLHttpRequest",
        "WebSocket",
        "sendBeacon",
        "http://",
        "https://",
    ] {
        assert!(!crate::export::HTML_LARGE_PAGE.contains(no), "{no}");
    }

    // The same graph at the default limit shows communities.
    let (done, html) = page(5000);
    assert!(matches!(done, Html::Aggregated { nodes: 3, .. }));
    assert!(html.contains("vis-network"));
}

/// Upstream: over the limit with more than 5000 communities within it, the graph of the
/// communities is the Canvas page. `hulls` off leaves its hyperedges out, as on any Canvas page.
#[test]
fn many_communities_within_the_limit_are_a_canvas_page() {
    let d = TempDir::new();
    let p = |n: &str| d.path().join(n);
    let nodes: Vec<String> = (0..10_002)
        .map(|i| format!(r#"{{"id":"n{i}","label":"n{i}","community":{}}}"#, i / 2))
        .collect();
    fs::write(
        p("graph.json"),
        format!(
            r#"{{"nodes":[{}],"links":[{{"source":"n0","target":"n2","relation":"calls"}}],
            "hyperedges":[{{"id":"h","label":"flow","nodes":["n0","n2","n4"]}}]}}"#,
            nodes.join(",")
        ),
    )
    .unwrap();
    let out = p("graph.html");
    let make = |limit, hulls| html_from_json(&p("graph.json"), &p("none"), &out, limit, hulls);
    assert!(make(5000, None).is_err());
    let want = Html::Aggregated {
        nodes: 5001,
        edges: 1,
    };
    assert_eq!(make(8000, None).unwrap(), want);
    let page = fs::read_to_string(&out).unwrap();
    assert!(page.contains("5,001 nodes &middot; 1 edges &middot; 5,001 communities"));
    assert!(page.contains(r#""count":2"#) && page.contains(r#""label":"flow""#));
    make(8000, Some(false)).unwrap();
    let page = fs::read_to_string(&out).unwrap();
    assert!(page.contains(r#""hyperedges":[]"#) && !page.contains(r#""label":"flow""#));
    // The same for the graph itself.
    make(20_000, Some(false)).unwrap();
    let page = fs::read_to_string(&out).unwrap();
    assert!(page.contains("10,002 nodes") && page.contains(r#""hyperedges":[]"#));
}

/// The script rings a stale lesson grey and dashed, and draws every hyperedge the page holds.
#[test]
fn the_canvas_script_marks_stale_lessons_and_draws_every_hyperedge() {
    let page = crate::export::HTML_LARGE_PAGE;
    assert!(page.contains("if (pass !== ((code & 4) ? 2 : status - 1)) continue;"));
    assert!(page.contains("'#9ca3af'][pass]") && page.contains("pass === 2 ? [4, 4] : []"));
    assert!(page.contains("h < meta.hyperedges.length; h++"));
}

/// A build draws the community page from its graph, not from the graph.json it wrote: the same
/// bytes, with names from the hubs or from the labels file.
#[test]
fn html_from_the_graph_is_the_page_from_graph_json() {
    let d = TempDir::new();
    let p = |n: &str| d.path().join(n);
    let mut g = Graph::new();
    // "" is the id of a file like `_.md`: its node counts, its links do not.
    for id in ["a", "b", "c", "d", "lone", ""] {
        g.add_node(Node {
            id: id.into(),
            label: format!("<{id}>\u{2028}").into(),
            file_type: "code".into(),
            ..Node::default()
        });
    }
    // Two links of one pair, one each way; one inside a community; one to no community.
    for (a, b) in [
        ("a", "c"),
        ("c", "a"),
        ("a", "b"),
        ("d", "b"),
        ("d", "lone"),
        ("", "c"),
        ("d", ""),
    ] {
        g.add_edge(Edge {
            source: a.into(),
            target: b.into(),
            relation: Relation::CALLS,
            ..Edge::default()
        });
    }
    let h = r#"{"id":"h","relation":"both_of","nodes":["a","d"]}"#;
    let e = r#"{"id":"e","label":"","nodes":["","d"]}"#;
    g.set_hyperedges(
        [h, e]
            .map(|h| gostd::json::unmarshal(h.as_bytes()).unwrap())
            .into(),
    );
    let communities = [
        (0, vec!["a".into(), "b".into(), "".into()]),
        (1, vec!["c".into(), "d".into()]),
    ]
    .into();
    to_json_at(&g, &communities, &p("graph.json"), "", true).unwrap();
    let labels = p("labels.json");
    for file in [None, Some(r#"{"0":"Zero <0>","1":""}"#)] {
        if let Some(text) = file {
            fs::write(&labels, text).unwrap();
        }
        let json = html_from_json(&p("graph.json"), &labels, &p("a.html"), 2, None).unwrap();
        let mem = html_from_graph(
            &g,
            &communities,
            &p("graph.json"),
            &labels,
            &p("b.html"),
            2,
            None,
        );
        assert_eq!(mem.unwrap().unwrap(), json);
        assert_eq!(json, Html::Aggregated { nodes: 2, edges: 1 });
        let page = |n| {
            fs::read_to_string(p(n))
                .unwrap()
                .replace("a.html", "b.html")
        };
        assert_eq!(page("b.html"), page("a.html"));
    }
    // Within the limit the page draws the nodes: graph.json gives it.
    let full = html_from_graph(
        &g,
        &communities,
        &p("graph.json"),
        &labels,
        &p("b.html"),
        6,
        None,
    );
    assert!(full.is_none());
}
