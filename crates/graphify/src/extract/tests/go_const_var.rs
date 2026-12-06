//! Package-level Go `const` and `var` are nodes the file contains (graphify-rs-a9n.26).

use crate::extract::file_from_bytes;

#[test]
fn package_level_const_and_var_are_nodes() {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes(
        "p/c.go",
        b"package p\n\
const maxGridBits = 12\n\
const (\n\tA, B = 1, 2\n\t_ = 3\n\tNamed Kind = 4\n)\n\
var ErrUnsupported = errors.New(\"x\")\n\
var (\n\tdecodeSem = make(chan struct{}, 4)\n\tcount int\n)\n\
type Kind int\n\
func f() {\n\tconst local = 1\n\tvar lv int\n}\n",
    );
    let label = |id: &str| {
        r.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.clone())
    };
    let contained: Vec<String> = r
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "contains" && label(&e.source) == "c.go")
        .map(|e| label(&e.target))
        .collect();
    for want in [
        "maxGridBits",
        "A",
        "B",
        "Named",
        "ErrUnsupported",
        "decodeSem",
        "count",
    ] {
        assert!(
            contained.contains(&want.to_string()),
            "{want}: {contained:?}"
        );
    }
    for no in ["_", "local", "lv"] {
        assert!(!contained.contains(&no.to_string()), "{no}: {contained:?}");
    }
    // The declared type is referenced.
    assert!(
        r.type_refs
            .iter()
            .any(|t| label(&t.from_id) == "Named" && t.name == "Kind"),
        "{:?}",
        r.type_refs
    );
}
