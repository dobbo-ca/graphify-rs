//! `export html`.

use std::fs;

use crate::export::{Html, html_from_json};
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
        let done = html_from_json(&p("graph.json"), &p("none"), &out, limit).unwrap();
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
