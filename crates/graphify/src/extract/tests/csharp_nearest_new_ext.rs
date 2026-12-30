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
