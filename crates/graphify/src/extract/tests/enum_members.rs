//! Enum members as `case_of` nodes in Zig, Scala, PHP and C# (graphify-rs D-182). Upstream 0.9.126:
//! `extractors/zig.py:90-117`, `extractors/engine.py:7937-7955` (Scala), `:8108-8116` (PHP),
//! `:7773-7791` (C#).

use crate::extract::file_from_bytes;

/// `(enum label, member label, line)` of every `case_of` edge, in edge order.
fn cases(rel: &str, src: &str) -> Vec<(String, String, String)> {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes(rel, src.as_bytes());
    let label = |id: &str| {
        r.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.to_string())
    };
    r.edges
        .iter()
        .filter(|e| e.relation.as_str() == "case_of")
        .map(|e| {
            (
                label(&e.source),
                label(&e.target),
                e.source_location.to_string(),
            )
        })
        .collect()
}

fn pairs(c: &[(String, String, String)]) -> Vec<(&str, &str)> {
    c.iter().map(|c| (c.0.as_str(), c.1.as_str())).collect()
}

// zig.py:100-117
#[test]
fn zig_enum_members() {
    let c = cases(
        "a.zig",
        "const Color = enum {\n    red,\n    green,\n    blue,\n};\n",
    );
    assert_eq!(
        pairs(&c),
        [("Color", "red"), ("Color", "green"), ("Color", "blue")]
    );
    assert_eq!(c[0].2, "L2");
}

#[test]
fn zig_enum_member_with_value_and_method() {
    let c = cases(
        "a.zig",
        "const Dir = enum(u8) { north = 0, south = 1,\n    pub fn f(self: Dir) u8 { return 1; } };\n",
    );
    assert_eq!(pairs(&c), [("Dir", "north"), ("Dir", "south")]);
}

// zig.py:11-18, 102-103: a tagged union's fields are cases.
#[test]
fn zig_tagged_union_members() {
    let c = cases(
        "a.zig",
        "const Shape = union(enum) { circle: f64, rect: f64, point };\n",
    );
    assert_eq!(
        pairs(&c),
        [("Shape", "circle"), ("Shape", "rect"), ("Shape", "point")]
    );
}

#[test]
fn zig_bare_union_and_struct_fields_are_not_cases() {
    let c = cases(
        "a.zig",
        "const U = union { a: i32, b: f32 };\nconst S = struct { x: i32 };\n",
    );
    assert!(c.is_empty(), "{c:?}");
}

// zig.py:173-199: an error set is a type whose identifiers are cases.
#[test]
fn zig_error_set_members() {
    let c = cases("a.zig", "const Error = error{ Foo, Bar };\n");
    assert_eq!(pairs(&c), [("Error", "Foo"), ("Error", "Bar")]);
    assert_eq!(c[0].2, "L1");
}

// zig.py:150-155: the generic walk recurses into a top-level ERROR node.
#[test]
fn zig_enum_inside_error_node() {
    // A mutated gositter example (`m00_0004_dup.zig`): a function cut off mid-call, then a repeat
    // of earlier source; tree-sitter wraps the first 38 lines in a top-level ERROR node.
    let c = cases(
        "a.zig",
        concat!(
            "const std = @import(\"std\");\n",
            "const mem = @import(\"std\").mem;\n",
            "\n",
            "const Point = struct {\n",
            "    x: f64,\n",
            "    y: f64,\n",
            "\n",
            "    pub fn distance(self: Point, other: Point) f64 {\n",
            "        const dx = self.x - other.x;\n",
            "        const dy = self.y - other.dy;\n",
            "        return std.math.sqrt(dx * dx + dy * dy);\n",
            "    }\n",
            "};\n",
            "\n",
            "const Color = enum {\n",
            "    red,\n",
            "    green,\n",
            "    blue,\n",
            "};\n",
            "\n",
            "const Shape = union(enum) {\n",
            "    circle: f64,\n",
            "    rect: Point,\n",
            "};\n",
            "\n",
            "pub fn add(a: i32, b: i32) i32 {\n",
            "    return a + b;\n",
            "}\n",
            "\n",
            "pub fn multiply(a: i32, b: i32) i32 {\n",
            "    return a * b;\n",
            "}\n",
            "\n",
            "pub fn main() void {\n",
            "    const result = add(1, 2);\n",
            "    _ = multiply(n std.math.sqrt(dx * dx + dy * dy);\n",
            "    }\n",
            "};\n",
            "\n",
            "const Color = enum {\n",
            "    red,\n",
            "    green,\n",
            "    blue,\n",
            "};\n",
            "\n",
            "const Shape = union(enum) {\n",
            "    circle: f64,\n",
            "    rect: Point,\n",
            "};\n",
            "\n",
            "pub fn add(a: i32, b: i32) i32 {\n",
            "    return a + b;\n",
            "}\n",
            "\n",
            "pub fn multiply(a: i32, b: i32) i32 {\n",
            "    return a * b;\n",
            "}\n",
            "\n",
            "pub fn main() void {\n",
            "    const result = add(1, 2);\n",
            "    _ = multiply(result, 3);\n",
            "}\n",
            "\n",
        ),
    );
    // Both copies: the one inside the ERROR node (L16-23) and the one after it (L41-48).
    assert_eq!(c.len(), 10);
    assert_eq!(c[0], ("Color".into(), "red".into(), "L16".into()));
    assert_eq!(c[4], ("Shape".into(), "rect".into(), "L23".into()));
}

// zig.py:90-117 via the generic recursion: an anonymous enum in a struct field is cases of the
// struct.
#[test]
fn zig_anonymous_enum_field_in_struct() {
    let c = cases("a.zig", "const S = struct { kind: enum { lo, hi } };\n");
    assert_eq!(pairs(&c), [("S", "lo"), ("S", "hi")]);
}

// An enum nested in a struct body is its own type with its members.
#[test]
fn zig_enum_nested_in_struct() {
    let c = cases(
        "a.zig",
        "const S = struct { const Inner = enum { p, q }; };\n",
    );
    assert_eq!(pairs(&c), [("Inner", "p"), ("Inner", "q")]);
}

// zig.py:111-113 has no seen-id guard: the second spelling reuses the node.
#[test]
fn zig_case_variants_share_one_node() {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes("a.zig", b"const Dup = enum { x, X };\n");
    assert_eq!(
        r.nodes
            .iter()
            .filter(|n| n.label.eq_ignore_ascii_case("x"))
            .count(),
        1
    );
}

// engine.py:7937-7955
#[test]
fn scala_enum_cases() {
    let c = cases("a.scala", "enum Color:\n  case Red, Green\n  case Blue\n");
    assert_eq!(
        pairs(&c),
        [("Color", "Red"), ("Color", "Green"), ("Color", "Blue")]
    );
    assert_eq!(c[2].2, "L3");
}

#[test]
fn scala_full_enum_case_with_params_and_extends() {
    let c = cases(
        "a.scala",
        "enum Expr:\n  case Add(x: Int, y: Int)\n  case Num(v: Int) extends Expr\n",
    );
    assert_eq!(pairs(&c), [("Expr", "Add"), ("Expr", "Num")]);
}

#[test]
fn scala_generic_enum_cases() {
    let c = cases("a.scala", "enum Opt[+A]:\n  case Some(a: A)\n  case None\n");
    assert_eq!(pairs(&c), [("Opt", "Some"), ("Opt", "None")]);
}

#[test]
fn scala_case_object_is_not_an_enum_case() {
    let c = cases(
        "a.scala",
        "object O { case object Foo }\nsealed trait T\ncase object Bar extends T\n",
    );
    assert!(c.is_empty(), "{c:?}");
}

// engine.py:7950: the first of two cases that fold to one id keeps the node.
#[test]
fn scala_case_variants_get_one_edge() {
    let c = cases("a.scala", "enum E:\n  case Red\n  case red\n");
    assert_eq!(pairs(&c), [("E", "Red")]);
}

// engine.py:8108-8116
#[test]
fn php_enum_cases() {
    let c = cases(
        "a.php",
        "<?php\nenum Suit: string {\n  case Hearts = 'H';\n  case Spades = 'S';\n  const X = 1;\n  public function f() { return 1; }\n}\n",
    );
    assert_eq!(pairs(&c), [("Suit", "Hearts"), ("Suit", "Spades")]);
    assert_eq!(c[0].2, "L3");
}

#[test]
fn php_pure_enum_case_variants_get_one_edge() {
    let c = cases("a.php", "<?php\nenum Plain { case One; case one; }\n");
    assert_eq!(pairs(&c), [("Plain", "One")]);
}

#[test]
fn php_class_const_is_not_a_case() {
    let c = cases("a.php", "<?php\nclass K { const A = 1; }\n");
    assert!(c.is_empty(), "{c:?}");
}

// engine.py:7773-7791
#[test]
fn csharp_enum_members() {
    let c = cases("a.cs", "enum A { B, C = 2 }\n");
    assert_eq!(pairs(&c), [("A", "B"), ("A", "C")]);
    assert_eq!(c[0].2, "L1");
}

#[test]
fn csharp_nested_enum_members() {
    let c = cases("a.cs", "class K { enum In { P, Q } }\n");
    assert_eq!(pairs(&c), [("In", "P"), ("In", "Q")]);
}

#[test]
fn csharp_case_variants_keep_both_members() {
    // C# is case-sensitive: `Value` and `value` are two members (upstream salts the ids apart).
    let c = cases("a.cs", "enum A { Value, value }\n");
    assert_eq!(pairs(&c), [("A", "Value"), ("A", "value")]);
}
