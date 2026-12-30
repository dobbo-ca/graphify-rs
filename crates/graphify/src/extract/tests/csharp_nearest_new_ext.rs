//! #1000 (nearest copy of a type on the call path), #1008 (two namespaces of one file) and
//! #998 (extension calls on out-of-corpus, chained and static-chain receivers).

use super::csharp_calls_tests::cs_call_edges;
use super::csharp_tests::run;

fn has(edges: &[String], from: &str, to: &str) -> bool {
    let p = format!("{from} -> {to} ");
    edges.iter().any(|e| e.starts_with(&p))
}

#[test]
fn test_cs_typed_call_binds_the_nearest_copy() {
    let iface = "namespace Core { public interface IThing { void Run(); } }\n";
    let thing =
        "using Core;\nnamespace Infra { public class Thing : IThing { public void Run() {} } }\n";
    let consumer = "using Core;\nnamespace Infra { public class Consumer {\n  IThing _thing;\n  public void Go() { _thing.Run(); }\n  public void Make() { Thing t = new Thing(); t.Run(); }\n} }\n";
    let web = "using Core;\nnamespace Web { public class Startup { IThing _t; public void Boot() { _t.Run(); } } }\n";
    let mut srcs = Vec::new();
    for root in ["app", "app-feature"] {
        for (name, src) in [
            ("Core/IThing.cs", iface),
            ("Infra/Thing.cs", thing),
            ("Infra/Consumer.cs", consumer),
        ] {
            srcs.push((format!("{root}/{name}"), src));
        }
    }
    srcs.push(("web/Startup.cs".to_string(), web));
    let srcs: Vec<(&str, &str)> = srcs.iter().map(|(f, s)| (f.as_str(), *s)).collect();
    let x = run(&srcs);
    let of = |label: &str, file: &str| {
        let at = |n: &&crate::model::Node| n.label == label && n.source_file == *file;
        x.nodes.iter().find(at).map(|n| n.id).expect("node")
    };
    let calls = |from: (&str, &str), to: (&str, &str)| {
        let (s, t) = (of(from.0, from.1), of(to.0, to.1));
        x.edges
            .iter()
            .any(|e| e.relation.as_str() == "calls" && e.source == s && e.target == t)
    };
    for root in ["app", "app-feature"] {
        let at = |f: &str| format!("{root}/{f}");
        let c = at("Infra/Consumer.cs");
        assert!(
            calls(
                ("Consumer.Go()", &c),
                ("IThing.Run()", &at("Core/IThing.cs"))
            ),
            "{root}: {:?}",
            x.edges
        );
        assert!(
            calls(
                ("Consumer.Make()", &c),
                ("Thing.Run()", &at("Infra/Thing.cs"))
            ),
            "{root}: {:?}",
            x.edges
        );
    }
    let boot = ("Startup.Boot()", "web/Startup.cs");
    assert!(
        calls(boot, ("IThing.Run()", "app/Core/IThing.cs")),
        "{:?}",
        x.edges
    );
}

#[test]
fn test_cs_two_namespaces_of_one_file_are_two_types() {
    let app = "namespace Alpha { public partial class Service { public void Create() { this.Own(); } void Own() {} } public partial class Service { } public class F { void M() { new Service(); } } }\nnamespace Beta { public class Service { public void Create() { this.Own(); } void Own() {} } public class F2 { void M() { new Service(); } } }\nnamespace Other { public class C { void A() { new Alpha.Service(); } void B() { new Beta.Service(); } void X() { new Service(); } } }\n";
    let x = run(&[("App.cs", app)]);
    let types: Vec<_> = x.nodes.iter().filter(|n| n.label == "Service").collect();
    assert_eq!(types.len(), 2, "{types:?}");
    assert_eq!(
        x.nodes
            .iter()
            .filter(|n| n.label == "Service.Create()")
            .count(),
        2
    );
    let id = |line: &str| {
        types
            .iter()
            .find(|n| n.source_location == *line)
            .map(|n| n.id)
            .expect("type")
    };
    let (alpha, beta) = (id("L1"), id("L2"));
    let made = |from: &str| -> Vec<_> {
        let src = &x.nodes.iter().find(|n| n.label == from).expect("caller").id;
        x.edges
            .iter()
            .filter(|e| e.relation.as_str() == "calls" && &e.source == src)
            .map(|e| e.target)
            .collect()
    };
    assert_eq!(made("F.M()"), [alpha]);
    assert_eq!(made("F2.M()"), [beta]);
    assert_eq!(made("C.A()"), [alpha]);
    assert_eq!(made("C.B()"), [beta]);
    assert!(made("C.X()").is_empty());
}

#[test]
fn test_cs_qualified_new_reads_the_namespace() {
    let app = "namespace Alpha { class Service {} }\nnamespace Other { class C { void B() { new Beta.Service(); } } }\n";
    let b = "namespace Beta { public class Service {} }\n";
    let e = cs_call_edges(&[("App.cs", app), ("B.cs", b)]);
    assert!(has(&e, "C.B()[App.cs]", "Service[B.cs]"), "{e:?}");
    assert!(!has(&e, "C.B()[App.cs]", "Service[App.cs]"), "{e:?}");
    let e = cs_call_edges(&[("App.cs", app)]);
    assert!(e.is_empty(), "{e:?}");
}

const EXTS: &str = "using System;\nnamespace Acme {\n  public enum Category { Type, Modifier }\n  public static class Res { public static string Msg => \"x\"; }\n  public static class Exts {\n    public static bool Probe(this Category c, string n) { return true; }\n    public static DateTime WeekStart(this DateTime d) { return d; }\n    public static string Fmt(this string s, string a) { return s; }\n    public static void Twice(this int i) { }\n    public static void Dump<T>(this T v) { }\n    public static void GetValue(this object o) { }\n  }\n}\n";

fn used(body: &str, extra: &[(&str, &str)]) -> Vec<String> {
    let use_cs = format!(
        "using System;\nnamespace Acme {{\n  public class Use {{\n    private Holder h; private string name; private Gadget g;\n    public object Run(string n, DateTime d, int k) {{ {body} return null; }}\n  }}\n  public class Holder {{ public string Msg; }}\n  public class Gadget {{ }}\n}}\n"
    );
    let mut srcs = vec![("Exts.cs", EXTS), ("Use.cs", use_cs.as_str())];
    srcs.extend_from_slice(extra);
    cs_call_edges(&srcs)
        .into_iter()
        .filter(|e| e.starts_with("Use.Run()[Use.cs] -> Exts."))
        .collect()
}

#[test]
fn test_cs_extension_on_out_of_corpus_and_chained_receivers() {
    for (body, ext) in [
        ("return Category.Modifier.Probe(n);", "Probe"),
        ("return Acme.Category.Type.Probe(n);", "Probe"),
        ("return Res.Msg.Fmt(n);", "Fmt"),
        ("return DateTime.Today.WeekStart();", "WeekStart"),
        ("d.WeekStart();", "WeekStart"),
        ("n.Fmt(n);", "Fmt"),
        ("name.Fmt(n);", "Fmt"),
        ("this.name.Fmt(n);", "Fmt"),
        ("k.ToString().Fmt(n);", "Fmt"),
        ("var v = k.ToString(); v.Fmt(n);", "Fmt"),
        ("k.Twice();", "Twice"),
        ("g.Dump();", "Dump"),
        ("n.Dump();", "Dump"),
    ] {
        let e = used(body, &[]);
        let want = format!("Use.Run()[Use.cs] -> Exts.{ext}()[Exts.cs] INFERRED");
        assert!(e.len() == 1 && e[0].starts_with(&want), "{body}: {e:?}");
    }
}

#[test]
fn test_cs_guarded_extension_rung_fails_closed() {
    // A value-rooted chain, a type receiver, a BCL name, a wrong count and a wrong type.
    for body in [
        "return h.Msg.Fmt(n);",
        "return Convert.Fmt(n);",
        "n.GetValue();",
        "n.Fmt(n, n);",
        "k.Fmt(n);",
        "d.Twice();",
    ] {
        let e = used(body, &[]);
        assert!(e.is_empty(), "{body}: {e:?}");
    }
    // A regular method of the name, and two extensions of it.
    let other =
        "namespace Acme { public class Other { public bool Probe(string n) { return false; } } }\n";
    let e = used("return Category.Modifier.Probe(n);", &[("Other.cs", other)]);
    assert!(e.is_empty(), "{e:?}");
    let more = "namespace Acme { public static class More { public static string Fmt(this string s, string a) { return s; } } }\n";
    let e = used("n.Fmt(n);", &[("More.cs", more)]);
    assert!(e.is_empty(), "{e:?}");
}

#[test]
fn test_cs_global_qualified_new_of_the_same_file() {
    let app = "namespace Alpha { public class Service {} public class U { void M() { new global::Alpha.Service(); } } }\n";
    let e = cs_call_edges(&[("App.cs", app)]);
    assert!(has(&e, "U.M()[App.cs]", "Service[App.cs]"), "{e:?}");
}

#[test]
fn test_cs_keyword_field_does_not_hide_a_typed_local_or_parameter() {
    let app = "public class User { public string Render(){return null;} }\npublic class C { private string user; void M(User user) { user.Render(); } void L() { var user = new User(); user.Render(); } void P(object o) { if (o is User user) { user.Render(); } } }\n";
    let e = cs_call_edges(&[("App.cs", app)]);
    for from in ["C.M()[App.cs]", "C.L()[App.cs]", "C.P()[App.cs]"] {
        assert!(has(&e, from, "User.Render()[App.cs]"), "{from}: {e:?}");
    }
}

#[test]
fn test_cs_array_this_type() {
    let d = "namespace W { public class Widget {} public static class WX { public static void GrowAll(this Widget[] w) {} public static void Shift(this DateTime[] d) {} public static void Join2(this string[] s) {} } public class UW { void M(Widget[] ws, DateTime[] ds, string s) { ws.GrowAll(); ds.Shift(); s.Join2(); } } }\n";
    let e2 = "namespace W2 { public class Widget {} }\n";
    let e = cs_call_edges(&[("d.cs", d), ("e.cs", e2)]);
    assert!(has(&e, "UW.M()[d.cs]", "WX.GrowAll()[d.cs]"), "{e:?}");
    assert!(has(&e, "UW.M()[d.cs]", "WX.Shift()[d.cs]"), "{e:?}");
    assert!(!has(&e, "UW.M()[d.cs]", "WX.Join2()[d.cs]"), "{e:?}");
}

#[test]
fn test_cs_qualified_bcl_static_call_is_no_extension() {
    let a = "namespace Q { public static class X { public static string Combine(this string a, params string[] b) { return a; } } public class D { void M() { System.IO.Path.Combine(\"a\", \"b\"); Microsoft.Extensions.Path.Combine(\"a\"); } } }\n";
    let e = cs_call_edges(&[("a.cs", a)]);
    assert!(e.is_empty(), "{e:?}");
}

#[test]
fn test_cs_new_keyword_type_receiver() {
    let a = "public static class X { public static string Up(this string s) { return s; } public static string Up<T>(this T v) { return null; } }\npublic class D { void O() { new string('a', 3).Up(); } }\n";
    let x = run(&[("a.cs", a)]);
    let at = |line: &str| {
        let n = |n: &&crate::model::Node| n.label == "X.Up()" && n.source_location == *line;
        x.nodes.iter().find(n).map(|n| n.id)
    };
    let calls: Vec<_> = (x.edges.iter())
        .filter(|e| e.relation.as_str() == "calls")
        .map(|e| Some(e.target))
        .collect();
    assert_eq!(calls, [at("L1")], "{:?}", x.edges);
}

/// Each took minutes when every call scanned every candidate.
#[test]
fn test_cs_lookups_do_not_scan_every_candidate_per_call() {
    let many: String = (0..2000)
        .map(|i| format!("public static void F(this string s, int a{i}) {{}} "))
        .collect();
    let exts = format!("namespace Z {{ static class E {{ {many}}} }}\n");
    let ns = vec!["A"; 500].join(".");
    let calls = "s.F(1); ".repeat(5000);
    let user = format!("namespace {ns} {{ class C {{ void M(string s) {{ {calls}}} }} }}\n");
    cs_call_edges(&[("e.cs", &exts), ("u.cs", &user)]);

    let body = "Example.Run(); ".repeat(5);
    let srcs: Vec<_> = (0..5000)
        .map(|i| {
            let src = format!(
                "public class Example {{ public static void Run(){{}} void M(){{ {body}}} }}\n"
            );
            (format!("s{i}/p.cs"), src)
        })
        .collect();
    let srcs: Vec<(&str, &str)> = srcs.iter().map(|(f, s)| (f.as_str(), s.as_str())).collect();
    cs_call_edges(&srcs);
}

#[test]
fn test_cs_global_qualified_new_with_two_copies() {
    let app = "namespace Alpha { public class Service {} public class U { void M() { new global::Alpha.Service(); } } }\n";
    let x = run(&[("a/App.cs", app), ("b/App.cs", app)]);
    let file = |id| x.nodes.iter().find(|n| n.id == id).map(|n| n.source_file);
    let mut calls: Vec<_> = (x.edges.iter())
        .filter(|e| e.relation.as_str() == "calls")
        .map(|e| (file(e.source), file(e.target)))
        .collect();
    calls.sort();
    assert_eq!(calls.len(), 2, "{:?}", x.edges);
    assert!(calls.iter().all(|(s, t)| s == t), "{calls:?}");
}

#[test]
fn test_cs_new_of_the_type_around_the_caller() {
    let half =
        "namespace Alpha { public partial class Half { public void Make() { new Half(); } } }\n";
    let app = "namespace Alpha { public class Service { public static Service I = new Service(); public Service() {} public void Create() { var s = new Service(); } public static Service Of() => new(); class Inner { void M() { new Inner(); } } } }\nnamespace Beta { public class Service { public void Create() { var s = new Service(); } } }\n";
    let e = cs_call_edges(&[("App.cs", app), ("A.cs", half), ("B.cs", half)]);
    assert!(
        has(&e, "Service.Create()[App.cs]", "Service[App.cs]"),
        "{e:?}"
    );
    assert!(!has(&e, "Service[App.cs]", "Service[App.cs]"), "{e:?}");
    assert!(has(&e, "Half.Make()[A.cs]", "Half[A.cs]"), "{e:?}");
    let x = run(&[("App.cs", app)]);
    let types: Vec<_> = x.nodes.iter().filter(|n| n.label == "Service").collect();
    for ty in &types {
        let made = x.edges.iter().filter(|c| {
            c.relation.as_str() == "calls"
                && c.target == ty.id
                && x.nodes.iter().any(|n| {
                    n.id == c.source
                        && n.label == "Service.Create()"
                        && n.source_location == ty.source_location
                })
        });
        assert_eq!(made.count(), 1, "{:?}", x.edges);
    }
}

#[test]
fn test_cs_fields_are_per_namespace() {
    let app = "namespace Alpha { public class A { public void Run() {} } public class Base { protected A _b; } public class Service : Base { A _x; void Go() { _x.Run(); _y.Run(); _b.Run(); } } }\nnamespace Beta { public class B { public void Run() {} } public class Base { protected B _b; } public class Service : Base { B _y; void Go() { _y.Run(); _x.Run(); _b.Run(); } } }\nnamespace Gamma { public class Far : Beta.Base { void Go() { _b.Run(); } } }\n";
    let x = run(&[("App.cs", app)]);
    let node = |id| x.nodes.iter().find(|n| n.id == id).expect("node");
    let mut got: Vec<_> = x
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .map(|e| (node(e.source), node(e.target)))
        .map(|(s, t)| format!("{} {} {}", s.source_location, s.label, t.label))
        .collect();
    got.sort();
    got.dedup();
    assert_eq!(
        got,
        [
            "L1 Service.Go() A.Run()",
            "L2 Service.Go() B.Run()",
            "L3 Far.Go() B.Run()"
        ]
    );
}

#[test]
fn test_cs_new_does_not_cross_arities() {
    let one = "namespace N { public class Result { public Result() {} public static object Ok<T>(T v) => new Result<T>(v); } }\n";
    let two = "namespace N { public class Result<T> { public Result(T v) {} static object Fail() => new Result(); } }\n";
    let e = cs_call_edges(&[("A.cs", one), ("B.cs", two)]);
    assert!(!has(&e, "Result.Ok()[A.cs]", "Result[A.cs]"), "{e:?}");
    assert!(!has(&e, "Result.Fail()[B.cs]", "Result[B.cs]"), "{e:?}");
}

#[test]
fn test_cs_base_of_two_namespaces_follows_the_using() {
    let types = "namespace T { public class A { public void Run() {} } public class B { public void Run() {} } }\nnamespace App { public class Base { protected T.A _b; } }\nnamespace Lib { public class Base { protected T.B _b; } }\n";
    let inner = format!(
        "{types}namespace App.Web {{ using Lib; public class C : Base {{ void Go() {{ _b.Run(); }} }} }}\n"
    );
    let top = format!(
        "using Lib;\n{types}namespace N {{ public partial class C : Base {{ void Go() {{ _b.Run(); }} }} public partial class C : Base {{ }} }}\n"
    );
    for app in [inner, top] {
        for _ in 0..20 {
            let e = cs_call_edges(&[("App.cs", app.as_str())]);
            assert!(has(&e, "C.Go()[App.cs]", "B.Run()[App.cs]"), "{e:?}");
            assert!(!has(&e, "C.Go()[App.cs]", "A.Run()[App.cs]"), "{e:?}");
        }
    }
}
