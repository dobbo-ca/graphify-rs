//! Java in tree-sitter `ERROR` shapes (truncated or mutated files) and enum bodies: upstream's
//! generic walk reaches methods the type walk does not (D-189).

use crate::extract::{file_from_bytes, resolve};

fn graph(src: &str) -> (Vec<String>, Vec<(String, String, String)>) {
    crate::extract::kinds::register_kinds();
    let rel = "t.java".to_string();
    let ext = resolve(&[file_from_bytes(&rel, src.as_bytes())], &[rel], 1);
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.to_string())
    };
    let nodes = ext.nodes.iter().map(|n| n.label.to_string()).collect();
    let edges = ext
        .edges
        .iter()
        .map(|e| (label(&e.source), e.relation.to_string(), label(&e.target)))
        .collect();
    (nodes, edges)
}

fn has(e: &[(String, String, String)], s: &str, r: &str, t: &str) -> bool {
    e.iter().any(|x| x.0 == s && x.1 == r && x.2 == t)
}

// A class cut off before its end parses as an `ERROR` holding bare constructors and methods.
const TRUNC: &str = "package p;\npublic class Rect {\n    public Rect(Point p, Size s) {\n        this(1);\n    }\n    public Rect(double[] v) {\n        set(v);\n        helper(v);\n    }\n    public Size size() {\n        return null;\n    }\n    public void helper(double[] v) {}\n    public boolean contains(Point p) {\n        return true;\n    }\n    @Override\n    public int hashCode() {\n        final int prime = 31;\n        long t;\n        t = Double.doubleToLongBits(1);\n        result =";

#[test]
fn error_shape_methods_are_file_level_functions() {
    let (nodes, edges) = graph(TRUNC);
    for l in ["Rect()", "size()", "helper()", "contains()"] {
        assert!(nodes.iter().any(|n| n == l), "{l} in {nodes:?}");
        assert!(has(&edges, "t.java", "contains", l), "contains {l}");
    }
    assert_eq!(nodes.iter().filter(|n| *n == "Rect()").count(), 1);
    assert!(has(&edges, "Rect()", "references", "Point"));
    assert!(has(&edges, "contains()", "references", "Point"));
}

#[test]
fn error_shape_calls_bind_but_builtin_names_do_not() {
    let (_, edges) = graph(TRUNC);
    assert!(has(&edges, "Rect()", "calls", "helper()"), "{edges:?}");
    // `set(v)` names a builtin global: upstream binds no bare call to it.
    assert!(!edges.iter().any(|e| e.1 == "calls" && e.2 == "set()"));
    // With a `set()` of the file in scope, the bare call still binds nothing; `helper(v)` does.
    let (_, edges) = graph(&TRUNC.replace(
        "public void helper",
        "public void set(double[] v) {}\n    public void helper",
    ));
    assert!(edges.iter().any(|e| e.2 == "set()"), "{edges:?}");
    assert!(!has(&edges, "Rect()", "calls", "set()"), "{edges:?}");
    assert!(has(&edges, "Rect()", "calls", "helper()"));
}

#[test]
fn error_shape_function_makes_no_stub_for_a_case_variant_of_the_class() {
    let (nodes, edges) = graph(
        "import java.net.URL;\npublic class Url {\n  URL get(String s) { return null; }\n}\n",
    );
    assert!(!nodes.iter().any(|n| n == "URL"), "{nodes:?}");
    assert!(!edges.iter().any(|e| e.2 == "URL"), "{edges:?}");
}

#[test]
fn error_shape_type_named_like_the_function_makes_no_edge() {
    let (_, edges) = graph(TRUNC);
    assert!(!has(&edges, "size()", "references", "Size"));
    assert!(has(&edges, "Rect()", "references", "Size"), "{edges:?}");
}

#[test]
fn error_shape_function_skips_imported_type_refs() {
    let (nodes, edges) = graph(&format!(
        "import a.b.Ctx;\n{}",
        TRUNC.replace("Point p", "Ctx p")
    ));
    assert!(nodes.iter().any(|n| n == "Rect()"), "{nodes:?}");
    assert!(
        !edges
            .iter()
            .any(|e| e.1 == "references" && e.2.contains("Ctx")),
        "{edges:?}"
    );
}

#[test]
fn enum_constructor_and_method_have_nodes() {
    let (nodes, edges) = graph(
        "public enum Code {\n  OK(0);\n  private final int c;\n  Code(int c) { this.c = c; }\n  int code() { return c; }\n}\n",
    );
    // Upstream labels an enum's methods `.name()`.
    assert!(nodes.iter().any(|n| n == ".Code()"), "{nodes:?}");
    assert!(nodes.iter().any(|n| n == ".code()"), "{nodes:?}");
    assert!(has(&edges, "Code", "method", ".code()"));
}
