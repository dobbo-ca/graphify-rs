//! D-240 (#352): upstream 0.9.126 `extractors/resolution.py` `_resolve_workspace_import`, not in
//! Go: a JS/TS import of a workspace package by its name binds the package's file. The manifest
//! pass reads the workspaces (`members`); the resolver matches the imports (`Workspaces`). A
//! specifier a tsconfig `paths` pattern matches is not bound: aliases are #392.

use std::collections::{BTreeMap, BTreeSet};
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
/// `root\tdir\tname\tpackage.json` per member package, and `\tdir\tpattern..` per
/// tsconfig/jsconfig directory, its `paths` patterns. `files` is the manifest list.
pub(super) fn members(root: &Path, files: &[String]) -> Vec<String> {
    let mut pkgs: Vec<(String, String, String)> = Vec::new(); // directory, name, package.json
    let mut roots: BTreeMap<String, Vec<String>> = BTreeMap::new(); // directory -> globs
    let mut pnpm: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut configs: BTreeMap<String, &str> = BTreeMap::new(); // directory -> tsconfig/jsconfig
    for rel in files {
        let base = path::base(rel);
        // `files` is sorted, so tsconfig.json wins over a jsconfig.json beside it.
        if base == "tsconfig.json" || base == "jsconfig.json" {
            configs.insert(path::dir(rel), rel);
        }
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
        // A `!` glob takes its directories out again.
        let not: Vec<String> = globs
            .iter()
            .filter_map(|g| g.strip_prefix('!'))
            .map(|g| path::join(&[ws, g]))
            .collect();
        for glob in globs.iter().filter(|g| !g.starts_with('!')) {
            let glob = path::join(&[ws, glob]);
            let glob: Vec<&str> = glob.split('/').collect();
            for (dir, name, text) in &pkgs {
                let segs: Vec<&str> = dir.split('/').collect();
                if glob_dir(&glob, &segs)
                    && !not
                        .iter()
                        .any(|g| glob_dir(&g.split('/').collect::<Vec<_>>(), &segs))
                {
                    out.push(format!("{ws}\t{dir}\t{name}\t{text}"));
                }
            }
        }
    }
    for (dir, config) in configs {
        let mut patterns = Vec::new();
        paths_patterns(root, config, &mut BTreeSet::new(), &mut patterns);
        out.push(format!("\t{dir}\t{}", patterns.join("\t")));
    }
    out
}

/// The `compilerOptions.paths` patterns of the config `rel` and of the files it `extends` (not
/// of an npm package's config).
fn paths_patterns(root: &Path, rel: &str, seen: &mut BTreeSet<String>, out: &mut Vec<String>) {
    if !seen.insert(rel.to_string()) {
        return;
    }
    let Ok(text) = std::fs::read_to_string(root.join(rel)) else {
        return;
    };
    let Ok(config) = unmarshal::<Value>(strip_jsonc(&text).as_bytes()) else {
        return;
    };
    if let Some(Value::Object(paths)) =
        get(&config, "compilerOptions").and_then(|c| get(c, "paths"))
    {
        out.extend(paths.keys().cloned());
    }
    let extends = match get(&config, "extends") {
        Some(Value::Array(a)) => a.iter().filter_map(string).collect(),
        other => other.and_then(string).into_iter().collect::<Vec<_>>(),
    };
    for parent in extends {
        let mut parent = path::join(&[&path::dir(rel), parent]);
        if !root.join(&parent).is_file() {
            parent.push_str(".json");
        }
        paths_patterns(root, &parent, seen, out);
    }
}

/// `text` without the comments and trailing commas of JSONC.
fn strip_jsonc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        if quoted {
            out.push(c);
            if c == '\\' {
                out.extend(chars.next());
            } else {
                quoted = c != '"';
            }
        } else if c == '/' && chars.peek() == Some(&'/') {
            while chars.next_if(|&c| c != '\n').is_some() {}
        } else if c == '/' && chars.next_if_eq(&'*').is_some() {
            let mut star = false;
            for c in chars.by_ref() {
                if star && c == '/' {
                    break;
                }
                star = c == '*';
            }
        } else {
            if c == '}' || c == ']' {
                let end = out.trim_end_matches([' ', '\t', '\r', '\n']).len();
                if out[..end].ends_with(',') {
                    out.remove(end - 1);
                }
            }
            quoted = c == '"';
            out.push(c);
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

/// The workspaces by root directory (member name -> (directory, package.json)), and the `paths`
/// patterns by tsconfig/jsconfig directory.
#[derive(Default)]
pub(super) struct Workspaces {
    roots: BTreeMap<String, BTreeMap<String, (String, Value)>>,
    paths: BTreeMap<String, Vec<String>>,
}

impl Workspaces {
    /// Adds one line of `members`.
    pub(super) fn add(&mut self, line: &str) {
        if let Some(config) = line.strip_prefix('\t') {
            let mut f = config.split('\t');
            let dir = f.next().unwrap_or_default().to_string();
            let patterns = f.filter(|p| !p.is_empty()).map(str::to_string).collect();
            self.paths.insert(dir, patterns);
            return;
        }
        let mut f = line.splitn(4, '\t');
        let (Some(root), Some(dir), Some(name), Some(text)) =
            (f.next(), f.next(), f.next(), f.next())
        else {
            return;
        };
        let pkgs = self.roots.entry(root.to_string()).or_default();
        if let Ok(manifest) = unmarshal::<Value>(text.as_bytes()) {
            pkgs.insert(name.to_string(), (dir.to_string(), manifest));
        }
    }

    /// The corpus file `spec` names in a member of the nearest workspace above `from`, or "".
    /// Source wins over build output and over a `.d.ts` the entry did not name.
    /// "" too when the nearest tsconfig/jsconfig of `from` has a `paths` pattern for `spec`.
    pub(super) fn resolve(&self, from: &str, spec: &str, corpus: &Corpus) -> String {
        if self.aliased(from, spec, true) {
            return String::new();
        }
        let Some((dir, manifest, sub)) = self.member(from, spec) else {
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

    /// The member of the nearest workspace above `from` that `spec` names: its directory, its
    /// package.json and the subpath.
    pub(super) fn member<'a, 's>(
        &'a self,
        from: &str,
        spec: &'s str,
    ) -> Option<(&'a String, &'a Value, &'s str)> {
        let mut at = path::dir(from);
        let pkgs = loop {
            if let Some(pkgs) = self.roots.get(&at) {
                break pkgs;
            }
            if at == "." || at == "/" {
                return None;
            }
            at = path::dir(&at);
        };
        pkgs.iter().find_map(|(name, (dir, manifest))| {
            let rest = spec.strip_prefix(name.as_str())?;
            let sub = if rest.is_empty() {
                rest
            } else {
                rest.strip_prefix('/')?
            };
            Some((dir, manifest, sub))
        })
    }

    /// Whether a `paths` pattern of the nearest config of `from` matches `spec`; a bare `*`
    /// only with `catch_all`.
    pub(super) fn aliased(&self, from: &str, spec: &str, catch_all: bool) -> bool {
        let mut at = path::dir(from);
        loop {
            if let Some(patterns) = self.paths.get(&at) {
                return patterns.iter().any(|p| match p.split_once('*') {
                    _ if p == "*" => catch_all,
                    Some((pre, suf)) => spec
                        .strip_prefix(pre)
                        .is_some_and(|rest| rest.ends_with(suf)),
                    None => p == spec,
                });
            }
            if at == "." || at == "/" {
                return false;
            }
            at = path::dir(&at);
        }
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
