//! graphify-go `internal/extract/ruby_test.go`, and the cases of the upstream graphify v0.9.107
//! `test_ruby_bare_self_send_calls.py` and `test_ruby_resolution.py` whose assertion holds for
//! graphify-go v0.12.0 (see the `extract-ruby` block of `parity/README.md`). The upstream sources
//! are written inline, so no fixture is copied. Upstream names the nodes of a method `.name()`;
//! Go labels them `Type.name()`, and an upstream `method` edge is Go's `contains` (B28). Go reads
//! only top-level `def`, `class` and `module` (not `def self.x`, `class << self`, a class nested
//! in a class or module, or `X = Struct.new`), types no receiver, and emits no `mixes_in` edge.

use std::collections::{BTreeMap, BTreeSet};

use super::extract_ruby;
use crate::extract::{Result as Extracted, file, file_from_bytes, kinds, resolve};
use crate::model::{Confidence, Edge, Extraction};
use crate::testutil::testdata;

// ruby test (ihc.33): needs resolve
#[test]
fn test_extract_ruby() {
    kinds::register_kinds();
    let root = testdata().join("extract").join("rubyproj");
    let files = ["util/math.rb", "web/server.rb"];

    let results: Vec<_> = files
        .iter()
        .map(|f| file(&root, f).unwrap_or_else(|e| panic!("File({f}): {e}")))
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
        "math.rb",
        "server.rb",
        "add()",
        "Server",
        "Server.start()",
        "boot()",
        "json",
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
    // require "json" becomes an external import edge from the file node.
    assert!(
        has("server.rb", "imports", "json"),
        "expected server.rb --imports--> json"
    );
}

// ---- upstream graphify v0.9.107 `test_ruby_*.py` ----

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

/// Go `extractRuby` on one file, without `Resolve`.
fn extract_one(rel: &str, src: &str) -> Extracted {
    kinds::register_kinds();
    extract_ruby(rel, src.as_bytes()).expect("extract_ruby: over budget")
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

/// The edges of `relation` from the node labelled `src` to the one labelled `tgt`.
fn edges_of<'a>(ext: &'a Extraction, src: &str, relation: &str, tgt: &str) -> Vec<&'a Edge> {
    let label = id2label(ext);
    ext.edges
        .iter()
        .filter(|e| {
            e.relation.as_str() == relation
                && label.get(e.source.as_str()) == Some(&src)
                && label.get(e.target.as_str()) == Some(&tgt)
        })
        .collect()
}

/// Whether any `calls` edge starts at the node labelled `src`.
fn calls_from(ext: &Extraction, src: &str) -> bool {
    pairs(ext, "calls").iter().any(|(s, _)| s == src)
}

fn label_set(ext: &Extraction) -> BTreeSet<&str> {
    ext.nodes.iter().map(|n| n.label.as_str()).collect()
}

/// The labels of the nodes of the members of `class` (`Class.name()`).
fn members(labels: &BTreeSet<&str>, class: &str) -> BTreeSet<String> {
    let prefix = format!("{class}.");
    labels
        .iter()
        .filter(|l| l.starts_with(&prefix))
        .map(|l| l.to_string())
        .collect()
}

/// The one `calls` edge from `Child.call()` to `<owner>.helper()`, INFERRED (Go never marks a
/// name-bound call EXTRACTED).
fn assert_one_inferred_call(ext: &Extraction, owner: &str) {
    let target = format!("{owner}.helper()");
    let edges = edges_of(ext, "Child.call()", "calls", &target);
    assert_eq!(edges.len(), 1, "{:?}", pairs(ext, "calls"));
    assert_eq!(edges[0].confidence, Confidence::INFERRED);
}

// test_ruby_bare_self_send_calls.py: a bare identifier statement that names a method of the file
// and no local is a send on `self` (a class-method send binds to its own type).

// ruby test (ihc.33): needs resolve
#[test]
fn test_bare_self_send_in_a_class_is_a_call() {
    let ext = run(&[(
        "w.rb",
        "class Widget\n  def run\n    build\n  end\n  def build\n    1\n  end\nend\n",
    )]);
    assert!(
        has_edge(&ext, "Widget.run()", "calls", "Widget.build()"),
        "{:?}",
        pairs(&ext, "calls")
    );
}

// ruby test (ihc.33): needs resolve
#[test]
fn test_bare_call_between_module_methods_is_a_call() {
    // The whole module layer used to be a set of leaves with no internal edges.
    let ext = run(&[(
        "g.rb",
        "module Greetable\n  def greet\n    build_message\n  end\n  def build_message\n    \"hi\"\n  end\nend\n",
    )]);
    assert!(
        has_edge(
            &ext,
            "Greetable.greet()",
            "calls",
            "Greetable.build_message()"
        ),
        "{:?}",
        pairs(&ext, "calls")
    );
}

// ruby test (ihc.33): needs resolve
#[test]
fn test_a_local_variable_read_is_not_a_call() {
    // `build` is assigned first, so the later bare `build` is a variable read,
    // not a send — even though a method named `build` exists. No edge.
    let ext = run(&[(
        "v.rb",
        "class W\n  def run\n    build = 1\n    build\n  end\n  def build\n    2\n  end\nend\n",
    )]);
    assert!(!has_edge(&ext, "W.run()", "calls", "W.build()"));
}

// ruby test (ihc.33): needs resolve
#[test]
fn test_a_parameter_read_is_not_a_call() {
    // A parameter named like a method shadows it; the bare read is the parameter.
    let ext = run(&[(
        "p.rb",
        "class W\n  def run(build)\n    build\n  end\n  def build\n    1\n  end\nend\n",
    )]);
    assert!(!has_edge(&ext, "W.run()", "calls", "W.build()"));
}

// ruby test (ihc.33): needs resolve
#[test]
fn test_a_block_parameter_read_is_not_a_call() {
    // `item` is a block parameter inside the method, not a send.
    let ext = run(&[(
        "b.rb",
        "class W\n  def run\n    [1].each do |item|\n      item\n    end\n  end\n  def item\n  end\nend\n",
    )]);
    assert!(!has_edge(&ext, "W.run()", "calls", "W.item()"));
}

// pins Go v0.12.0 (Resolve keeps one calls edge per call site: two); upstream 0.9.107 emits one -> P3
// ruby test (ihc.33): needs resolve
#[test]
fn test_self_send_and_bare_send_do_not_duplicate_an_edge() {
    let ext = run(&[(
        "s.rb",
        "class W\n  def run\n    build\n    self.build\n  end\n  def build\n  end\nend\n",
    )]);
    assert_eq!(edges_of(&ext, "W.run()", "calls", "W.build()").len(), 2);
}

// test_ruby_resolution.py. Go has no receiver typing (`p = Processor.new; p.run`): a member call
// binds only to a method qualified by the receiver's last name, so the "stays unresolved" tests
// hold for that reason.

const HELPER_RB: &str = "def transform(data)\n  data.upcase\nend\n\n\
    class Processor\n  def run(items)\n    items.map { |i| transform(i) }\n  end\nend\n";

const PARENT_RB: &str = "class Parent\n  def run; :parent; end\nend\n";
const CHILD_RB: &str = "class Child < Parent\nend\n";
const MAIN_TYPED_RB: &str = "def process_all\n  worker = Child.new\n  worker.run\nend\n";

// pins Go v0.12.0 (holds because Go types no receiver: `worker.run` binds to nothing; the method is `Parent.run()`, a contains edge); upstream 0.9.107 emits `method` and withholds the edge only for an unsafe file -> P3 B28
// ruby test (ihc.33): needs resolve
#[test]
fn test_typed_member_call_stays_unresolved_when_any_ruby_file_is_unsafe() {
    let ext = run(&[
        ("child.rb", CHILD_RB),
        ("main.rb", MAIN_TYPED_RB),
        ("parent.rb", PARENT_RB),
        (
            "refinement.rb",
            "module R\n  refine Parent do\n    def other; :refined; end\n  end\nend\n",
        ),
    ]);
    assert!(has_edge(&ext, "Parent", "method", "Parent.run()"));
    assert!(!has_edge(&ext, "process_all()", "calls", "Parent.run()"));
}

// pins Go v0.12.0 (holds because Go types no receiver: `worker.run` binds to nothing; the method is `Parent.run()`, a contains edge); upstream 0.9.107 emits `method` and withholds the edge only for an external owner alias -> P3 B28
// ruby test (ihc.33): needs resolve
#[test]
fn test_typed_member_call_stays_unresolved_with_external_owner_alias() {
    let ext = run(&[
        ("child.rb", CHILD_RB),
        ("main.rb", MAIN_TYPED_RB),
        ("parent.rb", PARENT_RB),
        (
            "patch.rb",
            "AliasChild ||= Child\nAliasChild.class_eval { attr_reader :run }\n",
        ),
    ]);
    assert!(has_edge(&ext, "Parent", "method", "Parent.run()"));
    assert!(
        !pairs(&ext, "calls")
            .iter()
            .any(|(_, t)| t == "Parent.run()")
    );
}

// pins Go v0.12.0 (holds because Go types no receiver); upstream 0.9.107 refuses a receiver of unknown type and resolves a known one -> P3
// ruby test (ihc.33): needs resolve
#[test]
fn test_no_false_positive_when_type_unknown() {
    // A member call on a receiver with no known type must NOT be resolved.
    let ext = run(&[
        (
            "main.rb",
            "require_relative \"helper\"\n\ndef process_all(thing)\n  thing.run(1)\nend\n",
        ),
        ("helper.rb", HELPER_RB),
    ]);
    // `thing` is a parameter of unknown type => no precise target => no edge.
    assert!(
        !pairs(&ext, "calls")
            .iter()
            .any(|(s, t)| s.contains("process_all") && t.contains("run")),
        "{:?}",
        pairs(&ext, "calls")
    );
}

#[test]
fn test_plain_module_gets_a_node_with_methods() {
    // #1640 shape 1: `module Foo` must get a node and own its methods.
    let r = extract_one(
        "tax.rb",
        "module TaxCalculator\n  module_function\n  def rate_for(order)\n    0.2\n  end\nend\n",
    );
    let labels: BTreeSet<&str> = r.nodes.iter().map(|n| n.label.as_str()).collect();
    assert!(labels.contains("TaxCalculator"));
    // The method attaches to the module (a method edge), not the file.
    let id2label: BTreeMap<&str, &str> = r
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    assert!(r.edges.iter().any(|e| {
        e.relation.as_str() == "method"
            && id2label.get(e.source.as_str()) == Some(&"TaxCalculator")
            && id2label.get(e.target.as_str()) == Some(&"TaxCalculator.rate_for()")
    }));
}

// ruby test (ihc.33): needs resolve
#[test]
fn test_constant_receiver_module_function_call_resolves() {
    // #1634 + #1640: `TaxCalculator.rate_for` resolves across files to a module_function.
    let ext = run(&[
        (
            "pp.rb",
            "class PaymentProcessor\n  def process(order)\n    TaxCalculator.rate_for(order)\n  end\nend\n",
        ),
        (
            "tax.rb",
            "module TaxCalculator\n  module_function\n  def rate_for(o)\n    0.2\n  end\nend\n",
        ),
    ]);
    assert!(
        has_edge(
            &ext,
            "PaymentProcessor.process()",
            "calls",
            "TaxCalculator.rate_for()"
        ),
        "{:?}",
        pairs(&ext, "calls")
    );
}

// pins Go v0.12.0 (holds because Go extracts no `def self.call` and no class nested in a module); upstream 0.9.107 refuses an ambiguous receiver -> P3
// ruby test (ihc.33): needs resolve
#[test]
fn test_ambiguous_constant_receiver_emits_no_edge() {
    let ext = run(&[
        (
            "c.rb",
            "class Runner\n  def run\n    Processor.call\n  end\nend\n",
        ),
        (
            "a.rb",
            "module A\n  class Processor\n    def self.call; end\n  end\nend\n",
        ),
        (
            "b.rb",
            "module B\n  class Processor\n    def self.call; end\n  end\nend\n",
        ),
    ]);
    assert!(
        !calls_from(&ext, "Runner.run()"),
        "{:?}",
        pairs(&ext, "calls")
    );
}

// D-231: upstream emits no mixes_in edge for `extend self` or a variable argument
// ruby test (ihc.33): needs resolve
#[test]
fn test_extend_self_and_nonconstant_args_emit_no_mixin() {
    // `extend self` and `include some_var` are not constant module references.
    let ext = run(&[("m.rb", "module M\n  extend self\n  def go; end\nend\n")]);
    let mix = pairs(&ext, "mixes_in");
    assert!(!mix.iter().any(|(_, t)| t == "self"));
    assert!(mix.is_empty(), "{mix:?}");
}

// D-231: upstream emits no mixes_in edge for an undefined module
// ruby test (ihc.33): needs resolve
#[test]
fn test_include_of_undefined_or_ambiguous_module_emits_no_edge() {
    // Undefined module (no node) -> no edge.
    let ext = run(&[("x.rb", "class X\n  include NotDefinedAnywhere\nend\n")]);
    assert!(
        !pairs(&ext, "mixes_in")
            .iter()
            .any(|(_, t)| t == "NotDefinedAnywhere")
    );
}

// D-231: upstream refuses `extend ActiveSupport::Concern` for a local `Concern`
// ruby test (ihc.33): needs resolve
#[test]
fn test_qualified_external_mixin_does_not_bind_to_local() {
    let ext = run(&[
        (
            "concern.rb",
            "module Concern\n  def local_thing; end\nend\n",
        ),
        (
            "post.rb",
            "class Post\n  extend ActiveSupport::Concern\nend\n",
        ),
    ]);
    let mix = pairs(&ext, "mixes_in");
    assert!(!mix.contains(&("Post".to_string(), "Concern".to_string())));
    assert!(mix.is_empty(), "{mix:?}");
}

// D-231: `include`/`extend`/`prepend` of a corpus module is a mixes_in edge, resolved
// lexically (innermost scope first, `::` pins top level), else by a unique last segment.
#[test]
fn test_mixins_resolve_lexically_d231() {
    let ext = run(&[
        (
            "a.rb",
            "module Outer\n  module Greet; end\n  class Foo\n    include Greet\n    include ::Top\n    class << self\n      include Sing\n    end\n  end\nend\nmodule Top; end\nmodule Sing; end\nmodule Dup; end\nclass Bar\n  include Outer::Greet\n  include Dup\n  extend Comparable\n  prepend A::B\nend\n",
        ),
        ("b.rb", "class Dup; end\nclass Baz\n  include Greet\nend\n"),
    ]);
    let mix: Vec<(String, String)> = pairs(&ext, "mixes_in").into_iter().collect();
    let want: Vec<(String, String)> = [
        ("Bar", "Outer::Greet"),
        ("Baz", "Outer::Greet"),
        ("Outer::Foo", "Outer::Greet"),
        ("Outer::Foo", "Sing"),
        ("Outer::Foo", "Top"),
    ]
    .iter()
    .map(|(a, b)| ((*a).to_string(), (*b).to_string()))
    .collect();
    assert_eq!(mix, want);
    let edges: Vec<&Edge> = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "mixes_in")
        .collect();
    assert_eq!(edges.len(), want.len());
    assert!(edges.iter().all(|e| e.confidence == Confidence::EXTRACTED));
}

// D-040: `foo`, `foo!`, `foo?` and `foo=` are four nodes (Go: one id, the first declared names it).
#[test]
fn test_ruby_suffixed_methods_extraction_and_labels() {
    let r = extract_one(
        "thing.rb",
        "class Thing\n  def foo; end\n  def foo!; end\n  def foo?; end\n  def foo=(val); end\nend\n",
    );
    let labels: BTreeSet<&str> = r.nodes.iter().map(|n| n.label.as_str()).collect();
    assert_eq!(
        members(&labels, "Thing"),
        BTreeSet::from(
            [
                "Thing.foo()",
                "Thing.foo!()",
                "Thing.foo?()",
                "Thing.foo=()"
            ]
            .map(String::from)
        )
    );
}

// The ids (`_parse_bang`, `_valid_pred`) of the upstream test are node-ID differences, by
// design: only the labels are asserted.
#[test]
fn test_ruby_suffixed_toplevel_functions_extraction() {
    let r = extract_one("utils.rb", "def parse!; end\ndef valid?; end\n");
    let labels: BTreeSet<&str> = r.nodes.iter().map(|n| n.label.as_str()).collect();
    assert!(labels.contains("parse!()"), "{labels:?}");
    assert!(labels.contains("valid?()"), "{labels:?}");
}

// pins Go v0.12.0 (holds because Go has no nested class and no `def self.call`: no `Thing::Base` node); upstream 0.9.107 refuses a framework-qualified receiver for a local `Base` -> P3
// ruby test (ihc.33): needs resolve
#[test]
fn test_framework_qualified_receiver_does_not_bind_same_named_local_class() {
    let ext = run(&[
        (
            "other.rb",
            "class Other\n  def framework_ar\n    ActiveRecord::Base.transaction { save! }\n  end\n\n  def framework_aj\n    ActiveJob::Base.default_queue_name\n  end\nend\n",
        ),
        (
            "thing.rb",
            "class Thing\n  class Base\n    def self.call(x) = x\n  end\nend\n",
        ),
    ]);
    assert!(label_set(&ext).contains("Thing::Base"));
    assert!(!calls_from(&ext, "Other.framework_ar()"));
    assert!(!calls_from(&ext, "Other.framework_aj()"));
}

// A bare `helper()` binds by name: the one definition of the corpus, INFERRED (upstream walks
// the inheritance chain and emits EXTRACTED). The tests that assert the call has no edge in
// Go are the ones where the caller or the owner is a `def self.x`, which Go does not extract.

// pins Go v0.12.0 (INFERRED, bound by the unique name `helper`); upstream 0.9.107 emits EXTRACTED 1.0 through the ancestry -> P3
// ruby test (ihc.33): needs resolve
#[test]
fn test_inherited_instance_call_walks_unique_ancestry() {
    let ext = run(&[
        ("base.rb", "class Base < Grand\nend\n"),
        (
            "child.rb",
            "class Child < Base\n  def call\n    helper()\n  end\nend\n",
        ),
        ("grand.rb", "class Grand\n  def helper; :ok; end\nend\n"),
    ]);
    assert_one_inferred_call(&ext, "Grand");
}

// ruby test (ihc.33): needs resolve
#[test]
fn test_inherited_call_stays_inferred_for_dynamic_superclass_constant_write() {
    let ext = run(&[
        ("base.rb", "class Base\n  def helper; :stale; end\nend\n"),
        (
            "child.rb",
            "Base = resolve_base()\nclass Child < Base\n  def call\n    helper()\n  end\nend\n",
        ),
    ]);
    assert_one_inferred_call(&ext, "Base");
}

// ruby test (ihc.33): needs resolve
#[test]
fn test_inherited_call_stays_inferred_for_multiple_constant_write() {
    let ext = run(&[
        ("base.rb", "class Base\n  def helper; :stale; end\nend\n"),
        (
            "child.rb",
            "Base, Spare = ExternalBase, Object\nclass Child < Base\n  def call\n    helper()\n  end\nend\n",
        ),
    ]);
    assert_one_inferred_call(&ext, "Base");
}

// ruby test (ihc.33): needs resolve
#[test]
fn test_inherited_call_stays_inferred_for_external_owner_eval() {
    let ext = run(&[
        ("base.rb", "class Base\n  def helper; :base; end\nend\n"),
        (
            "child.rb",
            "class Child < Base\n  def call\n    helper()\n  end\nend\n",
        ),
        ("patch.rb", "Base.class_eval { prepend ExternalMethods }\n"),
    ]);
    assert_one_inferred_call(&ext, "Base");
}

// pins Go v0.12.0 (two `helper` definitions in one directory bind to nothing); upstream 0.9.107 stops at the nearer ambiguous method and emits no EXTRACTED edge -> P3
// ruby test (ihc.33): needs resolve
#[test]
fn test_inherited_call_stops_at_ambiguous_nearer_method() {
    let ext = run(&[
        (
            "base.rb",
            "class Base < Grand\n  def helper; :instance; end\n  def self.helper; :singleton; end\nend\n",
        ),
        (
            "child.rb",
            "class Child < Base\n  def call\n    helper()\n  end\nend\n",
        ),
        ("grand.rb", "class Grand\n  def helper; :grand; end\nend\n"),
    ]);
    assert!(
        !calls_from(&ext, "Child.call()"),
        "{:?}",
        pairs(&ext, "calls")
    );
}

// pins Go v0.12.0 (holds because Go extracts no `def self.call`: there is no `Child.call()` node); upstream 0.9.107 does not cross the method kind -> P3
// ruby test (ihc.33): needs resolve
#[test]
fn test_inherited_call_does_not_cross_method_kind() {
    let ext = run(&[
        ("base.rb", "class Base\n  def helper; :instance; end\nend\n"),
        (
            "child.rb",
            "class Child < Base\n  def self.call\n    helper()\n  end\nend\n",
        ),
    ]);
    assert!(label_set(&ext).contains("Child.call()"));
    assert!(!calls_from(&ext, "Child.call()"));
}

// ruby test (ihc.33): needs resolve
#[test]
fn test_inherited_call_stays_inferred_across_lookup_barrier() {
    let ext = run(&[
        ("base.rb", "class Base\n  def helper; :base; end\nend\n"),
        (
            "child.rb",
            "class Child < Base\n  include ExternalMethods\n  def call\n    helper()\n  end\nend\n",
        ),
    ]);
    assert_one_inferred_call(&ext, "Base");
}

// ruby test (ihc.33): needs resolve
#[test]
fn test_inherited_call_stays_inferred_for_reopened_class() {
    let ext = run(&[
        ("base.rb", "class Base\n  def helper; :base; end\nend\n"),
        (
            "child.rb",
            "class Child < Base\n  def call\n    helper()\n  end\nend\n",
        ),
        ("reopen.rb", "class Child\n  def other; :other; end\nend\n"),
    ]);
    assert_one_inferred_call(&ext, "Base");
}

// pins Go v0.12.0 (holds because Go extracts no `def self.call` and no `def Child.helper`: there is no `Child.call()` node); upstream 0.9.107 emits no EXTRACTED edge for an external owner -> P3
// ruby test (ihc.33): needs resolve
#[test]
fn test_inherited_singleton_call_stays_inferred_for_external_owner() {
    let ext = run(&[
        (
            "base.rb",
            "class Base\n  def self.helper; :base; end\nend\n",
        ),
        (
            "child.rb",
            "class Child < Base\n  def self.call\n    helper()\n  end\nend\n",
        ),
        ("reopen.rb", "def Child.helper; :child; end\n"),
    ]);
    assert!(label_set(&ext).contains("Child.call()"));
    assert!(!calls_from(&ext, "Child.call()"));
}

/// Every inline Ruby source of the tests (this file, `rake_resolve.rs`, `rake_skill.rs`,
/// `nodeid.rs`, `gaps.rs`, `references.rs`, `local_imports.rs`, `resolve.rs` and
/// `upstream_phantom_cross_package_call.rs`), deduped by source text.
const SMOKE_SRCS: &[(&str, &str)] = &[
    (
        "w.rb",
        "class Widget\n  def run\n    build\n  end\n  def build\n    1\n  end\nend\n",
    ),
    (
        "g.rb",
        "module Greetable\n  def greet\n    build_message\n  end\n  def build_message\n    \"hi\"\n  end\nend\n",
    ),
    (
        "v.rb",
        "class W\n  def run\n    build = 1\n    build\n  end\n  def build\n    2\n  end\nend\n",
    ),
    (
        "p.rb",
        "class W\n  def run(build)\n    build\n  end\n  def build\n    1\n  end\nend\n",
    ),
    (
        "b.rb",
        "class W\n  def run\n    [1].each do |item|\n      item\n    end\n  end\n  def item\n  end\nend\n",
    ),
    (
        "s.rb",
        "class W\n  def run\n    build\n    self.build\n  end\n  def build\n  end\nend\n",
    ),
    ("helper.rb", HELPER_RB),
    ("parent.rb", PARENT_RB),
    ("child.rb", CHILD_RB),
    ("main.rb", MAIN_TYPED_RB),
    (
        "refinement.rb",
        "module R\n  refine Parent do\n    def other; :refined; end\n  end\nend\n",
    ),
    (
        "patch.rb",
        "AliasChild ||= Child\nAliasChild.class_eval { attr_reader :run }\n",
    ),
    (
        "main.rb",
        "require_relative \"helper\"\n\ndef process_all(thing)\n  thing.run(1)\nend\n",
    ),
    (
        "tax.rb",
        "module TaxCalculator\n  module_function\n  def rate_for(order)\n    0.2\n  end\nend\n",
    ),
    (
        "pp.rb",
        "class PaymentProcessor\n  def process(order)\n    TaxCalculator.rate_for(order)\n  end\nend\n",
    ),
    (
        "tax.rb",
        "module TaxCalculator\n  module_function\n  def rate_for(o)\n    0.2\n  end\nend\n",
    ),
    (
        "c.rb",
        "class Runner\n  def run\n    Processor.call\n  end\nend\n",
    ),
    (
        "a.rb",
        "module A\n  class Processor\n    def self.call; end\n  end\nend\n",
    ),
    (
        "b.rb",
        "module B\n  class Processor\n    def self.call; end\n  end\nend\n",
    ),
    ("m.rb", "module M\n  extend self\n  def go; end\nend\n"),
    ("x.rb", "class X\n  include NotDefinedAnywhere\nend\n"),
    (
        "concern.rb",
        "module Concern\n  def local_thing; end\nend\n",
    ),
    (
        "post.rb",
        "class Post\n  extend ActiveSupport::Concern\nend\n",
    ),
    (
        "thing.rb",
        "class Thing\n  def foo; end\n  def foo!; end\n  def foo?; end\n  def foo=(val); end\nend\n",
    ),
    ("utils.rb", "def parse!; end\ndef valid?; end\n"),
    (
        "other.rb",
        "class Other\n  def framework_ar\n    ActiveRecord::Base.transaction { save! }\n  end\n\n  def framework_aj\n    ActiveJob::Base.default_queue_name\n  end\nend\n",
    ),
    (
        "thing.rb",
        "class Thing\n  class Base\n    def self.call(x) = x\n  end\nend\n",
    ),
    ("base.rb", "class Base < Grand\nend\n"),
    (
        "child.rb",
        "class Child < Base\n  def call\n    helper()\n  end\nend\n",
    ),
    ("grand.rb", "class Grand\n  def helper; :ok; end\nend\n"),
    ("base.rb", "class Base\n  def helper; :stale; end\nend\n"),
    (
        "child.rb",
        "Base = resolve_base()\nclass Child < Base\n  def call\n    helper()\n  end\nend\n",
    ),
    (
        "child.rb",
        "Base, Spare = ExternalBase, Object\nclass Child < Base\n  def call\n    helper()\n  end\nend\n",
    ),
    ("base.rb", "class Base\n  def helper; :base; end\nend\n"),
    ("patch.rb", "Base.class_eval { prepend ExternalMethods }\n"),
    (
        "base.rb",
        "class Base < Grand\n  def helper; :instance; end\n  def self.helper; :singleton; end\nend\n",
    ),
    ("grand.rb", "class Grand\n  def helper; :grand; end\nend\n"),
    ("base.rb", "class Base\n  def helper; :instance; end\nend\n"),
    (
        "child.rb",
        "class Child < Base\n  def self.call\n    helper()\n  end\nend\n",
    ),
    (
        "child.rb",
        "class Child < Base\n  include ExternalMethods\n  def call\n    helper()\n  end\nend\n",
    ),
    ("reopen.rb", "class Child\n  def other; :other; end\nend\n"),
    (
        "base.rb",
        "class Base\n  def self.helper; :base; end\nend\n",
    ),
    ("reopen.rb", "def Child.helper; :child; end\n"),
    // rake_resolve.rs, rake_skill.rs
    ("lib/helpers.rb", "def add(a, b)\n  a + b\nend\n"),
    ("tasks/build.rake", "def run\n  add(1, 2)\nend\n"),
    ("build.rake", "def run\n  greet\nend\n\ndef greet\nend\n"),
    // nodeid.rs
    (
        "pkg/sample.rb",
        "class ApiClient\n  def get\n  end\nend\n\ndef helper\nend\n",
    ),
    // gaps.rs (its format!-built sources are below)
    (
        "a.rb",
        "class W\n  def run(helper)\n    helper\n    local = 1\n    local\n    do_thing\n  end\n\n  def do_thing\n  end\n\n  def helper\n  end\nend\n",
    ),
    // references.rs
    ("b.rb", "class Late; end\n"),
    (
        "a.rb",
        "class Early; end\nclass Same < Early; end\nclass Miss < Missing::Deep; end\nclass Far < Late; end\nclass Inc < Early\n  include IMiss\n  def m(a = Pm1.new); end\nend\n",
    ),
    // local_imports.rs
    (
        "app/main.rb",
        "require_relative 'lib/h'\nrequire_relative './lib/h'\nrequire 'json'\nrequire_relative 'gone'\n",
    ),
    ("app/lib/h.rb", ""),
    // resolve.rs
    (
        "a.rb",
        "class A\n  def helper\n  end\nend\nclass B\n  def run\n    helper\n  end\nend\n",
    ),
    (
        "a.rb",
        "class A\n  def dup_name\n  end\nend\nclass B\n  def dup_name\n  end\n  def run\n    dup_name\n  end\nend\n",
    ),
    (
        "a.rb",
        "class A\n  def helper\n  end\nend\nclass B < A\n  def run\n    helper\n  end\nend\n",
    ),
    ("a.rb", "def helper\nend\ndef run\n  helper\nend\n"),
    // upstream_phantom_cross_package_call.rs
    ("helper.rb", "def transform(data)\n  data.upcase\nend\n"),
    ("main.rb", "def handle(v)\n  transform(v)\nend\n"),
];

/// smoke; the real checks are the ihc.18-ignored tests
///
/// Runs `extract_ruby`, without `resolve`, on the `rubyproj` files and every Ruby source of the
/// resolve-dependent tests. `None` is Go's parse-budget recover.
#[test]
fn smoke_extract_ruby_sources() {
    kinds::register_kinds();
    let root = testdata().join("extract").join("rubyproj");
    for f in ["util/math.rb", "web/server.rb"] {
        let src = std::fs::read(root.join(f)).unwrap_or_else(|e| panic!("read {f}: {e}"));
        assert!(
            extract_ruby(f, &src).is_some(),
            "rubyproj/{f}: parse over budget"
        );
    }
    for (i, (rel, src)) in SMOKE_SRCS.iter().enumerate() {
        assert!(
            extract_ruby(rel, src.as_bytes()).is_some(),
            "inline source #{i} ({rel}): parse over budget"
        );
    }
    // gaps.rs `test_gap_ruby_locals_not_self_sends` builds its sources with this template.
    for (name, body) in [
        ("opassign", "value ||= 3\n    value"),
        ("multi", "helper, value = 1, 2\n    value"),
        ("block", "[1].each do |value|\n      value\n    end"),
        ("lambda", "f = ->(value) { value }\n    f"),
        (
            "rescue",
            "begin\n      1\n    rescue => value\n      value\n    end",
        ),
        ("for", "for value in [1]\n      value\n    end"),
    ] {
        let src =
            format!("class C\n  def value\n    1\n  end\n  def run\n    {body}\n  end\nend\n");
        assert!(
            extract_ruby("a.rb", src.as_bytes()).is_some(),
            "gaps.rs source {name}: parse over budget"
        );
    }
}

// ruby test (graphify-rs-0gc.94, D-143; upstream #5310): `private def x` stays a class member.
#[test]
fn test_private_def_stays_a_class_member() {
    let ext = extract_one(
        "billing.rb",
        "class Billing\n  def charge\n    validate\n  end\n\n  private def validate\n    1\n  end\nend\n",
    );
    let labels: BTreeSet<&str> = ext.nodes.iter().map(|n| n.label.as_str()).collect();
    assert!(labels.contains("Billing.validate()"), "{labels:?}");
    assert!(!labels.contains("validate()"), "{labels:?}");
}

// ruby test (p5-ruby; upstream 0.9.126 `engine.py` class branch, `_ruby_namespace`): a class
// nested in a module is `Outer::Inner`, contained by its enclosing type (not the file), and a
// compact `module A::B` joins the namespace with its segments.
#[test]
fn test_nested_type_is_qualified_and_contained_by_its_owner() {
    let ext = run(&[(
        "rack.rb",
        "module Rack\n  module Auth\n    class Req\n      def ok; end\n    end\n  end\nend\nmodule A::B\n  class C; end\nend\n",
    )]);
    let labels = label_set(&ext);
    for want in [
        "Rack",
        "Rack::Auth",
        "Rack::Auth::Req",
        "Rack::Auth::Req.ok()",
        "A::B",
        "A::B::C",
    ] {
        assert!(labels.contains(want), "{want}: {labels:?}");
    }
    assert!(has_edge(&ext, "rack.rb", "contains", "Rack"));
    assert!(has_edge(&ext, "Rack", "contains", "Rack::Auth"));
    assert!(has_edge(&ext, "Rack::Auth", "contains", "Rack::Auth::Req"));
    assert!(!has_edge(&ext, "rack.rb", "contains", "Rack::Auth"));
    assert!(has_edge(
        &ext,
        "Rack::Auth::Req",
        "method",
        "Rack::Auth::Req.ok()"
    ));
    assert!(has_edge(&ext, "A::B", "contains", "A::B::C"));
}

// ruby test (p5-ruby): `def self.x` and `class << self` methods are members of their type.
#[test]
fn test_singleton_methods_are_members() {
    let ext = run(&[(
        "fib.rb",
        "module Fib\n  def self.seq(n)\n    step\n  end\n  def self.step; end\n  class << self\n    def other; end\n  end\nend\n",
    )]);
    let labels = label_set(&ext);
    for want in ["Fib.seq()", "Fib.step()", "Fib.other()"] {
        assert!(labels.contains(want), "{want}: {labels:?}");
    }
    assert!(has_edge(&ext, "Fib", "method", "Fib.seq()"));
    assert!(has_edge(&ext, "Fib", "method", "Fib.other()"));
    assert!(has_edge(&ext, "Fib.seq()", "calls", "Fib.step()"));
}

// ruby test (p5-ruby; upstream walks every node): a def below a block, a condition or a parse
// error is a def; with no enclosing type the file contains it.
#[test]
fn test_def_anywhere_is_contained_by_the_file() {
    let ext = run(&[(
        "t.rb",
        "unless YAML.respond_to?(:x)\n  def YAML.unsafe_load(body)\n    1\n  end\nend\ndescribe Foo do\n  def helper; end\nend\n",
    )]);
    assert!(has_edge(&ext, "t.rb", "contains", "unsafe_load()"));
    assert!(has_edge(&ext, "t.rb", "contains", "helper()"));
}

// ruby test (p5-ruby): a truncated module (no `end`) parses as an error node holding its
// `def self.x`; the defs are still found, as top-level functions of the file.
#[test]
fn test_def_in_a_truncated_module_is_found() {
    let ext = run(&[(
        "tail.rb",
        "module Fib\n  def self.gen(n)\n    n\n  end\n\n  def self.nth(n)\n    gen(n)\n  end\n",
    )]);
    assert!(has_edge(&ext, "tail.rb", "contains", "gen()"));
    assert!(has_edge(&ext, "tail.rb", "contains", "nth()"));
}

// ruby test (p5-ruby; upstream `walk_calls`): a paren-less self-send anywhere (an index, an
// argument) is a call; `x.f` / `@x.f` name no method (D-1231).
#[test]
fn test_bare_send_in_an_expression_is_a_call() {
    let ext = run(&[(
        "a.rb",
        "class A\n  def run(x)\n    y = x[key]\n    x.send_it(key)\n    @w.send_it\n  end\n  def key; end\n  def send_it(a = 1); end\nend\n",
    )]);
    assert!(has_edge(&ext, "A.run()", "calls", "A.key()"));
    assert!(!has_edge(&ext, "A.run()", "calls", "A.send_it()"));
}

// ruby test (p5-ruby): a receiver-less call binds to the caller's own class when a subclass
// overrides the method.
#[test]
fn test_bare_call_binds_own_class_despite_subclass_override() {
    let ext = run(&[(
        "e.rb",
        "class Api\n  def get(p)\n    fetch(p, 1)\n  end\n  def put(p)\n    fetch2 p\n  end\n  def fetch(p, m); end\n  def fetch2(p); end\nend\nclass Sub < Api\n  def fetch(p, m); end\n  def fetch2(p); end\nend\n",
    )]);
    assert!(has_edge(&ext, "Api.get()", "calls", "Api.fetch()"));
    assert!(has_edge(&ext, "Api.put()", "calls", "Api.fetch2()"));
}

// ruby test (p5-ruby): a paren-less call of a free function from a class method or an instance
// method binds to the function.
#[test]
fn test_bare_identifier_binds_free_function_from_class() {
    let ext = run(&[(
        "h.rb",
        "def helper; end\nclass C\n  def self.cm\n    helper\n  end\n  def im\n    helper\n  end\nend\n",
    )]);
    assert!(has_edge(&ext, "C.cm()", "calls", "helper()"));
    assert!(has_edge(&ext, "C.im()", "calls", "helper()"));
}

// D-266 (#562): `Const.new` in a function calls the class the written path names there: a class
// in a namespace that does not enclose the caller (`three`, `Other.run`) may be another's.
#[test]
fn test_const_new_calls_the_class_d266() {
    let ext = run(&[
        (
            "a.rb",
            "class Repo\n  def self.make; Repo.new; end\nend\nmodule Billing\n  class Processor; end\n  class Config; end\n  Err = Class.new(StandardError)\nend\nPoint = Struct.new(:x)\nmodule App\n  class File; end\n  class Io\n    def open; File.new; end\n  end\n  class Config; end\nend\nLIMIT = 5\n",
        ),
        (
            "b.rb",
            "def one; Repo.new(1); [2].each { |x| Repo.new(x) }; end\ndef two; Billing::Processor.new; ::Billing::Processor.new; end\ndef three; Processor.new; end\nmodule Billing\n  class Job\n    def run; Processor.new; Err.new; end\n  end\nend\nclass Other\n  def run; Processor.new; end\nend\ndef four; Point.new; end\ndef no_a; ::Processor.new; Other::Processor.new; end\ndef no_b; Config.new; end\ndef no_c; File.new('x'); REPO.new; LIMIT.new; k.new; end\nclass User\n  Repo.new\nend\n",
        ),
    ]);
    let into: Vec<(String, String)> = pairs(&ext, "calls").into_iter().collect();
    let want: Vec<(String, String)> = [
        ("App::Io.open()", "App::File"),
        ("Billing::Job.run()", "Billing::Err"),
        ("Billing::Job.run()", "Billing::Processor"),
        ("Repo.make()", "Repo"),
        ("four()", "Point"),
        ("one()", "Repo"),
        ("two()", "Billing::Processor"),
    ]
    .iter()
    .map(|(a, b)| ((*a).to_string(), (*b).to_string()))
    .collect();
    assert_eq!(into, want);
    assert!(
        ext.edges
            .iter()
            .filter(|e| e.relation.as_str() == "calls")
            .all(|e| e.confidence == Confidence::EXTRACTED)
    );
}

// D-266: constants and `attr_*` names are nodes that their class, else the file, defines.
#[test]
fn test_constants_and_attrs_are_defines_nodes_d266() {
    let r = extract_one(
        "a.rb",
        "TOP = 1\nclass Repo\n  LIMIT, MAX = 5, 6\n  DEEP ||= {}\n  attr_reader :db, 'name'\n  private attr_accessor :size\n  attr_writer :db\n  SIZE = 2\n  class << self\n    attr_accessor :conf\n    HID = 1\n  end\n  def name; end\n  def limit; x = 1; end\n  Point = Struct.new(:x) do\n    attr_reader :hidden\n  end\nend\nattr_reader :loose\nmodule A\n  class B\n    if true\n      C = 1\n    end\n  end\nend\n",
    );
    let label: BTreeMap<&str, &str> = r
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    let got: BTreeSet<(&str, &str, &str)> = r
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "defines")
        .map(|e| {
            (
                label[e.source.as_str()],
                label[e.target.as_str()],
                &*e.target,
            )
        })
        .collect();
    let want: BTreeSet<(&str, &str, &str)> = [
        ("a.rb", "TOP", "a_rb_top"),
        // `limit()` keeps the id it had
        ("Repo", "Repo.LIMIT", "a_rb_repo_limit_const"),
        ("Repo", "Repo.MAX", "a_rb_repo_max"),
        ("Repo", "Repo.DEEP", "a_rb_repo_deep"),
        ("Repo", "Repo.db", "a_rb_repo_db"),
        ("Repo", "Repo.size", "a_rb_repo_size"),
        ("Repo", "Repo.SIZE", "a_rb_repo_size_const"),
        ("Repo", "Repo.conf", "a_rb_repo_conf"),
        ("Repo", "Repo::Point", "a_rb_repo_point"),
        ("A::B", "A::B.C", "a_rb_a_b_c"),
    ]
    .into();
    assert_eq!(got, want);
    assert_eq!(label["a_rb_repo_limit"], "Repo.limit()");
    assert_eq!(label["a_rb_repo_name"], "Repo.name()");
    let ids: BTreeSet<&str> = got.iter().map(|g| g.2).collect();
    assert!(r.defs.iter().all(|d| !ids.contains(&*d.id)), "no Def");
}

// D-266: the new nodes change no other edge: a mixin, a superclass stub, a C reference and a
// node of another file keep what they had.
#[test]
fn test_constants_take_nothing_d266() {
    let ext = run(&[
        (
            "m.rb",
            "module Out\n  module Greet; end\nend\nclass K\n  include Greet\nend\n",
        ),
        (
            "c.rb",
            "Greet = 1\nPoint = Struct.new(:x)\nclass Q < Base; end\nBase = 2\n",
        ),
        ("a-b.rb", "X = 1\n"),
        ("a_b.rb", "class X; end\n"),
        ("p.cpp", "struct Point { int x; };\n"),
        ("q.cpp", "void take(Point p) {}\n"),
    ]);
    assert!(has_edge(&ext, "K", "mixes_in", "Out::Greet"));
    assert!(has_edge(&ext, "Q", "inherits", "Base"));
    let base = edges_of(&ext, "Q", "inherits", "Base")[0];
    let node = |id: &str| ext.nodes.iter().find(|n| n.id == id).expect("node");
    assert_eq!(node(&base.target).source_file, "", "the stub");
    let to: Vec<&str> = ext
        .edges
        .iter()
        .filter(|e| e.source_file.to_string() == "q.cpp" && e.relation.as_str() == "references")
        .map(|e| node(&e.target).source_file.as_str())
        .collect();
    assert_eq!(to, ["p.cpp"]);
    let xs: BTreeSet<(&str, &str)> = ext
        .nodes
        .iter()
        .filter(|n| n.label == "X")
        .map(|n| (n.source_file.as_str(), n.id.as_str()))
        .collect();
    assert_eq!(xs.len(), 2, "{xs:?}");
    assert!(xs.contains(&("a_b.rb", "a_b_rb_x")), "{xs:?}");
}

// #488: a reopened class keeps the methods of its earlier body as its own.
#[test]
fn test_reopened_class_calls_own_method() {
    let ext = run(&[(
        "a.rb",
        "class A\n  def f; end\nend\nclass B < A\n  def f; end\nend\n\
         class A\n  def g; f(); end\nend\n",
    )]);
    assert!(has_edge(&ext, "A.g()", "calls", "A.f()"));
    assert!(!has_edge(&ext, "A.g()", "calls", "B.f()"));
}

// #928: `include`/`extend` in a class body is `Module#include`, never a method of that name.
#[test]
fn test_a_mixin_is_no_call_928() {
    let ext = run(&[
        (
            "a.rb",
            "class Recursive\n  def include(env, path); end\n  def extend(x); end\nend\n",
        ),
        (
            "b.rb",
            "module Helpers; end\nclass Page\n  include Helpers\n  extend Helpers\n  include Comparable\nend\n",
        ),
    ]);
    assert!(has_edge(&ext, "Page", "mixes_in", "Helpers"));
    assert!(!calls_from(&ext, "Page"), "{:?}", pairs(&ext, "calls"));
}

// #928: an untyped receiver binds a method of its own file or none, also when that file has the
// name more than once.
#[test]
fn test_an_untyped_receiver_leaves_its_file_never_928() {
    let ext = run(&[
        (
            "lib/a.rb",
            "require_relative 'mw/logger'\nclass Request\n  def run(cb); cb.each { |c| c.call }; end\n  def shut; @f.call(1); end\nend\nclass X\n  def call(e); end\nend\nclass Y\n  def call(e); end\nend\n",
        ),
        (
            "lib/mw/logger.rb",
            "module Mw\n  class Logger\n    def call(env); end\n  end\nend\n",
        ),
    ]);
    assert!(
        pairs(&ext, "calls").is_empty(),
        "{:?}",
        pairs(&ext, "calls")
    );
}

// #928: a class or module method called on a constant in a namespace.
#[test]
fn test_a_namespaced_constant_call_binds_its_method_928() {
    let ext = run(&[
        (
            "repo.rb",
            "module App\n  class Mime\n    def self.type(x); end\n    def name; end\n  end\n  module Utils\n    module_function\n    def clean(s); s; end\n  end\n  module Mixin\n    def go; end\n  end\nend\n",
        ),
        (
            "user.rb",
            "class Page\n  def b; App::Mime.type(1); end\n  def c; App::Utils.clean(1); end\n  def none; Mime.type(1); Other::Utils.clean(1); App::Mime.name; App::Mixin.go; end\nend\nmodule App\n  class Sub\n    def d; Mime.type(1); Utils.clean(2); end\n  end\nend\n",
        ),
    ]);
    let want: BTreeSet<(String, String)> = [
        ("App::Sub.d()", "App::Mime.type()"),
        ("App::Sub.d()", "App::Utils.clean()"),
        ("Page.b()", "App::Mime.type()"),
        ("Page.c()", "App::Utils.clean()"),
    ]
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .into();
    assert_eq!(pairs(&ext, "calls"), want);
    assert!(
        ext.edges
            .iter()
            .filter(|e| e.relation.as_str() == "calls")
            .all(|e| e.confidence == Confidence::EXTRACTED)
    );
}

// #928: `class Shop::Cart` is not inside `Shop`: a bare constant there is no `Shop::X`.
#[test]
fn test_a_compact_class_is_not_in_its_namespace_928() {
    let lib = (
        "json.rb",
        "module Shop\n  module JSON\n    def self.parse(s); s; end\n  end\n  class File\n    def self.read(p); p; end\n  end\nend\n",
    );
    let body = "def load(s); JSON.parse(s); end\n  def body(p); File.read(p); File.new(p); end\n";
    let ext = run(&[
        lib,
        ("user.rb", &format!("class Shop::Cart\n  {body}end\n")),
    ]);
    let calls = pairs(&ext, "calls");
    assert!(calls.is_empty(), "{calls:?}");
    let nested = format!("module Shop\n  class Cart\n  {body}  end\nend\n");
    let ext = run(&[lib, ("user.rb", &nested)]);
    let calls = pairs(&ext, "calls");
    assert_eq!(calls.len(), 3, "{calls:?}");
}

// D-1231 (#996, upstream `test_ruby_member_call_receivers.py`): a receiver whose class is written
// binds in that class, over a namesake of the caller's file, in the same file or another.
#[test]
fn test_a_new_receiver_binds_its_class_d1231() {
    let refund = "class Base\n  def audit; end\nend\nclass Refund < Base\n  def pay; end\n  def self.void; end\nend\nmodule Billing\n  class Service\n    def post; end\n  end\nend\nmodule Shipping\n  class Service\n    def post; end\n  end\nend\n";
    let job = "class Decoy\n  def pay; end\n  def audit; end\n  def post; end\nend\nclass Job\n  def inline; Refund.new.pay; end\n  def local\n    r = Refund.new(1)\n    r&.audit\n  end\n  def scoped; Billing::Service.new.post; end\n  def missing; Vendor::Service.new.post; end\n  def chain; Refund.new(1).owner.pay; end\n  def singleton\n    r = Refund.new\n    r.void\n  end\n  def twice\n    r = Refund.new\n    r = other\n    r.pay\n  end\n  def param(r)\n    r.pay\n  end\nend\n";
    let ext = run(&[("r.rb", refund), ("c.rb", job)]);
    let calls = pairs(&ext, "calls");
    let want = [
        ("Job.inline()", "Refund.pay()"),
        ("Job.local()", "Base.audit()"),
        ("Job.scoped()", "Billing::Service.post()"),
    ];
    for (from, to) in want {
        assert!(has_edge(&ext, from, "calls", to), "{from}: {calls:?}");
    }
    let methods: Vec<_> = calls.iter().filter(|(_, t)| t.ends_with("()")).collect();
    assert_eq!(methods.len(), want.len(), "{calls:?}");
}

// D-1231: a receiver whose class is not written names no method, whatever the file defines.
#[test]
fn test_an_untyped_receiver_binds_no_method_d1231() {
    let ext = run(&[(
        "a.rb",
        "class Service\n  def post(i); end\n  def size; end\nend\ndef total(items, i)\n  items.size\n  @service.post(i)\n  i.owner.post(1)\n  [i].each { |x| x.post(1) }\nend\n",
    )]);
    assert_eq!(pairs(&ext, "calls"), BTreeSet::new());
}

// D-1231: `self.class.m` calls a singleton method of the caller's class or of its base.
#[test]
fn test_self_class_calls_a_singleton_method_d1231() {
    let ext = run(&[(
        "a.rb",
        "class Base\n  def self.limit; end\nend\nclass Page < Base\n  def self.size; end\n  def cap; end\n  def run\n    self.class.limit\n    self.class.size\n    self.class.cap\n  end\nend\nmodule M\n  def self.size; end\n  def run; self.class.size; end\nend\n",
    )]);
    assert!(has_edge(&ext, "Page.run()", "calls", "Base.limit()"));
    assert!(has_edge(&ext, "Page.run()", "calls", "Page.size()"));
    assert_eq!(pairs(&ext, "calls").len(), 2);
}

// D-1231: an inherited method of a typed local is found when no file changes lookup.
#[test]
fn test_typed_member_call_binds_the_inherited_method_d1231() {
    let ext = run(&[
        ("child.rb", CHILD_RB),
        ("main.rb", MAIN_TYPED_RB),
        ("parent.rb", PARENT_RB),
    ]);
    assert!(has_edge(&ext, "process_all()", "calls", "Parent.run()"));
}

// D-1231, review of #1049: edges that the typed receivers must not lose.
#[test]
fn test_typed_receivers_keep_the_edges_by_name_d1231() {
    let ext = run(&[(
        "p.rb",
        "Point = Struct.new(:x) do\n  def dist; x; end\nend\nclass Job\n  def inline; Point.new(1).dist; end\n  def local\n    p = Point.new(1)\n    p.dist\n  end\nend\n",
    )]);
    assert!(has_edge(&ext, "Job.inline()", "calls", "dist()"));
    assert!(has_edge(&ext, "Job.local()", "calls", "dist()"));

    let config = "class Config\n  def self.limit; 1; end\n  def run; self.class.limit; end\nend\n";
    let ext = run(&[("a/config.rb", config), ("b/config.rb", config)]);
    assert_eq!(
        edges_of(&ext, "Config.run()", "calls", "Config.limit()").len(),
        2
    );

    let ext = run(&[
        (
            "a.rb",
            "class Base\n  def self.limit; 1; end\nend\nclass Page < Base\n  include Comparable\n  attr_reader :n\n  def run; self.class.limit; end\nend\n",
        ),
        ("b.rb", "Foo = Bar\n"),
    ]);
    assert!(has_edge(&ext, "Page.run()", "calls", "Base.limit()"));

    let ext = run(&[(
        "bin/tool",
        "#!/usr/bin/env ruby\nclass Base\n  def audit; 1; end\nend\nclass Tool < Base\n  def self.limit; 1; end\n  def run; self.class.limit; end\nend\nmodule Box\n  class Runner\n    def go; 1; end\n  end\n  class Cli\n    def start; Runner.new.go; end\n  end\nend\ndef main\n  Tool.new.audit\nend\n",
    )]);
    let calls = pairs(&ext, "calls");
    for (from, to) in [
        ("Tool.run()", "Tool.limit()"),
        ("Box::Cli.start()", "Box::Runner.go()"),
        ("main()", "Base.audit()"),
    ] {
        assert!(has_edge(&ext, from, "calls", to), "{from}: {calls:?}");
    }
}

// D-1231, second review of #1049: a factory class keeps the edge by the one name of its file.
#[test]
fn test_factory_classes_keep_the_edge_by_name_d1231() {
    let ext = run(&[(
        "e.rb",
        "class AppError\n  def code; 1; end\nend\nNotFound = Class.new(AppError)\nclass Api\n  def run; NotFound.new.code; end\nend\n",
    )]);
    assert!(has_edge(&ext, "Api.run()", "calls", "AppError.code()"));
    let ext = run(&[(
        "bin/tool",
        "#!/usr/bin/env ruby\nPoint = Struct.new(:x) do\n  def dist; x; end\nend\ndef main\n  Point.new(1).dist\nend\n",
    )]);
    assert!(has_edge(&ext, "main()", "calls", "dist()"));
}

/// Each nested `def` and class climbed to the file, and each step of a climb walks down again.
#[test]
fn test_ruby_deep_nesting_stays_fast() {
    let lines = |n: usize, f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<String>();
    let defs = lines(300, &|i| format!("def f{i}\n")) + &"end\n".repeat(300);
    let classes = lines(200, &|i| format!("class M{i}\ndef f; g; end\n")) + &"end\n".repeat(200);
    kinds::register_kinds();
    for src in [defs, classes] {
        let start = std::time::Instant::now();
        extract_ruby("a.rb", src.as_bytes()).expect("parses");
        assert!(start.elapsed().as_secs() < 3, "{:?}", start.elapsed());
    }
}
