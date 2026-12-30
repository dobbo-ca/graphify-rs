//! #995 (D-1230): a bare call in a method reaches the methods of its own class, of the bases and
//! of the classes around it, never an unrelated class's method of the same file.

use crate::extract::tests::util::want_edges;

fn check(srcs: &[(&str, &str)], want: &[[&str; 3]], unwanted: &[[&str; 3]]) {
    crate::extract::kinds::register_kinds();
    want_edges(srcs, want, unwanted);
}

/// A Swift member is labelled `.name()`.
fn label<'a>(file: &str, l: &'a str) -> &'a str {
    match l.find('.') {
        Some(at) if file.ends_with(".swift") => &l[at..],
        _ => l,
    }
}

#[test]
fn a_bare_call_takes_no_unrelated_method_of_the_file() {
    for (file, src) in [
        (
            "App.java",
            "class Service { void fetch() {} }\nclass Caller { void go() { fetch(); } }\n",
        ),
        (
            "App.scala",
            "class Service { def fetch(): Unit = {} }\nclass Caller { def go(): Unit = { fetch() } }\n",
        ),
        (
            "App.cs",
            "class Service { void fetch() {} }\nclass Caller { void go() { fetch(); } }\n",
        ),
        (
            "app.cpp",
            "class Service { void fetch() {} };\nclass Caller { void go() { fetch(); } };\n",
        ),
        (
            "app.h",
            "class Service { void fetch() {} };\nclass Caller { void go() { fetch(); } };\n",
        ),
        (
            "App.swift",
            "class Service { func fetch() {} }\nclass Caller { func go() { fetch() } }\n",
        ),
        (
            "Free.swift",
            "class Service { func fetch() {} }\nfunc go() { fetch() }\n",
        ),
    ] {
        let from = if file == "Free.swift" {
            "go()"
        } else {
            "Caller.go()"
        };
        check(&[(file, src)], &[], &[[from, "calls", "Service.fetch()"]]);
    }
}

#[test]
fn a_bare_call_still_reaches_own_inherited_and_outer_methods() {
    for (file, src) in [
        (
            "App.java",
            "class Base { void inherited() {} }\nclass Outer extends Base {\n  void outerMethod() {}\n  class Inner { void own() {} void run() { own(); outerMethod(); inherited(); } }\n}\nclass Other { void own() {} void outerMethod() {} void inherited() {} }\n",
        ),
        (
            "App.scala",
            "class Base { def inherited(): Unit = {} }\nclass Outer extends Base {\n  def outerMethod(): Unit = {}\n  class Inner { def own(): Unit = {}\n    def run(): Unit = { own(); outerMethod(); inherited() } }\n}\nclass Other { def own(): Unit = {}\n  def outerMethod(): Unit = {}\n  def inherited(): Unit = {} }\n",
        ),
        (
            "App.cs",
            "class Base { protected void inherited() {} }\nclass Outer : Base {\n  static void outerMethod() {}\n  class Inner { void own() {} void run() { own(); outerMethod(); inherited(); } }\n}\nclass Other { void own() {} void outerMethod() {} void inherited() {} }\n",
        ),
        (
            "app.cpp",
            "class Base { public: void inherited() {} };\nclass Outer : public Base {\n  static void outerMethod() {}\n  class Inner { void own() {} void run() { own(); outerMethod(); inherited(); } };\n};\nclass Other { void own() {} void outerMethod() {} void inherited() {} };\n",
        ),
        (
            "App.swift",
            "class Base { func inherited() {} }\nclass Outer: Base {\n  static func outerMethod() {}\n  class Inner { func own() {}\n    func run() { own(); outerMethod(); inherited() } }\n}\nclass Other { func own() {}\n  func outerMethod() {}\n  func inherited() {} }\n",
        ),
    ] {
        check(
            &[(file, src)],
            &[
                ["Inner.run()", "calls", "Inner.own()"],
                ["Inner.run()", "calls", "Outer.outerMethod()"],
                ["Inner.run()", "calls", "Base.inherited()"],
            ]
            .map(|e| e.map(|l| label(file, l))),
            &[],
        );
    }
}

#[test]
fn a_cpp_method_reaches_the_member_of_a_plain_base_out_of_line() {
    check(
        &[
            (
                "s.h",
                "class Base { public: void step(); };\nclass Run : public Base { void go(); };\nclass Other { public: void step(); };\n",
            ),
            (
                "s.cpp",
                "#include \"s.h\"\nvoid Base::step() {}\nvoid Other::step() {}\nvoid Run::go() { step(); }\n",
            ),
        ],
        &[["Run.go()", "calls", "Base.step()"]],
        &[["Run.go()", "calls", "Other.step()"]],
    );
}

#[test]
fn a_method_that_the_file_imports_by_name_still_binds() {
    for (file, src) in [
        (
            "Util.java",
            "package p;\nimport static p.Util.help;\nclass Caller { void go() { help(); } }\nclass Util { static void help() {} }\n",
        ),
        (
            "Util.scala",
            "import Util._\nclass Caller { def go(): Unit = { help() } }\nobject Util { def help(): Unit = {} }\n",
        ),
        (
            "Util.cs",
            "using static Util;\nclass Caller { void go() { help(); } }\nstatic class Util { public static void help() {} }\n",
        ),
    ] {
        check(
            &[(file, src)],
            &[["Caller.go()", "calls", "Util.help()"]],
            &[],
        );
    }
}

#[test]
fn a_swift_protocol_extension_method_still_binds() {
    check(
        &[(
            "P.swift",
            "protocol P {}\nextension P { func help() {} }\nclass A: P { func go() { help() } }\nclass B { func help() {} }\n",
        )],
        &[[".go()", "calls", ".help()"]],
        &[],
    );
}

// Calls that must stay.
#[test]
fn plain_calls_of_an_inherited_or_enclosing_method_stay() {
    for (file, src, from, to) in [
        (
            "I.java",
            "interface P { default void help() {} }\nclass A implements P { void go() { help(); } }\nclass B { void help() {} }\n",
            "A.go()",
            "P.help()",
        ),
        (
            "T.scala",
            "trait T { def help(): Unit = {} }\nclass Base\nclass A extends Base with T { def go(): Unit = { help() } }\nclass B { def help(): Unit = {} }\n",
            "A.go()",
            "T.help()",
        ),
        (
            "N.scala",
            "class A { def go(): Unit = { new T { def x(): Unit = { help() } } } }\ntrait T { def help(): Unit = {} }\n",
            "A.go()",
            "T.help()",
        ),
        (
            "X.swift",
            "class A { func go() { help() } }\nextension A { func help() {} }\nclass B { func help() {} }\n",
            ".go()",
            ".help()",
        ),
        (
            "t.cpp",
            "template <class T> class Base { public: void help() {} };\nclass A : public Base<int> { void go() { help(); } };\nclass B { void help() {} };\n",
            "A.go()",
            "Base.help()",
        ),
        (
            "s.cpp",
            "struct B { void help() {} };\nstruct A { void help() {} void go(); };\nvoid A::go() { help(); }\n",
            "A.go()",
            "A.help()",
        ),
        (
            "M.scala",
            "class A { import U._\n  def go(): Unit = { help() } }\nobject U { def help(): Unit = {} }\n",
            "A.go()",
            "U.help()",
        ),
        (
            "C.swift",
            "protocol P {}\nextension P { func help() {} }\nclass A { func go() { help() } }\nextension A: P {}\n",
            ".go()",
            ".help()",
        ),
        (
            "A.java",
            "class O { void help() {} void go() { new Object() { void x() { help(); } }; } }\nclass B { void help() {} }\n",
            "Object.x()",
            "O.help()",
        ),
        (
            "u.cpp",
            "void ns::help() {}\nvoid ns::go() { help(); }\n",
            "ns.go()",
            "ns.help()",
        ),
    ] {
        check(&[(file, src)], &[[from, "calls", to]], &[]);
    }
}

// Review of #1049: the chain around these can be incomplete, or the link is not `inherits`.
#[test]
fn a_call_whose_class_chain_is_wider_than_its_bases_stays() {
    for (files, from, to) in [
        (
            vec![
                (
                    "foo.h",
                    "class Foo { static int clampIt(int v); class Inner { public: void run(); }; };\n",
                ),
                (
                    "foo.cpp",
                    "#include \"foo.h\"\nint Foo::clampIt(int v) { return v; }\nvoid Foo::Inner::run() { clampIt(1); }\n",
                ),
            ],
            "Inner.run()",
            "Foo.clampIt()",
        ),
        (
            vec![(
                "p.cpp",
                "class Foo { static int clampIt(int v); };\nint Foo::clampIt(int v) { return v; }\nclass Foo::Impl { void run() { clampIt(1); } };\n",
            )],
            "Impl.run()",
            "Foo.clampIt()",
        ),
        (
            vec![(
                "Op.java",
                "enum Op { PLUS { int apply(int a) { return check(a); } }; abstract int apply(int a); static int check(int a) { return a; } }\n",
            )],
            "PLUS.apply()",
            ".check()",
        ),
        (
            vec![(
                "S.scala",
                "trait Logging { def info(m: String): Unit = {} }\ntrait Service { self: Logging => def go(): Unit = { info(\"x\") } }\n",
            )],
            "Service.go()",
            "Logging.info()",
        ),
        (
            vec![(
                "M.scala",
                "class Base { def help(): Unit = {} }\nobject O {\n  class Mid extends Base\n  class Leaf extends Mid { def go(): Unit = { help() } }\n}\n",
            )],
            "Leaf.go()",
            "Base.help()",
        ),
        (
            vec![(
                "I.scala",
                "class Ctx { def help(): Unit = {} }\nclass Caller(ctx: Ctx) { import ctx._\n  def go(): Unit = { help() } }\n",
            )],
            "Caller.go()",
            "Ctx.help()",
        ),
        (
            vec![
                ("Card.swift", "import UIKit\nclass Card: UIView {}\n"),
                (
                    "Card+Setup.swift",
                    "import UIKit\nextension Card { func setup() { pin() } }\nextension UIView { func pin() {} }\n",
                ),
            ],
            ".setup()",
            ".pin()",
        ),
        (
            vec![(
                "A.swift",
                "enum Theme { enum Colors { static let red = make(1)\n static func make(_ v: Int) -> Int { return v } } }\n",
            )],
            "Colors",
            ".make()",
        ),
    ] {
        check(&files, &[[from, "calls", to]], &[]);
    }
}

// Second review of #1049.
#[test]
fn a_namesake_or_an_open_base_chooses_no_wrong_target() {
    // Two Swift types of one name are not each other's base.
    check(
        &[
            ("A.swift", "struct Row: View { func layout() {} }\n"),
            (
                "B.swift",
                "func layout() {}\nstruct Row: View { func show() { layout() } }\n",
            ),
        ],
        &[[".show()", "calls", "layout()"]],
        &[[".show()", "calls", ".layout()"]],
    );
    // `start()` may be `Thread.start()`.
    check(
        &[(
            "Server.java",
            "class Server { void start() {} class Worker extends Thread { void boot() { start(); } } }\n",
        )],
        &[],
        &[["Worker.boot()", "calls", "Server.start()"]],
    );
    // Three `min`: the two of the file do not make the third one unique.
    check(
        &[
            (
                "a.cpp",
                "class A { int min(int a,int b){return 0;} };\nclass B { int min(int a,int b){return 0;} };\nclass C { void go(){ min(1,2); } };\n",
            ),
            ("b.cpp", "class D { int min(int a,int b){return 0;} };\n"),
        ],
        &[],
        &[["C.go()", "calls", "D.min()"]],
    );
}
