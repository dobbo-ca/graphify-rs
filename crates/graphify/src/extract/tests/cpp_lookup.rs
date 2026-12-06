//! graphify-rs-a9n C++ lookup gaps: data member nodes (a9n.16). Oracle: graphifyy 0.9.127,
//! `extractors/engine.py:11651-11731` (field_declaration -> node, class `defines` field).

use std::collections::BTreeSet;

use crate::extract::{file_from_bytes, resolve};

/// `(source label, relation, target label)` of every edge, and the node labels.
fn graph(files: &[(&str, &str)]) -> (BTreeSet<String>, BTreeSet<(String, String, String)>) {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(r, _)| r.to_string()).collect();
    let ext = resolve(&results, &names, 1);
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.clone())
    };
    let nodes = ext.nodes.iter().map(|n| n.label.clone()).collect();
    let edges = ext
        .edges
        .iter()
        .map(|e| (label(&e.source), e.relation.to_string(), label(&e.target)))
        .collect();
    (nodes, edges)
}

fn has(e: &BTreeSet<(String, String, String)>, s: &str, r: &str, t: &str) -> bool {
    e.contains(&(s.to_string(), r.to_string(), t.to_string()))
}

/// `(id, label)` of every node and `(source id, relation, target id)` of every edge.
type RawGraph = (Vec<(String, String)>, Vec<(String, String, String)>);

fn raw(files: &[(&str, &str)]) -> RawGraph {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(r, _)| r.to_string()).collect();
    let ext = resolve(&results, &names, 1);
    (
        ext.nodes
            .iter()
            .map(|n| (n.id.clone(), n.label.clone()))
            .collect(),
        ext.edges
            .iter()
            .map(|e| (e.source.clone(), e.relation.to_string(), e.target.clone()))
            .collect(),
    )
}

fn ids_of<'a>(nodes: &'a [(String, String)], label: &str) -> Vec<&'a str> {
    nodes
        .iter()
        .filter(|(_, l)| l == label)
        .map(|(i, _)| i.as_str())
        .collect()
}

#[test]
fn struct_and_class_fields_are_nodes() {
    let (nodes, edges) = graph(&[(
        "opts.h",
        "struct Options {\n  int WorkersField;\n  static int Counter;\n  int a, *b;\n  int arr[3];\n  unsigned bits : 3;\n  void (*cb)(int);\n  int size() const;\n};\nclass Service {\n  Store* store_;\n  Options opts_;\n};\n",
    )]);
    for (owner, f) in [
        ("Options", "WorkersField"),
        ("Options", "Counter"),
        ("Options", "a"),
        ("Options", "b"),
        ("Options", "arr"),
        ("Options", "bits"),
        ("Options", "cb"),
        ("Service", "store_"),
        ("Service", "opts_"),
    ] {
        assert!(nodes.contains(f), "missing field node {f}: {nodes:?}");
        assert!(
            has(&edges, owner, "defines", f),
            "missing {owner} defines {f}: {edges:?}"
        );
    }
    // A method declaration is not a field.
    assert!(
        !nodes.contains("size"),
        "method declared as a field: {nodes:?}"
    );
}

#[test]
fn fields_behind_conditionals_and_in_namespaces() {
    let (_, edges) = graph(&[(
        "n.hpp",
        "namespace ns {\nclass C {\n#ifdef X\n  int guarded;\n#endif\n  int plain;\n};\n}\n",
    )]);
    assert!(has(&edges, "C", "defines", "guarded"), "{edges:?}");
    assert!(has(&edges, "C", "defines", "plain"), "{edges:?}");
}

// Review of #187: a `value_` field next to a `value()` getter must not take the method's id.
#[test]
fn field_and_getter_with_one_normalised_id_stay_two_nodes() {
    // Field first, then the method (`make_id` drops the trailing underscore).
    let (nodes, edges) = graph(&[(
        "impl.cc",
        "class Widget {\n  int count_;\npublic:\n  int count() const { return count_; }\n};\n",
    )]);
    assert!(
        nodes.contains("Widget.count()") && nodes.contains("count_"),
        "{nodes:?}"
    );
    assert!(
        has(&edges, "Widget", "contains", "Widget.count()"),
        "{edges:?}"
    );
    assert!(has(&edges, "Widget", "defines", "count_"), "{edges:?}");
    assert!(
        !has(&edges, "Widget", "defines", "Widget.count()"),
        "{edges:?}"
    );

    // Method first (Google style).
    let (nodes, edges) = graph(&[(
        "counter.cc",
        "class Counter {\npublic:\n  int value() const { return value_; }\n  void bump() { value_++; }\nprivate:\n  int value_;\n};\n",
    )]);
    assert!(
        nodes.contains("Counter.value()") && nodes.contains("value_"),
        "{nodes:?}"
    );
    assert!(has(&edges, "Counter", "defines", "value_"), "{edges:?}");
    assert!(
        !has(&edges, "Counter", "defines", "Counter.value()"),
        "{edges:?}"
    );

    // Two fields whose names normalise alike are two nodes.
    let (_, edges) = graph(&[("two.h", "class T { int a_; int a; };\n")]);
    assert!(
        has(&edges, "T", "defines", "a_") && has(&edges, "T", "defines", "a"),
        "{edges:?}"
    );
}

// Review of #187: template static members and reference members are fields.
#[test]
fn template_static_and_reference_members_are_fields() {
    let (nodes, edges) = graph(&[(
        "t.h",
        "class Outer {\n  template <typename T> static T tvar;\n  int& ref_;\n  const int* const cp_;\n};\n",
    )]);
    for f in ["tvar", "ref_", "cp_"] {
        assert!(nodes.contains(f), "missing {f}: {nodes:?}");
        assert!(has(&edges, "Outer", "defines", f), "{edges:?}");
    }
}

#[test]
fn field_never_takes_a_later_function_or_type_id() {
    // `Buf_len()` and `Dev_ops` come after the fields that normalise to their ids.
    let (nodes, edges) = graph(&[(
        "buf.hpp",
        "#include <string>\nstruct Buf { std::string data; int len; };\ninline int Buf_len(const Buf& b) { return b.len; }\nstruct Dev { struct Dev_ops* ops; };\nstruct Dev_ops { int open() { return 0; } };\n",
    )]);
    for n in ["Buf_len()", "Dev_ops", "Dev_ops.open()", "len", "ops"] {
        assert!(nodes.contains(n), "missing {n}: {nodes:?}");
    }
    assert!(has(&edges, "Buf", "defines", "len"), "{edges:?}");
    assert!(has(&edges, "Dev", "defines", "ops"), "{edges:?}");
    assert!(
        has(&edges, "Dev_ops", "contains", "Dev_ops.open()"),
        "{edges:?}"
    );
    assert!(!has(&edges, "Dev", "defines", "Dev_ops"), "{edges:?}");
}

#[test]
fn step_aside_id_is_checked_again() {
    // `value_field()` takes the first step-aside id, in either order, and a same-named class in
    // two namespaces does not relabel its method.
    for src in [
        "class D { int value_; int value() const { return 0; } int value_field() const { return 1; } };\n",
        "class D { public: int value() const { return 0; } int value_field() const { return 1; } private: int value_; };\n",
    ] {
        let (nodes, edges) = graph(&[("sa.cc", src)]);
        for n in ["D.value()", "D.value_field()", "value_"] {
            assert!(nodes.contains(n), "missing {n}: {nodes:?}");
        }
        assert!(has(&edges, "D", "defines", "value_"), "{edges:?}");
        assert!(!has(&edges, "D", "defines", "D.value_field()"), "{edges:?}");
    }
    let (nodes, edges) = graph(&[(
        "twons.cc",
        "namespace a { class S { int x_; public: int x() const { return 0; } }; }\nnamespace b { class S { int x_; public: int x() const { return 1; } }; }\n",
    )]);
    assert!(nodes.contains("S.x()") && nodes.contains("x_"), "{nodes:?}");
    assert!(has(&edges, "S", "defines", "x_"), "{edges:?}");
    assert!(!has(&edges, "S", "defines", "S.x()"), "{edges:?}");
}

#[test]
fn three_members_with_one_normalised_id_are_three_nodes() {
    let (nodes, edges) = graph(&[(
        "three.cc",
        "class C { static const int SIZE = 4; int size_; public: int size() const { return 0; } };\nclass T { int a; int a_; int A; };\n",
    )]);
    for n in ["SIZE", "size_", "C.size()"] {
        assert!(nodes.contains(n), "missing {n}: {nodes:?}");
    }
    for f in ["SIZE", "size_"] {
        assert!(has(&edges, "C", "defines", f), "{f}: {edges:?}");
    }
    for f in ["a", "a_", "A"] {
        assert!(has(&edges, "T", "defines", f), "{f}: {edges:?}");
    }
}

#[test]
fn a_class_repeated_in_both_branches_of_an_if_has_one_node_per_field() {
    let (_, edges) = graph(&[(
        "ifdef.h",
        "#if X\nclass K { int n; };\n#else\nclass K { int n; };\n#endif\n",
    )]);
    let n = edges
        .iter()
        .filter(|(s, r, t)| s == "K" && r == "defines" && t == "n")
        .count();
    assert_eq!(n, 1, "{edges:?}");
    let (nodes, _) = graph(&[(
        "ifdef2.h",
        "#if X\nclass K { int n; };\n#else\nclass K { int n; };\n#endif\n",
    )]);
    assert_eq!(nodes.iter().filter(|l| *l == "n").count(), 1, "{nodes:?}");
}

#[test]
fn pointer_to_member_fields_make_no_node() {
    let (nodes, edges) = graph(&[(
        "macro.h",
        "class Q { int (Q::*pmf)(int); int Q::*pm; int ok; };\n",
    )]);
    assert!(nodes.contains("ok"), "{nodes:?}");
    assert_eq!(nodes.iter().filter(|l| *l == "Q").count(), 1, "{nodes:?}");
    assert!(!has(&edges, "Q", "defines", "Q"), "{edges:?}");
}

// Review of #187: a field never takes the id of the stub node of a type the file only names.
#[test]
fn field_never_takes_the_id_of_a_type_stub() {
    let (nodes, edges) = raw(&[(
        "router.cc",
        "#include <vector>\nclass Router : public Router_base { std::vector<int> routes; Router_base* base; };\nusing Conn_ptr = std::shared_ptr<Conn>;\nclass Conn { Conn_ptr ptr; };\n",
    )]);
    let label = |id: &str| {
        nodes
            .iter()
            .find(|(i, _)| i == id)
            .map_or(id.to_string(), |(_, l)| l.clone())
    };
    let has_edge = |s: &str, r: &str, t: &str| {
        edges
            .iter()
            .any(|(a, b, c)| label(a) == s && b == r && label(c) == t)
    };
    assert!(has_edge("Router", "inherits", "Router_base"), "{edges:?}");
    assert!(has_edge("Router", "references", "Router_base"), "{edges:?}");
    assert!(has_edge("Router", "defines", "base"), "{edges:?}");
    assert!(has_edge("Conn", "references", "Conn_ptr"), "{edges:?}");
    assert!(has_edge("Conn", "defines", "ptr"), "{edges:?}");
}

// A class read twice defines each field once: counted by id, not by label.
#[test]
fn a_class_repeated_in_both_branches_of_an_if_defines_each_field_once() {
    let (nodes, edges) = raw(&[(
        "ifdef3.h",
        "#if X\nclass K { int n; };\n#else\nclass K { int n; };\n#endif\n",
    )]);
    assert_eq!(ids_of(&nodes, "n").len(), 1, "{nodes:?}");
    assert_eq!(
        edges.iter().filter(|(_, r, _)| r == "defines").count(),
        1,
        "{edges:?}"
    );
}

// graphify-rs-0td.39: in-class declarations without a body are method nodes.
#[test]
fn in_class_method_declarations_are_nodes() {
    let (nodes, edges) = graph(&[(
        "store.h",
        "class Store {\npublic:\n  virtual Row fetchRows() = 0;\n  virtual ~Store();\n  void put(int k);\n  static int make();\n  int value;\n};\nvoid use(Store* s) { s->fetchRows(); }\n",
    )]);
    for m in [
        "Store.fetchRows()",
        "Store.put()",
        "Store.make()",
        "Store.~Store()",
    ] {
        assert!(nodes.contains(m), "missing {m}: {nodes:?}");
        assert!(
            has(&edges, "Store", "contains", m),
            "no contains for {m}: {edges:?}"
        );
    }
    assert!(!nodes.contains("value()"), "{nodes:?}");
}

// Members of nested types are nodes under the nested type, contained by the outer type.
#[test]
fn nested_type_members_are_nodes() {
    let (nodes, edges) = graph(&[(
        "o.h",
        "class Outer {\n  struct Inner {\n    void go() {}\n    void stop();\n    int f;\n  };\n  Inner in_;\n};\n",
    )]);
    assert!(nodes.contains("Inner"), "{nodes:?}");
    assert!(has(&edges, "Outer", "contains", "Inner"), "{edges:?}");
    assert!(has(&edges, "Inner", "contains", "Inner.go()"), "{edges:?}");
    assert!(
        has(&edges, "Inner", "contains", "Inner.stop()"),
        "{edges:?}"
    );
    assert!(has(&edges, "Inner", "defines", "f"), "{edges:?}");
}

// An out-of-line definition has its class as container, the class living in a header.
#[test]
fn out_of_line_method_has_class_container() {
    let (_, edges) = graph(&[
        ("s.h", "class Service {\npublic:\n  void run();\n};\n"),
        ("s.cpp", "#include \"s.h\"\nvoid Service::run() {}\n"),
    ]);
    assert!(
        has(&edges, "Service", "contains", "Service.run()"),
        "{edges:?}"
    );
}

// Review of #187, with declarations: a bodiless `value()` and a `value_` field are two nodes.
#[test]
fn field_beside_declared_getter_stays_two_nodes() {
    let (nodes, edges) = graph(&[(
        "c.h",
        "class Counter {\npublic:\n  int value() const;\nprivate:\n  int value_;\n};\n",
    )]);
    assert!(
        nodes.contains("Counter.value()") && nodes.contains("value_"),
        "{nodes:?}"
    );
    assert!(
        has(&edges, "Counter", "contains", "Counter.value()"),
        "{edges:?}"
    );
    assert!(has(&edges, "Counter", "defines", "value_"), "{edges:?}");
    assert!(
        !has(&edges, "Counter", "defines", "Counter.value()"),
        "{edges:?}"
    );
}

// Review of #192: a nested type is scoped to its outer type.
#[test]
fn same_named_nested_types_are_separate_nodes() {
    let (nodes, edges) = raw(&[(
        "shapes.hpp",
        "struct Alpha { struct Node { int a; }; };\nstruct Beta { struct Node { int b; }; };\nstruct Node { int top; };\n",
    )]);
    let n = ids_of(&nodes, "Node");
    assert_eq!(n.len(), 3, "{nodes:?}");
    let has_edge =
        |s: &str, r: &str, t: &str| edges.iter().any(|(a, b, c)| a == s && b == r && c == t);
    let id = |l: &str| ids_of(&nodes, l)[0].to_string();
    let (a, b) = (id("Alpha"), id("Beta"));
    assert_eq!(
        edges
            .iter()
            .filter(|(s, r, _)| *s == a && r == "contains")
            .count(),
        1,
        "{edges:?}"
    );
    for (outer, field) in [(&a, "a"), (&b, "b")] {
        let inner = edges
            .iter()
            .find(|(s, r, _)| s == outer && r == "contains")
            .map(|(_, _, t)| t.clone())
            .unwrap();
        assert!(has_edge(&inner, "defines", &id(field)), "{edges:?}");
    }
    // The nested type is contained by its outer type, not by the file.
    assert!(
        !edges.iter().any(|(s, r, t)| s == "shapes_hpp"
            && r == "contains"
            && (t.ends_with("alpha_node") || t.ends_with("beta_node"))),
        "{edges:?}"
    );
}

// Review of #192: a nested type's members are keyed by the type's scope, not its bare name.
#[test]
fn nested_type_members_never_land_in_a_free_function() {
    let (nodes, edges) = raw(&[(
        "net.hpp",
        "void node_visit() {}\nvoid helper() {}\nclass A { struct Node { void visit() { helper(); } int x; }; };\nclass B { struct Node { int x; void stop(); }; };\n",
    )]);
    let has_edge =
        |s: &str, r: &str, t: &str| edges.iter().any(|(a, b, c)| a == s && b == r && c == t);
    let free = ids_of(&nodes, "node_visit()")[0].to_string();
    let helper = ids_of(&nodes, "helper()")[0].to_string();
    let visit = ids_of(&nodes, "Node.visit()");
    let stop = ids_of(&nodes, "Node.stop()");
    assert_eq!((visit.len(), stop.len()), (1, 1), "{nodes:?}");
    assert_ne!(visit[0], free);
    assert!(has_edge(visit[0], "calls", &helper), "{edges:?}");
    assert!(
        !edges
            .iter()
            .any(|(s, r, t)| r == "calls" && *s == free && *t == helper),
        "{edges:?}"
    );
    // Each nested type contains its own members only.
    let nodes_of_type = ids_of(&nodes, "Node");
    let owners: Vec<_> = nodes_of_type
        .iter()
        .map(|n| {
            edges
                .iter()
                .filter(|(s, r, _)| s == n && r == "contains")
                .count()
        })
        .collect();
    assert_eq!(owners.iter().sum::<usize>(), 2, "{edges:?}");
    assert!(
        !edges
            .iter()
            .any(|(s, r, t)| r == "contains" && *t == free && s != "net_hpp"),
        "{edges:?}"
    );
}

// Review of #192: a declaration steps aside from a free function that comes later.
#[test]
fn a_declaration_never_takes_the_id_of_a_later_free_function() {
    let (nodes, edges) = raw(&[(
        "walk.hpp",
        "struct Node { void visit(); };\nvoid helper() {}\nvoid node_visit() { helper(); }\n",
    )]);
    let has_edge =
        |s: &str, r: &str, t: &str| edges.iter().any(|(a, b, c)| a == s && b == r && c == t);
    let free = ids_of(&nodes, "node_visit()");
    let decl = ids_of(&nodes, "Node.visit()");
    assert_eq!((free.len(), decl.len()), (1, 1), "{nodes:?}");
    assert_ne!(free[0], decl[0]);
    let helper = ids_of(&nodes, "helper()")[0].to_string();
    assert!(has_edge(free[0], "calls", &helper), "{edges:?}");
    assert!(!has_edge(decl[0], "calls", &helper), "{edges:?}");
    assert!(has_edge("walk_hpp", "contains", free[0]), "{edges:?}");
}

#[test]
fn a_nested_type_never_takes_a_function_or_method_id() {
    // Function first, function last, and a method named like the nested type.
    let (nodes, edges) = graph(&[(
        "api.hpp",
        "void config() {}\nclass Engine { public: struct Config { int threads; }; };\nclass Pump { struct Valve { int open; }; };\nvoid valve() {}\nclass Car { public: struct Gear { int n; }; int gear() const { return 0; } };\n",
    )]);
    for n in [
        "config()",
        "Config",
        "valve()",
        "Valve",
        "Gear",
        "Car.gear()",
    ] {
        assert!(nodes.contains(n), "missing {n}: {nodes:?}");
    }
    assert!(has(&edges, "Engine", "contains", "Config"), "{edges:?}");
    assert!(has(&edges, "Pump", "contains", "Valve"), "{edges:?}");
    assert!(has(&edges, "Car", "contains", "Gear"), "{edges:?}");
    assert!(has(&edges, "Car", "contains", "Car.gear()"), "{edges:?}");
    assert!(!has(&edges, "Engine", "contains", "config()"), "{edges:?}");
    assert!(!has(&edges, "api.hpp", "contains", "Config"), "{edges:?}");
}

#[test]
fn constructor_and_destructor_declarations_are_two_nodes() {
    for src in [
        "class Counter { public: Counter(); ~Counter(); void bump(); };\n",
        "class Counter { public: ~Counter(); Counter(); void bump(); };\n",
    ] {
        let (nodes, edges) = graph(&[("counter.h", src)]);
        for n in ["Counter.Counter()", "Counter.~Counter()", "Counter.bump()"] {
            assert!(nodes.contains(n), "missing {n}: {nodes:?}");
        }
        assert!(
            has(&edges, "Counter", "contains", "Counter.~Counter()"),
            "{edges:?}"
        );
    }
}

#[test]
fn template_member_declarations_are_nodes() {
    let (nodes, edges) = graph(&[(
        "counter.h",
        "class Counter { public: template <class T> void push(T v); void pop(); };\n",
    )]);
    assert!(nodes.contains("Counter.push()"), "{nodes:?}");
    assert!(
        has(&edges, "Counter", "contains", "Counter.push()"),
        "{edges:?}"
    );
}

// graphify-rs-a9n.17: enum and enum class members are nodes with case_of edges.
#[test]
fn enum_members_are_nodes_with_case_of() {
    let (nodes, edges) = graph(&[(
        "e.h",
        "namespace n {\nenum class Mode : int { Fast, Slow = 2 };\nenum Color { Red, Green };\nclass C { public: enum Kind { A, B }; };\n}\n",
    )]);
    for (e, m) in [
        ("Mode", "Fast"),
        ("Mode", "Slow"),
        ("Color", "Red"),
        ("Color", "Green"),
        ("Kind", "A"),
        ("Kind", "B"),
    ] {
        assert!(nodes.contains(m), "missing {m}: {nodes:?}");
        assert!(
            has(&edges, e, "case_of", m),
            "missing {e} case_of {m}: {edges:?}"
        );
    }
    assert!(has(&edges, "C", "contains", "Kind"), "{edges:?}");
}

#[test]
fn enum_members_with_one_normalised_id_stay_separate() {
    let (_, edges) = graph(&[("e.hpp", "enum E { A_, A };\n")]);
    assert!(
        has(&edges, "E", "case_of", "A_") && has(&edges, "E", "case_of", "A"),
        "{edges:?}"
    );
}

// Review of #197: an enumerator never takes the id of a function, type or other member, whichever
// comes first.
#[test]
fn enumerator_never_takes_a_later_function_or_type_id() {
    let (nodes, edges) = graph(&[(
        "s.cpp",
        "enum Shape { Circle, Square };\nvoid Shape_Circle() {}\nvoid caller() { Shape_Circle(); }\n",
    )]);
    for n in ["Shape_Circle()", "caller()", "Circle", "Square"] {
        assert!(nodes.contains(n), "missing {n}: {nodes:?}");
    }
    assert!(
        has(&edges, "caller()", "calls", "Shape_Circle()"),
        "{edges:?}"
    );
    assert!(!has(&edges, "caller()", "calls", "Circle"), "{edges:?}");
    assert!(has(&edges, "Shape", "case_of", "Circle"), "{edges:?}");

    let (nodes, edges) = graph(&[(
        "t.cpp",
        "enum Color { Red };\nstruct color_red { int v; void paint() {} };\nvoid f() { color_red c; c.paint(); }\n",
    )]);
    assert!(nodes.contains("color_red"), "{nodes:?}");
    assert!(has(&edges, "color_red", "defines", "v"), "{edges:?}");
    assert!(
        has(&edges, "color_red", "contains", "color_red.paint()"),
        "{edges:?}"
    );
    assert!(has(&edges, "Color", "case_of", "Red"), "{edges:?}");
}

#[test]
fn enumerator_step_aside_id_is_checked_again() {
    // `A` steps aside from `A_`, and again from the function that has the first step-aside id.
    let (nodes, edges) = graph(&[(
        "d.cpp",
        "enum E { A_, A };\nvoid E_A_variant() {}\nvoid g() { E_A_variant(); }\n",
    )]);
    assert!(nodes.contains("E_A_variant()"), "{nodes:?}");
    assert!(has(&edges, "g()", "calls", "E_A_variant()"), "{edges:?}");
    assert!(
        has(&edges, "E", "case_of", "A_") && has(&edges, "E", "case_of", "A"),
        "{edges:?}"
    );
}

#[test]
fn same_named_nested_enums_have_their_own_members() {
    let (nodes, edges) = raw(&[(
        "colors.hpp",
        "struct Outer { enum Kind { A, B }; struct Inner { enum Kind { A, C }; }; };\nstruct Other { enum Kind { A, Z }; };\n",
    )]);
    let kinds = ids_of(&nodes, "Kind");
    assert_eq!(kinds.len(), 3, "{nodes:?}");
    assert_eq!(ids_of(&nodes, "A").len(), 3, "{nodes:?}");
    for k in kinds {
        let members: Vec<_> = edges
            .iter()
            .filter(|(s, r, _)| s == k && r == "case_of")
            .collect();
        assert_eq!(members.len(), 2, "{k}: {edges:?}");
    }
    for z in ids_of(&nodes, "Z") {
        let owner: Vec<_> = edges
            .iter()
            .filter(|(_, r, t)| r == "case_of" && t == z)
            .collect();
        assert_eq!(owner.len(), 1, "{edges:?}");
    }
}

// graphify-rs-a9n.19 (beyond upstream): namespace and file scope variables are nodes.
#[test]
fn file_and_namespace_scope_variables_are_nodes() {
    let (nodes, edges) = graph(&[(
        "g.cpp",
        "constexpr int MAX_TILES_CONST = 8;\nint globalCacheVar;\nextern int shared_count;\nstatic const char* kName = \"x\";\nconst int table[3] = {1, 2, 3};\nint add(int a, int b);\nnamespace gfx {\ninline constexpr double kPi = 3.14;\nint ns_counter = 0;\n}\nvoid f() {\n  int local_var = 1;\n}\n",
    )]);
    for v in [
        "MAX_TILES_CONST",
        "globalCacheVar",
        "shared_count",
        "kName",
        "table",
        "kPi",
        "ns_counter",
    ] {
        assert!(nodes.contains(v), "missing variable node {v}: {nodes:?}");
        assert!(
            has(&edges, "g.cpp", "contains", v),
            "{v} not in file: {edges:?}"
        );
    }
    // A prototype and a local are not variables.
    assert!(
        !nodes.contains("add") && !nodes.contains("local_var"),
        "{nodes:?}"
    );
}

#[test]
fn global_variable_and_function_with_one_normalised_id_stay_separate() {
    let (nodes, edges) = graph(&[("v.cpp", "int count_;\nint count() { return 0; }\n")]);
    assert!(
        nodes.contains("count_") && nodes.contains("count()"),
        "{nodes:?}"
    );
    assert!(has(&edges, "v.cpp", "contains", "count_"), "{edges:?}");
    assert!(has(&edges, "v.cpp", "contains", "count()"), "{edges:?}");
}

// Review of #215: a variable never takes the id of a function, method or type, whichever comes
// first, and several variables with one normalised id stay separate.
#[test]
fn variable_never_takes_a_later_function_method_or_type_id() {
    let (nodes, edges) = graph(&[
        (
            "env.h",
            "class Env { public: std::string var(const char* k); };\n",
        ),
        (
            "env.cpp",
            "static Env* env = nullptr;\nstd::string Env::var(const char* k) { return k; }\nstd::string home() { return env->var(\"HOME\"); }\nint flags = 0;\nbool flags_var() { return true; }\nbool check() { return flags_var(); }\n",
        ),
        (
            "shapes.hpp",
            "extern int expr;\nextern int box;\nextern int point;\nclass Expr { public: virtual int var() const = 0; };\nstruct Box { int var() { return 1; } int other(); };\nstruct Point_var { int x; };\n",
        ),
    ]);
    for n in [
        "Env.var()",
        "flags_var()",
        "Expr.var()",
        "Box.var()",
        "Point_var",
        "env",
        "flags",
        "expr",
        "box",
        "point",
    ] {
        assert!(nodes.contains(n), "missing {n}: {nodes:?}");
    }
    assert!(has(&edges, "check()", "calls", "flags_var()"), "{edges:?}");
    assert!(!has(&edges, "check()", "calls", "flags"), "{edges:?}");
    assert!(has(&edges, "home()", "calls", "Env.var()"), "{edges:?}");
    assert!(!has(&edges, "home()", "calls", "env"), "{edges:?}");
    assert!(has(&edges, "Expr", "contains", "Expr.var()"), "{edges:?}");
    assert!(has(&edges, "Point_var", "defines", "x"), "{edges:?}");
    assert!(!has(&edges, "point", "defines", "x"), "{edges:?}");
}

#[test]
fn variable_after_a_function_with_its_step_aside_id_keeps_its_node() {
    let (nodes, _) = graph(&[(
        "late.cpp",
        "int count_var() { return 0; }\nint count = 0;\nstruct Opt { int var(); };\nOpt opt;\nint count_var_2() { return 1; }\nint count_var2 = 0;\n",
    )]);
    for n in ["count", "opt", "count_var()", "Opt.var()", "count_var2"] {
        assert!(nodes.contains(n), "missing {n}: {nodes:?}");
    }
}

#[test]
fn namespace_variables_are_scoped_and_structured_bindings_have_every_name() {
    let (nodes, _) = raw(&[(
        "ns.cpp",
        "namespace a { int x; }\nnamespace b { int x; }\nnamespace c::d { int y; }\nauto [ba, bb] = f();\nvoid (*signal_like(int))(int);\nvoid (*cb)(int) = nullptr;\n",
    )]);
    assert_eq!(ids_of(&nodes, "x").len(), 2, "{nodes:?}");
    for l in ["y", "ba", "bb", "cb"] {
        assert_eq!(ids_of(&nodes, l).len(), 1, "{l}: {nodes:?}");
    }
    assert!(ids_of(&nodes, "signal_like").is_empty(), "{nodes:?}");
}

// Review of #215: a variable steps aside from a data member and from a base-class stub.
#[test]
fn a_variable_never_takes_a_field_or_a_stub_id() {
    let (nodes, edges) = raw(&[
        (
            "fld.hpp",
            "extern int box2;\nstruct Box2 { Box2(); int var; int other(); };\nstruct Cfg { int var_; };\nCfg cfg;\n",
        ),
        (
            "stub.cpp",
            "int handler = 0;\nclass Widget : public Handler_var { public: int run() { return 1; } };\n",
        ),
    ]);
    let has_edge =
        |s: &str, r: &str, t: &str| edges.iter().any(|(a, b, c)| a == s && b == r && c == t);
    // The fields keep their plain ids; the variables take the `_var_2` step.
    assert_eq!(ids_of(&nodes, "var"), ["fld_hpp_box2_var"], "{nodes:?}");
    assert_eq!(ids_of(&nodes, "var_"), ["fld_hpp_cfg_var"], "{nodes:?}");
    for var in ["box2", "cfg"] {
        assert!(
            ids_of(&nodes, var)
                .iter()
                .all(|i| i.ends_with("_var_2") || i.ends_with("_var")),
            "{nodes:?}"
        );
    }
    for (field, owner, var) in [("var", "Box2", "box2"), ("var_", "Cfg", "cfg")] {
        let f = ids_of(&nodes, field);
        let o = ids_of(&nodes, owner);
        assert!(
            f.len() == 1 && has_edge(o[0], "defines", f[0]),
            "{field}: {nodes:?} {edges:?}"
        );
        assert!(!ids_of(&nodes, var).contains(&f[0]), "{nodes:?}");
    }
    let stub = ids_of(&nodes, "Handler_var");
    let widget = ids_of(&nodes, "Widget");
    assert!(
        stub.len() == 1 && has_edge(widget[0], "inherits", stub[0]),
        "{nodes:?} {edges:?}"
    );
    assert_eq!(ids_of(&nodes, "handler").len(), 1, "{nodes:?}");
}
