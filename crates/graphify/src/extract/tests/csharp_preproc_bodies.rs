//! D-095 (graphify-rs-0gc.19) and D-096 (graphify-rs-0gc.21): the parity fixtures `d102/cs1`
//! (property, indexer and operator bodies) and `d102/cs1/B.cs` plus `v102r/cs2` (preprocessor
//! branches).

use super::csharp_calls_tests::cs_call_edges;

/// Whether some calls edge runs from `from` to `to` (labels with their file).
fn has(edges: &[String], from: &str, to: &str) -> bool {
    edges
        .iter()
        .any(|e| e.starts_with(&format!("{from} -> {to} ")))
}

const HELPER: &str = "  public class Helper {\n    public static int Work() { return 1; }\n    public static int Other() { return 2; }\n  }\n";

#[test]
fn test_cs_property_indexer_operator_bodies() {
    let src = format!(
        "namespace N {{\n{HELPER}  public class Props {{\n\
         \x20   public int P {{ get {{ return Helper.Work(); }} }}\n\
         \x20   public int Q => Helper.Other();\n\
         \x20   public int this[int i] {{ get {{ return Helper.Work(); }} }}\n\
         \x20   public static Props operator +(Props a, Props b) {{ Helper.Work(); return a; }}\n\
         \x20   public int M() => Helper.Work();\n  }}\n}}\n"
    );
    let e = cs_call_edges(&[("A.cs", src.as_str())]);
    assert!(has(&e, "Props.P[A.cs]", "Helper.Work()[A.cs]"), "{e:?}");
    assert!(has(&e, "Props.Q[A.cs]", "Helper.Other()[A.cs]"), "{e:?}");
    assert!(
        has(&e, "Props.this[][A.cs]", "Helper.Work()[A.cs]"),
        "{e:?}"
    );
    assert!(
        has(&e, "Props.operator +()[A.cs]", "Helper.Work()[A.cs]"),
        "{e:?}"
    );
    assert!(has(&e, "Props.M()[A.cs]", "Helper.Work()[A.cs]"), "{e:?}");
}

#[test]
fn test_cs_split_header_across_if_else() {
    let src = format!(
        "namespace N {{\n{HELPER}  public class Pre {{\n#if DEBUG\n    public void A() {{\n#else\n    public void A(int x) {{\n#endif\n      Helper.Work();\n    }}\n    public void Later() {{ Helper.Other(); }}\n  }}\n}}\n"
    );
    let e = cs_call_edges(&[("B.cs", src.as_str())]);
    assert!(has(&e, "Pre.A()[B.cs]", "Helper.Work()[B.cs]"), "{e:?}");
    assert!(
        has(&e, "Pre.Later()[B.cs]", "Helper.Other()[B.cs]"),
        "{e:?}"
    );
}

#[test]
fn test_cs_balanced_if_else_members_survive() {
    let src = format!(
        "namespace N {{\n{HELPER}  public class Cond {{\n#if NET5\n    public void OnlyA() {{ Helper.Work(); }}\n#else\n    public void OnlyB() {{ Helper.Other(); }}\n#endif\n    public void After() {{ Helper.Work(); }}\n  }}\n}}\n"
    );
    let e = cs_call_edges(&[("C.cs", src.as_str())]);
    assert!(
        has(&e, "Cond.OnlyA()[C.cs]", "Helper.Work()[C.cs]"),
        "{e:?}"
    );
    assert!(
        has(&e, "Cond.OnlyB()[C.cs]", "Helper.Other()[C.cs]"),
        "{e:?}"
    );
    assert!(
        has(&e, "Cond.After()[C.cs]", "Helper.Work()[C.cs]"),
        "{e:?}"
    );
}

#[test]
fn test_cs_directive_in_string_and_comment_ignored() {
    let src = format!(
        "namespace N {{\n{HELPER}  public class S {{\n    public void A() {{\n      var s = @\"\n#if X\n\";\n      /*\n#else\n*/\n      Helper.Work();\n    }}\n  }}\n}}\n"
    );
    let e = cs_call_edges(&[("D.cs", src.as_str())]);
    assert!(has(&e, "S.A()[D.cs]", "Helper.Work()[D.cs]"), "{e:?}");
}

#[test]
fn test_cs_balanced_branches_sharing_body_calls_survive() {
    let src = format!(
        "namespace N {{\n{HELPER}  public class Sh {{\n#if A\n    public void OnlyA(string s) {{ Log(s ?? Helper.Work().ToString()); Map(x => Helper.Work()); }}\n#else\n    public void OnlyB(string s) {{ Log(s ?? Helper.Work().ToString()); Map(x => Helper.Work()); }}\n#endif\n    public T Read<T>() {{ return default; }}\n  }}\n}}\n"
    );
    let e = cs_call_edges(&[("D.cs", src.as_str())]);
    assert!(has(&e, "Sh.OnlyA()[D.cs]", "Helper.Work()[D.cs]"), "{e:?}");
    assert!(has(&e, "Sh.OnlyB()[D.cs]", "Helper.Work()[D.cs]"), "{e:?}");
}
