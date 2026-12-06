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
