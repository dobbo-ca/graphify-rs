//! D-424 (#487): upstream's `context` on `references` edges.

use crate::extract::{file_from_bytes, resolve};

/// (target label, context) of the `references` edges of one file.
fn contexts(file: &str, src: &str) -> Vec<(String, &'static str)> {
    crate::extract::kinds::register_kinds();
    let results = [file_from_bytes(file, src.as_bytes())];
    let ext = resolve(&results, &[file.to_string()], 1);
    let mut out: Vec<_> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "references")
        .filter_map(|e| {
            let t = ext.nodes.iter().find(|n| n.id == e.target)?;
            Some((t.label.clone(), e.context))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

#[test]
fn test_references_take_the_context_of_their_position() {
    let want = vec![
        ("Field".to_string(), "field"),
        ("Inner".to_string(), "generic_arg"),
        ("Param".to_string(), "parameter_type"),
        ("Ret".to_string(), "return_type"),
    ];
    for (file, src) in [
        (
            "a.py",
            "class Inner:\n    pass\nclass Param:\n    pass\nclass Ret:\n    pass\nclass A:\n    def m(self, p: Param, q: list[Inner]) -> Ret:\n        pass\n",
        ),
        (
            "a.cs",
            "class Field {}\nclass Inner {}\nclass Param {}\nclass Ret {}\nclass A {\n  Field f;\n  List<Inner> g;\n  Ret M(Param p) { return null; }\n}\n",
        ),
        (
            "a.rs",
            "struct Field;\nstruct Inner;\nstruct Param;\nstruct Ret;\nstruct A {\n    f: Field,\n    g: Vec<Inner>,\n}\nfn m(p: Param) -> Ret { Ret }\n",
        ),
        (
            "A.java",
            "class Field {}\nclass Inner {}\nclass Param {}\nclass Ret {}\nclass A {\n  Field f;\n  java.util.List<Inner> g;\n  Ret m(Param p) { return null; }\n}\n",
        ),
        (
            "a.go",
            "package a\n\ntype Field struct{}\ntype Inner struct{}\ntype Param struct{}\ntype Ret struct{}\ntype List[T any] struct{}\ntype A struct {\n\tf Field\n\tg List[Inner]\n}\n\nfunc m(p Param) Ret { return Ret{} }\n",
        ),
    ] {
        let got = contexts(file, src);
        // the Python extractor writes no reference for a class attribute
        for w in want.iter().filter(|w| file != "a.py" || w.1 != "field") {
            assert!(got.contains(w), "{file}: {w:?} not in {got:?}");
        }
    }
}
