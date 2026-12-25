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
    let body: String = std::iter::once("head\n".to_string())
        .chain((2..=300).map(|i| format!("    line {i}\n")))
        .collect();
    d.write("big.txt", &body);
    d.write(
        "graphify-out/graph.json",
        r#"{"nodes":[{"id":"big","label":"big()","file_type":"code","source_file":"big.txt","source_location":"L1"}],"links":[]}"#,
    );
    let r = show(&d, "big");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(
        r.stdout.starts_with("big.txt:1-300\nhead\n    line 2\n"),
        "{}",
        r.stdout
    );
    assert!(r.stdout.contains("\n    line 200\n"));
    assert!(!r.stdout.contains("line 201\n"));
    assert!(
        r.stdout
            .ends_with("... 100 more lines; read on from big.txt:201\n"),
        "{}",
        r.stdout
    );
}

// ---------------------------------------------------------------- where a body ends (review of #203)

/// A repo of one source file `file` and a graph of `(id, label, line)` nodes (`code`) and
/// `(source, target, relation)` links.
fn repo(
    file: &str,
    text: &str,
    nodes: &[(&str, &str, u32)],
    links: &[(&str, &str, &str)],
) -> TempDir {
    let d = TempDir::new();
    d.write(file, text);
    let ns: Vec<String> = nodes
        .iter()
        .map(|(id, label, line)| {
            format!(
                r#"{{"id":"{id}","label":"{label}","file_type":"code","source_file":"{file}","source_location":"L{line}"}}"#
            )
        })
        .collect();
    let ls: Vec<String> = links
        .iter()
        .map(|(s, t, r)| {
            format!(
                r#"{{"source":"{s}","target":"{t}","relation":"{r}","confidence":"EXTRACTED"}}"#
            )
        })
        .collect();
    d.write(
        "graphify-out/graph.json",
        &format!(
            r#"{{"directed":true,"multigraph":false,"graph":{{}},"nodes":[{}],"links":[{}]}}"#,
            ns.join(","),
            ls.join(",")
        ),
    );
    d
}

#[test]
fn show_an_enum_includes_its_members_and_a_struct_its_fields() {
    let java = "package p;\n\npublic enum Color {\n    RED,\n    GREEN;\n    int rank() { return 1; }\n}\n";
    let d = repo(
        "Color.java",
        java,
        &[("c", "Color", 3), ("r", "RED", 4), ("g", "GREEN", 5)],
        &[("c", "r", "case_of"), ("c", "g", "case_of")],
    );
    let r = show(&d, "Color");
    assert!(r.stdout.starts_with("Color.java:3-7\n"), "{}", r.stdout);
    assert!(r.stdout.ends_with("}\n"), "{}", r.stdout);
    let go = "package p\n\ntype Point struct {\n\tX int\n\tY int\n}\n\nfunc F() {}\n";
    let d = repo(
        "p.go",
        go,
        &[("p", "Point", 3), ("x", "X", 4), ("f", "F()", 8)],
        &[("p", "x", "defines")],
    );
    let r = show(&d, "Point");
    assert_eq!(
        r.stdout,
        "p.go:3-6\ntype Point struct {\n\tX int\n\tY int\n}\n"
    );
}

#[test]
fn show_drops_the_next_symbols_doc_comment_and_later_declarations() {
    let go = "package p\n\nfunc clamp() {\n\treturn\n}\n\nconst max = 3\n\n// SetX sets x.\n// It is long.\nfunc SetX() {\n}\n";
    let d = repo("p.go", go, &[("a", "clamp()", 3), ("b", "SetX()", 12)], &[]);
    assert_eq!(
        show(&d, "clamp").stdout,
        "p.go:3-5\nfunc clamp() {\n\treturn\n}\n"
    );
    let rs = "fn a() {\n    1\n}\n\n/// Doc for b.\n#[inline]\nfn b() {}\n";
    let d = repo("l.rs", rs, &[("a", "a()", 1), ("b", "b()", 7)], &[]);
    assert_eq!(show(&d, "a").stdout, "l.rs:1-3\nfn a() {\n    1\n}\n");
    // a one-line symbol is one line, with its own attribute
    assert_eq!(show(&d, "b").stdout, "l.rs:6-7\n#[inline]\nfn b() {}\n");
}

#[test]
fn show_a_last_member_stops_before_the_enclosing_close() {
    let java = "class Holder {\n    void first() {\n    }\n    void last() {\n    }\n}\n";
    let d = repo(
        "H.java",
        java,
        &[
            ("h", "Holder", 1),
            ("f", ".first()", 2),
            ("l", ".last()", 4),
        ],
        &[("h", "f", "method"), ("h", "l", "method")],
    );
    assert_eq!(
        show(&d, "Holder.last").stdout,
        "H.java:4-5\n    void last() {\n    }\n"
    );
    let py = "class Widget:\n    def last(self):\n        return 1\n\n\nif __name__ == \"__main__\":\n    Widget()\n";
    let d = repo(
        "w.py",
        py,
        &[("w", "Widget", 1), ("l", ".last()", 2)],
        &[("w", "l", "method")],
    );
    assert_eq!(
        show(&d, "Widget.last").stdout,
        "w.py:2-3\n    def last(self):\n        return 1\n"
    );
}

#[test]
fn show_includes_leading_decorators_and_not_the_next_ones() {
    let py = "@deco\ndef one():\n    return 1\n\n\n@functools.lru_cache(maxsize=1)\n@other\ndef cached():\n    return 2\n";
    let d = repo("d.py", py, &[("o", "one()", 2), ("c", "cached()", 8)], &[]);
    assert_eq!(
        show(&d, "one").stdout,
        "d.py:1-3\n@deco\ndef one():\n    return 1\n"
    );
    assert_eq!(
        show(&d, "cached").stdout,
        "d.py:6-9\n@functools.lru_cache(maxsize=1)\n@other\ndef cached():\n    return 2\n"
    );
}

#[test]
fn show_warns_when_the_source_changed_after_the_build() {
    let go = "package p\n\nfunc NewPoint() {\n}\n";
    let d = repo("s.go", go, &[("n", "NewPoint()", 3)], &[]);
    let fresh = show(&d, "NewPoint");
    assert_eq!(fresh.stderr, "");
    d.write("s.go", &format!("// a\n// b\n// c\n{go}"));
    let r = show(&d, "NewPoint");
    assert_eq!(r.code, Some(0));
    assert!(
        r.stderr
            .contains("warning: s.go:3 does not mention NewPoint")
            && r.stderr.contains("graphify update"),
        "{}",
        r.stderr
    );
}

#[test]
fn show_does_not_warn_when_the_name_is_below_the_start_line() {
    let c = "static int\nfoo(int a)\n{\n    return a;\n}\n";
    let d = repo("f.c", c, &[("f", "foo()", 1)], &[]);
    assert_eq!(show(&d, "foo").stderr, "");
    let cpp = "static const Foo&\nbar(int a)\n{\n    return g[a];\n}\n";
    let d = repo("f.cpp", cpp, &[("b", "bar()", 1)], &[]);
    assert_eq!(show(&d, "bar").stderr, "");
    let java = "class A {\n    @Override\n    public void run() {\n    }\n}\n";
    let d = repo("A.java", java, &[("r", ".run()", 2)], &[]);
    assert_eq!(show(&d, "run").stderr, "");
}

#[cfg(unix)]
#[test]
fn show_does_not_follow_a_symlink_out_of_the_root() {
    let d = repo("lnk/passwd", "x", &[("d", "d()", 1)], &[]);
    let outside = TempDir::new();
    outside.write("passwd", "root:x:0:0\n");
    std::fs::remove_dir_all(d.join("lnk")).unwrap();
    std::os::unix::fs::symlink(outside.path(), d.join("lnk")).unwrap();
    let r = show(&d, "d");
    assert_eq!(r.code, Some(4), "{}", r.stdout);
    assert!(!r.stdout.contains("root:x"), "{}", r.stdout);
    assert!(r.stderr.contains("no source for d()"), "{}", r.stderr);
}

#[test]
fn show_does_not_print_a_binary_file() {
    let d = repo("b.bin", "x", &[("b", "b()", 1)], &[]);
    std::fs::write(d.join("b.bin"), b"ab\0\x1b[31mcd\nmore\n").unwrap();
    let r = show(&d, "b");
    assert_eq!(r.code, Some(4), "{}", r.stdout);
    assert_eq!(r.stdout, "");
}

/// #319: text in column 0 inside a multi-line string does not end the body.
#[test]
fn show_takes_the_end_line_from_a_parse_of_the_file() {
    for (file, src, loc, want) in [
        (
            "a.py",
            "def q():\n    s = \"\"\"\nSELECT 1\n\"\"\"\n    return s\n\n\ndef r():\n    pass\n",
            "L1",
            "a.py:1-5\ndef q():\n    s = \"\"\"\nSELECT 1\n\"\"\"\n    return s\n",
        ),
        (
            "a.go",
            "package a\n\nfunc q() string {\n\ts := `\nSELECT 1\n`\n\treturn s\n}\n",
            "L3",
            "a.go:3-8\nfunc q() string {\n\ts := `\nSELECT 1\n`\n\treturn s\n}\n",
        ),
        // a method that opens a class body: the body's block starts on its line too
        (
            "b.py",
            "class W:\n    def q(self): pass\n    def r(self):\n        pass\n",
            "L2",
            "b.py:2-2\n    def q(self): pass\n",
        ),
    ] {
        let d = TempDir::new();
        d.write(file, src);
        d.write(
            "graphify-out/graph.json",
            &format!(
                r#"{{"directed":true,"multigraph":false,"graph":{{}},"nodes":[{{"id":"q","label":"q()","file_type":"code","source_file":"{file}","source_location":"{loc}"}},{{"id":"r","label":"r()","file_type":"code","source_file":"{file}","source_location":"L3"}}],"links":[]}}"#
            ),
        );
        let r = show(&d, "q");
        assert_eq!(r.stdout, want, "{}", r.stderr);
    }
}

/// A parse error in the body gives no parsed answer (not the signature alone), and a construct
/// that opens on the symbol's line does not extend the symbol.
#[test]
fn show_parse_errors_and_wrappers_do_not_move_the_end() {
    for (file, src, loc, label, want) in [
        (
            "a.c",
            "int walk(struct list *h,\n         int n)\n{\n    struct node *p;\n    list_for_each_entry(p, h, node) {\n        n++;\n    }\n    return n;\n}\n",
            "L1",
            "walk()",
            "a.c:1-9\n",
        ),
        (
            "a.py",
            "def walk(\n    a,\n    b,\n):\n    x = foo(1 2)\n    return x\n",
            "L1",
            "walk()",
            "a.py:1-6\n",
        ),
        (
            "a.cpp",
            "namespace a { class B {\n  int x;\n};\nclass C {\n  int y;\n};\n}\n",
            "L1",
            "B",
            "a.cpp:1-3\n",
        ),
    ] {
        let d = TempDir::new();
        d.write(file, src);
        d.write(
            "graphify-out/graph.json",
            &format!(
                r#"{{"directed":true,"multigraph":false,"graph":{{}},"nodes":[{{"id":"q","label":"{label}","file_type":"code","source_file":"{file}","source_location":"{loc}"}}],"links":[]}}"#
            ),
        );
        let r = show(&d, label.trim_end_matches("()"));
        assert!(
            r.stdout.starts_with(want),
            "{file}: {}{}",
            r.stdout,
            r.stderr
        );
    }
}

#[test]
fn show_reads_a_moved_tree_with_a_relative_graphify_out() {
    let d = TempDir::new();
    d.write("tree/a.py", "def alpha():\n    pass\n");
    d.write(
        "tree/gout/graph.json",
        r#"{"nodes":[{"id":"a","label":"alpha()","file_type":"code","source_file":"a.py","source_location":"L1"}],"links":[]}"#,
    );
    // the marker of where the tree was before it moved
    d.write("tree/gout/.graphify_root", "/nonexistent/tree");
    // the caller's own output directory
    d.write("gout/graph.json", r#"{"nodes":[],"links":[]}"#);
    let args = ["show", "alpha", "--graph", "tree/gout/graph.json"];
    let r = run_in(d.path(), &args, &[("GRAPHIFY_OUT", "gout")]);
    assert!(
        r.stdout.contains("def alpha():"),
        "{}{}",
        r.stdout,
        r.stderr
    );
}
