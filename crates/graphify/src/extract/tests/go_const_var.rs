//! Package-level Go `const` and `var` are nodes the file contains (graphify-rs-a9n.26).

use crate::extract::file_from_bytes;

#[test]
fn package_level_const_and_var_are_nodes() {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes(
        "p/c.go",
        b"package p\n\
const maxGridBits = 12\n\
const (\n\tA, B = 1, 2\n\t_ = 3\n\tNamed Kind = 4\n)\n\
var ErrUnsupported = errors.New(\"x\")\n\
var (\n\tdecodeSem = make(chan struct{}, 4)\n\tcount int\n)\n\
type Kind int\n\
func f() {\n\tconst local = 1\n\tvar lv int\n}\n",
    );
    let label = |id: &str| {
        r.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.to_string())
    };
    let contained: Vec<String> = r
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "contains" && label(&e.source) == "c.go")
        .map(|e| label(&e.target))
        .collect();
    for want in [
        "maxGridBits",
        "A",
        "B",
        "Named",
        "ErrUnsupported",
        "decodeSem",
        "count",
    ] {
        assert!(
            contained.contains(&want.to_string()),
            "{want}: {contained:?}"
        );
    }
    for no in ["_", "local", "lv"] {
        assert!(!contained.contains(&no.to_string()), "{no}: {contained:?}");
    }
    // The declared type is referenced.
    assert!(
        r.type_refs
            .iter()
            .any(|t| label(&t.from_id) == "Named" && t.name == "Kind"),
        "{:?}",
        r.type_refs
    );
}

fn nodes(src: &str) -> (Vec<(String, String)>, crate::extract::Result) {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes("p/c.go", src.as_bytes());
    (
        r.nodes
            .iter()
            .map(|n| (n.id.to_string(), n.label.to_string()))
            .collect(),
        r,
    )
}

#[test]
fn a_value_steps_aside_for_a_function_of_the_same_casefolded_name() {
    // security.go: `const MaxGraphFileBytes` and `func maxGraphFileBytes()`; `var Budget`, `func budget()`.
    let (n, r) = nodes(
        "package p\nconst MaxGraphFileBytes = 1\nfunc maxGraphFileBytes() int { return 1 }\nvar Budget = budget()\nfunc budget() int { return 2 }\nvar debug = 1\nfunc Debug() {}\nfunc other() { Debug() }\n",
    );
    let has = |l: &str| n.iter().any(|(_, x)| x == l);
    assert!(
        has("maxGraphFileBytes()") && has("MaxGraphFileBytes"),
        "{n:?}"
    );
    assert!(has("budget()") && has("Budget"), "{n:?}");
    assert!(has("Debug()") && has("debug"), "{n:?}");
    let mut ids: Vec<&String> = n.iter().map(|(i, _)| i).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), n.len(), "{n:?}");
    // The function keeps its call: no call is made to a value node (values have no Def).
    let debug = r.defs.iter().find(|d| d.name == "Debug").unwrap();
    assert!(
        r.nodes
            .iter()
            .any(|x| x.id == debug.id && x.label == "Debug()")
    );
}

#[test]
fn a_value_steps_aside_for_a_type_and_for_a_method_id() {
    // `type config` then `var Config`; `var Server_Start` and method `Server.Start()`.
    let (n, r) = nodes(
        "package p\nimport \"io\"\ntype config struct{ path string }\nvar Config io.Reader\ntype Server struct{}\nfunc (s *Server) Start() {}\nvar Server_Start = \"s\"\n",
    );
    let has = |l: &str| n.iter().any(|(_, x)| x == l);
    assert!(
        has("config") && has("Config") && has("Server.Start()") && has("Server_Start"),
        "{n:?}"
    );
    // The type `config` gets no reference to io.Reader from the var.
    let config = r.nodes.iter().find(|x| x.label == "config").unwrap();
    assert!(
        !r.type_refs
            .iter()
            .any(|t| t.from_id == config.id && t.name == "Reader"),
        "{:?}",
        r.type_refs
    );
    let contains_config = r
        .edges
        .iter()
        .filter(|e| e.target == config.id && e.relation.as_str() == "contains")
        .count();
    assert_eq!(contains_config, 1, "{:?}", r.edges);
}

#[test]
fn two_vars_of_one_casefolded_name_are_both_nodes() {
    let (n, _) = nodes("package p\nvar B_ = 1\nvar b = 2\n");
    let labels: Vec<&str> = n.iter().map(|(_, l)| l.as_str()).collect();
    assert!(
        labels.contains(&"B_") && labels.contains(&"b"),
        "{labels:?}"
    );
}

#[test]
fn a_value_steps_aside_for_the_stub_id_of_a_type_the_file_references() {
    // `func serve(h Handler)` makes the stub `Handler` (id of the file and the name); the
    // var `handler` casefolds to it. The var steps aside and the reference stays.
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes(
        "h/h.go",
        b"package h\nimport . \"net/http\"\nvar handler Handler\nfunc serve(h Handler) {}\n",
    );
    let handler = r.nodes.iter().find(|n| n.label == "handler").unwrap();
    assert!(handler.id.ends_with("_var"), "{}", handler.id);
    // The qualified stub of `func f(p sync.Pool)` and a var `Sync_pool`.
    let r = file_from_bytes(
        "e/e.go",
        b"package e\nimport \"sync\"\nvar Sync_pool = 1\nfunc f(p sync.Pool) {}\n",
    );
    let v = r.nodes.iter().find(|n| n.label == "Sync_pool").unwrap();
    assert!(v.id.ends_with("_var"), "{}", v.id);
    // Resolved, `f` still references `sync.Pool`.
    let (_, edges) = crate::extract::tests::util::resolve_src(&[(
        "e/e.go",
        "package e\nimport \"sync\"\nvar Sync_pool = 1\nfunc f(p sync.Pool) {}\n",
    )]);
    assert!(
        edges
            .iter()
            .any(|e| e[0].ends_with(":f()") && e[1] == "references" && e[2].ends_with("sync.Pool")),
        "{edges:?}"
    );
}
