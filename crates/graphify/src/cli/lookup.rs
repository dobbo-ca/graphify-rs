//! Terse `file:line` lookups: `def`, `callers`, `callees`, `chain`, `importers`, `tests`,
//! `outline` (graphify-rs-a9n.1, graphify-rs-a9n.2) and `show` (graphify-rs-a9n.3).
//!
//! Port of upstream graphify 0.9.127 `graphify/terse.py`. They read graph.json and the source
//! tree, never build, and print one answer per line, as `rg` does. graphify-go has no such
//! commands (`parity/DIVERGENCES.md` D-080).
//!
//! Two upstream flaws are fixed. `FILE:NAME` matches the full relative path, not the basename
//! (`a/x.py:f` no longer finds `b/x.py:f`). The `callers` rg cross-check reports only call
//! syntax in the target's language family, and skips comments, declarations and definitions,
//! and lines whose graph call edge targets a node of the same name.

// These commands have no graphify-go twin, so Go's string semantics (the R7 bans on `trim`,
// `to_lowercase` and friends) buy no parity here.
#![allow(clippy::disallowed_methods)]

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::rc::Rc;

use gostd::filepath::{is_abs, join};
use gostd::json::Value;

use super::gitref::{self, Rev};
use super::main::{
    default_graph_path, load_graph_at, read_rc, read_root_marker, root_usable, strs,
};
use super::{Error, Out};
use crate::detect::go_lossy;
use crate::extract::{is_cpp_header, is_objc};
use crate::idutil::make_id;
use crate::query::{Graph, Link, Node, prefer_named};

pub(crate) const EXIT_AMBIGUOUS: i32 = 3;
pub(crate) const EXIT_NOT_FOUND: i32 = 4;

const IMPORTS: [&str; 2] = ["imports", "imports_from"];
/// Node file types that are prose or evidence about a file, never a code symbol.
const NON_SYMBOL: [&str; 8] = [
    "rationale",
    "section",
    "doc",
    "document",
    "paper",
    "image",
    "video",
    "url",
];
/// The functions Go predeclares.
const GO_BUILTINS: [&str; 18] = [
    "append", "cap", "clear", "close", "complex", "copy", "delete", "imag", "len", "make", "max",
    "min", "new", "panic", "print", "println", "real", "recover",
];
/// A heading is a `document` node (D-421) and still a symbol of its file.
fn is_non_symbol(n: &Node) -> bool {
    !n.is_heading() && NON_SYMBOL.contains(&n.file_type.as_str())
}
/// How many member edges `tests` follows below NAME.
const MEMBER_DEPTH: usize = 8;
/// How many rg misses `callers` prints.
const MISS_CAP: usize = 50;

fn usage(cmd: &str) -> &'static str {
    match cmd {
        "def" => "usage: graphify def NAME [--graph path]",
        "callers" => "usage: graphify callers NAME [--depth N] [--graph path]",
        "callees" => "usage: graphify callees NAME [--graph path]",
        "chain" => "usage: graphify chain FROM TO [--graph path]",
        "importers" => "usage: graphify importers FILE_OR_MODULE [--graph path]",
        "tests" => "usage: graphify tests NAME [--graph path]",
        "show" => "usage: graphify show NAME [--graph path]",
        _ => "usage: graphify outline FILE [--graph path]",
    }
}

struct Opts {
    pos: Vec<String>,
    graph: String,
    depth: usize,
    docs: Option<bool>,
    tests: Option<bool>,
    /// `--ref REV`.
    rev: Option<String>,
    graph_given: bool,
}

/// Which nodes a lookup keeps (graphify-rs-a9n.4): `--no-docs` drops Markdown headings and other
/// prose files, `--no-tests` drops test files. `.graphifyrc` sets the defaults.
#[derive(Clone, Copy)]
pub(super) struct Filter {
    pub docs: bool,
    pub tests: bool,
}

impl Filter {
    pub(super) const ALL: Filter = Filter {
        docs: true,
        tests: true,
    };

    pub(super) fn is_all(self) -> bool {
        self.docs && self.tests
    }

    pub(super) fn keep(self, n: &Node) -> bool {
        (self.docs || !is_doc(n)) && (self.tests || !is_test_path(&n.source_file))
    }

    /// The filter for a graph at `graph_path`: `docs` and `tests` are the command line's
    /// `--docs`/`--no-docs` and `--tests`/`--no-tests`, which beat the `.graphifyrc` in the
    /// graph's root (the directory above `graphify-out`).
    pub(super) fn load(
        graph_path: &str,
        docs: Option<bool>,
        tests: Option<bool>,
        stderr: Out<'_>,
    ) -> Result<Filter, Error> {
        let root = gostd::filepath::dir(&gostd::filepath::dir(graph_path));
        let mut f = Filter::from_rc(&join(&[&root, ".graphifyrc"]), stderr)?;
        f.docs = docs.unwrap_or(f.docs);
        f.tests = tests.unwrap_or(f.tests);
        Ok(f)
    }

    /// A `.graphifyrc`: `key = value` lines, `#` comments, a leading BOM ignored. As upstream
    /// `rcfile.py`, an unknown key is ignored (a newer graphify's key must not break this one)
    /// and a line that cannot be read is warned about on stderr and skipped. The keys are
    /// `no-docs` and `no-tests` (also `no_docs`, `no_tests`); the value is `true` or `false`
    /// (also `yes`/`no`, `on`/`off`, `1`/`0`), in any case.
    fn from_rc(path: &str, stderr: Out<'_>) -> Result<Filter, Error> {
        let mut f = Filter::ALL;
        let text = match read_rc(path) {
            Ok(text) => text,
            Err(e) => {
                w!(stderr, "warning: ignoring {path}: {e}\n")?;
                return Ok(f);
            }
        };
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.split('#').next().unwrap_or_default().trim();
            if line.is_empty() {
                continue;
            }
            let Some((key, val)) = line.split_once('=') else {
                w!(
                    stderr,
                    "warning: ignoring {line:?} in {path}: not key = value\n"
                )?;
                continue;
            };
            let key = key.trim().to_ascii_lowercase().replace('_', "-");
            if key != "no-docs" && key != "no-tests" {
                continue;
            }
            let on = match val.trim().to_ascii_lowercase().as_str() {
                "true" | "yes" | "on" | "1" => true,
                "false" | "no" | "off" | "0" => false,
                v => {
                    w!(
                        stderr,
                        "warning: ignoring {line:?} in {path}: {key} takes true or false, not {v:?}\n"
                    )?;
                    continue;
                }
            };
            if key == "no-docs" {
                f.docs = !on;
            } else {
                f.tests = !on;
            }
        }
        Ok(f)
    }
}

/// A node of a prose file: a Markdown heading or document, or a node of a `.md`, `.mdx`,
/// `.qmd`, `.markdown`, `.rst` or `.adoc` file. Other files that are not code (`.txt`, `.html`,
/// `package.json`) stay: upstream `DOC_EXTENSIONS` is wider, and this list is the prose that
/// agents skip.
pub(super) fn is_doc(n: &Node) -> bool {
    matches!(
        n.file_type.as_str(),
        "heading" | "document" | "doc" | "section" | "paper"
    ) || n
        .source_file
        .rsplit_once('.')
        .is_some_and(|(_, e)| matches!(e, "md" | "mdx" | "qmd" | "markdown" | "rst" | "adoc"))
}

/// Whether `cmd` takes the filter flags.
fn filters(cmd: &str) -> bool {
    matches!(cmd, "def" | "callers" | "callees")
}

/// Flags: `--graph`, and `--depth` for `callers`. Any other `-x` is an error (upstream drops
/// unknown flags silently, #412).
fn parse(cmd: &str, args: &[String]) -> Result<Opts, Error> {
    let mut o = Opts {
        pos: Vec::new(),
        graph: default_graph_path(),
        depth: 1,
        docs: None,
        tests: None,
        rev: None,
        graph_given: false,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let value = |it: &mut std::slice::Iter<'_, String>| {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or_else(|| Error::Msg(format!("{flag} needs a value")))
        };
        match flag {
            "--graph" => {
                o.graph = value(&mut it)?;
                o.graph_given = true;
            }
            "--ref" => o.rev = Some(value(&mut it)?),
            "--depth" if cmd == "callers" => {
                o.depth = value(&mut it)?
                    .parse::<usize>()
                    .ok()
                    .filter(|d| *d > 0)
                    .ok_or_else(|| Error::Msg("--depth must be a positive integer".into()))?;
            }
            "--no-docs" if filters(cmd) => o.docs = Some(false),
            "--docs" if filters(cmd) => o.docs = Some(true),
            "--no-tests" if filters(cmd) => o.tests = Some(false),
            "--tests" if filters(cmd) => o.tests = Some(true),
            _ if a.starts_with('-') && a.len() > 1 => {
                return Err(Error::Msg(format!("unknown flag {flag}")));
            }
            _ => o.pos.push(a.clone()),
        }
    }
    Ok(o)
}

pub(super) fn cmd_lookup(
    cmd: &[u8],
    args: &[OsString],
    stdout: Out<'_>,
    stderr: Out<'_>,
) -> Result<(), Error> {
    let cmd = std::str::from_utf8(cmd).unwrap_or_default();
    let o = parse(cmd, &strs(args))?;
    let need = if cmd == "chain" { 2 } else { 1 };
    if o.pos.len() != need {
        w!(stderr, "{}\n", usage(cmd))?;
        return Err(Error::Exit(2));
    }
    let (graph_path, rev) = match &o.rev {
        Some(rev) => {
            if o.graph_given {
                return Err(Error::Msg("--ref and --graph cannot be combined".into()));
            }
            let r = open_rev(rev, stderr)?;
            (r.graph_path.clone(), Some(r))
        }
        None => (o.graph.clone(), None),
    };
    if rev.is_none() {
        super::main::ensure_graph(&graph_path, &[], stderr)?;
    }
    let g = load_graph_at(graph_path.clone())?;
    let filter = if filters(cmd) {
        // the rc file of the current graph's root, also for another revision
        Filter::load(&o.graph, o.docs, o.tests, stderr)?
    } else {
        Filter::ALL
    };
    let mut v = View::new(&g, &graph_path, filter, rev);
    if v.rev.is_some() {
        // A path argument is one of the working tree, not of the revision's checkout.
        v.arg_root = source_root(&o.graph);
    }
    let p = &o.pos;
    match cmd {
        "def" => def(&v, &p[0], stdout, stderr),
        "callers" => callers(&v, &p[0], o.depth, stdout, stderr),
        "callees" => callees(&v, &p[0], stdout, stderr),
        "chain" => chain(&v, &p[0], &p[1], stdout, stderr),
        "importers" => importers(&v, &p[0], stdout, stderr),
        "tests" => tests(&v, &p[0], stdout, stderr),
        "show" => show(&v, &p[0], stdout, stderr),
        _ => outline(&v, &p[0], stdout, stderr),
    }
}

/// The source tree the graph at `graph_path` was built from: the root its `.graphify_root`
/// marker records when that is usable, else the directory above graphify-out. For a `--graph` file
/// other than the default graph, an absolute marker that names a directory is taken as it is, as
/// upstream `graph_root_for`; one that is in no out directory has its own directory, as the one
/// above may hold unrelated files of the same names.
pub(super) fn source_root(graph_path: &str) -> String {
    let out = gostd::filepath::dir(graph_path);
    // By absolute path: `--graph` and GRAPHIFY_OUT may spell the default graph differently.
    let abs = |p: &str| gostd::filepath::abs(std::path::Path::new(p)).ok();
    let default = abs(&out) == abs(&gostd::filepath::dir(&default_graph_path()));
    let base = if default || gostd::filepath::base(&out) == "graphify-out" {
        gostd::filepath::dir(&out)
    } else {
        // strips a relative GRAPHIFY_OUT, else gives `out`
        super::main::graph_root_for(graph_path)
    };
    let mut rec = read_root_marker(&join(&[&out, super::main::ROOT_FILE_NAME]));
    if !default && is_abs(&rec) && std::path::Path::new(&rec).is_dir() {
        return rec;
    }
    if rec.is_empty() {
        rec = base.clone();
    } else if !is_abs(&rec) {
        rec = join(&[&base, &rec]);
    }
    if root_usable(&rec, &base) { rec } else { base }
}

/// The graph of `--ref rev`, built if it is not cached (see `gitref`).
fn open_rev(rev: &str, stderr: Out<'_>) -> Result<Rev, Error> {
    let graph = default_graph_path();
    gitref::open(
        rev,
        &gostd::filepath::dir(&graph),
        &source_root(&graph),
        stderr,
    )
}

/// `query --ref rev`: the path of the revision's graph.json.
pub(super) fn ref_graph_path(rev: &str, stderr: Out<'_>) -> Result<String, Error> {
    Ok(open_rev(rev, stderr)?.graph_path)
}

// ------------------------------------------------------------------ graph view

struct View<'a> {
    g: &'a Graph,
    /// The source tree the graph was built from, for the `file:line` text.
    root: String,
    /// The tree a path argument is in: `root`, but the working tree with `--ref`.
    arg_root: String,
    by_id: HashMap<&'a str, &'a Node>,
    filter: Filter,
    /// With `--ref`, the revision whose sources `lines` reads through git.
    rev: Option<Rev>,
    files: RefCell<HashMap<String, Rc<Vec<String>>>>,
    /// The root-relative form of each absolute or `../` argument.
    args: RefCell<HashMap<String, Option<String>>>,
    /// See [`View::late`].
    late: OnceCell<HashSet<&'a str>>,
}

impl<'a> View<'a> {
    fn new(g: &'a Graph, graph_path: &str, filter: Filter, rev: Option<Rev>) -> Self {
        let root = source_root(graph_path);
        View {
            g,
            arg_root: root.clone(),
            root,
            by_id: g.nodes.iter().map(|n| (n.id.as_str(), n)).collect(),
            filter,
            rev,
            files: RefCell::new(HashMap::new()),
            args: RefCell::new(HashMap::new()),
            late: OnceCell::new(),
        }
    }

    /// [`path_matches`], but an absolute or `../` `want` inside the root names that one file.
    fn matches(&self, source_file: &str, want: &str) -> bool {
        if !is_abs(want) && !want.starts_with("../") {
            return path_matches(source_file, want);
        }
        let mut args = self.args.borrow_mut();
        let rel = args
            .entry(want.to_string())
            .or_insert_with(|| below(&self.arg_root, Path::new("."), want));
        match rel {
            Some(r) => r == source_file,
            None => path_matches(source_file, want),
        }
    }

    /// Whether the `FILE` of a lookup names the file of `n` at `source_file`, also as
    /// `<repo>/<path>` in a merged graph.
    fn names_file(&self, n: &Node, source_file: &str, want: &str) -> bool {
        self.matches(source_file, want)
            || (!n.repo.is_empty() && path_matches(&format!("{}/{source_file}", n.repo), want))
    }

    /// The Ruby constants and `attr_*` names (D-266).
    fn late(&self) -> &HashSet<&'a str> {
        self.late.get_or_init(|| self.g.ruby_members())
    }

    /// Each file with a `partial_extraction` record: its error line and the symbols kept.
    fn partial_files(&self) -> HashMap<&'a str, (f64, f64)> {
        let num = |v: Option<&Value>| match v {
            Some(Value::Number(n)) => *n,
            _ => 0.0,
        };
        self.g
            .nodes
            .iter()
            .filter_map(|n| match &n.partial_extraction {
                Value::Object(p) if !n.source_file.is_empty() => Some((
                    n.source_file.as_str(),
                    (num(p.get("error_line")), num(p.get("symbols_extracted"))),
                )),
                _ => None,
            })
            .collect()
    }

    fn label(&self, id: &str) -> String {
        self.by_id
            .get(id)
            .map_or_else(|| id.to_string(), |n| n.label.clone())
    }

    /// The lines of `file` (cached); empty when unreadable.
    fn lines(&self, file: &str) -> Rc<Vec<String>> {
        self.files
            .borrow_mut()
            .entry(file.to_string())
            .or_insert_with(|| Rc::new(self.read_lines(file)))
            .clone()
    }

    fn read_lines(&self, file: &str) -> Vec<String> {
        source_lines(&self.root, self.rev.as_ref(), file).unwrap_or_default()
    }

    /// The trimmed text of `file` at the 1-based `line`; `""` when unreadable.
    fn text(&self, file: &str, line: Option<u32>) -> String {
        let Some(line) = line.filter(|l| *l > 0) else {
            return String::new();
        };
        self.lines(file)
            .get(line as usize - 1)
            .map_or_else(String::new, |l| l.trim().to_string())
    }
}

/// The lines of a source file: through git with a revision, else under `root`. `file` comes
/// from graph.json or history.json, so an absolute path, a `..`, a path that resolves outside
/// the root (a symlink in the tree) and a binary file (a NUL in the first 8000 bytes, as git
/// decides) read as `None`.
pub(super) fn source_lines(root: &str, rev: Option<&Rev>, file: &str) -> Option<Vec<String>> {
    if file.is_empty() || is_abs(file) || file.split(['/', '\\']).any(|c| c == "..") {
        return None;
    }
    let b = match rev {
        Some(r) => super::gitref::show(r, file),
        None => {
            let path = join(&[root, file]);
            match (fs::canonicalize(&path), fs::canonicalize(root)) {
                (Ok(p), Ok(r)) if p.starts_with(&r) => fs::read(&path).ok(),
                _ => None,
            }
        }
    }?;
    if b[..b.len().min(8000)].contains(&0) {
        return None;
    }
    Some(go_lossy(&b).lines().map(str::to_string).collect())
}

/// `"L15"` to 15.
fn line_of(loc: &str) -> Option<u32> {
    loc.strip_prefix('L').unwrap_or(loc).parse().ok()
}

fn node_line(n: &Node) -> Option<u32> {
    line_of(&n.source_location)
}

fn fmt_loc(file: &str, line: Option<u32>) -> String {
    match line {
        Some(l) => format!("{file}:{l}"),
        None if file.is_empty() => "(unknown)".to_string(),
        None => file.to_string(),
    }
}

/// Where `n` is written: its source, and the definition of a folded C++ member (D-260).
fn sites(n: &Node) -> impl Iterator<Item = (&str, Option<u32>)> {
    let def = n.definition().map(|(f, l)| (f, line_of(l)));
    std::iter::once((n.source_file.as_str(), node_line(n))).chain(def)
}

/// A merged-graph node prints as `<repo>/<path>`, with no text: its file is in another tree.
fn fmt_def(v: &View<'_>, n: &Node, file: &str, line: Option<u32>) -> String {
    let loc = fmt_loc(file, line);
    if !n.repo.is_empty() {
        return format!("{}/{loc}", n.repo);
    }
    match v.text(file, line) {
        t if t.is_empty() => loc,
        t => format!("{loc}  {t}"),
    }
}

fn base_name(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

fn stem(p: &str) -> &str {
    p.rsplit_once('.').map_or(p, |(s, _)| s)
}

/// A path without its extension.
fn no_ext(p: &str) -> &str {
    p.rsplit_once('.')
        .filter(|(_, e)| !e.contains('/'))
        .map_or(p, |(s, _)| s)
}

// ------------------------------------------------------------------ name resolution

/// The dotted symbol a label names: no trailing `()`, no leading `.`.
fn symbol(label: &str) -> &str {
    let s = label.trim();
    s.strip_suffix("()").unwrap_or(s).trim_start_matches('.')
}

fn simple(s: &str) -> &str {
    s.rsplit('.').next().unwrap_or(s)
}

/// `FILE:NAME` has exactly one colon with both sides set; `Class.method` has none.
fn split_name(name: &str) -> (Option<&str>, &str) {
    match name.split_once(':') {
        Some((f, s)) if !f.is_empty() && !s.is_empty() && !s.contains(':') => (Some(f), s),
        _ => (None, name),
    }
}

/// `path` (absolute, or relative to `base`) as a `/` path below `root`; `None` outside it. Both
/// are compared canonical (`/tmp` is `/private/tmp` on macOS), and `path` need not exist.
fn below(root: &str, base: &Path, path: &str) -> Option<String> {
    let full = std::path::absolute(base.join(path)).ok()?;
    let mut tail = vec![full.file_name()?];
    let mut dir = full.parent()?;
    let real = loop {
        if let Ok(d) = fs::canonicalize(dir) {
            break d;
        }
        tail.push(dir.file_name()?);
        dir = dir.parent()?;
    };
    let full = tail.iter().rev().fold(real, |d, c| d.join(c));
    let rel = full.strip_prefix(fs::canonicalize(root).ok()?).ok()?;
    Some(rel.to_str()?.replace('\\', "/")).filter(|r| !r.is_empty())
}

/// A `FILE` filter names the full relative path, or a path suffix from a directory boundary.
fn path_matches(source_file: &str, want: &str) -> bool {
    let want = want.replace('\\', "/");
    let want = want.strip_prefix("./").unwrap_or(&want);
    source_file == want || source_file.ends_with(&format!("/{want}"))
}

fn is_file_node(n: &Node) -> bool {
    crate::graph::is_file_node_label(&n.label, &n.source_file)
}

/// Every definition node `name` matches, in `file, line, label, id` order.
fn resolve<'a>(v: &View<'a>, name: &str) -> Vec<&'a Node> {
    resolve_with(v, name, v.filter)
}

/// D-266: a Ruby constant or `attr_*` name counts only when nothing else matches.
fn resolve_with<'a>(v: &View<'a>, name: &str, filter: Filter) -> Vec<&'a Node> {
    let hits = resolve_where(v, name, filter, |n| !v.late().contains(n.id.as_str()));
    if hits.is_empty() && !v.late().is_empty() {
        return resolve_where(v, name, filter, |_| true);
    }
    hits
}

fn resolve_where<'a>(
    v: &View<'a>,
    name: &str,
    filter: Filter,
    keep: impl Fn(&Node) -> bool,
) -> Vec<&'a Node> {
    let (file, sym) = split_name(name);
    let sym = symbol(sym);
    let (class_part, want) = match sym.rsplit_once('.') {
        Some((c, _)) => (Some(c), sym),
        None => (None, sym),
    };
    let want_simple = simple(sym);
    // A Python-style method label drops its class: recover it from the `method` edge.
    let mut class_of: HashMap<&str, &str> = HashMap::new();
    if class_part.is_some() {
        // graphify-rs has no `method` edge for enum members and fields: they hang off their
        // owner by `case_of`, `defines` or `contains`.
        for l in v.g.links.iter().filter(|l| {
            matches!(
                l.relation.as_str(),
                "method" | "case_of" | "defines" | "contains"
            )
        }) {
            if let Some(c) = v
                .by_id
                .get(l.source.as_str())
                .filter(|c| !is_file_node(c) && !c.is_heading() && !is_non_symbol(c))
            {
                class_of
                    .entry(l.target.as_str())
                    .or_insert(symbol(&c.label));
            }
        }
    }
    let mut hits: Vec<&Node> =
        v.g.nodes
            .iter()
            .filter(|n| {
                if n.label.is_empty()
                    || n.source_file.is_empty()
                    || is_non_symbol(n)
                    || is_file_node(n)
                    || !filter.keep(n)
                    || !keep(n)
                {
                    return false;
                }
                if let Some(f) = file
                    && !sites(n).any(|(sf, _)| v.names_file(n, sf, f))
                {
                    return false;
                }
                let ns = symbol(&n.label);
                let Some(cp) = class_part else {
                    return ns == want || simple(ns) == want_simple;
                };
                let label_ok = ns == want || ns.ends_with(&format!(".{want}"));
                let edge_ok = simple(ns) == want_simple
                    && class_of
                        .get(n.id.as_str())
                        .is_some_and(|c| *c == cp || c.ends_with(&format!(".{cp}")));
                label_ok || edge_ok
            })
            .collect();
    hits.sort_by(|a, b| node_key(a).cmp(&node_key(b)));
    hits.dedup_by(|a, b| a.id == b.id);
    prefer_named(hits)
}

fn node_key(n: &Node) -> (&str, u32, &str, &str) {
    (&n.source_file, node_line(n).unwrap_or(0), &n.label, &n.id)
}

/// The note for matches or rows a filter hid, so an exit 4 is not read as "no such symbol".
fn hidden_note(n: usize, what: &str) -> String {
    format!(
        "note: {n} {what} hidden by --no-docs, --no-tests or .graphifyrc; pass --docs or --tests to show them"
    )
}

fn not_found(v: &View<'_>, stderr: Out<'_>, name: &str) -> Result<(), Error> {
    let (file, sym) = split_name(name);
    w!(stderr, "not found: no symbol matching '{name}'\n")?;
    if !v.filter.is_all() {
        let n = resolve_with(v, name, Filter::ALL).len();
        if n > 0 {
            w!(stderr, "{}\n", hidden_note(n, "match(es)"))?;
        }
    }
    w!(
        stderr,
        "  try `graphify def {}`, or `graphify outline {}` to list a file's symbols\n",
        symbol(sym),
        file.filter(|f| f.contains(['.', '/'])).unwrap_or("<file>")
    )?;
    Err(Error::Exit(EXIT_NOT_FOUND))
}

fn ambiguous(v: &View<'_>, stderr: Out<'_>, name: &str, nodes: &[&Node]) -> Result<(), Error> {
    w!(
        stderr,
        "ambiguous: '{name}' matches {} definitions; disambiguate with Class.method or FILE:NAME:\n",
        nodes.len()
    )?;
    for n in nodes {
        w!(
            stderr,
            "  {}\n",
            fmt_def(v, n, &n.source_file, node_line(n))
        )?;
    }
    Err(Error::Exit(EXIT_AMBIGUOUS))
}

/// The one node `name` resolves to: a miss is exit 4, a tie exit 3.
fn resolve_one<'a>(v: &View<'a>, stderr: Out<'_>, name: &str) -> Result<&'a Node, Error> {
    one_of(v, stderr, name, resolve(v, name))
}

fn one_of<'a>(
    v: &View<'a>,
    stderr: Out<'_>,
    name: &str,
    nodes: Vec<&'a Node>,
) -> Result<&'a Node, Error> {
    match nodes.as_slice() {
        [] => not_found(v, stderr, name).map(|()| unreachable!()),
        [n] => Ok(n),
        _ => ambiguous(v, stderr, name, &nodes).map(|()| unreachable!()),
    }
}

/// The paths a file of the graph goes by: `source_file`, the definition of a folded C++ member
/// (D-260) and a Terraform module's directory (D-244).
fn known_files(g: &Graph) -> HashSet<&str> {
    g.nodes
        .iter()
        .flat_map(|n| {
            [
                Some(n.source_file.as_str()),
                n.definition().map(|(f, _)| f),
                n.label.strip_prefix("Terraform module: "),
            ]
        })
        .flatten()
        .filter(|f| !f.is_empty())
        .collect()
}

/// `f` as the graph spells it: as written, else relative to the working directory, else to the
/// git top above `root` (what `git diff --name-only` prints). `None` when the graph has no such
/// file. A `./` or `../` path from inside `root` names the working directory's file alone, also
/// one the graph lacks: the same name elsewhere is another file.
fn graph_file(known: &HashSet<&str>, root: &str, f: &str) -> Option<String> {
    if (f.starts_with("./") || f.starts_with("../"))
        && let Some(p) = below(root, Path::new("."), f)
    {
        return Some(p);
    }
    let f = f.strip_prefix("./").unwrap_or(f);
    if known.contains(f) {
        return Some(f.to_string());
    }
    let top = fs::canonicalize(root).ok().and_then(|r| {
        r.ancestors()
            .find(|d| d.join(".git").exists())
            .map(Path::to_path_buf)
    });
    [Some(Path::new(".").to_path_buf()), top]
        .into_iter()
        .flatten()
        .filter_map(|base| below(root, &base, f))
        .find(|p| known.contains(p.as_str()))
}

/// The listed files of `affected -`, each as the graph spells it where it can.
pub(super) fn graph_files(g: &Graph, files: Vec<String>) -> Vec<String> {
    let root = source_root(&g.path.to_string_lossy());
    let known = known_files(g);
    files
        .into_iter()
        .map(|f| graph_file(&known, &root, &f).unwrap_or(f))
        .collect()
}

/// The files of `files` that no node is of.
pub(super) fn unknown_files<'a>(g: &Graph, files: &'a [String]) -> Vec<&'a String> {
    let known = known_files(g);
    files
        .iter()
        .filter(|f| {
            let f = f.replace('\\', "/");
            !known.contains(f.strip_prefix("./").unwrap_or(&f))
        })
        .collect()
}

/// One `affected` argument, added to `files` or `seeds`: a node id, then a file of the graph, then
/// a path (has `/` or `\`, no `:`, so a deleted file is no symbol), then a symbol (D-047). A file
/// on disk that no symbol answers to is still a file.
pub(super) fn affected_seed(
    g: &Graph,
    arg: &str,
    files: &mut Vec<String>,
    seeds: &mut Vec<String>,
    stderr: Out<'_>,
) -> Result<(), Error> {
    if let Some(n) = g.nodes.iter().find(|n| n.id == arg) {
        // The id of an external stub or a page is a bare word: a symbol of that name wins.
        if !n.source_file.is_empty() && !is_file_node(n) {
            seeds.push(arg.to_string());
            return Ok(());
        }
        let mut err = Vec::new();
        match resolve_seed(g, arg, &mut err) {
            Ok(ids) => seeds.extend(ids),
            Err(Error::Exit(EXIT_NOT_FOUND)) => seeds.push(arg.to_string()),
            Err(e) => {
                w!(stderr, "{}", go_lossy(&err))?;
                return Err(e);
            }
        }
        return Ok(());
    }
    let root = source_root(&g.path.to_string_lossy());
    if let Some(f) = graph_file(&known_files(g), &root, arg) {
        // One path in several repos of a merged graph is several files.
        let mut held: Vec<&Node> = (g.nodes.iter()).filter(|n| n.source_file == f).collect();
        held.sort_by_key(|n| (n.repo.as_str(), !is_file_node(n)));
        held.dedup_by_key(|n| n.repo.as_str());
        if held.len() > 1 {
            w!(
                stderr,
                "ambiguous: '{arg}' is a file of {} repos; retry with one of:\n",
                held.len()
            )?;
            for n in held {
                w!(stderr, "  {}/{f}\n", n.repo)?;
            }
            return Err(Error::Exit(EXIT_AMBIGUOUS));
        }
        files.push(f);
        return Ok(());
    }
    let in_repo: Vec<String> = (g.nodes.iter())
        .filter(|n| !n.repo.is_empty() && sites(n).any(|(f, _)| format!("{}/{f}", n.repo) == arg))
        .map(|n| n.id.clone())
        .collect();
    if !in_repo.is_empty() {
        seeds.extend(in_repo);
        return Ok(());
    }
    // A `--flag=a/b` is an option (D-1101), not a deleted file.
    if arg.contains(['/', '\\']) && !arg.contains(':') && !arg.starts_with("--") {
        files.push(arg.to_string());
        return Ok(());
    }
    let mut err = Vec::new();
    match resolve_seed(g, arg, &mut err) {
        Ok(ids) => seeds.extend(ids),
        Err(Error::Exit(EXIT_NOT_FOUND)) if Path::new(arg).is_file() => files.push(arg.to_string()),
        Err(e) => {
            w!(stderr, "{}", go_lossy(&err))?;
            return Err(e);
        }
    }
    Ok(())
}

/// `affected NAME`: the id of the one node `NAME` (`Name`, `Class.method`, `FILE:NAME` or
/// `FILE::NAME`) resolves to; exit 4 for a miss and 3 for a tie, as `def` does (D-047). A type
/// comes with its constructors, which carry its name (upstream #5971), in Java and C# only: the
/// graph has no edge for a C++ `new Impl()`, so there "nothing impacted" would be false. `Impl()`
/// and `.Impl` are left as written.
fn resolve_seed(g: &Graph, name: &str, stderr: Out<'_>) -> Result<Vec<String>, Error> {
    let v = View::new(g, &g.path.to_string_lossy(), Filter::ALL, None);
    let name = &name.replacen("::", ":", 1);
    let hits = resolve(&v, name);
    let sym = split_name(name).1.trim();
    let built = |n: &&Node| n.source_file.ends_with(".java") || n.source_file.ends_with(".cs");
    let one = if sym.starts_with('.') || sym.contains('(') || !hits.iter().all(built) {
        hits.clone()
    } else {
        testable(&v, hits.clone(), false)
    };
    if one.len() < 2 {
        one_of(&v, stderr, name, one)?;
        return Ok(hits.iter().map(|n| n.id.clone()).collect());
    }
    // With the ids: neither `Class.method` nor `FILE:NAME` separates two overloads.
    w!(
        stderr,
        "ambiguous: '{name}' matches {} definitions; disambiguate with Class.method, FILE:NAME or the node id:\n",
        one.len()
    )?;
    for n in one {
        let def = fmt_def(&v, n, &n.source_file, node_line(n));
        w!(stderr, "  {def}  id: {}\n", n.id)?;
    }
    Err(Error::Exit(EXIT_AMBIGUOUS))
}

fn is_call(l: &Link) -> bool {
    l.is_call()
}

// ------------------------------------------------------------------ commands

fn def(v: &View<'_>, name: &str, stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let nodes = resolve(v, name);
    if nodes.is_empty() {
        let miss = not_found(v, stderr, name);
        let n = v.partial_files().len();
        if n > 0 {
            w!(
                stderr,
                "note: this graph has {n} partially extracted file(s); the symbol may be among their missing symbols\n"
            )?;
        }
        return miss;
    }
    let mut files = BTreeSet::new();
    for n in nodes {
        for (file, line) in sites(n) {
            w!(stdout, "{}\n", fmt_def(v, n, file, line))?;
            files.insert(file);
        }
    }
    partial_notes(v, &files, stderr)
}

/// Upstream `_partial_note` (#6182) for each of `files` that lost symbols to a syntax error.
fn partial_notes(v: &View<'_>, files: &BTreeSet<&str>, stderr: Out<'_>) -> Result<(), Error> {
    let partial = v.partial_files();
    for file in files {
        if let Some((line, kept)) = partial.get(file) {
            w!(
                stderr,
                "note: {file} was partially extracted (syntax error at line {line}; {kept} symbol(s) kept) — its symbols may be missing from this graph\n"
            )?;
        }
    }
    Ok(())
}

/// The constructors that the class `id` writes.
fn constructors<'a>(v: &View<'a>, id: &str) -> Vec<&'a str> {
    (v.g.links.iter())
        .filter(|l| l.source == id && l.is_constructor())
        .map(|l| l.target.as_str())
        .collect()
}

/// `(file, line, other end's label, other end's id)` of every call edge into (`incoming`) or out
/// of `id`, sorted and unique.
fn call_rows(v: &View<'_>, id: &str, incoming: bool) -> Vec<(String, Option<u32>, String, String)> {
    call_rows_if(v, id, incoming, v.filter.tests)
}

fn call_rows_if(
    v: &View<'_>,
    id: &str,
    incoming: bool,
    tests: bool,
) -> Vec<(String, Option<u32>, String, String)> {
    // D-1270: a construction of a class is a call of its constructor.
    let ctors = if incoming {
        constructors(v, id)
    } else {
        Vec::new()
    };
    let mut rows: Vec<_> =
        v.g.links
            .iter()
            .filter(|l| {
                let end = if incoming { &l.target } else { &l.source };
                is_call(l) && (end == id || ctors.contains(&end.as_str()))
            })
            .filter(|l| tests || !is_test_path(&l.source_file))
            .flat_map(|l| {
                let other = if incoming { &l.source } else { &l.target };
                l.locations().map(move |at| {
                    (
                        l.source_file.clone(),
                        line_of(at),
                        v.label(other),
                        other.clone(),
                    )
                })
            })
            .collect();
    rows.sort_by(|a, b| (&a.0, a.1.unwrap_or(0), &a.2).cmp(&(&b.0, b.1.unwrap_or(0), &b.2)));
    rows.dedup_by(|a, b| (&a.0, a.1, &a.2) == (&b.0, b.1, &b.2));
    rows
}

fn callers(
    v: &View<'_>,
    name: &str,
    depth: usize,
    stdout: Out<'_>,
    stderr: Out<'_>,
) -> Result<(), Error> {
    let node = resolve_one(v, stderr, name)?;
    let mut seen = HashSet::from([node.id.clone()]);
    walk_callers(v, &node.id, 0, depth, &mut seen, stdout)?;
    let shown = call_rows(v, &node.id, true).len();
    hidden_rows(v, &node.id, true, shown, stdout)?;
    let sites: HashSet<(String, u32)> = call_rows(v, &node.id, true)
        .into_iter()
        .filter_map(|(f, l, ..)| l.map(|l| (f, l)))
        .collect();
    let tool = if v.rev.is_some() { "git grep" } else { "rg" };
    match rg_misses(v, node, &sites) {
        None => w!(
            stdout,
            "note: {tool} cross-check skipped ({tool} is not installed or failed); graph callers may under-report\n"
        ),
        Some((m, partial)) => {
            if m.is_empty() {
                // A const, field or other value that nothing calls has no call to agree on
                // (#563).
                if !sites.is_empty() || can_be_called(v, node) {
                    w!(stdout, "{tool} agrees\n")?;
                }
            } else {
                w!(
                    stdout,
                    "{tool} found {} call line(s) the graph has no edge for:\n",
                    m.len()
                )?;
                for (f, l, t) in m.iter().take(MISS_CAP) {
                    w!(stdout, "  {f}:{l}  {t}\n")?;
                }
                if m.len() > MISS_CAP {
                    w!(stdout, "  ... and {} more\n", m.len() - MISS_CAP)?;
                }
            }
            if partial {
                w!(
                    stdout,
                    "note: rg could not read some files; this list may be incomplete\n"
                )?;
            }
            Ok(())
        }
    }
}

fn walk_callers(
    v: &View<'_>,
    id: &str,
    level: usize,
    depth: usize,
    seen: &mut HashSet<String>,
    stdout: Out<'_>,
) -> Result<(), Error> {
    for (f, l, label, caller) in call_rows(v, id, true) {
        w!(
            stdout,
            "{}{}  {label}\n",
            "  ".repeat(level),
            fmt_loc(&f, l)
        )?;
        if level + 1 < depth && seen.insert(caller.clone()) {
            walk_callers(v, &caller, level + 1, depth, seen, stdout)?;
        }
    }
    Ok(())
}

/// A note of the call rows `--no-tests` hid, so an empty answer is not read as "no calls".
fn hidden_rows(
    v: &View<'_>,
    id: &str,
    incoming: bool,
    shown: usize,
    stdout: Out<'_>,
) -> Result<(), Error> {
    let n = call_rows_if(v, id, incoming, true).len() - shown;
    if n > 0 {
        w!(stdout, "{}\n", hidden_note(n, "call row(s)"))?;
    }
    Ok(())
}

fn callees(v: &View<'_>, name: &str, stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let node = resolve_one(v, stderr, name)?;
    let rows = call_rows(v, &node.id, false);
    if rows.is_empty() {
        w!(stdout, "no callees recorded for {}\n", node.label)?;
    }
    for (f, l, label, _) in rows.iter() {
        w!(stdout, "{}  {label}\n", fmt_loc(f, *l))?;
    }
    hidden_rows(v, &node.id, false, rows.len(), stdout)
}

fn chain(
    v: &View<'_>,
    from: &str,
    to: &str,
    stdout: Out<'_>,
    stderr: Out<'_>,
) -> Result<(), Error> {
    let (starts, goals) = (resolve(v, from), resolve(v, to));
    if starts.is_empty() {
        return not_found(v, stderr, from);
    }
    if goals.is_empty() {
        return not_found(v, stderr, to);
    }
    // D-1270: a chain to a class ends at its constructor.
    let mut goal: HashSet<&str> = goals.iter().map(|n| n.id.as_str()).collect();
    let ctors: Vec<&str> = (v.g.links.iter())
        .filter(|l| l.is_constructor() && goal.contains(l.source.as_str()))
        .map(|l| l.target.as_str())
        .collect();
    goal.extend(ctors);
    let mut start: Vec<&str> = starts.iter().map(|n| n.id.as_str()).collect();
    start.sort();
    let mut adj: HashMap<&str, Vec<&Link>> = HashMap::new();
    for l in v.g.links.iter().filter(|l| is_call(l)) {
        adj.entry(l.source.as_str()).or_default().push(l);
    }
    for edges in adj.values_mut() {
        edges.sort_by(|a, b| a.target.cmp(&b.target));
    }
    let mut prev: HashMap<&str, &Link> = HashMap::new();
    let mut seen: HashSet<&str> = start.iter().copied().collect();
    let mut queue: VecDeque<&str> = start.iter().copied().collect();
    let mut found = None;
    'bfs: while let Some(cur) = queue.pop_front() {
        for l in adj.get(cur).into_iter().flatten() {
            // Before `seen`: a recursive FROM can be the goal too (upstream #5948).
            if goal.contains(l.target.as_str()) {
                found = Some(*l);
                break 'bfs;
            }
            if seen.insert(l.target.as_str()) {
                prev.insert(l.target.as_str(), l);
                queue.push_back(l.target.as_str());
            }
        }
    }
    let Some(last) = found else {
        return w!(stdout, "no call path from '{from}' to '{to}'\n");
    };
    let mut path = vec![last];
    while let Some(l) = prev.get(path[path.len() - 1].source.as_str()) {
        path.push(*l);
    }
    for l in path.iter().rev() {
        let line = line_of(&l.source_location);
        let merged = v
            .by_id
            .get(l.source.as_str())
            .is_some_and(|n| !n.repo.is_empty());
        let text = if merged {
            String::new()
        } else {
            v.text(&l.source_file, line)
        };
        let tail = if text.is_empty() {
            String::new()
        } else {
            format!("  {text}")
        };
        w!(
            stdout,
            "{}  {} -> {}{tail}\n",
            fmt_loc(&l.source_file, line),
            v.label(&l.source),
            v.label(&l.target)
        )?;
    }
    Ok(())
}

/// Whether `n` is the file or module `target` names. A `/` in `target` means a full relative
/// path. A bare name matches an id, a label or a file basename; with `stems`, also a file without
/// its extension. A node with no file also matches `target` without its extension.
fn is_target(v: &View<'_>, n: &Node, target: &str, stems: bool) -> bool {
    if target.contains('/') {
        // A path (`py/util`, `./js/app.ts`) or a package (`crypto/sha256`, `@scope/pkg`), which
        // is a node of its own with a label and no file.
        let t = target.strip_prefix("./").unwrap_or(target);
        return n.id == t
            || n.label == t
            || (!n.source_file.is_empty()
                && (v.matches(&n.source_file, t) || v.matches(no_ext(&n.source_file), t)));
    }
    let bn = base_name(&n.source_file);
    if !bn.is_empty() {
        // The file `os.py` is not `os.path` (#876): only a whole `target` is compared with a stem.
        return n.id == target
            || n.label == target
            || bn == target
            || (stems && (stem(bn) == target || stem(&n.label) == target));
    }
    // Of `unittest.mock` the first part too, but only of a module with no file here, as upstream:
    // `pkg.js` is not `pkg.mod`.
    let first = stem(target);
    [n.id.as_str(), &n.label, stem(&n.label)]
        .iter()
        .any(|c| !c.is_empty() && (*c == target || *c == first))
}

/// The import links of the external module `target` names as the source writes it
/// (`encoding/json`, `os.path`, `@scope/pkg`). The stub of an external import has no source file
/// and is labelled by its id: the name's own, with the prefix `go_pkg_` for Go and `ref_` for JS
/// and TS (D-175, D-181). A node with a source file is never one. An id folds case and
/// punctuation, so each import must also spell the name (`names_module`): `typing` is not
/// `_typing`. A stub whose id is `target` itself is left to `is_target`.
fn external_links<'a>(v: &View<'a>, target: &str) -> Vec<&'a Link> {
    let id = make_id(&[target]);
    if id.is_empty() || target.starts_with(['.', '/']) {
        return Vec::new();
    }
    let ids = [
        make_id(&["go", "pkg", target]),
        make_id(&["ref", target]),
        id,
    ];
    v.g.links
        .iter()
        .filter(|l| {
            IMPORTS.contains(&l.relation.as_str())
                && l.target != target
                && ids.contains(&l.target)
                && v.by_id
                    .get(l.target.as_str())
                    .is_some_and(|n| n.source_file.is_empty())
                && names_module(v, l, target, l.target != ids[2])
        })
        .collect()
}

/// Whether the source of the import `l` spells the module `target`; an unreadable one does not.
/// Go, JS and TS (`quoted`) write the whole string, or a subpath of the package, on the first
/// line with a quote. Other languages write a whole dotted name on the import's own line, and an
/// imported member (`from queue import Queue`), an alias or a comment is not the module.
fn names_module(v: &View<'_>, l: &Link, target: &str, quoted: bool) -> bool {
    let Some(at) = line_of(&l.source_location).filter(|n| *n > 0) else {
        return false;
    };
    let lines = v.lines(&l.source_file);
    let mut rest = lines.iter().skip(at as usize - 1);
    if quoted {
        let quotes = ['"', '\'', '`'];
        return rest.find(|t| t.contains(quotes)).is_some_and(|t| {
            quotes.iter().any(|q| {
                t.contains(&format!("{q}{target}{q}")) || t.contains(&format!("{q}{target}/"))
            })
        });
    }
    let Some(line) = rest.next() else {
        return false;
    };
    let head = [" import ", " as ", "{", " #", " //"]
        .iter()
        .fold(line.trim(), |h, cut| h.split(cut).next().unwrap_or(h));
    let part = |c: char| c.is_alphanumeric() || "_$@#.:/\\-".contains(c);
    head.match_indices(target)
        .any(|(i, _)| !head[..i].ends_with(part) && !head[i + target.len()..].starts_with(part))
}

/// Upstream `_module_file_ids` (#5950): the nodes of the file that a dotted module name of the
/// corpus names: `pkg.mod` is `pkg/mod.<ext>` or `pkg/mod/__init__.<ext>`, below any directory.
fn module_file_ids<'a>(v: &View<'a>, target: &str) -> HashSet<&'a str> {
    let word = |p: &str| {
        !p.starts_with(|c: char| c.is_numeric())
            && p.chars().all(|c| c.is_alphanumeric() || c == '_')
    };
    if !target.split('.').all(|p| !p.is_empty() && word(p)) {
        return HashSet::new();
    }
    let module = target.replace('.', "/");
    v.g.nodes
        .iter()
        .filter(|n| {
            let no_ext = no_ext(&n.source_file);
            path_matches(no_ext.strip_suffix("/__init__").unwrap_or(no_ext), &module)
        })
        .map(|n| n.id.as_str())
        .collect()
}

fn importers(v: &View<'_>, target: &str, stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let external = external_links(v, target);
    let targets = |stems: bool| -> Vec<&Node> {
        (v.g.nodes.iter())
            .filter(|n| is_target(v, n, target, stems))
            .collect()
    };
    // The exact file name wins; the stem counts only when no file has that name. A symbol
    // named `target` is no such file.
    let mut hits = targets(false);
    if !hits.iter().any(|n| base_name(&n.source_file) == target) {
        hits = targets(true);
    }
    let mut ids: HashSet<&str> = hits.iter().map(|n| n.id.as_str()).collect();
    if ids.is_empty() && external.is_empty() {
        ids = module_file_ids(v, target);
    }
    if ids.is_empty() && external.is_empty() {
        w!(stderr, "not found: no file or module matching '{target}'\n")?;
        return Err(Error::Exit(EXIT_NOT_FOUND));
    }
    let mut rows: Vec<(String, u32)> = Vec::new();
    for l in
        v.g.links
            .iter()
            .filter(|l| IMPORTS.contains(&l.relation.as_str()) && ids.contains(l.target.as_str()))
            .chain(external)
    {
        let file = match l.source_file.as_str() {
            "" => v
                .by_id
                .get(l.source.as_str())
                .map_or("", |n| &n.source_file),
            f => f,
        };
        rows.push((file.to_string(), line_of(&l.source_location).unwrap_or(0)));
    }
    rows.sort();
    rows.dedup();
    if rows.is_empty() {
        return w!(stdout, "no importers recorded for '{target}'\n");
    }
    for (f, l) in rows {
        w!(stdout, "{}\n", fmt_loc(&f, Some(l).filter(|l| *l > 0)))?;
    }
    Ok(())
}

/// `hits` without the nodes that make no tie for `tests` (D-080): a constructor beside its own
/// type, whose members count anyway, and, with `fields`, a field that nothing calls beside a
/// function. `affected` drops the constructors alone.
fn testable<'a>(v: &View<'a>, mut hits: Vec<&'a Node>, fields: bool) -> Vec<&'a Node> {
    if hits.len() < 2 {
        return hits;
    }
    let ids: HashSet<&str> = hits.iter().map(|n| n.id.as_str()).collect();
    let callable = |id: &str| v.by_id.get(id).is_some_and(|n| n.label.ends_with(')'));
    let any_callable = ids.iter().any(|id| callable(id));
    let (mut drop, mut keep) = (HashSet::new(), HashSet::new());
    for l in &v.g.links {
        let (from, to) = (l.source.as_str(), l.target.as_str());
        match l.relation.as_str() {
            // Only a member's label has a dot: `foo()` in a namespace `foo` is no constructor.
            "method" | "contains"
                if ids.contains(from)
                    && ids.contains(to)
                    && !callable(from)
                    && callable(to)
                    && symbol(&v.by_id[to].label).contains('.') =>
            {
                drop.insert(to);
            }
            "defines" if fields && any_callable && ids.contains(to) && !callable(to) => {
                drop.insert(to);
            }
            _ => {}
        }
        // What is called, or has members of its own, is no field.
        if is_call(l) {
            keep.insert(to);
        } else if matches!(l.relation.as_str(), "method" | "contains" | "defines") {
            keep.insert(from);
        }
    }
    hits.retain(|n| {
        let id = n.id.as_str();
        !drop.contains(id) || (!callable(id) && keep.contains(id))
    });
    hits
}

fn tests(v: &View<'_>, name: &str, stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let node = one_of(v, stderr, name, testable(v, resolve(v, name), true))?;
    // Tests call a type's members far more often than the type (upstream #6183). A file holds
    // unrelated symbols, so its members never count.
    let mut ids: HashSet<&str> = HashSet::from([node.id.as_str()]);
    let mut frontier = ids.clone();
    for _ in 0..MEMBER_DEPTH {
        frontier.retain(|id| v.by_id.get(id).is_some_and(|n| !is_file_node(n)));
        frontier =
            v.g.links
                .iter()
                .filter(|l| matches!(l.relation.as_str(), "method" | "contains"))
                .filter(|l| frontier.contains(l.source.as_str()))
                .map(|l| l.target.as_str())
                .filter(|id| ids.insert(id))
                .collect();
        if frontier.is_empty() {
            break;
        }
    }
    let mut rows: Vec<(String, u32, String)> = Vec::new();
    for l in v.g.links.iter().filter(|l| is_call(l)) {
        if !ids.contains(l.target.as_str()) {
            continue;
        }
        let file = match l.source_file.as_str() {
            "" => v
                .by_id
                .get(l.source.as_str())
                .map_or("", |n| &n.source_file),
            f => f,
        };
        if is_test_path(file) {
            for at in l.locations() {
                rows.push((
                    file.to_string(),
                    line_of(at).unwrap_or(0),
                    v.label(&l.source),
                ));
            }
        }
    }
    rows.sort();
    rows.dedup();
    if rows.is_empty() {
        return w!(stdout, "no tests found exercising {}\n", node.label);
    }
    for (f, l, label) in rows {
        w!(
            stdout,
            "{}  {label}\n",
            fmt_loc(&f, Some(l).filter(|l| *l > 0))
        )?;
    }
    Ok(())
}

/// Upstream `paths._is_test_path`: a whole path segment `tests`, `test`, `spec`, `specs` or
/// `__tests__`, or a test file name convention. Never a raw substring (`latest.py` is no test).
pub(crate) fn is_test_path(path: &str) -> bool {
    let path = path.replace('\\', "/");
    if path.split('/').any(|s| {
        matches!(
            s.to_lowercase().as_str(),
            "tests" | "test" | "spec" | "specs" | "__tests__"
        )
    }) {
        return true;
    }
    let name = base_name(&path);
    let low = name.to_lowercase();
    let infix = |p: &str| low.find(p).is_some_and(|i| low.len() > i + p.len());
    low.starts_with("test_")
        || infix("_test.")
        || infix(".test.")
        || infix(".spec.")
        || infix("_spec.")
        || low.ends_with(".tests.ps1")
        || name.ends_with("Test.java")
        || name.ends_with("Tests.java")
        || name.ends_with("Tests.cs")
}

/// How many lines `show` prints before it says where to read on.
const SHOW_CAP: usize = 200;

/// A node that holds a run of definitions or statements. It can start on the line of its first
/// member, so it says nothing about where that member ends.
fn is_container(kind: &str, hcl: bool) -> bool {
    kind.contains("body")
        || kind.ends_with("_list")
        || kind.ends_with("statements")
        || kind.ends_with("_members")
        || (kind == "block" && !hcl)
}

/// The end line, from a parse of the file, of the definition that starts on line `start`, and
/// whether that definition is named `name`: the
/// largest node named `name` that starts there, else the largest node that starts there (a
/// wrapper such as `namespace a { class B {` has another name). `None` when there is no grammar
/// for the file, the parse gives nothing over more than that line or runs out of budget, or a
/// parse error reaches further than the answer (the clean nodes are then only its signature).
fn parsed_end(file: &str, lines: &[String], start: usize, name: &str) -> Option<(usize, bool)> {
    use arborist_grammars as g;
    let src = lines.join("\n");
    let ext = file.rsplit_once('.')?.1.to_lowercase();
    let lang = match ext.as_str() {
        "c" => g::c::language(),
        "m" | "mm" => g::objc::language(),
        "h" if is_objc(src.as_bytes()) => g::objc::language(),
        "h" if !is_cpp_header(src.as_bytes()) => g::c::language(),
        "h" | "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "cu" | "cuh" | "metal" | "ino" => {
            g::cpp::language()
        }
        "cs" => g::csharp::language(),
        "go" => g::golang::language(),
        "java" => g::java::language(),
        "js" | "jsx" | "mjs" | "cjs" => g::javascript::language(),
        "ts" | "mts" | "cts" => g::typescript::language(),
        "tsx" => g::tsx::language(),
        "tf" | "tfvars" | "hcl" => g::hcl::language(),
        "jl" => g::julia::language(),
        "kt" | "kts" => g::kotlin::language(),
        "lua" | "luau" | "toc" => g::lua::language(),
        "php" | "phtml" => g::php::language(),
        "py" => g::python::language(),
        "rb" | "rake" => g::ruby::language(),
        "rs" => g::rust::language(),
        "scala" | "sc" => g::scala::language(),
        "sh" | "bash" => g::bash::language(),
        "swift" => g::swift::language(),
        "v" | "sv" | "svh" | "vh" => g::verilog::language(),
        "zig" => g::zig::language(),
        _ => return None,
    };
    let hcl = matches!(ext.as_str(), "tf" | "tfvars" | "hcl");
    let row = u32::try_from(start - 1).ok()?;
    let end = crate::ts::parse(src.as_bytes(), lang, |root| {
        let (mut any, mut named, mut broken) = (0, 0, 0);
        root.preorder(|n| {
            let (s, e) = (n.start_position(), n.end_position());
            // an end in column 0 is the line break of the line above
            let last = if e.column == 0 {
                e.row.saturating_sub(1)
            } else {
                e.row
            } as usize
                + 1;
            if s.row == row && n != root && !is_container(n.kind(), hcl) {
                if n.has_error() || n.parent().is_some_and(|p| p.is_error()) {
                    broken = broken.max(last);
                } else if n.is_named() {
                    any = any.max(last);
                    // C and C++ hold the name under `declarator`; a C++ `&` or `&&` declarator
                    // holds its child under no field.
                    let mut own = None;
                    while let Some(c) = {
                        let at = own.as_ref().unwrap_or(&n);
                        at.child_by_field_name("name")
                            .or_else(|| at.child_by_field_name("declarator"))
                            .or_else(|| {
                                (at.kind() == "reference_declarator")
                                    .then(|| at.named_child(0))
                                    .flatten()
                            })
                    } {
                        own = Some(c);
                    }
                    if own.is_some_and(|c| c.utf8_text(src.as_bytes()) == name.as_bytes()) {
                        named = named.max(last);
                    }
                }
            }
            s.row <= row && e.row >= row
        });
        let end = if named > 0 { named } else { any };
        (if broken > end { 0 } else { end }, named > 0)
    })?;
    Some(end).filter(|e| e.0 > start)
}

/// The 1-based inclusive end line of `n`: the recorded `end_line` attribute (a string in
/// `attributes`), else [`parsed_end`] for a code symbol, else the line before the next symbol of its file that is not one of its own
/// descendants (`contains`, `method`, `case_of`, `defines` edges), else the end of the file.
/// A code symbol's estimate is then cut to its own body: it ends at the first line that is
/// indented less than the symbol, or at a `}` or `end` in the symbol's own column, and
/// trailing blank, comment, attribute and decorator lines (the next symbol's) are dropped.
fn end_line(v: &View<'_>, n: &Node, lines: &[String]) -> usize {
    let start = node_line(n).unwrap_or(1) as usize;
    let recorded = n
        .attributes
        .get("end_line")
        .and_then(|e| e.parse::<usize>().ok())
        .filter(|e| *e >= start);
    let exact = recorded.or_else(|| {
        (n.file_type == "code" && !n.is_package() && !is_file_node(n) && start <= lines.len())
            .then(|| parsed_end(&n.source_file, lines, start, simple(symbol(&n.label))))
            .flatten()
            .map(|(end, _)| end)
    });
    let mut end = exact.unwrap_or_else(|| {
        let mut kids: HashSet<&str> = HashSet::from([n.id.as_str()]);
        loop {
            let before = kids.len();
            for l in v.g.links.iter().filter(|l| {
                matches!(
                    l.relation.as_str(),
                    "contains" | "method" | "case_of" | "defines"
                )
            }) {
                if kids.contains(l.source.as_str()) {
                    kids.insert(&l.target);
                }
            }
            if kids.len() == before {
                break;
            }
        }
        let next =
            v.g.nodes
                .iter()
                .filter(|m| !kids.contains(m.id.as_str()) && !v.late().contains(m.id.as_str()))
                .filter(|m| !is_non_symbol(m) && !is_file_node(m))
                .flat_map(sites)
                .filter_map(|(f, l)| l.filter(|_| f == n.source_file))
                .map(|l| l as usize)
                .filter(|l| *l > start)
                .min();
        next.map_or(lines.len(), |l| l - 1)
    });
    end = end.min(lines.len());
    if exact.is_none() && n.file_type == "code" && !n.is_package() && start >= 1 && start <= end {
        end = own_body(lines, start, end);
    }
    while end > start && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    end
}

/// The leading whitespace of a line, in characters.
fn indent(l: &str) -> usize {
    l.len() - l.trim_start().len()
}

/// A line that is not code of the symbol above it: a comment, an attribute or a decorator.
fn is_prelude(t: &str) -> bool {
    t.starts_with("//")
        || t.starts_with("/*")
        || t.starts_with("*/")
        || t.starts_with("* ")
        || t == "*"
        || t.starts_with('#')
        || t.starts_with('@')
}

/// `end` cut back to the body of the symbol that starts at `start` (both 1-based).
fn own_body(lines: &[String], start: usize, end: usize) -> usize {
    let ind = indent(&lines[start - 1]);
    let head = &lines[start - 1];
    // a symbol whose braces close on its own line has no more body
    let (open, close) = (head.matches('{').count(), head.matches('}').count());
    if open > 0 && open == close {
        return start;
    }
    let mut cut = end;
    for i in start + 1..=end {
        let l = &lines[i - 1];
        let t = l.trim();
        if t.is_empty() || indent(l) > ind {
            continue;
        }
        if indent(l) == ind && (t.starts_with('}') || t == "end" || t.starts_with("end ")) {
            cut = i; // the closing line is part of the body
            break;
        }
        // a signature or a bracket that continues the symbol
        if indent(l) == ind && (t.starts_with([')', ']', '{']) || t.starts_with("where ")) {
            continue;
        }
        cut = i - 1;
        break;
    }
    // the next symbol's comment, attribute or decorator, in or below the symbol's own column
    while cut > start {
        let l = &lines[cut - 1];
        let t = l.trim();
        if t.is_empty() || (indent(l) <= ind && is_prelude(t)) {
            cut -= 1;
        } else {
            break;
        }
    }
    cut
}

/// The first line of `n`'s declaration: `start` moved up over the decorators and attributes
/// (`@x`, `#[x]`) that sit directly above it in the same column.
fn decorated_start(lines: &[String], start: usize) -> usize {
    let ind = indent(&lines[start - 1]);
    let mut s = start;
    while s > 1 {
        let l = &lines[s - 2];
        let t = l.trim();
        if indent(l) == ind && (t.starts_with('@') || t.starts_with("#[")) {
            s -= 1;
        } else {
            break;
        }
    }
    s
}

/// `show NAME`: the symbol's source, from its start line to its end line.
fn show(v: &View<'_>, name: &str, stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let mut node = resolve_one(v, stderr, name)?;
    // Its `source_file` is in another repo's tree: the file of that path here is not it.
    if !node.repo.is_empty() {
        w!(
            stderr,
            "no source for {}: '{}' comes from a merged multi-repo graph. Read it from that repo's own graph.\n",
            node.label,
            node.repo
        )?;
        return Err(Error::Exit(EXIT_NOT_FOUND));
    }
    // D-260: the body of a folded C++ member, unless `FILE:` names only its header.
    let at_def;
    if let Some((file, loc)) = node.definition()
        && split_name(name)
            .0
            .is_none_or(|f| v.names_file(node, file, f))
    {
        at_def = Node {
            source_file: file.to_string(),
            source_location: loc.to_string(),
            ..node.clone()
        };
        node = &at_def;
    }
    let file = &node.source_file;
    let lines = v.lines(file);
    let Some(start) = node_line(node)
        .map(|l| l as usize)
        .filter(|l| *l >= 1 && *l <= lines.len())
    else {
        w!(
            stderr,
            "no source for {}: {}\n",
            node.label,
            fmt_loc(file, node_line(node))
        )?;
        return Err(Error::Exit(EXIT_NOT_FOUND));
    };
    let end = end_line(v, node, &lines);
    let name = simple(symbol(&node.label));
    if node.file_type == "code"
        && !node.is_package()
        && !is_file_node(node)
        && !name.is_empty()
        && !lines[start - 1].contains(name)
        // the name can be on a later line, below a return type or an annotation
        && !parsed_end(file, &lines, start, name).is_some_and(|(_, named)| named)
    {
        w!(
            stderr,
            "warning: {file}:{start} does not mention {name}: the file changed after the graph was built; run `graphify update`\n"
        )?;
    }
    let start = decorated_start(&lines, start);
    w!(stdout, "{file}:{start}-{end}\n")?;
    for l in &lines[start - 1..end.min(start - 1 + SHOW_CAP)] {
        w!(stdout, "{l}\n")?;
    }
    if end - start + 1 > SHOW_CAP {
        w!(
            stdout,
            "... {} more lines; read on from {file}:{}\n",
            end - start + 1 - SHOW_CAP,
            start + SHOW_CAP
        )?;
    }
    Ok(())
}

fn outline(v: &View<'_>, target: &str, stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let in_file = |n: &Node, sf: &str| {
        if target.contains('/') {
            v.names_file(n, sf, target)
        } else {
            !sf.is_empty() && base_name(sf) == target
        }
    };
    // With the repo: two repos of a merged graph hold files of one path.
    let matching = |by: &dyn Fn(&Node, &str) -> bool| -> BTreeSet<(&str, &str)> {
        v.g.nodes
            .iter()
            .flat_map(|n| sites(n).map(move |(sf, _)| (n, sf)))
            .filter(|(n, sf)| by(n, sf))
            .map(|(n, sf)| (n.repo.as_str(), sf))
            .collect()
    };
    let mut files = matching(&in_file);
    if files.is_empty() {
        // No file has that name: it is one without its extension (#5946).
        files = matching(&|n, sf| in_file(n, no_ext(sf)));
    }
    if files.is_empty() {
        w!(stderr, "not found: no file matching '{target}'\n")?;
        return Err(Error::Exit(EXIT_NOT_FOUND));
    }
    let mut rows: Vec<(&str, u32, &str, &str)> =
        v.g.nodes
            .iter()
            .filter(|n| !is_non_symbol(n) && !is_file_node(n))
            .flat_map(|n| sites(n).map(move |(f, l)| (n, f, l)))
            .filter(|(n, f, _)| files.contains(&(n.repo.as_str(), *f)))
            .map(|(n, f, l)| (f, l.unwrap_or(0), n.label.as_str(), n.id.as_str()))
            .collect();
    rows.sort();
    rows.dedup_by(|a, b| (a.0, a.3) == (b.0, b.3));
    if rows.is_empty() {
        w!(stdout, "no symbols recorded for '{target}'\n")?;
    }
    for (f, l, label, _) in rows {
        w!(
            stdout,
            "{}  {label}\n",
            fmt_loc(f, Some(l).filter(|l| *l > 0))
        )?;
    }
    partial_notes(v, &files.iter().map(|f| f.1).collect(), stderr)
}

// ------------------------------------------------------------------ rg cross-check

/// The ripgrep globs of a language family, and whether `#` starts a comment there.
fn family(ext: &str) -> Option<(&'static [&'static str], bool)> {
    Some(match ext {
        "py" | "pyi" => (&["*.py", "*.pyi"], true),
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" => (
            &[
                "*.js", "*.jsx", "*.mjs", "*.cjs", "*.ts", "*.tsx", "*.mts", "*.cts",
            ],
            false,
        ),
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => (
            &[
                "*.c", "*.h", "*.cc", "*.cpp", "*.cxx", "*.hpp", "*.hh", "*.hxx",
            ],
            false,
        ),
        "go" => (&["*.go"], false),
        "rs" => (&["*.rs"], false),
        "java" => (&["*.java"], false),
        "rb" => (&["*.rb"], true),
        "cs" => (&["*.cs"], false),
        "kt" | "kts" => (&["*.kt", "*.kts"], false),
        "swift" => (&["*.swift"], false),
        "php" => (&["*.php"], true),
        "scala" => (&["*.scala"], false),
        "ex" | "exs" => (&["*.ex", "*.exs"], true),
        "dart" => (&["*.dart"], false),
        _ => return None,
    })
}

/// Keywords that start a definition: a name right after them is a declaration, not a call.
const DEF_KEYWORDS: [&str; 9] = [
    "def", "func", "fn", "function", "fun", "sub", "proc", "defn", "class",
];

/// Words that stand before a call, not before a declaration.
const CALL_KEYWORDS: [&str; 22] = [
    "return",
    "throw",
    "new",
    "else",
    "case",
    "do",
    "delete",
    "sizeof",
    "co_await",
    "co_return",
    "co_yield",
    "typeof",
    "await",
    "yield",
    "assert",
    "in",
    "is",
    "as",
    "not",
    "and",
    "or",
    "goto",
];

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// `(file, line, text)` of a call line.
type Hit = (String, u32, String);

/// The call lines of `name(` (an escaped identifier) in the files `globs` name: ripgrep over the
/// source tree, or `git grep` over the revision with `--ref`; `None` when the tool cannot run.
/// The flag is true when the list may be short (rg could not read some file).
fn grep_hits(v: &View<'_>, escaped: &str, globs: &[&str]) -> Option<(Vec<Hit>, bool)> {
    if let Some(r) = &v.rev {
        let pat = format!(r"(^|[^A-Za-z0-9_$]){escaped}[[:space:]]*\(");
        return super::gitref::grep(r, &pat, globs).map(|h| (h, false));
    }
    let mut cmd = Command::new("rg");
    cmd.args([
        "--no-heading",
        "--no-messages",
        "--null",
        "-n",
        "--color",
        "never",
    ])
    .args(["-g", "!graphify-out"]);
    for g in globs {
        cmd.args(["-g", g]);
    }
    cmd.arg("-e")
        .arg(format!(r"(^|[^A-Za-z0-9_$]){escaped}\s*\("))
        .arg(".")
        .current_dir(&v.root);
    let out = cmd.output().ok()?;
    // rg exits 1 for no match, and 2 when it could not read some file but may still have
    // printed hits: keep them and say the list may be short.
    let partial = out.status.code() == Some(2);
    if !matches!(out.status.code(), Some(0..=2)) || (partial && out.stdout.is_empty()) {
        return None;
    }
    let mut hits = Vec::new();
    for raw in go_lossy(&out.stdout).lines() {
        let Some((file, rest)) = raw.split_once('\0') else {
            continue;
        };
        let Some((line, text)) = rest.split_once(':') else {
            continue;
        };
        let Ok(line) = line.parse::<u32>() else {
            continue;
        };
        hits.push((
            file.strip_prefix("./").unwrap_or(file).to_string(),
            line,
            text.to_string(),
        ));
    }
    Some((hits, partial))
}

/// The call lines `rg` finds that the graph has no edge for; `None` when rg cannot run.
fn rg_misses(
    v: &View<'_>,
    target: &Node,
    graph_sites: &HashSet<(String, u32)>,
) -> Option<(Vec<Hit>, bool)> {
    let name = simple(symbol(&target.label));
    if name.is_empty() {
        return Some((Vec::new(), false));
    }
    let ext = target.source_file.rsplit_once('.').map_or("", |(_, e)| e);
    let fam = family(ext);
    let escaped: String = name
        .chars()
        .flat_map(|c| {
            if c.is_alphanumeric() || c == '_' {
                vec![c]
            } else {
                vec!['\\', c]
            }
        })
        .collect();
    let (hits, partial) = grep_hits(v, &escaped, fam.map_or(&[][..], |f| f.0))?;
    let hash_comment = fam.is_some_and(|f| f.1);
    // C, C++, Java and C# declare `int f(int x);` with a type before the name.
    let typed = matches!(
        ext,
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" | "java" | "cs"
    );
    // A line the graph resolved to a call edge into some node of this name belongs to that
    // callee already (a same-named method elsewhere); a line whose edges go to other names
    // may still hold a call to this one. A node of this name defines on its own line.
    // D-1270: a call of a constructor is a call of the name of its class too.
    let class_of = v.g.constructor_classes();
    let named = |id: &str| {
        v.by_id
            .get(id)
            .is_some_and(|t| simple(symbol(&t.label)) == name)
    };
    let known: HashSet<(&str, u32)> = v
        .g
        .links
        .iter()
        .filter(|l| is_call(l))
        .filter(|l| named(&l.target) || class_of.get(l.target.as_str()).is_some_and(|c| named(c)))
        .flat_map(|l| {
            (l.locations()).filter_map(move |at| Some((l.source_file.as_str(), line_of(at)?)))
        })
        .chain(
            v.g.nodes
                .iter()
                // `size = size()` in a class body still calls `size` (D-265)
                .filter(|n| !n.is_value() && simple(symbol(&n.label)) == name)
                .flat_map(sites)
                .filter_map(|(f, l)| l.map(|l| (f, l))),
        )
        .collect();
    // A bare `len(x)` in Go is the builtin, never the method `T.len()` (#563).
    let builtin = ext == "go" && symbol(&target.label).contains('.') && GO_BUILTINS.contains(&name);
    let selected = format!(".{name}(");
    let mut misses = Vec::new();
    for (file, line, text) in &hits {
        let (file, line) = (file.as_str(), *line);
        let text = text.trim();
        if graph_sites.contains(&(file.to_string(), line))
            || known.contains(&(file, line))
            || (!v.filter.tests && is_test_path(file))
            || is_comment(text, hash_comment)
            || is_definition(text, name, typed)
            || (builtin
                && !text.contains(&selected)
                // `c.store().` + `delete(k)` on the next line is the method
                && !v.text(file, line.checked_sub(1)).ends_with('.'))
        {
            continue;
        }
        misses.push((file.to_string(), line, text.to_string()));
    }
    misses.sort();
    Some((misses, partial))
}

/// A function, or a type by the keyword on its definition line. Go marks no const or field, so
/// the node alone does not tell them from a class.
fn can_be_called(v: &View<'_>, n: &Node) -> bool {
    const TYPES: [&str; 8] = [
        "class",
        "enum",
        "interface",
        "object",
        "record",
        "struct",
        "trait",
        "type",
    ];
    if n.label.ends_with(')') {
        return true;
    }
    if n.is_value() {
        return false;
    }
    // The recorded line of an annotated type is that of its first annotation.
    let Some(start) = line_of(&n.source_location) else {
        return false;
    };
    let mut open = 0i32;
    for line in start..start + 20 {
        let def = v.text(&n.source_file, Some(line));
        if def.contains("=>")
            || def
                .split(|c: char| !is_ident(c))
                .any(|w| TYPES.contains(&w))
        {
            return true;
        }
        if open <= 0 && !def.trim_start().starts_with(['@', '[', '#']) {
            break;
        }
        open += def.matches('(').count() as i32 - def.matches(')').count() as i32;
    }
    false
}

fn is_comment(text: &str, hash: bool) -> bool {
    text.starts_with("//")
        || text.starts_with("/*")
        || text == "*"
        || text.starts_with("* ")
        || text.starts_with("*/")
        || (hash && text.starts_with('#'))
}

/// `name(` is a declaration when a definition keyword stands right before it, past a Go
/// receiver: `def f(`, `pub fn f(`, `func (r T) f(`. A keyword earlier on the line (`go func() {
/// f() }()`, `xs.map(function (x) { return f(x) })`) leaves it a call.
fn is_definition(text: &str, name: &str, typed: bool) -> bool {
    let mut from = 0;
    while let Some(i) = text[from..].find(name) {
        let at = from + i;
        let (before, after) = (&text[..at], &text[at + name.len()..]);
        let bounded = !before.chars().next_back().is_some_and(is_ident);
        if bounded && after.trim_start().starts_with('(') {
            let mut p = before.trim_end();
            let receiver = p.ends_with(')');
            if receiver {
                // a receiver group: back to its opening parenthesis
                let mut depth = 0;
                for (k, c) in p.char_indices().rev() {
                    match c {
                        ')' => depth += 1,
                        '(' => {
                            depth -= 1;
                            if depth == 0 {
                                p = p[..k].trim_end();
                                break;
                            }
                        }
                        _ => {}
                    }
                }
            }
            let last = p.rsplit(|c: char| !is_ident(c)).next().unwrap_or("");
            // `int f(`: a type right before the name, unless it is a keyword that starts a call.
            let typed_decl =
                typed && !receiver && !last.is_empty() && !CALL_KEYWORDS.contains(&last);
            return DEF_KEYWORDS.contains(&last) || typed_decl;
        }
        from = at + name.len();
    }
    false
}
