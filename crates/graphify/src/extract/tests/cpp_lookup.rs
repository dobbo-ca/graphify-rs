//! #307 C++ lookup gaps: data member nodes (a9n.16). Oracle: graphifyy 0.9.127,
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
            .map_or(id.to_string(), |n| n.label.to_string())
    };
    let nodes = ext.nodes.iter().map(|n| n.label.to_string()).collect();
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
            .map(|n| (n.id.to_string(), n.label.to_string()))
            .collect(),
        ext.edges
            .iter()
            .map(|e| {
                (
                    e.source.to_string(),
                    e.relation.to_string(),
                    e.target.to_string(),
                )
            })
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
        has(&edges, "Widget", "method", "Widget.count()"),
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
        has(&edges, "Dev_ops", "method", "Dev_ops.open()"),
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
    // The same with the children of a node read one by one and all at once.
    for gap in [String::new(), "/**/".repeat(20)] {
        let src =
            format!("class Q {{ int (Q::*pmf)(int); int {gap}Q::*pm; int {gap}a, b; int ok; }};\n");
        let (nodes, edges) = graph(&[("macro.h", &src)]);
        for field in ["a", "b", "ok"] {
            assert!(nodes.contains(field), "{field} {nodes:?}");
        }
        assert_eq!(nodes.iter().filter(|l| *l == "Q").count(), 1, "{nodes:?}");
        assert!(!has(&edges, "Q", "defines", "Q"), "{edges:?}");
    }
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
        // #311 (D-167): a method edge, but `contains` for the destructor.
        let rel = if m.contains('~') {
            "contains"
        } else {
            "method"
        };
        assert!(has(&edges, "Store", rel, m), "no {rel} for {m}: {edges:?}");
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
    assert!(has(&edges, "Inner", "method", "Inner.go()"), "{edges:?}");
    assert!(has(&edges, "Inner", "method", "Inner.stop()"), "{edges:?}");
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
        has(&edges, "Service", "method", "Service.run()"),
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
        has(&edges, "Counter", "method", "Counter.value()"),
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
                .filter(|(s, r, _)| s == n && r == "method")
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
    assert!(has(&edges, "Car", "method", "Car.gear()"), "{edges:?}");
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
        has(&edges, "Counter", "method", "Counter.push()"),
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
        has(&edges, "color_red", "method", "color_red.paint()"),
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
    assert!(has(&edges, "Expr", "method", "Expr.var()"), "{edges:?}");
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

// graphify-rs-0gc.13: member calls bind through the declared type of the receiver.
#[test]
fn calls_through_typed_members_across_files() {
    let (_, edges) = graph(&[
        (
            "s.h",
            "class Row {};\nclass Other { public: Row fetchRows(); int size(); };\nclass Store { public: virtual Row fetchRows() = 0; };\nstruct Options { int size() const; };\nclass Service {\npublic:\n  void run();\nprivate:\n  Store* store_;\n  Options opts_;\n};\n",
        ),
        (
            "s.cpp",
            "#include \"s.h\"\nint Options::size() const { return 1; }\nvoid Service::run() {\n  store_->fetchRows();\n  int n = opts_.size();\n  this->store_->fetchRows();\n}\n",
        ),
    ]);
    assert!(
        has(&edges, "Service.run()", "calls", "Store.fetchRows()"),
        "{edges:?}"
    );
    assert!(
        has(&edges, "Service.run()", "calls", "Options.size()"),
        "{edges:?}"
    );
    assert!(
        !has(&edges, "Service.run()", "calls", "Other.fetchRows()"),
        "{edges:?}"
    );
    assert!(
        !has(&edges, "Service.run()", "calls", "Other.size()"),
        "{edges:?}"
    );
}

#[test]
fn calls_through_params_locals_chains_and_smart_pointers() {
    let (_, edges) = graph(&[(
        "r.cpp",
        "class Base { public: void draw() {} };\nclass Other { public: void draw() {} };\nclass Direct { public: void Execute() {} };\nclass A { Direct direct_; std::unique_ptr<Direct> smart_; void go() { direct_.Execute(); smart_->Execute(); } };\nclass C { A a_; void go2() { a_.direct_.Execute(); } };\nvoid render(Base* b) { b->draw(); }\nvoid render2(const Other& o) { o.draw(); }\nvoid g() {\n  Base b;\n  b.draw();\n}\n",
    )]);
    assert!(has(&edges, "render()", "calls", "Base.draw()"), "{edges:?}");
    assert!(
        !has(&edges, "render()", "calls", "Other.draw()"),
        "{edges:?}"
    );
    assert!(
        has(&edges, "render2()", "calls", "Other.draw()"),
        "{edges:?}"
    );
    assert!(has(&edges, "g()", "calls", "Base.draw()"), "{edges:?}");
    assert!(
        has(&edges, "A.go()", "calls", "Direct.Execute()"),
        "{edges:?}"
    );
    assert!(
        has(&edges, "C.go2()", "calls", "Direct.Execute()"),
        "{edges:?}"
    );
}

// A variable declared with two different types binds to neither.
#[test]
fn conflicting_receiver_types_fail_closed() {
    let (_, edges) = graph(&[(
        "r.cpp",
        "class Base { public: void draw() {} };\nclass Other { public: void draw() {} };\nvoid f(int k) {\n  if (k) { Base x; x.draw(); } else { Other x; x.draw(); }\n}\n",
    )]);
    assert!(!has(&edges, "f()", "calls", "Base.draw()"), "{edges:?}");
    assert!(!has(&edges, "f()", "calls", "Other.draw()"), "{edges:?}");
}

// Review of #209: a local that hides a field of the same name does not let the field's type show.
#[test]
fn lambda_auto_and_range_for_locals_hide_a_field() {
    let (_, edges) = graph(&[(
        "svc.cpp",
        "class Store { public: void fetchRows(); };\nclass Other { public: void fetchRows(); };\nclass Service { public: void use(); void lam(); void shadow(); void range(std::vector<int> v); Store* st_; };\nvoid Service::use() { st_->fetchRows(); }\nvoid Service::lam() {\n  auto f = [](Other* st_) { st_->fetchRows(); };\n}\nvoid Service::shadow() {\n  auto st_ = make();\n  st_->fetchRows();\n}\nvoid Service::range(std::vector<int> v) {\n  for (auto st_ : v) {\n    st_.fetchRows();\n  }\n}\n",
    )]);
    assert!(
        has(&edges, "Service.use()", "calls", "Store.fetchRows()"),
        "{edges:?}"
    );
    for m in ["Service.lam()", "Service.shadow()", "Service.range()"] {
        assert!(
            !has(&edges, m, "calls", "Store.fetchRows()"),
            "{m}: {edges:?}"
        );
    }
}

#[test]
fn a_local_declared_with_two_types_does_not_fall_back_to_the_field() {
    let (_, edges) = graph(&[
        (
            "e.hpp",
            "class Conn{public:void close();}; class Other{public:void close();}; class Third{public:void close();}; class Pool{public:void b(); Conn* conn_;};\n",
        ),
        (
            "e.cpp",
            "void Pool::b(){ if(true){ Other* conn_=nullptr; conn_->close(); } else { Third* conn_=nullptr; conn_->close(); } }\n",
        ),
    ]);
    assert!(
        !has(&edges, "Pool.b()", "calls", "Conn.close()"),
        "{edges:?}"
    );
}

#[test]
fn smart_pointer_is_unwrapped_by_arrow_only() {
    let (_, edges) = graph(&[(
        "sp.cpp",
        "class Conn { public: void reset(); void go(); };\nclass Pool { public: void a(); std::unique_ptr<Conn> c_; };\nvoid Pool::a() {\n  c_.reset();\n  c_->go();\n}\nvoid smart(std::shared_ptr<Conn> p) {\n  p.reset();\n  p->go();\n}\n",
    )]);
    assert!(has(&edges, "Pool.a()", "calls", "Conn.go()"), "{edges:?}");
    assert!(has(&edges, "smart()", "calls", "Conn.go()"), "{edges:?}");
    assert!(
        !has(&edges, "Pool.a()", "calls", "Conn.reset()"),
        "{edges:?}"
    );
    assert!(
        !has(&edges, "smart()", "calls", "Conn.reset()"),
        "{edges:?}"
    );
}

#[test]
fn a_class_defined_in_two_files_lends_no_fields() {
    let (_, edges) = graph(&[
        (
            "types.hpp",
            "class Db{public:void query();}; class Cache{public:void query();};\n",
        ),
        (
            "a.cpp",
            "struct Impl{ Db* store_; void run(); };\nvoid Impl::run(){ store_->query(); }\n",
        ),
        (
            "b.cpp",
            "Cache* store_;\nstruct Impl{ void run(); };\nvoid Impl::run(){ store_->query(); }\n",
        ),
    ]);
    assert!(
        !has(&edges, "Impl.run()", "calls", "Db.query()"),
        "{edges:?}"
    );
}

// Every name of a structured binding hides a field of that name, not only the first.
#[test]
fn structured_binding_names_all_hide_fields() {
    let (_, edges) = graph(&[(
        "sb.cpp",
        "class Store { public: void fetchRows(); };\nclass Service { public: void run(); Store* st_; Store* rows_; };\nvoid Service::run() {\n  auto [a, rows_] = pair();\n  rows_->fetchRows();\n}\n",
    )]);
    assert!(
        !has(&edges, "Service.run()", "calls", "Store.fetchRows()"),
        "{edges:?}"
    );
}

// Review of #209: a typed receiver binds only when exactly one declaration of its name is visible
// to the call. Any other reading of the name (a second local, a parameter, a lambda or `catch`
// parameter, a field of any class, a global) or a method of an unknown class gives no edge.
#[test]
fn a_receiver_name_with_one_declaration_binds() {
    let (_, edges) = graph(&[(
        "one.cpp",
        "class Conn { public: void close(); };\nclass Other { public: void close(); };\nclass Svc { public: void run(); Conn* conn_; };\nvoid one() {\n  Other o;\n  o.close();\n}\nvoid two(Conn* c) {\n  if (c) {\n    c->close();\n  }\n}\nvoid Svc::run() { conn_->close(); }\n",
    )]);
    assert!(has(&edges, "one()", "calls", "Other.close()"), "{edges:?}");
    assert!(has(&edges, "two()", "calls", "Conn.close()"), "{edges:?}");
    assert!(
        has(&edges, "Svc.run()", "calls", "Conn.close()"),
        "{edges:?}"
    );
}

#[test]
fn a_receiver_name_with_another_reading_gets_no_edge() {
    let (_, edges) = graph(&[
        (
            "b.hpp",
            "class Conn { public: void close(); void ok(); void reset(); void lock(); };\nclass Other { public: void close(); void ok(); void reset(); void lock(); };\nclass Base { public: Conn* conn_; };\nclass Pool : public Base { public: void w(); void e(bool); void l(); void d(); void t(); void m(); void s(); };\nextern Conn* g_conn;\nclass Tree { public: void walk(Node* node); };\nclass Node { public: void visit(); };\nclass Leaf { public: void visit(); void draw(); };\n",
        ),
        (
            "b.cpp",
            "void Pool::w() {\n  do {\n    Other conn_;\n    conn_.close();\n  } while (conn_->ok());\n}\nvoid Pool::e(bool x) {\n  if (x) {\n    Other conn_;\n    conn_.close();\n  } else if (conn_->reset()) {\n  }\n}\nvoid freew() {\n  do {\n    Other g_conn;\n    g_conn.close();\n  } while (g_conn->ok());\n}\nvoid Pool::l() {\n  auto f = [](Other* conn_) {\n    conn_->close();\n  }; conn_->reset();\n}\nvoid Hidden::w() {\n  do {\n    Other conn_;\n    conn_.close();\n  } while (conn_->ok());\n}\nvoid Pool::d() {\n  conn_->lock(); Other conn_; conn_.close();\n}\nvoid freed() {\n  g_conn->lock(); Other g_conn; g_conn.close();\n}\nvoid Pool::t() {\n  try { conn_->reset(); } catch (Other& conn_) { conn_.close(); }\n}\nvoid Tree::walk(Node* node) {\n  node->visit([](Leaf* node) {\n    node->draw();\n  });\n}\nvoid Pool::m() { do {\n    Other conn_;\n    conn_.close();\n  } while (conn_->ok()); }\nvoid Pool::s() {\n  Conn cc;\n  if (true) {\n    Other cc;\n    cc.close();\n  }\n  cc.ok();\n}\nvoid freer() { for (Other* g_conn : list) {\n    g_conn->close();\n  } g_conn->ok(); }\n",
        ),
    ]);
    let calls: Vec<_> = edges.iter().filter(|(_, r, _)| r == "calls").collect();
    assert!(calls.is_empty(), "{calls:?}");
}

// Review of #209: a local binds only inside the block that declares it and after the declaration,
// and not in a method of a class with a base outside the corpus or a field of unknown type.
#[test]
fn a_local_binds_only_in_its_block_and_not_beside_unknown_fields() {
    let (_, edges) = graph(&[
        (
            "h.hpp",
            "#include <ext/base.h>\nclass Conn { public: void close(); void ok(); void reset(); void lock(); };\nclass Other { public: void close(); void ok(); void reset(); void lock(); };\nclass Store { public: void fetchRows(); };\nclass Service { public: Store* store_; void run(); };\ntemplate <class T> class Pool { public: T* conn_; void w(); };\nclass Sock : public ExtBase { public: void a(); void b(); };\nclass Mid : public Sock { public: void c(); };\nclass Pool2 { public: void p(bool); };\n",
        ),
        (
            "h.cpp",
            "#include \"h.hpp\"\nvoid Service::run() { store_->fetchRows(); }\nvoid one() { Other o; o.close(); }\ntemplate <class T> void Pool<T>::w() {\n  if (ready()) {\n    Other conn_;\n    conn_.close();\n  }\n  conn_->ok();\n}\nvoid Sock::a() {\n  if (ready()) {\n    Other handle_;\n    handle_.close();\n  }\n  handle_->reset();\n}\nvoid Sock::b() {\n  handle_->lock(); Other handle_; handle_.close();\n}\nvoid Mid::c() {\n  Other m_;\n  m_.close();\n}\nvoid Pool2::p(bool x) {\n  if (x) {\n    Other k_;\n    k_.close();\n  }\n  k_->ok();\n}\nvoid blk(bool x) {\n  if (x) {\n    Other q;\n    q.close();\n  }\n  q->ok();\n}\n",
        ),
    ]);
    let has_edge = |c: &str, t: &str| has(&edges, c, "calls", t);
    assert!(has_edge("Service.run()", "Store.fetchRows()"), "{edges:?}");
    // A local used inside its block, below its declaration, binds.
    assert!(has_edge("blk()", "Other.close()"), "{edges:?}");
    assert!(has_edge("Pool2.p()", "Other.close()"), "{edges:?}");
    for (m, bad) in [
        ("Pool.w()", "Other.ok()"),
        ("Sock.a()", "Other.reset()"),
        ("Sock.b()", "Other.lock()"),
        ("Pool.w()", "Other.close()"),
        ("Sock.a()", "Other.close()"),
        ("Mid.c()", "Other.close()"),
        ("blk()", "Other.ok()"),
        ("Pool2.p()", "Other.ok()"),
    ] {
        assert!(!has_edge(m, bad), "{m} -> {bad}: {edges:?}");
    }
}

// Review of #209: a parameter of a function type, a function pointer or a local class's method
// is no local of the function, and a qualified base (`ext::Base`) is no corpus class `Base`.
#[test]
fn function_type_parameters_are_no_locals_and_qualified_bases_are_unknown() {
    let (_, edges) = graph(&[
        (
            "q.hpp",
            "#include <functional>\n#include <ext/log.h>\nclass Port { public: void write(); };\nclass Other { public: void close(); void ok(); void reset(); };\nclass Base { public: int x; };\nclass SockQ : public ext::Base { public: void a(); void b(); };\n",
        ),
        (
            "q.cpp",
            "#include \"q.hpp\"\nvoid pump() {\n  std::function<void(Port& sink)> onData;\n  sink.write();\n}\nvoid drain() {\n  struct L { void g(Other& logger) { logger.close(); } };\n  logger.ok();\n}\nvoid SockQ::a() {\n  std::function<void(Other& handle_)> cb;\n  handle_->reset();\n}\nvoid SockQ::b() {\n  Other handle_;\n  handle_.close();\n}\nvoid lam() {\n  auto f = [](Port& p) {\n    p.write();\n  };\n}\n",
        ),
    ]);
    for (m, bad) in [
        ("pump()", "Port.write()"),
        ("drain()", "Other.ok()"),
        ("SockQ.a()", "Other.reset()"),
        // `ext::Base` is not the corpus `Base`: its fields are unknown, so a local gets no type.
        ("SockQ.b()", "Other.close()"),
    ] {
        assert!(!has(&edges, m, "calls", bad), "{m} -> {bad}: {edges:?}");
    }
    // A lambda's own parameter still binds inside the lambda.
    assert!(has(&edges, "lam()", "calls", "Port.write()"), "{edges:?}");
}

// Review of #209: inside a local class's member function a name means that class's parameter or
// member, never the enclosing function's parameter, local or class field: no typed receiver.
#[test]
fn calls_in_a_local_class_method_get_no_typed_receiver() {
    let (_, edges) = graph(&[
        (
            "r.hpp",
            "class Port { public: void write(); void close(); void flush(); };\nclass Other { public: void close(); void write(); };\nclass Store { public: void close(); void fetchRows(); };\nclass Svc { public: Store* conn_; Store db_; void run(); void run2(); void run3(); void ok(Port* p); void k1(); void k3(); void n5(); void after(Port* p); };\n",
        ),
        (
            "r.cpp",
            "#include \"r.hpp\"\nvoid shadow(Port& logger) {\n  struct L { void g(Other& logger) {\n    logger.close();\n  } };\n}\nvoid Svc::run() {\n  struct L { void g(Other& conn_) {\n    conn_.close();\n  } };\n}\nvoid Svc::run2() {\n  struct L { Other conn_; void g() {\n    conn_.close();\n  } };\n}\nvoid Svc::run3() {\n  struct L : ext::Base { void g() {\n    conn_->fetchRows();\n  } };\n}\nvoid Svc::ok(Port* p) {\n  p->write();\n}\nvoid shadowInit(Port& logger) {\n  struct L {\n    Other logger;\n    int n = logger.close();\n  };\n}\nvoid Svc::k1() {\n  struct L {\n    Other conn_;\n    int n = conn_.close();\n  };\n}\nvoid Svc::k3() {\n  struct L { Other db_; int n = db_.close(); };\n}\nvoid Svc::n5() {\n  struct L { Other conn_; int x = (conn_.close(), 0); };\n}\nvoid Svc::after(Port* p) {\n  struct L { int v; };\n  p->flush();\n}\n",
        ),
    ]);
    for (m, bad) in [
        ("shadow()", "Port.close()"),
        ("Svc.run()", "Store.close()"),
        ("Svc.run2()", "Store.close()"),
        ("Svc.run3()", "Store.fetchRows()"),
        // A default member initializer is in the local class's body, not a member function.
        ("shadowInit()", "Port.close()"),
        ("Svc.k1()", "Store.close()"),
        ("Svc.k3()", "Store.close()"),
        ("Svc.n5()", "Store.close()"),
    ] {
        assert!(!has(&edges, m, "calls", bad), "{m} -> {bad}: {edges:?}");
    }
    // A call outside any local class still binds.
    assert!(
        has(&edges, "Svc.after()", "calls", "Port.flush()"),
        "{edges:?}"
    );
    assert!(
        has(&edges, "Svc.ok()", "calls", "Port.write()"),
        "{edges:?}"
    );
}

// graphify-rs-a9n.18: a std:: call, or a bare call from a free function, never binds to a class
// method of the same name; a method's own bare call to a member and a free function still binds.
#[test]
fn std_and_bare_calls_do_not_bind_to_unrelated_members() {
    let (_, edges) = graph(&[
        (
            "s.h",
            "class Service {\npublic:\n  int size();\n  int min(int a, int b);\n  void run();\n  void own();\n};\n",
        ),
        (
            "s.cpp",
            "#include \"s.h\"\nint Service::size() { return 0; }\nint Service::min(int a, int b) { return a; }\nint helper(int v) { return v; }\nvoid Service::own() {}\nvoid Service::run() {\n  std::vector<int> v;\n  int s = std::size(v);\n  int m = std::min(1, 2);\n  own();\n  helper(1);\n}\nvoid free_fn() {\n  std::vector<int> v;\n  int n = size(v);\n  int m = min(1, 2);\n  helper(2);\n}\n",
        ),
    ]);
    for t in ["Service.size()", "Service.min()"] {
        assert!(
            !has(&edges, "Service.run()", "calls", t),
            "std:: call bound to {t}: {edges:?}"
        );
        assert!(
            !has(&edges, "free_fn()", "calls", t),
            "bare call bound to {t}: {edges:?}"
        );
    }
    assert!(
        has(&edges, "Service.run()", "calls", "helper()"),
        "{edges:?}"
    );
    assert!(has(&edges, "free_fn()", "calls", "helper()"), "{edges:?}");
    assert!(
        has(&edges, "Service.run()", "calls", "Service.own()"),
        "{edges:?}"
    );
}

// Review of #211: a function defined out of line in a namespace is a free function, not a method.
#[test]
fn namespace_qualified_out_of_line_functions_stay_free_functions() {
    let (_, edges) = graph(&[
        (
            "io.cpp",
            "int net::io::parse(const char* s) { return 1; }\nint net::io::load() { return parse(\"x\"); }\n",
        ),
        (
            "main.cpp",
            "using namespace net::io;\nint main() { return parse(\"x\"); }\n",
        ),
    ]);
    let to_parse = |from: &str| {
        edges
            .iter()
            .any(|(s, r, t)| s == from && r == "calls" && t.ends_with("parse()"))
    };
    assert!(to_parse("main()"), "{edges:?}");
    assert!(to_parse("io.load()"), "{edges:?}");
}

// Review of #211: the class of `db::Store::sync` is `Store`, the qualifier before the name.
#[test]
fn a_fully_qualified_method_of_a_namespaced_class_keeps_its_member_calls() {
    let (_, edges) = graph(&[
        (
            "store.h",
            "namespace db { class Store { public: int fetchRows(); void flush(); void sync(); }; }\nnamespace ns { class Svc { public: int size(); int cap() { return 1; } void run(); }; }\n",
        ),
        (
            "store.cpp",
            "namespace db { int Store::fetchRows() { return 0; } void Store::flush() { fetchRows(); } }\nvoid db::Store::sync() { fetchRows(); flush(); }\nvoid ns::Svc::run() { size(); cap(); }\n",
        ),
    ]);
    for (c, t) in [
        ("Store.sync()", "Store.fetchRows()"),
        ("Store.sync()", "Store.flush()"),
        ("Svc.run()", "Svc.cap()"),
    ] {
        assert!(has(&edges, c, "calls", t), "{c} -> {t}: {edges:?}");
    }
}

#[test]
fn a_namespace_function_does_not_bind_to_a_class_method() {
    let (_, edges) = graph(&[
        (
            "s.h",
            "class Service { public: int size(); };\nnamespace app { int util(); }\n",
        ),
        (
            "s.cpp",
            "int Service::size() { return 0; }\nint app::util() { return size(); }\nint plain() { return size(); }\n",
        ),
    ]);
    assert!(
        !has(&edges, "app.util()", "calls", "Service.size()"),
        "{edges:?}"
    );
    assert!(
        !has(&edges, "plain()", "calls", "Service.size()"),
        "{edges:?}"
    );
}

// Review of #211: a bare call from outside a namespace does not reach a function of that
// namespace, unless the caller is inside it or some `using` names it (see the next test).
#[test]
fn a_bare_call_reaches_a_namespace_function_only_when_it_is_visible() {
    let (_, edges) = graph(&[
        (
            "a.hpp",
            "class Q { public: void push(); void run(); };\nvoid push();\nnamespace ns { void run(); }\n",
        ),
        (
            "a.cpp",
            "#include \"a.hpp\"\nvoid Q::run() { push(); }\nvoid free1() { push(); }\nvoid free2() { run(); }\nvoid ns::run() {}\nvoid push() {}\nvoid ns::g() { run(); }\n",
        ),
        (
            "b.cpp",
            "#include \"a.hpp\"\nnamespace ns {\nvoid h() { run(); }\n}\n",
        ),
    ]);
    assert!(!has(&edges, "free2()", "calls", "ns.run()"), "{edges:?}");
    assert!(has(&edges, "Q.run()", "calls", "Q.push()"), "{edges:?}");
    assert!(has(&edges, "free1()", "calls", "push()"), "{edges:?}");
    for c in ["ns.g()", "h()"] {
        assert!(has(&edges, c, "calls", "ns.run()"), "{c}: {edges:?}");
    }
}

// Review of #211: the namespace filter makes no claim when any `using` in the corpus names the
// namespace, in any scope or file, through an alias or with a leading `::`. The call then keeps
// main's edge to `ns::run`, never the other free function `other::run`.
#[test]
fn a_using_anywhere_keeps_the_namespace_function_for_a_bare_call() {
    let hpp = "namespace ns { void run(); void go(); }\nnamespace other { void run() {} }\n";
    for (case, hdr, cpp, callers) in [
        (
            "A",
            hpp.to_string(),
            "void ns::run() {}\nvoid f() { using namespace ns; run(); }\n",
            vec!["f()"],
        ),
        (
            "C2",
            format!("{hpp}using namespace ns;\n"),
            "void ns::run() {}\nvoid f() { run(); }\n",
            vec!["f()"],
        ),
        (
            "A2",
            hpp.to_string(),
            "void ns::run() {}\nvoid f() { using namespace ns; run(); }\nvoid g() { using ns::run; run(); }\n",
            vec!["f()", "g()"],
        ),
        (
            "B",
            hpp.to_string(),
            "void ns::run() {}\nnamespace app { using namespace ns; void f() { run(); } }\nnamespace app2 { using ns::run; void g() { run(); } }\n",
            vec!["f()", "g()"],
        ),
        (
            "G",
            hpp.to_string(),
            "void ns::run() {}\nnamespace q = ns;\nusing namespace q;\nvoid f() { run(); }\n",
            vec!["f()"],
        ),
        (
            "M",
            hpp.to_string(),
            "void ns::run() {}\nusing namespace ::ns;\nvoid f() { run(); }\n",
            vec!["f()"],
        ),
        (
            "M2",
            hpp.to_string(),
            "void ns::go() {}\nusing ::ns::go;\nvoid f() { go(); }\n",
            vec!["f()"],
        ),
    ] {
        let (_, edges) = graph(&[
            ("a.hpp", &hdr),
            ("b.cpp", &format!("#include \"a.hpp\"\n{cpp}")),
        ]);
        let target = if case == "M2" { "ns.go()" } else { "ns.run()" };
        for c in callers {
            assert!(has(&edges, c, "calls", target), "{case} {c}: {edges:?}");
            assert!(!has(&edges, c, "calls", "run()"), "{case} {c}: {edges:?}");
        }
    }
}

// Review of #211: a candidate set the filter cannot narrow safely stays main's: `f` binds to
// the `ns::run` of its own file, never to the other free function `other::run`.
#[test]
fn an_unnarrowed_set_stays_main_set() {
    let (_, edges) = graph(&[
        (
            "a.hpp",
            "namespace ns { void run(); }\nnamespace other { void run() {} }\n",
        ),
        (
            "b.cpp",
            "#include \"a.hpp\"\nvoid ns::run() {}\nvoid f() { run(); }\n",
        ),
    ]);
    assert!(!has(&edges, "f()", "calls", "run()"), "{edges:?}");
    assert!(has(&edges, "f()", "calls", "ns.run()"), "{edges:?}");
}

// Review of #211: dropping the methods of a bare call must not leave only the functions of a
// namespace the caller does not see. `free2` cannot see `ns::run`, so it stays ambiguous (main).
#[test]
fn dropping_methods_does_not_leave_an_unseen_namespace_function() {
    let (_, edges) = graph(&[
        (
            "a.hpp",
            "class Q { public: void push(); void run(); };\nvoid push();\nnamespace ns { void run(); void g(); void h(); }\n",
        ),
        (
            "a.cpp",
            "#include \"a.hpp\"\nvoid Q::run() { push(); }\nvoid free1() { push(); }\nvoid free2() { run(); }\nvoid ns::run() {}\nvoid push() {}\nnamespace ns { void g() { run(); } }\nvoid ns::h() { run(); }\n",
        ),
        (
            "u/u.cpp",
            "#include \"../a.hpp\"\nusing namespace ns;\nvoid viaUsing() { run(); }\n",
        ),
    ]);
    assert!(!has(&edges, "free2()", "calls", "ns.run()"), "{edges:?}");
    assert!(!has(&edges, "free2()", "calls", "Q.run()"), "{edges:?}");
    assert!(has(&edges, "g()", "calls", "ns.run()"), "{edges:?}");
    assert!(has(&edges, "viaUsing()", "calls", "ns.run()"), "{edges:?}");
    assert!(has(&edges, "ns.h()", "calls", "ns.run()"), "{edges:?}");
    assert!(has(&edges, "Q.run()", "calls", "Q.push()"), "{edges:?}");
    assert!(has(&edges, "free1()", "calls", "push()"), "{edges:?}");
}

fn calls_from(edges: &BTreeSet<(String, String, String)>, from: &str) -> Vec<String> {
    edges
        .iter()
        .filter(|(s, r, _)| s == from && r == "calls")
        .map(|(_, _, t)| t.clone())
        .collect()
}

// Review of #211 (S1-S4): a `using` counts for a bare call only when it is in scope for it: the
// caller file's top level, an enclosing namespace block, or the caller's own body.
#[test]
fn a_using_in_another_scope_does_not_make_a_namespace_visible() {
    let hpp = "namespace ns { void run(); }\nclass Q { public: void run(); };\n";
    let defs = "#include \"a.hpp\"\nvoid Q::run() {}\nvoid ns::run() {}\n";
    for (case, b) in [
        (
            "S1",
            "void g() { using namespace ns; }\nvoid free2() { run(); }\n",
        ),
        (
            "S2",
            "namespace app { using namespace ns; }\nvoid free2() { run(); }\n",
        ),
        (
            "S3",
            "void g() { using ns::run; run(); }\nvoid free2() { run(); }\n",
        ),
        (
            "S4",
            "namespace app { using namespace ns; void f() { run(); } }\nvoid free2() { run(); }\n",
        ),
    ] {
        let (_, edges) = graph(&[
            ("a.hpp", hpp),
            ("a.cpp", defs),
            ("b.cpp", &format!("#include \"a.hpp\"\n{b}")),
        ]);
        assert!(
            calls_from(&edges, "free2()").is_empty(),
            "{case}: {edges:?}"
        );
        let user = if case == "S3" { "g()" } else { "f()" };
        if case == "S3" || case == "S4" {
            assert!(has(&edges, user, "calls", "ns.run()"), "{case}: {edges:?}");
        }
    }
}

// Review of #211 (IB2): the namespace of a function defined in a `namespace` block counts too.
#[test]
fn a_function_in_a_namespace_block_is_not_left_as_the_only_candidate() {
    let (_, edges) = graph(&[
        ("a.hpp", "struct C { void run(); };\n"),
        ("c.cpp", "#include \"a.hpp\"\nvoid C::run() {}\n"),
        ("o.cpp", "namespace other { void run() {} }\n"),
        ("b.cpp", "#include \"a.hpp\"\nvoid f() { run(); }\n"),
    ]);
    assert!(calls_from(&edges, "f()").is_empty(), "{edges:?}");
}

// Review of #211 (X6, X5): the qualifier just before the name tells a method from a namespace
// function; an unknown qualifier is a method. The local free function stays the target.
#[test]
fn a_method_of_a_namespaced_or_unknown_class_does_not_clear_a_free_function() {
    let (_, edges) = graph(&[
        (
            "store.hpp",
            "namespace db { class Store { public: void sync(); }; }\n",
        ),
        (
            "store.cpp",
            "#include \"store.hpp\"\nvoid db::Store::sync() {}\n",
        ),
        ("b.cpp", "void sync() {}\nvoid f() { sync(); }\n"),
    ]);
    assert!(has(&edges, "f()", "calls", "sync()"), "X6: {edges:?}");
    let (_, edges) = graph(&[
        ("d.cpp", "void Derived::helper() {}\n"),
        ("b.cpp", "void helper() {}\nvoid f() { helper(); }\n"),
    ]);
    assert!(has(&edges, "f()", "calls", "helper()"), "X5: {edges:?}");
}

// Review of #211 (H1b): `using namespace proj;` exposes the functions directly in `proj`, not
// those of `proj::detail`. `min(a, b)` here is `std::min`: no edge.
#[test]
fn a_using_exposes_only_its_own_namespace_not_one_below() {
    let hdr = "namespace proj { namespace detail { int min(int, int); } }\nclass Service { public: int min(int, int); };\n";
    let (_, edges) = graph(&[
        ("p.hpp", hdr),
        (
            "p.cpp",
            "#include \"p.hpp\"\nint Service::min(int a, int b) { return a; }\nnamespace proj { namespace detail { int min(int a, int b) { return b; } } }\n",
        ),
        (
            "b.cpp",
            "#include \"p.hpp\"\nusing namespace proj;\nusing namespace std;\nint pick(int a, int b) { return min(a, b); }\n",
        ),
    ]);
    assert!(calls_from(&edges, "pick()").is_empty(), "H1b: {edges:?}");
    // The same function directly in `proj` is exposed.
    let (_, edges) = graph(&[
        (
            "p.hpp",
            "namespace proj { int min(int, int); }\nclass Service { public: int min(int, int); };\n",
        ),
        (
            "p.cpp",
            "#include \"p.hpp\"\nint Service::min(int a, int b) { return a; }\nnamespace proj { int min(int a, int b) { return b; } }\n",
        ),
        (
            "b.cpp",
            "#include \"p.hpp\"\nusing namespace proj;\nint pick(int a, int b) { return min(a, b); }\n",
        ),
    ]);
    assert!(!calls_from(&edges, "pick()").is_empty(), "H1d: {edges:?}");
}

// Review of #211 (H3, H4, H12): a namespace is told by its full path. A block's `using` is keyed
// by the block's path, an enclosing namespace is a prefix path (`a::b` never sees `::b`), and an
// anonymous namespace of another file is not visible. Each corpus has a `Q::run` method, so
// main's set is ambiguous and no edge is right.
#[test]
fn namespaces_are_told_apart_by_their_full_path() {
    let q = "class Q { public: void run(); };\n";
    for (case, hdr, defs, caller) in [
        (
            "H3",
            format!("{q}namespace ns {{ void run(); }}\n"),
            "void Q::run() {}\nvoid ns::run() {}\n",
            "namespace x { namespace app { using namespace ns; } }\nnamespace app { void f() { run(); } }\n",
        ),
        (
            "H4",
            format!("{q}namespace b {{ void run(); }}\n"),
            "void Q::run() {}\nvoid b::run() {}\n",
            "namespace a { namespace b { void f() { run(); } } }\n",
        ),
        (
            "H12",
            q.to_string(),
            "void Q::run() {}\nnamespace { void run() {} }\n",
            "void f() { run(); }\n",
        ),
    ] {
        let o = if case == "H12" { "o.cpp" } else { "a.cpp" };
        let (_, edges) = graph(&[
            ("a.hpp", &hdr),
            (o, &format!("#include \"a.hpp\"\n{defs}")),
            ("b.cpp", &format!("#include \"a.hpp\"\n{caller}")),
        ]);
        assert!(calls_from(&edges, "f()").is_empty(), "{case}: {edges:?}");
    }
}

// Review of #211 (H7): `util` is a class in one directory and a namespace in another. The
// definition's own file settles it: `util::run` of `d2` is a function, and `f` binds to it.
#[test]
fn a_name_that_is_a_class_and_a_namespace_is_settled_by_the_definitions_file() {
    let (_, edges) = graph(&[
        ("d1/q.hpp", "class util { public: void run(); };\n"),
        ("d1/q.cpp", "#include \"q.hpp\"\nvoid util::run() {}\n"),
        ("d2/u.hpp", "namespace util { void run(); }\n"),
        (
            "d2/u.cpp",
            "#include \"u.hpp\"\nvoid util::run() {}\nnamespace util { void f() { run(); } }\n",
        ),
    ]);
    assert!(
        calls_from(&edges, "f()").iter().any(|t| t == "util.run()"),
        "H7: {edges:?}"
    );
}

// Review of #211 (ST, ST2): a `static` function has internal linkage, like a function of an
// anonymous namespace: it is visible only in its own file.
#[test]
fn a_static_function_is_visible_only_in_its_own_file() {
    let (_, edges) = graph(&[
        ("a.hpp", "class Q { public: void run(); };\n"),
        (
            "o.cpp",
            "#include \"a.hpp\"\nvoid Q::run() {}\nstatic void run() {}\n",
        ),
        ("b.cpp", "#include \"a.hpp\"\nvoid free2() { run(); }\n"),
    ]);
    assert!(calls_from(&edges, "free2()").is_empty(), "ST: {edges:?}");
    let (_, edges) = graph(&[
        (
            "l.hpp",
            "class Logger { public: void log(const char*); };\n",
        ),
        (
            "l.cpp",
            "#include \"l.hpp\"\nvoid Logger::log(const char* m) {}\n",
        ),
        (
            "u.cpp",
            "static double log(double x) { return x; }\ndouble ul(double x) { return log(x); }\n",
        ),
        (
            "b.cpp",
            "#include <cmath>\ndouble f(double x) { return log(x); }\n",
        ),
    ]);
    assert!(calls_from(&edges, "f()").is_empty(), "ST2: {edges:?}");
    assert!(
        has(&edges, "ul()", "calls", "log()"),
        "ST2 own file: {edges:?}"
    );
}

// Review of #211 (UNK, UNK2): a function whose qualifier is not a settled namespace is a method,
// also as a caller, so its bare call keeps main's edge to its own class.
#[test]
fn a_caller_with_an_unknown_class_qualifier_is_a_method() {
    let (_, edges) = graph(&[
        (
            "mainwindow.cpp",
            "#include <QWidget>\nvoid MainWindow::setup() {}\nvoid MainWindow::init() { setup(); }\n",
        ),
        (
            "main.cpp",
            "static void setup() {}\nint main() { setup(); }\n",
        ),
    ]);
    assert!(
        has(&edges, "MainWindow.init()", "calls", "MainWindow.setup()"),
        "UNK2: {edges:?}"
    );
    let (_, edges) = graph(&[
        (
            "d.cpp",
            "void Derived::run() {}\nvoid Derived::g() { run(); }\n",
        ),
        ("o.cpp", "void run() {}\n"),
    ]);
    assert!(
        has(&edges, "Derived.g()", "calls", "Derived.run()"),
        "UNK: {edges:?}"
    );
}

// Review of #211 (STDX, STD, STDC): a function declared `static` and defined later without it
// keeps internal linkage ([dcl.stc]), whether the declaration is in the file or in a header it
// includes. Another file's call (`std::log`) does not bind to it.
#[test]
fn a_function_declared_static_and_defined_later_stays_internal() {
    let (_, edges) = graph(&[
        (
            "q.cpp",
            "class Q { public: void run(); };\nvoid Q::run() {}\n",
        ),
        (
            "o.cpp",
            "static void run();\nvoid run() {}\nvoid k() { run(); }\n",
        ),
        ("b.cpp", "void free2() { run(); }\n"),
    ]);
    assert!(calls_from(&edges, "free2()").is_empty(), "STDX: {edges:?}");
    assert!(has(&edges, "k()", "calls", "run()"), "STDX k: {edges:?}");
    let logger = (
        "l.hpp",
        "class Logger { public: void log(const char*); };\n",
    );
    let lcpp = (
        "l.cpp",
        "#include \"l.hpp\"\nvoid Logger::log(const char* m) {}\n",
    );
    let b = (
        "b.cpp",
        "#include <cmath>\ndouble f(double x) { return log(x); }\n",
    );
    for (case, files) in [
        (
            "STD",
            vec![(
                "u.cpp",
                "static double log(double);\ndouble log(double x) { return x; }\ndouble ul(double x) { return log(x); }\n",
            )],
        ),
        (
            "STDC",
            vec![
                ("u.h", "static double log(double);\n"),
                (
                    "u.cpp",
                    "#include \"u.h\"\ndouble log(double x) { return x; }\ndouble ul(double x) { return log(x); }\n",
                ),
            ],
        ),
    ] {
        let mut all = vec![logger, lcpp, b];
        all.extend(files);
        let (_, edges) = graph(&all);
        assert!(calls_from(&edges, "f()").is_empty(), "{case}: {edges:?}");
        assert!(
            has(&edges, "ul()", "calls", "log()"),
            "{case} ul: {edges:?}"
        );
    }
}

// Review of #211 (CDEF2-CDEF4): a `static` function defined in a C file has internal linkage
// too. Another file's bare call (`log` of libm, a `run` of a C++ method corpus) does not bind to it.
#[test]
fn a_static_function_defined_in_a_c_file_is_visible_only_in_that_file() {
    let (_, edges) = graph(&[
        (
            "l.hpp",
            "class Logger { public: void log(const char*); };\n",
        ),
        (
            "l.cpp",
            "#include \"l.hpp\"\nvoid Logger::log(const char* m) {}\n",
        ),
        (
            "u.c",
            "static double log(double x) { return x; }\ndouble ul(double x) { return log(x); }\n",
        ),
        (
            "b.c",
            "#include <math.h>\ndouble f(double x) { return log(x); }\n",
        ),
    ]);
    assert!(calls_from(&edges, "f()").is_empty(), "CDEF2: {edges:?}");
    assert!(has(&edges, "ul()", "calls", "log()"), "CDEF2 ul: {edges:?}");
    for (case, caller) in [("CDEF3", "b.cpp"), ("CDEF4", "b.c")] {
        let (_, edges) = graph(&[
            ("o.c", "static void run(void) {}\n"),
            (
                "q.cpp",
                "class Q { public: void run(); };\nvoid Q::run() {}\n",
            ),
            (caller, "void free2() { run(); }\n"),
        ]);
        assert!(
            calls_from(&edges, "free2()").is_empty(),
            "{case}: {edges:?}"
        );
    }
}

// graphify-rs-0gc.11 (B11, D-126): `api::Service::Stop` is a member of `Service`, the qualifier
// just before the name, and a function returning a reference is a node.
#[test]
fn a_nested_qualified_definition_belongs_to_the_innermost_class() {
    let (nodes, edges) = graph(&[(
        "s.cpp",
        "namespace api { class Service { public: void Run() {} void Stop(); }; }\nvoid api::Service::Stop() { }\nnamespace api { void Service::Halt() {} }\n",
    )]);
    assert!(
        has(&edges, "Service", "method", "Service.Stop()"),
        "{edges:?}"
    );
    assert!(
        has(&edges, "Service", "method", "Service.Run()"),
        "{edges:?}"
    );
    assert!(!nodes.contains("api.Stop()"), "{nodes:?}");
    assert!(nodes.contains("Service.Halt()"), "{nodes:?}");
}

#[test]
fn functions_returning_references_keep_their_nodes() {
    let (nodes, edges) = graph(&[(
        "r.cpp",
        "struct Foo { int v; int& get(); };\nint& Foo::get() { return v; }\nint& freeRef(int& x) { return x; }\nint* freePtr(int* x) { return x; }\n",
    )]);
    for want in ["Foo.get()", "freeRef()", "freePtr()"] {
        assert!(nodes.contains(want), "{want}: {nodes:?}");
    }
    assert!(has(&edges, "Foo", "method", "Foo.get()"), "{edges:?}");
}

/// `(label, id, attributes)` of every node of the files, in the order given.
type Attrs = Vec<(String, String, Vec<(String, String)>)>;

fn node_attrs(files: &[(&str, &str)]) -> (Attrs, BTreeSet<(String, String, String)>) {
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
            .map_or(id.to_string(), |n| n.label.to_string())
    };
    let edges = ext
        .edges
        .iter()
        .map(|e| (label(&e.source), e.relation.to_string(), label(&e.target)))
        .collect();
    let nodes = ext
        .nodes
        .iter()
        .map(|n| {
            (
                n.label.to_string(),
                n.id.to_string(),
                n.attributes
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            )
        })
        .collect();
    (nodes, edges)
}

// graphify-rs-0gc.12 (B12, D-126): the zero-argument definition folds into its declaration.
#[test]
fn a_zero_argument_definition_folds_into_its_declaration() {
    let files = [
        (
            "api.hpp",
            "namespace api { class Service { public: int Run() const & noexcept; }; }\n",
        ),
        (
            "implementation.cpp",
            "#include \"api.hpp\"\nint Assist() { return 1; }\nint api::Service::Run() const & noexcept { return Assist(); }\n",
        ),
        (
            "use.cpp",
            "#include \"api.hpp\"\nint Use(api::Service& s) { return s.Run(); }\n",
        ),
    ];
    let mut rev = files;
    rev.reverse();
    for order in [files, rev] {
        let (nodes, edges) = node_attrs(&order);
        let runs: Vec<_> = nodes.iter().filter(|n| n.0 == "Service.Run()").collect();
        assert_eq!(runs.len(), 1, "{nodes:?}");
        let attrs: Vec<(&str, &str)> = runs[0]
            .2
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            attrs,
            [
                ("definition_file", "implementation.cpp"),
                ("definition_location", "L3")
            ],
            "{nodes:?}"
        );
        assert!(has(&edges, "Use()", "calls", "Service.Run()"), "{edges:?}");
        assert!(
            has(&edges, "Service.Run()", "calls", "Assist()"),
            "{edges:?}"
        );
        assert!(
            has(&edges, "Service", "method", "Service.Run()"),
            "{edges:?}"
        );
    }
}

#[test]
fn a_definition_with_another_signature_stays_separate() {
    for (decl, def) in [
        ("int Run();", "long api::Service::Run() {}"),
        ("int Run() const;", "int api::Service::Run() {}"),
        ("int Run(); int Run(int);", "int api::Service::Run() {}"),
        ("int Run() = 0;", "int api::Service::Run() {}"),
    ] {
        let h = format!("namespace api {{ class Service {{ public:\n{decl}\n}}; }}\n");
        let i = format!("#include \"api.hpp\"\n{def}\n");
        let (nodes, _) = node_attrs(&[("api.hpp", h.as_str()), ("impl.cpp", i.as_str())]);
        assert!(
            nodes.iter().all(|n| n.2.is_empty()),
            "{decl} / {def}: {nodes:?}"
        );
        assert_eq!(count_of(&nodes, "Service.Run()"), 2, "{decl}: {nodes:?}");
    }
}

fn count_of(nodes: &Attrs, label: &str) -> usize {
    nodes.iter().filter(|n| n.0 == label).count()
}

// #557 (D-260): the class is named by its full path (the namespace blocks, then the qualifier)
// and the parameter types are part of the signature.
#[test]
fn a_definition_folds_with_arguments_in_a_namespace_block_and_without_a_namespace() {
    let body = "class Svc {\npublic:\n  void Run() const;\n  int Go(const std::string &name, int n = 3, char* = nullptr);\n};\n";
    let defs = "void Svc::Run() const {}\nint Svc::Go(const string& s, int count, char *p) { return Assist(); }\n";
    let outer = body.replace(
        "class Svc {\npublic:",
        "class Out { public:\nclass Svc {\npublic:",
    );
    let cases = [
        (body.to_string(), defs.to_string()),
        (
            format!("namespace a::b {{\n{body}}}\n"),
            format!("namespace a {{ namespace b {{\n{defs}}} }}\n"),
        ),
        (
            format!("namespace a {{\n{body}}}\n"),
            format!("using namespace a;\n{defs}"),
        ),
        (
            format!("namespace a {{ inline namespace v1 {{\n{body}}} }}\n"),
            format!("namespace a {{\n{defs}}}\n"),
        ),
        (
            format!("namespace a {{\n{outer}}};\n}}\n"),
            format!(
                "namespace a {{\n{}}}\n",
                defs.replace("Svc::", "Out::Svc::")
            ),
        ),
    ];
    for (h, d) in &cases {
        let cpp = format!("#include \"../inc/svc.h\"\nint Assist() {{ return 1; }}\n{d}");
        let (nodes, edges) = node_attrs(&[
            ("inc/svc.h", h),
            ("src/svc.cpp", &cpp),
            (
                "src/use.cpp",
                "#include \"../inc/svc.h\"\nint Use(Svc& s) { return s.Go(\"x\"); }\n",
            ),
        ]);
        for m in ["Svc.Run()", "Svc.Go()"] {
            assert_eq!(count_of(&nodes, m), 1, "{m} {h}{d}: {nodes:?}");
            assert!(
                nodes.iter().any(|n| n.0 == m
                    && n.2[0] == ("definition_file".to_string(), "src/svc.cpp".to_string())),
                "{m} {h}{d}: {nodes:?}"
            );
            assert!(has(&edges, "Svc", "method", m), "{m} {h}{d}: {edges:?}");
            assert!(has(&edges, "svc.cpp", "contains", m), "{edges:?}");
        }
        assert!(has(&edges, "Svc.Go()", "calls", "Assist()"), "{edges:?}");
        assert!(has(&edges, "Use()", "calls", "Svc.Go()"), "{edges:?}");
    }
}

#[test]
fn an_include_from_the_root_proves_a_fold() {
    let (nodes, _) = node_attrs(&[
        ("table/svc.h", "class Svc { public: int Go(int n); };\n"),
        (
            "table/svc.cc",
            "#include \"table/svc.h\"\nint Svc::Go(int n) { return n; }\n",
        ),
    ]);
    assert_eq!(count_of(&nodes, "Svc.Go()"), 1, "{nodes:?}");
}

#[test]
fn overloads_fold_only_as_a_whole() {
    let h = "class Svc { public:\nvoid Put(int a);\nvoid Put(double b);\n};\n";
    let inc = "#include \"svc.h\"\n";
    let both = format!("{inc}void Svc::Put(int a) {{}}\nvoid Svc::Put(double b) {{}}\n");
    let (nodes, _) = node_attrs(&[("svc.h", h), ("svc.cpp", &both)]);
    assert_eq!(count_of(&nodes, "Svc.Put()"), 1, "{nodes:?}");
    let one = format!("{inc}void Svc::Put(int a) {{}}\n");
    let two = format!("{inc}void Svc::Put(double b) {{}}\n");
    let (nodes, _) = node_attrs(&[("svc.h", h), ("a.cpp", &one)]);
    assert_eq!(count_of(&nodes, "Svc.Put()"), 2, "{nodes:?}");
    // #840: a node records one definition file, so overloads defined in two stay apart.
    let (nodes, _) = node_attrs(&[("svc.h", h), ("a.cpp", &one), ("b.cpp", &two)]);
    assert_eq!(count_of(&nodes, "Svc.Put()"), 3, "{nodes:?}");
    // #840: one overload can have its body in the class.
    let inline = h.replace("(int a);", "(int a) {}");
    let (nodes, _) = node_attrs(&[("svc.h", &inline), ("svc.cpp", &two)]);
    assert_eq!(count_of(&nodes, "Svc.Put()"), 1, "{nodes:?}");
    // Two files that define one overload each way are two candidates: no fold.
    let (nodes, _) = node_attrs(&[("svc.h", h), ("a.cpp", &both), ("b.cpp", &two)]);
    assert_eq!(count_of(&nodes, "Svc.Put()"), 3, "{nodes:?}");
}

// #840: the node of a header's own body stands for the declaration only in its own class, and
// not where the header also defines the member outside the class.
#[test]
fn a_header_body_lends_its_node_to_no_other_class_or_alternative() {
    let cpp = "#include \"svc.h\"\nvoid a::Svc::Put(int n) {}\n";
    let two = "namespace a { struct Svc { void Put(int n); }; }\nnamespace b { struct Svc { void Put(int n) {} }; }\n";
    let (nodes, _) = node_attrs(&[("svc.h", two), ("a.cpp", cpp)]);
    assert_eq!(count_of(&nodes, "Svc.Put()"), 2, "{nodes:?}");
    let h =
        "struct Svc { void Put(int n); };\n#ifdef _WIN32\ninline void Svc::Put(int n) {}\n#endif\n";
    let cpp = "#include \"svc.h\"\nvoid Svc::Put(int n) {}\n";
    let (nodes, _) = node_attrs(&[("svc.h", h), ("posix.cpp", cpp)]);
    assert_eq!(count_of(&nodes, "Svc.Put()"), 2, "{nodes:?}");
}

// #840: a definition counts wherever its file does not define the class, also after a
// forward declaration, so two alternatives stay apart.
#[test]
fn a_definition_after_a_forward_declaration_is_an_alternative() {
    let fwd = "struct Svc;\nvoid Svc::Put(int n) {}\n";
    let plain = "void Svc::Put(int n) {}\n";
    let h = "struct Svc { void Put(int n); };\n#ifdef _WIN32\n#include \"win.hpp\"\n#else\n#include \"posix.hpp\"\n#endif\n";
    let (nodes, _) = node_attrs(&[("svc.hpp", h), ("win.hpp", fwd), ("posix.hpp", plain)]);
    assert_eq!(count_of(&nodes, "Svc.Put()"), 3, "{nodes:?}");
    let h = "struct Svc { void Put(double d) {} void Put(int n); };\n";
    let inc = "#include \"svc.hpp\"\n";
    let (win, posix) = (format!("{inc}{fwd}"), format!("{inc}{plain}"));
    let (nodes, _) = node_attrs(&[("svc.hpp", h), ("win.cpp", &win), ("posix.cpp", &posix)]);
    assert_eq!(count_of(&nodes, "Svc.Put()"), 3, "{nodes:?}");
    // Names that differ by case share an id: the header's own `Put` still counts.
    let h = "struct Svc { void put(int n); void Put(int n); };\n#ifdef _WIN32\ninline void Svc::Put(int n) {}\n#endif\n";
    let (nodes, _) = node_attrs(&[("svc.hpp", h), ("posix.cpp", &posix)]);
    assert_eq!(count_of(&nodes, "Svc.Put()"), 2, "{nodes:?}");
}

// #840: an export macro is read as the return type, and a header includes its `.inl.hpp`.
#[test]
fn a_definition_folds_past_an_export_macro_and_from_an_included_inline_file() {
    let h = "class Svc { public:\nCV_WRAP int Go(int n) const;\n};\n#include \"svc.inl.hpp\"\n";
    let inl = "inline int Svc::Go(int n) const { return n; }\n";
    let (nodes, _) = node_attrs(&[("svc.h", h), ("svc.inl.hpp", inl)]);
    assert_eq!(count_of(&nodes, "Svc.Go()"), 1, "{nodes:?}");
    // The parameter types still decide.
    let other = inl.replace("(int n)", "(long n)");
    let (nodes, _) = node_attrs(&[("svc.h", h), ("svc.inl.hpp", &other)]);
    assert_eq!(count_of(&nodes, "Svc.Go()"), 2, "{nodes:?}");
}

// No proof, no fold: each case differs from a folding one in one thing.
#[test]
fn an_unproven_definition_with_arguments_stays_separate() {
    let class = "class Svc { public:\nint Go(int n);\n};\n";
    let def = "int Svc::Go(int n) { return n; }\n";
    let inc = "#include \"svc.h\"\n";
    let ns = |n: &str, b: &str| format!("namespace {n} {{\n{b}}}\n");
    for (case, h, cpp) in [
        ("no include", class.to_string(), def.to_string()),
        (
            "parameter type",
            class.to_string(),
            format!("{inc}{}", def.replace("(int n)", "(long n)")),
        ),
        (
            "other namespace",
            ns("a", class),
            format!("{inc}{}", ns("b", def)),
        ),
        (
            "anonymous namespace",
            ns("", class),
            format!("{inc}{}", ns("", def)),
        ),
        (
            "two classes of one id",
            ns("a", class) + &ns("b", class),
            format!("{inc}{}", ns("a", def)),
        ),
        (
            "two using directives",
            ns("a", class) + &ns("b", class),
            format!("{inc}using namespace a;\nusing namespace b;\n{def}"),
        ),
        (
            "two using directives, two nodes",
            "namespace a { class svc { public: int Go(int n); }; }\nnamespace b { class Out { public:\nclass svc { public: int Go(int n); }; }; }\n".to_string(),
            format!(
                "{inc}using namespace a;\nusing namespace b::Out;\n{}",
                def.replace("Svc", "svc")
            ),
        ),
        (
            "class defined twice",
            format!("#if X\n{class}#else\n{class}#endif\n"),
            format!("{inc}{def}"),
        ),
        (
            "definition under a conditional",
            class.to_string(),
            format!("{inc}#if X\n{def}#endif\n"),
        ),
    ] {
        let (nodes, _) = node_attrs(&[("svc.h", &h), ("svc.cpp", &cpp)]);
        let go = count_of(&nodes, "Svc.Go()") + count_of(&nodes, "svc.Go()");
        assert!(go >= 2, "{case}: {nodes:?}");
        assert!(nodes.iter().all(|n| n.2.is_empty()), "{case}: {nodes:?}");
    }
}

// d99/cppsplit2: `Foo::run` calls `say()`, and Foo declares `say` (twice: two headers): the
// unrelated free `say()` of other.cpp is no candidate.
#[test]
fn a_bare_call_in_a_method_does_not_bind_a_free_function_the_class_shadows() {
    let (_, edges) = graph(&[
        ("a.h", "class Foo {public: void run(); void say();};\n"),
        ("b.h", "class Foo {public: void run(); void say();};\n"),
        ("other.cpp", "void say(){}\n"),
        (
            "main.cpp",
            "#include \"a.h\"\n#include \"b.h\"\nvoid Foo::run(){say();}\n",
        ),
    ]);
    assert!(calls_from(&edges, "Foo.run()").is_empty(), "{edges:?}");
}

// d99/cppsplit3: `utility` is no member of Foo, so the free function stays a candidate; `say`
// is a member and binds to it, not to the `say` of an anonymous namespace elsewhere.
#[test]
fn a_bare_call_in_a_method_keeps_a_free_function_the_class_does_not_declare() {
    let (_, edges) = graph(&[
        (
            "include/foo.h",
            "class Foo {public: void run(); void say();};\n",
        ),
        (
            "src/foo.cpp",
            "#include \"foo.h\"\nvoid Foo::say() {}\nvoid Foo::run() {say(); utility();}\n",
        ),
        (
            "src/bar.cpp",
            "namespace { void say() {} }\nvoid utility() {}\n",
        ),
    ]);
    let calls = calls_from(&edges, "Foo.run()");
    assert!(calls.contains(&"utility()".to_string()), "{edges:?}");
    assert!(calls.contains(&"Foo.say()".to_string()), "{edges:?}");
    assert!(!calls.contains(&"say()".to_string()), "{edges:?}");
}

// c105/cppthis: a bare `Next()` in `Box::Run` is the `Next` of Box, not that of Crate.
#[test]
fn a_bare_call_in_a_method_binds_a_member_of_its_own_class() {
    let (_, edges) = graph(&[(
        "box.cpp",
        "struct Box { void Run(); void Next() {} };\nstruct Crate { void Run(); void Next() {} };\nvoid Box::Run() { Next(); }\nvoid Crate::Run() { this->Next(); }\n",
    )]);
    assert!(has(&edges, "Box.Run()", "calls", "Box.Next()"), "{edges:?}");
    assert!(
        !has(&edges, "Box.Run()", "calls", "Crate.Next()"),
        "{edges:?}"
    );
}

// Two classes of one name in different files each keep the edge to their own inline member.
#[test]
fn a_bare_call_in_an_inline_method_survives_a_same_named_class_elsewhere() {
    let body = "struct Log {\n  void run() { flush(); }\n  void flush() {}\n};\n";
    let (nodes, edges) = raw(&[("a/log.hpp", body), ("b/log.hpp", body)]);
    let id = |dir: &str, label: &str| {
        let hit = |n: &&(String, String)| n.1 == label && n.0.starts_with(dir);
        nodes.iter().find(hit).unwrap().0.clone()
    };
    for dir in ["a_", "b_"] {
        let edge = (id(dir, "Log.run()"), "calls".into(), id(dir, "Log.flush()"));
        assert!(edges.contains(&edge), "{dir}: {edges:?}");
    }
}

// #848: an explicit specialization is a node with its calls, and takes no call by its name.
#[test]
fn an_explicit_specialization_is_a_node_that_no_name_binds() {
    let h = "void help() {}\ntemplate <class T> int f() { return 0; }\ntemplate <> int f<0>() { help(); return 1; }\ntemplate <> int* f<int *>() { return 0; }\nint use() { return f(); }\n";
    let (nodes, edges) = graph(&[("a.cpp", h)]);
    for n in ["f()", "f<0>()", "f<int *>()"] {
        assert!(nodes.contains(n), "{n}: {nodes:?}");
    }
    assert!(has(&edges, "a.cpp", "contains", "f<0>()"), "{edges:?}");
    assert!(has(&edges, "f<0>()", "calls", "help()"), "{edges:?}");
    assert!(has(&edges, "use()", "calls", "f()"), "{edges:?}");
    assert!(!has(&edges, "use()", "calls", "f<0>()"), "{edges:?}");
}

#[test]
fn a_specialization_takes_nothing_from_its_primary() {
    // Same file: the receiver of a member call in the body keeps its type.
    let one = "struct Box { void open(); };\ntemplate <class T> void f(T t) {}\ntemplate <> void f<int>(int n) { Box b; b.open(); }\ntemplate <> void f<long>(long n) { Box b; b.open(); }\n";
    let (_, edges) = graph(&[("a.cpp", one)]);
    for f in ["f<int>()", "f<long>()"] {
        assert!(has(&edges, f, "calls", "Box.open()"), "{f}: {edges:?}");
    }
    // `namespace std` beside a corpus `app::swap`, and a second file.
    let app = "namespace app { struct Box {}; void swap(Box &a, Box &b) {} void go(Box &a) { swap(a, a); } }\n";
    let std = "namespace std { template <> void swap<app::Box>(app::Box &a, app::Box &b) {} }\n";
    for files in [
        vec![("app.cpp", format!("{app}{std}"))],
        vec![("app.cpp", app.to_string()), ("std.cpp", std.to_string())],
    ] {
        let files: Vec<_> = files.iter().map(|(f, s)| (*f, s.as_str())).collect();
        let (_, edges) = graph(&files);
        assert!(has(&edges, "go()", "calls", "swap()"), "{edges:?}");
    }
    // The primary is outside the corpus: a bare `swap` is not the specialization.
    let other = "void go2(int a) { swap(a, a); }\n";
    let (nodes, edges) = graph(&[("std.cpp", std), ("other.cpp", other)]);
    assert!(nodes.contains("swap<app::Box>()"), "{nodes:?}");
    assert!(!edges.iter().any(|e| e.1 == "calls"), "{edges:?}");
    // Parses that look alike and are no specialization of a function.
    let alike = "template <> class API Foo<int> { int x; };\n";
    let (nodes, _) = graph(&[("b.hpp", alike)]);
    assert!(!nodes.iter().any(|n| n.ends_with(">()")), "{nodes:?}");
}

#[test]
fn a_cuda_specialization_is_left_as_the_grammar_misreads_it() {
    // A qualified one does not join the member it specializes: the primary keeps its call.
    let qualified = "struct Box { void open(); };\ntemplate <class T> struct Foo { __device__ T get(T t) { Box b; b.open(); return t; } };\ntemplate <> __device__ inline ns::T3 Foo<ns::T3>::get(ns::T3 t) { Box b; b.open(); return t; }\n";
    let (_, edges) = graph(&[("a.hpp", qualified)]);
    assert!(has(&edges, "Foo.get()", "calls", "Box.open()"), "{edges:?}");
    // Nor does it compete with its namespaced primary for a bare call.
    let bare = "namespace ns { template <class T> __device__ void f(T t) { }\ninline void in(){ f(1); } }\ntemplate <> __device__ void ns::f<int>(int n) { }\n";
    let (_, edges) = graph(&[("a.hpp", bare)]);
    assert!(has(&edges, "in()", "calls", "f()"), "{edges:?}");
    // In a class body it keeps the node and the calls the misread gives it.
    let member = "void help() {}\nstruct A { template <class T> __device__ T get();\n template <> __device__ q::R get<long>() { help(); return 1; }\n template <> __device__ __forceinline__ Vec<int> put<long>() { help(); }\n};\n";
    let (nodes, edges) = graph(&[("a.hpp", member)]);
    for f in ["A.R()", "A.put()"] {
        assert!(has(&edges, f, "calls", "help()"), "{f}: {nodes:?}");
    }
}

#[test]
fn a_specialization_that_does_not_parse_makes_no_node() {
    // An unknown macro before the return type would name the node after the macro or the type.
    let h = "template <> M Packet4f padd<Packet4f>(int a) { return a; }\ntemplate <> M int padd<int>(int a) { return a; }\ntemplate <> M Packet4f* pset<Packet4f>(int a) { return 0; }\ntemplate <> M void pst<Packet4f>(int a) { }\ntemplate <> int __device__ late<int>() { return 0; }\n";
    let (nodes, _) = graph(&[("a.hpp", h)]);
    assert!(!nodes.iter().any(|n| n.ends_with(">()")), "{nodes:?}");
}

#[test]
fn a_specialization_written_twice_is_one_node() {
    let h = "void a() {}\nvoid b() {}\n#ifdef X\ntemplate <> void f<int>(int) { a(); }\n#else\ntemplate <> void f<int>(int) { b(); }\n#endif\n";
    let (nodes, edges) = raw(&[("a.hpp", h)]);
    assert_eq!(
        nodes.iter().filter(|n| n.1 == "f<int>()").count(),
        1,
        "{nodes:?}"
    );
    assert_eq!(
        edges.iter().filter(|e| e.1 == "calls").count(),
        2,
        "{edges:?}"
    );
}

#[test]
fn a_specialization_keeps_its_id_from_a_later_name() {
    let h = "template <> void f<int>() {}\nstruct Box {};\nvoid f_int_spec(Box b) {}\n";
    let (nodes, _) = raw(&[("a.cpp", h)]);
    let id = |label: &str| nodes.iter().find(|n| n.1 == label).map(|n| &n.0);
    let (spec, later) = (id("f<int>()"), id("f_int_spec()"));
    assert!(
        spec.is_some() && later.is_some() && spec != later,
        "{nodes:?}"
    );
}

/// The `calls` of `files`, as `caller -> target`.
fn calls(files: &[(&str, &str)]) -> Vec<String> {
    (graph(files).1.iter())
        .filter(|(_, r, _)| r == "calls")
        .map(|(s, _, t)| format!("{s} -> {t}"))
        .collect()
}

/// #870: `ns::f()` binds the function of that namespace in another file (upstream 0.9.133
/// `test_cpp_member_call_by_receiver_type.py`, `test_cross_file_namespace_qualified_call_*`).
#[test]
fn a_namespace_qualified_call_binds_across_files() {
    // A twin in another namespace, before or after, in the caller's file too.
    let lib = ("lib.cpp", "namespace util { void helper() {} }\n");
    let twin = "namespace misc { void helper() {} }\n";
    let to = |files: &[(&str, &str)]| -> Vec<(String, String)> {
        (raw(files).1.into_iter())
            .filter(|(_, r, _)| r == "calls")
            .map(|(s, _, t)| (s, t))
            .collect()
    };
    let hit = [("main_cpp_run".to_string(), "lib_cpp_helper".to_string())];
    let run = "void run() { util::helper(); }\n";
    assert_eq!(to(&[lib, ("main.cpp", run)]), hit);
    assert_eq!(to(&[lib, ("main.cpp", run), ("oth.cpp", twin)]), hit);
    assert_eq!(to(&[lib, ("main.cpp", &format!("{twin}{run}"))]), hit);
    // From inside a namespace, by a global name, and a definition outside its namespace block.
    let app = "namespace app { void run() { ::util::helper(); } void go() { util::helper(); } }\n";
    assert_eq!(
        calls(&[lib, ("main.cpp", app)]),
        ["go() -> helper()", "run() -> helper()"]
    );
    let split = [
        ("u.h", "namespace util { void helper(); }\n"),
        ("u.cpp", "#include \"u.h\"\nvoid util::helper() {}\n"),
        ("main.cpp", run),
        ("oth.cpp", twin),
    ];
    assert_eq!(calls(&split), ["run() -> util.helper()"]);
}

#[test]
fn a_namespace_qualified_call_is_not_guessed() {
    let calls = |a: &str, b: &str| calls(&[("a.cpp", a), ("b.cpp", b), ("c.cpp", "int z;\n")]);
    let run = "void run() { util::helper(); }\n";
    for (lib, main) in [
        // Another namespace, a nearer `util` without the name, two definitions.
        ("namespace misc { void helper() {} }\n", run),
        (
            "namespace util { void helper() {} }\nnamespace app { namespace util { int other() {} } }\n",
            "namespace app { void run() { util::helper(); } }\n",
        ),
        // A `static` function of another file.
        ("namespace util { static void helper() {} }\n", run),
        // A receiver, not a namespace.
        (
            "namespace util { void helper() {} }\n",
            "template <class T> void run(T util) { util.helper(); }\n",
        ),
    ] {
        assert_eq!(calls(lib, main), [""; 0], "{lib}{main}");
    }
    let twice = "namespace util { void helper() {} }\n";
    let got = graph(&[("a.cpp", twice), ("b.cpp", twice), ("c.cpp", run)]).1;
    assert!(got.iter().all(|(_, r, _)| r != "calls"), "{got:?}");
}

/// #870: the namespace is one that the caller's file sees.
#[test]
fn a_namespace_qualified_call_needs_a_visible_namespace() {
    let ah = "namespace a { namespace detail { inline void f() {} } class X { void k(); }; }\n";
    let other = ("other.cpp", "namespace detail { void f() {} }\n");
    for main in [
        "#include \"a.h\"\nusing namespace a;\nvoid run() { detail::f(); }\n",
        "#include \"a.h\"\nusing namespace a;\nvoid X::k() { detail::f(); }\n",
        "#include \"a.h\"\nvoid run() { using namespace a; detail::f(); }\n",
        "#include \"a.h\"\nvoid run() { a::detail::f(); }\n",
    ] {
        let calls = (raw(&[("a.h", ah), ("main.cpp", main), other]).1.into_iter())
            .filter(|(_, r, _)| r == "calls")
            .map(|(_, _, t)| t);
        assert_eq!(calls.collect::<Vec<_>>(), ["a_h_f"], "{main}");
    }
    let lib = "namespace fmt { void print(int) {} }\n";
    for main in [
        // A library outside the corpus, a local alias of a type.
        "#include <fmt/core.h>\nvoid run() { fmt::print(1); }\n",
        "struct log2 { static void w(); };\nvoid run() { using fmt = log2; fmt::print(1); }\n",
        "#include \"a.h\"\nvoid run() { fmt::print(1); }\n",
    ] {
        let files = [("a.h", ah), ("main.cpp", main), ("tests/fake.cpp", lib)];
        assert_eq!(calls(&files), [""; 0], "{main}");
    }
    // The header is named from the root of the corpus.
    let files = [
        ("util/u.h", "namespace util { void helper(); }\n"),
        (
            "util/u.cpp",
            "#include \"util/u.h\"\nvoid util::helper() {}\n",
        ),
        (
            "src/main.cpp",
            "#include \"util/u.h\"\nvoid run() { util::helper(); }\n",
        ),
    ];
    assert_eq!(calls(&files), ["run() -> util.helper()"]);
}

/// #870: upstream 0.9.133 `test_cpp_constructor_initializer_calls.py` (#6131).
#[test]
fn an_initializer_list_call_belongs_to_the_constructor() {
    let free = "int f() { return 0; }\nint g() { return 0; }\nint h() { return 0; }\n";
    for (code, want) in [
        (
            "struct Base { Base(int) {} };\nstruct A : Base { A() : Base(f()), v(g()) { h(); } int v; };\n",
            &["A.A() -> f()", "A.A() -> g()", "A.A() -> h()"][..],
        ),
        ("struct B { B(int); B() : B(f()) {} };\n", &["B.B() -> f()"]),
        ("struct C { C() : w{f()} {} int w; };\n", &["C.C() -> f()"]),
        (
            "struct F { F() : v([] { return f(); }()) {} int v; };\n",
            &["F.F() -> f()"],
        ),
        (
            "struct G { G(); int v; };\nG::G() : v(f()) {}\n",
            &["G::G() -> f()"],
        ),
        (
            "template <class U> struct Box { Box(); int q; };\ntemplate <class U> Box<U>::Box() : q(f()) {}\n",
            &["Box::Box() -> f()"],
        ),
        // A function-try-block: the list, the body and the handler.
        (
            "struct H { H(); int v; };\nH::H() try : v(f()) { g(); } catch (...) { h(); }\n",
            &["H::H() -> f()", "H::H() -> g()", "H::H() -> h()"],
        ),
        (
            "struct E { E() : v(own()) {} int own(); int v; };\n",
            &["E.E() -> E.own()"],
        ),
        // A parameter, a lambda parameter, an init-capture and a member are no function.
        ("struct P { P(int (*f)()) : v(f()) {} int v; };\n", &[]),
        (
            "struct P { P() : v([](auto f) { return f(); }(1)) {} int v; };\n",
            &[],
        ),
        (
            "struct P { P() : v([f = 3] { return f(); }()) {} int v; };\n",
            &[],
        ),
        ("struct P { P() : f(2) {} int f; };\n", &[]),
        // A local of the body hides nothing in the list.
        (
            "struct P { P() : v(f()) { auto f = 1; auto g = [] { return 0; }; v = g(); } int v; };\n",
            &["P.P() -> f()"],
        ),
    ] {
        assert_eq!(
            calls(&[("a.cpp", &format!("{free}{code}"))]),
            want,
            "{code}"
        );
    }
    let helper = (
        "helper.hpp",
        "class Helper { public: int make(); };\nclass Other { public: int make(); };\n",
    );
    let user = "#include \"helper.hpp\"\nstruct D { D(Helper& h) : v(h.make()) {} int v; };\n";
    assert_eq!(
        calls(&[helper, ("a.cpp", user)]),
        ["D.D() -> Helper.make()"]
    );
}

/// #870: upstream 0.9.133 `test_arduino_ino_extraction.py` (#6134).
#[test]
fn an_arduino_sketch_is_cpp() {
    assert!(crate::detect::SUPPORTED_EXTENSIONS.contains(&".ino"));
    let (nodes, edges) = graph(&[
        ("blink.h", "void blink(int pin);\n"),
        (
            "blink.cpp",
            "#include \"blink.h\"\nvoid blink(int pin) {}\n",
        ),
        (
            "sketch.ino",
            "#include \"blink.h\"\nvoid setup() {\n  blink(13);\n}\nvoid loop() {}\n",
        ),
    ]);
    assert!(nodes.contains("loop()"), "{nodes:?}");
    assert!(has(&edges, "sketch.ino", "imports", "blink.h"), "{edges:?}");
    assert!(has(&edges, "setup()", "calls", "blink()"), "{edges:?}");
}

#[test]
fn test_a_class_template_specialization_is_a_type_of_its_own_932() {
    let (nodes, edges) = crate::extract::tests::util::resolve_src(&[(
        "a.cpp",
        "class Dep {};\ntemplate <class T> class Box { public: void put(T t) {} };\ntemplate <> class Box< int > : public Dep { public: Box() {} void put(int t) { only(); } void only() {} int size_; void later(); };\ntemplate <class T> class Box<T*> { public: void ptr() {} };\nvoid Box<int>::later() { only(); }\nclass User { Box<int> f_; void go() { f_.only(); } };\n",
    )]);
    for label in ["Box", "Box<int>", "Box<T*>"] {
        assert!(
            nodes.contains(&["a.cpp".to_string(), label.to_string()]),
            "{label}: {nodes:?}"
        );
    }
    let has = |s: &str, r: &str, t: &str| {
        edges.contains(&[format!("a.cpp:{s}"), r.to_string(), format!("a.cpp:{t}")])
    };
    for [s, r, t] in [
        ["Box", "method", "Box.put()"],
        ["Box<int>", "inherits", "Dep"],
        ["Box<int>", "contains", "Box<int>.Box()"],
        ["Box<int>", "method", "Box<int>.put()"],
        ["Box<int>", "method", "Box<int>.only()"],
        ["Box<int>", "method", "Box<int>.later()"],
        ["Box<int>", "defines", "size_"],
        ["Box<T*>", "method", "Box<T*>.ptr()"],
        ["Box<int>.put()", "calls", "Box<int>.only()"],
        ["Box<int>.later()", "calls", "Box<int>.only()"],
        ["User.go()", "calls", "Box<int>.only()"],
    ] {
        assert!(has(s, r, t), "{s} {r} {t}; got {edges:#?}");
    }
    let of_box = edges.iter().filter(|e| e[0] == "a.cpp:Box");
    assert_eq!(of_box.count(), 1, "{edges:#?}");
}

#[test]
fn test_an_out_of_line_member_of_a_specialization_in_a_header_932() {
    let methods = |header: &str, head: &str| -> Vec<String> {
        let def = format!("#include \"box.h\"\n{head}void Box<int>::put(int t) {{}}\n");
        let (_, edges) =
            crate::extract::tests::util::resolve_src(&[("box.h", header), ("box.cpp", &def)]);
        (edges.iter())
            .filter(|e| e[1] == "method")
            .map(|e| format!("{} {}", e[0], e[2]))
            .collect()
    };
    let primary = "template <class T> class Box { public: void put(T t); };\n";
    assert_eq!(
        methods(
            &format!("{primary}template <> class Box<int> {{ public: void put(int t); }};\n"),
            ""
        ),
        [
            "box.h:Box box.h:Box.put()",
            "box.h:Box<int> box.h:Box<int>.put()"
        ]
    );
    // A member specialization of the primary.
    assert_eq!(
        methods(primary, "template <> "),
        ["box.h:Box box.cpp:Box.put()", "box.h:Box box.h:Box.put()"]
    );
}

/// The `calls` and `inherits` edges of `files`, without the paths.
fn calls_of(files: &[(&str, &str)]) -> Vec<String> {
    let (_, edges) = crate::extract::tests::util::resolve_src(files);
    let name = |s: &str| s.split_once(':').map_or(s, |p| p.1).to_string();
    let edges = edges
        .iter()
        .filter(|e| e[1] == "calls" || e[1] == "inherits");
    let mut out: Vec<String> = edges
        .map(|e| format!("{} {} {}", name(&e[0]), e[1], name(&e[2])))
        .collect();
    out.sort();
    out
}

#[test]
fn test_a_member_specialization_keeps_its_callers_932() {
    assert_eq!(
        calls_of(&[
            (
                "m.h",
                "template <class T> class Matrix { public:\n void fill(T v);\n T sum() const;\n};\n"
            ),
            (
                "m.cpp",
                "#include \"m.h\"\ntemplate <> void Matrix<float>::fill(float v) { }\ntemplate <> float Matrix<float>::sum() const { return 1; }\ntemplate <> void Matrix<double>::fill(double v) { }\n"
            ),
            (
                "use.cpp",
                "#include \"m.h\"\nfloat run() { Matrix<float> m; m.fill(1.f); return m.sum(); }\nstruct H { Matrix<double> m_; void go() { m_.fill(2.0); } };\n"
            ),
        ]),
        [
            "H.go() calls Matrix.fill()",
            "run() calls Matrix.fill()",
            "run() calls Matrix.sum()"
        ]
    );
}

#[test]
fn test_a_receiver_typed_as_a_specialization_of_a_header_932() {
    let head = "namespace n { struct K {}; }\ntemplate <class T> struct Enc { void mem() {} };\ntemplate <> struct Enc<int> { void mem() {} void aux() {} };\ntemplate <> struct Enc<n::K> { void mem() {} void ns() {} };\ntemplate <class T> struct Enc<T*> { void mem() {} };\ntemplate <> struct Enc<long> { void out(); };\n";
    let body = "void b(Enc< int >& e) { e.mem(); e.aux(); }\nstruct Hold { Enc<n::K> e_; void go() { e_.mem(); e_.ns(); } };\nusing namespace n;\nvoid c() { Enc<K> e; e.mem(); }\nvoid d(Enc<char> e) { e.mem(); }\nvoid p(Enc<char*> e) { e.mem(); }\nusing EI = Enc<int>;\nvoid a() { EI e; e.aux(); }\nvoid o(Enc<long>* e) { e->out(); }\nvoid s() { Enc<n::K>::ns(); }\nstruct Der : Enc<n::K> { void z() { mem(); ns(); } };\n";
    let want = [
        "Der inherits Enc<n::K>",
        "Der.z() calls Enc<n::K>.mem()",
        "Der.z() calls Enc<n::K>.ns()",
        "Hold.go() calls Enc<n::K>.mem()",
        "Hold.go() calls Enc<n::K>.ns()",
        "a() calls Enc<int>.aux()",
        "b() calls Enc<int>.aux()",
        "b() calls Enc<int>.mem()",
        "c() calls Enc<n::K>.mem()",
        "d() calls Enc.mem()",
        "o() calls Enc<long>.out()",
        "s() calls Enc<n::K>.ns()",
    ];
    let include = |s: &str| format!("#include \"enc.h\"\n{s}");
    let out = include("void Enc<long>::out() {}\n");
    let two = [
        ("enc.h", head),
        ("enc.cpp", &out),
        ("use.cpp", &include(body)),
    ];
    assert_eq!(calls_of(&two), want);
    assert_eq!(calls_of(&[("a.cpp", &format!("{head}{body}"))]), want);
}

#[test]
fn test_an_out_of_line_constructor_of_a_specialization_932() {
    let (_, edges) = crate::extract::tests::util::resolve_src(&[
        (
            "b.h",
            "template <class T> class Box {};\ntemplate <> class Box<int> { public: Box(); ~Box(); };\n",
        ),
        (
            "b.cpp",
            "#include \"b.h\"\nBox<int>::Box() {}\nBox<int>::~Box() {}\n",
        ),
    ]);
    for name in ["Box", "~Box"] {
        let to = format!("b.cpp:Box<int>::{name}()");
        let of: Vec<_> = (edges.iter())
            .filter(|e| e[0] == "b.h:Box<int>" && e[2] == to)
            .map(|e| e[1].as_str())
            .collect();
        assert_eq!(of, ["contains"], "{name}: {edges:?}");
    }
}

/// The scope of a `using` in a function is `f:` and its id: a path in a namespace `f` is not one.
#[test]
fn a_using_in_a_namespace_named_f() {
    let run =
        "class Q { public: void run(); };\nnamespace f { namespace detail { void run(); } }\n";
    let run_def = "#include \"a.h\"\nvoid Q::run() {}\nvoid f::detail::run() {}\n";
    let helper = "namespace f { namespace lib { namespace util { inline void helper() {} } } }\n";
    let sock = "namespace impl { struct Sock { int s; }; }\nnamespace f { namespace api { using impl::Sock; } }\n";
    for (a, c, body, edge) in [
        (
            run,
            run_def,
            "namespace f { namespace app { using namespace detail; void start() { run(); } } }\n",
            ("calls", "c_cpp_detail_run"),
        ),
        (
            run,
            run_def,
            "namespace f { namespace { using detail::run; void start() { run(); } } }\n",
            ("calls", "c_cpp_detail_run"),
        ),
        (
            helper,
            "namespace util { void helper() {} }\n",
            "namespace f { namespace app { using namespace lib; void start() { util::helper(); } } }\n",
            ("calls", "a_h_helper"),
        ),
        (
            sock,
            "namespace other { struct Sock { int s; }; }\n",
            "void start(f::api::Sock* s) {}\n",
            ("references", "a_h_sock"),
        ),
    ] {
        for ns in ["g", "f"] {
            let named = |s: &str| {
                s.replace("namespace f ", &format!("namespace {ns} "))
                    .replace("f::", &format!("{ns}::"))
            };
            let b = named(&format!("#include \"a.h\"\n{body}"));
            let edges = raw(&[("a.h", &named(a)), ("c.cpp", &named(c)), ("b.cpp", &b)]).1;
            assert!(has_edge(&edges, edge), "{b}{edges:?}");
        }
    }
    fn has_edge(edges: &[(String, String, String)], (rel, to): (&str, &str)) -> bool {
        let of = |e: &&(String, String, String)| e.0 == "b_cpp_start" && e.1 == rel;
        edges.iter().filter(of).map(|e| &*e.2).eq([to])
    }
}
