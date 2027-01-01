//! `resolve` on files that are made to be slow: the work for one call, reference or link must not
//! grow with all the types, imports or traits of its file. Each case took more than 15 s in a
//! debug build, and takes about 2 s or less now.

use std::time::Instant;

use crate::extract::{Result, file_from_bytes, resolve};
use crate::testutil::on_worker_stack;

/// Resolves `files` and checks that the time is less than 10 s.
fn fast(files: &[(&str, String)]) {
    on_worker_stack(|| {
        let results: Vec<_> = (files.iter())
            .map(|(f, text)| file_from_bytes(f, text.as_bytes()))
            .collect();
        resolves_fast(&results);
    });
}

fn resolves_fast(results: &[Result]) {
    let names: Vec<String> = results.iter().map(|r| r.file.clone()).collect();
    let start = Instant::now();
    resolve(results, &names, 1);
    let took = start.elapsed();
    assert!(took.as_secs() < 10, "{took:?}");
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

#[test]
fn php_classes_that_use_a_large_trait() {
    let n = 1300;
    let methods = each(n, |k| format!("function m{k}(){{}}\n"));
    let classes = each(n, |k| format!("class C{k}{{use T;}}\n"));
    fast(&[("a.php", format!("<?php\ntrait T{{\n{methods}}}\n{classes}"))]);
}

#[test]
fn markdown_span_with_many_qualifiers() {
    let defs = each(50, |k| format!("class C{k}:\n  def f(self): pass\n"));
    let span = format!("`{}z\\f`\n", "a\\".repeat(2400));
    fast(&[("a.py", defs), ("x.md", span)]);
}

#[test]
fn go_calls_on_a_deep_embedding() {
    let n = 2800;
    let types = each(n, |k| format!("type T{k} struct{{T{}}}\n", k + 1));
    let calls = each(n, |k| format!("t.f{k}()\n"));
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
    let n = 7000;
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
    let n = 7000;
    let types = each(n, |k| format!("interface I{k}{{}}\n"));
    let bases = each(n, |k| format!("I{k},"));
    let calls = each(n, |k| format!("f{k}();\n"));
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
    let calls = each(6000, |k| format!("fun f(a:B{k}){{f(x)}}\n"));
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
    let n = 140;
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
    let n = 1000;
    let types = each(n, |k| format!("TA{}=class(TA{k})\nend;\n", k + 1));
    let text = format!(
        "unit a;\ninterface\ntype\n{types}TQ=class(TA{n})\nprocedure g;\nend;\n\
         implementation\nprocedure TQ.g;\nbegin\ncallee();\nend;\nend.\n"
    );
    let mut r = file_from_bytes("a.pas", text.as_bytes());
    let call = r.pas.iter().find(|f| f.ends_with("\tcallee")).unwrap();
    let call = call.strip_suffix("callee").unwrap().to_string();
    r.pas.extend((0..50_000).map(|k| format!("{call}f{k}")));
    resolves_fast(&[r]);
}
