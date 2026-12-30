//! `graphify claude install|uninstall` (#354, D-251): the search hook in the current project's
//! `.claude/settings.json` and a `## graphify` section in its instructions file. Upstream 0.9.126
//! `install.py` `claude_install`. The settings file is spliced, never re-encoded: every byte
//! outside our own entry stays.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write as _};
use std::ops::Range;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use gostd::json::{DecodeState, Unmarshal, unmarshal_into, valid};
use gostd::strings::trim_space;

use super::{Error, Out, msg, path_error};
use crate::detect::go_lossy;
use crate::fsutil;
use crate::skills::OLD_SECTIONS;

/// A settings hook of ours: the entry added under `events[0]`, and the `graphify` subcommand its
/// command runs, which is how [`edit_settings`] knows it under any of `events`.
pub(super) struct Hook {
    pub events: &'static [&'static str],
    pub entry: &'static str,
    pub words: &'static [&'static str],
    /// Whether `hooks` may hold members that are not arrays, beside `events`.
    pub other_members: bool,
}

/// Claude Code's hook; CodeBuddy reads the same shape.
pub(super) const SEARCH_HOOK: Hook = Hook {
    events: &["PreToolUse", "SessionStart"],
    entry: r#"{"matcher":"Bash|Grep","hooks":[{"type":"command","command":"graphify hook-guard search","timeout":10}]}"#,
    words: &["hook-guard", "search"],
    other_members: false,
};

// Uninstall removes only this text or a released one: add the old to `OLD_SECTIONS` on a change.
const SECTION: &str = r#"## graphify

This project has a knowledge graph at graphify-out/ with god nodes, community structure, and cross-file relationships.

Rules:
- When graphify-out/graph.json exists, use the graph before your first grep, search or source-file read for a codebase question, and put this rule in every subagent prompt that explores code. For a precise structural lookup, run a terse `file:line` command: `graphify def NAME`, `graphify callers NAME` / `graphify callees NAME` (add `--depth 3` to `callers` for callers of callers), `graphify chain FROM TO`, `graphify importers FILE`, `graphify tests NAME` or `graphify outline FILE`; `callers` already cross-checks with rg, so do not grep again to confirm. Run `graphify ask "<question>"` for a broad question about how a feature spans files. Read raw files only for lines the graph or an earlier read already located. Use `graphify path "<A>" "<B>"` for relationships and `graphify explain "<node>"` for one node; `graphify query "<regex>"` finds nodes by name. When the answer is under a Markdown heading, `graphify section "<heading>"` prints that section's text, so the .md need not be opened. These return a scoped subgraph, usually much smaller than GRAPH_REPORT.md or raw grep output.
- Read graphify-out/GRAPH_REPORT.md only for broad architecture review or when ask/path/explain do not surface enough context.
- After modifying code, run `graphify update .` to keep the graph current (AST-only, no API cost).
- A committed graphify-out/graph.json is rewritten whole on every build, so a large diff to it in a pull request is expected. Do not flag it as churn or suggest skipping the graph rebuild or its hooks.
"#;

const BOM: &[u8] = b"\xef\xbb\xbf";

/// Each removal parses the file again, and the repository chooses how many entries there are.
const MAX_REMOVALS: usize = 100;
const TOO_MANY: &str = "more than 100 graphify entries";

pub fn cmd_claude(args: &[OsString], stdout: Out<'_>) -> Result<(), Error> {
    let install = match args {
        [a] if a == "install" => true,
        [a] if a == "uninstall" => false,
        _ => return Err(msg("usage: graphify claude <install|uninstall>")),
    };
    let cwd = std::env::current_dir().map_err(msg)?;
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .ok_or_else(|| msg("$HOME is not defined"))?;
    let mut configs = vec![Path::new(&home).join(".claude")];
    // A relative directory is against the cwd.
    configs.extend(
        std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|d| !d.is_empty())
            .map(|d| cwd.join(d)),
    );
    for c in &mut configs {
        *c = resolve(c).map_err(|e| path_error("resolve", c, &e))?;
    }

    // Everything is read, checked and computed before the first write, so a refusal changes
    // nothing. settings.json is written first, the instructions file last.
    let claude_dir = cwd.join(".claude");
    let settings = File::open(claude_dir.join("settings.json"), &cwd, &configs)?;
    let new_settings = edit_settings(&settings, &SEARCH_HOOK, install)?;

    // every file Claude Code reads instructions from, or did
    const CANDIDATES: [&str; 6] = [
        "CLAUDE.md",
        ".claude/CLAUDE.md",
        "CLAUDE.local.md",
        ".claude/CLAUDE.local.md",
        "AGENTS.md",
        ".claude/AGENTS.md",
    ];
    let mut docs: Vec<(File, Option<Vec<u8>>)> = Vec::new();
    if install {
        let md = File::open(instructions_file(&cwd, &configs), &cwd, &configs)?;
        if let Some(new) = edit_section(&md, true, stdout)? {
            docs.push((md, new));
        }
        // D-1111: a released section in another of them is replaced too
        let picked = instructions_file(&cwd, &configs);
        for name in CANDIDATES.map(|n| cwd.join(n)) {
            if !name.is_file()
                || same(&name, &picked)
                || docs.iter().any(|(d, _)| same(&d.real, &name))
            {
                continue;
            }
            // one that a link leads out of the project is not ours to edit
            let Ok(md) = File::open(name, &cwd, &configs) else {
                continue;
            };
            let old = md.data.as_deref().unwrap_or_default();
            if let Some(new) = OLD_SECTIONS.iter().find_map(|s| upgrade_section(old, s)) {
                docs.push((md, Some(new)));
            }
        }
    } else {
        for name in CANDIDATES {
            if !cwd.join(name).is_file() {
                continue;
            }
            let md = File::open(cwd.join(name), &cwd, &configs)?;
            // Two names can be one file: the first one does the work.
            if docs.iter().any(|(d, _)| same(&d.real, &md.real)) {
                continue;
            }
            if let Some(new) = edit_section(&md, false, stdout)? {
                docs.push((md, new));
            }
        }
    }

    // Both targets can be written, or neither is.
    if new_settings.is_some() {
        settings.writable()?;
    }
    for (md, _) in &docs {
        md.writable()?;
    }

    match new_settings {
        Some(Some(new)) => {
            settings.backup()?;
            settings.write(&new)?;
            w!(stdout, "updated {}\n", settings.path.display())?;
        }
        Some(None) => {
            settings.delete()?;
            // Only when empty.
            let _ = fs::remove_dir(&claude_dir);
            w!(stdout, "removed {}\n", settings.path.display())?;
        }
        None => w!(stdout, "no change to {}\n", settings.path.display())?,
    }
    for (md, new) in docs {
        match new {
            Some(new) => md.write(&new)?,
            None => md.delete()?,
        }
        w!(stdout, "updated {}\n", md.path.display())?;
    }
    Ok(())
}

/// The new content of an instructions file, as [`edit_settings`] gives it: `None` for no change,
/// `Some(None)` to delete the file.
pub(super) fn edit_section(
    md: &File,
    install: bool,
    stdout: Out<'_>,
) -> Result<Option<Option<Vec<u8>>>, Error> {
    let old = md.data.clone().unwrap_or_default();
    if install {
        // a released section is ours: put the current one in its place
        if let Some(new) = OLD_SECTIONS.iter().find_map(|s| upgrade_section(&old, s)) {
            return Ok(Some(Some(new)));
        }
        if has_section(&old) {
            w!(
                stdout,
                "{} already has a ## graphify section; left as is\n",
                md.path.display()
            )?;
            return Ok(None);
        }
        return Ok(Some(Some(add_section(md.data.as_deref()))));
    }
    Ok(match remove_section(&old) {
        // A file that held only our section goes; a link stays and is emptied, and so
        // does a file that was empty before (no final newline, see `add_section`).
        Some(new) => {
            let keep = !new.is_empty() || md.path.is_symlink() || !old.ends_with(b"\n");
            Some(keep.then_some(new))
        }
        None => {
            if has_section(&old) {
                w!(
                    stdout,
                    "the ## graphify section of {} is not the text this command writes; left as is\n",
                    md.path.display()
                )?;
            }
            None
        }
    })
}

/// Whether two paths name one file or directory, links followed; either may not exist yet.
fn same(a: &Path, b: &Path) -> bool {
    fn id(p: &Path) -> (Option<(u64, u64)>, PathBuf) {
        if let Ok(m) = fs::metadata(p) {
            return (Some((m.dev(), m.ino())), PathBuf::new());
        }
        match (p.parent(), p.file_name()) {
            (Some(dir), Some(name)) => {
                let (at, rest) = id(dir);
                (at, rest.join(name))
            }
            _ => (None, p.to_path_buf()),
        }
    }
    id(a) == id(b)
}

/// `p` with every link followed; the part that does not exist is kept as written. A dangling
/// link is an error: its target is unknown.
pub(super) fn resolve(p: &Path) -> io::Result<PathBuf> {
    let mut real = PathBuf::new();
    for c in p.components() {
        if c == Component::ParentDir {
            real.pop();
            continue;
        }
        real.push(c);
        match fs::symlink_metadata(&real) {
            Ok(_) => real = fs::canonicalize(&real)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(real)
}

/// Whether `p` is `dir` or anywhere below it.
fn inside(p: &Path, dir: &Path) -> bool {
    p.ancestors().any(|a| same(a, dir))
}

/// A project file: the name it was asked by, the file its links lead to, and what is there.
pub(super) struct File {
    pub path: PathBuf,
    real: PathBuf,
    pub data: Option<Vec<u8>>,
    mode: u32,
}

impl File {
    /// Refuses a file, or a directory holding its name, that leads out of the `project` or
    /// into a `configs` directory.
    pub(super) fn open(path: PathBuf, project: &Path, configs: &[PathBuf]) -> Result<File, Error> {
        let fail = |e: io::Error| path_error("resolve", &path, &e);
        let real = resolve(&path).map_err(fail)?;
        // The backup is written, and a file removed, beside the name.
        let dir = resolve(path.parent().unwrap_or(project)).map_err(fail)?;
        for at in [&real, &dir] {
            // A global file can itself be a link to a file of another name.
            let global = configs.iter().any(|c| {
                inside(at, c)
                    || ["settings.json", "CLAUDE.md", "AGENTS.md"]
                        .iter()
                        .any(|n| same(at, &c.join(n)))
            });
            let why = if global {
                "the user-global Claude configuration; run this inside a project"
            } else if !inside(at, project) {
                "outside this project"
            } else {
                continue;
            };
            return Err(msg(format!(
                "{} leads to {}, which is {why} (nothing changed)",
                path.display(),
                at.display()
            )));
        }
        let (data, mode) = match fs::read(&real) {
            Ok(d) => {
                let m = fs::metadata(&real).map_err(|e| path_error("stat", &real, &e))?;
                (Some(d), m.permissions().mode())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (None, 0o644),
            Err(e) => return Err(path_error("read", &path, &e)),
        };
        Ok(File {
            path,
            real,
            data,
            mode,
        })
    }

    /// Fails when the file is read-only or its directory takes no new file.
    pub(super) fn writable(&self) -> Result<(), Error> {
        let fail = |e: io::Error| path_error("write", &self.path, &e);
        if self.data.is_some() {
            fs::OpenOptions::new()
                .write(true)
                .open(&self.real)
                .map_err(fail)?;
        }
        let Some(dir) = self.real.ancestors().skip(1).find(|d| d.is_dir()) else {
            return Ok(());
        };
        let probe = dir.join(format!(".graphify-probe-{}", std::process::id()));
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
            .and_then(|_| fs::remove_file(&probe))
            .map_err(fail)
    }

    pub(super) fn write(&self, data: &[u8]) -> Result<(), Error> {
        if let Some(dir) = self.real.parent() {
            fs::create_dir_all(dir).map_err(|e| path_error("mkdir", dir, &e))?;
        }
        fsutil::write_file_atomic(&self.real, data, self.mode).map_err(msg)
    }

    pub(super) fn delete(&self) -> Result<(), Error> {
        fs::remove_file(&self.path).map_err(|e| path_error("remove", &self.path, &e))
    }

    /// `<path>.graphify-bak`, made only when nothing has that name.
    pub(super) fn backup(&self) -> Result<(), Error> {
        let Some(data) = &self.data else {
            return Ok(());
        };
        let mut name = self.path.clone().into_os_string();
        name.push(".graphify-bak");
        let bak = PathBuf::from(name);
        let made = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(self.mode)
            .open(&bak)
            .and_then(|mut f| f.write_all(data));
        match made {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
                Err(path_error("write", &bak, &e))
            }
            _ => Ok(()),
        }
    }
}

// ---- settings.json ----

/// The file of a project with no settings.
fn fresh(hook: &Hook) -> Vec<u8> {
    let (event, entry) = (hook.events[0], hook.entry);
    format!("{{\n  \"hooks\": {{\n    \"{event}\": [\n      {entry}\n    ]\n  }}\n}}\n")
        .into_bytes()
}

/// The new content of settings.json: `None` for no change, `Some(None)` to delete the file.
pub(super) fn edit_settings(
    f: &File,
    hook: &Hook,
    install: bool,
) -> Result<Option<Option<Vec<u8>>>, Error> {
    let Some(data) = &f.data else {
        return Ok(install.then(|| Some(fresh(hook))));
    };
    let refuse = |why: &str| refusal(f, why);
    let bom = if data.starts_with(BOM) { BOM.len() } else { 0 };
    let mut body = data[bom..].to_vec();
    let mut found = parse(&body, hook).map_err(refuse)?;
    if install {
        if found.ours(&body, &hook.events[..1], hook.words).is_some() {
            return Ok(None);
        }
        body = add_entry(&body, &found, hook);
    } else {
        if data == &fresh(hook) && !f.path.is_symlink() {
            return Ok(Some(None));
        }
        let mut removed = 0;
        while let Some(levels) = found.ours(&body, hook.events, hook.words) {
            if removed == MAX_REMOVALS {
                return Err(refuse(TOO_MANY));
            }
            body.drain(cut(&body, &levels));
            found = parse(&body, hook).map_err(refuse)?;
            removed += 1;
        }
        if removed == 0 {
            return Ok(None);
        }
    }
    parse(&body, hook).map_err(|_| refuse("the edited file would not be valid"))?;
    let mut new = data[..bom].to_vec();
    new.extend_from_slice(&body);
    Ok(Some(Some(new)))
}

fn refusal(f: &File, why: &str) -> Error {
    msg(format!(
        "{}: {why}; nothing changed. Fix the file and run again",
        f.path.display()
    ))
}

/// Kilo's config with the plugin `uri` in, or out of, its `plugin` array; changes as
/// [`edit_settings`] gives them.
pub(super) fn edit_plugins(
    f: &File,
    uri: &str,
    install: bool,
) -> Result<Option<Option<Vec<u8>>>, Error> {
    let mut quoted = Vec::new();
    gostd::json::append_string(&mut quoted, uri.as_bytes(), false);
    let quoted = go_lossy(&quoted);
    let fresh = format!("{{\n  \"plugin\": [\n    {quoted}\n  ]\n}}\n").into_bytes();
    let Some(data) = &f.data else {
        return Ok(install.then_some(Some(fresh)));
    };
    if !install && data == &fresh && !f.path.is_symlink() {
        return Ok(Some(None));
    }
    let bom = if data.starts_with(BOM) { BOM.len() } else { 0 };
    let mut body = data[bom..].to_vec();
    let ours = |body: &[u8], v: &Range<usize>| {
        gostd::json::unmarshal::<String>(&body[v.clone()]).is_ok_and(|s| s == uri)
    };
    if install {
        let (root, list) = plugin_list(f, &body, "plugin")?;
        body = match list {
            Some((_, list)) if list.values.iter().any(|v| ours(&body, v)) => return Ok(None),
            Some((_, list)) => insert(&body, &list, &quoted),
            None => insert(&body, &root, &format!("\"plugin\":[{quoted}]")),
        };
    } else {
        let mut removed = 0;
        // every entry; upstream also reads `plugins` in OpenCode's config
        for key in ["plugin", "plugins"] {
            while let (root, Some((member, list))) = plugin_list(f, &body, key)? {
                let Some(i) = list.values.iter().position(|v| ours(&body, v)) else {
                    break;
                };
                if removed == MAX_REMOVALS {
                    return Err(refusal(f, TOO_MANY));
                }
                body.drain(cut(&body, &vec![(root, member), (list, i)]));
                removed += 1;
            }
        }
        if removed == 0 {
            return Ok(None);
        }
    }
    parse_root(&body).map_err(|_| refusal(f, "the edited file would not be valid"))?;
    Ok(Some(Some([&data[..bom], &body].concat())))
}

/// The `plugin` entries of Kilo's config; `None` when there is none or it cannot be read.
pub(super) fn plugin_entries(f: &File) -> Option<Vec<String>> {
    let data = f.data.as_ref()?;
    let body = data.strip_prefix(BOM).unwrap_or(data);
    parse_root(body).ok()?;
    let entries = ["plugin", "plugins"]
        .iter()
        .filter_map(|key| plugin_list(f, body, key).ok()?.1)
        .flat_map(|(_, list)| list.values)
        .filter_map(|v| gostd::json::unmarshal::<String>(&body[v]).ok())
        .collect();
    Some(entries)
}

/// The config's root and, when it has one, the index and node of its `key` array.
fn plugin_list(f: &File, body: &[u8], key: &str) -> Result<(Node, Option<(usize, Node)>), Error> {
    let root = parse_root(body).map_err(|why| refusal(f, why))?;
    let list = match root.get(key) {
        Some(i) => Some((
            i,
            node(body, root.values[i].clone())
                .filter(|l| body[l.at.start] == b'[')
                .ok_or_else(|| refusal(f, &format!("\"{key}\" is not an array")))?,
        )),
        None => None,
    };
    Ok((root, list))
}

/// The values of one object or array, as `(name, address, length)`; an element's name is empty.
#[derive(Default)]
struct Items {
    object: bool,
    found: Vec<(String, usize, usize)>,
}

impl Unmarshal for Items {
    const GO_TYPE: &'static str = "any";

    fn unmarshal_json(&mut self, d: &mut DecodeState<'_>) -> Result<(), gostd::json::Error> {
        let found = &mut self.found;
        let mut push = |name: String, v: &[u8]| found.push((name, v.as_ptr() as usize, v.len()));
        if self.object {
            d.read_object(|d, name| {
                push(name, d.raw_value()?);
                Ok(())
            })
        } else {
            d.read_array(|d, _| {
                push(String::new(), d.raw_value()?);
                Ok(())
            })
        }
    }
}

/// A container (its byte range in the file) and its values' names and ranges.
struct Node {
    at: Range<usize>,
    names: Vec<String>,
    values: Vec<Range<usize>>,
}

impl Node {
    /// The value of the last member `name`, as a JSON reader takes it.
    fn get(&self, name: &str) -> Option<usize> {
        self.names.iter().rposition(|n| n == name)
    }
}

/// The container at `at` of the valid JSON `b`; `None` for a scalar.
fn node(b: &[u8], at: Range<usize>) -> Option<Node> {
    let object = match b[at.start] {
        b'{' => true,
        b'[' => false,
        _ => return None,
    };
    let mut items = Items {
        object,
        found: Vec::new(),
    };
    unmarshal_into(&b[at.clone()], &mut items).ok()?;
    let base = b.as_ptr() as usize;
    let (names, values) = items
        .found
        .into_iter()
        .map(|(n, p, len)| (n, p - base..p - base + len))
        .unzip();
    Some(Node { at, names, values })
}

/// The parts of a settings file the edit needs.
struct Settings {
    root: Node,
    hooks: Option<Node>,
}

/// The top-level object of a JSON file; refuses anything else.
fn parse_root(b: &[u8]) -> Result<Node, &'static str> {
    if std::str::from_utf8(b).is_err() || !valid(b) {
        return Err("not valid JSON (comments and trailing commas are not supported)");
    }
    let start = skip_ws(b, 0);
    let end = b.len() - b.iter().rev().take_while(|c| is_ws(**c)).count();
    node(b, start..end)
        .filter(|_| b[start] == b'{')
        .ok_or("the top level is not an object")
}

/// Refuses anything the edit of `hook` could damage or misread.
fn parse(b: &[u8], hook: &Hook) -> Result<Settings, &'static str> {
    let root = parse_root(b)?;
    if root.names.iter().filter(|n| *n == "hooks").count() > 1 {
        return Err("\"hooks\" appears twice");
    }
    let Some(i) = root.get("hooks") else {
        return Ok(Settings { root, hooks: None });
    };
    let hooks = node(b, root.values[i].clone())
        .filter(|n| b[n.at.start] == b'{')
        .ok_or("\"hooks\" is not an object")?;
    let mut seen = HashSet::new();
    if !hooks.names.iter().all(|n| seen.insert(n)) {
        return Err("a hook event appears twice");
    }
    let edited = |name: &str| !hook.other_members || hook.events.contains(&name);
    if hooks
        .names
        .iter()
        .zip(&hooks.values)
        .any(|(n, v)| edited(n) && b[v.start] != b'[')
    {
        return Err("a hook event is not an array");
    }
    let twice = |group: Node| group.names.iter().filter(|n| *n == "hooks").count() > 1;
    if hooks
        .values
        .iter()
        .filter_map(|v| node(b, v.clone()))
        .flat_map(|list| list.values)
        .any(|v| node(b, v).is_some_and(twice))
    {
        return Err("\"hooks\" appears twice in a matcher group");
    }
    Ok(Settings {
        root,
        hooks: Some(hooks),
    })
}

/// A container and the index of one of its values, for each level from the root down.
type Levels = Vec<(Node, usize)>;

impl Settings {
    /// The path to the first entry of ours under `events`.
    fn ours(&self, b: &[u8], events: &[&str], words: &[&str]) -> Option<Levels> {
        let hooks = self.hooks.as_ref()?;
        for event in events {
            let Some(e) = hooks.get(event) else { continue };
            let groups = node(b, hooks.values[e].clone())?;
            for (g, at) in groups.values.iter().enumerate() {
                let Some(group) = node(b, at.clone()) else {
                    continue;
                };
                let Some(list) = group
                    .get("hooks")
                    .and_then(|i| node(b, group.values[i].clone()))
                    .filter(|l| b[l.at.start] == b'[')
                else {
                    continue;
                };
                let found = list.values.iter().position(|v| {
                    node(b, v.clone()).is_some_and(|entry| is_ours(b, &entry, words))
                });
                if let Some(i) = found {
                    let root = node(b, self.root.at.clone())?;
                    let h = root.get("hooks")?;
                    let hooks = node(b, hooks.at.clone())?;
                    return Some(vec![(root, h), (hooks, e), (groups, g), (list, i)]);
                }
            }
        }
        None
    }
}

/// A `"type": "command"` entry whose whole command is `graphify <ours> [--strict]`.
/// Anything more (a shell operator, another word) may be the user's, so it is not ours.
fn is_ours(b: &[u8], entry: &Node, ours: &[&str]) -> bool {
    let string = |name: &str| {
        let v = &b[entry.values[entry.get(name)?].clone()];
        gostd::json::unmarshal::<String>(v).ok()
    };
    if string("type").as_deref() != Some("command") {
        return false;
    }
    let Some(command) = string("command") else {
        return false;
    };
    let command = trim_space(&command);
    let (exe, rest) = match command.chars().next() {
        Some(q @ ('"' | '\'')) => command[1..]
            .split_once(q)
            // Double quotes still expand.
            .filter(|(exe, rest)| {
                rest.starts_with([' ', '\t']) && (q == '\'' || !exe.contains(['$', '`', '\\']))
            }),
        _ => command.split_once([' ', '\t']).filter(|(exe, _)| {
            !exe.contains([
                ';', '&', '|', '<', '>', '(', ')', '$', '`', '"', '\'', '\\', '\n', '\r', '=', '#',
            ])
        }),
    }
    .unwrap_or_default();
    let words: Vec<&str> = rest.split([' ', '\t']).filter(|w| !w.is_empty()).collect();
    exe.rsplit('/').next() == Some("graphify")
        && words.strip_suffix(&["--strict"]).unwrap_or(&words) == ours
}

fn is_ws(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\r' | b'\n')
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while b.get(i).is_some_and(|c| is_ws(*c)) {
        i += 1;
    }
    i
}

/// `b` with `item` as the first value of `c`, laid out as the one that was first. An empty
/// container gets a space before the item: [`cut`] then knows to keep the container.
fn insert(b: &[u8], c: &Node, item: &str) -> Vec<u8> {
    let open = c.at.start + 1;
    let ws = &b[open..skip_ws(b, open)];
    let mut new = b[..open].to_vec();
    if c.values.is_empty() {
        new.push(b' ');
        new.extend_from_slice(item.as_bytes());
    } else {
        new.extend_from_slice(ws);
        new.extend_from_slice(item.as_bytes());
        new.push(b',');
    }
    new.extend_from_slice(&b[open..]);
    new
}

fn add_entry(b: &[u8], s: &Settings, hook: &Hook) -> Vec<u8> {
    let (event, entry) = (hook.events[0], hook.entry);
    let Some(hooks) = &s.hooks else {
        return insert(b, &s.root, &format!("\"hooks\":{{\"{event}\":[{entry}]}}"));
    };
    match hooks
        .get(event)
        .and_then(|i| node(b, hooks.values[i].clone()))
    {
        Some(list) => insert(b, &list, entry),
        None => insert(b, hooks, &format!("\"{event}\":[{entry}]")),
    }
}

/// The bytes to drop to remove the value `levels` leads to, the reverse of [`insert`]. A
/// container that held nothing else goes too, unless it was empty before we filled it.
fn cut(b: &[u8], levels: &Levels) -> Range<usize> {
    for (depth, (c, i)) in levels.iter().enumerate().rev() {
        let (i, open) = (*i, c.at.start + 1);
        let comma = |k: usize| skip_ws(b, c.values[k].end);
        // Where value `k` starts: at its name, in an object.
        let start = |k: usize| skip_ws(b, if k == 0 { open } else { comma(k - 1) + 1 });
        if c.values.len() > 1 {
            return if i + 1 < c.values.len() {
                let from = if i == 0 { open } else { comma(i - 1) + 1 };
                from..comma(i) + 1
            } else {
                comma(i - 1)..c.values[i].end
            };
        }
        if b[open] == b' ' && start(0) == open + 1 {
            return open..c.values[0].end;
        }
        if depth == 0 {
            return start(0)..c.values[0].end;
        }
    }
    0..0
}

// ---- CLAUDE.md / AGENTS.md ----

/// Upstream `_claude_instructions_file`: an existing CLAUDE.md wins; AGENTS.md when no
/// CLAUDE.md-style file here or above (the user's own excepted) stops Claude Code reading it.
fn instructions_file(cwd: &Path, configs: &[PathBuf]) -> PathBuf {
    const MD: [&str; 2] = ["CLAUDE.md", ".claude/CLAUDE.md"];
    let find = |names: &[&str]| names.iter().map(|n| cwd.join(n)).find(|p| p.is_file());
    if let Some(p) = find(&MD) {
        return p;
    }
    // Upstream takes one user file: $CLAUDE_CONFIG_DIR's, else ~/.claude's.
    let user = configs.last().map(|c| c.join("CLAUDE.md"));
    let blocked = cwd.ancestors().any(|d| {
        [MD[0], MD[1], "CLAUDE.local.md"].iter().any(|n| {
            let p = d.join(n);
            p.is_file() && !user.as_ref().is_some_and(|u| same(&p, u))
        })
    });
    (!blocked)
        .then(|| find(&["AGENTS.md", ".claude/AGENTS.md"]))
        .flatten()
        .unwrap_or_else(|| cwd.join(MD[0]))
}

fn has_section(data: &[u8]) -> bool {
    data.strip_prefix(BOM)
        .unwrap_or(data)
        .split(|c| *c == b'\n')
        .any(|l| std::str::from_utf8(l).is_ok_and(|l| trim_space(l) == "## graphify"))
}

/// The file with the section appended after a blank line. A file with no final newline gets
/// none after the section either, which tells [`remove_section`] to take both newlines back; an
/// existing empty file gets the section alone without one, which tells uninstall to keep it.
fn add_section(old: Option<&[u8]>) -> Vec<u8> {
    let data = old.unwrap_or_default();
    let nl = if data.windows(2).any(|w| w == b"\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let section = SECTION.replace('\n', nl);
    let short = &section.as_bytes()[..section.len() - nl.len()];
    let mut new = data.to_vec();
    if old.is_some_and(<[u8]>::is_empty) {
        new.extend_from_slice(short);
    } else if data.is_empty() || data == BOM {
        new.extend_from_slice(section.as_bytes());
    } else if data.ends_with(b"\n") {
        new.extend_from_slice(nl.as_bytes());
        new.extend_from_slice(section.as_bytes());
    } else {
        new.extend_from_slice(nl.repeat(2).as_bytes());
        new.extend_from_slice(short);
    }
    new
}

/// Where `data` holds `section` exactly as [`add_section`] wrote it, and the line ending it has
/// there. Either ending is tried: the file's own may have changed with what was added to it. The
/// range ends at the end of the file when the section was written without its final newline.
fn find_section(data: &[u8], section: &str) -> Option<(Range<usize>, &'static str)> {
    let line_start = |at: usize| at == 0 || data[at - 1] == b'\n' || data[..at] == *BOM;
    for nl in ["\r\n", "\n"] {
        let section = section.replace('\n', nl);
        let full = section.as_bytes();
        if let Some((at, _)) = data
            .windows(full.len())
            .enumerate()
            .find(|(at, w)| *w == full && line_start(*at))
        {
            return Some((at..at + full.len(), nl));
        }
        let short = &full[..full.len() - nl.len()];
        if data.ends_with(short) && line_start(data.len() - short.len()) {
            return Some((data.len() - short.len()..data.len(), nl));
        }
    }
    None
}

/// `data` with the released section `old` replaced by [`SECTION`], framed as `old` was.
fn upgrade_section(data: &[u8], old: &str) -> Option<Vec<u8>> {
    let (at, nl) = find_section(data, old)?;
    let mut section = SECTION.replace('\n', nl);
    if !data[at.clone()].ends_with(nl.as_bytes()) {
        section.truncate(section.len() - nl.len());
    }
    let mut new = data.to_vec();
    new.splice(at, section.bytes());
    Some(new)
}

/// `data` without the section, current or released, or `None`.
fn remove_section(data: &[u8]) -> Option<Vec<u8>> {
    let (at, nl) = std::iter::once(&SECTION)
        .chain(OLD_SECTIONS)
        .find_map(|s| find_section(data, s))?;
    if data[at.clone()].ends_with(nl.as_bytes()) {
        // The blank line before is ours when a whole line is left without it.
        let keep = match data[..at.start].strip_suffix(nl.as_bytes()) {
            Some(before) if before.ends_with(b"\n") => before.len(),
            _ => at.start,
        };
        let mut new = data.to_vec();
        new.drain(keep..at.end);
        return Some(new);
    }
    let before = &data[..at.start];
    if before.is_empty() {
        return Some(Vec::new());
    }
    before
        .strip_suffix(nl.repeat(2).as_bytes())
        .map(<[u8]>::to_vec)
}
