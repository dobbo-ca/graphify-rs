//! `graphify claude install|uninstall` (#354, D-250): the search hook in the current project's
//! `.claude/settings.json` and a `## graphify` section in its instructions file. Upstream 0.9.126
//! `install.py` `claude_install`. The settings file is spliced, never re-encoded: every byte
//! outside our own entry stays.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write as _};
use std::ops::Range;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use gostd::json::{DecodeState, Unmarshal, unmarshal_into, valid};
use gostd::strings::trim_space;

use super::{Error, Out, msg, path_error};
use crate::fsutil;

const ENTRY: &str = r#"{"matcher":"Bash|Grep","hooks":[{"type":"command","command":"graphify hook-guard search","timeout":10}]}"#;

// ponytail: uninstall removes only this exact text; keep old texts in a list once it changes.
const SECTION: &str = r#"## graphify

This project has a knowledge graph at graphify-out/ with god nodes, community structure, and cross-file relationships.

Rules:
- When graphify-out/graph.json exists, run `graphify ask "<question>"` before your first grep, search or source-file read for a codebase question, and put this rule in every subagent prompt that explores code. Read raw files only for lines the graph or an earlier read already located. Use `graphify path "<A>" "<B>"` for relationships and `graphify explain "<node>"` for one node; `graphify query "<regex>"` finds nodes by name. When the answer is under a Markdown heading, `graphify section "<heading>"` prints that section's text, so the .md need not be opened. These return a scoped subgraph, usually much smaller than GRAPH_REPORT.md or raw grep output.
- Read graphify-out/GRAPH_REPORT.md only for broad architecture review or when ask/path/explain do not surface enough context.
- After modifying code, run `graphify update .` to keep the graph current (AST-only, no API cost).
- A committed graphify-out/graph.json is rewritten whole on every build, so a large diff to it in a pull request is expected. Do not flag it as churn or suggest skipping the graph rebuild or its hooks.
"#;

const BOM: &[u8] = b"\xef\xbb\xbf";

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
    configs.extend(
        std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from),
    );

    // Everything is read, checked and computed before the first write, so a refusal changes
    // nothing. settings.json is written first, the instructions file last.
    let claude_dir = cwd.join(".claude");
    if configs
        .iter()
        .any(|c| same(&claude_dir, c) || same(&cwd, c))
    {
        return Err(global(&claude_dir));
    }
    let settings = File::open(claude_dir.join("settings.json"), &configs)?;
    let new_settings = edit_settings(&settings, install)?;

    let mut docs = Vec::new();
    if install {
        let md = File::open(instructions_file(&cwd, &configs), &configs)?;
        let old = md.data.clone().unwrap_or_default();
        if has_section(&old) {
            w!(
                stdout,
                "{} already has a ## graphify section; left as is\n",
                md.path.display()
            )?;
        } else {
            docs.push((md, Some(add_section(&old))));
        }
    } else {
        for name in [
            "CLAUDE.md",
            ".claude/CLAUDE.md",
            "CLAUDE.local.md",
            ".claude/CLAUDE.local.md",
            "AGENTS.md",
            ".claude/AGENTS.md",
        ] {
            if !cwd.join(name).is_file() {
                continue;
            }
            let md = File::open(cwd.join(name), &configs)?;
            // Two names can be one file: the first one does the work.
            if docs
                .iter()
                .any(|(d, _): &(File, _)| same(&d.real, &md.real))
            {
                continue;
            }
            let old = md.data.clone().unwrap_or_default();
            match remove_section(&old) {
                // A file that held only our section goes; a link stays and is emptied.
                Some(new) => {
                    let keep = !new.is_empty() || md.path.is_symlink();
                    docs.push((md, keep.then_some(new)));
                }
                None if has_section(&old) => w!(
                    stdout,
                    "the ## graphify section of {} is not the text this command writes; left as is\n",
                    md.path.display()
                )?,
                None => {}
            }
        }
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

fn global(path: &Path) -> Error {
    msg(format!(
        "{} is the user-global Claude configuration; run this inside a project (nothing changed)",
        path.display()
    ))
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

/// A project file: the name it was asked by, the file its links lead to, and what is there.
struct File {
    path: PathBuf,
    real: PathBuf,
    data: Option<Vec<u8>>,
    mode: u32,
}

impl File {
    /// Refuses a file that leads into a `configs` directory, or a link with no target.
    fn open(path: PathBuf, configs: &[PathBuf]) -> Result<File, Error> {
        let real = match fs::symlink_metadata(&path) {
            Ok(_) => fs::canonicalize(&path).map_err(|e| path_error("resolve", &path, &e))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => path.clone(),
            Err(e) => return Err(path_error("lstat", &path, &e)),
        };
        let parent = real.parent().unwrap_or(&real);
        let name = path.file_name().unwrap_or_default();
        if configs
            .iter()
            .any(|c| same(parent, c) || same(&real, &c.join(name)))
        {
            return Err(global(&path));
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

    fn write(&self, data: &[u8]) -> Result<(), Error> {
        if let Some(dir) = self.real.parent() {
            fs::create_dir_all(dir).map_err(|e| path_error("mkdir", dir, &e))?;
        }
        fsutil::write_file_atomic(&self.real, data, self.mode).map_err(msg)
    }

    fn delete(&self) -> Result<(), Error> {
        fs::remove_file(&self.path).map_err(|e| path_error("remove", &self.path, &e))
    }

    /// `<path>.graphify-bak`, made only when nothing has that name.
    fn backup(&self) -> Result<(), Error> {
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
fn fresh() -> Vec<u8> {
    format!("{{\n  \"hooks\": {{\n    \"PreToolUse\": [\n      {ENTRY}\n    ]\n  }}\n}}\n")
        .into_bytes()
}

/// The new content of settings.json: `None` for no change, `Some(None)` to delete the file.
fn edit_settings(f: &File, install: bool) -> Result<Option<Option<Vec<u8>>>, Error> {
    let Some(data) = &f.data else {
        return Ok(install.then(|| Some(fresh())));
    };
    let refuse = |why: &str| {
        msg(format!(
            "{}: {why}; nothing changed. Fix the file and run again",
            f.path.display()
        ))
    };
    let bom = if data.starts_with(BOM) { BOM.len() } else { 0 };
    let mut body = data[bom..].to_vec();
    let mut found = parse(&body).map_err(refuse)?;
    if install {
        if found.ours(&body, &["PreToolUse"], true).is_some() {
            return Ok(None);
        }
        body = add_entry(&body, &found);
    } else {
        if data == &fresh() && !f.path.is_symlink() {
            return Ok(Some(None));
        }
        let mut changed = false;
        while let Some(levels) = found.ours(&body, &["PreToolUse", "SessionStart"], false) {
            body.drain(cut(&body, &levels));
            found = parse(&body).map_err(refuse)?;
            changed = true;
        }
        if !changed {
            return Ok(None);
        }
    }
    parse(&body).map_err(|_| refuse("the edited file would not be valid"))?;
    let mut new = data[..bom].to_vec();
    new.extend_from_slice(&body);
    Ok(Some(Some(new)))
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

/// Refuses anything the edit could damage or misread.
fn parse(b: &[u8]) -> Result<Settings, &'static str> {
    if std::str::from_utf8(b).is_err() || !valid(b) {
        return Err("not valid JSON (comments and trailing commas are not supported)");
    }
    let start = skip_ws(b, 0);
    let end = b.len() - b.iter().rev().take_while(|c| is_ws(**c)).count();
    let root = node(b, start..end)
        .filter(|_| b[start] == b'{')
        .ok_or("the top level is not an object")?;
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
    if hooks.values.iter().any(|v| b[v.start] != b'[') {
        return Err("a hook event is not an array");
    }
    Ok(Settings {
        root,
        hooks: Some(hooks),
    })
}

/// A container and the index of one of its values, for each level from the root down.
type Levels = Vec<(Node, usize)>;

impl Settings {
    /// The path to the first entry of ours under `events`; with `search`, a search guard only.
    fn ours(&self, b: &[u8], events: &[&str], search: bool) -> Option<Levels> {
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
                    node(b, v.clone()).is_some_and(|entry| is_ours(b, &entry, search))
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

/// A `"type": "command"` entry whose command runs `graphify hook-guard`.
fn is_ours(b: &[u8], entry: &Node, search: bool) -> bool {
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
        Some(q @ ('"' | '\'')) => command[1..].split_once(q),
        _ => command.split_once([' ', '\t']),
    }
    .unwrap_or_default();
    let mut words = rest.split([' ', '\t']).filter(|w| !w.is_empty());
    exe.rsplit('/').next() == Some("graphify")
        && words.next() == Some("hook-guard")
        && (!search || words.next() == Some("search"))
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

fn add_entry(b: &[u8], s: &Settings) -> Vec<u8> {
    let Some(hooks) = &s.hooks else {
        return insert(
            b,
            &s.root,
            &format!("\"hooks\":{{\"PreToolUse\":[{ENTRY}]}}"),
        );
    };
    match hooks
        .get("PreToolUse")
        .and_then(|i| node(b, hooks.values[i].clone()))
    {
        Some(list) => insert(b, &list, ENTRY),
        None => insert(b, hooks, &format!("\"PreToolUse\":[{ENTRY}]")),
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

/// The line ending of `data` and [`SECTION`] with it.
fn section_for(data: &[u8]) -> (&'static str, String) {
    if data.windows(2).any(|w| w == b"\r\n") {
        ("\r\n", SECTION.replace('\n', "\r\n"))
    } else {
        ("\n", SECTION.to_string())
    }
}

/// `data` with the section appended after a blank line. A file with no final newline gets none
/// after the section either, which tells [`remove_section`] to take both newlines back.
fn add_section(data: &[u8]) -> Vec<u8> {
    let (nl, section) = section_for(data);
    let mut new = data.to_vec();
    if data.is_empty() || data == BOM {
        new.extend_from_slice(section.as_bytes());
    } else if data.ends_with(b"\n") {
        new.extend_from_slice(nl.as_bytes());
        new.extend_from_slice(section.as_bytes());
    } else {
        new.extend_from_slice(nl.repeat(2).as_bytes());
        new.extend_from_slice(&section.as_bytes()[..section.len() - nl.len()]);
    }
    new
}

/// `data` without the section exactly as [`add_section`] wrote it, or `None`.
fn remove_section(data: &[u8]) -> Option<Vec<u8>> {
    let (nl, section) = section_for(data);
    let full = section.as_bytes();
    let line_start = |at: usize| at == 0 || data[at - 1] == b'\n' || data[..at] == *BOM;
    let cut = match data
        .windows(full.len())
        .enumerate()
        .find(|(at, w)| *w == full && line_start(*at))
    {
        Some((at, _)) => {
            let blank = data[..at].ends_with(nl.repeat(2).as_bytes());
            at - if blank { nl.len() } else { 0 }..at + full.len()
        }
        None => {
            let mut tail = nl.repeat(2).into_bytes();
            tail.extend_from_slice(&full[..full.len() - nl.len()]);
            data.strip_suffix(tail.as_slice())?;
            data.len() - tail.len()..data.len()
        }
    };
    let mut new = data.to_vec();
    new.drain(cut);
    Some(new)
}
