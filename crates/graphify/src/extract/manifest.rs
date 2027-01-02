//! Port of `manifest.go`: the package-manifest pass (`pyproject.toml`, `Cargo.toml`, `go.mod`,
//! `pom.xml`, plus D-173 `apm.yml`; D-240 reads the JS workspaces). Filled by graphify-rs-ihc.17.

use crate::fasthash::HashSet;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

use gostd::regexp::Regexp;
use gostd::strings::trim_space;
use gostd::toml::{self, Table, Value};
use gostd::xml::Element;

use super::extract::Result;
use crate::idutil::{make_id, salt_id};
use crate::model::{Confidence, Edge, Node, Relation, file_of, line};

/// Go `manifestInfo`: one parsed manifest.
struct ManifestInfo {
    pkg_id: String,
    name: String,
    rel: String,
    eco: &'static str,
    /// "" when the manifest states none.
    version: String,
    deps: Vec<String>,
}

/// Go `manifestEcosystems`.
fn manifest_ecosystem(base: &str) -> Option<&'static str> {
    // Upstream lowercases the name.
    Some(match base.to_ascii_lowercase().as_str() {
        "pyproject.toml" => "python",
        "cargo.toml" => "cargo",
        "go.mod" => "go",
        "pom.xml" => "maven",
        // D-173: not in Go (no YAML parser there); upstream's `apm.yml` manifest.
        "apm.yml" | "apm.yaml" => "apm",
        _ => return None,
    })
}

/// Go `extract.IntrospectManifests`: one package node per manifest (keyed by package name; D-420:
/// upstream's `code` node with `type`, `ecosystem` and `version` in `attributes`), a
/// stub `package` node per external dependency, and `depends_on` edges. `files` are the manifests
/// under `root` as `detect::collect_manifests` lists them (Go calls it here; the caller passes
/// the list, so this pass has no error). A malformed or nameless manifest is skipped. D-522: two or
/// more manifests with one package id each take a salted id.
pub fn introspect_manifests(root: &Path, files: &[String]) -> Result {
    let mut files = files.to_vec();
    files.sort();

    let cargo: BTreeMap<&String, Table> = files
        .iter()
        .filter(|f| gostd::filepath::base(f).eq_ignore_ascii_case("Cargo.toml"))
        .filter_map(|f| {
            let src = std::fs::read(root.join(f)).ok()?;
            Some((f, toml::decode(&src).ok()?))
        })
        .collect();
    let workspaces: Workspaces = cargo
        .iter()
        .filter_map(|(f, data)| Some((gostd::filepath::dir(f), as_table(data.get("workspace"))?)))
        .collect();

    // Pass 1: parse each manifest, grouped by canonical package id.
    let mut modules: BTreeMap<String, Vec<ManifestInfo>> = BTreeMap::new();
    let mut go_mods: BTreeMap<String, String> = BTreeMap::new();
    let mut libs = Vec::new();
    let mut read = Vec::new();
    for rel in &files {
        let Some(eco) = manifest_ecosystem(&gostd::filepath::base(rel)) else {
            continue;
        };
        let Some((name, deps, version)) = parse_manifest(eco, &root.join(rel)) else {
            continue;
        };
        read.push(rel.clone());
        if name.is_empty() {
            continue;
        }
        let id = make_id(&["pkg", &name]);
        if eco == "cargo"
            && let Some(data) = cargo.get(rel)
        {
            libs.extend(cargo_layout(data, rel, &workspaces));
        }
        if eco == "go" {
            go_mods.insert(gostd::filepath::dir(rel), name.clone());
        }
        modules.entry(id.clone()).or_default().push(ManifestInfo {
            pkg_id: id,
            name,
            rel: rel.clone(),
            eco,
            version,
            deps,
        });
    }
    // D-522: upstream salts each holder of a shared id by its path, so none is lost.
    for holders in modules.values_mut().filter(|h| h.len() > 1) {
        for m in holders {
            m.pkg_id = salt_id(&m.pkg_id, &m.rel);
        }
    }

    let mut res = Result {
        manifests_read: read,
        go_mods,
        rs_mods: libs,
        js_workspaces: super::jsworkspace::members(root, &files),
        ..Result::default()
    };
    // Module nodes first, then dependency stubs, for a deterministic node order.
    for m in modules.values().flatten() {
        let mut n = stub_node(&m.pkg_id, &m.name, &m.rel);
        n.file_type = "code".into();
        for (k, v) in [
            ("type", "package"),
            ("ecosystem", m.eco),
            ("version", &m.version),
        ] {
            if !v.is_empty() {
                n.attributes.insert(k, v);
            }
        }
        res.nodes.push(n);
    }
    let mut stubbed: HashSet<String> = HashSet::default(); // external dep ids already emitted
    for m in modules.values().flatten() {
        let own_id = make_id(&["pkg", &m.name]);
        let mut dep_names: Vec<&str> = Vec::with_capacity(m.deps.len());
        let mut seen: HashSet<String> = HashSet::default();
        for dep in &m.deps {
            if dep.is_empty() {
                continue;
            }
            let dep_id = make_id(&["pkg", dep]);
            if dep_id == own_id || !seen.insert(dep_id) {
                continue;
            }
            dep_names.push(dep);
        }
        dep_names.sort();
        for dep in dep_names {
            let dep_id = make_id(&["pkg", dep]);
            let target = match modules.get(&dep_id).map(Vec::as_slice) {
                None => {
                    if stubbed.insert(dep_id.clone()) {
                        res.nodes.push(stub_node(&dep_id, dep, &m.rel));
                    }
                    dep_id
                }
                // D-522: the holder at the dependency's Cargo `path`, else the last one, the node
                // that was kept when a name had one.
                Some(holders) => {
                    let at = format!(".Q\t{}\t", dep.replace('-', "_"));
                    let path_dir = res.rs_mods.iter().find_map(|l| {
                        let (dir, rel) = l.strip_prefix(&at)?.split_once('\t')?;
                        (rel == m.rel).then_some(dir)
                    });
                    // Only the file name may differ in case: `a/Foo` is not `a/foo`.
                    let named = path_dir.and_then(|dir| {
                        holders.iter().find(|h| {
                            let base = gostd::filepath::base(&h.rel);
                            base.eq_ignore_ascii_case("Cargo.toml")
                                && gostd::filepath::join(&[dir, &base]) == h.rel
                        })
                    });
                    named.unwrap_or(&holders[holders.len() - 1]).pkg_id.clone()
                }
            };
            res.edges.push(Edge {
                source: (&m.pkg_id).into(),
                target: target.into(),
                relation: Relation::DEPENDS_ON,
                confidence: Confidence::EXTRACTED,
                weight: 1.0,
                source_file: file_of(&m.rel),
                source_location: line(1),
                context: "dependency",
                ..Edge::default()
            });
        }
    }
    res
}

/// A dependency stub: a `package` node anchored to line 1 of `rel`.
fn stub_node(id: &str, label: &str, rel: &str) -> Node {
    Node {
        id: id.into(),
        label: label.into(),
        file_type: "package".into(),
        source_file: rel.into(),
        source_location: "L1".into(),
        ..Node::default()
    }
}

/// Name, dependency names, version.
type Parsed = (String, Vec<String>, String);

/// Go `parseManifest`: the package name and dependency names; `None` for a read or parse
/// failure, an empty name for a manifest that states none. The third value is the version, ""
/// for none.
fn parse_manifest(eco: &str, path: &Path) -> Option<Parsed> {
    let src = std::fs::read(path).ok()?;
    Some(match eco {
        // upstream reads no version from `go.mod`
        "go" => {
            let (name, deps) = parse_go_mod(&super::builder::go_text(&src));
            (name, deps, String::new())
        }
        "python" => parse_pyproject(&toml::decode(&src).ok()?),
        "cargo" => parse_cargo(&toml::decode(&src).ok()?),
        "apm" => parse_apm(&src)?,
        _ => parse_pom(&src)?,
    })
}

/// Upstream `_parse_apm`: `name` and the `dependencies` list or map (`_coerce_deps`); a file that
/// is not a YAML map gives an empty name.
fn parse_apm(src: &[u8]) -> Option<Parsed> {
    let text = std::str::from_utf8(src).ok()?;
    let Ok(yaml_rs::Value::Map(map)) = yaml_rs::load(text) else {
        return None;
    };
    let get = |key: &str| {
        map.iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v)
    };
    let name = get("name").and_then(yaml_rs::Value::as_str).unwrap_or("");
    let key_of = |v: &yaml_rs::Value| v.as_str().unwrap_or("").to_string();
    let deps = match get("dependencies") {
        Some(yaml_rs::Value::Map(m)) => m.iter().map(|(k, _)| key_of(k)).collect(),
        Some(yaml_rs::Value::Seq(items)) => items
            .iter()
            .filter_map(|it| match it {
                yaml_rs::Value::Str(s) => Some(s.clone()),
                yaml_rs::Value::Map(m) => m.first().map(|(k, _)| key_of(k)),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    // Upstream keeps any scalar: `version: 1.0` is a float to YAML.
    let version = match get("version") {
        Some(yaml_rs::Value::Str(s)) => s.clone(),
        Some(yaml_rs::Value::Int(i)) => i.to_string(),
        Some(yaml_rs::Value::Float(f)) if f.fract() == 0.0 => format!("{f:.1}"),
        Some(yaml_rs::Value::Float(f)) => f.to_string(),
        _ => String::new(),
    };
    Some((name.to_string(), deps, version))
}

static GO_MODULE_RE: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r"^module\s+(\S+)"));
static GO_REQUIRE_OPEN: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r"^require\s*\("));
static GO_BLOCK_DEP_RE: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r"^(\S+)\s+v\S+"));
static GO_REQ_LINE_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"^require\s+(\S+)\s+v\S+"));

/// Go `parseGoMod`: the module path and the `require` directives, single-line or block.
fn parse_go_mod(text: &str) -> (String, Vec<String>) {
    let mut name = String::new();
    let mut deps = Vec::new();
    let mut in_block = false;
    for l in text.split('\n') {
        let s = trim_space(l);
        if name.is_empty()
            && let Some(m) = GO_MODULE_RE.find_string_submatch(s)
        {
            name = m[1].unwrap_or("").to_string();
            continue;
        }
        if GO_REQUIRE_OPEN.match_string(s) {
            in_block = true;
            continue;
        }
        if in_block {
            if s.starts_with(')') {
                in_block = false;
                continue;
            }
            if let Some(m) = GO_BLOCK_DEP_RE.find_string_submatch(s) {
                deps.push(m[1].unwrap_or("").to_string());
            }
        } else if let Some(m) = GO_REQ_LINE_RE.find_string_submatch(s) {
            deps.push(m[1].unwrap_or("").to_string());
        }
    }
    (name, deps)
}

/// Go `v.(map[string]any)` on an optional value.
pub(super) fn as_table(v: Option<&Value>) -> Option<&Table> {
    match v {
        Some(Value::Table(t)) => Some(t),
        _ => None,
    }
}

/// Go `v.(string)` on an optional value, "" when it is not a string.
fn as_str(v: Option<&Value>) -> &str {
    match v {
        Some(Value::String(s)) => s,
        _ => "",
    }
}

/// Go `parseCargo`: `[package].name` and the runtime dependency names of `[dependencies]` and
/// every `[target.<cfg>.dependencies]` (cfgs sorted). A virtual workspace root has no name.
fn parse_cargo(data: &Table) -> Parsed {
    let pkg = as_table(data.get("package"));
    let name = as_str(pkg.and_then(|p| p.get("name")));
    if name.is_empty() {
        return Parsed::default();
    }
    let mut deps = cargo_dep_names(data.get("dependencies"));
    if let Some(targets) = as_table(data.get("target")) {
        for t in targets.values() {
            if let Value::Table(t) = t {
                deps.extend(cargo_dep_names(t.get("dependencies")));
            }
        }
    }
    // `version.workspace = true` is a table: no version, as upstream
    let version = as_str(pkg.and_then(|p| p.get("version")));
    (name.to_string(), deps, version.to_string())
}

/// The directory of each Cargo workspace root to its `[workspace]`.
type Workspaces<'a> = BTreeMap<String, &'a Table>;

/// The `[workspace.dependencies]` entry `name` of the workspace that the manifest in `dir`
/// belongs to, the nearest at or above it, and the directory of that workspace.
fn workspace_dep<'a>(
    dir: &str,
    name: &str,
    workspaces: &Workspaces<'a>,
) -> Option<(String, &'a Value)> {
    let mut at = dir.to_string();
    loop {
        if let Some(ws) = workspaces.get(&at) {
            return Some((at, as_table(ws.get("dependencies"))?.get(name)?));
        }
        let up = gostd::filepath::dir(&at);
        if up == at {
            return None;
        }
        at = up;
    }
}

/// What a `use` needs to know of a Cargo manifest, as [`Result::rs_mods`] lines: `.L`, the
/// `[lib] name` when it is not the package name; `.B`, a `[lib] path`; `.R`, each dependency
/// under another name than its package (`kernel = { package = "my-core" }`), with no package when
/// its tables give the name two of them (`[target.*]`); `.Q` (D-522), the directory of each
/// dependency with a `path`, with none when two of its tables give different ones. A dependency
/// with `workspace = true` is the one of its `[workspace.dependencies]` (#904).
fn cargo_layout(data: &Table, rel: &str, workspaces: &Workspaces) -> Vec<String> {
    let mut out = Vec::new();
    let lib = as_table(data.get("lib"));
    for (tag, key) in [(".L", "name"), (".B", "path")] {
        let v = as_str(lib.and_then(|l| l.get(key)));
        if !v.is_empty() {
            out.push(format!("{tag}\t{v}\t{rel}"));
        }
    }
    let targets = as_table(data.get("target"))
        .into_iter()
        .flat_map(|t| t.values())
        .filter_map(|t| as_table(Some(t)));
    let mut deps: BTreeMap<String, String> = BTreeMap::new();
    let mut paths: BTreeMap<String, String> = BTreeMap::new();
    for table in std::iter::once(data).chain(targets) {
        for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
            for (name, dep) in as_table(table.get(kind)).into_iter().flatten() {
                let mut dep = as_table(Some(dep));
                let mut base = gostd::filepath::dir(rel);
                if dep.is_some_and(|d| d.get("workspace") == Some(&Value::Bool(true))) {
                    match workspace_dep(&base, name, workspaces) {
                        Some((dir, of)) => (base, dep) = (dir, as_table(Some(of))),
                        None => dep = None,
                    }
                }
                let name = name.replace('-', "_");
                let dir = match as_str(dep.and_then(|d| d.get("path"))) {
                    "" => String::new(),
                    p => gostd::filepath::join(&[&base, p]),
                };
                if !dir.is_empty() {
                    let at = paths.entry(name.clone()).or_insert_with(|| dir.clone());
                    if *at != dir {
                        at.clear();
                    }
                }
                let package = as_str(dep.and_then(|d| d.get("package")));
                let package = match package {
                    "" => name.clone(),
                    p => p.replace('-', "_"),
                };
                let at = deps.entry(name).or_insert_with(|| package.clone());
                if *at != package {
                    at.clear();
                }
            }
        }
    }
    let renamed = deps.iter().filter(|(name, package)| name != package);
    out.extend(renamed.map(|(n, p)| format!(".R\t{n}\t{p}\t{rel}")));
    let pathed = paths.iter().filter(|(_, dir)| !dir.is_empty());
    out.extend(pathed.map(|(n, d)| format!(".Q\t{n}\t{d}\t{rel}")));
    out
}

/// Go `cargoDepNames`: the keys of a dependency table, sorted; nothing for a non-table.
fn cargo_dep_names(value: Option<&Value>) -> Vec<String> {
    as_table(value)
        .map(|t| t.keys().cloned().collect())
        .unwrap_or_default()
}

static PEP508_SPLIT_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"[\s<>=!~;\[\(]"));

/// Go `pep508Name`: the bare distribution name of a PEP 508 requirement.
fn pep508_name(spec: &str) -> &str {
    let s = trim_space(spec);
    match PEP508_SPLIT_RE.find_string_index(s) {
        Some((start, _)) => &s[..start],
        None => s,
    }
}

/// Go `parsePyproject`: the name and dependency names of PEP 621 `[project]` or Poetry
/// `[tool.poetry]`.
fn parse_pyproject(data: &Table) -> Parsed {
    let proj = as_table(data.get("project"));
    let poetry = as_table(as_table(data.get("tool")).and_then(|t| t.get("poetry")));
    let mut name = as_str(proj.and_then(|p| p.get("name")));
    if name.is_empty() {
        name = as_str(poetry.and_then(|p| p.get("name")));
    }
    if name.is_empty() {
        return Parsed::default();
    }
    let mut version = as_str(proj.and_then(|p| p.get("version")));
    if version.is_empty() {
        version = as_str(poetry.and_then(|p| p.get("version")));
    }
    let mut deps = Vec::new();
    if let Some(Value::Array(arr)) = proj.and_then(|p| p.get("dependencies")) {
        for d in arr {
            if let Value::String(s) = d {
                let n = pep508_name(s);
                if !n.is_empty() {
                    deps.push(n.to_string());
                }
            }
        }
    }
    // Go ranges this map (`manifest.go:279`, random order); the keys are sorted here (D-002).
    if let Some(pdeps) = as_table(poetry.and_then(|p| p.get("dependencies"))) {
        for dep in pdeps.keys() {
            if gostd::strings::to_lower(dep) != "python" {
                deps.push(dep.clone());
            }
        }
    }
    (name.to_string(), deps, version.to_string())
}

/// Go `xmlElem.childText`: the trimmed text of the first child named `local`, else "".
fn child_text<'a>(e: &'a Element, local: &str) -> &'a str {
    e.children
        .iter()
        .find(|c| c.name.local == local && c.name.space == e.name.space)
        .map_or("", |c| trim_space(&c.chardata))
}

static POM_PLACEHOLDER: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r"\$\{([^}]+)\}"));
/// The most bytes that the properties of one value give it: no Maven coordinate is that long, and
/// a value can name one property many times. A property past it stays as written.
const MAX_POM_PROPERTIES: usize = 1024;

/// Go `parsePom`: `groupId:artifactId` (or the bare artifactId) and the coordinates of every
/// `project/dependencies/dependency` and `project/profiles/profile/dependencies/dependency` in
/// the root's namespace, `${...}` properties resolved.
fn parse_pom(text: &[u8]) -> Option<Parsed> {
    let root = gostd::xml::unmarshal_element(text).ok()?;
    let aid = child_text(&root, "artifactId");
    if aid.is_empty() {
        return Some(Parsed::default());
    }
    let mut parent: Option<&Element> = None;
    let mut props: BTreeMap<String, String> = BTreeMap::new();
    for c in root
        .children
        .iter()
        .filter(|c| c.name.space == root.name.space)
    {
        match c.name.local.as_str() {
            "parent" => parent = Some(c),
            "properties" => {
                for p in c
                    .children
                    .iter()
                    .filter(|p| p.name.space == root.name.space)
                {
                    let v = trim_space(&p.chardata);
                    if !v.is_empty() {
                        props.insert(p.name.local.clone(), v.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    let parent_text = |local: &str| parent.map_or("", |p| child_text(p, local));
    let mut gid = child_text(&root, "groupId");
    if gid.is_empty() {
        gid = parent_text("groupId");
    }
    for (k, v) in [
        ("project.groupId", gid),
        ("project.artifactId", aid),
        ("project.version", child_text(&root, "version")),
        ("project.parent.groupId", parent_text("groupId")),
        ("project.parent.version", parent_text("version")),
    ] {
        if !v.is_empty() && !props.contains_key(k) {
            props.insert(k.to_string(), v.to_string());
        }
    }
    let resolve = |s: &str| {
        let mut left = MAX_POM_PROPERTIES;
        POM_PLACEHOLDER.replace_all_string_func(s, |m| match props.get(&m[2..m.len() - 1]) {
            Some(v) if v.len() <= left => {
                left -= v.len();
                v.clone()
            }
            _ => m.to_string(),
        })
    };
    let gid = resolve(gid);
    let mut version = child_text(&root, "version");
    if version.is_empty() {
        version = parent_text("version");
    }
    let version = resolve(version);
    let name = if gid.is_empty() {
        aid.to_string()
    } else {
        format!("{gid}:{aid}")
    };
    // Only `project/dependencies` and `project/profiles/profile/dependencies` (upstream
    // `_parse_pom`); not dependencyManagement, plugin dependencies or foreign-namespace elements.
    fn sub<'a>(e: &'a Element, local: &str) -> Vec<&'a Element> {
        e.children
            .iter()
            .filter(|c| c.name.local == local && c.name.space == e.name.space)
            .collect()
    }
    let mut scopes = vec![&root];
    for profiles in sub(&root, "profiles") {
        scopes.extend(sub(profiles, "profile"));
    }
    let mut deps = Vec::new();
    for scope in scopes {
        for ds in sub(scope, "dependencies") {
            for c in sub(ds, "dependency") {
                let da = resolve(child_text(c, "artifactId"));
                if da.is_empty() {
                    continue;
                }
                let dg = resolve(child_text(c, "groupId"));
                if dg.is_empty() {
                    deps.push(da);
                } else {
                    deps.push(format!("{dg}:{da}"));
                }
            }
        }
    }
    Some((name, deps, version))
}

#[cfg(test)]
#[path = "tests/manifest.rs"]
mod manifest_tests;

#[cfg(test)]
#[path = "tests/upstream_manifest_ingest.rs"]
mod upstream_manifest_ingest_tests;
