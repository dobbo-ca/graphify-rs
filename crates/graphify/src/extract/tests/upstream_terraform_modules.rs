//! The cases of the upstream graphify v0.9.107 `tests/test_terraform_modules.py` that do not
//! test Python internals (see the `extract-hcl` block of `parity/README.md`). The sources are
//! written inline, and upstream's `_extract(root)` is `FileFromBytes` of each file then
//! `Resolve` over those files. D-244: module calls and `Terraform module: <dir>` nodes are as
//! upstream. Unlike upstream, a registry, git or URL source also gives a `references` edge to a
//! concept node labelled with the source.

use std::collections::{BTreeMap, BTreeSet};

use crate::extract::tests::util::extract_bytes;
use crate::extract::{Result as Extracted, resolve};
use crate::model::{Confidence, Extraction, Relation};

/// Upstream `_extract`: `FileFromBytes` of each `(rel, src)`, then `Resolve` over those files
/// (GOMAXPROCS workers).
fn run(srcs: &[(&str, &str)]) -> Extraction {
    let results: Vec<Extracted> = srcs
        .iter()
        .map(|(rel, src)| extract_bytes(rel, src.as_bytes()))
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

/// Whether an edge of `relation` runs from a node labelled `src` to one labelled `tgt`.
fn has_edge(ext: &Extraction, src: &str, relation: &str, tgt: &str) -> bool {
    let label = id2label(ext);
    ext.edges.iter().any(|e| {
        e.relation.as_str() == relation
            && label.get(e.source.as_str()) == Some(&src)
            && label.get(e.target.as_str()) == Some(&tgt)
    })
}

/// The labels of the nodes the `relation` edges of the node labelled `src` reach (an edge to an
/// id with no node, such as `var.name`, is left out).
fn targets(ext: &Extraction, src: &str, relation: &str) -> BTreeSet<String> {
    let label = id2label(ext);
    let from: BTreeSet<&str> = ext
        .nodes
        .iter()
        .filter(|n| n.label == src)
        .map(|n| n.id.as_str())
        .collect();
    ext.edges
        .iter()
        .filter(|e| e.relation.as_str() == relation && from.contains(e.source.as_str()))
        .filter_map(|e| label.get(e.target.as_str()).map(|l| (*l).to_string()))
        .collect()
}

/// How many edges of `relation` leave a node labelled `src`.
fn out_edges(ext: &Extraction, src: &str, relation: Relation) -> usize {
    let label = id2label(ext);
    ext.edges
        .iter()
        .filter(|e| e.relation == relation && label.get(e.source.as_str()) == Some(&src))
        .count()
}

#[test]
fn test_environment_application_base_topology_and_source_provenance() {
    let ext = run(&[
        (
            "envs/dev/main.tf",
            "module \"app\" {\n  source = \"../../applications/app\"\n}\n",
        ),
        (
            "applications/app/main.tf",
            "module \"base\" { source = \"../../base\" }\n",
        ),
        (
            "applications/app/outputs.tf",
            "output \"id\" { value = \"app\" }\n",
        ),
        (
            "base/storage.tf",
            "resource \"aws_s3_bucket\" \"data\" {}\n",
        ),
    ]);
    // env -> application -> base -> the bucket
    let (app, base) = (
        "Terraform module: applications/app",
        "Terraform module: base",
    );
    assert!(has_edge(&ext, "module.app", "module_source", app));
    assert!(has_edge(&ext, app, "contains", "main.tf"));
    assert!(has_edge(&ext, app, "contains", "outputs.tf"));
    assert!(has_edge(&ext, "module.base", "module_source", base));
    assert!(has_edge(&ext, base, "contains", "storage.tf"));
    assert!(has_edge(
        &ext,
        "storage.tf",
        "contains",
        "aws_s3_bucket.data"
    ));

    let label = id2label(&ext);
    let edge = ext
        .edges
        .iter()
        .find(|e| {
            e.relation.as_str() == "module_source"
                && label.get(e.source.as_str()) == Some(&"module.app")
                && label.get(e.target.as_str()) == Some(&app)
        })
        .expect("module.app --module_source--> the applications/app anchor");
    assert_eq!(edge.source_file.as_str(), "envs/dev/main.tf");
    assert_eq!(edge.source_location.to_string(), "L2");
    assert_eq!(edge.confidence, Confidence::EXTRACTED);
    let module_edges = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "module_source")
        .count();
    assert_eq!(module_edges, 2);

    let anchor = ext
        .nodes
        .iter()
        .find(|n| n.label == app)
        .expect("the applications/app anchor");
    // The smallest `.tf` file of the directory owns it.
    assert_eq!(anchor.source_file, "applications/app/main.tf");
    assert_eq!(anchor.source_location, "");
    assert_eq!(anchor.file_type, "code");
}

/// Every directory with a `.tf` file gets an anchor, called or not; a registry source gets no
/// `module_source` edge; only `.tf` files are contained.
#[test]
fn test_every_tf_directory_has_an_anchor() {
    let ext = run(&[
        (
            "main.tf",
            "module \"m\" { source = \"./mod\" }\nmodule \"r\" { source = \"hashicorp/consul/aws\" }\n",
        ),
        ("abs.tf", "module \"abs\" { source = \"/mod\" }\n"),
        ("mod/main.tf", "variable \"x\" {}"),
        ("other/main.tf", "variable \"y\" {}"),
        ("other/terraform.tfvars", "y = 1"),
    ]);
    for (dir, tf_files) in [(".", 2), ("mod", 1), ("other", 1)] {
        let anchor = format!("Terraform module: {dir}");
        assert_eq!(
            out_edges(&ext, &anchor, Relation::CONTAINS),
            tf_files,
            "{anchor} contains its .tf files only"
        );
        assert!(has_edge(&ext, &anchor, "contains", "main.tf"));
    }
    assert!(has_edge(
        &ext,
        "module.m",
        "module_source",
        "Terraform module: mod"
    ));
    assert!(targets(&ext, "module.r", "module_source").is_empty());
    assert!(targets(&ext, "module.abs", "module_source").is_empty());
}

// Without upstream's `a-b/app` and `a_b/app`: the id of `var.name` is built by `MakeID`, which
// turns `-` and `_` alike into `_`, so those two directories share one id (node id, by design).
#[test]
fn test_same_named_directories_and_cross_file_references_stay_separate() {
    let mut srcs = Vec::new();
    for dir in ["dev/app", "prod/app"] {
        srcs.push((format!("{dir}/main.tf"), "variable \"name\" {}\n"));
        srcs.push((
            format!("{dir}/use.tf"),
            "output \"name\" { value = var.name }\n",
        ));
    }
    let srcs: Vec<(&str, &str)> = srcs.iter().map(|(rel, src)| (rel.as_str(), *src)).collect();
    let ext = run(&srcs);

    let variables: Vec<_> = ext.nodes.iter().filter(|n| n.label == "var.name").collect();
    let ids: BTreeSet<&str> = variables.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids.len(), 2);
    for variable in variables {
        let (dir, _) = variable
            .source_file
            .rsplit_once('/')
            .expect("a variable's source file has a directory");
        let source = format!("{dir}/use.tf");
        let output = ext
            .nodes
            .iter()
            .find(|n| n.label == "output.name" && n.source_file == source)
            .unwrap_or_else(|| panic!("no output.name in {source}"));
        assert!(
            ext.edges
                .iter()
                .any(|e| e.source == output.id && e.target == variable.id),
            "{source}: output.name does not reference its own var.name"
        );
    }
}

#[test]
fn test_raw_extractor_scopes_ids_by_full_directory() {
    let ids: Vec<String> = ["dev/app/main.tf", "prod/app/main.tf"]
        .iter()
        .map(|rel| {
            let r = extract_bytes(rel, b"variable \"x\" {}");
            r.nodes
                .iter()
                .find(|n| n.label == "var.x")
                .unwrap_or_else(|| panic!("no var.x in {rel}"))
                .id
                .clone()
        })
        .collect();
    assert_ne!(ids[0], ids[1]);
}

#[test]
fn test_multiple_calls_share_one_module_and_cycles_are_finite() {
    let ext = run(&[
        (
            "main.tf",
            "module \"a\" { source = \"./child\" }\nmodule \"b\" { source = \"./child\" }\n",
        ),
        ("child/main.tf", "module \"parent\" { source = \"../\" }\n"),
    ]);
    let (child, root) = ("Terraform module: child", "Terraform module: .");
    assert_eq!(ext.nodes.iter().filter(|n| n.label == child).count(), 1);
    assert_eq!(ext.nodes.iter().filter(|n| n.label == root).count(), 1);
    assert!(has_edge(&ext, "module.a", "module_source", child));
    assert!(has_edge(&ext, "module.b", "module_source", child));
    assert!(has_edge(&ext, "module.parent", "module_source", root));
    let module_edges: usize = ["module.a", "module.b", "module.parent"]
        .iter()
        .map(|m| out_edges(&ext, m, crate::model::rel("module_source")))
        .sum();
    assert_eq!(module_edges, 3);
}

/// Upstream's `test_unresolved_sources_do_not_create_topology` cases: the `source` expression of
/// a module in `env/main.tf` (`app/main.tf` is in the corpus), and the labels the `references`
/// edges of `module.app` reach (the concept nodes of D-244).
const UNRESOLVED_SOURCES: [(&str, &[&str]); 8] = [
    ("\"hashicorp/consul/aws\"", &["hashicorp/consul/aws"]),
    (
        "\"git::https://example.com/module.git//sub?ref=v1\"",
        &["git::https://example.com/module.git//sub?ref=v1"],
    ),
    (
        "\"https://example.com/module.zip\"",
        &["https://example.com/module.zip"],
    ),
    ("\"../missing\"", &[]),
    ("\"../${var.name}\"", &[]),
    ("var.source", &[]),
    ("\"../app\" + \"suffix\"", &[]),
    ("var.x ? \"../app\" : \"../app2\"", &[]),
];

// Only a plain quoted literal is a source, as upstream.
#[test]
fn test_unresolved_sources_do_not_create_topology() {
    for (source, want) in UNRESOLVED_SOURCES {
        let caller = format!("module \"app\" {{ source = {source} }}\n");
        let ext = run(&[
            ("env/main.tf", caller.as_str()),
            ("app/main.tf", "resource \"aws_s3_bucket\" \"data\" {}\n"),
        ]);
        let want: BTreeSet<String> = want.iter().map(|s| (*s).to_string()).collect();
        assert_eq!(
            targets(&ext, "module.app", "references"),
            want,
            "source {source}"
        );
        assert!(
            targets(&ext, "module.app", "module_source").is_empty(),
            "source {source}"
        );
    }
}

#[test]
fn test_ignored_outside_and_non_tf_targets_are_not_followed() {
    let ext = run(&[
        (
            "main.tf",
            r#"
module "outside" { source = "../outside" }
module "excluded" { source = "./excluded" }
module "hcl" { source = "./hcl" }
module "vars" { source = "./vars" }
module "nested" { source = "./nested" }
"#,
        ),
        ("hcl/main.hcl", "variable \"x\" {}"),
        ("vars/main.tfvars", "x = 1"),
        ("nested/sub/main.tf", "variable \"x\" {}"),
    ]);
    for module in ["outside", "excluded", "hcl", "vars", "nested"] {
        let module = format!("module.{module}");
        for relation in ["module_source", "references"] {
            assert!(
                targets(&ext, &module, relation).is_empty(),
                "{module} {relation}"
            );
        }
    }
    for label in ["../outside", "excluded", "Terraform module: hcl"] {
        assert!(ext.nodes.iter().all(|n| n.label != label), "{label}");
    }
}

// pins the source text as written (`$${literal}` is not decoded, so it names no directory);
// upstream 0.9.107 decodes it to `./${literal}` and reaches that directory
#[test]
fn test_source_literals_escapes_and_nested_source_attributes() {
    let ext = run(&[
        (
            "main.tf",
            r#"module "app" {
  source = "./app"
  settings = { source = "./wrong" }
}
module "escaped" { source = "./$${literal}" }
"#,
        ),
        ("app/main.tf", "variable \"x\" {}"),
        ("${literal}/main.tf", "variable \"x\" {}"),
    ]);
    assert_eq!(
        targets(&ext, "module.app", "module_source"),
        BTreeSet::from(["Terraform module: app".to_string()])
    );
    assert!(targets(&ext, "module.escaped", "module_source").is_empty());
}

/// D-244: directories whose names fold to one id (`my_label`, `my-label`) keep an anchor each,
/// so a call reaches the directory it names and only that one is completed from its caller.
#[test]
fn test_folding_directory_names_keep_their_own_anchor() {
    let label = |name: &str| {
        format!(
            "module \"{name}\" {{\n  source = \"cloudposse/label/null\"\n  namespace = var.ns\n  stage = var.st\n  name = \"app\"\n}}\n"
        )
    };
    let (this, that) = (label("this"), label("that"));
    let ext = run(&[
        (
            "main.tf",
            "module \"a\" {\n  source = \"./my_label\"\n  ns = \"acme\"\n  st = \"prod\"\n}\n",
        ),
        ("my-label/main.tf", &that),
        ("my_label/main.tf", &this),
    ]);
    assert_eq!(
        targets(&ext, "module.a", "module_source"),
        BTreeSet::from(["Terraform module: my_label".to_string()])
    );
    assert!(
        ext.nodes
            .iter()
            .any(|n| n.label == "Terraform module: my-label")
    );
    let computed = |addr: &str| {
        ext.nodes
            .iter()
            .find(|n| n.label == format!("{addr} [null-label]"))
            .map(|n| n.computed_name.clone())
    };
    assert_eq!(computed("module.this").as_deref(), Some("acme-prod-app"));
    assert_eq!(
        computed("module.that").as_deref(),
        Some("{namespace}-{stage}-app (partial)")
    );
}

/// D-244: folding directories share their blocks' ids, so a block of either is not told apart:
/// nothing is completed from it, or for it.
#[test]
fn test_shared_block_id_completes_no_null_label() {
    let wrapper = "module \"this\" {\n  source = \"cloudposse/label/null\"\n  name = var.name\n}\n";
    let inner = |to: &str, name: &str| {
        format!("module \"inner\" {{\n  source = \"../{to}\"\n  name = \"{name}\"\n}}\n")
    };
    let call = |m: &str, to: &str, name: &str| {
        format!("module \"{m}\" {{\n  source = \"./{to}\"\n  name = \"{name}\"\n}}\n")
    };
    let computed = |ext: &Extraction, dir: &str| {
        ext.nodes
            .iter()
            .find(|n| n.source_file == format!("{dir}/main.tf") && !n.computed_name.is_empty())
            .map(|n| n.computed_name.clone())
    };

    // The shared block is the caller: `a` must not take `wrap_x`'s argument, and `b`, which a
    // second block also calls, must not be taken for single-caller.
    let (to_a, to_b) = (inner("a", "one"), inner("b", "two"));
    let direct = call("direct", "b", "three");
    let ext = run(&[
        ("main.tf", &direct),
        ("a/main.tf", wrapper),
        ("b/main.tf", &wrapper.replace("this", "other")),
        ("wrap-x/main.tf", &to_a),
        ("wrap_x/main.tf", &to_b),
    ]);
    for dir in ["a", "b"] {
        assert_eq!(computed(&ext, dir), None, "{dir}");
    }

    // The shared block is the null-label: one node stands for both, so no name is exact.
    let calls = call("x", "wrap-x", "one");
    let ext = run(&[
        ("main.tf", &calls),
        ("wrap-x/main.tf", wrapper),
        ("wrap_x/main.tf", wrapper),
    ]);
    let names: Vec<&str> = ext
        .nodes
        .iter()
        .filter(|n| n.label == "module.this [null-label]")
        .map(|n| n.computed_name.as_str())
        .collect();
    assert_eq!(names, ["", ""]);
}

/// A wrapper's null-label named from its caller's `name`, and the names the run computed.
const WRAPPER: &str =
    "module \"this\" {\n  source = \"cloudposse/label/null\"\n  name = var.name\n}\n";

fn names(ext: &Extraction) -> Vec<&str> {
    ext.nodes
        .iter()
        .map(|n| n.computed_name.as_str())
        .filter(|n| !n.is_empty() && !n.contains('{'))
        .collect()
}

/// D-244: a call whose source is not a plain literal may still reach a wrapper, so the wrapper
/// is not single-caller: each local literal in the expression blocks its directory, and an
/// expression with none blocks every directory.
#[test]
fn test_non_literal_source_completes_no_null_label() {
    let one = "module \"a\" {\n  source = \"./wrap\"\n  name = \"one\"\n}\n";
    let ext = run(&[("main.tf", one), ("wrap/main.tf", WRAPPER)]);
    assert_eq!(names(&ext), ["one"]);
    for source in [
        "var.x ? \"./wrap\" : \"acme/wrap/aws\"",
        "true ? \"./other\" : \"./wrap\"",
        "var.x",
        "\"./${var.m}\"",
    ] {
        let two = format!("module \"b\" {{\n  source = {source}\n  name = \"two\"\n}}\n");
        let ext = run(&[
            ("main.tf", one),
            ("two.tf", &two),
            ("wrap/main.tf", WRAPPER),
        ]);
        assert!(names(&ext).is_empty(), "{source}: {:?}", names(&ext));
        assert!(
            targets(&ext, "module.b", "module_source").is_empty(),
            "{source}"
        );
    }
}

/// D-244: a block split over a file and its override files is one invocation, the override's
/// arguments winning, whichever file sorts first.
#[test]
fn test_override_file_is_the_same_invocation() {
    let base = "module \"a\" {\n  source = \"./wrap\"\n  name = \"one\"\n}\n";
    for file in ["a_override.tf", "override.tf", "z_override.tf"] {
        for (body, want) in [
            ("count = 1", "one"),
            ("name = \"two\"", "two"),
            ("source = \"./wrap\"", "one"),
        ] {
            let over = format!("module \"a\" {{\n  {body}\n}}\n");
            let ext = run(&[(file, &over), ("main.tf", base), ("wrap/main.tf", WRAPPER)]);
            assert_eq!(names(&ext), [want], "{file} {body}");
        }
    }
    // The wrapper's null-label split the same way.
    let ext = run(&[
        ("main.tf", base),
        ("wrap/a_override.tf", "module \"this\" {\n  count = 1\n}\n"),
        ("wrap/main.tf", WRAPPER),
    ]);
    assert_eq!(names(&ext), ["one"]);
}

/// D-244: a registry source spelled as a scanned directory is still a concept node.
#[test]
fn test_registry_source_never_reaches_a_directory_anchor() {
    let ext = run(&[
        (
            "main.tf",
            "module \"r\" { source = \"hashicorp/consul/aws\" }\n",
        ),
        ("hashicorp/consul/aws/main.tf", "variable \"x\" {}"),
    ]);
    assert_eq!(
        targets(&ext, "module.r", "references"),
        BTreeSet::from(["hashicorp/consul/aws".to_string()])
    );
}
