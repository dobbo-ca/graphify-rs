//! D-127 (graphify-rs-0gc.18, B18): C# overloads get a node each and calls pick theirs by argument
//! count; constructors are nodes, `: base()`/`: this()` and `new X(args)` bind to them. Upstream
//! `test_csharp_overloads.py` and the parity fixtures `a93/csov`, `vrf93/csdef`, `d102/cs1`.

use std::collections::{BTreeMap, BTreeSet};

use crate::extract::{file, kinds, resolve};
use crate::testutil::TempDir;

/// The calls edges as "Src.label@Lline -> Tgt.label@Lline": overloads share a label, so a node is
/// told by its line.
fn calls(files: &[(&str, &str)]) -> BTreeSet<String> {
    kinds::register_kinds();
    let root = TempDir::new();
    let mut rels: Vec<&str> = Vec::new();
    for &(rel, src) in files {
        root.write(rel, src.as_bytes());
        rels.push(rel);
    }
    rels.sort();
    let results: Vec<_> = rels
        .iter()
        .map(|rel| file(root.path(), rel).unwrap_or_else(|e| panic!("File({rel}): {e}")))
        .collect();
    let rels: Vec<String> = rels.iter().map(|r| r.to_string()).collect();
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    let ext = resolve(&results, &rels, workers);
    let label: BTreeMap<&str, String> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), format!("{}@{}", n.label, n.source_location)))
        .collect();
    let name = |id: &str| label.get(id).cloned().unwrap_or_default();
    ext.edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .map(|e| format!("{} -> {}", name(&e.source), name(&e.target)))
        .collect()
}

fn has(e: &BTreeSet<String>, edge: &str) -> bool {
    e.contains(edge)
}

/// Fixture `a93/csov`.
const CSOV: &str = r#"namespace N {
  public delegate int Handler(string s);
  public class A {
    public void Run(int x) { }
    public void Run(int x, int y) { }
    public void Go() { Run(1); Run(1, 2); }
    public Handler H;
  }
  public class B {
    public void Call(A a) { a.Run(1, 2); }
    public void Take(Handler h) { }
  }
}
"#;

#[test]
fn test_overloads_bind_by_argument_count() {
    let e = calls(&[("A.cs", CSOV)]);
    assert!(has(&e, "A.Go()@L6 -> A.Run()@L4"), "{e:?}");
    assert!(has(&e, "A.Go()@L6 -> A.Run()@L5"), "{e:?}");
    assert!(has(&e, "B.Call()@L10 -> A.Run()@L5"), "{e:?}");
    assert!(!has(&e, "B.Call()@L10 -> A.Run()@L4"), "{e:?}");
}

/// Fixture `vrf93/csdef`: optional and `params` arguments count.
#[test]
fn test_optional_and_params_arguments_count() {
    let src = "public class A {\n  public void M(int a, int b = 0) { }\n  public void M(string s, string t, string u) { }\n  public void P(params int[] xs) { }\n  public void P(string s, string t) { }\n  public void Q(int a) { }\n  public void Go() { M(1); P(1, 2, 3); P(); }\n}\n";
    let e = calls(&[("A.cs", src)]);
    assert!(has(&e, "A.Go()@L7 -> A.M()@L2"), "{e:?}");
    assert!(has(&e, "A.Go()@L7 -> A.P()@L4"), "{e:?}");
    assert!(!has(&e, "A.Go()@L7 -> A.M()@L3"), "{e:?}");
    assert!(!has(&e, "A.Go()@L7 -> A.P()@L5"), "{e:?}");
}

/// Several overloads that fit stay unbound.
#[test]
fn test_same_count_overloads_stay_unbound() {
    let src = "public static class S {\n    public static void Put(int x) { }\n    public static void Put(string x) { }\n    public static void Call() { Put(1); }\n}\n";
    let e = calls(&[("S.cs", src)]);
    assert!(e.iter().all(|x| !x.contains("-> S.Put()")), "{e:?}");
}

/// Upstream `test_issue_repro_each_overload_keeps_its_node_callers_and_callees`.
#[test]
fn test_overloads_across_files_keep_their_callers_and_callees() {
    let messages = "namespace Demo\n{\n    public static class Messages\n    {\n        public static string Banner(int code)\n        {\n            return Format(code);\n        }\n\n        public static string Banner(int code, string format)\n        {\n            return Pad(format);\n        }\n\n        private static string Format(int code) { return code.ToString(); }\n        private static string Pad(string text) { return text; }\n    }\n}\n";
    let caller = "namespace Demo\n{\n    public class Caller\n    {\n        public string OneArg() { return Messages.Banner(1); }\n        public string TwoArgs() { return Messages.Banner(1, \"x\"); }\n    }\n}\n";
    let e = calls(&[("Messages.cs", messages), ("Caller.cs", caller)]);
    assert!(
        has(&e, "Caller.OneArg()@L5 -> Messages.Banner()@L5"),
        "{e:?}"
    );
    assert!(
        has(&e, "Caller.TwoArgs()@L6 -> Messages.Banner()@L10"),
        "{e:?}"
    );
    assert!(
        has(&e, "Messages.Banner()@L5 -> Messages.Format()@L15"),
        "{e:?}"
    );
    assert!(
        has(&e, "Messages.Banner()@L10 -> Messages.Pad()@L16"),
        "{e:?}"
    );
    assert!(
        !has(&e, "Caller.TwoArgs()@L6 -> Messages.Banner()@L5"),
        "{e:?}"
    );
    assert!(
        !has(&e, "Messages.Banner()@L5 -> Messages.Pad()@L16"),
        "{e:?}"
    );
}

/// Fixture `d102/cs1`: constructor nodes, `: base()`, `: this()` and `new X(args)`.
const CS1: &str = "namespace N {\n  public class Helper {\n    public static int Work() { return 1; }\n    public static int Other() { return 2; }\n  }\n  public class BaseT {\n    public BaseT(int x) { Helper.Other(); }\n    public BaseT(int x, int y) { }\n  }\n  public class Derived : BaseT {\n    public Derived() : base(1) { Helper.Work(); }\n    public Derived(string s) : this() { }\n  }\n  public class Maker {\n    public void Make() { var d = new Derived(\"a\"); }\n  }\n}\n";

#[test]
fn test_constructors_bind_by_arity() {
    let e = calls(&[("A.cs", CS1)]);
    for want in [
        "BaseT.BaseT()@L7 -> Helper.Other()@L4",
        "Derived.Derived()@L11 -> Helper.Work()@L3",
        "Derived.Derived()@L11 -> BaseT.BaseT()@L7",
        "Derived.Derived()@L12 -> Derived.Derived()@L11",
        "Maker.Make()@L15 -> Derived.Derived()@L12",
        "Maker.Make()@L15 -> Derived@L10",
    ] {
        assert!(has(&e, want), "{want}: {e:?}");
    }
    assert!(
        !has(&e, "Derived.Derived()@L11 -> BaseT.BaseT()@L8"),
        "{e:?}"
    );
    assert!(
        !has(&e, "Maker.Make()@L15 -> Derived.Derived()@L11"),
        "{e:?}"
    );
}

/// A static constructor is no target of `new S()`.
#[test]
fn test_static_constructor_is_not_a_new_target() {
    let src = "public class S {\n  static S() { }\n  public S() { }\n}\npublic class U {\n  public void Go() { new S(); }\n}\n";
    let e = calls(&[("S.cs", src)]);
    assert!(has(&e, "U.Go()@L6 -> S.S()@L3"), "{e:?}");
    assert!(!has(&e, "U.Go()@L6 -> S.S()@L2"), "{e:?}");
}

/// A primary constructor is a node `new R(a, b)` binds to.
#[test]
fn test_primary_constructor_is_a_node() {
    let src = "public record R(int A, int B);\npublic class U {\n  public void Go() { new R(1, 2); }\n}\n";
    let e = calls(&[("R.cs", src)]);
    assert!(has(&e, "U.Go()@L3 -> R.R()@L1"), "{e:?}");
}
