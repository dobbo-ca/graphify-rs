//! #1017, #1011: each line of a repeated call is kept (`also_seen`) for Python, PHP and Blood.

mod common;

use common::{Run, TempDir, run_in};
use gostd::json::Value;

fn go(d: &TempDir, args: &[&str]) -> Run {
    let r = run_in(d.path(), args, &[]);
    assert_eq!(r.code, Some(0), "{args:?}: {}{}", r.stdout, r.stderr);
    r
}

fn text<'a>(o: &'a Value, key: &str) -> &'a str {
    let Value::Object(o) = o else {
        panic!("no object")
    };
    match o.get(key) {
        Some(Value::String(s)) => s,
        _ => "",
    }
}

fn list<'a>(o: &'a Value, key: &str) -> &'a [Value] {
    let Value::Object(o) = o else {
        panic!("no object")
    };
    match o.get(key) {
        Some(Value::Array(a)) => a,
        _ => &[],
    }
}

/// The lines of the one `relation` link between the nodes labelled `from` and `to`.
fn sites(d: &TempDir, from: &str, to: &str, relation: &str) -> Vec<String> {
    let path = d.path().join("graphify-out/graph.json");
    let v: Value = gostd::json::unmarshal(&std::fs::read(path).unwrap()).unwrap();
    let id = |label: &str| {
        let mut all = list(&v, "nodes")
            .iter()
            .filter(|n| text(n, "label") == label);
        let n = all.next().unwrap_or_else(|| panic!("no node {label}"));
        text(n, "id").to_string()
    };
    let (from, to) = (id(from), id(to));
    let links: Vec<&Value> = (list(&v, "links").iter())
        .filter(|l| text(l, "source") == from && text(l, "target") == to)
        .filter(|l| text(l, "relation") == relation)
        .collect();
    assert_eq!(links.len(), 1, "{from} {relation} {to}");
    let mut lines: Vec<String> = (std::iter::once(links[0]))
        .chain(list(links[0], "also_seen"))
        .map(|l| text(l, "source_location").to_string())
        .collect();
    lines.sort_by_key(|l| l[1..].parse::<u32>().unwrap_or(0));
    lines
}

#[test]
fn python_nested_and_indirect_repeats_keep_each_line() {
    let d = TempDir::new();
    d.write(
        "a.py",
        "def work(x):\n    return x\n\ndef outer(a):\n    def step(x=None):\n        pass\n    \
         step()\n    step()\n    map(step, a)\n\ndef run(a, b):\n    map(work, a)\n    \
         map(work, b)\n\ndef nest(a, b):\n    def one(x):\n        pass\n    map(one, a)\n    \
         map(one, b)\n",
    );
    d.write(
        "far.py",
        "from a import work\n\ndef far(a, b):\n    map(work, a)\n    map(work, b)\n",
    );
    go(&d, &["build", "."]);
    assert_eq!(sites(&d, "far()", "work()", "indirect_call"), ["L4", "L5"]);
    let step = sites(&d, "outer()", "step()", "calls");
    assert_eq!(step, ["L7", "L8"]);
    assert_eq!(
        sites(&d, "run()", "work()", "indirect_call"),
        ["L12", "L13"]
    );
    assert_eq!(
        sites(&d, "nest()", "one()", "indirect_call"),
        ["L18", "L19"]
    );
}

#[test]
fn php_repeats_keep_each_line() {
    let d = TempDir::new();
    d.write("box.php", "<?php\nclass Box {}\nfunction helper() {}\n");
    d.write(
        "make.php",
        "<?php\nfunction make() {\n    $a = 1;\n    new Box(1);\n    new Box(2);\n    \
         helper();\n    helper();\n}\n",
    );
    d.write("other.php", "<?php\n");
    go(&d, &["build", "."]);
    let check = || {
        assert_eq!(sites(&d, "make()", "Box", "calls"), ["L4", "L5"]);
        assert_eq!(sites(&d, "make()", "helper()", "calls"), ["L6", "L7"]);
    };
    check();
    d.write("other.php", "<?php\nfunction o() {}\n");
    go(&d, &["update", "."]);
    check();
}

#[test]
fn blood_qualified_repeats_keep_each_line() {
    let d = TempDir::new();
    d.write(
        "shop.blood",
        "namespace shop\nstruct Cart {}\nfn Cart.new() {}\nfn by_key() {}\nfn run() {\n    \
         Cart.new();\n    Cart.new();\n    shop.by_key();\n    shop.by_key();\n}\n",
    );
    go(&d, &["build", "."]);
    assert_eq!(sites(&d, "run()", ".new()", "calls"), ["L6", "L7"]);
    assert_eq!(sites(&d, "run()", "by_key()", "calls"), ["L8", "L9"]);
}

#[test]
fn js_nested_repeats_keep_one_line() {
    let d = TempDir::new();
    d.write(
        "j.js",
        "function outer() {\n  function step() {}\n  step();\n  step();\n}\n",
    );
    go(&d, &["build", "."]);
    assert_eq!(sites(&d, "outer()", "step()", "calls"), ["L3"]);
}
