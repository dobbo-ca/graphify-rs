//! D-203: `.cu`, `.cuh` and `.metal` go through the C++ extractor (upstream `extract.py:12270`),
//! their execution-space and address-space words make no node, and an out-of-line constructor or
//! destructor is labelled `Scope::name()`.

use std::collections::BTreeSet;

use crate::extract::file_from_bytes;

fn labels(rel: &str, src: &str) -> BTreeSet<String> {
    file_from_bytes(rel, src.as_bytes())
        .nodes
        .into_iter()
        .map(|n| n.label)
        .collect()
}

#[test]
fn cuda_file_is_read_and_qualifiers_are_no_types() {
    let got = labels(
        "sample.cu",
        "struct Vec3 { float x; };\n__device__ float dot(const Vec3& a) { return a.x; }\n\
         __global__ void saxpy(int n) {}\nint main() { return 0; }\n",
    );
    for want in ["Vec3", "x", "dot()", "saxpy()", "main()"] {
        assert!(got.contains(want), "want {want}, got {got:?}");
    }
    assert!(
        !got.contains("__device__") && !got.contains("__global__"),
        "{got:?}"
    );
}

#[test]
fn metal_file_is_read_and_qualifiers_are_no_types() {
    let got = labels(
        "sample.metal",
        "struct Vec3 { float x; };\nfloat dot3(Vec3 a) { return a.x; }\n\
         kernel void saxpy(device float* y [[buffer(0)]]) {}\n",
    );
    for want in ["Vec3", "x", "dot3()", "saxpy()"] {
        assert!(got.contains(want), "want {want}, got {got:?}");
    }
    for no in ["kernel", "device"] {
        assert!(!got.contains(no), "{no} is no type: {got:?}");
    }
}

#[test]
fn a_qualifier_word_is_a_type_in_plain_cpp() {
    let got = labels("a.cpp", "struct kernel {};\nvoid f(kernel k) {}\n");
    assert!(got.contains("kernel") && got.contains("f()"), "{got:?}");
}

#[test]
fn out_of_line_constructor_and_destructor_keep_the_scope_label() {
    let got = labels(
        "a.cpp",
        "Foo::Foo() {}\nFoo::~Foo() {}\nvoid Foo::run() {}\n",
    );
    for want in ["Foo::Foo()", "Foo::~Foo()", "Foo.run()"] {
        assert!(got.contains(want), "want {want}, got {got:?}");
    }
}

#[test]
fn in_class_ctor_declaration_adds_no_dot_label_beside_the_out_of_line_one() {
    let got = labels(
        "a.cpp",
        "class Foo { public: Foo(); ~Foo(); };\nFoo::Foo() {}\nFoo::~Foo() {}\n",
    );
    assert!(got.contains("Foo::Foo()"), "{got:?}");
    assert!(!got.contains("Foo.Foo()"), "{got:?}");
}

#[test]
fn using_is_no_import_in_a_gpu_file_but_stays_in_cpp() {
    let src = "#include <metal_stdlib>\nusing namespace metal;\nfloat f() { return 1; }\n";
    let specs = |rel: &str| -> Vec<String> {
        file_from_bytes(rel, src.as_bytes())
            .imps
            .into_iter()
            .map(|i| i.spec)
            .collect()
    };
    for rel in ["a.metal", "a.cu", "a.cuh"] {
        assert_eq!(specs(rel), ["metal_stdlib"], "{rel}");
    }
    assert!(specs("a.cpp").contains(&"metal".to_string()));
}
