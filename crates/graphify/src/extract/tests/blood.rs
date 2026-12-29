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
