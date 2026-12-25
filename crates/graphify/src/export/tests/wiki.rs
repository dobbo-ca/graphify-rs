//! `export wiki`.

use std::fs;
use std::os::unix::fs::symlink;

use crate::analyze::GodNode;
use crate::export::{md_files, wiki_from_json};
use crate::testutil::TempDir;

#[test]
fn wiki_labels_stay_inside_the_wiki_folder() {
    let d = TempDir::new();
    let p = |n: &str| d.path().join(n);
    fs::write(
        p("graph.json"),
        r#"{"nodes":[{"id":"a","label":"../../x()","community":0,"community_name":"/etc/index"},
        {"id":"b","label":"..","community":1,"community_name":"Index"}],
        "links":[{"source":"a","target":"b","relation":"calls","confidence":"EXTRACTED"}]}"#,
    )
    .expect("write graph.json");
    fs::create_dir(p("wiki")).expect("mkdir");
    let stale =
        "old\n\n---\n\n*Part of the graphify knowledge wiki. See [index](index.md) to navigate.*";
    fs::write(p("wiki/stale.md"), stale).expect("write");
    fs::write(p("wiki/Home.md"), "mine").expect("write");
    fs::write(p("outside"), "keep").expect("write");
    symlink(p("outside"), p("wiki/unnamed.md")).expect("symlink");
    let gods = ["a", "b"].map(|id| GodNode {
        id: id.to_string(),
        label: if id == "a" { "../../x()" } else { ".." }.to_string(),
        degree: 1,
    });
    let run = |dir: &str| wiki_from_json(&p("graph.json"), &p("none"), &p(dir), &gods);
    // The link at a page name is not a page graphify wrote.
    assert_eq!(
        run("wiki").expect("wiki"),
        (3, vec!["unnamed.md".to_string()])
    );
    let names = md_files(&p("wiki")).expect("read wiki");
    // `/` is `-`, leading dots go, and `index` is taken by the catalog.
    assert_eq!(
        names,
        [
            "-..-x.md",
            "-etc-index.md",
            "Home.md",
            "Index_2.md",
            "index.md",
            "unnamed.md"
        ]
    );
    assert_eq!(fs::read_to_string(p("outside")).expect("read"), "keep");
    let a = fs::read_to_string(p("wiki/-etc-index.md")).expect("read");
    assert!(
        a.contains("- [Index](Index_2.md) (1 shared connections)"),
        "{a}"
    );

    symlink(p("wiki"), p("linked")).expect("symlink");
    assert!(run("linked").is_err());
}

#[test]
fn wiki_labels_are_text_and_page_names_differ_in_any_normal_form() {
    let d = TempDir::new();
    let p = |n: &str| d.path().join(n);
    // Composed and decomposed: one file name on APFS.
    fs::write(
        p("graph.json"),
        r#"{"nodes":[{"id":"a","label":"<img src=x> \\[d](u)","community":0,"community_name":"Caf\u00e9"},
        {"id":"b","label":"b","community":1,"community_name":"Cafe\u0301"}],"links":[]}"#,
    )
    .expect("write graph.json");
    let run = wiki_from_json(&p("graph.json"), &p("none"), &p("wiki"), &[]).expect("wiki");
    assert_eq!(run, (2, Vec::new()));
    let names = md_files(&p("wiki")).expect("read wiki");
    assert_eq!(names.len(), 3, "{names:?}");
    assert!(names.contains(&"Cafe\u{301}_2.md".to_string()), "{names:?}");
    let a = fs::read_to_string(p("wiki/Caf\u{e9}.md")).expect("read");
    assert!(a.contains(r"- **\<img src=x> \\\[d\](u)**"), "{a}");
}

/// Upstream #6149: a node with a `null` label has a link that can be seen.
#[test]
fn wiki_names_a_node_without_a_label() {
    let d = TempDir::new();
    let p = |n: &str| d.path().join(n);
    fs::write(
        p("graph.json"),
        r#"{"nodes":[{"id":"c","label":null,"community":0}],"links":[]}"#,
    )
    .expect("write graph.json");
    let gods = [GodNode {
        id: "c".to_string(),
        label: String::new(),
        degree: 1,
    }];
    wiki_from_json(&p("graph.json"), &p("none"), &p("wiki"), &gods).expect("wiki");
    let index = fs::read_to_string(p("wiki/index.md")).expect("read");
    assert!(
        index.contains("- [unnamed](unnamed.md) — 1 connections"),
        "{index}"
    );
}
