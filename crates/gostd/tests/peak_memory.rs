//! Peak memory on hostile input. Go shares strings and slices where a Rust clone copies them, so
//! a port can need quadratic memory where Go does not.
#![cfg(target_os = "linux")]

use gostd::{regexp::Regexp, toml, xml};

/// The peak resident set of this process so far, in KiB.
fn peak_kib() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmHWM:")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// Runs `f` in a child process (the peak is per process) and fails when it adds over `mib` MiB.
/// `test` is the name of the calling test.
fn adds_at_most(mib: usize, test: &str, f: impl FnOnce()) {
    if std::env::var_os("PEAK_MEMORY_CHILD").is_some() {
        let before = peak_kib();
        f();
        let added = (peak_kib() - before) / 1024;
        assert!(added <= mib, "{added} MiB, want at most {mib}");
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture"])
        .env("PEAK_MEMORY_CHILD", "1")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{}: {err}", out.status);
}

/// 40 KB: each element name took a copy of the namespace URI.
#[test]
fn xml_long_namespace_is_not_copied_per_element() {
    let src = format!(
        "<project xmlns=\"{}\">{}</project>",
        "n".repeat(20_000),
        "<b/>".repeat(5_000)
    );
    adds_at_most(32, "xml_long_namespace_is_not_copied_per_element", || {
        let root = xml::unmarshal_element(src.as_bytes()).unwrap();
        assert_eq!(root.children.len(), 5_000);
    });
}

/// 8 KB: each open inline table held two copies of its key path, one `String` per part.
#[test]
fn toml_nested_inline_tables_do_not_copy_the_key_path() {
    let src = format!("k = {}1{}\n", "{a=".repeat(2_000), "}".repeat(2_000));
    adds_at_most(
        64,
        "toml_nested_inline_tables_do_not_copy_the_key_path",
        || assert!(toml::decode(src.as_bytes()).is_ok()),
    );
}

/// 100 bytes: each repetition took a copy of the rune table of `\pL`.
#[test]
fn regexp_repeat_does_not_copy_the_rune_table() {
    let pattern = format!("(?:{}){{1000}}", r"\pL".repeat(30));
    adds_at_most(64, "regexp_repeat_does_not_copy_the_rune_table", || {
        assert!(Regexp::compile(&pattern).is_ok());
    });
}
