//! Upstream 0.9.126 `tests/test_yaml_extraction.py` (D-173, graphify-rs-0gc.27), without the
//! GitHub Actions `run:` bash edges (#5565), which are not ported.

use std::collections::BTreeMap;

use crate::extract::Result;
use crate::extract::tests::util::extract_bytes;

fn run(rel: &str, text: &str) -> Result {
    extract_bytes(rel, text.as_bytes())
}

fn labels(res: &Result) -> Vec<&str> {
    res.nodes.iter().map(|n| n.label.as_str()).collect()
}

fn by_label(res: &Result) -> BTreeMap<&str, &crate::model::Node> {
    res.nodes.iter().map(|n| (n.label.as_str(), n)).collect()
}

#[test]
fn yaml_and_yml_are_supported() {
    for ext in [".yaml", ".yml"] {
        assert!(crate::detect::SUPPORTED_EXTENSIONS.contains(&ext), "{ext}");
    }
}

#[test]
fn top_level_keys() {
    let res = run(
        "values.yaml",
        "replicaCount: 2\nimage:\n  tag: latest\nservice:\n  port: 80\n",
    );
    let got = labels(&res);
    for want in ["values.yaml", "replicaCount", "image", "service"] {
        assert!(got.contains(&want), "{want} in {got:?}");
    }
}

#[test]
fn nested_keys_are_contains_edges() {
    let res = run(
        "values.yaml",
        "image:\n  tag: latest\n  pullPolicy: Always\n",
    );
    let has = |s: &str, t: &str| {
        res.edges
            .iter()
            .any(|e| e.relation.as_str() == "contains" && e.source == s && e.target == t)
    };
    assert!(has("values_image", "values_image_tag"));
    assert!(has("values_image", "values_image_pullpolicy"));
    assert!(has("values_yaml", "values_image"));
}

#[test]
fn ids_are_stable_across_runs() {
    let a = run("values.yaml", "a: 1\nb:\n  c: 2\n");
    let b = run("values.yaml", "a: 1\nb:\n  c: 2\n");
    assert_eq!(a, b);
    assert_eq!(a.nodes.len(), 4);
}

#[test]
fn scalar_and_empty_documents_are_skipped() {
    for text in ["just-a-string\n", ""] {
        let res = run("scalar.yaml", text);
        assert!(res.nodes.is_empty() && res.edges.is_empty(), "{text:?}");
    }
}

#[test]
fn multi_document_stream_extracts_each_document() {
    let res = run(
        "manifests.yaml",
        "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: web\n---\n\
         apiVersion: v1\nkind: Service\nmetadata:\n  name: web-svc\n",
    );
    let got = labels(&res);
    assert!(got.contains(&"Deployment web"), "{got:?}");
    assert!(got.contains(&"Service web-svc"), "{got:?}");
}

#[test]
fn data_yaml_is_skipped() {
    for (rel, text) in [
        (
            "strings.yaml",
            "greeting: hello\nfarewell: goodbye\nthanks: cheers\n",
        ),
        (
            "api.yaml",
            "openapi: 3.0.0\npaths:\n  /x:\n    get:\n      responses:\n        '200':\n          description: ok\n",
        ),
        ("list.yaml", "- one\n- two\n- three\n"),
        (
            "schema.yaml",
            "$schema: http://json-schema.org/draft-07/schema#\n$id: x\nproperties:\n  a:\n    type: string\n",
        ),
    ] {
        assert!(run(rel, text).nodes.is_empty(), "{rel}");
    }
}

#[test]
fn ansible_play_list_is_config() {
    let res = run(
        "site.yml",
        "- hosts: all\n  tasks:\n    - name: x\n      debug: msg=hi\n",
    );
    let got = labels(&res);
    assert!(got.contains(&"hosts") && got.contains(&"tasks"), "{got:?}");
}

#[test]
fn python_tag_is_an_error_not_executed() {
    let res = run(
        "evil.yaml",
        "danger: !!python/object/apply:os.system ['touch /tmp/pwned']\n",
    );
    assert!(res.nodes.is_empty());
    let res = run(
        "template.yaml",
        "IsProd: !Equals [ !Ref Environment, prod ]\ndanger: !!python/object/apply:os.system ['x']\n",
    );
    assert!(res.nodes.is_empty());
}

#[test]
fn cloudformation_intrinsic_tags_do_not_fail_the_file() {
    let res = run(
        "template.yaml",
        "Conditions:\n  IsProd: !Equals [ !Ref Environment, prod ]\nResources:\n  ExampleFunction:\n    \
         Type: AWS::Serverless::Function\n    Properties:\n      Events:\n        ApiEvent:\n          \
         Properties:\n            Path: /api/example\n",
    );
    let got = labels(&res);
    for want in [
        "Conditions",
        "IsProd",
        "Resources",
        "ExampleFunction",
        "Events",
        "ApiEvent",
        "Path",
    ] {
        assert!(got.contains(&want), "{want} in {got:?}");
    }
}

#[test]
fn caps_bound_output() {
    let mut body = "root:\n".to_string();
    for i in 0..2000 {
        body += &format!("  k{i}: {i}\n");
    }
    let res = run("values.yaml", &body);
    assert_eq!(res.nodes.len(), 501); // file node + the pair cap of 500 (root is one of them)
    assert!(
        run("values.yaml", &"a: 1\n".repeat(300_000))
            .nodes
            .is_empty()
    ); // over 1 MiB
}

#[test]
fn depth_is_capped() {
    let mut body = String::new();
    for d in 0..10 {
        body += &format!("{}k{d}:\n", "  ".repeat(d));
    }
    let res = run("values.yaml", &body);
    // file node + keys at depth 0..=6
    assert_eq!(res.nodes.len(), 8, "{:?}", labels(&res));
}

#[test]
fn keys_carry_their_own_line() {
    let res = run(
        "values.yaml",
        "name: x\nimage:\n  repository: nginx\n\n  tag: '1.25'\nservice:\n  port: 80\n",
    );
    let lines: BTreeMap<&str, String> = res
        .nodes
        .iter()
        .map(|n| (n.label.as_str(), n.source_location.to_string()))
        .collect();
    let want: BTreeMap<&str, String> = [
        ("values.yaml", "L1"),
        ("name", "L1"),
        ("image", "L2"),
        ("repository", "L3"),
        ("tag", "L5"),
        ("service", "L6"),
        ("port", "L7"),
    ]
    .into_iter()
    .map(|(k, v)| (k, v.to_string()))
    .collect();
    assert_eq!(lines, want);
    let edge = |t: &str| {
        res.edges
            .iter()
            .find(|e| e.target == t)
            .map(|e| e.source_location.to_string())
    };
    assert_eq!(edge("values_image_tag").as_deref(), Some("L5"));
    assert_eq!(edge("values_service_port").as_deref(), Some("L7"));
}

#[test]
fn document_nodes_carry_their_line() {
    let res = run(
        "deploy.yaml",
        "kind: Deployment\nmetadata:\n  name: web\n---\nkind: Service\nmetadata:\n  name: web\n",
    );
    let n = by_label(&res);
    assert_eq!(n["Deployment web"].source_location, "L1");
    assert_eq!(n["Service web"].source_location, "L5");
}

#[test]
fn documents_with_one_label_keep_distinct_keys() {
    // D-173: upstream collapses the keys of two documents labelled alike into one node each.
    let res = run(
        "deploy.yaml",
        "kind: Service\nmetadata:\n  name: web\n---\nkind: Service\nmetadata:\n  name: web\n",
    );
    let metadata: Vec<_> = res.nodes.iter().filter(|n| n.label == "metadata").collect();
    assert_eq!(metadata.len(), 2, "{:?}", labels(&res));
    let name: Vec<_> = res.nodes.iter().filter(|n| n.label == "name").collect();
    assert_eq!(name.len(), 2, "{:?}", labels(&res));
}

#[test]
fn nested_keys_are_keyed_by_full_path() {
    // bead 0gc.27: Service web / Deployment web, each with its own metadata.name.
    let res = run(
        "k8s.yaml",
        "apiVersion: v1\nkind: Service\nmetadata:\n  name: web\n---\napiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: web\n",
    );
    let doc_labels = labels(&res);
    assert!(doc_labels.contains(&"Service web") && doc_labels.contains(&"Deployment web"));
    assert_eq!(res.nodes.iter().filter(|n| n.label == "name").count(), 2);
    // inside one document: same leaf key under two parents
    let res = run(
        "compose.yaml",
        "services:\n  web:\n    healthcheck:\n      test: a\n  db:\n    healthcheck:\n      test: b\n",
    );
    assert_eq!(res.nodes.iter().filter(|n| n.label == "test").count(), 2);
}

#[test]
fn github_workflow_on_key_keeps_its_spelling() {
    let res = run(
        ".github/workflows/ci.yml",
        "name: CI\non:\n  push:\n    branches: [main]\njobs:\n  build:\n    runs-on: ubuntu-latest\n",
    );
    let n = by_label(&res);
    assert!(!n.contains_key("True"));
    assert_eq!(n["on"].id, "github_workflows_ci_on");
    assert_eq!(n["on"].source_location, "L2");
    assert_eq!(n["push"].id, "github_workflows_ci_on_push");
    assert!(!res.nodes.iter().any(|n| n.id.ends_with("_ci_true")));
}

#[test]
fn on_key_counts_as_a_config_key_outside_github_workflows() {
    let res = run("pipeline-trigger.yml", "on: push\nretries: 3\n");
    let got = labels(&res);
    assert!(got.contains(&"on") && got.contains(&"retries"), "{got:?}");
}

#[test]
fn merge_keys_are_expanded_like_the_constructed_mapping() {
    let res = run(
        "docker-compose.yml",
        "x-base: &base\n  image: app\n  restart: always\nservices:\n  web:\n    <<: *base\n    restart: 'no'\n    ports: ['80:80']\n",
    );
    let web: BTreeMap<&str, &str> = res
        .nodes
        .iter()
        .filter_map(|n| {
            n.id.rsplit_once("_web_")
                .map(|(_, k)| (k, n.source_location.as_str()))
        })
        .collect();
    assert_eq!(
        web,
        BTreeMap::from([("image", "L2"), ("restart", "L7"), ("ports", "L8")])
    );
    assert!(!res.nodes.iter().any(|n| n.label.contains("<<")));
}

#[test]
fn merge_key_sequence_earlier_map_wins() {
    let res = run(
        "docker-compose.yml",
        "x-a: &a\n  common:\n    from_a: 1\nx-b: &b\n  common:\n    from_b: 2\nservices:\n  web:\n    <<: [*a, *b]\n",
    );
    let n = res
        .nodes
        .iter()
        .find(|n| n.id == "docker_compose_services_web_common")
        .expect("web common");
    assert_eq!(n.source_location, "L2");
}

/// Upstream routes `apm.yml`/`apm.yaml` to the package-manifest extractor before suffix dispatch
/// (extract.py:12534), so they never get YAML key nodes.
#[test]
fn apm_manifests_get_no_yaml_nodes() {
    for rel in ["apm.yml", "apm.yaml", "pkg/apm.yml"] {
        let res = run(rel, "name: p\nversion: 1.0.0\ndependencies:\n  - a\n");
        assert!(
            res.nodes.is_empty() && res.edges.is_empty(),
            "{rel}: {res:?}"
        );
    }
}
