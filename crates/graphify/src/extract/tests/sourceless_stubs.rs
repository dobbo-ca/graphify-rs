//! D-201: the sourceless nodes upstream 0.9.126 makes and graphify-rs did not: Scala file-scope
//! types, PHP group `use` and `self`, Rust `Self::Output`, Verilog instances, the Java FQN stub of
//! an explicit import, and the file node of a `import('./x')` that names no file.

use crate::extract::{Result, file_from_bytes, resolve};

/// `relation source -> target [target source_file]` of every edge of the corpus, sorted.
fn edges(srcs: &[(&str, &str)]) -> Vec<String> {
    crate::extract::kinds::register_kinds();
    let mut results = vec![Result::default()];
    let mut files: Vec<String> = Vec::new();
    for (f, s) in srcs {
        results.push(file_from_bytes(f, s.as_bytes()));
        files.push(f.to_string());
    }
    files.sort();
    let out = resolve(&results, &files, 1);
    let label = |id: &str| {
        out.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| format!("{}|{}", n.label, n.source_file))
    };
    let mut v: Vec<String> = out
        .edges
        .iter()
        .filter(|e| !matches!(e.relation.as_str(), "contains" | "method" | "defines"))
        .map(|e| {
            format!(
                "{} {} -> {}",
                e.relation.as_str(),
                label(&e.source).split('|').next().unwrap_or_default(),
                label(&e.target)
            )
        })
        .collect();
    v.sort();
    v
}

#[test]
fn scala_file_scope_type_refs() {
    // engine.py:11374: a file-scope `type`, `val` or `var` references the types it names.
    let got = edges(&[(
        "a.scala",
        "type A = Foo | Bar\nval x: Baz = null\nvar y: List[Qux] = Nil\n",
    )]);
    for t in ["Foo", "Bar", "Baz", "Qux"] {
        assert!(
            got.contains(&format!("references a.scala -> {t}|")),
            "{t}: {got:?}"
        );
    }
}

#[test]
fn php_group_use_and_self() {
    // resolution.py:5760: a group clause is `prefix\name`; extract.py `_php_collect_type_refs`:
    // `self` is a type name like any other.
    let got = edges(&[(
        "a.php",
        "<?php\nuse Foo\\Q\\{One, Two as Three};\nclass A { function f(self $a): self {} }\n",
    )]);
    for want in [
        "imports a.php -> Foo\\Q\\One|",
        "imports a.php -> Foo\\Q\\Two|",
        "references A.f() -> self|",
    ] {
        assert!(got.iter().any(|g| g == want), "{want}: {got:?}");
    }
}

#[test]
fn php_group_function_clause_is_bare() {
    // extract.py `_import_php`: an in-clause `function`/`const` imports the bare name, or its alias.
    let got = edges(&[(
        "a.php",
        "<?php\nuse Foo\\Bar\\{Baz, function qux, function fn3 as baz3, const QUX};\n",
    )]);
    for want in ["Foo\\Bar\\Baz", "qux", "baz3", "qux"] {
        assert!(
            got.iter()
                .any(|g| g.starts_with("imports a.php -> ") && g.contains(want)),
            "{want}: {got:?}"
        );
    }
    assert!(
        !got.iter()
            .any(|g| g.contains("Foo\\Bar\\qux") || g.contains("fn3")),
        "{got:?}"
    );
}

#[test]
fn rust_associated_type_is_a_reference() {
    // rust.py:86: the last segment of a path names the type.
    let got = edges(&[(
        "a.rs",
        "trait Add { type Output; fn add(self) -> Self::Output; }\n",
    )]);
    assert!(
        got.iter().any(|g| g == "references Add.add() -> Output|"),
        "{got:?}"
    );
}

#[test]
fn verilog_module_instance() {
    // verilog.py:351: an instance of a module of the file is `instantiates` of it, of another a
    // stub the corpus may bind.
    let got = edges(&[(
        "a.v",
        "module leaf(); endmodule\nmodule top();\n  leaf u0();\n  other u1();\nendmodule\n",
    )]);
    assert!(
        got.iter().any(|g| g == "instantiates top -> leaf|a.v"),
        "{got:?}"
    );
    assert!(
        got.iter().any(|g| g == "instantiates top -> other|"),
        "{got:?}"
    );
}

#[test]
fn java_explicit_import_of_an_unknown_type_is_its_fqn() {
    // resolution.py:5395: the import and the reference both end on a stub labelled by the FQN.
    let got = edges(&[
        (
            "A.java",
            "package x;\nimport android.content.Context;\nclass A { void f(Context c) {} }\n",
        ),
        (
            "B.java",
            "package x;\nimport android.content.Context;\nclass B {}\n",
        ),
    ]);
    for want in [
        "imports A.java -> android.content.Context|",
        "imports B.java -> android.content.Context|",
        "references A.f() -> android.content.Context|",
    ] {
        assert!(got.iter().any(|g| g == want), "{want}: {got:?}");
    }
}

#[test]
fn dynamic_import_of_a_missing_file_is_a_file_node() {
    // extract.py:2902: the stub is labelled by the specifier, at the path it names.
    let got = edges(&[(
        "src/a.ts",
        "async function f() { return import('./x.js'); }\n",
    )]);
    assert!(
        got.iter()
            .any(|g| g == "dynamic_import a.ts -> ./x.js|src/x.js"),
        "{got:?}"
    );
    assert!(
        got.iter()
            .any(|g| g == "imports_from f() -> ./x.js|src/x.js"),
        "{got:?}"
    );
}
