//! D-240 (#352): upstream 0.9.126 `extractors/resolution.py` `_resolve_workspace_import`, not in
//! Go: a JS/TS import of a workspace package by its name binds the package's file. The manifest
//! pass reads the workspaces (`members`); the resolver matches the imports (`Workspaces`).

use std::collections::BTreeMap;
use std::path::Path;

use gostd::filepath::match_pattern;
use gostd::json::{Value, unmarshal};
use gostd::path;

use super::resolve::{Corpus, resolve_js_path};

/// Upstream `_EXPORT_CONDITION_PRIORITY`.
const CONDITIONS: [&str; 7] = [
    "source", "import", "module", "svelte", "require", "default", "types",
];
/// Upstream `_BUILD_OUTPUT_DIRS`.
const BUILD_DIRS: [&str; 5] = ["dist", "build", "target", "out", "dist-protected"];

/// The `js_workspaces` lines of the corpus: `root\t\t\t` per workspace root directory, and
/// `root\tdir\tname\tpackage.json` per member package. `files` is the manifest list.
pub(super) fn members(root: &Path, files: &[String]) -> Vec<String> {
    let mut pkgs: Vec<(String, String, String)> = Vec::new(); // directory, name, package.json
    let mut roots: BTreeMap<String, Vec<String>> = BTreeMap::new(); // directory -> globs
    let mut pnpm: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for rel in files {
        let base = path::base(rel);
        if base != "package.json" && base != "pnpm-workspace.yaml" {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(root.join(rel)) else {
            continue;
        };
        let dir = path::dir(rel);
        if base == "pnpm-workspace.yaml" {
            pnpm.insert(dir, pnpm_globs(&text));
            continue;
        }
        let Ok(manifest) = unmarshal::<Value>(text.as_bytes()) else {
            continue;
        };
        if let Some(ws) = get(&manifest, "workspaces") {
            let globs = match get(ws, "packages").unwrap_or(ws) {
                Value::Array(a) => a.iter().filter_map(string).map(str::to_string).collect(),
                _ => Vec::new(),
            };
            roots.insert(dir.clone(), globs);
        }
        if let Some(name) = get(&manifest, "name").and_then(string)
            && !name.is_empty()
        {
            pkgs.push((dir, name.to_string(), text));
        }
    }
    roots.extend(pnpm); // pnpm-workspace.yaml wins over `workspaces` beside it
    let mut out = Vec::new();
    for (ws, globs) in &roots {
        out.push(format!("{ws}\t\t\t"));
        for glob in globs.iter().filter(|g| !g.starts_with('!')) {
            let glob = path::join(&[ws, glob]);
            let glob: Vec<&str> = glob.split('/').collect();
            for (dir, name, text) in &pkgs {
                if glob_dir(&glob, &dir.split('/').collect::<Vec<_>>()) {
                    out.push(format!("{ws}\t{dir}\t{name}\t{text}"));
                }
            }
        }
    }
    out
}

fn pnpm_globs(text: &str) -> Vec<String> {
    let Ok(yaml_rs::Value::Map(map)) = yaml_rs::load(text) else {
        return Vec::new();
    };
    match map.iter().find(|(k, _)| k.as_str() == Some("packages")) {
        Some((_, yaml_rs::Value::Seq(items))) => items
            .iter()
            .filter_map(yaml_rs::Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// Whether the directory segments match the glob segments; `**` spans any number of them.
fn glob_dir(glob: &[&str], dir: &[&str]) -> bool {
    match glob.split_first() {
        None => dir.is_empty(),
        Some((&"**", rest)) => (0..=dir.len()).any(|i| glob_dir(rest, &dir[i..])),
        Some((g, rest)) => dir
            .split_first()
            .is_some_and(|(d, ds)| match_pattern(g, d).unwrap_or(false) && glob_dir(rest, ds)),
    }
}

fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => m.get(key),
        _ => None,
    }
}

fn string(v: &Value) -> Option<&str> {
    match v {
        Value::String(s) => Some(s),
        _ => None,
    }
}

/// The workspaces by root directory: member name -> (directory, package.json).
#[derive(Default)]
pub(super) struct Workspaces(BTreeMap<String, BTreeMap<String, (String, Value)>>);

impl Workspaces {
    /// Adds one line of `members`.
    pub(super) fn add(&mut self, line: &str) {
        let mut f = line.splitn(4, '\t');
        let (Some(root), Some(dir), Some(name), Some(text)) =
            (f.next(), f.next(), f.next(), f.next())
        else {
            return;
        };
        let pkgs = self.0.entry(root.to_string()).or_default();
        if let Ok(manifest) = unmarshal::<Value>(text.as_bytes()) {
            pkgs.insert(name.to_string(), (dir.to_string(), manifest));
        }
    }

    /// The corpus file `spec` names in a member of the nearest workspace above `from`, or "".
    /// Source wins over build output and over a `.d.ts` the entry did not name.
    pub(super) fn resolve(&self, from: &str, spec: &str, corpus: &Corpus) -> String {
        let mut at = path::dir(from);
        let pkgs = loop {
            if let Some(pkgs) = self.0.get(&at) {
                break pkgs;
            }
            if at == "." || at == "/" {
                return String::new();
            }
            at = path::dir(&at);
        };
        let Some((dir, manifest, sub)) = pkgs.iter().find_map(|(name, (dir, manifest))| {
            let rest = spec.strip_prefix(name.as_str())?;
            let sub = if rest.is_empty() {
                rest
            } else {
                rest.strip_prefix('/')?
            };
            Some((dir, manifest, sub))
        }) else {
            return String::new();
        };
        let (mut build, mut decl) = (String::new(), String::new());
        for c in candidates(dir, manifest, sub) {
            let t = resolve_js_path(&c, from, corpus);
            if t.is_empty() {
                continue;
            }
            if t != c && t.ends_with(".d.ts") {
                if decl.is_empty() {
                    decl = t;
                }
            } else if in_dir(&t, dir).is_some_and(|r| BUILD_DIRS.iter().any(|b| under(r, b))) {
                if build.is_empty() {
                    build = t;
                }
            } else {
                return t;
            }
        }
        if build.is_empty() { decl } else { build }
    }
}

/// `file` relative to the package directory `dir`, `None` when it is outside it.
fn in_dir<'a>(file: &'a str, dir: &str) -> Option<&'a str> {
    if dir == "." {
        return (!file.starts_with("..")).then_some(file);
    }
    file.strip_prefix(dir)?.strip_prefix('/')
}

fn under(file: &str, dir: &str) -> bool {
    file.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

/// Upstream `_resolve_export_targets`: every target of an `exports` value, in preference order.
fn targets<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Object(m) => {
            for v in CONDITIONS.iter().filter_map(|c| m.get(*c)) {
                targets(v, out);
            }
        }
        _ => {}
    }
}

/// The targets of the `exports` entry for `key` (`.` or `./sub`): the exact key, else the
/// single-`*` pattern with the longest prefix.
fn export_targets(exports: &Value, key: &str) -> Vec<String> {
    let of = |v| {
        let mut out = Vec::new();
        targets(v, &mut out);
        out
    };
    let exact = get(exports, key).map(of).unwrap_or_default();
    let Value::Object(m) = exports else {
        return Vec::new();
    };
    if !exact.is_empty() || key == "." {
        return exact.into_iter().map(str::to_string).collect();
    }
    m.iter()
        .filter_map(|(pattern, v)| {
            let (prefix, suffix) = pattern.split_once('*')?;
            if suffix.contains('*') {
                return None;
            }
            let star = key.strip_prefix(prefix)?.strip_suffix(suffix)?;
            let found: Vec<String> = of(v)
                .into_iter()
                .filter(|t| t.contains('*'))
                .map(|t| t.replace('*', star))
                .collect();
            (!found.is_empty()).then_some((prefix.len(), found))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, found)| found)
        .unwrap_or_default()
}

/// Upstream `_package_entry_candidates` and `_with_source_twins`: the paths `sub` of the package
/// in `dir` may name, best first, without the React Native platform variants.
fn candidates(dir: &str, manifest: &Value, sub: &str) -> Vec<String> {
    let join = |p: &str| path::join(&[dir, p]);
    let exports = get(manifest, "exports");
    let found = match exports {
        Some(Value::String(s)) if sub.is_empty() => vec![s.clone()],
        Some(e) if sub.is_empty() => export_targets(e, "."),
        Some(e) => export_targets(e, &format!("./{sub}")),
        None => Vec::new(),
    };
    let listed = !found.is_empty();
    let mut out: Vec<String> = found
        .iter()
        .map(|t| join(t))
        .filter(|c| in_dir(c, dir).is_some())
        .collect();
    if !sub.is_empty() {
        if out.is_empty() {
            return vec![join(sub)];
        }
    } else if !listed {
        out.extend(
            ["svelte", "module", "main", "types"]
                .iter()
                .filter_map(|k| get(manifest, k).and_then(string))
                .map(join),
        );
        out.extend([join("src/index"), join("index")]);
        return out;
    }
    // A target in build output also names its source twin, the root entry `src/index` too.
    let mut twins = Vec::new();
    for c in &out {
        let Some((first, rest)) = in_dir(c, dir).and_then(|r| r.split_once('/')) else {
            continue;
        };
        if !BUILD_DIRS.contains(&first) {
            continue;
        }
        let stem = [".d.ts", ".d.mts", ".d.cts", ".js", ".mjs", ".cjs"]
            .iter()
            .find_map(|s| rest.strip_suffix(s))
            .unwrap_or(rest);
        twins.push(path::join(&[dir, "src", stem]));
    }
    if sub.is_empty() {
        twins.extend([join("src/index"), join("index")]);
    }
    out.append(&mut twins);
    out
}

#[cfg(test)]
#[path = "tests/js_workspaces.rs"]
mod js_workspaces_tests;
