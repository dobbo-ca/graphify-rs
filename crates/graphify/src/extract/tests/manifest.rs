//! graphify-go `internal/extract/manifest_test.go`, and the plan's added test
//! `poetry_deps_sorted_d002` (D-002: Go ranges the Poetry dependency map in random order and
//! keeps the first spelling of a package id; Rust takes the keys sorted). Go's
//! `IntrospectManifests(root)` walks `root` with `detect.CollectManifests`; Rust's
//! `introspect_manifests` takes that list, so each test passes the manifests it wrote.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::introspect_manifests;
use crate::extract::Result;
use crate::idutil::{make_id, salt_id};
use crate::model::{Node, Relation};
use crate::testutil::TempDir;

/// Go `writeManifestFile`.
pub(super) fn write_manifest_file(root: &TempDir, rel: &str, content: &str) {
    root.write(rel, content.as_bytes());
}

/// `introspect_manifests` over `files` (slash-relative, as `detect::collect_manifests` gives).
pub(super) fn introspect(root: &Path, files: &[&str]) -> Result {
    let files: Vec<String> = files.iter().map(|f| f.to_string()).collect();
    introspect_manifests(root, &files)
}

// assertPackageGraph runs IntrospectManifests over a root holding a single
// manifest and asserts it produced one canonical package node for module, one
// package node per dependency in deps, and a depends_on edge module->dep for each.
fn assert_package_graph(root: &Path, files: &[&str], module: &str, deps: &[&str]) {
    let res = introspect(root, files);

    let nodes_by_id: BTreeMap<&str, &Node> = res.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let want = 1 + deps.len();
    assert_eq!(
        res.nodes.len(),
        want,
        "nodes = {}, want {want}: {:?}",
        res.nodes.len(),
        res.nodes
    );

    let mod_id = make_id(&["pkg", module]);
    let Some(m) = nodes_by_id.get(mod_id.as_str()) else {
        panic!("missing module node {mod_id:?}; have {:?}", res.nodes);
    };
    assert!(
        m.file_type == "code" && m.is_package() && m.label == module,
        "module node = {m:?}, want a code package node label={module:?}"
    );

    let mut edges = BTreeSet::new();
    for e in &res.edges {
        assert_eq!(
            e.relation,
            Relation::DEPENDS_ON,
            "unexpected relation {:?} on edge {e:?}",
            e.relation.as_str()
        );
        edges.insert(format!("{}->{}", e.source, e.target));
    }
    assert_eq!(
        res.edges.len(),
        deps.len(),
        "edges = {}, want {}: {:?}",
        res.edges.len(),
        deps.len(),
        res.edges
    );
    for dep in deps {
        let dep_id = make_id(&["pkg", dep]);
        let Some(n) = nodes_by_id.get(dep_id.as_str()) else {
            panic!(
                "missing dependency node {dep_id:?} ({dep}); have {:?}",
                res.nodes
            );
        };
        assert!(
            n.file_type == "package" && n.label == *dep,
            "dependency node = {n:?}, want file_type=package label={dep:?}"
        );
        assert!(
            edges.contains(&format!("{mod_id}->{dep_id}")),
            "missing depends_on edge {mod_id}->{dep_id}; have {:?}",
            res.edges
        );
    }
}

#[test]
fn test_introspect_manifests_go_mod() {
    let root = TempDir::new();
    write_manifest_file(
        &root,
        "go.mod",
        concat!(
            "module github.com/example/app\n\ngo 1.21\n\n",
            "require (\n\tgithub.com/pkg/errors v0.9.1\n\tgolang.org/x/text v0.3.0 // indirect\n)\n"
        ),
    );
    assert_package_graph(
        root.path(),
        &["go.mod"],
        "github.com/example/app",
        &["github.com/pkg/errors", "golang.org/x/text"],
    );
}

#[test]
fn test_introspect_manifests_pyproject() {
    let root = TempDir::new();
    write_manifest_file(
        &root,
        "pyproject.toml",
        "[project]\nname = \"myproj\"\nversion = \"1.0.0\"\ndependencies = [\"requests>=2.0\", \"flask\"]\n",
    );
    assert_package_graph(
        root.path(),
        &["pyproject.toml"],
        "myproj",
        &["requests", "flask"],
    );
}

#[test]
fn test_introspect_manifests_pom() {
    let root = TempDir::new();
    // A default xmlns exercises the namespace-agnostic (local-name) matching.
    write_manifest_file(
        &root,
        "pom.xml",
        r#"<?xml version="1.0" encoding="UTF-8"?>
<project xmlns="http://maven.apache.org/POM/4.0.0">
  <groupId>com.example</groupId>
  <artifactId>myapp</artifactId>
  <version>1.0</version>
  <dependencies>
    <dependency>
      <groupId>org.apache.commons</groupId>
      <artifactId>commons-lang3</artifactId>
      <version>3.12.0</version>
    </dependency>
    <dependency>
      <groupId>com.google.guava</groupId>
      <artifactId>guava</artifactId>
      <version>31.0</version>
    </dependency>
  </dependencies>
</project>
"#,
    );
    assert_package_graph(
        root.path(),
        &["pom.xml"],
        "com.example:myapp",
        &["org.apache.commons:commons-lang3", "com.google.guava:guava"],
    );
}

#[test]
fn test_introspect_manifests_cargo() {
    let root = TempDir::new();
    // Registry deps in both forms (bare version, inline table) plus a
    // platform-conditional dep; dev-dependencies must not appear.
    write_manifest_file(
        &root,
        "Cargo.toml",
        r#"[package]
name = "mycrate"
version = "0.1.0"

[dependencies]
serde = "1.0"
tokio = { version = "1", features = ["full"] }

[target.'cfg(unix)'.dependencies]
nix = "0.27"

[dev-dependencies]
criterion = "0.5"
"#,
    );
    assert_package_graph(
        root.path(),
        &["Cargo.toml"],
        "mycrate",
        &["serde", "tokio", "nix"],
    );
}

// D-413 (#751): a name that two dependency tables give to two packages is written with none.
#[test]
fn test_introspect_manifests_cargo_one_name_for_two_packages() {
    let root = TempDir::new();
    write_manifest_file(
        &root,
        "Cargo.toml",
        r#"[package]
name = "app"

[dependencies]
kernel = { package = "my-core", version = "1" }
log = "1"

[dev-dependencies]
kernel = { package = "my-core", version = "1" }

[target.'cfg(unix)'.dependencies]
sys = { package = "plat-unix", version = "1" }
os = "1"

[target.'cfg(windows)'.dependencies]
sys = { package = "plat-windows", version = "1" }
os = { package = "win-os", version = "1" }
"#,
    );
    let mut got = introspect(root.path(), &["Cargo.toml"]).rs_mods;
    got.sort();
    let want = [
        ".R\tkernel\tmy_core\tCargo.toml",
        ".R\tos\t\tCargo.toml",
        ".R\tsys\t\tCargo.toml",
    ];
    assert_eq!(got, want);
}

#[test]
fn test_introspect_manifests_cargo_virtual_workspace() {
    let root = TempDir::new();
    write_manifest_file(&root, "Cargo.toml", "[workspace]\nmembers = [\"a\"]\n");
    let res = introspect(root.path(), &["Cargo.toml"]);
    assert!(
        res.nodes.is_empty() && res.edges.is_empty(),
        "virtual workspace root emitted {:?} / {:?}, want nothing",
        res.nodes,
        res.edges
    );
}

#[test]
fn test_introspect_manifests_pom_inherited_group_and_properties() {
    let root = TempDir::new();
    write_manifest_file(
        &root,
        "lib/pom.xml",
        r#"<project>
  <parent><groupId>com.example</groupId><artifactId>parent</artifactId><version>1</version></parent>
  <artifactId>lib</artifactId>
</project>"#,
    );
    write_manifest_file(
        &root,
        "app/pom.xml",
        r#"<project>
  <parent><groupId>com.example</groupId><artifactId>parent</artifactId><version>1</version></parent>
  <artifactId>app</artifactId>
  <properties><lib.group>com.example</lib.group></properties>
  <dependencies>
    <dependency><groupId>${project.groupId}</groupId><artifactId>lib</artifactId></dependency>
    <dependency><groupId>${lib.group}</groupId><artifactId>lib</artifactId></dependency>
    <dependency><groupId>${unknown}</groupId><artifactId>x</artifactId></dependency>
  </dependencies>
</project>"#,
    );
    // detect.CollectManifests lists them in sorted walk order.
    let res = introspect(root.path(), &["app/pom.xml", "lib/pom.xml"]);
    let app = make_id(&["pkg", "com.example:app"]);
    let lib = make_id(&["pkg", "com.example:lib"]);
    let found = res.edges.iter().any(|e| e.source == app && e.target == lib);
    assert!(found, "missing app->lib edge: {:?}", res.edges);
    for n in &res.nodes {
        assert!(
            !n.label.contains("${") || n.label == "${unknown}:x",
            "unresolved placeholder in {:?}",
            n.label
        );
    }
}

// Added (plan Task 16, D-002): Go ranges the [tool.poetry.dependencies] map (`manifest.go:279`)
// and keeps the first name that gives a package id (`manifest.go:88-99`), so of `Foo-Bar` and
// `foo_bar` (one id) Go labels the stub with either; Rust takes the sorted-first key.
#[test]
fn poetry_deps_sorted_d002() {
    let root = TempDir::new();
    write_manifest_file(
        &root,
        "pyproject.toml",
        concat!(
            "[tool.poetry]\nname = \"app\"\n\n",
            "[tool.poetry.dependencies]\npython = \"^3.11\"\nfoo_bar = \"1\"\nFoo-Bar = \"2\"\n"
        ),
    );
    let res = introspect(root.path(), &["pyproject.toml"]);
    let dep_id = make_id(&["pkg", "Foo-Bar"]);
    assert_eq!(dep_id, make_id(&["pkg", "foo_bar"]), "one package id");
    let stubs: Vec<&str> = res
        .nodes
        .iter()
        .filter(|n| n.id == dep_id)
        .map(|n| n.label.as_str())
        .collect();
    assert_eq!(stubs, ["Foo-Bar"], "stub label is the sorted-first key");
    assert_eq!(res.nodes.len(), 2, "app and one stub: {:?}", res.nodes);
    assert_eq!(res.edges.len(), 1, "one depends_on edge: {:?}", res.edges);
}

// graphify-rs-0gc.6 (D-042): only project and profile dependencies in the POM namespace count.
// Fixtures a93/pom and v105adv/pom of the parity-0107 work.
#[test]
fn pom_counts_only_project_and_profile_dependencies_d042() {
    let root = TempDir::new();
    write_manifest_file(
        &root,
        "pom.xml",
        r#"<project xmlns="http://maven.apache.org/POM/4.0.0">
  <groupId>com.ex</groupId><artifactId>app</artifactId>
  <dependencyManagement><dependencies>
    <dependency><groupId>org.managed</groupId><artifactId>pinned</artifactId></dependency>
  </dependencies></dependencyManagement>
  <dependencies>
    <dependency><groupId>org.real</groupId><artifactId>used</artifactId></dependency>
  </dependencies>
  <profiles><profile><id>p</id><dependencies>
    <dependency><groupId>org.prof</groupId><artifactId>prof</artifactId></dependency>
  </dependencies></profile></profiles>
  <build><plugins><plugin><groupId>org.plug</groupId><artifactId>plug</artifactId>
    <dependencies><dependency><groupId>org.plugdep</groupId><artifactId>plugdep</artifactId></dependency></dependencies>
  </plugin></plugins></build>
</project>"#,
    );
    assert_package_graph(
        root.path(),
        &["pom.xml"],
        "com.ex:app",
        &["org.real:used", "org.prof:prof"],
    );
}

#[test]
fn pom_skips_foreign_namespace_elements_d042() {
    let root = TempDir::new();
    write_manifest_file(
        &root,
        "pom.xml",
        r#"<m:project xmlns:m="http://maven.apache.org/POM/4.0.0" xmlns:x="urn:other">
  <m:parent><m:groupId>com.acme</m:groupId><m:artifactId>parent</m:artifactId><m:version>1.2</m:version></m:parent>
  <m:artifactId>app</m:artifactId>
  <m:properties><m:core.name>core</m:core.name></m:properties>
  <m:dependencies><m:dependency>
    <m:groupId>${project.groupId}</m:groupId><m:artifactId>${core.name}</m:artifactId>
  </m:dependency><x:dependency>
    <x:groupId>other</x:groupId><x:artifactId>foreign</x:artifactId>
  </x:dependency></m:dependencies>
  <m:profiles><m:profile><m:dependencies><m:dependency>
    <m:groupId>com.acme</m:groupId><m:artifactId>profile</m:artifactId>
  </m:dependency></m:dependencies></m:profile></m:profiles>
  <m:dependencyManagement><m:dependencies><m:dependency>
    <m:groupId>com.acme</m:groupId><m:artifactId>managed</m:artifactId>
  </m:dependency></m:dependencies></m:dependencyManagement>
</m:project>"#,
    );
    assert_package_graph(
        root.path(),
        &["pom.xml"],
        "com.acme:app",
        &["com.acme:core", "com.acme:profile"],
    );
}

/// Upstream `test_apm_parses_name_and_deps` (D-173: `apm.yml` is a package manifest).
#[test]
fn apm_list_deps() {
    for name in ["apm.yml", "apm.yaml"] {
        let root = TempDir::new();
        write_manifest_file(
            &root,
            name,
            "name: my-pkg\nversion: 1.2.3\ndependencies:\n  - dep-a\n  - dep-b\n",
        );
        assert_package_graph(root.path(), &[name], "my-pkg", &["dep-a", "dep-b"]);
    }
}

/// `dependencies` as a name map, and a list of one-key maps (upstream `_coerce_deps`).
#[test]
fn apm_map_and_nested_deps() {
    let root = TempDir::new();
    write_manifest_file(&root, "apm.yml", "name: m\ndependencies:\n  x: 1\n  y: 2\n");
    assert_package_graph(root.path(), &["apm.yml"], "m", &["x", "y"]);
    let root = TempDir::new();
    write_manifest_file(
        &root,
        "apm.yml",
        "name: m\ndependencies:\n  - x: 1\n  - y\n",
    );
    assert_package_graph(root.path(), &["apm.yml"], "m", &["x", "y"]);
}

/// An unquoted numeric `version` is kept, as upstream.
#[test]
fn apm_numeric_version() {
    let root = TempDir::new();
    write_manifest_file(&root, "apm.yml", "name: m\nversion: 1.0\n");
    let res = introspect(root.path(), &["apm.yml"]);
    assert_eq!(res.nodes[0].attributes.get("version"), Some("1.0"));
}

/// D-522: two manifests of one package name both keep their node and dependencies. A dependency
/// on the name binds to the holder at its Cargo `path`, else to the last one by path.
#[test]
fn shared_package_name_keeps_every_manifest() {
    let root = TempDir::new();
    for (rel, content) in [
        (
            "Cargo.toml",
            "[package]\nname = \"demo\"\n[dependencies]\nserde = \"1\"\n",
        ),
        (
            "pyproject.toml",
            "[project]\nname = \"demo\"\ndependencies = [\"numpy\"]\n",
        ),
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\n[dependencies]\ndemo = \"1\"\n",
        ),
        ("apm.yml", "name: tool\ndependencies: [demo]\n"),
        // an empty `path` in one table does not conflict with the other's
        (
            "lib/Cargo.toml",
            "[package]\nname = \"lib\"\n[dependencies]\ndemo = { path = \"..\" }\n\
             [dev-dependencies]\ndemo = \"1\"\n",
        ),
    ] {
        write_manifest_file(&root, rel, content);
    }
    let res = introspect(
        root.path(),
        &[
            "Cargo.toml",
            "pyproject.toml",
            "app/Cargo.toml",
            "apm.yml",
            "lib/Cargo.toml",
        ],
    );

    let cargo = salt_id("pkg_demo", "Cargo.toml");
    let python = salt_id("pkg_demo", "pyproject.toml");
    let ids: BTreeSet<&str> = res.nodes.iter().map(|n| n.id.as_str()).collect();
    let want = [
        &cargo,
        &python,
        "pkg_app",
        "pkg_tool",
        "pkg_lib",
        "pkg_serde",
        "pkg_numpy",
    ];
    assert_eq!(ids, BTreeSet::from(want));
    let edges: BTreeSet<(&str, &str)> = res
        .edges
        .iter()
        .map(|e| (e.source.as_str(), e.target.as_str()))
        .collect();
    assert_eq!(
        edges,
        BTreeSet::from([
            (cargo.as_str(), "pkg_serde"),
            (python.as_str(), "pkg_numpy"),
            ("pkg_app", python.as_str()),
            ("pkg_tool", python.as_str()),
            ("pkg_lib", cargo.as_str()),
        ])
    );
}

/// #977: upstream lowercases a manifest name.
#[test]
fn manifest_name_in_any_case() {
    let root = TempDir::new();
    write_manifest_file(&root, "PyProject.toml", "[project]\nname = \"myproj\"\n");
    assert_package_graph(root.path(), &["PyProject.toml"], "myproj", &[]);
}

/// A value can name one property many times, and the property can be long.
#[test]
fn pom_repeated_property_is_bounded() {
    let root = TempDir::new();
    root.write(
        "pom.xml",
        format!(
            "<project><properties><p>{}</p></properties><artifactId>a</artifactId><dependencies>\
             <dependency><artifactId>{}</artifactId></dependency></dependencies></project>",
            "x".repeat(1000),
            "${p}".repeat(1000)
        )
        .as_bytes(),
    );
    let res = introspect(root.path(), &["pom.xml"]);
    let want = format!("{}{}", "x".repeat(1000), "${p}".repeat(999));
    assert!(res.nodes.iter().any(|n| n.label == want));
}

/// Each element kept a copy of the namespace: 310 KB took many gigabytes.
#[test]
fn pom_elements_of_a_long_namespace() {
    let root = TempDir::new();
    root.write(
        "pom.xml",
        format!(
            "<project xmlns=\"{}\"><artifactId>a</artifactId>{}</project>",
            "x".repeat(150_000),
            "<b/>".repeat(40_000)
        )
        .as_bytes(),
    );
    let res = introspect(root.path(), &["pom.xml"]);
    assert!(res.nodes.iter().any(|n| n.label == "a"));
}
