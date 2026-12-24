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
    fs::write(p("wiki/stale.md"), "old").expect("write");
    fs::write(p("outside"), "keep").expect("write");
    symlink(p("outside"), p("wiki/unnamed.md")).expect("symlink");
    let gods = ["a", "b"].map(|id| GodNode {
        id: id.to_string(),
        label: if id == "a" { "../../x()" } else { ".." }.to_string(),
        degree: 1,
    });
    let run = |dir: &str| wiki_from_json(&p("graph.json"), &p("none"), &p(dir), &gods);
    assert_eq!(run("wiki").expect("wiki"), 4);
    let names = md_files(&p("wiki")).expect("read wiki");
    // `/` is `-`, leading dots go, and `index` is taken by the catalog.
    assert_eq!(
        names,
        [
            "-..-x.md",
            "-etc-index.md",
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
