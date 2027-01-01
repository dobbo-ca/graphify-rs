//! Upstream 0.9.126 `to_obsidian` and `to_canvas` (`export.py`): a vault with one note per node
//! and per community, and `graph.canvas`.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;

use gostd::json::{Value, marshal_indent};
use gostd::strings::{to_lower, trim_space};
use gostd::unicode::{is_letter, is_number};

use super::cypher::{arc, text};
use super::export::{Error, path_err};
use super::formats::read_object;
use super::view::View;
use super::wiki::{code, fold, md, output_dir, write_if_changed};
use crate::security::sanitize_label;

const MANIFEST: &str = ".graphify_obsidian_manifest.json";
const CONFIG: &str = ".obsidian/graph.json";
const CANVAS: &str = "graph.canvas";
const COMMUNITY: &str = "_COMMUNITY_";
pub(super) const COLORS: [u32; 10] = [
    0x4E79A7, 0xF28E2B, 0xE15759, 0x76B7B2, 0x59A14F, 0xEDC948, 0xB07AA1, 0xFF9DA7, 0x9C755F,
    0xBAB0AC,
];

fn word(c: char) -> bool {
    is_letter(c) || is_number(c) || c == '_'
}

/// Upstream `_obsidian_safe_stem` with `_cap_filename`: the file name of a note, without `.md`.
/// It holds no separator and starts with no dot.
pub(super) fn stem(label: &str) -> String {
    let cleaned: String = label
        .chars()
        .map(|c| if c.is_ascii_control() { ' ' } else { c })
        .filter(|c| !"\\/*?:\"<>|#^[]".contains(*c))
        .collect();
    let mut s = trim_space(&cleaned).to_string();
    if let Some((base, ext)) = s.rsplit_once('.')
        && ["md", "mdx", "qmd", "markdown"].contains(&to_lower(ext).as_str())
    {
        s = base.to_string();
    }
    let rest = s.trim_start_matches('.');
    if s.starts_with('.') && rest.chars().any(word) {
        s = format!("dot-{rest}");
    }
    if !s.chars().any(word) {
        return "unnamed".to_string();
    }
    if s.len() > 200 {
        let hash: String = gostd::sha256::sum256(s.as_bytes())[..4]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let mut cut = 191;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s = format!("{}_{hash}", &s[..cut]);
    }
    s
}

/// Upstream `_obsidian_tag`.
pub(super) fn tag(name: &str) -> String {
    let tag: String = name
        .replace(' ', "_")
        .chars()
        .filter(|&c| word(c) || c == '-' || c == '/')
        .collect();
    if tag.trim_matches(['_', '-', '/']).is_empty() {
        "unnamed".to_string()
    } else if tag.chars().all(is_number) {
        format!("c{tag}")
    } else {
        tag
    }
}

/// Upstream `_yaml_str`: `s` inside a double-quoted YAML scalar.
pub(crate) fn yaml(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            '\u{2028}' => out.push_str("\\L"),
            '\u{2029}' => out.push_str("\\P"),
            c if c < ' ' || c == '\u{7f}' => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// `base`, or `base_1`, `base_2`, ... for the first name not `used` in any case.
fn unique(used: &mut HashSet<String>, base: String) -> String {
    let (mut name, mut n) = (base.clone(), 1);
    while !used.insert(fold(&name)) {
        name = format!("{base}_{n}");
        n += 1;
    }
    name
}

struct Vault<'a> {
    v: &'a View,
    /// The community of each node.
    member: HashMap<usize, i64>,
    /// The note of each node and community, without `.md`.
    notes: Vec<String>,
    community_notes: BTreeMap<i64, String>,
}

impl Vault<'_> {
    fn new(v: &View) -> Vault<'_> {
        let mut used = HashSet::new();
        let notes = (0..v.nodes.len())
            .map(|i| unique(&mut used, stem(&v.label(i))))
            .collect();
        let community_notes = v
            .communities
            .keys()
            .map(|&c| {
                let base = format!("{COMMUNITY}{}", stem(&v.community_name(c)));
                (c, unique(&mut used, base))
            })
            .collect();
        let member = v
            .communities
            .iter()
            .flat_map(|(&c, ns)| ns.iter().map(move |&n| (n, c)))
            .collect();
        Vault {
            v,
            member,
            notes,
            community_notes,
        }
    }

    fn node_note(&self, i: usize) -> String {
        let v = self.v;
        let n = &v.nodes[i];
        let community = match self.member.get(&i) {
            Some(&c) => v.community_name(c),
            None => "Community None".to_string(),
        };
        let ftype = text(n, "file_type").unwrap_or_default();
        // Counts in first-seen order; a tie goes to the first.
        let mut confs: Vec<(String, usize)> = Vec::new();
        for (_, _, e, _) in v.incident(&[i]) {
            let c = text(e, "confidence").unwrap_or_else(|| "EXTRACTED".to_string());
            match confs.iter_mut().find(|(k, _)| *k == c) {
                Some((_, n)) => *n += 1,
                None => confs.push((c, 1)),
            }
        }
        let dominant = confs
            .iter()
            .rev()
            .max_by_key(|(_, n)| *n)
            .map_or("EXTRACTED", |(c, _)| c.as_str());
        let tags = [
            if ftype.is_empty() {
                "graphify/document".to_string()
            } else {
                format!("graphify/{}", tag(&ftype))
            },
            format!("graphify/{}", tag(dominant)),
            format!("community/{}", tag(&community)),
        ];
        let mut out = format!(
            "---\nsource_file: \"{}\"\ntype: \"{}\"\ncommunity: \"{}\"\n",
            yaml(&text(n, "source_file").unwrap_or_default()),
            yaml(&ftype),
            yaml(&community)
        );
        if let Some(l) = text(n, "source_location") {
            out.push_str(&format!("location: \"{}\"\n", yaml(&l)));
        }
        out.push_str("tags:\n");
        for t in &tags {
            out.push_str(&format!("  - {t}\n"));
        }
        out.push_str(&format!("---\n\n# {}\n\n", md(&v.label(i))));
        // The outgoing edges of a directed graph, every edge otherwise.
        let mut connections: Vec<_> = v
            .neighbors(i)
            .iter()
            .map(|&(nb, e)| {
                let attr = |k: &str| sanitize_label(&text(&v.edges[e], k).unwrap_or_default());
                let conf = match v.edges[e].contains_key("confidence") {
                    true => attr("confidence"),
                    false => "EXTRACTED".to_string(),
                };
                (v.label(nb), nb, attr("relation"), conf)
            })
            .collect();
        connections.sort();
        if !connections.is_empty() {
            out.push_str("## Connections\n");
            for (_, nb, relation, conf) in connections {
                out.push_str(&format!(
                    "- [[{}]] - `{}` [{}]\n",
                    self.notes[nb],
                    code(&relation),
                    md(&conf)
                ));
            }
            out.push('\n');
        }
        out.push_str(&tags.map(|t| format!("#{t}")).join(" "));
        out
    }

    fn community_note(&self, cid: i64, cross: &[(i64, usize)]) -> String {
        let v = self.v;
        let members = &v.communities[&cid];
        let name = v.community_name(cid);
        let cohesion = v.cohesion(members);
        let how = if cohesion >= 0.7 {
            "tightly connected"
        } else if cohesion >= 0.4 {
            "moderately connected"
        } else {
            "loosely connected"
        };
        let mut out = format!(
            "---\ntype: community\ncohesion: {cohesion:.2}\nmembers: {n}\n---\n\n# {title}\n\n**Cohesion:** {cohesion:.2} - {how}\n**Members:** {n} nodes\n\n## Members\n",
            n = members.len(),
            title = md(&name)
        );
        let mut sorted = members.clone();
        sorted.sort_by_key(|&n| v.label(n));
        for n in sorted {
            out.push_str(&format!("- [[{}]]", self.notes[n]));
            for k in ["file_type", "source_file"] {
                if let Some(s) = text(&v.nodes[n], k) {
                    out.push_str(&format!(" - {}", md(&sanitize_label(&s))));
                }
            }
            out.push('\n');
        }
        out.push_str(&format!(
            "\n## Live Query (requires Dataview plugin)\n\n```dataview\nTABLE source_file, type FROM #community/{}\nSORT file.name ASC\n```\n",
            tag(&name)
        ));
        if !cross.is_empty() {
            out.push_str("\n## Connections to other communities\n");
            for (other, n) in cross {
                let s = if *n == 1 { "" } else { "s" };
                let note = &self.community_notes[other];
                out.push_str(&format!("- {n} edge{s} to [[{note}]]\n"));
            }
        }
        // The nodes that reach the most other communities, then the best connected.
        let mut bridges: Vec<(usize, usize, usize)> = members
            .iter()
            .filter_map(|&n| {
                let reach: BTreeSet<i64> = v
                    .incident(&[n])
                    .iter()
                    .filter_map(|&(_, nb, _, _)| self.member.get(&nb).copied())
                    .filter(|&c| c != cid)
                    .collect();
                (!reach.is_empty()).then(|| (n, v.degree(n), reach.len()))
            })
            .collect();
        bridges.sort_by_key(|&(_, degree, reach)| (Reverse(reach), Reverse(degree)));
        if !bridges.is_empty() {
            out.push_str("\n## Top bridge nodes\n");
            for (n, degree, reach) in bridges.into_iter().take(5) {
                let s = if reach == 1 {
                    "community"
                } else {
                    "communities"
                };
                out.push_str(&format!(
                    "- [[{}]] - degree {degree}, connects to {reach} {s}\n",
                    self.notes[n]
                ));
            }
        }
        out
    }

    /// The edges between communities, as each community counts them, most first.
    fn cross(&self) -> HashMap<i64, Vec<(i64, usize)>> {
        let all: Vec<usize> = (0..self.v.nodes.len()).collect();
        let mut cross: HashMap<i64, Vec<(i64, usize)>> = HashMap::new();
        for (a, b, _, _) in self.v.incident(&all) {
            let (Some(&a), Some(&b)) = (self.member.get(&a), self.member.get(&b)) else {
                continue;
            };
            if a == b {
                continue;
            }
            for (from, to) in [(a, b), (b, a)] {
                let list = cross.entry(from).or_default();
                match list.iter_mut().find(|(c, _)| *c == to) {
                    Some((_, n)) => *n += 1,
                    None => list.push((to, 1)),
                }
            }
        }
        for list in cross.values_mut() {
            list.sort_by_key(|&(_, n)| Reverse(n));
        }
        cross
    }

    /// The communities as a grid of groups, their nodes as cards; the 200 heaviest edges.
    fn canvas(&self) -> Value {
        let v = self.v;
        let mut communities = v.communities.clone();
        if communities.is_empty() && !v.nodes.is_empty() {
            communities.insert(0, (0..v.nodes.len()).collect());
        }
        let cols = (communities.len() as f64).sqrt().ceil().max(1.0) as usize;
        // The columns of the cards inside each group, its width and its height.
        let sizes: Vec<(usize, usize, usize)> = communities
            .values()
            .map(|m| {
                let inner = (m.len() as f64).sqrt().ceil().max(1.0) as usize;
                let h = 100 * m.len().div_ceil(inner) + 120;
                (inner, (220 * inner).max(600), h.max(400))
            })
            .collect();
        let mut widths = vec![0; cols];
        let mut heights = vec![0; communities.len().div_ceil(cols)];
        for (i, &(_, w, h)) in sizes.iter().enumerate() {
            widths[i % cols] = widths[i % cols].max(w);
            heights[i / cols] = heights[i / cols].max(h);
        }
        let mut cards = Vec::new();
        let mut shown = HashSet::new();
        for (i, (&cid, members)) in communities.iter().enumerate() {
            let (col, row) = (i % cols, i / cols);
            let x = widths[..col].iter().sum::<usize>() + col * 80;
            let y = heights[..row].iter().sum::<usize>() + row * 80;
            let (inner, w, h) = sizes[i];
            cards.push(object([
                ("id", string(format!("g{cid}"))),
                ("type", string("group")),
                ("label", string(v.community_name(cid))),
                ("x", number(x)),
                ("y", number(y)),
                ("width", number(w)),
                ("height", number(h)),
                ("color", string((i % 6 + 1).to_string())),
            ]));
            let mut sorted = members.clone();
            sorted.sort_by_key(|&n| v.label(n));
            for (m, n) in sorted.into_iter().enumerate() {
                shown.insert(v.ids[n].as_str());
                cards.push(object([
                    ("id", string(format!("n_{}", v.ids[n]))),
                    ("type", string("file")),
                    ("file", string(format!("{}.md", self.notes[n]))),
                    ("x", number(x + 20 + (m % inner) * 200)),
                    ("y", number(y + 80 + (m / inner) * 80)),
                    ("width", number(180)),
                    ("height", number(60)),
                ]));
            }
        }
        let mut edges: Vec<(f64, String, String, String)> = Vec::new();
        for e in &v.edges {
            let (from, to) = arc(e);
            if !shown.contains(from.as_str()) || !shown.contains(to.as_str()) {
                continue;
            }
            let weight = match e.get("weight") {
                Some(Value::Number(w)) => Some(*w),
                Some(Value::String(w)) => w.parse().ok(),
                _ => None,
            };
            let weight = weight.filter(|w: &f64| w.is_finite()).unwrap_or(1.0);
            let conf = text(e, "confidence").unwrap_or_else(|| "EXTRACTED".to_string());
            let label = match text(e, "relation") {
                Some(r) => format!("{r} [{conf}]"),
                None => format!("[{conf}]"),
            };
            edges.push((weight, from, to, label));
        }
        edges.sort_by(|a, b| b.0.total_cmp(&a.0));
        let edges = edges
            .into_iter()
            .take(200)
            .map(|(_, from, to, label)| {
                object([
                    ("id", string(format!("e_{from}_{to}"))),
                    ("fromNode", string(format!("n_{from}"))),
                    ("toNode", string(format!("n_{to}"))),
                    ("label", string(label)),
                ])
            })
            .collect();
        object([
            ("nodes", Value::Array(cards)),
            ("edges", Value::Array(edges)),
        ])
    }
}

fn string(s: impl Into<String>) -> Value {
    Value::String(s.into())
}

fn number(n: usize) -> Value {
    Value::Number(n as f64)
}

fn object<const N: usize>(entries: [(&str, Value); N]) -> Value {
    Value::Object(entries.map(|(k, v)| (k.to_string(), v)).into())
}

fn json(v: &Value) -> Result<String, Error> {
    let bytes = marshal_indent(v, "", "  ").map_err(Error::Json)?;
    Ok(crate::detect::go_lossy(&bytes))
}

/// The files the manifest says an earlier export wrote. Only the names an export makes count, so
/// an edited manifest cannot name a file elsewhere.
fn owned(dir: &Path) -> BTreeSet<String> {
    let Ok(mut m) = read_object(&dir.join(MANIFEST)) else {
        return BTreeSet::new();
    };
    let Some(Value::Array(files)) = m.get_mut("files") else {
        return BTreeSet::new();
    };
    files
        .iter()
        .filter_map(|f| match f {
            Value::String(s) => Some(s.clone()),
            _ => None,
        })
        .filter(|s| s == CONFIG || s == CANVAS || (s.ends_with(".md") && !s.contains('/')))
        .collect()
}

/// What `export obsidian` did.
pub struct Vaulted {
    /// The notes written.
    pub notes: usize,
    /// Files that were there already and that no earlier export wrote.
    pub skipped: Vec<String>,
    /// Notes of an earlier export that this one does not make, now gone.
    pub pruned: usize,
}

/// `export obsidian`: the notes, `.obsidian/graph.json` and `graph.canvas` in `dir`, which may
/// be the user's own vault: a file no earlier export wrote is left alone. `follow` accepts a
/// `dir` that is a symbolic link (the user named it).
pub fn obsidian_from_json(
    json_path: &Path,
    labels: &Path,
    dir: &Path,
    follow: bool,
) -> Result<Vaulted, Error> {
    let v = View::load(json_path, labels)?;
    if follow {
        fs::create_dir_all(dir).map_err(|e| path_err("mkdir", dir, &e))?;
    } else {
        output_dir(dir)?;
    }
    let vault = Vault::new(&v);
    let cross = vault.cross();
    let mut files: Vec<(String, String)> = (0..v.nodes.len())
        .map(|i| (format!("{}.md", vault.notes[i]), vault.node_note(i)))
        .collect();
    for (c, name) in &vault.community_notes {
        let list = cross.get(c).map_or(&[][..], Vec::as_slice);
        files.push((format!("{name}.md"), vault.community_note(*c, list)));
    }
    let notes = files.len();
    let colors = v
        .labels
        .keys()
        .map(|&c| {
            let color = COLORS[c.rem_euclid(10) as usize] as usize;
            let query = format!("tag:#community/{}", tag(&v.community_name(c)));
            object([
                ("query", string(query)),
                ("color", object([("a", number(1)), ("rgb", number(color))])),
            ])
        })
        .collect();
    let config = object([("colorGroups", Value::Array(colors))]);
    files.push((CONFIG.to_string(), json(&config)?));
    files.push((CANVAS.to_string(), json(&vault.canvas())?));

    let before = owned(dir);
    // A linked `.obsidian` is left alone: the write would land wherever it points.
    let config_dir = dir.join(".obsidian");
    let linked = fs::symlink_metadata(&config_dir).is_ok_and(|m| m.file_type().is_symlink());
    // Stale files go first, so a note renamed only in case is written under its new name.
    let planned: HashSet<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    let mut pruned = 0;
    for name in &before {
        if planned.contains(name.as_str()) || (linked && name == CONFIG) {
            continue;
        }
        let path = dir.join(name);
        match fs::remove_file(&path) {
            Ok(()) => pruned += usize::from(!name.starts_with(COMMUNITY)),
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(path_err("remove", &path, &e));
            }
            Err(_) => {}
        }
    }
    let mut out = Vaulted {
        notes: 0,
        skipped: Vec::new(),
        pruned,
    };
    let mut mine = Vec::new();
    for (i, (name, content)) in files.iter().enumerate() {
        if (linked && name == CONFIG)
            || (!before.contains(name) && fs::symlink_metadata(dir.join(name)).is_ok())
        {
            out.skipped.push(name.clone());
        } else {
            mine.push((name, content));
            out.notes += usize::from(i < notes);
        }
    }
    // The manifest goes first: the notes of an export that stops partway stay graphify's.
    let names: BTreeSet<&str> = mine.iter().map(|(n, _)| n.as_str()).collect();
    let names = names.into_iter().map(string).collect();
    let manifest = object([("files", Value::Array(names))]);
    write_if_changed(&dir.join(MANIFEST), &json(&manifest)?)?;
    for (name, content) in mine {
        if name == CONFIG {
            fs::create_dir_all(&config_dir).map_err(|e| path_err("mkdir", &config_dir, &e))?;
        }
        write_if_changed(&dir.join(name), content)?;
    }
    Ok(out)
}
