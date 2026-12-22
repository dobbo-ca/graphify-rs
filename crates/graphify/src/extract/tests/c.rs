//! graphify-go `internal/extract/c_test.go`.

use std::collections::{BTreeMap, BTreeSet};

use crate::extract::{file, kinds, resolve};
use crate::idutil::make_id;
use crate::model::Extraction;
use crate::testutil::{TempDir, testdata};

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
fn test_extract_c() {
    let ext = extract_proj("cproj", &["util/math.c", "web/server.c"]);

    let labels: BTreeSet<&str> = ext.nodes.iter().map(|n| n.label.as_str()).collect();
    let id2label: BTreeMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    for want in [
        "math.c",
        "server.c",
        "add()",
        "Server",
        "Server.start()",
        "boot()",
        "run()",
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
    // Function-pointer field scoped under its struct, with a contains edge.
    assert!(
        has("Server", "contains", "Server.start()"),
        "expected Server --contains--> Server.start"
    );
    // Same-file call: run -> boot.
    assert!(
        has("run()", "calls", "boot()"),
        "expected run --calls--> boot"
    );
    // Cross-file call: boot -> add (unique global definition).
    assert!(
        has("boot()", "calls", "add()"),
        "expected cross-file boot --calls--> add"
    );

    // External import edges for the included headers.
    let imports = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "imports")
        .count();
    assert!(
        imports > 0,
        "no external import edges (expected stdio.h / helper.h)"
    );
}

/// smoke; the real checks are the ihc.18-ignored tests
#[test]
fn test_extract_c_smoke() {
    kinds::register_kinds();
    let root = testdata().join("extract").join("cproj");
    let mut srcs: Vec<(String, Vec<u8>)> = ["util/math.c", "web/server.c"]
        .iter()
        .map(|f| (f.to_string(), std::fs::read(root.join(f)).unwrap()))
        .collect();
    // The two .c-only tests of preproc_test.go.
    srcs.push(("e.c".into(), b"#ifdef A\nint split(int a) {\n#else\nint split(long a) {\n#endif\n  return after();\n}\nint after(void) { return 0; }\n".to_vec()));
    srcs.push(("a.c".into(), b"int x1(void) { return 0; }\n#ifdef A\nint dup(void) { return x1(); }\n#else\nint dup(void) { return x1(); }\n#endif\n".to_vec()));
    srcs.push(("b.c".into(), b"int user(void) { return dup(); }\n".to_vec()));
    for (rel, src) in &srcs {
        assert!(super::extract_c(rel, src).is_some(), "extract_c({rel})");
        let res = crate::extract::file_from_bytes(rel, src);
        assert!(!res.nodes.is_empty(), "{rel}: no file node");
    }
    let res = super::extract_c("web/server.c", &srcs[1].1).unwrap();
    let labels: Vec<&str> = res.nodes.iter().map(|n| n.label.as_str()).collect();
    assert_eq!(
        labels,
        ["server.c", "Server", "Server.start()", "boot()", "run()"]
    );
}

/// D-238 (#335): an include missed beside the includer binds the header its path is a suffix of.
#[test]
fn include_binds_a_header_by_path_suffix_d238() {
    kinds::register_kinds();
    let tree: &[(&str, &str)] = &[
        ("include/util.h", "void helper(void) {}\n"),
        ("other/misc.h", "void helper(void) {}\n"),
        ("include/liba/bus.h", "\n"),
        ("include/liba/pub.hpp", "\n"),
        ("include/conf.h", "\n"),
        ("include/cased.h", "\n"),
        ("lib/only.c", "\n"),
        ("a/dup.h", "\n"),
        ("b/dup.h", "\n"),
        ("near.h", "\n"),
        ("x/inc/near.h", "\n"),
        (
            "x/src/main.c",
            "#include \"util.h\"\n#include \"liba/bus.h\"\n#include <conf.h>\n\
             #include \"only.h\"\n#include <only.h>\n#include \"dup.h\"\n#include \"near.h\"\n\
             #include \"Cased.h\"\nvoid go(void) { helper(); }\n",
        ),
        ("x/src/m.cpp", "#include <liba/pub.hpp>\n"),
    ];
    let root = TempDir::new();
    for (f, src) in tree {
        root.write(f, src.as_bytes());
    }
    let results: Vec<_> = tree
        .iter()
        .map(|(f, _)| file(root.path(), f).unwrap_or_else(|e| panic!("File({f}): {e}")))
        .collect();
    let files: Vec<String> = tree.iter().map(|(f, _)| f.to_string()).collect();
    let ext = resolve(&results, &files, 1);

    let id = |f: &str| make_id(&[f]);
    let bound = |from: &str| -> BTreeSet<&str> {
        let from = id(from);
        tree.iter()
            .map(|(f, _)| *f)
            .filter(|f| {
                ext.edges.iter().any(|e| {
                    e.relation.as_str() == "imports" && e.source == from && e.target == id(f)
                })
            })
            .collect()
    };
    assert_eq!(
        bound("x/src/main.c"),
        BTreeSet::from([
            "include/util.h",
            "include/liba/bus.h",
            "include/cased.h",
            "x/inc/near.h",
        ])
    );
    assert_eq!(
        bound("x/src/m.cpp"),
        BTreeSet::from(["include/liba/pub.hpp"])
    );
    // The resolved include also picks the callee out of the two headers that define it.
    let calls: Vec<&str> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .map(|e| e.target.as_str())
        .collect();
    assert_eq!(calls, [make_id(&["include/util.h", "helper"])]);
}

/// D-238: a header found by path suffix picks no callee where the caller's own file defines one of
/// that name, and a root-relative include keeps the file at that path.
#[test]
fn include_by_suffix_does_not_outrank_the_own_file_d238() {
    kinds::register_kinds();
    let tree: &[(&str, &str)] = &[
        (
            "include/core/filter.h",
            "namespace core { inline int RunCall(int x) { return x; } }\ninline int idx() { return 0; }\n",
        ),
        (
            "test/chain_test.cc",
            "#include \"core/filter.h\"\nclass ChainTest { int RunCall(int d) { return d; } };\n\
             TEST_F(ChainTest, Empty) { RunCall(1); }\n",
        ),
        (
            "test/base.cc",
            "#include \"core/filter.h\"\nclass A { int idx() { return 1; } };\n\
             class B { int idx() { return 2; } };\nclass C : public A { void go() { idx(); } };\n",
        ),
        ("src/util/log.h", "\n"),
        ("tests/src/util/log.h", "\n"),
        ("tests/unit/m.c", "#include \"src/util/log.h\"\n"),
    ];
    let root = TempDir::new();
    for (f, src) in tree {
        root.write(f, src.as_bytes());
    }
    let results: Vec<_> = tree
        .iter()
        .map(|(f, _)| file(root.path(), f).unwrap_or_else(|e| panic!("File({f}): {e}")))
        .collect();
    let files: Vec<String> = tree.iter().map(|(f, _)| f.to_string()).collect();
    let ext = resolve(&results, &files, 1);

    let header = make_id(&["include/core/filter.h"]);
    let into_header: Vec<(&str, &str)> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls" && e.target.starts_with(&header))
        .map(|e| (e.source.as_str(), e.target.as_str()))
        .collect();
    assert!(into_header.is_empty(), "{into_header:?}");
    let includes: Vec<&str> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "imports" && e.source == make_id(&["tests/unit/m.c"]))
        .map(|e| e.target.as_str())
        .collect();
    assert_eq!(includes, [make_id(&["src/util/log.h"])]);
}
