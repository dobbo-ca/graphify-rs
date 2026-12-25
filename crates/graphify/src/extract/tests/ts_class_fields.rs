//! TS class fields and constructor parameter properties as nodes (#323).
//! Beyond upstream: node `Class.field` with a `defines` edge from the class, as the C++ data
//! members of graphify-rs-a9n.16 (see #310).

use crate::extract::file_from_bytes;

#[test]
fn class_fields_and_parameter_properties_are_nodes() {
    crate::extract::kinds::register_kinds();
    let src = "export class WorkersOpts {\n  workers: number = 4;\n  static label = 'x';\n  #secret = 1;\n  cb = () => 1;\n  constructor(private size: number, public readonly name: string, plain: number) {}\n  run() {}\n}\n";
    let r = file_from_bytes("src/o.ts", src.as_bytes());
    let label = |id: &str| {
        r.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.to_string())
    };
    let defs: Vec<(String, String)> = r
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "defines")
        .map(|e| (label(&e.source), label(&e.target)))
        .collect();
    for f in ["workers", "label", "#secret", "size", "name"] {
        assert!(
            defs.contains(&("WorkersOpts".into(), format!("WorkersOpts.{f}"))),
            "{f}: {defs:?}"
        );
    }
    // A plain constructor parameter is no field; a function-valued field stays a method.
    assert!(!defs.iter().any(|d| d.1 == "WorkersOpts.plain"), "{defs:?}");
    assert!(!defs.iter().any(|d| d.1 == "WorkersOpts.cb"), "{defs:?}");
    assert!(r.nodes.iter().any(|n| n.label == "WorkersOpts.cb()"));
}

fn labels(file: &str, src: &str) -> Vec<(String, String)> {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes(file, src.as_bytes());
    let label = |id: &str| {
        r.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.to_string())
    };
    r.edges
        .iter()
        .filter(|e| e.relation.as_str() == "defines")
        .map(|e| (label(&e.source), label(&e.target)))
        .collect()
}

// Review of #198: a field never takes the id of a later declaration; it steps aside.
#[test]
fn field_does_not_take_the_id_of_a_later_function() {
    crate::extract::kinds::register_kinds();
    let src = "export class Other { size = 1; }\nexport function Other_size() { return 3; }\nexport function useIt() { return Other_size(); }\n";
    let results = vec![file_from_bytes("src/store.ts", src.as_bytes())];
    let files = vec!["src/store.ts".to_string()];
    let ext = crate::extract::resolve(&results, &files, 1);
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.to_string())
    };
    let edges: Vec<_> = ext
        .edges
        .iter()
        .map(|e| {
            (
                label(&e.source),
                e.relation.as_str().to_string(),
                label(&e.target),
            )
        })
        .collect();
    assert!(
        ext.nodes.iter().any(|n| n.label == "Other_size()"),
        "{edges:?}"
    );
    assert!(
        ext.nodes.iter().any(|n| n.label == "Other.size"),
        "{edges:?}"
    );
    assert!(
        edges.contains(&("useIt()".into(), "calls".into(), "Other_size()".into())),
        "{edges:?}"
    );
    assert!(!edges.iter().any(|e| e.1 == "calls" && e.2 == "Other.size"));
}

// Review of #198: every field gets a node, even when a method or another field took its id.
#[test]
fn every_field_gets_a_node() {
    let d = labels(
        "src/s.ts",
        "class Store { static create = 1; #items = []; items() {} create() {} secret = 0; #secret = 1; }\n",
    );
    for f in ["create", "#items", "secret", "#secret"] {
        assert!(
            d.contains(&("Store".into(), format!("Store.{f}"))),
            "{f}: {d:?}"
        );
    }
    assert_eq!(d.len(), 4, "{d:?}");
}

// Review of #198: `.tsx`, `.mts`, `.cts`, abstract and declare fields; quoted keys lose their
// quotes; computed and numeric keys are no fields.
#[test]
fn field_kinds_and_extensions() {
    for f in ["src/a.tsx", "src/a.mts", "src/a.cts"] {
        let d = labels(
            f,
            "abstract class A { abstract ab: number; declare dc: string; 'q-key': number; [Symbol.iterator] = 1; 42 = 2; real = 3; }\n",
        );
        for n in ["ab", "dc", "q-key", "real"] {
            assert!(
                d.contains(&("A".into(), format!("A.{n}"))),
                "{f} {n}: {d:?}"
            );
        }
        assert_eq!(d.len(), 4, "{f}: {d:?}");
    }
}

// Review of #198: a decorated field sits on its name's line, not the decorator's.
#[test]
fn decorated_field_is_on_the_name_line() {
    crate::extract::kinds::register_kinds();
    let src = "class D {\n  @Prop({\n    a: 1,\n  })\n  status!: number;\n}\n";
    let r = file_from_bytes("src/d.ts", src.as_bytes());
    let n = r.nodes.iter().find(|n| n.label == "D.status").unwrap();
    assert_eq!(n.source_location, "L5");
}

// Review of #198: an unresolved decorator's stub node has the id `make_id(file, name)`; a field
// must step aside from it, or the stub is relabelled and its `references` edges are lost.
#[test]
fn field_does_not_take_the_id_of_a_decorator_stub() {
    crate::extract::kinds::register_kinds();
    let src = "import { Api_prop } from 'some-decorators';\nexport class Api { prop = 1; }\n@Api_prop\nexport class Handler {}\n";
    let results = vec![file_from_bytes("src/dext.ts", src.as_bytes())];
    let ext = crate::extract::resolve(&results, &["src/dext.ts".to_string()], 1);
    let stub = ext
        .nodes
        .iter()
        .find(|n| n.id == "src_dext_ts_api_prop")
        .expect("stub node");
    assert_eq!(stub.label, "Api_prop");
    assert!(
        ext.edges
            .iter()
            .any(|e| e.relation.as_str() == "references" && e.target == stub.id),
        "the decorator's references edge"
    );
    assert!(ext.nodes.iter().any(|n| n.label == "Api.prop"));
}

// Review of #198: a field whose `<id>_field` is taken too still gets a node.
#[test]
fn field_steps_aside_more_than_once() {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes("src/a.ts", b"class A { x() {} x = 2; x_field() {} }\n");
    assert!(r.nodes.iter().any(|n| n.label == "A.x"), "{:?}", r.nodes);
}

// #320 (D-239): the JavaScript grammar's `field_definition`, its name in `property`.
#[test]
fn js_class_fields_are_nodes() {
    let src = "class A { workers = 4; #private = 1; static s = 2; 'q-key' = 1; [k] = 1; 42 = 2; h = () => {}; run() {} }\n";
    let want: Vec<(String, String)> = ["workers", "#private", "s", "q-key"]
        .map(|f| ("A".into(), format!("A.{f}")))
        .into();
    for f in ["src/a.js", "src/a.jsx", "src/a.mjs", "src/a.cjs"] {
        assert_eq!(labels(f, src), want, "{f}");
    }
    let vue = format!("<script>\n{src}</script>\n");
    assert_eq!(labels("src/a.vue", &vue), want);
}

// #320: in plain JS the constructor's `this.x = v` is a field too; a method, accessor or
// function name is not, and neither is a `this` of another function.
#[test]
fn js_constructor_assignments_are_fields() {
    crate::extract::kinds::register_kinds();
    let src = "class A {
  constructor(v) {
    this.x = v;
    this.decl = v;
    this._n = 0;
    if (v) { this.y = 1; }
    v.on(() => { this.arrow = 1; });
    this.cb = () => {};
    this.run = this.run.bind(this);
    this.late = null;
    this.h = null;
    function f() { this.own = 1; }
    other.no = 1;
  }
  decl = 0;
  h = () => {};
  get n() { return this._n; }
  run() { this.elsewhere = 1; }
  start() { this.late = () => {}; }
}
function Old(v) { this.q = v; }
";
    let want: Vec<(String, String)> = ["decl", "x", "_n", "y", "arrow"]
        .map(|f| ("A".into(), format!("A.{f}")))
        .into();
    assert_eq!(labels("src/a.js", src), want);
    // A declared field stays on its declaration's line.
    let r = file_from_bytes("src/a.js", src.as_bytes());
    let line = |l: &str| {
        let n = r.nodes.iter().find(|n| n.label == l).unwrap();
        n.source_location.to_string()
    };
    assert_eq!(line("A.decl"), "L15");
    assert_eq!(line("A.x"), "L3");
}

// #320: TypeScript declares its fields, so an assignment alone makes none.
#[test]
fn ts_constructor_assignment_is_no_field() {
    let src = "class B extends A { constructor(v) { super(); this.x = v; } }\n";
    for f in ["src/b.ts", "src/b.tsx"] {
        assert!(labels(f, src).is_empty(), "{f}");
    }
}

// #320: the JavaScript grammar reads no Flow. Where it loses its place, a field's `property` can
// be a type or a statement keyword: no node. A name it still reads stays one.
#[test]
fn js_misparsed_field_is_no_node() {
    for src in [
        "class V { a: number = 1; b: string; static s: ?T; }\n",
        "class V { static major: number = 1000; }\n",
        "class V {\n  __log: LogFunction;\n  #free: number;\n  m: Map<string,\n    Pojo>;\n  u:\n    | 'x'\n    | 'y';\n}\n",
        "class V {\n  f() {}\n  return null;\n}\n",
        "class V {\n  f() {}\n  return proxy;\n}\n",
        "class V {\n  f() {}\n  return;\n}\n",
        "class V {\n  f() {}\n  const x = 1;\n  let y;\n}\n",
        "class V {\n  f() {}\n  const view = a ? b : c;\n  this._records.set(id, view);\n}\n",
    ] {
        assert!(labels("src/a.js", src).is_empty(), "{src}");
    }
    let src = "class V {\n  ok = 1\n  _r: ?() => void = null;\n  q = 2 // why:\n  r = 3;\n}\n";
    let want: Vec<(String, String)> = ["ok", "_r", "q", "r"]
        .map(|f| ("V".into(), format!("V.{f}")))
        .into();
    assert_eq!(labels("src/a.js", src), want);
}

// #320: a quoted method name is the same name as `this.x`.
#[test]
fn js_quoted_method_name_is_no_field() {
    let src = "class A { 'quoted'() {} 'qf' = () => {}; constructor() { this.quoted = 1; this.qf = 1; } }\n";
    let d = labels("src/a.js", src);
    assert!(d.is_empty(), "{d:?}");
}

// #320: a missing `;` shows a split line only where the next member is on the same row.
#[test]
fn js_missing_semicolon_across_rows_keeps_the_field() {
    for member in ["[Symbol.iterator] () {}", "*gen () {}", "[k] = null"] {
        let src = format!("class A {{\n  a = 1\n  b\n  {member}\n}}\n");
        let want: Vec<(String, String)> = ["a", "b"].map(|f| ("A".into(), format!("A.{f}"))).into();
        assert_eq!(labels("src/a.js", &src), want, "{member}");
    }
}

// #320: after a parse error in the heritage, the braces of a later statement can be read as the
// class body (cut down from nuclide's ProcessTreeNode.js).
#[test]
fn js_body_after_a_heritage_error_has_no_fields() {
    let src = "class P extends R<Props, State> {\n  _f: ?AtomInput;\n  }\n    const {service} = this.props;\n";
    let d = labels("src/a.js", src);
    assert!(d.is_empty(), "{d:?}");
}

// #320: once a statement has spilled into the class body, a later `field_definition` can be an
// assignment to a local.
#[test]
fn js_field_after_a_spilled_statement_is_no_node() {
    for spill in [
        "const x = 1;",
        "let x;",
        "return x;",
        "if (x) {}",
        "for (;;) {}",
    ] {
        let src = format!("class V {{\n  a = 1;\n  f() {{}}\n  {spill}\n  d = b - c;\n}}\n");
        let want: Vec<(String, String)> = vec![("V".into(), "V.a".into())];
        assert_eq!(labels("src/a.js", &src), want, "{spill}");
    }
}

// #320: the real body read into the heritage, so a later block is taken for the body (parcel's
// NodeResolver.js).
#[test]
fn js_body_swallowed_by_the_heritage_has_no_fields() {
    let src = "class N extends R<T> {\n  resolve(id) {\n    if (id) {\n      id = f(id);\n    }\n  }\n}\n";
    let d = labels("src/a.js", src);
    assert!(d.is_empty(), "{d:?}");
}
