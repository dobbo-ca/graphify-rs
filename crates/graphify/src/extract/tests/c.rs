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
        ("compat/sys/param.h", "\n"),
        ("compat/linux/types.h", "\n"),
        ("compat/asm-generic/io.h", "\n"),
        ("compat/netinet/in.h", "\n"),
        (
            "x/src/main.c",
            "#include \"util.h\"\n#include \"liba/bus.h\"\n#include <conf.h>\n\
             #include \"only.h\"\n#include <only.h>\n#include \"dup.h\"\n#include \"near.h\"\n\
             #include \"Cased.h\"\nvoid go(void) { helper(); }\n",
        ),
        (
            "x/src/m.cpp",
            "#include <liba/pub.hpp>\n#include <sys/param.h>\n#include <asm-generic/io.h>\n\
             #include <netinet/in.h>\n#include \"linux/types.h\"\n",
        ),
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
            // At the scan root: main's target, not the nearer `x/inc/near.h`.
            "near.h",
        ])
    );
    // An angle include under a system directory keeps its stub; the quoted spelling binds.
    assert_eq!(
        bound("x/src/m.cpp"),
        BTreeSet::from(["compat/linux/types.h", "include/liba/pub.hpp"])
    );
    // The header gets the import edge only: it picks no callee out of the two that define it.
    let calls = ext.edges.iter().filter(|e| e.relation.as_str() == "calls");
    assert_eq!(calls.count(), 0);
}

/// D-238: a header found by path suffix is evidence for no call or reference: every other edge
/// is the one an include of no corpus file gives.
#[test]
fn include_by_suffix_changes_no_other_edge_d238() {
    kinds::register_kinds();
    let tree: &[(&str, &str)] = &[
        (
            "include/pkg/status.h",
            "#include \"pkg/impl/status.h\"\n#include \"pkg/impl/config.h\"\n",
        ),
        (
            "include/pkg/impl/status.h",
            "class Status { public: Status(int c) {} };\n",
        ),
        (
            "include/pkg/impl/config.h",
            "namespace util { typedef int Status; }\n",
        ),
        (
            "include/pkg/impl/serialize.h",
            "#include \"pkg/status.h\"\n#include \"pkg/impl/config.h\"\n\
             inline Status go() { return Status(1); }\n",
        ),
        (
            "include/hook.h",
            "struct hook_opt { int n; };\nvoid hook_opt(struct hook_opt *o);\n\
             class Base { public: void run() {} };\n\
             class writer { public: void print(int x) {} };\n",
        ),
        (
            "src/hook.c",
            "#include \"hook.h\"\nvoid hook_opt(struct hook_opt *o) {}\n",
        ),
        (
            "src/use.c",
            "#include \"hook.h\"\nvoid go(void) { hook_opt(0); }\n",
        ),
        (
            "test/t.cc",
            "#include \"hook.h\"\nclass D : public Base { void f(Base *b) { fmt::print(1); run(); b->run(); } };\n",
        ),
        ("other/base.h", "class Base { public: void run() {} };\n"),
    ];
    // Every include renamed to a header the corpus lacks is the corpus main reads.
    let edges = |missing: bool| -> Vec<(String, String, String)> {
        let root = TempDir::new();
        for (f, src) in tree {
            let src = if missing {
                src.replace(".h\"", ".gone.h\"")
            } else {
                src.to_string()
            };
            root.write(f, src.as_bytes());
        }
        let results: Vec<_> = tree
            .iter()
            .map(|(f, _)| file(root.path(), f).unwrap_or_else(|e| panic!("File({f}): {e}")))
            .collect();
        let files: Vec<String> = tree.iter().map(|(f, _)| f.to_string()).collect();
        let mut out: Vec<_> = resolve(&results, &files, 1)
            .edges
            .iter()
            .filter(|e| !e.relation.as_str().starts_with("imports"))
            .map(|e| {
                (
                    e.source.to_string(),
                    e.relation.as_str().to_string(),
                    e.target.to_string(),
                )
            })
            .collect();
        out.sort();
        out
    };
    assert_eq!(edges(false), edges(true));
}

// D-401 (#490): upstream binds the type `Widget` to the same-file function `widget()`, whose id
// folds to the same text. Here the reference stays on the type.
#[test]
fn a_type_is_not_bound_to_a_function_that_folds_to_its_name_d401() {
    let edges = crate::extract::tests::util::resolve_src(&[
        (
            "p.c",
            "int widget(void) { return 0; }\nWidget *a(void) { return 0; }\n",
        ),
        ("t.hpp", "class Widget {};\n"),
    ])
    .1;
    let refs: Vec<_> = edges
        .iter()
        .filter(|[_, r, _]| r == "references")
        .map(|[s, _, t]| format!("{s} {t}"))
        .collect();
    assert_eq!(refs, ["p.c:a() t.hpp:Widget"], "{edges:?}");
}
