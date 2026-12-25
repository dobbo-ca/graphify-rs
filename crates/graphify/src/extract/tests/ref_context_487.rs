//! D-424 (#487): upstream's `context` on `references` edges.

use crate::extract::{file_from_bytes, resolve};

/// (target label, context) of the `references` edges of one file.
fn contexts(file: &str, src: &str) -> Vec<(String, &'static str)> {
    crate::extract::kinds::register_kinds();
    let results = [file_from_bytes(file, src.as_bytes())];
    let ext = resolve(&results, &[file.to_string()], 1);
    let mut out: Vec<_> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "references")
        .filter_map(|e| {
            let t = ext.nodes.iter().find(|n| n.id == e.target)?;
            Some((t.label.to_string(), e.context))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

#[test]
fn test_references_take_the_context_of_their_position() {
    let want = [
        ("Field".to_string(), "field"),
        ("Inner".to_string(), "generic_arg"),
        ("Param".to_string(), "parameter_type"),
        ("Ret".to_string(), "return_type"),
    ];
    for (file, src) in [
        (
            "a.py",
            "class Inner:\n    pass\nclass Param:\n    pass\nclass Ret:\n    pass\nclass A:\n    def m(self, p: Param, q: list[Inner]) -> Ret:\n        pass\n",
        ),
        (
            "a.cs",
            "class Field {}\nclass Inner {}\nclass Param {}\nclass Ret {}\nclass A {\n  Field f;\n  List<Inner> g;\n  Ret M(Param p) { return null; }\n}\n",
        ),
        (
            "a.rs",
            "struct Field;\nstruct Inner;\nstruct Param;\nstruct Ret;\nstruct A {\n    f: Field,\n    g: Vec<Inner>,\n}\nfn m(p: Param) -> Ret { Ret }\n",
        ),
        (
            "A.java",
            "class Field {}\nclass Inner {}\nclass Param {}\nclass Ret {}\nclass A {\n  Field f;\n  java.util.List<Inner> g;\n  Ret m(Param p) { return null; }\n}\n",
        ),
        (
            "a.go",
            "package a\n\ntype Field struct{}\ntype Inner struct{}\ntype Param struct{}\ntype Ret struct{}\ntype List[T any] struct{}\ntype A struct {\n\tf Field\n\tg List[Inner]\n}\n\nfunc m(p Param) Ret { return Ret{} }\n",
        ),
    ] {
        let got = contexts(file, src);
        // the Python extractor writes no reference for a class attribute
        for w in want.iter().filter(|w| file != "a.py" || w.1 != "field") {
            assert!(got.contains(w), "{file}: {w:?} not in {got:?}");
        }
    }
}

#[test]
fn test_references_context_of_templates_components_and_callbacks() {
    for (file, src, want) in [
        (
            "a.cpp",
            "class Inner {};\nclass A {\n  std::vector<Inner> g;\n};\n",
            ("Inner", "generic_arg"),
        ),
        (
            "a.kt",
            "class Repo\nclass A(val repo: Repo)\n",
            ("Repo", "field"),
        ),
        (
            "a.kt",
            "class Ret\nfun m(): Ret = Ret()\n",
            ("Ret", "return_type"),
        ),
        (
            "a.scala",
            "class Repo\nclass A(repo: Repo)\n",
            ("Repo", "field"),
        ),
        (
            "A.java",
            "class Repo {}\nrecord A(Repo repo) {}\n",
            ("Repo", "field"),
        ),
        (
            "a.cs",
            "class Repo {}\nclass A(Repo repo) {}\n",
            ("Repo", "field"),
        ),
        (
            "a.php",
            "<?php\nclass Ret {}\nclass A {\n  function m(): Ret {}\n}\n",
            ("Ret", "return_type"),
        ),
        (
            "a.go",
            "package a\n\ntype Ret struct{}\n\nfunc walk(fn func() Ret) {}\n",
            ("Ret", "parameter_type"),
        ),
        (
            "A.java",
            "class F {}\nclass A {\n  F a;\n  java.util.List<F> b;\n}\n",
            ("F", "generic_arg"),
        ),
    ] {
        let got = contexts(file, src);
        let want = (want.0.to_string(), want.1);
        assert!(got.contains(&want), "{file}: {want:?} not in {got:?}");
    }
}

// #487: a signature over many lines. The references carry the line of the function, not of the
// type name, and take its context all the same; the last position wins, as upstream.
#[test]
fn test_references_context_of_a_signature_over_many_lines() {
    for (file, src) in [
        (
            "a.c",
            "typedef struct Ret { int x; } Ret;\ntypedef struct Param { int x; } Param;\ntypedef struct Both { int x; } Both;\n\
             Ret *\nmake(\n    Param *p)\n{\n    return 0;\n}\nBoth\nboth(\n    Both b)\n{\n    return b;\n}\n",
        ),
        (
            "a.cpp",
            "class Ret {};\nclass Param {};\nclass Both {};\n\
             Ret *\nmake(\n    Param *p)\n{\n    return 0;\n}\nBoth\nboth(\n    Both b)\n{\n    return b;\n}\n",
        ),
    ] {
        let got = contexts(file, src);
        for w in [
            ("Param", "parameter_type"),
            ("Ret", "return_type"),
            ("Both", "parameter_type"),
        ] {
            let w = (w.0.to_string(), w.1);
            assert!(got.contains(&w), "{file}: {w:?} not in {got:?}");
        }
    }
    crate::extract::kinds::register_kinds();
    let files = [
        (
            "types.ts",
            "export class Ret {}\nexport class Param {}\nexport class Inner {}\n",
        ),
        (
            "use.ts",
            "import { Ret, Param, Inner } from \"./types\";\nexport class A {\n  m(\n    p: Param,\n    q: Array<Inner>,\n  ): Ret { return null as any; }\n}\n",
        ),
    ];
    let results = files.map(|(f, s)| file_from_bytes(f, s.as_bytes()));
    let ext = resolve(&results, &files.map(|(f, _)| f.to_string()), 1);
    for (target, context) in [
        ("Param", "parameter_type"),
        ("Inner", "generic_arg"),
        ("Ret", "return_type"),
    ] {
        assert!(
            ext.edges.iter().any(|e| e.relation.as_str() == "references"
                && e.context == context
                && ext
                    .nodes
                    .iter()
                    .any(|n| n.id == e.target && n.label == target)),
            "a.ts: {target} {context}"
        );
    }
}

// #487: a JS/TS decorator is `decorator`, not the position it is written in.
#[test]
fn test_references_context_of_a_decorator() {
    let got = contexts(
        "a.ts",
        "@Cls()\nclass A {\n  @Prop() name: string;\n  m(@Par() p: string) {}\n}\n",
    );
    for target in ["Cls", "Prop", "Par"] {
        assert!(
            got.iter()
                .any(|(t, c)| t.starts_with(target) && *c == "decorator"),
            "{target}: {got:?}"
        );
    }
}

/// Each case: a file, and the one context of `Foo` or the named target on the edges of `source`.
fn assert_context(cases: &[(&str, &str, &str, &str, &str)]) {
    crate::extract::kinds::register_kinds();
    let mut wrong = Vec::new();
    for &(file, src, source, target, want) in cases {
        // a JS/TS type reference binds only an imported type
        let mut files = vec![(file, src)];
        if file.ends_with(".ts") {
            files.push(("t.ts", "export class Foo {}\n"));
        }
        let results: Vec<_> = files
            .iter()
            .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
            .collect();
        let paths: Vec<_> = files.iter().map(|(f, _)| f.to_string()).collect();
        let ext = resolve(&results, &paths, 1);
        let label = |id: &str| ext.nodes.iter().find(|n| n.id == id).map(|n| &*n.label);
        let got: Vec<&str> = ext
            .edges
            .iter()
            .filter(|e| e.relation.as_str() == "references")
            .filter(|e| label(&e.source).is_some_and(|l| l.ends_with(source)))
            .filter(|e| label(&e.target) == Some(target))
            .map(|e| e.context)
            .collect();
        if got.is_empty() || got.iter().any(|c| *c != want) {
            wrong.push(format!("{file}: {src:?}: {target} {want}, got {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// #487: the reference carries the declaration's line, the type name is on a later one.
#[test]
fn test_references_context_of_a_declaration_over_many_lines() {
    assert_context(&[
        (
            "a.ts",
            "import { Foo } from \"./t\";\nclass A {\n  @In()\n  user: Foo;\n}\n",
            "A",
            "Foo",
            "field",
        ),
        (
            "a.ts",
            "import { Foo } from \"./t\";\ninterface P {\n  f:\n    Foo;\n}\n",
            "P",
            "Foo",
            "field",
        ),
        (
            "a.swift",
            "class Foo {}\nclass A {\n  @Published\n  var f: Foo\n}\n",
            "A",
            "Foo",
            "field",
        ),
        (
            "a.swift",
            "class Foo {}\nenum E {\n  case v(\n    Foo)\n}\n",
            "E",
            "Foo",
            "type",
        ),
        (
            "a.swift",
            "class Foo {}\nclass A:\n  H<Foo> {}\n",
            "A",
            "Foo",
            "generic_arg",
        ),
        (
            "a.cpp",
            "class Foo {};\nclass A {\n  std::map<int,\n    Foo> m;\n};\n",
            "A",
            "Foo",
            "generic_arg",
        ),
        (
            "a.cpp",
            "class Foo {};\nclass A {\n  [[nodiscard]]\n  Foo g;\n};\n",
            "A",
            "Foo",
            "field",
        ),
        (
            "a.cpp",
            "class Foo {};\nclass A\n  : public H<Foo> {};\n",
            "A",
            "Foo",
            "generic_arg",
        ),
    ]);
}

// #487: class headers in Groovy.
#[test]
fn test_references_context_of_a_groovy_class_header() {
    let src = "@Ann\nclass A extends H<Foo> {}\n";
    assert_context(&[
        ("a.groovy", src, "A", "Foo", "generic_arg"),
        ("a.groovy", src, "A", "Ann", "attribute"),
    ]);
}

// #487: Swift members over lines, and what a declaration over lines leaves without a context.
#[test]
fn test_references_context_of_a_member_over_lines_and_what_stays_without() {
    assert_context(&[
        (
            "a.swift",
            "class Foo {}\nclass A {\n  init(\n    a: Foo\n  ) {}\n}\n",
            ".init()",
            "Foo",
            "parameter_type",
        ),
        // an argument of an attribute and a value are not the type
        (
            "a.swift",
            "class Foo {}\nclass Bar {}\nclass A {\n  @W(Foo.self)\n  var f:\n    Bar = make(Foo.self)\n}\n",
            "A",
            "Bar",
            "field",
        ),
    ]);
}
