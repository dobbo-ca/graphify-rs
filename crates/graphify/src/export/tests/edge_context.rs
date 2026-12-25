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
