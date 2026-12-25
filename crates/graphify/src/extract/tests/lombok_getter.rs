//! graphify-rs-0gc.92 (D-135): Lombok `@Getter` getters are nodes (upstream #5148, tests
//! `test_java_lombok_getter.py`), and a Kotlin call under a prefix operator is kept (#5312).

use std::collections::BTreeSet;

use crate::extract::{file_from_bytes, resolve};

/// The node labels and the `calls` edges as (source label, target label).
fn graph(srcs: &[(&str, &str)]) -> (Vec<String>, BTreeSet<(String, String)>) {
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
            .map(|n| n.label.to_string())
            .unwrap_or_default()
    };
    let calls = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .map(|e| (label(&e.source), label(&e.target)))
        .collect();
    (
        ext.nodes.iter().map(|n| n.label.to_string()).collect(),
        calls,
    )
}

const MODEL: &str = "import lombok.Getter;
public class Model {
    @Getter
    private static final Model Instance = new Model();
    public void work() {}
}
";
const CALLER: &str = "public class Caller {
    void run() {
        Model.getInstance().work();
    }
}
";

#[test]
fn test_static_getter_chain_reaches_the_member() {
    let (_, calls) = graph(&[("src/Model.java", MODEL), ("src/Caller.java", CALLER)]);
    for t in ["Model.work()", "Model.getInstance()"] {
        assert!(
            calls.contains(&("Caller.run()".to_string(), t.to_string())),
            "{calls:?}"
        );
    }
}

fn labels_of(src: &str) -> Vec<String> {
    graph(&[("T.java", src)]).0
}

#[test]
fn test_getter_name_follows_lombok() {
    let cases: [(&str, &[&str]); 5] = [
        ("boolean active;", &["T.isActive()"]),
        ("boolean isReady;", &["T.isReady()"]),
        ("Boolean flag;", &["T.getFlag()"]),
        ("String uRL;", &["T.getURL()"]),
        ("int a, b;", &["T.getA()", "T.getB()"]),
    ];
    for (decl, want) in cases {
        let labels = labels_of(&format!(
            "import lombok.Getter;\nclass T {{\n  @Getter private {decl}\n}}\n"
        ));
        for w in want {
            assert!(labels.iter().any(|l| l == w), "{decl}: {labels:?}");
        }
    }
}

#[test]
fn test_class_level_getter_skips_static_fields() {
    let labels = labels_of(
        "import lombok.Getter;
@Getter
class W {
  private static int sCount;
  private int count;
}
",
    );
    assert!(labels.iter().any(|l| l == "W.getCount()"), "{labels:?}");
    assert!(!labels.iter().any(|l| l == "W.getSCount()"), "{labels:?}");
}

#[test]
fn test_no_extra_getter_node() {
    for src in [
        "import lombok.*;\nclass T {\n  @Getter(AccessLevel.NONE) private int x;\n}\n",
        "@interface Getter {}\nclass T {\n  @Getter private int x;\n}\n",
        "import lombok.Getter;\nclass T {\n  @Getter private int x;\n  int getX() { return 1; }\n}\n",
    ] {
        let labels = labels_of(src);
        assert!(
            labels.iter().filter(|l| *l == "T.getX()").count() <= 1,
            "{labels:?}"
        );
        assert!(
            !labels.iter().any(|l| l == "T.getX()") || src.contains("int getX()"),
            "{labels:?}"
        );
    }
}

#[test]
fn test_lombok_import_may_span_lines() {
    for imp in [
        "import lombok.Getter;",
        "  import   lombok . Getter ;",
        "import\nlombok\n.\nGetter\n;",
        "import lombok.*\n;",
    ] {
        let labels = labels_of(&format!(
            "{imp}\nclass T {{\n  @Getter private int x;\n}}\n"
        ));
        assert!(
            labels.iter().any(|l| l == "T.getX()"),
            "{imp:?}: {labels:?}"
        );
    }
    for imp in [
        "importlombok.Getter;",
        "import static lombok.Getter;",
        "import lombok.Getters;",
    ] {
        let labels = labels_of(&format!(
            "{imp}\nclass T {{\n  @Getter private int x;\n}}\n"
        ));
        assert!(
            !labels.iter().any(|l| l == "T.getX()"),
            "{imp:?}: {labels:?}"
        );
    }
}

#[test]
fn test_kotlin_call_under_prefix_operator_is_kept() {
    let (_, calls) = graph(&[(
        "Validator.kt",
        "class Validator {
    fun check(): Boolean = !isEmpty()
    fun negated(): Int = -bonus()
    fun isEmpty(): Boolean {
        return false
    }
    fun bonus(): Int {
        return 1
    }
}
",
    )]);
    for (s, t) in [
        ("Validator.check()", "Validator.isEmpty()"),
        ("Validator.negated()", "Validator.bonus()"),
    ] {
        assert!(calls.contains(&(s.to_string(), t.to_string())), "{calls:?}");
    }
}
