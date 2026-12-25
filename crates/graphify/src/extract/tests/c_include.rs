//! graphify-rs-0gc.73 (D-134): upstream `_import_c` emits `imports` for a resolved quoted include
//! and labels a system include by its module stem (work/critic/cinc).

use crate::extract::{file_from_bytes, resolve};

#[test]
fn test_c_include_relation_and_label() {
    let results = vec![
        file_from_bytes(
            "a.c",
            b"#include \"x.h\"\n#include <stdio.h>\n#include <sys/types.h>\n#include <my-lib.h>\nint f(void) {\n    return g();\n}\n",
        ),
        file_from_bytes("x.h", b"int g(void);\n"),
    ];
    let files = vec!["a.c".to_string(), "x.h".to_string()];
    let ext = resolve(&results, &files, 1);
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(String::new(), |n| n.label.to_string())
    };
    let mut got: Vec<(String, String)> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str().starts_with("imports"))
        .map(|e| (e.relation.as_str().to_string(), label(&e.target)))
        .collect();
    got.sort();
    let want: Vec<(String, String)> = [
        ("imports", "my_lib"),
        ("imports", "stdio"),
        ("imports", "types"),
        ("imports", "x.h"),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect();
    assert_eq!(got, want);
}
