//! `show NAME`: the full source body of a symbol (graphify-rs-a9n.3). Neither upstream 0.9.127
//! nor graphify-go has it; it replaces `grep -A30` and `sed '/^func X/,/^}/p'`.

#![allow(clippy::disallowed_methods)] // no graphify-go twin

mod common;

use common::{Run, TempDir, run_in};

const APP_PY: &str = "\
# app module



def alpha():
    return beta()
    # prose about alpha


def beta():
    return gamma()



def gamma():
    return 42



class Widget:

    def run(self):
        return gamma()
";

fn node(id: &str, label: &str, loc: &str, ft: &str, extra: &str) -> String {
    format!(
        r#"{{"id":"{id}","label":"{label}","file_type":"{ft}","source_file":"app.py","source_location":"{loc}"{extra}}}"#
    )
}

fn fixture(alpha_extra: &str) -> TempDir {
    let d = TempDir::new();
    d.write("app.py", APP_PY);
    let nodes = [
        node("app", "app.py", "L1", "code", ""),
        node("alpha", "alpha()", "L5", "code", alpha_extra),
        node("beta", "beta()", "L10", "code", ""),
        node("gamma", "gamma()", "L15", "code", ""),
        node("widget", "Widget", "L20", "code", ""),
        node("run", ".run()", "L22", "code", ""),
        // prose inside alpha's body: not a symbol, so not a boundary
        node("prose", "prose about alpha", "L7", "rationale", ""),
    ];
    let links = [
        r#"{"source":"widget","target":"run","relation":"method","confidence":"EXTRACTED"}"#,
        r#"{"source":"app","target":"widget","relation":"contains","confidence":"EXTRACTED"}"#,
    ];
    d.write(
        "graphify-out/graph.json",
        &format!(
            r#"{{"directed":true,"multigraph":false,"graph":{{}},"nodes":[{}],"links":[{}]}}"#,
            nodes.join(","),
            links.join(",")
        ),
    );
    d
}

fn show(d: &TempDir, name: &str) -> Run {
    run_in(d.path(), &["show", name], &[])
}

#[test]
fn show_prints_the_body_up_to_the_next_symbol_without_trailing_blank_lines() {
    let r = show(&fixture(""), "alpha");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert_eq!(
        r.stdout,
        "app.py:5-7\ndef alpha():\n    return beta()\n    # prose about alpha\n"
    );
    let r = show(&fixture(""), "gamma");
    assert_eq!(r.stdout, "app.py:15-16\ndef gamma():\n    return 42\n");
}

#[test]
fn show_a_class_includes_its_methods() {
    let r = show(&fixture(""), "Widget");
    assert_eq!(
        r.stdout,
        "app.py:20-23\nclass Widget:\n\n    def run(self):\n        return gamma()\n"
    );
}

#[test]
fn show_a_method_runs_to_the_end_of_the_file() {
    let r = show(&fixture(""), "Widget.run");
    assert_eq!(
        r.stdout,
        "app.py:22-23\n    def run(self):\n        return gamma()\n"
    );
}

#[test]
fn show_uses_the_recorded_end_line_when_the_extractor_has_one() {
    let r = show(&fixture(r#","attributes":{"end_line":"6"}"#), "alpha");
    assert_eq!(r.stdout, "app.py:5-6\ndef alpha():\n    return beta()\n");
}

#[test]
fn show_ambiguous_exits_3_and_not_found_exits_4() {
    let d = fixture("");
    d.write(
        "graphify-out/graph.json",
        &std::fs::read_to_string(d.join("graphify-out/graph.json"))
            .unwrap()
            .replace(r#""nodes":["#, r#""nodes":[{"id":"x","label":"alpha()","file_type":"code","source_file":"app.py","source_location":"L10"},"#),
    );
    assert_eq!(show(&d, "alpha").code, Some(3));
    assert_eq!(show(&d, "nope").code, Some(4));
}

#[test]
fn show_cuts_a_long_body_and_says_where_to_read_on() {
    let d = TempDir::new();
    let body: String = (1..=300).map(|i| format!("line {i}\n")).collect();
    d.write("big.txt", &body);
    d.write(
        "graphify-out/graph.json",
        r#"{"nodes":[{"id":"big","label":"big()","file_type":"code","source_file":"big.txt","source_location":"L1"}],"links":[]}"#,
    );
    let r = show(&d, "big");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(
        r.stdout.starts_with("big.txt:1-300\nline 1\n"),
        "{}",
        r.stdout
    );
    assert!(r.stdout.contains("\nline 200\n"));
    assert!(!r.stdout.contains("line 201\n"));
    assert!(
        r.stdout
            .ends_with("... 100 more lines; read on from big.txt:201\n"),
        "{}",
        r.stdout
    );
}
