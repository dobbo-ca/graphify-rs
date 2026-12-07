//! graphify-rs-0gc.77 (D-131): a variadic parameter references its element type, as a plain
//! parameter does (upstream #4638, 0.9.109).

use crate::extract::tests::util::resolve_src;

/// Whether a `references` edge runs from a node labelled `from` to the `Item` declared in
/// `item_file` (not a stub, whose id has no file).
fn refs(srcs: &[(&str, &str)], from: &str, item_file: &str) -> bool {
    let to = format!("{item_file}:Item");
    resolve_src(srcs)
        .1
        .iter()
        .any(|e| e[1] == "references" && e[0].ends_with(from) && e[2] == to)
}

#[test]
fn go_variadic() {
    let s = [
        ("t.go", "package p\n\ntype Item struct{}\n"),
        ("f.go", "package p\n\nfunc Use(a int, items ...Item) {\n}\n"),
    ];
    assert!(refs(&s, "Use()", "t.go"), "{:?}", resolve_src(&s).1);
}

#[test]
fn java_varargs() {
    let s = [
        ("Item.java", "class Item {\n}\n"),
        (
            "F.java",
            "class F {\n    void use(int a, Item... items) {\n    }\n}\n",
        ),
    ];
    assert!(refs(&s, "use()", "Item.java"), "{:?}", resolve_src(&s).1);
}

#[test]
fn csharp_params() {
    let s = [
        ("Item.cs", "class Item {\n}\n"),
        (
            "F.cs",
            "class F {\n    void Use(int a, params Item[] items) {\n    }\n}\n",
        ),
    ];
    assert!(refs(&s, "Use()", "Item.cs"), "{:?}", resolve_src(&s).1);
}

#[test]
fn scala_repeated() {
    let s = [
        ("Item.scala", "class Item\n"),
        (
            "F.scala",
            "object F {\n  def use(a: Int, items: Item*): Unit = {\n  }\n}\n",
        ),
    ];
    assert!(refs(&s, "use()", "Item.scala"), "{:?}", resolve_src(&s).1);
}

#[test]
fn scala_by_name() {
    let s = [
        ("Item.scala", "class Item\n"),
        (
            "F.scala",
            "object F {\n  def lazyp(o: => Item): Unit = {\n  }\n}\n",
        ),
    ];
    assert!(refs(&s, "lazyp()", "Item.scala"), "{:?}", resolve_src(&s).1);
}

#[test]
fn php_variadic() {
    let s = [
        ("Item.php", "<?php\nclass Item {\n}\n"),
        (
            "f.php",
            "<?php\nfunction use_it(int $a, Item ...$items) {\n}\n",
        ),
    ];
    assert!(refs(&s, "use_it()", "Item.php"), "{:?}", resolve_src(&s).1);
}

#[test]
fn csharp_params_nullable() {
    let s = [
        ("Item.cs", "class Item {\n}\n"),
        (
            "F.cs",
            "class F {\n    void Use(int a, params Item?[] items) {\n    }\n}\n",
        ),
    ];
    assert!(refs(&s, "Use()", "Item.cs"), "{:?}", resolve_src(&s).1);
}
