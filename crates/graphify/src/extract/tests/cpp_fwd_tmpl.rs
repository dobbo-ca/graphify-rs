//! graphify-rs-0gc.31 (B31) and 0gc.33 (B33), D-150. Upstream 0.9.126
//! `tests/test_cpp_forward_declarations.py` and `tests/test_cpp_template_members.py`.

use std::collections::BTreeSet;

use crate::extract::{file_from_bytes, resolve};

type Raw = (Vec<(String, String)>, Vec<(String, String, String)>);

/// `(id, label)` of every node and `(source label, relation, target label)` of every edge.
fn run(files: &[(&str, &str)]) -> Raw {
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
    (
        ext.nodes
            .iter()
            .map(|n| (n.id.to_string(), n.label.to_string()))
            .collect(),
        ext.edges
            .iter()
            .map(|e| (label(&e.source), e.relation.to_string(), label(&e.target)))
            .collect(),
    )
}

fn count(nodes: &[(String, String)], label: &str) -> usize {
    nodes.iter().filter(|(_, l)| l == label).count()
}

fn calls(edges: &[(String, String, String)], from: &str) -> BTreeSet<String> {
    edges
        .iter()
        .filter(|(s, r, _)| s == from && r == "calls")
        .map(|(_, _, t)| t.clone())
        .collect()
}

fn set(v: &[&str]) -> BTreeSet<String> {
    v.iter().map(|s| s.to_string()).collect()
}

// B31

#[test]
fn forward_declaration_folds_into_included_definition() {
    let (nodes, edges) = run(&[
        ("forward.hpp", "namespace api { class Service; }\n"),
        ("bridge.hpp", "#include \"forward.hpp\"\n"),
        (
            "service.hpp",
            "#include \"bridge.hpp\"\nnamespace api {\nclass Service {\npublic:\n  void Run() {}\n};\n}\n",
        ),
        (
            "use.cpp",
            "#include \"service.hpp\"\nvoid Use(api::Service& s) {\n  s.Run();\n}\n",
        ),
    ]);
    assert_eq!(count(&nodes, "Service"), 1, "{nodes:?}");
    assert_eq!(calls(&edges, "Use()"), set(&["Service.Run()"]), "{edges:?}");
}

#[test]
fn forward_declaration_folds_when_it_includes_the_definition() {
    let (nodes, _) = run(&[
        (
            "service.hpp",
            "namespace api {\nclass Service {\npublic:\n  void Run() {}\n};\n}\n",
        ),
        (
            "fwd.hpp",
            "#include \"service.hpp\"\nnamespace api {\nclass Service;\n}\n",
        ),
    ]);
    assert_eq!(count(&nodes, "Service"), 1, "{nodes:?}");
}

#[test]
fn one_class_id_under_two_namespaces_never_folds() {
    for fwd in [
        "class Service;\nnamespace api {\nclass Service {\npublic:\n  void Run() {}\n};\n}\n",
        "namespace a {\nclass Service;\n}\nnamespace b {\nclass Service;\n}\n",
    ] {
        let (nodes, edges) = run(&[
            ("forward.hpp", fwd),
            (
                "service.hpp",
                "#include \"forward.hpp\"\nnamespace a {\nclass Service {};\n}\nclass Service {};\n",
            ),
        ]);
        let before = count(&nodes, "Service");
        assert!(before >= 2, "{fwd}: {nodes:?} {edges:?}");
        assert!(
            edges
                .iter()
                .any(|(s, r, t)| s == "Service" && r == "method" && t == "Service.Run()")
                || !fwd.contains("Run"),
            "{fwd}: {edges:?}"
        );
    }
}

#[test]
fn unproven_forward_declarations_stay_separate() {
    let cases: Vec<(Vec<(&str, &str)>, usize)> = vec![
        // No include between the two files.
        (
            vec![
                ("forward.hpp", "class Service;\n"),
                ("service.hpp", "class Service {};\n"),
            ],
            2,
        ),
        // Different namespace.
        (
            vec![
                ("forward.hpp", "namespace other { class Service; }\n"),
                (
                    "service.hpp",
                    "#include \"forward.hpp\"\nnamespace api { class Service {}; }\n",
                ),
            ],
            2,
        ),
        // Two reachable definitions.
        (
            vec![
                ("forward.hpp", "class Service;\n"),
                ("a.hpp", "#include \"forward.hpp\"\nclass Service {};\n"),
                ("b.hpp", "#include \"forward.hpp\"\nclass Service {};\n"),
            ],
            3,
        ),
    ];
    let mut cases = cases;
    cases.extend([
        // The only include is under a conditional.
        (
            vec![
                ("forward.hpp", "class Service;\n"),
                (
                    "service.hpp",
                    "#ifdef FEATURE\n#include \"forward.hpp\"\n#endif\nclass Service {};\n",
                ),
            ],
            2,
        ),
        // The forward is under a conditional that is no include guard.
        (
            vec![
                ("forward.hpp", "#ifdef FEATURE\nclass Service;\n#endif\n"),
                (
                    "service.hpp",
                    "#include \"forward.hpp\"\nclass Service {};\n",
                ),
            ],
            2,
        ),
        // A template is no plain class.
        (
            vec![
                ("forward.hpp", "template<class T> class Service;\n"),
                (
                    "service.hpp",
                    "#include \"forward.hpp\"\ntemplate<class T> class Service {};\n",
                ),
            ],
            2,
        ),
    ]);
    for (files, want) in cases {
        let (nodes, _) = run(&files);
        assert_eq!(count(&nodes, "Service"), want, "{files:?} {nodes:?}");
    }
}

#[test]
fn include_guarded_forward_declaration_folds() {
    let (nodes, _) = run(&[
        (
            "forward.hpp",
            "#ifndef FORWARD_HPP\n#define FORWARD_HPP\nclass Service;\n#endif\n",
        ),
        (
            "service.hpp",
            "#ifndef SERVICE_HPP\n#define SERVICE_HPP\n#include \"forward.hpp\"\nclass Service {};\n#endif\n",
        ),
    ]);
    assert_eq!(count(&nodes, "Service"), 1, "{nodes:?}");
}

// B33

#[test]
fn template_members_in_a_class_body_are_methods() {
    let (nodes, edges) = run(&[(
        "worker.cpp",
        "struct Worker {\n  template<class T> void Tick();\n  template<class T> T& Get();\n  template<class T> void Inline() { Tick<T>(); }\n};\ntemplate<class T> void Worker::Tick() {}\ntemplate<class T> T& Worker::Get() { static T value; return value; }\nvoid Run(Worker& w) { w.Tick<int>(); }\n",
    )]);
    for m in ["Worker.Tick()", "Worker.Get()", "Worker.Inline()"] {
        assert_eq!(count(&nodes, m), 1, "{m}: {nodes:?}");
    }
    assert_eq!(calls(&edges, "Run()"), set(&["Worker.Tick()"]), "{edges:?}");
    assert_eq!(
        calls(&edges, "Worker.Inline()"),
        set(&["Worker.Tick()"]),
        "{edges:?}"
    );
}

#[test]
fn explicit_template_member_calls_use_the_known_owner() {
    for expr in [
        "w.Tick<int>()",
        "w.template Tick<int>()",
        "w.Tick<Pair<int, Pair<float, double>>>()",
        "p->Tick<int>()",
        "client.worker.Tick<int>()",
        "Worker::Tick<int>()",
    ] {
        let use_cpp = format!(
            "#include \"worker.hpp\"\nvoid Run(Worker& w, Worker* p, Client& client) {{\n  {expr};\n}}\n"
        );
        let (_, edges) = run(&[
            (
                "worker.hpp",
                "struct Worker { template<class T> static void Tick() {} };\nstruct Client { Worker worker; };\n",
            ),
            ("use.cpp", &use_cpp),
        ]);
        assert_eq!(
            calls(&edges, "Run()"),
            set(&["Worker.Tick()"]),
            "{expr}: {edges:?}"
        );
    }
}

#[test]
fn unknown_template_receiver_never_binds_by_member_name() {
    for tail in [
        "void Run() { unknown.Tick<int>(); }",
        "void Run(int& w) { w.Tick<int>(); }",
        "struct Empty {}; void Run(Empty& w) { w.Tick<int>(); }",
    ] {
        let src = format!(
            "struct Worker {{\n  template<class T> void Tick() {{}}\n}};\ntemplate<class T> void Tick() {{}}\n{tail}\n"
        );
        let (_, edges) = run(&[("use.cpp", &src)]);
        assert!(calls(&edges, "Run()").is_empty(), "{tail}: {edges:?}");
    }
}

#[test]
fn dependent_receivers_never_bind() {
    for tail in [
        "template<class T> void Run() { T::template Tick<int>(); }",
        "template<class T> void Run(T& x) { x.template Tick<int>(); }",
        "template<class T> void Run(T* x) { x->template Tick<int>(); }",
        "template<class T> struct Holder { T item; void Run() { item.template Tick<int>(); } };",
        "void Run() { auto w = GetWorker(); w.Tick<int>(); }",
    ] {
        let src = format!(
            "struct T {{\n  template<class U> void Tick() {{}}\n}};\nstruct Worker {{\n  template<class U> void Tick() {{}}\n}};\nWorker GetWorker();\n{tail}\n"
        );
        let (_, edges) = run(&[("use.cpp", &src)]);
        assert!(
            edges
                .iter()
                .all(|(_, r, t)| r != "calls" || !t.ends_with(".Tick()")),
            "{tail}: {edges:?}"
        );
    }
}
