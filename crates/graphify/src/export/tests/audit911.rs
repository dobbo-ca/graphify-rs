//! #911: the export findings of the parity audit.

use std::collections::BTreeMap;
use std::fs;

use crate::export::{
    csv_from_json, dot_from_json, graphml_from_json, okf_from_json, prune_labels, wiki_from_json,
    wiki_gods,
};
use crate::testutil::TempDir;

/// The graph `text`, and the folder it is in.
fn graph(text: &str) -> (TempDir, std::path::PathBuf) {
    let d = TempDir::new();
    let json = d.write("graph.json", text.as_bytes());
    (d, json)
}

#[test]
fn wiki_god_nodes_count_parallel_links() {
    let (d, json) = graph(
        r#"{"multigraph":true,"nodes":[{"id":"a","label":"a()","source_file":"m.py"},
        {"id":"b","label":"b()","source_file":"m.py"}],
        "links":[{"source":"a","target":"b","relation":"calls"},
        {"source":"a","target":"b","relation":"references"}]}"#,
    );
    let gods = wiki_gods(&json, &d.join("none")).expect("gods");
    let got: Vec<_> = gods.iter().map(|g| (g.id.as_str(), g.degree)).collect();
    assert_eq!(got, [("a", 2), ("b", 2)]);
}

#[test]
fn okf_gives_every_node_its_own_file_and_removes_old_ones() {
    let (d, json) = graph(
        r#"{"nodes":[{"id":"index","label":null},{"id":"Foo.bar","label":"x"},
        {"id":"foo_bar","label":"y"},{"id":"???","label":"z","source_file":"a.py"}],"links":[]}"#,
    );
    let out = d.join("okf");
    okf_from_json(&json, &out).expect("okf");
    for f in [
        "index_2.md",
        "foo_bar.md",
        "foo_bar_2.md",
        "a_py/unnamed.md",
    ] {
        assert!(out.join(f).is_file(), "{f}");
    }
    let listing = fs::read_to_string(out.join("index.md")).expect("index");
    assert!(listing.contains("- [index](/index_2.md)"), "{listing}");

    fs::write(out.join("a_py/mine.txt"), "keep").expect("write");
    d.write("graph.json", br#"{"nodes":[{"id":"index","label":"i"}]}"#);
    okf_from_json(&json, &out).expect("okf");
    assert!(!out.join("foo_bar.md").exists());
    assert!(!out.join("a_py/unnamed.md").exists());
    assert!(!out.join("a_py/index.md").exists());
    assert!(out.join("a_py/mine.txt").is_file());
}

#[test]
fn a_scalar_of_another_type_and_direction_markers_are_read() {
    let (d, json) = graph(
        r#"{"nodes":[{"id":1,"label":404,"source_location":12,"community":"0"},
        {"id":"i","label":""}],
        "links":[{"source":1,"target":"i","_src":"i","_tgt":1,"relation":"calls",
        "confidence":"EXTRACTED","weight":"1"}]}"#,
    );
    let (nodes, edges) = (d.join("n.csv"), d.join("e.csv"));
    csv_from_json(&json, &nodes, &edges).expect("csv");
    let edges = fs::read_to_string(edges).expect("edges");
    // No score is an empty cell, and the arrow is the markers'.
    assert!(edges.contains("i,1,calls,EXTRACTED,\n"), "{edges}");

    dot_from_json(&json, &d.join("g.dot")).expect("dot");
    let dot = fs::read_to_string(d.join("g.dot")).expect("dot");
    assert!(dot.contains(r#""i" -> "1""#), "{dot}");
    assert!(dot.contains(r#""i" [label="i"]"#), "{dot}");

    let g = crate::query::load(&json).expect("load");
    assert_eq!(
        (g.links[0].source.as_str(), g.links[0].target.as_str()),
        ("i", "1")
    );
    assert_eq!(g.nodes[0].source_location, "12");
    assert_eq!(g.nodes[0].community, Some(0));
}

#[test]
fn graphml_keeps_numbers_beside_a_null_and_declares_link_only_nodes() {
    let (d, json) = graph(
        r#"{"nodes":[{"id":"a"}],"links":[{"source":"a","target":"ext","weight":2.5},
        {"source":"ext","target":"a","weight":null}]}"#,
    );
    let out = d.join("g.graphml");
    graphml_from_json(&json, &out).expect("graphml");
    let xml = fs::read_to_string(out).expect("read");
    assert!(xml.contains(r#"<node id="ext">"#), "{xml}");
    assert!(
        xml.contains(r#"<data key="e_weight_double">2.5</data>"#),
        "{xml}"
    );
    assert!(xml.contains(r#"id="e_weight_string""#), "{xml}");
}

#[test]
fn wiki_names_a_community_with_a_blank_label_by_number() {
    let (d, json) = graph(r#"{"nodes":[{"id":"a","community":0}],"links":[]}"#);
    let labels = d.write("labels.json", br#"{"0":null}"#);
    wiki_from_json(&json, &labels, &d.join("wiki"), &[]).expect("wiki");
    assert!(d.join("wiki/Community_0.md").is_file());
}

#[test]
fn a_changed_community_loses_its_name() {
    let d = TempDir::new();
    let labels = d.write("labels.json", br#"{"0":"Auth","1":"Billing"}"#);
    let sig = d.write("labels.json.sig", br#"{"0":"x","1":"y"}"#);
    let old: BTreeMap<String, i64> = [("auth", 0), ("bill", 1)]
        .map(|(n, c)| (n.to_string(), c))
        .into();
    let new = BTreeMap::from([(0, vec!["search".into()]), (1, vec!["bill".into()])]);
    assert_eq!(prune_labels(&labels, &old, &new).expect("prune"), 1);
    let left = fs::read_to_string(labels).expect("read");
    assert!(left.contains("Billing") && !left.contains("Auth"), "{left}");
    assert!(!fs::read_to_string(sig).expect("read").contains("\"0\""));
}

#[test]
fn a_name_follows_its_community_to_a_new_id() {
    let d = TempDir::new();
    let labels = d.write(
        "labels.json",
        br#"{"0":"Auth & <Co>","1":"Bill","2":"Cart"}"#,
    );
    let sig = d.write("labels.json.sig", br#"{"0":"a","1":"b","2":"c"}"#);
    let old: BTreeMap<String, i64> = [("auth", 0), ("bill", 1), ("cart", 2)]
        .map(|(n, c)| (n.to_string(), c))
        .into();
    let new = BTreeMap::from([(0, vec!["bill".into()]), (1, vec!["auth".into()])]);
    assert_eq!(prune_labels(&labels, &old, &new).expect("prune"), 1);
    assert_eq!(
        fs::read_to_string(&labels).expect("read"),
        "{\n  \"0\": \"Bill\",\n  \"1\": \"Auth & <Co>\"\n}\n"
    );
    // Upstream `community_member_sigs` of the new members.
    assert_eq!(
        fs::read_to_string(&sig).expect("read"),
        "{\n  \"0\": \"8f7144435bc58680\",\n  \"1\": \"50ec1980f25be550\"\n}\n"
    );
    // Every name dropped: the `.sig` empties too.
    let old = BTreeMap::from([("gone".to_string(), 0)]);
    assert_eq!(prune_labels(&labels, &old, &new).expect("prune"), 2);
    assert_eq!(fs::read_to_string(&sig).expect("read"), "{}\n");
}

#[test]
fn after_an_unclustered_graph_only_a_signature_keeps_a_name() {
    let d = TempDir::new();
    let labels = d.write("labels.json", br#"{"0":"Auth","1":"Billing"}"#);
    // Upstream `community_member_sigs({0: ["bill"]})`.
    let sig = d.write("labels.json.sig", br#"{"0":"x","1":"8f7144435bc58680"}"#);
    let new = BTreeMap::from([(0, vec!["search".into()]), (1, vec!["bill".into()])]);
    assert_eq!(
        prune_labels(&labels, &BTreeMap::new(), &new).expect("prune"),
        1
    );
    let left = fs::read_to_string(&labels).expect("read");
    assert!(
        left.contains(r#""1": "Billing""#) && !left.contains("Auth"),
        "{left}"
    );
    // No `.sig` and another count: none stays.
    fs::remove_file(sig).expect("remove");
    assert_eq!(
        prune_labels(&labels, &BTreeMap::new(), &new).expect("prune"),
        1
    );
}

#[test]
fn wiki_god_nodes_leave_out_method_stubs() {
    let (d, json) = graph(
        r#"{"nodes":[{"id":"s","label":"Server","source_file":"s.go"},
        {"id":"h","label":"Server.Handle()","source_file":"s.go"},
        {"id":"a","label":"A()","source_file":"s.go"}],
        "links":[{"source":"s","target":"h","relation":"method"},
        {"source":"a","target":"h","relation":"calls"}]}"#,
    );
    let gods = wiki_gods(&json, &d.join("none")).expect("gods");
    assert!(gods.iter().all(|g| g.id != "h"), "{:?}", gods.len());
}

#[test]
fn a_kept_name_gets_the_signature_of_its_members_now() {
    let d = TempDir::new();
    let labels = d.write("labels.json", br#"{"0":"Bill"}"#);
    let sig = d.write("labels.json.sig", br#"{"0":"stale"}"#);
    let old = BTreeMap::from([("bill".to_string(), 0)]);
    let new = BTreeMap::from([(0, vec!["bill".into()])]);
    assert_eq!(prune_labels(&labels, &old, &new).expect("prune"), 0);
    // Upstream `community_member_sigs({0: ["bill"]})`.
    assert_eq!(
        fs::read_to_string(&sig).expect("read"),
        "{\n  \"0\": \"8f7144435bc58680\"\n}\n"
    );
    assert_eq!(
        prune_labels(&labels, &BTreeMap::new(), &new).expect("prune"),
        0
    );
}
