//! `export obsidian`.

use std::fs;

use crate::export::obsidian_from_json;
use crate::testutil::TempDir;

#[test]
fn obsidian_keeps_the_users_files_and_stays_in_the_vault() {
    let d = TempDir::new();
    let p = |n: &str| d.path().join(n);
    let graph = |second: &str| {
        fs::write(
            p("graph.json"),
            format!(
                r#"{{"nodes":[{{"id":"a","label":"../../x","community":0}},{{"id":"b","label":"{second}","community":0}}],
                "links":[{{"source":"a","target":"b","relation":"calls"}}]}}"#
            ),
        )
        .expect("write graph.json");
    };
    let run = || obsidian_from_json(&p("graph.json"), &p("none"), &p("vault"), false);
    fs::create_dir(p("vault")).expect("mkdir");
    fs::write(p("vault/Mine.md"), "mine").expect("write");
    fs::write(p("outside"), "keep").expect("write");
    graph("Mine");
    let first = run().expect("export");
    assert_eq!(
        (first.notes, first.skipped),
        (2, vec!["Mine.md".to_string()])
    );
    assert_eq!(
        fs::read_to_string(p("vault/Mine.md")).expect("read"),
        "mine"
    );
    // `../../x` loses its separators, then its leading dots.
    let note = fs::read_to_string(p("vault/dot-x.md")).expect("note");
    assert!(
        note.contains("# ../../x\n\n## Connections\n- [[Mine]] - `calls` [EXTRACTED]\n"),
        "{note}"
    );

    // A manifest naming a file outside the vault removes nothing; a stale note goes.
    fs::write(
        p("vault/.graphify_obsidian_manifest.json"),
        r#"{"files":["../outside","dot-x.md","old.md"]}"#,
    )
    .expect("write");
    fs::write(p("vault/old.md"), "old").expect("write");
    graph("Other");
    run().expect("export again");
    assert!(p("outside").exists() && p("vault/Mine.md").exists());
    assert!(p("vault/Other.md").exists() && !p("vault/old.md").exists());
    let canvas = fs::read_to_string(p("vault/graph.canvas")).expect("canvas");
    assert!(canvas.contains(r#""file": "dot-x.md""#), "{canvas}");
}
