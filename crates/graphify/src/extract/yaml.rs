//! Port of upstream 0.9.126 `extractors/yaml_config.py` (D-173): `.yaml` and `.yml` config and
//! manifest files become a file node plus `contains` edges to their keys, read from the composed
//! node tree (keys as written, each with its own line, `<<` merges expanded). A multi-document
//! stream gets one node per document (`Kind name` for a k8s object). Data YAML (a data array, an
//! OpenAPI spec, a JSON Schema, a flat key/value bundle) and a malformed, oversized or scalar file
//! give an empty result, like `extract_json`.
//!
//! The `run:` steps of a GitHub Actions workflow or composite action that a bash shell runs are
//! read as bash (upstream #5565): the workflow file gets the edges to the scripts they run or
//! `source`. Nothing is read from disk, so a target that is not in the corpus gives no edge.

use crate::fasthash::{HashMap, HashSet};
use gostd::strings::{fields, trim_space};
use std::rc::Rc;

use yaml_rs::{Node, Value};

use super::bash::extract_bash_with;
use super::extract::Result;
use crate::idutil::{make_id, normalize_id};
use crate::model::{Confidence, Edge, Loc, file_of, line, rel as model_rel};
use crate::security::sanitize_label;

/// Upstream `_YAML_MAX_BYTES`, `_MAX_PAIRS`, `_MAX_DEPTH`.
const YAML_MAX_BYTES: usize = 1 << 20;
const MAX_PAIRS: usize = 500;
const MAX_DEPTH: usize = 6;

/// Upstream `_CONFIG_YAML_NAMES`: config and manifest basenames, matched lowercased.
const CONFIG_YAML_NAMES: &[&str] = &[
    "values.yaml",
    "values.yml",
    "chart.yaml",
    "chart.yml",
    "docker-compose.yaml",
    "docker-compose.yml",
    "compose.yaml",
    "compose.yml",
    "kustomization.yaml",
    "kustomization.yml",
    "skaffold.yaml",
    "skaffold.yml",
    "serverless.yaml",
    "serverless.yml",
    "mkdocs.yaml",
    "mkdocs.yml",
    ".gitlab-ci.yml",
    ".gitlab-ci.yaml",
    ".pre-commit-config.yaml",
    "cloudbuild.yaml",
    "cloudbuild.yml",
    "pubspec.yaml",
    "environment.yml",
    "action.yml",
    "action.yaml",
    "catalog-info.yaml",
    ".travis.yml",
    "appveyor.yml",
    "azure-pipelines.yml",
];

/// Upstream `_CONFIG_YAML_KEYS`: top-level keys that signal a config or manifest.
const CONFIG_YAML_KEYS: &[&str] = &[
    "apiversion",
    "kind",
    "metadata",
    "spec",
    "services",
    "volumes",
    "networks",
    "jobs",
    "steps",
    "stages",
    "on",
    "workflows",
    "pipeline",
    "hosts",
    "tasks",
    "roles",
    "name",
    "version",
    "dependencies",
    "scripts",
    "resources",
    "provider",
    "functions",
];

/// One mapping pair: key text, key node, value node.
type KeyPair = (String, Rc<Node>, Rc<Node>);

/// Upstream `_mapping_pairs`: the pairs of the constructed dict, in its order. Keys come back as
/// written with their own line; `<<` merges are expanded first; a repeated key keeps its first
/// position and takes the last value and line. A non-scalar key is skipped.
fn mapping_pairs(node: &Node) -> Vec<KeyPair> {
    let Ok(flat) = node.flatten_mapping() else {
        return Vec::new();
    };
    let mut pairs: Vec<KeyPair> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::default();
    for (k, v) in flat {
        let Some(text) = k.as_scalar().map(str::to_string) else {
            continue;
        };
        match at.get(&text) {
            Some(&i) => pairs[i] = (text, k, v),
            None => {
                at.insert(text.clone(), pairs.len());
                pairs.push((text, k, v));
            }
        }
    }
    pairs
}

/// Upstream `_is_config_yaml`. `keys` are the top-level keys as written, lowercased (`None` when
/// the document is not a mapping node).
fn is_config_yaml(rel: &str, data: &Value, keys: Option<&HashSet<String>>) -> bool {
    let rel = gostd::strings::to_lower(rel);
    let name = rel.rsplit('/').next().unwrap_or(&rel);
    if CONFIG_YAML_NAMES.contains(&name) {
        return true;
    }
    if format!("/{rel}").contains("/.github/workflows/") {
        return true;
    }
    if let Value::Seq(items) = data {
        // A top-level sequence is config only when it is an ansible-style list of plays.
        return items.iter().any(|item| {
            item.as_map().is_some_and(|m| {
                m.iter().any(|(k, _)| {
                    k.as_str().is_some_and(|k| {
                        ["hosts", "tasks", "roles"].contains(&gostd::strings::to_lower(k).as_str())
                    })
                })
            })
        });
    }
    let Value::Map(map) = data else {
        return false;
    };
    let Some(keys) = keys else {
        return false;
    };
    let has = |k: &str| keys.contains(k);
    if (has("openapi") || has("swagger")) && has("paths") {
        return false;
    }
    if has("$schema") && (has("$defs") || has("definitions") || has("$id")) {
        return false;
    }
    if CONFIG_YAML_KEYS.iter().any(|k| has(k)) {
        return true;
    }
    // A mapping with a nested value is config-like; a flat all-scalar one is a data bundle.
    map.iter()
        .any(|(_, v)| matches!(v, Value::Map(_) | Value::Seq(_)))
}

/// Upstream `_doc_label`: `Kind name` for a k8s object, `Kind`, else `doc N`.
fn doc_label(doc: &Value, index: usize) -> String {
    if let Some(kind) = doc
        .get("kind")
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty())
    {
        let name = doc
            .get("metadata")
            .and_then(|m| m.get("name"))
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty());
        return match name {
            Some(n) => format!("{kind} {n}"),
            None => kind.to_string(),
        };
    }
    format!("doc {index}")
}

/// The per-file output of upstream `extract_yaml`'s closures.
struct Out {
    rel: String,
    stem: String,
    res: Result,
    seen_node: HashSet<String>,
    seen_edge: HashSet<(String, String, String)>,
    pair_count: usize,
}

impl Out {
    fn add_node(&mut self, id: &str, label: &str, loc: Loc) {
        if id.is_empty() || !self.seen_node.insert(id.to_string()) {
            return;
        }
        self.res.nodes.push(crate::model::Node {
            id: id.into(),
            label: sanitize_label(label).into(),
            file_type: "code".into(),
            source_file: (&self.rel).into(),
            source_location: loc.to_string().into(),
            ..crate::model::Node::default()
        });
    }

    fn add_edge(&mut self, src: &str, tgt: &str, loc: Loc) {
        if src.is_empty() || tgt.is_empty() || src == tgt {
            return;
        }
        if !self
            .seen_edge
            .insert((src.to_string(), tgt.to_string(), "contains".to_string()))
        {
            return;
        }
        self.res.edges.push(Edge {
            source: src.into(),
            target: tgt.into(),
            relation: model_rel("contains"),
            confidence: Confidence::EXTRACTED,
            source_file: file_of(&self.rel),
            source_location: loc,
            ..Edge::default()
        });
    }

    /// Upstream `walk`: keys of a mapping, through nested mappings and sequences of them.
    fn walk(&mut self, node: &Node, parent_id: &str, parent_key: Option<&str>, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        if node.is_mapping() {
            for (key, key_node, val) in mapping_pairs(node) {
                if self.pair_count >= MAX_PAIRS {
                    return;
                }
                self.pair_count += 1;
                if normalize_id(&key).is_empty() {
                    continue;
                }
                let mut parts: Vec<&str> = vec![&self.stem];
                parts.extend(parent_key);
                parts.push(&key);
                let key_id = make_id(&parts);
                if key_id.is_empty() {
                    continue;
                }
                let loc = line(key_node.start.line as i64 + 1);
                self.add_node(&key_id, &key, loc);
                self.add_edge(parent_id, &key_id, loc);
                if val.is_mapping() || val.is_sequence() {
                    // Full key path, so equal keys under different parents keep their own ids.
                    let path = match parent_key {
                        Some(p) => format!("{p} {key}"),
                        None => key.clone(),
                    };
                    self.walk(&val, &key_id, Some(&path), depth + 1);
                }
            }
        } else if let Some(items) = node.items() {
            // Lists of scalars carry no key structure: recurse into structured items only.
            for item in items {
                if item.is_mapping() || item.is_sequence() {
                    self.walk(item, parent_id, parent_key, depth + 1);
                }
            }
        }
    }
}

/// Upstream `extract_yaml`. A file that does not parse (a `!!python/...` tag included), is over
/// 1 MiB, is a scalar document or is data YAML gives an empty result.
pub(crate) fn extract_yaml(rel: &str, src: &[u8]) -> Option<Result> {
    if src.len() > YAML_MAX_BYTES {
        return Some(Result::default());
    }
    let Ok(text) = std::str::from_utf8(src) else {
        return Some(Result::default());
    };
    let (Ok(docs), Ok(trees)) = (
        yaml_rs::load_all_permissive(text),
        yaml_rs::compose_all(text),
    ) else {
        return Some(Result::default());
    };
    let top_keys = |tree: &Node| {
        tree.is_mapping().then(|| {
            mapping_pairs(tree)
                .into_iter()
                .map(|(k, _, _)| gostd::strings::to_lower(&k))
                .collect()
        })
    };
    let config_docs: Vec<(&Value, &Rc<Node>)> = docs
        .iter()
        .zip(&trees)
        .filter(|(d, _)| matches!(d, Value::Map(_) | Value::Seq(_)))
        .filter(|(d, n)| is_config_yaml(rel, d, top_keys(n).as_ref()))
        .collect();
    if config_docs.is_empty() {
        return Some(Result::default());
    }

    // The path without its extension, every segment kept (`_file_stem`).
    let stem = match rel.rfind('.') {
        Some(i) if i > rel.rfind('/').map_or(0, |s| s + 1) => rel[..i].to_string(),
        _ => rel.to_string(),
    };
    let file_id = make_id(&[rel]);
    let mut out = Out {
        rel: rel.to_string(),
        stem,
        res: Result::default(),
        seen_node: HashSet::default(),
        seen_edge: HashSet::default(),
        pair_count: 0,
    };
    out.add_node(&file_id, &gostd::filepath::base(rel), line(1));
    let multi = config_docs.len() > 1;
    for (index, (doc, tree)) in config_docs.into_iter().enumerate() {
        if multi {
            // Each document stays distinct: a Deployment and a Service must not merge their
            // metadata. The keys' ids carry the document's index too (D-173), so two documents
            // with one label do not share key nodes.
            let label = doc_label(doc, index);
            let doc_prefix = format!("doc{index}");
            let mut doc_id = make_id(&[&out.stem, &doc_prefix, &label]);
            if doc_id.is_empty() {
                doc_id = make_id(&[&out.stem, &doc_prefix]);
            }
            if doc_id.is_empty() {
                continue;
            }
            let loc = line(tree.start.line as i64 + 1);
            out.add_node(&doc_id, &label, loc);
            out.add_edge(&file_id, &doc_id, loc);
            out.walk(tree, &doc_id, Some(&format!("{doc_prefix} {label}")), 1);
        } else {
            out.walk(tree, &file_id, None, 0);
        }
    }
    // A workflow or action is one document.
    if let Some(tree) = trees.first() {
        out.run_steps(text, tree, &file_id);
    }
    Some(out.res)
}

/// Upstream `_GHA_BASH_SHELLS`.
const BASH_SHELLS: [&str; 5] = ["bash", "sh", "zsh", "ksh", "dash"];

/// The value of `key` in the mapping `node`.
fn get(node: &Node, key: &str) -> Option<Rc<Node>> {
    node.is_mapping()
        .then(|| mapping_pairs(node))?
        .into_iter()
        .find(|(k, _, _)| k == key)
        .map(|(_, _, v)| v)
}

/// Upstream `_scalar_str`: the value of a string scalar.
fn text_of(node: &Node) -> Option<&str> {
    (node.tag == "tag:yaml.org,2002:str")
        .then(|| node.as_scalar())
        .flatten()
}

/// Upstream `_runs_on_defaults_to_bash`: `runs-on` names, with no expression, a runner that is
/// not Windows.
fn runs_on_bash(node: &Node) -> bool {
    /// The label cleaned, when it names no Windows runner and holds no expression.
    fn label(node: &Node) -> Option<String> {
        let l = gostd::strings::to_lower(trim_space(text_of(node)?));
        let windows = l.starts_with("windows")
            || l.split(|c: char| "-_/ ".contains(c))
                .any(|w| w == "windows");
        (!l.is_empty() && !l.contains('$') && !windows).then_some(l)
    }
    let is_os = |l: &str| !["self-hosted", "x64", "x86", "arm", "arm64"].contains(&l);
    if node.is_mapping() {
        if let Some(group) = get(node, "group")
            && !text_of(&group).is_some_and(|g| !g.is_empty() && !g.contains('$'))
        {
            return false;
        }
        return get(node, "labels").is_some_and(|l| !l.is_mapping() && runs_on_bash(&l));
    }
    if let Some(items) = node.items() {
        let mut labels = Vec::new();
        for item in items {
            match label(item) {
                Some(l) => labels.push(l),
                None => return false,
            }
        }
        return labels.iter().any(|l| is_os(l));
    }
    label(node).is_some_and(|l| is_os(&l))
}

/// Upstream `_is_bash_shell`: `shell` names a POSIX shell, or is unset where bash is the default.
fn is_bash_shell(shell: Option<&Node>, default_is_bash: bool) -> bool {
    let Some(shell) = shell else {
        return default_is_bash;
    };
    let Some(shell) = text_of(shell).filter(|s| !s.contains(['$', '\0'])) else {
        return false;
    };
    let base = |w: &str| gostd::strings::to_lower(w.rsplit('/').next().unwrap_or(w));
    let mut words = fields(shell).into_iter();
    let Some(mut exe) = words.next().map(base) else {
        return false;
    };
    if exe == "env" {
        exe = words
            .find(|w| !w.starts_with('-') && !w.contains('='))
            .map(base)
            .unwrap_or_default();
    }
    BASH_SHELLS.contains(&exe.as_str())
}

/// `${{ ... }}` as a variable no step sets, so no path with one is guessed; the line count
/// stays.
fn neutralize_expressions(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("${{") {
        out.push_str(&rest[..i]);
        let body = &rest[i + 3..];
        // `}}` inside a single-quoted string does not end the expression.
        let mut quoted = false;
        let mut end = body.len();
        for (k, c) in body.char_indices() {
            if c == '\'' {
                quoted = !quoted;
            } else if !quoted && body[k..].starts_with("}}") {
                end = k + 2;
                break;
            }
        }
        out.push_str("${__GHA_EXPR__}");
        out.extend(body[..end].matches('\n'));
        rest = &body[end..];
    }
    out.push_str(rest);
    out
}

impl Out {
    /// Upstream `_extract_workflow_run_edges`, for the workflow or composite action `tree`.
    fn run_steps(&mut self, text: &str, tree: &Node, file_id: &str) {
        let parts: Vec<&str> = self.rel.split('/').collect();
        let n = parts.len();
        let name = gostd::strings::to_lower(parts[n - 1]);
        let github = parts
            .iter()
            .rposition(|p| p.eq_ignore_ascii_case(".github"));
        let workflow =
            n >= 3 && github == Some(n - 3) && parts[n - 2].eq_ignore_ascii_case("workflows");
        if !workflow && name != "action.yml" && name != "action.yaml" {
            return;
        }
        // The repository the steps run in: the directory holding `.github`, else the scan root.
        let repo = parts[..github.unwrap_or(0)].join("/");
        // (steps, bash is the default, default shell, default working directory)
        type Group = (Rc<Node>, bool, Option<Rc<Node>>, Option<Rc<Node>>);
        let defaults = |node: &Node| {
            let run = get(node, "defaults").and_then(|d| get(&d, "run"));
            let pick = |k| run.as_ref().and_then(|r| get(r, k));
            (pick("shell"), pick("working-directory"))
        };
        let mut groups: Vec<Group> = Vec::new();
        if workflow {
            let (shell, dir) = defaults(tree);
            let jobs = get(tree, "jobs").filter(|j| j.is_mapping());
            for (_, _, job) in jobs.iter().flat_map(|j| mapping_pairs(j)) {
                let Some(steps) = get(&job, "steps") else {
                    continue;
                };
                let (job_shell, job_dir) = defaults(&job);
                let bash = get(&job, "runs-on").is_some_and(|r| runs_on_bash(&r));
                groups.push((
                    steps,
                    bash,
                    job_shell.or_else(|| shell.clone()),
                    job_dir.or_else(|| dir.clone()),
                ));
            }
        } else if let Some(runs) = get(tree, "runs")
            && get(&runs, "using").is_some_and(|u| {
                text_of(&u).is_some_and(|u| trim_space(u).eq_ignore_ascii_case("composite"))
            })
            && let Some(steps) = get(&runs, "steps")
        {
            groups.push((steps, false, None, None));
        }
        let lines: Vec<&str> = text.split('\n').collect();
        // The scripts read, each in its working directory: one behind an alias gives the same
        // edges each time. A workflow that reads one in ever more directories ends at `left`.
        let mut read: HashSet<(usize, String)> = HashSet::default();
        let mut left = (text.len() * 16).max(1 << 20);
        for (steps, default_is_bash, shell, dir) in groups {
            for step in steps.items().into_iter().flatten() {
                let Some(run) = get(step, "run") else {
                    continue;
                };
                let Some(script) = text_of(&run).filter(|s| !trim_space(s).is_empty()) else {
                    continue;
                };
                let shell = get(step, "shell").or_else(|| shell.clone());
                if !is_bash_shell(shell.as_deref(), default_is_bash) {
                    continue;
                }
                let wd = match get(step, "working-directory").or_else(|| dir.clone()) {
                    None => String::new(),
                    Some(d) => match text_of(&d).map(trim_space) {
                        Some(d)
                            if !d.is_empty()
                                && !d.starts_with(['/', '\\'])
                                && !d.contains(['$', '\0'])
                                && !d.split('/').any(|s| s == "..") =>
                        {
                            gostd::path::join(&[d])
                        }
                        _ => continue,
                    },
                };
                let wd = if wd == "." { "" } else { &wd };
                if !read.insert((run.start.index, wd.to_string())) {
                    continue;
                }
                let Some(n) = left.checked_sub(script.len()) else {
                    continue;
                };
                left = n;
                // The step as a script in its working directory, so its paths resolve there.
                let virtual_rel = gostd::path::join(&[&repo, wd, "__step__.sh"]);
                let up = wd.split('/').filter(|s| !s.is_empty()).map(|_| "..");
                let vars = HashMap::from_iter([(
                    "GITHUB_WORKSPACE".to_string(),
                    up.collect::<Vec<_>>().join("/"),
                )]);
                let script = neutralize_expressions(script);
                let Some(res) = extract_bash_with(&virtual_rel, script.as_bytes(), vars) else {
                    continue;
                };
                let at = &run.start;
                let block = lines
                    .get(at.line)
                    .and_then(|l| l.chars().nth(at.column))
                    .is_some_and(|c| c == '|' || c == '>');
                let first = at.line as i64 + i64::from(block);
                // `Loc` holds the line number plus one.
                let moved = |loc: Loc| line(first + i64::from(loc.0) - 1);
                let paths: HashMap<usize, &str> = res
                    .path_refs
                    .iter()
                    .filter_map(|p| p.split_once('\t'))
                    .filter_map(|(at, path)| Some((at.parse().ok()?, path)))
                    .collect();
                for (i, mut e) in res.edges.into_iter().enumerate() {
                    let relation = e.relation.as_str();
                    if relation != "calls" && relation != "invokes" {
                        continue;
                    }
                    e.source = file_id.into();
                    e.source_file = file_of(&self.rel);
                    e.source_location = moved(e.source_location);
                    self.add_run_edge(e, paths.get(&i).copied());
                }
                for im in res.imps {
                    // an absolute path or an unknown variable names no corpus file
                    // Without an extension the id of the path is also the one of a page
                    // (`scripts/env.md` for `scripts/env`), and nothing here reads the disk.
                    let stem_ext = gostd::filepath::base(&im.spec);
                    if im.spec.starts_with('/')
                        || im.spec.contains('$')
                        // a dot past the first character: `.env` has no extension
                        || !stem_ext.chars().skip(1).any(|c| c == '.')
                    {
                        continue;
                    }
                    let at = gostd::path::join(&[&gostd::path::dir(&virtual_rel), &im.spec]);
                    let edge = Edge {
                        source: file_id.into(),
                        target: make_id(&[&at]).into(),
                        relation: model_rel("imports_from"),
                        confidence: Confidence::EXTRACTED,
                        source_file: file_of(&self.rel),
                        source_location: moved(im.loc),
                        ..Edge::default()
                    };
                    self.add_run_edge(edge, Some(&at));
                }
            }
        }
    }

    /// `path` is the one `e` targets, if it names a path: two paths of one id are two edges.
    fn add_run_edge(&mut self, e: Edge, path: Option<&str>) {
        let key = (
            e.source.to_string(),
            path.map_or_else(|| e.target.to_string(), str::to_string),
            e.relation.to_string(),
        );
        if e.source != e.target && self.seen_edge.insert(key) {
            if let Some(path) = path {
                let at = self.res.edges.len();
                self.res.path_refs.push(format!("{at}\t{path}"));
            }
            self.res.edges.push(e);
        }
    }
}

#[cfg(test)]
#[path = "tests/yaml_run.rs"]
mod yaml_run_tests;
