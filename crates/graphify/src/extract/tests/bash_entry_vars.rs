//! D-184: upstream graphify 0.9.126 `extractors/bash.py:389-393` (entry node) and `:944-960`
//! (declaration variables).

use crate::extract::{file, kinds, resolve};
use crate::model::Extraction;
use crate::testutil::TempDir;

fn extract_one(rel: &str, src: &str) -> Extraction {
    kinds::register_kinds();
    let root = TempDir::new();
    root.write(rel, src.as_bytes());
    let r = file(root.path(), rel).unwrap_or_else(|e| panic!("File({rel}): {e}"));
    resolve(&[r], &[rel.to_string()], 1)
}

fn loc(ext: &Extraction, label: &str) -> Vec<String> {
    ext.nodes
        .iter()
        .filter(|n| n.label == label)
        .map(|n| n.source_location.to_string())
        .collect()
}

#[test]
fn test_entry_node_labelled_script() {
    let ext = extract_one("bench/build.sh", "#!/bin/bash\necho hi\n");
    assert_eq!(loc(&ext, "build.sh script"), ["L1"]);
    assert_eq!(loc(&ext, "build.sh"), ["L1"]);
    let hook = extract_one("hooks/post-checkout", "#!/bin/sh\necho hi\n");
    assert_eq!(loc(&hook, "post-checkout script"), ["L1"]);
}

#[test]
fn test_declaration_variables_top_level_only() {
    let src = "#!/bin/bash\nA=1\nexport B=2 C=3\nreadonly R=1\ndeclare -x D=1\ndeclare E\nexport F\n\
               f() {\n  export IN=1\n}\nif true; then export N=1; fi\n";
    let ext = extract_one("s.sh", src);
    for (name, l) in [("B", "L3"), ("C", "L3"), ("R", "L4"), ("D", "L5")] {
        assert_eq!(loc(&ext, name), [l], "{name}");
    }
    for name in ["A", "E", "F", "IN", "N"] {
        assert!(loc(&ext, name).is_empty(), "{name} is not a node");
    }
}

#[test]
fn test_declaration_variable_duplicate_keeps_first() {
    let ext = extract_one("s.sh", "#!/bin/bash\nexport A=1\nexport A=2\n");
    assert_eq!(loc(&ext, "A"), ["L2"]);
}

#[test]
fn test_entry_node_line_is_one_with_leading_blank_lines() {
    for src in [
        "\n\n\n# c\nexport LATE=1\n",
        "\n\n",
        "\n#!/bin/bash\nexport V=1\n",
    ] {
        let ext = extract_one("b.sh", src);
        assert_eq!(loc(&ext, "b.sh script"), ["L1"], "{src:?}");
        let e = ext
            .edges
            .iter()
            .find(|e| e.target.ends_with("__entry"))
            .unwrap();
        assert_eq!(e.source_location.to_string(), "L1", "{src:?}");
    }
}
