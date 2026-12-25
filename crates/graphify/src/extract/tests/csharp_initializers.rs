//! Upstream 0.9.133 `test_csharp_initializer_calls.py` (#6262, #870): the calls of a field, event
//! or property initializer are its type's, and a lambda hides a field only inside itself.

use super::csharp_calls_tests::cs_call_edges;

const HELPER: &str = "namespace App;
public class Helper {
  public Helper() { }
  public Helper(int n) { }
  public int Run() { return 1; }
  public static Helper Make() { return null; }
}
public class Other { public int Run() { return 2; } }
";

/// The `calls` of `Use.cs`, as `caller -> target`.
fn calls_with(source: &str, others: &[(&str, &str)]) -> Vec<String> {
    let mut files = vec![("Helper.cs", HELPER.to_string())];
    files.push(("Use.cs", format!("namespace App;\n{source}")));
    files.extend(
        others
            .iter()
            .map(|(f, s)| (*f, format!("namespace App;\n{s}"))),
    );
    let files: Vec<(&str, &str)> = files.iter().map(|(f, s)| (*f, s.as_str())).collect();
    let mut out: Vec<String> = (cs_call_edges(&files).iter())
        .map(|e| {
            let (from, to) = e.split_once(" -> ").unwrap();
            let name = |s: &str| s.split('[').next().unwrap().to_string();
            format!("{} -> {}", name(from), name(to))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

fn calls(source: &str) -> Vec<String> {
    calls_with(source, &[])
}

#[test]
fn an_initializer_call_is_credited_to_the_type() {
    for member in [
        "Helper f = Helper.Make();",
        "private static readonly Helper F = Helper.Make();",
        "Helper a, b = /* why */ Helper.Make();",
        "public Helper P { get; set; } = Helper.Make();",
        "event System.Action E = () => Helper.Make();",
        "System.Func<Helper> f = () => { return Helper.Make(); };",
        "Helper[] f = { Helper.Make() };",
    ] {
        for kind in ["class", "struct", "record", "interface"] {
            assert_eq!(
                calls(&format!("public {kind} C {{ {member} }}")),
                ["C -> Helper.Make()"],
                "{kind} {member}"
            );
        }
        // In a nested type too.
        assert_eq!(
            calls(&format!("class O {{ class C {{ {member} }} }}")),
            ["C -> Helper.Make()"],
            "{member}"
        );
    }
    assert_eq!(
        calls("class C { Helper h = new Helper(3); }"),
        ["C -> Helper", "C -> Helper.Helper()"]
    );
    // A body, or no call.
    assert_eq!(
        calls(
            "class C { public Helper Q => Helper.Make(); const int K = 3; string s = nameof(Helper); }"
        ),
        ["Q -> Helper.Make()"]
    );
}

#[test]
fn a_bare_call_names_a_method_of_the_type() {
    assert_eq!(
        calls(
            "class Own { static int Load() { return 1; } int a = Load(); }
class Outer { static int Open() { return 1; } class Inner { int a = Open(); } }
class Parent { protected static int Init() { return 1; } }
class Child : Parent { int a = Init(); }
class Last {
  static int Load() { return 1; }
  static int Open() { return 1; }
  static int Init() { return 1; }
}"
        ),
        [
            "Child -> Parent.Init()",
            "Inner -> Outer.Open()",
            "Own -> Own.Load()"
        ]
    );
    // `Load` is Cart's own, in its other half: never the nearer Invoice.Load.
    let got = calls_with(
        "",
        &[
            ("Orders/Use.cs", "partial class Cart { int n = Load(); }"),
            (
                "Orders/Invoice.cs",
                "class Invoice { public static int Load() => 1; }",
            ),
            (
                "Generated/Cart.g.cs",
                "partial class Cart { static int Load() => 1; }",
            ),
        ],
    );
    assert!(!got.iter().any(|c| c.contains("Invoice")), "{got:?}");
}

#[test]
fn a_receiver_is_typed_by_fields_parameters_and_lambda_locals() {
    for (source, want) in [
        (
            "class C { static Helper h; int a = h.Run(); }",
            &["C -> Helper.Run()"][..],
        ),
        (
            "class C(Other o) { int b = o.Run(); }",
            &["C -> Other.Run()"],
        ),
        (
            "class C { System.Func<int> f = () => { var o = new Other(); return o.Run(); }; }",
            &["C -> Other", "C -> Other.Run()"],
        ),
        ("class C { static Helper x; object f = x => x.Run(); }", &[]),
        (
            "class C { static Helper x; object f = T.Of((Other x) => x.Run(), x.Run()); }",
            &["C -> Helper.Run()", "C -> Other.Run()"],
        ),
        (
            "class C { static Helper x; object f = T.Of(delegate(Other x) { x.Run(); }, 1); }",
            &["C -> Other.Run()"],
        ),
        // The last `x` is the field: that or no edge.
        (
            "class C { static Helper x; int a = Q() switch { Other x => 1, _ => x.Run() }; }",
            &[],
        ),
        // `this.x` is the field, whatever hides its name.
        (
            "class C { Helper x; void M(Other x) { this.x.Run(); } }",
            &["C.M() -> Helper.Run()"],
        ),
        (
            "class C { Helper x; void M() { object f = delegate(Other x) { this.x.Run(); }; } }",
            &["C.M() -> Helper.Run()"],
        ),
    ] {
        assert_eq!(calls(source), want, "{source}");
    }
}
