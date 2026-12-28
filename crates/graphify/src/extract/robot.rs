//! D-484: upstream `extract_robot` (`extractors/robot.py`): test cases, user keywords, imports
//! and keyword calls of a .robot/.resource file. Upstream parses with `robot.api`; this reads the
//! same line format (space, tab or pipe separated cells, `...` continuations) by hand.
//! ponytail: English section and setting names only (no `Language:` files).

use crate::fasthash::{HashMap, HashSet};

use gostd::strings::{fields, to_lower, trim_space};
use gostd::unicode::is_space;

use super::builder::Builder;
use super::extract::Result;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Loc, Relation, line};

/// Upstream `_ROBOT_STDLIBS`: imports of these are noise.
const STDLIBS: &[&str] = &[
    "BuiltIn",
    "Collections",
    "DateTime",
    "Dialogs",
    "Easter",
    "OperatingSystem",
    "Process",
    "Remote",
    "Reserved",
    "Screenshot",
    "String",
    "Telnet",
    "XML",
];

/// First cells of the statements that call nothing.
const NOT_CALLS: &[&str] = &[
    "FOR", "IF", "ELSE", "ELSE IF", "WHILE", "TRY", "EXCEPT", "FINALLY", "END", "GROUP", "VAR",
    "RETURN", "CONTINUE", "BREAK",
];

/// A cell and its line.
type Cell<'a> = (&'a str, i64);

/// A test case or a user keyword with its body statements.
struct Block<'a> {
    test: bool,
    name: &'a str,
    line: i64,
    body: Vec<Vec<Cell<'a>>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Section {
    Other,
    Settings,
    Tests,
    Keywords,
}

/// The cells of one line: pipe separated when it starts with `| `, else separated by a tab or
/// by two or more whitespace characters.
fn cells(text: &str) -> Vec<&str> {
    let text = text.trim_end_matches(is_space);
    let mut out = Vec::new();
    let mut start = 0;
    if let Some(rest) = text
        .strip_prefix('|')
        .filter(|r| r.chars().next().is_none_or(is_space))
    {
        let rest = rest.trim_start_matches(is_space);
        for (i, _) in rest.match_indices('|') {
            if rest[..i].chars().next_back().is_none_or(is_space)
                && rest[i + 1..].chars().next().is_none_or(is_space)
            {
                out.push(trim_space(&rest[start..i]));
                start = i + 1;
            }
        }
        out.push(trim_space(&rest[start..]));
        return out;
    }
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if !is_space(c) {
            continue;
        }
        let (mut end, mut n) = (i + c.len_utf8(), 1);
        while let Some((j, d)) = chars.next_if(|(_, d)| is_space(*d)) {
            (end, n) = (j + d.len_utf8(), n + 1);
        }
        if n > 1 || c == '\t' {
            out.push(&text[start..i]);
            start = end;
        }
    }
    out.push(&text[start..]);
    if let Some(first) = out.first_mut() {
        *first = first.trim_start_matches(is_space);
    }
    out
}

/// The statements of the file: one line and its `...` continuations, comments dropped.
fn statements(text: &str) -> Vec<Vec<Cell<'_>>> {
    let mut out: Vec<Vec<Cell>> = Vec::new();
    for (n, text) in (1..).zip(text.split('\n')) {
        let mut c = cells(text);
        if let Some(k) = c.iter().position(|c| c.starts_with('#')) {
            c.truncate(k);
        }
        while c.last().is_some_and(|c| c.is_empty()) {
            c.pop();
        }
        let Some(k) = c.iter().position(|c| !c.is_empty()) else {
            continue;
        };
        let more = c[k] == "...";
        if more {
            c.drain(..=k);
            if c.is_empty() {
                c.push("");
            }
        }
        let c = c.into_iter().map(|c| (c, n));
        match out.last_mut() {
            Some(last) if more => last.extend(c),
            _ => out.push(c.collect()),
        }
    }
    out
}

/// A setting name, lowercased with single spaces.
fn setting(name: &str) -> String {
    to_lower(&fields(name).join(" "))
}

/// Robot `is_assign`: `${x}`, `@{x}`, `&{x}`, with `[item]`s and a trailing `=`.
fn is_assign(cell: &str) -> bool {
    let s = cell
        .strip_suffix('=')
        .map_or(cell, |s: &str| s.trim_end_matches(is_space));
    let Some(rest) = s.strip_prefix(['$', '@', '&']) else {
        return false;
    };
    if !rest.starts_with('{') {
        return false;
    }
    let (mut depth, mut item) = (0usize, false);
    for c in rest.chars() {
        match c {
            '{' | '[' if depth == 0 => {
                if item && c != '[' {
                    return false;
                }
                depth = 1;
            }
            _ if depth == 0 => return false,
            '{' | '[' => depth += 1,
            '}' | ']' => {
                depth -= 1;
                item |= depth == 0;
            }
            _ => {}
        }
    }
    depth == 0
}

/// Upstream `_resolve_robot_import`: the corpus path an import names, `None` when it holds a
/// variable other than `${CURDIR}`, `${EXECDIR}` or `${/}`, is absolute or leaves the scan root:
/// `make_id` drops a leading `../` or `/`, so its id would name a file inside the root.
fn import_path(raw: &str, rel: &str) -> Option<String> {
    let (mut s, mut rest, mut anchored) = (String::new(), raw, false);
    while let Some((head, tail)) = rest.split_once("${") {
        let Some((name, tail)) = tail.split_once('}') else {
            break;
        };
        s.push_str(head);
        match to_lower(&name.replace([' ', '_'], "")).as_str() {
            "/" => s.push('/'),
            "curdir" => {
                s.push_str(&gostd::filepath::dir(rel));
                anchored = true;
            }
            "execdir" => {
                s.push('.');
                anchored = true;
            }
            _ => return None,
        }
        rest = tail;
    }
    s.push_str(rest);
    // Windows suites write `..\\res\\c.robot`; `clean` folds the doubled separator.
    let s = s.replace('\\', "/");
    if s.contains("%{") {
        return None;
    }
    let path = if anchored || gostd::filepath::is_abs(&s) {
        gostd::filepath::clean(&s)
    } else {
        gostd::filepath::join(&[&gostd::filepath::dir(rel), &s])
    };
    let outside = gostd::filepath::is_abs(&path) || path.split('/').next() == Some("..");
    (!outside).then_some(path)
}

/// Upstream `_kw_id`: Robot matches keywords by case, space and underscore insensitive name.
fn kw_id(name: &str) -> String {
    make_id(&[&name.replace([' ', '_'], "")])
}

/// The builder with upstream's one edge per (source, target, relation).
struct Out {
    b: Builder,
    seen: HashSet<(String, String, Relation)>,
}

impl Out {
    fn edge(&mut self, source: &str, target: &str, relation: Relation, loc: Loc) {
        if source.is_empty()
            || target.is_empty()
            || source == target
            || !self
                .seen
                .insert((source.to_string(), target.to_string(), relation))
        {
            return;
        }
        self.b.res.edges.push(Edge {
            source: source.into(),
            target: target.into(),
            relation,
            confidence: Confidence::EXTRACTED,
            source_file: self.b.src,
            source_location: loc,
            weight: 1.0,
            ..Edge::default()
        });
    }

    /// The call edges for the keyword `cell`: its name without a library prefix, and also
    /// without a BDD prefix.
    fn call(&mut self, source: &str, (name, n): Cell) {
        let name = name.rsplit('.').next().unwrap_or(name);
        let name = trim_space(name);
        self.edge(source, &kw_id(name), Relation::CALLS, line(n));
        for prefix in ["given ", "when ", "then ", "and ", "but "] {
            let head = name.get(..prefix.len());
            if head.is_some_and(|h| h.eq_ignore_ascii_case(prefix)) && name.len() > prefix.len() {
                self.edge(
                    source,
                    &kw_id(&name[prefix.len()..]),
                    Relation::CALLS,
                    line(n),
                );
                break;
            }
        }
    }

    /// A body statement, or a branch of an inline IF, that may call a keyword.
    fn step(&mut self, source: &str, cells: &[Cell]) {
        let not_call = |c: &Cell| NOT_CALLS.contains(&c.0) || fields(c.0) == ["ELSE", "IF"];
        if cells.first().is_some_and(|c| !not_call(c))
            && let Some(&kw) = cells.iter().find(|c| !is_assign(c.0))
        {
            self.call(source, kw);
        }
    }

    /// The calls of the test case or keyword `id`.
    fn block(&mut self, id: &str, block: &Block, suite_template: bool) {
        let setting_of = |s: &[Cell]| {
            let name = s[0].0.strip_prefix('[')?.strip_suffix(']')?;
            Some(setting(name))
        };
        // A `[Template]` anywhere in a test makes all its rows arguments.
        let templated = block.test
            && match block
                .body
                .iter()
                .find(|s| setting_of(s).as_deref() == Some("template") && s.len() <= 2)
            {
                Some(s) => s.get(1).is_some_and(|v| {
                    !v.0.eq_ignore_ascii_case("none") && (!v.0.is_empty() || suite_template)
                }),
                None => suite_template,
            };
        let mut seen: HashSet<String> = HashSet::default();
        for s in &block.body {
            if let Some(name) = setting_of(s) {
                let known = match name.as_str() {
                    "setup" | "teardown" => true,
                    "template" => block.test && s.len() <= 2,
                    _ => false,
                };
                // `[Template]    NONE` switches the template off and calls nothing.
                let off = name == "template"
                    && s.get(1).is_some_and(|v| v.0.eq_ignore_ascii_case("none"));
                if known
                    && seen.insert(name)
                    && !off
                    && let Some(&value) = s.get(1).filter(|v| !v.0.is_empty())
                {
                    self.call(id, value);
                }
                continue;
            }
            // `IF  cond  kw  ELSE IF  cond  kw  ELSE  kw`, assignments before the IF.
            let inline = s
                .iter()
                .position(|c| c.0 == "IF")
                .filter(|&p| s.len() > 2 && s[..p].iter().all(|c| is_assign(c.0)));
            if templated {
                continue;
            }
            let Some(p) = inline else {
                self.step(id, s);
                continue;
            };
            let mut i = (p + 2).min(s.len());
            let mut from = i;
            while i < s.len() {
                let skip = match s[i].0 {
                    "ELSE" => 1,
                    c if fields(c) == ["ELSE", "IF"] => 2,
                    _ => {
                        i += 1;
                        continue;
                    }
                };
                self.step(id, &s[from..i]);
                i = (i + skip).min(s.len());
                from = i;
            }
            self.step(id, &s[from..]);
        }
    }
}

pub(crate) fn extract_robot(rel: &str, src: &[u8]) -> Option<Result> {
    let text = crate::detect::go_lossy(src);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    // Robot reads a resource file without tests or suite settings.
    let resource = crate::langfamily::lang_ext(rel).eq_ignore_ascii_case(".resource");
    let mut o = Out {
        b: Builder::new(rel),
        seen: HashSet::default(),
    };
    let file_id = o.b.file_id.clone();
    let mut section = Section::Other;
    let mut blocks: Vec<Block> = Vec::new();
    let mut open = false;
    let mut suite_template = false;
    let mut once: HashSet<String> = HashSet::default();
    for mut s in statements(text) {
        if s[0].0.starts_with('*') {
            let header = setting(s[0].0.trim_matches(['*', ' ']));
            section = match header.as_str() {
                "settings" | "setting" => Section::Settings,
                "test cases" | "test case" | "tasks" | "task" if !resource => Section::Tests,
                "keywords" | "keyword" => Section::Keywords,
                _ => Section::Other,
            };
            open = false;
            continue;
        }
        match section {
            Section::Other => {}
            Section::Settings => {
                let name = setting(s[0].0).replacen("task ", "test ", 1);
                let Some(&value) = s.get(1).filter(|v| !v.0.is_empty()) else {
                    once.insert(name);
                    continue;
                };
                let n = line(s[0].1);
                match name.as_str() {
                    // Robot rejects a Resource with a second value.
                    "resource" if s.len() > 2 => {}
                    "resource" | "variables" => {
                        if let Some(p) = import_path(value.0, rel) {
                            o.edge(&file_id, &make_id(&[&p]), Relation::IMPORTS, n);
                        }
                    }
                    "library" => {
                        let raw = value.0;
                        if raw.ends_with(".py") || raw.contains(['/', '\\']) {
                            if let Some(mut p) = import_path(raw, rel) {
                                // A package: its bare id is that of a `libs.md` beside it.
                                if !to_lower(&p).ends_with(".py") {
                                    p = gostd::filepath::join(&[&p, "__init__.py"]);
                                }
                                o.edge(&file_id, &make_id(&[&p]), Relation::IMPORTS, n);
                            }
                        } else if !STDLIBS.contains(&raw) {
                            let id = make_id(&["robot_library", raw]);
                            o.b.add_node(&id, raw, n);
                            o.edge(&file_id, &id, Relation::IMPORTS, n);
                        }
                    }
                    "suite setup" | "suite teardown" | "test setup" | "test teardown"
                        if !resource && once.insert(name.clone()) =>
                    {
                        o.call(&file_id, value);
                    }
                    // `once` takes the setting before the NONE test: a later one stays ignored.
                    "test template"
                        if !resource
                            && s.len() <= 2
                            && once.insert(name.clone())
                            && !value.0.eq_ignore_ascii_case("none") =>
                    {
                        suite_template = true;
                        o.call(&file_id, value);
                    }
                    _ => {}
                }
            }
            Section::Tests | Section::Keywords => {
                let (name, n) = s[0];
                if !name.is_empty() {
                    blocks.push(Block {
                        test: section == Section::Tests,
                        name,
                        line: n,
                        body: Vec::new(),
                    });
                    open = true;
                    s.remove(0);
                }
                let k = s.iter().position(|c| !c.0.is_empty()).unwrap_or(s.len());
                s.drain(..k);
                if open
                    && !s.is_empty()
                    && let Some(block) = blocks.last_mut()
                {
                    block.body.push(s);
                }
            }
        }
    }
    // Two tests of one name are two nodes, each with its line in the id.
    let mut names: HashMap<&str, usize> = HashMap::default();
    for block in blocks.iter().filter(|b| b.test) {
        *names.entry(block.name).or_default() += 1;
    }
    for block in &blocks {
        let n = line(block.line);
        let id = if !block.test {
            kw_id(block.name)
        } else if names[block.name] > 1 {
            o.b.id(&[block.name, &format!("L{}", block.line)])
        } else {
            o.b.id(&[block.name])
        };
        if id.is_empty() {
            continue;
        }
        o.b.add_node(&id, block.name, n);
        o.edge(&file_id, &id, Relation::CONTAINS, n);
        o.block(&id, block, suite_template);
    }
    Some(o.b.res)
}
