//! Java and Kotlin calls that no edge was written for (#866, D-566): the cases of upstream
//! graphify 0.9.133 `test_java_class_initializer_calls.py`, `test_java_method_references.py`,
//! `test_java_enum_members.py` and the package-qualified ones of `test_java_member_calls.py`;
//! `test_kotlin_enum_members.py`, `test_kotlin_function_references.py`,
//! `test_kotlin_negated_receiver.py`, `test_kotlin_super_method_calls.py`,
//! `test_kotlin_local_object_receiver.py` and `test_kotlin_backing_field_recovery.py`.

use crate::extract::tests::util::resolve_src;
use crate::extract::{file_from_bytes, kinds, resolve};
use crate::model::{Confidence, Edge};

/// The `calls` and `indirect_call` edges as `File:source > File:target`, an indirect one with `~`.
fn links(srcs: &[(&str, &str)]) -> Vec<String> {
    let (_, edges) = resolve_src(srcs);
    (edges.iter())
        .filter_map(|[s, rel, t]| match rel.as_str() {
            "calls" => Some(format!("{s} > {t}")),
            "indirect_call" => Some(format!("{s} ~ {t}")),
            _ => None,
        })
        .collect()
}

fn full_edges(srcs: &[(&str, &str)]) -> Vec<Edge> {
    kinds::register_kinds();
    let results: Vec<_> = (srcs.iter())
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(rel, _)| (*rel).to_string()).collect();
    let mut edges = resolve(&results, &files, 1).edges;
    edges.retain(|e| matches!(e.relation.as_str(), "calls" | "indirect_call"));
    edges
}

const HELPER: (&str, &str) = (
    "Helper.java",
    "package p;\npublic class Helper {\n  public int make() { return 1; }\n  public int run() { return 1; }\n}\n",
);
const OTHER: (&str, &str) = (
    "Other.java",
    "package p;\npublic class Other {\n  public int run() { return 2; }\n}\n",
);
const BASE: (&str, &str) = (
    "Base.java",
    "package p;\npublic class Base {\n  protected Helper inh = new Helper();\n}\n",
);

/// The calls with the class `A` that has the members `body`, and what `head` says before them.
fn setup(head: &str, body: &str) -> Vec<String> {
    let a = format!("package p;\n{head} {{\n{body}\n}}\n");
    links(&[HELPER, OTHER, BASE, ("A.java", &a)])
}

#[test]
fn test_java_setup_code_calls_belong_to_the_class() {
    assert_eq!(
        setup(
            "public class A",
            "  static int fromField() { return 1; }
  static int fromStatic() { return 1; }
  static int fromStaticBlock() { return 1; }
  static int fromInstanceBlock() { return 1; }
  static int fromLambda() { return 1; }
  int field = fromField();
  static int counter = fromStatic();
  static { fromStaticBlock(); }
  { this.fromInstanceBlock(); }
  Runnable task = () -> fromLambda();"
        ),
        [
            "A.java:A > A.java:A.fromField()",
            "A.java:A > A.java:A.fromInstanceBlock()",
            "A.java:A > A.java:A.fromLambda()",
            "A.java:A > A.java:A.fromStatic()",
            "A.java:A > A.java:A.fromStaticBlock()",
        ]
    );
}

#[test]
fn test_java_initializer_receivers() {
    let make = ["A.java:A > Helper.java:Helper.make()"];
    let run = ["A.java:A > Other.java:Other.run()"];
    let none: [&str; 0] = [];
    let class = "public class A";
    let sub = "public class A extends Base";
    let cases: &[(&str, &str, &[&str])] = &[
        (
            class,
            "  Helper h = new Helper();\n  int v = h.make();",
            &make,
        ),
        (
            class,
            "  Helper h = new Helper();\n  int v = this.h.make();",
            &make,
        ),
        (class, "  static int v = new Helper().make();", &make),
        (sub, "  int g = inh.make();", &make),
        (sub, "  int g = this.inh.make();", &make),
        // A field of the class of another type, or a local, hides it.
        (sub, "  String inh;\n  int g = inh.make();", &none),
        (sub, "  String inh;\n  int g = this.inh.make();", &none),
        (
            class,
            "  static Helper h = new Helper();\n  static { Other h = new Other(); h.run(); }",
            &none,
        ),
        (class, "  static { Other o = new Other(); o.run(); }", &run),
        (
            class,
            "  Helper h = new Helper();\n  Function<Other, Integer> f = h -> h.run();",
            &none,
        ),
        (
            class,
            "  int size() { return 0; }\n  List<String> xs = List.of(\"a\");\n  int n = xs.size();",
            &none,
        ),
        (
            sub,
            "  static { List.of(new Other()).forEach(inh -> inh.run()); }",
            &none,
        ),
        (
            sub,
            "  static { Other inh = new Other(); inh.run(); }\n  int g = inh.make();",
            &[make[0], run[0]],
        ),
        (
            sub,
            "  int g = Math.max(new Sink() { public void on(Other inh) {} }, inh.make());",
            &make,
        ),
        (
            sub,
            "  Sink s = new Sink() { public void on(Other inh) { inh.run(); } };",
            &none,
        ),
        (
            sub,
            "  static { new Sink() { public void on(Other inh) { inh.run(); } }; }",
            &none,
        ),
        (
            sub,
            "  int g = Math.max(new Object() { Other inh = new Other(); }, inh.make());",
            &make,
        ),
        (sub, "  int g = Math.max(inh -> inh, inh.make());", &make),
        (
            sub,
            "  Object o = new Object() { Other inh = new Other(); { inh.run(); } };",
            &none,
        ),
        (
            sub,
            "  Runnable r = () -> List.of(new Other()).forEach(inh -> inh.run());",
            &none,
        ),
        (
            sub,
            "  static { interface I { Other inh = new Other(); int g = inh.run(); } }",
            &none,
        ),
        (
            "public enum A",
            "  X(new Helper().make()), Y;\n  A(int i) {}",
            &make,
        ),
        (
            "public interface A",
            "  int V = new Helper().make();",
            &make,
        ),
        (
            "record A(int a)",
            "  static Helper H = new Helper();\n  static int z = H.make();",
            &make,
        ),
        // What a base outside the corpus declares is not known.
        ("public class A extends Missing", "  int g = make();", &none),
        // A name alone is no evidence.
        (class, "  int g = make();", &none),
    ];
    for (head, body, want) in cases {
        assert_eq!(setup(head, body), *want, "{head}: {body}");
    }
}

#[test]
fn test_java_bare_initializer_calls_look_outward() {
    assert_eq!(
        setup(
            "public class A",
            "  static int load() { return 1; }\n  static class N { int z = load(); }"
        ),
        ["A.java:N > A.java:A.load()"]
    );
    assert_eq!(
        setup(
            "public enum A",
            "  RED(load()), BLUE(load()) { int m() { return 0; } };\n  static int load() { return 1; }\n  A(int v) {}"
        ),
        ["A.java:A > A.java:.load()"]
    );
    let util = (
        "q/Util.java",
        "package q;\npublic class Util { public static int load() { return 1; } }\n",
    );
    assert_eq!(
        links(&[
            util,
            (
                "A.java",
                "package p;\nimport static q.Util.load;\nclass A { int a = load(); }\n"
            )
        ]),
        ["A.java:A > q/Util.java:Util.load()"]
    );
}

#[test]
fn test_java_anonymous_classes_keep_their_calls_in_initializers() {
    // Its method is no node, so its calls have no caller; the block's own call stays.
    assert_eq!(
        setup(
            "public class A",
            "  static int setUp() { return 1; }
  static { setUp(); hook = new Runnable() { public void run() { new Helper().make(); } }; }"
        ),
        ["A.java:A > A.java:A.setUp()"]
    );
    // The method that creates the object has the calls of its initializers, a member type its own.
    assert_eq!(
        setup(
            "public class A",
            "  static int other() { return 1; }
  void meth() {
    new Runnable() { int z = other(); class M { int y = new Helper().make(); } };
  }"
        ),
        [
            "A.java:A.meth() > A.java:A.other()",
            "A.java:M > Helper.java:Helper.make()",
        ]
    );
}

#[test]
fn test_java_enum_constant_receivers() {
    let status = "    OK, ERR;\n    public void log() {}\n    public Builder builder() { return new Builder(); }\n}\n";
    let status = |head: &str| format!("{head}public enum Status {{\n{status}");
    let builder = (
        "Builder.java",
        "public class Builder { public void build() {} }\n",
    );
    let main = (
        "Main.java",
        "public class Main {
    void valid() { Status.OK.log(); }
    void missing() { Status.NOPE.log(); }
    void chained() { Status.OK.builder().build(); }
    void shadowed(Other Status) { Status.OK.log(); }
    void local() { String Status = null; Status.OK.log(); }
}
",
    );
    assert_eq!(
        links(&[("Status.java", &status("")), builder, main]),
        [
            "Main.java:Main.chained() > Builder.java:Builder.build()",
            "Main.java:Main.chained() > Status.java:.builder()",
            "Main.java:Main.valid() > Status.java:.log()",
        ]
    );
    let main = (
        "Main.java",
        "public class Main {
    void valid() { pkg.Status.OK.log(); }
    void badConst() { pkg.Status.NOPE.log(); }
    void badPkg() { nope.Status.OK.log(); }
}
",
    );
    assert_eq!(
        links(&[("pkg/Status.java", &status("package pkg;\n")), main]),
        ["Main.java:Main.valid() > pkg/Status.java:.log()"]
    );
}

#[test]
fn test_java_package_qualified_static_calls() {
    let app = (
        "app/MathUtil.java",
        "package app;\npublic class MathUtil { public static int add(int a, int b) { return a + b; } }\n",
    );
    let other = (
        "other/MathUtil.java",
        "package other;\npublic class MathUtil { public static int add(int a, int b) { return 0; } }\n",
    );
    let caller = (
        "caller/Outer.java",
        "package caller;
public class Outer {
    int go() { return app.MathUtil.add(1, 2); }
    int wrong() { return nope.MathUtil.add(1, 2); }
    static class In {
        private Object app;
        class Inner {
            int control() { return other.MathUtil.add(1, 2); }
            int shadowed() { return app.MathUtil.add(1, 2); }
        }
    }
}
",
    );
    assert_eq!(
        links(&[app, other, caller]),
        [
            "caller/Outer.java:Inner.control() > other/MathUtil.java:MathUtil.add()",
            "caller/Outer.java:Outer.go() > app/MathUtil.java:MathUtil.add()",
        ]
    );
}

const SVC: (&str, &str) = (
    "Svc.java",
    "package demo;
public class Svc extends Base {
    public static final Svc INSTANCE = new Svc();
    public static Svc create() { return INSTANCE; }
    public void tick() { }
    public static void stat() { }
    public void over(String a) { }
    public void over(String a, int n) { }
}
",
);
const SVC_BASE: (&str, &str) = (
    "Base.java",
    "package demo;
public class Base {
    protected Svc inheritedSvc;
    public void up() { }
}
",
);

/// The targets of the method references in `go` of a class with `members`.
fn refs(members: &str) -> Vec<String> {
    let caller = format!("package demo;\npublic class Caller extends Base {{\n{members}\n}}\n");
    (links(&[SVC, SVC_BASE, ("Caller.java", &caller)]).iter())
        .filter_map(|l| Some(l.split_once("Caller.go() ~ ")?.1.split_once(':')?.1.into()))
        .collect()
}

#[test]
fn test_java_method_references() {
    for (members, target) in [
        (
            "void run() { } void go() { exec(this::run); }",
            "Caller.run()",
        ),
        ("void go() { exec(super::up); }", "Base.up()"),
        (
            "private Svc svc; void go() { exec(svc::tick); }",
            "Svc.tick()",
        ),
        (
            "private Svc svc; void go() { exec(this.svc::tick); }",
            "Svc.tick()",
        ),
        ("void go() { exec(inheritedSvc::tick); }", "Svc.tick()"),
        ("void go(Svc s) { exec(s::tick); }", "Svc.tick()"),
        (
            "void go() { Svc s = new Svc(); Runnable r = s::tick; }",
            "Svc.tick()",
        ),
        ("Runnable go(Svc s) { return s::tick; }", "Svc.tick()"),
        ("void go() { exec(Svc::stat); }", "Svc.stat()"),
        ("void go() { exec(Svc::tick); }", "Svc.tick()"),
        ("void go() { exec(demo.Svc::stat); }", "Svc.stat()"),
        (
            "static class In { static void deep() { } } void go() { exec(Caller.In::deep); }",
            "In.deep()",
        ),
        ("void go() { exec(Svc::<String>stat); }", "Svc.stat()"),
        ("void go() { exec(new Svc()::tick); }", "Svc.tick()"),
        ("void go() { exec(Svc.create()::tick); }", "Svc.tick()"),
        ("void go() { exec(Svc.INSTANCE::tick); }", "Svc.tick()"),
        ("void go(Svc s) { exec(s::up); }", "Base.up()"),
        ("void go(Svc s) { run(() -> exec(s::tick)); }", "Svc.tick()"),
        ("void go() { exec(Svc<String>::stat); }", "Svc.stat()"),
        ("void go() { exec(demo.Svc<String>::stat); }", "Svc.stat()"),
    ] {
        assert_eq!(refs(members), [target], "{members}");
    }
}

#[test]
fn test_java_undecided_method_references() {
    for members in [
        "void go(Svc s) { exec(s::over); }",
        "void go() { exec(Svc::new); exec(int[]::new); }",
        "void go() { var s = unknown(); exec(s::tick); }",
        "void go(Svc s) { exec(s::missing); }",
        "void go(String s) { exec(s::tick); }",
        "private Svc svc; void go() { String svc = null; exec(svc::tick); }",
        "void go() { Other demo = null; exec(demo.Svc::stat); }",
        "void go(Other demo) { exec(demo.Svc::stat); }",
        "private Other demo; void go() { exec(demo.Svc::stat); }",
        "void go() { exec(other.Svc::stat); }",
    ] {
        assert!(refs(members).is_empty(), "{members}");
    }
}

#[test]
fn test_java_method_reference_edge() {
    let edges = full_edges(&[(
        "A.java",
        "class A {\n  void run() { }\n  void go() {\n    exec(this::run);\n  }\n}\n",
    )]);
    let [e] = &edges[..] else { panic!("{edges:?}") };
    assert_eq!(
        (e.relation.as_str(), e.confidence, e.confidence_score),
        ("indirect_call", Confidence::INFERRED, 0.85)
    );
    assert_eq!(
        (e.context, e.source_location.to_string().as_str()),
        ("method_reference", "L4")
    );
    // A direct call of the method wins.
    let caller = "package demo;\nclass Use { void go(Svc s) { exec(s::tick); s.tick(); } }\n";
    assert_eq!(
        links(&[SVC, SVC_BASE, ("Use.java", caller)]),
        ["Use.java:Use.go() > Svc.java:Svc.tick()"]
    );
}
