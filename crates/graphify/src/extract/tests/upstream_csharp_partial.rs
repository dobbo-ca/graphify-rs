//! D-233 (#349): the cases of upstream `test_csharp_partial_classes.py`. Not ported: the assembly
//! cases of a top-level type (no `.csproj` split there), the recursive-call ones (a self-call is
//! dropped in every language here, #442), and
//! `test_nested_partial_base_call_resolves_into_the_other_half` (no `using static` here).

use super::csharp_tests::{has_edge, run};
use crate::model::Extraction;

const A: &str =
    "namespace App {\n    public partial class Foo {\n        public void Alpha() {}\n    }\n}\n";
const B: &str = "namespace App {\n    public partial class Foo {\n        public void Beta() { Alpha(); }\n    }\n}\n";

fn ids(ext: &Extraction, label: &str) -> Vec<String> {
    ext.nodes
        .iter()
        .filter(|n| n.label == label)
        .map(|n| n.id.to_string())
        .collect()
}

fn methods_of(ext: &Extraction, id: &str) -> Vec<String> {
    let mut v: Vec<String> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "method" && e.source == id)
        .filter_map(|e| ext.nodes.iter().find(|n| n.id == e.target))
        .map(|n| n.label.to_string())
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

const DECOY: &str = "namespace App { public class Decoy { public void Alpha() {} } }\n";

/// The methods of each node labelled `label`, sorted.
fn owned(ext: &Extraction, label: &str) -> Vec<Vec<String>> {
    let mut v: Vec<Vec<String>> = ids(ext, label)
        .iter()
        .map(|id| methods_of(ext, id))
        .collect();
    v.sort();
    v
}

#[test]
fn test_cross_half_unqualified_call_beats_a_same_named_method_elsewhere() {
    let ext = run(&[("FooPartA.cs", A), ("FooPartB.cs", B), ("Decoy.cs", DECOY)]);
    assert!(has_edge(&ext, "Foo.Beta()", "calls", "Foo.Alpha()"));
    assert!(!has_edge(&ext, "Foo.Beta()", "calls", "Decoy.Alpha()"));
}

#[test]
fn each_form_calls_its_own_designer_method() {
    let form = |n: &str| {
        format!(
            "namespace App {{ public partial class {n} {{ public {n}() {{ InitializeComponent(); }} }} }}\n"
        )
    };
    let designer = |n: &str| {
        format!(
            "namespace App {{ public partial class {n} {{ private void InitializeComponent() {{}} }} }}\n"
        )
    };
    let (f1, d1, f2, d2) = (form("F1"), designer("F1"), form("F2"), designer("F2"));
    let ext = run(&[
        ("F1.cs", &f1),
        ("F1.Designer.cs", &d1),
        ("F2.cs", &f2),
        ("F2.Designer.cs", &d2),
    ]);
    for (a, b) in [("F1", "F2"), ("F2", "F1")] {
        let ctor = format!("{a}.{a}()");
        assert!(has_edge(
            &ext,
            &ctor,
            "calls",
            &format!("{a}.InitializeComponent()")
        ));
        assert!(!has_edge(
            &ext,
            &ctor,
            "calls",
            &format!("{b}.InitializeComponent()")
        ));
    }
}

#[test]
fn an_own_method_the_arguments_do_not_fit_leaves_the_base_overload() {
    let ext = run(&[
        (
            "LoggerBase.cs",
            "namespace App { public class LoggerBase { public void Write(string a, string b) {} } }\n",
        ),
        (
            "Svc.cs",
            "namespace App { public partial class Svc : LoggerBase { public void Run() { Write(\"a\", \"b\"); } } }\n",
        ),
        (
            "Svc.Write.cs",
            "namespace App { public partial class Svc { public void Write(string a) {} } }\n",
        ),
    ]);
    assert!(has_edge(&ext, "Svc.Run()", "calls", "LoggerBase.Write()"));
    assert!(!has_edge(&ext, "Svc.Run()", "calls", "Svc.Write()"));
}

#[test]
fn a_half_in_another_directory_does_not_beat_the_base_class() {
    let ext = run(&[
        (
            "P1/BaseForm.cs",
            "namespace App { public class BaseForm { public void LoadData() {} } }\n",
        ),
        (
            "P1/Form1.cs",
            "namespace App { public partial class Form1 : BaseForm { public void Go() { LoadData(); } } }\n",
        ),
        (
            "P2/Form1.cs",
            "namespace App { public partial class Form1 { public void LoadData() {} } }\n",
        ),
    ]);
    assert!(has_edge(&ext, "Form1.Go()", "calls", "BaseForm.LoadData()"));
    assert!(!has_edge(&ext, "Form1.Go()", "calls", "Form1.LoadData()"));
}

/// The methods of each node labelled `label` that a file declares, sorted.
fn declared(ext: &Extraction, label: &str) -> Vec<Vec<String>> {
    let mut v = owned(ext, label);
    v.retain(|m| !m.is_empty());
    v
}

/// `partial` types nested in each other, the last with `body`.
fn nest(path: &[&str], body: &str) -> String {
    let open: String = (path.iter())
        .map(|n| format!("public partial class {n} {{ "))
        .collect();
    format!(
        "namespace App {{ {open}{body}{} }}\n",
        " }".repeat(path.len())
    )
}

/// The labels of the methods `from` calls, sorted.
fn called(ext: &Extraction, from: &str) -> Vec<String> {
    let label = |id: &str| {
        let n = ext.nodes.iter().find(|n| n.id == id).expect(id);
        format!("{} {}", n.label, n.source_file)
    };
    let mut v: Vec<String> = (ext.edges.iter())
        .filter(|e| e.relation.as_str() == "calls")
        .filter(|e| {
            ext.nodes
                .iter()
                .any(|n| n.id == e.source && n.label == from)
        })
        .map(|e| label(&e.target))
        .collect();
    v.sort();
    v
}

#[test]
fn nested_partial_halves_are_one_node_and_lose_no_call() {
    let h1 = nest(
        &["O", "Cfg"],
        "public void Alpha() {} public void W(int a) {}",
    );
    let h2 = nest(
        &["O", "Cfg"],
        "public void Gamma() { Alpha(); } public void W(string a) {}",
    );
    let user = "namespace App { public class User { public void Go(O.Cfg c) { c.Alpha(); c.Gamma(); c.W(1); } } }\n";
    let ext = run(&[("H1.cs", &h1), ("H2.cs", &h2), ("User.cs", user)]);
    assert_eq!(
        declared(&ext, "Cfg"),
        [["Cfg.Alpha()", "Cfg.Gamma()", "Cfg.W()", "Cfg.W()"]]
    );
    assert_eq!(called(&ext, "Cfg.Gamma()"), ["Cfg.Alpha() H1.cs"]);
    // The overloads of two halves: the one that bound alone still does.
    assert_eq!(
        called(&ext, "User.Go()"),
        ["Cfg.Alpha() H1.cs", "Cfg.Gamma() H2.cs", "Cfg.W() H2.cs"]
    );
    let (o, cfg) = (ids(&ext, "O"), "h1_cs_o_cfg");
    assert_eq!(o.len(), 1);
    assert!(
        (ext.edges.iter())
            .any(|e| { e.relation.as_str() == "contains" && e.source == o[0] && e.target == cfg })
    );
    let known = |id: &str| ext.nodes.iter().any(|n| n.id == id);
    assert!(
        ext.edges
            .iter()
            .all(|e| known(&e.source) && known(&e.target))
    );
}

#[test]
fn a_call_to_another_nested_half_counts_the_arguments() {
    let h1 = nest(&["O", "Cfg"], "public void A(int a) {}");
    let h2 = nest(&["O", "Cfg"], "public void A(int a, int b = 0) {}");
    let h3 = nest(
        &["O", "Cfg"],
        "public void One() { A(1); } public void Two() { this.A(1, 2); } public void No() { A(); }",
    );
    let ext = run(&[("H1.cs", &h1), ("H2.cs", &h2), ("H3.cs", &h3)]);
    let none: [&str; 0] = [];
    assert_eq!(called(&ext, "Cfg.One()"), none, "two halves fit");
    assert_eq!(called(&ext, "Cfg.Two()"), ["Cfg.A() H2.cs"]);
    assert_eq!(called(&ext, "Cfg.No()"), none);
    // A bare call takes no half of another directory: it can be another assembly's.
    let ext = run(&[("P/H1.cs", &h1), ("H3.cs", &h3)]);
    assert_eq!(called(&ext, "Cfg.One()"), none);
    assert_eq!(declared(&ext, "Cfg").len(), 1);
}

#[test]
fn test_same_named_nested_partials_under_different_outers_not_merged() {
    let half = |outer: &str, m: &str| nest(&[outer, "Inner"], &format!("public void {m}() {{}}"));
    let srcs = [
        ("OuterA", "A1"),
        ("OuterA", "A2"),
        ("OuterB", "B1"),
        ("OuterB", "B2"),
    ]
    .map(|(o, m)| (format!("{m}.cs"), half(o, m)));
    let srcs: Vec<(&str, &str)> = srcs.iter().map(|(f, s)| (&**f, &**s)).collect();
    assert_eq!(
        declared(&run(&srcs), "Inner"),
        [["Inner.A1()", "Inner.A2()"], ["Inner.B1()", "Inner.B2()"]]
    );
}

#[test]
fn test_deeply_nested_partials_key_on_the_whole_enclosing_chain() {
    let half =
        |mid: &str, m: &str| nest(&["Outer", mid, "Inner"], &format!("public void {m}() {{}}"));
    let ext = run(&[
        ("M1a.cs", &half("Mid1", "One")),
        ("M1b.cs", &half("Mid1", "Two")),
        ("M2.cs", &half("Mid2", "Three")),
    ]);
    assert_eq!(
        declared(&ext, "Inner"),
        [vec!["Inner.One()", "Inner.Two()"], vec!["Inner.Three()"]]
    );
}

#[test]
fn a_nested_partial_type_meets_only_its_own_halves() {
    let half = |t: &str, m: &str| nest(&["O", t], &format!("public void {m}() {{}}"));
    // Another arity in a file of its own is another type.
    let ext = run(&[
        ("A.cs", &half("Cfg", "A")),
        ("B.cs", &half("Cfg<T>", "B")),
        ("C.cs", &half("Cfg", "C")),
    ]);
    assert_eq!(
        declared(&ext, "Cfg"),
        [vec!["Cfg.A()", "Cfg.C()"], vec!["Cfg.B()"]]
    );
    // `Cfg` and `Cfg<T>` of one file are one node, the half of neither.
    let both = |t: &str| {
        let twin = "public partial class Cfg { public void A() {} }";
        nest(
            &["O"],
            &format!("{twin} public {t}class Cfg<T> {{ public void B() {{}} }}"),
        )
    };
    for t in ["partial ", ""] {
        let ext = run(&[("A.cs", &both(t)), ("C.cs", &half("Cfg", "C"))]);
        assert_eq!(declared(&ext, "Cfg").len(), 2, "{t}");
    }
    // The outer type is not partial: two types.
    let whole = |m: &str| half("Cfg", m).replacen("partial ", "", 1);
    let ext = run(&[("A.cs", &whole("A")), ("C.cs", &whole("C"))]);
    assert_eq!(declared(&ext, "Cfg").len(), 2);
}

#[test]
fn test_merge_does_not_delete_an_unrelated_node_sharing_a_half_id() {
    // `O.Cfg` of `b.cs` and `O_Cfg` of `_b.cs` have one id.
    let half = |m: &str| nest(&["O", "Cfg"], &format!("public void {m}() {{}}"));
    let other = "namespace App { public class O_Cfg { public void X() {} } }\n";
    let srcs = [
        ("a.cs", half("A")),
        ("b.cs", half("B")),
        ("_b.cs", other.to_string()),
    ];
    let srcs: Vec<(&str, &str)> = srcs.iter().map(|(f, s)| (*f, &**s)).collect();
    let ext = run(&srcs);
    // That id is no half: `a.cs`'s type does not meet it.
    let owner = &ids(&ext, "O_Cfg")[0];
    assert_eq!(methods_of(&ext, owner), ["Cfg.B()", "O_Cfg.X()"]);
}

#[test]
fn a_receiver_with_a_generic_twin_takes_no_other_half() {
    let none: [&str; 0] = [];
    let user = "namespace App { class User { void Go() { O.Pool.Rent(1); } } }\n";
    let rent = "public static void Rent(int a) {}";
    let back = "public static void Return() {} public static void Two() { Rent(1); }";
    let of = |outer: &str, t: &str, body: &str| nest(&[outer, t], body);
    let whole = of("O", "Pool", rent).replace("partial class Pool", "class Pool");
    // `O.Pool` reads as the half with no `Rent` of a generic type, not as the type meant.
    let of_t = [
        ("B.cs", "O", "Pool<T>", rent),
        ("C.cs", "O", "Pool<T>", back),
    ];
    let of_outer = [
        ("B.cs", "O<T>", "Pool", rent),
        ("C.cs", "O<T>", "Pool", back),
    ];
    for (meant, at, halves) in [
        (of("O", "Pool", rent), "A.cs", of_t),
        (whole, "A.cs", of_t),
        (of("O", "Pool", rent), "D.cs", of_outer),
    ] {
        let [b, c] = halves.map(|(f, outer, t, body)| (f, of(outer, t, body)));
        let ext = run(&[(at, &meant), (b.0, &b.1), (c.0, &c.1), ("U.cs", user)]);
        assert_eq!(called(&ext, "User.Go()"), none, "{at} {meant}");
        // A bare call is made on the type itself: no doubt which.
        assert_eq!(called(&ext, "Pool.Two()"), ["Pool.Rent() B.cs"]);
    }
    // No twin: the other half's.
    let (b, c) = (of("O", "Pool", rent), of("O", "Pool", back));
    let ext = run(&[("B.cs", &b), ("C.cs", &c), ("U.cs", user)]);
    assert_eq!(called(&ext, "User.Go()"), ["Pool.Rent() B.cs"]);
}

/// #764 copies only the files a pass changes: the nested halves still fold when a salted file and
/// a merged top-level type give the later passes some files as copies and some as they are.
#[test]
fn nested_halves_fold_beside_salted_and_merged_files() {
    let (a, b) = (
        nest(&["O", "Cfg"], "public void A() { B(); }"),
        nest(&["O", "Cfg"], "public void B() {}"),
    );
    let ext = run(&[
        ("a.cs", &a),
        ("b.cs", &b),
        ("z/a-b.h", "int f(void);\n"),
        ("z/a_b.h", "int g(void);\n"),
    ]);
    // The two headers' paths fold to one id: both are salted.
    let headers: Vec<_> = (ext.nodes.iter())
        .filter(|n| n.source_file.ends_with(".h"))
        .map(|n| &n.id)
        .collect();
    let unique: std::collections::HashSet<_> = headers.iter().collect();
    assert_eq!(unique.len(), headers.len(), "{headers:?}");
    let cfg = ids(&ext, "Cfg");
    assert_eq!((ids(&ext, "O").len(), cfg.len()), (1, 1), "{cfg:?}");
    assert_eq!(methods_of(&ext, &cfg[0]), ["Cfg.A()", "Cfg.B()"]);
    assert_eq!(called(&ext, "Cfg.A()"), ["Cfg.B() b.cs"]);
}

/// Two projects can each have a `Program.Options`: no receiver takes the half of another directory.
#[test]
fn a_receiver_takes_no_half_of_another_directory() {
    let none: [&str; 0] = [];
    let p1 = "public partial class Program { public partial class Options { public void Parse(int a) {} } }\n";
    let p2 = "public partial class Program { public partial class Options : OptionsBase { public void Dump() {} } static void Main() { Options o = new Options(); o.Dump(); o.Parse(1); } }\n";
    let ext = run(&[("P1/Program.cs", p1), ("P2/Program.cs", p2)]);
    let dump = called(&ext, "Program.Main()");
    assert!(dump.contains(&"Options.Dump() P2/Program.cs".to_string()));
    assert!(
        !dump.contains(&"Options.Parse() P1/Program.cs".to_string()),
        "{dump:?}"
    );
    // Nor when it is a type path.
    let user = "class User { void Go() { Program.Options.Make(1); } }\n";
    let make = p1.replace("public void Parse", "public static void Make");
    let bare = p2.replace(" : OptionsBase", "");
    let ext = run(&[("P1/A.cs", &make), ("P2/B.cs", &bare), ("P2/U.cs", user)]);
    assert_eq!(called(&ext, "User.Go()"), none);
    let ext = run(&[("P2/A.cs", &make), ("P2/B.cs", &bare), ("P2/U.cs", user)]);
    assert_eq!(called(&ext, "User.Go()"), ["Options.Make() P2/A.cs"]);
}

/// Upstream `test_same_namespace_partials_in_different_assemblies_not_merged` for a nested type:
/// halves under different project directories are types of different assemblies.
#[test]
fn nested_halves_of_two_projects_stay_apart() {
    let half = |m: &str| nest(&["Program", "Options"], &format!("public void {m}() {{}}"));
    let (a, b, c, d) = (half("A"), half("B"), half("C"), half("D"));
    let proj = "<Project Sdk=\"Microsoft.NET.Sdk\"></Project>\n";
    let cs = [
        ("src/P1/Program.cs", &*a),
        ("src/P1/Cli/Options.cs", &*b),
        ("src/P2/Program.cs", &*c),
        ("tools/Program.cs", &*d),
    ];
    let of = |projects: &[&str]| {
        let srcs = projects.iter().map(|p| (*p, proj));
        declared(&run(&srcs.chain(cs).collect::<Vec<_>>()), "Options")
    };
    let (ab, all) = (
        ["Options.A()", "Options.B()"],
        ["Options.A()", "Options.B()", "Options.C()", "Options.D()"],
    );
    let apart = [ab.to_vec(), vec!["Options.C()"], vec!["Options.D()"]];
    assert_eq!(
        of(&["src/P1/P1.csproj", "src/P2/P2.fsproj", "tools/t.vbproj"]),
        apart
    );
    // `tools` has no project of its own: the one at the root, or none.
    assert_eq!(
        of(&["src/P1/P1.csproj", "src/P2/P2.csproj", "All.csproj"]),
        apart
    );
    assert_eq!(of(&["src/P1/P1.csproj", "src/P2/P2.csproj"]), apart);
    assert_eq!(
        of(&["src/All.csproj", "tools/t.csproj"]),
        [all[..3].to_vec(), vec!["Options.D()"]]
    );
    assert_eq!(of(&["All.csproj"]), [all]);
    assert_eq!(of(&[]), [all]);
}

/// D-233: a type path or a bare name means the nested type of the caller's own project, though
/// another project has one of the same path; one that only another project has still binds.
#[test]
fn a_nested_type_of_two_projects_binds_in_the_callers_own() {
    let proj = "<Project Sdk=\"Microsoft.NET.Sdk\"></Project>\n";
    for part in ["partial ", ""] {
        let program = |m: &str, more: &str| {
            format!(
                "namespace N; public partial class Program {{ public {part}class Options {{ public void {m}() {{}} }} public static Options Make{m}() {{ return null; }} void Own() {{ var o = new Options(); o.{m}(); }} {more} }}\n"
            )
        };
        let user = |m: &str| {
            format!(
                "namespace N; class U {{ void Go(Program.Options o) {{ o.{m}(); }} void Mk() {{ var o = new Program.Options(); o.{m}(); }} void St() {{ var o = Program.Make{m}(); o.{m}(); }} }}\n"
            )
        };
        let (a, c) = (
            program("A", ""),
            program(
                "C",
                "public partial class Only { public static void Run() {} }",
            ),
        );
        let (ua, uc) = (user("A"), user("C"));
        let only = "namespace N; class V { void Far() { Program.Only.Run(); } }\n";
        let mut srcs = [
            ("P1/P1.csproj", proj),
            ("P1/Program.cs", &a),
            ("P1/U.cs", &ua),
            ("P1/V.cs", only),
            ("P2/P2.csproj", proj),
            ("P2/Program.cs", &c),
            ("P2/U.cs", &uc),
        ];
        for _ in 0..2 {
            let ext = run(&srcs);
            for (p, m) in [("P1", "A"), ("P2", "C")] {
                let at = |label: &str| format!("{label} {p}/Program.cs");
                let mut got: Vec<_> = (ext.edges.iter())
                    .filter(|e| {
                        e.relation.as_str() == "calls" && e.source_file.as_str().starts_with(p)
                    })
                    .filter_map(|e| {
                        let [from, to] =
                            [&e.source, &e.target].map(|id| ext.nodes.iter().find(|n| n.id == *id));
                        let (from, to) = (from?, to?);
                        (from.label != "V.Far()").then(|| {
                            (
                                from.label.to_string(),
                                format!("{} {}", to.label, to.source_file),
                            )
                        })
                    })
                    .collect();
                got.sort();
                let call = at(&format!("Options.{m}()"));
                let make = at(&format!("Program.Make{m}()"));
                let want = [
                    ("Program.Own()", at("Options")),
                    ("Program.Own()", call.clone()),
                    ("U.Go()", call.clone()),
                    ("U.Mk()", at("Options")),
                    ("U.Mk()", call.clone()),
                    ("U.St()", call),
                    ("U.St()", make),
                ]
                .map(|(from, to)| (from.to_string(), to));
                assert_eq!(got, want, "{p} {part}");
            }
            assert_eq!(called(&ext, "V.Far()"), ["Only.Run() P2/Program.cs"]);
            srcs.reverse();
        }
    }
}

/// D-233: the declared type of a method, field or property is read in the project that declares
/// it, not in the caller's, which has a nested type of the same path.
#[test]
fn a_declared_type_is_read_in_the_project_that_declares_it() {
    let none: [&str; 0] = [];
    let proj = "<Project Sdk=\"Microsoft.NET.Sdk\"></Project>\n";
    let nested = |body: &str| format!("public partial class Program {{ {body} }}\n");
    let p1 =
        nested("public partial class Options { public void Both() {} } public delegate void D();");
    let p2 = nested(
        "public partial class Options { public void C() {} public void Both() {} } public class D {}",
    );
    let more1 = "public class Base { public void Run() {} }\n\
        public partial class Program : Base { D Run; void Go() { Run(); } }\n";
    let more2 = "public partial class Program { public Options Opt; }\n\
        public class Sub : Program { public static Sub One; }\n\
        public class Svc { public static Program.Options Make() { return null; } }\n";
    for (one, two) in [("P1", "P2"), ("P2", "P1")] {
        let at = |p: &str, f: &str| format!("{p}/{f}");
        for m in ["C", "Both"] {
            let user = format!(
                "class U {{ void Ret() {{ var o = Svc.Make(); o.{m}(); }} void Field(Sub s) {{ s.Opt.{m}(); }} void Path() {{ Sub.One.Opt.{m}(); }} }}\n"
            );
            let ext = run(&[
                (&at(one, "p.csproj"), proj),
                (&at(one, "Program.cs"), &p1),
                (&at(one, "More.cs"), more1),
                (&at(one, "U.cs"), &user),
                (&at(two, "p.csproj"), proj),
                (&at(two, "Program.cs"), &p2),
                (&at(two, "More.cs"), more2),
            ]);
            let call = format!("Options.{m}() {two}/Program.cs");
            let make = format!("Svc.Make() {two}/More.cs");
            assert_eq!(called(&ext, "U.Ret()"), [&*call, &make], "{one}");
            assert_eq!(called(&ext, "U.Field()"), [&*call], "{one}");
            assert_eq!(called(&ext, "U.Path()"), [&*call], "{one}");
            // `D` is a delegate here and a class there: the call is of the field.
            assert_eq!(called(&ext, "Program.Go()"), none, "{one}");
        }
    }
}

/// D-233: a type that a file of no project declares (linked into several) is the caller's.
#[test]
fn a_declared_type_in_a_file_of_no_project_is_the_callers() {
    let proj = "<Project Sdk=\"Microsoft.NET.Sdk\"></Project>\n";
    let program = |m: &str| {
        format!(
            "public partial class Program {{ public partial class Options {{ public void {m}() {{}} public void Same() {{}} }} }}\n"
        )
    };
    let shared = "public partial class Program { public Options Opt; }\n\
        public class Sub : Program { public static Sub One; }\n\
        public class Svc { public static Program.Options Make() { return null; } }\n";
    let user = |p: &str, m: &str| {
        format!(
            "class U{p} {{ void Ret() {{ var o = Svc.Make(); o.{m}(); o.Same(); }} void Field(Sub s) {{ s.Opt.{m}(); s.Opt.Same(); }} void Path() {{ Sub.One.Opt.{m}(); }} }}\n"
        )
    };
    let (a, c) = (program("A"), program("C"));
    let (ua, uc) = (user("P1", "A"), user("P2", "C"));
    // Another file of no project has the same path: it is not the caller's.
    let stray = program("Old");
    let mut srcs = [
        ("P1/P1.csproj", proj),
        ("P1/Program.cs", &a),
        ("P1/U.cs", &ua),
        ("P2/P2.csproj", proj),
        ("P2/Program.cs", &c),
        ("P2/U.cs", &uc),
        ("Shared/Svc.cs", shared),
        ("Attic/Program.cs", &stray),
    ];
    for _ in 0..2 {
        let ext = run(&srcs);
        for (p, m) in [("P1", "A"), ("P2", "C")] {
            let own = format!("Options.{m}() {p}/Program.cs");
            let same = format!("Options.Same() {p}/Program.cs");
            let of = |f: &str| called(&ext, &format!("U{p}.{f}()"));
            let make = "Svc.Make() Shared/Svc.cs";
            assert_eq!(of("Ret"), [&*own, &same, make], "{p}");
            assert_eq!(of("Field"), [&*own, &same], "{p}");
            assert_eq!(of("Path"), [&*own], "{p}");
        }
        srcs.reverse();
    }
}
