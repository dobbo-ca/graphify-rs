//! Port of `okf_test.go` (5 tests). No upstream file tests the OKF bundle (graphify v0.9.107
//! has no OKF export).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use gostd::filepath::{Walk, walk_dir};

use crate::export::okf::{concept_dir, safe_join};
use crate::export::okf_from_json;
use crate::testutil::{TempDir, on_worker_stack};

// okfSampleJSON has two nodes in distinct source dirs, one edge between them, and
// a community + label with a YAML-significant character to exercise quoting.
const OKF_SAMPLE_JSON: &str = r#"{"directed":true,"multigraph":false,"graph":{},
"nodes":[
 {"id":"src_a_go_add","label":"Add: x","file_type":"code","source_file":"src/a.go","source_location":"L3","community":0,"norm_label":"add: x"},
 {"id":"pkg_b_go_b","label":"B()","file_type":"code","source_file":"pkg/b.go","community":1,"norm_label":"b()"}
],
"links":[
 {"source":"src_a_go_add","target":"pkg_b_go_b","relation":"calls","confidence":"INFERRED","confidence_score":0.5}
],
"hyperedges":[]}"#;

/// Go `writeOKFSample`: the temp dir (kept alive by the caller) and the graph.json in it.
fn write_okf_sample() -> (TempDir, PathBuf) {
    let dir = TempDir::new();
    let json_path = dir.write("graph.json", OKF_SAMPLE_JSON.as_bytes());
    (dir, json_path)
}

/// Go `readBundle`: walks `out` and returns a map of bundle-relative slash paths to file
/// contents, so tests can assert on the whole tree.
fn read_bundle(out: &Path) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    walk_dir(out, |p, d, err| {
        if let Some(e) = err {
            return Walk::Stop(io::Error::new(e.kind(), e.to_string()));
        }
        if d.is_none_or(|d| d.file_type.is_dir()) {
            return Walk::Continue;
        }
        let rel = p.strip_prefix(out).expect("under out");
        let data = fs::read(p).unwrap_or_default();
        files.insert(
            rel.to_str().expect("UTF-8 path").to_string(),
            String::from_utf8(data).expect("UTF-8 file"),
        );
        Walk::Continue
    })
    .expect("walk");
    files
}

/// Go `keys`.
fn keys(m: &BTreeMap<String, String>) -> Vec<&String> {
    m.keys().collect()
}

#[test]
fn test_okf_concept_path_and_frontmatter() {
    let (dir, json_path) = write_okf_sample();
    let out = dir.join("okf");
    okf_from_json(&json_path, &out).expect("OKFFromJSON");
    let files = read_bundle(&out);

    // Concept ID = bundle path with .md stripped: <source-dir>/<id>.md. Each path
    // segment is sanitised via idutil for safety, so "a.go" becomes "a_go".
    const CONCEPT: &str = "src/a_go/src_a_go_add.md";
    let Some(doc) = files.get(CONCEPT) else {
        panic!(
            "missing concept document {CONCEPT}; bundle: {:?}",
            keys(&files)
        );
    };

    // Frontmatter is a leading --- block with the REQUIRED `type` field.
    let Some(fm) = doc.strip_prefix("---\n") else {
        panic!("concept does not start with YAML frontmatter:\n{doc}");
    };
    let Some(end) = fm.find("\n---\n") else {
        panic!("frontmatter not terminated:\n{doc}");
    };
    let fm = &fm[..end];
    for want in [
        r#"type: "code""#,
        r#"title: "Add: x""#, // the colon must be quoted, not breaking YAML
        "description:",
        r#"resource: "src/a.go:L3""#,
        "community:0",
    ] {
        assert!(fm.contains(want), "frontmatter missing {want:?}:\n{fm}");
    }
}

#[test]
fn test_okf_cross_link_form() {
    let (dir, json_path) = write_okf_sample();
    let out = dir.join("okf");
    okf_from_json(&json_path, &out).expect("OKFFromJSON");
    let files = read_bundle(&out);

    let doc = &files["src/a_go/src_a_go_add.md"];
    assert!(
        doc.contains("# Relations"),
        "concept missing # Relations section:\n{doc}"
    );
    // Outgoing `calls` edge -> absolute, bundle-relative link (leading /, .md).
    const LINK: &str = "(/pkg/b_go/pkg_b_go_b.md)";
    assert!(
        doc.contains(LINK),
        "relation link {LINK:?} not found:\n{doc}"
    );
    assert!(
        doc.contains("## calls"),
        "relations not grouped by relation name:\n{doc}"
    );
    // The reverse direction is recorded on the callee.
    let callee = &files["pkg/b_go/pkg_b_go_b.md"];
    assert!(
        callee.contains("(/src/a_go/src_a_go_add.md)"),
        "callee missing incoming relation link:\n{callee}"
    );
}

#[test]
fn test_okf_index_generation() {
    let (dir, json_path) = write_okf_sample();
    let out = dir.join("okf");
    okf_from_json(&json_path, &out).expect("OKFFromJSON");
    let files = read_bundle(&out);

    for idx in [
        "index.md",
        "src/index.md",
        "src/a_go/index.md",
        "pkg/index.md",
        "pkg/b_go/index.md",
    ] {
        assert!(
            files.contains_key(idx),
            "missing {idx}; bundle: {:?}",
            keys(&files)
        );
    }
    // The root index lists its subdirectories.
    let root = &files["index.md"];
    assert!(
        root.contains("(/src/index.md)") && root.contains("(/pkg/index.md)"),
        "root index missing subdirectory links:\n{root}"
    );
    // A leaf index lists its concept with a description.
    let leaf = &files["src/a_go/index.md"];
    assert!(
        leaf.contains("(/src/a_go/src_a_go_add.md)"),
        "leaf index missing concept link:\n{leaf}"
    );
}

#[test]
fn test_okf_deterministic() {
    let (dir, json_path) = write_okf_sample();
    let out1 = dir.join("okf1");
    let out2 = dir.join("okf2");
    okf_from_json(&json_path, &out1).expect("OKFFromJSON");
    okf_from_json(&json_path, &out2).expect("OKFFromJSON");
    let (a, b) = (read_bundle(&out1), read_bundle(&out2));
    assert_eq!(
        a.len(),
        b.len(),
        "bundle file counts differ: {} vs {}",
        a.len(),
        b.len()
    );
    for (k, va) in &a {
        assert!(
            b.get(k).is_some_and(|vb| va == vb),
            "byte-stable mismatch for {k}"
        );
    }
}

#[test]
fn test_okf_containment() {
    // A source path with .. components must not escape the bundle root; conceptDir
    // sanitises each segment to a safe idutil token, so traversal is impossible.
    let d = concept_dir("../../etc/passwd");
    assert!(
        !d.contains(".."),
        "conceptDir leaked traversal segments: {d:?}"
    );
    assert!(
        safe_join(Path::new("/base"), "../escape", "x.md").is_err(),
        "safeJoin accepted an escaping path, want error"
    );
}

/// No filesystem takes this path, so the export must say so before it lists every ancestor: that
/// list grows with the square of the path (400 KB of path took more than 12 GB).
#[test]
fn okf_refuses_a_source_file_too_deep_to_write() {
    let dir = TempDir::new();
    let deep = "a/".repeat(3000);
    let json = format!(r#"{{"nodes":[{{"id":"x","source_file":"{deep}"}}],"links":[]}}"#);
    let json = dir.write("graph.json", json.as_bytes());
    // The stack of the CLI: making the directories recurses.
    assert!(on_worker_stack(|| okf_from_json(&json, &dir.join("okf"))).is_err());
    let plan = fs::metadata(dir.join("okf/.graphify_okf_manifest.json")).map_or(0, |m| m.len());
    assert!(plan < 1 << 20, "a 6 KB path was planned as {plan} bytes");
}

/// Each path can be made, but the list of all their ancestors has no end: 1.2 MB of them took
/// more than 3 GB.
#[test]
fn okf_refuses_more_directories_than_memory_holds() {
    let dir = TempDir::new();
    let deep = "/a".repeat(2040);
    let nodes: Vec<String> = (10..80)
        .map(|i| format!(r#"{{"id":"n{i}","source_file":"d{i}{deep}"}}"#))
        .collect();
    let json = format!(r#"{{"nodes":[{}],"links":[]}}"#, nodes.join(","));
    let json = dir.write("graph.json", json.as_bytes());
    // Ends an export that gets past the plan before it makes 140,000 directories.
    fs::create_dir_all(dir.join("okf/.graphify_okf_manifest.json")).expect("mkdir");
    let err = okf_from_json(&json, &dir.join("okf")).expect_err("too many directories");
    assert!(err.to_string().contains("bytes of names"), "{err}");
}
