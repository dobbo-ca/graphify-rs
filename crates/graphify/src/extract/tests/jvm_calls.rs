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

/// The calls with the class `A` that has the members `body`, and what `head` says before them. The
/// call of a type (`new T()`, D-128) is left out.
fn setup(head: &str, body: &str) -> Vec<String> {
    let a = format!("package p;\n{head} {{\n{body}\n}}\n");
    let mut all = links(&[HELPER, OTHER, BASE, ("A.java", &a)]);
    all.retain(|l| l.ends_with("()"));
    all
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

/// The one file `A.kt`: its links as `source > target`, without the file.
fn kt(src: &str) -> Vec<String> {
    (links(&[("A.kt", src)]).iter())
        .map(|l| l.replace("A.kt:", ""))
        .collect()
}

#[test]
fn test_kotlin_object_inherited_and_extension_members() {
    for (src, want) in [
        (
            "interface Theme {\n    fun icon() = 1\n}\nobject Fallback : Theme {}\n",
            "render() > Theme.icon()",
        ),
        (
            "object Fallback : Base()\nopen class Base : Theme()\nopen class Theme {\n    fun icon() = 1\n}\n",
            "render() > Theme.icon()",
        ),
        (
            "object Fallback {}\nfun Fallback.icon() = 1\n",
            "render() > icon()",
        ),
        (
            "interface Theme\nobject Fallback : Theme {}\nfun Theme.icon() = 1\n",
            "render() > icon()",
        ),
        // A member goes before an extension.
        (
            "object Fallback {\n    fun icon() = 1\n}\nfun Fallback.icon() = 1\n",
            "render() > Fallback.icon()",
        ),
        (
            "object Fallback {}\nclass Theme\nfun Theme.icon() = 1\n",
            "",
        ),
        (
            "object Fallback {}\nclass Theme {\n    fun icon() = 1\n}\n",
            "",
        ),
        // What a base outside the corpus declares is not known.
        (
            "object Fallback : Missing() {}\nfun Fallback.icon() = 1\n",
            "",
        ),
    ] {
        let got = kt(&format!("{src}fun render() = Fallback.icon()\n"));
        assert_eq!(got.join(", "), want, "{src}");
    }
    // The object and its interface in other files.
    let theme = (
        "a/Theme.kt",
        "package a\ninterface Theme {\n    fun icon() = 1\n}\n",
    );
    let object = (
        "b/Fallback.kt",
        "package b\nimport a.Theme\nobject Fallback : Theme {}\n",
    );
    for import in ["b.Fallback", "b.*"] {
        let main = format!("package c\nimport {import}\nfun render() = Fallback.icon()\n");
        assert_eq!(
            links(&[theme, object, ("Main.kt", &main)]),
            ["Main.kt:render() > a/Theme.kt:Theme.icon()"]
        );
    }
}

#[test]
fn test_kotlin_super_of_a_named_base() {
    assert_eq!(
        kt("open class B {
    open fun f() {}
}
interface I {
    fun g() {}
    fun f() {}
}
interface J : I
interface K {
    fun g() {}
}
class S : B(), J, K {
    override fun f() { super<B>.f() }
    fun h() { super<J>.g() }
    fun none() { super<I>.g(); super<Missing>.g() }
}
"),
        ["S.f() > B.f()", "S.h() > I.g()"]
    );
}

#[test]
fn test_kotlin_explicit_backing_fields() {
    let src = "package demo

class Counter {
    val count: Int
        field = 0

    fun bump(): Int = step()
    fun step(): Int = 1
}
";
    assert_eq!(kt(src), ["Counter.bump() > Counter.step()"]);
    kinds::register_kinds();
    // `field = v` in an accessor is no error, and a file that stays broken is left as it is.
    for src in [
        "class Box {\n    var value: Int = 0\n        set(v) {\n            field = v\n        }\n    fun read(): Int = value\n}\n",
        "class A {\n    val x: Int\n        field = 0\n    fun oops( {\n}\n",
    ] {
        assert_eq!(
            crate::extract::kotlin::kt_blank_backing_fields(src.as_bytes()),
            None
        );
    }
}

#[test]
fn test_kotlin_enum_constant_receivers() {
    let status = (
        "Status.kt",
        "enum class Status {\n    OK, ERR;\n    fun log() {}\n}\n",
    );
    let main = (
        "Main.kt",
        "fun valid() { Status.OK.log() }
fun missing() { Status.NOPE.log() }
fun hidden(Status: Other) { Status.OK.log() }
class Outer {
    class Inner {
        fun nested() { Status.OK.log() }
    }
}
",
    );
    assert_eq!(
        links(&[status, main]),
        [
            "Main.kt:Inner.nested() > Status.kt:Status.log()",
            "Main.kt:valid() > Status.kt:Status.log()",
        ]
    );
    let a = (
        "a/Status.kt",
        "package a\nenum class Status {\n    OK;\n    fun logA() {}\n    fun shared() {}\n}\n",
    );
    let b = (
        "b/Status.kt",
        "package b\nenum class Status {\n    OK;\n    fun shared() {}\n}\n",
    );
    let main = (
        "Main.kt",
        "fun qualified() { a.Status.OK.logA() }
fun badConst() { a.Status.NOPE.logA() }
fun ambiguous() { Status.OK.shared() }
fun hidden(a: Other) { a.Status.OK.logA() }
",
    );
    assert_eq!(
        links(&[a, b, main]),
        ["Main.kt:qualified() > a/Status.kt:Status.logA()"]
    );
    // A Java enum.
    let java = ("Level.java", "enum Level { LOW; void set() {} }\n");
    assert_eq!(
        links(&[java, ("Main.kt", "fun go() { Level.LOW.set() }\n")]),
        ["Main.kt:go() > Level.java:.set()"]
    );
}

#[test]
fn test_kotlin_negated_receivers() {
    let rule = |pkg: &str, kind: &str| {
        format!("package {pkg}\n{kind} Rule {{\n    fun ready(): Boolean = true\n}}\n")
    };
    let entry = (
        "Use.kt",
        "package ui
import support.Rule
class Entry {
    fun positive() = Rule.ready()
    fun negative() = !Rule.ready()
    fun grouped() = !(Rule.ready())
}
",
    );
    assert_eq!(
        links(&[
            ("Other.kt", &rule("other", "object")),
            ("Rule.kt", &rule("support", "object")),
            entry
        ]),
        [
            "Use.kt:Entry.grouped() > Rule.kt:Rule.ready()",
            "Use.kt:Entry.negative() > Rule.kt:Rule.ready()",
            "Use.kt:Entry.positive() > Rule.kt:Rule.ready()",
        ]
    );
    let entry = (
        "Use.kt",
        "package support
fun check(rule: Rule) = !rule.ready()
fun grouped(rule: Boolean) = (!rule).ready()
fun safe(rule: Rule?) = rule?.ready()
",
    );
    assert_eq!(
        links(&[("Rule.kt", &rule("support", "class")), entry]),
        [
            "Use.kt:check() > Rule.kt:Rule.ready()",
            "Use.kt:safe() > Rule.kt:Rule.ready()",
        ]
    );
}

const IS_OK: &str = "fun isOk(x: Int): Boolean = x > 0\n";

#[test]
fn test_kotlin_function_references_in_a_file() {
    for body in [
        "fun go(xs: List<Int>): List<Int> { return xs.filter(::isOk) }",
        "fun go(xs: List<Int>) = xs.filter(::isOk)",
        "fun go() { val f = ::isOk }",
        "fun go() { val f = listOf(::isOk) }",
        "fun go(xs: List<Int>) { run { xs.filter(::isOk) } }",
    ] {
        let src = format!("{IS_OK}{body}\n");
        assert_eq!(kt(&src), ["go() ~ isOk()"], "{body}");
        let edges = full_edges(&[("A.kt", &src)]);
        let e = &edges[0];
        assert_eq!(
            (e.confidence, e.confidence_score, e.context),
            (Confidence::INFERRED, 0.85, "function_reference")
        );
    }
    let base = "open class Base {\n  fun ping() {}\n}\n";
    let child = "class C : Base() {\n  fun go() { exec(::ping) }\n}\n";
    for (src, want) in [
        (
            "fun run() {}\nclass Other { fun run() {} }\nclass C {\n  fun run() {}\n  fun go() { exec(::run) }\n}\nfun top() { exec(::run) }\n".to_string(),
            "C.go() ~ C.run(), top() ~ run()",
        ),
        (format!("{base}{child}"), "C.go() ~ Base.ping()"),
        (format!("{child}{base}"), "C.go() ~ Base.ping()"),
        (
            format!("open class Root {{\n  fun ping() {{}}\n}}\nopen class Base : Root() {{\n  fun x() {{}}\n}}\n{child}"),
            "C.go() ~ Root.ping()",
        ),
        (
            format!("interface Base {{\n  fun ping() {{}}\n}}\n{}", child.replace("Base()", "Base")),
            "C.go() ~ Base.ping()",
        ),
        (
            format!("fun ping() {{}}\nclass D {{ fun ping() {{}} }}\n{base}{child}"),
            "C.go() ~ Base.ping()",
        ),
        (
            "class C {\n  val f = ::ping\n  fun ping() {}\n}\n".to_string(),
            "C ~ C.ping()",
        ),
        // Another class's method is not in scope; a constructor and a class are no functions.
        ("class D { fun ping() {} }\nfun go() { exec(::ping) }\n".to_string(), ""),
        (
            "class D\nfun go() { exec(::D); exec(D::class); exec(::missing) }\n".to_string(),
            "",
        ),
        ("fun go() { exec(::go) }\n".to_string(), ""),
        // One of two overloads, a local function, and an extension.
        (
            "class C {\n  fun a(x: Int) {}\n  fun a(x: String) {}\n  fun go() { exec(::a) }\n}\n".to_string(),
            "",
        ),
        (format!("{IS_OK}fun go() {{\n  fun isOk(x: Int) = true\n  exec(::isOk)\n}}\n"), ""),
        (
            format!("{IS_OK}fun go() {{\n  isOk(1)\n  exec(::isOk)\n}}\n"),
            "go() > isOk()",
        ),
    ] {
        assert_eq!(kt(&src).join(", "), want, "{src}");
    }
}

#[test]
fn test_kotlin_function_references_across_files() {
    let a = format!("package a\n{IS_OK}");
    let b = "package b\nimport a.isOk\nclass D { fun isOk(x: Int) = false }\nfun go(xs: List<Int>) = xs.filter(::isOk)\n";
    assert_eq!(
        links(&[("A.kt", &a), ("B.kt", b)]),
        ["B.kt:go() ~ A.kt:isOk()"]
    );
    let same = "package a\nfun go(xs: List<Int>) = xs.filter(::isOk)\n";
    assert_eq!(
        links(&[("A.kt", &a), ("B.kt", same)]),
        ["B.kt:go() ~ A.kt:isOk()"]
    );
    let none = "package b\nfun go(xs: List<Int>) = xs.filter(::isOk)\n";
    assert_eq!(links(&[("A.kt", &a), ("B.kt", none)]), [""; 0]);
    let base = "package a\nopen class Base {\n  fun ping() {}\n}\n";
    let child = "package b\nimport a.Base\nclass C : Base() {\n  fun go() { exec(::ping); exec(::isOk) }\n}\n";
    let ok = format!("package b\n{IS_OK}");
    assert_eq!(
        links(&[("A.kt", base), ("B.kt", child), ("C.kt", &ok), ("D.kt", &a)]),
        [
            "B.kt:C.go() ~ A.kt:Base.ping()",
            "B.kt:C.go() ~ C.kt:isOk()"
        ]
    );
}

#[test]
fn test_java_calls_respect_an_import_of_an_outside_type() {
    let svc = (
        "p/Svc.java",
        "package p;\npublic class Svc {\n  static int tick() { return 1; }\n}\n",
    );
    let sub = (
        "p/Sub.java",
        "package p;\npublic class Sub extends Svc {}\n",
    );
    let b = |import: &str| {
        let src = format!(
            "package q;\nimport {import};\nclass B {{\n  int z = Svc.tick();\n  static {{ Svc.tick(); Sub.tick(); }}\n  void m() {{ Svc.tick(); }}\n}}\n"
        );
        links(&[svc, sub, ("q/B.java", &src)])
    };
    assert_eq!(b("java.util.Svc"), [""; 0]);
    assert_eq!(
        b("p.Svc"),
        [
            "q/B.java:B > p/Svc.java:Svc.tick()",
            "q/B.java:B.m() > p/Svc.java:Svc.tick()",
        ]
    );
    let src = "package q;\nimport ext.Sub;\nclass B {\n  int z = Sub.tick();\n}\n";
    assert_eq!(links(&[svc, sub, ("q/B.java", src)]), [""; 0]);
}

#[test]
fn test_java_type_parameter_is_no_class() {
    let t = ("T.java", "class T {\n  void tick() {}\n}\n");
    for a in [
        "class A<T extends Runnable> {\n  void go() { exec(T::tick); }\n}\n",
        "class A {\n  <T> void go(T x) { exec(T::tick); }\n}\n",
    ] {
        assert_eq!(links(&[t, ("A.java", a)]), [""; 0], "{a}");
    }
}

/// #866: the fields of a type are read once, not for each initializer.
#[test]
fn test_java_many_initializers_are_linear() {
    let n = 10_000;
    let t = std::time::Instant::now();
    let line = |f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<String>();
    let fields = line(&|i| format!("  static final Helper C{i} = mk({i});\n"));
    let constants = line(&|i| format!("  C{i}(mk({i})),\n"));
    let mk = "  static Helper mk(int i) { return null; }\n";
    for src in [
        format!("class A {{\n{mk}{fields}}}\n"),
        format!("enum A {{\n{constants}  ;\n{mk}}}\n"),
    ] {
        assert_eq!(links(&[("A.java", &src)]).len(), 1);
    }
    // A few seconds in a debug build; minutes when each one reads all fields.
    assert!(t.elapsed().as_secs() < 30, "{:?}", t.elapsed());
}

#[test]
fn test_kotlin_function_reference_scopes() {
    let ping = "fun ping() {}\n";
    for (src, want) in [
        // A property of the class, of a base or of the companion.
        ("class A { val ping = 1; fun go() { exec(::ping) } }", ""),
        (
            "class A(val ping: String) { fun go() { exec(::ping) } }",
            "",
        ),
        (
            "open class B { val ping = 1 }\nclass A : B() { fun go() { exec(::ping) } }",
            "",
        ),
        (
            "class A { companion object { val ping = 1; fun go() { exec(::ping) } } }",
            "",
        ),
        // A plain constructor parameter is no property.
        (
            "class A(ping: String) { fun go() { exec(::ping) } }",
            "A.go() ~ ping()",
        ),
        // A companion sees no instance method.
        (
            "class O { fun ping() {}; companion object { fun go() { exec(::ping) } } }",
            ".go() ~ ping()",
        ),
        (
            "class O { fun ping() {}; companion object { val f = exec(::ping) } }",
            "O ~ ping()",
        ),
        (
            "class O { companion object { fun ping() {}; fun go() { exec(::ping) } } }",
            ".go() ~ .ping()",
        ),
        // What a base outside the corpus declares is not known.
        ("class A : Missing() { fun go() { exec(::ping) } }", ""),
    ] {
        let got = kt(&format!("{ping}{src}\n"));
        assert_eq!(got.join(", "), want, "{src}");
    }
}

#[test]
fn test_kotlin_function_reference_import_alias() {
    let a = ("a/A.kt", "package a\nfun other() {}\n");
    let p = ("b/P.kt", "package b\nfun ping() {}\nfun other() {}\n");
    for (import, name, want) in [
        ("a.other as ping", "ping", "a/A.kt:other()"),
        ("a.other as x", "other", "b/P.kt:other()"),
        ("kotlin.text.toInt as ping", "ping", ""),
    ] {
        let src = format!("package b\nimport {import}\nfun go() {{ exec(::{name}) }}\n");
        let got = links(&[a, p, ("b/B.kt", &src)]).join(", ");
        let want = if want.is_empty() {
            String::new()
        } else {
            format!("b/B.kt:go() ~ {want}")
        };
        assert_eq!(got, want, "{import}");
    }
}

#[test]
fn test_kotlin_property_hides_an_object() {
    let head = "object F : T()\nopen class T { fun icon() = 1 }\nclass U { fun icon() = 1 }\n";
    for (src, want) in [
        (
            "open class B { val F = makeU() }\nclass H : B() { fun r() { F.icon() } }",
            "",
        ),
        (
            "class H { companion object { val F = makeU() }\n fun r() = F.icon() }",
            "",
        ),
        ("class H { fun r() { F.icon() } }", "H.r() > T.icon()"),
    ] {
        assert_eq!(kt(&format!("{head}{src}\n")).join(", "), want, "{src}");
    }
}

#[test]
fn test_kotlin_enum_constant_override() {
    let s = "enum class S {\n  OK { override fun log() {} }, ERR;\n  open fun log() {}\n  fun all() {}\n}\n";
    let r = "fun r() { S.OK.log(); S.OK.all() }\nfun e() { S.ERR.log() }\n";
    assert_eq!(
        kt(&format!("{s}{r}")),
        ["e() > S.log()", "r() > OK.log()", "r() > S.all()"]
    );
}
