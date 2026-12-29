//! D-162 (#493): nested types get owner-qualified ids, so `Left.Builder` and
//! `Right.Builder` no longer collide, and `Item.Builder` receivers resolve through the owner.
//! Upstream 0.9.126 `test_nested_type_owners.py`, `test_java_nested_type_identity.py` (#5185).

use std::collections::BTreeSet;

use crate::extract::{file_from_bytes, resolve};
use crate::model::{Edge, Node};

/// The resolved nodes and edges of the in-memory files, given in this order.
pub(crate) fn run(srcs: &[(&str, &str)]) -> (Vec<Node>, Vec<Edge>) {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(rel, _)| (*rel).to_string()).collect();
    let ext = resolve(&results, &files, 1);
    (ext.nodes, ext.edges)
}

fn ids(nodes: &[Node], label: &str) -> Vec<String> {
    nodes
        .iter()
        .filter(|n| !n.source_file.is_empty() && n.label == label)
        .map(|n| n.id.to_string())
        .collect()
}

fn locs(nodes: &[Node], label: &str) -> BTreeSet<String> {
    nodes
        .iter()
        .filter(|n| !n.source_file.is_empty() && n.label == label)
        .map(|n| n.source_location.to_string())
        .collect()
}

/// `test_same_named_nested_types_preserve_both_owners`: both owners keep their own `Builder` and
/// member, in either declaration order.
pub(crate) fn same_named_nested(
    file: &str,
    template: &str,
    builder: &str,
    method: &str,
    outer_edge: bool,
) {
    // D-167 (C++: #311).
    let rel = "method";
    for owners in [["Left", "Right"], ["Right", "Left"]] {
        let src: String = owners
            .iter()
            .map(|o| template.replace("OWNER", o))
            .collect();
        let (nodes, edges) = run(&[(file, &src)]);
        let builders = ids(&nodes, builder);
        let methods = ids(&nodes, method);
        assert_eq!(builders.len(), 2, "{file} builders: {nodes:?}");
        assert_eq!(methods.len(), 2, "{file} methods");
        assert_eq!(locs(&nodes, builder).len(), 2);
        assert_eq!(locs(&nodes, method).len(), 2);
        let member: BTreeSet<_> = edges
            .iter()
            .filter(|e| e.relation.as_str() == rel && methods.contains(&e.target.to_string()))
            .map(|e| (e.source.to_string(), e.target.to_string()))
            .collect();
        assert_eq!(member.len(), 2, "{file} member edges");
        assert!(member.iter().all(|(s, _)| builders.contains(s)));
        if outer_edge {
            let outer: Vec<_> = nodes
                .iter()
                .filter(|n| n.label == "Left" || n.label == "Right")
                .map(|n| n.id)
                .collect();
            let own: BTreeSet<_> = edges
                .iter()
                .filter(|e| {
                    e.relation.as_str() == "contains"
                        && outer.contains(&e.source)
                        && builders.contains(&e.target.to_string())
                })
                .map(|e| (e.source, e.target))
                .collect();
            assert_eq!(own.len(), 2, "{file} owner edges");
        }
    }
}

const JAVA: &str =
    "class OWNER {\n static class Builder {\n void setEnabled(boolean v) {}\n }\n}\n";

#[test]
fn test_java_same_named_nested_types_preserve_both_owners() {
    same_named_nested("Types.java", JAVA, "Builder", "Builder.setEnabled()", true);
}

fn jtype(name: &str) -> String {
    format!(
        "class {name} {{\n public static class Builder {{\n public Builder size(int n) {{ return this; }}\n public Builder setEnabled(boolean x) {{ return this; }}\n }}\n}}\n"
    )
}

/// The `setEnabled` locations `Loader.run()` calls.
fn run_targets(nodes: &[Node], edges: &[Edge]) -> Vec<(String, String)> {
    let label = |id: &str| nodes.iter().find(|n| n.id == id);
    edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .filter_map(|e| {
            let (s, t) = (label(&e.source)?, label(&e.target)?);
            (s.label == "Loader.run()" && t.label == "Builder.setEnabled()")
                .then(|| (t.source_file.to_string(), t.source_location.to_string()))
        })
        .collect()
}

#[test]
fn test_java_nested_declarations_keep_owners_in_one_file() {
    for reverse in [false, true] {
        let mut d = [jtype("Other"), jtype("Item")];
        if reverse {
            d.reverse();
        }
        let src = format!(
            "{}{}class Loader {{ void run() {{ new Item.Builder().setEnabled(true); }} }}\n",
            d[0], d[1]
        );
        let (nodes, edges) = run(&[("Types.java", &src)]);
        assert_eq!(ids(&nodes, "Builder.setEnabled()").len(), 2);
        // Each class takes six lines; `setEnabled` is the fourth line of Item's.
        let want = if reverse { "L4" } else { "L10" };
        let got = run_targets(&nodes, &edges);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].1, want, "reverse={reverse}");
    }
}

#[test]
fn test_java_qualified_nested_receiver_with_competing_type() {
    for expr in [
        "new Item.Builder().size(1).setEnabled(true);",
        // #366: a local typed by the nested type.
        "Item.Builder b = new Item.Builder(); b.setEnabled(true);",
        "((Item.Builder)new Item.Builder()).setEnabled(true);",
        "Factory.create().size(1).setEnabled(true);",
    ] {
        let loader = format!("class Loader {{ void run() {{ {expr} }} }}\n");
        let (item, other) = (jtype("Item"), jtype("Other"));
        let factory =
            "class Factory { static Item.Builder create() { return new Item.Builder(); } }\n";
        for order in [[0, 1, 2, 3], [3, 2, 1, 0]] {
            let all = [
                ("Item.java", item.as_str()),
                ("Other.java", other.as_str()),
                ("Factory.java", factory),
                ("Loader.java", loader.as_str()),
            ];
            let srcs: Vec<_> = order.iter().map(|i| all[*i]).collect();
            let (nodes, edges) = run(&srcs);
            let got: Vec<_> = run_targets(&nodes, &edges)
                .into_iter()
                .map(|t| t.0)
                .collect();
            assert_eq!(got, ["Item.java"], "{expr} {order:?}");
        }
    }
}

#[test]
fn test_csharp_same_named_nested_types_preserve_both_owners() {
    same_named_nested(
        "Types.cs",
        "class OWNER {\n public class Builder {\n public void setEnabled(bool v) {}\n }\n}\n",
        "Builder",
        "Builder.setEnabled()",
        true,
    );
}

#[test]
fn test_csharp_nested_case_and_underscore_members_remain_distinct() {
    let (nodes, _) = run(&[(
        "Types.cs",
        "class Outer { class Builder { void Put() {} void _Put() {} } }\n",
    )]);
    let put = ids(&nodes, "Builder.Put()");
    let under = ids(&nodes, "Builder._Put()");
    assert_eq!((put.len(), under.len()), (1, 1), "{nodes:?}");
    assert_ne!(put, under);
}

#[test]
fn test_ts_same_named_nested_types_preserve_both_owners() {
    same_named_nested(
        "Types.ts",
        "namespace OWNER {\n export class Builder {\n setEnabled(v: boolean): void {}\n }\n}\n",
        "Builder",
        "Builder.setEnabled()",
        false,
    );
}

#[test]
fn test_cpp_same_named_nested_types_preserve_both_owners() {
    same_named_nested(
        "Types.cpp",
        "struct OWNER {\n struct Builder {\n void setEnabled(bool v) {}\n };\n};\n",
        "Builder",
        "Builder.setEnabled()",
        true,
    );
}

#[test]
fn test_scala_same_named_nested_types_preserve_both_owners() {
    same_named_nested(
        "Types.scala",
        "class OWNER {\n class Builder {\n def setEnabled(v: Boolean): Unit = {}\n }\n}\n",
        "Builder",
        "Builder.setEnabled()",
        true,
    );
}

/// The labels of `rel` edges leaving a node labelled `from`.
fn out_of(nodes: &[Node], edges: &[Edge], from: &str, rel: &str) -> Vec<String> {
    let label = |id: &str| {
        nodes
            .iter()
            .find(|n| n.id == id)
            .map(|n| n.label.to_string())
    };
    edges
        .iter()
        .filter(|e| e.relation.as_str() == rel && label(&e.source).as_deref() == Some(from))
        .filter_map(|e| label(&e.target))
        .collect()
}

#[test]
fn test_java_nested_own_types_bind_and_owner_params_are_not_refs() {
    let (nodes, edges) = run(&[
        ("Builder.java", "class Builder {\n}\n"),
        ("A.java", "class A {\n}\n"),
        ("T.java", "class T {\n}\n"),
        (
            "Foo.java",
            "class Foo<T> {\n static class Builder {\n  Builder size(int n) { return this; }\n }\n static class A {\n  B make() { return null; }\n }\n static class B {\n  A back() { return null; }\n  T get() { return null; }\n }\n}\n",
        ),
    ]);
    // As upstream 0.9.133: the nested type, never its top-level namesake; no type parameter.
    for (m, want) in [
        ("Builder.size()", "Builder"),
        ("A.make()", "B"),
        ("B.back()", "A"),
    ] {
        assert_eq!(out_of(&nodes, &edges, m, "references"), [want], "{m}");
    }
    assert!(out_of(&nodes, &edges, "B.get()", "references").is_empty());
}

#[test]
fn test_java_lone_nested_type_binds_only_with_its_owner_or_file() {
    let item = "class Item {\n static class Builder {\n  Builder setEnabled(boolean x) { return this; }\n }\n}\n";
    for expr in [
        "new Other.Builder().setEnabled(true);",
        "new Builder().setEnabled(true);",
    ] {
        let loader = format!("class Loader {{\n void run() {{ {expr} }}\n}}\n");
        let (nodes, edges) = run(&[("Item.java", item), ("Loader.java", &loader)]);
        assert!(run_targets(&nodes, &edges).is_empty(), "{expr}");
    }
}

#[test]
fn test_java_nested_type_as_static_call_receiver() {
    let item = "class Item {\n static class Builder {\n  static Builder create() { return null; }\n }\n}\n";
    let loader = "class Loader {\n void run() { Item.Builder.create(); }\n}\n";
    let (nodes, edges) = run(&[("Item.java", item), ("Loader.java", loader)]);
    assert_eq!(
        out_of(&nodes, &edges, "Loader.run()", "calls"),
        ["Builder.create()"]
    );
}

#[test]
fn test_csharp_scala_nested_sibling_call_does_not_bind_to_namesake() {
    let (nodes, edges) = run(&[
        ("Util.cs", "class Util {\n static void Check() {}\n}\n"),
        (
            "Outer.cs",
            "class Outer {\n class Builder {\n  void Build() { Check(); }\n  void Check() {}\n }\n}\n",
        ),
        ("Util.scala", "object Util {\n  def check(): Unit = {}\n}\n"),
        (
            "Outer.scala",
            "object Outer {\n  class Builder {\n    def build(): Unit = { check() }\n    def check(): Unit = {}\n  }\n}\n",
        ),
    ]);
    // D-168: the call binds to the sibling, not to the namesake of another file.
    assert_eq!(
        out_of(&nodes, &edges, "Builder.Build()", "calls"),
        ["Builder.Check()"]
    );
    assert_eq!(
        out_of(&nodes, &edges, "Builder.build()", "calls"),
        ["Builder.check()"]
    );
}

/// D-168: `Outer.Inner.m()` binds to the `m` of the nested type of that owner, and a sibling call
/// in each of two same-named nested types binds to its own.
#[test]
fn test_csharp_scala_nested_calls_through_the_owner_chain() {
    let (nodes, edges) = run(&[
        (
            "Types.cs",
            "class Left {\n public class Builder {\n  public void Run() { Make(); }\n  public void Make() {}\n }\n}\nclass Right {\n public class Builder {\n  public void Run() { this.Make(); }\n  public void Make() {}\n }\n}\nclass App {\n void Go() { Left.Builder.Make(); }\n}\n",
        ),
        (
            "Types.scala",
            "object Left {\n  class Builder {\n    def run(): Unit = { make() }\n    def make(): Unit = {}\n  }\n}\nobject Right {\n  class Builder {\n    def run(): Unit = { this.make() }\n    def make(): Unit = {}\n  }\n}\nobject App {\n  def go(): Unit = { Left.Builder.make() }\n}\n",
        ),
    ]);
    for (run_label, make_label, go, ext) in [
        ("Builder.Run()", "Builder.Make()", "App.Go()", "cs"),
        ("Builder.run()", "Builder.make()", "App.go()", "scala"),
    ] {
        let mut runs = ids(&nodes, run_label);
        runs.retain(|id| {
            nodes
                .iter()
                .any(|n| &n.id == id && n.source_file.ends_with(ext))
        });
        assert_eq!(runs.len(), 2, "{ext}");
        let mut targets = Vec::new();
        for r in &runs {
            let t: Vec<_> = edges
                .iter()
                .filter(|e| &e.source == r && e.relation.as_str() == "calls")
                .map(|e| e.target.to_string())
                .collect();
            assert_eq!(t.len(), 1, "{ext}");
            assert!(ids(&nodes, make_label).contains(&t[0]));
            targets.push(t[0].clone());
        }
        assert_ne!(targets[0], targets[1], "{ext}");
        // `Left.Builder.Make()` reaches the Make of Left's Builder only.
        let go_id = ids(&nodes, go).remove(0);
        let from_go: Vec<_> = edges
            .iter()
            .filter(|e| e.source == go_id && e.relation.as_str() == "calls")
            .map(|e| e.target)
            .collect();
        assert_eq!(from_go, [targets[0].clone()], "{ext}");
    }
}

/// D-168: a receiver that is no nested type in scope (a top-level `Builder`) never binds to a
/// namesake nested elsewhere in the file.
#[test]
fn test_csharp_scala_nested_namesake_out_of_scope_is_not_bound() {
    let (nodes, edges) = run(&[
        (
            "Top.cs",
            "class Outer {\n public class Builder {\n  public static void Make() {}\n }\n}\nclass App {\n void Go() { Builder.Make(); }\n}\n",
        ),
        (
            "Top.scala",
            "object Outer {\n  object Builder {\n    def make(): Unit = {}\n  }\n}\nobject App {\n  def go(): Unit = { Builder.make() }\n}\n",
        ),
    ]);
    assert!(out_of(&nodes, &edges, "App.Go()", "calls").is_empty());
    assert!(out_of(&nodes, &edges, "App.go()", "calls").is_empty());
}

/// A file of `jtype` made public in `pkg`.
fn ptype(pkg: &str, name: &str) -> String {
    format!(
        "package {pkg};\n{}",
        jtype(name).replace("class ", "public class ")
    )
}

/// `test_nested_receiver_uses_package_and_explicit_import`
#[test]
fn test_java_nested_receiver_uses_package_and_explicit_import() {
    for (import, recv) in [
        ("", "alpha.Item.Builder"),
        ("import alpha.Item;\n", "Item.Builder"),
        ("import alpha.Item.Builder;\n", "Builder"),
    ] {
        let (alpha, beta) = (ptype("alpha", "Item"), ptype("beta", "Item"));
        let loader = format!(
            "{import}class Loader {{\n void run() {{ new {recv}().size(1).setEnabled(true); }}\n}}\n"
        );
        let all = [
            ("alpha/Item.java", alpha.as_str()),
            ("beta/Item.java", beta.as_str()),
            ("Loader.java", loader.as_str()),
        ];
        for srcs in [all, [all[2], all[1], all[0]]] {
            let (nodes, edges) = run(&srcs);
            let got = run_targets(&nodes, &edges);
            assert_eq!(got.len(), 1, "{import}{recv} {got:?}");
            assert_eq!(got[0].0, "alpha/Item.java", "{import}{recv}");
        }
    }
}

/// `test_top_level_package_receivers_do_not_lose_qualification`
#[test]
fn test_java_top_level_package_receivers_keep_qualification() {
    for (import, recv) in [
        ("", "alpha.Builder"),
        ("import alpha.Builder;\n", "Builder"),
    ] {
        let top = |p: &str| {
            format!(
                "package {p};\npublic class Builder {{\n public void setEnabled(boolean x) {{}}\n}}\n"
            )
        };
        let (alpha, beta) = (top("alpha"), top("beta"));
        let loader = format!(
            "{import}class Loader {{\n void run() {{ new {recv}().setEnabled(true); }}\n}}\n"
        );
        let (nodes, edges) = run(&[
            ("alpha/Builder.java", &alpha),
            ("beta/Builder.java", &beta),
            ("Loader.java", &loader),
        ]);
        let got = run_targets(&nodes, &edges);
        assert_eq!(got.len(), 1, "{import}{recv} {got:?}");
        assert_eq!(got[0].0, "alpha/Builder.java");
    }
}

/// `test_unknown_qualified_type_does_not_bind_same_named_local`
#[test]
fn test_java_unknown_qualified_type_does_not_bind_same_named_local() {
    let item = jtype("Item");
    let loader = "import external.Item;\nclass Loader {\n void run() { new Item.Builder().setEnabled(true); }\n}\n";
    let (nodes, edges) = run(&[("Item.java", &item), ("Loader.java", loader)]);
    assert!(run_targets(&nodes, &edges).is_empty());
}

/// D-166: `import lib.Item.*;` imports the members of `lib.Item`, not `Item`, so `Item` stays the
/// same-package `app.Item`.
#[test]
fn test_java_on_demand_import_does_not_name_the_type() {
    let app = ptype("app", "Item");
    let loader = "package app;\nimport lib.Item.*;\nclass Loader {\n void run() { new Item.Builder().setEnabled(true); }\n}\n";
    let (nodes, edges) = run(&[("app/Item.java", &app), ("app/Loader.java", loader)]);
    let got = run_targets(&nodes, &edges);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, "app/Item.java");
}

/// D-168: a Scala 3 indented nested type must not leave its scope behind for a later top-level
/// extension method, whose `make()` would bind to `Outer.Inner.make`.
#[test]
fn test_scala_extension_does_not_inherit_stale_nested_scope() {
    let (nodes, edges) = run(&[(
        "A.scala",
        "object Outer:\n  class Inner:\n    def make(): Unit = ()\nclass Foo\nextension (f: Foo) def run(): Unit = make()\n",
    )]);
    assert!(out_of(&nodes, &edges, "Foo.run()", "calls").is_empty());
}

/// D-168: a call in a C# property's expression body or accessor, and a bare generic call
/// `Make<int>()`, bind like a call in a method body.
#[test]
fn test_csharp_nested_calls_from_property_bodies_and_generic_bare_calls() {
    let (nodes, edges) = run(&[(
        "P.cs",
        "class Left {\n public class Builder {\n  public void Run() { Make<int>(); }\n  public void Make<T>() {}\n  public static void Mk() {}\n }\n}\nclass App {\n int X => Left.Builder.Mk();\n int Y { get { return Left.Builder.Mk(); } }\n}\n",
    )]);
    assert_eq!(
        out_of(&nodes, &edges, "Builder.Run()", "calls"),
        ["Builder.Make()"]
    );
    let to_mk = edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .filter(|e| {
            nodes
                .iter()
                .any(|n| n.id == e.target && n.label == "Builder.Mk()")
        })
        .count();
    assert_eq!(to_mk, 2);
}

/// #493: C# calls into a nested type from outside the same-file scope walk: a
/// namespace-qualified path, a parameter or local typed by a nested type, another file's
/// `Outer.Inner.M()` through a `using`, and `Inner.M()` in a method of the owner.
#[test]
fn test_csharp_nested_calls_across_files_paths_and_typed_receivers() {
    let (_, edges) = run(&[
        (
            "a.cs",
            "namespace Ns {\npublic class Left { public class Builder { public void Make() {} } void Own() { Builder.Make(); } }\npublic class Right { public class Builder { public void Make() {} } }\npublic class Use {\n  void Run(Left.Builder b) { b.Make(); }\n  void Q() { Ns.Right.Builder.Make(); }\n  void L() { var x = new Left.Builder(); x.Make(); }\n}\n}\n",
        ),
        (
            "b.cs",
            "using Ns;\npublic class Other { void Go() { Right.Builder.Make(); Left.Builder.Make(); } }\n",
        ),
    ]);
    let calls = |from: &str| -> Vec<String> {
        let mut v: Vec<String> = edges
            .iter()
            .filter(|e| e.relation.as_str() == "calls" && e.source.ends_with(from))
            .map(|e| format!("{} {}", e.target, e.confidence.as_str()))
            .collect();
        v.sort();
        v
    };
    let tail = |v: Vec<String>| -> Vec<String> {
        v.into_iter()
            .map(|t| t.split_once("_cs_").map_or(t.clone(), |x| x.1.to_string()))
            .collect()
    };
    assert_eq!(tail(calls("_use_run")), ["left_builder_make INFERRED"]);
    assert_eq!(tail(calls("_use_q")), ["right_builder_make EXTRACTED"]);
    // `var l = new Left.Builder()` also calls the nested type itself.
    assert_eq!(
        tail(calls("_use_l")),
        ["left_builder EXTRACTED", "left_builder_make INFERRED"]
    );
    assert_eq!(tail(calls("_left_own")), ["left_builder_make EXTRACTED"]);
    assert_eq!(
        tail(calls("_other_go")),
        [
            "left_builder_make EXTRACTED",
            "right_builder_make EXTRACTED"
        ]
    );
}

/// #493: a parameter, a field or a local typed by a nested type binds through its owner.
#[test]
fn test_java_receivers_typed_by_a_nested_type() {
    for body in [
        "void run(Item.Builder b) { b.size(1).setEnabled(true); }",
        "Item.Builder f; void run() { f.setEnabled(true); }",
        "void run() { Item.Builder c = null; c.setEnabled(true); }",
    ] {
        let loader = format!("class Loader {{\n {body}\n}}\n");
        let (item, other) = (jtype("Item"), jtype("Other"));
        for srcs in [
            [
                ("Other.java", other.as_str()),
                ("Item.java", item.as_str()),
                ("Loader.java", loader.as_str()),
            ],
            [
                ("Loader.java", loader.as_str()),
                ("Item.java", item.as_str()),
                ("Other.java", other.as_str()),
            ],
        ] {
            let (nodes, edges) = run(&srcs);
            let got: Vec<_> = run_targets(&nodes, &edges)
                .into_iter()
                .map(|t| t.0)
                .collect();
            assert_eq!(got, ["Item.java"], "{body}");
        }
    }
}

/// #493: a C++ parameter, pointer, local or field typed by a nested type (`Left::Builder`)
/// binds to the method of that owner's nested type, not to a namesake's (upstream: INFERRED).
#[test]
fn test_cpp_receivers_typed_by_a_nested_type() {
    let types = "struct Left {\n struct Builder {\n  void make() {}\n };\n};\nstruct Right {\n struct Builder {\n  void make() {}\n };\n};\n";
    for (body, caller, want) in [
        ("void run() { Left::Builder b; b.make(); }", "run()", "L3"),
        ("void run(Right::Builder& r) { r.make(); }", "run()", "L8"),
        ("void run(Left::Builder* p) { p->make(); }", "run()", "L3"),
        (
            "struct Holder {\n Right::Builder f;\n void run() { f.make(); }\n};",
            "Holder.run()",
            "L8",
        ),
    ] {
        let src = format!("{types}{body}\n");
        let (nodes, edges) = run(&[("t.cpp", &src)]);
        let label = |id: &str| nodes.iter().find(|n| n.id == id);
        let got: Vec<_> = edges
            .iter()
            .filter(|e| e.relation.as_str() == "calls")
            .filter_map(|e| {
                let (s, t) = (label(&e.source)?, label(&e.target)?);
                (s.label == caller).then(|| (t.label.to_string(), t.source_location.to_string()))
            })
            .collect();
        assert_eq!(
            got,
            [("Builder.make()".to_string(), want.to_string())],
            "{body}"
        );
    }
}

/// #493: a Scala parameter or local typed by a nested type, `new Outer.Inner()` and chains
/// through a nested method's declared return type bind to the method of that owner's type.
/// Upstream binds by the last name (`Left.Builder` receivers reach `Right.Builder`), which is
/// not copied.
#[test]
fn test_scala_receivers_typed_by_a_nested_type() {
    let types = "object Left {\n  class Builder {\n    def make(): Builder = this\n    def done(): Unit = {}\n  }\n}\nobject Right {\n  class Builder {\n    def make(): Builder = this\n    def done(): Unit = {}\n  }\n}\n";
    for (body, want) in [
        ("def run(b: Left.Builder): Unit = { b.done() }", "L4"),
        (
            "def run(): Unit = { val c: Right.Builder = null; c.done() }",
            "L10",
        ),
        (
            "def run(): Unit = { val d = new Left.Builder(); d.done() }",
            "L4",
        ),
        (
            "def run(): Unit = { new Left.Builder().make().done() }",
            "L4",
        ),
        ("def run(): Unit = { new Right.Builder().done() }", "L10"),
    ] {
        let src = format!("{types}object App {{\n  {body}\n}}\n");
        let (nodes, edges) = run(&[("T.scala", &src)]);
        let label = |id: &str| nodes.iter().find(|n| n.id == id);
        let got: Vec<_> = edges
            .iter()
            .filter(|e| e.relation.as_str() == "calls")
            .filter_map(|e| {
                let (s, t) = (label(&e.source)?, label(&e.target)?);
                (s.label == "App.run()" && t.label == "Builder.done()").then_some(t.source_location)
            })
            .collect();
        assert_eq!(got, [want], "{body}");
    }
}

/// #493: `new Outer.Inner()` calls the nested type; a bare `new Slot()` calls it only where C#
/// sees it unqualified (the owner, its nested types, a derived type), not from another type as
/// upstream binds it. A nested property is a node with the calls of its body.
#[test]
fn test_csharp_nested_new_and_properties() {
    let outer = "class Outer {\n public class Inner {\n  public void Run() {}\n  public int Size { get { Run(); return 1; } }\n }\n public class Slot {}\n void Own() { var s = new Slot(); }\n}\n";
    let other = "class Sub : Outer {\n void Derived() { var s = new Slot(); }\n}\nclass App {\n void Go() { var i = new Outer.Inner(); }\n void Bare() { var s = new Slot(); }\n}\n";
    let (nodes, edges) = run(&[("Outer.cs", outer), ("Other.cs", other)]);
    assert_eq!(out_of(&nodes, &edges, "App.Go()", "calls"), ["Inner"]);
    assert_eq!(out_of(&nodes, &edges, "Outer.Own()", "calls"), ["Slot"]);
    assert_eq!(out_of(&nodes, &edges, "Sub.Derived()", "calls"), ["Slot"]);
    assert!(out_of(&nodes, &edges, "App.Bare()", "calls").is_empty());
    assert_eq!(out_of(&nodes, &edges, "Inner", "defines"), ["Size"]);
    assert_eq!(out_of(&nodes, &edges, "Size", "calls"), ["Inner.Run()"]);
}

/// #506 (D-230): a call from a nested C# or Scala member that names no nested sibling goes to the
/// resolver (upstream binds it): `Inner.Run() -> Helper.Assist()`, and from a nested property.
/// The D-168 guard stays: a sibling still wins over a namesake elsewhere.
#[test]
fn test_csharp_scala_nested_member_calls_out() {
    let (nodes, edges) = run(&[
        (
            "Helper.cs",
            "class Helper {\n public static void Assist() {}\n}\n",
        ),
        (
            "Top.cs",
            "class Top {\n public class Inner {\n  public void Run() { Helper.Assist(); }\n  public int Size { get { Helper.Assist(); return 1; } }\n }\n}\n",
        ),
        (
            "Helper.scala",
            "object Helper {\n  def assist(): Unit = {}\n}\n",
        ),
        (
            "Top.scala",
            "object Top {\n  class Inner {\n    def run(): Unit = { Helper.assist() }\n  }\n}\n",
        ),
    ]);
    assert_eq!(
        out_of(&nodes, &edges, "Inner.Run()", "calls"),
        ["Helper.Assist()"]
    );
    assert_eq!(out_of(&nodes, &edges, "Size", "calls"), ["Helper.Assist()"]);
    assert_eq!(
        out_of(&nodes, &edges, "Inner.run()", "calls"),
        ["Helper.assist()"]
    );
}

const KT: &str = "class OWNER {\n class Builder {\n fun setEnabled(v: Boolean) {}\n }\n}\n";

#[test]
fn test_kotlin_same_named_nested_types_preserve_both_owners() {
    same_named_nested("Types.kt", KT, "Builder", "Builder.setEnabled()", true);
}

/// The `source relation target` of every edge of the given relations, by id, without the file
/// prefix of an id in `A.kt`.
fn kt_edges(srcs: &[(&str, &str)], rels: &[&str]) -> BTreeSet<String> {
    let short = |id: &str| id.strip_prefix("a_kt_").unwrap_or(id).to_string();
    let (_, edges) = run(srcs);
    edges
        .iter()
        .filter(|e| rels.contains(&e.relation.as_str()))
        .map(|e| {
            format!(
                "{} {} {}",
                short(&e.source),
                e.relation.as_str(),
                short(&e.target)
            )
        })
        .collect()
}

fn set(want: &[&str]) -> BTreeSet<String> {
    want.iter().map(|w| (*w).to_string()).collect()
}

/// #433 (D-394): each kind of nested type, in a companion too, is a node its owner contains.
#[test]
fn test_kotlin_nested_kinds_have_nodes() {
    let src = "class Box {\n class Item {\n  fun size() {}\n  class Deep\n }\n object Obj\n interface Shape\n enum class Mode {\n  ON;\n  fun flip() {}\n }\n companion object {\n  class Made\n }\n fun mode() {}\n}\n";
    let got = kt_edges(&[("A.kt", src)], &["contains", "method", "case_of"]);
    // `Box.mode()` keeps the id it had before `Mode` was a node.
    let mode = got
        .iter()
        .find_map(|e| e.strip_prefix("box contains box_mode_"))
        .expect("the salted Mode")
        .to_string();
    let mut want = set(&[
        "a_kt contains box",
        "box contains box_item",
        "box_item method box_item_size",
        "box_item contains box_item_deep",
        "box contains box_obj",
        "box contains box_shape",
        "box contains box_made",
        "box method box_mode",
    ]);
    want.insert(format!("box contains box_mode_{mode}"));
    want.insert(format!("box_mode_{mode} case_of box_mode_{mode}_on"));
    want.insert(format!("box_mode_{mode} method box_mode_{mode}_flip"));
    assert_eq!(got, want);
}

/// #433 (D-394): the calls of and to nested members bind by scope, not to a namesake elsewhere.
#[test]
fn test_kotlin_nested_calls_bind_by_scope() {
    let other = "object Obj {\n fun make() {}\n}\nclass Item {\n fun size() {}\n}\nclass Prefs {\n fun getString(i: Int) {}\n fun log() {}\n}\n";
    for (src, want) in [
        (
            "class Box {\n object Obj {\n  fun make() {}\n }\n class Item {\n  fun size() {}\n }\n fun f(i: Item) {\n  Obj.make()\n  i.size()\n  Item()\n }\n}\n",
            &[
                "box_f calls box_obj_make",
                "box_f calls box_item_size",
                "box_f calls box_item",
            ][..],
        ),
        // Through the outer type, from a function of its package.
        (
            "class Box {\n object Obj {\n  fun make() {}\n }\n class Item {\n  fun size() {}\n }\n}\nfun main(i: Box.Item) {\n Box.Obj.make()\n i.size()\n Box.Item()\n}\n",
            &[
                "main calls box_obj_make",
                "main calls box_item_size",
                "main calls box_item",
            ],
        ),
        // A sibling, an inherited member, a member of the companion, one of an outer instance.
        (
            "open class Base {\n fun low() {}\n}\nclass Box {\n class Item : Base() {\n  fun size() {}\n  fun f() {\n   size()\n   low()\n   make()\n   top()\n  }\n }\n inner class In {\n  fun g() { own() }\n }\n fun own() {}\n companion object {\n  fun make() {}\n }\n}\nfun top() {}\n",
            &[
                "box_item_f calls box_item_size",
                "box_item_f calls base_low",
                "box_item_f calls box_make",
                "box_item_f calls top",
                "box_in_g calls box_own",
            ],
        ),
        // Only an `inner class` sees the instance members of the type around it.
        (
            "class Box {\n fun own() {}\n class Item {\n  fun f() { own() }\n }\n object Obj {\n  fun f() { own() }\n }\n}\nfun own() {}\n",
            &["box_item_f calls own", "box_obj_f calls own"],
        ),
        // `log` and `getString` may be members of the bases outside the corpus, or of a receiver
        // Kotlin infers: no method of another class by name alone.
        (
            "class Main : Activity() {\n inner class H {\n  fun f() { getString(1) }\n }\n class S {\n  fun f() { log() }\n }\n}\n",
            &[],
        ),
        // A default method of an interface goes before the outer type's.
        (
            "interface Shape {\n fun area() {}\n}\nclass Box {\n fun area() {}\n inner class Item : Shape {\n  fun f() { area() }\n }\n}\n",
            &["box_item_f calls shape_area"],
        ),
        // In an initializer the caller is the type itself.
        (
            "class Box {\n fun size() {}\n inner class Item {\n  init { this.size() }\n  val n = size()\n  fun size() {}\n }\n}\n",
            &["box_item calls box_item_size"],
        ),
        // A constant's body is in the scope of its enum.
        (
            "class Box {\n enum class Mode {\n  ON {\n   override fun f() { log() }\n  };\n  open fun f() {}\n  fun log() {}\n }\n}\n",
            &["box_mode_on_f calls box_mode_log"],
        ),
        // A receiver named like a function of the type is no type.
        (
            "class Box {\n fun Prefs() {}\n inner class Item {\n  fun f() { Prefs.log() }\n }\n}\n",
            &["box_item_f calls other_kt_prefs_log"],
        ),
    ] {
        let got = kt_edges(&[("A.kt", src), ("Other.kt", other)], &["calls"]);
        assert_eq!(got, set(want), "{src}");
    }
}

/// #433 (D-394): a base nested in a type around the nested type is that one, a qualified base the
/// one its path names, and neither a namesake elsewhere.
#[test]
fn test_kotlin_nested_bases_bind_by_scope() {
    let other = "open class State {\n fun show() {}\n}\nopen class ViewHolder\nclass Left {\n open class Part\n}\n";
    let src = "class Vm {\n sealed class State {\n  fun show() {}\n  object Loading : State() {\n   fun f() { show() }\n  }\n }\n class Row : RecyclerView.ViewHolder()\n class Bit : Left.Part()\n class Part\n}\nsealed class Res {\n object Ok : Res()\n}\n";
    let got = kt_edges(
        &[("A.kt", src), ("Other.kt", other)],
        &["calls", "inherits"],
    );
    let want = [
        "vm_state_loading inherits vm_state",
        "vm_state_loading_f calls vm_state_show",
        "vm_row inherits viewholder",
        "vm_bit inherits other_kt_left_part",
        "res_ok inherits res",
    ];
    assert_eq!(got, set(&want));
}

/// #433 (D-394): a nested type that is no `inner class` has no instance of the outer type: not for
/// a method the outer type inherits, nor has a companion `fun`; the statics of a base stay in reach.
#[test]
fn test_kotlin_nested_calls_skip_an_inherited_instance_method() {
    let base = "fun log() {}\nopen class Base {\n fun log() {}\n companion object {\n  fun make() {}\n }\n}\n";
    let main = "class Main : Base() {\n class S {\n  fun f() {\n   log()\n   make()\n  }\n }\n object O {\n  fun g() { log() }\n }\n inner class I {\n  fun h() { log() }\n }\n class C : Base() {\n  companion object {\n   fun k() { log() }\n  }\n }\n}\n";
    let obj = "object Reg : Base() {\n class T {\n  fun f() { log() }\n }\n}\n";
    let got = kt_edges(&[("A.kt", &format!("{base}{main}{obj}"))], &["calls"]);
    let want = [
        "main_s_f calls log",
        "main_s_f calls base_make",
        "main_o_g calls log",
        "main_i_h calls base_log",
        "main_c_k calls log",
        "reg_t_f calls base_log",
    ];
    assert_eq!(got, set(&want));
}

/// #433 (D-394): an import of a nested type, or of a member of an object, names that one; when it is
/// outside the corpus a nested caller gets no edge to a namesake.
#[test]
fn test_kotlin_import_of_a_nested_type() {
    let lib = "package lib\nclass Box {\n open class Item {\n  fun size() {}\n }\n companion object {\n  fun make() {}\n }\n}\n";
    let other = "package b\nopen class Item {\n fun size() {}\n}\nopen class Builder {\n fun url() {}\n}\nclass Request {\n fun make() {}\n}\n";
    let src = "package a\nimport lib.Box.Item\nimport lib.Box.Companion.make\nimport okhttp3.Request\nimport okhttp3.Request.Builder\nclass Client {\n class Call {\n  fun build(i: Item, q: Builder) {\n   Item()\n   i.size()\n   make()\n   Builder()\n   q.url()\n   Request.Builder()\n   Request.make()\n   val b: Request.Builder = x()\n   b.url()\n  }\n }\n class Sub : Item()\n class Own : Builder()\n}\nfun top() { Item() }\n";
    let got = kt_edges(
        &[("A.kt", src), ("B.kt", other), ("Lib.kt", lib)],
        &["calls", "references", "inherits"],
    );
    let want = [
        "client_call_build calls lib_kt_box_item",
        "client_call_build calls lib_kt_box_item_size",
        "client_call_build calls lib_kt_box_make",
        "client_call_build references lib_kt_box_item",
        "client_call_build references builder",
        "client_sub inherits lib_kt_box_item",
        "client_own inherits builder",
        "top calls lib_kt_box_item",
    ];
    assert_eq!(got, set(&want));
}

/// #433 (D-394): a qualified type in a nested type is the one its path names, not a namesake.
#[test]
fn test_kotlin_nested_qualified_references() {
    let src = "package a\nclass ListScreen {\n @Row.Mark(Row.Holder::class)\n class Adapter {\n  val all: List<Row.Holder> = x()\n  fun bind(h: Row.Holder, e: Map.Entry<String, Int>) {\n   h.show()\n   e.show()\n  }\n }\n}\nclass Row {\n class Holder {\n  fun show() {}\n }\n annotation class Mark\n}\n";
    let other = "package z\nclass Holder {\n fun show() {}\n}\nclass Entry {\n fun show() {}\n}\nclass Mark\n";
    let got = kt_edges(&[("A.kt", src), ("B.kt", other)], &["calls", "references"]);
    let want = [
        "listscreen_adapter references row_mark",
        "listscreen_adapter references row_holder",
        "listscreen_adapter_bind references row_holder",
        "listscreen_adapter_bind references entry",
        "listscreen_adapter_bind calls row_holder_show",
    ];
    assert_eq!(got, set(&want));
}

/// #433 (D-394): a nested implementer (a test double) counts only when no other type implements the
/// interface, so an edge of the type outside stays.
#[test]
fn test_kotlin_nested_implementer_dispatch() {
    let api = "interface Api {\n fun load()\n}\n";
    let real = "class Real : Api {\n override fun load() {}\n}\n";
    let fake = "class ATest {\n class Fake : Api {\n  override fun load() {}\n }\n}\n";
    let two = "class BTest {\n class Fake : Api {\n  override fun load() {}\n }\n}\n";
    for (srcs, want) in [
        (
            vec![api, real, fake, two],
            &["api_load dispatches_to real_load"][..],
        ),
        (vec![api, fake], &["api_load dispatches_to atest_fake_load"]),
        (vec![api, fake, two], &[]),
    ] {
        let src = srcs.concat();
        assert_eq!(
            kt_edges(&[("A.kt", &src)], &["dispatches_to"]),
            set(want),
            "{src}"
        );
    }
}

/// #433 (D-394): an extension function on a nested type, in a file or directory of the type's name,
/// answers to a receiver of that type; a method of a namesake does not.
#[test]
fn test_kotlin_extension_function_on_a_nested_type() {
    let kind = "class Token {\n enum class Kind {\n  A, B\n }\n val kind: Kind = Kind.A\n fun check() {\n  kind.isOp()\n }\n}\n";
    let vm = "class Vm {\n class State\n class Use {\n  fun f(s: State) { s.render() }\n }\n}\nfun show(s: Vm.State) { s.render() }\n";
    let calls = |srcs: &[(&str, &str)]| kt_edges(srcs, &["calls"]);
    assert_eq!(
        calls(&[("Kind.kt", &format!("{kind}fun Token.Kind.isOp() {{}}\n"))]),
        set(&["kind_kt_token_check calls kind_kt_isop"])
    );
    assert_eq!(
        calls(&[("State.kt", "fun Vm.State.render() {}\n"), ("Vm.kt", vm),]),
        set(&[
            "vm_kt_show calls state_kt_render",
            "vm_kt_vm_use_f calls state_kt_render"
        ])
    );
    let none = calls(&[
        ("Kind.kt", kind),
        ("z/Kind.kt", "package z\nclass Kind {\n fun isOp() {}\n}\n"),
    ]);
    assert_eq!(none, set(&[]));
}

/// #433 (D-394): so does an extension that the type around, its companion or its interface declares;
/// an ordinary method of the name does not.
#[test]
fn test_kotlin_member_extension_function_on_a_nested_type() {
    let calls = |file: &str, src: &str| kt_edges(&[(file, src)], &["calls"]);
    let kind = "class KindHolder {\n enum class Kind { X, Y }\n fun Kind.isOp() {}\n fun check(k: Kind) {\n  k.isOp()\n }\n}\n";
    let want = ["kind_kt_kindholder_check calls kind_kt_kindholder_isop"];
    assert_eq!(calls("Kind.kt", kind), set(&want));
    let nullable = kind.replace("fun Kind.", "private fun <T> KindHolder.Kind?.");
    assert_eq!(calls("Kind.kt", &nullable), set(&want));
    let state = "class StateBox {\n class State\n companion object {\n  fun State.render() {}\n }\n fun check(k: State) {\n  k.render()\n }\n}\n";
    assert_eq!(
        calls("State.kt", state),
        set(&["state_kt_statebox_check calls state_kt_statebox_render"])
    );
    let vm = "interface Labels {\n fun Vm.State.label() {}\n}\nclass Vm : Labels {\n class State {\n  fun x() {}\n }\n fun show(s: State) {\n  s.label()\n }\n}\n";
    assert_eq!(
        calls("State.kt", vm),
        set(&["state_kt_vm_show calls state_kt_labels_label"])
    );
    // `close` is one of a base outside the corpus.
    let plain = "class Holder {\n class State : Ext()\n fun close(s: State) {\n  s.close()\n }\n fun end(s: State) {\n  s.close()\n }\n}\n";
    assert_eq!(calls("State.kt", plain), set(&[]));
}

/// #433 (D-394): a nested type calls through a type nested in a Java type of the corpus, by path, by
/// import or as a declared type, and not through a namesake of it.
#[test]
fn test_kotlin_nested_calls_through_a_nested_java_type() {
    let java = |pkg: &str, name: &str| {
        format!(
            "package {pkg};\npublic class {name} {{\n public static class Item {{\n  public void size() {{}}\n  public static void make() {{}}\n }}\n}}\n"
        )
    };
    let (lib, other) = (java("lib", "Box"), java("other", "Crate"));
    let calls = |src: &str| {
        let srcs = [("Box.java", &*lib), ("o/Crate.java", &other), ("A.kt", src)];
        let mut got = kt_edges(&srcs, &["calls"]);
        got.retain(|e| e.starts_with("top_in"));
        got
    };
    let path = "class Top {\n class In {\n  val a = Box.Item.make()\n  fun f(b: Box.Item) { b.size() }\n }\n}\n";
    let want = set(&[
        "top_in calls box_java_box_item_make",
        "top_in_f calls box_java_box_item_size",
    ]);
    assert_eq!(calls(&format!("package app\nimport lib.Box\n{path}")), want);
    // A wildcard import tells no name: the path alone does.
    assert_eq!(calls(&format!("package app\nimport lib.*\n{path}")), want);
    let item = path.replace("Box.Item", "Item");
    assert_eq!(
        calls(&format!("package app\nimport lib.Box.Item\n{item}")),
        want
    );
    // Outside the corpus.
    assert_eq!(
        calls(&format!("package app\nimport ext.Box\n{path}")),
        set(&[])
    );
}

/// #433 (D-394): a type that the type around inherits goes before a top-level namesake, in a
/// reference and as a base.
#[test]
fn test_kotlin_nested_reference_to_an_inherited_type() {
    let base = "open class Base {\n open class Item {\n  fun size() {}\n }\n}\n";
    let sub = "class Sub : Base() {\n class In {\n  fun g(i: Item) { i.size() }\n }\n class Own : Item()\n}\n";
    let top = "open class Item {\n fun size() {}\n}\n";
    let rels = ["calls", "references", "inherits"];
    let want = set(&[
        "sub inherits base",
        "sub_in_g calls base_item_size",
        "sub_in_g references base_item",
        "sub_own inherits base_item",
    ]);
    let one = format!("{base}{sub}");
    assert_eq!(kt_edges(&[("A.kt", &one), ("B.kt", top)], &rels), want);
    // From another package, by a wildcard import; a type outside the types around stays.
    let base = format!("package lib\n{base}");
    let sub = format!(
        "package app\nimport lib.*\n{sub}class Two {{\n class In {{\n  fun h(i: Item) {{}}\n }}\n}}\n"
    );
    let top = format!("package app\n{top}");
    let got = kt_edges(&[("A.kt", &sub), ("B.kt", &top), ("Base.kt", &base)], &rels);
    let want = [
        "sub inherits base_kt_base",
        "sub_in_g calls base_kt_base_item_size",
        "sub_in_g references base_kt_base_item",
        "sub_own inherits base_kt_base_item",
        "two_in_h references b_kt_item",
    ];
    assert_eq!(got, set(&want));
    // A Java type's: it has no definition to bind, so the reference stays a stub.
    let java = "package lib;\npublic class Base {\n public static class Item {}\n}\n";
    let got = kt_edges(
        &[("A.kt", &sub), ("B.kt", &top), ("Base.java", java)],
        &rels,
    );
    assert!(
        !got.iter()
            .any(|e| e.starts_with("sub") && e.contains("b_kt_item")),
        "{got:?}"
    );
}

/// #433 (D-394): a type inherited from a Java superclass of a Java superclass goes before a
/// top-level namesake too: a reference to it is a stub.
#[test]
fn test_kotlin_nested_reference_to_a_type_of_a_farther_java_base() {
    let base = "package p;\npublic class JBase {\n public static class Item {\n  public void size() {}\n }\n}\n";
    let sub = "package p;\npublic class JSub extends JBase { }\n";
    let item = "package p\nopen class Item {\n fun size() {}\n}\n";
    let user = "package p\nclass K : JSub() {\n class In {\n  fun f(i: Item) {\n   i.size()\n  }\n }\n class Own : Item() {\n  fun go() {\n   size()\n  }\n }\n}\n";
    let edges = |base: &str, sub: &str, user: &str| {
        let srcs = [
            ("JBase.java", base),
            ("JSub.java", sub),
            ("Item.kt", item),
            ("Use.kt", user),
        ];
        let mut got = kt_edges(&srcs, &["calls", "references", "inherits"]);
        got.retain(|e| e.starts_with("use_kt_k_") && !e.contains(" use_kt"));
        got
    };
    let want = set(&["use_kt_k_in_f calls jbase_java_jbase_item_size"]);
    assert_eq!(edges(base, sub, user), want);
    // Java types nested in Java types, a qualified base.
    let base = base.replace("JBase {", "Box {\n public static class JBase {") + "}\n";
    let sub =
        "package p;\npublic class Out {\n public static class JSub extends Box.JBase { }\n}\n";
    let got = edges(&base, sub, &user.replace("JSub()", "Out.JSub()"));
    assert!(!got.iter().any(|e| e.contains(" item_kt")), "{got:?}");
    // The nearest type around that has the name.
    let near = "package p\nclass Top {\n open class Item\n class K : JBase() {\n  class In : Item()\n }\n}\n";
    let base = "package p;\npublic class JBase {\n public static class Item {}\n}\n";
    let got = kt_edges(&[("JBase.java", base), ("Use.kt", near)], &["inherits"]);
    assert!(!got.iter().any(|e| e.ends_with("top_item")), "{got:?}");
}

/// #433 (D-394): a Java base outside the corpus is no lone type of its name: a base written with a
/// qualifier or imported is the one it names, or none.
#[test]
fn test_kotlin_a_java_base_outside_the_corpus_is_no_namesake() {
    let item = "package p\nopen class Item {\n fun size() {}\n}\n";
    let user = "package p\nclass K : JSub() {\n class In {\n  fun f(i: Item) {\n   i.size()\n  }\n }\n class Own : Item()\n}\n";
    let edges = |adapter: &str, sub: &str| {
        let srcs = [
            ("Adapter.java", adapter),
            ("JSub.java", sub),
            ("Item.kt", item),
            ("Use.kt", user),
        ];
        let mut got = kt_edges(&srcs, &["calls", "references", "inherits"]);
        got.retain(|e| e.starts_with("use_kt_k_"));
        got
    };
    let top = "package x;\npublic class Adapter {\n public static class Item {\n  public void size() {}\n }\n}\n";
    let inner = "package x;\npublic class Box {\n public static class Adapter {\n  public static class Item {\n   public void size() {}\n  }\n }\n}\n";
    // Two `Item.size`: the call to a top-level type binds by name, so to none.
    let right = set(&[
        "use_kt_k_in_f references item_kt_item",
        "use_kt_k_own inherits item_kt_item",
    ]);
    for (adapter, sub) in [
        (
            top,
            "import w.RecyclerView; class JSub extends RecyclerView.Adapter<X> {}",
        ),
        (top, "class JSub extends w.RecyclerView<X>.Adapter {}"),
        (top, "import w.Adapter; class JSub extends Adapter {}"),
        (top, "import w.*; class JSub extends Adapter {}"),
        (
            inner,
            "import w.RecyclerView; class JSub extends RecyclerView.Adapter {}",
        ),
        (inner, "import w.*; class JSub extends Adapter {}"),
    ] {
        assert_eq!(
            edges(adapter, &format!("package p;\n{sub}\n")),
            right,
            "{sub}"
        );
    }
    // The one it names is followed.
    for (adapter, sub) in [
        (top, "class JSub extends x.Adapter<X> {}"),
        (top, "import x.*; class JSub extends Adapter {}"),
        (inner, "import x.Box; class JSub extends Box.Adapter {}"),
        (inner, "import x.*; class JSub extends Box.Adapter {}"),
        (inner, "class JSub extends x.Box.Adapter {}"),
        (inner, "import x.Box.*; class JSub extends Adapter {}"),
    ] {
        let got = edges(adapter, &format!("package p;\n{sub}\n"));
        assert!(!got.iter().any(|e| e.contains(" item_kt")), "{sub} {got:?}");
    }
}

/// #433 (D-394): a Java base whose full name several types of the corpus have, or a Groovy or Scala
/// one, is the type that its `inherits` edge names.
#[test]
fn test_kotlin_a_java_base_of_several_modules_or_another_language() {
    let java = "package p;\npublic class Base {\n public void go() {}\n public void hop() {}\n}\n";
    let groovy = java.replace("package p;", "package p");
    let scala =
        "package p\nclass Base {\n def go(): Unit = {}\n def hop(): Unit = {}\n}\nobject Base\n";
    let braced = "package o {\n class Other\n}\npackage p {\n class Base {\n  def go(): Unit = {}\n  def hop(): Unit = {}\n }\n}\n";
    let sub = "package p;\npublic class JSub extends Base {}\n";
    let user = "package p\nclass K : JSub() {\n inner class Inn {\n  val v = go()\n  init {\n   hop()\n  }\n  fun g() {\n   go()\n  }\n }\n}\n";
    let want = |base: &str| {
        BTreeSet::from([
            format!("m1_use_kt_k_inn calls {base}_go"),
            format!("m1_use_kt_k_inn calls {base}_hop"),
            format!("m1_use_kt_k_inn_g calls {base}_go"),
        ])
    };
    let calls = |srcs: &[(&str, &str)]| {
        let mut srcs = srcs.to_vec();
        srcs.extend([("m1/JSub.java", sub), ("m1/Use.kt", user)]);
        kt_edges(&srcs, &["calls"])
    };
    let twice = [("m1/Base.java", java), ("m2/Base.java", java)];
    assert_eq!(calls(&twice), want("m1_base_java_base"));
    assert_eq!(
        calls(&[("m1/Base.groovy", &groovy)]),
        want("m1_base_groovy_base")
    );
    for src in [scala, braced] {
        assert_eq!(calls(&[("m1/Base.scala", src)]), want("m1_base_scala_base"));
    }
    // One of another package is no base.
    let far = groovy.replace("package p", "package x");
    assert_eq!(calls(&[("m1/Base.groovy", &far)]), BTreeSet::new());
}

/// #433 (D-394): a Java base that is a member type its owner, or a type around, inherits.
#[test]
fn test_kotlin_a_java_base_that_is_an_inherited_member_type() {
    let adapter =
        "public static class Adapter {\n  public void go() {}\n  public static class Item {}\n }";
    let base = format!("package p;\npublic class Base {{\n {adapter}\n}}\n");
    let far = format!("package x;\npublic class Base {{\n {adapter}\n}}\n");
    let iface = format!("package p;\npublic interface Base {{\n {adapter}\n}}\n");
    let item = "package p\nopen class Item {\n fun size() {}\n}\n";
    let sub = "package p;\npublic class Sub extends Base {}\n";
    for (base, sub, outer, k) in [
        (
            &base,
            sub,
            "public class JSub extends Sub.Adapter {}",
            "JSub",
        ),
        (
            &far,
            "package x;\npublic class Sub extends Base {}\n",
            "import x.Sub;\npublic class JSub extends Sub.Adapter {}",
            "JSub",
        ),
        (
            &base,
            sub,
            "import java.util.*;\npublic class JOut extends Sub {\n public static class JSub extends Adapter {}\n}",
            "JOut.JSub",
        ),
        (
            &iface,
            "package p;\npublic class Sub implements p.Base {}\n",
            "import java.util.*;\npublic class JOut extends Sub {\n public static class JSub extends Adapter {}\n}",
            "JOut.JSub",
        ),
    ] {
        let outer = format!("package p;\n{outer}\n");
        let user = format!(
            "package p\nclass K : {k}() {{\n class In {{\n  fun f(i: Item) {{}}\n }}\n class Own : Item()\n}}\n"
        );
        let srcs = [
            ("Base.java", base.as_str()),
            ("Sub.java", sub),
            ("J.java", &outer),
            ("Item.kt", item),
            ("Use.kt", &user),
        ];
        let mut got = kt_edges(&srcs, &["references", "inherits"]);
        got.retain(|e| e.starts_with("use_kt_k_"));
        // The `Item` of `Adapter` has no definition: a stub.
        let want = [
            "use_kt_k_in_f references use_kt_item",
            "use_kt_k_own inherits use_kt_item",
        ];
        assert_eq!(got, set(&want), "{outer}");
    }
}

/// #433 (D-394): a `static` method of a Java or Groovy superclass is in scope in every nested type.
#[test]
fn test_kotlin_nested_call_of_an_inherited_java_static() {
    let base = "package p;\npublic class Base {\n public int stat(int n) { return n; }\n public static int stat() { return 1; }\n public void inst() {}\n}\n";
    let user = "package p\nclass K : Base() {\n object O {\n  val s = stat()\n  val i = inst()\n }\n class N {\n  val s = stat()\n  fun f() {\n   stat()\n   inst()\n  }\n }\n}\n";
    for (file, id) in [("Base.java", "base_java"), ("Base.groovy", "base_groovy")] {
        let got = kt_edges(&[(file, base), ("Use.kt", user)], &["calls"]);
        let want: BTreeSet<_> = ["o", "n", "n_f"]
            .map(|k| format!("use_kt_k_{k} calls {id}_base_stat"))
            .into();
        let first: BTreeSet<_> = (got.iter())
            .map(|e| e.trim_end_matches("_int").to_string())
            .collect();
        assert_eq!(first, want, "{file}: {got:?}");
    }
}

/// #433 (D-394): below 64 levels a nested type has a node only for the calls of its initializers,
/// as before, so the ids do not grow with the depth (38 s at 10,000 levels).
#[test]
fn test_kotlin_types_nested_past_64_levels_have_no_node() {
    let nest = |n: usize, last: &str| {
        let open: String = (0..n)
            .map(|i| format!("class N{i} {{\n fun f{i}() {{ g{i}() }}\n"))
            .collect();
        let src = format!("{open}{last}{}", "}\n".repeat(n));
        let run = move || crate::extract::file_from_bytes("A.kt", src.as_bytes());
        let thread = std::thread::Builder::new().stack_size(256 << 20);
        thread
            .spawn(run)
            .expect("a thread")
            .join()
            .expect("a result")
    };
    let start = std::time::Instant::now();
    let r = nest(3000, "");
    assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
    let types = r
        .nodes
        .iter()
        .filter(|n| n.label.starts_with('N') && !n.label.contains('.'));
    assert_eq!(types.count(), 65);
    let r = nest(70, "val x = go()\n");
    assert!(r.nodes.iter().any(|n| n.label == "N69"));
    assert!(!r.nodes.iter().any(|n| n.label == "N69.f69()"));
}

/// #433 (D-394): the scopes around a call are not read once per call: large and deep types stay
/// fast (a debug build took 12 s for 1000 methods).
#[test]
fn test_kotlin_large_and_deep_types_stay_fast() {
    let calls = " a()\n b()\n c()\n d()\n e()\n".repeat(2);
    let wide: String = (0..1000)
        .map(|i| format!(" fun m{i}() {{\n{calls} }}\n"))
        .collect();
    let deep = 60;
    let nest = |i| format!("class N{i} {{\n fun f{i}() {{ g{i}() }}\n");
    let mut src = format!("class Wide {{\n{wide}}}\n");
    src.extend((0..deep).map(nest));
    src.push_str(&"}\n".repeat(deep));
    let start = std::time::Instant::now();
    let r = crate::extract::file_from_bytes("A.kt", src.as_bytes());
    assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
    assert_eq!(r.calls.len(), 10_000 + deep);
}

/// #433 (D-394): a nested Kotlin type is no rival of a Java, C++ or C# type of its name, nor of
/// the one Java implementer of an interface.
#[test]
fn test_kotlin_nested_types_take_no_namesake_edge() {
    let srcs = [
        (
            "Builder.java",
            "class Builder {\n Builder size(int n) { return this; }\n void setEnabled(boolean b) {}\n}\n",
        ),
        (
            "Loader.java",
            "class Loader {\n void run() { new Builder().size(1).setEnabled(true); }\n}\n",
        ),
        (
            "Repo.java",
            "interface Repo {\n void save();\n}\nclass Real implements Repo {\n public void save() {}\n}\n",
        ),
        ("b.hpp", "struct Shape { int x; };\n"),
        ("u.cpp", "struct Use { Shape b; };\nvoid g(Shape b) {}\n"),
        (
            "a/Unit.cs",
            "namespace A { public class Unit { public void Go() {} } }\n",
        ),
        (
            "b/Use.cs",
            "namespace B { public class Use { public Unit F; public void M(Unit q) {} } }\n",
        ),
    ];
    let kt = "fun go() {}\nclass Box {\n class Builder {\n  val x = go()\n  fun setEnabled() {}\n }\n class Shape {\n  val x = go()\n }\n class Unit {\n  val x = go()\n }\n class Fake : Repo {\n  override fun save() {}\n }\n}\n";
    let rels = ["calls", "references", "implements", "dispatches_to"];
    let without = kt_edges(&srcs, &rels);
    assert!(without.contains("loader_java_loader_run calls builder_java_builder_setenabled"));
    assert!(without.contains("u_cpp_use references b_hpp_shape"));
    assert!(without.contains("repo_java_repo_save dispatches_to repo_java_real_save"));
    let mut all = srcs.to_vec();
    all.push(("A.kt", kt));
    let with = kt_edges(&all, &rels);
    let lost: Vec<_> = without.difference(&with).collect();
    assert!(lost.is_empty(), "{lost:?}");
}

/// `relation source -> file:line` of the target ("-" for a stub) of each edge that names a type,
/// sorted.
fn java_type_edges(srcs: &[(&str, &str)]) -> Vec<String> {
    let (nodes, edges) = run(srcs);
    let node = |id: &str| nodes.iter().find(|n| n.id == id).expect("node");
    let mut out: Vec<String> = edges
        .iter()
        .filter(|e| {
            matches!(
                e.relation.as_str(),
                "references" | "inherits" | "implements" | "dispatches_to" | "calls"
            )
        })
        .map(|e| {
            let t = node(&e.target);
            let at = if t.source_file.is_empty() {
                "-".to_string()
            } else {
                format!("{}:{}", t.source_file, t.source_location)
            };
            format!("{} {} -> {at}", e.relation, node(&e.source).label)
        })
        .collect();
    out.sort();
    out
}

/// #865: a type written `Outer.Nested` as a supertype, a return, field or parameter type is the
/// nested one, in the file, by import, by package and by its full name.
#[test]
fn test_java_qualified_nested_type_reference_binds() {
    let host = "package a;\npublic class Host {\n  public static class Base { public void up() {} }\n  public interface L {\n    void onClick();\n  }\n}\n";
    let got = java_type_edges(&[
        ("a/Host.java", host),
        (
            "b/Host.java",
            "package b;\npublic class Host {\n  static class Base<T> {}\n}\n",
        ),
        (
            "c/U.java",
            "package c;\nimport a.Host;\nclass U extends Host.Base implements Host.L {\n  Host.Base fld;\n  public void onClick() {}\n  void in(Host.Base p) {}\n  b.Host.Base full() { return null; }\n}\n",
        ),
        (
            "c/W.java",
            "package c;\nimport b.*;\nclass W { Host.Base<String> w() { return null; } }\n",
        ),
        (
            "b/S.java",
            "package b;\nclass S { Host.Base s() { return null; } }\n",
        ),
    ]);
    assert_eq!(
        got,
        [
            "dispatches_to L.onClick() -> c/U.java:L5",
            "implements U -> a/Host.java:L4",
            "inherits U -> a/Host.java:L3",
            "references S.s() -> b/Host.java:L3",
            "references U -> a/Host.java:L3",
            "references U.full() -> b/Host.java:L3",
            "references U.in() -> a/Host.java:L3",
            "references W.w() -> b/Host.java:L3",
        ]
    );
}

/// A name in scope hides a top-level one, before or after its use.
#[test]
fn test_java_qualified_nested_type_starts_in_scope() {
    let got = java_type_edges(&[(
        "Out.java",
        "class Out {\n  Mid.Leaf y() { return null; }\n  static class Two extends Mid.Leaf {\n    Mid.Leaf z() { return null; }\n  }\n  static class Mid {\n    static class Leaf {}\n  }\n}\nclass Mid {\n  static class Leaf {}\n}\nclass Far { Mid.Leaf f() { return null; } }\n",
    )]);
    assert_eq!(
        got,
        [
            "inherits Two -> Out.java:L7",
            "references Far.f() -> Out.java:L11",
            "references Out.y() -> Out.java:L7",
            "references Two.z() -> Out.java:L7",
        ]
    );
}

/// `View.Listener` of a `View` outside the corpus, or of one that has no such member, is no other
/// `Listener`. #931: a call finds the method that a nested base declares.
#[test]
fn test_java_unproven_qualified_nested_type_stays_a_stub() {
    let got = java_type_edges(&[
        (
            "z/Listener.java",
            "package z;\npublic interface Listener { void onClick(); }\n",
        ),
        ("d/Known.java", "package d;\nclass Known {}\n"),
        (
            "d/Client.java",
            "package d;\nimport other.View;\nclass Client implements View.Listener {\n  public void onClick() {}\n  Known.Listener k() { return null; }\n}\n",
        ),
        (
            "d/Kid.java",
            "package d;\nclass Kid extends Holder.Base { void go() { onClick(); } }\n",
        ),
        (
            "d/Holder.java",
            "package d;\nclass Holder { static class Base { void onClick() {} } }\n",
        ),
    ]);
    assert_eq!(
        got,
        [
            "calls Kid.go() -> d/Holder.java:L2",
            "implements Client -> -",
            "inherits Kid -> d/Holder.java:L2",
            "references Client.k() -> -",
        ]
    );
}

fn pairs(nodes: &[Node], edges: &[Edge], rel: &str) -> BTreeSet<(String, String)> {
    let at = |id: &str| {
        let n = nodes.iter().find(|n| n.id == id);
        n.map(|n| format!("{}@{}", n.label, n.source_file))
            .unwrap_or_default()
    };
    edges
        .iter()
        .filter(|e| e.relation.as_str() == rel)
        .map(|e| (at(&e.source), at(&e.target)))
        .collect()
}

/// A Java reference to a nested type in scope binds it, not a namesake of another file.
#[test]
fn java_refs_to_nested_types_in_scope() {
    let (nodes, edges) = run(&[
        (
            "Use.java",
            "class Use {\n  interface Node {}\n  static class Leaf { Leaf next; }\n  Node get(Leaf l) { return null; }\n}\n",
        ),
        ("Node.java", "public interface Node {}\n"),
    ]);
    let refs = pairs(&nodes, &edges, "references");
    let want = [
        ("Use.get()@Use.java", "Leaf@Use.java"),
        ("Use.get()@Use.java", "Node@Use.java"),
    ];
    let want: BTreeSet<_> = want.map(|(a, b)| (a.to_string(), b.to_string())).into();
    assert_eq!(refs, want);
}

/// An enum's member types are in scope in the bodies of its constants, and so are the owner's.
#[test]
fn java_enum_constant_bodies_see_nested_types() {
    let (nodes, edges) = run(&[
        (
            "Use.java",
            "class Use {\n  interface Node {}\n  enum Kind {\n    A { Node f(Leaf l) { return null; } };\n    static class Leaf {}\n  }\n}\n",
        ),
        ("Node.java", "public interface Node {}\n"),
        ("Leaf.java", "public class Leaf {}\n"),
    ]);
    let want = [
        ("A.f()@Use.java", "Leaf@Use.java"),
        ("A.f()@Use.java", "Node@Use.java"),
    ];
    let want: BTreeSet<_> = want.map(|(a, b)| (a.to_string(), b.to_string())).into();
    assert_eq!(pairs(&nodes, &edges, "references"), want);
}

/// A type nested out of scope leaves the name to the top-level type.
#[test]
fn java_type_nested_out_of_scope_does_not_hide_the_top_level_one() {
    let (nodes, edges) = run(&[
        (
            "A.java",
            "class A {\n  static class M { static class Conf {} }\n  enum E { X { Conf c(Conf q) { return null; } }; }\n}\n",
        ),
        ("Conf.java", "class Conf {}\n"),
    ]);
    let want = ("X.c()@A.java".to_string(), "Conf@Conf.java".to_string());
    assert_eq!(pairs(&nodes, &edges, "references"), BTreeSet::from([want]));
}

/// The `from -rel-> to@file` edges, `to@` for a stub.
fn scala_type_edges(srcs: &[(&str, &str)]) -> BTreeSet<String> {
    let (nodes, edges) = run(srcs);
    let node = |id| nodes.iter().find(|n| n.id == id);
    edges
        .iter()
        .filter(|e| {
            matches!(
                e.relation.as_str(),
                "inherits" | "mixes_in" | "references" | "requires"
            )
        })
        .filter_map(|e| {
            let (from, to) = (node(e.source)?, node(e.target)?);
            let rel = e.relation.as_str();
            Some(format!(
                "{} {rel} {}@{}",
                from.label, to.label, to.source_file
            ))
        })
        .collect()
}

/// #938: a Scala type nested in another has its bases and the types of its class parameters.
#[test]
fn test_scala_nested_type_has_bases_and_class_parameter_types() {
    let got = scala_type_edges(&[(
        "A.scala",
        "class Point\nobject Ops {\n  class In(p: Point) extends Shape\n}\n",
    )]);
    let want = ["In inherits Shape@", "In references Point@A.scala"];
    assert_eq!(got, want.map(str::to_string).into());
}

/// #938: no namesake where the name can come from elsewhere: an import, a base of the type
/// around it, a qualified name, a type alias or another package.
#[test]
fn test_scala_nested_type_takes_no_namesake() {
    let namesake = ("x/Shape.scala", "package x\ntrait Shape\n");
    for src in [
        "import ext.Shape\nobject Ops { class In extends Shape }\n",
        "import ext.{Shape => S, Other}\nobject Ops { class In extends Shape }\n",
        "import ext._\nobject Ops { class In extends Shape }\n",
        "object Ops extends Lib { class In extends Shape }\n",
        "object Ops { self: Lib => class In extends Shape }\n",
        "object Ops { class In extends ext.Shape }\n",
        "object Ops { case class In() derives ext.Shape }\n",
        "object Ops { type Shape = Int; class In(s: Shape) }\n",
        "package y\nobject Ops { class In extends Shape }\n",
    ] {
        let got = scala_type_edges(&[namesake, ("A.scala", src)]);
        let bound = got
            .iter()
            .any(|e| e.starts_with("In ") && e.ends_with("x/Shape.scala"));
        assert!(!bound, "{src}: {got:?}");
    }
    // Nor where neither file declares a package.
    let got = scala_type_edges(&[
        ("x/Shape.scala", "trait Shape\n"),
        ("x/A.scala", "object Ops { class In extends Shape }\n"),
    ]);
    assert!(got.contains("In inherits Shape@"), "{got:?}");
    let src = "package x\nobject Ops { class In extends Shape }\n";
    let got = scala_type_edges(&[namesake, ("x/A.scala", src)]);
    assert!(got.contains("In inherits Shape@x/Shape.scala"), "{got:?}");
}

/// #985: a nested type and its methods name a sibling, declared before or after, and a type
/// further out; not a type parameter, a qualified name or an `object`.
#[test]
fn test_scala_nested_type_names_a_sibling() {
    let got = scala_type_edges(&[(
        "A.scala",
        "object Ops extends App {\n  class U(s: Sib) extends T {\n    def f(a: Sib): T = null\n    class D extends Sib\n  }\n  trait T\n  class Sib\n  object O\n  class G[Sib](s: Sib) extends ext.T\n  class P(o: O, p: P)\n}\n",
    )]);
    let want = [
        "D inherits Sib@A.scala",
        "Ops inherits App@",
        "U inherits T@A.scala",
        "U references Sib@A.scala",
        "U.f() references Sib@A.scala",
        "U.f() references T@A.scala",
    ];
    assert_eq!(got, want.map(str::to_string).into());
}

/// #987: a member of an outer type names its own nested type.
#[test]
fn test_scala_outer_member_names_its_nested_type() {
    let got = scala_type_edges(&[(
        "A.scala",
        "object Ops {\n  class A\n  def mk: A = null\n  val one: Option[A] = None\n  type L = List[A]\n}\n",
    )]);
    let want = ["Ops references A@A.scala", "Ops.mk() references A@A.scala"];
    for w in want {
        assert!(got.contains(w), "{w}: {got:?}");
    }
}

/// A nested type has the references of its `val`, `var`, `type` and self type, and the methods
/// of its extensions.
#[test]
fn test_scala_nested_type_has_field_self_type_and_extension_refs() {
    let got = scala_type_edges(&[(
        "A.scala",
        "class P\ntrait Q\nclass R\nobject Ops {\n  class S\n  object In {\n    val p: P = null\n    type T = R\n    extension (s: S) def f(q: Q): P = null\n  }\n  trait U {\n    self: Q =>\n    var s: S = null\n  }\n}\n",
    )]);
    for w in [
        "In references P@A.scala",
        "In references R@A.scala",
        "U requires Q@A.scala",
        "U references S@A.scala",
        "S.f() references Q@A.scala",
        "S.f() references P@A.scala",
    ] {
        assert!(got.contains(w), "{w}: {got:?}");
    }
}

/// A qualified name or an import that names the package binds its type there; a nested type
/// that an import or a base of the type around brings in is the one of the file.
#[test]
fn test_scala_nested_type_follows_qualifiers_and_imports() {
    let shape = ("x/Shape.scala", "package x\ntrait Shape\n");
    for src in [
        "package y\nobject Ops { class In extends x.Shape }\n",
        "package y\nimport x.Shape\nobject Ops { class In extends Shape }\n",
        "package y\nimport x.{Other, Shape}\nobject Ops { class In extends Shape }\n",
    ] {
        let got = scala_type_edges(&[shape, ("A.scala", src)]);
        assert!(
            got.contains("In inherits Shape@x/Shape.scala"),
            "{src}: {got:?}"
        );
    }
    for src in [
        "object Ops { object H { class Shape }\n  import H._\n  class In extends Shape }\n",
        "object Ops { object H { class Shape }\n  import H.Shape\n  class In extends Shape }\n",
        "object Ops { trait H { class Shape }\n  object B extends H { class In extends Shape } }\n",
    ] {
        let got = scala_type_edges(&[shape, ("A.scala", src)]);
        assert!(got.contains("In inherits Shape@A.scala"), "{src}: {got:?}");
    }
    // An edge to a stub where nothing tells which `Shape` it is, as upstream has one.
    let got = scala_type_edges(&[
        shape,
        (
            "A.scala",
            "object Ops extends Lib { class In extends Shape }\n",
        ),
    ]);
    assert!(got.contains("In inherits Shape@"), "{got:?}");
    // Nor does a base bring in a type that another type of the file declares.
    let got = scala_type_edges(&[(
        "A.scala",
        "object H { class Shape }\nobject Ops extends Lib { class In extends Shape }\n",
    )]);
    assert!(got.contains("In inherits Shape@"), "{got:?}");
}

/// An `import` line that the grammar cannot read stops nothing.
#[test]
fn test_scala_broken_import_keeps_the_types() {
    for src in [
        "import a.} {b\nobject Ops { class In extends Ops }\n",
        "import a.{b\nobject Ops { class In extends Ops }\n",
        "import , ,\nobject Ops { class In extends Ops }\n",
    ] {
        run(&[("A.scala", src)]);
    }
}
