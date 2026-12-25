//! D-360 (#427): the family guard filters the candidates before the pick. D-361 (#377): a Python
//! base that the source names is EXTRACTED.

use crate::extract::{file_from_bytes, resolve};

/// (source file, relation, target file, target label, confidence) of every edge between files
/// and labels.
fn edges(srcs: &[(&str, &str)]) -> Vec<(String, String, String, String, String)> {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    let ext = resolve(&results, &files, 1);
    let node = |id: &str| ext.nodes.iter().find(|n| n.id == id);
    ext.edges
        .iter()
        .filter_map(|e| {
            let t = node(&e.target)?;
            Some((
                e.source_file.to_string(),
                e.relation.to_string(),
                t.source_file.to_string(),
                t.label.to_string(),
                e.confidence.as_str().to_string(),
            ))
        })
        .collect()
}

fn targets(srcs: &[(&str, &str)], from: &str, relation: &str) -> Vec<(String, String)> {
    let mut v: Vec<_> = edges(srcs)
        .into_iter()
        .filter(|e| e.0 == from && e.1 == relation)
        .map(|e| (e.2, e.4))
        .collect();
    v.sort();
    v.dedup();
    v
}

fn one(file: &str, conf: &str) -> Vec<(String, String)> {
    vec![(file.to_string(), conf.to_string())]
}

#[test]
fn test_foreign_family_is_no_rival_of_a_call() {
    let src = [
        ("app/caller.py", "def run():\n    helper()\n"),
        ("app/lib.ts", "export function helper() {}\n"),
        ("app/sub/mod.py", "def helper():\n    pass\n"),
    ];
    assert_eq!(
        targets(&src, "app/caller.py", "calls"),
        one("app/sub/mod.py", "INFERRED")
    );
}

#[test]
fn test_foreign_method_hides_no_function_from_a_nested_class() {
    let src = [
        (
            "app/caller.py",
            "class Outer:\n    class Inner:\n        def run(self):\n            helper()\n",
        ),
        ("app/sub/mod.py", "def helper():\n    pass\n"),
        ("app/Lib.java", "class Lib { void helper() {} }\n"),
    ];
    assert_eq!(
        targets(&src, "app/caller.py", "calls"),
        one("app/sub/mod.py", "INFERRED")
    );
}

#[test]
fn test_foreign_family_adds_no_unimported_guess() {
    // JS/TS has no lone-survivor guess, and a JVM receiver names a type.
    let js = [
        ("app/a.ts", "function run() { helper(); }\n"),
        ("app/h.py", "def helper():\n    pass\n"),
        ("x/b.ts", "export function helper() {}\n"),
    ];
    assert_eq!(targets(&js, "app/a.ts", "calls"), []);
    let java = [
        (
            "app/Main.java",
            "class Main { void run() { Box.helper(); } }\n",
        ),
        (
            "app/box.py",
            "class Box:\n    def helper(self):\n        pass\n",
        ),
        ("far/Box.java", "class Box { static void helper() {} }\n"),
    ];
    assert_eq!(targets(&java, "app/Main.java", "calls"), []);
}

#[test]
fn test_python_base_the_source_names_is_extracted() {
    let base = "class Base:\n    def save(self):\n        pass\n";
    let sub =
        "from base import Base\n\n\nclass K(Base):\n    def run(self):\n        self.save()\n";
    let src = [("app/base.py", base), ("app/sub.py", sub)];
    for relation in ["inherits", "calls"] {
        assert_eq!(
            targets(&src, "app/sub.py", relation),
            one("app/base.py", "EXTRACTED"),
            "{relation}"
        );
    }
    // No import: the name alone binds it, and that is a guess.
    let guess = "class K(Base):\n    def run(self):\n        self.save()\n";
    let src = [("app/base.py", base), ("app/sub.py", guess)];
    for relation in ["inherits", "calls"] {
        assert_eq!(
            targets(&src, "app/sub.py", relation),
            one("app/base.py", "INFERRED"),
            "{relation}"
        );
    }
    // The import names another `Base`, outside the corpus.
    let vendor = "from base import free\nfrom vendor.x import Base\n\n\nclass K(Base):\n    pass\n";
    let src = [("app/base.py", base), ("app/sub.py", vendor)];
    assert_eq!(
        targets(&src, "app/sub.py", "inherits"),
        one("app/base.py", "INFERRED")
    );
}
