//! graphify-go `internal/extract/java_chain_test.go`.

use std::collections::BTreeMap;

use crate::extract::tests::util;
use crate::extract::{file_from_bytes, resolve};
use crate::model::{Confidence, Relation};

type Srcs = BTreeMap<String, String>;
type Edge3 = (&'static str, &'static str, &'static str);

fn srcs_of(pairs: &[(&str, &str)]) -> Srcs {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Go `wantEdges` through the shared helper (`crate::extract::tests::util`), with the kinds
/// registered first and the sources and edges in this file's shapes.
fn want_edges(srcs: &Srcs, want: &[Edge3], unwanted: &[Edge3]) {
    crate::extract::kinds::register_kinds();
    let srcs: Vec<(&str, &str)> = srcs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let arr = |es: &[Edge3]| es.iter().map(|e| [e.0, e.1, e.2]).collect::<Vec<_>>();
    util::want_edges(&srcs, &arr(want), &arr(unwanted));
}

// javaBuilder names its steps like methods of an unrelated class, so only
// the declared return types can pick the right ones.
fn java_builder(client: &str) -> Srcs {
    srcs_of(&[
        ("Product.java", "class Product { void ship() {} }\n"),
        (
            "Builder.java",
            "class Builder {\n    Builder size(int n) { return this; }\n    Product build() { return new Product(); }\n}\n",
        ),
        (
            "Factory.java",
            "class Factory { static Builder builder() { return new Builder(); } }\n",
        ),
        (
            "Decoy.java",
            "class Decoy { Decoy size(int n) { return this; } void build() {} void ship() {} }\n",
        ),
        ("Client.java", client),
    ])
}

#[test]
fn test_java_chain_typed_from_return_types() {
    want_edges(
        &java_builder(
            "class Client { void run() { Factory.builder().size(3).build().ship(); } }\n",
        ),
        &[
            ("Client.run()", "calls", "Builder.size()"),
            ("Client.run()", "calls", "Builder.build()"),
            ("Client.run()", "calls", "Product.ship()"),
        ],
        &[
            ("Client.run()", "calls", "Decoy.size()"),
            ("Client.run()", "calls", "Decoy.build()"),
            ("Client.run()", "calls", "Decoy.ship()"),
        ],
    );
}

#[test]
fn test_java_chain_new_cast_bare_this_super_receivers() {
    want_edges(
        &java_builder(
            "class Client {\n\
             \x20   Builder mine() { return new Builder(); }\n\
             \x20   void viaNew() { new Builder().size(1); }\n\
             \x20   void viaCast(Object o) { ((Builder) o).build(); }\n\
             \x20   void viaBare() { mine().build(); }\n\
             \x20   void viaField() { this.factory().size(2); }\n\
             \x20   Builder factory() { return Factory.builder(); }\n\
             }\n\
             class Kid extends Builder { void viaSuper() { super.size(1).build(); } }\n",
        ),
        &[
            ("Client.viaNew()", "calls", "Builder.size()"),
            ("Client.viaCast()", "calls", "Builder.build()"),
            ("Client.viaBare()", "calls", "Builder.build()"),
            ("Client.viaField()", "calls", "Builder.size()"),
            ("Kid.viaSuper()", "calls", "Builder.build()"),
        ],
        &[
            ("Client.viaNew()", "calls", "Decoy.size()"),
            ("Client.viaBare()", "calls", "Decoy.build()"),
        ],
    );
}

// Upstream nests each Builder; nested types have no node here.
#[test]
fn test_java_chain_return_type_named_in_several_files() {
    crate::extract::kinds::register_kinds();
    let srcs = srcs_of(&[
        (
            "Alpha.java",
            "class Alpha { static Builder builder() { return new Builder(); } }\n\
             class Builder { Alpha get() { return null; } }\n",
        ),
        (
            "Beta.java",
            "class Beta {}\nclass Builder { Beta get() { return null; } }\n",
        ),
        (
            "Client.java",
            "class Client { void run() { Alpha.builder().get(); } }\n",
        ),
    ]);
    let mut results = Vec::new();
    let mut files = Vec::new();
    for (rel, src) in &srcs {
        results.push(file_from_bytes(rel, src.as_bytes()));
        files.push(rel.clone());
    }
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    let ext = resolve(&results, &files, workers);
    let file: BTreeMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.source_file.as_str()))
        .collect();
    let mut got: Vec<&str> = Vec::new();
    for e in &ext.edges {
        if e.relation == Relation::CALLS
            && file.get(e.source.as_str()) == Some(&"Client.java")
            && file.get(e.target.as_str()) != Some(&"Client.java")
        {
            got.push(e.target.as_str());
        }
    }
    let (alpha_get, beta_get) = ("alpha_java_builder_get", "beta_java_builder_get");
    assert!(
        got.contains(&alpha_get) && !got.contains(&beta_get),
        "Client.run calls {got:?}; want {alpha_get} and not {beta_get}"
    );
}

// A type parameter, a library type or an untyped local carries no type.
#[test]
fn test_java_chain_untyped_link_stays_unlinked() {
    let mut srcs = java_builder(
        "class Client<T> {\n\
         \x20   T self() { return null; }\n\
         \x20   String text() { return \"\"; }\n\
         \x20   void viaTypeParam() { self().build(); }\n\
         \x20   void viaLibrary() { text().length(); }\n\
         \x20   void viaVar() { var b = Factory.builder(); b.size(1).build(); }\n\
         }\n",
    );
    srcs.insert(
        "String.java".into(),
        "class String { int length() { return 0; } }\n".into(),
    );
    srcs.insert("T.java".into(), "class T { void build() {} }\n".into());
    want_edges(
        &srcs,
        &[],
        &[
            ("Client.viaLibrary()", "calls", "String.length()"),
            ("Client.viaTypeParam()", "calls", "T.build()"),
            ("Client.viaTypeParam()", "calls", "Builder.build()"),
            ("Client.viaTypeParam()", "calls", "Decoy.build()"),
            ("Client.viaVar()", "calls", "Builder.build()"),
            ("Client.viaVar()", "calls", "Decoy.build()"),
        ],
    );
}

// #366: the root is typed from the field.
#[test]
fn test_java_chain_lowercase_root_typed_by_field() {
    want_edges(
        &srcs_of(&[(
            "Services.java",
            "class Gateway { void charge() {} Gateway create() { return this; } }\n\
             class Checkout { Gateway factory; void chained() { factory.create().charge(); } }\n",
        )]),
        &[("Checkout.chained()", "calls", "Gateway.charge()")],
        &[],
    );
}

#[test]
fn test_java_chain_overloads_must_agree() {
    want_edges(
        &java_builder(
            "class Client {\n\
             \x20   Builder same() { return null; }\n\
             \x20   Builder same(int n) { return null; }\n\
             \x20   Product mixed(int n) { return null; }\n\
             \x20   Builder mixed() { return null; }\n\
             \x20   void agree() { same().build(); }\n\
             \x20   void disagree() { mixed().build(); }\n\
             }\n",
        ),
        &[("Client.agree()", "calls", "Builder.build()")],
        &[("Client.disagree()", "calls", "Builder.build()")],
    );
}

// One base of another language stops the bases walk.
#[test]
fn test_java_chain_non_jvm_base_binds_nothing() {
    want_edges(
        &srcs_of(&[
            ("base.py", "class Base:\n    def run(self):\n        pass\n"),
            (
                "Sub.java",
                "interface JRun { void run(); }\n\
                 interface Sub extends Base, JRun {}\n\
                 interface JSub extends JRun {}\n",
            ),
            (
                "Client.java",
                "class Client { void viaPy(Object o) { ((Sub) o).run(); } void viaJava(Object o) { ((JSub) o).run(); } }\n",
            ),
        ]),
        &[("Client.viaJava()", "calls", "JRun.run()")],
        &[
            ("Client.viaPy()", "calls", "JRun.run()"),
            ("Client.viaPy()", "calls", "Base.run()"),
        ],
    );
}

// A builtin base gets no upstream edge, so the walk goes on.
#[test]
fn test_java_chain_builtin_base_is_transparent() {
    want_edges(
        &srcs_of(&[
            ("J.java", "interface J { void jm(); }\n"),
            ("I.java", "interface I extends J, Comparable<I> {}\n"),
            (
                "Use.java",
                "class Use { static I i() { return null; } void u() { i().jm(); } }\n",
            ),
        ]),
        &[("Use.u()", "calls", "J.jm()")],
        &[],
    );
}

// Upstream's caller there is the inner method.
#[test]
fn test_java_chain_in_anonymous_class_unlinked() {
    want_edges(
        &srcs_of(&[
            (
                "Types.java",
                "class Tool { void go() {} }\nclass Item { void stop() {} }\nclass Other { void stop() {} }\n",
            ),
            (
                "Outer.java",
                "class Outer {\n\
                 \x20   Tool helper() { return null; }\n\
                 \x20   Item item() { return null; }\n\
                 \x20   void start() { Runnable r = new Runnable() {\n\
                 \x20       Other item() { return null; }\n\
                 \x20       public void run() { helper().go(); this.item().stop(); }\n\
                 \x20   }; }\n\
                 }\n",
            ),
        ]),
        &[],
        &[
            ("Outer.start()", "calls", "Tool.go()"),
            ("Outer.start()", "calls", "Item.stop()"),
            ("Outer.start()", "calls", "Other.stop()"),
        ],
    );
}

// #368 (D-242): an anonymous class is a node of the method, with its members; a call in its body
// is that member's, not the method's. No inherits or implements edge, as upstream.
#[test]
fn test_java_anonymous_class_nodes() {
    want_edges(
        &srcs_of(&[(
            "A.java",
            "class A {\n\
             \x20   void use() {\n\
             \x20       new Runnable() {\n\
             \x20           public void run() {\n\
             \x20               help();\n\
             \x20               new Comparator<String>() { public int compare() { run(); return 0; } };\n\
             \x20               class Local {}\n\
             \x20           }\n\
             \x20       };\n\
             \x20   }\n\
             \x20   void help() {}\n\
             }\n",
        )]),
        &[
            ("A.use()", "contains", "Runnable"),
            ("Runnable", "method", "Runnable.run()"),
            ("Runnable.run()", "calls", "A.help()"),
            ("Runnable.run()", "contains", "Comparator<String>"),
            (
                "Comparator<String>",
                "method",
                "Comparator<String>.compare()",
            ),
            ("Comparator<String>.compare()", "calls", "Runnable.run()"),
        ],
        &[
            ("A.use()", "calls", "A.help()"),
            ("A.use()", "calls", "Runnable.run()"),
            ("Runnable", "implements", "Runnable"),
            ("Runnable", "inherits", "Runnable"),
        ],
    );
}

// Upstream makes no node inside a lambda or a field initialiser; the lambda's calls stay the
// method's.
#[test]
fn test_java_anonymous_class_without_node() {
    let src = "class A {\n\
               \x20   Object f = new Thread() { void g() {} };\n\
               \x20   void use() { exec(() -> new Thread() { public void run() { help(); } }); }\n\
               \x20   void help() {}\n\
               \x20   void exec(Object o) {}\n\
               }\n";
    want_edges(
        &srcs_of(&[("A.java", src)]),
        &[("A.use()", "calls", "A.help()")],
        &[
            ("A.use()", "contains", "Thread"),
            ("Thread", "method", "Thread.run()"),
            ("Thread", "method", "Thread.g()"),
        ],
    );
}

// Only the members of an anonymous class take its calls: one in a field initialiser or an
// initialiser block (a `{{ }}` map) of its own stays the method's.
#[test]
fn test_java_anonymous_class_initialiser_calls() {
    let src = "class A {\n\
               \x20   void use() {\n\
               \x20       new HashMap<String, String>() {{ put(\"a\", compute()); }};\n\
               \x20       new Base() {\n\
               \x20           int x = field();\n\
               \x20           { block(); }\n\
               \x20           void go() { other(); }\n\
               \x20           class M { int y = memberField(); void mm() { inMember(); } }\n\
               \x20       };\n\
               \x20   }\n\
               \x20   int compute() { return 0; }\n\
               \x20   int field() { return 0; }\n\
               \x20   void block() {}\n\
               \x20   void other() {}\n\
               \x20   int memberField() { return 0; }\n\
               \x20   void inMember() {}\n\
               }\n";
    want_edges(
        &srcs_of(&[("A.java", src)]),
        &[
            ("A.use()", "calls", "A.compute()"),
            ("A.use()", "calls", "A.field()"),
            ("A.use()", "calls", "A.block()"),
            // A member type has the calls of its own initializers (D-566).
            ("M", "calls", "A.memberField()"),
            ("Base.go()", "calls", "A.other()"),
            ("M.mm()", "calls", "A.inMember()"),
        ],
        &[
            ("A.use()", "calls", "A.other()"),
            ("A.use()", "calls", "A.inMember()"),
        ],
    );
}

// A reference to a member type of the anonymous class is none to a namesake elsewhere.
#[test]
fn test_java_anonymous_class_member_type_reference() {
    want_edges(
        &srcs_of(&[
            (
                "A.java",
                "class A { void use() { new Item() { class Helper {} void r(Helper h) {} }; } }\n",
            ),
            ("Helper.java", "class Helper {}\n"),
        ]),
        &[("Item", "method", "Item.r()")],
        &[("Item.r()", "references", "Helper")],
    );
}

// A base that is a member type has no def: its name is not looked up outside.
#[test]
fn test_java_anonymous_class_member_base() {
    let (_, edges) = util::resolve_src(&[
        (
            "B.java",
            "class B { static class Inner { void go() {} } void use() { new Inner() { void x() { go(); } }; } }\n",
        ),
        ("Inner.java", "class Inner { void go() {} }\n"),
    ]);
    assert!(
        edges.contains(&[
            "B.java:Inner.x()".into(),
            "calls".into(),
            "B.java:Inner.go()".into()
        ]),
        "{edges:?}"
    );
}

// An anonymous Java class, and a member type of one, is no rival of a C or C++ type.
#[test]
fn test_java_anonymous_class_no_c_type() {
    let (_, edges) = util::resolve_src(&[
        ("Runnable.h", "class Runnable { public: void run(); };\n"),
        ("Task.h", "class Task {};\n"),
        (
            "r.cpp",
            "class Sub : public Runnable {};\n\
             void start(Runnable *r, Task *t) {}\n",
        ),
        (
            "J.java",
            "class J { void a() { new Runnable() { class Task {} }; } }\n",
        ),
    ]);
    let has = |s: &str, r: &str, t: &str| edges.contains(&[s.into(), r.into(), t.into()]);
    assert!(
        has("r.cpp:Sub", "inherits", "Runnable.h:Runnable"),
        "{edges:?}"
    );
    assert!(
        has("r.cpp:start()", "references", "Runnable.h:Runnable"),
        "{edges:?}"
    );
    assert!(
        has("r.cpp:start()", "references", "Task.h:Task"),
        "{edges:?}"
    );
}

// A bare call looks at the anonymous class, then its base, then the enclosing class; nothing
// outside the body reaches its members by name, and its base stays a unique type.
#[test]
fn test_java_anonymous_class_bare_calls() {
    want_edges(
        &srcs_of(&[
            (
                "Base.java",
                "class Base { void go() {} void shared() {} void twice() {} }\n",
            ),
            (
                "A.java",
                "class A {\n\
                 \x20   void use() {\n\
                 \x20       new Base() {\n\
                 \x20           void own() { helper(); shared(); outer(); this.twice(); }\n\
                 \x20           void sup() { super.go(); this.outer(); }\n\
                 \x20           void helper() {}\n\
                 \x20           void only() {}\n\
                 \x20       };\n\
                 \x20   }\n\
                 \x20   void helper() {}\n\
                 \x20   void shared() {}\n\
                 \x20   void outer() {}\n\
                 \x20   void other(Base b) { helper(); only(); b.go(); new Base().shared(); }\n\
                 }\n",
            ),
        ]),
        &[
            ("Base.own()", "calls", "Base.helper()"),
            ("Base.own()", "calls", "Base.shared()"),
            ("Base.own()", "calls", "A.outer()"),
            ("Base.own()", "calls", "Base.twice()"),
            ("Base.sup()", "calls", "Base.go()"),
            ("A.other()", "calls", "A.helper()"),
            ("A.other()", "calls", "Base.go()"),
            ("A.other()", "calls", "Base.shared()"),
        ],
        &[
            ("Base.own()", "calls", "A.helper()"),
            ("Base.own()", "calls", "A.shared()"),
            ("Base.sup()", "calls", "A.outer()"),
            ("A.other()", "calls", "Base.only()"),
        ],
    );
}

// The argument count is honoured at each level: a class whose methods of the name do not fit is
// passed over for its base, then the class around it; when nothing fits there is no edge.
#[test]
fn test_java_anonymous_class_bare_call_argument_count() {
    want_edges(
        &srcs_of(&[
            (
                "SV.java",
                "abstract class SV<E> {\n\
                 \x20   abstract int minSize();\n\
                 \x20   static int minSize(Object o) { return 0; }\n\
                 }\n",
            ),
            (
                "TBase.java",
                "class TBase { void check(int a, int b) {} }\n",
            ),
            (
                "V.java",
                "class V extends TBase {\n\
                 \x20   void union(Object a) {\n\
                 \x20       new SV<String>() {\n\
                 \x20           int minSize() { return minSize(a /* first */); }\n\
                 \x20           void can(int x) { can(); check(1, 2); }\n\
                 \x20       };\n\
                 \x20   }\n\
                 \x20   void check(int a) {}\n\
                 }\n",
            ),
        ]),
        &[
            ("SV<String>.minSize()", "calls", "SV.minSize()"),
            ("SV<String>.can()", "calls", "TBase.check()"),
        ],
        &[
            ("SV<String>.minSize()", "calls", "SV<String>.minSize()"),
            ("SV<String>.can()", "calls", "SV<String>.can()"),
            ("SV<String>.can()", "calls", "V.check()"),
        ],
    );
}

// guava `Sets.SetView`: a base that is a member type in scope is that one, not a namesake, and
// takes the call its anonymous class's method of the name cannot.
#[test]
fn test_java_anonymous_class_member_base_overload() {
    let (_, edges) = util::resolve_src(&[
        (
            "Sets.java",
            "class Sets {\n\
                 \x20   abstract static class View<E> {\n\
                 \x20       static int size(Object o) { return 0; }\n\
                 \x20       abstract int size();\n\
                 \x20   }\n\
                 \x20   static void union(Object a) { new View<String>() { int size() { return size(a); } }; }\n\
                 }\n",
        ),
        (
            "View.java",
            "class View { static int size(Object o) { return 1; } }\n",
        ),
    ]);
    let targets: Vec<&String> = edges
        .iter()
        .filter(|e| e[0] == "Sets.java:View<String>.size()" && e[1] == "calls")
        .map(|e| &e[2])
        .collect();
    assert_eq!(targets, ["Sets.java:View.size()"], "{edges:?}");
}

// Nor does it take an overload anywhere in the corpus to read the counts.
#[test]
fn test_java_anonymous_class_bare_call_no_overload() {
    want_edges(
        &srcs_of(&[(
            "A.java",
            "class A { void use() { new Object() { void can(int x) {} void go() { can(); } }; } }\n",
        )]),
        &[],
        &[("Object.go()", "calls", "Object.can()")],
    );
}

// A base written with a package, or imported from one, that is not the corpus class's is outside
// the corpus: the call goes to the class around.
#[test]
fn test_java_anonymous_class_foreign_base() {
    crate::extract::kinds::register_kinds();
    let callback = "package a; public class Callback { public void fail() {} }\n";
    for (import, new, base) in [
        ("", "okhttp3.Callback", false),
        ("import okhttp3.Callback;", "Callback", false),
        ("import x.Outer;", "Outer.Callback", false),
        ("", "a.Callback", true),
        ("import a.Callback;", "Callback", true),
    ] {
        let user = format!(
            "package b; {import}\n\
             public class Use {{ void enq() {{ new {new}() {{ void on() {{ fail(); }} }}; }} void fail() {{}} }}\n"
        );
        let (own, other) = (("Callback.fail()", "Use.fail()"), format!("{new}.on()"));
        let (yes, no) = if base { own } else { (own.1, own.0) };
        util::want_edges(
            &[("a/Callback.java", callback), ("b/Use.java", &user)],
            &[[&other, "calls", yes]],
            &[[&other, "calls", no]],
        );
    }
}

// An anonymous class hides no type: a typed receiver of its base still binds in another file.
#[test]
fn test_java_anonymous_class_leaves_base_bound() {
    want_edges(
        &srcs_of(&[
            ("Base.java", "class Base { void go() {} }\n"),
            ("A.java", "class A { void use(Base b) { b.go(); } }\n"),
            ("T.java", "class T { Object x = new Base() { int n; }; }\n"),
            (
                "U.java",
                "class U { void m() { new Base() { int n; }; } }\n",
            ),
        ]),
        &[("A.use()", "calls", "Base.go()")],
        &[],
    );
}

// An unchanged file comes back from the cache as JSON.
#[test]
fn test_java_chain_through_cached_result() {
    crate::extract::kinds::register_kinds();
    let srcs = java_builder("class Client { void run() { Factory.builder().size(3).build(); } }\n");
    let mut results = Vec::new();
    let mut files = Vec::new();
    for (rel, src) in &srcs {
        let mut r = file_from_bytes(rel, src.as_bytes());
        if rel != "Client.java" {
            let mut b = Vec::new();
            r.append_json(&mut b).unwrap();
            r = match gostd::json::unmarshal::<crate::extract::Result>(&b) {
                Ok(r) if r.calls_ok() => r,
                Ok(_) => panic!("decode {rel}: calls not ok"),
                Err(e) => panic!("decode {rel}: {e}"),
            };
        }
        results.push(r);
        files.push(rel.clone());
    }
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    let ext = resolve(&results, &files, workers);
    for e in &ext.edges {
        if e.source == "client_java_client_run" && e.target == "builder_java_builder_build" {
            assert!(
                e.confidence == Confidence::INFERRED && e.confidence_score == 0.85,
                "edge {e:?}; want INFERRED 0.85"
            );
            return;
        }
    }
    panic!("missing Client.run --calls--> Builder.build after a cache round trip");
}

// Upstream's nested Item makes the name ambiguous. D-162: a nested type now has a node, so the
// file that holds it binds its own `Item` (the label `Item.run()` is the nested one's). #931: a
// file of the package that does not hold it means the top-level `Item`, the only one in scope.
#[test]
fn test_java_chain_nested_namesake_linked() {
    want_edges(
        &srcs_of(&[
            ("Item.java", "class Item { void run() {} }\n"),
            (
                "Shadow.java",
                "class Outer { static class Item { void run() {} } }\n",
            ),
            ("Use.java", "class Use { void u() { new Item().run(); } }\n"),
            (
                "Own.java",
                "class Own { static class Item { void run() {} } void u() { new Item().run(); } }\n",
            ),
        ]),
        &[
            ("Own.u()", "calls", "Item.run()"),
            ("Use.u()", "calls", "Item.run()"),
        ],
        &[],
    );
}

// #368: an anonymous `new Item() {...}` is no rival of the class Item.
#[test]
fn test_java_chain_anonymous_namesake_linked() {
    want_edges(
        &srcs_of(&[
            ("Item.java", "class Item { void run() {} }\n"),
            (
                "Anon.java",
                "class Anon { void a() { new Item() { void run() {} }; } }\n",
            ),
            ("Use.java", "class Use { void u() { new Item().run(); } }\n"),
        ]),
        &[("Use.u()", "calls", "Item.run()")],
        &[],
    );
}

// Upstream binds the nested Builder; D-162 gives it a node, so the chains bind to it (the labels
// `Builder.size()` and `Builder.build()` are the nested one's, the top-level Builder is far).
#[test]
fn test_java_chain_nested_return_type_linked() {
    want_edges(
        &srcs_of(&[
            (
                "Builder.java",
                "class Builder { Builder size(int n) { return this; } void build() {} }\n",
            ),
            (
                "Foo.java",
                "class Foo {\n\
                 \x20   static Builder builder() { return null; }\n\
                 \x20   static class Builder { Builder size(int n) { return this; } Foo build() { return null; } }\n\
                 \x20   void make() { builder().size(3).build(); }\n\
                 }\n",
            ),
            (
                "Use.java",
                "class Use { void u() { Foo.builder().size(3).build(); } }\n",
            ),
        ]),
        &[
            ("Foo.make()", "calls", "Builder.size()"),
            ("Foo.make()", "calls", "Builder.build()"),
            ("Use.u()", "calls", "Builder.size()"),
            ("Use.u()", "calls", "Builder.build()"),
        ],
        &[],
    );
}
