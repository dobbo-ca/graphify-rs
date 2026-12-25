//! graphify-rs-0gc.76 (D-128): each Java overload is its own node, keyed by arity and erased
//! signature, and a call binds to the overload its argument count fits (upstream #5251).

use crate::extract::{file_from_bytes, resolve};

/// The node ids of `label` in order of declaration, and every `calls` edge as (source, target).
struct G {
    nodes: Vec<(String, String)>,
    calls: Vec<(String, String)>,
}

impl G {
    fn new(srcs: &[(&str, &str)]) -> G {
        crate::extract::kinds::register_kinds();
        let results: Vec<_> = srcs
            .iter()
            .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
            .collect();
        let files: Vec<String> = srcs.iter().map(|(rel, _)| (*rel).to_string()).collect();
        let ext = resolve(&results, &files, 1);
        G {
            nodes: ext
                .nodes
                .iter()
                .map(|n| (n.label.to_string(), n.id.to_string()))
                .collect(),
            calls: ext
                .edges
                .iter()
                .filter(|e| e.relation.as_str() == "calls")
                .map(|e| (e.source.to_string(), e.target.to_string()))
                .collect(),
        }
    }

    fn ids(&self, label: &str) -> Vec<&str> {
        self.nodes
            .iter()
            .filter(|n| n.0 == label)
            .map(|n| n.1.as_str())
            .collect()
    }

    fn called(&self, id: &str) -> Vec<&str> {
        self.calls
            .iter()
            .filter(|c| c.0 == id)
            .map(|c| c.1.as_str())
            .collect()
    }
}

const MESSAGES: &str = "package demo;
public class Messages {
    public static String banner(int code) {
        return fmt(code);
    }
    public static String banner(int code, String format) {
        return pad(format);
    }
    static String fmt(int c) { return \"\"; }
    static String pad(String t) { return t; }
}
";

const CALLER: &str = "package demo;
public class Caller {
    public String one() { return Messages.banner(1); }
    public String two() { return Messages.banner(1, \"x\"); }
}
";

#[test]
fn test_each_overload_keeps_its_node_callers_and_callees() {
    let g = G::new(&[("Messages.java", MESSAGES), ("Caller.java", CALLER)]);
    let banner = g.ids("Messages.banner()");
    assert_eq!(banner.len(), 2, "{:?}", g.nodes);
    // The first overload keeps the plain id.
    assert_eq!(banner[0], "messages_java_messages_banner");
    assert_ne!(banner[0], banner[1]);
    assert_eq!(g.called(banner[0]), g.ids("Messages.fmt()"));
    assert_eq!(g.called(banner[1]), g.ids("Messages.pad()"));
    // Each caller reaches the overload its argument count fits.
    assert_eq!(g.called(g.ids("Caller.one()")[0]), [banner[0]]);
    assert_eq!(g.called(g.ids("Caller.two()")[0]), [banner[1]]);
}

#[test]
fn test_a_method_without_overloads_keeps_its_plain_id() {
    let g = G::new(&[("Messages.java", MESSAGES)]);
    assert_eq!(g.ids("Messages.fmt()"), ["messages_java_messages_fmt"]);
}

#[test]
fn test_a_bare_call_picks_by_argument_count() {
    let g = G::new(&[(
        "Svc.java",
        "public class Svc {
    public void run() { a(); }
    public void run(int x) { b(); }
    public void twice() { run(1); }
    public void once() { run(); }
    static void a() { }
    static void b() { }
}
",
    )]);
    let run = g.ids("Svc.run()");
    assert_eq!(run.len(), 2, "{:?}", g.nodes);
    assert_eq!(g.called(run[0]), g.ids("Svc.a()"));
    assert_eq!(g.called(run[1]), g.ids("Svc.b()"));
    assert_eq!(g.called(g.ids("Svc.twice()")[0]), [run[1]]);
    assert_eq!(g.called(g.ids("Svc.once()")[0]), [run[0]]);
}

#[test]
fn test_same_count_overloads_bind_to_the_first() {
    let g = G::new(&[(
        "S.java",
        "public class S {
    static void put(int x) { }
    static void put(String x) { }
    static void call() { put(1); }
}
",
    )]);
    let put = g.ids("S.put()");
    assert_eq!(put.len(), 2, "{:?}", g.nodes);
    assert_eq!(put[0], "s_java_s_put");
    assert_eq!(g.called(g.ids("S.call()")[0]), [put[0]]);
}

#[test]
fn test_a_count_that_fits_several_overloads_binds_to_the_first_that_fits() {
    let g = G::new(&[(
        "T.java",
        "public class T {
    static void f() { }
    static void f(int x) { }
    static void f(String x) { }
    static void call() { f(1); }
}
",
    )]);
    let f = g.ids("T.f()");
    assert_eq!(f.len(), 3, "{:?}", g.nodes);
    assert_eq!(g.called(g.ids("T.call()")[0]), [f[1]]);
}

/// Upstream #5920: `build(A)` never takes a call with two arguments, bare, typed or inherited.
#[test]
fn test_a_call_never_binds_an_overload_its_count_rules_out() {
    let g = G::new(&[
        (
            "Svc.java",
            "class Svc {
  String build(String a) { return a; }
  String build(String a, Integer n) { return a; }
  String build(String a, Boolean b) { return a; }
  String same() { return build(\"x\", true); }
  String noted() { return build(\"x\" /* only one */); }
}
",
        ),
        (
            "Caller.java",
            "class Caller {
  private final Svc svc = new Svc();
  String direct() { return svc.build(\"x\", Boolean.TRUE); }
}
",
        ),
        (
            "Sub.java",
            "class Sub extends Svc {
  String go() { return build(\"x\", 1); }
}
",
        ),
    ]);
    let build = g.ids("Svc.build()");
    assert_eq!(build.len(), 3, "{:?}", g.nodes);
    for caller in ["Svc.same()", "Caller.direct()", "Sub.go()"] {
        assert_eq!(g.called(g.ids(caller)[0]), [build[1]], "{caller}");
    }
    assert_eq!(g.called(g.ids("Svc.noted()")[0]), [build[0]]);
}

#[test]
fn test_varargs_overload_accepts_extra_arguments() {
    let g = G::new(&[(
        "V.java",
        "class V {
  void log(String a) {}
  void log(String fmt, Object... args) {}
  void use() { log(\"a\", 1, 2); }
}
",
    )]);
    assert_eq!(g.called(g.ids("V.use()")[0]), [g.ids("V.log()")[1]]);
}

#[test]
fn test_an_overloaded_implementer_keeps_its_dispatch_edge() {
    crate::extract::kinds::register_kinds();
    let srcs = [
        (
            "G.java",
            "public interface G {\n    void greet(String s);\n}\n",
        ),
        (
            "H.java",
            "public class H implements G {
    public void greet(String s) { }
    public void greet() { }
}
",
        ),
    ];
    let results: Vec<_> = srcs
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(rel, _)| (*rel).to_string()).collect();
    let ext = resolve(&results, &files, 1);
    let n = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "dispatches_to")
        .count();
    assert_eq!(n, 1, "{:?}", ext.edges);
}

/// #876: `new T()` is a call of the type `T` the file can see, and of nothing else.
#[test]
fn a_construction_calls_the_type_in_scope() {
    let g = G::new(&[
        (
            "a/Impl.java",
            "package a; public class Impl { public Impl() {} }\n",
        ),
        (
            "a/Same.java",
            "package a; class Same { void s() { new Impl(); } }\n",
        ),
        (
            "b/One.java",
            "package b; import a.Impl; class One { void s() { new Impl(); } }\n",
        ),
        (
            "b/Wild.java",
            "package b; import a.*; class Wild { void s() { new Impl(); } }\n",
        ),
        (
            "c/Full.java",
            "package c; class Full { void s() { new a.Impl(); } <Impl> void t() { new Impl(); } }\n",
        ),
        (
            "c/No.java",
            "package c; import ext.*; class No { void s() { new Impl(); } }\n",
        ),
        (
            "a/Anon.java",
            "package a; class Anon { void s() { new Impl() {}; } }\n",
        ),
        ("a/Py.py", "class PyOnly:\n    pass\n"),
        (
            "Def.java",
            "class Def { void s() { new PyOnly(); new Missing(); } }\n",
        ),
    ]);
    let mut from: Vec<&str> = g.calls.iter().map(|c| c.0.as_str()).collect();
    from.sort();
    assert_eq!(
        from,
        [
            "a_same_java_same_s",
            "b_one_java_one_s",
            "b_wild_java_wild_s",
            "c_full_java_full_s"
        ]
    );
    assert!(g.calls.iter().all(|c| c.1 == "a_impl_java_impl"));
}

/// #866, #876: a `new T()` in an initializer is a call of the type around it, not of itself; one in
/// a class nested in the initializer is nobody's.
#[test]
fn a_construction_in_an_initializer_is_the_types() {
    let g = G::new(&[
        (
            "a/Impl.java",
            "package a; public class Impl { void go() {} }\n",
        ),
        (
            "a/Obj.java",
            "package a; class Obj { Object f = new Impl(); }\n",
        ),
        (
            "a/Blk.java",
            "package a; class Blk { static { new Impl().go(); } }\n",
        ),
        (
            "a/Self.java",
            "package a; class Self { static final Self I = new Self(); }\n",
        ),
        (
            "a/In.java",
            "package a; class In { Object f = new Object() { void m() { new Impl(); } }; }\n",
        ),
    ]);
    let mut calls: Vec<(&str, &str)> = g.calls.iter().map(|c| (&*c.0, &*c.1)).collect();
    calls.sort();
    assert_eq!(
        calls,
        [
            ("a_blk_java_blk", "a_impl_java_impl"),
            ("a_blk_java_blk", "a_impl_java_impl_go"),
            ("a_obj_java_obj", "a_impl_java_impl"),
        ]
    );
}
