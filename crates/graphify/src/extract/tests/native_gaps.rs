//! D-197: shapes upstream 0.9.126 emits that graphify-rs left out of Rust, C and C++.

use crate::extract::{file_from_bytes, resolve};

/// `(label, relation, label)` of every edge and the labels of every node of one file.
fn run(rel: &str, src: &str) -> (Vec<String>, Vec<(String, String, String)>) {
    crate::extract::kinds::register_kinds();
    let results = vec![file_from_bytes(rel, src.as_bytes())];
    let ext = resolve(&results, &[rel.to_string()], 1);
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.to_string())
    };
    (
        ext.nodes.iter().map(|n| n.label.to_string()).collect(),
        ext.edges
            .iter()
            .map(|e| (label(&e.source), e.relation.to_string(), label(&e.target)))
            .collect(),
    )
}

fn has(labels: &[String], l: &str) -> bool {
    labels.iter().any(|x| x == l)
}

fn contains(edges: &[(String, String, String)], from: &str, to: &str) -> bool {
    edges
        .iter()
        .any(|(s, r, t)| s == from && r == "contains" && t == to)
}

#[test]
fn rust_extern_block_functions_and_error_items() {
    let (n, e) = run(
        "a.rs",
        "extern \"C\" {\n    fn tree_sitter_lua() -> *const ();\n}\n\
         struct S;\nimpl S {\n    pub fn run(&self) {}\n    fn st",
    );
    assert!(contains(&e, "a.rs", "tree_sitter_lua()"));
    // The impl never closes: its method sits in an ERROR node and is a plain function.
    assert!(has(&n, "run()"), "{n:?}");
    let (n, e) = run("b.rs", "fn foo() \n  bar(x);\n");
    assert!(contains(&e, "b.rs", "foo()"), "{n:?}");
}

#[test]
fn rust_impl_node_names_the_type_as_written() {
    let (n, _) = run(
        "a.rs",
        "struct Foo<A>;\nimpl<A> Foo<A> {}\nimpl Other {}\nimpl Tr for &Ref {}\n",
    );
    for l in ["Foo<A>", "Other", "&Ref"] {
        assert!(has(&n, l), "{l}: {n:?}");
    }
}

#[test]
fn rust_impl_of_a_declared_type_spelled_differently_adds_no_node() {
    for src in [
        "pub struct Ex<'a>{x:&'a str}\nimpl Ex<'_> { fn run(&self){} }\n",
        "struct Foo;\nimpl Display for &Foo {}\n",
        "impl From<i32> for &Bar {}\nstruct Bar;\nimpl Bar {}\n",
    ] {
        let (n, _) = run("a.rs", src);
        assert!(
            !n.iter().any(|l| l.contains('&') || l.contains('<')),
            "{src}: {n:?}"
        );
        let mut ids: Vec<_> = n.iter().collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), n.len(), "{n:?}");
    }
}

#[test]
fn rust_impl_node_keeps_the_trait_edge_and_the_use_node() {
    // One edge per pair: `Foo inherits C`, not `C implements Foo`, as upstream.
    for src in [
        "pub trait Foo: C {}\nimpl Foo for C {}\n",
        "pub struct C;\npub trait Foo: C {}\nimpl Foo for C {}\n",
    ] {
        let (n, e) = run("m.rs", src);
        let has_edge =
            |s: &str, r: &str, t: &str| e.iter().any(|(a, b, c)| a == s && b == r && c == t);
        assert!(has_edge("Foo", "inherits", "C"), "{src}: {e:?}");
        assert!(!has_edge("C", "implements", "Foo"), "{src}: {e:?}");
        assert_eq!(n.iter().filter(|l| *l == "C").count(), 1, "{n:?}");
    }
    // A name the file `use`s is that module's node: no second `c_int`.
    let (n, e) = run(
        "m.rs",
        "use libc::c_int;\nextern \"C\" {\n    pub fn ext(x: u32) -> c_int;\n}\n",
    );
    assert_eq!(n.iter().filter(|l| *l == "c_int").count(), 1, "{n:?}");
    assert!(
        e.iter()
            .any(|(s, r, t)| s == "ext()" && r == "references" && t == "c_int"),
        "{e:?}"
    );
}

#[test]
fn c_function_inside_a_macro_statement_block() {
    // lua_bit.c: the parser takes `BIT_OP(a, &=)` for a statement and wraps the rest in an ERROR.
    let src = r#"#define BIT_OP(func, opr) \
  static int func(lua_State *L) { int i; UBits b = barg(L, 1); \
    for (i = lua_gettop(L); i > 1; i--) b opr barg(L, i);      \
    BRET(b) }
BIT_OP(bit_band, &=)
BIT_OP(bit_bor, |=)
BIT_OP(bit_bxor, ^=)
#define bshl(b, n)  (b << n)
#define bshr(b, n)  (b >> n)
#define bsar(b, n)  ((SBits)b >> n)
#define brol(b, n)  ((b << n) | (b >> (32-n)))
#define bror(b, n)  ((b << (32-n)) | (b >> n))
#define BIT_SH(func, fn) \
  static int func(lua_State *L) { \
    UBits b = barg(L, 1); UBits n = barg(L, 2) & 31; BRET(fn(b, n)) }
BIT_SH(bit_lshift, bshl)
BIT_SH(bit_rshift, bshr)
BIT_SH(bit_arshift, bsar)
BIT_SH(bit_rol, brol)
BIT_SH(bit_ror, bror)
static int bit_bswap(lua_State *L)
{
  UBits b = barg(L, 1);
  b = (b >> 24) | ((b >> 8) & 0xff00) | ((b & 0xff00) << 8) | (b << 24);
  BRET(b)
}
"#;
    let (n, e) = run("a.c", src);
    assert!(contains(&e, "a.c", "bit_bswap()"), "{n:?}");
}

#[test]
fn c_function_keeps_its_node_beside_a_struct_of_the_name() {
    let (n, e) = run(
        "a.c",
        "struct foo { int a; };\nvoid foo(struct foo *p) { }\nvoid bar(struct foo *p) { foo(p); }\n",
    );
    assert!(has(&n, "foo()"), "{n:?}");
    assert!(
        e.iter()
            .any(|(s, r, t)| s == "bar()" && r == "calls" && t == "foo()"),
        "{e:?}"
    );
}

#[test]
fn cpp_elaborated_type_in_a_declaration_is_a_node() {
    let (n, e) = run(
        "a.cpp",
        "void f1(struct A *p);\ntypedef int (*fn)(struct B *p);\nstruct C *g;\n\
         struct W { int x; } w;\nclass K { void m(struct L *p); };\n",
    );
    for l in ["A", "B", "C", "W"] {
        assert!(contains(&e, "a.cpp", l), "{l}: {n:?}");
    }
    // A type named inside a class body is not reached.
    assert!(!has(&n, "L"), "{n:?}");
}

#[test]
fn cpp_friend_function_definition_is_a_plain_function() {
    let (n, e) = run(
        "a.cpp",
        "class A {\n  friend void first() {}\n  friend\n  void second(int x) {}\n};\n",
    );
    assert!(contains(&e, "a.cpp", "second()"), "{n:?}");
}

#[test]
fn cpp_doctest_case_is_a_quoted_node() {
    let (n, e) = run(
        "a.cpp",
        "TEST_CASE(\"addition works\") {\n}\n  SCENARIO(\"handles \\\"quoted\\\" names\") {\n}\nSUBCASE(\"no\") {}\n",
    );
    assert!(contains(&e, "a.cpp", "\"addition works\""), "{n:?}");
    assert!(
        contains(&e, "a.cpp", "\"handles \\\"quoted\\\" names\""),
        "{n:?}"
    );
    assert!(!has(&n, "\"no\""), "{n:?}");
}

#[test]
fn cpp_field_after_a_damaged_access_specifier_stays_a_field() {
    let (n, e) = run(
        "a.cpp",
        "struct S { int Q::*pm; };\nclass B {\n    Q_OBJECT\n    public:\n        B(const char * v, QObject * p = 0)\n            : QObject(p), m(v) {}\n};\n",
    );
    assert!(has(&n, "public"), "{n:?}");
    assert!(
        e.iter()
            .any(|(s, r, t)| s == "B" && r == "defines" && t == "public")
    );
    // D-050: a pointer to member is no field.
    assert!(!has(&n, "Q"), "{n:?}");
}
