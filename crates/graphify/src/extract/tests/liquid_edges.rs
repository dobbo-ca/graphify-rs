//! D-483: a setting or metafield used on many lines gives one edge per definition.

use crate::extract::liquid::{extract_in_theme, theme_of};
use crate::extract::xaml::Scan;
use crate::model::Relation;
use crate::testutil::TempDir;

#[test]
fn repeated_uses_give_one_edge_per_definition() {
    let root = TempDir::new();
    root.write("layout/theme.liquid", b"");
    root.write(
        ".shopify/metafields.json",
        br#"{"product":[{"namespace":"a","key":"b"}],"shop":[{"namespace":"a","key":"b"}]}"#,
    );
    let mut section = "{{ block.settings.x }} {{ item.metafields.a.b }}\n".repeat(3);
    section += r#"{% schema %}{"blocks":[
        {"type":"one","name":"One","settings":[{"type":"text","id":"x"}]},
        {"type":"two","name":"Two","settings":[{"type":"text","id":"x"}]}]}{% endschema %}"#;
    root.write("sections/s.liquid", section.as_bytes());

    let rel = "sections/s.liquid";
    let theme = theme_of(&Scan::new(root.path(), &[]), rel).expect("theme");
    let r = extract_in_theme(theme, rel, section.as_bytes()).expect("extract");
    let mut edges: Vec<(&str, &str)> = r
        .edges
        .iter()
        .filter(|e| e.relation == Relation::REFERENCES)
        .filter(|e| e.target.contains("setting") || e.target.contains("metafield_def"))
        .map(|e| (&*e.source, &*e.target))
        .collect();
    let all = edges.len();
    edges.sort();
    edges.dedup();
    // Two block settings and two metafield owners, on three lines each.
    assert_eq!((all, edges.len()), (4, 4), "{edges:?}");
}

#[test]
fn metafield_keys_that_fold_to_one_id_keep_every_definition() {
    let root = TempDir::new();
    root.write("layout/theme.liquid", b"");
    root.write(
        ".shopify/metafields.json",
        br#"{"product":[{"namespace":"a","key":"b-c"}],"shop":[{"namespace":"a","key":"b_c"}]}"#,
    );
    let rel = "sections/s.liquid";
    let section = "{{ item.metafields['a']['b-c'] }} {{ item.metafields['a']['b_c'] }}\n";
    root.write(rel, section.as_bytes());

    let theme = theme_of(&Scan::new(root.path(), &[]), rel).expect("theme");
    let r = extract_in_theme(theme, rel, section.as_bytes()).expect("extract");
    let definitions = r
        .edges
        .iter()
        .filter(|e| e.target.contains("metafield_def"))
        .count();
    assert_eq!(definitions, 2, "{:?}", r.edges);
}
