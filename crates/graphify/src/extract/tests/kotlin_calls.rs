//! Kotlin names that hide a declaration, overloads, anonymous objects and bare superclasses (#864):
//! the cases of upstream graphify 0.9.133 `test_kotlin_callback_shadowing.py`,
//! `test_kotlin_overload_ids.py`, `test_kotlin_object_literal.py`,
//! `test_kotlin_anonymous_member_scope.py`, `test_kotlin_secondary_supertype.py` and
//! `test_kotlin_local_object_receiver.py`, and those of D-564.

use std::collections::BTreeMap;

use crate::extract::{file_from_bytes, kinds, resolve};
use crate::model::Extraction;

fn run(srcs: &[(&str, &str)]) -> Extraction {
    kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(rel, _)| (*rel).to_string()).collect();
    resolve(&results, &files, 1)
}

/// The edges of the relations `rels` as `source@line relation target@line line`, sorted; a stub has
/// no `@line`.
fn edges(ext: &Extraction, rels: &[&str]) -> Vec<String> {
    let name: BTreeMap<&str, String> = (ext.nodes.iter())
        .map(|n| {
            let at = &n.source_location;
            let at = if at.is_empty() {
                String::new()
            } else {
                format!("@{at}")
            };
            (n.id.as_str(), format!("{}{at}", n.label))
        })
        .collect();
    let mut out: Vec<String> = (ext.edges.iter())
        .filter(|e| rels.contains(&e.relation.as_str()))
        .map(|e| {
            let (s, t) = (&name[e.source.as_str()], &name[e.target.as_str()]);
            format!("{s} {} {t} {}", e.relation.as_str(), e.source_location)
        })
        .collect();
    out.sort();
    out
}

/// The calls of the one file `src` as `caller@line target@line`, without the owners.
fn calls(src: &str) -> Vec<String> {
    let short = |s: &str| {
        let (name, at) = s.split_once('@').unwrap_or((s, ""));
        format!("{}@{at}", name.rsplit('.').next().unwrap_or(name))
    };
    let mut out: Vec<String> = edges(&run(&[("A.kt", src)]), &["calls"])
        .iter()
        .map(|e| {
            let p: Vec<_> = e.split(' ').collect();
            format!("{} {}", short(p[0]), short(p[2]))
        })
        .collect();
    out.sort();
    out
}

#[test]
fn test_callback_does_not_steal_the_member_call_site() {
    let ext = run(&[(
        "Dispatch.kt",
        "class Dispatch {
    fun render(n: Int) = n > 0
    fun test(n: Int, render: (Int) -> Boolean): Boolean {
        if (!render(n)) return false
        return this.render(n)
    }
    fun direct(n: Int) = render(n)
    fun callback(n: Int, render: (Int) -> Boolean) = render(n)
}
",
    )]);
    assert_eq!(
        edges(&ext, &["calls"]),
        [
            "Dispatch.direct()@L7 calls Dispatch.render()@L2 L7",
            "Dispatch.test()@L3 calls Dispatch.render()@L2 L5",
        ]
    );
}

#[test]
fn test_callback_capture_and_locals_hide_a_name() {
    let got = calls(
        "class Dispatch {
    fun render(n: Int) = n + 1
    fun value() = 1
    fun apply(render: (Int) -> Int) = run { render(value()) }
    fun local() { val render = { x: Int -> x }; render(1) }
    fun inner() { fun render(n: Int) = n; render(1) }
    fun items(xs: List<(Int) -> Int>) { xs.map { render -> render(1) } }
    fun loop(xs: List<(Int) -> Int>) { for (render in xs) render(1) }
    fun number() { val render = 1; render(1) }
    fun before() { render(1); val render = { x: Int -> x } }
}
fun helper(n: Int) = n
fun go(helper: (Int) -> Int) = helper(1)
",
    );
    assert_eq!(
        got,
        [
            "apply()@L4 value()@L3",
            "before()@L10 render()@L2",
            "number()@L9 render()@L2"
        ]
    );
}

#[test]
fn test_callback_parameter_must_be_applicable() {
    let got = calls(
        "class Dispatch {
    fun render(n: Int) = n + 1
    fun arity(render: () -> Int) = render(1)
    fun literal(render: (String) -> Int) = render(1)
    fun named(render: (Int) -> Int) = render(n = 1)
    fun variable(n: Int, render: (String) -> Int) = render(n)
    fun value(render: Int) = render(1)
}
",
    );
    let want: Vec<String> = [
        (3, "arity"),
        (4, "literal"),
        (5, "named"),
        (7, "value"),
        (6, "variable"),
    ]
    .iter()
    .map(|(l, f)| format!("{f}()@L{l} render()@L2"))
    .collect();
    assert_eq!(got, want);
}

#[test]
fn test_callback_checks_the_type_behind_a_same_file_alias_and_class() {
    let got = calls(
        "class Dispatch {
    fun render(n: Int) = n
    fun literal(render: (Title) -> Int) = render(1)
    fun variable(n: Int, render: (text: Heading) -> Int) = render(n)
    fun compatible(render: (Heading) -> Int) = render(\"ok\")
    fun broad(render: (Amount) -> Int) = render(1)
    fun both(n: Count, render: (Title) -> Int) = render(n)
    fun match(n: Count, render: (Int) -> Int) = render(n)
    fun qualified(render: (other.Title) -> Int) = render(1)
    fun cyclic(render: (First) -> Int) = render(1)
    fun widget(render: (Widget) -> Int) = render(1)
    fun same(w: Widget, render: (Widget) -> Int) = render(w)
    fun alias(render: Handler) = render(1)
}
typealias Heading = Title
typealias Title = String
typealias Amount = Number
typealias Count = Int
typealias First = Second
typealias Second = First
typealias Handler = (Int) -> Int
class Widget
",
    );
    assert_eq!(
        got,
        [
            "both()@L7 render()@L2",
            "literal()@L3 render()@L2",
            "variable()@L4 render()@L2",
            "widget()@L11 render()@L2",
        ]
    );
}

#[test]
fn test_lambda_argument_of_a_callback() {
    let got = calls(
        "typealias Count = Int
class Widget
fun interface Action { fun run() }
class Dispatch {
    fun render(block: () -> Unit) {}
    fun trace() {}
    fun trailing(render: (Int) -> Int) { render { } }
    fun inside(render: (Int) -> Int) { render({ }) }
    fun alias(render: (Count) -> Int) { render { } }
    fun custom(render: (Widget) -> Int) { render({ }) }
    fun wrapped(render: (Int) -> Int) { render((work@{ })) }
    fun ok(render: (() -> Unit) -> Unit) { render { trace() } }
    fun sam(render: (Action) -> Unit) { render { } }
    fun invoked(render: (Int) -> Unit) { render({ 1 }()) }
}
",
    );
    assert_eq!(
        got,
        [
            "alias()@L9 render()@L5",
            "custom()@L10 render()@L5",
            "inside()@L8 render()@L5",
            "ok()@L12 trace()@L6",
            "trailing()@L7 render()@L5",
            "wrapped()@L11 render()@L5",
        ]
    );
}

#[test]
fn test_a_value_hides_the_object_of_its_name() {
    let got = calls(
        "object Fallback { fun icon() = 1 }
class Theme { fun icon() = 1 }
fun direct() = Fallback.icon()
fun lambda(items: List<External>) = items.map { Fallback -> Fallback.icon() }
fun parameter(Fallback: Theme) = Fallback.icon()
fun local() { val Fallback = other(); Fallback.icon() }
fun after() { run { val Fallback = other() }; Fallback.icon() }
class Panel(val Fallback: External2) { fun x() = Fallback.icon() }
class Text { val Fallback = other(); fun x() = Fallback.icon() }
",
    );
    assert_eq!(
        got,
        [
            "after()@L7 icon()@L1",
            "direct()@L3 icon()@L1",
            "parameter()@L5 icon()@L2",
        ]
    );
}

#[test]
fn test_overloads_keep_a_node_each() {
    let ext = run(&[(
        "Writer.kt",
        "class Writer {
    fun update(a: String, b: Int) { update(a, b, true) }
    fun update(a: String, b: Int, c: Boolean) { notifyUser() }
    fun notifyUser() {}
    fun String.greet() { first() }
    fun Int.greet() { second() }
    fun first() {}
    fun second() {}
}
",
    )]);
    assert_eq!(
        edges(&ext, &["calls", "method"]),
        [
            "Writer.greet()@L5 calls Writer.first()@L7 L5",
            "Writer.greet()@L6 calls Writer.second()@L8 L6",
            "Writer.update()@L2 calls Writer.update()@L3 L2",
            "Writer.update()@L3 calls Writer.notifyUser()@L4 L3",
            "Writer@L1 method Writer.first()@L7 L7",
            "Writer@L1 method Writer.greet()@L5 L5",
            "Writer@L1 method Writer.greet()@L6 L6",
            "Writer@L1 method Writer.notifyUser()@L4 L4",
            "Writer@L1 method Writer.second()@L8 L8",
            "Writer@L1 method Writer.update()@L2 L2",
            "Writer@L1 method Writer.update()@L3 L3",
        ]
    );
    let first = ext.nodes.iter().find(|n| n.source_location == "L2");
    assert_eq!(first.unwrap().id, "writer_kt_writer_update");
}

/// The overloads `f` of a class and the line of the one that each call means; 0 is no edge.
#[track_caller]
fn picks(overloads: &str, sites: &[(&str, u32)]) {
    let n = overloads.lines().count();
    let mut src = format!("class C {{\n{overloads}\n");
    for (i, (call, _)) in sites.iter().enumerate() {
        src += &format!("    fun at{i}(xs: IntArray, s: String) {{ {call} }}\n");
    }
    src += "}\n";
    let got = calls(&src);
    let want: Vec<String> = (sites.iter().enumerate())
        .filter(|(_, (_, l))| *l > 0)
        .map(|(i, (_, l))| format!("at{i}()@L{} f()@L{}", i + n + 2, l + 1))
        .collect();
    assert_eq!(got, want, "{src}");
}

#[test]
fn test_arguments_pick_the_overload() {
    picks(
        "    fun f(a: Int) {}
    fun f(a: Int, block: () -> Unit) {}",
        &[("f(1)", 1), ("f(1) { }", 2), ("f(1)(2)", 1)],
    );
    picks(
        "    fun f(level: Int, message: String = \"\", tag: String = \"\") {}
    fun f(message: String) {}",
        &[("f(1, \"x\")", 1), ("f(\"x\")", 2), ("f(message = s)", 2)],
    );
    picks(
        "    fun f() {}
    fun f(vararg xs: Int) {}",
        &[("f(*xs)", 2), ("f(1, 2, 3)", 2), ("f()", 1)],
    );
    picks(
        "    fun f(a: Int, b: Int) {}
    fun f(a: Int, b: Int = 0, c: Int = 0) {}",
        &[("f(1)", 2)],
    );
    picks(
        "    fun f(n: Int) {}
    fun f(s: String) {}
    fun f(b: Boolean, tag: String?) {}
    fun f(n: Long, tag: String?) {}",
        &[
            ("f(\"hi\")", 2),
            ("f(1)", 1),
            ("f(2L, null)", 4),
            ("f(s)", 1),
        ],
    );
    picks(
        "    fun f(b: Byte) {}
    fun f(n: Long) {}",
        &[
            ("f(1000)", 2),
            ("f(3_000_000_000)", 2),
            ("f(-100)", 1),
            ("f(-1000)", 2),
            ("f(-0x7FFF)", 2),
        ],
    );
    picks(
        "    fun f(vararg xs: Int, flag: Int) {}
    fun f(vararg xs: Int, flag: Boolean) {}
    fun f(vararg xs: Int) {}",
        &[("f(*xs, flag = true)", 2), ("f(*xs)", 3)],
    );
    picks(
        "    fun f(width: Int = 0, text: String) {}
    fun f(text: String) {}",
        &[("f(s)", 2)],
    );
    picks(
        "    fun f(key: Int, value: String) {}
    fun f(key: Int, value: Boolean) {}",
        &[("f(key = 1, true)", 2)],
    );
    picks(
        "    fun f(n: Int) {}
    fun f(block: () -> Unit) {}",
        &[("f { }", 2)],
    );
}

#[test]
fn test_a_companion_overload_is_picked_by_scope() {
    let got = calls(
        "class Store {
    fun load(key: String) { save(key) }
    fun save(key: String) { flush() }
    fun flush() {}
    companion object {
        fun save(name: String) { reset() }
        fun reset() {}
        fun boot() { save(\"x\") }
    }
}
fun outside(s: Store) { Store.save(\"x\"); s.save(\"x\") }
",
    );
    assert_eq!(
        got,
        [
            "boot()@L8 save()@L6",
            "load()@L2 save()@L3",
            "outside()@L11 save()@L3",
            "outside()@L11 save()@L6",
            "save()@L3 flush()@L4",
            "save()@L6 reset()@L7",
        ]
    );
}

#[test]
fn test_an_overload_calls_itself_only_when_no_other_fits() {
    let got = calls(
        "class C {
    fun f(a: Int) { f(a) }
    fun f(a: String) { f(a) }
    fun g(a: Int) { g(a) }
    fun g(a: Int, b: Int) {}
}
",
    );
    assert_eq!(got, ["f()@L3 f()@L2", "g()@L4 g()@L4"]);
}

#[test]
fn test_overloads_across_files_and_from_java() {
    let ext = run(&[
        (
            "a/Store.kt",
            "package a\nclass Store {\n    fun put(a: Int) {}\n    fun put(a: Int, b: Int) {}\n}\n",
        ),
        ("a/Use.kt", "package a\nfun use(s: Store) { s.put(1, 2) }\n"),
        (
            "a/Main.java",
            "package a;\nclass Main {\n  void go(Store s) { s.put(1, 2); }\n}\n",
        ),
    ]);
    assert_eq!(
        edges(&ext, &["calls"]),
        [
            "Main.go()@L3 calls Store.put()@L4 L3",
            "use()@L2 calls Store.put()@L4 L2",
        ]
    );
}

#[test]
fn test_anonymous_object_has_nodes_and_its_own_calls() {
    let ext = run(&[(
        "S.kt",
        "interface Action { fun show() }
class Screen {
    fun ready() {}
    fun other() {}
    fun cb(helper: () -> Int, a: Dep): Any {
        return object : Action {
            override fun show() { ready(); other(); helper(); a.go() }
            private fun ready() {}
        }
    }
    fun open() = Dialog().show()
}
class Dialog { fun show() = true }
class Dep { fun go() {} }
",
    )]);
    assert_eq!(
        edges(&ext, &["calls", "contains", "implements", "method"])
            .into_iter()
            .filter(|e| !e.starts_with("S.kt"))
            .collect::<Vec<_>>(),
        [
            "Action.show()@L7 calls Action.ready()@L8 L7",
            "Action.show()@L7 calls Dep.go()@L14 L7",
            "Action.show()@L7 calls Screen.other()@L4 L7",
            "Action@L1 method Action.show()@L1 L1",
            "Action@L6 implements Action@L1 L6",
            "Action@L6 method Action.ready()@L8 L8",
            "Action@L6 method Action.show()@L7 L7",
            "Dep@L14 method Dep.go()@L14 L14",
            "Dialog@L13 method Dialog.show()@L13 L13",
            "Screen.cb()@L5 contains Action@L6 L6",
            "Screen.open()@L11 calls Dialog@L13 L11",
            "Screen@L2 method Screen.cb()@L5 L5",
            "Screen@L2 method Screen.open()@L11 L11",
            "Screen@L2 method Screen.other()@L4 L4",
            "Screen@L2 method Screen.ready()@L3 L3",
        ]
    );
}

#[test]
fn test_anonymous_objects_nest_and_do_not_collide() {
    let ext = run(&[(
        "S.kt",
        "class Screen {
    fun other() {}
    fun plain() {}
    fun cb() {
        val a = object : Thread() {
            val q = other()
            override fun run() { other(); val r = object { fun deep() { other(); run() } } }
        }
        val b = object : B { fun one() {} }; val c = object : B { fun two() {} }
        fun local() { object : B { fun plain() {}; fun go() { plain(); other() } } }
    }
    val p = object : B { fun plain() {}; fun go() { plain(); other() } }
    companion object {
        fun make(): Screen = object : Screen() { fun go() { plain(); reset(); other(1) } }
        fun reset() {}
    }
}
",
    )]);
    assert_eq!(
        edges(&ext, &["calls", "contains", "inherits"])
            .into_iter()
            .filter(|e| !e.starts_with("S.kt"))
            .collect::<Vec<_>>(),
        [
            ".make()@L14 contains Screen@L14 L14",
            "Screen.cb()@L4 calls Screen.other()@L2 L10",
            "Screen.cb()@L4 contains B@L9 L9",
            "Screen.cb()@L4 contains B@L9 L9",
            "Screen.cb()@L4 contains Thread@L5 L5",
            "Screen.go()@L14 calls .reset()@L15 L14",
            "Screen.go()@L14 calls Screen.plain()@L3 L14",
            "Screen@L1 calls Screen.other()@L2 L12",
            "Screen@L14 inherits Screen@L1 L14",
            "Thread.run()@L7 calls Screen.other()@L2 L7",
            "Thread.run()@L7 contains object@L7@L7 L7",
            "Thread@L5 calls Screen.other()@L2 L6",
            "Thread@L5 inherits Thread L5",
            "object@L7.deep()@L7 calls Screen.other()@L2 L7",
            "object@L7.deep()@L7 calls Thread.run()@L7 L7",
        ]
    );
}

#[test]
fn test_secondary_constructor_keeps_class_and_interface_edges_distinct() {
    let ext = run(&[
        (
            "Types.kt",
            "package demo\nopen class Base\ninterface Contract\ninterface Marker\n",
        ),
        (
            "Clients.kt",
            "package demo
class Primary : Base(), Contract
class Secondary : Base, Contract, Marker {
    constructor() : super()
}
class OnlyContract : Contract
class External : Missing {
    constructor() : super()
}
",
        ),
    ]);
    assert_eq!(
        edges(&ext, &["implements", "inherits"]),
        [
            "External@L7 implements Missing L7",
            "OnlyContract@L6 implements Contract@L3 L6",
            "Primary@L2 implements Contract@L3 L2",
            "Primary@L2 inherits Base@L2 L2",
            "Secondary@L3 implements Contract@L3 L3",
            "Secondary@L3 implements Marker@L4 L3",
            "Secondary@L3 inherits Base@L2 L3",
        ]
    );
}

#[test]
fn test_imported_and_aliased_superclasses_beat_unrelated_names() {
    let ext = run(&[
        (
            "Unrelated.kt",
            "package unrelated\ninterface Base\nopen class Contract\n",
        ),
        (
            "Bases.kt",
            "package api\n\n\nopen class Base\nopen class Other\n",
        ),
        (
            "Clients.kt",
            "package app
import api.Base
import api.Other as Parent
interface Contract
class First : Base, Contract {
    constructor() : super()
}
class Second : Parent {
    constructor() : super()
}
",
        ),
    ]);
    assert_eq!(
        edges(&ext, &["implements", "inherits"]),
        [
            "First@L5 implements Contract@L4 L5",
            "First@L5 inherits Base@L4 L5",
            "Second@L8 inherits Other@L5 L8",
        ]
    );
}

/// The `dispatches_to` edges of the one file `src` as `line line`.
fn dispatches(src: &str) -> Vec<String> {
    let at = |s: &str| s.rsplit('@').next().unwrap_or_default().to_string();
    (edges(&run(&[("A.kt", src)]), &["dispatches_to"]).iter())
        .map(|e| {
            let p: Vec<_> = e.split(' ').collect();
            format!("{} {}", at(p[0]), at(p[2]))
        })
        .collect()
}

#[test]
fn test_dispatch_goes_to_the_override_of_the_signature() {
    let repo = "interface Repo {
    fun find(id: Int): Int
    fun find(name: String): Int { return 0 }
}
";
    // A helper declared before the override.
    let helper = "interface Source { fun load(p: String) }
class FileSource : Source {
    private fun load(p: String, retries: Int) {}
    override fun load(p: String) {}
}
";
    assert_eq!(dispatches(helper), ["L1 L4"]);
    // Only the second overload has an override.
    let one = "class Impl : Repo { override fun find(name: String): Int { return 1 } }\n";
    assert_eq!(dispatches(&format!("{repo}{one}")), ["L3 L5"]);
    // Both, in the other order.
    let both = "class Impl : Repo {
    override fun find(name: String): Int { return 1 }
    override fun find(id: Int): Int { return 1 }
}
";
    assert_eq!(dispatches(&format!("{repo}{both}")), ["L2 L7", "L3 L6"]);
    // The base class has the override of `find(Int)`; a `Long` one is of another interface.
    let other = "class Impl : Base(), Repo {
    override fun find(id: Long): Int { return 1 }
    fun find(id: Int, deep: Boolean): Int { return 1 }
    companion object { fun find(id: Int): Int { return 1 } }
}
";
    assert_eq!(dispatches(&format!("{repo}{other}")), [""; 0]);
}

#[test]
fn test_dispatch_through_type_parameters() {
    let store = "interface Store<K, V> {
    fun put(key: K, value: V)
    fun put(all: Map<K, V>)
    fun <T> put(kind: Class<T>)
}
class Users : Store<Id, User> {
    fun put(user: User) {}
    override fun put(all: Map<Id, User>) {}
    override fun <T> put(kind: Class<T>) {}
    override fun put(key: Id, value: User) {}
}
";
    assert_eq!(dispatches(store), ["L2 L10", "L3 L8", "L4 L9"]);
    // Either can be `T`.
    let tie = "interface Sink<T> { fun put(x: T) }
class Both : Sink<Int>, Other {
    override fun put(x: String) {}
    override fun put(x: Int) {}
}
";
    assert_eq!(dispatches(tie), [""; 0]);
}

#[test]
fn test_an_overload_delegates_beside_another_type_with_the_name() {
    let got = calls(
        "interface Repo { fun load(id: Int): Int }
class Impl(val r: Repo) : Repo {
    fun load(id: Int, force: Boolean): Int { return 1 }
    override fun load(id: Int): Int { return load(id, false) }
    fun other(id: Int) { r.run { load(id) } }
    fun none() { load() }
}
",
    );
    assert_eq!(got, ["load()@L4 load()@L3"]);
}
