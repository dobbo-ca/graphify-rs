//! D-240 (#352): upstream 0.9.126 `extractors/resolution.py` `_resolve_workspace_import`, not in
//! Go: a JS/TS import of a workspace package by its name binds the package's file. The manifest
//! pass reads the workspaces (`members`); the resolver matches the imports (`Workspaces`).
//! #392, #454: the same pass reads the tsconfig/jsconfig aliases and the package directories,
//! and `Workspaces::alias` resolves a specifier through them (upstream `_resolve_js_module_path`).
//! #636: and `#subpath` specifiers through `imports` of the nearest `package.json`.

use crate::fasthash::HashMap;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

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

/// Upstream `_is_build_output_dir`: `name` is a build directory, dot-prefixed or not (`.build`).
fn is_build_dir(name: &str) -> bool {
    BUILD_DIRS.contains(&name.strip_prefix('.').unwrap_or(name))
}

/// Separates a `paths` pattern from its targets in a config line.
const SEP: char = '\u{1f}';

/// The `js_workspaces` lines of the corpus: `root\t\t\t` per workspace root directory,
/// `root\tdir\tname\tpackage.json` per member package, `\t\tdir` per `package.json` or
/// `pnpm-workspace.yaml` directory, `\t\t\tdir\timport..` per `package.json` directory, an import
/// being its `imports` pattern and target, and `\tdir\tbaseUrl\tpartial\talias..` per
/// tsconfig/jsconfig directory, an alias being its `paths` pattern and targets, `partial`
/// non-empty when a relative `extends` target is missing. `files` is the manifest list.
pub(super) fn members(root: &Path, files: &[String]) -> Vec<String> {
    let mut pkgs: Vec<(String, String, String)> = Vec::new(); // directory, name, package.json
    let mut roots: BTreeMap<String, Vec<String>> = BTreeMap::new(); // directory -> globs
    let mut pnpm: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut configs: BTreeMap<String, &str> = BTreeMap::new(); // directory -> tsconfig/jsconfig
    let mut projects: BTreeSet<String> = BTreeSet::new();
    // directory of a package.json -> its `imports`
    let mut imports: BTreeMap<String, String> = BTreeMap::new();
    for rel in files {
        let base = path::base(rel);
        // `files` is sorted, so tsconfig.json wins over a jsconfig.json beside it.
        if base == "tsconfig.json" || base == "jsconfig.json" {
            configs.insert(path::dir(rel), rel);
        }
        if base != "package.json" && base != "pnpm-workspace.yaml" {
            continue;
        }
        projects.insert(path::dir(rel));
        // Also an unreadable manifest ends the walk up for a `#` specifier.
        if base == "package.json" {
            imports.insert(path::dir(rel), String::new());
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
        imports.insert(dir.clone(), import_fields(&manifest));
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
        // One line for each package, where its last glob is: of two packages of one name the last
        // line counts.
        let mut members = Vec::new();
        let mut seen = BTreeSet::new();
        for glob in globs.iter().rev().filter(|g| !g.starts_with('!')) {
            let glob = path::join(&[ws, glob]);
            let glob: Vec<&str> = glob.split('/').collect();
            for (dir, name, text) in pkgs.iter().rev() {
                let segs: Vec<&str> = dir.split('/').collect();
                if glob_dir(&glob, &segs)
                    && !not
                        .iter()
                        .any(|g| glob_dir(&g.split('/').collect::<Vec<_>>(), &segs))
                    && seen.insert(dir)
                {
                    members.push(format!("{ws}\t{dir}\t{name}\t{text}"));
                }
            }
        }
        out.extend(members.into_iter().rev());
    }
    out.extend(projects.iter().map(|dir| format!("\t\t{dir}")));
    out.extend(imports.iter().map(|(dir, f)| format!("\t\t\t{dir}{f}")));
    for (dir, rel) in configs {
        let mut aliases = Aliases::default();
        let mut partial = false;
        read_aliases(root, rel, &mut BTreeSet::new(), &mut aliases, &mut partial);
        // Upstream reads `baseUrl` of the nearest config only, not of what it extends.
        let base = read_config(root, rel)
            .as_ref()
            .and_then(base_url)
            .map(|b| path::join(&[&dir, b]))
            .unwrap_or_default();
        let partial = if partial { "partial" } else { "" };
        let mut line = format!("\t{dir}\t{base}\t{partial}");
        for (pattern, targets) in aliases.list {
            line.push('\t');
            line.push_str(&pattern);
            for t in targets {
                line.push(SEP);
                line.push_str(&t);
            }
        }
        out.push(line);
    }
    out
}

/// The `#` entries of the `imports` of `manifest` as `\tpattern<SEP>target` fields: the target of
/// the preferred condition, empty when it names no `./` file (a package, `null`). Such an entry is
/// external, and as the most specific pattern it still wins over a `*` one.
fn import_fields(manifest: &Value) -> String {
    let Some(Value::Object(imports)) = get(manifest, "imports") else {
        return String::new();
    };
    let mut out = String::new();
    for (pattern, value) in imports.iter() {
        let mut found = Vec::new();
        targets(value, &mut found);
        if pattern.starts_with('#') {
            let target = found.first().filter(|t| t.starts_with("./"));
            let target = target.copied().unwrap_or_default();
            out.push_str(&format!("\t{pattern}{SEP}{target}"));
        }
    }
    out
}

/// One `paths` pattern and its targets, as corpus paths.
type Alias = (String, Vec<String>);

/// The aliases of one config, in the order its patterns were first read.
#[derive(Default)]
struct Aliases {
    list: Vec<Alias>,
    at: HashMap<String, usize>,
}

impl Aliases {
    fn set(&mut self, pattern: String, targets: Vec<String>) {
        match self.at.get(&pattern) {
            Some(&i) => self.list[i].1 = targets,
            None => {
                self.at.insert(pattern.clone(), self.list.len());
                self.list.push((pattern, targets));
            }
        }
    }
}

fn read_config(root: &Path, rel: &str) -> Option<Value> {
    let text = std::fs::read_to_string(root.join(rel)).ok()?;
    unmarshal::<Value>(strip_jsonc(&text).as_bytes()).ok()
}

/// The `compilerOptions.baseUrl` of `config`, unless it is empty or absolute.
fn base_url(config: &Value) -> Option<&str> {
    get(config, "compilerOptions")
        .and_then(|c| get(c, "baseUrl"))
        .and_then(string)
        .filter(|b| !b.is_empty() && !b.starts_with('/'))
}

/// Upstream `_read_tsconfig_aliases`: the `paths` of the config `rel`, of the files it `extends`
/// (not of an npm package's config) and of the projects it `references`. A later pattern takes
/// the place of an equal one and the config's own beat what it extends; a referenced project
/// only adds patterns that are still missing, as TypeScript takes none from it. `seen` holds
/// canonical paths, so a symlinked directory cannot make the walk loop. `partial` is set when a
/// relative `extends` target is missing.
fn read_aliases(
    root: &Path,
    rel: &str,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Aliases,
    partial: &mut bool,
) {
    let Ok(real) = root.join(rel).canonicalize() else {
        return;
    };
    if !seen.insert(real) {
        return;
    }
    let Some(config) = read_config(root, rel) else {
        return;
    };
    let here = path::dir(rel);
    let extends = match get(&config, "extends") {
        Some(Value::Array(a)) => a.iter().filter_map(string).collect(),
        other => other.and_then(string).into_iter().collect::<Vec<_>>(),
    };
    for name in extends {
        let mut parent = path::join(&[&here, name]);
        if !root.join(&parent).is_file() {
            parent.push_str(".json");
        }
        *partial |= name.starts_with('.') && !root.join(&parent).is_file();
        read_aliases(root, &parent, seen, out, partial);
    }
    own_paths(&config, &here, out);
    let Some(Value::Array(refs)) = get(&config, "references") else {
        return;
    };
    for p in refs.iter().filter_map(|r| get(r, "path").and_then(string)) {
        let mut p = path::join(&[&here, p]);
        if root.join(&p).is_dir() {
            p = path::join(&[&p, "tsconfig.json"]);
        } else if path::ext(&p).is_empty() {
            p.push_str(".json");
        }
        let mut theirs = Aliases::default();
        read_aliases(root, &p, seen, &mut theirs, partial);
        for (pattern, targets) in theirs.list {
            if !out.at.contains_key(&pattern) {
                out.set(pattern, targets);
            }
        }
    }
}

/// The `compilerOptions.paths` of `config`, the file in `here`.
fn own_paths(config: &Value, here: &str, out: &mut Aliases) {
    let Some(Value::Object(paths)) = get(config, "compilerOptions").and_then(|c| get(c, "paths"))
    else {
        return;
    };
    // `paths` targets are relative to `baseUrl`, else to the config's directory.
    let base = path::join(&[here, base_url(config).unwrap_or(".")]);
    for (pattern, targets) in paths.iter() {
        let Value::Array(targets) = targets else {
            continue;
        };
        let targets: Vec<String> = targets
            .iter()
            .filter_map(string)
            .filter(|t| !t.is_empty() && !t.starts_with('/'))
            .map(|t| path::join(&[&base, t]))
            .collect();
        if targets.is_empty() {
            continue;
        }
        out.set(pattern.to_string(), targets);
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

/// Whether the directory segments match the glob segments; `**` spans any number of them. On a
/// mismatch only the last `**` takes one more segment: what an earlier one could take, it can too.
fn glob_dir(glob: &[&str], dir: &[&str]) -> bool {
    let (mut g, mut d) = (0, 0);
    let mut last = None; // after the last `**`, and the first segment it does not span
    loop {
        match glob.get(g) {
            Some(&"**") => {
                g += 1;
                last = Some((g, d));
                continue;
            }
            Some(p) if d < dir.len() && match_pattern(p, dir[d]).unwrap_or(false) => {
                (g, d) = (g + 1, d + 1);
                continue;
            }
            None if d == dir.len() => return true,
            _ => {}
        }
        match last {
            Some((after, from)) if from < dir.len() => {
                last = Some((after, from + 1));
                (g, d) = (after, from + 1);
            }
            _ => return false,
        }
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

/// The `paths` and `baseUrl` of one tsconfig/jsconfig.
#[derive(Default)]
struct TsConfig {
    base_url: String,
    /// It has no `paths`, or an `extends` target that could hold them is missing.
    partial: bool,
    aliases: Vec<Alias>,
}

/// The workspaces by root directory (member name -> (directory, package.json)), the
/// tsconfig/jsconfig files by directory, and the package directories.
#[derive(Default)]
pub(super) struct Workspaces {
    roots: BTreeMap<String, BTreeMap<String, (String, Value)>>,
    configs: BTreeMap<String, TsConfig>,
    projects: BTreeSet<String>,
    imports: BTreeMap<String, Vec<(String, String)>>,
}

impl Workspaces {
    /// Adds one line of `members`.
    pub(super) fn add(&mut self, line: &str) {
        if let Some(package) = line.strip_prefix("\t\t\t") {
            let mut f = package.split('\t');
            let dir = f.next().unwrap_or_default().to_string();
            let imports = f
                .filter_map(|i| i.split_once(SEP))
                .map(|(p, t)| (p.to_string(), t.to_string()))
                .collect();
            self.imports.insert(dir, imports);
            return;
        }
        if let Some(dir) = line.strip_prefix("\t\t") {
            self.projects.insert(dir.to_string());
            return;
        }
        if let Some(config) = line.strip_prefix('\t') {
            let mut f = config.split('\t');
            let dir = f.next().unwrap_or_default().to_string();
            let base_url = f.next().unwrap_or_default().to_string();
            let missing = f.next().is_some_and(|p| !p.is_empty());
            let aliases: Vec<Alias> = f
                .filter_map(|a| {
                    let mut a = a.split(SEP).map(str::to_string);
                    Some((a.next()?, a.collect()))
                })
                .collect();
            let config = TsConfig {
                base_url,
                partial: missing || aliases.is_empty(),
                aliases,
            };
            self.configs.insert(dir, config);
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
    pub(super) fn resolve(&self, from: &str, spec: &str, corpus: &Corpus) -> String {
        let mut at = path::dir(from);
        let pkgs = loop {
            if let Some(pkgs) = self.roots.get(&at) {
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
            } else if in_dir(&t, dir)
                .and_then(|r| r.split_once('/'))
                .is_some_and(|(d, _)| is_build_dir(d))
            {
                if build.is_empty() {
                    build = t;
                }
            } else {
                return t;
            }
        }
        if build.is_empty() { decl } else { build }
    }

    /// #392, #454: the corpus file the bare specifier `spec` of `from` names through the nearest
    /// tsconfig/jsconfig (`paths`, else `baseUrl`), or, where there is none or it is partial,
    /// through the `@/` convention: `src/` of the nearest package directory, the directory
    /// itself, then the same from the root (upstream `_resolve_js_module_path`). "" when it names
    /// none, or names `from` itself (`import 'events'` in `events.ts` with a `baseUrl`).
    pub(super) fn alias(&self, from: &str, spec: &str, corpus: &Corpus) -> String {
        let probe = |p: &str| {
            let t = resolve_js_path(p, from, corpus);
            if t == from { String::new() } else { t }
        };
        let config = nearest(from, |d| self.configs.get(d)).map(|c| (c, c.resolve(spec, probe)));
        if let Some((_, t)) = config.as_ref().filter(|(_, t)| !t.is_empty()) {
            return t.clone();
        }
        // #636: after tsconfig `paths`, as upstream.
        if spec.starts_with('#') {
            let t = self.package_import(from, spec, probe);
            if !t.is_empty() {
                return t;
            }
        }
        if config.is_some_and(|(c, _)| !c.partial) {
            return String::new();
        }
        let Some(sub) = spec.strip_prefix("@/").filter(|s| !s.is_empty()) else {
            return String::new();
        };
        let anchor = nearest(from, |d| self.projects.get(d)).map_or(".", String::as_str);
        [anchor, "."]
            .iter()
            .flat_map(|a| [path::join(&[a, "src", sub]), path::join(&[a, sub])])
            .map(|p| probe(&p))
            .find(|t| !t.is_empty())
            .unwrap_or_default()
    }

    /// Upstream `_resolve_package_import`: the file the `imports` of the nearest `package.json`
    /// name for `spec`. An exact key wins over a `*` pattern, then the longest prefix.
    fn package_import(&self, from: &str, spec: &str, probe: impl Fn(&str) -> String) -> String {
        let Some((dir, imports)) = nearest(from, |d| self.imports.get_key_value(d)) else {
            return String::new();
        };
        let best = imports
            .iter()
            .filter_map(|(pattern, target)| match pattern.split_once('*') {
                Some((pre, suf)) if !suf.contains('*') => {
                    let star = spec.strip_prefix(pre)?.strip_suffix(suf)?;
                    Some((pre.len(), target.replacen('*', star, 1)))
                }
                Some(_) => None,
                None => (pattern == spec).then(|| (usize::MAX, target.clone())),
            })
            .max_by_key(|(len, _)| *len);
        best.filter(|(_, t)| !t.is_empty())
            .map_or_else(String::new, |(_, t)| probe(&path::join(&[dir, &t])))
    }
}

/// `get` of the nearest directory of `from`, upward, that has one.
fn nearest<T>(from: &str, get: impl Fn(&str) -> Option<T>) -> Option<T> {
    let mut at = path::dir(from);
    loop {
        if let Some(v) = get(&at) {
            return Some(v);
        }
        if at == "." || at == "/" {
            return None;
        }
        at = path::dir(&at);
    }
}

impl TsConfig {
    /// Upstream `_resolve_tsconfig_alias`: the targets of the most specific pattern (an exact
    /// one, else the longest wildcard prefix, else the longest directory prefix), in order.
    /// `baseUrl` is read only when no pattern matches.
    fn resolve(&self, spec: &str, probe: impl Fn(&str) -> String) -> String {
        let best = self
            .aliases
            .iter()
            .filter_map(|(pattern, targets)| {
                let (rank, len, star) = if let Some((pre, suf)) = pattern.split_once('*') {
                    let star = spec.strip_prefix(pre)?.strip_suffix(suf)?;
                    (1, pre.len(), star)
                } else if pattern == spec {
                    (0, pattern.len(), "")
                } else {
                    let prefix = pattern.trim_end_matches('/');
                    let rest = spec.strip_prefix(prefix)?.strip_prefix('/')?;
                    (2, prefix.len(), rest.trim_start_matches('/'))
                };
                Some(((rank, std::cmp::Reverse(len)), star, targets))
            })
            .min_by_key(|(key, _, _)| *key);
        let Some(((rank, _), star, targets)) = best else {
            return if self.base_url.is_empty() {
                String::new()
            } else {
                probe(&path::join(&[&self.base_url, spec]))
            };
        };
        targets
            .iter()
            .map(|t| {
                let t = match rank {
                    _ if star.is_empty() => t.clone(),
                    1 => path::clean(&t.replacen('*', star, 1)),
                    _ => path::join(&[t, star]),
                };
                probe(&t)
            })
            .find(|t| !t.is_empty())
            .unwrap_or_default()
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
        if !is_build_dir(first) {
            continue;
        }
        // tsc without `rootDir` keeps the `src/` level (`dist/src/sub.js`).
        let rest = rest.strip_prefix("src/").unwrap_or(rest);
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
