//! graphify-rs-0gc.78 (D-140; upstream 0.9.126 #5550, #5551, #5581, `tests/test_cpp_nested_and_cli.py`):
//! export macros are blanked in code only, a declaration's leading export macro is blanked, and a
//! closed `/* */` inside a `#define` is blanked.

use std::collections::BTreeSet;

use crate::extract::cpp::blank_cpp_export_macros;
use crate::extract::cpp_blank::{blank_decl_macros, blank_define_comments, blank_qml_macros};
use crate::extract::file_from_bytes;

fn labels(rel: &str, src: &str) -> BTreeSet<String> {
    crate::extract::kinds::register_kinds();
    file_from_bytes(rel, src.as_bytes())
        .nodes
        .into_iter()
        .map(|n| n.label.to_string())
        .collect()
}

fn refs(rel: &str, src: &str) -> BTreeSet<(String, String)> {
    crate::extract::kinds::register_kinds();
    file_from_bytes(rel, src.as_bytes())
        .type_refs
        .into_iter()
        .map(|r| (r.from_id.to_string(), r.name.to_string()))
        .collect()
}

fn decl(src: &str) -> String {
    let out = blank_decl_macros(src.as_bytes()).unwrap_or_else(|| src.as_bytes().to_vec());
    assert_eq!(out.len(), src.len());
    String::from_utf8(out).unwrap()
}

#[test]
fn export_macro_in_a_comment_keeps_the_return_type_reference() {
    let def = "DWORD Widget::run() { return 0; }\n";
    let control = refs("control.cpp", def);
    for comment in [
        "// Implementation of the Widget class\n",
        "// Implementation of the Widget struct\n",
        "// Implementation of the Widget class\r\n",
        "// see class\n// Implementation of the Widget class\n",
        "/* the Widget class */\n",
        "const char *s = \"the Widget class\";\n",
    ] {
        let src = format!("{comment}{def}");
        let out = blank_cpp_export_macros(src.as_bytes());
        assert_eq!(out, src.as_bytes(), "blanked in {comment:?}");
        let want: BTreeSet<_> = control.iter().filter(|r| r.1 == "DWORD").collect();
        assert!(!want.is_empty(), "control has no DWORD reference");
        let got = refs("commented.cpp", &src);
        assert!(got.iter().any(|r| r.1 == "DWORD"), "{comment:?}: {got:?}");
    }
}

#[test]
fn export_macro_after_a_directive_comment_keeps_the_return_type_reference() {
    let src = "#include \"w.h\" // the Widget class\nDWORD Widget::run() { return 0; }\n";
    assert_eq!(blank_cpp_export_macros(src.as_bytes()), src.as_bytes());
    assert!(refs("directive.cpp", src).iter().any(|r| r.1 == "DWORD"));
}

#[test]
fn export_macro_class_in_code_is_still_blanked() {
    let src = "// c\nclass API\nWidget : public Base {};\n";
    let out = blank_cpp_export_macros(src.as_bytes());
    assert_eq!(
        out,
        "// c\nclass    \nWidget : public Base {};\n".as_bytes()
    );
}

#[test]
fn export_macro_on_a_declaration_is_blanked() {
    assert_eq!(
        decl("MYLIB_EXPORT uint64_t compute(int x);\n"),
        "             uint64_t compute(int x);\n"
    );
    assert_eq!(
        decl("extern MYLIB_API int counter;\n"),
        "extern           int counter;\n"
    );
    assert_eq!(
        decl("namespace n {\nMYLIB_EXPORT\nuint64_t\ncompute(int x);\n}\n"),
        "namespace n {\n            \nuint64_t\ncompute(int x);\n}\n"
    );
}

#[test]
fn export_decl_macro_keeps_defines_lookalikes_literals_and_class_names() {
    let src = "#define MYLIB_API __declspec(dllexport)\nMYLIB_API int f();\nDWORD WINAPI run(void*);\nEXPORT int g();\n";
    let want = "#define MYLIB_API __declspec(dllexport)\n          int f();\nDWORD WINAPI run(void*);\nEXPORT int g();\n";
    assert_eq!(decl(src), want);
    for keep in [
        "// MYLIB_API int f();\n",
        "/* MYLIB_API int f(); */\n",
        "const char *s = \"MYLIB_API int\";\n",
        "const char *r = R\"x(MYLIB_API int)x\";\n",
        "class MODULE_API var{1};\n",
        "struct\n  MODULE_API v;\n",
    ] {
        assert_eq!(decl(keep), keep);
    }
}

#[test]
fn export_macro_on_a_definition_adds_no_phantom_node() {
    let body = "uint64_t helper(int x)\n{\n    return x;\n}\n\nvoid plain() {}\n";
    let with = labels("b.cpp", &format!("MYLIB_EXPORT {body}"));
    assert!(!with.contains("MYLIB_EXPORT"), "{with:?}");
    let control = labels("c.cpp", body);
    assert_eq!(with.len(), control.len(), "{with:?} vs {control:?}");
}

/// #371: a CUDA specifier is neither a field nor a type, and hides no method.
#[test]
fn cuda_specifiers_make_no_node() {
    let with = "struct Block {\n  static __device__ __forceinline__ unsigned int id() { return x; }\n  __host__ __device__ ~Block() {}\n  __device__ int put(int v) const;\n  int x;\n};\n__global__ void run(__shared__ int *p) {}\n";
    let mut without = with.to_string();
    for s in [
        "__device__ ",
        "__forceinline__ ",
        "__host__ ",
        "__global__ ",
        "__shared__ ",
    ] {
        without = without.replace(s, "");
    }
    let got = labels("a.hpp", with);
    assert!(got.contains("Block.id()"), "{got:?}");
    assert_eq!(got, labels("a.hpp", &without));
    for keep in [
        "int f() __attribute__((__noinline__));\n",
        "#define HD __host__ __device__ int\n",
        "// __device__ int f();\n",
        "struct A { __device__ operator float() const { return get(); } };\n",
        "struct A { __device__ explicit operator ns::T*(); };\n",
        "template <> inline __device__ detail::dim getDim<0>() { return x; }\n",
        "int a;\ntemplate < >\n__host__ __device__ int f<1>();\n",
    ] {
        assert_eq!(decl(keep), keep);
    }
}

fn define(src: &str) -> Option<String> {
    blank_define_comments(src.as_bytes()).map(|b| String::from_utf8(b).unwrap())
}

#[test]
fn define_comment_is_blanked_keeping_newlines_and_splices() {
    assert_eq!(
        define("#define V 1 /* c */ + 2\ninline void f() {}\n").unwrap(),
        "#define V 1         + 2\ninline void f() {}\n"
    );
    assert_eq!(
        define("#define FOO(x) \\\n  /* long \\\n  comment */ \\\n  body(x)\nvoid f() {}\n")
            .unwrap(),
        "#define FOO(x) \\\n          \\\n             \\\n  body(x)\nvoid f() {}\n"
    );
    assert_eq!(
        define("#define V 1 /* c */ + 2\r\ninline void f() {}\r\n").unwrap(),
        "#define V 1         + 2\r\ninline void f() {}\r\n"
    );
    assert!(define("#define V 1'000 /* c */ + 2'000\n").is_some());
    assert!(define("\t  #  define V 1 /* c */ + 2\n").is_some());
    assert!(
        define("#define A 1 /* a */ + /* b */ 2\n")
            .unwrap()
            .matches("/*")
            .count()
            == 0
    );
}

#[test]
fn define_comment_markers_in_strings_comments_and_other_directives_stay() {
    for keep in [
        "#define S \"/* not */\"\ninline void f() {}\n",
        "const char *s = \"#define V 1 /* not */\";\n/*\n#define V 1 /* still not a directive\n*/\n",
        "const char *raw = R\"tag(\n#define V 1 /* not */\n)tag\";\n",
        "#define LINE 1 // c\n",
        "#define X 1 // /* not block */\n",
        "#if FLAG /* c */ && \\\n  OTHER\nint value;\n#endif\n",
        "#include <a/*b*/c.h>\n",
        "#define OPEN 1 /* never closed\nint x;\n",
        "int x = 1 \\\n# define X 2 /* c */\n",
    ] {
        assert_eq!(define(keep), None, "{keep:?}");
    }
}

#[test]
fn a_define_comment_does_not_hide_the_function_after_it() {
    let src = "#define RUN(x) \\\n  do { \\\n    run(x); /* c */ \\\n  } while(0)\ninline void real_function() {}\n";
    assert!(labels("c.hpp", src).contains("real_function()"));
}

#[test]
fn qml_macros_are_blanked_in_code_only() {
    let qml = |s: &str| {
        let out = blank_qml_macros(s.as_bytes()).unwrap_or_else(|| s.as_bytes().to_vec());
        assert_eq!(out.len(), s.len());
        String::from_utf8(out).unwrap()
    };
    for line in [
        "  QML_ELEMENT",
        "QML_UNCREATABLE(\"a (b) \\\" )\");",
        "\tQML_NAMED_ELEMENT(Foo) ;",
    ] {
        for tail in ["", "\r", " // exposed", " /* x */"] {
            let src = format!("{line}{tail}\nint x;\n");
            let want = format!("{}{tail}\nint x;\n", " ".repeat(line.len()));
            assert_eq!(qml(&src), want);
        }
    }
    for src in [
        "// QML_ELEMENT\n",
        "/*\nQML_ELEMENT\n*/\n",
        "const char *s = R\"(\nQML_ELEMENT\n)\";\n",
        "#define QML_THING\n",
        "int x = QML_VALUE;\n",
        "QML_FOO(a) void keep();\n",
        "QML_ELEMENT void keep();\n",
        "QML_ELEMENTS\n",
    ] {
        assert_eq!(qml(src), src);
    }
}

/// #1010: the class around the macros keeps its name and its methods.
#[test]
fn qml_class_keeps_its_members() {
    for (macro_line, end) in [("QML_ELEMENT", "\n"), ("QML_ELEMENT // exposed", "\r\n")] {
        let src = [
            "class Backend final : public QObject {",
            "    Q_OBJECT",
            macro_line,
            "    QML_UNCREATABLE(\"Backend is provided by the application (see main).\")",
            "    Q_PROPERTY(QString name READ name CONSTANT)",
            "    Q_PROPERTY(QString path READ path NOTIFY pathChanged)",
            "public:",
            "    QString name() const { return name_; }",
            "    Q_INVOKABLE void save();",
            "signals:",
            "    void pathChanged();",
            "};",
            "",
        ]
        .join(end);
        crate::extract::kinds::register_kinds();
        let nodes = file_from_bytes("Backend.h", src.as_bytes()).nodes;
        let at = |label: &str| {
            let n = nodes.iter().find(|n| n.label == label);
            n.map(|n| n.source_location.to_string())
        };
        assert_eq!(at("Backend").as_deref(), Some("L1"), "{nodes:?}");
        assert_eq!(at("Backend.name()").as_deref(), Some("L8"), "{nodes:?}");
    }
}

#[test]
fn unclosed_quotes_and_runs_of_cuda_markers_stay_fast() {
    let n = 200_000;
    let raws: String = (0..n).map(|i| format!("R\"{i:x}(")).collect();
    for src in [
        format!("__host__ int f();{}", "\\'".repeat(n)),
        format!("__host__ int f();'\n{}'", "\\'".repeat(n)),
        format!("#define A {}\n__host__ int f();", "\\'/*".repeat(n)),
        format!("#define A {}\n__host__ int f();", "R\"(".repeat(n)),
        format!("#define A {raws}\n__host__ int f();"),
        format!("#define A {}\n__host__ int f();", "R\"".repeat(n)),
        "__host__ a ".repeat(30_000),
        format!("{} operator int();", "__host__ a ".repeat(30_000)),
    ] {
        let start = std::time::Instant::now();
        decl(&src);
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    }
}
