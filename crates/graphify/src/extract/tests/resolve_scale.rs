//! `resolve` on files that are made to be slow: the work for one call, reference or link must not
//! grow with all the types, imports or traits of its file.

use crate::extract::{Result, file_from_bytes, resolve};
use crate::model::{Extraction, Relation};
use crate::testutil::{in_time, on_worker_stack};

/// Resolves `files`, which took many times longer before the fix.
fn fast(files: &[(&str, String)]) -> Extraction {
    on_worker_stack(|| {
        let results: Vec<_> = (files.iter())
            .map(|(f, text)| file_from_bytes(f, text.as_bytes()))
            .collect();
        resolves_fast(&results)
    })
}

fn resolves_fast(results: &[Result]) -> Extraction {
    let names: Vec<String> = results.iter().map(|r| r.file.clone()).collect();
    in_time(|| resolve(results, &names, 1))
}

/// `f` of each number up to `n`, joined.
fn each(n: usize, f: impl Fn(usize) -> String) -> String {
    (0..n).map(f).collect()
}

#[test]
fn cobol_performs_through_copybooks() {
    let n = 450;
    let program = |k| {
        format!(
            "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. P{k}.\n       PROCEDURE DIVISION.\n       \
             M{k}.\n           COPY c.\n           STOP RUN.\n       END PROGRAM P{k}.\n"
        )
    };
    let copy = each(n, |k| format!("           COPY d{k}.\n"));
    let performs = each(n, |k| format!("           PERFORM X{k}.\n"));
    let paths: Vec<String> = (0..n).map(|k| format!("d{k}.cpy")).collect();
    let mut files = vec![
        ("main.cbl", each(n, program)),
        ("c.cpy", format!("{copy}       Q.\n{performs}")),
    ];
    for (k, p) in paths.iter().enumerate() {
        files.push((p, format!("       X{k}.\n           EXIT.\n")));
    }
    fast(&files);
}

/// A trait `T` of `methods`, and `classes` that use it and call one of them.
fn php_trait(methods: usize, classes: usize) -> String {
    let methods = each(methods, |k| format!("function m{k}(){{}}\n"));
    let classes = each(classes, |k| {
        format!("class C{k}{{use T; function g(){{$this->m0();}}}}\n")
    });
    format!("<?php\ntrait T{{\n{methods}}}\n{classes}")
}

#[test]
fn php_classes_that_use_a_large_trait() {
    fast(&[("a.php", php_trait(9000, 24))]);
}

/// 127 classes pass the limit, and the last one takes nothing.
#[test]
fn php_classes_take_no_more_methods_than_the_limit() {
    let small = each(40, |k| {
        format!("class S{k}{{use U; function g(){{$this->u();}}}}\n")
    });
    let text = php_trait(8300, 128) + "trait U{function u(){}}\n" + &small;
    let file = file_from_bytes("a.php", text.as_bytes());
    let graph = resolve(&[file], &["a.php".to_string()], 1);
    // The limit takes nothing from the classes of a small trait.
    let calls = (graph.edges.iter()).filter(|e| e.relation == Relation::CALLS);
    assert_eq!(calls.count(), 127 + 40);
}

#[test]
fn markdown_span_with_many_qualifiers() {
    let defs = each(50, |k| format!("class C{k}:\n  def f(self): pass\n"));
    let span = format!("`{}z\\f`\n", "a\\".repeat(2400));
    fast(&[("a.py", defs), ("x.md", span)]);
}

#[test]
fn go_calls_on_a_deep_embedding() {
    let n = 5000;
    let types = each(n, |k| format!("type T{k} struct{{T{}}}\n", k + 1));
    let calls = each(1000, |k| format!("t.f{k}()\n"));
    fast(&[
        ("go.mod", "module m\n".into()),
        (
            "a.go",
            format!("package a\n{types}func g(t T0){{\n{calls}}}"),
        ),
    ]);
}

#[test]
fn python_star_imports_around_nested_methods() {
    let n = 3000;
    let stars = "from a import *\n".repeat(n);
    let methods = each(n, |k| format!("  def f{k}(self, a: Y{k}): pass\n"));
    fast(&[
        ("a.py", "class X: pass\n".into()),
        ("c.py", format!("{stars}class O:\n class I:\n{methods}")),
    ]);
}

#[test]
fn python_calls_in_a_class_of_many_bases() {
    let n = 5500;
    let classes = each(n, |k| format!("class B{k}:\n  def f{k}(self): pass\n"));
    let bases = each(n, |k| format!("B{k},"));
    let calls = each(n, |k| format!("  self.h{k}()\n"));
    fast(&[(
        "a.py",
        format!("{classes}class A({bases}B0):\n def g(self):\n{calls}"),
    )]);
}

#[test]
fn ts_decorated_classes() {
    fast(&[("a.ts", each(25000, |k| format!("@A{k} class B{k}{{}}\n")))]);
}

#[test]
fn java_calls_in_a_class_of_many_interfaces() {
    let n = 8000;
    let types = each(n, |k| format!("interface I{k}{{}}\n"));
    let bases = each(n, |k| format!("I{k},"));
    let calls = each(2200, |k| format!("f{k}();\n"));
    let class = format!("class A extends Z implements {bases}I0{{void g(){{\n{calls}}}}}");
    fast(&[("A.java", types + &class)]);
}

#[test]
fn rust_calls_of_a_method_that_many_traits_have() {
    let n = 3600;
    let traits = each(n, |k| format!("trait T{k}{{fn d(&self){{}}}}\n"));
    let impls = each(n, |k| format!("impl T{k} for S{{}}\n"));
    let calls = "s.d();\n".repeat(n);
    fast(&[
        ("Cargo.toml", "[package]\nname='a'\n".into()),
        (
            "src/lib.rs",
            format!("{traits}struct S;{impls}fn g(s:S){{\n{calls}}}"),
        ),
    ]);
}

#[test]
fn kotlin_calls_of_a_method_with_many_overloads() {
    let calls = each(3200, |k| format!("fun f(a:B{k}){{f(x)}}\n"));
    fast(&[("a.kt", format!("class A{{\n{calls}}}"))]);
}

#[test]
fn csharp_calls_below_many_usings() {
    let n = 6000;
    let usings = each(n, |k| format!("using N{k};\n"));
    let calls = each(n, |k| format!("f{k}();B{k}.f();\n"));
    fast(&[(
        "a.cs",
        format!("{usings}class A{{void g(){{\n{calls}}}}}\n"),
    )]);
}

#[test]
fn java_anonymous_classes() {
    let news = "new In(){void q(){m();}};\n".repeat(9000);
    let text = format!("class A{{ class In{{ void m(){{}} }} void g(){{\n{news}}}}}");
    fast(&[("A.java", text)]);
}

#[test]
fn markdown_spans_of_nested_types() {
    let n = 110;
    let nest = "class A{".repeat(n) + &"}".repeat(n);
    let spans = each(n, |k| format!("`a.java::{}A`\n", "A::".repeat(k)));
    fast(&[("a.java", nest), ("x.md", spans)]);
}

#[test]
fn python_imports_of_one_name() {
    let class = || "class X: pass\n".to_string();
    let imports = each(1100, |k| format!("from m{k} import X\n"));
    let refs = each(5000, |k| format!("def f{k}(a: X): pass\n"));
    fast(&[
        ("a.py", class()),
        ("b.py", class()),
        ("c.py", imports + &refs),
    ]);
}

#[test]
fn pascal_calls_in_a_deep_class() {
    let n = 4500;
    let types = each(n, |k| format!("TA{}=class(TA{k})\nend;\n", k + 1));
    let text = format!(
        "unit a;\ninterface\ntype\n{types}TQ=class(TA{n})\nprocedure g;\nend;\n\
         implementation\nprocedure TQ.g;\nbegin\ncallee();\nend;\nend.\n"
    );
    let mut r = file_from_bytes("a.pas", text.as_bytes());
    let call = r.pas.iter().find(|f| f.ends_with("\tcallee")).unwrap();
    let call = call.strip_suffix("callee").unwrap().to_string();
    r.pas.extend((0..5000).map(|k| format!("{call}f{k}")));
    resolves_fast(&[r]);
}

#[test]
fn pascal_calls_that_change_class() {
    let methods = each(3000, |k| format!("procedure m{k};\n"));
    let class = |c| format!("T{c}=class(TB)\nprocedure g;\nend;\n");
    let body = |c| format!("procedure T{c}.g;\nbegin\ncallee();\nend;\n");
    let (types, bodies) = (each(2, class), each(2, body));
    let text = format!(
        "unit a;\ninterface\ntype\nTB=class\n{methods}end;\n{types}implementation\n{bodies}end.\n"
    );
    let mut r = file_from_bytes("a.pas", text.as_bytes());
    let calls: Vec<String> = (r.pas.iter())
        .filter_map(|f| f.strip_suffix("callee").map(String::from))
        .collect();
    assert_eq!(calls.len(), 2);
    r.pas
        .extend((0..20_000).flat_map(|k| calls.iter().map(move |c| format!("{c}f{k}"))));
    resolves_fast(&[r]);
}

#[test]
fn rust_calls_of_a_method_of_traits_out_of_scope() {
    let n = 2000;
    let traits = each(n, |k| format!("pub trait T{k}{{fn d(&self){{}}}}\n"));
    let impls = each(n, |k| format!("impl T{k} for S{{}}\n"));
    let calls = "s.d();\n".repeat(n);
    for own in ["", "impl S{pub fn d(&self){}}"] {
        let kind = if own.is_empty() { "&self" } else { "self" };
        fast(&[
            ("Cargo.toml", "[package]\nname='a'\n".into()),
            (
                "src/a.rs",
                format!("use crate::S;\n{}{impls}", traits.replace("&self", kind)),
            ),
            (
                "src/lib.rs",
                format!("mod a; pub struct S; {own} fn g(s:S){{\n{calls}}}"),
            ),
        ]);
    }
}

#[test]
fn go_calls_on_a_wide_embedding() {
    let n = 4000;
    let types = each(n, |k| format!("E{k}\n"));
    let calls = each(n, |k| format!("t.f{k}()\nu.f{k}()\n"));
    fast(&[
        ("go.mod", "module m\n".into()),
        (
            "a.go",
            format!(
                "package a\ntype U struct{{T}}\ntype T struct{{\n{types}}}\n\
                 func g(t T, u U){{\n{calls}}}"
            ),
        ),
    ]);
}

#[test]
fn cpp_calls_in_a_class_of_many_bases() {
    let n = 4000;
    let types = each(n, |k| format!("struct B{k}{{}};\n"));
    let bases = each(n, |k| format!("B{k},"));
    let calls = each(1500, |k| format!("f{k}();\n"));
    fast(&[(
        "a.cpp",
        format!("{types}struct A:{bases}B0{{int q;void g(){{\n{calls}}}}};\n"),
    )]);
}

/// `c.py` with `imports`, then `refs`, and two files with the class `X` and its `A`.
fn python_names(imports: &str, refs: &str) {
    let class = || "class X:\n  class A: pass\nclass A: pass\n".to_string();
    fast(&[
        ("a.py", class()),
        ("b.py", class()),
        ("c.py", format!("{imports}{refs}")),
    ]);
}

#[test]
fn python_references_through_imports_of_one_name() {
    let imports = each(1100, |k| format!("from m{k} import X\n"));
    let inner = each(3000, |k| format!("  def f{k}(self, a: X): pass\n"));
    python_names(&imports, &format!("class O:\n class I:\n{inner}"));
    let paths = each(1500, |k| {
        format!("def f{k}(a: X.A): pass\ndef g{k}(a: X.B{k}.A): pass\n")
    });
    python_names(&imports, &paths);
}

#[test]
fn python_references_through_plain_imports() {
    let refs = each(1500, |k| format!("def f{k}(a: X.B{k}.A): pass\n"));
    python_names(&each(2000, |k| format!("import m{k} as X\n")), &refs);
    python_names(&each(2000, |k| format!("import X.m{k}\n")), &refs);
}

#[test]
fn python_fixtures_of_many_imports_and_bases() {
    let n = 2000;
    let fixture =
        "import pytest\n@pytest.fixture\ndef zz(): return Q()\nclass Q:\n  def go(self): pass\n";
    let imports = each(n, |k| format!("from a import z{k}\n"));
    let tests = each(n, |k| format!("def test_f{k}(x): x.go()\n"));
    fast(&[
        ("a.py", "x=1\n".into()),
        ("test_c.py", format!("{fixture}{imports}{tests}")),
    ]);
    let classes = each(n, |k| format!("class B{k}: pass\n"));
    let bases = each(n, |k| format!("B{k},"));
    let tests = each(n, |k| format!("  def test_f{k}(self,x): x.go()\n"));
    fast(&[(
        "test_c.py",
        format!("{fixture}{classes}class TestA({bases}Q):\n{tests}"),
    )]);
}
