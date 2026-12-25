//! #487: the `context` of the written links, as upstream 0.9.126 writes it.

use crate::export::export::to_json_link;
use crate::extract::{file_from_bytes, kinds, resolve};

/// Each (source, relation, target, context) of `want` is a link of the graph of `files`.
fn check(files: &[(&str, &str)], want: &[(&str, &str, &str, &str)]) {
    kinds::register_kinds();
    let results: Vec<_> = files
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(f, _)| f.to_string()).collect();
    let ext = resolve(&results, &names, 1);
    let label = |id: &str| {
        let n = ext.nodes.iter().find(|n| n.id == id);
        n.map_or_else(|| id.to_string(), |n| n.label.to_string())
    };
    let got: Vec<[String; 4]> = ext
        .edges
        .iter()
        .map(|e| {
            let context = to_json_link(e).context.to_string();
            let (s, t) = (label(&e.source), label(&e.target));
            [s, e.relation.as_str().to_string(), t, context]
        })
        .collect();
    for w in want {
        assert!(
            got.iter().any(|g| g == &[w.0, w.1, w.2, w.3]),
            "{}: {w:?} not in {got:?}",
            names[0]
        );
    }
}

#[test]
fn test_link_context_of_each_position() {
    check(
        &[(
            "a.java",
            "@interface Ann {}\nclass P {}\nclass A {\n  @Ann\n  void m(@Ann P p) {}\n}\n",
        )],
        &[
            ("A.m()", "references", "Ann", "attribute"),
            ("A.m()", "references", "P", "parameter_type"),
        ],
    );
    check(
        &[(
            "a.cs",
            "class Attr {}\nclass A {\n  int P { get; set; }\n  [Attr] void M() {}\n}\n",
        )],
        &[
            ("A", "defines", "P", "field"),
            ("A.M()", "references", "Attr", "attribute"),
        ],
    );
    check(
        &[("a.cpp", "class A {\n  int f;\n};\n")],
        &[("A", "defines", "f", "field")],
    );
    check(
        &[(
            "a.rs",
            "struct F;\nstruct G;\nstruct T(F);\nconst C: G = G;\nfn h() {}\nfn m() { println!(\"{:?}\", h()); }\n",
        )],
        &[
            ("T", "references", "F", "field"),
            ("C", "references", "G", "field"),
            ("m()", "calls", "h()", "macro_argument_call"),
        ],
    );
    check(
        &[(
            "a.swift",
            "class F {}\nenum E { case v(F) }\nprotocol I { func z() }\nclass A: I { func z() {} }\n",
        )],
        &[
            ("E", "references", "F", "type"),
            (".z()", "dispatches_to", ".z()", "call"),
        ],
    );
    check(
        &[(
            "a.go",
            "package a\n\ntype Inner struct{}\ntype N interface{ ~int | Inner }\ntype S struct{}\n\nfunc (s *S) Health()  {}\nfunc (s *S) Run()     { Wrap(s.Health) }\nfunc Wrap(f func()) {}\n",
        )],
        &[
            ("N", "references", "Inner", "type_constraint"),
            ("S.Run()", "indirect_call", "S.Health()", "argument"),
        ],
    );
    check(
        &[(
            "a.py",
            "def deco(f): return f\nclass R:\n    @property\n    def p(self): return 1\n@deco\ndef m():\n    r = R()\n    r.p\n",
        )],
        &[
            ("m()", "references", "deco()", "decorator"),
            ("m()", "references", "R.p()", "property_read"),
        ],
    );
    check(
        &[
            (
                "a.ts",
                "import { C } from \"./b\";\nclass D extends C {}\nexport * from \"./b\";\n",
            ),
            ("b.ts", "export class C {}\n"),
        ],
        &[
            ("D", "inherits", "C", "type"),
            ("a.ts", "imports_from", "b.ts", "re-export"),
            ("a.ts", "re_exports", "b.ts", "export"),
        ],
    );
    check(
        &[("a.rb", "module M; end\nclass A\n  include M\nend\n")],
        &[("A", "mixes_in", "M", "mixin")],
    );
    check(
        &[(
            "a.php",
            "<?php\nclass F {}\nclass A {\n  public function __construct(private F $f) {}\n}\n",
        )],
        &[
            ("A", "references", "F", "field"),
            ("A.__construct()", "references", "F", "parameter_type"),
        ],
    );
    check(
        &[("a.jl", "struct F end\nstruct A\n  f::F\nend\n")],
        &[("A", "references", "F", "field")],
    );
    check(
        &[(
            "a.scala",
            "class F\nclass A {\n  val f: F = null\n}\ntype B = F\n",
        )],
        &[
            ("A", "references", "F", "field"),
            ("a.scala", "references", "F", "field"),
        ],
    );
    check(
        &[(
            "a.sv",
            "class F; endclass\nclass G; endclass\nclass A;\n  F f;\n  function void m(G p); endfunction\nendclass\n",
        )],
        &[
            ("A", "references", "F", "field"),
            ("m", "references", "G", "parameter_type"),
        ],
    );
    check(
        &[("a.razor", "@inject Foo Svc\n<Comp />\n")],
        &[
            ("a.razor", "references", "Foo", "field"),
            ("a.razor", "calls", "Comp", ""),
        ],
    );
    check(
        &[(
            "a.dfm",
            "object Form1: TForm1\n  object Button1: TButton\n    OnClick = Click\n  end\nend\n",
        )],
        &[("TButton", "references", "Click()", "event")],
    );
    check(
        &[(
            ".mcp.json",
            r#"{"mcpServers":{"a":{"command":"npx","args":["-y","@x/y"]}}}"#,
        )],
        &[
            ("a", "references", "npx", "command"),
            ("a", "references", "@x/y", "package"),
        ],
    );
    check(
        &[(
            "a.xaml",
            "<Window xmlns=\"w\"><Button Content=\"{Binding Title}\"/></Window>\n",
        )],
        &[("Window", "references", "Title", "binding_path")],
    );
}

#[test]
fn test_link_context_per_language() {
    // a macro argument is `call` when the target is in another file
    check(
        &[
            (
                "lib.rs",
                "mod model;\nuse crate::model::far;\nfn near() {}\nfn show() { assert!(far()); println!(\"{}\", near()); }\n",
            ),
            ("model.rs", "pub fn far() -> bool { true }\n"),
        ],
        &[
            ("show()", "calls", "far()", "call"),
            ("show()", "calls", "near()", "macro_argument_call"),
        ],
    );
    check(
        &[
            (
                "PAY.CBL",
                "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. PAY.\n       PROCEDURE DIVISION.\n       MAIN-PARA.\n           PERFORM STEP-A THRU STEP-C.\n           PERFORM CB-PARA.\n           GO TO END-PARA.\n           CALL \"INNER\".\n       STEP-A.\n       STEP-B.\n       STEP-C.\n       END-PARA.\n           COPY CBOOK.\n       IDENTIFICATION DIVISION.\n       PROGRAM-ID. INNER.\n       END PROGRAM INNER.\n       END PROGRAM PAY.\n",
            ),
            ("CBOOK.cpy", "       CB-PARA.\n           DISPLAY \"CB\".\n"),
        ],
        &[
            ("MAIN-PARA", "calls", "STEP-A", ""),
            ("MAIN-PARA", "calls", "STEP-B", "perform_range"),
            ("MAIN-PARA", "calls", "CB-PARA", "copybook_perform"),
            ("MAIN-PARA", "calls", "END-PARA", "go_to"),
            ("MAIN-PARA", "calls", "INNER", "call"),
            ("PAY", "imports_from", "CBOOK.cpy", ""),
        ],
    );
    check(
        &[(
            "App.csproj",
            "<Project>\n  <ItemGroup>\n    <PackageReference Include=\"Serilog\" Version=\"1.0\" />\n  </ItemGroup>\n</Project>\n",
        )],
        &[("App.csproj", "imports", "Serilog (1.0)", "")],
    );
    check(
        &[(
            "a.scala",
            "trait Show[T]\ntrait Ord[T]\nclass A[T: Show] {\n  def m[B: Ord](b: B): Unit = ()\n}\nenum C derives Show { case R }\n",
        )],
        &[
            ("A", "references", "Show", "type_bound"),
            ("A.m()", "references", "Ord", "type_bound"),
            ("C", "references", "Show", "derives"),
        ],
    );
    check(
        &[(
            "a.go",
            "package a\n\ntype L[T any] struct{}\ntype I struct{}\ntype C struct{}\n\nvar l L[I]\nvar c = &C{}\n",
        )],
        &[
            ("a.go", "references", "L", "variable_type"),
            ("a.go", "references", "I", "generic_arg"),
            ("a.go", "references", "C", "variable_type"),
        ],
    );
    check(
        &[
            ("pkg/__init__.py", "from .mod import K\n"),
            ("pkg/mod.py", "class K: pass\n"),
            ("pkg/sub.py", "def f(): pass\n"),
            ("main.py", "from pkg import sub\n"),
        ],
        &[
            ("main.py", "imports_from", "sub.py", "submodule_import"),
            ("__init__.py", "re_exports", "mod.py", "export"),
        ],
    );
}

/// Upstream reads the type of a declaration, never its value, its default or its body.
#[test]
fn test_link_context_of_a_type_is_not_the_value_beside_it() {
    check(
        &[(
            "a.rs",
            "struct Foo;\nstatic A: Vec<Foo> = Vec::from(Foo);\nconst B: Vec<Foo> = Vec::from(Foo);\nstatic C: Foo = make::<Foo>();\nstruct H;\nimpl H { const D: Vec<Foo> = of(Foo); }\nfn m(p: Box<dyn Iterator<Item = Foo>>) {}\n",
        )],
        &[
            ("A", "references", "Foo", "generic_arg"),
            ("B", "references", "Foo", "generic_arg"),
            ("C", "references", "Foo", "field"),
            ("H.D", "references", "Foo", "generic_arg"),
            ("m()", "references", "Foo", "generic_arg"),
        ],
    );
    check(
        &[(
            "a.scala",
            "class Foo\nclass A {\n  val a: List[Foo] = List(Foo(1))\n  var b: List[Foo] = List(Foo(1))\n  val c: Foo = make[Foo]()\n  def m(p: List[Foo] = List(Foo(1))): Unit = ()\n  def n(p: Foo): Unit = { val x = make[Foo](); () }\n}\nclass B(val q: List[Foo] = List(Foo(1)))\n",
        )],
        &[
            ("A", "references", "Foo", "field"),
            ("A.m()", "references", "Foo", "generic_arg"),
            ("A.n()", "references", "Foo", "parameter_type"),
            ("B", "references", "Foo", "generic_arg"),
        ],
    );
    for (field, value) in [
        ("List<Foo> a = List.of(Foo.X);", "generic_arg"),
        ("Foo b = make.<Foo>x();", "field"),
    ] {
        let src = format!("class Foo {{}}\nclass A {{\n  {field}\n}}\n");
        check(&[("a.java", &src)], &[("A", "references", "Foo", value)]);
    }
    check(
        &[(
            "a.java",
            "class Foo {}\nclass B { Foo m() { return this.<Foo>x(); } }\n",
        )],
        &[("B.m()", "references", "Foo", "return_type")],
    );
    for (member, value) in [
        ("List<Foo> a = M(Foo.X);", "generic_arg"),
        ("Foo b = M<Foo>();", "field"),
        ("List<Foo> P { get; } = M(Foo.X);", "generic_arg"),
        ("Foo Q { get; } = M<Foo>();", "field"),
        ("List<Foo> R => M(Foo.X);", "generic_arg"),
        ("Foo S { get => M<Foo>(); }", "field"),
    ] {
        let src = format!("class Foo {{}}\nclass A {{\n  {member}\n}}\n");
        check(&[("a.cs", &src)], &[("A", "references", "Foo", value)]);
    }
    check(
        &[(
            "a.cs",
            "class Foo {}\nclass A {\n  void m(List<Foo> p = Foo.X) {}\n}\n",
        )],
        &[("A.m()", "references", "Foo", "generic_arg")],
    );
    for (member, value) in [
        ("val a: List<Foo> = of(Foo)", "generic_arg"),
        ("val b: Foo = make<Foo>()", "field"),
        ("val c: List<Foo> get() = of(Foo)", "generic_arg"),
        ("val d: List<Foo> by lazy { of(Foo) }", "generic_arg"),
    ] {
        let src = format!("class Foo\nclass A {{\n  {member}\n}}\n");
        check(&[("a.kt", &src)], &[("A", "references", "Foo", value)]);
    }
    check(
        &[(
            "a.kt",
            "class Foo\nclass A {\n  fun m(p: List<Foo> = of(Foo)) {}\n}\nclass B(val q: List<Foo> = of(Foo))\n",
        )],
        &[
            ("A.m()", "references", "Foo", "generic_arg"),
            ("B", "references", "Foo", "generic_arg"),
        ],
    );
    for (member, value) in [
        ("List<Foo> a = of(Foo());", "generic_arg"),
        ("List<Foo> a{Foo()};", "generic_arg"),
        ("Foo b = make<Foo>();", "field"),
    ] {
        let src = format!("class Foo {{}};\nclass A {{\n  {member}\n}};\n");
        check(&[("a.cpp", &src)], &[("A", "references", "Foo", value)]);
    }
    check(
        &[(
            "a.cpp",
            "class Foo {};\nclass A {\n  void m(List<Foo> p = of(Foo())) {}\n};\n",
        )],
        &[("A.m()", "references", "Foo", "generic_arg")],
    );
    for (member, value) in [
        ("var a: List<Foo> = of(Foo.x)", "generic_arg"),
        ("let b: Foo = make<Foo>()", "field"),
        ("var c: List<Foo> { return of(Foo.x) }", "generic_arg"),
    ] {
        let src = format!("class Foo {{}}\nclass A {{\n  {member}\n}}\n");
        check(&[("a.swift", &src)], &[("A", "references", "Foo", value)]);
    }
    check(
        &[(
            "a.swift",
            "class Foo {}\nclass A {\n  func m(p: List<Foo> = of(Foo.x)) {}\n}\n",
        )],
        &[(".m()", "references", "Foo", "generic_arg")],
    );
    check(
        &[(
            "a.py",
            "class Foo: pass\nclass A:\n    def m(self, p: list[Foo] = [Foo]): pass\n",
        )],
        &[("A.m()", "references", "Foo", "generic_arg")],
    );
    check(
        &[(
            "a.go",
            "package a\n\ntype Foo struct{}\ntype G[T any] struct{}\n\nvar b Foo = G[Foo]{}\n",
        )],
        &[("a.go", "references", "Foo", "generic_arg")],
    );
}

/// Upstream adds the annotations of a method after its signature, and the last context wins.
#[test]
fn test_link_context_of_an_annotation_wins_over_the_signature() {
    check(
        &[(
            "a.java",
            "class FooException extends Exception {}\n@interface Ann { Class<?> value(); }\nclass A {\n  @ExceptionHandler(FooException.class)\n  void handle(FooException e) {}\n  @Ann(value = FooException.class)\n  void m() {}\n  void p(@Ann(FooException.class) FooException e) {}\n}\n",
        )],
        &[
            ("A.handle()", "references", "FooException", "attribute"),
            ("A.m()", "references", "FooException", "attribute"),
            // upstream reads the annotations of the declaration, not of a parameter
            ("A.p()", "references", "FooException", "parameter_type"),
        ],
    );
    check(
        &[("a.cs", "class Foo {}\nclass A { [Foo] void M(Foo f) {} }\n")],
        &[("A.M()", "references", "Foo", "attribute")],
    );
    check(
        &[("a.kt", "class Foo\nclass A {\n  @Foo fun m(p: Foo) {}\n}\n")],
        &[("A.m()", "references", "Foo", "attribute")],
    );
}

#[test]
fn test_link_context_of_a_zig_call_into_another_file() {
    check(
        &[
            (
                "server.zig",
                "const add = @import(\"math.zig\").add;\nfn near() void {}\nfn boot() void { near(); _ = add(1, 2); }\n",
            ),
            (
                "math.zig",
                "pub fn add(a: i32, b: i32) i32 { return a + b; }\n",
            ),
        ],
        &[
            ("boot()", "calls", "add()", "call"),
            ("boot()", "calls", "near()", ""),
        ],
    );
}

/// An `import()` that takes over an `export ... from` edge is an `import`, as upstream.
#[test]
fn test_link_context_of_a_deferred_import_is_not_re_export() {
    check(
        &[
            (
                "a.ts",
                "export { A } from './b';\nsetup(() => import('./b'));\n",
            ),
            ("b.ts", "export class A {}\n"),
        ],
        &[("a.ts", "imports_from", "b.ts", "import")],
    );
}

/// `=` in `operator=` starts no value: the parameters after it are declared types.
#[test]
fn test_link_context_of_an_assignment_operator() {
    check(
        &[(
            "a.cpp",
            "class Foo {};\nclass Mgr {\n  Mgr& operator=(\n      const Foo& x) { return *this; }\n};\n",
        )],
        &[("Mgr.operator=()", "references", "Foo", "parameter_type")],
    );
    check(
        &[(
            "a.cpp",
            "class Foo {};\ntemplate<typename T> class Base {};\nstruct A { Base<Foo> operator=(const Foo& x) { return 1; } };\n",
        )],
        &[("A.operator=()", "references", "Foo", "parameter_type")],
    );
    check(
        &[(
            "a.cpp",
            "class Foo {};\ntemplate<typename T> class Base {};\nFoo A::operator=(const Base<Foo>& x) { }\n",
        )],
        &[("A.operator=()", "references", "Foo", "generic_arg")],
    );
}

/// A file, its source, and the context of `Foo` for each source.
type Case = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);

/// A one-line type has a header and members: each source takes its own context.
#[test]
fn test_link_context_of_a_type_and_its_members_on_one_line() {
    let cases: &[Case] = &[
        (
            "a.rs",
            "struct Foo;\nstruct W;\nimpl From<Foo> for W { fn from(f: Foo) -> Self { W } }\n",
            &[("W.from()", "parameter_type")],
        ),
        (
            "A.java",
            "class Foo {}\ninterface H<T> {}\nclass A implements H<Foo> { void m(Foo t) {} }\n",
            &[("A.m()", "parameter_type"), ("A", "generic_arg")],
        ),
        (
            "B.java",
            "class Foo {}\nclass H<T> {}\nclass Box extends H<Foo> { Foo value; }\n",
            &[("Box", "field")],
        ),
        (
            "C.java",
            "class Foo {}\ninterface R<T> {}\ninterface FooRepo extends R<Foo> { Foo find(int id); }\n",
            &[
                ("FooRepo", "generic_arg"),
                ("FooRepo.find()", "return_type"),
            ],
        ),
        (
            "D.java",
            "class Foo {}\nclass B<T> {}\nclass P { P(Foo x) { B<Foo> y = null; } }\n",
            &[("P.P()", "parameter_type")],
        ),
        (
            "A.cs",
            "class Foo {}\nclass B<T> {}\nclass FooBox : B<Foo> { public Foo Value { get; set; } }\n",
            &[("FooBox", "field")],
        ),
        (
            "B.cs",
            "class Foo {}\nclass Svc(Foo foo) { public Foo Get() => foo; }\n",
            &[("Svc.Get()", "return_type"), ("Svc", "field")],
        ),
        (
            "a.kt",
            "class Foo\nclass P(private val f: Foo) { fun p(): Foo = f }\n",
            &[("P", "field"), ("P.p()", "return_type")],
        ),
        (
            "a.swift",
            "class Foo {}\nclass B<T> {}\nclass P {}\nextension P: B<Foo> { func p(x: Foo) {} }\n",
            &[(".p()", "parameter_type")],
        ),
        (
            "b.swift",
            "class Foo {}\nclass B<T> {}\nfunc s(x: Foo) { let y: B<Foo> = B() }\n",
            &[("s()", "parameter_type")],
        ),
        (
            "a.scala",
            "class Foo\nclass P(f: Foo) { def s: Foo = f }\n",
            &[("P", "field"), ("P.s()", "return_type")],
        ),
        (
            "a.cpp",
            "class Foo {};\ntemplate<typename T> class B {};\nclass C : public B<Foo> { Foo x; };\n",
            &[("C", "field")],
        ),
        (
            "b.cpp",
            "class Foo {};\ntemplate<typename T = Foo> class Dt { Foo x; };\n",
            &[("Dt", "field")],
        ),
        (
            "a.php",
            "<?php\nclass Foo {}\nfunction mk(Foo $a): array { return array_map(function ($x): Foo { return $x; }, []); }\n",
            &[("mk()", "parameter_type"), ("{closure#1}()", "return_type")],
        ),
    ];
    for (file, src, sources) in cases {
        let want: Vec<_> = sources
            .iter()
            .map(|(s, c)| (*s, "references", "Foo", *c))
            .collect();
        check(&[(file, src)], &want);
    }
    check(
        &[
            ("a.ts", "export class Foo {}\n"),
            (
                "b.ts",
                "import { Foo } from './a';\ninterface H<T> {}\nexport class A implements H<Foo> { m(t: Foo): void {} }\n",
            ),
        ],
        &[("A.m()", "references", "Foo", "parameter_type")],
    );
}
