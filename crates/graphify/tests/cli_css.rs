//! D-480: `.css` selectors of a Shopify theme, through the binary.

mod common;

use common::{TempDir, ok_in, s};

const CSS: &str = "/* .no */\n.card:not(.a_b) #main, .a-b .w\\:1\\/2 > my-card::before,\n\
a[href$=\".png\"]:nth-child(2n of .skip) { content: \".no{\"; margin: .5em }\n\
@media (min-width: 1px) { .card { color: #fff } }\n";

fn graph(root: &TempDir) -> String {
    ok_in(root.path(), &["build", s(root.path())], &[]);
    std::fs::read_to_string(root.path().join("graphify-out/graph.json")).expect("graph.json")
}

#[test]
fn css_selectors_only_inside_a_shopify_theme() {
    let root = TempDir::new();
    root.write("assets/base.css", CSS);
    root.write(
        "assets/app.js",
        "import './base.css';\nimport './Main.CSS';\nexport const a = 1;\n",
    );
    root.write("assets/Main.CSS", ".upper {}\n");
    let out = graph(&root);
    assert!(
        !out.contains(".card") && !out.contains("\"base.css\""),
        "{out}"
    );
    assert!(out.contains("ref_base_css"), "{out}");
    assert!(out.contains("ref_main_css"), "{out}");

    // The theme marker alone re-extracts the cached stylesheet.
    root.write("layout/theme.liquid", "");
    let out = graph(&root);
    for label in [
        "base.css", ".card", ".a_b", "#main", ".a-b", ".w:1/2", "my-card",
    ] {
        assert!(out.contains(&format!("\"{label}\"")), "{label}: {out}");
    }
    for label in [".no", ".skip", ".png", ".5em", "#fff"] {
        assert!(!out.contains(&format!("\"{label}\"")), "{label}: {out}");
    }
    assert!(!out.contains("ref_base_css"), "{out}");
}

#[test]
fn css_decodes_newlines_and_cp1252_as_upstream() {
    let root = TempDir::new();
    root.write("layout/theme.liquid", "");
    // A CRLF string continuation, lone-CR lines, and bytes 0x8A and 0x9E of cp1252.
    root.write(
        "assets/crlf.css",
        "a { content: \"x\\\r\n .fake { }\"; }\r\n.real { }\r\n",
    );
    root.write("assets/cr.css", ".p{}\r.q{}\r.lone{}");
    std::fs::write(
        root.path().join("assets/cp.css"),
        b".ko\x8aik {}\n.ko\x9eik {}\n",
    )
    .expect("cp.css");
    let out = graph(&root);
    assert!(!out.contains("\".fake\""), "{out}");
    for label in [".real", ".lone", ".koŠik", ".kožik"] {
        assert!(out.contains(&format!("\"{label}\"")), "{label}: {out}");
    }
    let lone = out
        .split('{')
        .find(|o| o.contains("\".lone\"") && o.contains("source_location"))
        .expect(".lone");
    assert!(lone.contains("\"L3\""), "{lone}");
}

#[test]
fn css_update_after_the_theme_marker_is_removed() {
    let root = TempDir::new();
    root.write("layout/theme.liquid", "");
    root.write("assets/base.css", CSS);
    assert!(graph(&root).contains("\".card\""));
    std::fs::remove_file(root.path().join("layout/theme.liquid")).expect("remove");
    ok_in(root.path(), &["update", s(root.path())], &[]);
    let out = std::fs::read_to_string(root.path().join("graphify-out/graph.json")).expect("graph");
    assert!(!out.contains("\".card\""), "{out}");
}

#[test]
fn css_update_sees_a_marker_the_walk_does_not_list() {
    for (scan, ignore) in [("", "layout/\n"), ("", "*.liquid\n"), ("assets", "")] {
        let root = TempDir::new();
        root.write("layout/theme.liquid", "");
        root.write("assets/base.css", CSS);
        root.write(".graphifyignore", ignore);
        let scan = root.path().join(scan);
        let update = || {
            let env = [("GRAPHIFY_MTIME_GRANULARITY_MS", "0")];
            ok_in(&scan, &["update", s(&scan)], &env);
            std::fs::read_to_string(scan.join("graphify-out/graph.json")).expect("graph")
        };
        update();
        assert!(update().contains("\".card\""), "{ignore}");
        let layout = root.path().join("layout");
        std::fs::rename(layout.join("theme.liquid"), layout.join("x.liquid")).expect("rename");
        let out = update();
        assert!(!out.contains("\".card\""), "{ignore}: {out}");
    }
}
