//! D-102 (graphify-rs-0gc.20): `x.Foo()` binds to an extension method `static Foo(this X x)`;
//! the parity fixture `c105/csext`.

use super::csharp_calls_tests::cs_call_edges;

const EXT: &str = "using System;\nnamespace Lib {\n  public class Widget { public int Size; }\n  public static class WidgetExtensions {\n    public static int Grow(this Widget w, int n) { return w.Size + n; }\n    public static int Plain(Widget w) { return 0; }\n  }\n}\n";
const OTHER: &str =
    "namespace Other {\n  public class Gadget { public int Grow(int n) { return n; } }\n}\n";
const USE: &str = "using Lib;\nnamespace App {\n  public class Runner {\n    public int Run(Widget w) { return w.Grow(2); }\n  }\n}\n";

const RUN: &str = "Runner.Run()[Use.cs]";

fn targets(edges: &[String]) -> Vec<&str> {
    edges
        .iter()
        .filter(|e| e.starts_with(RUN))
        .map(String::as_str)
        .collect()
}

#[test]
fn test_cs_extension_method_binds_not_decoy() {
    let e = cs_call_edges(&[("Ext.cs", EXT), ("Other.cs", OTHER), ("Use.cs", USE)]);
    assert_eq!(
        targets(&e),
        ["Runner.Run()[Use.cs] -> WidgetExtensions.Grow()[Ext.cs] INFERRED 0.85"],
        "{e:?}"
    );
}

#[test]
fn test_cs_extension_method_instance_wins() {
    let ext = EXT.replace(
        "public int Size;",
        "public int Size; public int Grow(int n) { return n; }",
    );
    let e = cs_call_edges(&[("Ext.cs", ext.as_str()), ("Use.cs", USE)]);
    let t = targets(&e);
    assert_eq!(t.len(), 1, "{e:?}");
    assert!(t[0].contains("-> Widget.Grow()[Ext.cs]"), "{e:?}");
}

#[test]
fn test_cs_extension_method_needs_visible_namespace() {
    let use_cs = USE.replace("using Lib;\n", "");
    let e = cs_call_edges(&[("Ext.cs", EXT), ("Use.cs", use_cs.as_str())]);
    assert!(targets(&e).is_empty(), "{e:?}");
}

#[test]
fn test_cs_extension_method_ambiguous_fails_closed() {
    let more = "namespace Lib {\n  public static class MoreExtensions {\n    public static int Grow(this Widget w, int n) { return n; }\n  }\n}\n";
    let e = cs_call_edges(&[("Ext.cs", EXT), ("More.cs", more), ("Use.cs", USE)]);
    assert!(targets(&e).is_empty(), "{e:?}");
}

#[test]
fn test_cs_extension_method_on_base_type() {
    let ext = EXT
        .replace(
            "public class Widget {",
            "public class Part { } public class Widget : Part {",
        )
        .replace("this Widget w", "this Part w");
    let e = cs_call_edges(&[("Ext.cs", ext.as_str()), ("Use.cs", USE)]);
    assert_eq!(
        targets(&e),
        ["Runner.Run()[Use.cs] -> WidgetExtensions.Grow()[Ext.cs] INFERRED 0.85"],
        "{e:?}"
    );
}

/// A capitalized receiver with no declared type names a type in source, never a value.
#[test]
fn test_cs_untyped_capitalized_receiver_is_not_extended() {
    let base = "namespace Lib { public class Gadget { } public class ControllerBase { public Gadget Widget { get; } } }\n";
    let use_cs = "using Lib;\nnamespace App {\n  public class Runner : ControllerBase {\n    public int Run() { return Widget.Grow(2); }\n  }\n}\n";
    let e = cs_call_edges(&[("Ext.cs", EXT), ("Base.cs", base), ("Use.cs", use_cs)]);
    assert!(targets(&e).iter().all(|t| !t.contains("Grow")), "{e:?}");
}
