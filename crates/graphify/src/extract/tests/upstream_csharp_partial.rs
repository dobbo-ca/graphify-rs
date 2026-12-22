//! D-233 (#349): the top-level cases of upstream `test_csharp_partial_classes.py`. Not ported:
//! the nested-type cases (a nested partial type stays one node per half here) and the assembly
//! cases (no `.csproj` split here), and the recursive-call ones (a self-call is dropped in every
//! language here, #442).

use super::csharp_tests::{has_edge, run};
use crate::model::Extraction;

const A: &str =
    "namespace App {\n    public partial class Foo {\n        public void Alpha() {}\n    }\n}\n";
const B: &str = "namespace App {\n    public partial class Foo {\n        public void Beta() { Alpha(); }\n    }\n}\n";

fn ids(ext: &Extraction, label: &str) -> Vec<String> {
    ext.nodes
        .iter()
        .filter(|n| n.label == label)
        .map(|n| n.id.clone())
        .collect()
}

fn methods_of(ext: &Extraction, id: &str) -> Vec<String> {
    let mut v: Vec<String> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "method" && e.source == id)
        .filter_map(|e| ext.nodes.iter().find(|n| n.id == e.target))
        .map(|n| n.label.clone())
        .collect();
    v.sort();
    v
}

#[test]
fn test_partial_halves_merge_to_one_class_node() {
    let ext = run(&[("FooPartA.cs", A), ("FooPartB.cs", B)]);
    let foos = ids(&ext, "Foo");
    assert_eq!(foos.len(), 1, "{foos:?}");
    assert_eq!(methods_of(&ext, &foos[0]), ["Foo.Alpha()", "Foo.Beta()"]);
    // Each half's file contains the one node.
    for f in ["FooPartA.cs", "FooPartB.cs"] {
        assert!(has_edge(&ext, f, "contains", "Foo"), "{f}");
    }
}

#[test]
fn test_cross_file_caller_resolves_into_both_halves() {
    let ext = run(&[
        ("FooPartA.cs", A),
        ("FooPartB.cs", B),
        (
            "Caller.cs",
            "namespace App {\n    public class Caller {\n        public void Run(Foo f) { f.Alpha(); f.Beta(); }\n    }\n}\n",
        ),
    ]);
    assert!(has_edge(&ext, "Caller.Run()", "calls", "Foo.Alpha()"));
    assert!(has_edge(&ext, "Caller.Run()", "calls", "Foo.Beta()"));
    assert_eq!(ids(&ext, "Foo").len(), 1);
}

#[test]
fn test_cross_half_unqualified_in_class_call_resolves() {
    let ext = run(&[("FooPartA.cs", A), ("FooPartB.cs", B)]);
    assert!(has_edge(&ext, "Foo.Beta()", "calls", "Foo.Alpha()"));
}

#[test]
fn test_same_name_different_namespace_not_merged() {
    let ext = run(&[
        (
            "A.cs",
            "namespace Alpha { public partial class Foo { public void FromA() {} } }\n",
        ),
        (
            "B.cs",
            "namespace Beta { public partial class Foo { public void FromB() {} } }\n",
        ),
    ]);
    assert_eq!(ids(&ext, "Foo").len(), 2);
}

#[test]
fn test_non_partial_same_name_not_merged() {
    let ext = run(&[
        (
            "A.cs",
            "namespace App { public partial class Foo { public void FromA() {} } }\n",
        ),
        (
            "B.cs",
            "namespace App { public class Foo { public void FromB() {} } }\n",
        ),
    ]);
    assert_eq!(ids(&ext, "Foo").len(), 2);
}

#[test]
fn test_generic_and_non_generic_partials_not_merged() {
    let ext = run(&[
        (
            "A.cs",
            "namespace App { public partial class Foo { public void A() {} } }\n",
        ),
        (
            "B.cs",
            "namespace App { public partial class Foo<T> { public void B() {} } }\n",
        ),
        (
            "C.cs",
            "namespace App { public partial class Foo { public void C() {} } }\n",
        ),
    ]);
    let mut foos: Vec<Vec<String>> = ids(&ext, "Foo")
        .iter()
        .map(|id| methods_of(&ext, id))
        .collect();
    foos.sort();
    assert_eq!(foos, [vec!["Foo.A()", "Foo.C()"], vec!["Foo.B()"]]);
}
