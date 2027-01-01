//! graphify-go `internal/extract/rust_test.go`, and the cases of the upstream graphify v0.9.107
//! `test_rust_*.py` files whose assertion holds for graphify-go v0.12.0 (see the `extract-rust`
//! block of `parity/README.md`). A case that asserts another value for something Go also
//! produces is ported asserting Go's value, under a `// pins Go v0.12.0 (...)` line. The upstream
//! sources are written inline, so no fixture is copied.
//! Upstream names the nodes of an impl method `.name()`; Go labels them `Type.name()`.

use std::collections::{BTreeMap, BTreeSet};

use crate::extract::tests::util::extract_fast;
use crate::extract::{Result as Extracted, file, file_from_bytes, kinds, resolve};
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Extraction, Node, Relation};
use crate::testutil::testdata;

/// Go `File` on each file of `testdata/extract/<proj>`, then `Resolve` (GOMAXPROCS workers).
fn extract_proj(proj: &str, files: &[&str]) -> Extraction {
    kinds::register_kinds();
    let root = testdata().join("extract").join(proj);
    let results: Vec<_> = files
        .iter()
        .map(|f| file(&root, f).unwrap_or_else(|e| panic!("File({f}): {e}")))
        .collect();
    let files: Vec<String> = files.iter().map(|f| f.to_string()).collect();
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    resolve(&results, &files, workers)
}

#[test]
fn test_extract_rust() {
    let ext = extract_proj("rsproj", &["util/math.rs", "web/server.rs"]);

    let labels: BTreeSet<&str> = ext.nodes.iter().map(|n| n.label.as_str()).collect();
    let id2label: BTreeMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    for want in [
        "math.rs",
        "server.rs",
        "add()",
        "Server",
        "Server.start()",
        "boot()",
    ] {
        assert!(labels.contains(want), "missing node label {want:?}");
    }

    let has = |src: &str, rel: &str, tgt: &str| {
        ext.edges.iter().any(|e| {
            e.relation.as_str() == rel
                && id2label.get(e.source.as_str()) == Some(&src)
                && id2label.get(e.target.as_str()) == Some(&tgt)
        })
    };
    // Inherent impl method scoped under its type, with a contains edge.
    assert!(
        has("Server", "method", "Server.start()"),
        "expected Server --method--> Server.start"
    );
    // Same-file call: Server.start -> boot.
    assert!(
        has("Server.start()", "calls", "boot()"),
        "expected Server.start --calls--> boot"
    );
    // Cross-file call: boot -> add (unique global definition).
    assert!(
        has("boot()", "calls", "add()"),
        "expected cross-file boot --calls--> add"
    );
}

// ---- upstream graphify v0.9.107 `test_rust_*.py` ----

/// A call edge as (source label, target label, target `source_location`).
type CallAt = (String, String, String);

/// Go `FileFromBytes` on each `(rel, src)`, then `Resolve` (GOMAXPROCS workers).
fn run(srcs: &[(&str, &str)]) -> Extraction {
    kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(rel, _)| (*rel).to_string()).collect();
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    resolve(&results, &files, workers)
}

/// `run` and the manifest pass: a package node for each `(directory, package name, dependencies)`,
/// with a stub node and a `depends_on` edge for each dependency, as `introspect_manifests` makes
/// them. An empty directory is the root manifest.
fn run_crates(srcs: &[(&str, &str)], pkgs: &[(&str, &str, &[&str])]) -> Extraction {
    run_crates_with(srcs, pkgs, &[])
}

/// [`run_crates`] with more lines of the manifest pass (`.R`, `.B`).
fn run_crates_with(
    srcs: &[(&str, &str)],
    pkgs: &[(&str, &str, &[&str])],
    layout: &[&str],
) -> Extraction {
    kinds::register_kinds();
    let mut results: Vec<_> = srcs
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(rel, _)| (*rel).to_string()).collect();
    let pkg = |name: &str, rel: &str| Node {
        id: make_id(&["pkg", name]).into(),
        label: name.into(),
        file_type: "package".into(),
        source_file: rel.into(),
        source_location: "L1".into(),
        ..Node::default()
    };
    let mut manifest = Extracted {
        rs_mods: layout.iter().map(|l| (*l).to_string()).collect(),
        ..Extracted::default()
    };
    for (dir, name, _) in pkgs {
        let rel = if dir.is_empty() {
            "Cargo.toml".to_string()
        } else {
            format!("{dir}/Cargo.toml")
        };
        manifest.nodes.push(pkg(name, &rel));
    }
    for (dir, name, deps) in pkgs {
        let rel = if dir.is_empty() {
            "Cargo.toml".to_string()
        } else {
            format!("{dir}/Cargo.toml")
        };
        for dep in *deps {
            manifest.nodes.push(pkg(dep, &rel));
            manifest.edges.push(Edge {
                source: make_id(&["pkg", *name]).into(),
                target: make_id(&["pkg", *dep]).into(),
                relation: Relation::DEPENDS_ON,
                confidence: Confidence::EXTRACTED,
                ..Edge::default()
            });
        }
    }
    results.push(manifest);
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    resolve(&results, &files, workers)
}

fn label_set(ext: &Extraction) -> BTreeSet<&str> {
    ext.nodes.iter().map(|n| n.label.as_str()).collect()
}

fn id2label(ext: &Extraction) -> BTreeMap<&str, &str> {
    ext.nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect()
}

/// (source label, target label) of every edge of `relation`; a missing node is "".
fn pairs(ext: &Extraction, relation: &str) -> BTreeSet<(String, String)> {
    let label = id2label(ext);
    let of = |id: &str| label.get(id).copied().unwrap_or("").to_string();
    ext.edges
        .iter()
        .filter(|e| e.relation.as_str() == relation)
        .map(|e| (of(&e.source), of(&e.target)))
        .collect()
}

fn has_edge(ext: &Extraction, src: &str, relation: &str, tgt: &str) -> bool {
    pairs(ext, relation).contains(&(src.to_string(), tgt.to_string()))
}

/// Every `calls` edge as (source label, target label, target location).
fn calls_at(ext: &Extraction) -> BTreeSet<CallAt> {
    let by_id: BTreeMap<&str, &Node> = ext.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    ext.edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .filter_map(|e| {
            let s = by_id.get(e.source.as_str())?;
            let t = by_id.get(e.target.as_str())?;
            Some((
                s.label.to_string(),
                t.label.to_string(),
                t.source_location.to_string(),
            ))
        })
        .collect()
}

fn has_call(calls: &BTreeSet<CallAt>, src: &str, tgt: &str, loc: &str) -> bool {
    calls.contains(&(src.to_string(), tgt.to_string(), loc.to_string()))
}

/// The labels the `calls` edges from the node `label` of `file` point at.
fn calls_from(ext: &Extraction, file: &str, label: &str) -> Vec<String> {
    let id = ext
        .nodes
        .iter()
        .find(|n| n.source_file == file && n.label == label)
        .map(|n| n.id.as_str())
        .unwrap_or_else(|| panic!("no node {label:?} in {file}"));
    let name = id2label(ext);
    ext.edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls" && e.source == id)
        .map(|e| {
            name.get(e.target.as_str())
                .copied()
                .unwrap_or("")
                .to_string()
        })
        .collect()
}

/// The first path segment of a node's source file: the crate of `crate_use_scope`.
fn crate_of<'a>(file: &BTreeMap<&str, &'a str>, id: &str) -> Option<&'a str> {
    file.get(id)
        .copied()
        .and_then(|f| f.split('/').next())
        .filter(|c| !c.is_empty())
}

/// Edges other than contains, case_of and method from a node of crate `src` to one of `dst`.
fn edges_between<'a>(ext: &'a Extraction, src: &str, dst: &str) -> Vec<&'a Edge> {
    let file: BTreeMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.source_file.as_str()))
        .collect();
    ext.edges
        .iter()
        .filter(|e| {
            !matches!(e.relation.as_str(), "contains" | "case_of" | "method")
                && crate_of(&file, &e.source) == Some(src)
                && crate_of(&file, &e.target) == Some(dst)
        })
        .collect()
}

/// The confidences of the `calls` edges from `src` to `tgt`, both as `source_file:label`.
fn call_conf(ext: &Extraction, src: &str, tgt: &str) -> Vec<String> {
    let at: BTreeMap<&str, String> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), format!("{}:{}", n.source_file, n.label)))
        .collect();
    ext.edges
        .iter()
        .filter(|e| {
            e.relation.as_str() == "calls"
                && at.get(e.source.as_str()).is_some_and(|s| s == src)
                && at.get(e.target.as_str()).is_some_and(|t| t == tgt)
        })
        .map(|e| e.confidence.as_str().to_string())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// The distinct confidences of `edges`.
fn confidences<'a>(edges: &[&'a Edge]) -> BTreeSet<&'a str> {
    edges.iter().map(|e| e.confidence.as_str()).collect()
}

// test_rust_anonymous_const.py: Go extracts no `const` or `static` item, so the WIDTH and READY
// labels are not asserted.

#[test]
fn test_anonymous_constants_preserve_file_identity() {
    let ext = run(&[(
        "codec.rs",
        "pub const WIDTH: usize = 8;\n\
         const _: () = assert!(WIDTH == 8);\n\
         const _: () = ();\n\
         static READY: bool = true;\n\
         pub fn encode() {}\n",
    )]);
    let ids: BTreeSet<&str> = ext.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids.len(), ext.nodes.len(), "duplicate node ids");
    let labels = label_set(&ext);
    for want in ["codec.rs", "encode()"] {
        assert!(labels.contains(want), "missing node label {want:?}");
    }
    assert!(!labels.contains("_"));
    assert!(ext.edges.iter().all(|e| e.source != e.target));
}

// test_rust_builtin_type_hubs.py

#[test]
fn test_rust_prelude_types_produce_no_nodes() {
    let ext = run(&[
        (
            "a.rs",
            "pub fn parse(items: Vec<String>, name: Option<String>) -> Result<u32, String> {\n    \
             let mut seen: std::collections::HashMap<String, u32> = std::collections::HashMap::new();\n    \
             let _ = &mut seen;\n    \
             Ok(name.map(|_| 1u32).unwrap_or(0))\n\
             }\n",
        ),
        (
            "b.rs",
            "pub struct Widget {\n    pub name: String,\n    pub parts: Vec<u32>,\n}\n\
             pub fn widget() -> Widget {\n    \
             Widget { name: String::new(), parts: Vec::new() }\n\
             }\n",
        ),
    ]);
    let labels = label_set(&ext);
    for builtin in ["Option", "Vec", "String", "Result", "HashMap"] {
        assert!(
            !labels.contains(builtin),
            "prelude type {builtin} must not become a node"
        );
    }
    assert!(
        labels.contains("Widget"),
        "a user-defined type must still become a node"
    );
}

#[test]
fn test_rust_locally_defined_prelude_name_is_kept() {
    // A crate may shadow a prelude name (its own `struct Result<T>`). The filter must not erase
    // references to a type the file actually defines.
    let ext = run(&[(
        "shadow.rs",
        "pub struct Result<T>(pub T);\npub struct Holder {\n    pub value: Result<u32>,\n}\n",
    )]);
    assert!(
        label_set(&ext).contains("Result"),
        "a locally defined Result must still become a node"
    );
    assert!(
        has_edge(&ext, "Holder", "references", "Result"),
        "references to the locally defined Result must survive"
    );
}

#[test]
fn test_rust_function_call_still_emits_calls() {
    let ext = run(&[(
        "lib.rs",
        "pub fn helper() -> u32 { 1 }\npub fn run() -> u32 { helper() }\n",
    )]);
    assert!(
        has_edge(&ext, "run()", "calls", "helper()"),
        "a real function call must stay `calls`"
    );
}

// #845: as upstream, a tuple-struct construction is a `references` edge (context `constructor`)
// and no `calls`; Go v0.12.0 writes `calls`.
#[test]
fn test_rust_newtype_construction_is_reference_not_call() {
    let ext = run(&[
        ("ids.rs", "pub struct ClientId(pub u32);\n"),
        (
            "use_ids.rs",
            "use crate::ids::ClientId;\n\
             pub fn wrap(raw: u32) -> u32 {\n    let _id = ClientId(raw);\n    raw\n}\n",
        ),
    ]);
    assert!(!has_edge(&ext, "wrap()", "calls", "ClientId"));
    let e = ext.edges.iter().find(|e| e.context == "constructor");
    let e = e.expect("a constructor edge");
    assert_eq!(
        (e.relation.as_str(), e.confidence.as_str()),
        ("references", "INFERRED")
    );
}

// A pair holds one `references` edge: the construction takes the signature reference's
// confidence, as upstream (`constructor`, `EXTRACTED`).
#[test]
fn test_rust_construction_keeps_the_confidence_of_the_signature_reference() {
    let ext = run(&[
        ("ids.rs", "pub struct ClientId(pub u32);\n"),
        (
            "use_ids.rs",
            "use crate::ids::ClientId;\n\
             pub fn wrap(raw: u32) -> ClientId {\n    ClientId(raw)\n}\n",
        ),
    ]);
    let e = ext.edges.iter().find(|e| e.context == "constructor");
    let e = e.expect("a constructor edge");
    assert_eq!(
        (e.confidence.as_str(), e.confidence_score),
        ("EXTRACTED", 1.0)
    );
}

// pins Go v0.12.0 (a tuple-struct construction is a `calls` edge and no `references`);
// upstream 0.9.107 emits `references` with context constructor -> P3
#[test]
fn test_rust_same_file_construction_is_reference_not_call() {
    let ext = run(&[(
        "ids.rs",
        "pub struct ClientId(pub u32);\n\
         pub fn wrap(raw: u32) -> u32 {\n    let _id = ClientId(raw);\n    raw\n}\n",
    )]);
    // #845: as upstream, a construction is a `references` edge with context `constructor`.
    assert!(!has_edge(&ext, "wrap()", "calls", "ClientId"));
    let e = ext.edges.iter().find(|e| e.context == "constructor");
    let e = e.expect("a constructor edge");
    assert_eq!(
        (e.relation.as_str(), e.confidence.as_str()),
        ("references", "EXTRACTED")
    );
}

// test_rust_case_collisions.py: names that fold to one id are two nodes (D-040; Go kept the first
// declared).

const IGNORE_RS: &str = "pub struct Ignore {\n    parent: u32,\n}\n\n\
     impl Ignore {\n    pub fn matched(&self) -> bool {\n        true\n    }\n}\n\n\
     pub fn ignore() -> Ignore {\n    build()\n}\n\n\
     fn build() -> Ignore {\n    Ignore { parent: 0 }\n}\n";

// D-040: both are nodes, the first declared keeps the plain id and the other is salted (Go: one
// node `Ignore` at L1, no `ignore()`; upstream emits both).
#[test]
fn test_function_and_struct_differing_by_case_are_both_extracted() {
    let ext = run(&[("dir.rs", IGNORE_RS)]);
    let at = |label: &str| -> Vec<&str> {
        ext.nodes
            .iter()
            .filter(|n| n.label == label && !n.source_file.is_empty())
            .map(|n| n.source_location.as_str())
            .collect()
    };
    assert_eq!(at("Ignore"), ["L1"]);
    assert_eq!(at("ignore()"), ["L11"]);
}

// pins Go v0.12.0 (the type keeps its id and Go labels the method `Ignore.matched()`, with a
// `contains` edge); upstream 0.9.107 emits `.matched()` with a `method` edge -> P3 (B28)
#[test]
fn test_struct_keeps_its_id_and_methods_when_a_function_shares_it() {
    let ids = |ext: &Extraction| -> BTreeSet<String> {
        ext.nodes
            .iter()
            .filter(|n| n.label == "Ignore" || n.label == "Ignore.matched()")
            .map(|n| n.id.to_string())
            .collect()
    };
    let solo = run(&[(
        "dir.rs",
        IGNORE_RS
            .replace("pub fn ignore() -> Ignore {\n    build()\n}\n\n", "")
            .as_str(),
    )]);
    let solo_ids = ids(&solo);
    assert_eq!(solo_ids.len(), 2);
    let ext = run(&[("dir.rs", IGNORE_RS)]);
    assert_eq!(ids(&ext), solo_ids);
    assert!(has_edge(&ext, "Ignore", "method", "Ignore.matched()"));
}

// D-040: the call inside `ignore()` is `ignore()`'s own (Go credited it to the node `Ignore`).
#[test]
fn test_salted_function_owns_its_own_body() {
    let ext = run(&[("dir.rs", IGNORE_RS)]);
    assert!(has_edge(&ext, "ignore()", "calls", "build()"));
    assert!(!has_edge(&ext, "Ignore", "calls", "build()"));
}

// D-040: the same two nodes in both orders (Go: the first declared kept the node).
#[test]
fn test_type_keeps_the_plain_id_whatever_the_declaration_order() {
    let forward = run(&[("dir.rs", IGNORE_RS)]);
    let reordered = run(&[(
        "dir.rs",
        "pub fn ignore() -> Ignore {\n    build()\n}\n\n\
         fn build() -> Ignore {\n    Ignore { parent: 0 }\n}\n\n\
         impl Ignore {\n    pub fn matched(&self) -> bool {\n        true\n    }\n}\n\n\
         pub struct Ignore {\n    parent: u32,\n}\n",
    )]);
    for ext in [&forward, &reordered] {
        assert!(label_set(ext).contains("Ignore"));
        assert!(label_set(ext).contains("ignore()"));
        assert!(has_edge(ext, "Ignore", "method", "Ignore.matched()"));
    }
}

// D-040: `e()` keeps the plain id, `E()` is salted (Go: one node `e()`, no `E()`).
#[test]
fn test_case_only_functions_are_both_salted() {
    let ext = run(&[(
        "literal.rs",
        "fn e(s: &str) -> u32 {\n    1\n}\n\nfn E(s: &str) -> u32 {\n    2\n}\n",
    )]);
    let labels = label_set(&ext);
    assert!(labels.contains("e()"));
    assert!(labels.contains("E()"));
}

// D-040: the cfg twins (one spelling) are one node at L2, and the case-only `Device_Num` struct
// is a node of its own (Go folded it into the twins).
#[test]
fn test_cfg_twins_still_share_one_node() {
    let twins = "#[cfg(unix)]\nfn device_num(p: &str) -> u64 {\n    1\n}\n\n\
                 #[cfg(windows)]\nfn device_num(p: &str) -> u64 {\n    2\n}\n";
    let at = |ext: &Extraction, label: &str| -> Vec<String> {
        ext.nodes
            .iter()
            .filter(|n| n.label == label && !n.source_file.is_empty())
            .map(|n| n.source_location.to_string())
            .collect()
    };
    let solo = run(&[("walk.rs", twins)]);
    assert_eq!(at(&solo, "device_num()"), ["L2"]);

    let ext = run(&[("walk.rs", format!("{twins}\nstruct Device_Num;\n").as_str())]);
    assert_eq!(at(&ext, "device_num()"), ["L2"]);
    assert_eq!(at(&ext, "Device_Num"), ["L11"]);
}

// D-040: `caller()` calls `ignore()`, `e()` and `E()`, each its own node (Go: `Ignore` and `e()`).
#[test]
fn test_calls_to_salted_functions_keep_their_in_file_edges() {
    let ext = run(&[(
        "dir.rs",
        format!(
            "{IGNORE_RS}\nfn e(s: &str) -> u32 {{\n    1\n}}\n\
             \nfn E(s: &str) -> u32 {{\n    2\n}}\n\
             \nfn caller() -> u32 {{\n    let _ = ignore();\n    e(\"a\") + E(\"b\")\n}}\n"
        )
        .as_str(),
    )]);
    let targets: BTreeSet<String> = calls_from(&ext, "dir.rs", "caller()").into_iter().collect();
    for want in ["ignore()", "e()", "E()"] {
        assert!(
            targets.contains(want),
            "caller() does not call {want}: {targets:?}"
        );
    }
}

#[test]
fn test_forward_reference_to_the_retained_type_lands_on_it() {
    // A reference above `struct Ignore` in a file that also has `fn ignore` resolves to the struct
    // even when another file declares an `Ignore` too.
    let ext = run(&[
        (
            "dir.rs",
            "fn before() -> Ignore {\n    ignore()\n}\n\n\
             pub struct Ignore {\n    parent: u32,\n}\n\n\
             impl Ignore {\n    pub fn matched(&self) -> bool {\n        true\n    }\n}\n\n\
             pub fn ignore() -> Ignore {\n    build()\n}\n\n\
             fn build() -> Ignore {\n    Ignore { parent: 0 }\n}\n",
        ),
        ("other.rs", "pub struct Ignore;\n"),
    ]);
    let before = ext
        .nodes
        .iter()
        .find(|n| n.label == "before()")
        .map(|n| n.id.as_str())
        .expect("node before()");
    let by_id: BTreeMap<&str, &Node> = ext.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let targets: Vec<(&str, &str)> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "references" && e.source == before)
        .map(|e| {
            let n = by_id[e.target.as_str()];
            (n.label.as_str(), n.source_file.as_str())
        })
        .collect();
    assert_eq!(targets, [("Ignore", "dir.rs")]);
}

// test_rust_crate_use_scope.py: Go binds a type name by its one definition in the corpus, with no
// crate scope. The Cargo.toml files of the upstream fixtures play no part in `extract` and are not
// written; the `.rs` files sit under the same crate directories.

const STRUCT_VALUE: &str = "pub struct Value;\n";
const USE_VALUE: &str = "pub fn get(v: &Value) -> Option<&Value> {\n    v.get(\"x\")\n}\n";

#[test]
fn test_external_crate_use_and_annotation_do_not_reach_a_local_crate() {
    // The `variant` row: Go has no node for an enum variant, so `Value` stays a stub.
    let ext = run(&[
        ("a/src/lib.rs", "pub enum Field {\n    Value(String),\n}\n"),
        (
            "b/src/lib.rs",
            format!("use serde_json::Value;\n\n{USE_VALUE}").as_str(),
        ),
    ]);
    assert!(edges_between(&ext, "b", "a").is_empty());
}

// pins Go v0.12.0; upstream 0.9.107 differs -> P3 B05
#[test]
fn test_external_crate_use_alone_does_not_reach_a_local_crate() {
    // Holds because nothing is referenced: the `use` is an import of an external node.
    let ext = run(&[
        ("a/src/lib.rs", "pub enum Field {\n    Value(String),\n}\n"),
        ("b/src/lib.rs", "use serde_json::Value;\n\npub fn f() {}\n"),
    ]);
    assert!(edges_between(&ext, "b", "a").is_empty());
}

#[test]
fn test_annotation_without_any_use_does_not_reach_a_local_crate() {
    let ext = run(&[
        ("a/src/lib.rs", "pub enum Field {\n    Value(String),\n}\n"),
        ("b/src/lib.rs", USE_VALUE),
    ]);
    assert!(edges_between(&ext, "b", "a").is_empty());
}

#[test]
fn test_std_use_does_not_reach_a_same_named_local_struct() {
    let ext = run(&[
        ("a/src/lib.rs", "pub struct HashMap;\n"),
        (
            "b/src/lib.rs",
            "use std::collections::HashMap;\n\npub fn f(m: &HashMap<u8, u8>) {}\n",
        ),
    ]);
    assert!(edges_between(&ext, "b", "a").is_empty());
}

#[test]
fn test_workspace_crate_use_reaches_that_crate() {
    let ext = run(&[
        ("a/src/lib.rs", STRUCT_VALUE),
        (
            "b/src/lib.rs",
            format!("use a::Value;\n\n{USE_VALUE}").as_str(),
        ),
    ]);
    assert!(!edges_between(&ext, "b", "a").is_empty());
}

#[test]
fn test_crate_relative_use_reaches_its_own_module() {
    let ext = run(&[
        (
            "b/src/lib.rs",
            format!("mod model;\nuse crate::model::Value;\n\n{USE_VALUE}").as_str(),
        ),
        ("b/src/model.rs", STRUCT_VALUE),
    ]);
    assert!(!edges_between(&ext, "b", "b").is_empty());
}

// pins Go v0.12.0; upstream 0.9.107 differs -> P3 B05
#[test]
fn test_same_named_types_in_two_crates_have_no_edge_without_a_use() {
    // Holds because nothing references either type.
    let ext = run(&[
        ("a/src/lib.rs", STRUCT_VALUE),
        ("b/src/lib.rs", STRUCT_VALUE),
    ]);
    assert!(edges_between(&ext, "a", "b").is_empty());
    assert!(edges_between(&ext, "b", "a").is_empty());
}

#[test]
fn test_a_use_of_this_crate_keeps_the_binding_extracted() {
    let ext = run(&[
        (
            "b/src/lib.rs",
            format!("mod model;\nuse crate::model::Value;\n\n{USE_VALUE}").as_str(),
        ),
        ("b/src/model.rs", STRUCT_VALUE),
    ]);
    let edges = edges_between(&ext, "b", "b");
    assert!(!edges.is_empty());
    let confidence: BTreeSet<&str> = edges.iter().map(|e| e.confidence.as_str()).collect();
    assert_eq!(confidence, BTreeSet::from(["EXTRACTED"]));
}

#[test]
fn test_a_use_of_a_reexporting_crate_reaches_the_defining_crate() {
    // `api` re-exports `corelib`'s type, as axum re-exports axum-core's.
    let ext = run(&[
        ("corelib/src/lib.rs", "pub struct FromRequestParts;\n"),
        ("api/src/lib.rs", "pub use corelib::FromRequestParts;\n"),
        (
            "plugin/src/lib.rs",
            "use api::FromRequestParts;\n\npub fn f(x: &FromRequestParts) {}\n",
        ),
    ]);
    assert!(!edges_between(&ext, "plugin", "corelib").is_empty());
}

#[test]
fn test_a_super_use_of_a_reexported_type_reaches_the_defining_crate() {
    // axum/src/extract/connect_info.rs: `use super::{.., FromRequestParts}` where the parent
    // module re-exports an axum-core type.
    let ext = run(&[
        ("corelib/src/lib.rs", "pub struct FromRequestParts;\n"),
        (
            "api/src/lib.rs",
            "pub mod sub;\npub use corelib::FromRequestParts;\n",
        ),
        (
            "api/src/sub.rs",
            "use super::FromRequestParts;\n\npub fn f(x: &FromRequestParts) {}\n",
        ),
    ]);
    assert!(!edges_between(&ext, "api", "corelib").is_empty());
}

#[test]
fn test_a_use_of_a_scanned_crate_keeps_the_binding_extracted() {
    let ext = run_crates(
        &[
            ("corelib/src/lib.rs", "pub struct FromRequestParts;\n"),
            (
                "plugin/src/lib.rs",
                "use corelib::FromRequestParts;\n\npub fn f(x: &FromRequestParts) {}\n",
            ),
        ],
        &[("corelib", "corelib", &[]), ("plugin", "plugin", &[])],
    );
    let edges = edges_between(&ext, "plugin", "corelib");
    assert!(!edges.is_empty());
    let confidence: BTreeSet<&str> = edges.iter().map(|e| e.confidence.as_str()).collect();
    assert_eq!(confidence, BTreeSet::from(["EXTRACTED"]));
}

// pins Go v0.12.0 (b's get() references a's Value); upstream 0.9.107 emits no edge -> P3 (B05)
#[test]
fn test_external_crate_use_and_annotation_do_not_reach_a_local_crate_struct() {
    // The `struct` row of the parametrized upstream test.
    let ext = run(&[
        ("a/src/lib.rs", STRUCT_VALUE),
        (
            "b/src/lib.rs",
            format!("use serde_json::Value;\n\n{USE_VALUE}").as_str(),
        ),
    ]);
    assert!(!edges_between(&ext, "b", "a").is_empty());
    assert!(has_edge(&ext, "get()", "references", "Value"));
}

// graphify-rs-02k (B05): with no manifest a name bound by name only is INFERRED, as upstream does.
#[test]
fn test_grouped_external_use_does_not_reach_a_local_crate() {
    let ext = run(&[
        (
            "a/src/lib.rs",
            "pub enum Field {\n    Value(String),\n}\npub struct Map;\n",
        ),
        (
            "b/src/lib.rs",
            "use serde_json::{Map, Value};\n\npub fn f(m: &Map<String, Value>) {}\n",
        ),
    ]);
    assert_eq!(
        confidences(&edges_between(&ext, "b", "a")),
        BTreeSet::from(["INFERRED"])
    );
}

// pins Go v0.12.0 (no edge to a or c: two `Value` and no scope, so b's get() keeps a stub);
// upstream 0.9.107 emits an edge to a -> P3 (B05)
#[test]
fn test_workspace_crate_use_reaches_the_named_crate_not_a_namesake() {
    let ext = run(&[
        ("a/src/lib.rs", STRUCT_VALUE),
        ("c/src/lib.rs", STRUCT_VALUE),
        (
            "b/src/lib.rs",
            format!("use a::Value;\n\n{USE_VALUE}").as_str(),
        ),
    ]);
    assert!(edges_between(&ext, "b", "a").is_empty());
    assert!(edges_between(&ext, "b", "c").is_empty());
    assert!(has_edge(&ext, "get()", "references", "Value"));
}

#[test]
fn test_workspace_crate_use_does_not_reach_another_crates_namesake() {
    // `osiris_types` (package `osiris-types`) has no `Config`; `server` has one.
    let ext = run_crates(
        &[
            ("osiris-types/src/lib.rs", "pub struct Other;\n"),
            ("server/src/lib.rs", "pub struct Config;\n"),
            (
                "plugin/src/lib.rs",
                "use osiris_types::Config;\n\npub fn f(c: &Config) {}\n",
            ),
        ],
        &[
            ("osiris-types", "osiris-types", &[]),
            ("server", "server", &[]),
            ("plugin", "plugin", &[]),
        ],
    );
    assert!(edges_between(&ext, "plugin", "server").is_empty());
}

// pins Go v0.12.0 (no edge to either crate: two `Config` and no scope, so f() keeps a stub);
// upstream 0.9.107 emits an edge to osiris-types -> P3 (B05)
#[test]
fn test_workspace_crate_use_reaches_its_own_crate_when_two_crates_share_a_name() {
    let ext = run(&[
        ("osiris-types/src/lib.rs", "pub struct Config;\n"),
        ("server/src/lib.rs", "pub struct Config;\n"),
        (
            "plugin/src/lib.rs",
            "use osiris_types::Config;\n\npub fn f(c: &Config) {}\n",
        ),
    ]);
    assert!(edges_between(&ext, "plugin", "osiris-types").is_empty());
    assert!(edges_between(&ext, "plugin", "server").is_empty());
    assert!(has_edge(&ext, "f()", "references", "Config"));
}

// graphify-rs-02k (B05)
#[test]
fn test_a_crate_less_binding_is_flagged_inferred_not_extracted() {
    // No Cargo.toml is read: the binding is by name only, so INFERRED (Go: EXTRACTED).
    let ext = run(&[
        ("a/src/lib.rs", STRUCT_VALUE),
        (
            "b/src/lib.rs",
            format!("use serde_json::Value;\n\n{USE_VALUE}").as_str(),
        ),
    ]);
    assert_eq!(
        confidences(&edges_between(&ext, "b", "a")),
        BTreeSet::from(["INFERRED"])
    );
}

// pins Go v0.12.0 (no edge to corelib or other: two `FromRequestParts`, so f() keeps a stub);
// upstream 0.9.107 emits an edge to corelib -> P3 (B05)
#[test]
fn test_a_reexport_does_not_reach_an_unrelated_namesake() {
    let ext = run(&[
        ("corelib/src/lib.rs", "pub struct FromRequestParts;\n"),
        ("other/src/lib.rs", "pub struct FromRequestParts;\n"),
        ("api/src/lib.rs", "pub use corelib::FromRequestParts;\n"),
        (
            "plugin/src/lib.rs",
            "use api::FromRequestParts;\n\npub fn f(x: &FromRequestParts) {}\n",
        ),
    ]);
    assert!(edges_between(&ext, "plugin", "corelib").is_empty());
    assert!(edges_between(&ext, "plugin", "other").is_empty());
}

// graphify-rs-02k (B05): no manifest, so the name binds by name only, INFERRED.
#[test]
fn test_a_crate_restricted_reexport_does_not_leak_out_of_its_crate() {
    let ext = run(&[
        ("corelib/src/lib.rs", "pub struct FromRequestParts;\n"),
        (
            "api/src/lib.rs",
            "pub(crate) use corelib::FromRequestParts;\n",
        ),
        (
            "plugin/src/lib.rs",
            "use api::FromRequestParts;\n\npub fn f(x: &FromRequestParts) {}\n",
        ),
    ]);
    assert_eq!(
        confidences(&edges_between(&ext, "plugin", "corelib")),
        BTreeSet::from(["INFERRED"])
    );
}

// test_rust_in_file_call_binding.py

#[test]
fn test_type_qualified_call_binds_to_that_types_method() {
    let ext = run(&[(
        "lib.rs",
        "struct A;\n\
         struct B;\n\
         impl A { fn new() -> A { A } }\n\
         impl B { fn new() -> B { B } }\n\
         fn make_a() -> A { A::new() }\n\
         fn make_b() -> B { crate::B::new() }\n\
         impl A { fn again() -> A { Self::new() } }\n",
    )]);
    let calls = calls_at(&ext);
    assert!(has_call(&calls, "make_a()", "A.new()", "L3"), "{calls:?}");
    assert!(has_call(&calls, "make_b()", "B.new()", "L4"), "{calls:?}");
    assert!(has_call(&calls, "A.again()", "A.new()", "L3"), "{calls:?}");
    assert!(!has_call(&calls, "make_a()", "B.new()", "L4"), "{calls:?}");
    assert!(!has_call(&calls, "make_b()", "A.new()", "L3"), "{calls:?}");
}

#[test]
fn test_call_on_a_type_the_file_does_not_implement_gets_no_edge() {
    let ext = run(&[(
        "lib.rs",
        "use std::sync::Arc;\n\
         struct Builder;\n\
         impl Builder { fn new() -> Builder { Builder } fn default() -> Builder { Builder } }\n\
         fn shared() -> Arc<u8> { Arc::new(1) }\n\
         fn options() -> Vec<u8> { Vec::default() }\n",
    )]);
    let calls = calls_at(&ext);
    let bad: Vec<_> = calls
        .iter()
        .filter(|c| c.0 == "shared()" || c.0 == "options()")
        .collect();
    assert!(bad.is_empty(), "{calls:?}");
}

#[test]
fn test_self_call_binds_to_the_callers_own_type() {
    let ext = run(&[(
        "lib.rs",
        "struct A;\n\
         struct B;\n\
         impl A {\n\
         \x20   fn run(&self) { self.go(); self.stop(); }\n\
         \x20   fn go(&self) {}\n\
         }\n\
         impl B {\n\
         \x20   fn go(&self) {}\n\
         \x20   fn stop(&self) {}\n\
         }\n",
    )]);
    let calls = calls_at(&ext);
    assert!(has_call(&calls, "A.run()", "A.go()", "L5"), "{calls:?}");
    assert!(!has_call(&calls, "A.run()", "B.go()", "L8"), "{calls:?}");
    // A has no `stop`: B's is never the target.
    assert!(!has_call(&calls, "A.run()", "B.stop()", "L9"), "{calls:?}");
}

// pins Go v0.12.0 (INFERRED edge close() -> Child.drop(), no edge from count()); upstream 0.9.107
// emits no edge from either -> P3
#[test]
fn test_bare_call_never_binds_to_a_method_and_member_call_never_to_a_free_fn() {
    // Go binds a bare `drop(c)` to the one same-file method named `drop`; `v.total()` has no
    // receiver qualifier that matches the free `total()`.
    let ext = run(&[(
        "lib.rs",
        "struct Child;\n\
         impl Drop for Child { fn drop(&mut self) {} }\n\
         fn total() -> usize { 0 }\n\
         fn close(c: Child) { drop(c); }\n\
         fn count(v: &Stats) -> usize { v.total() }\n",
    )]);
    assert_eq!(
        call_conf(&ext, "lib.rs:close()", "lib.rs:Child.drop()"),
        ["INFERRED"]
    );
    assert!(calls_from(&ext, "lib.rs", "count()").is_empty());
}

// test_rust_macro_argument_calls.py (B44, D-130): a call among the tokens of an allowlisted
// expression macro's arguments is a bare call.

#[test]
fn test_call_inside_macro_arguments_links_in_file() {
    let ext = run(&[(
        "lib.rs",
        "fn width() -> usize { 3 }\n\
         fn height() -> usize { 4 }\n\
         fn report() { println!(\"{} {}\", width(), height()); }\n\
         fn check() { assert_eq!(width(), 3); }\n\
         fn many() -> Vec<usize> { vec![width(), 1] }\n",
    )]);
    for (src, tgt) in [
        ("report()", "width()"),
        ("report()", "height()"),
        ("check()", "width()"),
        ("many()", "width()"),
    ] {
        assert_eq!(
            call_conf(&ext, &format!("lib.rs:{src}"), &format!("lib.rs:{tgt}")),
            ["INFERRED"]
        );
    }
}

#[test]
fn test_nested_token_trees_are_scanned() {
    let ext = run(&[(
        "lib.rs",
        "fn inner() -> u8 { 1 }\n\
         fn outer() { println!(\"{:?}\", (Some(inner()), [inner()])); }\n",
    )]);
    assert!(has_edge(&ext, "outer()", "calls", "inner()"));
}

#[test]
fn test_parsed_call_keeps_the_edge_over_an_earlier_macro_call() {
    let ext = run(&[(
        "lib.rs",
        "fn compute(x: u8) -> u8 { x }\n\
         fn run() {\n    assert_eq!(compute(2), 2);\n    let _ = compute(2);\n}\n",
    )]);
    let by_id: BTreeMap<&str, &Node> = ext.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let at: Vec<String> = ext
        .edges
        .iter()
        .filter(|e| {
            e.relation.as_str() == "calls"
                && by_id[e.source.as_str()].label == "run()"
                && by_id[e.target.as_str()].label == "compute()"
        })
        .map(|e| e.source_location.to_string())
        .collect();
    // Graph::add_edge keeps the first edge: the parsed call (L4) precedes the macro one (L3).
    assert_eq!(at.first().map(String::as_str), Some("L4"));
}

#[test]
fn test_call_inside_macro_reaches_a_function_imported_from_another_file() {
    let ext = run(&[
        (
            "src/formatter.rs",
            "pub fn format_line() -> String { String::new() }\n",
        ),
        (
            "src/main.rs",
            "mod formatter;\n\
             use crate::formatter::format_line;\n\
             fn main() { println!(\"{}\", format_line()); }\n",
        ),
    ]);
    assert!(has_edge(&ext, "main()", "calls", "format_line()"));
}

#[test]
fn test_unlisted_macro_arguments_are_not_scanned() {
    let ext = run(&[(
        "lib.rs",
        "fn h() -> u8 { 3 }\n\
         fn f(x: u8) -> u8 { x }\n\
         fn run() {\n    println!(\"{}\", f(1));\n    my_dsl!(h());\n}\n",
    )]);
    assert!(has_edge(&ext, "run()", "calls", "f()"));
    assert!(!has_edge(&ext, "run()", "calls", "h()"));
}

#[test]
fn test_method_path_and_constructor_tokens_are_not_bare_calls() {
    let ext = run(&[(
        "lib.rs",
        "struct Wrap(u8);\n\
         fn len() -> usize { 0 }\n\
         fn new() -> u8 { 0 }\n\
         fn show(v: Vec<u8>) { println!(\"{} {} {:?}\", v.len(), Vec::<u8>::new().len(), Wrap(1).0); }\n",
    )]);
    assert!(calls_from(&ext, "lib.rs", "show()").is_empty());
}

#[test]
fn test_nested_macro_name_is_not_a_call() {
    let ext = run(&[(
        "lib.rs",
        "fn format() -> String { String::new() }\n\
         fn show() { println!(\"{}\", format!(\"x\")); }\n",
    )]);
    assert!(!has_edge(&ext, "show()", "calls", "format()"));
}

#[test]
fn test_macro_rules_body_is_not_scanned() {
    let ext = run(&[(
        "lib.rs",
        "fn helper() {}\n\
         macro_rules! twice { ($e:expr) => { helper(); helper(); }; }\n\
         fn idle() {}\n",
    )]);
    assert!(pairs(&ext, "calls").iter().all(|p| p.1 != "helper()"));
}

#[test]
fn test_dsl_macros_are_not_scanned() {
    let ext = run(&[(
        "lib.rs",
        "fn users() {}\n\
         fn name() {}\n\
         table! { users (id) { id -> Int4, } }\n\
         fn gen() { quote! { #name(1) }; html! { <div>{ users() }</div> }; }\n",
    )]);
    assert!(
        pairs(&ext, "calls")
            .iter()
            .all(|p| p.1 != "users()" && p.1 != "name()")
    );
}

// D-423: EXTRACTED, as upstream
#[test]
fn test_a_parsed_call_keeps_extracted_when_the_macro_comes_first() {
    // The call inside `println!` is read too (L2, first); both calls are the one deduped edge.
    let ext = run(&[(
        "lib.rs",
        "fn compute(x: u8) -> u8 { x }\n\
         fn run() { println!(\"{}\", compute(1)); let _y = compute(2); }\n",
    )]);
    assert_eq!(
        call_conf(&ext, "lib.rs:run()", "lib.rs:compute()"),
        ["EXTRACTED"]
    );
}

// test_rust_macro_rules.py: Go has no `macro_definition` node and no macro-name binding. Only the
// negative is ported.

// pins Go v0.12.0; upstream 0.9.107 differs -> P3
#[test]
fn test_scoped_macro_invocation_stays_unresolved() {
    // Holds because no `info` is defined: the macro name is a call to `info`, with nothing to bind.
    let ext = run(&[("lib.rs", "fn run() {\n    log::info!(\"hi\");\n}\n")]);
    assert!(pairs(&ext, "calls").is_empty());
}

#[test]
fn test_blocklisted_name_in_macro_arguments_is_no_call() {
    let ext = run(&[(
        "lib.rs",
        "fn run() -> u8 { 1 }\n\
         fn go() { println!(\"{}\", run()); }\n",
    )]);
    assert!(!has_edge(&ext, "go()", "calls", "run()"));
}

#[test]
fn test_a_path_qualified_log_macro_is_scanned() {
    let ext = run(&[(
        "lib.rs",
        "fn state() -> u8 { 0 }\n\
         fn tick() {\n    log::info!(\"{}\", state());\n}\n",
    )]);
    assert!(has_edge(&ext, "tick()", "calls", "state()"));
}

// test_rust_scoped_call_resolution.py: Go binds `module::f()` by the receiver's last segment
// against the path tokens of the defining file, and marks the edge INFERRED.

#[test]
fn test_bare_super_and_self_are_skipped() {
    // Bare `super::`/`self::` names no module file: the call has no type to start from.
    let ext = run(&[
        (
            "src/a.rs",
            "pub fn run() { super::helper(); self::helper2(); }\n",
        ),
        ("src/b.rs", "pub fn helper() {}\npub fn helper2() {}\n"),
    ]);
    assert!(calls_from(&ext, "src/a.rs", "run()").is_empty());
}

#[test]
fn test_rust_scoped_call_cannot_bind_across_languages() {
    // Rust `b::helper()` with a Python b.py defining helper: no cross-language edge.
    let ext = run(&[
        ("src/a.rs", "pub fn run() { b::helper(); }\n"),
        ("src/b.py", "def helper():\n    pass\n"),
    ]);
    assert!(calls_from(&ext, "src/a.rs", "run()").is_empty());
}

#[test]
fn test_bare_name_calls_keep_their_existing_resolution() {
    let ext = run(&[
        ("src/a.rs", "pub fn run() { helper(); }\n"),
        ("src/b.rs", "pub fn helper() {}\n"),
    ]);
    assert!(has_edge(&ext, "run()", "calls", "helper()"));
}

#[test]
fn test_underscore_module_resolves() {
    let ext = run(&[
        ("src/_internal.rs", "pub fn helper() {}\n"),
        (
            "src/main.rs",
            "mod _internal;\nfn run() { crate::_internal::helper(); }\n",
        ),
    ]);
    let pairs: BTreeSet<(String, String)> = {
        let by_id: BTreeMap<&str, &Node> = ext.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        let where_ = |id: &str| {
            by_id
                .get(id)
                .map(|n| format!("{}:{}", n.source_file, n.label))
                .unwrap_or_default()
        };
        ext.edges
            .iter()
            .filter(|e| e.relation.as_str() == "calls")
            .map(|e| (where_(&e.source), where_(&e.target)))
            .collect()
    };
    assert!(
        pairs.contains(&(
            "src/main.rs:run()".to_string(),
            "src/_internal.rs:helper()".to_string()
        )),
        "{pairs:?}"
    );
}

#[test]
fn test_path_call_does_not_bind_to_a_same_named_local_function() {
    let ext = run(&[
        (
            "src/a.rs",
            "fn helper() {}\nfn run() { crate::b::helper(); }\n",
        ),
        ("src/b.rs", "pub fn helper() {}\n"),
    ]);
    let by_id: BTreeMap<&str, &Node> = ext.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let where_ = |id: &str| {
        by_id
            .get(id)
            .map(|n| format!("{}:{}", n.source_file, n.label))
            .unwrap_or_default()
    };
    let pairs: BTreeSet<(String, String)> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .map(|e| (where_(&e.source), where_(&e.target)))
        .collect();
    let call = |s: &str, t: &str| pairs.contains(&(s.to_string(), t.to_string()));
    assert!(call("src/a.rs:run()", "src/b.rs:helper()"), "{pairs:?}");
    assert!(!call("src/a.rs:run()", "src/a.rs:helper()"), "{pairs:?}");
}

// D-125: the one survivor of the qualifier is EXTRACTED (Go: INFERRED)
#[test]
fn test_module_qualified_call_resolves_to_the_named_module() {
    // c.rs defines a same-named helper: the qualifier, not the name, decides.
    let ext = run(&[
        ("src/a.rs", "pub fn run() { b::helper(); }\n"),
        ("src/b.rs", "pub fn helper() {}\n"),
        ("src/c.rs", "pub fn helper() {}\n"),
    ]);
    assert_eq!(
        call_conf(&ext, "src/a.rs:run()", "src/b.rs:helper()"),
        ["EXTRACTED"]
    );
    assert!(call_conf(&ext, "src/a.rs:run()", "src/c.rs:helper()").is_empty());
}

// D-125: EXTRACTED (Go: INFERRED)
#[test]
fn test_mod_rs_form_resolves() {
    let ext = run(&[
        ("src/a.rs", "pub fn run() { util::helper(); }\n"),
        ("src/util/mod.rs", "pub fn helper() {}\n"),
    ]);
    assert_eq!(
        call_conf(&ext, "src/a.rs:run()", "src/util/mod.rs:helper()"),
        ["EXTRACTED"]
    );
}

// D-125: two survivors make no edge (Go: INFERRED edge to src/b.rs, the file in the caller's
// directory)
#[test]
fn test_two_matching_module_files_emit_nothing() {
    let ext = run(&[
        ("src/a.rs", "pub fn run() { b::helper(); }\n"),
        ("src/b.rs", "pub fn helper() {}\n"),
        ("src/b/mod.rs", "pub fn helper() {}\n"),
    ]);
    assert!(call_conf(&ext, "src/a.rs:run()", "src/b.rs:helper()").is_empty());
    assert!(call_conf(&ext, "src/a.rs:run()", "src/b/mod.rs:helper()").is_empty());
}

// pins Go v0.12.0 (INFERRED edge to the impl method Helper.helper()); upstream 0.9.107 emits no
// edge -> P3 (B26)
#[test]
fn test_uppercase_qualifier_is_a_type_not_a_module() {
    let ext = run(&[
        ("src/a.rs", "pub fn run() { Helper::helper(); }\n"),
        (
            "src/helper.rs",
            "pub struct Helper;\nimpl Helper { pub fn helper() {} }\npub fn helper() {}\n",
        ),
    ]);
    assert_eq!(
        call_conf(&ext, "src/a.rs:run()", "src/helper.rs:Helper.helper()"),
        ["INFERRED"]
    );
}

// D-125: EXTRACTED (Go: INFERRED)
#[test]
fn test_crate_qualified_path_verifies_against_directories() {
    let ext = run(&[
        ("src/a.rs", "pub fn run() { crate::util::helper(); }\n"),
        ("src/util.rs", "pub fn helper() {}\n"),
    ]);
    assert_eq!(
        call_conf(&ext, "src/a.rs:run()", "src/util.rs:helper()"),
        ["EXTRACTED"]
    );
}

// D-125: no edge (Go: INFERRED edge to the local fs.rs read())
#[test]
fn test_std_qualified_call_does_not_bind_to_local_shadow() {
    let ext = run(&[
        (
            "src/a.rs",
            "pub fn run() { let _ = std::fs::read(\"x\"); }\n",
        ),
        (
            "src/fs.rs",
            "pub fn read(p: &str) -> Vec<u8> { Vec::new() }\n",
        ),
    ]);
    assert!(call_conf(&ext, "src/a.rs:run()", "src/fs.rs:read()").is_empty());
}

// D-125: no edge (Go: INFERRED edge to the local fs.rs read())
#[test]
fn test_use_bound_qualifier_from_std_is_skipped() {
    let ext = run(&[
        (
            "src/a.rs",
            "use std::fs;\npub fn run() { let _ = fs::read(\"x\"); }\n",
        ),
        (
            "src/fs.rs",
            "pub fn read(p: &str) -> Vec<u8> { Vec::new() }\n",
        ),
    ]);
    assert!(call_conf(&ext, "src/a.rs:run()", "src/fs.rs:read()").is_empty());
}

// D-125: no edge (Go: INFERRED edge to the local fs.rs read()); `self` in a list binds `fs`
#[test]
fn test_use_self_in_list_qualifier_from_std_is_skipped_d125() {
    let ext = run(&[
        (
            "src/a.rs",
            "use std::fs::{self, File};\npub fn run() { let _ = fs::read(\"x\"); }\n",
        ),
        (
            "src/fs.rs",
            "pub fn read(p: &str) -> Vec<u8> { Vec::new() }\n",
        ),
    ]);
    assert!(call_conf(&ext, "src/a.rs:run()", "src/fs.rs:read()").is_empty());
}

// D-125: no edge (Go: INFERRED edge to the local json.rs from_str()); an `as` alias binds `json`
#[test]
fn test_use_as_alias_qualifier_from_outside_is_skipped_d125() {
    let ext = run(&[
        (
            "src/a.rs",
            "use serde_json as json;\npub fn run() { json::from_str(\"x\"); }\n",
        ),
        ("src/json.rs", "pub fn from_str(s: &str) {}\n"),
    ]);
    assert!(call_conf(&ext, "src/a.rs:run()", "src/json.rs:from_str()").is_empty());
}

// D-125: EXTRACTED (Go: INFERRED)
#[test]
fn test_use_bound_qualifier_from_crate_still_resolves() {
    let ext = run(&[
        (
            "src/a.rs",
            "use crate::util;\npub fn run() { util::helper(); }\n",
        ),
        ("src/util.rs", "pub fn helper() {}\n"),
    ]);
    assert_eq!(
        call_conf(&ext, "src/a.rs:run()", "src/util.rs:helper()"),
        ["EXTRACTED"]
    );
}

// D-125: no edge, with the manifests of the two packages (Go: INFERRED edge into
// crate_b/src/util.rs f())
#[test]
fn test_crate_path_does_not_cross_into_another_workspace_crate() {
    let ext = run_crates(
        &[
            (
                "crate_a/src/main.rs",
                "mod util;\nfn run() { crate::util::f(); }\n",
            ),
            ("crate_a/src/util.rs", "pub fn g() {}\n"),
            ("crate_b/src/util.rs", "pub fn f() {}\n"),
        ],
        &[("crate_a", "a", &[]), ("crate_b", "b", &[])],
    );
    assert!(call_conf(&ext, "crate_a/src/main.rs:run()", "crate_b/src/util.rs:f()").is_empty());
}

// D-125: no edge (Go: INFERRED edge to the impl method Db.open())
#[test]
fn test_module_path_never_names_an_impl_method() {
    let ext = run(&[
        (
            "src/store.rs",
            "pub struct Db;\nimpl Db { pub fn open(&self) {} }\n",
        ),
        ("src/main.rs", "mod store;\nfn run() { store::open(); }\n"),
    ]);
    assert!(call_conf(&ext, "src/main.rs:run()", "src/store.rs:Db.open()").is_empty());
}

// test_rust_self_member_calls.py: Go binds `self.m()` to a method of the caller's own type node,
// which is per file: it never resolves a self call to an impl block of another file.

#[test]
fn test_self_call_same_file_control_is_unaffected() {
    let ext = run(&[(
        "lib.rs",
        "struct Widget { n: u32 }\n\
         impl Widget {\n\
         \x20   fn get(&self) -> u32 { self.n }\n\
         \x20   fn show(&self) -> u32 { self.get() }\n\
         }\n",
    )]);
    assert!(has_edge(&ext, "Widget.show()", "calls", "Widget.get()"));
}

#[test]
fn test_generic_self_call_does_not_cross_unrelated_same_named_families() {
    let ext = run(&[
        ("a/state.rs", "pub struct Bucket<T> { value: T }\n"),
        (
            "a/read.rs",
            "impl<T> Bucket<T> {\n    pub fn fetch_value(&self) {}\n}\n",
        ),
        ("b/state.rs", "pub struct Bucket<T> { value: T }\n"),
        (
            "b/run.rs",
            "impl<U> Bucket<U> {\n    pub fn run(&self) { self.fetch_value(); }\n}\n",
        ),
    ]);
    assert!(calls_from(&ext, "b/run.rs", "Bucket.run()").is_empty());
}

#[test]
fn test_generic_self_call_without_a_declaration_fails_closed() {
    // Impl blocks alone do not prove that same-named owners are one family.
    let ext = run(&[
        (
            "method.rs",
            "impl<T> Bucket<T> { pub fn fetch_value(&self) {} }\n",
        ),
        (
            "caller.rs",
            "impl<U> Bucket<U> {\n    pub fn run(&self) { self.fetch_value(); }\n}\n",
        ),
    ]);
    assert!(calls_from(&ext, "caller.rs", "Bucket.run()").is_empty());
}

// pins Go v0.12.0; upstream 0.9.107 differs -> P3
#[test]
fn test_generic_self_call_counts_collapsed_same_file_declarations() {
    // Holds because Go never resolves a self call across files.
    let ext = run(&[
        (
            "state.rs",
            "pub mod a { pub struct Bucket<T>(pub T); }\npub mod b { pub struct Bucket<T>(pub T); }\n",
        ),
        (
            "a_impl.rs",
            "impl<T> Bucket<T> {\n    pub fn fetch_value(&self) {}\n}\n",
        ),
        (
            "fallback.rs",
            "pub trait Fallback { fn fetch_value(&self) {} }\n",
        ),
        (
            "b_impl.rs",
            "impl<T> Fallback for Bucket<T> {}\nimpl<U> Bucket<U> {\n    pub fn run(&self) { self.fetch_value(); }\n}\n",
        ),
    ]);
    assert!(calls_from(&ext, "b_impl.rs", "Bucket.run()").is_empty());
}

#[test]
fn test_scoped_self_call_remains_deferred_across_impl_files() {
    // `Self::method()` is a scoped-call form, outside this resolver slice.
    let ext = run(&[
        ("state.rs", "pub struct Bucket<T> { value: T }\n"),
        (
            "method.rs",
            "impl<T> Bucket<T> {\n    pub fn fetch_value(&self) {}\n}\n",
        ),
        (
            "caller.rs",
            "impl<U> Bucket<U> {\n    pub fn run(&self) { Self::fetch_value(self); }\n}\n",
        ),
    ]);
    assert!(calls_from(&ext, "caller.rs", "Bucket.run()").is_empty());
}

#[test]
fn test_self_call_to_ambiguous_type_name_yields_no_edge() {
    // Two different structs share the bare name `Config`, and both define a same-named method.
    let ext = run(&[
        (
            "a.rs",
            "struct Config { x: i32 }\nimpl Config {\n    fn load(&self) -> i32 { self.x }\n}\n",
        ),
        (
            "b.rs",
            "struct Config { y: i32 }\nimpl Config {\n    fn load(&self) -> i32 { self.y }\n}\n",
        ),
        (
            "c.rs",
            "struct Config { z: i32 }\nimpl Config {\n    fn start(&self) -> i32 { self.load() }\n}\n",
        ),
    ]);
    assert!(calls_from(&ext, "c.rs", "Config.start()").is_empty());
}

#[test]
fn test_self_call_to_undefined_method_yields_no_edge() {
    let ext = run(&[(
        "lib.rs",
        "struct Widget { n: u32 }\nimpl Widget {\n    fn show(&self) -> u32 { self.missing() }\n}\n",
    )]);
    assert!(calls_from(&ext, "lib.rs", "Widget.show()").is_empty());
}

#[test]
fn test_self_call_does_not_link_across_two_unrelated_types_sharing_a_name() {
    // Two unrelated structs share the bare name `Config`; each defines a different method. A
    // caller in one type's impl must not link to a method that only exists on the other.
    let ext = run(&[
        (
            "a.rs",
            "struct Config { x: i32 }\nimpl Config {\n    fn foo(&self) -> i32 { self.x }\n}\n",
        ),
        (
            "b.rs",
            "struct Config { y: i32 }\nimpl Config {\n    fn bar(&self) -> i32 { self.y }\n    fn start(&self) -> i32 { self.foo() }\n}\n",
        ),
    ]);
    assert!(calls_from(&ext, "b.rs", "Config.start()").is_empty());
}

// test_rust_type_alias_union.py

const ALIAS_SRC: &str = "pub type Callback = fn(i32) -> i32;\n\
     pub type Res<T> = Result<T, Error>;\n\
     pub struct Error;\n\
     pub union Bits {\n    i: u32,\n    e: Error,\n}\n\
     pub struct Button {\n    cb: Callback,\n    bits: Bits,\n}\n\
     pub fn run(cb: Callback, b: Bits) -> Res<Callback> {\n    Ok(cb)\n}\n";

#[test]
fn test_alias_and_union_are_sourced_nodes_in_their_file() {
    let ext = run(&[("lib.rs", ALIAS_SRC)]);
    for (label, line) in [("Callback", "L1"), ("Res", "L2"), ("Bits", "L4")] {
        let nodes: Vec<&Node> = ext.nodes.iter().filter(|n| n.label == label).collect();
        assert_eq!(nodes.len(), 1, "{label}");
        assert_eq!(nodes[0].source_file, "lib.rs", "{label}");
        assert_eq!(nodes[0].source_location, line, "{label}");
    }
    let sourceless: Vec<&str> = ext
        .nodes
        .iter()
        .filter(|n| n.source_file.is_empty())
        .map(|n| n.label.as_str())
        .collect();
    assert!(sourceless.is_empty(), "{sourceless:?}");
}

#[test]
fn test_alias_and_union_are_contained_by_the_file() {
    let ext = run(&[("lib.rs", ALIAS_SRC)]);
    let contained: BTreeSet<String> = pairs(&ext, "contains").into_iter().map(|p| p.1).collect();
    for want in ["Callback", "Res", "Bits"] {
        assert!(contained.contains(want), "{want}: {contained:?}");
    }
}

#[test]
fn test_references_bind_to_the_local_declarations() {
    let ext = run(&[("lib.rs", ALIAS_SRC)]);
    let refs = pairs(&ext, "references");
    for (s, t) in [
        ("Button", "Callback"),
        ("Button", "Bits"),
        ("run()", "Callback"),
        ("run()", "Bits"),
        ("run()", "Res"),
    ] {
        assert!(
            refs.contains(&(s.to_string(), t.to_string())),
            "{s} -> {t}: {refs:?}"
        );
    }
}

#[test]
fn test_an_impl_associated_type_is_not_a_file_level_node() {
    let ext = run(&[(
        "lib.rs",
        "use std::ops::Add;\npub struct Meters(pub f64);\n\
         impl Add for Meters {\n    type Output = Meters;\n    \
         fn add(self, o: Meters) -> Meters { Meters(self.0 + o.0) }\n}\n",
    )]);
    assert!(!label_set(&ext).contains("Output"));
}

#[test]
fn test_a_cross_file_reference_lands_on_the_alias() {
    // The reference from another file binds to the alias instead of a stub.
    let ext = run(&[
        ("src/lib.rs", "pub mod types;\npub mod user;\n"),
        ("src/types.rs", "pub type Callback = fn(i32) -> i32;\n"),
        (
            "src/user.rs",
            "use crate::types::Callback;\npub struct Button {\n    cb: Callback,\n}\n",
        ),
    ]);
    let aliases: Vec<&Node> = ext.nodes.iter().filter(|n| n.label == "Callback").collect();
    assert_eq!(aliases.len(), 1, "{aliases:?}");
    assert_eq!(aliases[0].source_file, "src/types.rs");
    let by_id: BTreeMap<&str, &Node> = ext.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let targets: BTreeSet<&str> = ext
        .edges
        .iter()
        .filter(|e| {
            e.relation.as_str() == "references"
                && by_id.get(e.source.as_str()).map(|n| n.label.as_str()) == Some("Button")
        })
        .map(|e| e.target.as_str())
        .collect();
    assert_eq!(targets, BTreeSet::from([aliases[0].id.as_str()]));
}

// ---- smoke ----

/// Every distinct `(rel, src)` of the inline `run(&[...])` sources above, copied verbatim (the
/// `STRUCT_VALUE`, `USE_VALUE` and `ALIAS_SRC` consts expanded), identical pairs once.
const SMOKE_SRCS: &[(&str, &str)] = &[
    (
        "codec.rs",
        "pub const WIDTH: usize = 8;\n\
         const _: () = assert!(WIDTH == 8);\n\
         const _: () = ();\n\
         static READY: bool = true;\n\
         pub fn encode() {}\n",
    ),
    (
        "a.rs",
        "pub fn parse(items: Vec<String>, name: Option<String>) -> Result<u32, String> {\n    \
         let mut seen: std::collections::HashMap<String, u32> = std::collections::HashMap::new();\n    \
         let _ = &mut seen;\n    \
         Ok(name.map(|_| 1u32).unwrap_or(0))\n\
         }\n",
    ),
    (
        "b.rs",
        "pub struct Widget {\n    pub name: String,\n    pub parts: Vec<u32>,\n}\n\
         pub fn widget() -> Widget {\n    \
         Widget { name: String::new(), parts: Vec::new() }\n\
         }\n",
    ),
    (
        "shadow.rs",
        "pub struct Result<T>(pub T);\npub struct Holder {\n    pub value: Result<u32>,\n}\n",
    ),
    (
        "lib.rs",
        "pub fn helper() -> u32 { 1 }\npub fn run() -> u32 { helper() }\n",
    ),
    (
        "dir.rs",
        "fn before() -> Ignore {\n    ignore()\n}\n\n\
         pub struct Ignore {\n    parent: u32,\n}\n\n\
         impl Ignore {\n    pub fn matched(&self) -> bool {\n        true\n    }\n}\n\n\
         pub fn ignore() -> Ignore {\n    build()\n}\n\n\
         fn build() -> Ignore {\n    Ignore { parent: 0 }\n}\n",
    ),
    ("other.rs", "pub struct Ignore;\n"),
    ("a/src/lib.rs", "pub enum Field {\n    Value(String),\n}\n"),
    (
        "b/src/lib.rs",
        "use serde_json::Value;\n\npub fn get(v: &Value) -> Option<&Value> {\n    v.get(\"x\")\n}\n",
    ),
    ("b/src/lib.rs", "use serde_json::Value;\n\npub fn f() {}\n"),
    (
        "b/src/lib.rs",
        "pub fn get(v: &Value) -> Option<&Value> {\n    v.get(\"x\")\n}\n",
    ),
    ("a/src/lib.rs", "pub struct HashMap;\n"),
    (
        "b/src/lib.rs",
        "use std::collections::HashMap;\n\npub fn f(m: &HashMap<u8, u8>) {}\n",
    ),
    ("a/src/lib.rs", "pub struct Value;\n"),
    (
        "b/src/lib.rs",
        "use a::Value;\n\npub fn get(v: &Value) -> Option<&Value> {\n    v.get(\"x\")\n}\n",
    ),
    (
        "b/src/lib.rs",
        "mod model;\nuse crate::model::Value;\n\npub fn get(v: &Value) -> Option<&Value> {\n    v.get(\"x\")\n}\n",
    ),
    ("b/src/model.rs", "pub struct Value;\n"),
    ("b/src/lib.rs", "pub struct Value;\n"),
    ("corelib/src/lib.rs", "pub struct FromRequestParts;\n"),
    ("api/src/lib.rs", "pub use corelib::FromRequestParts;\n"),
    (
        "plugin/src/lib.rs",
        "use api::FromRequestParts;\n\npub fn f(x: &FromRequestParts) {}\n",
    ),
    (
        "api/src/lib.rs",
        "pub mod sub;\npub use corelib::FromRequestParts;\n",
    ),
    (
        "api/src/sub.rs",
        "use super::FromRequestParts;\n\npub fn f(x: &FromRequestParts) {}\n",
    ),
    (
        "plugin/src/lib.rs",
        "use corelib::FromRequestParts;\n\npub fn f(x: &FromRequestParts) {}\n",
    ),
    (
        "lib.rs",
        "struct A;\n\
         struct B;\n\
         impl A { fn new() -> A { A } }\n\
         impl B { fn new() -> B { B } }\n\
         fn make_a() -> A { A::new() }\n\
         fn make_b() -> B { crate::B::new() }\n\
         impl A { fn again() -> A { Self::new() } }\n",
    ),
    (
        "lib.rs",
        "use std::sync::Arc;\n\
         struct Builder;\n\
         impl Builder { fn new() -> Builder { Builder } fn default() -> Builder { Builder } }\n\
         fn shared() -> Arc<u8> { Arc::new(1) }\n\
         fn options() -> Vec<u8> { Vec::default() }\n",
    ),
    (
        "lib.rs",
        "struct A;\n\
         struct B;\n\
         impl A {\n\
         \x20   fn run(&self) { self.go(); self.stop(); }\n\
         \x20   fn go(&self) {}\n\
         }\n\
         impl B {\n\
         \x20   fn go(&self) {}\n\
         \x20   fn stop(&self) {}\n\
         }\n",
    ),
    (
        "lib.rs",
        "struct Wrap(u8);\n\
         fn len() -> usize { 0 }\n\
         fn new() -> u8 { 0 }\n\
         fn show(v: Vec<u8>) { println!(\"{} {} {:?}\", v.len(), Vec::<u8>::new().len(), Wrap(1).0); }\n",
    ),
    (
        "lib.rs",
        "fn format() -> String { String::new() }\n\
         fn show() { println!(\"{}\", format!(\"x\")); }\n",
    ),
    (
        "lib.rs",
        "fn helper() {}\n\
         macro_rules! twice { ($e:expr) => { helper(); helper(); }; }\n\
         fn idle() {}\n",
    ),
    (
        "lib.rs",
        "fn users() {}\n\
         fn name() {}\n\
         table! { users (id) { id -> Int4, } }\n\
         fn gen() { quote! { #name(1) }; html! { <div>{ users() }</div> }; }\n",
    ),
    ("lib.rs", "fn run() {\n    log::info!(\"hi\");\n}\n"),
    (
        "src/a.rs",
        "pub fn run() { super::helper(); self::helper2(); }\n",
    ),
    ("src/b.rs", "pub fn helper() {}\npub fn helper2() {}\n"),
    ("src/a.rs", "pub fn run() { b::helper(); }\n"),
    ("src/a.rs", "pub fn run() { helper(); }\n"),
    ("src/b.rs", "pub fn helper() {}\n"),
    ("src/_internal.rs", "pub fn helper() {}\n"),
    (
        "src/main.rs",
        "mod _internal;\nfn run() { crate::_internal::helper(); }\n",
    ),
    (
        "src/a.rs",
        "fn helper() {}\nfn run() { crate::b::helper(); }\n",
    ),
    (
        "lib.rs",
        "struct Widget { n: u32 }\n\
         impl Widget {\n\
         \x20   fn get(&self) -> u32 { self.n }\n\
         \x20   fn show(&self) -> u32 { self.get() }\n\
         }\n",
    ),
    ("a/state.rs", "pub struct Bucket<T> { value: T }\n"),
    (
        "a/read.rs",
        "impl<T> Bucket<T> {\n    pub fn fetch_value(&self) {}\n}\n",
    ),
    ("b/state.rs", "pub struct Bucket<T> { value: T }\n"),
    (
        "b/run.rs",
        "impl<U> Bucket<U> {\n    pub fn run(&self) { self.fetch_value(); }\n}\n",
    ),
    (
        "method.rs",
        "impl<T> Bucket<T> { pub fn fetch_value(&self) {} }\n",
    ),
    (
        "caller.rs",
        "impl<U> Bucket<U> {\n    pub fn run(&self) { self.fetch_value(); }\n}\n",
    ),
    (
        "state.rs",
        "pub mod a { pub struct Bucket<T>(pub T); }\npub mod b { pub struct Bucket<T>(pub T); }\n",
    ),
    (
        "a_impl.rs",
        "impl<T> Bucket<T> {\n    pub fn fetch_value(&self) {}\n}\n",
    ),
    (
        "fallback.rs",
        "pub trait Fallback { fn fetch_value(&self) {} }\n",
    ),
    (
        "b_impl.rs",
        "impl<T> Fallback for Bucket<T> {}\nimpl<U> Bucket<U> {\n    pub fn run(&self) { self.fetch_value(); }\n}\n",
    ),
    ("state.rs", "pub struct Bucket<T> { value: T }\n"),
    (
        "method.rs",
        "impl<T> Bucket<T> {\n    pub fn fetch_value(&self) {}\n}\n",
    ),
    (
        "caller.rs",
        "impl<U> Bucket<U> {\n    pub fn run(&self) { Self::fetch_value(self); }\n}\n",
    ),
    (
        "a.rs",
        "struct Config { x: i32 }\nimpl Config {\n    fn load(&self) -> i32 { self.x }\n}\n",
    ),
    (
        "b.rs",
        "struct Config { y: i32 }\nimpl Config {\n    fn load(&self) -> i32 { self.y }\n}\n",
    ),
    (
        "c.rs",
        "struct Config { z: i32 }\nimpl Config {\n    fn start(&self) -> i32 { self.load() }\n}\n",
    ),
    (
        "lib.rs",
        "struct Widget { n: u32 }\nimpl Widget {\n    fn show(&self) -> u32 { self.missing() }\n}\n",
    ),
    (
        "a.rs",
        "struct Config { x: i32 }\nimpl Config {\n    fn foo(&self) -> i32 { self.x }\n}\n",
    ),
    (
        "b.rs",
        "struct Config { y: i32 }\nimpl Config {\n    fn bar(&self) -> i32 { self.y }\n    fn start(&self) -> i32 { self.foo() }\n}\n",
    ),
    (
        "lib.rs",
        "pub type Callback = fn(i32) -> i32;\n\
         pub type Res<T> = Result<T, Error>;\n\
         pub struct Error;\n\
         pub union Bits {\n    i: u32,\n    e: Error,\n}\n\
         pub struct Button {\n    cb: Callback,\n    bits: Bits,\n}\n\
         pub fn run(cb: Callback, b: Bits) -> Res<Callback> {\n    Ok(cb)\n}\n",
    ),
    (
        "lib.rs",
        "use std::ops::Add;\npub struct Meters(pub f64);\n\
         impl Add for Meters {\n    type Output = Meters;\n    \
         fn add(self, o: Meters) -> Meters { Meters(self.0 + o.0) }\n}\n",
    ),
    ("src/lib.rs", "pub mod types;\npub mod user;\n"),
    ("src/types.rs", "pub type Callback = fn(i32) -> i32;\n"),
    (
        "src/user.rs",
        "use crate::types::Callback;\npub struct Button {\n    cb: Callback,\n}\n",
    ),
    ("ids.rs", "pub struct ClientId(pub u32);\n"),
    (
        "use_ids.rs",
        "use crate::ids::ClientId;\n\
         pub fn wrap(raw: u32) -> u32 {\n    let _id = ClientId(raw);\n    raw\n}\n",
    ),
    (
        "ids.rs",
        "pub struct ClientId(pub u32);\n\
         pub fn wrap(raw: u32) -> u32 {\n    let _id = ClientId(raw);\n    raw\n}\n",
    ),
    (
        "dir.rs",
        "pub struct Ignore {\n    parent: u32,\n}\n\n\
         impl Ignore {\n    pub fn matched(&self) -> bool {\n        true\n    }\n}\n\n\
         pub fn ignore() -> Ignore {\n    build()\n}\n\n\
         fn build() -> Ignore {\n    Ignore { parent: 0 }\n}\n",
    ),
    (
        "dir.rs",
        "pub struct Ignore {\n    parent: u32,\n}\n\n\
         impl Ignore {\n    pub fn matched(&self) -> bool {\n        true\n    }\n}\n\n\
         fn build() -> Ignore {\n    Ignore { parent: 0 }\n}\n",
    ),
    (
        "dir.rs",
        "pub fn ignore() -> Ignore {\n    build()\n}\n\n\
         fn build() -> Ignore {\n    Ignore { parent: 0 }\n}\n\n\
         impl Ignore {\n    pub fn matched(&self) -> bool {\n        true\n    }\n}\n\n\
         pub struct Ignore {\n    parent: u32,\n}\n",
    ),
    (
        "literal.rs",
        "fn e(s: &str) -> u32 {\n    1\n}\n\nfn E(s: &str) -> u32 {\n    2\n}\n",
    ),
    (
        "walk.rs",
        "#[cfg(unix)]\nfn device_num(p: &str) -> u64 {\n    1\n}\n\n\
         #[cfg(windows)]\nfn device_num(p: &str) -> u64 {\n    2\n}\n",
    ),
    (
        "walk.rs",
        "#[cfg(unix)]\nfn device_num(p: &str) -> u64 {\n    1\n}\n\n\
         #[cfg(windows)]\nfn device_num(p: &str) -> u64 {\n    2\n}\n\nstruct Device_Num;\n",
    ),
    (
        "dir.rs",
        "pub struct Ignore {\n    parent: u32,\n}\n\n\
         impl Ignore {\n    pub fn matched(&self) -> bool {\n        true\n    }\n}\n\n\
         pub fn ignore() -> Ignore {\n    build()\n}\n\n\
         fn build() -> Ignore {\n    Ignore { parent: 0 }\n}\n\
         \nfn e(s: &str) -> u32 {\n    1\n}\n\
         \nfn E(s: &str) -> u32 {\n    2\n}\n\
         \nfn caller() -> u32 {\n    let _ = ignore();\n    e(\"a\") + E(\"b\")\n}\n",
    ),
    (
        "a/src/lib.rs",
        "pub enum Field {\n    Value(String),\n}\npub struct Map;\n",
    ),
    (
        "b/src/lib.rs",
        "use serde_json::{Map, Value};\n\npub fn f(m: &Map<String, Value>) {}\n",
    ),
    ("c/src/lib.rs", "pub struct Value;\n"),
    ("osiris-types/src/lib.rs", "pub struct Other;\n"),
    ("server/src/lib.rs", "pub struct Config;\n"),
    (
        "plugin/src/lib.rs",
        "use osiris_types::Config;\n\npub fn f(c: &Config) {}\n",
    ),
    ("osiris-types/src/lib.rs", "pub struct Config;\n"),
    ("other/src/lib.rs", "pub struct FromRequestParts;\n"),
    (
        "api/src/lib.rs",
        "pub(crate) use corelib::FromRequestParts;\n",
    ),
    (
        "lib.rs",
        "struct Child;\n\
         impl Drop for Child { fn drop(&mut self) {} }\n\
         fn total() -> usize { 0 }\n\
         fn close(c: Child) { drop(c); }\n\
         fn count(v: &Stats) -> usize { v.total() }\n",
    ),
    (
        "lib.rs",
        "fn compute(x: u8) -> u8 { x }\n\
         fn run() { println!(\"{}\", compute(1)); let _y = compute(2); }\n",
    ),
    ("src/c.rs", "pub fn helper() {}\n"),
    ("src/a.rs", "pub fn run() { util::helper(); }\n"),
    ("src/util/mod.rs", "pub fn helper() {}\n"),
    ("src/b/mod.rs", "pub fn helper() {}\n"),
    ("src/a.rs", "pub fn run() { Helper::helper(); }\n"),
    (
        "src/helper.rs",
        "pub struct Helper;\nimpl Helper { pub fn helper() {} }\npub fn helper() {}\n",
    ),
    ("src/a.rs", "pub fn run() { crate::util::helper(); }\n"),
    ("src/util.rs", "pub fn helper() {}\n"),
    (
        "src/a.rs",
        "pub fn run() { let _ = std::fs::read(\"x\"); }\n",
    ),
    (
        "src/fs.rs",
        "pub fn read(p: &str) -> Vec<u8> { Vec::new() }\n",
    ),
    (
        "src/a.rs",
        "use std::fs;\npub fn run() { let _ = fs::read(\"x\"); }\n",
    ),
    (
        "src/a.rs",
        "use crate::util;\npub fn run() { util::helper(); }\n",
    ),
    (
        "crate_a/src/main.rs",
        "mod util;\nfn run() { crate::util::f(); }\n",
    ),
    ("crate_a/src/util.rs", "pub fn g() {}\n"),
    ("crate_b/src/util.rs", "pub fn f() {}\n"),
    (
        "src/store.rs",
        "pub struct Db;\nimpl Db { pub fn open(&self) {} }\n",
    ),
    ("src/main.rs", "mod store;\nfn run() { store::open(); }\n"),
];

/// smoke; the real checks are the ihc.18-ignored tests
///
/// Runs the extractor, without `resolve`, on the `rsproj` files and every inline source above.
/// Go's `TestExtractRust` asserts no node count, so none is asserted here.
#[test]
fn smoke_extract_rust_sources() {
    kinds::register_kinds();
    let root = testdata().join("extract").join("rsproj");
    // extract_rust directly: file/file_from_bytes first run the MCP-config check, a stub until
    // graphify-rs-ihc.17. `None` is Go's parse-budget recover.
    for f in ["util/math.rs", "web/server.rs"] {
        let src = std::fs::read(root.join(f)).unwrap_or_else(|e| panic!("read {f}: {e}"));
        assert!(
            crate::extract::rust::extract_rust(f, &src).is_some(),
            "rsproj/{f}: parse over budget"
        );
    }
    for (i, (rel, src)) in SMOKE_SRCS.iter().enumerate() {
        assert!(
            crate::extract::rust::extract_rust(rel, src.as_bytes()).is_some(),
            "inline source #{i} ({rel}): parse over budget"
        );
    }
}

// ---- graphify-rs-0td.48: const and static items ----
// Upstream 0.9.127 `extractors/rust.py:880-910` (`static_item` / `const_item`). Upstream labels an
// impl member `.NAME`; here an impl member is `Type.NAME`, as the methods are.

const CONSTS_SRC: &str = "const MAX_TILES_CONST: usize = 4;\n\
    static GLOBAL_CACHE_VAR: Option<u8> = None;\n\
    pub static GREETING_STATIC: &str = \"hi\";\n\
    const _: () = ();\n\
    pub struct Cache;\n\
    static SHARED: Cache = Cache;\n\
    pub trait Store {\n    const KIND: &'static str;\n    fn id(&self) -> u32;\n}\n\
    pub struct Mem;\n\
    impl Mem {\n    pub const LIMIT: usize = 10;\n}\n\
    impl Store for Mem {\n    const KIND: &'static str = \"mem\";\n    fn id(&self) -> u32 { 1 }\n}\n\
    mod inner {\n    pub const DEEP: u8 = 1;\n}\n";

#[test]
fn test_rust_const_and_static_items_are_nodes() {
    let ext = run(&[("lib.rs", CONSTS_SRC)]);
    for (owner, name) in [
        ("lib.rs", "MAX_TILES_CONST"),
        ("lib.rs", "GLOBAL_CACHE_VAR"),
        ("lib.rs", "GREETING_STATIC"),
        ("lib.rs", "SHARED"),
        ("lib.rs", "DEEP"),
        ("Mem", "Mem.LIMIT"),
        ("Mem", "Mem.KIND"),
        ("Store", "Store.KIND"),
    ] {
        assert!(
            has_edge(&ext, owner, "contains", name),
            "missing {owner} contains {name}"
        );
    }
    assert!(!label_set(&ext).contains("_"), "const _ is anonymous");
    // pins upstream: the type of a const or static is referenced.
    assert!(has_edge(&ext, "SHARED", "references", "Cache"));
}

#[test]
fn test_rust_const_is_not_a_call_target() {
    let ext = run(&[(
        "lib.rs",
        "const LIMIT: usize = 1;\npub fn go() -> usize { limit() + LIMIT }\nfn limit() -> usize { 2 }\n",
    )]);
    assert!(has_edge(&ext, "go()", "calls", "limit()"));
    assert!(!has_edge(&ext, "go()", "calls", "LIMIT"));
}

#[test]
fn test_rust_const_and_fn_that_fold_to_one_id_stay_two_nodes() {
    let ext = run(&[(
        "lib.rs",
        "pub const SIZE: usize = 1;\npub fn size() -> usize { SIZE }\n\
         pub struct Mem;\nimpl Mem {\n    pub const MAX: usize = 1;\n    pub fn max(&self) -> usize { Self::MAX }\n}\n",
    )]);
    let labels = label_set(&ext);
    for want in ["SIZE", "size()", "Mem.MAX", "Mem.max()"] {
        assert!(labels.contains(want), "missing {want}");
    }
    let ids: BTreeSet<&str> = ext.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids.len(), ext.nodes.len(), "duplicate node ids");
    assert!(has_edge(&ext, "lib.rs", "contains", "SIZE"));
    assert!(has_edge(&ext, "lib.rs", "contains", "size()"));
    assert!(has_edge(&ext, "Mem", "contains", "Mem.MAX"));
    assert!(has_edge(&ext, "Mem", "method", "Mem.max()"));
}

// Round 2 of the review of #185: a Rust const must not join the type counts of the Java chained
// call index and the C# unique-name fallback (a `DB` const hid `DB.close()` and `DB.Close()`).

#[test]
fn test_rust_const_does_not_hide_a_java_type_from_a_chained_call() {
    let ext = run(&[
        (
            "p/DB.java",
            "package p; public class DB { public void close() {} }\n",
        ),
        (
            "p/U.java",
            "package p; public class U { public DB open() { return new DB(); } public void m() { open().close(); } }\n",
        ),
        ("config.rs", "pub const DB: &str = \"postgres://\";\n"),
    ]);
    assert!(has_edge(&ext, "U.m()", "calls", "DB.close()"));
}

#[test]
fn test_rust_const_does_not_hide_a_csharp_type_from_the_name_fallback() {
    let ext = run(&[
        (
            "A.cs",
            "namespace A { public class DB { public void Close() {} } }\n",
        ),
        (
            "V.cs",
            "namespace C { public class V { void M(A.DB s) { s.Close(); } } }\n",
        ),
        ("config.rs", "pub const DB: &str = \"postgres://\";\n"),
    ]);
    assert!(has_edge(&ext, "V.M()", "calls", "DB.Close()"));
}

// Review of #185: a const named after the external type it holds must not take the type stub's id,
// a const is never dropped for a taken id, and an extern static is a const.

#[test]
fn test_rust_const_named_after_an_external_type_keeps_the_type_stub() {
    let src = "use regex::Regex;\nuse std::sync::Mutex;\n\
        pub static REGEX: Lazy<Regex> = Lazy::new(|| Regex::new(\"x\").unwrap());\n\
        pub static MUTEX: Mutex<u8> = Mutex::new(0);\n\
        pub struct Holder { pub r: Regex }\n\
        pub fn get() -> &'static Regex { &REGEX }\n";
    let ext = run(&[("re.rs", src)]);
    // The stub keeps its label and both references.
    assert!(has_edge(&ext, "Holder", "references", "Regex"));
    assert!(has_edge(&ext, "get()", "references", "Regex"));
    assert!(label_set(&ext).contains("Regex"));
    // The const is its own node, and it references the types it holds.
    assert!(has_edge(&ext, "re.rs", "contains", "REGEX"));
    assert!(has_edge(&ext, "re.rs", "contains", "MUTEX"));
    assert!(has_edge(&ext, "MUTEX", "references", "Mutex"));
    let ids: BTreeSet<&str> = ext.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids.len(), ext.nodes.len(), "duplicate node ids");
}

#[test]
fn test_rust_const_is_never_dropped_for_a_taken_id() {
    let ext = run(&[(
        "lib.rs",
        "pub fn size() {}\npub const SIZE: u8 = 1;\npub fn size_const() {}\n\
         pub const FOO: u8 = 1;\npub mod a {\n    pub const FOO: u8 = 2;\n    pub mod b {\n        pub const FOO: u8 = 3;\n    }\n}\n",
    )]);
    assert_eq!(ext.nodes.iter().filter(|n| n.label == "SIZE").count(), 1);
    assert_eq!(ext.nodes.iter().filter(|n| n.label == "FOO").count(), 3);
    let ids: BTreeSet<&str> = ext.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids.len(), ext.nodes.len(), "duplicate node ids");
}

#[test]
fn test_rust_extern_static_is_a_node() {
    let ext = run(&[(
        "lib.rs",
        "extern \"C\" {\n    static ERRNO: i32;\n    fn abs(x: i32) -> i32;\n}\n",
    )]);
    assert!(has_edge(&ext, "lib.rs", "contains", "ERRNO"));
}

// ---- graphify-rs-a9n.7: enum variants ----
// Upstream 0.9.127 `extractors/rust.py:833-856`: a node per `enum_variant` (label = variant name)
// and a `case_of` edge from the enum.

#[test]
fn test_rust_enum_variants_are_case_of_nodes() {
    let ext = run(&[(
        "shape.rs",
        "pub enum Shape {\n    Circle(f64),\n    Square { side: f64 },\n    Empty,\n}\n\
         pub struct Mem;\nimpl Mem {\n    pub fn empty() -> Self { Mem }\n}\n\
         pub enum Kind {\n    Empty,\n}\n\
         pub fn make() -> Shape { Shape::Circle(1.0) }\n",
    )]);
    for v in ["Circle", "Square", "Empty"] {
        assert!(
            has_edge(&ext, "Shape", "case_of", v),
            "missing Shape case_of {v}"
        );
    }
    // The same variant name under two enums is two nodes.
    let empties = ext.nodes.iter().filter(|n| n.label == "Empty").count();
    assert_eq!(empties, 2);
    let ids: BTreeSet<&str> = ext.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids.len(), ext.nodes.len(), "duplicate node ids");
    // A variant is no call target: `Shape::Circle(1.0)` stays a constructor, not a call.
    assert!(!has_edge(&ext, "Mem.empty()", "calls", "Empty"));
    assert!(!has_edge(&ext, "make()", "calls", "Circle"));
}

#[test]
fn test_rust_enum_variant_and_method_that_fold_to_one_id_stay_two_nodes() {
    let ext = run(&[(
        "state.rs",
        "pub enum State {\n    Idle,\n}\nimpl State {\n    pub fn idle() -> State { State::Idle }\n}\n",
    )]);
    assert!(has_edge(&ext, "State", "case_of", "Idle"));
    assert!(has_edge(&ext, "State", "method", "State.idle()"));
}

fn node_id<'a>(ext: &'a Extraction, label: &str) -> &'a str {
    ext.nodes
        .iter()
        .find(|n| n.label == label)
        .map(|n| n.id.as_str())
        .unwrap_or_else(|| panic!("no node {label}"))
}

fn assert_unique_ids(ext: &Extraction) {
    let ids: BTreeSet<&str> = ext.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids.len(), ext.nodes.len(), "duplicate node ids");
}

#[test]
fn test_rust_variant_never_renames_a_const_declared_after_its_enum() {
    // Review of #190: the const keeps its plain id in either declaration order.
    let a = run(&[(
        "mix.rs",
        "pub enum Color { Red, Green }\npub const COLOR_GREEN: u8 = 3;\n",
    )]);
    let b = run(&[(
        "mix.rs",
        "pub const COLOR_GREEN: u8 = 3;\npub enum Color { Red, Green }\n",
    )]);
    for ext in [&a, &b] {
        assert!(node_id(ext, "COLOR_GREEN").ends_with("color_green"));
        assert!(node_id(ext, "Green").ends_with("color_green_case"));
        assert_unique_ids(ext);
    }
    assert_eq!(node_id(&a, "COLOR_GREEN"), node_id(&b, "COLOR_GREEN"));
}

#[test]
fn test_rust_variants_with_two_taken_ids_are_never_dropped() {
    // `Mode.Fast` and `Mode.FAST` fold to one id; the method `fast()` takes it first.
    let ext = run(&[(
        "mode.rs",
        "pub enum Mode { Fast, FAST }\nimpl Mode {\n    pub fn fast() {}\n}\n",
    )]);
    assert!(has_edge(&ext, "Mode", "case_of", "Fast"));
    assert!(has_edge(&ext, "Mode", "case_of", "FAST"));
    assert!(has_edge(&ext, "Mode", "method", "Mode.fast()"));
    assert_unique_ids(&ext);
}

#[test]
fn test_rust_variant_does_not_take_a_type_stub_id() {
    // `Error::Io` folds to the id of the stub of the type `Error_Io`.
    let ext = run(&[(
        "err.rs",
        "pub enum Error { Io }\npub struct W { pub e: Error_Io }\n",
    )]);
    assert!(has_edge(&ext, "W", "references", "Error_Io"));
    assert!(has_edge(&ext, "Error", "case_of", "Io"));
    assert_unique_ids(&ext);
}

#[test]
fn test_rust_variants_of_same_named_enums_in_sibling_mods_are_never_dropped() {
    let ext = run(&[(
        "lib.rs",
        "pub mod a { pub enum Kind { X } }\npub mod b { pub enum Kind { X } }\n\
         pub mod c { pub enum Kind { X } }\n",
    )]);
    assert_eq!(ext.nodes.iter().filter(|n| n.label == "X").count(), 3);
    assert_unique_ids(&ext);
}

// ---- graphify-rs-a9n.9: struct field nodes ----
// Beyond upstream 0.9.127, which only references the field types from the struct. Shape follows
// the C++ field nodes (`defines`, label = the field name, id `make_id(stem, type, field)`).

#[test]
fn test_rust_struct_fields_are_defines_nodes() {
    let ext = run(&[(
        "mem.rs",
        "pub struct Mem {\n    rows: Vec<u8>,\n    pub name: String,\n    pub(crate) inner: Inner,\n}\n\
         pub struct Inner;\n\
         pub struct Pair(u8, u8);\n\
         pub union Bits {\n    pub raw: u32,\n}\n\
         impl Mem {\n    pub fn name(&self) -> &str { &self.name }\n}\n",
    )]);
    for f in ["rows", "name", "inner"] {
        assert!(
            has_edge(&ext, "Mem", "defines", f),
            "missing Mem defines {f}"
        );
    }
    assert!(has_edge(&ext, "Bits", "defines", "raw"));
    // A tuple field has no name: no node.
    assert!(!ext.edges.iter().any(|e| e.relation.as_str() == "defines"
        && id2label(&ext).get(e.source.as_str()) == Some(&"Pair")));
    // The getter and the field fold to one id and stay two nodes.
    assert!(has_edge(&ext, "Mem", "method", "Mem.name()"));
    let ids: BTreeSet<&str> = ext.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids.len(), ext.nodes.len(), "duplicate node ids");
}

#[test]
fn test_rust_field_is_never_dropped_for_a_taken_id() {
    let ext = run(&[(
        "lib.rs",
        "pub struct S { pub x: u8 }\nimpl S {\n    pub fn x(&self) {}\n    pub fn x_field(&self) {}\n}\n",
    )]);
    assert!(has_edge(&ext, "S", "defines", "x"));
    let ids: BTreeSet<&str> = ext.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids.len(), ext.nodes.len(), "duplicate node ids");
}

#[test]
fn test_rust_field_never_renames_a_const_or_variant_declared_after_its_type() {
    // Review of #202: a field steps aside whatever the declaration order.
    let cases = [
        // (source, node label that keeps the plain id, id suffix)
        (
            "pub struct Config { pub port: u16 }\npub const CONFIG_PORT: u16 = 8080;\n",
            "CONFIG_PORT",
            "config_port",
        ),
        (
            "pub const CONFIG_PORT: u16 = 8080;\npub struct Config { pub port: u16 }\n",
            "CONFIG_PORT",
            "config_port",
        ),
        (
            "pub struct Pool { max: u8 }\nimpl Pool { pub const MAX: u8 = 8; }\n",
            "Pool.MAX",
            "pool_max",
        ),
        (
            "pub struct Mode { pub fast: bool }\npub enum Mode2 { Fast }\n",
            "Fast",
            "mode2_fast",
        ),
    ];
    for (src, label, suffix) in cases {
        let ext = run(&[("e.rs", src)]);
        let id = node_id(&ext, label);
        assert!(id.ends_with(suffix), "{label} got {id} in {src}");
        assert_unique_ids(&ext);
    }
    // A field of a type that folds with a variant of the same type.
    let ext = run(&[(
        "g.rs",
        "pub struct Mode { pub fast: bool }\npub mod m { pub enum Mode { Fast } }\n",
    )]);
    assert!(node_id(&ext, "Fast").ends_with("mode_fast"));
    assert_unique_ids(&ext);
}

#[test]
fn test_rust_raw_identifier_field_label_drops_the_prefix() {
    let ext = run(&[("w.rs", "pub struct Wrapper { pub r#type: u8 }\n")]);
    assert!(has_edge(&ext, "Wrapper", "defines", "type"));
    assert_unique_ids(&ext);
}

#[test]
fn test_rust_fields_of_a_struct_whose_id_a_function_holds_hang_on_no_function() {
    // `config()` and `Config` fold to one id; the function node holds it.
    let ext = run(&[(
        "a.rs",
        "pub fn config() -> u8 { 1 }\npub struct Config {\n    pub port: u16,\n}\n\
         impl Config {\n    pub fn new() -> Self { Config { port: 1 } }\n}\n",
    )]);
    let labels = id2label(&ext);
    assert!(
        !ext.edges.iter().any(|e| e.relation.as_str() == "defines"
            && labels
                .get(e.source.as_str())
                .is_some_and(|l| l.ends_with(')'))),
        "a function defines a field"
    );
    assert_unique_ids(&ext);
}

// ---- graphify-rs-a9n.8: trait method nodes ----
// Upstream 0.9.127 `extractors/rust.py:687-704` (`function_signature_item`) and the
// `trait_item` descent: a node per trait method, a signature or a default body.

const TRAIT_SRC: &str = "pub struct Row;\n\
    pub trait Store {\n    fn fetch_rows(&self) -> Vec<Row>;\n    fn count(&self) -> usize {\n        self.fetch_rows().len() + helper()\n    }\n}\n\
    fn helper() -> usize { 1 }\n";

#[test]
fn test_rust_trait_methods_are_nodes() {
    let ext = run(&[("store.rs", TRAIT_SRC)]);
    assert!(has_edge(&ext, "Store", "method", "Store.fetch_rows()"));
    assert!(has_edge(&ext, "Store", "method", "Store.count()"));
    // The signature references the types it names.
    assert!(has_edge(&ext, "Store.fetch_rows()", "references", "Row"));
    // A default method body is walked for calls.
    assert!(has_edge(&ext, "Store.count()", "calls", "helper()"));
}

#[test]
fn test_rust_trait_method_calls_bind_by_the_qualifying_type() {
    let ext = run(&[(
        "lib.rs",
        "pub trait Store {\n    fn fetch_rows(&self) -> u8;\n    fn count(&self) -> u8 { self.fetch_rows() }\n}\n\
         pub struct Mem;\nimpl Store for Mem {\n    fn fetch_rows(&self) -> u8 { 1 }\n}\n\
         pub fn by_type(m: &Mem) -> u8 { Mem::fetch_rows(m) }\n\
         pub fn by_trait(s: &dyn Store) -> u8 { Store::fetch_rows(s) }\n",
    )]);
    assert!(has_edge(&ext, "by_type()", "calls", "Mem.fetch_rows()"));
    assert!(has_edge(&ext, "by_trait()", "calls", "Store.fetch_rows()"));
    // `self.fetch_rows()` in a default method reaches the trait's own declaration.
    assert!(has_edge(
        &ext,
        "Store.count()",
        "calls",
        "Store.fetch_rows()"
    ));
}

#[test]
fn test_rust_bare_call_prefers_the_free_function_over_a_same_named_method() {
    // A method is called through a receiver or a path, never as `name()`: a trait method of the
    // same name must not make the call to the free function ambiguous (tokio `yield_now`).
    let ext = run(&[
        ("src/task/yield_now.rs", "pub async fn yield_now() {}\n"),
        (
            "src/task/mod.rs",
            "pub trait Schedule {\n    fn yield_now(&self) {}\n}\n",
        ),
        ("src/t.rs", "pub fn smoke() { yield_now() }\n"),
    ]);
    assert!(has_edge(&ext, "smoke()", "calls", "yield_now()"));
    assert!(!has_edge(&ext, "smoke()", "calls", "Schedule.yield_now()"));
}

// ---- graphify-rs-a9n.10: calls through typed struct fields ----
// Beyond upstream 0.9.127 (its Rust extractor only types `self.m()` through `rust_self_type`).
// `self.field.m()` in an impl binds to `m` of the type the struct declares for `field`.

const FIELD_CALLS_SRC: &str = "pub trait Store {\n    fn fetch_rows(&self) -> u8;\n}\n\
    pub struct Mem;\nimpl Mem {\n    pub fn fetch_rows(&self) -> u8 { 1 }\n    pub fn flush(&self) {}\n}\n\
    pub struct Disk;\nimpl Disk {\n    pub fn flush(&self) {}\n}\n\
    pub struct Svc<S: Store> {\n    dynamic: Box<dyn Store>,\n    direct: Mem,\n    shared: std::sync::Arc<Mem>,\n    borrowed: &'static Mem,\n    generic: S,\n    items: Vec<Mem>,\n    maybe: Option<Disk>,\n    disk: Disk,\n}\n\
    impl<S: Store> Svc<S> {\n\
    pub fn by_dyn(&self) -> u8 { self.dynamic.fetch_rows() }\n\
    pub fn by_direct(&self) -> u8 { self.direct.fetch_rows() }\n\
    pub fn by_arc(&self) { self.shared.flush() }\n\
    pub fn by_ref(&self) { self.borrowed.flush() }\n\
    pub fn by_generic(&self) -> u8 { self.generic.fetch_rows() }\n\
    pub fn by_vec(&self) { self.items.flush() }\n\
    pub fn by_option(&self) { self.maybe.flush() }\n\
    pub fn by_disk(&self) { self.disk.flush() }\n\
    }\n";

#[test]
fn test_rust_typed_field_calls_bind_to_the_field_type() {
    let ext = run(&[("lib.rs", FIELD_CALLS_SRC)]);
    let has = |s: &str, t: &str| has_edge(&ext, s, "calls", t);
    // Box<dyn Trait> binds to the trait method.
    assert!(has("Svc.by_dyn()", "Store.fetch_rows()"));
    assert!(!has("Svc.by_dyn()", "Mem.fetch_rows()"));
    // A plain type, an Arc and a reference bind to that type's method, not a namesake's.
    assert!(has("Svc.by_direct()", "Mem.fetch_rows()"));
    assert!(has("Svc.by_arc()", "Mem.flush()"));
    assert!(!has("Svc.by_arc()", "Disk.flush()"));
    assert!(has("Svc.by_ref()", "Mem.flush()"));
    assert!(has("Svc.by_disk()", "Disk.flush()"));
    assert!(!has("Svc.by_disk()", "Mem.flush()"));
}

#[test]
fn test_rust_typed_field_calls_skip_generics_and_containers() {
    let ext = run(&[("lib.rs", FIELD_CALLS_SRC)]);
    // D-415: a type parameter is its bound. A Vec or an Option owns the method itself.
    assert!(has_edge(
        &ext,
        "Svc.by_generic()",
        "calls",
        "Store.fetch_rows()"
    ));
    assert!(!has_edge(
        &ext,
        "Svc.by_generic()",
        "calls",
        "Mem.fetch_rows()"
    ));
    for caller in ["Svc.by_vec()", "Svc.by_option()"] {
        let out: Vec<_> = ext
            .edges
            .iter()
            .filter(|e| e.relation.as_str() == "calls")
            .filter(|e| id2label(&ext).get(e.source.as_str()) == Some(&caller))
            .collect();
        assert!(out.is_empty(), "{caller} must bind nothing: {out:?}");
    }
}

#[test]
fn test_rust_typed_field_call_keeps_the_receiver_heuristic_for_an_undeclared_type() {
    // tokio shape: `Registration` is declared inside a macro, so no type node or `Def` of that
    // name exists. The call keeps binding by the receiver text, as before.
    let ext = run(&[
        (
            "io/registration.rs",
            "cfg_io! {\n    pub(crate) struct Registration;\n}\n\
             impl Registration {\n    pub(crate) fn deregister(&self) {}\n}\n",
        ),
        (
            "io/async_fd.rs",
            "pub struct AsyncFd {\n    registration: Registration,\n}\n\
             impl AsyncFd {\n    pub fn close(&self) { self.registration.deregister() }\n}\n",
        ),
    ]);
    assert!(has_edge(
        &ext,
        "AsyncFd.close()",
        "calls",
        "Registration.deregister()"
    ));
}

// Review of #195.

#[test]
fn test_rust_bare_call_does_not_bind_to_a_free_function_of_another_crate() {
    // A closure `next` is no function; the only free `next` is in `bench`, another crate.
    let ext = run(&[
        (
            "app/src/rng.rs",
            "pub fn shuffle() -> u64 {\n    let mut next = || 1u64;\n    next() + next()\n}\n",
        ),
        ("bench/src/main.rs", "fn next(x: &mut u64) -> u64 { *x }\n"),
        (
            "lib2/src/iter.rs",
            "pub struct Iter;\nimpl Iter {\n    pub fn next(&mut self) -> u8 { 0 }\n}\n",
        ),
    ]);
    assert!(!has_edge(&ext, "shuffle()", "calls", "next()"));
    assert!(!has_edge(&ext, "shuffle()", "calls", "Iter.next()"));
}

#[test]
fn test_rust_module_path_call_prefers_the_free_function_over_a_same_named_method() {
    // tokio shape: `crate::task::yield_now()` and a trait method `yield_now` under `task/`.
    let ext = run(&[
        ("src/task/yield_now.rs", "pub async fn yield_now() {}\n"),
        (
            "src/task/mod.rs",
            "pub trait Schedule {\n    fn yield_now(&self) {}\n}\n",
        ),
        (
            "src/t.rs",
            "pub fn scoped() { crate::task::yield_now() }\npub fn short() { task::yield_now() }\n",
        ),
    ]);
    for caller in ["scoped()", "short()"] {
        assert!(has_edge(&ext, caller, "calls", "yield_now()"), "{caller}");
        assert!(!has_edge(&ext, caller, "calls", "Schedule.yield_now()"));
    }
}

#[test]
fn test_rust_free_function_that_shares_an_id_with_a_type_is_not_preferred() {
    // `fn marshal` and `trait Marshal` fold to one id, and the trait node holds it.
    let ext = run(&[
        (
            "enc.rs",
            "pub trait Marshal {\n    fn size(&self) -> u8;\n}\npub fn marshal() {}\n",
        ),
        ("call.rs", "pub fn go() { marshal(); }\n"),
        (
            "other.rs",
            "pub struct W;\nimpl W {\n    pub fn marshal(&self) {}\n}\n",
        ),
    ]);
    assert!(!has_edge(&ext, "go()", "calls", "Marshal"));
}

#[test]
fn test_rust_trait_method_never_takes_the_id_of_an_impl_method() {
    let ext = run(&[(
        "collide.rs",
        "pub trait Shape {\n    fn area(&self) -> f64;\n}\n\
         pub mod a {\n    pub struct Shape;\n    impl Shape {\n        pub fn area(&self) -> f64 { 0.0 }\n    }\n}\n",
    )]);
    assert_eq!(
        ext.nodes
            .iter()
            .filter(|n| n.label == "Shape.area()")
            .count(),
        2
    );
    let ids: BTreeSet<&str> = ext.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids.len(), ext.nodes.len(), "duplicate node ids");
    // The impl method keeps the id it has on main.
    let n = ext
        .nodes
        .iter()
        .find(|n| n.id.ends_with("shape_area"))
        .unwrap();
    assert!(n.source_location.contains("L7"), "{}", n.source_location);
}

// Second review of #195.

#[test]
fn test_rust_free_function_list_of_one_crate_does_not_leak_to_a_later_crate() {
    // `bench` binds `next()` to its free function first; `zapp` (a later file of the same run)
    // must not reuse that list.
    let big = format!("pub fn big() {{ {} }}\n", "foo(); ".repeat(200));
    let ext = run(&[
        (
            "bench/src/main.rs",
            "fn next(x: &mut u64) -> u64 { *x }\npub fn bench() { let mut s = 0; next(&mut s); }\n",
        ),
        (
            "lib2/src/iter.rs",
            "pub struct Iter;\nimpl Iter {\n    pub fn next(&mut self) -> u8 { 0 }\n}\n",
        ),
        ("zapp/src/rng.rs", "pub fn shuffle() -> u64 { next() }\n"),
        // Enough calls to keep the files above in one binding run.
        ("zz/src/big.rs", big.as_str()),
    ]);
    assert!(has_edge(&ext, "bench()", "calls", "next()"));
    assert!(!has_edge(&ext, "shuffle()", "calls", "next()"));
}

#[test]
fn test_rust_free_function_of_an_example_is_no_candidate_for_a_test_or_another_crate() {
    let ext = run(&[
        (
            "crates/a/examples/bench.rs",
            "fn parse(x: u8) -> u8 { x }\npub fn main() { parse(1); }\n",
        ),
        (
            "crates/a/src/lib.rs",
            "pub struct P;\nimpl P {\n    pub fn parse(&self) {}\n}\n",
        ),
        ("crates/a/tests/t.rs", "fn t() { parse(1); }\n"),
        ("crates/b/tests/u.rs", "fn u() { parse(1); }\n"),
    ]);
    // The example calls its own function; no other file reaches it.
    assert!(has_edge(&ext, "main()", "calls", "parse()"));
    assert!(!has_edge(&ext, "t()", "calls", "parse()"));
    assert!(!has_edge(&ext, "u()", "calls", "parse()"));
}

#[test]
fn test_rust_call_of_a_local_variable_does_not_bind_to_a_free_function() {
    let ext = run(&[
        ("src/a.rs", "pub fn resolve() {}\n"),
        (
            "src/b.rs",
            "pub struct R;\nimpl R {\n    pub fn resolve(&self) {}\n}\n\
             pub fn other() {}\n",
        ),
        (
            "src/d.rs",
            "pub fn parse() { let resolve = || 1; resolve(); }\n",
        ),
        ("src/c.rs", "pub fn run() { resolve(); }\n"),
    ]);
    let labels = id2label(&ext);
    assert!(!ext.edges.iter().any(
        |e| e.relation.as_str() == "calls" && labels.get(e.source.as_str()) == Some(&"parse()")
    ));
    // No `use` and no file of its own: the old candidates (the free `resolve` and `R.resolve`)
    // leave the call ambiguous, as on main.
    assert_eq!(out_calls(&ext, "run()"), 0);
}

// Third review of #195.

#[test]
fn test_rust_test_file_sees_the_helper_modules_of_its_own_tests_tree() {
    let ext = run(&[
        (
            "p/tests/common/mod.rs",
            "pub fn read(p: &str) -> String { p.into() }\n",
        ),
        (
            "p/tests/it.rs",
            "mod common;\nuse common::read;\nfn t() { let s = read(\"x\"); }\n",
        ),
        (
            "p/src/cli/mod.rs",
            "#[cfg(test)]\nmod tests {\n    fn read(p: &str) {}\n    fn u() { read(\"y\"); }\n}\n",
        ),
    ]);
    let files: BTreeMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.source_file.as_str()))
        .collect();
    let labels = id2label(&ext);
    let targets: Vec<&str> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls" && labels.get(e.source.as_str()) == Some(&"t()"))
        .map(|e| files[e.target.as_str()])
        .collect();
    assert!(
        targets.iter().all(|f| f.ends_with("tests/common/mod.rs")),
        "{targets:?}"
    );
    assert!(!targets.is_empty());
}

#[test]
fn test_rust_trait_method_never_takes_the_id_of_a_trait_const() {
    let ext = run(&[(
        "src/lib.rs",
        "pub trait Unmarshal {\n    const GO_TYPE: &'static str;\n    fn go_type() -> String { Self::GO_TYPE.to_string() }\n}\n",
    )]);
    assert!(node_id(&ext, "Unmarshal.GO_TYPE").ends_with("unmarshal_go_type"));
    // The twin spelled another way takes the D-040 salt; one spelled alike takes `_decl`.
    assert_ne!(
        node_id(&ext, "Unmarshal.go_type()"),
        node_id(&ext, "Unmarshal.GO_TYPE")
    );
    assert_unique_ids(&ext);
}

// Fourth review of #195.

fn out_calls(ext: &Extraction, caller: &str) -> usize {
    let labels = id2label(ext);
    ext.edges
        .iter()
        .filter(|e| {
            e.relation.as_str() == "calls" && labels.get(e.source.as_str()) == Some(&caller)
        })
        .count()
}

#[test]
fn test_rust_macro_call_does_not_bind_to_a_free_function() {
    let ext = run(&[
        (
            "src/lib.rs",
            "macro_rules! row { () => {} }\n\
             pub fn testdata() -> String { env!(\"CARGO_MANIFEST_DIR\").to_string() }\n\
             pub fn table() { row!(); }\n\
             fn info() {}\nfn row() {}\nfn run() { log::info!(\"a\"); row!(); }\n",
        ),
        ("src/a.rs", "fn env() -> u8 { 0 }\nfn row() -> u8 { 0 }\n"),
        (
            "src/b.rs",
            "pub struct Cmd;\nimpl Cmd {\n    pub fn env(&self) {}\n    pub fn row(&self) {}\n}\n",
        ),
    ]);
    assert_eq!(out_calls(&ext, "testdata()"), 0);
    assert_eq!(out_calls(&ext, "table()"), 0);
    // #750: also not to one of its own file.
    assert_eq!(out_calls(&ext, "run()"), 0);
}

#[test]
fn test_rust_call_of_a_parameter_or_pattern_binding_does_not_bind_to_a_free_function() {
    let names = ["next", "handler", "cb", "op", "item"];
    let mut util = String::new();
    let mut iter = String::from("pub struct Iter;\nimpl Iter {\n");
    for n in names {
        util += &format!("pub fn {n}() {{}}\n");
        iter += &format!("    pub fn {n}(&self) {{}}\n");
    }
    iter += "}\n";
    let ext = run(&[
        ("src/util.rs", util.as_str()),
        ("src/iter.rs", iter.as_str()),
        (
            "src/lib.rs",
            "fn run_param<F: Fn()>(op: F) { op(); }\n\
             fn run_iflet(x: Option<u8>) { if let Some(cb) = x { cb(); } }\n\
             fn run_match(x: Option<u8>) { match x { Some(handler) => handler(), None => {} } }\n\
             fn run_for(v: Vec<u8>) { for next in v { next(); } }\n\
             fn run_whilelet(mut v: Vec<u8>) { while let Some(item) = v.pop() { item(); } }\n",
        ),
    ]);
    for caller in [
        "run_param()",
        "run_iflet()",
        "run_match()",
        "run_for()",
        "run_whilelet()",
    ] {
        assert_eq!(out_calls(&ext, caller), 0, "{caller}");
    }
}

#[test]
fn test_rust_binding_shadows_a_free_function_only_inside_its_scope() {
    let ext = run(&[
        ("src/util.rs", "pub fn helper() {}\n"),
        ("src/tr.rs", "pub trait Tr { fn helper(&self) {} }\n"),
        (
            "src/lib.rs",
            "pub mod util; pub mod tr; use crate::util::helper;\n\
             fn nested() { fn inner(helper: u8) -> u8 { helper } helper(); }\n\
             fn closure(v: Vec<u8>) { let _ = v.iter().map(|helper| helper + 1); helper(); }\n\
             fn arm(x: Option<u8>) { match x { Some(helper) => { let _ = helper; } None => {} } helper(); }\n\
             fn forl(v: Vec<u8>) { for helper in v { let _ = helper; } helper(); }\n\
             fn blocklet() { { let helper = 1; let _ = helper; } helper(); }\n\
             fn iflet(x: Option<u8>) { if let Some(helper) = x { let _ = helper; } else { helper(); } }\n\
             fn later() { helper(); let helper = 1; let _ = helper; }\n\
             fn plain() { helper(); }\n",
        ),
    ]);
    for caller in [
        "nested()",
        "closure()",
        "arm()",
        "forl()",
        "plain()",
        "blocklet()",
        "iflet()",
        "later()",
    ] {
        assert!(has_edge(&ext, caller, "calls", "helper()"), "{caller}");
    }
}

#[test]
fn test_rust_module_path_in_a_type_or_pattern_is_not_a_binding() {
    let ext = run(&[
        ("src/parse.rs", "pub struct Token;\npub fn parse() {}\n"),
        ("src/tr.rs", "pub trait Parser { fn parse(&self) {} }\n"),
        (
            "src/lib.rs",
            "pub mod parse; pub mod tr; use crate::parse::parse;\n\
             fn ptype(t: parse::Token) { let _ = t; parse(); }\n\
             fn pgeneric(t: Vec<parse::Token>) { let _ = t; parse(); }\n\
             fn cltype() { let f = |t: parse::Token| { let _ = t; parse(); }; let _ = f; }\n\
             fn mpath(x: u8) { match x { parse::K => { parse(); } _ => {} } }\n\
             fn plain() { parse(); }\n",
        ),
    ]);
    for caller in ["ptype()", "pgeneric()", "cltype()", "mpath()", "plain()"] {
        assert!(has_edge(&ext, caller, "calls", "parse()"), "{caller}");
    }
}

// Review of #216: a field type counts only when the file declares it or imports it from the crate.

#[test]
fn test_rust_typed_field_call_ignores_a_std_type_that_shares_a_corpus_name() {
    let ext = run(&[
        (
            "src/sync/mutex.rs",
            "pub struct Mutex;\nimpl Mutex {\n    pub fn lock(&self) {}\n}\n",
        ),
        (
            "src/svc.rs",
            "use std::sync::Mutex;\npub struct Svc {\n    m: Mutex<u8>,\n}\n\
             impl Svc {\n    pub fn by_mutex(&self) { self.m.lock() }\n}\n",
        ),
    ]);
    assert!(!has_edge(&ext, "Svc.by_mutex()", "calls", "Mutex.lock()"));
}

#[test]
fn test_rust_typed_field_call_binds_a_type_imported_from_the_crate() {
    let ext = run(&[
        (
            "src/other.rs",
            "pub struct Remote;\nimpl Remote {\n    pub fn run(&self) {}\n}\n\
             pub struct Far;\nimpl Far {\n    pub fn run(&self) {}\n}\n",
        ),
        (
            "src/svc.rs",
            "use crate::other::Remote;\nuse super::other::{Far as Alias};\n\
             pub struct Svc {\n    r: Remote,\n    a: Alias,\n}\n\
             impl Svc {\n    pub fn by_remote(&self) { self.r.run() }\n    pub fn by_alias(&self) { self.a.run() }\n}\n",
        ),
    ]);
    assert!(has_edge(&ext, "Svc.by_remote()", "calls", "Remote.run()"));
    assert!(!has_edge(&ext, "Svc.by_remote()", "calls", "Far.run()"));
}

#[test]
fn test_rust_typed_field_call_in_a_nested_impl_is_untyped() {
    // `self` of the nested impl is `Other`, not `Svc`: `Svc`'s field types do not apply.
    let ext = run(&[(
        "lib.rs",
        "pub struct Mem;\nimpl Mem {\n    pub fn flush(&self) {}\n}\n\
         pub struct Svc {\n    mem: Mem,\n}\n\
         impl Svc {\n    pub fn outer(&self) {\n        struct Other { mem: u8 }\n\
         \x20       impl Other {\n            fn nested(&self) { self.mem.flush() }\n        }\n    }\n}\n",
    )]);
    assert!(!has_edge(&ext, "Svc.outer()", "calls", "Mem.flush()"));
}

// Second review of #216.

const MUTEX_RS: (&str, &str) = (
    "src/sync/mutex.rs",
    "pub struct Mutex;\nimpl Mutex {\n    pub fn lock(&self) {}\n}\n",
);

#[test]
fn test_rust_typed_field_call_ignores_a_std_type_reached_through_a_reexport() {
    let ext = run(&[
        MUTEX_RS,
        ("src/reexp.rs", "pub use std::sync::Mutex;\n"),
        (
            "src/h4.rs",
            "use crate::reexp::Mutex;\npub struct Locked {\n    m: Mutex<u8>,\n}\n\
             impl Locked {\n    pub fn grab(&self) { self.m.lock(); }\n}\n",
        ),
    ]);
    assert!(!has_edge(&ext, "Locked.grab()", "calls", "Mutex.lock()"));
}

#[test]
fn test_rust_typed_field_call_ignores_a_use_of_a_nested_module() {
    // `use crate::` inside `mod tests` names a type for that module only.
    let ext = run(&[
        MUTEX_RS,
        ("src/lib.rs", "pub mod sync { pub mod mutex; }\nmod h2;\n"),
        (
            "src/h2.rs",
            "use std::sync::Mutex;\npub struct Guarded {\n    m: Mutex<u8>,\n}\n\
             impl Guarded {\n    pub fn take(&self) { self.m.lock(); }\n}\n\
             #[cfg(test)]\nmod tests {\n    use crate::sync::mutex::Mutex;\n}\n",
        ),
    ]);
    assert!(!has_edge(&ext, "Guarded.take()", "calls", "Mutex.lock()"));
}

#[test]
fn test_rust_typed_field_call_with_two_imported_namesakes_is_untyped() {
    // `Foo` of a.rs has no `clone` (derived); the `Foo` of b.rs, also imported, has one.
    let ext = run(&[
        ("src/lib.rs", "mod a;\nmod b;\nmod h5;\nmod h6;\n"),
        (
            "src/a.rs",
            "#[derive(Clone)]\npub struct Foo;\nimpl Foo {\n    pub fn other(&self) {}\n}\n",
        ),
        (
            "src/b.rs",
            "pub struct Bar;\npub struct Foo;\nimpl Clone for Foo {\n    fn clone(&self) -> Self { Foo }\n}\n\
             impl Bar {\n    pub fn bar(&self) {}\n}\n",
        ),
        (
            "src/h5.rs",
            "use crate::a::Foo;\nuse crate::b::Bar;\npub struct S5 {\n    f: Foo,\n    b: Bar,\n}\n\
             impl S5 {\n    pub fn dup(&self) { self.f.clone(); self.b.bar(); }\n}\n",
        ),
        (
            "src/h6.rs",
            "use crate::a::Foo;\nuse crate::b;\npub struct S6 {\n    f: Foo,\n    b: b::Bar,\n}\n\
             impl S6 {\n    pub fn dup(&self) { self.f.clone(); }\n}\n",
        ),
    ]);
    for caller in ["S5.dup()", "S6.dup()"] {
        assert!(!has_edge(&ext, caller, "calls", "Foo.clone()"), "{caller}");
    }
    // The one `Bar` still binds.
    assert!(has_edge(&ext, "S5.dup()", "calls", "Bar.bar()"));
}

// Third review of #216.

#[test]
fn test_rust_typed_field_call_through_a_reexport_does_not_bind_a_namesake() {
    // `crate::a::Foo` is `c::Foo` (re-exported by a.rs); b.rs declares another `Foo`.
    let ext = run(&[
        ("src/lib.rs", "mod a;\nmod b;\nmod c;\nmod h1;\n"),
        (
            "src/c.rs",
            "pub struct Foo;\nimpl Foo {\n    pub fn go(&self) {}\n}\n",
        ),
        ("src/a.rs", "pub use crate::c::Foo;\n"),
        (
            "src/b.rs",
            "pub struct Foo;\nimpl Foo {\n    pub fn go(&self) {}\n}\n\
             pub struct Bar;\nimpl Bar {\n    pub fn bar(&self) {}\n}\n",
        ),
        (
            "src/h1.rs",
            "use crate::a::Foo;\nuse crate::b::Bar;\npub struct H1 {\n    f: Foo,\n    b: Bar,\n}\n\
             impl H1 {\n    pub fn run(&self) { self.f.go(); self.b.bar(); }\n}\n",
        ),
    ]);
    let files: BTreeMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.source_file.as_str()))
        .collect();
    let labels = id2label(&ext);
    for e in ext.edges.iter().filter(|e| {
        e.relation.as_str() == "calls" && labels.get(e.source.as_str()) == Some(&"H1.run()")
    }) {
        assert!(
            !files[e.target.as_str()].ends_with("b.rs") || labels[e.target.as_str()] == "Bar.bar()",
            "H1.run() bound to {}",
            labels[e.target.as_str()]
        );
    }
    assert!(has_edge(&ext, "H1.run()", "calls", "Bar.bar()"));
}

// Fourth review of #216: the `use` path names the file that must declare the type.

const BAR_GO: &str = "pub struct Bar;\nimpl Bar {\n    pub fn go(&self) {}\n}\n";
const FOO_GO: &str = "pub struct Foo;\nimpl Foo {\n    pub fn go(&self) {}\n}\n";

fn assert_no_foo_go(ext: &Extraction, caller: &str) {
    assert!(
        !has_edge(ext, caller, "calls", "Foo.go()"),
        "{caller} bound to a Foo.go()"
    );
}

/// `caller` calls the `Foo.go()` of the file `of`, and no namesake.
fn assert_foo_go_of(ext: &Extraction, caller: &str, of: &str) {
    let labels: BTreeMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    let files: BTreeMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.source_file.as_str()))
        .collect();
    let got: Vec<&str> = ext
        .edges
        .iter()
        .filter(|e| {
            e.relation == Relation::CALLS
                && labels[e.source.as_str()] == caller
                && labels[e.target.as_str()] == "Foo.go()"
        })
        .map(|e| files[e.target.as_str()])
        .collect();
    assert_eq!(got, [of], "{caller}");
}

#[test]
fn test_rust_typed_field_call_through_a_crate_root_reexport_binds_that_type() {
    // fx4: `crate::Foo` is `pub use crate::c::Foo` in lib.rs; b.rs declares another `Foo`.
    let b = format!("{FOO_GO}pub struct Bar;\nimpl Bar {{\n    pub fn bar(&self) {{}}\n}}\n");
    let ext = run(&[
        (
            "src/lib.rs",
            "mod b;\nmod c;\nmod h1;\npub use crate::c::Foo;\n",
        ),
        ("src/c.rs", FOO_GO),
        ("src/b.rs", b.as_str()),
        (
            "src/h1.rs",
            "use crate::Foo;\nuse crate::b::Bar;\npub struct H1 {\n    f: Foo,\n    b: Bar,\n}\n\
             impl H1 {\n    pub fn run(&self) { self.f.go(); self.b.bar(); }\n}\n",
        ),
    ]);
    assert_foo_go_of(&ext, "H1.run()", "src/c.rs");
    assert!(has_edge(&ext, "H1.run()", "calls", "Bar.bar()"));
}

#[test]
fn test_rust_typed_field_call_through_a_super_reexport_binds_that_type() {
    // fx5: `super::Foo` is a re-export in m/mod.rs.
    let b = format!("{FOO_GO}pub struct Bar;\nimpl Bar {{\n    pub fn bar(&self) {{}}\n}}\n");
    let ext = run(&[
        ("src/lib.rs", "mod c;\nmod m;\n"),
        ("src/c.rs", FOO_GO),
        ("src/m/mod.rs", "mod b;\nmod h1;\npub use crate::c::Foo;\n"),
        ("src/m/b.rs", b.as_str()),
        (
            "src/m/h1.rs",
            "use super::Foo;\nuse super::b::Bar;\npub struct H1 {\n    f: Foo,\n    b: Bar,\n}\n\
             impl H1 {\n    pub fn run(&self) { self.f.go(); self.b.bar(); }\n}\n",
        ),
    ]);
    assert_foo_go_of(&ext, "H1.run()", "src/c.rs");
}

#[test]
fn test_rust_typed_field_call_hint_is_not_matched_against_the_crate_directory() {
    // fx6: the hint `server` also names the crate directory of `server/src/b.rs`.
    let ext = run(&[
        (
            "server/src/lib.rs",
            "mod b;\nmod c;\nmod server;\nmod h1;\n",
        ),
        ("server/src/c.rs", FOO_GO),
        ("server/src/server.rs", "pub use crate::c::Foo;\n"),
        ("server/src/b.rs", FOO_GO),
        (
            "server/src/h1.rs",
            "use crate::server::Foo;\npub struct H1 {\n    f: Foo,\n}\n\
             impl H1 {\n    pub fn run(&self) { self.f.go(); }\n}\n",
        ),
    ]);
    assert_foo_go_of(&ext, "H1.run()", "server/src/c.rs");
}

#[test]
fn test_rust_typed_field_call_hint_is_not_matched_against_a_sibling_module() {
    // fx7: a/mod.rs re-exports `inner::Foo`; `a/other.rs` declares its own `Foo` and `Bar`.
    let other = format!("{FOO_GO}pub struct Bar;\nimpl Bar {{\n    pub fn bar(&self) {{}}\n}}\n");
    let ext = run(&[
        ("src/lib.rs", "mod a;\nmod h1;\n"),
        (
            "src/a/mod.rs",
            "mod inner;\npub mod other;\npub use self::inner::Foo;\n",
        ),
        ("src/a/inner.rs", FOO_GO),
        ("src/a/other.rs", other.as_str()),
        (
            "src/h1.rs",
            "use crate::a::Foo;\nuse crate::a::other::Bar;\npub struct H1 {\n    f: Foo,\n    b: Bar,\n}\n\
             impl H1 {\n    pub fn run(&self) { self.f.go(); self.b.bar(); }\n}\n",
        ),
    ]);
    assert_foo_go_of(&ext, "H1.run()", "src/a/inner.rs");
}

#[test]
fn test_rust_typed_field_call_ignores_a_namesake_in_an_inline_module_of_the_resolved_file() {
    // hM: `crate::b::Foo` is `pub use crate::c::Foo`; b.rs holds another `Foo` in `mod tests`.
    let b = format!("pub use crate::c::Foo;\n#[cfg(test)]\nmod tests {{\n{FOO_GO}}}\n");
    let ext = run(&[
        ("src/lib.rs", "mod b;\nmod c;\nmod h1;\n"),
        ("src/c.rs", FOO_GO),
        ("src/b.rs", b.as_str()),
        (
            "src/h1.rs",
            "use crate::b::Foo;\npub struct H1 {\n    f: Foo,\n}\n\
             impl H1 {\n    pub fn run(&self) { self.f.go(); }\n}\n",
        ),
    ]);
    assert!(
        !ext.edges
            .iter()
            .any(|e| e.relation.as_str() == "calls" && e.target.starts_with("src_b_rs_")),
        "bound into the inline module of b.rs"
    );
}

#[test]
fn test_rust_typed_field_call_binds_only_to_a_type_of_its_own_scope() {
    // n2b: `Foo` of `inner` is `crate::b::Foo`; the `Foo` that a.rs declares at file level
    // belongs to another scope and never counts.
    let a = format!(
        "{FOO_GO}pub mod inner {{\n    use crate::b::Foo;\n    pub struct H {{\n        f: Foo,\n    }}\n\
         impl H {{\n        pub fn run(&self) {{ self.f.go(); }}\n    }}\n}}\n"
    );
    let ext = run(&[
        ("src/lib.rs", "pub mod a;\npub mod b;\n"),
        ("src/b.rs", FOO_GO),
        ("src/a.rs", a.as_str()),
    ]);
    assert!(
        !ext.edges.iter().any(|e| e.relation.as_str() == "calls"
            && e.source.ends_with("h_run")
            && e.target.starts_with("src_a_rs_")),
        "bound to the Foo of another scope"
    );
    // A struct at file level still binds to the type its own scope declares.
    let ext = run(&[
        ("src/lib.rs", "pub mod a;\n"),
        (
            "src/a.rs",
            format!(
                "{FOO_GO}pub struct G {{\n    f: Foo,\n}}\n\
                 impl G {{\n    pub fn run(&self) {{ self.f.go(); }}\n}}\n"
            )
            .as_str(),
        ),
    ]);
    assert!(
        ext.edges
            .iter()
            .any(|e| e.relation.as_str() == "calls" && e.target == "src_a_rs_foo_go"),
        "own-scope type lost"
    );
}

#[test]
fn test_rust_typed_field_call_binds_nothing_when_the_type_name_is_declared_twice() {
    let bar = "pub struct Bar;\nimpl Bar {\n    pub fn go(&self) {}\n}\n";
    let no_a_foo = |ext: &Extraction, who: &str| {
        assert!(
            !ext.edges.iter().any(|e| e.relation.as_str() == "calls"
                && e.source.ends_with(who)
                && e.target.starts_with("src_a_rs_foo")),
            "{who} bound to a Foo of a.rs"
        );
    };
    // a9: a file-level alias and a `Foo` of an inline module.
    let a9 = format!(
        "pub type Foo = crate::b::Bar;\npub struct G {{\n    f: Foo,\n}}\n\
         impl G {{\n    pub fn run(&self) {{ self.f.go(); }}\n}}\n\
         pub mod tests {{\n{FOO_GO}}}\n"
    );
    let ext = run(&[
        ("src/lib.rs", "pub mod a;\npub mod b;\n"),
        ("src/b.rs", bar),
        ("src/a.rs", a9.as_str()),
    ]);
    no_a_foo(&ext, "g_run");
    // a7: a file-level `Foo` and an alias of an inline module.
    let a7 = format!(
        "{FOO_GO}pub mod inner {{\n    pub type Foo = crate::b::Bar;\n    pub struct H {{\n        f: Foo,\n    }}\n\
         impl H {{\n        pub fn run(&self) {{ self.f.go(); }}\n    }}\n}}\n"
    );
    let ext = run(&[
        ("src/lib.rs", "pub mod a;\npub mod b;\n"),
        ("src/b.rs", bar),
        ("src/a.rs", a7.as_str()),
    ]);
    no_a_foo(&ext, "h_run");
}

#[test]
fn test_rust_typed_field_call_binds_nothing_through_a_type_alias() {
    // The alias target is not resolved: `Foo` is `Bar`, not a type named `Foo`.
    let ext = run(&[
        ("src/lib.rs", "pub mod a;\npub mod b;\n"),
        (
            "src/b.rs",
            "pub struct Bar;\nimpl Bar {\n    pub fn go(&self) {}\n}\n",
        ),
        (
            "src/a.rs",
            "pub type Foo = crate::b::Bar;\npub struct G {\n    f: Foo,\n}\n\
             impl G {\n    pub fn run(&self) { self.f.go(); }\n}\n",
        ),
    ]);
    assert!(
        !ext.edges.iter().any(|e| e.relation.as_str() == "calls"
            && e.source.ends_with("g_run")
            && e.target.contains("foo")),
        "bound through a type alias"
    );
}

#[test]
fn test_rust_typed_field_call_binds_only_for_an_impl_of_a_struct_of_its_own_scope() {
    // x25, x22, x21, x24: the impl names a type that is not the struct of this file's table.
    let bw = format!("{BAR_GO}pub struct W {{\n    pub f: Bar,\n}}\n");
    let run_w = "impl W {\n        pub fn run(&self) { self.f.go(); }\n    }\n";
    let head = format!("{FOO_GO}pub struct W {{\n    pub f: Foo,\n}}\n");
    let cases = [
        // x25: an imported name.
        format!("{head}pub mod inner {{\n    use crate::b::W;\n    {run_w}}}\n"),
        // x22: a scoped path.
        format!(
            "{head}pub mod inner {{\n    impl crate::b::W {{\n        pub fn run(&self) {{ self.f.go(); }}\n    }}\n}}\n"
        ),
        // x21: an alias.
        format!(
            "{FOO_GO}pub struct G {{\n    pub f: Foo,\n}}\npub mod inner {{\n    pub type G = crate::b::W;\n    \
             impl G {{\n        pub fn run(&self) {{ self.f.go(); }}\n    }}\n}}\n"
        ),
        // x24: the struct of the inner scope comes from a macro.
        format!(
            "{FOO_GO}pub struct G {{\n    pub f: Foo,\n}}\nmacro_rules! mk {{ () => {{ pub struct G {{ f: crate::b::Bar }} }} }}\n\
             pub mod inner {{\n    mk!();\n    impl G {{\n        pub fn run(&self) {{ self.f.go(); }}\n    }}\n}}\n"
        ),
    ];
    for (i, a) in cases.iter().enumerate() {
        let ext = run(&[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/b.rs", bw.as_str()),
            ("src/a.rs", a.as_str()),
        ]);
        assert!(
            !ext.edges.iter().any(|e| e.relation.as_str() == "calls"
                && e.source.ends_with("_run")
                && e.target.starts_with("src_a_rs_foo")),
            "case {i}: bound to the Foo of a.rs"
        );
    }
    // The impl of a struct of its own scope still binds.
    let ext = run(&[
        ("src/lib.rs", "pub mod a;\n"),
        (
            "src/a.rs",
            format!("{head}impl W {{\n    pub fn run(&self) {{ self.f.go(); }}\n}}\n").as_str(),
        ),
    ]);
    assert!(
        ext.edges
            .iter()
            .any(|e| e.relation.as_str() == "calls" && e.target == "src_a_rs_foo_go"),
        "own-scope impl lost"
    );
}

#[test]
fn test_rust_typed_field_call_binds_nothing_through_a_type_parameter_of_the_impl() {
    // g1: `W` of the impl is a type parameter, not the struct `W` of the file.
    let a = format!(
        "{FOO_GO}pub struct W {{\n    pub f: Foo,\n}}\npub trait Tr {{\n    fn run(&self);\n}}\n\
         impl<W: Tr> Tr for W {{\n    fn run(&self) {{ self.f.go(); }}\n}}\n"
    );
    let ext = run(&[("src/lib.rs", "pub mod a;\n"), ("src/a.rs", a.as_str())]);
    assert!(
        !ext.edges.iter().any(|e| e.relation.as_str() == "calls"
            && e.source.ends_with("_run")
            && e.target.starts_with("src_a_rs_foo")),
        "bound through a type parameter"
    );
}

#[test]
fn test_rust_typed_field_call_from_a_bin_target_binds_nothing_through_crate() {
    // hA: `src/bin/tool.rs` is its own crate root; `crate::helpers` is not `src/helpers.rs`.
    let ext = run(&[
        ("src/lib.rs", "pub mod helpers;\n"),
        ("src/helpers.rs", FOO_GO),
        ("src/bin/helpers.rs", FOO_GO),
        (
            "src/bin/tool.rs",
            "mod helpers;\nuse crate::helpers::Foo;\nstruct T {\n    f: Foo,\n}\n\
             impl T {\n    fn run(&self) { self.f.go(); }\n}\nfn main() {}\n",
        ),
    ]);
    assert_no_foo_go(&ext, "T.run()");
}

#[test]
fn test_rust_typed_field_call_through_self_or_super_in_an_inline_module_binds_the_module_it_names()
{
    // hI4: inside `mod tests` of a/mod.rs, `super::b` is `crate::a::b`, not `src/b.rs`.
    let ext = run(&[
        ("src/lib.rs", "mod a;\nmod b;\n"),
        ("src/b.rs", FOO_GO),
        ("src/a/b.rs", FOO_GO),
        (
            "src/a/mod.rs",
            "mod b;\n#[cfg(test)]\nmod tests {\n    use super::b::Foo;\n    struct Fx {\n        f: Foo,\n    }\n\
             impl Fx {\n        fn run(&self) { self.f.go(); }\n    }\n}\n",
        ),
    ]);
    assert_foo_go_of(&ext, "Fx.run()", "src/a/b.rs");
    // hI2: the same in an inline module of a plain file, with a decoy `src/b.rs`.
    let ext = run(&[
        ("src/lib.rs", "mod b;\nmod h1;\n"),
        ("src/b.rs", FOO_GO),
        ("src/h1/b.rs", FOO_GO),
        (
            "src/h1.rs",
            "mod b;\npub mod inner {\n    use super::b::Foo;\n    pub struct H {\n        f: Foo,\n    }\n\
             impl H {\n        pub fn run(&self) { self.f.go(); }\n    }\n}\n",
        ),
    ]);
    assert_foo_go_of(&ext, "H.run()", "src/h1/b.rs");
}

#[test]
fn test_rust_bare_call_of_an_item_imported_from_another_crate_binds_nothing() {
    // The caller imports `rel` from the crate `b`; `crates/a` has a free `rel` and a method `rel`.
    let ext = run(&[
        (
            "crates/a/src/lib.rs",
            "pub mod m;\npub mod n;\npub mod s;\n",
        ),
        ("crates/a/src/m.rs", "pub fn rel(x: u8) -> u8 { x }\n"),
        (
            "crates/a/src/s.rs",
            "pub struct S;\nimpl S {\n    pub fn rel(&self) -> u8 { 0 }\n}\n",
        ),
        (
            "crates/a/src/n.rs",
            "use b::path::rel;\npub fn caller() -> u8 { rel(1) }\n",
        ),
        ("crates/b/src/lib.rs", "pub mod path;\n"),
        (
            "crates/b/src/path.rs",
            "pub fn rel(x: u8) -> u8 { x + 1 }\n",
        ),
    ]);
    assert!(
        ext.edges
            .iter()
            .all(|e| e.relation.as_str() != "calls" || !e.target.starts_with("crates_a_")),
        "caller() bound to an item of crates/a"
    );
}

#[test]
fn test_rust_guard_attribute_and_lifetime_are_not_bindings() {
    let ext = run(&[
        ("src/parse.rs", "pub fn parse(v: u8) -> bool { v > 0 }\n"),
        (
            "src/tr.rs",
            "pub trait Parser { fn parse(&self) -> bool { true } }\n",
        ),
        (
            "src/lib.rs",
            "pub mod parse; pub mod tr; use crate::parse::parse;\n\
             fn check(_f: fn(u8) -> bool) -> bool { true }\n\
             fn guard(x: Option<u8>) { match x { Some(_) if check(parse) => { parse(1); } _ => {} } }\n\
             fn attr(#[cfg_attr(parse, allow(unused))] x: u8) { let _ = x; parse(1); }\n\
             struct W;\n\
             impl<'parse> W { fn selflife(&'parse self) { parse(1); } }\n\
             fn tsp(x: Option<u8>) { match x { parse(_) => { parse(1); } _ => {} } }\n\
             fn forit(v: Vec<u8>) { for parse in parse(1).then(|| v) { let _ = parse; } }\n\
             fn plain() { parse(1); }\n",
        ),
    ]);
    for caller in [
        "guard()",
        "attr()",
        "W.selflife()",
        "tsp()",
        "forit()",
        "plain()",
    ] {
        assert!(has_edge(&ext, caller, "calls", "parse()"), "{caller}");
    }
}

#[test]
fn test_rust_use_keeps_the_edge_when_its_path_does_not_name_the_file_of_the_target() {
    let ext = run(&[
        // (a) a re-export
        ("src/util.rs", "pub fn helper() {}\n"),
        ("src/prelude.rs", "pub use crate::util::helper;\n"),
        (
            "src/user.rs",
            "use crate::prelude::helper;\npub fn via_reexport() { helper() }\n",
        ),
        // (b) a `#[path]` module
        (
            "src/cargo.rs",
            "#[cfg(test)]\n#[path = \"tests/cargo.rs\"]\nmod cargo_tests;\n\
             #[cfg(test)]\n#[path = \"tests/cargo_rename.rs\"]\nmod cargo_rename_tests;\n",
        ),
        ("src/tests/cargo.rs", "pub(super) fn write_manifest() {}\n"),
        (
            "src/tests/cargo_rename.rs",
            "use super::cargo_tests::write_manifest;\n#[test]\nfn via_path_attr() { write_manifest() }\n",
        ),
        // (c) a glob import with two namesakes
        ("src/lib.rs", "mod i;\nmod j;\nmod k;\n"),
        ("src/i.rs", "pub fn glob_h() {}\n"),
        ("src/j.rs", "pub fn glob_h() {}\n"),
        (
            "src/k.rs",
            "use crate::j::*;\npub fn c_glob() { glob_h() }\n",
        ),
    ]);
    let to = |from: &str, file: &str| {
        let id = node_id(&ext, from).to_string();
        ext.edges
            .iter()
            .any(|e| e.relation.as_str() == "calls" && e.source == id && e.target.starts_with(file))
    };
    assert!(to("via_reexport()", "src_util_rs_"), "re-export");
    assert!(to("via_path_attr()", "src_tests_cargo_rs_"), "#[path]");
    assert!(to("c_glob()", "src_j_rs_"), "glob");
}

#[test]
fn test_rust_use_in_an_inline_module_or_a_function_applies_to_its_own_scope_only() {
    let ext = run(&[
        (
            "src/e.rs",
            "pub fn leak() {}\npub fn c_leak() { leak() }\n\
             #[cfg(test)]\nmod tests {\n    use crate::f::leak;\n    fn t_leak() { leak() }\n}\n",
        ),
        ("src/f.rs", "pub fn leak() {}\n"),
        (
            "src/g.rs",
            "pub fn w() {}\npub fn c_w1() { use crate::h::w; w() }\npub fn c_w2() { w() }\n",
        ),
        ("src/h.rs", "pub fn w() {}\n"),
    ]);
    let to = |from: &str, file: &str| {
        let id = node_id(&ext, from).to_string();
        ext.edges
            .iter()
            .any(|e| e.relation.as_str() == "calls" && e.source == id && e.target.starts_with(file))
    };
    assert!(to("c_leak()", "src_e_rs_"), "c_leak");
    assert!(!to("c_leak()", "src_f_rs_"), "c_leak leaked");
    assert!(to("c_w2()", "src_g_rs_"), "c_w2");
    assert!(!to("c_w2()", "src_h_rs_"), "c_w2 leaked");
}

fn calls_to(ext: &Extraction, from: &str, file: &str) -> bool {
    let id = node_id(ext, from).to_string();
    ext.edges
        .iter()
        .any(|e| e.relation.as_str() == "calls" && e.source == id && e.target.starts_with(file))
}

#[test]
fn test_rust_use_narrows_only_to_the_file_its_path_names() {
    // (a) a re-export in the named file, and a namesake in another crate
    let ext = run(&[
        ("crates/a/src/lib.rs", "mod util;\nmod user;\nmod imp;\n"),
        ("crates/a/src/util.rs", "pub use crate::imp::helper;\n"),
        ("crates/a/src/imp.rs", "pub fn helper() {}\n"),
        (
            "crates/a/src/user.rs",
            "use crate::util::helper;\npub fn c_cross() { helper() }\n",
        ),
        ("crates/b/src/lib.rs", "pub mod util;\n"),
        ("crates/b/src/util.rs", "pub fn helper() {}\n"),
    ]);
    assert!(calls_to(&ext, "c_cross()", "crates_a_src_imp_rs_"), "(a)");
    assert!(!calls_to(&ext, "c_cross()", "crates_b_"), "(a) other crate");
    // (b) a re-export, and a namesake under the directory of the named module
    let ext = run(&[
        ("src/lib.rs", "mod util;\nmod user;\nmod a;\n"),
        ("src/util.rs", "mod inner2;\npub use crate::a::helper;\n"),
        ("src/util/inner2.rs", "pub fn helper() {}\n"),
        ("src/a.rs", "pub fn helper() {}\n"),
        (
            "src/user.rs",
            "use crate::util::helper;\npub fn c_reexp() { helper() }\n",
        ),
    ]);
    assert!(calls_to(&ext, "c_reexp()", "src_a_rs_"), "(b)");
    // (c) an inline module, and a file module of the same name
    let ext = run(&[
        ("src/lib.rs", "mod selfm;\nmod m;\n"),
        (
            "src/selfm.rs",
            "mod m {\n    pub fn leak2() {}\n}\nuse self::m::leak2;\npub fn c_selfm() { leak2() }\n",
        ),
        ("src/m.rs", "pub fn leak2() {}\n"),
    ]);
    assert!(calls_to(&ext, "c_selfm()", "src_selfm_rs_"), "(c)");
}

#[test]
fn test_rust_use_does_not_apply_inside_an_inline_module() {
    let ext = run(&[
        ("src/lib.rs", "mod f;\nmod p;\nmod q;\n"),
        ("src/f.rs", "pub fn leak() {}\n"),
        (
            "src/p.rs",
            "use crate::f::leak;\nmod inner {\n    pub fn leak() {}\n    pub fn t_inner() { leak() }\n}\n",
        ),
        (
            "src/q.rs",
            "use crate::f::leak;\npub fn top_q() { leak() }\n#[cfg(test)]\nmod tests {\n    use super::*;\n    fn leak() {}\n    fn t_glob() { leak() }\n}\n",
        ),
    ]);
    assert!(calls_to(&ext, "t_inner()", "src_p_rs_"), "t_inner");
    assert!(!calls_to(&ext, "t_inner()", "src_f_rs_"), "t_inner leaked");
    assert!(calls_to(&ext, "t_glob()", "src_q_rs_"), "t_glob");
    assert!(!calls_to(&ext, "t_glob()", "src_f_rs_"), "t_glob leaked");
    assert!(calls_to(&ext, "top_q()", "src_f_rs_"), "top_q");
}

#[test]
fn test_rust_bare_call_never_binds_to_a_trait_method() {
    let ext = run(&[
        (
            "src/lib.rs",
            "mod util;\nmod prelude;\nmod user;\nmod tr;\nmod al;\nmod nomod;\n",
        ),
        ("src/util.rs", "pub fn helper() {}\n"),
        ("src/prelude.rs", "pub use crate::util::helper;\n"),
        (
            "src/tr.rs",
            "pub trait T {\n    fn helper(&self);\n    fn hh(&self);\n}\npub trait D {\n    fn deep(&self);\n}\n\
             pub trait Exec {\n    fn spawn(&self);\n    fn max(&self) -> u8;\n}\n",
        ),
        (
            "src/user.rs",
            "use crate::prelude::helper;\nuse crate::nomod::deep;\nuse std::thread::spawn;\nuse std::cmp::max;\n\
             pub fn x1_re() { helper() }\n\
             pub fn x6_glob_re() { deep() }\n\
             pub fn x7_std() { spawn(|| {}); let _ = max(1, 2); }\n",
        ),
        ("src/nomod.rs", "mod inner;\npub use inner::*;\n"),
        ("src/nomod/inner.rs", "pub fn deep() {}\n"),
        (
            "src/al.rs",
            "use crate::util::helper as hh;\npub fn x4_alias() { hh() }\n",
        ),
        ("crates/other/src/lib.rs", "pub fn run() {}\n"),
        (
            "crates/app/src/lib.rs",
            "mod u;\npub trait R {\n    fn run(&self);\n}\n",
        ),
        (
            "crates/app/src/u.rs",
            "use other::run;\npub fn x2_ext() { run() }\n",
        ),
    ]);
    assert!(calls_to(&ext, "x1_re()", "src_util_rs_"), "x1_re");
    assert!(
        calls_to(&ext, "x2_ext()", "crates_other_src_lib_rs_"),
        "x2_ext"
    );
    assert!(
        calls_to(&ext, "x6_glob_re()", "src_nomod_inner_rs_"),
        "x6_glob_re"
    );
    assert_eq!(out_calls(&ext, "x7_std()"), 0, "x7_std");
    assert_eq!(out_calls(&ext, "x4_alias()"), 0, "x4_alias");
}

#[test]
fn test_rust_bare_call_binds_to_no_free_function_the_caller_cannot_name() {
    let ext = run(&[
        ("src/lib.rs", "mod rt;\nmod user;\nmod nest;\nmod g;\n"),
        (
            "src/rt.rs",
            "pub struct Rt;\nimpl Rt {\n    pub fn block_on(&self) {}\n    pub fn run(&self) {}\n    pub fn spawn(&self) {}\n}\n\
             pub(crate) fn block_on() {}\npub(crate) fn run() {}\nfn spawn() {}\n",
        ),
        (
            "src/user.rs",
            "mod loom_tests {\n    use loom::future::block_on;\n    fn t_inner_use() { block_on() }\n}\n\
             use std::thread::spawn;\n\
             mod group_a {\n    use super::*;\n    fn t_super_glob() { spawn(|| {}); }\n}\n",
        ),
        (
            "src/nest.rs",
            "pub fn t_nested() {\n    fn run() {}\n    run();\n}\n",
        ),
        (
            "src/g.rs",
            "use loom::future::*;\npub fn t_glob_ext() { block_on() }\n",
        ),
    ]);
    for caller in ["t_inner_use()", "t_super_glob()", "t_glob_ext()"] {
        assert_eq!(out_calls(&ext, caller), 0, "{caller}");
    }
    assert!(!calls_to(&ext, "t_nested()", "src_rt_rs_"), "t_nested");
}

#[test]
fn test_rust_use_in_a_function_or_inline_module_keeps_the_candidates_of_main() {
    let ext = run(&[
        ("src/lib.rs", "mod g;\nmod h;\nmod sp;\nmod rtx;\n"),
        ("src/h.rs", "pub fn w() {}\n"),
        (
            "src/g.rs",
            "pub struct K;\nimpl K {\n    pub fn w(&self) {}\n}\npub fn w() {}\n\
             pub fn c_body_use() { use crate::h::w; w() }\n\
             mod inner {\n    use crate::h::w;\n    pub fn c_mod_use() { w() }\n}\n",
        ),
        (
            "src/sp.rs",
            "pub struct Pool;\nimpl Pool {\n    pub fn spawn(&self) {}\n}\nfn spawn() {}\n\
             mod group_a {\n    use std::thread::spawn;\n    fn c_std_in_mod() { spawn(|| {}); }\n}\n",
        ),
        (
            "src/rtx.rs",
            "pub struct Rt;\nimpl Rt {\n    pub fn block_on(&self) {}\n}\npub fn block_on() {}\n\
             mod loom_tests {\n    use loom::future::block_on;\n    fn t_loom_own() { block_on() }\n}\n",
        ),
    ]);
    assert!(calls_to(&ext, "c_body_use()", "src_h_rs_"), "c_body_use");
    assert!(calls_to(&ext, "c_mod_use()", "src_h_rs_"), "c_mod_use");
    assert_eq!(out_calls(&ext, "c_std_in_mod()"), 0, "c_std_in_mod");
    assert_eq!(out_calls(&ext, "t_loom_own()"), 0, "t_loom_own");
}

#[test]
fn test_rust_nested_fn_is_a_local_binding_of_its_block() {
    let ext = run(&[(
        "src/n.rs",
        "pub fn tick() {}\npub struct S;\nimpl S {\n    fn tick(&self) {}\n}\n\
         pub fn n_shadow_after() { fn tick() {} tick(); }\n\
         pub fn n_shadow_before() { tick(); fn tick() {} }\n\
         pub fn n_closure() { let c = || { fn tick() {} tick() }; c(); }\n\
         pub fn n_inner_blk() { { fn tick() {} tick(); } tick(); }\n",
    )]);
    for caller in ["n_shadow_after()", "n_shadow_before()", "n_closure()"] {
        assert_eq!(out_calls(&ext, caller), 0, "{caller}");
    }
    assert!(calls_to(&ext, "n_inner_blk()", "src_n_rs_"), "n_inner_blk");
}

#[test]
fn test_rust_glob_use_in_a_block_or_inline_module_keeps_the_candidates_of_main() {
    let ext = run(&[
        ("src/lib.rs", "mod a1;\nmod d;\nmod h;\n"),
        ("src/h.rs", "pub fn w() {}\n"),
        (
            "src/a1.rs",
            "pub struct K1;\nimpl K1 {\n    pub fn w(&self) {}\n}\npub fn w() {}\n\
             pub fn a_body_glob() { use crate::h::*; w() }\n\
             mod m4 {\n    use crate::h::*;\n    pub fn a_mod_glob() { w() }\n}\n",
        ),
        (
            "src/d.rs",
            "pub struct K2;\nimpl K2 {\n    pub fn w(&self) {}\n}\npub fn w() {}\n\
             mod tests {\n    use super::*;\n    fn d_super_glob() { w() }\n}\n",
        ),
    ]);
    assert!(calls_to(&ext, "a_body_glob()", "src_h_rs_"), "a_body_glob");
    assert!(calls_to(&ext, "a_mod_glob()", "src_h_rs_"), "a_mod_glob");
    assert!(
        calls_to(&ext, "d_super_glob()", "src_d_rs_"),
        "d_super_glob"
    );
    // Globs in a braced list: `h::*` after the prefix `crate`, and `*` after `crate::h`.
    let ext = run(&[
        ("src/lib.rs", "mod b;\nmod h;\nmod sp;\n"),
        ("src/h.rs", "pub fn w() {}\n"),
        ("src/sp.rs", "pub fn spawn() {}\n"),
        (
            "src/b.rs",
            "pub struct K;\nimpl K {\n    pub fn w(&self) {}\n}\npub fn w() {}\n\
             pub fn b5() { use crate::{h::*, sp}; let _ = sp::spawn; w() }\n\
             pub mod m8 {\n    use crate::h::{self, *};\n    pub fn b6() { let _ = h::w; w() }\n}\n\
             pub fn b7() { use crate::h::*; w() }\n",
        ),
    ]);
    for caller in ["b5()", "b6()", "b7()"] {
        assert!(calls_to(&ext, caller, "src_h_rs_"), "{caller}");
    }
    // `self::*` lands on the file module; `super::*` in a function body, or too many `super`s in
    // nested inline modules, land above it.
    let ext = run(&[
        ("src/lib.rs", "pub mod c;\npub mod h;\npub use h::w;\n"),
        ("src/h.rs", "pub fn w() {}\n"),
        (
            "src/c.rs",
            "pub struct K3;\nimpl K3 {\n    pub fn w(&self) {}\n}\npub fn w() {}\n\
             pub fn c10() { use self::*; w() }\n\
             pub fn c11() { use super::*; w() }\n\
             pub mod m12 {\n    pub mod n {\n        use super::super::super::*;\n        pub fn c12() { w() }\n    }\n}\n",
        ),
    ]);
    assert!(calls_to(&ext, "c10()", "src_c_rs_"), "c10");
    assert!(!calls_to(&ext, "c11()", "src_c_rs_"), "c11");
    assert!(!calls_to(&ext, "c12()", "src_c_rs_"), "c12");
}

// ---- graphify-rs-0gc.5, 0gc.26 (D-125): Rust `use` paths and module paths, by crate and module ----

/// The `source_file` of each node labelled `tgt` that a `rel` edge from a node labelled `src`
/// reaches; "" for a stub.
fn reached_files(ext: &Extraction, src: &str, rel: &str, tgt: &str) -> BTreeSet<String> {
    let by_id: BTreeMap<&str, &Node> = ext.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    ext.edges
        .iter()
        .filter(|e| e.relation.as_str() == rel)
        .filter_map(|e| {
            let s = by_id.get(e.source.as_str())?;
            let t = by_id.get(e.target.as_str())?;
            (s.label == src && t.label == tgt).then(|| t.source_file.to_string())
        })
        .collect()
}

fn files(of: &[&str]) -> BTreeSet<String> {
    of.iter().map(|f| (*f).to_string()).collect()
}

#[test]
fn test_use_of_an_outside_crate_binds_no_type_of_the_corpus_d125() {
    // d96/rs: `serde_json` is a dependency stub of `a`, not a package of the corpus.
    let ext = run_crates(
        &[
            (
                "a/src/lib.rs",
                "use serde_json::Value;\npub fn f(v: Value) {\n    let _ = v;\n}\n",
            ),
            ("b/src/lib.rs", "pub struct Value;\n"),
        ],
        &[("a", "a", &["serde_json"]), ("b", "b", &[])],
    );
    assert!(edges_between(&ext, "a", "b").is_empty());
    assert!(has_edge(&ext, "f()", "references", "Value"));
}

#[test]
fn test_crate_use_stays_inside_its_own_crate_d125() {
    let a = ("a/src/lib.rs", "pub struct Value;\n");
    let lib = (
        "b/src/lib.rs",
        "mod model;\nuse crate::model::Value;\npub fn get(v: &Value) {\n    let _ = v;\n}\n",
    );
    let pkgs: &[(&str, &str, &[&str])] = &[("a", "a", &[]), ("b", "b", &[])];
    // b has no `Value`: the one of a is not what `crate::model::Value` names.
    let ext = run_crates(&[a, lib, ("b/src/model.rs", "pub struct Other;\n")], pkgs);
    assert!(edges_between(&ext, "b", "a").is_empty());
    // b has one: it binds, and not a's.
    let ext = run_crates(&[a, lib, ("b/src/model.rs", "pub struct Value;\n")], pkgs);
    assert_eq!(
        reached_files(&ext, "get()", "references", "Value"),
        files(&["b/src/model.rs"])
    );
}

#[test]
fn test_use_of_a_corpus_crate_binds_in_that_crate_only_d125() {
    // The package `osiris-types` is the crate `osiris_types`; `server` has a namesake.
    let srcs = [
        ("osiris-types/src/lib.rs", "pub struct Config;\n"),
        ("server/src/lib.rs", "pub struct Config;\n"),
        (
            "plugin/src/lib.rs",
            "use osiris_types::Config;\n\npub fn f(c: &Config) {}\n",
        ),
    ];
    let ext = run_crates(
        &srcs,
        &[
            ("osiris-types", "osiris-types", &[]),
            ("server", "server", &[]),
            ("plugin", "plugin", &[]),
        ],
    );
    assert_eq!(
        reached_files(&ext, "f()", "references", "Config"),
        files(&["osiris-types/src/lib.rs"])
    );
    // The crate holds no `Config`: the one of `server` is not it.
    let ext = run_crates(
        &[
            ("osiris-types/src/lib.rs", "pub struct Other;\n"),
            srcs[1],
            srcs[2],
        ],
        &[
            ("osiris-types", "osiris-types", &[]),
            ("server", "server", &[]),
            ("plugin", "plugin", &[]),
        ],
    );
    assert!(edges_between(&ext, "plugin", "server").is_empty());
}

#[test]
fn test_use_of_a_crate_that_reexports_reaches_the_defining_crate_d125() {
    let ext = run_crates(
        &[
            ("corelib/src/lib.rs", "pub struct FromRequestParts;\n"),
            ("api/src/lib.rs", "pub use corelib::FromRequestParts;\n"),
            (
                "plugin/src/lib.rs",
                "use api::FromRequestParts;\n\npub fn f(x: &FromRequestParts) {}\n",
            ),
        ],
        &[
            ("corelib", "corelib", &[]),
            ("api", "api", &[]),
            ("plugin", "plugin", &[]),
        ],
    );
    assert_eq!(
        reached_files(&ext, "f()", "references", "FromRequestParts"),
        files(&["corelib/src/lib.rs"])
    );
}

#[test]
fn test_use_of_a_module_item_imports_from_its_declaration_d125() {
    // a93/rsuse: `pub use item::Thing` with `mod item;`.
    let ext = run_crates(
        &[
            (
                "src/lib.rs",
                "mod item;\npub use item::Thing;\nuse serde::Serialize;\npub fn g(t: Thing) -> Thing {\n    t\n}\n",
            ),
            (
                "src/item.rs",
                "pub struct Thing;\nimpl Thing {\n    pub fn new() -> Thing {\n        Thing\n    }\n}\n",
            ),
        ],
        &[("", "x", &["serde"])],
    );
    assert_eq!(
        reached_files(&ext, "lib.rs", "imports_from", "Thing"),
        files(&["src/item.rs"])
    );
    assert_eq!(
        reached_files(&ext, "g()", "references", "Thing"),
        files(&["src/item.rs"])
    );
    // The module is no external concept.
    assert!(!label_set(&ext).contains("item"));
}

#[test]
fn test_use_of_a_sibling_module_keeps_its_edge_d125() {
    // v96adv/rsmod
    let ext = run_crates(
        &[
            (
                "src/lib.rs",
                "mod item;\nuse item::Thing;\npub fn f(t: Thing) {\n    let _ = t;\n}\n",
            ),
            ("src/item.rs", "pub struct Thing;\n"),
        ],
        &[("", "c", &[])],
    );
    assert!(has_edge(&ext, "lib.rs", "imports_from", "item.rs"));
    assert_eq!(
        reached_files(&ext, "f()", "references", "Thing"),
        files(&["src/item.rs"])
    );
    assert!(!label_set(&ext).contains("item"));
}

#[test]
fn test_grouped_use_imports_each_name_and_no_outside_name_d125() {
    let ext = run(&[
        (
            "src/lib.rs",
            "mod util;\nmod other;\nuse crate::util::{parse, render};\nuse std::fs::File;\nuse std::{process::Command};\n",
        ),
        ("src/util.rs", "pub fn parse() {}\npub fn render() {}\n"),
        ("src/other.rs", "pub struct File;\npub struct Command;\n"),
    ]);
    for name in ["parse()", "render()"] {
        assert_eq!(
            reached_files(&ext, "lib.rs", "imports_from", name),
            files(&["src/util.rs"]),
            "{name}"
        );
    }
    for name in ["File", "Command"] {
        assert!(
            reached_files(&ext, "lib.rs", "imports_from", name).is_empty(),
            "{name}"
        );
    }
}

#[test]
fn test_crate_path_calls_bind_in_the_crate_of_the_caller_d125() {
    // d99/rsw2: both crates have `util::tool`.
    let ext = run_crates(
        &[
            ("ca/src/lib.rs", "mod a;\nmod util;\nmod deep;\n"),
            (
                "ca/src/a.rs",
                "pub fn run() -> i32 {\n    crate::util::tool()\n}\n",
            ),
            ("ca/src/util.rs", "pub fn tool() -> i32 {\n    1\n}\n"),
            (
                "ca/src/deep/mod.rs",
                "pub fn d() -> i32 {\n    crate::util::tool()\n}\n",
            ),
            ("cb/src/lib.rs", "mod util;\nmod x;\n"),
            ("cb/src/util.rs", "pub fn tool() -> i32 {\n    1\n}\n"),
            (
                "cb/src/x/mod.rs",
                "pub fn other() -> i32 {\n    crate::util::tool()\n}\n",
            ),
        ],
        &[("ca", "ca", &[]), ("cb", "cb", &[])],
    );
    let conf = |s: &str, t: &str| call_conf(&ext, s, t);
    assert_eq!(
        conf("ca/src/a.rs:run()", "ca/src/util.rs:tool()"),
        ["EXTRACTED"]
    );
    assert_eq!(
        conf("ca/src/deep/mod.rs:d()", "ca/src/util.rs:tool()"),
        ["EXTRACTED"]
    );
    assert_eq!(
        conf("cb/src/x/mod.rs:other()", "cb/src/util.rs:tool()"),
        ["EXTRACTED"]
    );
    assert!(conf("ca/src/a.rs:run()", "cb/src/util.rs:tool()").is_empty());
    assert!(conf("cb/src/x/mod.rs:other()", "ca/src/util.rs:tool()").is_empty());
}

#[test]
fn test_crate_path_call_without_the_module_in_its_crate_binds_nothing_d125() {
    // d99/rsw: only `cb` has `util`.
    let ext = run_crates(
        &[
            ("ca/src/lib.rs", "mod a;\n"),
            (
                "ca/src/a.rs",
                "pub fn run() -> i32 {\n    crate::util::tool()\n}\n",
            ),
            ("cb/src/lib.rs", "mod util;\n"),
            ("cb/src/util.rs", "pub fn tool() -> i32 {\n    1\n}\n"),
        ],
        &[("ca", "ca", &[]), ("cb", "cb", &[])],
    );
    assert!(call_conf(&ext, "ca/src/a.rs:run()", "cb/src/util.rs:tool()").is_empty());
}

#[test]
fn test_module_qualified_calls_by_path_survivors_d125() {
    // d99/rsq: `a.rs` has a private `helper` of its own.
    let ext = run(&[
        ("src/lib.rs", "mod a;\nmod b;\nmod util;\n"),
        (
            "src/a.rs",
            "fn helper() -> i32 {\n    0\n}\npub fn run() -> i32 {\n    crate::b::helper() + crate::util::tool() + crate::b::m::f()\n}\n",
        ),
        ("src/util.rs", "pub fn tool() -> i32 {\n    1\n}\n"),
        (
            "src/b/mod.rs",
            "pub mod m;\npub fn helper() -> i32 {\n    2\n}\n",
        ),
        (
            "src/b/m.rs",
            "pub fn f() -> i32 {\n    super::helper()\n}\npub fn g() -> i32 {\n    crate::util::tool()\n}\n",
        ),
    ]);
    let conf = |s: &str, t: &str| call_conf(&ext, s, t);
    for (s, t) in [
        ("src/a.rs:run()", "src/b/mod.rs:helper()"),
        ("src/a.rs:run()", "src/util.rs:tool()"),
        ("src/a.rs:run()", "src/b/m.rs:f()"),
        ("src/b/m.rs:g()", "src/util.rs:tool()"),
    ] {
        assert_eq!(conf(s, t), ["EXTRACTED"], "{s} -> {t}");
    }
    assert!(conf("src/a.rs:run()", "src/a.rs:helper()").is_empty());
}

#[test]
fn test_module_path_call_into_an_inline_module_binds_in_the_file_d125() {
    // v99adv/rsinl: `other.rs` has a `helper` and a `deep` of its own.
    let ext = run(&[
        (
            "src/lib.rs",
            "mod other;\nmod b {\n    pub fn helper() -> i32 {\n        2\n    }\n    pub mod c {\n        pub fn deep() -> i32 {\n            3\n        }\n    }\n}\npub fn run() -> i32 {\n    crate::b::helper() + b::c::deep() + self::b::helper()\n}\n",
        ),
        (
            "src/other.rs",
            "pub fn helper() -> i32 {\n    9\n}\npub fn deep() -> i32 {\n    9\n}\n",
        ),
    ]);
    let conf = |s: &str, t: &str| call_conf(&ext, s, t);
    for t in ["src/lib.rs:helper()", "src/lib.rs:deep()"] {
        assert_eq!(conf("src/lib.rs:run()", t), ["EXTRACTED"], "{t}");
    }
    for t in ["src/other.rs:helper()", "src/other.rs:deep()"] {
        assert!(conf("src/lib.rs:run()", t).is_empty(), "{t}");
    }
}

/// The `implements` / `inherits` / `references` edges of one file, as (source, relation, target).
fn trait_edges(src: &str) -> BTreeSet<(String, String, String)> {
    let ext = run(&[("lib.rs", src)]);
    let mut out = BTreeSet::new();
    for r in ["implements", "inherits", "references"] {
        for (s, t) in pairs(&ext, r) {
            out.insert((s, r.to_string(), t));
        }
    }
    out
}

fn edge_set(v: &[(&str, &str, &str)]) -> BTreeSet<(String, String, String)> {
    v.iter()
        .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
        .collect()
}

const TEMPS: &str = "pub struct Celsius(pub f64);\npub struct Fahrenheit(pub f64);\n";
const JOBS: &str = "pub struct Job;\npub struct Report;\n";

#[test]
fn test_rust_prelude_trait_argument_is_not_implemented_d141() {
    // Upstream #5332: `impl From<Celsius> for Fahrenheit` made `Fahrenheit implements Celsius`.
    let got = trait_edges(&format!(
        "{TEMPS}impl From<Celsius> for Fahrenheit {{\n    fn from(c: Celsius) -> Self {{\n        Fahrenheit(c.0)\n    }}\n}}\n"
    ));
    assert!(!got.iter().any(|e| e.1 == "implements"), "{got:?}");
    assert!(
        got.contains(
            &edge_set(&[("Fahrenheit", "references", "Celsius")])
                .into_iter()
                .next()
                .unwrap()
        )
    );
}

#[test]
fn test_rust_prelude_supertrait_argument_is_not_inherited_d141() {
    let got = trait_edges(&format!("{TEMPS}pub trait Reading: Into<Celsius> {{}}\n"));
    assert!(!got.iter().any(|e| e.1 == "inherits"), "{got:?}");
}

#[test]
fn test_rust_fn_sugar_supertrait_is_not_inherited_d141() {
    for sup in ["Fn(Job) -> Report", "for<'a> Fn(&'a Job) -> Report"] {
        let got = trait_edges(&format!("{JOBS}pub trait Handler: {sup} {{}}\n"));
        assert!(!got.iter().any(|e| e.1 == "inherits"), "{sup}: {got:?}");
    }
}

#[test]
fn test_rust_user_trait_argument_keeps_trait_edge_d141() {
    let got = trait_edges(&format!(
        "{TEMPS}pub trait Convert<T> {{}}\nimpl Convert<Celsius> for Fahrenheit {{}}\npub trait Reading: Convert<Celsius> {{}}\npub trait Borrowed: for<'a> Convert<&'a Celsius> {{}}\n"
    ));
    for e in [
        ("Fahrenheit", "implements", "Convert"),
        ("Reading", "inherits", "Convert"),
        ("Borrowed", "inherits", "Convert"),
        ("Borrowed", "references", "Celsius"),
    ] {
        assert!(
            got.contains(&edge_set(&[e]).into_iter().next().unwrap()),
            "{e:?} {got:?}"
        );
    }
    assert!(
        !got.iter().any(|e| e.2 == "Celsius" && e.1 != "references"),
        "{got:?}"
    );
}

#[test]
fn test_rust_local_prelude_name_trait_keeps_trait_edge_d141() {
    let got = trait_edges(&format!(
        "{TEMPS}pub trait From<T> {{}}\nimpl From<Celsius> for Fahrenheit {{}}\n"
    ));
    assert!(
        got.contains(
            &edge_set(&[("Fahrenheit", "implements", "From")])
                .into_iter()
                .next()
                .unwrap()
        ),
        "{got:?}"
    );
}

#[test]
fn test_rust_generic_type_parameter_is_not_a_reference_d141() {
    // Upstream #5680: `T` is a parameter, but a real type of the same name outside it resolves.
    let got = trait_edges(
        "pub trait Tr {}\npub struct Box<T: Tr> {\n    inner: T,\n}\nimpl<T: Tr> Box<T> {\n    pub fn get(&self) -> &T {\n        &self.inner\n    }\n}\n",
    );
    assert!(!got.iter().any(|e| e.2 == "T"), "{got:?}");
}

#[test]
fn test_rust_qualified_path_matching_a_type_parameter_is_kept_d141() {
    // Upstream #5680: `tree::Node` cannot name a parameter, even beside `<Node>`.
    let got = trait_edges(
        "pub mod tree {\n    pub struct Node;\n    pub struct Error;\n}\npub fn convert<Node: Clone>(input: Node, real: tree::Node) -> tree::Node {\n    real\n}\npub struct Wrapper<Error> {\n    inner: Error,\n    cause: tree::Error,\n}\npub enum Msg<Node> {\n    Local(Node),\n    Remote(crate::tree::Node),\n}\n",
    );
    for e in [
        ("convert()", "references", "Node"),
        ("Wrapper", "references", "Error"),
        ("Msg", "references", "Node"),
    ] {
        assert!(
            got.contains(&edge_set(&[e]).into_iter().next().unwrap()),
            "{e:?} {got:?}"
        );
    }
}

#[test]
fn test_rust_type_parameters_emit_no_references_d141() {
    // Upstream #5680: blanket impl, const generic, trait and impl scoped parameters.
    let ext = run(&[
        (
            "lib.rs",
            "pub trait Runtime {}\npub trait Named {\n    fn name(&self) -> String;\n}\npub struct App<R: Runtime> {\n    runtime: R,\n}\nimpl<R: Runtime> App<R> {\n    pub fn runtime(&self) -> &R {\n        &self.runtime\n    }\n}\npub fn spawn<R: Runtime, F: Fn() -> R>(make: F) -> App<R> {\n    App { runtime: make() }\n}\nimpl<T: Clone> Named for T {\n    fn name(&self) -> String {\n        String::new()\n    }\n}\npub fn first<T>(items: Vec<T>) -> Option<T> {\n    items.into_iter().next()\n}\npub struct Wrap<W>(W);\npub enum Either<A, B> {\n    Left(A),\n    Right { value: B },\n}\npub struct Buf<const N: usize> {\n    data: [u8; N],\n}\npub trait Store<K> {\n    fn get(&self, key: K) -> Option<App<K>>;\n}\npub trait Sub<Q>: Store<Q> {}\nimpl<V: Clone> Store<V> for Wrap<V> {\n    fn get(&self, key: V) -> Option<App<V>> {\n        None\n    }\n}\nimpl<C> Wrap<C> {\n    const EMPTY: Option<Wrap<C>> = None;\n}\n",
        ),
        (
            "other.rs",
            "pub struct R;\npub fn make_r() -> R {\n    R\n}\n",
        ),
    ]);
    let refs = pairs(&ext, "references");
    let params = ["R", "F", "T", "W", "A", "B", "N", "K", "Q", "V", "C"];
    let leaked: Vec<_> = refs
        .iter()
        .filter(|(s, t)| params.contains(&t.as_str()) && s != "make_r()")
        .collect();
    assert!(leaked.is_empty(), "{leaked:?}");
    for (s, t) in [
        ("spawn()", "App"),
        ("Wrap.get()", "App"),
        ("Wrap.EMPTY", "Wrap"),
        ("make_r()", "R"),
    ] {
        assert!(
            refs.contains(&(s.to_string(), t.to_string())),
            "{s} {t} {refs:?}"
        );
    }
}

// graphify-rs-02k (B05): a name with no `use` defaults to the crate of its file, and a binding made
// by name alone is INFERRED.
#[test]
fn test_a_name_with_no_use_binds_in_its_own_crate_only_b05() {
    let pkgs: &[(&str, &str, &[&str])] = &[("a", "a", &[]), ("b", "b", &[])];
    let ext = run_crates(
        &[("a/src/lib.rs", STRUCT_VALUE), ("b/src/lib.rs", USE_VALUE)],
        pkgs,
    );
    assert!(edges_between(&ext, "b", "a").is_empty());
    assert!(has_edge(&ext, "get()", "references", "Value"));
    let ext = run_crates(
        &[
            ("b/src/model.rs", STRUCT_VALUE),
            ("b/src/lib.rs", USE_VALUE),
        ],
        pkgs,
    );
    assert_eq!(
        confidences(&edges_between(&ext, "b", "b")),
        BTreeSet::from(["INFERRED"])
    );
}

// graphify-rs-02k (B05): a private `use a::Value` in a sibling file is no re-export, so a name
// with no use root in another file of the crate keeps a stub.
#[test]
fn test_private_use_in_a_sibling_file_does_not_bind_across_crates_b05() {
    let pkgs: &[(&str, &str, &[&str])] = &[("a", "a", &[]), ("b", "b", &[])];
    let ext = run_crates(
        &[
            ("a/src/lib.rs", STRUCT_VALUE),
            ("b/src/y.rs", "use a::Value;\n"),
            ("b/src/lib.rs", USE_VALUE),
        ],
        pkgs,
    );
    assert!(edges_between(&ext, "b", "a").is_empty());
}

// D-300.
#[test]
fn test_rust_crate_self_and_super_paths_bind_the_file_level_function() {
    let ext = run(&[
        ("src/lib.rs", "pub mod app;\npub fn root() {}\n"),
        (
            "src/app.rs",
            "pub fn local() {}\n\
             pub fn a() { crate::root(); }\n\
             pub fn b() { self::local(); }\n\
             pub fn c() { super::root(); }\n\
             mod tests { fn d() { super::local(); } fn g() { self::local(); } }\n\
             pub struct Foo;\n\
             impl Foo { fn local(&self) {}\n\
             fn e(&self) { self::local(); } }\n",
        ),
        // A module of a module.
        ("src/app/deep.rs", "pub fn f() { super::super::root(); }\n"),
    ]);
    let from = |l: &str| calls_from(&ext, "src/app.rs", l);
    assert_eq!(from("a()"), ["root()"]);
    assert_eq!(from("b()"), ["local()"]);
    assert_eq!(from("c()"), ["root()"]);
    assert_eq!(from("d()"), ["local()"]);
    assert!(from("g()").is_empty());
    // Not the method `Foo.local()`.
    assert_eq!(from("Foo.e()"), ["local()"]);
    // `app.rs` declares no `mod deep;`: nothing says where the file is mounted.
    assert!(calls_from(&ext, "src/app/deep.rs", "f()").is_empty());
}

// D-300: each layout where the file tree does not say which function the path names.
#[test]
fn test_rust_uncertain_crate_and_super_paths_make_no_edge() {
    let app = (
        "src/app.rs",
        "pub fn a() { crate::root(); super::root(); }\n",
    );
    let f = "pub mod app;\npub fn root() {}\n";
    let cases: [&[(&str, &str)]; 12] = [
        // A `#[path]` inside a macro mounts the caller.
        &[
            ("src/lib.rs", f),
            (
                "src/sys/mod.rs",
                "items! { #[path = \"../app.rs\"] mod a; }\n",
            ),
            app,
        ],
        // `server.rs` is a second crate root (a `[[bin]]` path).
        &[
            ("src/lib.rs", f),
            ("src/server.rs", "mod app;\nfn root() {}\n"),
            app,
        ],
        // `main.rs` mounts the caller through a macro.
        &[
            ("src/lib.rs", f),
            ("src/main.rs", "items! { mod app; }\n"),
            app,
        ],
        // The `#[path]` value holds a `..`.
        &[
            ("src/lib.rs", f),
            ("src/sys/mod.rs", "#[path = \"../sys/../app.rs\"]\nmod a;\n"),
            app,
        ],
        // A `cfg` pair: the file or an inline module.
        &[
            (
                "src/lib.rs",
                "#[cfg(unix)]\npub mod app;\n#[cfg(windows)]\nmod app {}\npub fn root() {}\n",
            ),
            app,
        ],
        // A `cfg` pair: a re-export or a local function.
        &[
            (
                "src/lib.rs",
                "pub mod app;\n#[cfg(unix)]\npub use x::root;\n#[cfg(windows)]\npub fn root() {}\n",
            ),
            app,
        ],
        // `main.rs` mounts `a/b.rs` through an inline module.
        &[
            ("src/lib.rs", "pub mod app;\npub fn root() {}\n"),
            (
                "src/main.rs",
                "mod x { #[path = \"../app.rs\"] mod app; }\n",
            ),
            app,
        ],
        // Both crate roots mount the caller.
        &[("src/lib.rs", f), ("src/main.rs", f), app],
        // The only root that has the function does not mount the caller.
        &[
            ("src/lib.rs", "pub mod app;\n"),
            ("src/main.rs", "fn root() {}\n"),
            app,
        ],
        // The caller is mounted with `#[path]`, so `src/app.rs` is not the child it looks like.
        &[
            ("src/lib.rs", f),
            ("src/other.rs", "#[path = \"app.rs\"]\nmod app2;\n"),
            app,
        ],
        // The same, through `cfg_attr`.
        &[
            (
                "src/lib.rs",
                "#[cfg_attr(unix, path = \"app.rs\")]\nmod sys;\npub mod app;\npub fn root() {}\n",
            ),
            app,
        ],
        // A file under a `#[path]` directory.
        &[
            (
                "src/lib.rs",
                "#[path = \"app.rs\"]\npub mod app;\npub fn root() {}\n",
            ),
            app,
        ],
    ];
    for files in cases {
        let ext = run(files);
        assert!(
            calls_from(&ext, "src/app.rs", "a()").is_empty(),
            "{files:?}"
        );
    }
    // The root the caller is mounted in wins over the other one.
    let ext = run(&[("src/lib.rs", f), ("src/main.rs", "fn root() {}\n"), app]);
    assert_eq!(calls_from(&ext, "src/app.rs", "a()"), ["root()", "root()"]);
    // `mod tests { fn t() }` shares the id of the top-level `t()`: neither draws the edge.
    let ext = run(&[(
        "src/lib.rs",
        "pub fn root() {}\npub fn t() {}\nmod tests { fn t() { super::root(); } }\n",
    )]);
    assert!(calls_from(&ext, "src/lib.rs", "t()").is_empty());
}

// D-300: a `path` argument of another attribute mounts nothing, and a `mod` that only a macro
// declares is still mounted.
#[test]
fn test_rust_macro_tokens_mount_only_what_they_declare() {
    let app = ("src/users/app.rs", "pub fn a() { crate::root(); }\n");
    let users = ("src/users/mod.rs", "pub mod app;\n");
    for lib in [
        "pub mod users;\npub fn root() {}\n\
         #[utoipa::path(get, path = \"/users\")]\npub fn list() {}\n",
        "items! { pub mod users; }\npub fn root() {}\n",
    ] {
        let ext = run(&[("src/lib.rs", lib), users, app]);
        assert_eq!(
            calls_from(&ext, "src/users/app.rs", "a()"),
            ["root()"],
            "{lib}"
        );
    }
    // A quoted `mod app;` in another file does not make this one a second root.
    let lib = "pub mod users;\nmod codegen;\npub fn root() {}\n";
    let quoted = "pub fn g() { quote::quote! { mod users; }; }\n";
    let ext = run(&[("src/lib.rs", lib), ("src/codegen.rs", quoted), users, app]);
    assert_eq!(calls_from(&ext, "src/users/app.rs", "a()"), ["root()"]);
    // `#[path] mod users;` in a macro may mount another file than `users/mod.rs`.
    let lib = "items! { #[path = \"u.rs\"] pub mod users; }\npub fn root() {}\n";
    let ext = run(&[("src/lib.rs", lib), users, app]);
    assert!(calls_from(&ext, "src/users/app.rs", "a()").is_empty());
    let lib = "items! { #[cfg_attr(unix, path = \"users/app.rs\")] mod sys; }\n\
               pub mod users;\npub fn root() {}\n";
    let ext = run(&[("src/lib.rs", lib), users, app]);
    assert!(calls_from(&ext, "src/users/app.rs", "a()").is_empty());
}

const TYPED_DB_SRC: &str = "\
pub trait Repo { fn get(&self) -> u8; }\n\
pub struct Pg;\n\
impl Pg { pub fn own(&self) -> u8 { 1 }\n\
pub fn clone(&self) -> u8 { 2 } }\n\
pub struct Mem;\n\
impl Mem { pub fn own(&self) -> u8 { 3 } }\n";

/// The calls of `f()` in `src/app.rs`, which holds `body`.
fn typed_calls(body: &str) -> Vec<String> {
    let src = format!("use std::sync::Arc;\nuse crate::db::{{Mem, Pg, Repo}};\n{body}\n");
    let ext = run(&[
        ("src/lib.rs", "pub mod db;\npub mod app;\n"),
        ("src/db.rs", TYPED_DB_SRC),
        ("src/app.rs", &src),
    ]);
    calls_from(&ext, "src/app.rs", "f()")
}

// D-301.
#[test]
fn test_rust_typed_params_and_lets_bind_their_method_calls() {
    for (body, want) in [
        ("pub fn f(r: &dyn Repo) { r.get(); }", "Repo.get()"),
        ("pub fn f<R: Repo>(r: &R) { r.get(); }", "Repo.get()"),
        (
            "pub fn f<R>(r: &R) where R: Repo + Send { r.get(); }",
            "Repo.get()",
        ),
        ("pub fn f(r: &impl Repo) { r.get(); }", "Repo.get()"),
        ("pub fn f(p: &Pg) { p.own(); }", "Pg.own()"),
        ("pub fn f(p: &Pg) where Pg: Repo { p.own(); }", "Pg.own()"),
        (
            "pub fn f() { let p: Arc<Pg> = make(); p.own(); }",
            "Pg.own()",
        ),
    ] {
        assert_eq!(typed_calls(body), [want], "{body}");
    }
}

#[test]
fn test_rust_uncertain_receiver_types_make_no_edge() {
    for body in [
        "pub fn f(p: &Pg) { let p = other(); p.own(); }",
        "pub fn f(p: &Pg, o: Option<u8>) { if let Some(p) = o { p.own(); } }",
        "pub fn f(p: &Pg, v: &[u8]) { for p in v { p.own(); } }",
        "pub fn f(p: &Pg, v: &[u8]) { v.iter().map(|p| p.own()); }",
        "pub fn f(p: &Pg, c: C) { let C { p } = c; p.own(); }",
        "pub fn f(p: &Pg) { let p: Mem = make(); p.own(); }",
        "pub fn f(p: Vec<Pg>) { p.own(); }",
        "pub fn f<Pg>(p: Pg) { p.own(); }",
        "pub fn f<R: Repo + Pg>(p: &R) { p.own(); }",
        "use ext::Pg;\npub fn f(p: &Pg) { p.own(); }",
        "pub fn f(p: Arc<Pg>) { p.clone(); }",
    ] {
        let calls = typed_calls(body);
        assert!(
            !calls
                .iter()
                .any(|c| c.starts_with("Pg.") || c.starts_with("Mem.")),
            "{body}: {calls:?}"
        );
    }
}

// D-301: each layout where a `cfg`, a second root or a pointer `impl` hides the real method.
#[test]
fn test_rust_typed_receiver_from_an_uncertain_module_makes_no_edge() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod app;\n");
    let db = ("src/db.rs", TYPED_DB_SRC);
    let app = (
        "src/app.rs",
        "use crate::db::Pg;\npub fn f(p: &Pg) { p.own(); }\n",
    );
    let cases: [&[(&str, &str)]; 6] = [
        // The caller is in a binary of its own: `crate::db` is not `src/db.rs`.
        &[lib, db, ("src/server/app.rs", app.1)],
        // The module is mounted from another file under one `cfg`.
        &[
            (
                "src/lib.rs",
                "#[cfg(windows)]\n#[path = \"mem.rs\"]\npub mod db;\n#[cfg(unix)]\npub mod db;\npub mod app;\n",
            ),
            db,
            app,
        ],
        // The module file re-exports the name under one `cfg`.
        &[
            lib,
            (
                "src/db.rs",
                "#[cfg(unix)]\npub use x::Pg;\n#[cfg(windows)]\npub struct Pg;\nimpl Pg { pub fn own(&self) {} }\n",
            ),
            app,
        ],
        // A chosen import and a glob.
        &[
            lib,
            db,
            (
                "src/app.rs",
                "#[cfg(unix)]\nuse x::*;\n#[cfg(windows)]\nuse crate::db::Pg;\npub fn f(p: &Pg) { p.own(); }\n",
            ),
        ],
        // An import and a declaration of one name.
        &[
            lib,
            db,
            (
                "src/app.rs",
                "#[cfg(unix)]\nuse crate::db::Pg;\n#[cfg(windows)]\npub struct Pg;\nimpl Pg { pub fn own(&self) {} }\npub fn f(p: &Pg) { p.own(); }\n",
            ),
        ],
        // The pointer has the method itself.
        &[
            lib,
            (
                "src/db.rs",
                "pub struct Pg;\nimpl Pg { pub fn own(&self) {} }\npub trait T { fn own(&self); }\nimpl T for Arc<Pg> { fn own(&self) {} }\n",
            ),
            (
                "src/app.rs",
                "use crate::db::Pg;\npub fn f(p: Arc<Pg>) { p.own(); }\n",
            ),
        ],
    ];
    for files in cases {
        let ext = run(files);
        let caller = files.iter().find(|f| f.0.ends_with("app.rs")).unwrap().0;
        let calls = calls_from(&ext, caller, "f()");
        assert!(
            !calls.iter().any(|c| c == "Pg.own()"),
            "{files:?}: {calls:?}"
        );
    }
}

// D-301: two crate roots that mount the same files agree on what `crate::pool` names.
#[test]
fn test_rust_typed_receiver_under_two_crate_roots() {
    let pool = (
        "src/pool.rs",
        "pub struct Conn;\nimpl Conn { pub fn get(&self) {} }\n",
    );
    let app = (
        "src/app.rs",
        "use crate::pool::Conn;\npub fn f(pool: &Conn) { pool.get(); }\n",
    );
    let mods = "mod app;\nmod pool;\n";
    let ext = run(&[("src/lib.rs", mods), ("src/main.rs", mods), pool, app]);
    assert_eq!(calls_from(&ext, "src/app.rs", "f()"), ["Conn.get()"]);
    // `main.rs` has another `pool`: no edge, and no guess by the one `get` of the corpus.
    let main = "mod app;\nmod pool { pub struct Conn; }\n";
    let ext = run(&[("src/lib.rs", mods), ("src/main.rs", main), pool, app]);
    assert!(calls_from(&ext, "src/app.rs", "f()").is_empty());
}

// D-301: only a receiver behind `Arc`, `Rc` or `Box` leaves `clone` to the pointer.
#[test]
fn test_rust_plain_typed_receiver_keeps_its_own_clone() {
    assert_eq!(
        typed_calls("pub fn f(p: &Pg) { p.clone(); }"),
        ["Pg.clone()"]
    );
    let app = "use crate::db::Pg;\npub struct S { p: Pg }\n\
               impl S { pub fn f(&self) { self.p.clone(); } }\n";
    let ext = run(&[
        ("src/lib.rs", "pub mod db;\npub mod app;\n"),
        ("src/db.rs", TYPED_DB_SRC),
        ("src/p.rs", "pub fn clone() {}\n"),
        ("src/app.rs", app),
    ]);
    assert_eq!(calls_from(&ext, "src/app.rs", "S.f()"), ["Pg.clone()"]);
    // An `Arc` in a type argument makes no pointer of the receiver.
    let body = "pub struct Pool<T>(T);\nimpl<T> Pool<T> { pub fn clone(&self) {} }\n\
                pub fn f(p: &Pool<Arc<Pg>>) { p.clone(); }";
    assert_eq!(typed_calls(body), ["Pool.clone()"]);
}

/// The calls of `S.f()` in `src/app.rs`, a struct with the field `store: Pg` that `import` names.
fn use_field_calls(import: &str, files: &[(&str, &str)]) -> Vec<String> {
    let app = format!(
        "{import}\npub struct S {{ store: Pg }}\nimpl S {{ pub fn f(&self) {{ self.store.own(); }} }}\n"
    );
    let mut all = files.to_vec();
    all.push(("src/app.rs", &app));
    calls_from(&run(&all), "src/app.rs", "S.f()")
}

const ROOT_PG: &str = "pub mod app;\npub struct Pg;\nimpl Pg { pub fn own(&self) {} }\n";

// D-302.
#[test]
fn test_rust_field_type_from_a_root_or_nested_use_binds() {
    let nested = [
        ("src/lib.rs", "pub mod db;\npub mod app;\n"),
        ("src/db.rs", TYPED_DB_SRC),
    ];
    for import in ["use crate::{db::{Pg}};", "use crate::{db::{Pg, Mem}};"] {
        assert_eq!(use_field_calls(import, &nested), ["Pg.own()"], "{import}");
    }
    for import in ["use crate::Pg;", "use crate::{Pg};", "use super::Pg;"] {
        let got = use_field_calls(import, &[("src/lib.rs", ROOT_PG)]);
        assert_eq!(got, ["Pg.own()"], "{import}");
    }
}

#[test]
fn test_rust_field_type_from_an_ambiguous_crate_root_makes_no_edge() {
    let other = "pub struct Mem;\nimpl Mem { pub fn own(&self) {} }\n";
    // Both roots mount the caller.
    let both = [
        ("src/lib.rs", ROOT_PG),
        ("src/main.rs", ROOT_PG),
        ("src/o.rs", other),
    ];
    assert!(use_field_calls("use crate::Pg;", &both).is_empty());
    // `main.rs` mounts the caller and has a `db` of its own: `src/db.rs` is the library's.
    let split = [
        ("src/lib.rs", "pub mod db;\n"),
        ("src/main.rs", "mod app;\nmod db { pub struct Pg; }\n"),
        ("src/db.rs", TYPED_DB_SRC),
    ];
    assert!(use_field_calls("use crate::db::Pg;", &split).is_empty());
}

/// The calls of `go()` in `src/app.rs`, with `files` beside it.
fn go_calls(app: &str, files: &[(&str, &str)]) -> Vec<String> {
    let mut all = files.to_vec();
    all.push(("src/app.rs", app));
    calls_from(&run(&all), "src/app.rs", "go()")
}

// D-410.
#[test]
fn test_rust_method_that_rustc_may_not_pick_makes_no_edge() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod app;\npub mod extra;\n");
    let call = "use crate::db::Pg;\nfn go(p: &Pg) { p.m(); }\n";
    let tr = "pub struct Pg;\npub trait Tr { fn m(&self); }\n";
    let deref = "pub struct Pg;\nimpl std::ops::Deref for Pg { type Target = u8; }\n";
    for db in [
        format!("{deref}impl Pg {{ fn m() {{}} }}\n"),
        format!("{deref}impl Pg {{ fn m(&self) {{}} }}\n"),
        "pub struct Pg;\nimpl Pg { fn m(&self) {} }\n".to_string(),
    ] {
        let got = go_calls(call, &[lib, ("src/db.rs", &db)]);
        assert!(got.is_empty(), "{db}: {got:?}");
    }
    // Another file's `impl` can come first: inherent before a trait, a trait of another `self`
    // before an inherent, and of two traits either.
    for (db, extra) in [
        (
            "pub struct Pg;\nimpl Pg { pub fn m(&mut self) {} }\n".to_string(),
            "use crate::db::Pg;\nimpl Tr for Pg { fn m(&self) {} }\n",
        ),
        (
            format!("{tr}impl Tr for Pg {{ fn m(&self) {{}} }}\n"),
            "use crate::db::Pg;\nimpl Other for Pg { fn m(&self) {} }\n",
        ),
    ] {
        let got = go_calls(call, &[lib, ("src/db.rs", &db), ("src/extra.rs", extra)]);
        assert!(got.is_empty(), "{db}{extra}: {got:?}");
    }
    // An inherent method of another file comes before the trait's (D-414 binds it).
    let db = format!("{tr}impl Tr for Pg {{ fn m(&self) {{}} }}\n");
    let extra = "use crate::db::Pg;\nimpl Pg { pub fn m(&self) {} }\n";
    let app = ("src/app.rs", call);
    let files = [lib, ("src/db.rs", &db), ("src/extra.rs", extra), app];
    assert_eq!(call_files(&files, "go()"), ["src/extra.rs"]);
    // `impl Tr for x::Pg` beside a `Pg` of the file is another type's.
    let db = format!("{tr}impl Tr for x::Pg {{ fn m(&self) {{}} }}\n");
    assert!(go_calls(call, &[lib, ("src/db.rs", &db)]).is_empty());
    // What `rustc` does pick still binds.
    for db in [
        format!("{deref}impl Pg {{ pub fn m(&self) {{}} }}\n"),
        format!("{tr}impl Pg {{ fn m(&self) {{}} }}\nimpl Tr for Pg {{ fn m(&self) {{}} }}\n"),
        format!("{tr}impl Tr for Pg {{ fn m(&self) {{}} }}\n"),
        format!("{tr}impl Pg {{ fn m(&mut self) {{}} }}\nimpl Tr for Pg {{ fn m(&self) {{}} }}\n"),
        "pub struct Pg;\nmod a { impl super::Pg { pub fn m(&self) {} } }\n".to_string(),
        "pub struct Pg;\nimpl crate::db::Pg { pub fn m(&self) {} }\n".to_string(),
    ] {
        assert_eq!(
            go_calls(call, &[lib, ("src/db.rs", &db)]),
            ["Pg.m()"],
            "{db}"
        );
    }
}

#[test]
fn test_rust_rebound_receiver_and_pointer_method_make_no_edge() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod app;\n");
    let db = (
        "src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn m(&self) {} pub fn clone(&self) {} }\n",
    );
    for body in [
        "bind!(p, q); p.m();",
        "let r#p = q; p.m();",
        "const p: u8 = 0; p.m();",
    ] {
        let app = format!("use crate::db::Pg;\nfn go(p: &Pg, q: u8) {{ {body} }}\n");
        assert!(go_calls(&app, &[lib, db]).is_empty(), "{body}");
    }
    // A macro that only reads the receiver, or a field of its name, binds nothing.
    for body in [
        "println!(\"{}\", 1); p.m();",
        "if matches!(p.kind(), 1) { p.m(); }",
        "p.m(); json!({\"id\": q.p});",
        "p.m(); log_it!(p.id);",
    ] {
        let app = format!("use crate::db::Pg;\nfn go(p: &Pg, q: Q) {{ {body} }}\n");
        assert_eq!(go_calls(&app, &[lib, db]), ["Pg.m()"], "{body}");
    }
    let app = "use crate::db::Pg;\nfn go(db: std::sync::Arc<Pg>) { db.clone(); }\n";
    assert!(go_calls(app, &[lib, db]).is_empty());
}

#[test]
fn test_rust_two_crate_roots_and_a_lib_directory_bind_by_their_own_tree() {
    // `main.rs` has a `pool` of its own: the qualifier does not say `src/pool.rs`.
    let files = [
        ("src/lib.rs", "mod pool;\nmod app;\n"),
        (
            "src/main.rs",
            "mod app;\nmod pool { pub struct Conn; impl Conn { pub fn open() {} } }\n",
        ),
        (
            "src/pool.rs",
            "pub struct Conn; impl Conn { pub fn open() {} pub fn ping(&self) {} }\n",
        ),
    ];
    for app in [
        "use crate::pool::Conn;\nfn go() { Conn::open(); }\n",
        "fn go(pool: &crate::pool::Conn) { pool.ping(); }\n",
    ] {
        assert!(go_calls(app, &files).is_empty(), "{app}");
    }
    // `[lib] path = "src/lib/lib.rs"`: `crate::db` is `src/lib/db.rs`.
    let got = run(&[
        ("src/lib/lib.rs", "pub mod db;\npub mod app;\n"),
        (
            "src/lib/db.rs",
            "pub struct Pg;\nimpl Pg { pub fn m(&self) {} }\n",
        ),
        (
            "src/db.rs",
            "pub struct Pg;\nimpl Pg { pub fn m(&self) {} }\n",
        ),
        (
            "src/lib/app.rs",
            "use crate::db::Pg;\nfn go(p: &Pg) { p.m(); }\n",
        ),
    ]);
    let callee: Vec<&str> = got
        .edges
        .iter()
        .filter(|e| e.relation == Relation::CALLS)
        .map(|e| e.target.as_str())
        .collect();
    assert_eq!(callee, ["src_lib_db_rs_pg_m"]);
}

// D-411.
#[test]
fn test_rust_type_through_an_alias_a_glob_or_a_reexport_binds() {
    let lib = (
        "src/lib.rs",
        "pub mod db;\npub mod app;\npub mod store;\npub mod prelude;\n",
    );
    let db = (
        "src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn m(&self) {} }\n",
    );
    let store = ("src/store/mod.rs", "mod pg;\npub use pg::Pg as Store;\n");
    let pg = (
        "src/store/pg.rs",
        "pub struct Pg;\nimpl Pg { pub fn m(&self) {} }\n",
    );
    let prelude = ("src/prelude.rs", "pub use crate::db::*;\n");
    let files = [lib, db, store, pg, prelude];
    for (import, ty, file) in [
        ("use crate::db::Pg as Db;", "Db", "src/db.rs"),
        (
            "use crate::{db::{Pg as Db}};",
            "std::sync::Arc<Db>",
            "src/db.rs",
        ),
        ("use crate::db::*;", "Pg", "src/db.rs"),
        ("use crate::db::*;\nuse other::*;", "Pg", "src/db.rs"),
        ("use crate::prelude::*;", "Pg", "src/db.rs"),
        ("use crate::store::Store;", "Store", "src/store/pg.rs"),
        ("use crate::store::*;", "Store", "src/store/pg.rs"),
    ] {
        let ty = if ty.starts_with("std") {
            "std::sync::Arc<Db>"
        } else {
            ty
        };
        for body in [
            format!("fn go(p: &{ty}) {{ p.m(); }}"),
            format!("struct S {{ p: {ty} }}\nimpl S {{ fn go(&self) {{ self.p.m(); }} }}"),
        ] {
            let mut all = files.to_vec();
            let app = format!("{import}\n{body}\n");
            all.push(("src/app.rs", &app));
            let ext = run(&all);
            let got: Vec<&str> = ext
                .edges
                .iter()
                .filter(|e| e.relation == Relation::CALLS)
                .filter_map(|e| ext.nodes.iter().find(|n| n.id == e.target))
                .map(|n| n.source_file.as_str())
                .collect();
            assert_eq!(got, [file], "{app}");
        }
    }
}

#[test]
fn test_rust_type_through_an_uncertain_glob_or_reexport_makes_no_edge() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod app;\npub mod two;\n");
    let pg = "pub struct Pg;\nimpl Pg { pub fn m(&self) {} }\n";
    let private = "struct Pg;\nimpl Pg { pub fn m(&self) {} }\n";
    for (import, db) in [
        // Private: the glob does not bring it.
        ("use crate::db::*;", private.to_string()),
        // Two globs give two types.
        ("use crate::db::*;\nuse crate::two::*;", pg.to_string()),
        // A `cfg` chooses.
        ("#[cfg(test)]\nuse crate::db::*;", pg.to_string()),
        ("use crate::db::*;\nmake!();", pg.to_string()),
        // Named from outside the crate.
        ("use crate::db::*;\nuse sqlx::Pg;", pg.to_string()),
        (
            "use crate::db::Pg;",
            format!("pub use sqlx::*;\n#[cfg(test)]\n{pg}"),
        ),
        ("use crate::db::Pg;", "pub use sqlx::Pg;\n".to_string()),
        (
            "use crate::db::Pg;",
            "#[cfg(test)]\npub use crate::two::Pg;\n#[cfg(not(test))]\npub use sqlx::Pg;\n"
                .to_string(),
        ),
        ("use crate::db::Pg as Db;\nstruct Db;", pg.to_string()),
        // A macro beside a glob can declare the name.
        (
            "use crate::db::Pg;",
            "pub use crate::two::*;\ndef!(Pg);\n".to_string(),
        ),
        // A `use` of the name comes before a glob, also one the asker may not see.
        (
            "use crate::db::Pg;",
            "pub use crate::two::*;\npub(super) use sqlx::Pg;\n".to_string(),
        ),
        // One glob that leaves the answer open cancels the other.
        (
            "use crate::two::*;\nuse crate::db::*;",
            "#[cfg(windows)]\npub use sqlx::Pg;\n".to_string(),
        ),
    ] {
        let ty = if import.contains("as Db") { "Db" } else { "Pg" };
        let app = format!("{import}\nfn go(p: &{ty}) {{ p.m(); }}\n");
        let got = go_calls(&app, &[lib, ("src/db.rs", &db), ("src/two.rs", pg)]);
        assert!(got.is_empty(), "{import} {db}: {got:?}");
    }
}

/// The files of the methods that `go()` calls.
fn files_go_calls(files: &[(&str, &str)]) -> Vec<String> {
    let ext = run(files);
    let node = |id: &str| ext.nodes.iter().find(|n| n.id == id).unwrap();
    ext.edges
        .iter()
        .filter(|e| e.relation == Relation::CALLS && node(&e.source).label == "go()")
        .map(|e| node(&e.target))
        .filter(|n| n.label.contains('.'))
        .map(|n| n.source_file.to_string())
        .collect()
}

#[test]
fn test_rust_cfg_attr_and_std_markers_keep_the_type_of_a_glob() {
    let lib = "mod types;\npub mod repo;\npub mod util;\npub mod app;\npub use types::*;\n";
    let repo = ("src/repo.rs", "pub trait Repo { fn fetch(&self) {} }\n");
    let util = ("src/util.rs", "pub fn help() {}\n");
    for attr in [
        "#[cfg_attr(feature = \"s\", derive(Debug))]",
        "#[cfg_attr(docsrs, doc(cfg(feature = \"s\")))]",
    ] {
        let lib = format!(
            "{lib}{attr}\npub struct Config;\nimpl Config {{ pub fn check(&self) {{}} }}\n"
        );
        let app = (
            "src/app.rs",
            "use crate::Config;\nfn go(c: &Config) { c.check(); }\n",
        );
        let files = [("src/lib.rs", lib.as_str()), repo, util, app];
        assert_eq!(files_go_calls(&files), ["src/lib.rs"], "{attr}");
    }
    for go in [
        "fn go<R: Repo + Unpin>(r: R) { r.fetch(); }",
        "fn go<R>(r: R) where R: Repo + Any + Serialize { r.fetch(); }",
        "fn go(r: Box<dyn Repo + Unpin>) { r.fetch(); }",
    ] {
        let app = format!("use crate::repo::Repo;\nuse crate::util::*;\n{go}\n");
        let files = [("src/lib.rs", lib), repo, util, ("src/app.rs", &app)];
        assert_eq!(files_go_calls(&files), ["src/repo.rs"], "{go}");
    }
}

#[test]
fn test_rust_block_use_shadows_the_glob_of_the_file() {
    let lib = (
        "src/lib.rs",
        "pub mod config;\npub mod proto;\npub mod app;\n",
    );
    let config = (
        "src/config.rs",
        "pub struct Config;\nimpl Config { pub fn check(&self) {} }\n",
    );
    let proto = (
        "src/proto.rs",
        "pub struct Config;\nimpl Config { pub fn check(&self) {} }\n",
    );
    for go in [
        "fn go() { use crate::proto::Config; let c: Config = make(); c.check(); }",
        "fn go() { use crate::proto::*; let c: Config = make(); c.check(); }",
        "fn go() { use crate::proto::Config; { let c: &Config = make(); c.check(); } }",
        "fn go() { let c: Config = make(); use crate::proto::Config; c.check(); }",
        "mod inner { use crate::config::*; fn f() {} }\nfn go() { use crate::proto::Config; let c: Config = make(); c.check(); }",
    ] {
        let app = format!("use crate::config::*;\n{go}\n");
        let got = files_go_calls(&[lib, config, proto, ("src/app.rs", &app)]);
        assert!(!got.contains(&"src/config.rs".to_string()), "{go}: {got:?}");
    }
    let app = "use crate::config::*;\nfn go(c: &Config) { c.check(); }\n";
    let files = [lib, config, proto, ("src/app.rs", app)];
    assert_eq!(files_go_calls(&files), ["src/config.rs"]);
}

#[test]
fn test_rust_marker_alone_cfg_spellings_and_cfg_on_a_macro() {
    let repo = (
        "src/repo.rs",
        "pub trait Any { fn fetch(&self) {} }\npub trait Repo { fn fetch(&mut self) {} }\npub trait Error { fn fetch(&self) {} }\n",
    );
    let lib = ("src/lib.rs", "pub mod repo;\npub mod app;\n");
    let go = |g: &str| {
        let app = format!("use crate::repo::*;\n{g}\n");
        files_go_calls(&[lib, repo, ("src/app.rs", &app)])
    };
    assert_eq!(go("fn go<R: Any>(r: &R) { r.fetch(); }"), ["src/repo.rs"]);

    let lib = "mod types;\npub mod app;\npub use types::*;\n#[cfg(unix)]\nthread_local! { static K: u8 = 1 }\npub struct Config;\nimpl Config { pub fn check(&self) {} }\n";
    let app = (
        "src/app.rs",
        "use crate::Config;\nfn go(c: &Config) { c.check(); }\n",
    );
    let types = ("src/types.rs", "pub struct Z;\n");
    assert_eq!(
        files_go_calls(&[("src/lib.rs", lib), types, app]),
        ["src/lib.rs"]
    );
    for attr in [
        "#[cfg (unix)]",
        "# [ cfg(unix) ]",
        "#[cfg_attr(all(), /* a */ cfg (unix))]",
    ] {
        let lib = format!(
            "mod types;\npub mod app;\npub use types::*;\n{attr}\npub struct Config;\nimpl Config {{ pub fn check(&self) {{}} }}\n"
        );
        let files = [("src/lib.rs", lib.as_str()), types, app];
        assert!(files_go_calls(&files).is_empty(), "{attr}");
    }
}

/// The source files of what the calls of `caller` reach.
fn call_files(files: &[(&str, &str)], caller: &str) -> Vec<String> {
    let ext = run(files);
    let node = |id: &str| ext.nodes.iter().find(|n| n.id == id).unwrap();
    ext.edges
        .iter()
        .filter(|e| e.relation == Relation::CALLS && node(&e.source).label == caller)
        .map(|e| node(&e.target).source_file.to_string())
        .collect()
}

// D-414.
#[test]
fn test_rust_impl_in_another_file_than_its_type_binds() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod svc;\npub mod app;\n");
    let db = (
        "src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn get(&self) {} }\n",
    );
    let svc = (
        "src/svc/mod.rs",
        "pub mod ops;\nuse crate::db::Pg;\npub struct Service { db: Pg }\n",
    );
    for import in [
        "use super::Service;",
        "use super::*;",
        "use crate::svc::Service;",
    ] {
        let ops = format!("{import}\nimpl Service {{ pub fn run(&self) {{ self.db.get(); }} }}\n");
        let files = [
            lib,
            db,
            svc,
            ("src/svc/ops.rs", ops.as_str()),
            (
                "src/app.rs",
                "use crate::svc::Service;\nfn go(s: &Service) { s.run(); }\n",
            ),
        ];
        assert_eq!(
            call_files(&files, "Service.run()"),
            ["src/db.rs"],
            "{import}"
        );
        assert_eq!(call_files(&files, "go()"), ["src/svc/ops.rs"], "{import}");
    }
}

#[test]
fn test_rust_method_that_two_files_give_a_type_makes_no_edge() {
    let files = [
        (
            "src/lib.rs",
            "pub mod db;\npub mod a;\npub mod b;\npub mod app;\n",
        ),
        ("src/db.rs", "pub struct Pg;\n"),
        (
            "src/a.rs",
            "use crate::db::Pg;\npub trait A { fn get(&self); }\nimpl A for Pg { fn get(&self) {} }\n",
        ),
        (
            "src/b.rs",
            "use crate::db::Pg;\npub trait B { fn get(&self); }\nimpl B for Pg { fn get(&self) {} }\n",
        ),
        (
            "src/app.rs",
            "use crate::db::Pg;\nfn go(p: &Pg) { p.get(); }\n",
        ),
    ];
    assert!(call_files(&files, "go()").is_empty());
}

#[test]
fn test_rust_outside_impl_that_rustc_would_not_pick_makes_no_edge() {
    let lib = (
        "src/lib.rs",
        "pub mod db;\npub mod a;\n#[cfg(test)]\npub mod fake;\npub mod app;\n",
    );
    let db = ("src/db.rs", "pub struct Pg;\n");
    let call = "use crate::db::Pg;\nuse crate::a::A;\nfn go(p: &Pg) { p.m(); }\n";
    let head = "use crate::db::Pg;\npub trait B { fn m(&self); }\n";
    for (a, fake) in [
        // The trait is not in scope at the caller.
        (format!("pub trait A {{}}\n{head}impl B for Pg {{ fn m(&self) {{}} }}\n"), String::new()),
        // Another type's: a slice, a type argument, a `cfg`.
        ("use crate::db::Pg;\npub trait A { fn m(&self) {} }\nimpl A for [Pg] { fn m(&self) {} }\n".to_string(), String::new()),
        ("use crate::db::Pg;\npub trait A { fn m(&self) {} }\nimpl Pg<u8> { pub fn m(&self) {} }\n".to_string(), String::new()),
        ("pub trait A { fn m(&self); }\n".to_string(), "use crate::db::Pg;\nimpl crate::a::A for Pg { fn m(&self) {} }\n".to_string()),
        // A `pub(super)` method is not seen from `src/app.rs`'s sibling directory.
        ("pub trait A {}\n".to_string(), String::new()),
    ] {
        let got = go_calls(call, &[lib, db, ("src/a.rs", &a), ("src/fake.rs", &fake)]);
        assert!(got.is_empty(), "{a}{fake}: {got:?}");
    }
    // The inherent one comes before a trait's of the same `self`.
    let files = [
        lib,
        (
            "src/db.rs",
            "pub struct Pg;\nimpl Pg { pub fn m(&self) {} }\n",
        ),
        (
            "src/a.rs",
            "use crate::db::Pg;\npub trait A { fn m(&self); }\nimpl A for Pg { fn m(&self) {} }\n",
        ),
        ("src/app.rs", call),
    ];
    assert_eq!(call_files(&files, "go()"), ["src/db.rs"]);
}

#[test]
fn test_rust_pub_super_method_of_an_outside_type_is_seen_in_the_parent_module() {
    let s = "pub struct Store;\nimpl Store { pub(super) fn load(&self) {} }\n";
    let used = "use self::store::Store;\npub struct S { store: Store }\nimpl S { pub fn run(&self) { self.store.load(); } }\n";
    for (lib, store, parent) in [
        ("mod a;\n", "src/a/store.rs", "src/a.rs"),
        ("mod a;\n", "src/a/store/mod.rs", "src/a/mod.rs"),
    ] {
        let parent_text = format!("mod store;\n{used}");
        let files = [("src/lib.rs", lib), (store, s), (parent, &parent_text)];
        assert_eq!(call_files(&files, "S.run()"), [store], "{store}");
    }
    let files = [
        ("src/lib.rs", "mod store;\nmod app;\n"),
        (
            "src/store/mod.rs",
            &s.replace("pub(super)", "pub(in crate)"),
        ),
        (
            "src/app.rs",
            "use crate::store::Store;\nfn go(s: &Store) { s.load(); }\n",
        ),
    ];
    assert_eq!(call_files(&files, "go()"), ["src/store/mod.rs"]);
}

#[test]
fn test_rust_glob_out_of_the_crate_brings_no_trait_and_cfg_attr_keeps_an_impl() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod b;\npub mod app;\n");
    let db = (
        "src/db.rs",
        "pub trait A { fn describe(&self) {} }\npub struct Pg;\nimpl A for Pg {}\n",
    );
    let b = "use crate::db::Pg;\npub trait B { fn describe(&self); }\nimpl B for Pg { fn describe(&self) {} }\n";
    let app =
        "use std::io::prelude::*;\nuse crate::db::{A, Pg};\nfn go(p: &Pg) { p.describe(); }\n";
    let got = call_files(&[lib, db, ("src/b.rs", b), ("src/app.rs", app)], "go()");
    assert!(!got.contains(&"src/b.rs".to_string()), "{got:?}");

    let db = ("src/db.rs", "pub struct Pg;\n");
    let b = "use crate::db::Pg;\n#[cfg_attr(feature = \"s\", allow(dead_code))]\nimpl Pg { pub fn get(&self) {} }\n";
    let app = "use crate::db::Pg;\nfn go(p: &Pg) { p.get(); }\n";
    let files = [lib, db, ("src/b.rs", b), ("src/app.rs", app)];
    assert_eq!(call_files(&files, "go()"), ["src/b.rs"]);
}

#[test]
fn test_rust_a_namesake_trait_or_a_glob_without_the_trait_brings_no_outside_method() {
    let lib = (
        "src/lib.rs",
        "pub mod db;\npub mod b;\npub mod util;\npub mod app;\n",
    );
    let db = ("src/db.rs", "pub struct Pg;\n");
    let b = (
        "src/b.rs",
        "use crate::db::Pg;\npub trait Ext { fn describe(&self) {} }\nimpl Ext for Pg { fn describe(&self) {} }\n",
    );
    let util = ("src/util.rs", "pub trait Ext { fn describe(&self) {} }\n");
    let go = |uses: &str| {
        let app = format!("use crate::db::Pg;\n{uses}\nfn go(p: &Pg) {{ p.describe(); }}\n");
        call_files(&[lib, db, b, util, ("src/app.rs", &app)], "go()")
    };
    for uses in [
        "trait Ext { fn describe(&self) {} }",
        "use crate::util::Ext;",
        "use std::io::Ext;",
        "use crate::util::*;",
    ] {
        assert!(!go(uses).contains(&"src/b.rs".to_string()), "{uses}");
    }
    for uses in [
        "use crate::b::Ext;",
        "use crate::b::Ext as E;",
        "use crate::b::*;",
    ] {
        assert_eq!(go(uses), ["src/b.rs"], "{uses}");
    }
}

#[test]
fn test_rust_cfg_on_a_method_and_narrow_visibility_make_no_outside_edge() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod b;\npub mod app;\n");
    let db = ("src/db.rs", "pub struct Pg;\n");
    let app = (
        "src/app.rs",
        "use crate::db::Pg;\nfn go(p: &Pg) { p.get(); }\n",
    );
    let call = |b: &str| {
        let b = format!("use crate::db::Pg;\n{b}\n");
        call_files(&[lib, db, ("src/b.rs", &b), app], "go()")
    };
    for b in [
        "impl Pg { #[cfg(unix)] pub fn get(&self) {} }",
        "impl Pg { pub(in self) fn get(&self) {} }",
        "mod m { use super::Pg; impl Pg { pub(super) fn get(&self) {} } }",
    ] {
        assert!(call(b).is_empty(), "{b}");
    }
    for b in [
        "impl Pg { #[inline] pub fn get(&self) {} }",
        "impl Pg { pub ( crate ) fn get(&self) {} }",
        "impl Pg { pub(in crate) fn get(&self) {} }",
    ] {
        assert_eq!(call(b), ["src/b.rs"], "{b}");
    }
}

#[test]
fn test_rust_outside_impl_beside_a_cfg_const_two_underscores_and_inline_traits() {
    let lib = (
        "src/lib.rs",
        "pub mod db;\npub mod b;\npub mod util;\npub mod app;\n",
    );
    let db = ("src/db.rs", "pub struct Pg;\n");
    let util = (
        "src/util.rs",
        "pub trait A {}\npub trait Ext {}\npub mod v1 { pub trait Ext { fn get(&self) {} } }\npub mod v2 { pub trait Ext { fn get(&self) {} } }\n",
    );
    let go = |b: &str, uses: &str| {
        let b = format!("use crate::db::Pg;\n{b}\n");
        let app = format!("use crate::db::Pg;\n{uses}\nfn go(p: &Pg) {{ p.get(); }}\n");
        call_files(
            &[lib, db, util, ("src/b.rs", &b), ("src/app.rs", &app)],
            "go()",
        )
    };
    let cfg_const = "impl Pg { #[cfg(unix)] pub const A: u8 = 1; pub fn get(&self) {} }";
    assert_eq!(go(cfg_const, ""), ["src/b.rs"]);
    let ext = "pub trait Ext { fn get(&self); }\nimpl Ext for Pg { fn get(&self) {} }";
    let two = "use crate::util::A as _;\nuse crate::b::Ext as _;";
    assert_eq!(go(ext, two), ["src/b.rs"]);
    let v1 = "use crate::util::v1::Ext;\nimpl Ext for Pg { fn get(&self) {} }";
    assert!(go(v1, "use crate::util::v2::Ext;").is_empty());
}

// D-415.
#[test]
fn test_rust_field_of_a_type_parameter_binds_to_its_one_bound() {
    for (imp, want) in [
        ("impl<R: Repo> S<R>", vec!["Repo.get()"]),
        (
            "impl<T: Repo + Clone + Send + 'static> S<T>",
            vec!["Repo.get()"],
        ),
        ("impl<R> S<R> where R: Repo", vec!["Repo.get()"]),
        ("impl S<Pg>", vec!["Pg.get()"]),
        ("impl S<std::sync::Arc<Pg>>", vec!["Pg.get()"]),
        // A second trait that may have the method, no bound, and a parameter named as a type.
        ("impl<R: Repo + Write> S<R>", vec![]),
        ("impl<R> S<R>", vec![]),
        ("impl<Pg> S<Pg>", vec![]),
    ] {
        let src = format!(
            "use std::io::Write;\npub trait Repo {{ fn get(&self); }}\npub struct Pg;\nimpl Pg {{ pub fn get(&self) {{}} }}\n\
             pub struct S<R> {{ repo: R }}\n{imp} {{ pub fn f(&self) {{ self.repo.get(); }} }}\n"
        );
        let ext = run(&[
            ("src/lib.rs", &src),
            (
                "src/repo.rs",
                "pub struct PgRepo;\nimpl PgRepo { pub fn get(&self) {} }\n",
            ),
        ]);
        assert_eq!(calls_from(&ext, "src/lib.rs", "S.f()"), want, "{imp}");
    }
}

// D-416.
#[test]
fn test_rust_field_behind_a_lock_or_an_option_binds_past_it() {
    for (uses, ty, chain, hit) in [
        (
            "use std::sync::Mutex;",
            "Mutex<Pg>",
            "lock().unwrap()",
            true,
        ),
        (
            "use std::sync::{Arc, Mutex};",
            "Arc<Mutex<Pg>>",
            "lock().expect(\"p\")",
            true,
        ),
        ("use parking_lot::RwLock;", "RwLock<Pg>", "read()", true),
        ("use tokio::sync::Mutex;", "Mutex<Pg>", "lock().await", true),
        ("", "std::sync::RwLock<Pg>", "write()?", true),
        ("", "Option<Pg>", "as_ref().unwrap()", true),
        (
            "use std::sync::Mutex;",
            "Mutex<Option<Pg>>",
            "lock().unwrap().as_mut()?",
            true,
        ),
        // Not the chain of that lock, a layer left, or not surely that lock.
        ("use std::sync::Mutex;", "Mutex<Pg>", "lock()", false),
        (
            "use std::sync::Mutex;",
            "Mutex<Option<Pg>>",
            "lock().unwrap()",
            false,
        ),
        (
            "use crate::own::Mutex;",
            "Mutex<Pg>",
            "lock().unwrap()",
            false,
        ),
        ("", "Mutex<Pg>", "lock().unwrap()", false),
        ("", "Option<Pg>", "iter().next().unwrap()", false),
    ] {
        let src = format!(
            "{uses}\npub struct Pg;\nimpl Pg {{ pub fn get(&self) {{}} }}\n\
             pub struct S {{ db: {ty} }}\nimpl S {{ pub async fn f(&self) {{ self.db.{chain}.get(); }} }}\n"
        );
        let ext = run(&[("src/lib.rs", &src)]);
        let got = calls_from(&ext, "src/lib.rs", "S.f()");
        assert_eq!(
            got.contains(&"Pg.get()".to_string()),
            hit,
            "{ty} {chain}: {got:?}"
        );
    }
}

#[test]
fn test_rust_pointer_comment_cfg_and_guard_keep_their_meaning() {
    let head = "use std::sync::{Arc, Mutex, RwLock};\npub trait Repo { fn get(&self); }\npub trait Cache { fn get(&self); }\n\
                pub struct Pg;\nimpl Pg { pub fn get(&self) {} pub fn clone(&self) {} pub fn to_string(&self) {} }\n";
    for (rest, want) in [
        (
            "pub struct S { db: RwLock<Arc<Pg>> }\nimpl S { pub fn f(&self) { self.db.read().unwrap().clone(); } }",
            vec![],
        ),
        (
            "pub struct S { db: Option<Arc<Pg>> }\nimpl S { pub fn f(&self) { self.db.as_ref().unwrap().clone(); } }",
            vec![],
        ),
        (
            "pub struct S<R> { db: Arc<R> }\nimpl S<Pg> { pub fn f(&self) { self.db.clone(); } }",
            vec![],
        ),
        (
            "pub struct S { db: Mutex<Pg> }\nimpl S { pub fn f(&self) { self.db.lock().unwrap().to_string(); } }",
            vec![],
        ),
        (
            "pub struct S { #[cfg(unix)] db: Mutex<Pg>, #[cfg(windows)] db: Mutex<Mem> }\nimpl S { pub fn f(&self) { self.db.lock().unwrap().get(); } }",
            vec![],
        ),
        (
            "pub struct S<\n// one\nR, C> { r: R, c: C }\nimpl<R: Repo /* x */ + Send, C: Cache> S<R, C> { pub fn f(&self) { self.r.get(); } }",
            vec!["Repo.get()"],
        ),
        (
            "pub struct S<R> { r: R }\nimpl<R: Repo + Ord> S<R> { pub fn f(&self) { self.r.get(); } }",
            vec![],
        ),
        (
            "pub struct S<R> { r: R }\nimpl<R: Repo + Hash + Fn(u8)> S<R> { pub fn f(&self) { self.r.get(); } }",
            vec!["Repo.get()"],
        ),
    ] {
        let ext = run(&[("src/lib.rs", &format!("{head}{rest}\n"))]);
        assert_eq!(calls_from(&ext, "src/lib.rs", "S.f()"), want, "{rest}");
    }
}

#[test]
fn test_rust_a_bound_named_like_a_std_one_is_not_skipped() {
    let repo = (
        "src/repo.rs",
        "pub trait Repo { fn fetch(&mut self) {} }\npub trait Error { fn fetch(&self) {} }\npub trait Debug { fn fetch(&self) {} }\n",
    );
    let lib = ("src/lib.rs", "pub mod repo;\npub mod app;\n");
    for go in [
        "use crate::repo::*;\nfn go<R: Repo + Error>(r: R) { r.fetch(); }",
        "use crate::repo::{self, Repo};\nfn go<R: Repo + repo::Debug>(r: R) { r.fetch(); }",
        "use crate::repo::{self, Repo};\nfn go(r: impl Repo + repo::Debug) { r.fetch(); }",
    ] {
        let app = format!("{go}\n");
        let got = call_files(&[lib, repo, ("src/app.rs", &app)], "go()");
        assert!(got.is_empty(), "{go}: {got:?}");
    }
    let app =
        "use crate::repo::Repo;\nfn go(r: Box<dyn Repo + Send + std::fmt::Debug>) { r.fetch(); }\n";
    assert_eq!(
        call_files(&[lib, repo, ("src/app.rs", app)], "go()"),
        ["src/repo.rs"]
    );
}

#[test]
fn test_rust_higher_ranked_marker_keeps_the_trait() {
    let lib = ("src/lib.rs", "pub mod repo;\npub mod app;\n");
    let repo = ("src/repo.rs", "pub trait Repo { fn fetch(&self) {} }\n");
    let app = "use crate::repo::Repo;\nfn go(r: impl Repo + for<'a> Fn(&'a str)) { r.fetch(); }\n";
    assert_eq!(
        call_files(&[lib, repo, ("src/app.rs", app)], "go()"),
        ["src/repo.rs"]
    );
}

// D-412 (#663): a receiver of a written type takes no method by name.
#[test]
fn test_rust_receiver_of_a_written_type_takes_no_method_by_name() {
    let lib = (
        "src/lib.rs",
        "pub mod db;\npub mod cache;\npub mod errs;\npub mod app;\n",
    );
    let db = ("src/db.rs", "pub struct Pg;\n");
    let lru = (
        "src/cache.rs",
        "pub struct Lru;\nimpl Lru { pub fn get(&self) {} pub fn clone(&self) {} }\n",
    );
    let errs = ("src/errs.rs", "pub trait Repo { fn code(&self) {} }\n");
    for app in [
        "use std::collections::HashMap;\npub struct S { cache: HashMap<u8, u8> }\nimpl S { pub fn go(&self) { self.cache.get(); } }\npub fn go() {}\n",
        "fn go(cache: sqlx::PgPool) { cache.get(); }\n",
        "fn go() { let cache: Option<u8> = None; cache.get(); }\n",
        "fn go(cache: &[u8]) { cache.get(); }\n",
        "use crate::db::Pg;\nfn go(cache: &Pg) { cache.clone(); }\n",
        "use crate::errs::Repo;\nfn go<R: Repo>(cache: &R) { cache.get(); }\n",
        "type Store = sqlx::PgPool;\nfn go(cache: &Store) { cache.get(); }\n",
    ] {
        let files = [lib, db, lru, errs, ("src/app.rs", app)];
        for caller in ["go()", "S.go()"] {
            let got = call_files(&files, caller);
            assert!(!got.contains(&"src/cache.rs".to_string()), "{app}: {got:?}");
        }
    }
    // No written type: the name still binds.
    let app = "fn go() { let cache = make(); cache.get(); }\n";
    let files = [lib, db, lru, errs, ("src/app.rs", app)];
    assert_eq!(call_files(&files, "go()"), ["src/cache.rs"]);
}

// D-412 (#663): a default method of a trait of the type comes before a `&mut self` one.
#[test]
fn test_rust_trait_default_that_comes_first_makes_no_edge() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod b;\npub mod app;\n");
    let db = (
        "src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn m(&mut self) {} }\n",
    );
    let app = (
        "src/app.rs",
        "use crate::db::Pg;\nuse crate::b::Tr;\nfn go(p: &Pg) { p.m(); }\n",
    );
    let b = "use crate::db::Pg;\npub trait Tr { fn m(&self) {} }\nimpl Tr for Pg {}\n";
    assert!(call_files(&[lib, db, ("src/b.rs", b), app], "go()").is_empty());
    // The caller has no `Tr` in scope: `rustc` takes the inherent method.
    let unseen = (
        "src/app.rs",
        "use crate::db::Pg;\nfn go(p: &Pg) { p.m(); }\n",
    );
    assert_eq!(
        call_files(&[lib, db, ("src/b.rs", b), unseen], "go()"),
        ["src/db.rs"]
    );
    let b = "use crate::db::Pg;\npub trait Tr { fn m(&mut self) {} }\nimpl Tr for Pg {}\n";
    assert_eq!(
        call_files(&[lib, db, ("src/b.rs", b), app], "go()"),
        ["src/db.rs"]
    );
}

// D-413 (#719): the layouts of a bound, a type argument and a default.
#[test]
fn test_rust_bound_or_type_written_another_way_binds() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod errs;\npub mod app;\n");
    let db = (
        "src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn get(&self) {} }\n",
    );
    let errs = ("src/errs.rs", "pub trait Repo { fn code(&self) {} }\n");
    for (app, to) in [
        (
            "use crate::errs::Repo;\nmod t { use super::*; fn go<R: Repo>(e: &R) { e.code(); } }\n",
            "src/errs.rs",
        ),
        (
            "use crate::errs::Repo;\nmod t { use super::Repo; fn go<R: Repo>(e: &R) { e.code(); } }\n",
            "src/errs.rs",
        ),
        (
            "fn go<R: crate::errs::Repo>(e: &R) { e.code(); }\n",
            "src/errs.rs",
        ),
        (
            "fn go(e: &dyn crate::errs::Repo) { e.code(); }\n",
            "src/errs.rs",
        ),
        (
            "use crate::errs::Repo;\npub struct S<R> { e: R }\nimpl<R> S<R> { pub fn go(&self) where R: Repo { self.e.code(); } }\n",
            "src/errs.rs",
        ),
        (
            "use crate::db;\npub struct S<R> { db: R }\nimpl S<db::Pg> { pub fn go(&self) { self.db.get(); } }\n",
            "src/db.rs",
        ),
        (
            "use crate::db::Pg;\npub struct S<R = Pg> { db: R }\nimpl S { pub fn go(&self) { self.db.get(); } }\n",
            "src/db.rs",
        ),
    ] {
        let files = [lib, db, errs, ("src/app.rs", app)];
        let caller = if app.contains("impl") {
            "S.go()"
        } else {
            "go()"
        };
        assert_eq!(call_files(&files, caller), [to], "{app}");
    }
    let main = "use my_lib::errs::Repo;\nuse my_lib::db::Pg;\nfn go<R: Repo>(e: &R) { e.code(); }\nfn run(db: &Pg) { db.get(); }\nfn main() {}\n";
    let files = [lib, db, errs, ("src/app.rs", ""), ("src/main.rs", main)];
    let ext = run_crates(&files, &[("", "my-lib", &[])]);
    assert!(has_edge(&ext, "go()", "calls", "Repo.code()"));
    assert!(has_edge(&ext, "run()", "calls", "Pg.get()"));
}

// D-413 (#719): a trait that a block or an inline `mod` brings, and a namesake type.
#[test]
fn test_rust_outside_impl_with_a_near_use_or_a_namesake_binds() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod b;\npub mod app;\n");
    let db = ("src/db.rs", "pub struct Pg;\n");
    let b = (
        "src/b.rs",
        "use crate::db::Pg;\nuse ext::H;\npub trait T { fn handle(&self); }\nimpl T for Pg { fn handle(&self) {} }\nimpl H for Pg { fn hear(&self) {} }\n",
    );
    for app in [
        "use crate::db::Pg;\nfn go(p: &Pg) { use crate::b::T; p.handle(); }\n",
        "use crate::db::Pg;\nfn go(p: &Pg) { use crate::b::*; p.handle(); }\n",
        "mod t { use crate::db::Pg; use crate::b::T; fn go(p: &Pg) { p.handle(); } }\n",
        "use crate::db::Pg;\nfn go(p: &Pg) { use ext::H; p.hear(); }\n",
    ] {
        let files = [lib, db, b, ("src/app.rs", app)];
        assert_eq!(call_files(&files, "go()"), ["src/b.rs"], "{app}");
    }
    let db = (
        "src/db.rs",
        "use ext::V;\npub struct Pg;\nimpl V for Pg { fn check(&self) {} }\n",
    );
    let b = (
        "src/b.rs",
        "use ext::V;\nuse ext::Pg;\nimpl V for Pg { fn check(&self) {} }\n",
    );
    let app = (
        "src/app.rs",
        "use crate::db::Pg;\nuse ext::V;\nfn go(p: &Pg) { p.check(); }\n",
    );
    assert_eq!(call_files(&[lib, db, b, app], "go()"), ["src/db.rs"]);
}

// D-413 (#719): an inner `#![cfg]` above the module, and `cfg_if!`.
#[test]
fn test_rust_impl_in_a_conditional_module_makes_no_edge() {
    let db = ("src/db.rs", "pub struct Pg;\n");
    let app = (
        "src/app.rs",
        "use crate::db::Pg;\nfn go(p: &Pg) { p.get(); }\n",
    );
    let get = "use crate::db::Pg;\nimpl Pg { pub fn get(&self) {} }\n";
    let files = [
        ("src/lib.rs", "pub mod db;\npub mod app;\npub mod a;\n"),
        db,
        ("src/a.rs", "#![cfg(unix)]\npub mod c;\n"),
        ("src/a/c.rs", get),
        app,
    ];
    assert!(call_files(&files, "go()").is_empty());
    let lib = "pub mod db;\npub mod app;\ncfg_if::cfg_if! { if #[cfg(unix)] { pub mod b; } }\n";
    let files = [("src/lib.rs", lib), db, ("src/b.rs", get), app];
    assert!(call_files(&files, "go()").is_empty());
}

// D-412: a method that only the trait's default gives the type, `&Self`, and a `std` guard.
#[test]
fn test_rust_default_method_self_and_guard_bind() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod app;\n");
    let db = (
        "src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn get(&self) {}\n fn both(&self, other: &Self) { other.get(); } }\n\
         pub trait Tr { fn all(&self) {} }\nimpl Tr for Pg {}\n",
    );
    for app in [
        "use crate::db::{Pg, Tr};\nfn go(p: &Pg) { p.all(); }\n",
        "use crate::db::Pg;\nuse std::sync::MutexGuard;\nfn go(p: MutexGuard<'_, Pg>) { p.get(); }\n",
    ] {
        let files = [lib, db, ("src/app.rs", app)];
        assert_eq!(call_files(&files, "go()"), ["src/db.rs"], "{app}");
        assert_eq!(call_files(&files, "Pg.both()"), ["src/db.rs"], "{app}");
    }
}

// D-412: an `impl` for another crate's type binds only with its trait in scope, for that crate.
#[test]
fn test_rust_impl_for_an_outside_type_needs_its_trait_and_crate() {
    let lib = ("src/lib.rs", "pub mod ext;\npub mod app;\n");
    let ext = (
        "src/ext.rs",
        "use toml::Value;\npub trait Look { fn get(&self) {} fn at(&self); }\n\
         impl Look for Value { fn at(&self) {} }\n",
    );
    let go = |app| call_files(&[lib, ext, ("src/app.rs", app)], "go()");
    let app = "use toml::Value;\nuse crate::ext::Look;\nfn go(v: &Value) { v.at(); }\n";
    assert_eq!(go(app), ["src/ext.rs"]);
    for app in [
        "use toml::Value;\nfn go(v: &Value) { v.at(); }\n",
        "use serde_json::Value;\nuse crate::ext::Look;\nfn go(v: &Value) { v.at(); }\n",
    ] {
        assert!(go(app).is_empty(), "{app}");
    }
}

// D-413: a package by its name, and a re-export of another crate.
#[test]
fn test_rust_type_binds_through_a_package_name_and_a_reexport() {
    let db = (
        "core/src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn get(&self) {} }\n",
    );
    let core = ("core/src/lib.rs", "pub mod db;\npub use db::Pg;\n");
    let facade = ("facade/src/lib.rs", "pub use my_core::db::Pg;\n");
    let app_lib = ("app/src/lib.rs", "mod run;\n");
    for app in [
        "use my_core::Pg;\nfn go(p: &Pg) { p.get(); }\n",
        "use facade::Pg;\nfn go(p: &Pg) { p.get(); }\n",
    ] {
        let files = [core, db, facade, app_lib, ("app/src/run.rs", app)];
        let manifests = [
            ("core", "my-core", &[][..]),
            ("facade", "facade", &[]),
            ("app", "app", &[]),
        ];
        let got = run_crates(&files, &manifests);
        assert!(
            has_edge(&got, "go()", "calls", ".get()")
                || has_edge(&got, "go()", "calls", "Pg.get()"),
            "{app}: {:?}",
            pairs(&got, "calls")
        );
    }
}

// D-413: nothing is guessed through an inline `mod`: a macro can fill it, rename in it, or
// the name can be a `std` or outside type.
#[test]
fn test_rust_inline_module_gives_no_type_by_guess() {
    let models = (
        "src/models.rs",
        "pub struct User;\nimpl User { pub fn status(&self) {} }\n",
    );
    let pg = ("src/pg.rs", "pub struct PgPool;\n");
    let svc = (
        "src/svc.rs",
        "use crate::pb::User;\nfn go(u: &User) { u.status(); }\n",
    );
    for pb in [
        "tonic::include_proto!(\"users.v1\");",
        "pub use crate::pg::PgPool as User;",
        "pub use sqlx::User;",
    ] {
        let lib = format!("pub mod pb {{ {pb} }}\npub mod models;\npub mod pg;\npub mod svc;\n");
        let files = [("src/lib.rs", lib.as_str()), models, pg, svc];
        assert!(call_files(&files, "go()").is_empty(), "{pb}");
    }
}

// D-413: `use super::*` in an inline `mod` gives the file's own type, also behind a pointer,
// and never past a type the function body declares.
#[test]
fn test_rust_super_glob_gives_the_types_of_the_file_top() {
    let store = "use std::sync::Arc;\npub struct Store;\nimpl Store { pub fn fetch(&self) {} }\n\
                 mod tests {\n use super::*;\n fn check(s: &Store) { s.fetch(); }\n\
                 fn made() { let s: Store = make(); s.fetch(); }\n\
                 fn arc() { let s: Arc<Store> = make(); s.fetch(); } }\n";
    let files = [("src/lib.rs", "mod store;\n"), ("src/store.rs", store)];
    for caller in ["check()", "made()", "arc()"] {
        assert_eq!(call_files(&files, caller), ["src/store.rs"], "{caller}");
    }
    let models = (
        "src/models.rs",
        "pub struct Row;\nimpl Row { pub fn load(&self) {} }\n",
    );
    let run = "use crate::models::*;\nfn run() { struct Row;\n impl Row { fn load(&self) {} }\n\
               let r: Row = Row; r.load(); }\n";
    let lib = ("src/lib.rs", "mod models;\nmod run;\n");
    let files = [lib, models, ("src/run.rs", run)];
    assert!(!call_files(&files, "run()").contains(&"src/models.rs".to_string()));
}

// D-412: an outside type takes no `impl` of a file that does not name its crate.
#[test]
fn test_rust_outside_type_takes_no_macro_declared_namesake() {
    let interval = (
        "src/interval.rs",
        "pin_project! { pub struct Interval; }\nimpl Interval { pub fn reset(&self) {} }\n",
    );
    let lib = ("src/lib.rs", "mod interval;\nmod run;\n");
    let run = "use tokio::time::Interval;\nfn run(t: &Interval) { t.reset(); }\n";
    let files = [lib, interval, ("src/run.rs", run)];
    assert!(call_files(&files, "run()").is_empty());
    let prelude = ("src/prelude.rs", "pub use tokio::time::Interval;\n");
    let lib = ("src/lib.rs", "mod interval;\nmod prelude;\nmod run;\n");
    for run in [
        "use crate::prelude::Interval;\nfn run(t: &Interval) { t.reset(); }\n",
        "use tokio::time::Interval;\nmod t { use super::*; fn run(t: &Interval) { t.reset(); } }\n",
        "use tokio::time::*;\nthread_local! {}\nfn run(t: &Interval) { t.reset(); }\n",
    ] {
        let files = [lib, interval, prelude, ("src/run.rs", run)];
        assert!(call_files(&files, "run()").is_empty(), "{run}");
    }
    let run = "use crate::interval::Interval;\nfn run(t: &Interval) { t.reset(); }\n";
    let files = [lib, interval, prelude, ("src/run.rs", run)];
    assert_eq!(call_files(&files, "run()"), ["src/interval.rs"]);
}

// D-412: a default method of the trait the `impl` file names.
#[test]
fn test_rust_default_method_is_of_the_trait_the_impl_names() {
    let lib = ("src/lib.rs", "pub mod io;\npub mod db;\npub mod app;\n");
    let io = ("src/io.rs", "pub trait Write { fn all(&self) {} }\n");
    let app = (
        "src/app.rs",
        "use crate::db::Pg;\nuse crate::io::Write;\nfn go(p: &Pg) { p.all(); }\n",
    );
    let db = "use crate::io::Write;\npub struct Pg;\nimpl Write for Pg {}\n";
    let files = [lib, io, ("src/db.rs", db), app];
    assert_eq!(call_files(&files, "go()"), ["src/io.rs"]);
    let db = "use std::io::Write;\npub struct Pg;\nimpl Write for Pg {}\n";
    let files = [lib, io, ("src/db.rs", db), app];
    assert!(call_files(&files, "go()").is_empty());
}

// #371: the crate roots are found once for each file: a file under two roots reads a receiver
// name under both, and a file under one root after it does not.
#[test]
fn test_rust_roots_are_those_of_each_file_371() {
    let db = (
        "src/db.rs",
        "pub struct Db;\nimpl Db { pub fn own(&self) {} }\n",
    );
    let call = "pub fn f() { let db = make(); db.own(); }\n";
    let ext = run(&[
        ("src/lib.rs", "mod db;\nmod both;\nmod one;\n"),
        ("src/main.rs", "mod both;\n"),
        db,
        ("src/both.rs", call),
        ("src/one.rs", call),
    ]);
    assert!(calls_from(&ext, "src/both.rs", "f()").is_empty());
    assert_eq!(calls_from(&ext, "src/one.rs", "f()"), ["Db.own()"]);
}

// D-423 (#750): a macro call binds a `#[proc_macro]` function, and no other one.
#[test]
fn test_rust_macro_call_binds_a_proc_macro_only() {
    let manifests = [("m", "m", &[][..]), ("app", "app", &["m"])];
    let go = "use m::sql;\nfn go() { sql!(select); }\nfn go2() { m::sql!(x); }\n";
    for (attr, bound) in [
        ("/// Doc.\n#[proc_macro]\n", true),
        ("# [ proc_macro /* c */ ]\n", true),
        ("#[cfg_attr(feature = \"q\", proc_macro)]\n", true),
        ("#[proc_macro_attribute]\n", false),
        ("", false),
    ] {
        let lib = format!("{attr}pub fn sql(i: TokenStream) -> TokenStream {{ i }}\n");
        let got = run_crates(
            &[("m/src/lib.rs", &lib), ("app/src/lib.rs", go)],
            &manifests,
        );
        for caller in ["go()", "go2()"] {
            assert_eq!(
                has_edge(&got, caller, "calls", "sql()"),
                bound,
                "{attr}{caller}: {:?}",
                pairs(&got, "calls")
            );
        }
    }
}

// D-412 (#751): a `pub(crate)` method is one of its package only.
#[test]
fn test_rust_pub_crate_method_stops_at_its_package() {
    let db = (
        "core/src/db.rs",
        "pub struct Pg;\nimpl Pg { pub(crate) fn own(&self) {} }\n",
    );
    let core = (
        "core/src/lib.rs",
        "pub mod db;\npub mod run;\npub mod t;\npub mod x;\n",
    );
    let go = "use crate::db::Pg;\nfn go(p: &Pg) { p.own(); }\n";
    let out = "use my_core::db::Pg;\nfn out(p: &Pg) { p.own(); }\n";
    // A module directory with a `Cargo.toml` of its own is in the crate.
    let tmpl = (
        "core/src/t/mod.rs",
        "pub struct T;\nimpl T { pub(crate) fn t(&self) {} }\n",
    );
    let inner = "use crate::t::T;\nfn inner(p: &T) { p.t(); }\n";
    let got = run_crates(
        &[
            core,
            db,
            tmpl,
            ("core/src/x.rs", inner),
            ("core/src/run.rs", go),
            ("app/src/lib.rs", out),
        ],
        &[
            ("core", "my-core", &[]),
            ("core/src/t", "tmpl", &[]),
            ("app", "app", &["my-core"]),
        ],
    );
    assert!(has_edge(&got, "go()", "calls", "Pg.own()"));
    assert!(has_edge(&got, "inner()", "calls", "T.t()"));
    assert!(!has_edge(&got, "out()", "calls", "Pg.own()"));
}

// D-412 (#751): a corpus trait on a guard comes before the method of the type inside.
#[test]
fn test_rust_trait_on_a_guard_comes_before_the_inner_method() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod ext;\npub mod app;\n");
    let db = (
        "src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn flush(&self) {} pub fn get(&self) {} }\n",
    );
    let ext = (
        "src/ext.rs",
        "use std::sync::MutexGuard;\npub trait G { fn flush(&mut self); }\nimpl<T> G for MutexGuard<'_, T> { fn flush(&mut self) {} }\n",
    );
    let head = "use std::sync::{Mutex, MutexGuard};\nuse crate::db::Pg;\nuse crate::ext::G;\n";
    let chain = "pub struct S { db: Mutex<Pg> }\nimpl S { pub fn go(&self) { self.db.lock().unwrap().METHOD(); } }\n";
    for (app, want) in [
        (chain.replace("METHOD", "flush"), vec![]),
        (chain.replace("METHOD", "get"), vec!["src/db.rs"]),
        (
            "fn go(g: MutexGuard<'_, Pg>) { g.flush(); }\n".to_string(),
            vec![],
        ),
    ] {
        let app = format!("{head}{app}");
        let files = [lib, db, ext, ("src/app.rs", app.as_str())];
        let mut got = call_files(&files, "S.go()");
        got.extend(call_files(&files, "go()"));
        assert_eq!(got, want, "{app}");
    }
}

// D-412 (#751): a trait method that calls `self.m()` shows that the outside type has its own `m`.
#[test]
fn test_rust_delegating_impl_of_an_outside_type_makes_no_edge() {
    let lib = ("src/lib.rs", "pub mod http;\npub mod app;\n");
    let app = (
        "src/app.rs",
        "use reqwest::Client;\nuse crate::http::Http;\npub fn go(client: Client) { client.get(); }\n",
    );
    for (body, want) in [
        ("self.get();", vec![]),
        ("Client::get(self);", vec![]),
        ("reqwest::Client::get(&self);", vec![]),
        ("Self::get(self);", vec![]),
        ("Http::get(self);", vec!["src/http.rs"]),
        ("self.inner.get();", vec!["src/http.rs"]),
        ("self.send();", vec!["src/http.rs"]),
    ] {
        let http = format!(
            "use reqwest::Client;\npub trait Http {{ fn get(&self); }}\nimpl Http for Client {{ fn get(&self) {{ {body} }} }}\n"
        );
        let files = [lib, ("src/http.rs", http.as_str()), app];
        assert_eq!(call_files(&files, "go()"), want, "{body}");
    }
}

// D-413 (#751): a `use` through a name that another `use` binds, and one in a block.
#[test]
fn test_rust_use_through_a_used_name_or_in_a_block() {
    let lib = (
        "src/lib.rs",
        "pub mod db;\npub mod fake;\npub mod other;\npub mod app;\n",
    );
    let db = (
        "src/db.rs",
        "pub struct Pg;\npub trait Repo { fn flush(&self); }\nimpl Repo for Pg { fn flush(&self) {} }\n",
    );
    let fake = ("src/fake.rs", "pub struct Pg;\n");
    // The inherent method of another file, which `rustc` takes before the trait's.
    let other = (
        "src/other.rs",
        "use crate::db;\nuse db::Pg;\nimpl Pg { pub fn flush(&self) {} }\n",
    );
    for (app, want) in [
        (
            "use crate::db::{Pg, Repo};\nfn go(p: Pg) { p.flush(); }\n",
            vec!["src/other.rs"],
        ),
        (
            "use crate::db;\nuse db::Pg;\nfn go(p: Pg) { p.flush(); }\n",
            vec!["src/other.rs"],
        ),
        (
            "use crate::db;\nfn go() { use crate::fake as db; let p: db::Pg = make(); p.flush(); }\n",
            vec![],
        ),
        (
            "use crate::db;\nfn go() { let p: db::Pg = make(); p.flush(); }\n",
            vec!["src/other.rs"],
        ),
    ] {
        let files = [lib, db, fake, other, ("src/app.rs", app)];
        assert_eq!(call_files(&files, "go()"), want, "{app}");
    }
}

// D-412 (#751): a type that a macro in a function body declares hides the one outside.
#[test]
fn test_rust_type_declared_by_a_macro_in_a_body_hides_the_outer_one() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod app;\n");
    let db = (
        "src/db.rs",
        "pub struct Row;\nimpl Row { pub fn save(&self) {} }\n",
    );
    for (body, want) in [
        ("mk! { struct Row; }", vec![]),
        ("mk!(Row);", vec![]),
        ("if a { mk! { struct Row(u8); } }", vec!["src/db.rs"]),
        ("println!(\"{}\", Row);", vec!["src/db.rs"]),
        ("trace!(n = 1);", vec!["src/db.rs"]),
    ] {
        let app =
            format!("use crate::db::Row;\nfn go() {{ {body} let r: Row = make(); r.save(); }}\n");
        let files = [lib, db, ("src/app.rs", app.as_str())];
        assert_eq!(call_files(&files, "go()"), want, "{body}");
    }
}

// D-413 (#751): a `use` under `cfg` says nothing about what a later `use` through its name means.
#[test]
fn test_rust_use_through_a_cfg_name_makes_no_edge() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod app;\n");
    let db = (
        "src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn flush(&self) {} }\n",
    );
    for (head, want) in [
        (
            "#[cfg(test)] use crate::db as m;\n#[cfg(not(test))] use sqlx_pg as m;\n",
            vec![],
        ),
        (
            "#[cfg(loom)] use loom::m;\n#[cfg(not(loom))] use crate::db as m;\n",
            vec![],
        ),
        ("#[cfg(test)]\n// mock\nuse crate::db as m;\n", vec![]),
        ("use crate::db as m;\nuse sqlx_pg as m;\n", vec![]),
        (
            "#[cfg(test)] mod t {}\nuse crate::db as m;\n",
            vec!["src/db.rs"],
        ),
    ] {
        let app = format!("{head}use m::Pg;\nfn go(p: &Pg) {{ p.flush(); }}\n");
        let files = [lib, db, ("src/app.rs", app.as_str())];
        assert_eq!(call_files(&files, "go()"), want, "{head}");
    }
}

// D-412 (#751): an `impl` on a pointer is none of a guard's, and the other way round.
#[test]
fn test_rust_wrapper_impl_counts_only_for_its_kind_of_wrapper() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod ext;\npub mod app;\n");
    let db = (
        "src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn flush(&self) {} }\n",
    );
    let head = "use std::sync::{Arc, Mutex, MutexGuard};\nuse crate::db::Pg;\nuse crate::ext::G;\n";
    let chain = "pub struct S { db: TY }\nimpl S { pub fn go(&self) { self.db.lock().unwrap().flush(); } }\n";
    for (on, app, binds) in [
        ("Arc<T>", chain.replace("TY", "Mutex<Pg>"), true),
        ("Box<T>", chain.replace("TY", "Arc<Mutex<Pg>>"), true),
        ("Box<T>", chain.replace("TY", "Mutex<Box<Pg>>"), false),
        (
            "MutexGuard<'_, T>",
            chain.replace("TY", "Mutex<Box<Pg>>"),
            false,
        ),
        (
            "MutexGuard<'_, T>",
            "fn go(p: Arc<Pg>) { p.flush(); }\n".to_string(),
            true,
        ),
        (
            "Arc<T>",
            "fn go(g: MutexGuard<'_, Pg>) { g.flush(); }\n".to_string(),
            true,
        ),
        (
            "MutexGuard<'_, T>",
            "fn go(p: Box<MutexGuard<'_, Pg>>) { p.flush(); }\n".to_string(),
            false,
        ),
        (
            "Arc<T>",
            "fn go(p: &Arc<Pg>) { p.flush(); }\n".to_string(),
            false,
        ),
    ] {
        let ext = format!(
            "use std::sync::{{Arc, MutexGuard}};\npub trait G {{ fn flush(&self); }}\nimpl<T> G for {on} {{ fn flush(&self) {{}} }}\n"
        );
        let app = format!("{head}{app}");
        let files = [lib, db, ("src/ext.rs", &ext), ("src/app.rs", &app)];
        let mut got = call_files(&files, "S.go()");
        got.extend(call_files(&files, "go()"));
        assert_eq!(got.contains(&"src/db.rs".to_string()), binds, "{on}: {app}");
    }
}

// D-412 (#751): a guard's `impl` takes the method from the trait's default, also a blanket one.
#[test]
fn test_rust_trait_default_on_a_wrapper_comes_before_the_inner_method() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod ext;\npub mod app;\n");
    let db = (
        "src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn flush(&self) {} pub fn get(&self) {} }\n",
    );
    let chain = "pub struct S { db: Mutex<Pg> }\nimpl S { pub fn go(&self) { self.db.lock().unwrap().METHOD(); } }\n";
    let guard = "fn go(g: MutexGuard<'_, Pg>) { g.METHOD(); }\n";
    let arc = "fn go(g: Arc<Pg>) { g.METHOD(); }\n";
    let tr = "pub trait G { fn flush(&self) {} fn get() {} }\n";
    let nested = format!("mod m {{ {tr} }}\npub use m::G;\n");
    for (ext, app) in [
        (format!("{tr}impl<T> G for MutexGuard<'_, T> {{}}\n"), guard),
        (format!("{tr}impl<T> G for MutexGuard<'_, T> {{}}\n"), chain),
        (format!("{tr}impl G for Arc<Pg> {{}}\n"), arc),
        (
            format!("{tr}mod m {{ impl<T> super::G for MutexGuard<'_, T> {{}} }}\n"),
            guard,
        ),
        (
            format!("{nested}impl<T> G for MutexGuard<'_, T> {{}}\n"),
            guard,
        ),
        (
            format!("{tr}use self::G as H;\nimpl<T> H for MutexGuard<'_, T> {{}}\n"),
            guard,
        ),
        (format!("{tr}impl<T> G for T {{}}\n"), guard),
        (format!("{tr}impl<T> G for T {{}}\n"), arc),
    ] {
        let ext = format!("use std::sync::{{Arc, MutexGuard}};\n{ext}");
        // `get` takes no `self`, so no method call reaches it.
        for (method, want) in [("flush", vec![]), ("get", vec!["src/db.rs"])] {
            let app = format!(
                "use std::sync::{{Arc, Mutex, MutexGuard}};\nuse crate::db::Pg;\nuse crate::ext::G;\n{}",
                app.replace("METHOD", method)
            );
            let files = [lib, db, ("src/ext.rs", ext.as_str()), ("src/app.rs", &app)];
            let mut got = call_files(&files, "S.go()");
            got.extend(call_files(&files, "go()"));
            assert_eq!(got, want, "{ext}{app}");
        }
    }
}

// D-412 (#751): the wrapper is told by the `impl`'s file, through aliases and past namesakes.
#[test]
fn test_rust_wrapper_impl_is_read_through_aliases_and_past_namesakes() {
    let lib = (
        "src/lib.rs",
        "pub mod db;\npub mod git;\npub mod ty;\npub mod ext;\npub mod app;\n",
    );
    let db = (
        "src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn flush(&self) {} }\n",
    );
    let git = ("src/git.rs", "pub struct Ref;\n");
    let ty = (
        "src/ty.rs",
        "use std::sync::MutexGuard;\nuse crate::db::Pg;\npub type DbGuard<'a> = MutexGuard<'a, Pg>;\npub type Held<'a> = DbGuard<'a>;\n",
    );
    let imp = "{ fn flush(&self) {} }";
    let cell = "fn go(g: Ref<'_, Pg>) { g.flush(); }\n";
    let guard = "fn go(g: MutexGuard<'_, Pg>) { g.flush(); }\n";
    for (ext, app, binds) in [
        (
            format!("impl<T> G for std::cell::Ref<'_, T> {imp}"),
            cell,
            false,
        ),
        (
            format!("use std::cell::Ref;\nimpl<T> G for Ref<'_, T> {imp}"),
            cell,
            false,
        ),
        (
            format!(
                "use std::sync::MutexGuard;\ntype Db<'a> = MutexGuard<'a, u8>;\nimpl G for Db<'_> {imp}"
            ),
            guard,
            false,
        ),
        (
            format!("use crate::ty::DbGuard;\nimpl G for DbGuard<'_> {imp}"),
            guard,
            false,
        ),
        (
            format!("use crate::ty::Held as H;\nimpl G for H<'_> {imp}"),
            guard,
            false,
        ),
        (
            format!("use std::sync::MutexGuard as M;\nimpl<T> G for M<'_, T> {imp}"),
            guard,
            false,
        ),
        // The corpus's own `Ref` is not the `std` one.
        (
            format!("use crate::git::Ref;\nimpl G for Ref {imp}"),
            cell,
            true,
        ),
        (
            format!("pub struct Cow;\nimpl G for Cow {imp}"),
            guard,
            true,
        ),
    ] {
        let ext = format!("pub trait G {{ fn flush(&self); }}\n{ext}\n");
        let app = format!(
            "use std::cell::Ref;\nuse std::sync::MutexGuard;\nuse crate::db::Pg;\nuse crate::ext::G;\n{app}"
        );
        let files = [lib, db, git, ty, ("src/ext.rs", &ext), ("src/app.rs", &app)];
        let want = if binds { vec!["src/db.rs"] } else { vec![] };
        assert_eq!(call_files(&files, "go()"), want, "{ext}");
    }
}

// D-412 (#751): the block's macro hides a bare name that nothing of the file declares, too.
#[test]
fn test_rust_type_declared_by_a_macro_in_a_body_hides_an_unimported_one() {
    let lib = ("src/lib.rs", "pub mod rows;\npub mod app;\n");
    let rows = (
        "src/rows.rs",
        "table! { struct Row; }\nimpl Row { pub fn save(&self) {} }\n",
    );
    for (body, want) in [("mk! { struct Row; }", vec![]), ("", vec!["src/rows.rs"])] {
        let app = format!("fn go() {{ {body} let r: Row = make(); r.save(); }}\n");
        let files = [lib, rows, ("src/app.rs", app.as_str())];
        assert_eq!(call_files(&files, "go()"), want, "{body}");
    }
}

// D-412 (#751): an `impl` on a wrapper takes a call only when `rustc` can pick it there: not from
// its own trait's method, past an unmet bound, or for a trait the caller cannot name.
#[test]
fn test_rust_wrapper_impl_takes_no_call_it_cannot_answer() {
    let lib = (
        "src/lib.rs",
        "pub mod db;\npub mod ext;\npub mod app;\npub mod store;\n",
    );
    let db = (
        "src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn close(&self) {} pub fn flush(&self) {} }\n",
    );
    let store = (
        "src/store.rs",
        "pub trait Store { fn get(&self); }\npub trait StoreExt: Store { fn get_all(&self) {} }\nimpl<T: Store + ?Sized> StoreExt for T {}\npub trait Repo { fn find(&self); fn find_all(&self) { self.find() } }\nimpl<T: Repo + ?Sized> Repo for std::sync::Arc<T> { fn find(&self) {} }\n",
    );
    let ext = (
        "src/ext.rs",
        "pub trait Service { fn close(&self) {} }\nimpl<S: Service + ?Sized> Service for Box<S> {}\npub trait Sink { fn flush(&self) {} }\nimpl<T: Clone> Sink for T {}\n",
    );
    let app = (
        "src/app.rs",
        "use std::sync::{Arc, Mutex};\nuse crate::db::Pg;\nuse crate::store::{Repo, StoreExt};\nuse crate::ext::Service;\nfn generic<T: StoreExt>(s: Arc<T>) { s.get_all(); }\nfn boxed(s: Box<dyn StoreExt>) { s.get_all(); }\nfn locked(s: Mutex<Box<dyn StoreExt>>) { s.lock().unwrap().get_all(); }\npub struct S { s: Arc<dyn StoreExt>, m: Mutex<Box<dyn StoreExt>> }\nimpl S { fn field(&self) { self.s.get_all(); } fn chain(&self) { self.m.lock().unwrap().get_all(); } }\nfn all(r: Arc<dyn Repo>) { r.find_all(); }\nfn find(r: Arc<dyn Repo>) { r.find(); }\nfn close(p: Arc<Pg>) { p.close(); }\nfn flush(p: Arc<Pg>) { p.flush(); }\n",
    );
    let files = [lib, db, store, ext, app];
    for (caller, want) in [
        ("generic()", "src/store.rs"),
        ("boxed()", "src/store.rs"),
        ("S.field()", "src/store.rs"),
        ("S.chain()", "src/store.rs"),
        ("all()", "src/store.rs"),
        ("find()", "src/store.rs"),
        ("close()", "src/db.rs"),
        ("flush()", "src/db.rs"),
    ] {
        assert_eq!(call_files(&files, caller), [want], "{caller}");
    }
}

// D-412 (#751): a bound that is met, or a trait that the caller can name, still takes the call.
#[test]
fn test_rust_wrapper_impl_with_a_met_bound_takes_the_call() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod ext;\npub mod app;\n");
    let db = (
        "src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn flush(&self) {} }\n",
    );
    let g = "pub trait G { fn flush(&self) {} }\n";
    let base = "use std::sync::Arc;\nuse crate::db::Pg;\npub trait B {}\n";
    let app = "use std::sync::Arc;\nuse crate::db::Pg;\nuse crate::ext::G;\nfn go(p: Arc<Pg>) { p.flush(); }\n";
    let glob = "use std::sync::Arc;\nuse crate::db::Pg;\nuse crate::ext::*;\nfn go(p: Arc<Pg>) { p.flush(); }\n";
    for (ext, app, binds) in [
        ("impl<T: B> G for Arc<T> {}", app, true),
        ("impl<T: B> G for Arc<T> {}\nimpl B for Pg {}", app, false),
        (
            "impl<T> G for Arc<T> where T: B {}\nimpl<T: Clone> B for T {}",
            app,
            false,
        ),
        ("impl<T: B> G for T {}", app, true),
        ("impl<T: B> G for T {}\nimpl<T> B for Arc<T> {}", app, false),
        ("impl<T: std::io::Read> G for Arc<T> {}", app, false),
        ("impl<T> G for T {}", glob, false),
    ] {
        let ext = format!("{base}{g}{ext}\n");
        let files = [lib, db, ("src/ext.rs", &ext), ("src/app.rs", app)];
        let want = if binds { vec!["src/db.rs"] } else { vec![] };
        assert_eq!(call_files(&files, "go()"), want, "{ext}");
    }
}

// D-412 (#751): `impl<T> Tr for &T` comes before the deref, but only for a method that takes
// `self` by value.
#[test]
fn test_rust_reference_impl_takes_a_by_value_call_on_a_wrapper() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod ext;\npub mod app;\n");
    let db = (
        "src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn flush(&self) {} }\n",
    );
    let app = "use std::sync::MutexGuard;\nuse crate::db::Pg;\nuse crate::ext::G;\nfn go(p: MutexGuard<'_, Pg>) { p.flush(); }\n";
    for (ext, binds) in [
        (
            "pub trait G: Sized { fn flush(self) {} }\nimpl<T> G for &T {}",
            false,
        ),
        (
            "pub trait G { fn flush(self); }\nimpl<T> G for &T { fn flush(self) {} }",
            false,
        ),
        (
            "pub trait G { fn flush(&self) {} }\nimpl<T> G for &T {}",
            true,
        ),
        (
            "pub trait G { fn flush(&self); }\nimpl<T> G for &T { fn flush(&self) {} }",
            true,
        ),
    ] {
        let files = [lib, db, ("src/ext.rs", ext), ("src/app.rs", app)];
        let want = if binds { vec!["src/db.rs"] } else { vec![] };
        assert_eq!(call_files(&files, "go()"), want, "{ext}");
    }
}

// D-413 (#751): a long `use` head is not copied into each `use` that goes through it.
#[test]
fn test_rust_long_use_head_is_not_copied_into_every_use() {
    let mut src = format!("use crate::{} as z;\n", "a".repeat(10_000));
    for i in 0..1000 {
        src.push_str(&format!("use z::b{i};\n"));
    }
    let r = crate::extract::rust::extract_rust("src/lib.rs", src.as_bytes()).unwrap();
    let facts: usize = r.rs_mods.iter().map(String::len).sum();
    assert!(facts < 4 * src.len(), "{facts} for {}", src.len());
}

// D-412 (#751): the type of a file's wrapper `impl`s is looked up once, not once for each through
// every glob of the file that it comes from.
#[test]
fn test_rust_wrapper_namesake_of_many_impls_is_looked_up_once() {
    let n = 3000;
    let b = "pub use crate::c::*;\n".repeat(n);
    let mut d = "use crate::b::Arc;\n".to_string();
    for i in 0..n {
        d.push_str(&format!("impl T{i} for Arc {{}}\n"));
    }
    let files = [
        ("src/lib.rs", "pub mod b;\npub mod c;\npub mod d;\n"),
        ("src/b.rs", b.as_str()),
        ("src/c.rs", "pub struct Arc;\n"),
        ("src/d.rs", d.as_str()),
    ];
    let start = std::time::Instant::now();
    run(&files);
    let took = start.elapsed();
    assert!(took.as_secs() < 30, "{took:?}");
}

// #900: each `impl` of the method's name reads the `use`s around the call as one set.
#[test]
fn test_rust_wrapper_call_among_many_blanket_impls_and_uses_is_not_cubic() {
    let n = 1500;
    let ext: String = (0..n)
        .map(|i| format!("pub trait G{i} {{ fn flush(self); }}\nimpl<T> G{i} for T {{ fn flush(self) {{}} }}\n"))
        .collect();
    let uses = "use crate::zz::N;\n".repeat(n);
    let calls = "g.flush();\n".repeat(n);
    let app = format!("use crate::db::Pg;\nfn go(g: Box<Pg>) {{\n{uses}{calls}}}\n");
    let files = [
        ("src/lib.rs", "pub mod db;\npub mod ext;\npub mod app;\n"),
        (
            "src/db.rs",
            "pub struct Pg;\nimpl Pg { pub fn flush(&self) {} }\n",
        ),
        ("src/ext.rs", ext.as_str()),
        ("src/app.rs", app.as_str()),
    ];
    let start = std::time::Instant::now();
    run(&files);
    let took = start.elapsed();
    assert!(took.as_secs() < 30, "{took:?}");
}

// D-412 (#751): `&mut self` takes a `&mut T` receiver as it is, before a `&self` default.
#[test]
fn test_rust_mut_receiver_takes_the_method_that_needs_no_new_borrow() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod app;\n");
    for (inherent, default, recv, binds) in [
        ("&mut self", "&self", "&mut Pg", true),
        ("&mut self", "&self", "&Pg", false),
        ("&mut self", "&self", "Pg", false),
        ("&mut self", "&self", "&mut &Pg", false),
        ("&self", "&mut self", "&mut Pg", false),
        ("&self", "&mut self", "Pg", true),
        ("&self", "self", "&mut Pg", false),
    ] {
        let db = format!(
            "pub trait Repo {{ fn flush({default}) {{}} }}\npub struct Pg;\nimpl Repo for Pg {{}}\nimpl Pg {{ pub fn flush({inherent}) {{}} }}\n"
        );
        let app = format!("use crate::db::{{Pg, Repo}};\nfn go(p: {recv}) {{ p.flush(); }}\n");
        let files = [lib, ("src/db.rs", db.as_str()), ("src/app.rs", &app)];
        assert_eq!(
            !call_files(&files, "go()").is_empty(),
            binds,
            "{inherent} {default} {recv}"
        );
    }
}

// D-413 (#751): a renamed dependency and a crate that a `use` at the root renames.
#[test]
fn test_rust_type_through_a_renamed_package_binds() {
    let db = (
        "core/src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn flush(&self) {} }\n",
    );
    let core = ("core/src/lib.rs", "pub mod db;\n");
    let pkgs: [(&str, &str, &[&str]); 2] = [("core", "my-core", &[]), ("app", "app", &["my-core"])];
    let renamed = ".R\tkernel\tmy_core\tapp/Cargo.toml";
    let go = "use kernel::db::Pg;\nfn go(p: Pg) { p.flush(); }\n";
    let got = run_crates_with(&[core, db, ("app/src/lib.rs", go)], &pkgs, &[renamed]);
    assert!(has_edge(&got, "go()", "calls", "Pg.flush()"));
    // The name is the package's that renames: not another's.
    let got = run_crates_with(
        &[core, db, ("app/src/lib.rs", go)],
        &pkgs,
        &[".R\tkernel\tmy_core\tother/Cargo.toml"],
    );
    assert!(!has_edge(&got, "go()", "calls", "Pg.flush()"));
    let root = ("app/src/lib.rs", "pub use my_core as core;\npub mod a;\n");
    let a = (
        "app/src/a.rs",
        "use crate::core::db::Pg;\nfn go(p: Pg) { p.flush(); }\n",
    );
    let got = run_crates(&[core, db, root, a], &pkgs);
    assert!(has_edge(&got, "go()", "calls", "Pg.flush()"));
}

// D-413 (#751): a library whose root is not `src/lib.rs`.
#[test]
fn test_rust_type_binds_through_a_lib_path_of_its_own() {
    let db = (
        "core/src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn flush(&self) {} }\n",
    );
    let pkgs: [(&str, &str, &[&str]); 2] = [("core", "my-core", &[]), ("app", "app", &["my-core"])];
    let path = ".B\tsrc/core.rs\tcore/Cargo.toml";
    let app = (
        "app/src/lib.rs",
        "use my_core::db::Pg;\nfn go(p: Pg) { p.flush(); }\n",
    );
    for (root, binds) in [("pub mod db;\n", true), ("pub mod other;\n", false)] {
        let got = run_crates_with(&[("core/src/core.rs", root), db, app], &pkgs, &[path]);
        assert_eq!(
            has_edge(&got, "go()", "calls", "Pg.flush()"),
            binds,
            "{root}"
        );
    }
}

// D-413 (#751): below a `[lib] path` root too, each module is a plain `mod` of the one before.
#[test]
fn test_rust_lib_path_follows_the_mod_declarations_all_the_way() {
    let pg = (
        "core/src/db/pg.rs",
        "pub struct Pg;\nimpl Pg { pub fn flush(&self) {} }\n",
    );
    let root = ("core/src/core.rs", "pub mod db;\n");
    let pkgs: [(&str, &str, &[&str]); 2] = [("core", "my-core", &[]), ("app", "app", &["my-core"])];
    let path = ".B\tsrc/core.rs\tcore/Cargo.toml";
    let app = (
        "app/src/lib.rs",
        "use my_core::db::pg::Pg;\nfn go(p: Pg) { p.flush(); }\n",
    );
    for (db, binds) in [
        ("pub mod pg;\n", true),
        ("pub mod pg { pub struct Pg; }\n", false),
        ("#[path = \"pg_v2.rs\"]\npub mod pg;\n", false),
        ("pub use crate::other as pg;\n", false),
    ] {
        let files = [root, ("core/src/db.rs", db), pg, app];
        let got = run_crates_with(&files, &pkgs, &[path]);
        assert_eq!(has_edge(&got, "go()", "calls", "Pg.flush()"), binds, "{db}");
    }
}

// D-413 (#751): a crate that renames itself at its root is followed a few times, not along the
// whole path.
#[test]
fn test_rust_root_rename_of_the_own_package_is_followed_a_bounded_number_of_times() {
    let lib = ("src/lib.rs", "pub use a as x;\npub mod db;\npub mod m;\n");
    let db = (
        "src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn flush(&self) {} }\n",
    );
    let pkgs: [(&str, &str, &[&str]); 1] = [("", "a", &[])];
    for (hops, binds) in [(1, true), (1_000, false)] {
        let m = format!(
            "use crate::{}db::Pg;\nfn go(p: Pg) {{ p.flush(); }}\n",
            "x::".repeat(hops)
        );
        let got = run_crates(&[lib, db, ("src/m.rs", &m)], &pkgs);
        assert_eq!(
            has_edge(&got, "go()", "calls", "Pg.flush()"),
            binds,
            "{hops}"
        );
    }
}

// D-413 (#751): `use proto as pb;` beside a `mod proto` names the module, not the package.
#[test]
fn test_rust_root_rename_of_a_module_is_not_a_package() {
    let types = (
        "proto/src/types.rs",
        "pub struct Req;\nimpl Req { pub fn check(&self) {} }\n",
    );
    let proto = ("proto/src/lib.rs", "pub mod types;\n");
    let pkgs: [(&str, &str, &[&str]); 2] = [("proto", "proto", &[]), ("app", "app", &[])];
    let a = (
        "app/src/a.rs",
        "use crate::pb::types::Req;\nfn go(r: Req) { r.check(); }\n",
    );
    let inline = "pub mod types { pub struct Req; impl Req { pub fn check(&self) {} } }";
    for (decl, binds) in [
        (String::new(), true),
        (format!("pub mod proto {{ {inline} }}\n"), false),
        ("#[path = \"gen.rs\"]\npub mod proto;\n".to_string(), false),
    ] {
        let lib = format!("{decl}pub use proto as pb;\npub mod a;\n");
        let got = run_crates(&[types, proto, ("app/src/lib.rs", &lib), a], &pkgs);
        assert_eq!(
            has_edge(&got, "go()", "calls", "Req.check()"),
            binds,
            "{decl}"
        );
    }
}

// D-413 (#751): one name for two packages (`[target.*]` tables) names neither.
#[test]
fn test_rust_dependency_name_of_two_packages_makes_no_edge() {
    let db = "pub struct Pg;\nimpl Pg { pub fn flush(&self) {} }\n";
    let srcs = [
        ("sys/src/lib.rs", "pub mod db;\n"),
        ("sys/src/db.rs", db),
        (
            "app/src/lib.rs",
            "use sys::db::Pg;\nfn go(p: Pg) { p.flush(); }\n",
        ),
    ];
    let pkgs: [(&str, &str, &[&str]); 2] = [("sys", "sys", &[]), ("app", "app", &[])];
    let got = run_crates(&srcs, &pkgs);
    assert!(has_edge(&got, "go()", "calls", "Pg.flush()"));
    let got = run_crates_with(&srcs, &pkgs, &[".R\tsys\t\tapp/Cargo.toml"]);
    assert!(!has_edge(&got, "go()", "calls", "Pg.flush()"));
}

// D-413 (#751): the modules of a root below `src/` sit beside it, so `src/` is not read for them.
#[test]
fn test_rust_lib_path_below_src_does_not_read_the_module_beside_main() {
    let db = (
        "core/src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn flush(&self) {} }\n",
    );
    let pkgs: [(&str, &str, &[&str]); 2] = [("core", "my-core", &[]), ("app", "app", &["my-core"])];
    let path = ".B\tsrc/server/server.rs\tcore/Cargo.toml";
    let app = (
        "app/src/lib.rs",
        "use my_core::db::Pg;\nfn go(p: Pg) { p.flush(); }\n",
    );
    let root = ("core/src/server/server.rs", "pub mod db;\n");
    let got = run_crates_with(&[root, db, app], &pkgs, &[path]);
    assert!(!has_edge(&got, "go()", "calls", "Pg.flush()"));
}

// D-412 (#751): a `parking_lot` guard is read through as the `std` one is.
#[test]
fn test_rust_parking_lot_guard_is_read_through() {
    let lib = ("src/lib.rs", "pub mod db;\npub mod app;\n");
    let db = (
        "src/db.rs",
        "pub struct Pg;\nimpl Pg { pub fn flush(&self) {} }\n",
    );
    for app in [
        "use crate::db::Pg;\nuse parking_lot::MutexGuard;\nfn go(g: MutexGuard<'_, Pg>) { g.flush(); }\n",
        "use crate::db::Pg;\nfn go(g: parking_lot::RwLockReadGuard<'_, Pg>) { g.flush(); }\n",
    ] {
        let files = [lib, db, ("src/app.rs", app)];
        assert_eq!(call_files(&files, "go()"), ["src/db.rs"], "{app}");
    }
}

// D-413 (#751): a rename at one crate root says nothing about `crate::` under another.
#[test]
fn test_rust_rename_at_the_root_of_another_crate_is_not_read() {
    let other = (
        "store/src/lib.rs",
        "pub struct Pg;\nimpl Pg { pub fn flush(&self) {} }\n",
    );
    let mine = (
        "app/src/store.rs",
        "pub struct Pg;\nimpl Pg { pub fn flush(&self) {} }\n",
    );
    let jobs = (
        "app/src/jobs.rs",
        "use crate::store::Pg;\nfn go(p: &Pg) { p.flush(); }\n",
    );
    let main = ("app/src/main.rs", "use acme_store as store;\n");
    let pkgs: [(&str, &str, &[&str]); 2] = [
        ("store", "acme-store", &[]),
        ("app", "app", &["acme-store"]),
    ];
    let lib = ("app/src/lib.rs", "pub mod store;\npub mod jobs;\n");
    let got = run_crates(&[other, mine, jobs, main, lib], &pkgs);
    let calls = |got: &Extraction| -> Vec<String> {
        got.edges
            .iter()
            .filter(|e| e.relation == Relation::CALLS)
            .map(|e| got.nodes.iter().find(|n| n.id == e.target).unwrap())
            .map(|n| n.source_file.to_string())
            .collect()
    };
    assert_eq!(calls(&got), ["app/src/store.rs"]);
    // Both roots mount the caller, and one renames: the path has two meanings.
    let lib = ("app/src/lib.rs", "pub mod store;\npub mod jobs;\n");
    let main = ("app/src/main.rs", "use acme_store as store;\nmod jobs;\n");
    let got = run_crates(&[other, mine, jobs, main, lib], &pkgs);
    assert_eq!(calls(&got), Vec::<String>::new());
}

// D-413 (#751): the root renames a package only when nothing else of it brings the name.
#[test]
fn test_rust_root_rename_of_a_name_that_the_root_binds_makes_no_edge() {
    let types = (
        "proto/src/types.rs",
        "pub struct Req;\nimpl Req { pub fn check(&self) {} }\n",
    );
    let proto = ("proto/src/lib.rs", "pub mod types;\n");
    let inner = (
        "app/src/inner.rs",
        "pub mod proto { pub mod types { pub struct Req; impl Req { pub fn check(&self) {} } } }\n",
    );
    let a = (
        "app/src/a.rs",
        "use crate::pb::types::Req;\npub fn go(r: Req) { r.check(); }\n",
    );
    let pkgs: [(&str, &str, &[&str]); 2] = [("proto", "proto", &[]), ("app", "app", &[])];
    for (bound, binds) in [
        ("use crate::inner::proto;\npub use proto as pb;\n", false),
        (
            "pub use crate::inner::proto;\npub use proto as pb;\n",
            false,
        ),
        ("pub use inner::proto;\npub use proto as pb;\n", false),
        (
            "use crate::inner::proto;\npub(crate) use proto as pb;\n",
            false,
        ),
        ("use crate::inner::*;\npub use proto as pb;\n", false),
        ("pub use proto;\npub use proto as pb;\n", true),
        ("pub use proto as pb;\n", true),
    ] {
        let root = format!("pub mod inner;\npub mod a;\n{bound}");
        let root = ("app/src/lib.rs", root.as_str());
        let got = run_crates(&[proto, types, root, inner, a], &pkgs);
        assert_eq!(
            has_edge(&got, "go()", "calls", "Req.check()"),
            binds,
            "{bound}"
        );
    }
}

/// #850: each leaf of a grouped `use` took a copy of the whole head.
#[test]
fn test_rust_long_grouped_use_head_stays_linear() {
    let leaves: Vec<String> = (0..500).map(|i| format!("b{i}")).collect();
    let src = format!(
        "use crate::{}::{{{}}};\n",
        "a".repeat(10_000),
        leaves.join(", ")
    );
    let r = crate::extract::rust::extract_rust("src/lib.rs", src.as_bytes()).expect("parses");
    let kept: usize = r.rs_mods.iter().map(String::len).sum::<usize>()
        + r.imps.iter().map(|i| i.spec.len()).sum::<usize>();
    assert!(kept < 4 * src.len(), "{kept} bytes of facts");
}

/// #850: a comment that makes a short head long is not a long path.
#[test]
fn test_rust_long_comment_in_grouped_use_head_keeps_the_imports() {
    let src = format!(
        "use std::collections::\n    // see std::collections {}\n    {{BTreeMap, HashMap}};\n",
        "x".repeat(300)
    );
    let r = crate::extract::rust::extract_rust("src/lib.rs", src.as_bytes()).expect("parses");
    let up: Vec<&str> = r
        .imps
        .iter()
        .flat_map(|i| &i.up)
        .map(|m| m.split('\t').next().unwrap_or_default())
        .collect();
    assert_eq!(up, ["BTreeMap", "HashMap"]);
}

// D-412: an associated `type` of a struct's name declares no second type: the field keeps its
// type, and the call binds nothing by the name of the file.
#[test]
fn test_rust_associated_type_is_no_second_declaration() {
    let vec = (
        "src/vec.rs",
        "pub struct Pg;\nimpl Pg { pub fn get(&self) {} }\n\
         pub struct Other;\nimpl Other { pub fn push(&mut self, x: u8) {} }\n\
         pub struct IntoIter { vec: Vec<u8>, db: Pg }\n\
         impl IntoIter { pub fn own(&mut self) { self.vec.push(1); } pub fn go(&self) { self.db.get(); } }\n\
         impl IntoIterator for W { type IntoIter = IntoIter; }\n",
    );
    let files = [("src/lib.rs", "mod vec;\n"), vec];
    assert!(call_files(&files, "IntoIter.own()").is_empty());
    assert_eq!(call_files(&files, "IntoIter.go()"), ["src/vec.rs"]);
}

/// #889: each field typed by a `use` with a long path took a copy of the path.
#[test]
fn test_rust_long_single_use_path_stays_linear() {
    let fields: Vec<String> = (0..500).map(|i| format!("a{i}: P")).collect();
    let src = format!(
        "use crate::{}::P;\nstruct S {{ {} }}\n",
        "a".repeat(10_000),
        fields.join(", ")
    );
    let r = crate::extract::rust::extract_rust("src/lib.rs", src.as_bytes()).expect("parses");
    let kept: usize = r.rs_mods.iter().map(String::len).sum();
    assert!(kept < 4 * src.len(), "{kept} bytes of facts");
}

/// #889: a comment is not part of a path, and two long paths stay two paths.
#[test]
fn test_rust_use_path_past_the_cap_keeps_its_meaning() {
    let facts = |path: &str| {
        let src = format!("use {path}::Ty;\nstruct S {{ a: Ty }}\n");
        let r = crate::extract::rust::extract_rust("src/lib.rs", src.as_bytes()).expect("parses");
        r.rs_mods
    };
    let comment = format!("db::/* {} */sub", "x".repeat(300));
    assert_eq!(facts(&comment), facts("db::sub"));
    let long = "a".repeat(300);
    assert_ne!(
        facts(&format!("foo::{long}::m")),
        facts(&format!("bar::{long}::m"))
    );
    assert_ne!(
        facts(&format!("foo::{long}::m")),
        facts(&format!("foo::b{long}::m"))
    );
}

// D-522 (#707): of the manifests of one package name, a `use` reads only the last by path, as
// when it was the only node; `depends_on` takes the one at the dependency's `path`, else the
// last one.
#[test]
fn test_rust_shared_package_name_binds_the_crate_of_the_dependency() {
    kinds::register_kinds();
    let root = crate::testutil::TempDir::new();
    let manifests = [
        (
            "Cargo.toml",
            "[workspace.dependencies]\nmylib = { path = \"mylib\" }\n\
             kern = { package = \"mylib\", path = \"zzz\" }\n",
        ),
        ("mylib/Cargo.toml", "[package]\nname = \"mylib\"\n"),
        (
            "zzz/Cargo.toml",
            "[package]\nname = \"mylib\"\n[lib]\nname = \"zlib\"\n",
        ),
        (
            "yyy/Cargo.toml",
            "[package]\nname = \"y\"\n[lib]\nname = \"zlib\"\n",
        ),
        ("mat/Cargo.toml", "[package]\nname = \"mat\"\n"),
        ("mat/pyproject.toml", "[project]\nname = \"mat\"\n"),
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\n[dependencies]\nmylib = { path = \"../mylib\" }\n",
        ),
        (
            "ren/Cargo.toml",
            "[package]\nname = \"ren\"\n[dependencies]\nmat = { package = \"other\" }\n",
        ),
        (
            "ws/Cargo.toml",
            "[package]\nname = \"ws\"\n[dependencies]\nmylib = { workspace = true }\n\
             kern.workspace = true\n",
        ),
        (
            "lib/Cargo.toml",
            "[package]\nname = \"lib\"\n[dependencies]\nmylib = { path = \"../zzz\" }\n",
        ),
        (
            "reg/Cargo.toml",
            "[package]\nname = \"reg\"\n[dependencies]\nmylib = \"1\"\n",
        ),
    ];
    for (rel, src) in manifests {
        let path = root.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, src).unwrap();
    }
    let db = "pub struct Store;\nimpl Store { pub fn put(&self) {} }\n";
    let srcs = [
        ("mylib/src/lib.rs", "pub mod db;\n"),
        ("mylib/src/db.rs", db),
        ("zzz/src/lib.rs", "pub mod db;\n"),
        ("zzz/src/db.rs", db),
        ("mat/src/lib.rs", "pub struct Conf;\n"),
        (
            "app/src/main.rs",
            "use mylib::db::Store;\nfn run(s: &Store) { s.put(); }\n",
        ),
        (
            "ws/src/main.rs",
            "use mylib::db::Store;\nfn run(s: &Store) { s.put(); }\n",
        ),
        (
            "ws/src/other.rs",
            "use kern::db::Store;\nfn run(s: &Store) { s.put(); }\n",
        ),
        (
            "lib/src/main.rs",
            "use zlib::db::Store;\nfn run(s: &Store) { s.put(); }\n",
        ),
        // the crate of crates.io, not one of the two here
        (
            "reg/src/main.rs",
            "use mylib::db::Store;\nfn run(s: &Store) { s.put(); }\n",
        ),
        // the binary of a package names its library
        (
            "mylib/src/main.rs",
            "use mylib::db::Store;\nfn run(s: &Store) { s.put(); }\n",
        ),
        ("app/src/conf.rs", "use mat::Conf;\nfn show(_c: &Conf) {}\n"),
    ];
    let mut results: Vec<_> = srcs
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(rel, _)| (*rel).to_string()).collect();
    let rels: Vec<String> = manifests
        .iter()
        .map(|(rel, _)| (*rel).to_string())
        .collect();
    results.push(crate::extract::introspect_manifests(root.path(), &rels));
    let got = resolve(&results, &files, 1);

    let file_of: BTreeMap<&str, &str> = got
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.source_file.as_str()))
        .collect();
    let targets = |relation: &str| -> BTreeSet<(&str, &str)> {
        got.edges
            .iter()
            .filter(|e| e.relation.as_str() == relation)
            .map(|e| (file_of[e.source.as_str()], file_of[e.target.as_str()]))
            .collect()
    };
    assert_eq!(
        targets("calls"),
        BTreeSet::from([
            ("app/src/main.rs", "mylib/src/db.rs"),
            ("ws/src/main.rs", "mylib/src/db.rs"),
            ("ws/src/other.rs", "zzz/src/db.rs"),
            ("lib/src/main.rs", "zzz/src/db.rs"),
            ("mylib/src/main.rs", "mylib/src/db.rs"),
        ])
    );
    // A `pyproject.toml` of the name does not hide the crate.
    assert!(targets("references").contains(&("app/src/conf.rs", "mat/src/lib.rs")));
    assert_eq!(
        targets("depends_on"),
        BTreeSet::from([
            ("app/Cargo.toml", "mylib/Cargo.toml"),
            ("ren/Cargo.toml", "mat/pyproject.toml"),
            ("ws/Cargo.toml", "mylib/Cargo.toml"),
            ("ws/Cargo.toml", "ws/Cargo.toml"),
            ("lib/Cargo.toml", "zzz/Cargo.toml"),
            ("reg/Cargo.toml", "zzz/Cargo.toml"),
        ])
    );
}

// #904: code cannot name a dependency by its package name when that has a `[lib] name`.
#[test]
fn test_rust_package_name_with_another_lib_name_binds_the_crate_of_the_lib_name() {
    kinds::register_kinds();
    let root = crate::testutil::TempDir::new();
    let manifests = [
        (
            "tool/Cargo.toml",
            "[package]\nname = \"tool\"\n[lib]\nname = \"tool_cli\"\n",
        ),
        (
            "core/Cargo.toml",
            "[package]\nname = \"tool-core\"\n[lib]\nname = \"tool\"\n",
        ),
        // its own library has the package name of `tool/`
        (
            "own/Cargo.toml",
            "[package]\nname = \"own\"\n[lib]\nname = \"tool\"\n\
             [dependencies]\ntool = { path = \"../tool\" }\n",
        ),
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\n[dependencies]\ntool = { path = \"../tool\" }\n\
             tool-core = { path = \"../core\" }\n",
        ),
    ];
    for (rel, src) in manifests {
        std::fs::create_dir_all(root.join(rel).parent().unwrap()).unwrap();
        std::fs::write(root.join(rel), src).unwrap();
    }
    let db = "pub struct Store;\nimpl Store { pub fn put(&self) {} }\n";
    let main = "use tool::db::Store;\nfn run(s: &Store) { s.put(); }\n";
    let srcs = [
        ("tool/src/lib.rs", "pub mod db;\n"),
        ("tool/src/db.rs", db),
        ("core/src/lib.rs", "pub mod db;\n"),
        ("core/src/db.rs", db),
        ("own/src/lib.rs", "pub mod db;\n"),
        ("own/src/db.rs", db),
        ("own/src/main.rs", main),
        ("app/src/main.rs", main),
        (
            "app/src/cli.rs",
            "use tool_cli::db::Store;\nfn run(s: &Store) { s.put(); }\n",
        ),
    ];
    let mut results: Vec<_> = srcs
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(rel, _)| (*rel).to_string()).collect();
    let rels: Vec<String> = manifests
        .iter()
        .map(|(rel, _)| (*rel).to_string())
        .collect();
    let rels: Vec<String> = manifests.iter().map(|(rel, _)| rel.to_string()).collect();
    results.push(crate::extract::introspect_manifests(root.path(), &rels));
    let got = resolve(&results, &files, 1);
    let file: BTreeMap<_, _> = got
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.source_file.as_str()))
        .collect();
    let calls: BTreeSet<_> = got
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .filter_map(|e| Some((e.source_file.as_str(), *file.get(e.target.as_str())?)))
        .collect();
    assert_eq!(
        calls,
        BTreeSet::from([
            ("own/src/main.rs", "own/src/db.rs"),
            ("app/src/main.rs", "core/src/db.rs"),
            ("app/src/cli.rs", "tool/src/db.rs"),
        ])
    );
}

/// #889: a `mod` read the items before it, a call each `use`, `let` and `fn` around it: 40 s or more
/// in a debug build.
#[test]
fn test_rust_wide_scopes_stay_fast() {
    let lines = |n: usize, f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<String>();
    let mods = lines(8000, &|i| format!("mod m{i} {{}}\n"));
    let calls = format!(
        "mod a {{\nuse crate::x::{{{}}};\n{}}}\n",
        lines(4000, &|i| format!("g{i},")),
        lines(4000, &|i| format!("fn c{i}() {{ g{i}(); }}\n")),
    );
    let lets = format!(
        "struct T;\nfn f() {{\n{}}}\n",
        lines(500, &|i| format!("let z{i}: T = mk(); g{i}();\n"))
    );
    crate::extract::kinds::register_kinds();
    let start = std::time::Instant::now();
    for src in [mods, calls, lets] {
        crate::extract::rust::extract_rust("src/lib.rs", src.as_bytes()).expect("parses");
    }
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}

/// #889: what a scope says is read once, and still depends on where the call sits.
#[test]
fn test_rust_scope_facts_read_once_keep_their_place() {
    let src = "#[path = \"x.rs\"]\n/// doc\nmod a;\nmod b;\nmod c {\n    #[path = \"y.rs\"]\n    mod d;\n    mod e;\n}\nfn f() { mod g; }\n";
    let r = crate::extract::rust::extract_rust("src/lib.rs", src.as_bytes()).expect("parses");
    let mounts: Vec<&str> = (r.rs_mods.iter().map(String::as_str))
        .filter(|m| !m.starts_with('.'))
        .collect();
    assert_eq!(
        mounts,
        ["!a", "=x.rs", "b", "!c", "c/d", "=y.rs", "c/e", "?g"]
    );
    crate::extract::kinds::register_kinds();
    let src = "fn early() { go(); let go = 1; }\nfn late() { let go = mk(); go(); }\nfn inner() { go(); fn go() {} }\nmod m {\n    use crate::x::go;\n    fn used() { go(); }\n}\n";
    let r = crate::extract::rust::extract_rust("src/lib.rs", src.as_bytes()).expect("parses");
    let recvs: Vec<String> = (r.calls.iter().map(|c| r.call(c)))
        .filter(|c| c.callee == "go")
        .map(|c| c.recv)
        .collect();
    let (bound, used) = (
        crate::extract::rust::RS_SHADOWED_RECV,
        crate::extract::rust::RS_LOCAL_RECV,
    );
    assert_eq!(recvs, ["", bound, bound, used]);
}

/// #889: past 256 bytes the types carry a mark of the glob list, which still finds their files.
#[test]
fn test_rust_long_glob_list_binds_as_a_short_one() {
    let mods: String = (0..20).map(|i| format!("mod module_{i};\n")).collect();
    let globs: String = (0..20)
        .map(|i| format!("use crate::module_{i}::*;\n"))
        .collect();
    let user = format!(
        "{globs}struct S {{ a: Pg }}\nimpl S {{ fn field(&self) {{ self.a.get(); }} }}\nfn param(x: &Pg) {{ x.get(); }}\nimpl Pg {{ pub fn far(&self) {{}} }}\nfn away(x: &Pg) {{ x.far(); }}\nfn made() {{ Pg::new().get(); }}\n"
    );
    let lib = format!("{mods}mod user;\nmod other;\n");
    let other = "pub struct Pg;\nimpl Pg { pub fn new() -> Self { Pg } pub fn get(&self) {} }\n";
    let files = [
        ("src/lib.rs", lib.as_str()),
        ("src/module_19.rs", other),
        ("src/other.rs", other),
        ("src/user.rs", user.as_str()),
    ];
    for caller in ["S.field()", "param()"] {
        assert_eq!(call_files(&files, caller), ["src/module_19.rs"], "{caller}");
    }
    assert_eq!(call_files(&files, "away()"), ["src/user.rs"]);
    // #868: `Pg::new` and the method of what it returns.
    assert_eq!(call_files(&files, "made()"), ["src/module_19.rs"; 2]);
}

/// #868: each call on what a factory returns looked at every function of the factory's name.
#[test]
fn test_rust_calls_on_a_factory_beside_many_namesakes_stay_fast() {
    let lines = |f: &dyn Fn(usize) -> String| (0..12000).map(f).collect::<String>();
    let src = "pub struct One;\nimpl One { pub fn go(&self) {} }\nfn mk() -> One { One }\n"
        .to_string()
        + &lines(&|i| format!("struct Y{i};\nimpl Y{i} {{ fn mk() {{}} }}\n"))
        + &lines(&|i| format!("fn c{i}() {{ mk().go(); }}\n"));
    let start = std::time::Instant::now();
    let ext = run(&[("src/lib.rs", &src)]);
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    assert!((ext.edges.iter()).any(|e| e.relation == Relation::CALLS
        && e.source == "src_lib_rs_c7"
        && e.target == "src_lib_rs_one_go"));
}

/// #889: each name that a glob may bring read and copied every glob: 10 s in a release build.
#[test]
fn test_rust_many_names_through_many_globs_stay_fast() {
    let lines = |f: &dyn Fn(usize) -> String| (0..2000).map(f).collect::<String>();
    let user = lines(&|i| format!("use crate::none{i}::*;\n"))
        + "use crate::t::*;\n"
        + &lines(&|i| format!("fn f{i}(a: &T{i}) {{ a.go(); }}\n"));
    let types = lines(&|i| format!("pub struct T{i};\nimpl T{i} {{ pub fn go(&self) {{}} }}\n"));
    let files = [
        ("src/lib.rs", "mod t;\nmod u;\n"),
        ("src/t.rs", &types),
        ("src/u.rs", &user),
    ];
    let start = std::time::Instant::now();
    assert_eq!(call_files(&files, "f7()"), ["src/t.rs"]);
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}

/// #889: a call looked at each namesake of its callee, and at each trait of its receiver's type:
/// 6 s in a release build.
#[test]
fn test_rust_calls_beside_many_namesakes_stay_fast() {
    let lines = |f: &dyn Fn(usize) -> String| (0..4000).map(f).collect::<String>();
    let types = lines(&|i| {
        format!(
            "pub struct Y{i};\nimpl Y{i} {{\n    pub fn new() -> Self {{ Y{i} }}\n    pub fn go(&self) {{}}\n}}\nfn n{i}() {{ Y{i}::new(); }}\n"
        )
    });
    let user = "pub fn top() {}\npub struct One;\n".to_string()
        + &lines(&|i| {
            format!(
                "trait Tr{i} {{ fn dd{i}(&self) {{}} }}\nimpl Tr{i} for One {{}}\nfn t{i}(x: &One) {{ x.dd{i}(); }}\nfn c{i}() {{ let y = mk(); y.go(); crate::t::go(); crate::u::top(); go(); }}\n"
            )
        });
    let files = [
        ("src/lib.rs", "mod t;\nmod u;\n"),
        ("src/t.rs", &types),
        ("src/u.rs", &user),
    ];
    let start = std::time::Instant::now();
    let ext = run(&files);
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    let calls = |from: &str, to: &str| {
        (ext.edges.iter())
            .any(|e| e.relation == Relation::CALLS && e.source == from && e.target == to)
    };
    assert!(calls("src_t_rs_n7", "src_t_rs_y7_new"));
    assert!(calls("src_u_rs_t7", "src_u_rs_tr7_dd7"));
    assert!(calls("src_u_rs_c7", "src_u_rs_top"));
}

/// #889: what a path names is read once for a file, but not for a caller whose id two functions
/// share.
#[test]
fn test_rust_shared_caller_id_does_not_hide_the_path_from_others() {
    let files = [(
        "src/lib.rs",
        "mod t { fn a() { crate::go(); } }\nfn a() { crate::go(); }\nfn b() { crate::go(); }\npub fn go() {}\n",
    )];
    assert_eq!(call_files(&files, "b()"), ["src/lib.rs"]);
    assert!(call_files(&files, "a()").is_empty());
}

/// #889: each of the nested `mod`s climbed to the file: over 100 s in a debug build.
#[test]
fn test_rust_deep_mods_stay_fast() {
    let n = 1000;
    let src = "mod a {".repeat(n) + "mod x; fn go() {} fn f() { go(); }" + &"}".repeat(n);
    crate::extract::kinds::register_kinds();
    let start = std::time::Instant::now();
    let r = crate::testutil::on_worker_stack(|| {
        crate::extract::rust::extract_rust("src/lib.rs", src.as_bytes()).expect("parses")
    });
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    assert!(r.rs_mods.contains(&("a/".repeat(n) + "x")));
}

/// #889: the names of a deep `let` pattern after a call were read by recursion: a stack overflow.
#[test]
fn test_rust_deep_let_pattern_after_a_call() {
    let n = 250_000;
    let src = format!(
        "fn go() {{}}\nfn f() {{ go(); let {}go{} = 1; go(); }}\n",
        "(".repeat(n),
        ",)".repeat(n)
    );
    crate::extract::kinds::register_kinds();
    let r = crate::testutil::on_worker_stack(|| {
        crate::extract::rust::extract_rust("src/lib.rs", src.as_bytes()).expect("parses")
    });
    let recvs: Vec<String> = (r.calls.iter().map(|c| r.call(c)))
        .filter(|c| c.callee == "go")
        .map(|c| c.recv)
        .collect();
    assert_eq!(recvs, ["", crate::extract::rust::RS_SHADOWED_RECV]);
}

/// #916: each call held the names of the `use`s around it, a call read the statements before it,
/// and each typed local each macro: over a minute in a debug build.
#[test]
fn test_rust_wide_bodies_stay_fast() {
    let lines = |n: usize, f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<String>();
    let near = format!(
        "mod a {{\nuse crate::x::{{Y,{}}};\n{}}}\n",
        lines(4000, &|i| format!("n{i},")),
        lines(4000, &|i| format!("fn f{i}(y{i}: &Y) {{ y{i}.go(); }}\n")),
    );
    let lets = format!(
        "fn f() {{\n{}}}\n",
        lines(4000, &|i| format!("let x{i} = 1; h();\n"))
    );
    let macros = format!(
        "struct Y;\nfn f() {{\n{}}}\n",
        lines(3000, &|i| format!("let x{i}: Y = Y; bind!(p{i}, q{i});\n"))
    );
    crate::extract::kinds::register_kinds();
    let start = std::time::Instant::now();
    for src in [near, lets, macros] {
        let r = crate::extract::rust::extract_rust("src/lib.rs", src.as_bytes()).expect("parses");
        let text: usize = r.call_text.iter().map(String::len).sum();
        assert!(text < 1_000_000, "{text}");
    }
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}

#[test]
fn test_use_of_a_root_or_parent_item_imports_from_its_declaration_932() {
    let ext = run(&[
        (
            "src/lib.rs",
            "pub mod db;\npub mod a;\npub mod err;\npub use err::Fail;\npub struct Error;\npub fn free() {}\n",
        ),
        ("src/err.rs", "pub struct Fail;\n"),
        (
            "src/db.rs",
            "use crate::{Error, free};\nuse crate::Fail;\nuse crate::Gone;\nmod tests {\n    use super::Error;\n}\n",
        ),
        ("src/a/mod.rs", "pub mod b;\npub struct InA;\n"),
        ("src/a/b.rs", "use super::InA;\nuse super::super::Error;\n"),
    ]);
    for (from, name, at) in [
        ("db.rs", "Error", "src/lib.rs"),
        ("db.rs", "free()", "src/lib.rs"),
        ("db.rs", "Fail", "src/err.rs"),
        ("b.rs", "InA", "src/a/mod.rs"),
        ("b.rs", "Error", "src/lib.rs"),
    ] {
        assert_eq!(
            reached_files(&ext, from, "imports_from", name),
            files(&[at]),
            "{from} {name}"
        );
    }
    let labels = label_set(&ext);
    for stub in ["free", "fail", "ina"] {
        assert!(!labels.contains(stub), "{stub}");
    }
    // What the crate root does not declare stays a stub.
    assert!(labels.contains("gone"));
}

#[test]
fn test_use_in_an_inline_module_names_no_item_of_the_parent_file_932() {
    // `super` is `db`, which declares the `Error` meant.
    let ext = run(&[
        ("src/lib.rs", "pub mod db;\npub struct Error;\n"),
        (
            "src/db.rs",
            "pub struct Error;\nmod tests {\n    use super::Error;\n}\n",
        ),
    ]);
    let got = reached_files(&ext, "db.rs", "imports_from", "Error");
    assert!(!got.contains("src/lib.rs"), "{got:?}");
}

// #946: the names of one `use` have one order in the cache file, not the order of a `HashSet`.
#[test]
fn test_rust_use_names_have_one_order() {
    let src = b"use crate::m::{h, g, f, e, d, c, b, a};\n";
    let r = crate::extract::rust::extract_rust("src/lib.rs", src).unwrap();
    let names: Vec<&str> = (r.rs_mods.iter())
        .filter_map(|l| l.strip_prefix('+'))
        .collect();
    assert_eq!(names, ["a", "b", "c", "d", "e", "f", "g", "h"]);
}

/// Each function of nested `mod`s climbed to the file, and each step of a climb walks down again.
#[test]
fn test_rust_functions_in_deep_mods_stay_fast() {
    let mods: String = (0..350)
        .map(|i| format!("mod m{i} {{ fn f() {{ g() }} "))
        .collect();
    extract_fast("src/lib.rs", &(mods + &"}".repeat(350)));
}

/// Each type name of a nested generic type asked for its parent.
#[test]
fn test_rust_deep_generic_type_stays_fast() {
    let (open, close) = ("V<".repeat(8_000), ">".repeat(8_000));
    extract_fast("src/lib.rs", &format!("struct S {{ x: {open}A{close} }}\n"));
}

/// Each call of a chain read the chain to its start.
#[test]
fn test_rust_long_method_chain_stays_fast() {
    let src = format!("fn f() {{ a{}; }}\n", ".b()".repeat(4_000));
    extract_fast("src/lib.rs", &src);
}

/// Each child was found by a scan from the first one.
#[test]
fn test_rust_many_doc_lines_stay_fast() {
    let src = "/// a\n".repeat(6_000) + "fn f() {}\n";
    extract_fast("src/lib.rs", &src);
}

/// Each repeated method name of a trait counted its free id from 1.
#[test]
fn test_rust_repeated_trait_methods_stay_fast() {
    let src = format!("trait T {{\n{}}}\n", "fn m(&self);\n".repeat(3_000));
    extract_fast("src/lib.rs", &src);
}
