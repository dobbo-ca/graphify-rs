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

// #487: upstream drops a repeat of a context, so the context first emitted last wins.
#[test]
fn test_references_a_repeated_context_does_not_win_again() {
    assert_context(&[
        (
            "a.py",
            "class Foo:\n    pass\ndef f(a: list[Foo], b: Foo) -> list[Foo]:\n    pass\n",
            "f()",
            "Foo",
            "parameter_type",
        ),
        (
            "a.py",
            "class Foo:\n    pass\ndef f(a: Foo, b: list[Foo], c: Foo):\n    pass\n",
            "f()",
            "Foo",
            "generic_arg",
        ),
        (
            "a.ts",
            "import { Foo } from \"./t\";\ninterface P {\n  first: Foo;\n  all: Array<Foo>;\n  last: Foo;\n}\n",
            "P",
            "Foo",
            "generic_arg",
        ),
        (
            "a.rs",
            "struct Foo;\nfn f(a: Vec<Foo>, b: Foo) -> Vec<Foo> { a }\n",
            "f()",
            "Foo",
            "generic_arg",
        ),
    ]);
}

// #487: Java and C# emit the return type after the parameters.
#[test]
fn test_references_context_of_a_java_or_csharp_return_type() {
    assert_context(&[
        (
            "A.java",
            "class Foo {}\nclass A {\n  Foo m(Foo x) { return x; }\n}\n",
            ".m()",
            "Foo",
            "return_type",
        ),
        (
            "A.java",
            "class Foo {}\nclass A {\n  java.util.List<Foo> m(java.util.List<Foo> a, Foo b) { return a; }\n}\n",
            ".m()",
            "Foo",
            "parameter_type",
        ),
        (
            "a.cs",
            "class Foo {}\nclass A {\n  List<Foo> M(Foo x) { return null; }\n}\n",
            ".M()",
            "Foo",
            "generic_arg",
        ),
    ]);
}

// #487: upstream reads no where clause, type constraint, initializer list or noexcept.
#[test]
fn test_references_context_is_not_taken_from_a_later_clause() {
    let p = "parameter_type";
    assert_context(&[
        (
            "a.rs",
            "struct Foo;\nfn m<T>(a: Foo, t: T)\nwhere\n    T: Into<Foo>,\n{}\n",
            "m()",
            "Foo",
            p,
        ),
        (
            "a.cs",
            "class Foo {}\nclass A {\n  void N<T>(Foo a)\n    where T : H<Foo> {}\n}\n",
            ".N()",
            "Foo",
            p,
        ),
        (
            "a.kt",
            "class Foo\nfun <T> m(a: Foo) where T : H<Foo> {}\n",
            "m()",
            "Foo",
            p,
        ),
        (
            "a.swift",
            "class Foo {}\nfunc m<T>(a: Foo) where T: Seq<Foo> {}\n",
            "m()",
            "Foo",
            p,
        ),
        (
            "a.cpp",
            "class Foo {};\nclass B {\n  B(Foo f) : p(std::make_unique<Foo>(f)) {}\n};\n",
            ".B()",
            "Foo",
            p,
        ),
        (
            "a.cpp",
            "class Foo {};\nvoid n(Foo f) noexcept(X<Foo>::v) {}\n",
            "n()",
            "Foo",
            p,
        ),
        (
            "a.cpp",
            "class Foo {};\nauto t(Foo f) -> std::vector<Foo> { return {}; }\n",
            "t()",
            "Foo",
            p,
        ),
        (
            "a.cpp",
            "class Foo {};\ntemplate<class T> void q(Foo f) requires C<Foo> {}\n",
            "q()",
            "Foo",
            p,
        ),
    ]);
}

// #487: a base's type argument is emitted before a component, and a second Scala parameter list
// is not read.
#[test]
fn test_references_context_of_a_component_beside_its_base() {
    assert_context(&[
        (
            "a.kt",
            "class Foo\nclass A(val f: Foo, val g: List<Foo>) : H<Foo>(f)\n",
            "A",
            "Foo",
            "field",
        ),
        (
            "A.java",
            "class Foo {}\nrecord A(Foo f) implements H<Foo> {}\n",
            "A",
            "Foo",
            "field",
        ),
        (
            "a.cs",
            "class Foo {}\nclass A(Foo f) : H<Foo>;\n",
            "A",
            "Foo",
            "field",
        ),
        (
            "a.scala",
            "class Foo\nclass A(f: Foo) extends H[Foo]\n",
            "A",
            "Foo",
            "field",
        ),
        (
            "a.scala",
            "class Foo\nobject O {\n  def m(x: Foo)(implicit e: Ord[Foo]): Unit = ()\n}\n",
            ".m()",
            "Foo",
            "parameter_type",
        ),
    ]);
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

// #487: Groovy class headers, a Scala context bound and a Swift subscript.
#[test]
fn test_references_context_of_groovy_bounds_and_subscripts() {
    assert_context(&[
        (
            "a.groovy",
            "@Ann\nclass A extends H<Foo> {}\n",
            "A",
            "Foo",
            "generic_arg",
        ),
        (
            "a.groovy",
            "@Ann\nclass A extends H<Foo> {}\n",
            "A",
            "Ann",
            "attribute",
        ),
        (
            "a.scala",
            "trait Ord[T]\nclass A { def m[B: Ord](x: Ord[B]): Unit = () }\n",
            ".m()",
            "Ord",
            "type_bound",
        ),
        (
            "a.scala",
            "trait Ord[T]\nclass B[T: Ord](x: Ord[T])\n",
            "B",
            "Ord",
            "type_bound",
        ),
        (
            "a.swift",
            "class Foo {}\nclass G {}\nclass A {\n  subscript(i: Foo) -> G { G() }\n}\n",
            ".subscript()",
            "G",
            "return_type",
        ),
    ]);
}

// #487: a plain Kotlin parameter and a Scala base argument give no reference upstream.
#[test]
fn test_references_context_beside_an_unread_position() {
    let g = "generic_arg";
    assert_context(&[
        (
            "a.kt",
            "class Foo\nclass A(a: Foo) : H<Foo>(a)\n",
            "A",
            "Foo",
            g,
        ),
        (
            "a.kt",
            "class Foo\nclass A(a: List<Foo>, b: Foo) : H<Foo>(a)\n",
            "A",
            "Foo",
            g,
        ),
        (
            "a.kt",
            "class Foo\nclass A(val a: Foo, b: List<Foo>)\n",
            "A",
            "Foo",
            "field",
        ),
        (
            "a.scala",
            "class Foo\ncase class A(id: Foo, xs: List[Foo]) extends Base[Foo]\n",
            "A",
            "Foo",
            g,
        ),
        (
            "a.scala",
            "class Foo\nclass A extends H[Foo] { val a: Foo = x; val b: List[Foo] = x }\n",
            "A",
            "Foo",
            g,
        ),
    ]);
}

// #487: upstream reads a signature over many lines as one declaration.
#[test]
fn test_references_context_over_a_signature() {
    let (g, p, b) = ("generic_arg", "parameter_type", "type_bound");
    let java = "class Foo {}\nclass A {\n  void m(Foo a,\n         List<Foo> b, Foo c) {}\n}\n";
    assert_context(&[
        ("A.java", java, ".m()", "Foo", g),
        (
            "A.java",
            "class Foo {}\nclass A {\n  void m(\n    List<Foo> b,\n    Foo c,\n    List<Foo> d) {}\n}\n",
            ".m()",
            "Foo",
            p,
        ),
        (
            "a.cs",
            "class Foo {}\nclass A {\n  void m(Foo a,\n         List<Foo> b, Foo c) {}\n}\n",
            ".m()",
            "Foo",
            g,
        ),
        (
            "a.kt",
            "class Foo\nfun m(\n  a: Foo,\n  b: List<Foo>,\n  c: Foo) {}\n",
            "m()",
            "Foo",
            g,
        ),
        (
            "a.scala",
            "class Foo\nobject O {\n  def m(a: Foo,\n    b: List[Foo], c: Foo): Unit = ()\n}\n",
            ".m()",
            "Foo",
            g,
        ),
        (
            "a.scala",
            "trait Ord[T]\nclass A { def m[B: Ord](x: B): List[Ord[B]] = x }\n",
            ".m()",
            "Ord",
            b,
        ),
        (
            "a.scala",
            "trait Ord[T]\nclass B[T: Ord](x: List[Ord[T]])\n",
            "B",
            "Ord",
            b,
        ),
        (
            "a.scala",
            "trait Ord[T]\nclass A {\n  def m[B: Ord](\n    x: Ord[B]\n  ): Unit = ()\n}\n",
            ".m()",
            "Ord",
            b,
        ),
        (
            "a.scala",
            "trait Ord[T]\nclass A {\n  def m[B: Ord](\n    x: B\n  ): Ord[B] = x\n}\n",
            ".m()",
            "Ord",
            b,
        ),
        (
            "a.scala",
            "trait Ord[T]\nclass B[T: Ord](\n  x: Ord[T]\n)\n",
            "B",
            "Ord",
            b,
        ),
        (
            "a.swift",
            "class Foo {}\nclass A {\n  init(\n    a: Foo\n  ) {}\n}\n",
            ".init()",
            "Foo",
            p,
        ),
        (
            "a.swift",
            "class Foo {}\nclass A {\n  @objc\n  init(a: Foo) {}\n}\n",
            ".init()",
            "Foo",
            p,
        ),
        (
            "a.swift",
            "class Foo {}\nprotocol P {\n  init(\n    a: Foo)\n}\n",
            ".init()",
            "Foo",
            p,
        ),
    ]);
}

// #487: a position upstream does not read, a comment before an initializer and a base on a
// component's line leave the context of the signature as it is.
#[test]
fn test_references_context_beside_a_position_upstream_does_not_read() {
    let (g, p) = ("generic_arg", "parameter_type");
    assert_context(&[
        (
            "A.java",
            "class Foo {}\nrecord A(\n    Foo first,\n    List<Foo> rest) implements H<Foo> {\n}\n",
            "A",
            "Foo",
            g,
        ),
        (
            "a.cs",
            "class Foo {}\n[Collection(nameof(Foo))]\nclass A : H<Foo>\n{\n}\n",
            "A",
            "Foo",
            g,
        ),
        (
            "A.java",
            "class Foo {}\nclass A {\n  void m(\n      Foo a,\n      @Named(Foo.class) String b) {}\n}\n",
            ".m()",
            "Foo",
            p,
        ),
        (
            "a.cs",
            "class Foo {}\nclass A {\n  void M(\n      Foo a,\n      [Binder(typeof(Foo))] string b) {}\n}\n",
            ".M()",
            "Foo",
            p,
        ),
        (
            "a.kt",
            "class Foo\nfun m(\n    xs: List<Foo>,\n    f: (Foo) -> Boolean\n) {}\n",
            "m()",
            "Foo",
            g,
        ),
        (
            "a.scala",
            "class Foo\nobject O {\n  def m(xs: List[Foo], f: Foo => Boolean): List[Foo] = xs\n}\n",
            ".m()",
            "Foo",
            g,
        ),
        (
            "a.py",
            "class Foo:\n    pass\ndef f(\n    a: dict[Foo, int],\n    b: str | Callable[[Foo], Foo],\n):\n    pass\n",
            "f()",
            "Foo",
            g,
        ),
        (
            "a.scala",
            "class Foo\nobject O {\n  def f(\n    a: Foo\n  ): Foo.Aux[Int] = a\n}\n",
            ".f()",
            "Foo",
            p,
        ),
        (
            "A.java",
            "class Foo {}\nclass A {\n  void m(\n      List<Foo> xs,\n      Foo.Kind k) {}\n}\n",
            ".m()",
            "Foo",
            g,
        ),
        (
            "a.py",
            "class datetime:\n    pass\ndef f(\n    a: list[datetime.datetime], tz: datetime.tzinfo\n) -> list[datetime.datetime]:\n    pass\n",
            "f()",
            "datetime",
            g,
        ),
        (
            "a.kt",
            "class Foo\nfun List<Foo>.plus(m: Foo): List<Foo> = this\n",
            "plus()",
            "Foo",
            g,
        ),
        (
            "a.scala",
            "class Foo\nclass A {\n  val x: List[Foo] =\n    // note\n    List(new Foo)\n}\n",
            "A",
            "Foo",
            g,
        ),
        (
            "a.cs",
            "class Foo {}\nclass A {\n  void V(IEnumerable<Foo> s) {}\n  IEnumerable<U> V<U>(IEnumerable<Foo> s) => null;\n}\n",
            ".V()",
            "IEnumerable",
            p,
        ),
    ]);
}
