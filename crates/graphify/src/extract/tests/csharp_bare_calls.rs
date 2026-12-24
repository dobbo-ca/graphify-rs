//! #441 (D-393): a base named by one type declared in two files of one namespace.

use super::csharp_calls_tests::cs_call_edges;
use crate::extract::{file, kinds, resolve};
use crate::testutil::TempDir;

const BOX: &str = "namespace N { public class Box { public void A() {} } }\n";
const E: &str =
    "namespace N { public class E : Box { public void M() { this.A(); base.A(); } } }\n";

#[test]
fn duplicate_base_binds_the_first_file() {
    assert_eq!(
        cs_call_edges(&[("B.cs", BOX), ("A.cs", BOX), ("E.cs", E)]),
        ["E.M()[E.cs] -> Box.A()[A.cs] EXTRACTED 1"]
    );
    // A child namespace sees its parent's types.
    let child = E.replace("namespace N ", "namespace N.Sub ");
    assert_eq!(
        cs_call_edges(&[("A.cs", BOX), ("B.cs", BOX), ("E.cs", &child)]),
        ["E.M()[E.cs] -> Box.A()[A.cs] EXTRACTED 1"]
    );
}

#[test]
fn duplicate_base_of_another_arity_or_namespace_stays_unbound() {
    let none: [&str; 0] = [];
    let generic = BOX.replace("class Box", "class Box<T>");
    assert_eq!(
        cs_call_edges(&[("A.cs", BOX), ("B.cs", &generic), ("E.cs", E)]),
        none
    );
    let other = BOX.replace("namespace N ", "namespace P ");
    assert_eq!(
        cs_call_edges(&[("A.cs", BOX), ("B.cs", &other), ("E.cs", E)]),
        none
    );
    // Both in one namespace the referrer does not open.
    let unseen = E.replace("namespace N ", "namespace Q ");
    assert_eq!(
        cs_call_edges(&[("A.cs", BOX), ("B.cs", BOX), ("E.cs", &unseen)]),
        none
    );
}

/// The files of the nodes `U.M()` references under the label `H`; "" is a stub.
fn h_refs(files: &[(&str, &str)]) -> Vec<String> {
    kinds::register_kinds();
    let root = TempDir::new();
    for &(rel, src) in files {
        root.write(rel, src.as_bytes());
    }
    let results: Vec<_> = (files.iter())
        .map(|(rel, _)| file(root.path(), rel).unwrap_or_else(|e| panic!("File({rel}): {e}")))
        .collect();
    let rels: Vec<String> = files.iter().map(|(r, _)| r.to_string()).collect();
    let ext = resolve(&results, &rels, 1);
    (ext.edges.iter())
        .filter(|e| e.relation.as_str() == "references")
        .filter_map(|e| {
            ext.nodes
                .iter()
                .find(|n| n.id == e.target && n.label == "H")
        })
        .map(|n| n.source_file.rsplit('/').next().unwrap_or("").to_string())
        .collect()
}

#[test]
fn delegates_of_two_arities_are_not_one_type() {
    let plain = "namespace N { public delegate void H(); }\n";
    let generic = "namespace N { public delegate void H<T>(T x); }\n";
    let user = "namespace N { public class U { public void M(H h) {} } }\n";
    assert_eq!(
        h_refs(&[("A.cs", plain), ("B.cs", generic), ("U.cs", user)]),
        [""]
    );
    assert_eq!(
        h_refs(&[("A.cs", plain), ("B.cs", plain), ("U.cs", user)]),
        ["A.cs"]
    );
}
