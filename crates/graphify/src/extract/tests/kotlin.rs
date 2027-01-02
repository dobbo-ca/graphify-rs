//! graphify-go `internal/extract/kotlin_test.go`, and the cases of the upstream graphify v0.9.107
//! `test_kotlin_*.py` files whose assertion holds for graphify-go v0.12.0 (see the `extract-kotlin`
//! block of `parity/README.md`). The upstream sources are written inline, so no fixture is copied.
//! Upstream names the nodes of a method `.name()`; Go labels them `Owner.name()`. A case that holds
//! only because Go lacks the feature carries the `pins Go v0.12.0` comment, and so does a case that
//! asserts the value Go produces where upstream asserts another (the `method` relation, EXTRACTED
//! confidence, an import bound to the corpus type).

use std::collections::{BTreeMap, BTreeSet};

use crate::extract::{file, file_from_bytes, kinds, resolve};
use crate::model::{Confidence, Extraction};
use crate::testutil::testdata;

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
fn test_extract_kotlin() {
    let ext = extract_proj("ktproj", &["util/math.kt", "web/server.kt"]);

    let labels: BTreeSet<&str> = ext.nodes.iter().map(|n| n.label.as_str()).collect();
    let id2label: BTreeMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    for want in [
        "math.kt",
        "server.kt",
        "add()",
        "Server",
        "Server.start()",
        "Server.boot()",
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
    // Method scoped under its class, with a contains edge.
    assert!(
        has("Server", "method", "Server.start()"),
        "expected Server --method--> Server.start"
    );
    // Same-file call: Server.start -> boot (method, resolved locally).
    assert!(
        has("Server.start()", "calls", "Server.boot()"),
        "expected Server.start --calls--> Server.boot"
    );
    // Cross-file call: boot -> add (unique global definition).
    assert!(
        has("Server.boot()", "calls", "add()"),
        "expected cross-file Server.boot --calls--> add"
    );
    // External import edge for kotlin.math.sqrt.
    let imports = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "imports")
        .count();
    assert!(
        imports > 0,
        "no external import edges (expected kotlin.math.sqrt)"
    );
}

/// Go `TestExtractKotlinEnum`: enum entries become nodes linked to the enum class by a `case_of`
/// edge, and an entry's anonymous class body still contributes its methods (attached to the
/// entry).
#[test]
fn test_extract_kotlin_enum() {
    kinds::register_kinds();
    let src = b"enum class Color {
  RED,
  GREEN {
    fun greet() {}
  };
}";
    let res = super::extract_kotlin("Color.kt", src).expect("parse budget");

    let id2label: BTreeMap<&str, &str> = res
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    let labels: BTreeSet<&str> = res.nodes.iter().map(|n| n.label.as_str()).collect();
    for want in ["Color", "RED", "GREEN", "GREEN.greet()"] {
        assert!(labels.contains(want), "missing node label {want:?}");
    }

    let has = |src: &str, rel: &str, tgt: &str| {
        res.edges.iter().any(|e| {
            e.relation.as_str() == rel
                && id2label.get(e.source.as_str()) == Some(&src)
                && id2label.get(e.target.as_str()) == Some(&tgt)
        })
    };
    assert!(
        has("Color", "case_of", "RED"),
        "expected Color --case_of--> RED"
    );
    assert!(
        has("Color", "case_of", "GREEN"),
        "expected Color --case_of--> GREEN"
    );
    // Anonymous-body method attaches to the entry, not the enum class.
    assert!(
        has("GREEN", "method", "GREEN.greet()"),
        "expected GREEN --method--> GREEN.greet"
    );
}

// ---- upstream graphify v0.9.107 `test_kotlin_*.py` ----

/// Go `FileFromBytes` on each `(rel, src)`, then `Resolve` (GOMAXPROCS workers).
fn run(srcs: &[(&str, &str)]) -> Extraction {
    kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(rel, _)| (*rel).to_string()).collect();
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    resolve(&results, &files, workers)
}

fn id2label(ext: &Extraction) -> BTreeMap<&str, &str> {
    ext.nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect()
}

/// Upstream `_find`: the id of the first node with this label.
fn find<'a>(ext: &'a Extraction, label: &str) -> &'a str {
    ext.nodes
        .iter()
        .find(|n| n.label == label)
        .unwrap_or_else(|| panic!("no node labelled {label:?}"))
        .id
        .as_str()
}

/// The labels of the targets of every `relation` edge whose source has the label `src`.
fn targets_from<'a>(ext: &'a Extraction, src: &str, relation: &str) -> Vec<&'a str> {
    let label = id2label(ext);
    let ids: BTreeSet<&str> = ext
        .nodes
        .iter()
        .filter(|n| n.label == src)
        .map(|n| n.id.as_str())
        .collect();
    ext.edges
        .iter()
        .filter(|e| e.relation.as_str() == relation && ids.contains(e.source.as_str()))
        .map(|e| label.get(e.target.as_str()).copied().unwrap_or(""))
        .collect()
}

fn has_edge(ext: &Extraction, src: &str, relation: &str, tgt: &str) -> bool {
    targets_from(ext, src, relation).contains(&tgt)
}

/// The confidence of the first `relation` edge from the node labelled `src` to the one labelled `tgt`.
fn edge_conf(ext: &Extraction, src: &str, relation: &str, tgt: &str) -> Confidence {
    let label = id2label(ext);
    ext.edges
        .iter()
        .find(|e| {
            e.relation.as_str() == relation
                && label.get(e.source.as_str()) == Some(&src)
                && label.get(e.target.as_str()) == Some(&tgt)
        })
        .unwrap_or_else(|| panic!("no {src:?} --{relation}--> {tgt:?} edge"))
        .confidence
}

/// A node without a `source_file` (a stub).
fn sourceless(ext: &Extraction) -> Vec<(&str, &str)> {
    let mut v: Vec<(&str, &str)> = ext
        .nodes
        .iter()
        .filter(|n| n.source_file.is_empty())
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    v.sort();
    v
}

// ---- test_kotlin_grammar.py ----

const IMPORT_MODEL_FILES: [(&str, &str); 2] = [
    (
        "model/Money.kt",
        "package com.demo.model\n\nclass Money(val amount: Int)\n",
    ),
    (
        "model/Ledger.kt",
        "package com.demo.model\n\nclass Ledger {\n    fun record(m: Money) { }\n}\n",
    ),
];

const IMPORT_MAIN: (&str, &str) = (
    "app/Main.kt",
    "package com.demo.app\n\nimport com.demo.model.Money\nimport com.demo.model.Ledger\n\nfun main() {\n    val m = Money(5)\n    val l = Ledger()\n}\n",
);

#[test]
fn test_kotlin_imports_resolve_to_real_nodes() {
    let ext = run(&[IMPORT_MODEL_FILES[0], IMPORT_MODEL_FILES[1], IMPORT_MAIN]);
    for name in ["Money", "Ledger"] {
        assert!(has_edge(&ext, "Main.kt", "imports", name), "{name}");
    }
    assert!(!has_edge(
        &ext,
        "Main.kt",
        "imports",
        "com.demo.model.Money"
    ));
    assert!(!has_edge(
        &ext,
        "Main.kt",
        "imports",
        "com.demo.model.Ledger"
    ));
    // Every Kotlin import edge points at an existing node.
    let ids: BTreeSet<&str> = ext.nodes.iter().map(|n| n.id.as_str()).collect();
    let imports: Vec<_> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "imports" && e.source_file.as_str().ends_with(".kt"))
        .collect();
    assert!(imports.len() >= 2);
    for e in imports {
        assert!(
            ids.contains(e.target.as_str()),
            "import target {} dangles",
            e.target
        );
    }
}

// pins Go v0.12.0 (INFERRED); upstream 0.9.107 emits EXTRACTED -> P3 (B24)
#[test]
fn test_kotlin_import_evidence_promotes_calls_to_extracted() {
    let ext = run(&[IMPORT_MODEL_FILES[0], IMPORT_MODEL_FILES[1], IMPORT_MAIN]);
    assert_eq!(
        edge_conf(&ext, "main()", "calls", "Money"),
        Confidence::INFERRED
    );
}

#[test]
fn test_kotlin_wildcard_import_emits_no_symbol_edge() {
    // pins Go v0.12.0; upstream 0.9.107 differs -> P3 B24
    // Go records the package path `com.demo.model` as an external dependency node, never the
    // last segment, `*` or an empty name.
    let ext = run(&[
        IMPORT_MODEL_FILES[0],
        IMPORT_MODEL_FILES[1],
        (
            "app/Main.kt",
            "package com.demo.app\n\nimport com.demo.model.*\n\nfun main() { }\n",
        ),
    ]);
    let main_file = find(&ext, "Main.kt");
    let label = id2label(&ext);
    for e in &ext.edges {
        if e.relation.as_str() == "imports" && e.source == main_file {
            let tgt = label.get(e.target.as_str()).copied().unwrap_or("");
            assert!(
                !["model", "*", ""].contains(&tgt),
                "a wildcard import names a PACKAGE; a symbol-level edge to the last segment is a phantom"
            );
        }
    }
}

#[test]
fn test_kotlin_aliased_import_resolves_to_original_symbol() {
    // The edge only: Go has no edge metadata (`target_fqn`, `alias`).
    let ext = run(&[
        IMPORT_MODEL_FILES[0],
        IMPORT_MODEL_FILES[1],
        (
            "app/Main.kt",
            "package com.demo.app\n\nimport com.demo.model.Money as Cash\n\nfun main() {\n    val m = Cash(5)\n}\n",
        ),
    ]);
    assert!(
        has_edge(&ext, "Main.kt", "imports", "Money"),
        "`import a.b.C as D` still imports C"
    );
    assert!(!has_edge(
        &ext,
        "Main.kt",
        "imports",
        "com.demo.model.Money"
    ));
}

const FQ_CORPUS: [(&str, &str); 3] = [
    (
        "lib/Lib.kt",
        "package com.demo.lib\n\nfun BetaScreen() { }\n\nobject Help {\n    fun help() { }\n}\n",
    ),
    (
        "feature/Feature.kt",
        "package com.demo.feature\n\nfun DeltaScreen() { }\n\nfun SamePackageCaller() {\n    com.demo.feature.DeltaScreen()\n}\n",
    ),
    (
        "nav/Nav.kt",
        "package com.demo.nav\n\nfun NavGraph() {\n    com.demo.lib.BetaScreen()\n    com.demo.feature.DeltaScreen()\n    com.demo.lib.Help.help()\n    com.nonexistent.pkg.Thing()\n}\n",
    ),
];

// pins Go v0.12.0 (INFERRED); upstream 0.9.107 emits EXTRACTED -> P3 (B24)
#[test]
fn test_kotlin_fully_qualified_calls_resolve() {
    // Go binds the receiver's last identifier (`lib`, `feature`, `Help`) to a path segment or
    // owner of the definition.
    let ext = run(&FQ_CORPUS);
    for (src, tgt) in [
        ("NavGraph()", "BetaScreen()"),
        ("NavGraph()", "DeltaScreen()"),
        ("SamePackageCaller()", "DeltaScreen()"),
        ("NavGraph()", "Help.help()"),
    ] {
        assert!(has_edge(&ext, src, "calls", tgt), "{src} --calls--> {tgt}");
    }
    let navgraph = find(&ext, "NavGraph()");
    let fq_calls: Vec<_> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls" && e.source == navgraph)
        .collect();
    assert!(!fq_calls.is_empty());
    for e in fq_calls {
        assert_eq!(e.confidence, Confidence::INFERRED, "{e:?}");
    }
}

#[test]
fn test_kotlin_fq_call_to_unknown_package_yields_no_edge() {
    // pins Go v0.12.0; upstream 0.9.107 differs -> P3 B24
    // Go has no package table; `Thing` has no definition, so no edge and no node.
    let ext = run(&FQ_CORPUS);
    find(&ext, "NavGraph()");
    for t in targets_from(&ext, "NavGraph()", "calls") {
        assert!(
            !t.contains("Thing") && !t.contains("thing"),
            "`com.nonexistent.pkg.Thing()` is external: no edge, no fabricated node; got {t:?}"
        );
    }
}

#[test]
fn test_kotlin_fq_call_to_ambiguous_name_yields_no_edge() {
    // pins Go v0.12.0; upstream 0.9.107 differs -> P3 B24
    // Go qualifies a receiver by path tokens: `dup` names neither `dup1/` nor `dup2/`, so
    // nothing binds (upstream: the exactly-one-candidate guard refuses to pick).
    let ext = run(&[
        ("dup1/D1.kt", "package com.demo.dup\n\nfun Same() { }\n"),
        ("dup2/D2.kt", "package com.demo.dup\n\nfun Same() { }\n"),
        (
            "callr/Caller.kt",
            "package com.demo.callr\n\nfun Caller() {\n    com.demo.dup.Same()\n}\n",
        ),
    ]);
    find(&ext, "Caller()");
    assert!(
        targets_from(&ext, "Caller()", "calls").is_empty(),
        "`Same` is defined twice in com.demo.dup: no pick"
    );
}

#[test]
fn test_kotlin_object_member_call_resolves_across_files() {
    let ext = run(&[
        (
            "config/Config.kt",
            "package com.demo.config\n\nobject Config {\n    fun load() { }\n}\n",
        ),
        (
            "app/App.kt",
            "package com.demo.app\n\nimport com.demo.config.Config\n\nfun Start() {\n    Config.load()\n}\n",
        ),
    ]);
    assert_eq!(
        edge_conf(&ext, "Start()", "calls", "Config.load()"),
        Confidence::EXTRACTED,
        "`Config.load()` in another file binds to `object Config`'s method"
    );
}

#[test]
fn test_kotlin_object_member_call_same_file_control_unaffected() {
    let ext = run(&[(
        "Same.kt",
        "package com.demo.same\n\nobject Config {\n    fun load() { }\n}\n\nfun Start() {\n    Config.load()\n}\n",
    )]);
    assert!(
        has_edge(&ext, "Start()", "calls", "Config.load()"),
        "the pre existing same file object member call resolution must be unaffected"
    );
}

#[test]
fn test_kotlin_object_member_call_ambiguous_receiver_yields_no_edge() {
    let ext = run(&[
        (
            "one/One.kt",
            "package com.demo.one\n\nobject Config {\n    fun load() { }\n}\n",
        ),
        (
            "two/Two.kt",
            "package com.demo.two\n\nobject Config {\n    fun load() { }\n}\n",
        ),
        (
            "callr/Caller.kt",
            "package com.demo.callr\n\nfun Start() {\n    Config.load()\n}\n",
        ),
    ]);
    find(&ext, "Start()");
    assert!(
        targets_from(&ext, "Start()", "calls").is_empty(),
        "`Config` exists in two packages: the exactly one candidate guard must refuse to pick"
    );
}

// D-167: upstream emits method; Go wrote contains
#[test]
fn test_kotlin_one_line_class_with_fun_still_extracts() {
    let ext = run(&[("VM.kt", "class VM { fun f() = 1 }\nfun After() { }\n")]);
    find(&ext, "After()");
    assert!(has_edge(&ext, "VM", "method", "VM.f()"));
}

// D-167: upstream emits method; Go wrote contains
#[test]
fn test_multiline_kotlin_unchanged() {
    // The field reference is asserted without its `field` context: Go edges have none.
    let ext = run(&[(
        "Shop.kt",
        "package com.shop\n\nclass Cart {\n    val items: Inventory = Inventory()\n    fun checkout() {\n        total()\n    }\n    fun total() { }\n}\n\nclass Inventory\n\nfun main() {\n    Cart().checkout()\n}\n",
    )]);
    let labels: BTreeSet<&str> = ext.nodes.iter().map(|n| n.label.as_str()).collect();
    for want in [
        "Shop.kt",
        "Cart",
        "Inventory",
        "Cart.checkout()",
        "Cart.total()",
        "main()",
    ] {
        assert!(labels.contains(want), "missing node label {want:?}");
    }
    assert!(has_edge(&ext, "Cart", "method", "Cart.checkout()"));
    assert!(has_edge(&ext, "Cart", "method", "Cart.total()"));
    assert!(has_edge(&ext, "Cart.checkout()", "calls", "Cart.total()"));
    assert!(has_edge(&ext, "Cart", "references", "Inventory"));
}

// D-167: upstream emits method; Go wrote contains
#[test]
fn test_kotlin_annotated_inferred_property_keeps_the_file() {
    // Not `failed_sources` (Python) and not the `attribute` context (Go edges have none).
    let ext = run(&[(
        "Repro.kt",
        "class Repro {\n    @Volatile\n    var counter = 0\n\n    fun ping() { }\n}\n",
    )]);
    assert!(
        has_edge(&ext, "Repro", "references", "Volatile"),
        "the annotation is a references edge on the class"
    );
    assert!(
        has_edge(&ext, "Repro", "method", "Repro.ping()"),
        "a sibling method in the same file must survive"
    );
}

const INIT_CORPUS: [(&str, &str); 3] = [
    (
        "lib/Lib.kt",
        r#"package com.demo.lib

class Repo

class HttpClient(val url: String)

fun createRepo(): Repo {
    return Repo()
}

fun base(): String {
    return ""
}

fun compute(): Int {
    return 1
}

fun companionInit(): Int {
    return 2
}
"#,
    ),
    (
        "app/Service.kt",
        r#"package com.demo.app

import com.demo.lib.HttpClient
import com.demo.lib.base
import com.demo.lib.companionInit
import com.demo.lib.compute
import com.demo.lib.createRepo

class Service {
    val repo = createRepo()
    private val client = HttpClient(base())
    val x by lazy {
        compute()
    }
    val plain = 5
    companion object {
        val shared = companionInit()
    }
    fun go() {
        val r = createRepo()
    }
}
"#,
    ),
    (
        "app/TopLevel.kt",
        "package com.demo.app\n\nval topRepo = createRepo()\n",
    ),
];

#[test]
fn test_kotlin_literal_initializer_emits_nothing() {
    let ext = run(&INIT_CORPUS);
    let service = find(&ext, "Service");
    let plain_line = INIT_CORPUS[1]
        .1
        .lines()
        .position(|l| l == "    val plain = 5")
        .expect("the `val plain` line")
        + 1;
    let at = format!("L{plain_line}");
    assert!(
        !ext.edges
            .iter()
            .any(|e| e.source == service && e.source_location.to_string() == at),
        "`val plain = 5` contains no call: nothing to emit"
    );
}

#[test]
fn test_kotlin_class_property_initializer_calls() {
    let ext = run(&INIT_CORPUS);
    assert!(has_edge(&ext, "Service", "calls", "createRepo()"));
    assert!(has_edge(&ext, "Service", "calls", "HttpClient"));
    assert!(has_edge(&ext, "Service", "calls", "base()"));
}

#[test]
fn test_kotlin_delegate_initializer_calls() {
    let ext = run(&INIT_CORPUS);
    assert!(has_edge(&ext, "Service", "calls", "compute()"));
}

#[test]
fn test_kotlin_companion_property_initializer_attributes_to_class() {
    let ext = run(&INIT_CORPUS);
    assert!(has_edge(&ext, "Service", "calls", "companionInit()"));
}

#[test]
fn test_kotlin_top_level_property_initializer_attributes_to_file() {
    let ext = run(&INIT_CORPUS);
    assert!(has_edge(&ext, "TopLevel.kt", "calls", "createRepo()"));
}

#[test]
fn test_kotlin_function_body_calls_unchanged() {
    let ext = run(&INIT_CORPUS);
    assert!(has_edge(&ext, "Service.go()", "calls", "createRepo()"));
    assert!(has_edge(&ext, "createRepo()", "calls", "Repo"));
}

// graphify-rs-0gc.43 (D-110): calls in `init {}` blocks and property initializers, the v102r/kt2
// fixture.
const INIT_BLOCK_CORPUS: [(&str, &str); 2] = [
    (
        "util/Logger.java",
        "package util;\npublic class Logger {\n    public static int single(String t) { return 0; }\n}\n",
    ),
    (
        "app/P.kt",
        "package app\nimport util.Logger\nclass P {\n  val x = Logger.single(\"b\")\n  class Inner { init { Logger.single(\"c\") } }\n}\n",
    ),
];

#[test]
fn test_kotlin_init_block_and_property_initializer_calls() {
    let ext = run(&INIT_BLOCK_CORPUS);
    assert!(has_edge(&ext, "P", "calls", "Logger.single()"));
    assert!(has_edge(&ext, "Inner", "calls", "Logger.single()"));
    assert!(has_edge(&ext, "P", "contains", "Inner"));
}

#[test]
fn test_kotlin_init_block_in_top_level_class() {
    let ext = run(&[(
        "K.kt",
        "fun helper() {}\nclass Boot {\n  init { helper() }\n  companion object {\n    val c = helper()\n  }\n}\nclass Quiet {\n  class Nested { fun m() { helper() } }\n}\n",
    )]);
    assert!(has_edge(&ext, "Boot", "calls", "helper()"));
    // D-394: a nested type is a node without an initializer call too.
    assert!(has_edge(&ext, "Quiet", "contains", "Nested"));
    assert!(has_edge(&ext, "Nested.m()", "calls", "helper()"));
}

// #315 (D-395): a member followed on its line by `}` or a declaration is one.
#[test]
fn test_kotlin_one_line_members() {
    let ext = run(&[(
        "A.kt",
        "fun f() {}\nclass A { companion object { init { f() } } fun g() {} }\n",
    )]);
    assert!(has_edge(&ext, "A", "method", "A.g()"), "{:?}", ext.nodes);
    assert!(has_edge(&ext, "A", "calls", "f()"), "{:?}", ext.edges);
}

// ---- test_kotlin_generic_type_params.py ----

#[test]
fn test_generic_class_and_method_type_params_mint_no_stub() {
    let ext = run(&[(
        "K.kt",
        "class Box<T>(val v: T) {\n    fun get(): T? = v\n    fun <R> map(f: (T) -> R): R? = null\n}\n",
    )]);
    assert_eq!(sourceless(&ext), Vec::<(&str, &str)>::new());
    assert!(
        !ext.edges.iter().any(|e| e.target == "t" || e.target == "r"),
        "an edge targets a bare `t` or `r`"
    );
}

#[test]
fn test_user_and_container_types_still_referenced() {
    let ext = run(&[(
        "K.kt",
        "class User(val name: String)\nclass Box<T>(val v: T)\nfun wrap(u: User): Box<User> = Box(u)\n",
    )]);
    let label = id2label(&ext);
    let targets: BTreeSet<&str> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "references")
        .filter_map(|e| label.get(e.target.as_str()).copied())
        .collect();
    assert!(
        targets.contains("User"),
        "no reference to User: {targets:?}"
    );
    assert!(targets.contains("Box"), "no reference to Box: {targets:?}");
    assert!(!targets.contains("T"), "a reference to T: {targets:?}");
    assert_eq!(sourceless(&ext), Vec::<(&str, &str)>::new());
}

// ---- test_kotlin_object_literal.py ----

// D-167: upstream emits method; Go wrote contains
#[test]
fn test_named_object_and_plain_class_unchanged() {
    let ext = run(&[(
        "Mix.kt",
        "object Singleton {\n    fun go() { }\n}\nclass Plain {\n    fun run() { go2() }\n    fun go2() { }\n}\n",
    )]);
    assert!(has_edge(&ext, "Singleton", "method", "Singleton.go()"));
    assert!(has_edge(&ext, "Plain", "method", "Plain.run()"));
    assert!(has_edge(&ext, "Plain", "method", "Plain.go2()"));
    assert!(has_edge(&ext, "Plain.run()", "calls", "Plain.go2()"));
    assert!(
        !ext.nodes.iter().any(|n| n.label.starts_with("object@")),
        "no phantom object-literal owner nodes"
    );
}

// ---- smoke ----

/// The inline Kotlin sources of the tests not held in a const above: this file, `references.rs`
/// `test_kotlin_references`, `upstream_cross_language_call_resolution.rs` and
/// `upstream_kotlin_java.rs`, verbatim and deduped (Java, TSX and Python sources skipped).
const SMOKE_SRCS: &[(&str, &str)] = &[
    (
        "Color.kt",
        "enum class Color {
  RED,
  GREEN {
    fun greet() {}
  };
}",
    ),
    (
        "app/Main.kt",
        "package com.demo.app\n\nimport com.demo.model.*\n\nfun main() { }\n",
    ),
    (
        "app/Main.kt",
        "package com.demo.app\n\nimport com.demo.model.Money as Cash\n\nfun main() {\n    val m = Cash(5)\n}\n",
    ),
    ("dup1/D1.kt", "package com.demo.dup\n\nfun Same() { }\n"),
    ("dup2/D2.kt", "package com.demo.dup\n\nfun Same() { }\n"),
    (
        "callr/Caller.kt",
        "package com.demo.callr\n\nfun Caller() {\n    com.demo.dup.Same()\n}\n",
    ),
    (
        "config/Config.kt",
        "package com.demo.config\n\nobject Config {\n    fun load() { }\n}\n",
    ),
    (
        "app/App.kt",
        "package com.demo.app\n\nimport com.demo.config.Config\n\nfun Start() {\n    Config.load()\n}\n",
    ),
    (
        "Same.kt",
        "package com.demo.same\n\nobject Config {\n    fun load() { }\n}\n\nfun Start() {\n    Config.load()\n}\n",
    ),
    (
        "one/One.kt",
        "package com.demo.one\n\nobject Config {\n    fun load() { }\n}\n",
    ),
    (
        "two/Two.kt",
        "package com.demo.two\n\nobject Config {\n    fun load() { }\n}\n",
    ),
    (
        "callr/Caller.kt",
        "package com.demo.callr\n\nfun Start() {\n    Config.load()\n}\n",
    ),
    ("VM.kt", "class VM { fun f() = 1 }\nfun After() { }\n"),
    (
        "Shop.kt",
        "package com.shop\n\nclass Cart {\n    val items: Inventory = Inventory()\n    fun checkout() {\n        total()\n    }\n    fun total() { }\n}\n\nclass Inventory\n\nfun main() {\n    Cart().checkout()\n}\n",
    ),
    (
        "Repro.kt",
        "class Repro {\n    @Volatile\n    var counter = 0\n\n    fun ping() { }\n}\n",
    ),
    (
        "K.kt",
        "class Box<T>(val v: T) {\n    fun get(): T? = v\n    fun <R> map(f: (T) -> R): R? = null\n}\n",
    ),
    (
        "K.kt",
        "class User(val name: String)\nclass Box<T>(val v: T)\nfun wrap(u: User): Box<User> = Box(u)\n",
    ),
    (
        "Mix.kt",
        "object Singleton {\n    fun go() { }\n}\nclass Plain {\n    fun run() { go2() }\n    fun go2() { }\n}\n",
    ),
    // references.rs test_kotlin_references
    (
        "b.kt",
        "class Uniq\nannotation class Anno\nfun helper() {}\nenum class Color { RED }\nclass Nest1\n",
    ),
    (
        "a.kt",
        r#"class Early
class Foo<T>(val pa: Early, var pb: Pb1?, pc: Pc1, @Anno val pd: List<Pd1>) : MissingBase(), IMiss, Early, Other<Gx> by Dl {
    val f1: Early = Early()
    val f2: Uniq? = null
    val f3: Map<String, Dup>
    val f5: T
    val f6: com.other.Qual
    val f7: (Fn1) -> Fn2
    val f8: helper
    val f9: Color
    val f11: Array<Arr1>
    val f12 = Inf1()
    @Anno val f13: Ann1 = x
    val f20: Map.Entry<K1x, V1>
    val nn: Nest1
    fun <U> make(a: Mk1, b: U, c: Int, d: List<Mk2>, e: Mk3?, f: (Mk4) -> Mk5, g: T): Mk6 { return x }
    @Anno @Ext.Q fun run(): Unit {}
    @Target(Cls1::class) fun lit() {}
    fun Ex1.recv(vararg v: Va1) {}
    class Nest1
    inner class Inn {
        val ii: Late1
    }
    companion object {
        val cc: Cmp1
    }
}
interface Iface : Early, Other2 {
    val p: Ip1
    fun m(x: Ip2): Ip3
}
object O : Early() {
    val o: Ob1 = x
}
class Ex : Exception()
enum class E1(val v: En1) : Early { A(x) { fun a(q: En2) {} }, B }
fun top(a: Tp1, b: Early): Tp2 {}
fun <V> gen(v: V): V = v
val topProp: Tp3 = x
"#,
    ),
    // upstream_cross_language_call_resolution.rs
    (
        "android/HeadingSensorBridge.kt",
        "class HeadingSensorBridge {\n    fun refreshHeading() {\n        println(\"native sensor\")\n    }\n}\n",
    ),
    ("Scheduler.kt", "fun schedule() {\n    ring()\n}\n"),
    // upstream_kotlin_java.rs
    (
        "app/Caller.kt",
        "package app\nimport util.Logger\nclass Caller { fun go() { Logger.single(\"a\") } }\n",
    ),
    (
        "app/Caller.kt",
        "package app\nimport a.Dup\nclass Caller { fun go() { Dup.ping() } }\n",
    ),
    (
        "util/RepoBase.kt",
        "package util\nopen class RepoBase { fun baseHelper() {} }\n",
    ),
    (
        "app/KChild.kt",
        "package app\nimport util.RepoBase\nclass KChild : RepoBase() { fun t() = baseHelper() }\n",
    ),
    (
        "app/Caller.kt",
        "package app\nimport util.Logger\nclass Caller { fun go() { Logger.overloaded(\"a\") } }\n",
    ),
    (
        "util/Settings.kt",
        "package util
object Settings {
    fun get(k: String): String = k
    fun get(k: String, d: String): String = d
    fun fetchValue(k: String): String = k
}
",
    ),
    (
        "app/Caller.kt",
        "package app\nimport util.Settings\nclass Caller { fun go() { Settings.get(\"a\") } }\n",
    ),
    (
        "app/Screen.kt",
        "package app\nimport android.app.Activity\nclass Screen : Activity() { fun title(): String = getString(1) }\n",
    ),
    (
        "util/BaseScreen.kt",
        "package util\nimport android.app.Activity\nopen class BaseScreen : Activity() { fun baseHelper() {} }\n",
    ),
    (
        "app/Screen.kt",
        "package app\nimport util.BaseScreen\nclass Screen : BaseScreen() {\n    fun a() { baseHelper() }\n    fun b(): String = getString(1)\n}\n",
    ),
    ("util/Top.kt", "package util\nfun topHelper() {}\n"),
    (
        "app/Screen.kt",
        "package app\nimport android.app.Activity\nimport util.topHelper\nclass Screen : Activity() { fun t() = topHelper() }\n",
    ),
    (
        "app/Screen.kt",
        "package app\nimport android.app.Activity\nimport util.Settings.fetchValue\nclass Screen : Activity() { fun t() = fetchValue(\"k\") }\n",
    ),
];

/// smoke; the real checks are the ihc.18-ignored tests
///
/// Runs `extract_kotlin`, without `resolve`, on the `ktproj` files and every Kotlin source the
/// tests use.
#[test]
fn smoke_extract_kotlin_sources() {
    kinds::register_kinds();
    let root = testdata().join("extract").join("ktproj");
    for f in ["util/math.kt", "web/server.kt"] {
        let src = std::fs::read(root.join(f)).unwrap_or_else(|e| panic!("read {f}: {e}"));
        assert!(
            super::extract_kotlin(f, &src).is_some(),
            "ktproj/{f}: parse over budget"
        );
    }
    let consts = IMPORT_MODEL_FILES
        .iter()
        .chain([&IMPORT_MAIN])
        .chain(FQ_CORPUS.iter())
        .chain(INIT_CORPUS.iter());
    for (rel, src) in consts.chain(SMOKE_SRCS.iter()) {
        assert!(
            super::extract_kotlin(rel, src.as_bytes()).is_some(),
            "{rel}: parse over budget\n{src}"
        );
    }
}

/// Upstream binds no bare call to a builtin global's name, even when the file defines it.
#[test]
fn kotlin_bare_builtin_call_binds_nothing() {
    kinds::register_kinds();
    let rel = "t.kt".to_string();
    let src = "fun set(x: Int) {}\nfun helper() {}\nfun top() { set(1); helper() }\n";
    let ext = resolve(&[file_from_bytes(&rel, src.as_bytes())], &[rel], 1);
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.to_string())
    };
    let calls: Vec<_> = ext
        .edges
        .iter()
        .filter(|e| e.relation.to_string() == "calls")
        .map(|e| (label(&e.source), label(&e.target)))
        .collect();
    assert!(
        calls.contains(&("top()".to_string(), "helper()".to_string())),
        "{calls:?}"
    );
    assert!(!calls.iter().any(|c| c.1 == "set()"), "{calls:?}");
}

/// #563: `this.repo.find(k)` binds on the property's declared type, not on a local of that name.
#[test]
fn kotlin_this_property_call_binds_on_the_declared_type() {
    let src = "class Repo {
    fun find(k: Int) {}
}
class Other {
    fun find(k: Int) {}
}
class Svc(private val repo: Repo) {
    fun get(k: Int) {
        val repo: Other = Other()
        this.repo.find(k)
    }
}
";
    let ext = run(&[("t.kt", src)]);
    let id = |label: &str| ext.nodes.iter().find(|n| n.label == label).map(|n| &n.id);
    let called: Vec<&str> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .map(|e| e.target.as_str())
        .collect();
    assert!(
        called.contains(&"t_kt_repo_find"),
        "{called:?} {:?}",
        id("Repo")
    );
    assert!(!called.contains(&"t_kt_other_find"), "{called:?}");
}

/// #563: `this` in an anonymous object, a companion or an extension function is not the class.
#[test]
fn kotlin_this_of_another_object_takes_no_property_type() {
    let repo = "class Repo {\n    fun find(k: Int) {}\n}\n";
    for body in [
        "fun go() {\n        val cb = object : Cb {\n            override fun on(k: Int) { this.repo.find(k) }\n        }\n    }",
        "companion object {\n        fun go(k: Int) { this.repo.find(k) }\n    }",
        "fun Foo.bar(k: Int) { this.repo.find(k) }",
        "fun go(o: Foo) { o.apply { this.repo.find(1) } }",
        "fun go(o: Foo) { o.run { this.repo.find(1) } }",
        "fun go(o: Foo) { with(o) { this.repo.find(1) } }",
    ] {
        let src = format!("{repo}class Svc(private val repo: Repo) {{\n    {body}\n}}\n");
        let ext = run(&[("t.kt", &src)]);
        assert!(
            !ext.edges
                .iter()
                .any(|e| e.target == "t_kt_repo_find" && e.relation.as_str() == "calls"),
            "{body}: {:?}",
            ext.edges
        );
    }
}

#[test]
fn a_long_call_chain_on_this_stays_fast() {
    kinds::register_kinds();
    for body in [
        format!("this.sb{}", ".append(1)".repeat(500)),
        format!("{}1{}", "this.sb.append(".repeat(500), ")".repeat(500)),
    ] {
        let src = format!("class A {{\n val sb: B\n fun f() {{ {body} }}\n}}\n");
        let start = std::time::Instant::now();
        crate::testutil::on_worker_stack(|| file_from_bytes("A.kt", src.as_bytes()));
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    }
}

/// The grammar's scanner looked for the end of the annotation past the end of the file, for ever.
#[test]
fn a_file_that_ends_in_an_annotation_is_read() {
    kinds::register_kinds();
    for src in ["class A\n@a", "val x = 1\n@a", "class A\n@a(1)"] {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || drop(tx.send(file_from_bytes("A.kt", src.as_bytes()))));
        let r = rx.recv_timeout(std::time::Duration::from_secs(10));
        assert!(r.is_ok(), "{src:?} does not end");
    }
}
