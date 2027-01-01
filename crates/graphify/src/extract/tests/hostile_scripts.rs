//! A source file of any content costs its extractor time and memory in proportion to its size.
//! Each file here took quadratic time or memory, or ended the process.

use std::time::Instant;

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
