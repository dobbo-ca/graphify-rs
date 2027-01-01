//! A source file of any content costs its extractor time and memory in proportion to its size.
//! Each file here took quadratic time or memory, or ended the process.

use std::time::Instant;

use crate::extract::pascal::tokens;
use crate::extract::pascal_forms::{mask, py_regex};
use crate::extract::{Result, file_from_bytes, kinds};

/// The facts of `src`, which took minutes where the time is far over linear.
fn read(rel: &str, src: &str) -> Result {
    kinds::register_kinds();
    let start = Instant::now();
    let r = file_from_bytes(rel, src.as_bytes());
    let took = start.elapsed();
    assert!(
        took.as_secs() < 10,
        "{} bytes of {rel}: {took:?}",
        src.len()
    );
    r
}

fn each(n: usize, f: impl Fn(usize) -> String) -> String {
    (0..n).map(f).collect()
}

#[test]
fn bash_loops_around_a_source_do_not_multiply() {
    let loops = each(5, |i| format!("for v{i} in 0 1 2 3 4 5 6 7 8 9; do\n"));
    let path = each(5, |i| format!("${{v{i}}}"));
    let src = format!("{loops}source \"lib/x{path}.sh\"\n{}", "done\n".repeat(5));
    let r = read("a.sh", &src);
    assert_eq!(r.imps.len(), 100, "two loops of five");
    assert!(r.imps.iter().all(|im| im.spec.contains("/x$$$")));

    let words = each(1000, |i| format!("w{i} "));
    let sources = "source lib/$a.sh\n".repeat(300);
    let r = read("a.sh", &format!("for a in {words}; do\n{sources}done\n"));
    let n = r.imps.len();
    assert!((60_000..70_000).contains(&n), "{n}");
}

#[test]
fn bash_a_long_value_is_not_copied_for_each_source() {
    let long = "x".repeat(50_000);
    for value in [&long, &format!("\"$(dirname \"$0\")/{long}\"")] {
        let src = format!("V={value}\n{}", "source \"$V/x.sh\"\n".repeat(200));
        let r = read("a.sh", &src);
        let size: usize = r.imps.iter().map(|im| im.spec.len()).sum();
        assert!(size < 2 * src.len(), "{size} of {}", src.len());
    }
}

#[test]
fn bash_sources_deep_in_groups() {
    let sources = "source lib/$a.sh\n".repeat(1000);
    let src = format!("{}{sources}{}", "{\n".repeat(1000), "}\n".repeat(1000));
    assert_eq!(read("a.sh", &src).imps.len(), 1000);
}

/// A `for` or a function between a command and a `$(..)` in its arguments is around the `source`.
#[test]
fn bash_loop_in_a_process_substitution() {
    for src in [
        "cat <(for f in a b; do echo \"$(source \"lib/$f.sh\"; v)\"; done)\n",
        "g() { cat <(for f in a b; do echo \"$(source \"lib/$f.sh\"; v)\"; done); }\n",
        "cat <(g() { echo \"$(source \"lib/$1.sh\"; v)\"; }; g a; g b)\n",
    ] {
        let r = read("a.sh", src);
        let specs: Vec<&str> = r.imps.iter().map(|im| im.spec.as_str()).collect();
        assert_eq!(specs, ["$/lib/b.sh", "$/lib/a.sh"], "{src}");
    }
}

#[test]
fn markdown_a_long_target_is_not_copied_for_each_use() {
    for link in ["[a][] ", "[a] "] {
        let src = format!("[a]: {}\n\n{}\n", "x".repeat(50_000), link.repeat(500));
        let r = read("a.md", &src);
        let size: usize = r.md_refs.iter().map(|m| m.target.len()).sum();
        assert!(size < 2 * src.len(), "{size} of {}", src.len());
    }
}

#[test]
fn markdown_unclosed_link_targets_on_one_line() {
    read("a.md", &format!("{}\n", "[](<a ".repeat(15_000)));
}

#[test]
fn lua_a_long_module_is_not_copied_for_each_require() {
    let name = "x".repeat(50_000);
    let more = ",require\"b\"".repeat(200);
    let src = format!("local a = require(\"{name}\"){more}\n");
    let r = read("a.lua", &src);
    let size: usize = r.imps.iter().flat_map(|im| &im.up).map(String::len).sum();
    assert!(size < 2 * src.len(), "{size} of {}", src.len());
}

#[test]
fn sql_triggers_after_a_letter_that_is_not_ascii() {
    let glued = "éCREATE TRIGGER x ".repeat(2500);
    let r = read(
        "a.sql",
        &format!("{glued};\nCREATE TRIGGER y %%% after insert ON t"),
    );
    assert!(r.nodes.iter().any(|n| n.label == "y"));
    assert!(!r.nodes.iter().any(|n| n.label == "x"));
    // No head has a table.
    read(
        "a.sql",
        &format!("%%% {}", "CREATE TRIGGER x ".repeat(2500)),
    );
}

#[test]
fn sql_unclosed_top() {
    let updates = "UPDATE TOP ( INTO a ".repeat(3000);
    read(
        "a.sql",
        &format!("CREATE PROCEDURE p AS BEGIN {updates} %%% END"),
    );
}

/// The name was read by a recursion for each `@`.
#[test]
fn sql_name_of_many_links() {
    let name = "@".repeat(200_000);
    read(
        "a.sql",
        &format!("CREATE PROCEDURE p AS BEGIN UPDATE \"{name}\" SET a=1 %%% END"),
    );
}

#[test]
fn razor_nested_code_blocks() {
    let src = "@code{\n".repeat(8000) + &"}".repeat(8000);
    read("a.razor", &src);
    // None closes.
    read("a.razor", &"@code{\n".repeat(20_000));

    let src = "@code{\n@code{\nvoid No() {}\npublic void A() {}\n@code{\npublic void B() {}\n}\n\
               }\n@functions {\npublic void C() {}\n}\n";
    let r = read("a.razor", src);
    let methods: Vec<String> = (r.nodes.iter().skip(1))
        .map(|n| format!("{}@{}", n.label, n.source_location))
        .collect();
    assert_eq!(methods, ["A@L4", "B@L6", "C@L10"]);
}

#[test]
fn swift_many_members_of_one_class() {
    let props = each(6000, |i| format!("  var a{i}: T{i}\n"));
    read("a.swift", &format!("class A {{\n{props}}}\n"));
    let params = each(3000, |i| format!("a{i}: T{i}, "));
    read("a.swift", &format!("func f({params} b: B) {{}}\n"));
}

/// A generic parameter names no type in its declaration, and a type outside it.
#[test]
fn swift_generic_parameters_end_with_their_declaration() {
    let src = "class T {}\nclass U {}\nclass A<T> {\n  func f<U>(a: U, b: T) {}\n  var c: U\n}\n\
               class B {\n  var a: T\n  func g<V>(a: V, u: U) {}\n}\n";
    let r = read("a.swift", src);
    let refs = r.type_refs.iter().map(|t| format!("{}@{}", t.name, t.loc));
    assert_eq!(refs.collect::<Vec<_>>(), ["U@L5", "T@L8", "U@L9"]);
}

#[test]
fn pascal_openers_that_nothing_closes() {
    let unit = "unit a;\ninterface\n";
    let types = each(3000, |i| format!("T{i}=class x "));
    read("a.pas", &format!("{unit}type\n{types}"));
    read(
        "a.pas",
        &format!("{unit}type\n{}", "x< b=class; ".repeat(5000)),
    );
    read("a.pas", &format!("{unit}{}", "{''".repeat(12_000)));
    read("a.pas", &format!("{unit}{}", "(*''".repeat(12_000)));
    read("a.pas", &format!("{unit}{}", "x'''\n".repeat(12_000)));
    let heads = "procedure a( procedure b; ".repeat(3000);
    read("a.pas", &format!("{unit}implementation\n{heads}"));
}

#[test]
fn pascal_routines_before_one_body() {
    let head = "unit a;\ninterface\nimplementation\n";
    let routines = |n: usize| each(n, |i| format!("procedure a{i};\n"));
    let body = "x:=1;\n".repeat(3000);
    read(
        "a.pas",
        &format!("{head}{}begin\n{body}end;\nend.\n", routines(3000)),
    );
    read("a.pas", &format!("{head}{}", routines(3000)));

    // Each takes the next body, as upstream; past the limit only the nearest.
    let body = format!("f;{}\n", " ".repeat(97)).repeat(1000);
    let r = read(
        "a.pas",
        &format!("{head}{}begin\n{body}end;\nend.\n", routines(50)),
    );
    let calls = |of: &str| r.pas.iter().filter(|p| p.contains(of)).count();
    assert_eq!(calls("a49\t"), 1000);
    assert_eq!(calls("a0\t"), 0);
    assert!(calls("c\t") <= 12_000, "{}", calls("c\t"));
}

/// [`tokens`] finds what upstream's `_PAS_TOKEN_RE` does.
#[test]
fn pascal_tokens_are_those_of_the_regexp() {
    let re = py_regex(
        r"(?s)'''[^\S\n]*\n.*?\n[^\S\n]*'''|'(?:''|[^'\n])*'|\{[^}]*\}|\(\*.*?\*\)|//[^\n]*",
    );
    let parts = [
        "'", "'", "''", "'''", "'''\n", "\n'''", "\n", " ", "\u{b}", "\u{a0}", "{", "}", "(*",
        "*)", "(", "*", ")", "/", "//", "x", "é",
    ];
    let mut seed = 1u32;
    for _ in 0..30_000 {
        let mut text = String::new();
        for _ in 0..12 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            text += parts[(seed >> 16) as usize % parts.len()];
        }
        let want = re.find_all_string_index(&text, -1);
        assert_eq!(tokens(&mask(&text)), want, "{text:?}");
    }
}

#[test]
fn swift_generic_functions_deep_in_blocks() {
    let funcs = each(12_000, |i| format!("func f{i}<T>(a: T) {{}}\n"));
    let src = format!("{}{funcs}{}", "do {\n".repeat(4000), "}\n".repeat(4000));
    read("a.swift", &src);
}
