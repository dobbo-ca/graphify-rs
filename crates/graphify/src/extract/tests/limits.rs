//! Small files written to cost much: each of these took minutes, gigabytes or the whole stack.

use std::collections::BTreeSet;
use std::fmt::Write;

use crate::extract::tests::util::{extract_bytes, resolve_src};
use crate::testutil::on_worker_stack;

/// The edges of `srcs` with this relation, as `file:label file:label`. It must not take 5 s.
fn edges(srcs: &[(&str, &str)], relation: &str) -> BTreeSet<String> {
    let start = std::time::Instant::now();
    let (_, edges) = on_worker_stack(|| resolve_src(srcs));
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    let of = edges.into_iter().filter(|[_, rel, _]| rel == relation);
    of.map(|[from, _, to]| format!("{from} {to}")).collect()
}

/// Each interface embeds both of the level below: the ways down to `I0` double with each level.
#[test]
fn go_interfaces_that_share_embeds() {
    let n = 22;
    let mut src = "package p\ntype T struct{}\n".to_string();
    for i in 0..=n {
        let embeds = match i {
            0 => String::new(),
            i => format!("; I{0}; J{0}", i - 1),
        };
        for t in ["I", "J"] {
            writeln!(src, "type {t}{i} interface {{ M{i}(){embeds} }}").unwrap();
        }
        writeln!(src, "func (t T) M{i}() {{}}").unwrap();
    }
    // A cycle, an unknown embed, and one more name than any type has.
    src.push_str("type A interface { M0(); B }\ntype B interface { M1(); A }\n");
    src.push_str("type C interface { M0(); Nope }\n");
    writeln!(src, "type D interface {{ M0(); Other(); I{n} }}").unwrap();
    let got = edges(&[("a.go", &src)], "dispatches_to");
    let want =
        (0..=n).flat_map(|i| ["I", "J"].map(|t| format!("a.go:{t}{i}.M{i}() a.go:T.M{i}()")));
    assert_eq!(got, want.collect());
}

/// `a.rs` and `a/mod.rs` both declare the next `a`: the ways from a file to the crate root double
/// with each level.
#[test]
fn rust_modules_with_two_files() {
    let src = "mod a; pub fn g() { crate::f(); super::g(); }\n";
    let mut files = vec![("src/lib.rs".to_string(), "mod a; pub fn f() {}\n")];
    let mut dir = "src".to_string();
    for _ in 0..19 {
        files.push((format!("{dir}/a.rs"), src));
        dir += "/a";
        files.push((format!("{dir}/mod.rs"), src));
    }
    let files: Vec<(&str, &str)> = files.iter().map(|(f, s)| (f.as_str(), *s)).collect();
    let got = edges(&files, "calls");
    assert!(
        got.contains(&format!("{dir}/mod.rs:g() src/lib.rs:f()")),
        "{got:?}"
    );
}

/// Every name is a re-export of the next one of the same file.
#[test]
fn js_chain_of_re_exports() {
    let n = 1200;
    let mut src = format!("export function x{n}() {{}}\n");
    for i in 0..n {
        writeln!(src, "export {{ x{} as x{i} }} from \"./a\";", i + 1).unwrap();
    }
    let b = "import { x0 } from './a';\nimport { y0 } from './c';\n";
    // A cycle that one name leaves.
    let c = "export { y1 as y0 } from './c';\nexport * from './d';\n";
    let d = "export * from './c';\nexport function y1() {}\n";
    let got = edges(
        &[("a.js", &src), ("b.js", b), ("c.js", c), ("d.js", d)],
        "imports",
    );
    let want = [
        format!("b.js:b.js a.js:x{n}()"),
        "b.js:b.js d.js:y1()".into(),
    ];
    assert_eq!(got, want.into());
}

#[test]
fn python_chain_of_import_aliases() {
    let n = 3000;
    let mut src = String::new();
    for i in 0..n {
        writeln!(src, "from m import x{} as x{i}", i + 1).unwrap();
    }
    writeln!(src, "def x{n}(): pass").unwrap();
    // A cycle with no definition.
    for i in 0..n {
        writeln!(src, "from m import y{} as y{i}", (i + 1) % n).unwrap();
    }
    let use_ = "from m import x0, y7\ndef f():\n    x0()\n    y7()\n";
    let got = edges(&[("m.py", &src), ("b.py", use_)], "calls");
    assert_eq!(got, [format!("b.py:f() m.py:x{n}()")].into());
}

/// Two imports of each name, and a chain that ends in no definition, each name of it called.
#[test]
fn python_chain_of_names_with_two_imports() {
    let n = 3000;
    let (mut src, mut use_) = (String::new(), "from m import x0\n".to_string());
    for i in 0..n {
        let import = format!("from m import x{} as x{i}", i + 1);
        writeln!(src, "try:\n    {import}\nexcept E:\n    {import}").unwrap();
        writeln!(src, "from m import z{} as z{i}", i + 1).unwrap();
        writeln!(use_, "from m import z{i}\ndef g{i}():\n    z{i}()").unwrap();
    }
    writeln!(src, "def x{n}(): pass").unwrap();
    use_.push_str("def f():\n    x0()\n");
    let got = edges(&[("m.py", &src), ("b.py", &use_)], "calls");
    assert_eq!(got, [format!("b.py:f() m.py:x{n}()")].into());
}

/// Each type kept a copy of all the names that the types around it see.
#[test]
fn scala_types_nested_deep() {
    let n = 3000;
    let mut src = "class A {\n".to_string();
    for i in 0..n {
        writeln!(src, "class N{i}[T{i}] extends B{i} {{").unwrap();
    }
    writeln!(src, "def f(x: N1): T1 = null\n{}", "}\n".repeat(n)).unwrap();
    // Outside of `N0`, what it declares is no type, and its parameter is none of `Z`.
    src.push_str("class Z { def g(x: N1, y: T0): N0 = null }\n}\nclass T0\n");
    let got = edges(&[("a.scala", &src)], "references");
    let want = [
        format!("a.scala:N{}.f() a.scala:N1", n - 1),
        "a.scala:Z.g() a.scala:N0".into(),
        "a.scala:Z.g() a.scala:T0".into(),
    ];
    assert_eq!(got, want.into());
}

/// Nine ways on from each class, eight levels up, and the field is on none of them but the last.
#[test]
fn ts_field_of_a_base_with_many_ways_up() {
    let mut src = "class Q { m() {} }\n".to_string();
    for (level, a, b) in (0..7).flat_map(|l| (0..81).map(move |i| (l, i / 9, i % 9))) {
        let up = level + 1;
        writeln!(src, "class L{level}_{a} extends L{up}_{b} {{ q{b}: Q; }}").unwrap();
    }
    (0..9).for_each(|a| writeln!(src, "class L7_{a} {{ last{a}: Q; }}").unwrap());
    src.push_str("class S extends L0_0 {\n");
    (0..10).for_each(|i| writeln!(src, "r{i}() {{ this.z{i}.m(); }}").unwrap());
    src.push_str("ok() { this.last8.m(); }\n}\n");
    let got = edges(&[("a.ts", &src)], "calls");
    assert_eq!(got, ["a.ts:S.ok() a.ts:Q.m()".to_string()].into());
}

/// D-1361: each call of `x.g().g()...` kept the text of all the calls before it.
#[test]
fn a_call_chain_keeps_little_text() {
    let g = "g".repeat(40);
    let chain = |op: &str| format!("{op}{g}()").repeat(400);
    let (dots, colons, arrows) = (chain("."), chain(":"), chain("->"));
    for (rel, src) in [
        ("a.c", format!("void f() {{ x{dots}; }}")),
        ("a.cpp", format!("void f() {{ x{dots}; }}")),
        ("a.go", format!("package p\nfunc f() {{ x{dots} }}\n")),
        ("a.java", format!("class A {{ void f() {{ x{dots}; }} }}")),
        ("a.js", format!("function f() {{ x{dots}; }}\n")),
        ("a.kt", format!("fun f() {{ x{dots} }}")),
        ("a.lua", format!("function f() x{dots} end")),
        ("b.lua", format!("function f() x{colons} end")),
        ("a.php", format!("<?php function f() {{ $x{arrows}; }}\n")),
        ("a.py", format!("def f():\n    x{dots}\n")),
        ("a.rs", format!("fn f() {{ x{dots}; }}\n")),
        ("a.scala", format!("object A {{ def f() = {{ x{dots} }} }}")),
        ("a.swift", format!("func f() {{ x{dots} }}\n")),
    ] {
        let r = on_worker_stack(|| extract_bytes(rel, src.as_bytes()));
        assert!(!r.over_budget && r.nodes.len() > 1, "{rel}: not read");
        let text = r.call_text.iter().chain(&r.cpp_types).map(String::len);
        let text: usize = text.sum();
        assert!(text < 1_000_000, "{rel}: {text} bytes");
    }
}

/// D-1361: a long receiver still names what it names: its first and its last name.
#[test]
fn a_long_receiver_keeps_its_ends() {
    let arg = "'x', ".repeat(400);
    let src = format!("import m\ndef f():\n    m.g([{arg}]).K.h()\n");
    let r = extract_bytes("a.py", src.as_bytes());
    let recv = r
        .calls
        .iter()
        .map(|c| r.call(c).recv)
        .find(|r| r.len() > 200);
    let recv = recv.expect("a long receiver");
    assert!(
        recv.starts_with("m.g(['x'") && recv.ends_with("]).K") && recv.len() < 300,
        "{recv}"
    );
}

/// The arguments of a specialization tell it from the others, however long they are.
#[test]
fn cpp_call_of_a_long_specialization() {
    let args = vec!["T0<int>"; 200].join(",");
    let src = format!(
        "template<class T> struct T0 {{}};\ntemplate<class... T> struct Box {{}};\n\
         template<> struct Box<{args}> {{ static void make() {{}} }};\n\
         void f() {{ Box<{args}>::make(); }}\n"
    );
    let got = edges(&[("a.cpp", &src)], "calls");
    assert_eq!(got.len(), 1, "{got:?}");
}

/// D-1360: an id holds the ids of all that is around it.
#[test]
fn ids_and_labels_have_a_limit() {
    let n = 300;
    let nest: String = (0..n)
        .map(|i| format!("class N{i}{} {{\n", "x".repeat(40)))
        .collect();
    let nest = nest + &"};\n".repeat(n);
    let long = "X".repeat(20_000);
    let members = |f: &dyn Fn(usize) -> String| (0..200).map(f).collect::<String>();
    for (rel, src) in [
        ("a.cs", nest.clone()),
        ("a.groovy", nest.clone()),
        ("a.cpp", nest.clone()),
        ("a.scala", nest),
        (
            "a.ts",
            format!("namespace {} {{", "x".repeat(40)).repeat(n) + "class C {}" + &"}".repeat(n),
        ),
        (
            // A pattern in a pattern: only the outer one keeps its text.
            "c.ts",
            (0..n)
                .map(|i| format!("export const {{ a{i}{} = () => {{\n", "x".repeat(40)))
                .collect::<String>()
                + &"}} = b;\n".repeat(n),
        ),
        (
            "b.swift",
            format!(
                "class {long} {{\n{}}}\n",
                members(&|i| format!("func a{i}() {{}}\n"))
            ),
        ),
        (
            "B.java",
            format!(
                "class {long} {{\n{}}}\n",
                members(&|i| format!("void a{i}() {{}}\n"))
            ),
        ),
        (
            "b.erl",
            format!(
                "-module(x{long}).\n{}",
                members(&|i| format!("a{i}() -> ok.\n"))
            ),
        ),
        (
            "b.r",
            format!(
                "{long} <- function() {{\n{}}}\n",
                members(&|i| format!("a{i} <- function() 1\n"))
            ),
        ),
        (
            "c.r",
            format!(
                "`{long}` <- function() {{\n{}}}\n",
                members(&|i| format!("a{i} <- function() 1\n"))
            ),
        ),
        (
            "b.f90",
            format!(
                "module x{long}\n{}end module\n",
                "integer :: a\n".repeat(200)
            ),
        ),
    ] {
        let r = on_worker_stack(|| extract_bytes(rel, src.as_bytes()));
        assert!(!r.over_budget && r.nodes.len() > 1, "{rel}: not read");
        let text: usize = r.nodes.iter().map(|n| n.id.len() + n.label.len()).sum();
        assert!(text < 1_000_000, "{rel}: {text} bytes");
        // The paths of the types.
        let text = r.cs_nested.iter().chain(&r.cpp_types).map(String::len);
        let text: usize = text.sum();
        assert!(text < 1_500_000, "{rel}: {text} bytes");
        let ids: BTreeSet<&str> = r.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids.len(), r.nodes.len(), "{rel}");
        assert!(
            ids.len() > 199 || rel == "a.ts" || rel == "b.f90",
            "{rel}: {}",
            ids.len()
        );
    }
}

/// D-1360: generated API clients export hundreds of names in one pattern, which is one node.
#[test]
fn a_long_pattern_keeps_its_names() {
    let names: String = (0..300).map(|i| format!("  useGet{i}Query,\n")).collect();
    let src = format!("export const {{\n{names}}} = api;\n");
    let r = on_worker_stack(|| extract_bytes("a.ts", src.as_bytes()));
    let found = |name: &str| r.nodes.iter().any(|n| n.label.contains(name));
    assert!((0..300).all(|i| found(&format!("useGet{i}Query"))));
}
