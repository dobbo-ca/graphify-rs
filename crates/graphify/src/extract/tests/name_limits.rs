//! D-1370: what one short file makes of long names, deep types and many scopes stays near its size.

use std::time::Instant;

use crate::extract::tests::util::{extract_all, extract_bytes};
use crate::extract::{file_from_bytes, kinds, resolve};
use crate::testutil::on_worker_stack;

fn rep(n: usize, f: impl Fn(usize) -> String) -> String {
    (0..n).map(f).collect()
}

/// `n` times `open` around as many `close`.
fn deep(n: usize, open: &str, close: &str) -> String {
    open.repeat(n) + &close.repeat(n)
}

/// Each source is read and resolved alone. It took longer than the bound before the fix, and takes
/// a small part of it now.
fn quick(rel: &str, sources: &[(&str, String)]) {
    kinds::register_kinds();
    let mut slow = Vec::new();
    for (name, src) in sources {
        let start = Instant::now();
        on_worker_stack(|| {
            let files = [file_from_bytes(rel, src.as_bytes())];
            resolve(&files, &[rel.to_string()], 1);
        });
        let took = start.elapsed();
        if took.as_secs() >= 5 {
            slow.push((name, took));
        }
    }
    assert!(slow.is_empty(), "{slow:?}");
}

#[test]
fn csharp_names_are_quick() {
    let calls = rep(600, |i| format!("X{i}.Y.Z();\n"));
    let long = "A.".repeat(3000);
    quick(
        "a.cs",
        &[
            (
                "long namespace",
                format!("namespace {long}A{{class C{{void M(){{{calls}}}}}}}"),
            ),
            ("deep namespaces", deep(3500, "namespace A{class C{}", "}")),
            (
                "deep types",
                deep(3000, "class A{void M(){M();X.Y.Z();}", "}"),
            ),
        ],
    );
}

#[test]
fn csharp_scopes_are_quick() {
    let usings = rep(2800, |i| format!("using A{i};\n"));
    let fields = rep(2800, |i| {
        format!("class C{i}{{B{i} b;void M(){{b.F();}}}}\n")
    });
    let types = rep(6400, |i| format!("class B{i}{{}}\n"));
    let generic = rep(6400, |i| format!("void M{i}(){{F<int>();}}\n"));
    quick(
        "a.cs",
        &[
            ("usings", usings + &fields),
            (
                "bases",
                rep(3800, |i| format!("class C{i}:C{}{{T f;}}\n", i + 1)),
            ),
            ("generic calls", format!("class A{{{types}{generic}}}")),
        ],
    );
}

#[test]
fn cpp_names_are_quick() {
    quick(
        "a.cpp",
        &[
            (
                "nested types",
                rep(4000, |i| format!("struct A{i}{{struct B{{}};}};\n")),
            ),
            ("deep types", deep(4000, "struct A{", "};")),
            ("deep namespaces", deep(4000, "namespace a{void f(){}", "}")),
            (
                "deep lambdas",
                format!("void g(){{{};}}", deep(1500, "f([](int a){ g(a);", "})")),
            ),
        ],
    );
}

#[test]
fn cpp_scopes_are_quick() {
    let usings = rep(2000, |i| {
        format!("namespace a{i}{{}}using namespace a{i};\n")
    });
    let fns = rep(2000, |i| format!("void f{i}(){{}}\n"));
    let calls = rep(2000, |i| format!("f{i}();z::f{i}();\n"));
    let specs = rep(1500, |i| {
        format!("template<class T>struct B<K{i}<T>>{{}};\n")
    });
    let fields = rep(1500, |i| format!("B<Z{i}> f{i};\n"));
    quick(
        "a.cpp",
        &[
            (
                "using directives",
                format!("{usings}namespace q{{{fns}}}void g(){{{calls}}}"),
            ),
            (
                "specializations",
                format!("template<class T>struct B{{}};{specs}struct A{{{fields}}};"),
            ),
        ],
    );
}

#[test]
fn scala_scopes_are_quick() {
    let types = rep(8000, |i| format!("class B{i}\n"));
    let generators = rep(3500, |i| format!("a{i}<-b{i}.c()\n"));
    quick(
        "a.scala",
        &[
            (
                "deep types",
                rep(2200, |i| format!("class A{i}{{")) + &"}".repeat(2200),
            ),
            ("nested types", format!("object A{{\n{types}}}")),
            (
                "generators",
                format!("class A{{def f()=for{{\n{generators}}}yield 1}}"),
            ),
            (
                "deep blocks",
                format!("class A{{def f()={{{}}}}}", deep(5000, "{x.m();", "}")),
            ),
        ],
    );
}

#[test]
fn vbnet_long_names_are_quick() {
    let types = rep(3000, |i| format!("Class C{i}\nEnd Class\n"));
    let vars = rep(2000, |i| format!("a{i},"));
    let calls = rep(2000, |i| format!("a{i}.F()\n"));
    let long = "A.".repeat(15000);
    quick(
        "a.vb",
        &[
            (
                "namespace",
                format!("Namespace {long}A\n{types}End Namespace"),
            ),
            (
                "type of many variables",
                format!("Class A\nSub M()\nDim {vars}z As {long}B\n{calls}End Sub\nEnd Class"),
            ),
        ],
    );
}

#[test]
fn objc_deep_macro_enums_are_quick() {
    let enums = deep(500, "typedef NS_ENUM(a,b){", "};");
    quick("a.m", &[("enums", format!("@interface Q\n@end\n{enums}"))]);
}

#[test]
fn jvm_types_are_quick() {
    let anonymous = deep(1000, "new A(){void m(){f();", "}};");
    let blank = "\n".repeat(20000);
    let getters = rep(4000, |i| format!("@Getter B f{i};\n"));
    let types = rep(12000, |i| format!("class B{i}{{}}\n"));
    quick(
        "a.java",
        &[
            (
                "anonymous classes",
                format!("class A{{void m(){{{anonymous}}}}}"),
            ),
            (
                "getters",
                format!("{blank}import lombok.Getter;\nclass A{{{getters}}}"),
            ),
            ("nested types", format!("class A{{{types}}}")),
        ],
    );
    let (open, close) = ("class A{".repeat(4500), "}".repeat(4500));
    quick("a.kt", &[("deep types", format!("{open}val a=f(){close}"))]);
}

#[test]
fn ts_deep_namespaces_are_quick() {
    let source = |n: usize, body: &str| {
        let open = rep(n, |i| format!("namespace Abcdefgh{i}{{{body}"));
        open + &"}".repeat(n)
    };
    quick(
        "a.ts",
        &[
            ("classes", source(4000, "class C{m(){}}")),
            ("calls", source(1500, "export function f(){g()};")),
        ],
    );
}

/// Comments, and the code after an open brace, are the children of one node.
#[test]
fn wide_nodes_are_quick() {
    let comments = "//\n".repeat(20000);
    let class = format!("class A{{\n{comments}}}");
    quick("a.cs", &[("C# comments", class.clone())]);
    quick("a.java", &[("Java comments", class.clone())]);
    quick("a.kt", &[("Kotlin comments", class.clone())]);
    quick("a.scala", &[("Scala comments", class)]);
    let errors = rep(8000, |i| format!("a{i}:U = union {{ "));
    quick(
        "a.zig",
        &[
            ("Zig comments", format!("const A=struct{{\n{comments}}};")),
            ("Zig errors", format!("const U = union {{ {errors}")),
        ],
    );
    let errors = rep(8000, |i| format!("void f{i}() {{ B c; c.paint\n"));
    quick(
        "a.cpp",
        &[("C++ errors", format!("struct B {{}};\n{errors}"))],
    );
}

/// The limits hold, and what is inside them is read as before.
#[test]
fn reads_stop_at_the_limits() {
    kinds::register_kinds();
    let binds = |rel: &str, src: String, name: &str| {
        let edges = on_worker_stack(|| extract_all(&[(rel, &src)]));
        edges.iter().any(|e| e.1 == "calls" && e.2.contains(name))
    };
    // A base 200 up, and one 300 up.
    let cs = |n: usize| {
        let chain = rep(n, |i| format!("class C{i}:C{}{{}}\n", i + 1));
        format!("class A:C0{{void M(){{this.Zz();}}}}\n{chain}class C{n}{{public void Zz(){{}}}}")
            + "class O{public void Zz(){}}"
    };
    assert!(binds("a.cs", cs(200), "Zz"));
    assert!(!binds("a.cs", cs(300), "Zz"));
    // The last of many `using`s names the namespace of the base.
    let cs = |n: usize| {
        let usings = rep(n, |i| format!("using A{i};\n"));
        format!("{usings}using N;\nclass A{{void M(B b){{b.Zz();}}}}\n")
            + "namespace N{class B{public void Zz(){}}}namespace O{class B{public void Zz(){}}}"
    };
    assert!(binds("a.cs", cs(200), "Zz"));
    assert!(!binds("a.cs", cs(300), "Zz"));
    let cpp = |n: usize| {
        let types = rep(n, |i| format!("struct B{i}{{}};\n"));
        let bases = rep(n, |i| format!("B{i},"));
        format!("{types}struct O{{void zz();}};struct P{{void zz();}};struct Z{{O f;}};\n")
            + &format!("struct A:{bases}Z{{void m(){{f.zz();}}}};")
    };
    assert!(binds("a.cpp", cpp(200), "zz"));
    assert!(!binds("a.cpp", cpp(300), "zz"));

    // A function 50 namespaces up, and one 100 up.
    let ts = |n: usize| {
        let deep = "namespace B{".repeat(n) + "function f(){zz()}" + &"}".repeat(n);
        format!("namespace A{{function zz(){{}}{deep}}}")
    };
    assert!(binds("a.ts", ts(50), "zz"));
    assert!(!binds("a.ts", ts(100), "zz"));

    let nodes = |rel: &str, src: String| on_worker_stack(|| extract_bytes(rel, src.as_bytes()));
    let types = |rel: &str, src: String| {
        let file = nodes(rel, src);
        file.nodes.iter().filter(|n| n.label == "Aa").count()
    };
    assert_eq!(types("a.cs", deep(100, "class Aa{", "}")), 100);
    assert_eq!(types("a.scala", deep(100, "class Aa{", "}")), 100);
    // The deeper anonymous classes have no node, but no call of them is lost.
    let java = format!(
        "class A{{void m(){{{}}}}}",
        deep(100, "new Aa(){void m(){f();", "}};")
    );
    assert_eq!(nodes("a.java", java.clone()).calls.len(), 100);
    assert_eq!(types("a.java", java), 64);
}

/// A run of comments (`@`) in a list: the places that read the children of such a node.
fn wide(rel: &str, lists: &[&'static str]) {
    let comments = "/**/".repeat(30000);
    let source = |s: &&'static str| (*s, s.replace('@', &comments));
    quick(rel, &lists.iter().map(source).collect::<Vec<_>>());
}

#[test]
fn wide_lists_of_cpp_are_quick() {
    wide(
        "a.cpp",
        &[
            "void g(){int a,@ b;}",
            "int a,@ b;",
            "static void a(int),@ b(int);",
            "class A{int a,@ b;};",
            "class A{void a(),@ b();};",
            "class A{struct{int a,@ b;};};",
            "class A{struct{int a;}@ b;};",
            "typedef int a,@ b;",
            "void g(){typedef int a,@ b;}",
            "void g(int a,@ int b){}",
            "class A{void g(int a,@ int b);};",
            "class A{void g(int a @);};",
            "class A{void g()@const;};",
            "class A{void @g();};",
            "void g(){auto[a,@ b]=f();}",
            "class A:B,@ C{};",
            "class A:B<int,@ C>{};",
            "class A @{};",
            "template<class T,@ class U>class A{};",
            "class A{template<class T>@void g(){}};",
            "class A{friend @void g(){}};",
            "class A{A()@:a(f()){}};",
            "void @g(){f();}",
            "using @a::b;",
            "namespace a @=b;",
            "template<>void @g<int>(){}",
        ],
    );
}

#[test]
fn wide_lists_of_java_are_quick() {
    wide(
        "a.java",
        &[
            "class A{int a,@ b;}",
            "class A{A a=f(),@ b=g();}",
            "interface A{int a=1,@ b=2;}",
            "class A{void m(){A a,@ b;a.f();}}",
            "class A{void m(int a,@ int b){}}",
            "class A{void m(int a @){}}",
            "class A{void m(int @...a){}}",
            "class A{A(int a,@ int b){}}",
            "class A{void m(){f(a,@ b);}}",
            "class A{void m(){g((a,@ b)->a.f());}}",
            "class A{void m(){g((B a,@ B b)->a.f());}}",
            "class A{B<C,@ D>a;}",
            "class A implements B,@ C{}",
            "interface A extends B,@ C{}",
            "class A<T,@ U>{}",
            "record A(int a,@ int b){}",
            "record A(int @a){}",
            "import @a.b.C;",
            "package @a.b;",
            "enum A{B;@void m(){}}",
            "class A{static @int a;}",
            "class A{private @static void m(){}}",
        ],
    );
}

#[test]
fn wide_lists_of_kt_are_quick() {
    wide(
        "a.kt",
        &[
            "class A(val a:B,@ val b:C)",
            "class A(val @a:B)",
            "class A:B(),@ C",
            "class A:B<C,@ D>()",
            "class A<T,@ U>",
            "class A{companion object @{fun m(){}}}",
            "class A{companion object{@fun m(){}}}",
            "fun f(a:A,@ b:B){a.m()}",
            "fun @f(a:A){a.m()}",
            "fun f(a:A)@:B{a.m()}",
            "import @a.b.C",
            "typealias A @=B",
            "enum class A{B{@override fun m(){}}}",
        ],
    );
}

#[test]
fn wide_lists_of_scala_are_quick() {
    wide(
        "a.scala",
        &[
            "class A(val a:B,@ val b:C){def m()=a.f()}",
            "class A(@val a:B){def m()=a.f()}",
            "class A{def m(a:B,@ b:C)=a.f()}",
            "class A{def m(a:B[C,@ D])=a.f()}",
            "extension(@a:B)def m()=a.f()",
        ],
    );
}
