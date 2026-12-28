//! D-483: upstream 0.9.126 `extractors/liquid.py`, the references a `.liquid` file of a Shopify
//! theme makes to the rest of the theme: snippets, sections, blocks, assets, translation keys,
//! settings, metafields, custom elements and CSS classes. Outside a theme (no
//! `layout/theme.liquid` at most three levels up, inside the run) a file gives its file node
//! alone. A scanner, no grammar. `shopify_json.rs` shares the collector [`Out`].

use crate::fasthash::{HashMap, HashSet};
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};

use arborist_grammars::javascript;
use gostd::filepath::{Walk, walk_dir};
use gostd::json::{DecodeState, Error as JsonError, Unmarshal};
use gostd::regexp::Regexp;

use super::builder::Builder;
use super::css::{selector_id, selectors};
use super::extract::Result;
use super::xaml::{Scan, active_scan};
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Node, Relation, file_of, line as model_line};

const THEME_ROOT_LEVELS: usize = 3;
const MAX_READ: u64 = 8 * 1024 * 1024;
const MAX_INDEXED_FILES: usize = 4000;
const MAX_DEPTH: usize = 32;
const LIQUID_DIRS: [&str; 5] = ["layout", "sections", "blocks", "snippets", "templates"];
const METAFIELD_OWNERS: [&str; 13] = [
    "product",
    "variant",
    "collection",
    "shop",
    "article",
    "page",
    "blog",
    "order",
    "customer",
    "company",
    "location",
    "market",
    "company_location",
];
/// Hyphenated names the HTML Standard never lets be custom elements.
const RESERVED_ELEMENTS: [&str; 8] = [
    "annotation-xml",
    "color-profile",
    "font-face",
    "font-face-src",
    "font-face-uri",
    "font-face-format",
    "font-face-name",
    "missing-glyph",
];

macro_rules! regexps {
    ($($name:ident = $re:expr;)*) => {
        $(static $name: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile($re));)*
    };
}

regexps! {
    STMT_NAME = r"^\s*([A-Za-z_][\pL\pN_]*)";
    NAME_ARG = r#"^\s*(?:'([^'"\n]*)'|"([^'"\n]*)")"#;
    BLOCK_TYPE = r#"\btype\s*:\s*(?:'([^'"\n]*)'|"([^'"\n]*)")"#;
    FILTER = r#"(?:'([^'"\n]+)'|"([^'"\n]+)")\s*\|\s*([\pL\pN_]+)"#;
    JSON_COMMENT = r#"(?s)"(?:[^"\\\n]|\\.)*"?|//[^\n]*|/\*.*?\*/|/\*.*"#;
    JSON_COMMENT_OPEN = r#"(?s)"(?:[^"\\\n]|\\.)*"?|//[^\n]*"#;
    ID_PROP = r#""id"\s*:\s*"([^"\\\n]+)""#;
    KEY_PROP = r#""key"\s*:\s*"((?:[^"\\\n]|\\.)*)""#;
    SETTING_USE = r#"(section\.settings|block\.settings|settings)(?:\.([A-Za-z_][\pL\pN_]*)|\[\s*(?:'([\pL\pN_-]+)'|"([\pL\pN_-]+)")\s*\])"#;
    METAFIELD_USE = r#"\b(\w+)\.metafields\.(\w+)\.(\w+)|(?:\b(\w+)\.)?metafields\[['"]([\w-]+)['"]\]\[['"]([\w-]+)['"]\]"#;
    CE_USE = r#"<([a-z][a-z0-9_.]*(?:-[a-z0-9_.]+)+)|is\s*=\s*(?:"([a-z][a-z0-9_.]*(?:-[a-z0-9_.]+)+)"|'([a-z][a-z0-9_.]*(?:-[a-z0-9_.]+)+)')"#;
    CE_DEFINE = r#"customElements\s*\.\s*define\s*\(\s*(?:'([a-z][\w.]*(?:-[\w.]*)+)'|"([a-z][\w.]*(?:-[\w.]*)+)")"#;
    CLASS_ATTR = r#"class\s*=\s*(?:"([^"]*)"|'([^']*)')"#;
    CLASS_NAME = r"^[A-Za-z_-][\pL\pN_:/.%-]*$";
    JAVASCRIPT_OPEN = r"\{%-?\s*javascript\s*-?%\}";
    STYLESHEET_OPEN = r"\{%-?\s*stylesheet\s*-?%\}";
}

/// The capture offsets of every match of `re` in `s`.
fn captures(re: &Regexp, s: &str) -> Vec<Vec<Option<(usize, usize)>>> {
    re.find_all_submatch_index(s.as_bytes(), -1)
}

/// The text of the first of the groups `g` that matched.
fn group<'s>(s: &'s str, m: &[Option<(usize, usize)>], g: &[usize]) -> Option<&'s str> {
    g.iter().find_map(|&i| m[i]).map(|(a, e)| &s[a..e])
}

fn is_word(c: char) -> bool {
    gostd::unicode::is_letter(c) || gostd::unicode::is_number(c) || c == '_'
}

fn newlines(s: &str) -> i64 {
    s.bytes().filter(|&b| b == b'\n').count() as i64
}

/// The newline offsets of a text, so that the line of an offset costs no rescan.
struct Lines(Vec<usize>);

impl Lines {
    fn new(s: &str) -> Lines {
        Lines(s.match_indices('\n').map(|(i, _)| i).collect())
    }

    /// The newlines before `at`.
    fn before(&self, at: usize) -> i64 {
        self.0.partition_point(|&n| n < at) as i64
    }
}

/// Upstream `_read_source_text`: the cp1252 fallback, then universal newlines.
pub(super) fn decode(raw: &[u8]) -> String {
    super::pascal::source_text(raw)
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

/// Every character but newlines becomes a space.
fn blank(s: &str) -> String {
    s.chars()
        .map(|c| if c == '\n' { '\n' } else { ' ' })
        .collect()
}

/// `text` with each match of `re` blanked, unless it starts with `"`. A `/*` with no end stays,
/// and `open` (`re` without block comments) reads the rest.
///
/// A string may lack its closing quote, so that no quote is scanned twice.
fn blank_matches(re: &Regexp, open: &Regexp, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    for (a, e) in re.find_all_string_index(text, -1) {
        if text[a..].starts_with("/*") && !(e - a >= 4 && text[..e].ends_with("*/")) {
            out.push_str(&text[pos..a + 2]);
            out.push_str(&blank_matches(open, open, &text[a + 2..]));
            return out;
        }
        if !text[a..].starts_with('"') {
            out.push_str(&text[pos..a]);
            out.push_str(&blank(&text[a..e]));
            pos = e;
        }
    }
    out.push_str(&text[pos..]);
    out
}

/// `js` with its comments blanked; strings and template literals are kept. As upstream's
/// `_JS_NOISE`, a quote with no closer is plain text and the scan goes on after it.
fn blank_js_comments(js: &str) -> String {
    let b = js.as_bytes();
    let mut out = String::with_capacity(js.len());
    let (mut copied, mut i) = (0, 0);
    // Where each of `"`, `'` and `` ` `` can next have a closer, and whether a `*/` is left: no
    // failed search is repeated.
    let mut dead = [0; 3];
    let mut block = true;
    while i < b.len() {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'/') => {
                let end = js[i..].find('\n').map_or(js.len(), |n| i + n);
                out.push_str(&js[copied..i]);
                out.push_str(&blank(&js[i..end]));
                (copied, i) = (end, end);
            }
            b'/' if block && b.get(i + 1) == Some(&b'*') => match js[i + 2..].find("*/") {
                Some(n) => {
                    let end = i + 2 + n + 2;
                    out.push_str(&js[copied..i]);
                    out.push_str(&blank(&js[i..end]));
                    (copied, i) = (end, end);
                }
                None => {
                    block = false;
                    i += 1;
                }
            },
            q @ (b'"' | b'\'' | b'`') => {
                let k = b"\"'`".iter().position(|&x| x == q).unwrap_or(0);
                if i < dead[k] {
                    i += 1;
                    continue;
                }
                let mut j = i + 1;
                while j < b.len() && b[j] != q && (q == b'`' || b[j] != b'\n') {
                    j += if b[j] == b'\\' { 2 } else { 1 };
                }
                if b.get(j) == Some(&q) {
                    i = j + 1;
                } else {
                    dead[k] = j;
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    out.push_str(&js[copied..]);
    out
}

pub(super) fn strip_json_comments(text: &str) -> String {
    blank_matches(&JSON_COMMENT, &JSON_COMMENT_OPEN, text)
}

/// A JSON value with its objects in document order, as Python's `json.loads` keeps them. Numbers
/// and booleans are not read.
pub(super) enum Json {
    Other,
    Str(String),
    Arr(Vec<Json>),
    /// The entries in order, and the place of each name.
    Obj(Vec<(String, Json)>, HashMap<String, usize>),
}

impl Json {
    pub(super) fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(o, at) => at.get(key).map(|&i| &o[i].1),
            _ => None,
        }
    }

    pub(super) fn str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    fn arr(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }

    fn children(&self) -> Vec<&Json> {
        match self {
            Json::Arr(a) => a.iter().collect(),
            Json::Obj(o, _) => o.iter().map(|(_, v)| v).collect(),
            _ => Vec::new(),
        }
    }

    // ponytail: values nested over 128 deep are dropped; no theme file comes near that.
    fn read(d: &mut DecodeState<'_>, depth: usize) -> std::result::Result<Json, JsonError> {
        Ok(match d.peek() {
            b'"' => Json::Str(d.read_string()?.unwrap_or_default()),
            b'[' if depth < 128 => {
                let mut a = Vec::new();
                d.read_array(|d, _| {
                    a.push(Json::read(d, depth + 1)?);
                    Ok(())
                })?;
                Json::Arr(a)
            }
            b'{' if depth < 128 => {
                let mut o: Vec<(String, Json)> = Vec::new();
                let mut at: HashMap<String, usize> = HashMap::default();
                d.read_object(|d, k| {
                    let v = Json::read(d, depth + 1)?;
                    // A repeated name keeps its first place and takes the last value.
                    match at.get(&k) {
                        Some(&i) => o[i].1 = v,
                        None => {
                            at.insert(k.clone(), o.len());
                            o.push((k, v));
                        }
                    }
                    Ok(())
                })?;
                Json::Obj(o, at)
            }
            _ => {
                d.skip_value()?;
                Json::Other
            }
        })
    }
}

#[derive(Default)]
struct Doc(Option<Json>);

impl Unmarshal for Doc {
    const GO_TYPE: &'static str = "interface {}";
    fn unmarshal_json(&mut self, d: &mut DecodeState<'_>) -> std::result::Result<(), JsonError> {
        self.0 = Some(Json::read(d, 0)?);
        Ok(())
    }
}

pub(super) fn parse_json(text: &str) -> Option<Json> {
    gostd::json::unmarshal::<Doc>(text.as_bytes()).ok()?.0
}

/// The setting ids of `config/settings_schema.json` with the line of each, in text order.
type Settings = Vec<(String, i64)>;

/// Class name -> (selector node id, file, line).
type Classes = HashMap<String, Vec<(String, String, i64)>>;

/// A definition of `.shopify/metafields.json`.
struct Metafield {
    name: String,
    kind: String,
    line: i64,
}

/// `(namespace, key)` -> owner -> definition.
type Metafields = HashMap<(String, String), BTreeMap<String, Metafield>>;

/// What the settings resolver needs from one theme file.
struct FileInfo {
    rel: String,
    own: HashMap<String, i64>,
    block_ids: Vec<HashMap<String, i64>>,
    static_blocks: HashSet<String>,
}

/// The settings and render graph of a theme's sections, blocks and snippets.
#[derive(Default)]
struct Index {
    files: Vec<FileInfo>,
    /// `snippets/x.liquid` -> the files that render it, both theme-relative.
    callers: HashMap<String, Vec<String>>,
}

/// The themes of one run, by the root-relative directory of each.
#[derive(Default)]
pub(super) struct Themes(Mutex<HashMap<String, Arc<Theme>>>);

/// One theme: the run's root, its directory below it, and what its files share, read once.
pub(super) struct Theme {
    scan_root: PathBuf,
    /// Slash-relative, "" at the run's root.
    dir: String,
    real: OnceLock<PathBuf>,
    settings: OnceLock<Option<Settings>>,
    setting_lines: OnceLock<HashMap<String, i64>>,
    locale: OnceLock<Option<(String, Json)>>,
    schema_locale: OnceLock<Option<(String, Json)>>,
    metafields: OnceLock<Option<Metafields>>,
    defines: OnceLock<HashMap<String, (String, i64)>>,
    css: OnceLock<Classes>,
    index: OnceLock<Index>,
    digest: OnceLock<String>,
}

/// The theme of `rel`: the nearest ancestor within three levels, inside the run, that holds
/// `layout/theme.liquid` (upstream `_find_theme_root`).
pub(super) fn theme_of(scan: &Scan, rel: &str) -> Option<Arc<Theme>> {
    let mut dir = rel;
    for _ in 0..THEME_ROOT_LEVELS {
        if dir.is_empty() {
            return None;
        }
        dir = dir.rsplit_once('/').map_or("", |(d, _)| d);
        if scan.root.join(dir).join("layout/theme.liquid").is_file() {
            let mut all = scan.themes.0.lock().unwrap_or_else(PoisonError::into_inner);
            return Some(
                all.entry(dir.to_string())
                    .or_insert_with(|| {
                        Arc::new(Theme {
                            scan_root: scan.root.clone(),
                            dir: dir.to_string(),
                            real: OnceLock::new(),
                            settings: OnceLock::new(),
                            setting_lines: OnceLock::new(),
                            locale: OnceLock::new(),
                            schema_locale: OnceLock::new(),
                            metafields: OnceLock::new(),
                            defines: OnceLock::new(),
                            css: OnceLock::new(),
                            index: OnceLock::new(),
                            digest: OnceLock::new(),
                        })
                    })
                    .clone(),
            );
        }
    }
    None
}

/// Whether `rel` is a theme's template, section group, or settings file (upstream
/// `is_shopify_theme_json_path`).
fn theme_json(scan: &Scan, rel: &str) -> Option<Arc<Theme>> {
    if !gostd::strings::to_lower(rel).ends_with(".json") {
        return None;
    }
    let theme = theme_of(scan, rel)?;
    let parts: Vec<&str> = theme.local(rel).split('/').collect();
    let routed = match parts[0] {
        "templates" => (2..=3).contains(&parts.len()),
        "sections" => parts.len() == 2,
        _ => matches!(
            parts[..],
            ["config", "settings_schema.json" | "settings_data.json"]
        ),
    };
    routed.then_some(theme)
}

pub(super) fn is_theme_json(rel: &str) -> bool {
    active_scan().is_some_and(|s| theme_json(&s, rel).is_some())
}

/// The cache key part of a theme file that reads other theme files: their names, sizes and
/// modification times.
pub(super) fn theme_digest(scan: &Scan, rel: &str) -> Option<String> {
    let theme = if gostd::strings::to_lower(rel).ends_with(".liquid") {
        theme_of(scan, rel)?
    } else {
        theme_json(scan, rel)?
    };
    Some(theme.digest().to_string())
}

pub(super) fn theme_digests(root: &Path, files: &[String]) -> BTreeSet<(String, String)> {
    let scan = Scan::new(root, &[]);
    let mut dirs = HashSet::default();
    files
        .iter()
        .filter(|f| {
            let f = gostd::strings::to_lower(f);
            (f.ends_with(".liquid") || f.ends_with(".json"))
                && dirs.insert(f.rsplit_once('/').map_or("", |(d, _)| d).to_string())
        })
        .filter_map(|f| theme_of(&scan, f))
        .map(|t| (t.dir.clone(), t.digest().to_string()))
        .collect()
}

impl Theme {
    pub(super) fn join(&self, path: &str) -> String {
        if self.dir.is_empty() {
            path.to_string()
        } else {
            format!("{}/{path}", self.dir)
        }
    }

    /// `rel` below the theme's directory.
    pub(super) fn local<'a>(&self, rel: &'a str) -> &'a str {
        rel.strip_prefix(&self.dir)
            .map_or(rel, |r| r.trim_start_matches('/'))
    }

    fn abs(&self, rel: &str) -> PathBuf {
        self.scan_root.join(rel)
    }

    pub(super) fn is_file(&self, rel: &str) -> bool {
        self.abs(rel).is_file()
    }

    /// Whether `rel`, links followed as far as it exists, stays inside the theme.
    fn inside(&self, rel: &str) -> bool {
        // No path this long opens, and the walk up its ancestors is quadratic.
        if rel.len() > 4096 {
            return false;
        }
        let real = self.real.get_or_init(|| {
            let root = self.abs(&self.dir);
            root.canonicalize().unwrap_or(root)
        });
        self.abs(rel)
            .ancestors()
            .find_map(|a| a.canonicalize().ok())
            .is_some_and(|p| p.starts_with(real))
    }

    /// The files of the theme folder `area` whose name ends `suffix`, sorted, run-relative.
    fn list(&self, area: &str, suffix: &str) -> Vec<String> {
        let folder = self.join(area);
        let Ok(real) = self.abs(&folder).canonicalize() else {
            return Vec::new();
        };
        if !self.inside(&folder) {
            return Vec::new();
        }
        // `walk_dir` gives names in byte order.
        let mut names: Vec<String> = Vec::new();
        let _ = walk_dir(&real, |path, d, _| match d {
            Some(d) if path != real => {
                if let Some(n) = d.name.to_str().filter(|n| n.ends_with(suffix)) {
                    names.push(n.to_string());
                }
                if d.file_type.is_dir() {
                    Walk::SkipDir
                } else {
                    Walk::Continue
                }
            }
            _ => Walk::Continue,
        });
        names
            .into_iter()
            .map(|n| format!("{folder}/{n}"))
            .filter(|f| self.is_file(f) && self.inside(f))
            .collect()
    }

    /// The text of a file of the theme. `None` for a link out of the theme, anything that is no
    /// regular file, and over [`MAX_READ`] bytes (`/proc` files report size 0).
    fn read(&self, rel: &str) -> Option<String> {
        if !self.is_file(rel) || !self.inside(rel) {
            return None;
        }
        let file = std::fs::File::open(self.abs(rel)).ok()?;
        let mut raw = Vec::new();
        file.take(MAX_READ + 1).read_to_end(&mut raw).ok()?;
        (raw.len() as u64 <= MAX_READ).then(|| decode(&raw))
    }

    /// The text of a JSON file small enough to parse, and its value.
    fn read_json(&self, rel: &str) -> Option<(String, Json)> {
        let text = strip_json_comments(&self.read(rel)?);
        let data = parse_json(&text)?;
        Some((text, data))
    }

    pub(super) fn settings(&self) -> Option<&Settings> {
        let read = || {
            let (text, data) = self.read_json(&self.join("config/settings_schema.json"))?;
            let mut found: HashSet<&str> = HashSet::default();
            let mut stack = vec![&data];
            while let Some(node) = stack.pop() {
                if let Some(id) = node.get("id").and_then(Json::str)
                    && node.get("type").is_some()
                {
                    found.insert(id);
                }
                stack.extend(node.children());
            }
            let mut ids = Settings::new();
            let (mut line, mut pos) = (1, 0);
            for m in captures(&ID_PROP, &text) {
                let id = group(&text, &m, &[1]).unwrap_or_default();
                let at = m[0].map_or(0, |x| x.0);
                line += newlines(&text[pos..at]);
                pos = at;
                if found.remove(id) {
                    ids.push((id.to_string(), line));
                }
            }
            let mut rest: Vec<&str> = found.into_iter().collect();
            rest.sort();
            ids.extend(rest.into_iter().map(|id| (id.to_string(), 1)));
            Some(ids)
        };
        self.settings.get_or_init(read).as_ref()
    }

    /// The line of the global setting `id` in `config/settings_schema.json`.
    fn setting_line(&self, id: &str) -> Option<i64> {
        self.setting_lines
            .get_or_init(|| self.settings().into_iter().flatten().cloned().collect())
            .get(id)
            .copied()
    }

    /// The parsed `locales/*<suffix>` file when exactly one exists.
    fn default_locale<'a>(
        &self,
        cell: &'a OnceLock<Option<(String, Json)>>,
        suffix: &str,
    ) -> Option<&'a (String, Json)> {
        cell.get_or_init(|| {
            let [path] = &self.list("locales", suffix)[..] else {
                return None;
            };
            let (_, data) = self.read_json(path)?;
            matches!(data, Json::Obj(..)).then(|| (path.clone(), data))
        })
        .as_ref()
    }

    fn metafields(&self) -> Option<&Metafields> {
        let read = || {
            let (text, data) = self.read_json(&self.join(".shopify/metafields.json"))?;
            let Json::Obj(owners, _) = data else {
                return None;
            };
            let newline = Lines::new(&text);
            let lines: Vec<(&str, i64)> = captures(&KEY_PROP, &text)
                .iter()
                .map(|m| {
                    let at = m[0].map_or(0, |x| x.0);
                    let key = group(&text, m, &[1]).unwrap_or_default();
                    (key, 1 + newline.before(at))
                })
                .collect();
            let mut defs = Metafields::default();
            let mut index = 0;
            for (owner, entries) in &owners {
                for entry in entries.arr().unwrap_or_default() {
                    let field = |k| entry.get(k).and_then(Json::str);
                    let (Some(key), Some(ns)) = (field("key"), field("namespace")) else {
                        continue;
                    };
                    let line = lines.get(index).filter(|l| l.0 == key).map_or(1, |l| l.1);
                    index += 1;
                    defs.entry((ns.to_string(), key.to_string()))
                        .or_default()
                        .entry(owner.clone())
                        .or_insert_with(|| Metafield {
                            name: field("name").unwrap_or_default().to_string(),
                            kind: entry
                                .get("type")
                                .and_then(|t| t.get("name")?.str())
                                .unwrap_or_default()
                                .to_string(),
                            line,
                        });
                }
            }
            Some(defs)
        };
        self.metafields.get_or_init(read).as_ref()
    }

    /// `assets/` files ending one of `suffixes`, then the Liquid directories.
    fn sources(&self, suffixes: [&str; 2]) -> Vec<(String, bool)> {
        let assets = suffixes
            .iter()
            .flat_map(|s| self.list("assets", s))
            .map(|f| (f, true));
        let liquid = LIQUID_DIRS
            .iter()
            .flat_map(|d| {
                let mut files = self.list(d, ".liquid");
                files.truncate(MAX_INDEXED_FILES);
                files
            })
            .map(|f| (f, false));
        assets.chain(liquid).collect()
    }

    /// Every `customElements.define('x-y', ...)` of the theme's JS: name -> (file, line). The
    /// first in file order wins.
    fn defines(&self) -> &HashMap<String, (String, i64)> {
        self.defines.get_or_init(|| {
            let mut found = HashMap::default();
            for (f, asset) in self.sources([".js", ".js.liquid"]) {
                let Some(text) = self.read(&f).filter(|t| t.contains("customElements")) else {
                    continue;
                };
                // The JS of a Liquid file is its `{% javascript %}` bodies.
                let spans: Vec<(usize, usize)> = if asset {
                    vec![(0, text.len())]
                } else {
                    end_tag_bodies(&JAVASCRIPT_OPEN, &text, "endjavascript")
                };
                let (mut line, mut pos) = (1, 0);
                for (begin, stop) in spans {
                    let js = blank_js_comments(&text[begin..stop]);
                    line += newlines(&text[pos..begin]);
                    pos = begin;
                    let lines = Lines::new(&js);
                    for m in captures(&CE_DEFINE, &js) {
                        let at = m[0].map_or(0, |x| x.0);
                        let name = group(&js, &m, &[1, 2]).unwrap_or_default();
                        found
                            .entry(name.to_string())
                            .or_insert_with(|| (f.clone(), line + lines.before(at)));
                    }
                }
            }
            found
        })
    }

    /// Class name -> (selector node id, file, line) of every `.name` selector the theme defines.
    fn css_classes(&self) -> &Classes {
        self.css.get_or_init(|| {
            let mut index = Classes::default();
            let mut add = |f: &str, css: &str, offset: i64| {
                let mut seen = HashSet::default();
                for (selector, line) in selectors(css) {
                    if let Some(name) = selector.strip_prefix('.')
                        && seen.insert(name.to_string())
                    {
                        index.entry(name.to_string()).or_default().push((
                            selector_id(f, &selector),
                            f.to_string(),
                            line + offset,
                        ));
                    }
                }
            };
            for (f, asset) in self.sources([".css", ".css.liquid"]) {
                let Some(text) = self.read(&f) else {
                    continue;
                };
                if asset {
                    if f.ends_with(".liquid") {
                        add(&f, &strip_liquid(&text, false, false), 0);
                    } else {
                        add(&f, &text, 0);
                    }
                    continue;
                }
                let (mut line, mut pos) = (0, 0);
                for (begin, stop) in end_tag_bodies(&STYLESHEET_OPEN, &text, "endstylesheet") {
                    line += newlines(&text[pos..begin]);
                    pos = begin;
                    add(&f, &text[begin..stop], line);
                }
            }
            index
        })
    }

    fn index(self: &Arc<Self>) -> &Index {
        self.index.get_or_init(|| {
            let mut index = Index::default();
            for area in ["sections", "blocks", "snippets"] {
                let mut files = self.list(area, ".liquid");
                files.truncate(MAX_INDEXED_FILES);
                for rel in files {
                    let Some(text) = self.read(&rel) else {
                        continue;
                    };
                    let mut out = Out::new(&rel, self.clone());
                    out.want_html = false;
                    out.scan(&text);
                    let local = self.local(&rel).to_string();
                    for (target, relation) in &out.linked {
                        let target = self.local(target);
                        if *relation == Relation::IMPORTS && target.starts_with("snippets/") {
                            let callers = index.callers.entry(target.to_string()).or_default();
                            if !callers.contains(&local) {
                                callers.push(local.clone());
                            }
                        }
                    }
                    index.files.push(FileInfo {
                        rel: local,
                        own: out.own_settings,
                        block_ids: out.block_settings,
                        static_blocks: out.static_blocks,
                    });
                }
            }
            index
        })
    }

    pub(super) fn digest(&self) -> &str {
        self.digest.get_or_init(|| {
            let mut all = Vec::new();
            for folder in LIQUID_DIRS
                .iter()
                .chain(&["assets", "config", "locales", ".shopify"])
            {
                let folder_rel = self.join(folder);
                let Ok(real) = self.abs(&folder_rel).canonicalize() else {
                    continue;
                };
                if !self.inside(&folder_rel) {
                    continue;
                }
                // Links to directories inside are not walked: a loop of links has no end.
                let _ = walk_dir(&real, |path, d, _| {
                    if d.is_some_and(|d| !d.file_type.is_dir())
                        && let Ok(m) = std::fs::metadata(path)
                    {
                        let below = path.strip_prefix(&real).unwrap_or(path);
                        all.push(format!(
                            "{folder}/{} {} {:?}",
                            below.display(),
                            m.len(),
                            m.modified().ok()
                        ));
                    }
                    Walk::Continue
                });
            }
            crate::cache::hash_bytes(all.join("\n").as_bytes())
        })
    }
}

fn safe_component(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\', '\0']) && !name.contains("..")
}

/// A relative asset name that cannot leave `assets/`.
fn safe_asset(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('/')
        && !name.contains(['\\', '\0'])
        && !name.contains("..")
}

/// The offset of the first `"name"` in `body` from `from`.
fn find_quoted(body: &str, from: usize, name: &str) -> Option<usize> {
    body[from..].find(&format!("\"{name}\"")).map(|i| from + i)
}

/// Each text between two `"` of `body` from `from` -> the offset of its first opening quote.
fn quoted(body: &str, from: usize) -> HashMap<&str, usize> {
    let mut found = HashMap::default();
    let mut quotes = body[from..].match_indices('"').map(|(i, _)| from + i);
    let Some(mut open) = quotes.next() else {
        return found;
    };
    for close in quotes {
        found.entry(&body[open + 1..close]).or_insert(open);
        open = close;
    }
    found
}

/// Each `name` of a `"type": "name"` in `body` from `from` -> the offset of the first.
fn typed(body: &str, from: usize) -> HashMap<&str, usize> {
    let mut found = HashMap::default();
    for (i, m) in body[from..].match_indices("\"type\"") {
        let rest = body[from + i + m.len()..].trim_start_matches(gostd::unicode::is_space);
        let value = rest.strip_prefix(':').and_then(|r| {
            r.trim_start_matches(gostd::unicode::is_space)
                .strip_prefix('"')?
                .split_once('"')
        });
        if let Some((name, _)) = value {
            found.entry(name).or_insert(from + i);
        }
    }
    found
}

/// The offset just after the string that opens at `open`.
fn string_end(text: &str, open: usize) -> Option<usize> {
    let b = text.as_bytes();
    let mut i = open + 1;
    while i < b.len() {
        match b[i] {
            b'"' => return Some(i + 1),
            b'\\' => i += 2,
            _ => i += 1,
        }
    }
    None
}

/// Setting ids of a `{% schema %}`: those of `settings[]`, and per `blocks[]` entry those of its
/// `settings[]`, each with its line.
struct SchemaIds<'a> {
    matches: Vec<(&'a str, i64)>,
    first_of: HashMap<&'a str, i64>,
    first_line: i64,
    counter: usize,
    own: HashMap<String, i64>,
    per_block: Vec<HashMap<String, i64>>,
}

/// A step of the path to a schema value.
enum Seg<'a> {
    Key(&'a str),
    Index(usize),
}

impl<'a> SchemaIds<'a> {
    fn walk<'d>(&mut self, node: &'d Json, path: &mut Vec<Seg<'d>>, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        match node {
            Json::Obj(o, _) => {
                for (key, value) in o {
                    match value.str() {
                        Some(id) if key == "id" => self.id(node, id, path),
                        _ => {
                            path.push(Seg::Key(key));
                            self.walk(value, path, depth + 1);
                            path.pop();
                        }
                    }
                }
            }
            Json::Arr(a) => {
                for (i, value) in a.iter().enumerate() {
                    path.push(Seg::Index(i));
                    self.walk(value, path, depth + 1);
                    path.pop();
                }
            }
            _ => {}
        }
    }

    fn id(&mut self, node: &Json, id: &str, path: &[Seg<'_>]) {
        let index = self.counter;
        self.counter += 1;
        let at = match self.matches.get(index) {
            Some(&(m, at)) if m == id => at,
            _ => self.first_of.get(id).copied().unwrap_or(self.first_line),
        };
        if node.get("type").is_none() {
            return;
        }
        match path {
            [Seg::Key("settings"), _] => {
                self.own.entry(id.to_string()).or_insert(at);
            }
            [Seg::Key("blocks"), Seg::Index(i), Seg::Key("settings"), _] => {
                if let Some(block) = self.per_block.get_mut(*i) {
                    block.entry(id.to_string()).or_insert(at);
                }
            }
            _ => {}
        }
    }
}

/// Offsets (start of the closing tag, just after it) of the next `{% name %}`.
fn find_end_tag(src: &str, start: usize, name: &str) -> Option<(usize, usize)> {
    for (i, _) in src[start..].match_indices("{%") {
        let at = start + i;
        let rest = &src[at + 2..];
        let rest = rest.strip_prefix('-').unwrap_or(rest);
        let rest = rest.trim_start_matches(gostd::unicode::is_space);
        let word = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
        if &rest[..word] == name {
            let after = src.len() - rest.len() + word;
            return src[after..].find("%}").map(|c| (at, after + c + 2));
        }
    }
    None
}

/// The body of each `open` tag up to its `end` tag, else to the end of `src`. An opener inside
/// an earlier body is part of it, so each byte is read once.
fn end_tag_bodies(open: &Regexp, src: &str, end: &str) -> Vec<(usize, usize)> {
    let mut bodies: Vec<(usize, usize)> = Vec::new();
    for (_, e) in open.find_all_string_index(src, -1) {
        if bodies.last().is_none_or(|b| e > b.1) {
            let stop = find_end_tag(src, e, end).map_or(src.len(), |x| x.0);
            bodies.push((e, stop));
        }
    }
    bodies
}

/// The `{% %}` and `{{ }}` tokens of a Liquid source, in order, as `(start, close, is_tag)`;
/// `close` is where `%}` or `}}` starts. An opener with no closer is text.
struct Tokens<'a> {
    src: &'a str,
    i: usize,
    /// The next `{%`, `{{`, `%}` and `}}` found; `None` once there is none left.
    open: [Option<usize>; 2],
    close: [Option<usize>; 2],
}

impl<'a> Tokens<'a> {
    fn new(src: &'a str) -> Self {
        Tokens {
            src,
            i: 0,
            open: [src.find("{%"), src.find("{{")],
            close: [Some(0), Some(0)],
        }
    }

    /// Reads on from `i`, past a region the caller took.
    fn skip_to(&mut self, i: usize) {
        self.i = i;
    }

    fn seek(&self, what: &str, from: usize) -> Option<usize> {
        self.src.get(from..)?.find(what).map(|p| p + from)
    }
}

impl Iterator for Tokens<'_> {
    type Item = (usize, usize, bool);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            for (k, what) in ["{%", "{{"].into_iter().enumerate() {
                if self.open[k].is_some_and(|p| p < self.i) {
                    self.open[k] = self.seek(what, self.i);
                }
            }
            let (start, is_tag) = match self.open {
                [Some(t), Some(o)] if t < o => (t, true),
                [Some(t), None] => (t, true),
                [_, Some(o)] => (o, false),
                [None, None] => return None,
            };
            let k = usize::from(!is_tag);
            if self.close[k].is_some_and(|c| c < start + 2) {
                self.close[k] = self.seek(["%}", "}}"][k], start + 2);
            }
            let Some(close) = self.close[k] else {
                self.i = start + 2;
                continue;
            };
            self.i = close + 2;
            return Some((start, close, is_tag));
        }
    }
}

fn stmt_name(body: &str) -> (&str, usize) {
    STMT_NAME
        .find_string_submatch(body)
        .map_or(("", 0), |m| (m[1].unwrap_or(""), m[0].map_or(0, str::len)))
}

/// `src` with every Liquid tag, output and `comment`/`doc` body blanked, newlines kept; `raw`
/// bodies stay. `zero` starts each `{{ }}` with `0`, so JS expressions still parse;
/// `drop_schema` blanks `{% schema %}` bodies too.
fn strip_liquid(src: &str, zero: bool, drop_schema: bool) -> String {
    let mut out = String::with_capacity(src.len());
    let mut pos = 0;
    let mut depth = 0i64;
    let mut tokens = Tokens::new(src);
    // As in `Out::scan`: search once for an end tag that is missing.
    let mut unclosed: HashSet<&str> = HashSet::default();
    let emit = |out: &mut String, pos: &mut usize, upto: usize, keep: bool| {
        let chunk = &src[*pos..upto];
        if keep {
            out.push_str(chunk);
        } else {
            out.push_str(&blank(chunk));
        }
        *pos = upto;
    };
    while let Some((start, close, is_tag)) = tokens.next() {
        let end = close + 2;
        emit(&mut out, &mut pos, start, depth == 0);
        if !is_tag && zero && depth == 0 {
            out.push('0');
            out.push_str(&blank(&src[start + 1..end]));
            pos = end;
        } else {
            emit(&mut out, &mut pos, end, false);
        }
        if !is_tag {
            continue;
        }
        let body = &src[start + 2..close];
        let (name, _) = stmt_name(body.strip_prefix('-').unwrap_or(body));
        if depth > 0 {
            depth += i64::from(name == "comment") - i64::from(name == "endcomment");
        } else if name == "comment" {
            depth = 1;
        } else if (matches!(name, "raw" | "doc") || (drop_schema && name == "schema"))
            && !unclosed.contains(name)
        {
            if let Some((from, to)) = find_end_tag(src, end, &format!("end{name}")) {
                emit(&mut out, &mut pos, from, name == "raw");
                emit(&mut out, &mut pos, to, false);
                tokens.skip_to(to);
            } else {
                unclosed.insert(name);
            }
        }
    }
    emit(&mut out, &mut pos, src.len(), depth == 0);
    out
}

/// The nodes and de-duplicated edges of one theme file, in source order.
pub(super) struct Out {
    pub(super) b: Builder,
    pub(super) theme: Arc<Theme>,
    seen: HashSet<(String, Relation, i64)>,
    /// Every file an edge of this one reaches.
    linked: Vec<(String, Relation)>,
    /// `section`/`block` setting uses, resolved once the schema is known.
    pending: Vec<(&'static str, String, i64)>,
    own_settings: HashMap<String, i64>,
    block_settings: Vec<HashMap<String, i64>>,
    static_blocks: HashSet<String>,
    /// (usage node, definition node) -> the index of their edge.
    definitions: HashMap<(String, String), usize>,
    /// The first static `content_for 'blocks'`.
    blocks_line: Option<i64>,
    /// The schema's `blocks` lists `@theme`.
    accepts_theme: bool,
    want_html: bool,
}

impl Out {
    pub(super) fn new(rel: &str, theme: Arc<Theme>) -> Out {
        Out {
            b: Builder::new(rel),
            theme,
            seen: HashSet::default(),
            linked: Vec::new(),
            pending: Vec::new(),
            own_settings: HashMap::default(),
            block_settings: Vec::new(),
            static_blocks: HashSet::default(),
            definitions: HashMap::default(),
            blocks_line: None,
            accepts_theme: false,
            want_html: true,
        }
    }

    fn first(&mut self, target: &str, relation: Relation, line: i64) -> bool {
        self.seen.insert((target.to_string(), relation, line))
    }

    /// A node of the file `source_file`, once per id; `line` 0 is no location.
    fn declare(&mut self, id: &str, label: &str, kind: &str, source_file: &str, line: i64) {
        self.declare_with(id, label, kind, source_file, line, BTreeMap::new());
    }

    fn declare_with(
        &mut self,
        id: &str,
        label: &str,
        kind: &str,
        source_file: &str,
        line: i64,
        attributes: BTreeMap<String, String>,
    ) {
        if self.b.seen.insert(id.to_string()) {
            self.b.res.nodes.push(Node {
                id: id.into(),
                label: label.into(),
                file_type: kind.into(),
                source_file: source_file.into(),
                source_location: if line > 0 {
                    format!("L{line}").into()
                } else {
                    Default::default()
                },
                attributes: attributes.into_iter().collect(),
                ..Node::default()
            });
        }
    }

    /// An edge whose location is in the file `at`; AMBIGUOUS and INFERRED carry upstream's score.
    fn edge(
        &mut self,
        (source, target): (&str, &str),
        relation: Relation,
        confidence: Confidence,
        (at, line): (&str, i64),
    ) {
        self.b.res.edges.push(Edge {
            source: source.into(),
            target: target.into(),
            relation,
            confidence,
            confidence_score: match confidence {
                Confidence::INFERRED => 0.55,
                Confidence::AMBIGUOUS => 0.2,
                _ => 0.0,
            },
            source_file: file_of(at),
            source_location: model_line(line),
            ..Edge::default()
        });
    }

    /// An edge from this file to `target`, at `line` of this file.
    fn link(&mut self, target: &str, relation: Relation, confidence: Confidence, line: i64) {
        let (file, rel) = (self.b.file_id.clone(), self.b.file.clone());
        self.edge((&file, target), relation, confidence, (&rel, line));
    }

    /// An edge to the file `target` (run-relative) of the theme, else an unresolved reference.
    /// A non-Liquid target gets its file node, so the edge never dangles.
    pub(super) fn file_edge(
        &mut self,
        relation: Relation,
        kind: &str,
        name: &str,
        target: &str,
        line: i64,
    ) {
        if !self.theme.inside(target) {
            return;
        }
        if !self.theme.is_file(target) {
            let label = self.theme.local(target).to_string();
            self.unresolved(relation, kind, name, &label, line, None);
            return;
        }
        let id = make_id(&[target]);
        if !self.first(&id, relation, line) {
            return;
        }
        if !target.ends_with(".liquid") {
            let label = gostd::filepath::base(target);
            self.declare(&id, &label, "code", target, 0);
        }
        self.linked.push((target.to_string(), relation));
        self.link(&id, relation, Confidence::EXTRACTED, line);
    }

    /// An AMBIGUOUS edge to an `unresolved` node for a missing target.
    fn unresolved(
        &mut self,
        relation: Relation,
        kind: &str,
        name: &str,
        label: &str,
        line: i64,
        warning: Option<&str>,
    ) {
        let id = make_id(&["ref", "liquid", kind, name]);
        if !self.first(&id, relation, line) {
            return;
        }
        let mut attrs = BTreeMap::from([
            ("unresolved".to_string(), "true".to_string()),
            ("ref_kind".to_string(), kind.to_string()),
        ]);
        if let Some(w) = warning {
            attrs.insert("warning".to_string(), w.to_string());
        }
        let file = self.b.file.clone();
        self.declare_with(&id, label, "concept", &file, line, attrs);
        self.link(&id, relation, Confidence::AMBIGUOUS, line);
    }

    /// A `references` edge to a node declared in `source_file`.
    fn reference(&mut self, id: &str, label: &str, source_file: &str, at: i64, line: i64) {
        if self.first(id, Relation::REFERENCES, line) {
            self.declare(id, label, "concept", source_file, at);
            self.link(id, Relation::REFERENCES, Confidence::EXTRACTED, line);
        }
    }

    fn key_edge(&mut self, key: &str, line: i64) {
        if key.starts_with("shopify.") {
            return;
        }
        let theme = self.theme.clone();
        let Some((path, data)) = theme.default_locale(&theme.locale, ".default.json") else {
            return;
        };
        if !has_key(data, key) {
            self.unresolved(Relation::REFERENCES, "t", key, key, line, None);
            return;
        }
        self.reference(&make_id(&["liquid_t", key]), key, path, 0, line);
    }

    fn schema_key_edge(&mut self, key: &str, line: i64) {
        let theme = self.theme.clone();
        let Some((path, data)) = theme.default_locale(&theme.schema_locale, ".default.schema.json")
        else {
            return;
        };
        let label = format!("t:{key}");
        if !has_key(data, key) {
            self.unresolved(Relation::REFERENCES, "schema_t", key, &label, line, None);
            return;
        }
        self.reference(&make_id(&["liquid_t_schema", key]), &label, path, 0, line);
    }

    /// Links every `t:<key>` string of a parsed schema to the schema locale, one edge per quoted
    /// occurrence in `text`.
    pub(super) fn schema_keys(&mut self, data: &Json, text: &str, first_line: i64) {
        let mut keys: Vec<&str> = Vec::new();
        let mut stack = vec![data];
        while let Some(node) = stack.pop() {
            if let Some(key) = node.str().and_then(|s| s.strip_prefix("t:"))
                && !key.is_empty()
            {
                keys.push(key);
            }
            stack.extend(node.children());
        }
        keys.sort();
        keys.dedup();
        // Every `"t:` literal of the text with its lines, in one pass.
        let lines = Lines::new(text);
        let mut literals: HashMap<&str, Vec<i64>> = HashMap::default();
        let mut done = 0;
        for (at, _) in text.match_indices("\"t:") {
            if at < done {
                continue;
            }
            let Some(end) = string_end(text, at) else {
                break;
            };
            let at_line = first_line + lines.before(at);
            literals.entry(&text[at..end]).or_default().push(at_line);
            // The closing quote may open the next one, after an odd quote in a comment.
            done = end - 1;
        }
        for key in keys {
            let mut needle = Vec::new();
            gostd::json::append_string(&mut needle, format!("t:{key}").as_bytes(), false);
            let needle = String::from_utf8(needle).unwrap_or_default();
            match literals.get(needle.as_str()) {
                Some(found) => {
                    for &line in found {
                        self.schema_key_edge(key, line);
                    }
                }
                None => self.schema_key_edge(key, first_line),
            }
        }
    }

    /// The node of the global setting `id`, declared at `at` of `config/settings_schema.json`.
    pub(super) fn setting(&mut self, id: &str, at: i64) -> String {
        let node = make_id(&["liquid_setting", &self.theme.dir, id]);
        let schema = self.theme.join("config/settings_schema.json");
        self.declare(&node, &format!("settings.{id}"), "concept", &schema, at);
        node
    }

    fn setting_edge(&mut self, sid: &str, line: i64) {
        let theme = self.theme.clone();
        let Some(at) = theme.setting_line(sid) else {
            let label = format!("settings.{sid}");
            self.unresolved(Relation::REFERENCES, "setting", &label, &label, line, None);
            return;
        };
        let node = self.setting(sid, at);
        if self.first(&node, Relation::REFERENCES, line) {
            self.link(&node, Relation::REFERENCES, Confidence::EXTRACTED, line);
        }
    }

    /// Resolves the pending `section.settings.x` / `block.settings.x`. A section reads its own
    /// `settings` and the `blocks[].settings` of its blocks; a theme block its own and those of
    /// the sections that place it; a snippet those of the files that render it.
    fn resolve_settings(&mut self) {
        let theme = self.theme.clone();
        let rel = self.b.file.clone();
        let local = theme.local(&rel);
        let area = local.split_once('/').map_or(local, |x| x.0);
        let stem = gostd::filepath::base(local);
        let stem = stem.rsplit_once('.').map_or(stem.as_str(), |x| x.0);
        let own_settings = std::mem::take(&mut self.own_settings);
        let block_settings = std::mem::take(&mut self.block_settings);
        // Block setting id -> the entries of `blocks[]` that declare it.
        let mut in_blocks: HashMap<&str, Vec<(usize, i64)>> = HashMap::default();
        for (i, d) in block_settings.iter().enumerate() {
            for (id, &at) in d {
                in_blocks.entry(id).or_default().push((i, at));
            }
        }
        let callers = OnceCell::new();
        let resolve = |scope: &str, sid: &str| {
            // (declaring file, id parts, line)
            let mut hits: Vec<(String, Vec<String>, i64)> = Vec::new();
            let mut inferred = false;
            let own = |parts: &str| {
                own_settings
                    .get(sid)
                    .map(|&at| (rel.clone(), vec![parts.to_string()], at))
            };
            match (scope, area) {
                ("section", "sections") => hits.extend(own(scope)),
                ("block", "blocks") => hits.extend(own(scope)),
                ("block", "sections") => {
                    for &(i, at) in in_blocks.get(sid).into_iter().flatten() {
                        hits.push((rel.clone(), vec![scope.to_string(), i.to_string()], at));
                    }
                    inferred = hits.len() > 1;
                }
                ("section", "blocks") => {
                    let parents = parents_of_block(theme.index(), stem);
                    for p in &parents {
                        if let Some(&at) = p.own.get(sid) {
                            hits.push((theme.join(&p.rel), vec![scope.to_string()], at));
                        }
                    }
                    inferred = parents.len() > 1 || hits.len() > 1;
                }
                (_, "snippets") => {
                    let callers = callers.get_or_init(|| snippet_callers(theme.index(), stem));
                    hits = snippet_hits(&theme, callers, scope, sid);
                    inferred = true;
                }
                _ => {}
            }
            (hits, inferred)
        };
        let mut done = HashSet::default();
        let mut resolved = HashMap::default();
        for (scope, sid, line) in std::mem::take(&mut self.pending) {
            let (hits, inferred) = resolved
                .entry((scope, sid.clone()))
                .or_insert_with(|| resolve(scope, &sid));
            // One edge per definition however often the setting is used: lines times
            // declaring blocks would be quadratic. An unresolved use stays per line.
            let once = if hits.is_empty() { line } else { 0 };
            if !done.insert((scope, sid.clone(), once)) {
                continue;
            }
            let label = format!("{scope}.settings.{sid}");
            if hits.is_empty() {
                self.unresolved(Relation::REFERENCES, "setting", &label, &label, line, None);
                continue;
            }
            for (file, parts, at) in hits.iter() {
                let at = *at;
                let mut id = vec!["liquid_schema_setting", file.as_str()];
                id.extend(parts.iter().map(String::as_str));
                id.push(&sid);
                let id = make_id(&id);
                if !self.first(&id, Relation::REFERENCES, 0) {
                    continue;
                }
                self.declare(&id, &label, "concept", file, at);
                let confidence = if *inferred {
                    Confidence::INFERRED
                } else {
                    Confidence::EXTRACTED
                };
                self.link(&id, Relation::REFERENCES, confidence, line);
            }
        }
    }

    /// Custom-element uses (`<x-y` and `is="x-y"`) of a segment of rendered output.
    fn html(&mut self, text: &str, line: i64) {
        if !self.want_html || !text.contains('-') {
            return;
        }
        let (mut line, mut pos) = (line, 0);
        for m in captures(&CE_USE, text) {
            let (start, end) = m[0].unwrap_or_default();
            let Some(name) = group(text, &m, &[1, 2, 3]) else {
                continue;
            };
            // RE2 has no lookarounds.
            let out = match m[1] {
                Some(_) => text[end..]
                    .chars()
                    .next()
                    .is_some_and(|c| is_word(c) || matches!(c, '.' | '-')),
                None => text[..start]
                    .chars()
                    .next_back()
                    .is_some_and(|c| is_word(c) || c == '-'),
            };
            if !out {
                line += newlines(&text[pos..start]);
                pos = start;
                self.custom_element_edge(name, line);
            }
        }
    }

    /// A `references` edge to the `<name>` node placed at its `customElements.define`, which the
    /// JS file contains; else an unresolved one.
    fn custom_element_edge(&mut self, name: &str, line: i64) {
        if RESERVED_ELEMENTS.contains(&name) {
            return;
        }
        let theme = self.theme.clone();
        let label = format!("<{name}>");
        let Some((js, at)) = theme.defines().get(name) else {
            self.unresolved(
                Relation::REFERENCES,
                "custom_element",
                name,
                &label,
                line,
                None,
            );
            return;
        };
        let id = make_id(&["liquid_ce", &theme.dir, name]);
        if !self.first(&id, Relation::REFERENCES, line) {
            return;
        }
        if !self.b.seen.contains(&id) {
            let js_id = make_id(&[js]);
            if *js != self.b.file {
                self.declare(&js_id, &gostd::filepath::base(js), "code", js, 0);
            }
            self.declare(&id, &label, "code", js, *at);
            self.edge(
                (&js_id, &id),
                Relation::CONTAINS,
                Confidence::EXTRACTED,
                (js, *at),
            );
        }
        self.link(&id, Relation::REFERENCES, Confidence::EXTRACTED, line);
    }

    /// INFERRED `references` from each `class` token to every theme selector of that name.
    /// `view` is the file with Liquid blanked, so a quote in a tag ends no attribute.
    fn classes(&mut self, view: &str) {
        if !view.contains("class") {
            return;
        }
        let theme = self.theme.clone();
        let index = theme.css_classes();
        if index.is_empty() {
            return;
        }
        let (mut line, mut pos) = (1, 0);
        for m in captures(&CLASS_ATTR, view) {
            let start = m[0].map_or(0, |x| x.0);
            let before = view[..start].chars().next_back();
            if before.is_some_and(|c| is_word(c) || c == '-') {
                continue;
            }
            let Some((base, end)) = m[1].or(m[2]) else {
                continue;
            };
            let value = &view[base..end];
            for token in value.split(gostd::unicode::is_space) {
                if !CLASS_NAME.match_string(token) {
                    continue;
                }
                let Some(targets) = index.get(token) else {
                    continue;
                };
                let offset = base + (token.as_ptr() as usize - value.as_ptr() as usize);
                line += newlines(&view[pos..offset]);
                pos = offset;
                // The same class on the same line is linked already.
                if !self.first(&format!(".{token}"), Relation::REFERENCES, line) {
                    continue;
                }
                for (id, file, at) in targets {
                    if self.first(id, Relation::REFERENCES, line) {
                        self.declare(id, &format!(".{token}"), "code", file, *at);
                        self.link(id, Relation::REFERENCES, Confidence::INFERRED, line);
                    }
                }
            }
        }
    }

    /// A usage node `metafields.<ns>.<key>` linked to its definitions: EXTRACTED when `var`
    /// names the owner type that defines it, INFERRED to every definition otherwise.
    fn metafield_edge(&mut self, var: &str, ns: &str, key: &str, line: i64) {
        let theme = self.theme.clone();
        let label = format!("metafields.{ns}.{key}");
        let name = format!("{ns}.{key}");
        let mut missing = |warning| {
            self.unresolved(
                Relation::REFERENCES,
                "metafield",
                &name,
                &label,
                line,
                Some(warning),
            );
        };
        let Some(defs) = theme.metafields() else {
            missing("no .shopify/metafields.json");
            return;
        };
        let Some(owners) = defs.get(&(ns.to_string(), key.to_string())) else {
            missing("not defined in .shopify/metafields.json");
            return;
        };
        let exact = METAFIELD_OWNERS
            .contains(&var)
            .then(|| owners.get_key_value(var))
            .flatten();
        let used = make_id(&["liquid_metafield", &theme.dir, ns, key]);
        let file = self.b.file.clone();
        self.reference(&used, &label, &file, line, line);
        // The same definitions are linked already: one edge per definition, not one per line.
        // Keyed by the raw name: `foo-bar` and `foo_bar` share `used` but not their definitions.
        let seen = format!("metafields.{name}<{}", exact.map_or("", |_| var));
        if !self.first(&seen, Relation::REFERENCES, 0) {
            return;
        }
        let found: Vec<_> = match exact {
            Some(e) => vec![e],
            None => owners.iter().collect(),
        };
        let json = theme.join(".shopify/metafields.json");
        for (owner, def) in found {
            let id = make_id(&["liquid_metafield_def", &theme.dir, owner, ns, key]);
            let attrs = BTreeMap::from([
                ("owner".to_string(), owner.clone()),
                ("metafield_type".to_string(), def.kind.clone()),
                ("name".to_string(), def.name.clone()),
            ]);
            let shown = format!("{label}@{owner}");
            self.declare_with(&id, &shown, "concept", &json, def.line, attrs);
            let pair = (used.clone(), id.clone());
            if let Some(&at) = self.definitions.get(&pair) {
                // A later use that names the owner type is the better evidence.
                if exact.is_some() {
                    let e = &mut self.b.res.edges[at];
                    e.confidence = Confidence::EXTRACTED;
                    e.confidence_score = 0.0;
                    e.source_location = model_line(line);
                }
                continue;
            }
            self.definitions.insert(pair, self.b.res.edges.len());
            let confidence = if exact.is_some() {
                Confidence::EXTRACTED
            } else {
                Confidence::INFERRED
            };
            self.edge(
                (&used, &id),
                Relation::REFERENCES,
                confidence,
                (&file, line),
            );
        }
    }

    /// One tag body, output, or line of a `{% liquid %}` block.
    fn statement(&mut self, text: &str, line: i64) {
        // Markup echoed from a tag or an output.
        self.html(text, line);
        let lines = Lines::new(text);
        if text.contains("metafields") {
            for m in captures(&METAFIELD_USE, text) {
                let at = line + lines.before(m[0].map_or(0, |x| x.0));
                let g = |i: usize| group(text, &m, &[i]).unwrap_or_default();
                if m[2].is_some() {
                    self.metafield_edge(g(1), g(2), g(3), at);
                } else {
                    self.metafield_edge(g(4), g(5), g(6), at);
                }
            }
        }
        if text.contains("settings") {
            for m in captures(&SETTING_USE, text) {
                let start = m[0].map_or(0, |x| x.0);
                let before = &text[..start];
                if before.ends_with("t:")
                    || before
                        .chars()
                        .next_back()
                        .is_some_and(|c| is_word(c) || c == '.')
                {
                    continue;
                }
                let sid = group(text, &m, &[2, 3, 4]).unwrap_or_default();
                let at = line + lines.before(start);
                match group(text, &m, &[1]).unwrap_or_default() {
                    "settings" => self.setting_edge(sid, at),
                    "section.settings" => self.pending.push(("section", sid.to_string(), at)),
                    _ => self.pending.push(("block", sid.to_string(), at)),
                }
            }
        }
        for m in captures(&FILTER, text) {
            let name = group(text, &m, &[1, 2]).unwrap_or_default();
            match group(text, &m, &[3]).unwrap_or_default() {
                "asset_url" | "asset_img_url" | "inline_asset_content" => self.asset(name, line),
                "t" | "translate" => self.key_edge(name, line),
                _ => {}
            }
        }
        let (tag, end) = stmt_name(text);
        let rest = &text[end..];
        let Some(arg) = NAME_ARG.find_string_submatch(rest) else {
            return;
        };
        let after = &rest[arg[0].map_or(0, str::len)..];
        let name = arg[1].or(arg[2]).unwrap_or_default();
        let (folder, kind, ext) = match tag {
            "render" | "include" => ("snippets", "snippet", "liquid"),
            "section" => ("sections", "section", "liquid"),
            "sections" => ("sections", "section_group", "json"),
            "content_for" => {
                if name == "blocks" {
                    self.blocks_line.get_or_insert(line);
                }
                if name == "block"
                    && let Some(m) = BLOCK_TYPE.find_string_submatch(after)
                    && let Some(block) = m[1].or(m[2]).filter(|b| safe_component(b))
                {
                    self.static_blocks.insert(block.to_string());
                    self.block_edge(block, line);
                }
                return;
            }
            _ => return,
        };
        if safe_component(name) {
            let target = self.theme.join(&format!("{folder}/{name}.{ext}"));
            self.file_edge(Relation::IMPORTS, kind, name, &target, line);
        }
    }

    pub(super) fn block_edge(&mut self, block: &str, line: i64) {
        let target = self.theme.join(&format!("blocks/{block}.liquid"));
        self.file_edge(Relation::IMPORTS, "block", block, &target, line);
    }

    fn asset(&mut self, name: &str, line: i64) {
        // Old font stacks write 'x.eot?#iefix': the file is the part before `?` or `#`.
        let name = name.split(['?', '#']).next().unwrap_or_default();
        if !safe_asset(name) {
            return;
        }
        let mut target = self.theme.join(&format!("assets/{name}"));
        let templated = format!("{target}.liquid");
        if !self.theme.is_file(&target) && self.theme.is_file(&templated) {
            target = templated;
        }
        self.file_edge(Relation::REFERENCES, "asset", name, &target, line);
    }

    /// `references` for `enabled_on` / `disabled_on` templates and section groups.
    fn availability(&mut self, data: &Json, body: &str, line: i64) {
        let lines = Lines::new(body);
        for key in ["enabled_on", "disabled_on"] {
            let Some(spec) = data.get(key) else {
                continue;
            };
            let key_at = find_quoted(body, 0, key).unwrap_or(0);
            let strings = quoted(body, key_at);
            for (field, kind) in [("templates", "template"), ("groups", "section_group")] {
                let names = spec.get(field).and_then(Json::arr).unwrap_or_default();
                for name in names.iter().filter_map(Json::str) {
                    if name == "*" || !safe_asset(name) {
                        continue;
                    }
                    let candidates = if kind == "template" {
                        [
                            format!("templates/{name}.json"),
                            format!("templates/{name}.liquid"),
                        ]
                    } else {
                        [
                            format!("sections/{name}-group.json"),
                            format!("sections/{name}.json"),
                        ]
                    };
                    let [first, second] = candidates.map(|c| self.theme.join(&c));
                    let target = if !self.theme.is_file(&first) && self.theme.is_file(&second) {
                        second
                    } else {
                        first
                    };
                    let at = strings.get(name).map_or(line, |&m| line + lines.before(m));
                    self.file_edge(Relation::REFERENCES, kind, name, &target, at);
                }
            }
        }
    }

    /// `imports` for each `presets[].blocks` type (nested too) that has a `blocks/` file.
    fn preset_blocks(&mut self, data: &Json, body: &str, line: i64) {
        let Some(presets) = data.get("presets").and_then(Json::arr) else {
            return;
        };
        let start = find_quoted(body, 0, "presets").unwrap_or(0);
        let (types, lines) = (typed(body, start), Lines::new(body));
        let mut seen = HashSet::default();
        let mut stack: Vec<(&Json, usize)> = presets.iter().rev().map(|p| (p, 0)).collect();
        while let Some((node, depth)) = stack.pop() {
            if depth > MAX_DEPTH || !matches!(node, Json::Obj(..)) {
                continue;
            }
            if let Some(children) = node.get("blocks") {
                stack.extend(
                    children
                        .children()
                        .into_iter()
                        .rev()
                        .map(|c| (c, depth + 1)),
                );
            }
            if depth == 0 {
                continue;
            }
            let Some(block) = node.get("type").and_then(Json::str) else {
                continue;
            };
            if block.starts_with('@') || block.starts_with("shopify://") || !seen.insert(block) {
                continue;
            }
            let target = self.theme.join(&format!("blocks/{block}.liquid"));
            if !safe_component(block) || !self.theme.is_file(&target) {
                continue;
            }
            let at = types.get(block).map_or(line, |&m| line + lines.before(m));
            self.block_edge(block, at);
        }
    }

    /// A `{% schema %}` body.
    fn schema(&mut self, body: &str, line: i64) {
        let Some(data) = parse_json(body) else {
            return;
        };
        self.schema_keys(&data, body, line);
        if !matches!(data, Json::Obj(..)) {
            return;
        }
        let mut ids = SchemaIds {
            matches: Vec::new(),
            first_of: HashMap::default(),
            first_line: line,
            counter: 0,
            own: HashMap::default(),
            per_block: Vec::new(),
        };
        let (mut at, mut pos) = (line, 0);
        for m in captures(&ID_PROP, body) {
            let start = m[0].map_or(0, |x| x.0);
            at += newlines(&body[pos..start]);
            pos = start;
            let id = group(body, &m, &[1]).unwrap_or_default();
            ids.matches.push((id, at));
            ids.first_of.entry(id).or_insert(at);
        }
        let blocks = data.get("blocks").and_then(Json::arr);
        ids.per_block
            .resize_with(blocks.map_or(0, <[Json]>::len), HashMap::default);
        ids.walk(&data, &mut Vec::new(), 0);
        self.own_settings = ids.own;
        self.block_settings = ids.per_block;
        self.preset_blocks(&data, body, line);
        self.availability(&data, body, line);
        let Some(blocks) = blocks else {
            return;
        };
        let kind = |b: &Json| b.get("type").and_then(Json::str).map(str::to_string);
        self.accepts_theme |= blocks.iter().any(|b| kind(b).as_deref() == Some("@theme"));
        let types = find_quoted(body, 0, "blocks").map(|f| typed(body, f));
        let lines = Lines::new(body);
        for entry in blocks {
            let Some(block) = kind(entry) else {
                continue;
            };
            if entry.get("name").is_some() || block.starts_with('@') || !safe_component(&block) {
                continue;
            }
            let at = types
                .as_ref()
                .and_then(|t| t.get(block.as_str()))
                .map_or(line, |&m| line + lines.before(m));
            self.static_blocks.insert(block.clone());
            self.block_edge(&block, at);
        }
    }

    /// The selectors of a CSS text whose first line is `first_line`.
    fn selectors(&mut self, css: &str, first_line: i64) {
        for (selector, at) in selectors(css) {
            let id = selector_id(&self.b.file, &selector);
            let at = model_line(at + first_line - 1);
            self.b.add_node(&id, &selector, at);
            self.b.contains(&id, at);
        }
    }

    /// The lines of a `{% liquid %}` tag as statements.
    fn liquid_block(&mut self, body: &str, first_line: i64) {
        let mut depth = 0;
        for (i, raw) in body.split('\n').enumerate() {
            let stmt = gostd::strings::trim_space(raw);
            if stmt.is_empty() || stmt.starts_with('#') {
                continue;
            }
            let word = stmt_name(stmt).0;
            if depth > 0 {
                depth += i64::from(word == "comment") - i64::from(word == "endcomment");
            } else if word == "comment" {
                depth = 1;
            } else {
                self.statement(stmt, first_line + i as i64);
            }
        }
    }

    /// Walks the `{% %}` / `{{ }}` tokens in order, honouring masked regions.
    fn scan(&mut self, src: &str) {
        let lines: Vec<usize> = src.match_indices('\n').map(|(i, _)| i).collect();
        let line_of = |at: usize| 1 + lines.partition_point(|&n| n < at) as i64;
        let mut tokens = Tokens::new(src);
        let mut comment = 0;
        let mut skip_until: Option<&str> = None;
        // A tag with no end after one opener has none after a later one: search once.
        let mut unclosed: HashSet<&str> = HashSet::default();
        // The start of the HTML not yet handed to `html`.
        let mut seg = 0;
        while let Some((start, close, is_tag)) = tokens.next() {
            let mut from = start + 2;
            let mut to = close;
            if from < to && src.as_bytes()[from] == b'-' {
                from += 1;
            }
            if to > from && src.as_bytes()[to - 1] == b'-' {
                to -= 1;
            }
            let body = &src[from..to];
            let shown = comment == 0 && skip_until.is_none();
            if start > seg && shown {
                self.html(&src[seg..start], line_of(seg));
            }
            let after = close + 2;
            seg = after;
            if !is_tag {
                if shown {
                    self.statement(body, line_of(start));
                }
                continue;
            }
            let (name, head) = stmt_name(body);
            if let Some(end) = skip_until {
                if name == end {
                    skip_until = None;
                }
                continue;
            }
            if comment > 0 {
                comment += i64::from(name == "comment") - i64::from(name == "endcomment");
                continue;
            }
            match name {
                "comment" => comment = 1,
                "stylesheet" | "schema" => {
                    let found = (!unclosed.contains(name))
                        .then(|| find_end_tag(src, after, &format!("end{name}")))
                        .flatten();
                    if let Some((end, past)) = found {
                        if name == "schema" {
                            self.schema(&src[after..end], line_of(after));
                        } else {
                            self.selectors(&src[after..end], line_of(after));
                        }
                        tokens.skip_to(past);
                        seg = past;
                    } else {
                        unclosed.insert(name);
                        if name == "stylesheet" {
                            skip_until = Some("endstylesheet");
                        }
                    }
                }
                "raw" => skip_until = Some("endraw"),
                "doc" => skip_until = Some("enddoc"),
                "javascript" => skip_until = Some("endjavascript"),
                "liquid" => self.liquid_block(&body[head..], line_of(from + head)),
                _ if gostd::strings::trim_space(body).starts_with('#') => {}
                _ => self.statement(body, line_of(start)),
            }
        }
        if seg < src.len() && comment == 0 && skip_until.is_none() {
            self.html(&src[seg..], line_of(seg));
        }
    }

    /// INFERRED `imports` of every public block when `content_for 'blocks'` meets a schema that
    /// accepts `@theme`. Blocks already linked get nothing extra.
    fn inferred_theme_blocks(&mut self) {
        let (Some(line), true) = (self.blocks_line, self.accepts_theme) else {
            return;
        };
        let theme = self.theme.clone();
        let linked: HashSet<String> = self.linked.iter().map(|x| x.0.clone()).collect();
        for block in theme.list("blocks", ".liquid") {
            if gostd::filepath::base(&block).starts_with('_')
                || linked.contains(&block)
                || block == self.b.file
            {
                continue;
            }
            let id = make_id(&[&block]);
            if self.first(&id, Relation::IMPORTS, line) {
                self.link(&id, Relation::IMPORTS, Confidence::INFERRED, line);
            }
        }
    }

    /// The Liquid-stripped source of a `.js.liquid` asset through the JS extractor; line numbers
    /// match the Liquid file. Imports resolve as a `.js` file's do; calls stay inside the file, as
    /// upstream keeps no other.
    fn js_symbols(&mut self, src: &str) {
        let stripped = strip_liquid(src, true, false);
        let Some(js) = super::javascript::extract_js_file(
            &self.b.file,
            stripped.as_bytes(),
            javascript::language(),
        ) else {
            return;
        };
        for n in js.nodes {
            if self.b.seen.insert(n.id.to_string()) {
                self.b.res.nodes.push(n);
            }
        }
        self.b.res.edges.extend(js.edges);
        let names: HashSet<&str> = js.defs.iter().map(|d| d.name.as_str()).collect();
        self.b.res.calls = js
            .calls
            .into_iter()
            .filter(|c| names.contains(js.call_text[c.callee as usize].as_str()))
            .collect();
        self.b.res.call_text = js.call_text;
        self.b.res.defs = js.defs;
        self.b.res.imps = js.imps;
    }
}

fn has_key(locale: &Json, key: &str) -> bool {
    key.split('.')
        .try_fold(locale, |node, part| node.get(part))
        .is_some_and(|n| matches!(n, Json::Str(_) | Json::Obj(..)))
}

/// The sections that place the theme block `name`.
fn parents_of_block<'a>(index: &'a Index, name: &str) -> Vec<&'a FileInfo> {
    index
        .files
        .iter()
        .filter(|i| i.rel.starts_with("sections/") && i.static_blocks.contains(name))
        .collect()
}

/// The files that render `snippets/<stem>.liquid`, directly or through other snippets.
fn snippet_callers<'a>(index: &'a Index, stem: &str) -> Vec<&'a FileInfo> {
    let mut callers: Vec<&str> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::default();
    let start = format!("snippets/{stem}.liquid");
    let mut todo = vec![start.as_str()];
    while let Some(at) = todo.pop() {
        for caller in index.callers.get(at).into_iter().flatten() {
            if seen.insert(caller) {
                callers.push(caller);
                todo.push(caller);
            }
        }
    }
    callers.sort();
    let info: HashMap<&str, &FileInfo> = index.files.iter().map(|i| (i.rel.as_str(), i)).collect();
    callers
        .iter()
        .filter_map(|rel| info.get(rel).copied())
        .collect()
}

/// The schema declarations of `sid` reachable from the files that render the snippet `stem`,
/// directly or through other snippets.
fn snippet_hits(
    theme: &Arc<Theme>,
    callers: &[&FileInfo],
    scope: &str,
    sid: &str,
) -> Vec<(String, Vec<String>, i64)> {
    let index = theme.index();
    let mut hits = Vec::new();
    let mut sections: Vec<&FileInfo> = Vec::new();
    let mut placed: HashSet<&str> = HashSet::default();
    for &i in callers {
        let rel = i.rel.as_str();
        if rel.starts_with("sections/") {
            if placed.insert(&i.rel) {
                sections.push(i);
            }
        } else if let Some(block) = rel.strip_prefix("blocks/") {
            if scope == "block" {
                if let Some(&at) = i.own.get(sid) {
                    hits.push((theme.join(&i.rel), vec!["block".to_string()], at));
                }
            } else {
                let block = block.strip_suffix(".liquid").unwrap_or(block);
                for p in parents_of_block(index, block) {
                    if placed.insert(&p.rel) {
                        sections.push(p);
                    }
                }
            }
        }
    }
    for i in sections {
        if scope == "section" {
            if let Some(&at) = i.own.get(sid) {
                hits.push((theme.join(&i.rel), vec!["section".to_string()], at));
            }
        } else {
            for (n, d) in i.block_ids.iter().enumerate() {
                if let Some(&at) = d.get(sid) {
                    hits.push((
                        theme.join(&i.rel),
                        vec!["block".to_string(), n.to_string()],
                        at,
                    ));
                }
            }
        }
    }
    hits
}

pub(super) fn extract_liquid(rel: &str, raw: &[u8]) -> Option<Result> {
    let Some(theme) = active_scan().and_then(|s| theme_of(&s, rel)) else {
        return Some(Builder::new(rel).res);
    };
    extract_in_theme(theme, rel, raw)
}

pub(super) fn extract_in_theme(theme: Arc<Theme>, rel: &str, raw: &[u8]) -> Option<Result> {
    let src = decode(raw);
    let mut out = Out::new(rel, theme);
    out.scan(&src);
    let css = rel.ends_with(".css.liquid");
    let js = rel.ends_with(".js.liquid");
    if !css && !js {
        out.classes(&strip_liquid(&src, false, true));
    }
    out.inferred_theme_blocks();
    out.resolve_settings();
    if css {
        out.selectors(&strip_liquid(&src, false, false), 1);
    } else if js {
        out.js_symbols(&src);
    }
    Some(out.b.res)
}
