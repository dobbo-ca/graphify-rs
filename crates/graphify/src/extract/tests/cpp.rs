//! graphify-go `internal/extract/cpp_test.go`. Not ported here: `TestCppHeaderRoutesToCppExtractor`
//! moved to the extract-core tests (ihc.16): it tests `isCppHeader`, `extract.go:316`.

use std::collections::{BTreeMap, BTreeSet};

use super::{blank_cpp_export_macros, extract_cpp};
use crate::extract::{file_from_bytes, resolve};
use crate::testutil::testdata;

#[test]
fn test_extract_cpp() {
    crate::extract::kinds::register_kinds();
    let root = testdata().join("extract").join("cppproj");
    let files = ["util/math.cpp", "web/server.cpp"];

    // C++ dispatch is wired centrally; call extractCpp directly here so the test
    // is self-contained.
    let mut results = Vec::new();
    for f in files {
        let src = std::fs::read(root.join(f)).unwrap_or_else(|e| panic!("ReadFile({f}): {e}"));
        results.push(extract_cpp(f, &src).expect("parse budget"));
    }
    let files: Vec<String> = files.iter().map(|f| f.to_string()).collect();
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    let ext = resolve(&results, &files, workers);

    let labels: BTreeSet<&str> = ext.nodes.iter().map(|n| n.label.as_str()).collect();
    let id2label: BTreeMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    for want in [
        "math.cpp",
        "server.cpp",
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
    // Inline method scoped under its class, with a contains edge.
    assert!(
        has("Server", "method", "Server.start()"),
        "expected Server --contains--> Server.start"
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

    // External import edge for <string>.
    let imports = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "imports")
        .count();
    assert!(imports > 0, "no external import edges (expected string)");
}

// An export macro between `class`/`struct` and the name must not hide the type.
#[test]
fn test_cpp_export_macro_class() {
    crate::extract::kinds::register_kinds();
    let src = "class Base {};\n".to_string()
        + "class Q_CORE_EXPORT\nWidget : public Base { public: void show() {} };\n"
        + "struct API Thing { int x; };\n"
        + "class MY_WIDGET final : public Base {};\n"
        + "class MACRO OTHER final : public Base {};\n"
        + "void F() {\n  for (class API v : items) {}\n  class API w{1};\n}\n";
    let out = blank_cpp_export_macros(src.as_bytes());
    let out_s = std::str::from_utf8(&out).expect("blanking keeps ASCII input ASCII");
    assert!(
        out.len() == src.len()
            && out_s.contains("class              \nWidget")
            && out_s.contains("(class API v :")
            && out_s.contains("class API w{1}"),
        "blanking changed offsets or touched a variable:\n{out_s}"
    );

    let res = file_from_bytes("w.h", src.as_bytes());
    let labels: BTreeMap<&str, &str> = res
        .nodes
        .iter()
        .map(|n| (n.label.as_str(), n.source_location.as_str()))
        .collect();
    for want in ["Widget", "Widget.show()", "Thing", "MY_WIDGET", "OTHER"] {
        assert!(
            labels.contains_key(want),
            "missing node {want:?} in {labels:?}"
        );
    }
    assert_eq!(labels.get("Thing"), Some(&"L4"), "Thing at wrong line");
    let inherits = res
        .type_refs
        .iter()
        .any(|r| r.from_id == "w_h_widget" && r.name == "Base" && r.relation == "inherits");
    assert!(
        inherits,
        "no Widget inherits Base ref in {:?}",
        res.type_refs
    );
}

// The keyword scan must blank exactly what one unanchored regexp pass did.
// (Go draws the inputs from math/rand seed 1; this draws them from gostd's PCG with seed 1. The
// test is a property over the same token set, so the source does not matter. Go's
// `strings.TrimSpace` is `trim_ascii` here: no token holds a non-ASCII space.)
#[test]
fn test_cpp_export_macro_scan_matches_regexp() {
    let re = gostd::regexp::Regexp::must_compile(
        r"\b(?:class|struct)\s+((?:[A-Z][A-Z0-9_]*\s+)+)([A-Za-z_]\w*(?:\s+final)?\s*)([:{])",
    );
    let reference = |src: &[u8]| -> Vec<u8> {
        let mut out = src.to_vec();
        for m in re.find_all_submatch_index(src, -1) {
            let g = |i: usize| m[i].expect("group");
            let (m0, (m2, m3), (m4, m5), (m6, m7)) = (g(0).0, g(1), g(2), g(3));
            if src[..m0].trim_ascii().ends_with(b"(") {
                continue;
            }
            let rest = src[m7..].trim_ascii();
            if src[m6] == b'{' && !rest.is_empty() && b"0123456789\"'-".contains(&rest[0]) {
                continue;
            }
            let mut end = m3;
            if src[m4..m5].trim_ascii() == b"final" {
                let t = src[m2..m3].trim_ascii();
                // Go `m[2] + strings.LastIndexAny(..) + 1`: -1 (no space) gives m[2].
                end = m2
                    + t.iter()
                        .rposition(|c| b" \t\r\n".contains(c))
                        .map_or(0, |i| i + 1);
            }
            for c in &mut out[m2..end] {
                if *c != b'\r' && *c != b'\n' {
                    *c = b' ';
                }
            }
        }
        out
    };
    let toks: [&[u8]; 22] = [
        b"class ",
        b"struct\n",
        b"class",
        b" ",
        b"\n",
        b"\t",
        b"API ",
        b"A_B2 ",
        b"API",
        b"Foo",
        b"Foo ",
        b"final ",
        b":",
        b"{",
        b" {",
        b"(",
        b"1",
        b"x",
        b"_",
        "\u{e9}".as_bytes(),
        b"\xff",
        b";",
    ];
    let mut rng = gostd::pcg::Rand::new(gostd::pcg::PcgSource::new(1));
    let mut blanked = 0;
    for _ in 0..200_000 {
        let mut src = Vec::new();
        let mut n = rng.intn(14);
        while n >= 0 {
            src.extend_from_slice(toks[rng.intn(toks.len() as i64) as usize]);
            n -= 1;
        }
        let (got, want) = (blank_cpp_export_macros(&src), reference(&src));
        assert!(got == want, "{src:?}: got {got:?}, want {want:?}");
        if got != src {
            blanked += 1;
        }
    }
    assert!(
        blanked >= 100,
        "only {blanked} inputs blanked: the generator no longer reaches the match"
    );
}

/// smoke; the real checks are the ihc.18-ignored tests
#[test]
fn test_extract_cpp_smoke() {
    crate::extract::kinds::register_kinds();
    let root = testdata().join("extract").join("cppproj");
    let mut srcs: Vec<(String, Vec<u8>)> = ["util/math.cpp", "web/server.cpp"]
        .iter()
        .map(|f| (f.to_string(), std::fs::read(root.join(f)).unwrap()))
        .collect();
    for (rel, src) in [
        (
            "w.hpp",
            "#ifndef W_HPP\n#include \"dep.hpp\"\nnamespace ns {\n#ifdef FEATURE\nclass Widget : public Base {\npublic:\n  void draw() {}\n#if EXTRA\n  void extra() { draw(); }\n#endif\n};\ntemplate <typename T> T tmpl(T v) { return v; }\n#endif\n}\nextern \"C\" {\nint c_api(void) { return 0; }\n}\n#endif\n",
        ),
        ("dep.hpp", "class Base {};\n"),
        (
            "e.cpp",
            "extern \"C\" int single_extern(void) { return plain_extern(); }\n",
        ),
        ("n.hpp", "typedef struct Named { int a; } NamedT;\n"),
        ("src/shape.cpp", "void cv::fitEllipse(int a) {}\n"),
        ("p.h", "class Msg;\nclass Msg { public: void run(); };\n"),
        ("p.cc", "void Msg::run() {}\n"),
        (
            "lib/foo.cpp",
            "#include \"foo.h\"\nvoid Foo::bar() { baz(); }\n",
        ),
        (
            "shape.cpp",
            "#include \"types.hpp\"\n#include <vector>\nclass Shape : public geo::Base<geo::Dep>, public Missing {\n  std::vector<geo::Point> pts;\n  Unknown (*cb)(int);\n  geo::Point center(const geo::Point &p, std::string s) { return p; }\n};\ntemplate <typename T, class U = geo::Dep>\nT ident(T v, geo::Point q, U u) { return v; }\n",
        ),
        (
            "w.h",
            "class Q_CORE_EXPORT\nWidget : public Base { public: void show() {} };\n",
        ),
    ] {
        srcs.push((rel.to_string(), src.as_bytes().to_vec()));
    }
    for (rel, src) in &srcs {
        assert!(extract_cpp(rel, src).is_some(), "extract_cpp({rel})");
        let res = file_from_bytes(rel, src);
        assert!(!res.nodes.is_empty(), "{rel}: no file node");
    }
}

/// #371: a call is in a local class when a class or function in the body holds it, not the body
/// itself, and not when it only comes after one.
#[test]
fn a_receiver_in_a_local_class_gets_no_type() {
    let src = "void f(A& a) {\n  a.x();\n  struct L { void g(A& a) { a.y(); } };\n  a.z();\n}\n";
    let r = crate::extract::file_from_bytes("a.cpp", src.as_bytes());
    let x: Vec<&str> = (r.cpp_types.iter())
        .filter(|t| t.starts_with("X\ta_cpp_f\t"))
        .map(String::as_str)
        .collect();
    assert_eq!(x, ["X\ta_cpp_f\t4\ta"]);
}

/// #371: a capture the parse leaves outside a lambda hides its name in the whole function, not
/// only in the `catch` block it is in.
#[test]
fn a_capture_in_a_catch_block_keeps_no_calls_edge() {
    let src = "void make() {}\nvoid f() {\n  try {} catch (...) { [make = 3]; }\n  make();\n}\n";
    let r = crate::extract::file_from_bytes("a.cpp", src.as_bytes());
    assert!(
        !r.calls
            .iter()
            .any(|c| r.call_text[c.callee as usize] == "make")
    );
}

/// #371: the regexp runs only when a line may start a test; an indented one still counts.
#[test]
fn a_test_case_at_a_line_start_is_found() {
    let src = "int x; // TEST_CASE(\"no\")\n \tSCENARIO(\"yes\") {\n}\n";
    let r = crate::extract::file_from_bytes("a.cpp", src.as_bytes());
    let got: Vec<&str> = (r.nodes.iter())
        .map(|n| &*n.label)
        .filter(|l| l.starts_with('"'))
        .collect();
    assert_eq!(got, ["\"yes\""]);
}

/// Each `using` and `typedef` climbed to the root, and each step of a climb starts at the root.
#[test]
fn aliases_in_deep_scopes_stay_fast() {
    crate::extract::kinds::register_kinds();
    let n = 500;
    for (open, close) in [
        ("namespace a {\nusing b = int;\n", "}\n"),
        ("#if A\ntypedef int b;\n", "#endif\n"),
        ("namespace a {\nusing c::d;\nclass b;\n", "}\n"),
    ] {
        let src = open.repeat(n) + &close.repeat(n);
        let start = std::time::Instant::now();
        crate::testutil::on_worker_stack(|| extract_cpp("a.cpp", src.as_bytes()));
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    }
}
