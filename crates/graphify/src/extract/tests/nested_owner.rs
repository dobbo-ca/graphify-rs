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
fn test_java_nested_own_types_and_owner_params_are_not_refs() {
    let (nodes, edges) = run(&[
        ("Builder.java", "class Builder {\n}\n"),
        ("A.java", "class A {\n}\n"),
        ("T.java", "class T {\n}\n"),
        (
            "Foo.java",
            "class Foo<T> {\n static class Builder {\n  Builder size(int n) { return this; }\n }\n static class A {\n  B make() { return null; }\n }\n static class B {\n  A back() { return null; }\n  T get() { return null; }\n }\n}\n",
        ),
    ]);
    for m in ["Builder.size()", "B.make()", "B.back()", "B.get()"] {
        assert_eq!(
            out_of(&nodes, &edges, m, "references"),
            [] as [&str; 0],
            "{m}"
        );
    }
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
