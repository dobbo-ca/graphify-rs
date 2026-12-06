//! graphify-rs-0gc.24 (D-097): Java and Kotlin imports by full name, from upstream's `jvm`
//! fixture (`d99/fx/jvm`).

use crate::extract::{file_from_bytes, resolve};
use crate::model::Confidence;

/// (source label, relation, target label, confidence) of every resolved edge.
fn edges(srcs: &[(&str, &str)]) -> Vec<(String, String, String, Confidence)> {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(rel, _)| (*rel).to_string()).collect();
    let ext = resolve(&results, &files, 1);
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map(|n| n.label.clone())
            .unwrap_or_else(|| format!("?{id}"))
    };
    ext.edges
        .iter()
        .map(|e| {
            (
                label(&e.source),
                e.relation.as_str().to_string(),
                label(&e.target),
                e.confidence,
            )
        })
        .collect()
}

fn has(got: &[(String, String, String, Confidence)], s: &str, r: &str, t: &str, c: Confidence) {
    assert!(
        got.iter()
            .any(|e| e.0 == s && e.1 == r && e.2 == t && e.3 == c),
        "missing {s} --{r}--> {t} ({c:?}); got {got:?}"
    );
}

const JVM: &[(&str, &str)] = &[
    (
        "src/BaseScreen.kt",
        "package com.example.ui\nopen class BaseScreen { fun show() {} }\n",
    ),
    (
        "src/JavaUser.java",
        "package com.example.app;\nimport com.example.util.Logger;\nimport com.example.ui.BaseScreen;\npublic class JavaUser extends BaseScreen { public void run() { Logger.info(\"java\"); show(); } }\n",
    ),
    (
        "src/KotlinUser.kt",
        "package com.example.app\nimport com.example.util.Logger\nimport com.example.ui.BaseScreen\nclass KotlinUser : BaseScreen() { fun run() { Logger.info(\"kotlin\") } }\n",
    ),
    (
        "src/Logger.java",
        "package com.example.util;\npublic class Logger { public static void info(String m) { System.out.println(m); } }\n",
    ),
];

#[test]
fn jvm_imports_resolve_to_corpus_types() {
    let got = edges(JVM);
    for f in ["JavaUser.java", "KotlinUser.kt"] {
        has(&got, f, "imports", "BaseScreen", Confidence::EXTRACTED);
        has(&got, f, "imports", "Logger", Confidence::EXTRACTED);
        has(&got, f, "imports", "Logger.java", Confidence::EXTRACTED);
    }
    assert!(
        !got.iter().any(|e| e.2.starts_with("com.example")),
        "a stub of a full name is left: {got:?}"
    );
}

#[test]
fn jvm_inherits_and_calls_are_extracted() {
    let got = edges(JVM);
    has(
        &got,
        "JavaUser",
        "inherits",
        "BaseScreen",
        Confidence::EXTRACTED,
    );
    has(
        &got,
        "KotlinUser",
        "inherits",
        "BaseScreen",
        Confidence::EXTRACTED,
    );
    has(
        &got,
        "JavaUser.run()",
        "calls",
        "Logger.info()",
        Confidence::EXTRACTED,
    );
    has(
        &got,
        "KotlinUser.run()",
        "calls",
        "Logger.info()",
        Confidence::EXTRACTED,
    );
}

// Two types of one name: the import picks its own package's.
#[test]
fn jvm_import_picks_the_named_package() {
    let got = edges(&[
        ("a/Util.java", "package a;\npublic class Util { }\n"),
        ("b/Util.java", "package b;\npublic class Util { }\n"),
        (
            "c/User.java",
            "package c;\nimport b.Util;\nclass User extends Util { }\n",
        ),
    ]);
    let user = got
        .iter()
        .find(|e| e.0 == "User" && e.1 == "inherits")
        .expect("inherits edge");
    assert_eq!(user.3, Confidence::EXTRACTED);
}

// An import outside the corpus keeps its stub.
#[test]
fn jvm_external_import_keeps_stub() {
    let got = edges(&[(
        "c/User.java",
        "package c;\nimport java.util.List;\nclass User { }\n",
    )]);
    has(
        &got,
        "User.java",
        "imports",
        "java.util.List",
        Confidence::EXTRACTED,
    );
}
