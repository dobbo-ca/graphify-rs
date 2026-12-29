//! Upstream `test_blood_ast_extractor.py`, on the whole pipeline.

use crate::extract::{file_from_bytes, resolve};

/// `source relation target`, by label, sorted.
fn edges(files: &[(&str, &str)]) -> Vec<String> {
    let results: Vec<_> = files
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(f, _)| f.to_string()).collect();
    let x = resolve(&results, &names, 1);
    let label = |id: &str| {
        let node = x.nodes.iter().find(|n| n.id == id);
        node.map_or_else(|| format!("?{id}"), |n| n.label.to_string())
    };
    let mut out: Vec<String> = x
        .edges
        .iter()
        .map(|e| {
            let relation = e.relation.as_str();
            format!("{} {relation} {}", label(&e.source), label(&e.target))
        })
        .collect();
    out.sort();
    out
}

const SHOP: &str = r#"namespace shop
struct Cart { total: u64 }
enum Shape { Circle(Cart), Square }
trait Priced { fn price(self) -> u64; }
impl Priced for Cart { fn price(self) -> u64 { self.total } }
service Clock { fn now(self) -> u64 fails { Err } { tick() } }
fn tick() -> u64 { 0 }
fn Cart.new(n: u64) -> Cart { Cart { total: n } }
fn by_key(x: u64) -> u64 { x }
fn same<T>(x: u64) -> u64 { x }
fn label() -> str requires precheck(a) { "${same<u64>(1)}" }
fn run(c: Cart) -> u64 {
  let a = Cart.new(2)
  let b = shop.by_key(5)
  let t = c.total()
  t
}
test "cart $0" { run(Cart.new(1)) }
"#;

#[test]
fn blood_items_types_and_calls() {
    let got = edges(&[("shop.blood", SHOP)]);
    for want in [
        "shop.blood contains shop",
        "shop contains Cart",
        "shop contains run()",
        "shop contains test \"cart $0\"",
        "Shape case_of Circle",
        "Shape case_of Square",
        "Shape references Cart",
        "Cart implements Priced",
        "Cart method .price()",
        "Cart method .new()",
        "Clock method .now()",
        ".now() calls tick()",
        "label() calls same()",
        "run() calls .new()",
        "run() calls by_key()",
        "test \"cart $0\" calls run()",
        "test \"cart $0\" calls .new()",
        "run() references Cart",
    ] {
        assert!(got.iter().any(|e| e == want), "{want}: {got:#?}");
    }
}

#[test]
fn blood_bare_call_binds_in_another_blood_file_only() {
    let got = edges(&[
        ("a.blood", "fn run() { far(); near() }\n"),
        ("b.blood", "fn far() {}\n"),
        ("c.py", "def near():\n    pass\n"),
    ]);
    assert!(got.contains(&"run() calls far()".to_string()), "{got:#?}");
    assert!(!got.contains(&"run() calls near()".to_string()), "{got:#?}");
}

#[test]
fn blood_manifest_names_the_package_and_its_deps() {
    let got = edges(&[(
        "package.blood",
        "/// The package.\nPackage {\n  name: \"mylib\",\n  deps: [ { name: \"std\" } ],\n}\n",
    )]);
    let want = ["mylib imports std", "package.blood contains mylib"];
    assert_eq!(got, want);
}

/// The manifest reader takes linear time: these took minutes, or grew as the square.
#[test]
fn blood_manifest_time() {
    let n = 1 << 16;
    let units = ["\"\"\"\n\\", "\\\"", "r#\"", "{ name: \"a\" },\n"];
    for unit in units {
        let src = format!("Package {{ deps: [\n{}", unit.repeat(n / unit.len()));
        let start = std::time::Instant::now();
        crate::extract::blood::extract_blood("package.blood", src.as_bytes());
        let took = start.elapsed();
        assert!(took.as_secs() < 20, "{unit:?} took {took:?}");
    }
}

#[test]
fn blood_manifest_braces_keep_the_items_after_it() {
    for manifest in [
        "Package { name: \"b\", x: { }",
        "Package { name: \"b\", x: r#\"a \" { \"# }",
        "Package { name: \"b\", x: '{' } // {",
    ] {
        let src = format!("{manifest}\nfn main() {{ help() }}\nfn help() {{}}\n");
        let got = edges(&[("package.blood", &src)]);
        for want in ["package.blood contains b", "main() calls help()"] {
            assert!(got.iter().any(|e| e == want), "{manifest}: {got:#?}");
        }
    }
}

#[test]
fn blood_qualified_call_finds_the_type_of_another_file() {
    for of_cart in [
        "fn Cart.new() {}\n",
        "impl Priced for Cart { fn new() {} }\n",
    ] {
        let got = edges(&[
            ("a.blood", "namespace std.a\nstruct Cart {}\n"),
            ("b.blood", &format!("namespace std.a\n{of_cart}")),
            ("c.blood", "fn run() { std.a.Cart.new() }\n"),
        ]);
        assert!(
            got.contains(&"run() calls .new()".to_string()),
            "{of_cart}: {got:#?}"
        );
    }
}

/// D-540: a trait no file declares and a dependency take no id of another language.
#[test]
fn blood_stubs_take_no_foreign_id() {
    let py = [
        ("r.py", "import random\n\ndef go():\n    random.random()\n"),
        (
            "Cargo.toml",
            "[package]\nname = \"a\"\n[dependencies]\nserde = \"1\"\n",
        ),
    ];
    let blood = [
        ("x.blood", "impl Random for X { fn roll(self) {} }\n"),
        (
            "package.blood",
            "Package { name: \"b\", deps: [ { name: \"serde\" } ] }\n",
        ),
    ];
    let alone = edges(&py);
    let both = edges(&[py, blood].concat());
    for e in &alone {
        assert!(both.contains(e), "{e}: {both:#?}");
    }
    assert!(
        both.contains(&"X implements Random".to_string()),
        "{both:#?}"
    );
    let new = both.iter().filter(|e| !alone.contains(e));
    assert!(new.clone().all(|e| !e.starts_with("go() ")), "{both:#?}");
}

#[test]
fn blood_manifest_keeps_the_items_after_it_and_a_shebang() {
    let got = edges(&[(
        "package.blood",
        "#!/usr/bin/env blood\nPackage { name: \"b\" }\nfn main() { help() }\nfn help() {}\n",
    )]);
    for want in [
        "package.blood contains b",
        "package.blood contains main()",
        "main() calls help()",
    ] {
        assert!(got.iter().any(|e| e == want), "{want}: {got:#?}");
    }
}

#[test]
fn blood_qualified_call_keeps_to_its_namespace() {
    let got = edges(&[
        (
            "b.blood",
            "namespace std.b\nstruct Cart {}\nfn Cart.new() {}\n",
        ),
        ("c.blood", "fn run() { std.a.Cart.new() }\n"),
    ]);
    assert!(
        !got.iter().any(|e| e.starts_with("run() calls")),
        "{got:#?}"
    );
}
