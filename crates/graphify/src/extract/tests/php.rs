//! graphify-go `internal/extract/php_test.go`, and the cases of the upstream graphify v0.9.107
//! `test_extract_php_closures.py`, `test_php_*.py` files whose assertion holds for graphify-go
//! v0.12.0 (see the `extract-php` block of `parity/README.md`). The upstream sources are written
//! inline, so no fixture is copied. Upstream names the nodes of a method `.name()`; Go labels
//! them `Type.name()`, and an upstream `.method` edge is Go's `contains` (B28).

use std::collections::{BTreeMap, BTreeSet};

use super::extract_php;
use crate::extract::{file_from_bytes, kinds, resolve};
use crate::model::{Confidence, Edge, Extraction, Relation};
use crate::testutil::testdata;

// php test (ihc.34): needs resolve
#[test]
fn test_extract_php() {
    kinds::register_kinds();
    let root = testdata().join("extract").join("phpproj");
    let files = ["util/math.php", "web/server.php"];

    // Call extractPHP directly: the central File() dispatch is wired elsewhere.
    let results: Vec<_> = files
        .iter()
        .map(|f| {
            let src = std::fs::read(root.join(f)).unwrap_or_else(|e| panic!("ReadFile({f}): {e}"));
            extract_php(f, &src).unwrap_or_else(|| panic!("extract_php({f}): over budget"))
        })
        .collect();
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
        "math.php",
        "server.php",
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
    // Method scoped under its type, with a contains edge.
    assert!(
        has("Server", "method", "Server.start()"),
        "expected Server --method--> Server.start"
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
    // External import edge for the `use` statement (Psr\Log\LoggerInterface).
    let rels = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "imports")
        .count();
    assert!(
        rels != 0,
        "no external import edges (expected Psr\\Log\\LoggerInterface)"
    );
}

// php test (ihc.34): needs resolve
#[test]
fn test_php_language_constructs_not_calls() {
    kinds::register_kinds();
    let src = "<?php\n\
               class A {\n\
               \x20   function isset($k) { return true; }\n\
               \x20   function list() { return []; }\n\
               \x20   function run($x) {\n\
               \x20       if (isset($x)) { return $this->list(); }\n\
               \x20       return empty($x) ? array() : EXIT();\n\
               \x20   }\n\
               }\n";
    let result = extract_php("A.php", src.as_bytes()).expect("extract_php: over budget");
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    let ext = resolve(&[result], &["A.php".to_string()], workers);
    let id2label: BTreeMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    let mut got_list = false;
    for e in &ext.edges {
        if e.relation.as_str() != "calls" {
            continue;
        }
        match id2label.get(e.target.as_str()).copied() {
            Some("A.isset()") => panic!("isset(...) construct recorded as a call"),
            Some("A.list()") => got_list = true,
            _ => {}
        }
    }
    assert!(got_list, "$this->list() call lost");
}

// ---- upstream graphify v0.9.107 `test_*php*.py` ----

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

/// (source label, target label) of every edge of `relation`; a missing node is "".
fn pairs(ext: &Extraction, relation: &str) -> BTreeSet<(String, String)> {
    let label = id2label(ext);
    let of = |id: &str| label.get(id).copied().unwrap_or("").to_string();
    ext.edges
        .iter()
        .filter(|e| e.relation.as_str() == relation)
        .map(|e| (of(&e.source), of(&e.target)))
        .collect()
}

fn has_edge(ext: &Extraction, src: &str, relation: &str, tgt: &str) -> bool {
    pairs(ext, relation).contains(&(src.to_string(), tgt.to_string()))
}

/// The first edge of `relation` from the node labelled `src` to the one labelled `tgt`.
fn find_edge<'a>(ext: &'a Extraction, src: &str, relation: &str, tgt: &str) -> Option<&'a Edge> {
    let label = id2label(ext);
    ext.edges.iter().find(|e| {
        e.relation.as_str() == relation
            && label.get(e.source.as_str()) == Some(&src)
            && label.get(e.target.as_str()) == Some(&tgt)
    })
}

fn label_set(ext: &Extraction) -> BTreeSet<&str> {
    ext.nodes.iter().map(|n| n.label.as_str()).collect()
}

/// The ids of the nodes labelled `label` that come from `file`.
fn ids_of<'a>(ext: &'a Extraction, file: &str, label: &str) -> BTreeSet<&'a str> {
    ext.nodes
        .iter()
        .filter(|n| n.source_file == file && n.label == label)
        .map(|n| n.id.as_str())
        .collect()
}

/// (source id, target id) of every edge, of any relation, from one of `from` to one of `to`.
fn edges_between<'a>(
    ext: &'a Extraction,
    from: &BTreeSet<&str>,
    to: &BTreeSet<&str>,
) -> Vec<(&'a str, &'a str)> {
    ext.edges
        .iter()
        .filter(|e| from.contains(e.source.as_str()) && to.contains(e.target.as_str()))
        .map(|e| (e.source.as_str(), e.target.as_str()))
        .collect()
}

/// The labels of the nodes of the members of `class` (`Class.name()`).
fn members(ext: &Extraction, class: &str) -> BTreeSet<String> {
    let prefix = format!("{class}.");
    ext.nodes
        .iter()
        .filter(|n| n.label.starts_with(&prefix))
        .map(|n| n.label.to_string())
        .collect()
}

// test_extract_php_closures.py (B45, D-114): every closure is a node, named `VERB /path` when it
// is the argument of a routing call and `{closure#N}` (per file, in document order) otherwise,
// and the calls of its body are its own. Go records no closure, and no call at file scope.

fn labels_of(file: &str, src: &str) -> BTreeSet<String> {
    let ext = run(&[(file, src)]);
    ext.nodes.iter().map(|n| n.label.to_string()).collect()
}

#[test]
fn test_php_route_closure_gets_semantic_name() {
    let got = labels_of(
        "routes.php",
        "<?php\n\
         $app->get('/api/users', function() {\n\
         \x20   return [];\n\
         });\n\
         $app->post('/api/users', function() {\n\
         \x20   return 'created';\n\
         });\n",
    );
    assert!(got.contains("GET /api/users()"), "{got:?}");
    assert!(got.contains("POST /api/users()"), "{got:?}");
}

#[test]
fn test_php_generic_closure_gets_ordinal_name() {
    let got = labels_of(
        "closures.php",
        "<?php\n\
         $fn1 = fn($x) => $x + 1;\n\
         $fn2 = function() { return 'hello'; };\n",
    );
    assert!(got.contains("{closure#1}()"), "{got:?}");
    assert!(got.contains("{closure#2}()"), "{got:?}");
    assert!(!got.iter().any(|l| l.contains("closure@")), "{got:?}");
}

#[test]
fn test_php_nested_route_closure_composes_prefix() {
    let got = labels_of(
        "nested_routes.php",
        "<?php\n\
         $app->group('/api/v1', function ($group) {\n\
         \x20   $group->get('/users/{id}', function ($req, $res) { return 1; });\n\
         });\n",
    );
    assert!(got.contains("GET /api/v1/users/{id}()"), "{got:?}");
    assert!(got.contains("{closure#1}()"), "{got:?}");
}

#[test]
fn test_php_cache_get_avoids_route_false_positive() {
    let got = labels_of(
        "cache.php",
        "<?php\n$value = $cache->get('user:42', function () { return 2; });\n",
    );
    assert!(got.contains("{closure#1}()"), "{got:?}");
    assert!(!got.iter().any(|l| l.starts_with("GET ")), "{got:?}");
}

#[test]
fn test_php_route_path_comes_only_from_arguments_before_the_closure() {
    let got = labels_of(
        "late_path.php",
        "<?php\n$app->get(function () { return 1; }, '/late');\n",
    );
    assert!(got.contains("{closure#1}()"), "{got:?}");
    assert!(!got.iter().any(|l| l.starts_with("GET ")), "{got:?}");
}

#[test]
fn test_php_group_prefix_ignores_a_string_after_the_closure() {
    let got = labels_of(
        "late_prefix.php",
        "<?php\n\
         $app->group(function ($group) {\n\
         \x20   $group->get('/users', function () { return 1; });\n\
         }, '/late');\n",
    );
    assert!(got.contains("GET /users()"), "{got:?}");
    assert!(!got.contains("GET /late/users()"), "{got:?}");
}

#[test]
fn test_php_closures_produce_no_duplicate_nodes() {
    let ext = run(&[(
        "dup.php",
        "<?php\n\
         $a = function() { return 1; };\n\
         $b = fn() => 2;\n\
         array_map(function() { return 3; }, []);\n",
    )]);
    let closures: Vec<&str> = ext
        .nodes
        .iter()
        .map(|n| n.label.as_str())
        .filter(|l| l.starts_with("{closure#"))
        .collect();
    assert_eq!(
        closures,
        ["{closure#1}()", "{closure#2}()", "{closure#3}()"]
    );
}

#[test]
fn test_php_file_scope_arg_closure_call_resolves_to_the_closure() {
    let ext = run(&[(
        "app.php",
        "<?php\n\
         function handler($x) { return $x; }\n\
         $assigned = function($x) { return handler($x); };\n\
         array_map(function($y){ return handler($y); }, $items);\n",
    )]);
    let got = pairs(&ext, "calls");
    let callers: BTreeSet<&str> = got
        .iter()
        .filter(|(_, t)| t == "handler()")
        .map(|(s, _)| s.as_str())
        .collect();
    assert_eq!(callers, BTreeSet::from(["{closure#1}()", "{closure#2}()"]));
}

// c105/phproute and v105adv/phproute: a route closure, and a closure whose string comes after it.
#[test]
fn test_php_route_fixture() {
    let ext = run(&[(
        "routes.php",
        "<?php\n\
         function helper() { return 1; }\n\
         $app->get('/users', function () { return helper(); });\n\
         $app->get(function () { return helper(); }, '/late');\n",
    )]);
    assert!(has_edge(&ext, "GET /users()", "calls", "helper()"));
    assert!(has_edge(&ext, "{closure#1}()", "calls", "helper()"));
    assert!(label_set(&ext).contains("routes.php"));
}

// v105adv/phproute2: a group prefix joins the route, a closure of a method counts with the
// closures of the file, and an arrow function is a closure.
#[test]
fn test_php_route_fixture_2() {
    let ext = run(&[(
        "r.php",
        "<?php\n\
         function helper() { return 1; }\n\
         $f = function () { return helper(); };\n\
         $app->group('/api', function ($g) {\n\
         \x20   $g->options('/ping', fn() => helper());\n\
         });\n\
         $app->group('/v2', function ($g) { return helper(); });\n\
         class K {\n\
         \x20   public function m() { return array_map(fn($x) => helper(), [1]); }\n\
         }\n",
    )]);
    let got = label_set(&ext);
    for want in [
        "{closure#1}()",
        "{closure#2}()",
        "{closure#3}()",
        "{closure#4}()",
        "OPTIONS /api/ping()",
    ] {
        assert!(got.contains(want), "missing {want:?} in {got:?}");
    }
    assert!(!got.contains("{closure#5}()"), "{got:?}");
    assert!(has_edge(&ext, "OPTIONS /api/ping()", "calls", "helper()"));
    assert!(has_edge(&ext, "{closure#4}()", "calls", "helper()"));
    // The method keeps its own call; the closure's call is not the method's.
    assert!(!has_edge(&ext, "K.m()", "calls", "helper()"));
}

#[test]
fn test_php_method_scope_closure_call_attributes_to_closure_not_method() {
    let ext = run(&[(
        "svc.php",
        "<?php\n\
         function target($x) { return $x; }\n\
         class Service {\n\
         \x20   public function run() {\n\
         \x20       $cb = function($x) { return target($x); };\n\
         \x20       return $cb;\n\
         \x20   }\n\
         }\n",
    )]);
    let callers: BTreeSet<String> = pairs(&ext, "calls")
        .into_iter()
        .filter(|(_, t)| t == "target()")
        .map(|(s, _)| s)
        .collect();
    assert_eq!(callers, BTreeSet::from(["{closure#1}()".to_string()]));
    assert!(!has_edge(&ext, "Service.run()", "calls", "target()"));
}

#[test]
fn test_php_method_closure_self_calls_resolve_against_the_enclosing_type() {
    for recv in ["$this->", "self::", "static::"] {
        let src = format!(
            "<?php\n\
             class Service {{\n\
             \x20   function run($xs) {{\n\
             \x20       return array_map(fn($x) => {recv}fmt($x), $xs);\n\
             \x20   }}\n\
             \x20   function fmt($x) {{ return $x; }}\n\
             }}\n"
        );
        let ext = run(&[("svc.php", src.as_str())]);
        assert!(
            has_edge(&ext, "{closure#1}()", "calls", "Service.fmt()"),
            "{recv}: {:?}",
            pairs(&ext, "calls")
        );
    }
}

// test_php_class_const_initializer_refs.py (B46, D-114): a `Scope::MEMBER` whose scope is a type
// of the same file is a `references_constant` edge from the function, or from the class for an
// initialiser or a parameter default. Go has no such relation and reads no class-level
// initializer; a type position in the same class gives it a `references` edge to the same pair.

const ENUM_ROLE: &str = "enum Role {\n    case Viewer;\n    case Admin;\n}\n";

/// The (source label, target label) pairs of the `references_constant` edges of `Perms.php`.
fn refs(body: &str) -> BTreeSet<(String, String)> {
    let src = format!("<?php\nnamespace App;\n{ENUM_ROLE}{body}");
    pairs(&run(&[("Perms.php", src.as_str())]), "references_constant")
}

// php test (ihc.34): needs resolve
#[test]
fn test_property_default_scope_member_is_referenced() {
    let got = refs("class Settings {\n    private Role $fallback = Role::Viewer;\n}\n");
    assert!(
        got.contains(&("Settings".to_string(), "Role".to_string())),
        "{got:?}"
    );
}

// php test (ihc.34): needs resolve
#[test]
fn test_promoted_constructor_parameter_default_is_referenced() {
    let got = refs(
        "class Guard {\n    public function __construct(private Role $default = Role::Viewer) {}\n}\n",
    );
    assert!(
        got.contains(&("Guard".to_string(), "Role".to_string())),
        "{got:?}"
    );
}

// php test (ihc.34): needs resolve
#[test]
fn test_method_body_reference_still_works() {
    let got = refs("class Check {\n    public function pick(): Role { return Role::Viewer; }\n}\n");
    assert!(
        got.iter()
            .any(|(src, tgt)| src == "Check.pick()" && tgt == "Role"),
        "{got:?}"
    );
}

// php test (ihc.34): needs resolve
#[test]
fn test_self_static_parent_scope_emits_no_spurious_edge() {
    let src = "<?php\nnamespace App;\nclass Base { const SEED = 1; }\n\
               class C extends Base {\n\
               \x20   const A = 1;\n\
               \x20   const B = self::A;\n\
               \x20   private int $x = static::A;\n\
               \x20   public function __construct(int $n = parent::SEED) {}\n\
               }\n";
    let ext = run(&[("Perms.php", src)]);
    let got = pairs(&ext, "references_constant");
    assert!(got.is_empty(), "{got:?}");
}

// php test (ihc.34): needs resolve
#[test]
fn test_qualified_scope_resolves_to_local_class() {
    let got = refs("class S {\n    private Role $f = \\App\\Role::Viewer;\n}\n");
    assert!(
        got.contains(&("S".to_string(), "Role".to_string())),
        "{got:?}"
    );
    assert!(
        !got.iter()
            .any(|(_, tgt)| tgt.contains("App") || tgt.contains('\\')),
        "{got:?}"
    );
}

// d99/phpc2: Catalog -> Role from the const, the property, the parameter defaults and the
// constructor; Catalog.body() -> Role from the body; `self::MAP` and the unknown `Unknown::Z`
// give nothing.
#[test]
fn test_references_constant_fixture_phpc2() {
    let src = "<?php\nnamespace App;\n\
               enum Role {\n\
               \x20   case Viewer;\n\
               \x20   case Admin;\n\
               }\n\
               class Catalog {\n\
               \x20   private const array MAP = ['posts.read' => Role::Viewer];\n\
               \x20   private Role $fallback = Role::Viewer;\n\
               \x20   public function run(Role $r = Role::Viewer) {}\n\
               \x20   public function __construct(private Role $default = Role::Viewer) {}\n\
               \x20   public function body() { return Role::Admin; }\n\
               \x20   public $x = self::MAP;\n\
               \x20   public $y = Unknown::Z;\n\
               }\n";
    let ext = run(&[("Perms.php", src)]);
    let got = pairs(&ext, "references_constant");
    let want: BTreeSet<(String, String)> = [("Catalog", "Role"), ("Catalog.body()", "Role")]
        .iter()
        .map(|(s, t)| (s.to_string(), t.to_string()))
        .collect();
    assert_eq!(got, want);
    let edge = find_edge(&ext, "Catalog.body()", "references_constant", "Role").expect("edge");
    assert_eq!(edge.confidence, Confidence::EXTRACTED);
    // No stub for the scope that no node of the file defines.
    assert!(!label_set(&ext).contains("Unknown"));
}

// v99adv/phpc4: the scope type is in another file, so there is no edge and no stub.
#[test]
fn test_references_constant_scope_in_another_file_gives_none() {
    let ext = run(&[
        (
            "Catalog.php",
            "<?php\nnamespace App;\n\
             class Catalog {\n\
             \x20   const MAP = [Role::Viewer];\n\
             \x20   public function body() { return Role::Viewer; }\n\
             }\n",
        ),
        (
            "Role.php",
            "<?php\nnamespace App;\nenum Role { case Viewer; }\n",
        ),
    ]);
    assert!(pairs(&ext, "references_constant").is_empty());
}

// A closure is its own source, and `Role::class` is a constant access too.
#[test]
fn test_references_constant_from_a_closure() {
    let ext = run(&[(
        "c.php",
        "<?php\nclass Role {}\n\
         function f() { return fn() => Role::class; }\n",
    )]);
    let got = pairs(&ext, "references_constant");
    assert_eq!(
        got,
        BTreeSet::from([("{closure#1}()".to_string(), "Role".to_string())])
    );
}

// test_php_language_construct_calls.py (#3830). Go skips `array`, `die`, `empty`, `eval`,
// `exit`, `isset`, `list` and `unset` by lower-cased name (`phpConstructs`).

const BAG: &str = "<?php\n\
    namespace App;\n\
    \n\
    class Bag\n\
    {\n\
    \x20   private array $items = [];\n\
    \n\
    \x20   public function empty(): bool\n\
    \x20   {\n\
    \x20       return $this->items === [];\n\
    \x20   }\n\
    \n\
    \x20   public function isset(string $k): bool\n\
    \x20   {\n\
    \x20       return array_key_exists($k, $this->items);\n\
    \x20   }\n\
    }\n";

// php test (ihc.34): needs resolve
#[test]
fn test_construct_in_another_file_does_not_bind_to_user_method() {
    let ext = run(&[
        ("Bag.php", BAG),
        (
            "Mailer.php",
            "<?php\n\
             namespace App;\n\
             \n\
             class Mailer\n\
             {\n\
             \x20   public function send(array $to): void\n\
             \x20   {\n\
             \x20       if (empty($to) || !isset($to[0])) {\n\
             \x20           return;\n\
             \x20       }\n\
             \x20   }\n\
             }\n",
        ),
    ]);
    let mut method_ids = ids_of(&ext, "Bag.php", "Bag.empty()");
    method_ids.extend(ids_of(&ext, "Bag.php", "Bag.isset()"));
    let send_ids = ids_of(&ext, "Mailer.php", "Mailer.send()");
    assert!(
        !method_ids.is_empty() && !send_ids.is_empty(),
        "the methods and the caller must still be extracted"
    );
    let phantom = edges_between(&ext, &send_ids, &method_ids);
    assert!(
        phantom.is_empty(),
        "a construct in Mailer.php bound to a Bag method: {phantom:?}"
    );
}

// php test (ihc.34): needs resolve
#[test]
fn test_user_method_node_survives_the_filter() {
    let ext = run(&[("Bag.php", BAG)]);
    let labels = label_set(&ext);
    assert!(
        labels.contains("Bag.empty()") && labels.contains("Bag.isset()"),
        "a Bag method disappeared; labels were {labels:?}"
    );
}

// php test (ihc.34): needs resolve
#[test]
fn test_construct_does_not_bind_in_file() {
    let ext = run(&[(
        "Bag.php",
        "<?php\n\
         namespace App;\n\
         \n\
         class Bag\n\
         {\n\
         \x20   private array $items = [];\n\
         \n\
         \x20   public function empty(): bool\n\
         \x20   {\n\
         \x20       return $this->items === [];\n\
         \x20   }\n\
         \n\
         \x20   public function isset(string $k): bool\n\
         \x20   {\n\
         \x20       return array_key_exists($k, $this->items);\n\
         \x20   }\n\
         \n\
         \x20   public function add(string $k, $v): void\n\
         \x20   {\n\
         \x20       if (empty($k) || isset($this->items[$k])) {\n\
         \x20           return;\n\
         \x20       }\n\
         \x20       $this->items[$k] = $v;\n\
         \x20   }\n\
         }\n",
    )]);
    let mut method_ids = ids_of(&ext, "Bag.php", "Bag.empty()");
    method_ids.extend(ids_of(&ext, "Bag.php", "Bag.isset()"));
    let add_ids = ids_of(&ext, "Bag.php", "Bag.add()");
    assert!(
        !method_ids.is_empty() && !add_ids.is_empty(),
        "both methods and the caller must still be extracted"
    );
    let phantom = edges_between(&ext, &add_ids, &method_ids);
    assert!(
        phantom.is_empty(),
        "a construct in add() bound to a sibling method: {phantom:?}"
    );
}

// php test (ihc.34): needs resolve
#[test]
fn test_construct_is_matched_case_insensitively() {
    let ext = run(&[
        ("Bag.php", BAG),
        (
            "helpers.php",
            "<?php\n\
             namespace App;\n\
             \n\
             function blank(array $a): bool\n\
             {\n\
             \x20   return EMPTY($a);\n\
             }\n",
        ),
    ]);
    let method_ids = ids_of(&ext, "Bag.php", "Bag.empty()");
    let blank_ids = ids_of(&ext, "helpers.php", "blank()");
    assert!(
        !method_ids.is_empty() && !blank_ids.is_empty(),
        "the method and the caller must still be extracted"
    );
    let phantom = edges_between(&ext, &blank_ids, &method_ids);
    assert!(
        phantom.is_empty(),
        "EMPTY() bound to Bag::empty(): {phantom:?}"
    );
}

// php test (ihc.34): needs resolve
#[test]
fn test_calls_inside_construct_arguments_still_resolve() {
    let ext = run(&[(
        "Repo.php",
        "<?php\n\
         namespace App;\n\
         \n\
         class Repo\n\
         {\n\
         \x20   public function load(): array\n\
         \x20   {\n\
         \x20       return [];\n\
         \x20   }\n\
         \n\
         \x20   public function missing(): bool\n\
         \x20   {\n\
         \x20       return empty($this->load());\n\
         \x20   }\n\
         }\n",
    )]);
    let load_ids = ids_of(&ext, "Repo.php", "Repo.load()");
    let missing_ids = ids_of(&ext, "Repo.php", "Repo.missing()");
    assert!(
        !load_ids.is_empty() && !missing_ids.is_empty(),
        "both methods must still be extracted"
    );
    assert!(
        !edges_between(&ext, &missing_ids, &load_ids).is_empty(),
        "$this->load() inside empty(...) must still resolve"
    );
}

// php test (ihc.34): needs resolve
#[test]
fn test_non_construct_function_call_still_resolves() {
    let ext = run(&[
        (
            "helpers.php",
            "<?php\n\
             namespace App;\n\
             \n\
             function format_name(string $n): string\n\
             {\n\
             \x20   return trim($n);\n\
             }\n",
        ),
        (
            "User.php",
            "<?php\n\
             namespace App;\n\
             \n\
             class User\n\
             {\n\
             \x20   public function label(string $n): string\n\
             \x20   {\n\
             \x20       return format_name($n);\n\
             \x20   }\n\
             }\n",
        ),
    ]);
    let target_ids = ids_of(&ext, "helpers.php", "format_name()");
    let caller_ids = ids_of(&ext, "User.php", "User.label()");
    assert!(
        !target_ids.is_empty() && !caller_ids.is_empty(),
        "the function and the caller must still be extracted"
    );
    assert!(
        !edges_between(&ext, &caller_ids, &target_ids).is_empty(),
        "a genuine cross-file function call must still resolve"
    );
}

/// `(name, statement)`: a method named like a construct, the construct used as a keyword in a
/// method and in a function, and the method called through `$this`.
const CONSTRUCT_CASES: [(&str, &str); 6] = [
    ("die", "die($value);"),
    ("eval", "eval($value);"),
    ("array", "$result = array($value);"),
    ("exit", "exit($value);"),
    ("list", "list($value) = $values;"),
    ("unset", "unset($value);"),
];

// php test (ihc.34): needs resolve
#[test]
fn test_construct_named_methods_keep_only_real_member_calls() {
    for (name, statement) in CONSTRUCT_CASES {
        let bag = format!(
            "<?php\nclass Bag {{\n public function {name}($value) {{ return $value; }}\n \
             public function constructUse($value, $values) {{ {statement} }}\n \
             public function memberUse($value) {{ return $this->{name}($value); }}\n}}\n"
        );
        let outside = format!("<?php\nfunction externalUse($value, $values) {{ {statement} }}\n");
        let ext = run(&[("Bag.php", bag.as_str()), ("outside.php", outside.as_str())]);
        let target = ids_of(&ext, "Bag.php", &format!("Bag.{name}()"));
        let local = ids_of(&ext, "Bag.php", "Bag.constructUse()");
        let external = ids_of(&ext, "outside.php", "externalUse()");
        let member = ids_of(&ext, "Bag.php", "Bag.memberUse()");
        assert!(
            !target.is_empty() && !local.is_empty() && !external.is_empty() && !member.is_empty(),
            "{name}: a node is missing"
        );
        let from: BTreeSet<&str> = local.union(&external).copied().collect();
        assert!(
            edges_between(&ext, &from, &target).is_empty(),
            "{name}: the keyword use bound to the method"
        );
        assert!(
            !edges_between(&ext, &member, &target).is_empty(),
            "{name}: the member call lost its edge"
        );
    }
}

// php test (ihc.34): needs resolve
#[test]
fn test_builtin_named_self_call_does_not_bind_to_another_class() {
    let ext = run(&[(
        "Bag.php",
        "<?php\nclass Bag { public function useList() { $this->list(); } }\n\
         class Other { public function list() {} }\n",
    )]);
    let caller = ids_of(&ext, "Bag.php", "Bag.useList()");
    let target = ids_of(&ext, "Bag.php", "Other.list()");
    assert!(!caller.is_empty() && !target.is_empty());
    assert!(edges_between(&ext, &caller, &target).is_empty());
}

// php test (ihc.34): needs resolve
#[test]
fn test_builtin_named_self_call_does_not_bind_to_a_free_function() {
    let ext = run(&[(
        "Bag.php",
        "<?php\nfunction open() {}\n\
         class Bag { public function useOpen() { $this->open(); } }\n",
    )]);
    let caller = ids_of(&ext, "Bag.php", "Bag.useOpen()");
    let target = ids_of(&ext, "Bag.php", "open()");
    assert!(!caller.is_empty() && !target.is_empty());
    assert!(edges_between(&ext, &caller, &target).is_empty());
}

// php test (ihc.34): needs resolve
#[test]
fn test_builtin_named_this_call_without_a_class_owner_stays_unresolved() {
    let ext = run(&[(
        "Bag.php",
        "<?php\nfunction useList() { $this->list(); }\n\
         function makeListCallable() { return function() { $this->list(); }; }\n\
         class Other { public function list() {} }\n",
    )]);
    let target = ids_of(&ext, "Bag.php", "Other.list()");
    assert!(!target.is_empty() && !ids_of(&ext, "Bag.php", "useList()").is_empty());
    assert!(!ids_of(&ext, "Bag.php", "makeListCallable()").is_empty());
    assert!(
        !ext.edges
            .iter()
            .any(|e| e.relation.as_str() == "calls" && target.contains(e.target.as_str()))
    );
}

// test_php_member_collisions.py (#2810, B01). Go ids ignore `_`, case and a trailing `!`, so
// `_x` and `x` of one type were one node; D-040 keeps them apart (the first declared keeps the
// plain id, the other is salted), and a call binds to the method it names.

const CLASS_B: &str = "<?php\n\
    class B {\n\
    \x20   private function _x() { return 1; }\n\
    \x20   public function x() { return $this->_x(); }\n\
    \x20   public function y() { return $this->x(); }\n\
    }\n";

// php test (ihc.34): needs resolve
#[test]
fn test_both_methods_are_nodes_with_distinct_ids() {
    let ext = run(&[("b.php", CLASS_B)]);
    assert_eq!(
        members(&ext, "B"),
        BTreeSet::from([
            "B._x()".to_string(),
            "B.x()".to_string(),
            "B.y()".to_string()
        ])
    );
}

// php test (ihc.34): needs resolve
#[test]
fn test_calls_bind_to_the_right_method_and_no_self_loop() {
    let ext = run(&[("b.php", CLASS_B)]);
    let calls = pairs(&ext, "calls");
    assert!(calls.contains(&("B.y()".to_string(), "B.x()".to_string())));
    assert!(calls.contains(&("B.x()".to_string(), "B._x()".to_string())));
    assert!(!calls.iter().any(|(s, t)| s == t), "{calls:?}");
}

/// Callers of `B.x()` outside the class.
const USE_SRCS: [&str; 2] = [
    "<?php\nfunction outside() { $b = new B(); return $b->x(); }\n",
    "<?php\nfunction outside(B $b) { return $b->x(); }\n",
];

// php test (ihc.34): needs resolve
#[test]
fn test_external_call_binds_to_the_public_method() {
    for use_src in USE_SRCS {
        let ext = run(&[("b.php", CLASS_B), ("use.php", use_src)]);
        let calls = pairs(&ext, "calls");
        assert!(
            calls.contains(&("outside()".to_string(), "B.x()".to_string())),
            "{use_src}: {calls:?}"
        );
    }
}

// php test (ihc.34): needs resolve
#[test]
fn test_order_does_not_matter() {
    let a = members(
        &run(&[(
            "a.php",
            "<?php\nclass A { private function _x() {} public function x() {} }\n",
        )]),
        "A",
    );
    let b = members(
        &run(&[(
            "a.php",
            "<?php\nclass A { public function x() {} private function _x() {} }\n",
        )]),
        "A",
    );
    let both = BTreeSet::from(["A._x()".to_string(), "A.x()".to_string()]);
    assert_eq!(a, both);
    assert_eq!(b, both);
}

// php test (ihc.34): needs resolve
#[test]
fn test_trait_with_the_same_pattern() {
    let ext = run(&[(
        "t.php",
        "<?php\ntrait T {\n\
         \x20   protected function _x() { return 1; }\n\
         \x20   public function x() { return $this->_x(); }\n\
         \x20   public function y() { return $this->x(); }\n\
         }\n",
    )]);
    assert_eq!(
        members(&ext, "T"),
        BTreeSet::from([
            "T._x()".to_string(),
            "T.x()".to_string(),
            "T.y()".to_string()
        ])
    );
    let calls = pairs(&ext, "calls");
    assert!(calls.contains(&("T.y()".to_string(), "T.x()".to_string())));
    assert!(calls.contains(&("T.x()".to_string(), "T._x()".to_string())));
}

/// An interface, an enum and an abstract class that declare `_x` before `x`.
const BODY_SRCS: [&str; 3] = [
    "<?php\ninterface I { public function _x(); public function x(); }\n",
    "<?php\nenum I { case A; private function _x() {} public function x() {} }\n",
    "<?php\nabstract class I { abstract protected function _x(); public function x() {} }\n",
];

// php test (ihc.34): needs resolve
#[test]
fn test_interface_enum_and_abstract_bodies() {
    for src in BODY_SRCS {
        let ext = run(&[("i.php", src)]);
        assert_eq!(
            members(&ext, "I"),
            BTreeSet::from(["I._x()".to_string(), "I.x()".to_string()]),
            "{src}"
        );
    }
}

// php test (ihc.34): needs resolve
#[test]
fn test_method_names_are_case_insensitive() {
    let ext = run(&[(
        "k.php",
        "<?php\nclass K {\n\
         \x20   private function _run() { return 1; }\n\
         \x20   public function Run() { return $this->_run(); }\n\
         \x20   public function go() { return $this->Run(); }\n\
         }\n",
    )]);
    assert_eq!(
        members(&ext, "K"),
        BTreeSet::from([
            "K._run()".to_string(),
            "K.Run()".to_string(),
            "K.go()".to_string()
        ])
    );
    let calls = pairs(&ext, "calls");
    assert!(calls.contains(&("K.go()".to_string(), "K.Run()".to_string())));
    assert!(calls.contains(&("K.Run()".to_string(), "K._run()".to_string())));
    assert!(!calls.iter().any(|(s, t)| s == t), "{calls:?}");
}

// test_php_object_creation.py (#3115): Go records no `object_creation_expression` (no `new X()`
// edge), and a scoped call binds to the method by its receiver.

// pins Go v0.12.0 (holds only because Go records no `new` expression); upstream 0.9.107 emits a calls edge to the constructed class -> P3
// php test (ihc.34): needs resolve
#[test]
fn test_dynamic_and_self_construction_produce_no_junk() {
    let ext = run(&[(
        "Caller.php",
        "<?php\nnamespace App;\nclass Caller {\n\
         \x20   public function a($cls) { return new $cls(); }\n\
         \x20   public function b() { return new self(); }\n\
         \x20   public function c() { return new static(); }\n}\n",
    )]);
    let calls = pairs(&ext, "calls");
    assert!(
        !calls
            .iter()
            .any(|(_, t)| matches!(t.as_str(), "self" | "static" | "$cls")),
        "{calls:?}"
    );
    let labels = label_set(&ext);
    assert!(!labels.contains("self") && !labels.contains("static"));
}

// php test (ihc.34): needs resolve
#[test]
fn test_static_call_resolves_to_the_actual_method_not_the_class() {
    let ext = run(&[
        (
            "Baz.php",
            "<?php\nnamespace App;\nclass Baz {\n\
             \x20   public static function create(): self { return new self(); }\n}\n",
        ),
        (
            "Caller.php",
            "<?php\nnamespace App;\nclass Caller {\n\
             \x20   public function run() { return Baz::create(); }\n}\n",
        ),
    ]);
    assert!(has_edge(&ext, "Caller.run()", "calls", "Baz.create()"));
    assert!(!has_edge(&ext, "Caller.run()", "calls", "Baz"));
}

// test_php_receiver_member_calls.py: the negative cases. D-234 types a receiver from a property,
// a parameter or a `new` binding (positive cases at the end of this file).

const GREETER: &str = "<?php\nclass Greeter {\n    public function greet(): void {}\n}\n";

/// Whether a `calls` edge from a node labelled `*run*` reaches a `*.greet()` method.
fn greet_edge(ext: &Extraction) -> bool {
    pairs(ext, "calls")
        .iter()
        .any(|(s, t)| s.contains("run") && t.ends_with(".greet()"))
}

// D-234: an untyped receiver stays unresolved, as upstream
// php test (ihc.34): needs resolve
#[test]
fn test_an_untyped_parameter_resolves_to_nothing() {
    let ext = run(&[
        ("Greeter.php", GREETER),
        (
            "App.php",
            "<?php\nclass App {\n\
             \x20   public function run($greeter): void { $greeter->greet(); }\n}\n",
        ),
    ]);
    assert!(!greet_edge(&ext), "{:?}", pairs(&ext, "calls"));
}

// D-234: a union names no one class, as upstream
// php test (ihc.34): needs resolve
#[test]
fn test_a_union_typed_receiver_resolves_to_nothing() {
    let ext = run(&[
        ("Greeter.php", GREETER),
        (
            "Other.php",
            "<?php\nclass Other {\n    public function greet(): void {}\n}\n",
        ),
        (
            "App.php",
            "<?php\nclass App {\n\
             \x20   public function run(Greeter|Other $greeter): void { $greeter->greet(); }\n}\n",
        ),
    ]);
    assert!(!greet_edge(&ext), "{:?}", pairs(&ext, "calls"));
}

// D-234: a longer chain stays unresolved, as upstream
// php test (ihc.34): needs resolve
#[test]
fn test_a_longer_chain_resolves_to_nothing() {
    let ext = run(&[
        ("Greeter.php", GREETER),
        (
            "App.php",
            "<?php\nclass App {\n    private Greeter $greeter;\n\
             \x20   public function run(): void { $this->greeter->inner->greet(); }\n}\n",
        ),
    ]);
    assert!(!greet_edge(&ext), "{:?}", pairs(&ext, "calls"));
}

// D-234: two classes of one name bind neither, as upstream
// php test (ihc.34): needs resolve
#[test]
fn test_two_classes_of_the_same_name_resolve_to_neither() {
    let ext = run(&[
        ("a/Greeter.php", GREETER),
        ("b/Greeter.php", GREETER),
        (
            "App.php",
            "<?php\nclass App {\n    private Greeter $greeter;\n\
             \x20   public function run(): void { $this->greeter->greet(); }\n}\n",
        ),
    ]);
    assert!(!greet_edge(&ext), "{:?}", pairs(&ext, "calls"));
}

// #927: EXTRACTED, as upstream (Go: INFERRED)
// php test (ihc.34): needs resolve
#[test]
fn test_a_static_call_keeps_its_own_path() {
    let ext = run(&[
        (
            "Helper.php",
            "<?php\nclass Helper {\n    public static function format(): void {}\n}\n",
        ),
        (
            "App.php",
            "<?php\nclass App {\n    public function run(): void { Helper::format(); }\n}\n",
        ),
    ]);
    let edge = find_edge(&ext, "App.run()", "calls", "Helper.format()")
        .unwrap_or_else(|| panic!("{:?}", pairs(&ext, "calls")));
    assert_eq!(edge.confidence, Confidence::EXTRACTED);
}

// test_php_static_call_resolution.py (#3872): a scoped call binds to the method named by the
// scope text, EXTRACTED, or by `self`, `static` and `parent`, INFERRED.

const HELPER: &str = "<?php\nnamespace App;\nclass Helper {\n\
    \x20   public static function sanitize($x) { return $x; }\n}\n";

// #927: EXTRACTED, as upstream (Go: INFERRED)
// php test (ihc.34): needs resolve
#[test]
fn test_same_namespace_static_call_is_extracted_not_inferred() {
    let ext = run(&[
        ("Helper.php", HELPER),
        (
            "Caller.php",
            "<?php\nnamespace App;\nclass Caller {\n\
             \x20   public function run($x) { return Helper::sanitize($x); }\n}\n",
        ),
    ]);
    let edge = find_edge(&ext, "Caller.run()", "calls", "Helper.sanitize()")
        .unwrap_or_else(|| panic!("{:?}", pairs(&ext, "calls")));
    assert_eq!(edge.confidence, Confidence::EXTRACTED);
    assert_eq!(edge.confidence_score, 0.0);
}

// D-1240: EXTRACTED, as upstream (Go: INFERRED)
// php test (ihc.34): needs resolve
#[test]
fn test_self_and_static_scope_resolve_to_enclosing_class() {
    let ext = run(&[
        (
            "Widget.php",
            "<?php\nnamespace App;\nclass Widget {\n\
             \x20   public static function build() { return self::helper(); }\n\
             \x20   public static function render() { return static::helper(); }\n\
             \x20   public static function helper() { return 1; }\n}\n",
        ),
        (
            "Decoy.php",
            "<?php\nnamespace App;\nclass Decoy {\n\
             \x20   public static function helper() { return 2; }\n}\n",
        ),
    ]);
    assert!(has_edge(&ext, "Widget.build()", "calls", "Widget.helper()"));
    assert!(has_edge(
        &ext,
        "Widget.render()",
        "calls",
        "Widget.helper()"
    ));
    assert!(!has_edge(&ext, "Widget.build()", "calls", "Decoy.helper()"));
    let edge = find_edge(&ext, "Widget.build()", "calls", "Widget.helper()").unwrap();
    assert_eq!(edge.confidence, Confidence::EXTRACTED);
}

// php test (ihc.34): needs resolve
#[test]
fn test_self_scope_does_not_resolve_to_other_class() {
    let ext = run(&[
        (
            "A.php",
            "<?php\nnamespace App;\nclass A {\n\
             \x20   public function build() { return self::helper(); }\n}\n",
        ),
        (
            "B.php",
            "<?php\nnamespace App;\nclass B {\n\
             \x20   public function helper() { return 1; }\n}\n",
        ),
    ]);
    let calls = pairs(&ext, "calls");
    assert!(!calls.iter().any(|(s, _)| s == "A.build()"), "{calls:?}");
}

// php test (ihc.34): needs resolve
#[test]
fn test_parent_scope_resolves_through_inheritance() {
    let ext = run(&[
        (
            "Base.php",
            "<?php\nnamespace App;\nclass Base {\n\
             \x20   public static function helper() { return 1; }\n}\n",
        ),
        (
            "Child.php",
            "<?php\nnamespace App;\nclass Child extends Base {\n\
             \x20   public static function run() { return parent::helper(); }\n}\n",
        ),
    ]);
    assert!(has_edge(&ext, "Child.run()", "calls", "Base.helper()"));
}

// php test (ihc.34): needs resolve
#[test]
fn test_dynamic_scope_produces_no_phantom_edge() {
    let ext = run(&[(
        "Caller.php",
        "<?php\nnamespace App;\nclass Caller {\n\
         \x20   public function run($cls) { return $cls::helper(); }\n\
         \x20   public function helper() { return 1; }\n}\n",
    )]);
    let calls = pairs(&ext, "calls");
    assert!(!calls.iter().any(|(s, _)| s == "Caller.run()"), "{calls:?}");
}

// #927: EXTRACTED, as upstream (Go: INFERRED)
// php test (ihc.34): needs resolve
#[test]
fn test_lowercase_class_name_still_resolves() {
    let ext = run(&[
        (
            "helper.php",
            "<?php\nnamespace App;\nclass helper {\n\
             \x20   public static function sanitize($x) { return $x; }\n}\n",
        ),
        (
            "Caller.php",
            "<?php\nnamespace App;\nclass Caller {\n\
             \x20   public function run($x) { return helper::sanitize($x); }\n}\n",
        ),
    ]);
    let edge = find_edge(&ext, "Caller.run()", "calls", "helper.sanitize()")
        .unwrap_or_else(|| panic!("{:?}", pairs(&ext, "calls")));
    assert_eq!(edge.confidence, Confidence::EXTRACTED);
}

// #927: EXTRACTED, as upstream (Go: INFERRED)
// php test (ihc.34): needs resolve
#[test]
fn test_fully_qualified_scope_resolves_by_last_segment() {
    let ext = run(&[
        ("Helper.php", HELPER),
        (
            "Caller.php",
            "<?php\nnamespace Other;\nclass Caller {\n\
             \x20   public function run($x) { return \\App\\Helper::sanitize($x); }\n}\n",
        ),
    ]);
    let edge = find_edge(&ext, "Caller.run()", "calls", "Helper.sanitize()")
        .unwrap_or_else(|| panic!("{:?}", pairs(&ext, "calls")));
    assert_eq!(edge.confidence, Confidence::EXTRACTED);
}

// test_php_type_resolution.py. #927: a base class is the one its `use` or its qualifier names, else
// the one of the file's namespace, else the one the name alone finds.

/// The nodes labelled `label` that have a source file: the corpus definitions, not stubs.
fn class_defs<'a>(ext: &'a Extraction, label: &str) -> Vec<&'a crate::model::Node> {
    ext.nodes
        .iter()
        .filter(|n| n.label == label && !n.source_file.is_empty())
        .collect()
}

fn node_by_id<'a>(ext: &'a Extraction, id: &str) -> Option<&'a crate::model::Node> {
    ext.nodes.iter().find(|n| n.id == id)
}

/// The edges of `relation` whose source node is labelled `src`.
fn edges_from<'a>(ext: &'a Extraction, src: &str, relation: &str) -> Vec<&'a Edge> {
    let label = id2label(ext);
    ext.edges
        .iter()
        .filter(|e| e.relation.as_str() == relation && label.get(e.source.as_str()) == Some(&src))
        .collect()
}

// #927: the `use` names a class outside the corpus: a stub (upstream labels it by its full name).
// php test (ihc.34): needs resolve
#[test]
fn test_php_external_namespaced_base_does_not_collapse_onto_internal_class() {
    let ext = run(&[
        (
            "app/Models/Page.php",
            "<?php\nnamespace App\\Models;\nclass Page extends Model {}\n",
        ),
        (
            "app/Filament/Pages/ManageSiteSettings.php",
            "<?php\nnamespace App\\Filament\\Pages;\n\
             use Filament\\Pages\\Page;\n\
             class ManageSiteSettings extends Page {}\n",
        ),
    ]);
    // Exactly one internal `Page` definition, and it is App\Models\Page.
    let page_defs = class_defs(&ext, "Page");
    assert_eq!(page_defs.len(), 1);
    assert!(page_defs[0].source_file.contains("Models"));
    let internal_page_id = page_defs[0].id;

    let inherits = edges_from(&ext, "ManageSiteSettings", "inherits");
    assert!(
        !inherits.is_empty(),
        "expected an inherits edge from ManageSiteSettings"
    );
    for e in &inherits {
        assert_ne!(e.target, internal_page_id);
    }

    // The file-level import edge does not target the internal Page.
    let imports = edges_from(&ext, "ManageSiteSettings.php", "imports");
    for e in &imports {
        assert_ne!(e.target, internal_page_id);
        let tgt = node_by_id(&ext, &e.target).expect("import target node");
        assert_eq!(tgt.label, "Filament\\Pages\\Page");
    }
}

// php test (ihc.34): needs resolve
#[test]
fn test_php_ambiguous_base_disambiguated_by_use() {
    let ext = run(&[
        (
            "app/Models/Page.php",
            "<?php\nnamespace App\\Models;\nclass Page {}\n",
        ),
        (
            "app/Cms/Page.php",
            "<?php\nnamespace App\\Cms;\nclass Page {}\n",
        ),
        (
            "app/Cms/Editor.php",
            "<?php\nnamespace App\\Cms;\n\
             use App\\Cms\\Page;\n\
             class Editor extends Page {}\n",
        ),
    ]);
    let inherits = edges_from(&ext, "Editor", "inherits");
    assert_eq!(inherits.len(), 1);
    let tgt = node_by_id(&ext, &inherits[0].target).expect("inherits target node");
    assert!(!tgt.source_file.is_empty());
    assert!(tgt.source_file.contains("Cms") && !tgt.source_file.contains("Models"));
}

// php test (ihc.34): needs resolve
#[test]
fn test_php_aliased_import_edge_shares_target_with_plain_import() {
    let ext = run(&[
        (
            "src/A.php",
            "<?php\nnamespace App;\n\
             use GuzzleHttp\\Client;\n\
             class A { public function __construct(private Client $client) {} }\n",
        ),
        (
            "src/B.php",
            "<?php\nnamespace App;\n\
             use GuzzleHttp\\Client as HttpClient;\n\
             class B { public function __construct(private HttpClient $client) {} }\n",
        ),
    ]);
    let a = edges_from(&ext, "A.php", "imports");
    let b = edges_from(&ext, "B.php", "imports");
    assert!(!a.is_empty() && !b.is_empty());
    assert_eq!(
        a[0].target, b[0].target,
        "plain and aliased imports of the same class split into different targets"
    );
    let tgt = node_by_id(&ext, &a[0].target).expect("import target node");
    assert_eq!(tgt.label, "GuzzleHttp\\Client");
}

// php test (ihc.34): needs resolve
#[test]
fn test_php_distinct_aliases_for_same_named_classes_do_not_collapse() {
    let ext = run(&[(
        "src/A.php",
        "<?php\nnamespace App;\n\
         use App\\Models\\Session as ModelSession;\n\
         use Shopify\\Auth\\Session as ShopifySession;\n\
         class A {\n\
         \x20   public function __construct(private ModelSession $m, private ShopifySession $s) {}\n\
         }\n",
    )]);
    let imports: BTreeSet<&str> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "imports")
        .map(|e| e.target.as_str())
        .collect();
    let labels: BTreeSet<&str> = imports
        .iter()
        .map(|t| {
            node_by_id(&ext, t)
                .expect("import target node")
                .label
                .as_str()
        })
        .collect();
    assert!(labels.contains("App\\Models\\Session"), "{labels:?}");
    assert!(labels.contains("Shopify\\Auth\\Session"), "{labels:?}");
    assert_eq!(
        imports.len(),
        2,
        "distinct aliased classes collapsed onto one target: {imports:?}"
    );
}

// #927: Go read no `use ... as`.
// php test (ihc.34): needs resolve
#[test]
fn test_php_use_alias_resolves() {
    let ext = run(&[
        ("src/Foo/Bar.php", "<?php\nnamespace Foo;\nclass Bar {}\n"),
        (
            "src/App/X.php",
            "<?php\nnamespace App;\n\
             use Foo\\Bar as Baz;\n\
             class X extends Baz {}\n",
        ),
    ]);
    let inherits = edges_from(&ext, "X", "inherits");
    assert!(!inherits.is_empty());
    let tgt = node_by_id(&ext, &inherits[0].target).expect("inherits target node");
    assert_eq!(tgt.label, "Bar");
    assert_eq!(tgt.source_file, "src/Foo/Bar.php");
}

// php test (ihc.34): needs resolve
#[test]
fn test_php_fully_qualified_base_resolves() {
    let ext = run(&[
        (
            "app/Models/Page.php",
            "<?php\nnamespace App\\Models;\nclass Page {}\n",
        ),
        (
            "app/Http/Y.php",
            "<?php\nnamespace App\\Http;\n\
             class Y extends \\App\\Models\\Page {}\n",
        ),
    ]);
    let inherits = edges_from(&ext, "Y", "inherits");
    assert!(!inherits.is_empty());
    let tgt = node_by_id(&ext, &inherits[0].target).expect("inherits target node");
    assert!(!tgt.source_file.is_empty());
    assert!(tgt.source_file.contains("Models"));
}

// php test (ihc.34): needs resolve
#[test]
fn test_php_plain_no_namespace_inheritance_preserved() {
    let ext = run(&[
        ("src/Base.php", "<?php\nclass Base {}\n"),
        ("src/Child.php", "<?php\nclass Child extends Base {}\n"),
    ]);
    let inherits: Vec<&Edge> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "inherits")
        .collect();
    assert!(!inherits.is_empty());
    let tgt = node_by_id(&ext, &inherits[0].target).expect("inherits target node");
    assert!(
        !tgt.source_file.is_empty(),
        "no-namespace inheritance must still resolve to the real Base def"
    );
    assert_eq!(tgt.label, "Base");
}

// #927: the import is an edge to the corpus class.
// php test (ihc.34): needs resolve
#[test]
fn test_php_import_resolves_when_target_name_prefixes_sibling_classes() {
    let mut srcs: Vec<(String, String)> = vec![
        (
            "src/Pivot.php".to_string(),
            "<?php\nnamespace App\\Entities;\nclass Pivot {}\n".to_string(),
        ),
        (
            "src/ModelWithRelation.php".to_string(),
            "<?php\nnamespace App\\Models;\n\
             use App\\Entities\\Pivot;\n\
             class ModelWithRelation {}\n"
                .to_string(),
        ),
    ];
    for name in [
        "PivotRepository",
        "PivotRepositoryEloquent",
        "PivotValidator",
    ] {
        srcs.push((
            format!("src/{name}.php"),
            format!("<?php\nnamespace App\\Repositories;\nclass {name} {{}}\n"),
        ));
    }
    let srcs: Vec<(&str, &str)> = srcs.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    let ext = run(&srcs);
    let pivot_id = class_defs(&ext, "Pivot")[0].id;
    let imports = edges_from(&ext, "ModelWithRelation.php", "imports");
    assert_eq!(imports.len(), 1);
    assert_eq!(imports[0].target, pivot_id);
}

/// The literal `(rel, src)` PHP sources of the tests above and of the PHP files of the
/// `nodeid.rs`, `references.rs` and `bash_scriptinvocation.rs` tests, verbatim.
const SMOKE_SRCS: &[(&str, &str)] = &[
    (
        "A.php",
        "<?php\n\
         class A {\n\
         \x20   function isset($k) { return true; }\n\
         \x20   function list() { return []; }\n\
         \x20   function run($x) {\n\
         \x20       if (isset($x)) { return $this->list(); }\n\
         \x20       return empty($x) ? array() : EXIT();\n\
         \x20   }\n\
         }\n",
    ),
    (
        "svc.php",
        "<?php\n\
         function target($x) { return $x; }\n\
         class Service {\n\
         \x20   public function run() {\n\
         \x20       $cb = function($x) { return target($x); };\n\
         \x20       return $cb;\n\
         \x20   }\n\
         }\n",
    ),
    (
        "Perms.php",
        "<?php\nnamespace App;\nclass Base { const SEED = 1; }\n\
         class C extends Base {\n\
         \x20   const A = 1;\n\
         \x20   const B = self::A;\n\
         \x20   private int $x = static::A;\n\
         \x20   public function __construct(int $n = parent::SEED) {}\n\
         }\n",
    ),
    ("Bag.php", BAG),
    (
        "Mailer.php",
        "<?php\n\
         namespace App;\n\
         \n\
         class Mailer\n\
         {\n\
         \x20   public function send(array $to): void\n\
         \x20   {\n\
         \x20       if (empty($to) || !isset($to[0])) {\n\
         \x20           return;\n\
         \x20       }\n\
         \x20   }\n\
         }\n",
    ),
    (
        "Bag.php",
        "<?php\n\
         namespace App;\n\
         \n\
         class Bag\n\
         {\n\
         \x20   private array $items = [];\n\
         \n\
         \x20   public function empty(): bool\n\
         \x20   {\n\
         \x20       return $this->items === [];\n\
         \x20   }\n\
         \n\
         \x20   public function isset(string $k): bool\n\
         \x20   {\n\
         \x20       return array_key_exists($k, $this->items);\n\
         \x20   }\n\
         \n\
         \x20   public function add(string $k, $v): void\n\
         \x20   {\n\
         \x20       if (empty($k) || isset($this->items[$k])) {\n\
         \x20           return;\n\
         \x20       }\n\
         \x20       $this->items[$k] = $v;\n\
         \x20   }\n\
         }\n",
    ),
    (
        "helpers.php",
        "<?php\n\
         namespace App;\n\
         \n\
         function blank(array $a): bool\n\
         {\n\
         \x20   return EMPTY($a);\n\
         }\n",
    ),
    (
        "Repo.php",
        "<?php\n\
         namespace App;\n\
         \n\
         class Repo\n\
         {\n\
         \x20   public function load(): array\n\
         \x20   {\n\
         \x20       return [];\n\
         \x20   }\n\
         \n\
         \x20   public function missing(): bool\n\
         \x20   {\n\
         \x20       return empty($this->load());\n\
         \x20   }\n\
         }\n",
    ),
    (
        "helpers.php",
        "<?php\n\
         namespace App;\n\
         \n\
         function format_name(string $n): string\n\
         {\n\
         \x20   return trim($n);\n\
         }\n",
    ),
    (
        "User.php",
        "<?php\n\
         namespace App;\n\
         \n\
         class User\n\
         {\n\
         \x20   public function label(string $n): string\n\
         \x20   {\n\
         \x20       return format_name($n);\n\
         \x20   }\n\
         }\n",
    ),
    (
        "Bag.php",
        "<?php\nclass Bag { public function useList() { $this->list(); } }\n\
         class Other { public function list() {} }\n",
    ),
    (
        "Bag.php",
        "<?php\nfunction open() {}\n\
         class Bag { public function useOpen() { $this->open(); } }\n",
    ),
    (
        "Bag.php",
        "<?php\nfunction useList() { $this->list(); }\n\
         function makeListCallable() { return function() { $this->list(); }; }\n\
         class Other { public function list() {} }\n",
    ),
    ("b.php", CLASS_B),
    (
        "a.php",
        "<?php\nclass A { private function _x() {} public function x() {} }\n",
    ),
    (
        "a.php",
        "<?php\nclass A { public function x() {} private function _x() {} }\n",
    ),
    (
        "t.php",
        "<?php\ntrait T {\n\
         \x20   protected function _x() { return 1; }\n\
         \x20   public function x() { return $this->_x(); }\n\
         \x20   public function y() { return $this->x(); }\n\
         }\n",
    ),
    (
        "k.php",
        "<?php\nclass K {\n\
         \x20   private function _run() { return 1; }\n\
         \x20   public function Run() { return $this->_run(); }\n\
         \x20   public function go() { return $this->Run(); }\n\
         }\n",
    ),
    (
        "Caller.php",
        "<?php\nnamespace App;\nclass Caller {\n\
         \x20   public function a($cls) { return new $cls(); }\n\
         \x20   public function b() { return new self(); }\n\
         \x20   public function c() { return new static(); }\n}\n",
    ),
    (
        "Baz.php",
        "<?php\nnamespace App;\nclass Baz {\n\
         \x20   public static function create(): self { return new self(); }\n}\n",
    ),
    (
        "Caller.php",
        "<?php\nnamespace App;\nclass Caller {\n\
         \x20   public function run() { return Baz::create(); }\n}\n",
    ),
    ("Greeter.php", GREETER),
    (
        "App.php",
        "<?php\nclass App {\n\
         \x20   public function run($greeter): void { $greeter->greet(); }\n}\n",
    ),
    (
        "Other.php",
        "<?php\nclass Other {\n    public function greet(): void {}\n}\n",
    ),
    (
        "App.php",
        "<?php\nclass App {\n\
         \x20   public function run(Greeter|Other $greeter): void { $greeter->greet(); }\n}\n",
    ),
    (
        "App.php",
        "<?php\nclass App {\n    private Greeter $greeter;\n\
         \x20   public function run(): void { $this->greeter->inner->greet(); }\n}\n",
    ),
    ("a/Greeter.php", GREETER),
    ("b/Greeter.php", GREETER),
    (
        "App.php",
        "<?php\nclass App {\n    private Greeter $greeter;\n\
         \x20   public function run(): void { $this->greeter->greet(); }\n}\n",
    ),
    (
        "Helper.php",
        "<?php\nclass Helper {\n    public static function format(): void {}\n}\n",
    ),
    (
        "App.php",
        "<?php\nclass App {\n    public function run(): void { Helper::format(); }\n}\n",
    ),
    ("Helper.php", HELPER),
    (
        "Caller.php",
        "<?php\nnamespace App;\nclass Caller {\n\
         \x20   public function run($x) { return Helper::sanitize($x); }\n}\n",
    ),
    (
        "Widget.php",
        "<?php\nnamespace App;\nclass Widget {\n\
         \x20   public static function build() { return self::helper(); }\n\
         \x20   public static function render() { return static::helper(); }\n\
         \x20   public static function helper() { return 1; }\n}\n",
    ),
    (
        "Decoy.php",
        "<?php\nnamespace App;\nclass Decoy {\n\
         \x20   public static function helper() { return 2; }\n}\n",
    ),
    (
        "A.php",
        "<?php\nnamespace App;\nclass A {\n\
         \x20   public function build() { return self::helper(); }\n}\n",
    ),
    (
        "B.php",
        "<?php\nnamespace App;\nclass B {\n\
         \x20   public function helper() { return 1; }\n}\n",
    ),
    (
        "Base.php",
        "<?php\nnamespace App;\nclass Base {\n\
         \x20   public static function helper() { return 1; }\n}\n",
    ),
    (
        "Child.php",
        "<?php\nnamespace App;\nclass Child extends Base {\n\
         \x20   public static function run() { return parent::helper(); }\n}\n",
    ),
    (
        "Caller.php",
        "<?php\nnamespace App;\nclass Caller {\n\
         \x20   public function run($cls) { return $cls::helper(); }\n\
         \x20   public function helper() { return 1; }\n}\n",
    ),
    (
        "helper.php",
        "<?php\nnamespace App;\nclass helper {\n\
         \x20   public static function sanitize($x) { return $x; }\n}\n",
    ),
    (
        "Caller.php",
        "<?php\nnamespace App;\nclass Caller {\n\
         \x20   public function run($x) { return helper::sanitize($x); }\n}\n",
    ),
    (
        "Caller.php",
        "<?php\nnamespace Other;\nclass Caller {\n\
         \x20   public function run($x) { return \\App\\Helper::sanitize($x); }\n}\n",
    ),
    (
        "app/Models/Page.php",
        "<?php\nnamespace App\\Models;\nclass Page extends Model {}\n",
    ),
    (
        "app/Filament/Pages/ManageSiteSettings.php",
        "<?php\nnamespace App\\Filament\\Pages;\n\
         use Filament\\Pages\\Page;\n\
         class ManageSiteSettings extends Page {}\n",
    ),
    (
        "app/Models/Page.php",
        "<?php\nnamespace App\\Models;\nclass Page {}\n",
    ),
    (
        "app/Cms/Page.php",
        "<?php\nnamespace App\\Cms;\nclass Page {}\n",
    ),
    (
        "app/Cms/Editor.php",
        "<?php\nnamespace App\\Cms;\n\
         use App\\Cms\\Page;\n\
         class Editor extends Page {}\n",
    ),
    (
        "src/A.php",
        "<?php\nnamespace App;\n\
         use GuzzleHttp\\Client;\n\
         class A { public function __construct(private Client $client) {} }\n",
    ),
    (
        "src/B.php",
        "<?php\nnamespace App;\n\
         use GuzzleHttp\\Client as HttpClient;\n\
         class B { public function __construct(private HttpClient $client) {} }\n",
    ),
    (
        "src/A.php",
        "<?php\nnamespace App;\n\
         use App\\Models\\Session as ModelSession;\n\
         use Shopify\\Auth\\Session as ShopifySession;\n\
         class A {\n\
         \x20   public function __construct(private ModelSession $m, private ShopifySession $s) {}\n\
         }\n",
    ),
    ("src/Foo/Bar.php", "<?php\nnamespace Foo;\nclass Bar {}\n"),
    (
        "src/App/X.php",
        "<?php\nnamespace App;\n\
         use Foo\\Bar as Baz;\n\
         class X extends Baz {}\n",
    ),
    (
        "app/Http/Y.php",
        "<?php\nnamespace App\\Http;\n\
         class Y extends \\App\\Models\\Page {}\n",
    ),
    ("src/Base.php", "<?php\nclass Base {}\n"),
    ("src/Child.php", "<?php\nclass Child extends Base {}\n"),
    (
        "src/Pivot.php",
        "<?php\nnamespace App\\Entities;\nclass Pivot {}\n",
    ),
    (
        "src/ModelWithRelation.php",
        "<?php\nnamespace App\\Models;\n\
         use App\\Entities\\Pivot;\n\
         class ModelWithRelation {}\n",
    ),
    // nodeid.rs test_go_blank_func_keeps_its_node
    ("php/t.php", "<?php\nfunction __($s) { return $s; }\n"),
    // references.rs test_php_references
    ("b.php", "<?php\nclass Late {}\nclass Uniq {}\n"),
    (
        "a.php",
        r#"<?php
namespace App;
use Ext\Lib\Ext;
interface IEarly {}
class Early {}
#[Attr1]
class User extends MissingBase implements IMiss, IEarly {
    use TraitMiss, Early;
    public Early $e;
    public ?Late $l;
    public int|Uniq $u;
    public \Other\Qual $q;
    public Ext $x;
    public self $s;
    public array $arr;
    public function __construct(private Ctor2 $p, int $n, ?Param3 $z = null) {}
    #[Attr2]
    public function meth(Param1 $a, int $b, Early&Inter $c): ?Ret3 { return null; }
    public function m3(): static { return $this; }
    public function m4(parent $p): void {}
    public function m6(): Ext\Deep {}
}
interface I2 extends IMiss1, IEarly { public function im(Late $x): Early; }
function top(Late $a, Top1 $b): TopRet {}
trait TrA { public Late $tl; }
enum En: string implements IMiss2 { case A = 'a'; }
"#,
    ),
    // references.rs test_qualified_name_needs_its_qualifier
    (
        "lib/Base.php",
        "<?php\nnamespace App\\Lib;\nclass Base {}\n",
    ),
    (
        "app/K.php",
        "<?php\nclass K extends \\Ext\\Other\\Base {}\nclass L extends \\App\\Lib\\Base {}\n",
    ),
    // bash_scriptinvocation.rs test_bash_php_dash_e_keeps_edge
    ("s.php", "<?php\n"),
];

/// smoke; the real checks are the ihc.18-ignored tests
///
/// Runs `extract_php`, without `resolve`, on the `phpproj` files and on every PHP source of the
/// resolve-dependent tests once: [`SMOKE_SRCS`] and the sources the tests build.
#[test]
fn smoke_extract_php_sources() {
    kinds::register_kinds();
    let root = testdata().join("extract").join("phpproj");
    // `None` is Go's parse-budget recover.
    for f in ["util/math.php", "web/server.php"] {
        let src = std::fs::read(root.join(f)).unwrap_or_else(|e| panic!("read {f}: {e}"));
        assert!(
            extract_php(f, &src).is_some(),
            "phpproj/{f}: parse over budget"
        );
    }

    let mut srcs: Vec<(String, String)> = SMOKE_SRCS
        .iter()
        .map(|(rel, src)| (rel.to_string(), src.to_string()))
        .collect();
    // The bodies `refs` is called with.
    for body in [
        "class Settings {\n    private Role $fallback = Role::Viewer;\n}\n",
        "class Guard {\n    public function __construct(private Role $default = Role::Viewer) {}\n}\n",
        "class Check {\n    public function pick(): Role { return Role::Viewer; }\n}\n",
        "class S {\n    private Role $f = \\App\\Role::Viewer;\n}\n",
    ] {
        srcs.push((
            "Perms.php".to_string(),
            format!("<?php\nnamespace App;\n{ENUM_ROLE}{body}"),
        ));
    }
    for (name, statement) in CONSTRUCT_CASES {
        srcs.push((
            "Bag.php".to_string(),
            format!(
                "<?php\nclass Bag {{\n public function {name}($value) {{ return $value; }}\n \
                 public function constructUse($value, $values) {{ {statement} }}\n \
                 public function memberUse($value) {{ return $this->{name}($value); }}\n}}\n"
            ),
        ));
        srcs.push((
            "outside.php".to_string(),
            format!("<?php\nfunction externalUse($value, $values) {{ {statement} }}\n"),
        ));
    }
    for src in USE_SRCS {
        srcs.push(("use.php".to_string(), src.to_string()));
    }
    for src in BODY_SRCS {
        srcs.push(("i.php".to_string(), src.to_string()));
    }
    for name in [
        "PivotRepository",
        "PivotRepositoryEloquent",
        "PivotValidator",
    ] {
        srcs.push((
            format!("src/{name}.php"),
            format!("<?php\nnamespace App\\Repositories;\nclass {name} {{}}\n"),
        ));
    }

    let mut seen: BTreeSet<&(String, String)> = BTreeSet::new();
    for s in &srcs {
        if !seen.insert(s) {
            continue;
        }
        let (rel, src) = s;
        assert!(
            extract_php(rel, src.as_bytes()).is_some(),
            "{rel}: parse over budget: {src:?}"
        );
    }
}

// test_php_member_call_gaps.py (0gc.95, D-144): `$this->m()` binds through the enclosing class,
// a scoped or `$this` call looks the method up the `inherits` chain (a used trait before the
// parent), and every call site to one callee keeps its line.

fn calls_to(ext: &Extraction, src: &str, tgt: &str) -> Vec<String> {
    let label = id2label(ext);
    let mut v: Vec<String> = ext
        .edges
        .iter()
        .filter(|e| {
            e.relation.as_str() == "calls"
                && label.get(e.source.as_str()) == Some(&src)
                && label.get(e.target.as_str()) == Some(&tgt)
        })
        .map(|e| e.source_location.to_string())
        .collect();
    v.sort();
    v
}

const BASE_HELPER: (&str, &str) = (
    "Base.php",
    "<?php\nclass Base {\n    public function helper() { return 1; }\n}\n",
);
const DECOY_HELPER: (&str, &str) = (
    "Decoy.php",
    "<?php\nclass Decoy {\n    public function helper() { return 2; }\n}\n",
);

#[test]
fn test_php_this_call_to_an_inherited_method_binds_the_parent_method() {
    let ext = run(&[
        BASE_HELPER,
        (
            "Child.php",
            "<?php\nclass Child extends Base {\n    public function run() { return $this->helper(); }\n}\n",
        ),
        DECOY_HELPER,
    ]);
    assert_eq!(calls_to(&ext, "Child.run()", "Base.helper()").len(), 1);
    assert!(!has_edge(&ext, "Child.run()", "calls", "Decoy.helper()"));
}

#[test]
fn test_php_parent_call_two_levels_up_binds_the_grandparent_method() {
    let ext = run(&[
        (
            "Base.php",
            "<?php\nclass Base {\n    public function setup() { return 1; }\n}\n",
        ),
        ("Middle.php", "<?php\nclass Middle extends Base {\n}\n"),
        (
            "Leaf.php",
            "<?php\nclass Leaf extends Middle {\n    public function boot() { return parent::setup(); }\n}\n",
        ),
    ]);
    assert_eq!(calls_to(&ext, "Leaf.boot()", "Base.setup()").len(), 1);
}

#[test]
fn test_php_nearest_declaring_class_wins() {
    let ext = run(&[
        BASE_HELPER,
        (
            "Middle.php",
            "<?php\nclass Middle extends Base {\n    public function helper() { return 2; }\n}\n",
        ),
        (
            "Leaf.php",
            "<?php\nclass Leaf extends Middle {\n    public function run() { return $this->helper(); }\n}\n",
        ),
    ]);
    assert_eq!(calls_to(&ext, "Leaf.run()", "Middle.helper()").len(), 1);
    assert!(!has_edge(&ext, "Leaf.run()", "calls", "Base.helper()"));
}

#[test]
fn test_php_this_call_with_no_declaring_class_in_the_chain_binds_nothing() {
    let ext = run(&[
        ("Base.php", "<?php\nclass Base {\n}\n"),
        (
            "Child.php",
            "<?php\nclass Child extends Base {\n    public function run() { return $this->helper(); }\n}\n",
        ),
        DECOY_HELPER,
    ]);
    assert!(!has_edge(&ext, "Child.run()", "calls", "Decoy.helper()"));
}

const MIXIN: (&str, &str) = (
    "Mixin.php",
    "<?php\ntrait Mixin {\n    public function helper() { return 2; }\n}\n",
);

#[test]
fn test_php_a_trait_method_wins_over_the_inherited_one() {
    let ext = run(&[
        BASE_HELPER,
        MIXIN,
        (
            "Child.php",
            "<?php\nclass Child extends Base {\n    use Mixin;\n    public function run() { return $this->helper(); }\n}\n",
        ),
    ]);
    assert_eq!(calls_to(&ext, "Child.run()", "Mixin.helper()").len(), 1);
    assert!(!has_edge(&ext, "Child.run()", "calls", "Base.helper()"));
}

#[test]
fn test_php_the_class_own_method_wins_over_its_trait() {
    let ext = run(&[
        BASE_HELPER,
        MIXIN,
        (
            "Child.php",
            "<?php\nclass Child extends Base {\n    use Mixin;\n    public function helper() { return 3; }\n    public function run() { return $this->helper(); }\n}\n",
        ),
    ]);
    assert_eq!(calls_to(&ext, "Child.run()", "Child.helper()").len(), 1);
    assert!(!has_edge(&ext, "Child.run()", "calls", "Mixin.helper()"));
}

#[test]
fn test_php_a_method_from_a_trait_used_by_a_trait_is_found() {
    let ext = run(&[
        (
            "Inner.php",
            "<?php\ntrait Inner {\n    public function helper() { return 1; }\n}\n",
        ),
        ("Outer.php", "<?php\ntrait Outer {\n    use Inner;\n}\n"),
        (
            "Child.php",
            "<?php\nclass Child {\n    use Outer;\n    public function run() { return $this->helper(); }\n}\n",
        ),
    ]);
    assert_eq!(calls_to(&ext, "Child.run()", "Inner.helper()").len(), 1);
}

#[test]
fn test_php_explicit_scope_finds_trait_methods() {
    let ext = run(&[
        MIXIN,
        ("Child.php", "<?php\nclass Child {\n    use Mixin;\n}\n"),
        (
            "Caller.php",
            "<?php\nclass Caller {\n    public function viaScope() { return Child::helper(); }\n}\n",
        ),
    ]);
    assert_eq!(
        calls_to(&ext, "Caller.viaScope()", "Mixin.helper()").len(),
        1
    );
}

#[test]
fn test_php_two_traits_declaring_a_name_tie_for_explicit_scope() {
    let ext = run(&[
        MIXIN,
        (
            "Other.php",
            "<?php\ntrait Other {\n    public function helper() { return 4; }\n}\n",
        ),
        (
            "Child.php",
            "<?php\nclass Child {\n    use Mixin, Other;\n}\n",
        ),
        (
            "Caller.php",
            "<?php\nclass Caller {\n    public function viaScope() { return Child::helper(); }\n}\n",
        ),
    ]);
    assert!(!has_edge(
        &ext,
        "Caller.viaScope()",
        "calls",
        "Mixin.helper()"
    ));
    assert!(!has_edge(
        &ext,
        "Caller.viaScope()",
        "calls",
        "Other.helper()"
    ));
}

#[test]
fn test_php_tied_traits_in_different_dirs_bind_nothing_for_explicit_scope() {
    let ext = run(&[
        (
            "app/Mixin.php",
            "<?php\ntrait Mixin {\n    public function helper() { return 2; }\n}\n",
        ),
        (
            "lib/Other.php",
            "<?php\ntrait Other {\n    public function helper() { return 4; }\n}\n",
        ),
        (
            "app/Child.php",
            "<?php\nclass Child {\n    use Mixin, Other;\n}\n",
        ),
        (
            "app/Caller.php",
            "<?php\nclass Caller {\n    public function viaScope() { return Child::helper(); }\n}\n",
        ),
    ]);
    assert!(!has_edge(
        &ext,
        "Caller.viaScope()",
        "calls",
        "Mixin.helper()"
    ));
    assert!(!has_edge(
        &ext,
        "Caller.viaScope()",
        "calls",
        "Other.helper()"
    ));
}

#[test]
fn test_php_static_calls_resolve_through_self_and_parent() {
    let ext = run(&[
        (
            "Base.php",
            "<?php\nclass Base {\n    public static function setup() { return 0; }\n}\n",
        ),
        (
            "Child.php",
            "<?php\nclass Child extends Base {\n    public function run($x) { return 1; }\n    public function again() { return self::run(1); }\n    public function boot() { return parent::setup(); }\n}\n",
        ),
    ]);
    assert_eq!(calls_to(&ext, "Child.again()", "Child.run()").len(), 1);
    assert_eq!(calls_to(&ext, "Child.boot()", "Base.setup()").len(), 1);
}

#[test]
fn test_php_a_repeat_call_keeps_both_lines() {
    let ext = run(&[
        (
            "Helper.php",
            "<?php\nclass Helper {\n    public static function format($x) { return $x; }\n}\n",
        ),
        (
            "Caller.php",
            "<?php\nclass Caller {\n    public function run($x) {\n        $a = Helper::format($x);\n        $b = Helper::format($a);\n        return $b;\n    }\n}\n",
        ),
    ]);
    assert_eq!(
        calls_to(&ext, "Caller.run()", "Helper.format()"),
        ["L4", "L5"]
    );
}

// ---- upstream test_php_receiver_member_calls.py (D-234, #347) ----
// The positive cases; the negative ones are above. Not ported: the `unresolved_calls` metadata
// of the other-language case (no such metadata here).

/// The `calls` edge from `App.<caller>()` to `<class>.greet()`, if any.
fn greet<'a>(ext: &'a Extraction, caller: &str, class: &str) -> Option<&'a Edge> {
    find_edge(
        ext,
        &format!("App.{caller}()"),
        "calls",
        &format!("{class}.greet()"),
    )
}

fn app(body: &str) -> String {
    format!("<?php\nclass App {{\n{body}\n}}\n")
}

#[test]
fn test_a_typed_property_types_the_receiver() {
    let ext = run(&[
        ("Greeter.php", GREETER),
        (
            "App.php",
            &app(
                "    private Greeter $greeter;\n    public function run(): void { $this->greeter->greet(); }",
            ),
        ),
    ]);
    let e = greet(&ext, "run", "Greeter").expect("edge");
    assert_eq!(e.confidence, Confidence::INFERRED);
}

#[test]
fn test_a_promoted_constructor_parameter_types_the_receiver() {
    let ext = run(&[
        ("Greeter.php", GREETER),
        (
            "App.php",
            &app(
                "    public function __construct(private Greeter $greeter) {}\n    public function run(): void { $this->greeter->greet(); }",
            ),
        ),
    ]);
    assert!(greet(&ext, "run", "Greeter").is_some());
}

#[test]
fn test_a_typed_parameter_types_the_receiver() {
    let ext = run(&[
        ("Greeter.php", GREETER),
        (
            "App.php",
            &app("    public function run(Greeter $greeter): void { $greeter->greet(); }"),
        ),
    ]);
    assert!(greet(&ext, "run", "Greeter").is_some());
}

#[test]
fn test_a_new_binding_types_an_unannotated_local() {
    let ext = run(&[
        ("Greeter.php", GREETER),
        (
            "App.php",
            &app(
                "    public function run(): void {\n        $greeter = new Greeter();\n        $greeter->greet();\n    }",
            ),
        ),
    ]);
    assert!(greet(&ext, "run", "Greeter").is_some());
}

#[test]
fn test_a_nullable_property_type_still_names_one_class() {
    let ext = run(&[
        ("Greeter.php", GREETER),
        (
            "App.php",
            &app(
                "    private ?Greeter $greeter = null;\n    public function run(): void { $this->greeter->greet(); }",
            ),
        ),
    ]);
    assert!(greet(&ext, "run", "Greeter").is_some());
}

#[test]
fn test_the_first_binding_of_a_name_wins() {
    let ext = run(&[
        ("Greeter.php", GREETER),
        (
            "Other.php",
            "<?php\nclass Other {\n    public function greet(): void {}\n}\n",
        ),
        (
            "App.php",
            &app(
                "    private Greeter $greeter;\n    public function run(): void { $this->greeter->greet(); }\n    public function other(Other $greeter): void { $greeter->greet(); }",
            ),
        ),
    ]);
    assert!(greet(&ext, "run", "Greeter").is_some());
    assert!(greet(&ext, "run", "Other").is_none());
}

#[test]
fn test_a_class_from_another_language_never_answers_a_php_receiver() {
    let ext = run(&[
        (
            "App.php",
            &app(
                "    private Greeter $greeter;\n    public function run(): void { $this->greeter->greet(); }",
            ),
        ),
        (
            "Greeter.java",
            "public class Greeter { public void greet() {} }\n",
        ),
    ]);
    assert!(greet(&ext, "run", "Greeter").is_none());
}

// ---- upstream 0.9.133 test_php_nullsafe_member_calls.py (#6125, #869): the scoped receiver types ----

/// The class whose `bar()` each method (or the closure on its line) reaches, for `->` and `?->`.
fn bars(src: &str, want: &[(&str, &str)]) {
    for arrow in ["->", "?->"] {
        let src = src.replace("ARROW", arrow);
        let ext = run(&[("U.php", &src)]);
        let ids = id2label(&ext);
        let got: BTreeSet<(String, String)> = ext
            .edges
            .iter()
            .filter(|e| e.relation == Relation::CALLS && ids[e.target.as_str()].ends_with(".bar()"))
            .map(|e| {
                let at: usize = e.source_location.to_string()[1..].parse().unwrap();
                let line = src.lines().nth(at - 1).unwrap();
                let name = line.split(" function ").nth(1).unwrap();
                let name = name.split('(').next().unwrap();
                let class = ids[e.target.as_str()].trim_end_matches(".bar()");
                (name.to_string(), class.to_string())
            })
            .collect();
        let want = want.iter().map(|(a, b)| (a.to_string(), b.to_string()));
        assert_eq!(got, want.collect(), "{arrow}");
    }
}

#[test]
fn test_a_receiver_is_typed_by_its_own_scope() {
    bars(
        r"<?php
class Foo { public function bar(): void {} }
class Other { public function bar(): void {} }
class U {
    private Foo $g;
    public function a(Foo $g) { $gARROWbar(); }
    public function b(Other $g) { $gARROWbar(); }
    public function c($g) { $gARROWbar(); }
    public function d() { $this->gARROWbar(); }
    public function e() { $g = new Other(); $gARROWbar(); }
    public function f() { $g = new Foo(); $g = new Other(); $gARROWbar(); }
    public function g(Foo $x) { $x = make(); $xARROWbar(); }
    public function h(Foo $x) { return fn() => $xARROWbar(); }
    public function i(Foo $x) { return function () use ($x) { $xARROWbar(); }; }
    public function j(Foo $x) { return function () { $xARROWbar(); }; }
    public function k(array $xs) { foreach ($xs as $x) { $xARROWbar(); } }
    public function l(Other $x, array $xs) { foreach ($xs as $x) {} $xARROWbar(); }
    public function m() { $this->thisARROWbar(); }
    public function n() { $This = new Foo(); $ThisARROWbar(); }
}
",
        &[
            ("a", "Foo"),
            ("b", "Other"),
            ("d", "Foo"),
            ("e", "Other"),
            ("h", "Foo"),
            ("i", "Foo"),
            ("n", "Foo"),
        ],
    );
}

#[test]
fn test_an_untyped_property_is_typed_by_its_class_assignments() {
    bars(
        r"<?php
class Foo { public function bar(): void {} }
class Other { public function bar(): void {} }
class Sub extends Foo {}
class P {
    private $fromParam;
    private $fromNew;
    private $twice;
    private $untyped;
    private $never;
    protected $shared;
    private Foo $declared;
    public function __construct(Foo $fromParam, $raw) {
        $this->fromParam = $fromParam;
        $this->fromNew = new Other();
        $this->twice = new Foo();
        $this->untyped = $raw;
        $this->declared = new Sub();
        $this->shared = new Foo();
    }
    public function reset(): void { $this->twice = new Other(); }
    public function a() { $this->fromParamARROWbar(); }
    public function b() { $this->fromNewARROWbar(); }
    public function c() { $this->twiceARROWbar(); }
    public function d() { $this->untypedARROWbar(); }
    public function e() { $this->neverARROWbar(); }
    public function f() { $this->declaredARROWbar(); }
    public function g() { $this->sharedARROWbar(); }
}
",
        &[("a", "Foo"), ("b", "Other"), ("f", "Foo")],
    );
}

#[test]
fn test_every_rebinding_leaves_a_variable_untyped() {
    bars(
        r"<?php
class Foo { public function bar(): void {} }
class Other { public function bar(): void {} }
class R {
    public function useRebound(Foo $y) { return function () use ($y) { $yARROWbar(); $y = new Other(); }; }
    public function useKept(Foo $y) { return function () use ($y) { $yARROWbar(); }; }
    public function refUse(Foo $y) { $f = function () use (&$y) { $y = new Other(); }; $yARROWbar(); }
    public function caught(Foo $e) { try {} catch (\Exception $e) {} $eARROWbar(); }
    public function global1(Foo $x) { global $x; $xARROWbar(); }
    public function static1() { static $x = null; $x = new Foo(); $xARROWbar(); }
    public function listed() { $x = new Foo(); [$x] = [1]; $xARROWbar(); }
    public function concat() { $x = new Foo(); $x .= 'a'; $xARROWbar(); }
    public function byRef(Foo $x) { $x = &$y; $xARROWbar(); }
    public function variadic(Foo ...$xs) { $xsARROWbar(); }
    public function arrowParam(Other $x) { return fn(Foo $x) => $xARROWbar(); }
}
",
        &[("arrowParam", "Foo"), ("useKept", "Foo")],
    );
}

#[test]
fn test_a_property_any_other_code_can_write_stays_untyped() {
    bars(
        r"<?php
class Foo { public function bar(): void {} }
class Other { public function bar(): void {} }
trait T { public function t(): void {} }
class Q {
    public $pub;
    private $listed;
    private $looped;
    private $foreign;
    private Foo $p;
    public function __construct(array $xs, Q $o) { $this->pub = new Foo(); $this->listed = new Foo(); [$this->listed] = [new Other()]; $this->looped = new Foo(); foreach ($xs as $this->looped) {} $this->foreign = new Foo(); $o->foreign = new Other(); }
    public function a() { $this->pubARROWbar(); }
    public function b() { $this->listedARROWbar(); }
    public function c() { $this->loopedARROWbar(); }
    public function d() { $this->foreignARROWbar(); }
    public function e() { return new class($this->pARROWbar()) { private Other $p; }; }
    public function f() { return new class {
        private Other $p;
        public function g() { $this->pARROWbar(); }
    }; }
}
class WithTrait {
    use T;
    private $p;
    public function __construct() { $this->p = new Foo(); }
    public function h() { $this->pARROWbar(); }
}
",
        &[("e", "Foo"), ("g", "Other")],
    );
}

#[test]
fn test_a_reference_or_computed_property_write_untypes_it() {
    for (extra, want) in [
        ("", &[("run", "Foo")][..]),
        ("$r = &$this->p; $r = new Other();", &[]),
        ("$a = [&$this->p]; $a[0] = new Other();", &[]),
        ("$k = 'p'; $this->$k = new Other();", &[]),
        ("fill($this->p);", &[]),
        ("fill(($this->p));", &[]),
    ] {
        bars(
            &format!(
                "<?php\nclass Foo {{ public function bar(): void {{}} }}\nclass Other {{ public function bar(): void {{}} }}\nclass W {{\n    private $p;\n    public function init() {{ $this->p = new Foo(); {extra} }}\n    public function run() {{ $this->p->bar(); }}\n}}\n"
            ),
            want,
        );
    }
}

/// #869: `$v = new Svc()` of one method does not type the `$v` of another.
#[test]
fn test_a_local_types_no_variable_of_another_method() {
    let ext = run(&[(
        "a.php",
        "<?php\nclass Svc { function run() {} }\nclass D {\n    public function d() { $v = new Svc(); }\n    public function e($v) { $v->run(); }\n}\n",
    )]);
    assert!(!has_edge(&ext, "D.e()", "calls", "Svc.run()"));
    assert!(has_edge(&ext, "D.d()", "calls", "Svc"));
}

// ---- upstream 0.9.133 test_php_closure_enclosing_class.py (#6080, #869) ----

const CLOSURE_BASE: &str =
    "<?php\nnamespace App;\n\nclass Base\n{\n    public function boot(): void {}\n}\n";

/// `class A` with these members and `mine()`; the closures that call it.
fn closures_to_mine(kind: &str, members: &str) -> usize {
    let src = format!("<?php\n{kind} A {{ {members}\n function mine() {{}} }}\n");
    let calls = pairs(&run(&[("A.php", &src)]), "calls");
    let hit = |(a, b): &&(String, String)| a.starts_with("{closure") && b == "A.mine()";
    calls.iter().filter(hit).count()
}

#[test]
fn test_static_needs_no_this_in_a_closure() {
    let members = "static function s() { $f = function () { static::mine(); }; } function i() { $f = static function () { static::mine(); }; } static function a() { return array_map(fn ($x) => static::mine(), []); }";
    assert_eq!(closures_to_mine("class", members), 3);
}

#[test]
fn test_a_call_that_takes_no_closure_of_the_method_rebinds_none() {
    let mine = "array_map(function ($x) { $this->mine(); }, []);";
    for (body, want) in [
        (format!("$client->call($params); {mine}"), 1),
        (format!("Schema::macro($name, 1); {mine}"), 1),
        (
            "App::bind($name, function () { $this->mine(); });".into(),
            1,
        ),
        (
            "$f = function () { $this->mine(); }; $client->call($params); $f();".into(),
            1,
        ),
        // The closure, by its variable, by one that may hold it, and one around it.
        (
            "$f = function () { $this->mine(); }; $f->call($params);".into(),
            0,
        ),
        (
            "$f = function () { $this->mine(); }; $g = $f; $g->call($params);".into(),
            0,
        ),
        (
            "$fs = ['a' => fn () => $this->mine()]; foreach ($fs as $f) { $f->call($params); }"
                .into(),
            0,
        ),
        (
            "Schema::macro('x', function () { array_map(fn ($x) => $this->mine(), []); });".into(),
            0,
        ),
    ] {
        let method = format!("function go($client, $params, $name) {{ {body} }}");
        assert_eq!(closures_to_mine("class", &method), want, "{body}");
    }
}

/// The calls of the closures of `Child`, whose method `run` has this body.
fn closure_calls(body: &str) -> BTreeSet<String> {
    let child = format!(
        "<?php\nnamespace App;\n\nclass Child extends Base\n{{\n    public static function helper(): void {{}}\n    public function run($o): void {{ {body} }}\n    public static function fixed(): void {{ (fn () => $this->boot())(); (fn () => parent::boot())(); }}\n}}\n"
    );
    let ext = run(&[
        ("src/Child.php", &child),
        ("src/Base.php", CLOSURE_BASE),
        (
            "src/Other.php",
            "<?php\nnamespace App;\n\nfinal class Other\n{\n    public static function helper(): void {}\n    public function boot(): void {}\n}\n",
        ),
    ]);
    pairs(&ext, "calls")
        .into_iter()
        .map(|(a, b)| format!("{a} {b}"))
        .collect()
}

#[test]
fn test_a_closure_calls_through_the_class_of_its_method() {
    for (body, want) in [
        ("(function () { parent::boot(); })();", "Base.boot()"),
        ("(fn () => $this->boot())();", "Base.boot()"),
        ("(fn () => self::helper())();", "Child.helper()"),
        ("(static fn () => self::helper())();", "Child.helper()"),
        ("(static function () { $this->boot(); })();", ""),
        // Another object only: `self` and `parent` keep the class.
        ("$b = (fn () => parent::boot())->bindTo($o);", "Base.boot()"),
        (
            "$b = \\Closure::bind(fn () => parent::boot(), $o);",
            "Base.boot()",
        ),
        ("$b = (fn () => $this->boot())->bindTo($o);", ""),
        ("$b = (fn () => static::helper())->bindTo($o);", ""),
        // Perhaps another class.
        ("Str::macro('shout', fn () => parent::boot());", ""),
        ("$fn = fn () => parent::boot(); $fn?->call($o);", ""),
        (
            "$b = (fn () => parent::boot())->bindTo($o, Other::class);",
            "",
        ),
        (
            "$b = \\Closure::bind(fn () => parent::boot(), null, Other::class);",
            "",
        ),
        (
            "$b = \\Closure::bind(newThis: $o, closure: fn () => parent::boot());",
            "",
        ),
        // No closure is rebound here.
        (
            "$o->call('x', fn () => parent::boot()); $this->call($o);",
            "Base.boot()",
        ),
        (
            "App::bind(Other::class, fn () => parent::boot());",
            "Base.boot()",
        ),
        // An anonymous class is a class of its own.
        (
            "new class { function f() { (fn () => parent::boot())(); } };",
            "",
        ),
    ] {
        let got = closure_calls(body);
        let first: BTreeSet<_> = got
            .iter()
            .filter(|c| c.starts_with("{closure#1}"))
            .collect();
        let want = format!("{{closure#1}}() {want}");
        let want: BTreeSet<_> = [&want].into_iter().filter(|w| !w.ends_with(' ')).collect();
        assert_eq!(first, want, "{body}");
        // A static method has no `$this`.
        assert!(!got.contains("{closure#2}() Base.boot()"), "{body}");
        assert!(got.contains("{closure#3}() Base.boot()"), "{body}");
    }
}

/// `self` in a trait names the class that uses it; `$this` binds as it does outside a closure.
#[test]
fn test_a_closure_in_a_trait() {
    for (body, want) in [
        ("fn () => self::mine()", 0),
        ("fn () => static::mine()", 0),
        ("function () { $this->mine(); }", 1),
        ("static function () { $this->mine(); }", 0),
    ] {
        let member = format!("function a() {{ $f = {body}; }}");
        assert_eq!(closures_to_mine("trait", &member), want, "{body}");
    }
}

// ---- upstream test_php_object_creation.py (#3115, #869) ----

#[test]
fn test_new_calls_the_constructed_class() {
    let ext = run(&[
        (
            "src/Bar.php",
            "<?php\nnamespace Src;\nclass Bar { public function __construct() {} }\n",
        ),
        ("lib/helpers.php", "<?php\nfunction Baz() {}\n"),
        (
            "Caller.php",
            "<?php\nuse Src\\Bar;\nclass Caller {\n    public function a($bus) { $bus->dispatch(new Bar(2)); }\n    public function b() { $b = new \\Src\\Bar(); }\n    public function c($cls) { new $cls(); new self(); new static(); new Baz(); new DateTime(); new class {}; }\n}\nfunction f() { return new Bar(); }\n$g = fn () => new Bar();\n",
        ),
    ]);
    let want = ["Caller.a()", "Caller.b()", "f()", "{closure#1}()"];
    let want: BTreeSet<_> = want
        .map(|c| (c.to_string(), "Bar.__construct()".to_string()))
        .into();
    assert_eq!(pairs(&ext, "calls"), want);
    assert!(!label_set(&ext).contains("DateTime"));
}

/// #869: `new Foo` names one full class name, whatever the path of its file.
#[test]
fn test_new_follows_the_namespace_and_the_imports() {
    let class = |ns: &str, name: &str| format!("<?php\nnamespace {ns};\nclass {name} {{}}\n");
    let corpus = [
        ("b.php", class("App\\Models", "Client")),
        ("c.php", class("App\\Exceptions", "Exception")),
        ("d.php", class("App\\Http", "Near")),
    ];
    for (uses, new, want) in [
        ("use GuzzleHttp\\Client;", "Client", None),
        ("", "\\Exception", None),
        ("", "Client", None),
        ("", "Models\\Client", None),
        ("", "Near", Some("Near")),
        ("", "\\App\\Models\\Client", Some("Client")),
        ("use App\\Models;", "Models\\Client", Some("Client")),
        ("use App\\Models\\Client as C;", "C", Some("Client")),
        (
            "use App\\{Http\\Near, Models\\Client as C};",
            "c",
            Some("Client"),
        ),
        ("use function App\\Models\\Client;", "Client", None),
    ] {
        let a = format!(
            "<?php\nnamespace App\\Http;\n{uses}\nclass K {{ function g() {{ return new {new}(); }} }}\n"
        );
        let mut files = vec![("a.php", a.as_str())];
        files.extend(corpus.iter().map(|(f, s)| (*f, s.as_str())));
        let got: Vec<String> = (pairs(&run(&files), "calls").into_iter())
            .map(|(_, to)| to)
            .collect();
        assert_eq!(got.first().map(String::as_str), want, "{uses} {new}");
    }
}

// ---- #927 ----

fn calls(srcs: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    pairs(&run(srcs), "calls")
}

fn want(pairs: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    let own = |(a, b): &(&str, &str)| ((*a).to_string(), (*b).to_string());
    pairs.iter().map(own).collect()
}

#[test]
fn test_a_function_call_names_no_method_927() {
    let got = calls(&[
        (
            "Queue.php",
            "<?php\nnamespace App;\nclass Queue implements \\Countable { public function count(): int { return 0; } public function rewind(): void {} }\nfunction foo() {}\n",
        ),
        (
            "Other.php",
            "<?php\nnamespace App;\nclass Other { public function size(array $a): int { return \\count($a) + count($a); } public function rw($r) { \\rewind($r); rewind($r); \\App\\foo(); } }\n",
        ),
    ]);
    assert_eq!(got, want(&[("Other.rw()", "foo()")]));
}

#[test]
fn test_a_declaration_in_a_statement_is_one_of_the_file_927() {
    let ext = run(&[(
        "a.php",
        "<?php\n\
         if (!function_exists('app')) {\n    function app($x) { return inner($x); }\n}\n\
         if (!class_exists('Poly')) {\n    class Poly { public function go() { return app(1); } }\n}\n\
         function inner($x) { return $x; }\n\
         function main() { return app(1); }\n\
         try { function intry() { return main(); } } catch (Exception $e) {}\n\
         function outer($a) { function nested() { return outer(1); } return fn () => nested(); }\n",
    )]);
    assert_eq!(
        pairs(&ext, "calls"),
        want(&[
            ("Poly.go()", "app()"),
            ("app()", "inner()"),
            ("intry()", "main()"),
            ("main()", "app()"),
            ("nested()", "outer()"),
            ("{closure#1}()", "nested()"),
        ])
    );
    for l in ["app()", "Poly", "intry()", "nested()"] {
        assert!(has_edge(&ext, "a.php", "contains", l), "{l}");
    }
    assert!(has_edge(&ext, "Poly", "method", "Poly.go()"));
}

/// The files of the ends of the edges of `relation` from the node `src`; "" is a stub.
fn ends<'a>(ext: &'a Extraction, src: &str, relation: &str) -> Vec<&'a str> {
    let ends = edges_from(ext, src, relation).into_iter();
    ends.map(|e| node_by_id(ext, &e.target).unwrap().source_file.as_str())
        .collect()
}

#[test]
fn test_a_use_binds_the_class_of_its_full_name_927() {
    let ext = run(&[
        (
            "Models/User.php",
            "<?php\nnamespace Acme\\Models;\nclass User { public function go() {} public static function make() {} }\n",
        ),
        (
            "Http/User.php",
            "<?php\nnamespace Acme\\Http;\nclass User { public function go() {} public static function make() {} }\n",
        ),
        (
            "A.php",
            "<?php\nnamespace Acme;\nuse Acme\\Models\\User;\nclass A extends User { public function f(User $u) { $u->go(); User::make(); } }\n",
        ),
        (
            "B.php",
            "<?php\nnamespace Acme;\nuse Acme\\Models\\User as Account;\nclass B extends Account { public function f(Account $u) { $u->go(); Account::make(); } }\n",
        ),
        (
            "C.php",
            "<?php\nnamespace Acme;\nuse Vendor\\User;\nuse function Acme\\Http\\User as f;\nclass C extends User { public function f(User $u) { $u->go(); User::make(); } }\n",
        ),
    ]);
    for (class, file) in [
        ("A", "Models/User.php"),
        ("B", "Models/User.php"),
        ("C", ""),
    ] {
        let f = format!("{class}.f()");
        assert_eq!(ends(&ext, class, "inherits"), [file], "{class}");
        assert_eq!(ends(&ext, &f, "references"), [file], "{class}");
        let calls = if file.is_empty() {
            vec![]
        } else {
            vec![file; 2]
        };
        assert_eq!(ends(&ext, &f, "calls"), calls, "{class}");
        let imports = ends(&ext, &format!("{class}.php"), "imports");
        assert_eq!(
            imports,
            vec![file; if class == "C" { 2 } else { 1 }],
            "{class}"
        );
    }
}

#[test]
fn test_trait_and_static_methods_are_looked_up_the_chain_927() {
    let ext = run(&[
        (
            "T.php",
            "<?php\nnamespace App;\ntrait Fmt { public function setFmt($f) {} }\ntrait Deep { use Fmt; }\nabstract class Base { use Deep; }\n",
        ),
        (
            "H.php",
            "<?php\nnamespace App;\nclass H extends Base {}\nclass D { use Fmt; }\nclass T { private H $h; public function go(H $p) { $p->setFmt(1); } public function d() { $d = new D(); $d->setFmt(1); } public function th() { $this->h->setFmt(2); } }\n",
        ),
        (
            "M.php",
            "<?php\nabstract class Model { public static function make(): static {} }\nclass U extends Model {}\nclass S { public function a() { return U::make(); } public function b() { return U::none(); } }\n",
        ),
    ]);
    for (from, to, how) in [
        ("T.go()", "Fmt.setFmt()", Confidence::INFERRED),
        ("T.d()", "Fmt.setFmt()", Confidence::INFERRED),
        ("T.th()", "Fmt.setFmt()", Confidence::INFERRED),
        ("S.a()", "Model.make()", Confidence::EXTRACTED),
    ] {
        let e = find_edge(&ext, from, "calls", to).unwrap_or_else(|| panic!("{from}"));
        assert_eq!(e.confidence, how, "{from}");
    }
    assert!(edges_from(&ext, "S.b()", "calls").is_empty());
}

/// The edges of one relation, each end as
/// `file:label`.
fn bound(ext: &Extraction, relation: &str) -> BTreeSet<(String, String)> {
    let at = |id: &str| {
        let n = node_by_id(ext, id).unwrap();
        format!("{}:{}", n.source_file, n.label)
    };
    let edges = ext.edges.iter().filter(|e| e.relation.as_str() == relation);
    edges.map(|e| (at(&e.source), at(&e.target))).collect()
}

fn named<const N: usize>(want: [(&str, &str); N]) -> BTreeSet<(String, String)> {
    want.map(|(a, b)| (a.to_string(), b.to_string())).into()
}

// #927: a class or function declared outright is meant, not its guarded stand-in elsewhere.
#[test]
fn test_a_guarded_declaration_is_no_rival_927() {
    let ext = run(&[
        (
            "real.php",
            "<?php\nclass Money { public function add($x) {} public static function of() {} }\n",
        ),
        (
            "stub.php",
            "<?php\nif (!class_exists('Money')) { class Money { public function add($x) { $this->low(); } public static function of() {} private function low() {} } }\nif (!function_exists('dd')) { function dd($x) {} }\n",
        ),
        ("d2.php", "<?php\nfunction dd($x) {}\n"),
        (
            "user.php",
            "<?php\nclass S { function t(Money $m) { $m->add(1); Money::of(); dd(1); } }\nclass S2 extends Money {}\n",
        ),
    ]);
    let want = named([
        ("stub.php:Money.add()", "stub.php:Money.low()"),
        ("user.php:S.t()", "d2.php:dd()"),
        ("user.php:S.t()", "real.php:Money.add()"),
        ("user.php:S.t()", "real.php:Money.of()"),
    ]);
    assert_eq!(bound(&ext, "calls"), want);
    let want = named([("user.php:S.t()", "real.php:Money")]);
    assert_eq!(bound(&ext, "references"), want);
    let want = named([("user.php:S2", "real.php:Money")]);
    assert_eq!(bound(&ext, "inherits"), want);

    let ext = run(&[
        (
            "src/Session.php",
            "<?php\nnamespace App;\nclass Session { public function get($k) {} public static function open() {} }\n",
        ),
        (
            "src/Kernel.php",
            "<?php\nnamespace App;\nclass Kernel extends Session { public function run(Session $s) { $s->get(1); } }\n",
        ),
        (
            "tests/bootstrap.php",
            "<?php\nnamespace App;\nif (!class_exists(Session::class)) { class Session { public function get($k) {} } }\n",
        ),
    ]);
    let want = named([(
        "src/Kernel.php:Kernel.run()",
        "src/Session.php:Session.get()",
    )]);
    assert_eq!(bound(&ext, "calls"), want);
}

// #927: a guarded declaration still answers when no other file has one of its full name.
#[test]
fn test_a_lone_guarded_declaration_binds_927() {
    let ext = run(&[
        (
            "a.php",
            "<?php\nnamespace A;\nif (!class_exists('A\\M')) { class M { public function go() {} } }\n",
        ),
        (
            "b.php",
            "<?php\nnamespace B;\nclass M { public function go() {} }\n",
        ),
        (
            "u.php",
            "<?php\nuse A\\M;\nfunction f(M $m) { $m->go(); }\n",
        ),
    ]);
    let want = named([("u.php:f()", "a.php:M.go()")]);
    assert_eq!(bound(&ext, "calls"), want);
}

// #927: a function above a class of its name shares its node and does not hide the class.
#[test]
fn test_a_function_does_not_hide_the_class_of_its_name_927() {
    let ext = run(&[
        (
            "lib.php",
            "<?php\nnamespace App;\nfunction Money($x) { return new Money($x); }\nclass Money { public static function of($x) {} public function add($y) {} }\n",
        ),
        (
            "use.php",
            "<?php\nnamespace App\\Http;\nuse App\\Money;\nclass C extends Money { private Money $m; public function a(Money $p) { $p->add(2); $this->m->add(1); } }\n",
        ),
    ]);
    let calls = bound(&ext, "calls");
    let want = (
        "use.php:C.a()".to_string(),
        "lib.php:Money.add()".to_string(),
    );
    assert!(calls.contains(&want), "{calls:?}");
    let want = named([("use.php:C", "lib.php:Money()")]);
    assert_eq!(bound(&ext, "inherits"), want);
}

/// Each nested closure climbed to the file for its route, and each step walks down again.
#[test]
fn test_php_deep_closures_stay_fast() {
    let n = 2500;
    let src = format!(
        "<?php $x = {}1{};\n",
        "function(){ $a; return ".repeat(n),
        ";}".repeat(n)
    );
    kinds::register_kinds();
    crate::testutil::in_time(|| {
        crate::testutil::on_worker_stack(|| extract_php("a.php", src.as_bytes()).expect("parses"))
    });
}

/// The closure of each nested function climbed to the file, and that of a method to the method.
#[test]
fn test_php_closures_of_deep_functions_stay_fast() {
    let source = |n, (open, close): (&str, &str)| open.repeat(n) + &close.repeat(n);
    let functions = source(2000, ("function f(){ $x=function(){}; ", "}"));
    let blocks = (
        "function f(){ if($a){ foreach($a as $b){ $x=fn()=>1; ",
        "}}}",
    );
    let blocks = source(1000, blocks);
    let method = source(400, ("if($a){ $x=function(){ $this->f(); }; ", "}"));
    let method = format!("class A{{ function f(){{ {method} }}}}");
    for src in [functions, blocks, method] {
        crate::extract::tests::util::extract_fast("a.php", &format!("<?php {src}\n"));
    }
}
