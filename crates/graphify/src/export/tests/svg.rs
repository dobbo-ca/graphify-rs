//! `export svg`.

use std::fs;

use crate::export::svg_from_json;
use crate::testutil::TempDir;

#[test]
fn svg_escapes_names_and_repeats_itself() {
    let d = TempDir::new();
    let p = |n: &str| d.path().join(n);
    let bad = "</text><script>a&b</script>";
    fs::write(
        p("graph.json"),
        format!(
            r#"{{"nodes":[{{"id":"a","label":"{bad}","community":0,"community_name":"{bad}"}},
            {{"id":"b","label":"b","community":0}}],
            "links":[{{"source":"a","target":"b","confidence":"INFERRED"}}]}}"#
        ),
    )
    .unwrap();
    let draw = |name: &str| {
        svg_from_json(&p("graph.json"), &p("none"), &p(name)).unwrap();
        fs::read_to_string(p(name)).unwrap()
    };
    let svg = draw("one.svg");
    assert!(!svg.contains("<script"));
    // The node and the legend entry.
    assert_eq!(svg.matches("&lt;script&gt;a&amp;b").count(), 2);
    assert_eq!(svg.matches("<circle").count(), 2);
    assert!(svg.contains("stroke-dasharray") && !svg.contains("NaN"));
    assert_eq!(svg, draw("two.svg"));
}
