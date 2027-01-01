//! Small files written to cost much: each of these took minutes, gigabytes or the whole stack.

use std::collections::BTreeSet;
use std::fmt::Write;

use crate::extract::tests::util::resolve_src;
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
    let n = 18;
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
    src.push_str("type C interface { M0(); Nope }\ntype D interface { M0(); Other(); I18 }\n");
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
