//! graphify-rs-0gc.13 acceptance (c105/cppchain, d99/cpprecv 1-3) and #370: receivers typed
//! through aliases, inherited methods and forward-declared pointees (c105/cppalias, cppinh, cppfwdptr).

use std::collections::BTreeSet;

use crate::extract::{file_from_bytes, resolve};

fn edges(files: &[(&str, &str)]) -> BTreeSet<(String, String, String)> {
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
    ext.edges
        .iter()
        .filter(|e| e.relation.to_string() == "calls")
        .map(|e| (label(&e.source), "calls".to_string(), label(&e.target)))
        .collect()
}

fn has(e: &BTreeSet<(String, String, String)>, s: &str, t: &str) -> bool {
    e.contains(&(s.to_string(), "calls".to_string(), t.to_string()))
}

#[test]
fn cppchain_acceptance() {
    let e = edges(&[
        (
            "types.hpp",
            "#include <memory>\nstruct Direct { void Execute() {} };\nstruct Smart { void Execute() {} };\nstruct ValueClient { Direct actions; };\nstruct SmartClient { std::unique_ptr<Smart> actions; };\n",
        ),
        (
            "use.cpp",
            "#include \"types.hpp\"\nvoid A(ValueClient& x) { x.actions.Execute(); }\nvoid B(SmartClient& x) { x.actions->Execute(); }\nvoid C(Direct& d) { d.Execute(); }\n",
        ),
    ]);
    assert!(has(&e, "A()", "Direct.Execute()"), "{e:?}");
    assert!(has(&e, "B()", "Smart.Execute()"), "{e:?}");
    assert!(has(&e, "C()", "Direct.Execute()"), "{e:?}");
    assert!(!has(&e, "A()", "Smart.Execute()"), "{e:?}");
}

#[test]
fn cpprecv_acceptance() {
    let e = edges(&[(
        "a.cpp",
        "class Base {\npublic:\n    virtual void draw() {}\n};\nclass Other {\npublic:\n    void draw() {}\n};\nclass Holder {\n    Base inner;\npublic:\n    void use() { inner.draw(); }\n};\nvoid render(Base* b) { b->draw(); }\nvoid render2(const Base& T) { T.draw(); }\n",
    )]);
    for s in ["Holder.use()", "render()", "render2()"] {
        assert!(has(&e, s, "Base.draw()"), "{s}: {e:?}");
        assert!(!has(&e, s, "Other.draw()"), "{s}: {e:?}");
    }
    let e = edges(&[(
        "a.cpp",
        "class Base {\npublic:\n    void draw() {}\n};\nclass Other {\npublic:\n    void draw() {}\n};\nvoid local() { Base b; b.draw(); }\n",
    )]);
    assert!(has(&e, "local()", "Base.draw()"), "{e:?}");
    assert!(!has(&e, "local()", "Other.draw()"), "{e:?}");
    let e = edges(&[(
        "a.cpp",
        "#include <vector>\nclass Base {\npublic:\n    void draw() {}\n};\nvoid render(std::vector<int>& v) { v.push_back(1); }\nvoid render2(Base* b) { b->draw(); }\nclass Ext;\nvoid render3(Ext* e) { e->draw(); }\n",
    )]);
    assert!(has(&e, "render2()", "Base.draw()"), "{e:?}");
    assert!(!has(&e, "render3()", "Base.draw()"), "{e:?}");
    assert!(!has(&e, "render()", "Base.draw()"), "{e:?}");
}

#[test]
fn cppalias_receiver() {
    let e = edges(&[
        (
            "types.hpp",
            "namespace app { struct Worker { void Work(); }; struct Other { void Work(); }; using Alias = Worker; }\n",
        ),
        (
            "use.cpp",
            "#include \"types.hpp\"\nvoid Run(app::Alias& x) { x.Work(); }\nvoid Plain(app::Other& o) { o.Work(); }\n",
        ),
    ]);
    assert!(has(&e, "Run()", "Worker.Work()"), "{e:?}");
    assert!(!has(&e, "Run()", "Other.Work()"), "{e:?}");
    assert!(has(&e, "Plain()", "Other.Work()"), "{e:?}");
}

#[test]
fn typedef_alias_receiver() {
    let e = edges(&[(
        "a.cpp",
        "struct Worker { void Work(); };\nstruct Other { void Work(); };\ntypedef Worker W;\nvoid Run(W* x) { x->Work(); }\n",
    )]);
    assert!(has(&e, "Run()", "Worker.Work()"), "{e:?}");
    assert!(!has(&e, "Run()", "Other.Work()"), "{e:?}");
}

#[test]
fn ambiguous_alias_fails_closed() {
    let e = edges(&[(
        "a.cpp",
        "struct Worker { void Work(); };\nstruct Other { void Work(); };\nusing A = Worker;\nusing A = Other;\nvoid Run(A& x) { x.Work(); }\n",
    )]);
    assert!(!has(&e, "Run()", "Worker.Work()"), "{e:?}");
    assert!(!has(&e, "Run()", "Other.Work()"), "{e:?}");
}

#[test]
fn cppinh_receiver() {
    let e = edges(&[
        (
            "types.hpp",
            "struct Base { void Work(); };\nstruct Derived : Base { };\nstruct Other { void Work(); };\n",
        ),
        (
            "use.cpp",
            "#include \"types.hpp\"\nvoid Run(Derived& d) { d.Work(); }\n",
        ),
    ]);
    assert!(has(&e, "Run()", "Base.Work()"), "{e:?}");
    assert!(!has(&e, "Run()", "Other.Work()"), "{e:?}");
}

#[test]
fn inherited_method_with_two_bases_fails_closed() {
    let e = edges(&[(
        "a.cpp",
        "struct B1 { void Work(); };\nstruct B2 { void Work(); };\nstruct D : B1, B2 { };\nvoid Run(D& d) { d.Work(); }\n",
    )]);
    assert!(!has(&e, "Run()", "B1.Work()"), "{e:?}");
    assert!(!has(&e, "Run()", "B2.Work()"), "{e:?}");
}

#[test]
fn cppfwdptr_receiver() {
    let e = edges(&[
        (
            "worker.hpp",
            "struct Worker { void Run(); };\nstruct Other { void Run(); };\n",
        ),
        (
            "client.hpp",
            "struct Worker; struct Client { Worker* worker; };\n",
        ),
        (
            "use.cpp",
            "#include \"client.hpp\"\n#include \"worker.hpp\"\nvoid Tick(Client& c) { c.worker->Run(); }\n",
        ),
    ]);
    assert!(has(&e, "Tick()", "Worker.Run()"), "{e:?}");
    assert!(!has(&e, "Tick()", "Other.Run()"), "{e:?}");
}

// Upstream test_namespace_alias_receiver: each spelling of an alias types the receiver.
#[test]
fn alias_spellings_type_the_receiver() {
    for (decl, ty, expr) in [
        ("using Alias = Worker;", "Alias&", "x.Work()"),
        ("typedef Worker Alias;", "Alias&", "x.Work()"),
        ("using Alias = Worker*;", "Alias", "x->Work()"),
        ("typedef Worker* Alias;", "Alias", "x->Work()"),
        (
            "using First = Worker;\nusing Alias = First;",
            "Alias&",
            "x.Work()",
        ),
        (
            "using Alias = std::unique_ptr<Worker>;",
            "Alias&",
            "x->Work()",
        ),
    ] {
        let src = format!(
            "struct Worker {{ void Work(); }};\nstruct Other {{ void Work(); }};\n{decl}\nvoid Run({ty} x) {{\n  {expr};\n}}\n"
        );
        let e = edges(&[("a.cpp", &src)]);
        assert!(has(&e, "Run()", "Worker.Work()"), "{decl}: {e:?}");
        assert!(!has(&e, "Run()", "Other.Work()"), "{decl}: {e:?}");
    }
}

#[test]
fn alias_does_not_guess() {
    for decl in [
        "using Alias = Missing;",
        "using Alias = Alias;",
        "using Alias = Other;\nusing Other = Alias;",
        "template <class T> using Alias = T;",
        "using Alias = Worker;\nusing Alias = Second;",
    ] {
        let src = format!(
            "struct Worker {{ void Work(); }};\nstruct Second {{ void Work(); }};\n{decl}\nvoid Run(Alias& x) {{\n  x.Work();\n}}\n"
        );
        let e = edges(&[("a.cpp", &src)]);
        assert!(e.is_empty(), "{decl}: {e:?}");
    }
}

#[test]
fn alias_types_a_field_and_a_chain() {
    let e = edges(&[(
        "a.cpp",
        "struct Worker { void Work(); };\nusing Alias = Worker;\nstruct Owner {\n  Alias item;\n  void Run() { item.Work(); }\n};\nvoid Go(Owner& o) { o.item.Work(); }\n",
    )]);
    assert!(has(&e, "Owner.Run()", "Worker.Work()"), "{e:?}");
    assert!(has(&e, "Go()", "Worker.Work()"), "{e:?}");
}

#[test]
fn inherited_method_through_a_chain_and_one_candidate_of_two_bases() {
    let e = edges(&[(
        "a.cpp",
        "struct Base { void Work(); };\nstruct Mid : Base {};\nstruct Derived : Mid {};\nstruct R { void Other(); };\nstruct Two : Base, R {};\nvoid A(Derived& x) { x.Work(); }\nvoid B(Two& x) { x.Work(); }\n",
    )]);
    assert!(has(&e, "A()", "Base.Work()"), "{e:?}");
    assert!(has(&e, "B()", "Base.Work()"), "{e:?}");
}

#[test]
fn derived_declaration_or_unknown_base_blocks_the_base_method() {
    let e = edges(&[(
        "a.cpp",
        "struct Base { void Work(); };\nstruct Hid : Base { int Work; };\nstruct Ext : Base, Missing {};\nstruct L { void Work(); };\nstruct Dia1 : Base {};\nstruct Dia2 : Base {};\nstruct Dia : Dia1, Dia2 {};\nvoid A(Hid& x) { x.Work(); }\nvoid B(Ext& x) { x.Work(); }\nvoid C(Dia& x) { x.Work(); }\n",
    )]);
    assert!(e.is_empty(), "{e:?}");
}

#[test]
fn undefined_base_does_not_fall_back_to_a_receiver_named_like_a_file() {
    let e = edges(&[
        ("widget.hpp", "struct Widget : QWidget {};\n"),
        ("logger.hpp", "struct Logger { void show(); };\n"),
        (
            "use.cpp",
            "void Run(Widget& logger) {\n    logger.show();\n}\n",
        ),
    ]);
    assert!(e.is_empty(), "{e:?}");
}

#[test]
fn member_and_local_aliases_bind_nothing() {
    let e = edges(&[
        (
            "a.cpp",
            "struct Node { void Work(); };\nstruct MyList { using iterator = Node*; };\nvoid f(std::vector<int>::iterator it) { it->Work(); }\nvoid g() {\n    using Loc = Node;\n    Loc l;\n    l.Work();\n}\nvoid h(Loc& x) { x.Work(); }\n",
        ),
        (
            "b.cpp",
            "struct Node { void Work(); };\ntemplate <class T> struct Box { using type = T; };\nvoid k(type& x) { x.Work(); }\n",
        ),
    ]);
    assert!(!has(&e, "f()", "Node.Work()"), "{e:?}");
    assert!(!has(&e, "h()", "Node.Work()"), "{e:?}");
    assert!(!has(&e, "k()", "Node.Work()"), "{e:?}");
}

#[test]
fn scoped_alias_poisons_a_namespace_alias_of_the_same_name() {
    let e = edges(&[(
        "a.cpp",
        "struct Worker { void Work(); };\nstruct Other { void Work(); };\nusing A = Worker;\nvoid f() {\n    using A = Other;\n    A x;\n    x.Work();\n}\nstruct Bar {\n    using A = Other;\n    A self;\n    void Run() { self.Work(); }\n};\n",
    )]);
    assert!(!has(&e, "f()", "Worker.Work()"), "{e:?}");
    assert!(!has(&e, "Bar.Run()", "Worker.Work()"), "{e:?}");
}

#[test]
fn qualified_base_binds_inherited_method() {
    let e = edges(&[
        (
            "types.hpp",
            "namespace app { struct Base { void Work(); }; }\nstruct Derived : app::Base { };\n",
        ),
        (
            "use.cpp",
            "#include \"types.hpp\"\nvoid Run(Derived& d) { d.Work(); }\n",
        ),
    ]);
    assert!(has(&e, "Run()", "Base.Work()"), "{e:?}");
}

// D-174: inherited fields in a receiver chain (upstream test_inherited_methods_and_fields,
// test_inherited_this_and_implicit_fields, test_nearest_member_hides_a_base_member,
// test_unknown_derived_field_hides_the_base_field).
#[test]
fn inherited_field_in_a_chain() {
    let e = edges(&[(
        "a.cpp",
        "namespace app {\nstruct Actions { void Work(); };\nstruct Base { Actions actions; void Work(); };\nstruct Mid : Base {};\nstruct Derived : Mid {};\n}\nvoid Run(app::Derived& x) {\n  x.actions.Work();\n}\n",
    )]);
    assert!(has(&e, "Run()", "Actions.Work()"), "{e:?}");
    assert!(!has(&e, "Run()", "Base.Work()"), "{e:?}");
}

#[test]
fn inherited_field_in_a_method_and_through_a_qualified_base() {
    let e = edges(&[(
        "a.cpp",
        "namespace app { struct Actions { void Work(); }; struct Base { Actions actions; }; }\nstruct Plain : app::Base {};\nstruct Derived : Plain {};\nstruct Own : Base2 {\n  void Run() { actions.Work(); }\n  void Tick() { this->actions.Work(); }\n};\nstruct Base2 { app::Actions actions; };\nvoid Go(Derived& d) { d.actions.Work(); }\n",
    )]);
    for s in ["Own.Run()", "Own.Tick()", "Go()"] {
        assert!(has(&e, s, "Actions.Work()"), "{s}: {e:?}");
    }
}

#[test]
fn inherited_field_in_a_method_of_a_class_with_an_outside_base() {
    // `ext::Base` is not the corpus `Base`: the fields of `D` are unknown inside its methods.
    let e = edges(&[(
        "a.cpp",
        "struct Actions { void Work(); };\nstruct Base { Actions actions; };\nstruct D : ext::Base {\n  void Run();\n  void Tick() { this->actions.Work(); }\n  Actions own;\n  void Mine() { own.Work(); }\n};\nvoid D::Run() { actions.Work(); }\n",
    )]);
    for s in ["D.Run()", "D.Tick()"] {
        assert!(!has(&e, s, "Actions.Work()"), "{s}: {e:?}");
    }
    assert!(has(&e, "D.Mine()", "Actions.Work()"), "{e:?}");
}

#[test]
fn nearest_field_hides_a_base_field() {
    let e = edges(&[(
        "a.cpp",
        "struct First { void Work(); };\nstruct Second { void Work(); };\nstruct Base { First actions; };\nstruct Derived : Base { Second actions; };\nvoid Run(Derived& x) { x.actions.Work(); }\n",
    )]);
    assert!(has(&e, "Run()", "Second.Work()"), "{e:?}");
    assert!(!has(&e, "Run()", "First.Work()"), "{e:?}");
    let e = edges(&[(
        "a.cpp",
        "struct Actions { void Work(); };\nstruct Base { Actions actions; };\nstruct Derived : Base { Missing actions; };\nvoid Run(Derived& x) { x.actions.Work(); }\n",
    )]);
    assert!(e.is_empty(), "{e:?}");
}

#[test]
fn inherited_field_fails_closed() {
    // two bases with the field, a diamond, an unknown base, a method of that name in between
    let e = edges(&[(
        "a.cpp",
        "struct A1 { void Work(); };\nstruct A2 { void Work(); };\nstruct L { A1 actions; };\nstruct R { A2 actions; };\nstruct Two : L, R {};\nstruct Dia1 : L {};\nstruct Dia2 : L {};\nstruct Dia : Dia1, Dia2 {};\nstruct Ext : L, Missing {};\nstruct Mid : L { int actions(); };\nstruct Low : Mid {};\nvoid A(Two& x) { x.actions.Work(); }\nvoid B(Dia& x) { x.actions.Work(); }\nvoid C(Ext& x) { x.actions.Work(); }\nvoid D(Low& x) { x.actions.Work(); }\n",
    )]);
    assert!(e.is_empty(), "{e:?}");
    // a member of an anonymous union in the derived class hides the base field
    let e = edges(&[(
        "a.cpp",
        "struct First { void Work(); };\nstruct Second { void Work(); };\nstruct Base { First actions; };\nstruct Derived : Base {\n  union { Second actions; int k; };\n};\nvoid Run(Derived& x) { x.actions.Work(); }\n",
    )]);
    assert!(e.is_empty(), "{e:?}");
    // also when the member sits in a preprocessor block of the anonymous union
    let e = edges(&[(
        "a.cpp",
        "struct First { void Work(); };\nstruct Second { void Work(); };\nstruct Base { First actions; };\nstruct Derived : Base {\n  union {\n#ifdef X\n    Second actions;\n#endif\n    int k;\n  };\n};\nvoid Run(Derived& x) { x.actions.Work(); }\n",
    )]);
    assert!(e.is_empty(), "{e:?}");
}

/// A base that many paths reach was read once per path: 2^n times here.
#[test]
fn a_ladder_of_diamonds_stays_fast() {
    for member in ["", "void go();"] {
        let mut src = format!("struct A0 {{ {member} }};\nstruct B0 {{}};\n");
        for i in 1..=24 {
            let bases = format!("virtual A{0}, virtual B{0}", i - 1);
            src += &format!("struct A{i} : {bases} {{}};\nstruct B{i} : {bases} {{}};\n");
        }
        src += "void f() { A24 x; x.go(); }\n";
        let start = std::time::Instant::now();
        edges(&[("a.cpp", &src)]);
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    }
}
