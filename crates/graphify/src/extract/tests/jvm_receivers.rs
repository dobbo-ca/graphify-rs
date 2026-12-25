//! graphify-rs-0gc.25 (D-106) and graphify-rs-0gc.91 (D-105): bare calls in a class with a base
//! outside the corpus, `Type.field.m()` receivers, Kotlin declared-type receivers and Java and
//! Kotlin interface dispatch. The 0gc.25 cases are the names of upstream's
//! `test_kotlin_java_call_edges_4935.py` (`d102/kt1/app3` in the parity work dir).

use crate::extract::tests::util::want_edges;

fn check(srcs: &[(&str, &str)], want: &[[&str; 3]], unwanted: &[[&str; 3]]) {
    crate::extract::kinds::register_kinds();
    want_edges(srcs, want, unwanted);
}

const PREFS: (&str, &str) = (
    "util/Prefs.java",
    "package util;\npublic class Prefs { public String getString(String k) { return k; } }\n",
);

#[test]
fn test_an_external_base_does_not_bind_a_bare_call_to_an_unrelated_class() {
    check(
        &[
            PREFS,
            (
                "app/Screen.kt",
                "package app\nimport android.app.Activity\nclass Screen : Activity() { fun title(): String = getString(1) }\n",
            ),
        ],
        &[],
        &[["Screen.title()", "calls", "Prefs.getString()"]],
    );
}

#[test]
fn test_a_class_without_a_base_still_binds_a_bare_call() {
    check(
        &[
            PREFS,
            (
                "app/Plain.kt",
                "package app\nclass Plain { fun title(): String = getString(1) }\n",
            ),
        ],
        &[["Plain.title()", "calls", "Prefs.getString()"]],
        &[],
    );
}

#[test]
fn test_a_java_class_with_an_external_base_gets_the_same_guard() {
    check(
        &[
            PREFS,
            (
                "app3/JScreen.java",
                "package app3;\nimport android.app.Activity;\npublic class JScreen extends Activity { public void t() { getString(1); } }\n",
            ),
        ],
        &[],
        &[["JScreen.t()", "calls", "Prefs.getString()"]],
    );
}

#[test]
fn test_an_in_repo_base_that_extends_an_external_class_still_taints_its_children() {
    check(
        &[
            PREFS,
            (
                "app/Base.kt",
                "package app\nimport android.app.Activity\nopen class Base : Activity()\n",
            ),
            (
                "app/Kid.kt",
                "package app\nclass Kid : Base() { fun title(): String = getString(1) }\n",
            ),
        ],
        &[],
        &[["Kid.title()", "calls", "Prefs.getString()"]],
    );
}

#[test]
fn test_a_member_of_an_in_repo_base_binds_through_an_external_base() {
    check(
        &[
            PREFS,
            (
                "app/Base.kt",
                "package app\nimport android.app.Activity\nopen class Base : Activity() { fun getString(i: Int): String = \"\" }\n",
            ),
            (
                "app/Kid.kt",
                "package app\nclass Kid : Base() { fun title(): String = getString(1) }\n",
            ),
        ],
        &[["Kid.title()", "calls", "Base.getString()"]],
        &[["Kid.title()", "calls", "Prefs.getString()"]],
    );
}

#[test]
fn test_a_top_level_function_is_still_called_from_a_class_with_an_external_base() {
    check(
        &[
            ("app/Util.kt", "package app\nfun helper(): Int = 1\n"),
            (
                "app/Screen.kt",
                "package app\nimport android.app.Activity\nclass Screen : Activity() { fun title(): Int = helper() }\n",
            ),
        ],
        &[["Screen.title()", "calls", "helper()"]],
        &[],
    );
}

#[test]
fn test_a_member_imported_by_name_survives_an_external_base_in_java() {
    check(
        &[
            PREFS,
            (
                "app3/JScreen.java",
                "package app3;\nimport static util.Prefs.getString;\nimport android.app.Activity;\npublic class JScreen extends Activity { public void t() { getString(1); } }\n",
            ),
        ],
        &[["JScreen.t()", "calls", "Prefs.getString()"]],
        &[],
    );
}

#[test]
fn test_java_static_field_receiver_binds_the_field_type() {
    check(
        &[
            ("Handler.java", "class Handler { void run() {} }\n"),
            ("Decoy.java", "class Decoy { void run() {} }\n"),
            (
                "Config.java",
                "class Config { static Handler handler = new Handler(); }\n",
            ),
            (
                "Client.java",
                "class Client { void go() { Config.handler.run(); } }\n",
            ),
        ],
        &[["Client.go()", "calls", "Handler.run()"]],
        &[["Client.go()", "calls", "Decoy.run()"]],
    );
}

#[test]
fn test_kotlin_declared_type_receivers() {
    check(
        &[
            ("Repo.kt", "class Repo { fun save() {} }\n"),
            ("Decoy.kt", "class Decoy { fun save() {} }\n"),
            (
                "Svc.kt",
                "class Svc(val repo: Repo) {\n    fun a(r: Repo) { r.save() }\n    fun b() { val x: Repo? = null\n        x?.save() }\n    fun c() { repo.save() }\n}\n",
            ),
        ],
        &[
            ["Svc.a()", "calls", "Repo.save()"],
            ["Svc.c()", "calls", "Repo.save()"],
        ],
        &[
            ["Svc.a()", "calls", "Decoy.save()"],
            ["Svc.c()", "calls", "Decoy.save()"],
        ],
    );
}

#[test]
fn test_java_interface_dispatch() {
    check(
        &[
            ("Shape.java", "interface Shape { double area(); }\n"),
            (
                "Circle.java",
                "class Circle implements Shape { public double area() { return 1; } }\n",
            ),
        ],
        &[["Shape.area()", "dispatches_to", "Circle.area()"]],
        &[],
    );
}

#[test]
fn test_java_interface_with_two_implementers_does_not_dispatch() {
    check(
        &[
            ("Shape.java", "interface Shape { double area(); }\n"),
            (
                "Circle.java",
                "class Circle implements Shape { public double area() { return 1; } }\n",
            ),
            (
                "Square.java",
                "class Square implements Shape { public double area() { return 2; } }\n",
            ),
        ],
        &[],
        &[
            ["Shape.area()", "dispatches_to", "Circle.area()"],
            ["Shape.area()", "dispatches_to", "Square.area()"],
        ],
    );
}

#[test]
fn test_kotlin_interface_dispatch() {
    check(
        &[
            ("Shape.kt", "interface Shape { fun area(): Int }\n"),
            (
                "Circle.kt",
                "class Circle : Shape { override fun area(): Int = 1 }\n",
            ),
        ],
        &[["Shape.area()", "dispatches_to", "Circle.area()"]],
        &[],
    );
}

/// #366: `x.m()` where `x` is a parameter, a local or a field of the class, typed by its declared
/// type (upstream 0.9.126 `_java_method_receiver_types`, `_java_type_chain_leaf`).
#[test]
fn test_java_method_receiver_type_table() {
    let src = "class Alpha {\n Alpha self() { return this; }\n void a1() {}\n}\nclass Beta {\n void b1() {}\n}\nclass Box {\n Alpha f;\n Beta g;\n void param(Alpha p) { p.a1(); }\n void local() { Alpha x = null; x.a1(); }\n void field() { f.a1(); }\n void thisField() { this.f.self().a1(); }\n void chain(Alpha p) { p.self().a1(); }\n void shadowField(Beta f) { f.b1(); }\n void conflict() { if (true) { Alpha y = null; y.a1(); } else { Beta y = null; y.b1(); } }\n void localVsField() { Alpha g = null; g.a1(); }\n void forEach(java.util.List<Alpha> xs) { for (Alpha z : xs) { z.a1(); } }\n void lambda() { java.util.function.Consumer<Alpha> c = (w) -> w.a1(); Alpha w = null; w.a1(); }\n void untyped() { var v = new Alpha(); v.a1(); }\n void anon(Alpha q) { new Runnable() { public void run() { q.a1(); } }; }\n}\n";
    check(
        &[("Box.java", src)],
        &[
            ["Box.param()", "calls", "Alpha.a1()"],
            ["Box.local()", "calls", "Alpha.a1()"],
            ["Box.field()", "calls", "Alpha.a1()"],
            ["Box.thisField()", "calls", "Alpha.self()"],
            ["Box.thisField()", "calls", "Alpha.a1()"],
            ["Box.chain()", "calls", "Alpha.self()"],
            ["Box.chain()", "calls", "Alpha.a1()"],
            ["Box.shadowField()", "calls", "Beta.b1()"],
        ],
        &[
            ["Box.shadowField()", "calls", "Alpha.a1()"],
            ["Box.conflict()", "calls", "Alpha.a1()"],
            ["Box.conflict()", "calls", "Beta.b1()"],
            ["Box.localVsField()", "calls", "Alpha.a1()"],
            ["Box.forEach()", "calls", "Alpha.a1()"],
            ["Box.lambda()", "calls", "Alpha.a1()"],
            ["Box.untyped()", "calls", "Alpha.a1()"],
            ["Box.anon()", "calls", "Alpha.a1()"],
            ["run()", "calls", "Alpha.a1()"],
        ],
    );
}

/// Upstream `test_java_parameter_shadowing.py` (#5925): a name of the scope hides the field `name`,
/// whatever its type. `forEach`, `caught` and `pattern` are graphify-rs only (D-216).
#[test]
fn test_a_java_parameter_hides_the_field_of_its_name() {
    let name = "class Name {\n  Name(String s) { }\n  String trim() { return null; }\n}\n";
    let hidden = [
        "void go(String name) { name.trim(); }",
        "void go(final String name) { name.trim(); }",
        "void go(java.lang.String name) { name.trim(); }",
        "void go(int name) { name.trim(); }",
        "void go(String[] name) { name.trim(); }",
        "void go(String... name) { name.trim(); }",
        "void go(Name... name) { name.trim(); }",
        "void go(int other, String name) { name.trim(); }",
        "<T> void go(T name) { name.trim(); }",
        "void go() { F f = (Name... name) -> name.trim(); }",
        "void go(L l) { for (String name : l) name.trim(); }",
        "void go() { try { a(); } catch (E name) { name.trim(); } }",
        "void go() { try { a(); } catch (Name | E name) { name.trim(); } }",
        "void go() { try (R name = r()) { name.trim(); } }",
        "void go(Object o) { if (o instanceof String name) name.trim(); }",
        "void go(Object o) { switch (o) { case String name -> name.trim(); default -> {} } }",
    ];
    let edge = [["Order.go()", "calls", "Name.trim()"]];
    for m in hidden {
        let order = format!("class Order {{\n  private Name name;\n  {m}\n}}\n");
        check(&[("Name.java", name), ("Order.java", &order)], &[], &edge);
    }
    let ctor = "class Order {\n  private Name name;\n  Order(String name) { this.name = new Name(name.trim()); }\n}\n";
    check(
        &[("Name.java", name), ("Order.java", ctor)],
        &[],
        &[["Order.Order()", "calls", "Name.trim()"]],
    );
    let seen = [
        "void go() { name.trim(); }",
        "void go(String other) { name.trim(); }",
        "void go(Name name) { name.trim(); }",
        "void go(String name) { this.name.trim(); }",
        "void set(String name) { }\n  void go() { name.trim(); }",
        "void go(L l) { for (Name name : l) name.trim(); }",
        "void go(Object o) { if (o instanceof Name name) name.trim(); }",
        "void go(Object o) { if (o instanceof final Name name) name.trim(); }",
        "void go(Object o) { switch (o) { case Name name -> name.trim(); default -> {} } }",
        "void go() { try { a(); } catch (Name name) { name.trim(); } }",
        "void go() { try { a(); } catch (final Name name) { name.trim(); } }",
        "void go() { try (Name name = x()) { name.trim(); } }",
        "void go() { try (name) { name.trim(); } }",
        "void go() { try (this.name) { name.trim(); } }",
        "void go() { try (R x = r(); name) { name.trim(); } }",
        "void go() { Name q = new Name(\"\"); try (q) { q.trim(); } }",
        "void go(Name p) { try (p) { p.trim(); } }",
    ];
    for m in seen {
        let order = format!("class Order {{\n  private Name name;\n  {m}\n}}\n");
        check(&[("Name.java", name), ("Order.java", &order)], &edge, &[]);
    }
}

/// Checks edges as `file:label`.
fn check_files(srcs: &[(&str, &str)], want: &[[&str; 3]], unwanted: &[[&str; 3]]) {
    let (_, edges) = crate::extract::tests::util::resolve_src(srcs);
    let has = |w: &[&str; 3]| edges.contains(&w.map(str::to_string));
    for w in want {
        assert!(has(w), "missing {w:?}; got {edges:#?}");
    }
    for w in unwanted {
        assert!(!has(w), "unexpected {w:?}");
    }
}

#[test]
fn test_a_scala_bare_call_names_the_own_abstract_method_931() {
    check_files(
        &[
            (
                "A.scala",
                "package a\nabstract class Job {\n  def step(): Int\n  def go(): Int = step()\n}\n",
            ),
            (
                "B.scala",
                "package b\nobject Unrelated {\n  def step(): Int = 1\n}\n",
            ),
        ],
        &[["A.scala:Job.go()", "calls", "A.scala:Job.step()"]],
        &[["A.scala:Job.go()", "calls", "B.scala:Unrelated.step()"]],
    );
    // The abstract method of a trait mixed in.
    check_files(
        &[
            (
                "A.scala",
                "package a\nclass Base\ntrait Step {\n  def step(): Int\n}\nabstract class Job extends Base with Step {\n  def go(): Int = step()\n}\n",
            ),
            (
                "B.scala",
                "package b\nobject Unrelated {\n  def step(): Int = 1\n}\n",
            ),
        ],
        &[["A.scala:Job.go()", "calls", "A.scala:Step.step()"]],
        &[["A.scala:Job.go()", "calls", "B.scala:Unrelated.step()"]],
    );
}

#[test]
fn test_a_java_nested_type_binds_its_nested_base_931() {
    let user = "package p;\npublic class User {\n  static class Base { void up() {} }\n  static class Impl extends Base { void z() { up(); } }\n  interface Named { String nm(); }\n  enum Role implements Named { A; public String nm() { return \"\"; } }\n}\n";
    // A top-level namesake of another package is no rival.
    let other = "package q;\npublic class Base { void up() {} }\n";
    check_files(
        &[("p/User.java", user), ("q/Base.java", other)],
        &[
            ["p/User.java:Impl", "inherits", "p/User.java:Base"],
            ["p/User.java:Impl.z()", "calls", "p/User.java:Base.up()"],
            ["p/User.java:Role", "implements", "p/User.java:Named"],
            [
                "p/User.java:Named.nm()",
                "dispatches_to",
                "p/User.java:.nm()",
            ],
        ],
        &[["p/User.java:Impl", "inherits", "q/Base.java:Base"]],
    );
}

#[test]
fn test_a_bare_call_names_the_own_method_before_an_override_931() {
    check(
        &[(
            "Cmd.java",
            "package p;\npublic class Cmd {\n  String label() { return \"b\"; }\n  void c() { label(); }\n  void one(int a) {}\n}\nclass Go extends Cmd {\n  String label() { return \"g\"; }\n  void one() {}\n  void d() { one(1); }\n}\n",
        )],
        &[
            ["Cmd.c()", "calls", "Cmd.label()"],
            ["Go.d()", "calls", "Cmd.one()"],
        ],
        &[
            ["Cmd.c()", "calls", "Go.label()"],
            ["Go.d()", "calls", "Go.one()"],
        ],
    );
    check(
        &[(
            "A.kt",
            "package app\nopen class Cmd {\n  open fun label(): String = \"b\"\n  fun c() { label() }\n  fun d(s: Go) { s.apply { label() } }\n}\nclass Go : Cmd() {\n  override fun label(): String = \"g\"\n}\n",
        )],
        &[["Cmd.c()", "calls", "Cmd.label()"]],
        &[
            ["Cmd.c()", "calls", "Go.label()"],
            ["Cmd.d()", "calls", "Cmd.label()"],
        ],
    );
}

#[test]
fn test_a_java_typed_receiver_names_the_type_in_scope_931() {
    let user = |pkg: &str| {
        format!(
            "package {pkg};\npublic class User {{ public String describe() {{ return \"\"; }} }}\n"
        )
    };
    let repo = |head: &str| {
        format!(
            "{head}\npublic class Repo {{\n  private User f;\n  void save(User u) {{ u.describe(); }}\n  void other() {{ f.describe(); }}\n}}\n"
        )
    };
    let (a, b) = (user("a"), user("b"));
    let own = repo("package a;\nimport b.*;");
    let wild = repo("package r;\nimport b.*;");
    let tie = repo("package t;\nimport a.*;\nimport b.*;");
    check_files(
        &[
            ("a/User.java", &a),
            ("b/User.java", &b),
            ("a/Repo.java", &own),
            ("r/Repo.java", &wild),
            ("t/Repo.java", &tie),
        ],
        &[
            [
                "a/Repo.java:Repo.save()",
                "calls",
                "a/User.java:User.describe()",
            ],
            [
                "a/Repo.java:Repo.other()",
                "calls",
                "a/User.java:User.describe()",
            ],
            [
                "r/Repo.java:Repo.save()",
                "calls",
                "b/User.java:User.describe()",
            ],
        ],
        &[
            [
                "t/Repo.java:Repo.save()",
                "calls",
                "a/User.java:User.describe()",
            ],
            [
                "t/Repo.java:Repo.save()",
                "calls",
                "b/User.java:User.describe()",
            ],
        ],
    );
}

#[test]
fn test_an_inherited_member_type_hides_the_type_of_the_package_931() {
    let node =
        |p: &str| format!("package {p};\npublic class Node {{ public void visit() {{}} }}\n");
    let (a, b) = (node("a"), node("b"));
    check_files(
        &[
            (
                "a/Host.java",
                "package a;\npublic class Host { public static class Builder { public void make() {} } }\n",
            ),
            (
                "a/Builder.java",
                "package a;\npublic class Builder { public void make() {} }\n",
            ),
            (
                "a/Sub.java",
                "package a;\npublic class Sub extends Host { Builder f = new Builder();\n void go(Builder b) { b.make(); }\n void h() { f.make(); } }\n",
            ),
            (
                "a/Plain.java",
                "package a;\npublic class Plain { void go(Builder b) { b.make(); } }\n",
            ),
            (
                "a/Holder.java",
                "package a;\npublic interface Holder { class Node { public void visit() {} } }\n",
            ),
            ("a/Node.java", &a),
            ("b/Node.java", &b),
            (
                "a/IfaceUser.java",
                "package a;\nclass IfaceUser implements Holder { void z(Node n) { n.visit(); } }\n",
            ),
        ],
        &[
            ["a/Sub.java:Sub.go()", "calls", "a/Host.java:Builder.make()"],
            ["a/Sub.java:Sub.h()", "calls", "a/Host.java:Builder.make()"],
            [
                "a/Plain.java:Plain.go()",
                "calls",
                "a/Builder.java:Builder.make()",
            ],
            [
                "a/IfaceUser.java:IfaceUser.z()",
                "calls",
                "a/Holder.java:Node.visit()",
            ],
        ],
        &[
            [
                "a/Sub.java:Sub.go()",
                "calls",
                "a/Builder.java:Builder.make()",
            ],
            [
                "a/Sub.java:Sub.h()",
                "calls",
                "a/Builder.java:Builder.make()",
            ],
            [
                "a/IfaceUser.java:IfaceUser.z()",
                "calls",
                "a/Node.java:Node.visit()",
            ],
        ],
    );
}

#[test]
fn test_a_local_class_keeps_its_own_bare_calls_931() {
    check(
        &[(
            "Dialog.java",
            "public class Dialog {\n void close() {}\n void stop() {}\n void open() {\n  class Watcher extends Thread { public void run() { close(); } void close() { interrupt(); } }\n  new Watcher().start();\n }\n void ext() { class L2 extends ext.Base { void go() { stop(); } } }\n void plain() { class L3 { void go() { stop(); } } }\n void own() { stop(); }\n}\nclass FileDialog extends Dialog { void close() {} void stop() {} }\n",
        )],
        &[
            ["Dialog.plain()", "calls", "Dialog.stop()"],
            ["Dialog.own()", "calls", "Dialog.stop()"],
        ],
        &[
            ["Dialog.open()", "calls", "Dialog.close()"],
            ["Dialog.ext()", "calls", "Dialog.stop()"],
        ],
    );
}

#[test]
fn test_a_scala_local_hides_the_method_of_its_name_931() {
    check(
        &[(
            "W.scala",
            "class Walker {\n  def loop(n: Int): Int = n\n  def step(): Int = 1\n  def sum(xs: List[Int]): Int = {\n    def loop(i: Int): Int = if (i == 0) 0 else loop(i - 1)\n    loop(xs.size)\n  }\n  def retry(loop: Int => Int): Int = loop(3)\n  def v(): Int = {\n    val step = () => 4\n    step()\n  }\n  def l(xs: List[() => Int]): Unit = xs.map(step => step())\n  def m(xs: Option[() => Int]): Unit = xs match { case Some(step) => step() }\n  def fr(xs: List[() => Int]): Unit = for (step <- xs) step()\n  def an(): Unit = new Thread { override def run() = step() }\n  def ok(xs: List[Int]): Int = { xs.map(step => 1); new Box(loop(2) + step()) }\n}\nclass Fast extends Walker { override def loop(n: Int): Int = 0; override def step(): Int = 2 }\n",
        )],
        &[
            ["Walker.ok()", "calls", "Walker.loop()"],
            ["Walker.ok()", "calls", "Walker.step()"],
        ],
        &[
            ["Walker.sum()", "calls", "Walker.loop()"],
            ["Walker.retry()", "calls", "Walker.loop()"],
            ["Walker.v()", "calls", "Walker.step()"],
            ["Walker.l()", "calls", "Walker.step()"],
            ["Walker.m()", "calls", "Walker.step()"],
            ["Walker.fr()", "calls", "Walker.step()"],
            ["Walker.an()", "calls", "Walker.step()"],
        ],
    );
}

#[test]
fn test_a_static_import_names_no_method_of_another_class_931() {
    let user = |decl: &str, spec: &str| {
        format!(
            "package a;\nimport static {spec};\npublic class {decl} {{ void z() {{ given(1); }} }}\n"
        )
    };
    let nested =
        user("T extends Host.In", "ext.Rest.given") + "class Host { static class In {} }\n";
    let top = user("T2 extends Top", "ext.Rest.given") + "class Top {}\n";
    let own = user("T3", "a.User.given");
    check(
        &[
            (
                "a/User.java",
                "package a;\npublic class User { public static void given(int x) {} }\n",
            ),
            ("a/T.java", &nested),
            ("a/T2.java", &top),
            ("a/T3.java", &own),
        ],
        &[["T3.z()", "calls", "User.given()"]],
        &[
            ["T.z()", "calls", "User.given()"],
            ["T2.z()", "calls", "User.given()"],
        ],
    );
}
