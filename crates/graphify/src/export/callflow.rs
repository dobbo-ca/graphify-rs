//! Upstream 0.9.126 `callflow_html.py` (`export callflow-html`): a page of Mermaid call-flow
//! diagrams and call tables, one section per group of communities.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use gostd::json::{Value, unmarshal};
use gostd::strings::{fields, to_lower, to_upper, trim_space};
use gostd::unicode::{is_letter, is_number, is_space, is_upper};

use super::cypher::{Row, arc, py_str, read_graph, text};
use super::export::{Error, path_err};
use super::formats::read_object;
use super::html::escape;
use crate::cli::save_result::civil_from_days;
use crate::detect::{go_lossy, graphify_out_env};
use crate::fsutil::write_file_atomic;
use crate::query::is_construction;

/// The upstream page, its `@@name@@` slots at the odd positions of a split on `@@`.
pub(crate) const CALLFLOW_PAGE: &str = include_str!("callflow.html");

/// The flags of `export callflow-html`.
pub struct CallflowOptions {
    pub report: Option<String>,
    pub sections: Option<String>,
    pub output: Option<String>,
    pub lang: String,
    pub max_sections: usize,
    pub diagram_scale: f64,
    pub max_diagram_nodes: usize,
    pub max_diagram_edges: usize,
}

impl Default for CallflowOptions {
    fn default() -> Self {
        CallflowOptions {
            report: None,
            sections: None,
            output: None,
            lang: "auto".to_string(),
            max_sections: 15,
            diagram_scale: 1.0,
            max_diagram_nodes: 18,
            max_diagram_edges: 24,
        }
    }
}

/// What [`callflow_from_json`] wrote.
pub struct Callflow {
    pub path: PathBuf,
    pub nodes: usize,
    pub edges: usize,
    /// The overview included.
    pub sections: usize,
    pub headings: usize,
    pub diagrams: usize,
    pub tables: usize,
}

struct Node {
    id: String,
    label: String,
    community: String,
    community_name: String,
    source_file: String,
    node_type: String,
    file_type: String,
    importance: f64,
}

struct Edge {
    source: String,
    target: String,
    relation: String,
    confidence: String,
    score: f64,
}

struct Section {
    id: String,
    name: String,
    communities: Vec<String>,
}

fn first(row: &Row, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| text(row, k))
}

/// The nodes and links of graph.json as upstream loads them: a directed multigraph, so every
/// link stays and an endpoint the node list lacks becomes a node.
fn load(json_path: &Path) -> Result<(Row, Vec<Node>, Vec<Edge>), Error> {
    let (top, rows, links) = read_graph(json_path)?;
    let mut ids: Vec<String> = Vec::new();
    let mut attrs: HashMap<String, Row> = HashMap::new();
    let mut add = |id: String, row: Row| {
        attrs
            .entry(id.clone())
            .or_insert_with(|| {
                ids.push(id);
                Row::new()
            })
            .extend(row);
    };
    for (i, row) in rows.into_iter().enumerate() {
        let id = first(&row, &["id"]).unwrap_or_else(|| format!("node_{}", i + 1));
        add(id, row);
    }
    let mut edges = Vec::new();
    for e in &links {
        // `_src`/`_tgt` keep the direction an undirected graph loses.
        let (source, target) = arc(e);
        if source.is_empty() || target.is_empty() {
            continue;
        }
        add(source.clone(), Row::new());
        add(target.clone(), Row::new());
        let mut relation = to_lower(&text(e, "relation").unwrap_or_else(|| "relates".to_string()));
        // #845: a diagram draws and lists a construction as the call it is.
        if is_construction(&relation, &text(e, "context").unwrap_or_default()) {
            relation = "calls".to_string();
        }
        edges.push(Edge {
            source,
            target,
            relation,
            confidence: to_upper(&text(e, "confidence").unwrap_or_else(|| "EXTRACTED".to_string())),
            score: first(e, &["confidence_score", "weight"])
                .and_then(|s| s.parse().ok())
                .unwrap_or(1.0),
        });
    }
    let nodes = ids
        .into_iter()
        .map(|id| {
            let row = &attrs[&id];
            let get = |keys: &[&str]| first(row, keys).unwrap_or_default();
            let source_file = get(&["source_file"]);
            let file_type = first(row, &["file_type"]).unwrap_or_else(|| {
                let lower = to_lower(&source_file);
                let doc = [".md", ".mdx", ".rst", ".txt"]
                    .iter()
                    .any(|x| lower.ends_with(x));
                if doc { "document" } else { "code" }.to_string()
            });
            Node {
                label: first(row, &["label", "name"]).unwrap_or_else(|| id.clone()),
                community: first(row, &["community"]).unwrap_or_else(|| "unknown".to_string()),
                community_name: get(&["community_name"]),
                node_type: get(&["node_type", "kind", "type", "category"]),
                importance: first(row, &["pagerank", "centrality", "score"])
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0.0),
                source_file,
                file_type,
                id,
            }
        })
        .collect();
    Ok((top, nodes, edges))
}

fn pick<'a>(lang: &str, zh: &'a str, en: &'a str) -> &'a str {
    if to_lower(lang).starts_with("zh") {
        zh
    } else {
        en
    }
}

/// Python `Counter.most_common`: by count, ties in first-seen order.
fn most_common<K: Eq + Hash + Clone>(keys: impl IntoIterator<Item = K>) -> Vec<(K, usize)> {
    let mut at: HashMap<K, usize> = HashMap::new();
    let mut counts: Vec<(K, usize)> = Vec::new();
    for k in keys {
        let i = *at.entry(k.clone()).or_insert_with(|| {
            counts.push((k, 0));
            counts.len() - 1
        });
        counts[i].1 += 1;
    }
    counts.sort_by_key(|c| Reverse(c.1));
    counts
}

/// Text for a Mermaid label. Mermaid decodes entities and renders a label as HTML, so the
/// characters that make markup are replaced by look-alikes, not escaped.
fn safe_mermaid(text: &str) -> String {
    let s: String = text
        .chars()
        .filter(|c| !matches!(c, '`' | '#' | '{' | '}'))
        .map(|c| match c {
            '"' => '\'',
            '|' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let s = s
        .replace("->>", " to ")
        .replace("-->", " to ")
        .replace("->", " to ")
        .replace('<', "‹")
        .replace('>', "›")
        .replace('&', "＆");
    fields(&s).join(" ")
}

/// A Mermaid identifier: the ASCII words of `raw` and a digest that keeps them apart.
fn ascii_id(raw: &str, prefix: &str) -> String {
    let words: Vec<&str> = raw
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let mut slug = words.join("_");
    if slug.is_empty() {
        slug = prefix.to_string();
    }
    if slug.starts_with(|c: char| c.is_ascii_digit()) {
        slug = format!("{prefix}_{slug}");
    }
    slug.truncate(48);
    let d = gostd::sha256::sum256(raw.as_bytes());
    format!(
        "{}_{:02x}{:02x}{:02x}{:02x}",
        slug.trim_end_matches('_'),
        d[0],
        d[1],
        d[2],
        d[3]
    )
}

/// The last three parts of a long path.
fn short_path(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').collect();
    parts[parts.len().saturating_sub(3)..].join("/")
}

fn file_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

fn truncate(text: &str, limit: usize) -> String {
    let text = fields(text).join(" ");
    if text.chars().count() <= limit {
        return text;
    }
    let cut: String = text.chars().take(limit - 3).collect();
    format!("{}...", cut.trim_end_matches(is_space))
}

const CODE_SUFFIXES: [&str; 8] = [".py", ".ts", ".tsx", ".js", ".jsx", ".go", ".rs", ".java"];

/// A label short enough to scan in a diagram.
fn humanize(label: &str, source_file: &str) -> String {
    let label = trim_space(label);
    if label.is_empty() {
        return match file_name(source_file) {
            "" => "Unknown".to_string(),
            f => f.to_string(),
        };
    }
    if label.starts_with('.') && label.ends_with("()") {
        return label[1..].to_string();
    }
    if label.ends_with(".rb") || CODE_SUFFIXES.iter().any(|x| label.ends_with(x)) {
        return file_name(label).to_string();
    }
    if label.contains('_') && !label.contains(' ') && label.chars().count() > 28 {
        let parts: Vec<&str> = label.split('_').filter(|p| !p.is_empty()).collect();
        if !parts.is_empty() {
            return truncate(&parts[parts.len().saturating_sub(3)..].join(" "), 42);
        }
    }
    truncate(label, 42)
}

/// The class of a node, for its Mermaid style and table tag.
fn kind(node: &Node) -> &'static str {
    let raw = node.label.as_str();
    let label = to_lower(raw);
    let source = to_lower(&node.source_file);
    match to_lower(&node.node_type).as_str() {
        "class" | "klass" | "struct" | "interface" | "enum" | "trait" | "model" => return "klass",
        "module" | "file" | "package" | "namespace" => return "module",
        "endpoint" | "route" | "api" | "handler" | "controller" => return "api",
        "test" | "spec" => return "test",
        "component" | "hook" | "view" | "page" => return "ui",
        _ => {}
    }
    let has = |words: &[&str]| words.iter().any(|w| label.contains(w));
    if matches!(to_lower(&node.file_type).as_str(), "rationale" | "document") {
        return "concept";
    }
    if source.contains("test") || label.starts_with("test_") || source.contains("spec") {
        return "test";
    }
    if has(&["endpoint", "router", "api", "route"]) {
        return "api";
    }
    if has(&["cli", "command", "click", "typer"]) {
        return "entry";
    }
    if has(&["async", "await", "stream", "sse"]) {
        return "async";
    }
    let hook = raw
        .strip_prefix("use")
        .and_then(|r| r.chars().next())
        .is_some_and(|c| is_upper(c) || c == '_' || c == '-');
    let ui_file = [".tsx", ".jsx", ".vue", ".svelte"]
        .iter()
        .any(|x| source.ends_with(x));
    if has(&["component", "props", "hook", "store"]) || hook || ui_file {
        return "ui";
    }
    if raw.starts_with(is_upper) && !raw.ends_with("()") {
        return "klass";
    }
    let more = [".kt", ".rb", ".php", ".cs", ".swift", ".vue", ".svelte"];
    if CODE_SUFFIXES.iter().chain(&more).any(|x| raw.ends_with(x)) {
        return "module";
    }
    "function"
}

fn relation_label(relation: &str, lang: &str) -> String {
    let relation = trim_space(relation);
    let (zh, en) = match relation {
        "calls" => ("调用", "calls"),
        "uses" => ("使用", "uses"),
        "imports" | "imports_from" => ("导入", "imports"),
        "method" => ("方法", "method"),
        "contains" => ("包含", "contains"),
        "rationale_for" => ("说明", "explains"),
        "conceptually_related_to" => ("相关", "relates"),
        "participate_in" => ("参与", "joins"),
        "form" => ("组成", "forms"),
        // An edge label is not quoted: a bracket in it would stop the whole diagram.
        other => {
            let words = other.replace(|c: char| !(is_letter(c) || is_number(c)), " ");
            return safe_mermaid(&words);
        }
    };
    safe_mermaid(pick(lang, zh, en))
}

/// Whether a diagram draws the edge; a doubtful one is left out.
fn included(e: &Edge) -> bool {
    e.confidence == "EXTRACTED" || (e.confidence == "INFERRED" && e.score >= 0.85)
}

/// The edges that make a readable call flow.
fn preferred<'a>(edges: &[&'a Edge], structure: bool) -> Vec<&'a Edge> {
    let all: Vec<&Edge> = edges.iter().copied().filter(|e| included(e)).collect();
    let chosen: Vec<&Edge> = all
        .iter()
        .copied()
        .filter(|e| match e.relation.as_str() {
            "calls" | "uses" | "method" | "imports" | "imports_from" => true,
            "contains" | "rationale_for" | "conceptually_related_to" => structure,
            _ => false,
        })
        .collect();
    if chosen.is_empty() { all } else { chosen }
}

fn edge_score(e: &Edge) -> f64 {
    let extracted = if e.confidence == "EXTRACTED" {
        2.0
    } else {
        0.0
    };
    let relation = match e.relation.as_str() {
        "calls" | "uses" | "method" => 1.0,
        "imports" | "imports_from" => 0.6,
        "contains" => -0.2,
        "rationale_for" => -0.6,
        _ => 0.0,
    };
    e.score + extracted + relation
}

fn by_score(edges: &mut [&Edge]) {
    edges.sort_by(|a, b| edge_score(b).total_cmp(&edge_score(a)));
}

/// A compact, connected subset of a section's nodes.
fn select<'a>(nodes: &[&'a Node], edges: &[&Edge], max: usize) -> Vec<&'a Node> {
    let by_id: HashMap<&str, &Node> = nodes.iter().map(|n| (n.id.as_str(), *n)).collect();
    let mut usable = preferred(edges, false);
    if usable.is_empty() {
        usable = preferred(edges, true);
    }
    let mut scores: HashMap<&str, f64> = HashMap::new();
    let (mut out, mut ins): (HashMap<&str, i64>, HashMap<&str, i64>) = Default::default();
    for e in &usable {
        *scores.entry(&e.source).or_default() += edge_score(e);
        *scores.entry(&e.target).or_default() += edge_score(e);
        *out.entry(&e.source).or_default() += 1;
        *ins.entry(&e.target).or_default() += 1;
    }
    let calls = |id: &str| out.get(id).copied().unwrap_or(0);
    let called = |id: &str| ins.get(id).copied().unwrap_or(0);
    let mut chosen: Vec<&Node> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    // True when the diagram is full.
    let mut add = |id: &str, chosen: &mut Vec<&'a Node>| {
        let Some((&key, &node)) = by_id.get_key_value(id) else {
            return false;
        };
        if seen.contains(key) || (kind(node) == "concept" && chosen.len() >= (max / 3).max(4)) {
            return false;
        }
        seen.insert(key);
        // `by_id` holds the references of `nodes`.
        chosen.extend(nodes.iter().copied().find(|n| n.id == node.id));
        chosen.len() >= max
    };

    // Likely entry points first: they call more than they are called.
    let mut entries: Vec<&str> = by_id.keys().copied().collect();
    entries.sort_by_key(|&id| (called(id) - calls(id), -calls(id), id));
    for id in entries.into_iter().take((max / 3).max(3)) {
        if calls(id) > 0 && add(id, &mut chosen) {
            return chosen;
        }
    }
    by_score(&mut usable);
    for e in &usable {
        for id in [&e.source, &e.target] {
            if add(id, &mut chosen) {
                return chosen;
            }
        }
    }
    let mut rest: Vec<&Node> = nodes.to_vec();
    let score = |n: &Node| scores.get(n.id.as_str()).copied().unwrap_or(0.0);
    rest.sort_by(|a, b| {
        (kind(a) == "concept")
            .cmp(&(kind(b) == "concept"))
            .then_with(|| score(b).total_cmp(&score(a)))
            .then_with(|| b.importance.total_cmp(&a.importance))
            .then_with(|| short_path(&a.source_file).cmp(&short_path(&b.source_file)))
            .then_with(|| {
                humanize(&a.label, &a.source_file).cmp(&humanize(&b.label, &b.source_file))
            })
    });
    let mut have: HashSet<&str> = chosen.iter().map(|n| n.id.as_str()).collect();
    for n in rest {
        if have.insert(&n.id) {
            chosen.push(n);
        }
        if chosen.len() >= max {
            break;
        }
    }
    chosen
}

fn mermaid_init(scale: f64) -> String {
    let s = if scale == 0.0 || scale.is_nan() {
        1.0
    } else {
        scale
    };
    let s = s.clamp(0.65, 1.8);
    let r = |v: f64| (v * s).round_ties_even();
    format!(
        "%%{{init: {{\"theme\": \"dark\", \"maxTextSize\": 250000, \"themeVariables\": {{\"fontSize\": \"{:.1}px\", \
         \"fontFamily\": \"Segoe UI, system-ui, sans-serif\", \"primaryColor\": \"#1e293b\", \
         \"primaryTextColor\": \"#e2e8f0\", \"primaryBorderColor\": \"#38bdf8\", \
         \"secondaryColor\": \"#0f172a\", \"tertiaryColor\": \"#334155\", \
         \"lineColor\": \"#64748b\", \"textColor\": \"#e2e8f0\"}}, \"flowchart\": \
         {{\"htmlLabels\": true, \"curve\": \"basis\", \"nodeSpacing\": {}, \"rankSpacing\": {}, \
         \"padding\": {}, \"diagramPadding\": {}, \"useMaxWidth\": true}}}}}}%%\nflowchart LR",
        15.0 * s,
        r(48.0),
        r(64.0),
        r(14.0),
        r(10.0),
    )
}

const CLASS_DEFS: &str =
    "    classDef entry fill:#422006,stroke:#fbbf24,color:#fde68a,stroke-width:1px;
    classDef api fill:#450a0a,stroke:#f87171,color:#fee2e2,stroke-width:1px;
    classDef async fill:#2e1065,stroke:#a78bfa,color:#ede9fe,stroke-width:1px;
    classDef klass fill:#064e3b,stroke:#34d399,color:#d1fae5,stroke-width:1px;
    classDef ui fill:#831843,stroke:#f472b6,color:#fce7f3,stroke-width:1px;
    classDef module fill:#172554,stroke:#60a5fa,color:#dbeafe,stroke-width:1px;
    classDef test fill:#3f3f46,stroke:#a1a1aa,color:#f4f4f5,stroke-width:1px;
    classDef concept fill:#292524,stroke:#a8a29e,color:#fafaf9,stroke-dasharray:4 3;
    classDef function fill:#0f172a,stroke:#38bdf8,color:#e0f2fe,stroke-width:1px;";

// --- Sections ---

/// Representative words of the labels and paths.
fn keywords(nodes: &[&Node], limit: usize) -> Vec<String> {
    const STOP: &str = " the and for with from this that class function method file src lib core \
                        index main init py ts tsx js jsx go rs java html css ";
    let words = nodes.iter().flat_map(|n| {
        fields(&format!("{} {}", n.label, n.source_file).replace(['/', '_', '-'], " "))
            .into_iter()
            .map(|raw| {
                to_lower(raw)
                    .chars()
                    .filter(|&c| is_letter(c) || is_number(c))
                    .collect::<String>()
            })
            .filter(|w| w.chars().count() >= 3 && !STOP.contains(&format!(" {w} ")))
            .collect::<Vec<_>>()
    });
    most_common(words)
        .into_iter()
        .take(limit)
        .map(|(w, _)| w)
        .collect()
}

/// Python `str.title` of a word of letters and digits.
fn title_case(word: &str) -> String {
    let mut out = String::new();
    let mut letter = false;
    for c in word.chars() {
        if letter {
            out.push(c);
        } else {
            out.push(gostd::unicode::to_upper(c));
        }
        letter = is_letter(c);
    }
    out
}

/// Id, Chinese name, English name and words of each known kind of section, in priority order.
const ARCHETYPES: [(&str, &str, &str, &str); 9] = [
    (
        "extract-pipeline",
        "提取管线",
        "Extraction Pipeline",
        "extract extractor tree sitter parser language python javascript typescript rust java go \
         ast calls imports multilang",
    ),
    (
        "build-graph",
        "图谱构建",
        "Graph Build",
        "build graph merge dedup node edge hyperedge json schema normalize confidence",
    ),
    (
        "analysis-clustering",
        "分析聚类",
        "Analysis & Clustering",
        "cluster community leiden cohesion analyze god surprise question query path explain \
         benchmark",
    ),
    (
        "outputs-docs",
        "输出文档",
        "Outputs & Docs",
        "export html wiki obsidian canvas svg graphml report callflow mermaid tree documentation",
    ),
    (
        "cli-skills",
        "CLI 与技能安装",
        "CLI & Skill Installers",
        "main install uninstall skill agent claude codex opencode aider copilot kiro vscode hook \
         command",
    ),
    (
        "ingest-cache-update",
        "摄取与增量更新",
        "Ingestion & Updates",
        "ingest fetch download url html markdown cache manifest watch update incremental \
         transcribe video audio google",
    ),
    (
        "serve-api",
        "服务 API",
        "Serving API",
        "serve api request response endpoint router handle upload search delete enrich",
    ),
    (
        "security-global",
        "安全与全局图",
        "Security & Global Graph",
        "security safe ssrf xss path traversal global prefix prune repo clone",
    ),
    (
        "tests-fixtures",
        "测试与样例",
        "Tests & Fixtures",
        "test tests fixture fixtures sample assert pytest mock",
    ),
];

fn overview(lang: &str) -> Section {
    Section {
        id: "overview".to_string(),
        name: pick(lang, "架构总览", "Architecture Overview").to_string(),
        communities: Vec::new(),
    }
}

/// The sections of a graph without a `--sections` file.
fn derive_sections(
    nodes: &[Node],
    labels: &HashMap<String, String>,
    lang: &str,
    max: usize,
) -> Vec<Section> {
    let mut communities: HashMap<&str, Vec<&Node>> = HashMap::new();
    for n in nodes {
        communities.entry(&n.community).or_default().push(n);
    }
    let mut ordered: Vec<(&str, Vec<&Node>)> = communities.into_iter().collect();
    ordered.sort_by_key(|(c, m)| (Reverse(m.len()), *c));

    // Per archetype: its communities and their node count.
    let mut grouped: [(Vec<String>, usize); 9] = Default::default();
    let mut unassigned: Vec<(String, String)> = Vec::new();
    for (cid, members) in ordered {
        let label = labels.get(cid).cloned().unwrap_or_else(|| {
            let words: Vec<String> = keywords(&members, 3)
                .iter()
                .map(|w| title_case(w))
                .collect();
            if words.is_empty() {
                pick(lang, &format!("社区 {cid}"), &format!("Community {cid}")).to_string()
            } else {
                words.join(" ")
            }
        });
        let mut text = label.clone();
        for n in members.iter().take(80) {
            for part in [&n.label, &n.source_file, &n.node_type, &n.file_type] {
                text.push(' ');
                text.push_str(part);
            }
        }
        let text = to_lower(&text);
        let found: Vec<&str> = text
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        let (mut best, mut best_score) = (0, 0);
        for (i, a) in ARCHETYPES.iter().enumerate() {
            let score =
                a.3.split(' ')
                    .map(|k| found.iter().filter(|w| **w == k).count())
                    .sum::<usize>();
            if score > best_score {
                (best, best_score) = (i, score);
            }
        }
        if best_score >= 2 {
            grouped[best].0.push(cid.to_string());
            grouped[best].1 += members.len();
        } else {
            unassigned.push((cid.to_string(), label));
        }
    }

    let max = if max == 0 { 15 } else { max };
    let mut sections = vec![overview(lang)];
    let mut other = Vec::new();
    for (a, (communities, _)) in ARCHETYPES
        .iter()
        .zip(grouped)
        .filter(|(_, g)| !g.0.is_empty())
    {
        if sections.len() <= (max - 1).max(1) {
            sections.push(Section {
                id: a.0.to_string(),
                name: pick(lang, a.1, a.2).to_string(),
                communities,
            });
        } else {
            other.extend(communities);
        }
    }
    let slots = max.saturating_sub(sections.len());
    let mut unassigned = unassigned.into_iter();
    for (cid, label) in unassigned.by_ref().take(slots) {
        sections.push(Section {
            id: label.clone(),
            name: label,
            communities: vec![cid],
        });
    }
    other.extend(unassigned.map(|(cid, _)| cid));
    if !other.is_empty() {
        sections.push(Section {
            id: "other".to_string(),
            name: pick(lang, "其他", "Other").to_string(),
            communities: other,
        });
    }
    sections
}

/// The sections of a `--sections` file: an array, or an object with a `sections` array.
fn load_sections(path: &str) -> Result<Vec<Section>, Error> {
    let bytes = fs::read(path).map_err(|e| path_err("open", Path::new(path), &e))?;
    let mut data = unmarshal::<Value>(&bytes).map_err(Error::Json)?;
    if let Value::Object(o) = &mut data
        && let Some(s) = o.remove("sections")
    {
        data = s;
    }
    let Value::Array(items) = &data else {
        return Err(Error::Other(format!(
            "sections file must contain a JSON array: {path}"
        )));
    };
    let mut sections = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let Value::Object(o) = item else { continue };
        let get = |k: &str| o.get(k).filter(|v| **v != Value::Null).map(py_str);
        let some = |k: &str| get(k).filter(|s| !s.is_empty());
        let id = some("id")
            .or_else(|| some("key"))
            .or_else(|| some("name"))
            .unwrap_or_else(|| format!("section-{}", i + 1));
        let name = some("name")
            .or_else(|| some("label"))
            .unwrap_or_else(|| id.clone());
        let communities = match o.get("communities").or_else(|| o.get("community")) {
            Some(Value::Array(a)) => a.iter().map(py_str).collect(),
            Some(Value::String(s)) => s
                .split(',')
                .map(|p| trim_space(p).to_string())
                .filter(|p| !p.is_empty())
                .collect(),
            Some(Value::Null) | None => Vec::new(),
            Some(v) => vec![py_str(v)],
        };
        sections.push(Section {
            id,
            name,
            communities,
        });
    }
    Ok(sections)
}

/// A unique HTML anchor of `[a-z0-9-]`.
fn anchor(raw: &str, used: &mut HashSet<String>) -> String {
    let words: Vec<String> = to_lower(raw)
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();
    let mut base = words.join("-");
    base.truncate(48);
    let mut base = base.trim_matches('-').to_string();
    if base.is_empty() {
        base = "section".to_string();
    }
    let (mut id, mut n) = (base.clone(), 2);
    while !used.insert(id.clone()) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

/// Safe unique ids, the overview first.
fn normalize_sections(raw: Vec<Section>, lang: &str) -> Vec<Section> {
    let mut out = vec![overview(lang)];
    let mut used: HashSet<String> = ["overview", "hyperedges", "stats"]
        .into_iter()
        .map(str::to_string)
        .collect();
    for mut s in raw {
        // A community named "Overview" has nodes of its own: it stays a section.
        if to_lower(&s.id) == "overview" && s.communities.is_empty() {
            out[0].name = s.name;
            continue;
        }
        s.id = anchor(&s.id, &mut used);
        out.push(s);
    }
    out
}

// --- Page ---

/// Everything a part of the page reads.
struct Page<'a> {
    lang: &'a str,
    /// The sections after the overview, each with its nodes and the edges inside it.
    sections: Vec<(&'a Section, Vec<&'a Node>, Vec<&'a Edge>)>,
    /// The links between sections: the pair, their count and their most common relation.
    links: Vec<((&'a str, &'a str), usize, &'a str)>,
    by_id: HashMap<&'a str, &'a Node>,
    callers: HashMap<&'a str, BTreeSet<&'a str>>,
    callees: HashMap<&'a str, BTreeSet<&'a str>>,
}

impl<'a> Page<'a> {
    fn new(
        lang: &'a str,
        sections: &'a [Section],
        nodes: &'a [Node],
        edges: &'a [Edge],
    ) -> Page<'a> {
        let mut communities: HashMap<&str, Vec<&Node>> = HashMap::new();
        for n in nodes {
            communities.entry(&n.community).or_default().push(n);
        }
        let mut parts: Vec<(&Section, Vec<&Node>, Vec<&Edge>)> = sections
            .iter()
            .skip(1)
            .map(|s| {
                let members = s
                    .communities
                    .iter()
                    .filter_map(|c| communities.get(c.as_str()))
                    .flatten()
                    .copied()
                    .collect();
                (s, members, Vec::new())
            })
            .collect();
        let section_of: HashMap<&str, usize> = parts
            .iter()
            .enumerate()
            .flat_map(|(i, p)| p.1.iter().map(move |n| (n.id.as_str(), i)))
            .collect();
        let mut inter = Vec::new();
        let mut callers: HashMap<&str, BTreeSet<&str>> = HashMap::new();
        let mut callees: HashMap<&str, BTreeSet<&str>> = HashMap::new();
        for e in edges {
            // The table columns are claims about the whole graph, not one section.
            if matches!(
                e.relation.as_str(),
                "calls" | "imports" | "imports_from" | "uses" | "method" | "indirect_call"
            ) {
                callers.entry(&e.target).or_default().insert(&e.source);
                callees.entry(&e.source).or_default().insert(&e.target);
            }
            let of = |id: &str| section_of.get(id).copied();
            if let (Some(a), Some(b)) = (of(&e.source), of(&e.target)) {
                if a == b {
                    parts[a].2.push(e);
                } else if included(e) {
                    inter.push(((a, b), e.relation.as_str()));
                }
            }
        }
        let links = most_common(inter.iter().map(|x| x.0))
            .into_iter()
            .map(|((a, b), count)| {
                let relations = inter.iter().filter(|x| x.0 == (a, b)).map(|x| x.1);
                let pair = (parts[a].0.id.as_str(), parts[b].0.id.as_str());
                (pair, count, most_common(relations)[0].0)
            })
            .collect();
        Page {
            lang,
            sections: parts,
            links,
            by_id: nodes.iter().map(|n| (n.id.as_str(), n)).collect(),
            callers,
            callees,
        }
    }

    fn overview_graph(&self, scale: f64) -> String {
        let mid = |id: &str| to_upper(&ascii_id(id, "section"));
        let mut lines = vec![mermaid_init(scale)];
        for (s, nodes, _) in &self.sections {
            let id = mid(&s.id);
            lines.push(format!(
                "    {id}(\"{}<br/><small>{} nodes</small>\")",
                safe_mermaid(&s.name),
                nodes.len()
            ));
            lines.push(format!("    class {id} module;"));
        }
        for &((a, b), count, relation) in self.links.iter().take(12) {
            let mut label = relation_label(relation, self.lang);
            if count > 1 {
                label = format!("{label} x{count}");
            }
            lines.push(format!("    {} -->|{label}| {}", mid(a), mid(b)));
        }
        if self.links.is_empty() {
            for w in self.sections.windows(2) {
                lines.push(format!("    {} -.-> {}", mid(&w[0].0.id), mid(&w[1].0.id)));
            }
        }
        lines.push(CLASS_DEFS.to_string());
        lines.join("\n")
    }

    fn flowchart(
        &self,
        s: &Section,
        nodes: &[&Node],
        edges: &[&Edge],
        o: &CallflowOptions,
    ) -> String {
        let mut lines = vec![mermaid_init(o.diagram_scale)];
        lines.push(format!(
            "    %% Section: {} ({} nodes, {} edges)",
            safe_mermaid(&s.name),
            nodes.len(),
            edges.len()
        ));
        if nodes.is_empty() {
            let (zh, en) = (
                format!("{} - 无节点", s.name),
                format!("{} - no nodes", s.name),
            );
            lines.push(format!(
                "    empty(\"{}\")",
                safe_mermaid(pick(self.lang, &zh, &en))
            ));
            lines.push(CLASS_DEFS.to_string());
            return lines.join("\n");
        }
        let chosen = select(nodes, edges, o.max_diagram_nodes);
        let ids: HashSet<&str> = chosen.iter().map(|n| n.id.as_str()).collect();
        let shown = |structure| {
            let mut v = preferred(edges, structure);
            v.retain(|e| ids.contains(e.source.as_str()) && ids.contains(e.target.as_str()));
            v
        };
        let mut visible = shown(false);
        if visible.is_empty() {
            visible = shown(true);
        }

        let mut groups: Vec<(String, Vec<&Node>)> = Vec::new();
        for &n in &chosen {
            let mut file = short_path(&n.source_file);
            if file.is_empty() {
                file = "External / generated".to_string();
            }
            match groups.iter_mut().find(|g| g.0 == file) {
                Some(g) => g.1.push(n),
                None => groups.push((file, vec![n])),
            }
        }
        groups.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        let mut classes = Vec::new();
        for (file, group) in &groups {
            let boxed = groups.len() > 1 && group.len() > 1;
            if boxed {
                lines.push(format!(
                    "    subgraph {}[\"{}\"]",
                    ascii_id(&format!("{}_{file}", s.id), "node"),
                    safe_mermaid(file)
                ));
            }
            let indent = if boxed { "        " } else { "    " };
            for n in group {
                let id = ascii_id(&n.id, "node");
                let label = humanize(&n.label, &n.source_file);
                let source = short_path(&n.source_file);
                let mut text = safe_mermaid(&label);
                if !source.is_empty() && !label.ends_with(file_name(&source)) {
                    text.push_str(&format!("<br/><small>{}</small>", safe_mermaid(&source)));
                }
                lines.push(format!("{indent}{id}(\"{text}\")"));
                classes.push(format!("    class {id} {};", kind(n)));
            }
            if boxed {
                lines.push("    end".to_string());
            }
        }
        by_score(&mut visible);
        for e in visible.iter().take(o.max_diagram_edges) {
            lines.push(format!(
                "    {} -->|{}| {}",
                ascii_id(&e.source, "node"),
                relation_label(&e.relation, self.lang),
                ascii_id(&e.target, "node")
            ));
        }
        let omitted_nodes = nodes.len().saturating_sub(chosen.len());
        let omitted_edges = visible.len().saturating_sub(o.max_diagram_edges);
        if omitted_nodes > 0 || omitted_edges > 0 {
            lines.push(format!(
                "    %% Omitted for readability: {omitted_nodes} nodes, {omitted_edges} edges"
            ));
        }
        lines.extend(classes);
        lines.push(CLASS_DEFS.to_string());
        lines.join("\n")
    }

    /// The callers or callees of a node as labels.
    fn refs(&self, ids: Option<&BTreeSet<&str>>, empty: &str) -> String {
        let Some(ids) = ids else { return escape(empty) };
        let mut found: Vec<(String, &str)> = ids
            .iter()
            .filter_map(|id| self.by_id.get(id))
            .map(|n| (humanize(&n.label, &n.source_file), n.source_file.as_str()))
            .collect();
        found.sort_by_key(|f| to_lower(&f.0));
        let mut parts: Vec<String> = found
            .iter()
            .take(3)
            .map(|(label, source)| {
                let mut part = format!("<code>{}</code>", escape(label));
                if !source.is_empty() {
                    part.push_str(&format!(
                        "<br><small style=\"color:var(--muted)\">{}</small>",
                        escape(&short_path(source))
                    ));
                }
                part
            })
            .collect();
        if ids.len() > 3 {
            let more = ids.len() - 3;
            let (zh, en) = (format!("+{more} 个更多"), format!("+{more} more"));
            parts.push(escape(pick(self.lang, &zh, &en)));
        }
        parts.join("<br>")
    }

    fn call_rows(&self, nodes: &[&Node]) -> String {
        let lang = self.lang;
        let rows: Vec<String> = nodes
            .iter()
            .take(30)
            .enumerate()
            .map(|(i, n)| {
                let source = short_path(&n.source_file);
                let (zh, en, class) = match kind(n) {
                    "concept" => ("概念", "Concept", "tag-func"),
                    "entry" => ("入口", "Entry", "tag-cmd"),
                    "api" => ("API", "API", "tag-endpoint"),
                    "async" => ("异步", "Async", "tag-async"),
                    "klass" => ("类", "Class", "tag-class"),
                    "ui" => ("UI", "UI", "tag-hook"),
                    "module" => ("模块", "Module", "tag-class"),
                    "test" => ("测试", "Test", "tag-func"),
                    _ => ("函数", "Function", "tag-func"),
                };
                let id = n.id.as_str();
                format!(
                    "<tr>\n  <td>{}</td>\n  <td><code>{}</code><br><small style=\"color:var(--muted)\">{}</small></td>\n  <td><span class=\"tag {class}\">{}</span></td>\n  <td>{}</td>\n  <td>{}</td>\n  <td>{}</td>\n</tr>",
                    i + 1,
                    escape(&n.label),
                    escape(&source),
                    pick(lang, zh, en),
                    self.refs(
                        self.callers.get(id),
                        pick(lang, "外部入口 / 无直接入边", "External entry / no inbound edge"),
                    ),
                    self.refs(
                        self.callees.get(id),
                        pick(lang, "无直接出边", "No direct outbound edge"),
                    ),
                    escape(&describe(n, &source, lang)),
                )
            })
            .collect();
        rows.join("\n")
    }

    /// The order the sections call each other in, seven at most.
    fn flow(&self) -> String {
        let order: Vec<&str> = self.sections.iter().map(|p| p.0.id.as_str()).collect();
        let into = |id: &str| -> usize {
            let to = self.links.iter().filter(|l| l.0.1 == id);
            to.map(|l| l.1).sum()
        };
        let Some(mut current) = order.iter().copied().min_by_key(|&id| into(id)) else {
            return "Graph nodes -> documentation".to_string();
        };
        let mut chain = vec![current];
        while chain.len() < order.len().min(7) {
            let next = self
                .links
                .iter()
                .filter(|l| l.0.0 == current && !chain.contains(&l.0.1))
                .map(|l| (l.1, l.0.1))
                .max()
                .map(|(_, id)| id)
                .or_else(|| order.iter().copied().find(|id| !chain.contains(id)));
            let Some(next) = next else { break };
            chain.push(next);
            current = next;
        }
        let name = |id: &str| {
            let found = self.sections.iter().find(|p| p.0.id == id);
            found.map_or("", |p| p.0.name.as_str())
        };
        chain
            .iter()
            .map(|id| name(id))
            .collect::<Vec<_>>()
            .join(" -> ")
    }

    fn overview_cards(&self) -> String {
        let rows: String = self
            .sections
            .iter()
            .map(|(s, nodes, _)| {
                format!(
                    "<tr><td>{}</td><td>{}</td><td><code>{}</code></td></tr>",
                    escape(&s.name),
                    nodes.len(),
                    escape(&s.communities.join(", "))
                )
            })
            .collect();
        format!(
            "<div class=\"grid\">\n  <div class=\"card\">\n    <h4>{}</h4>\n    <table style=\"width:100%;font-size:0.85rem;\">\n      {}\n      {rows}\n    </table>\n  </div>\n  <div class=\"card\">\n    <h4>{}</h4>\n    <div class=\"arrow-chain\">{}</div>\n  </div>\n</div>",
            pick(self.lang, "架构层次", "Architecture Layers"),
            pick(
                self.lang,
                "<tr><th>层</th><th>节点</th><th>社区</th></tr>",
                "<tr><th>Layer</th><th>Nodes</th><th>Communities</th></tr>"
            ),
            pick(self.lang, "核心数据流", "Core Flow"),
            escape(&self.flow())
        )
    }

    fn intro(&self, s: &Section, nodes: &[&Node], edges: usize) -> String {
        let files: Vec<String> = most_common(
            nodes
                .iter()
                .map(|n| n.source_file.as_str())
                .filter(|f| !f.is_empty()),
        )
        .iter()
        .take(3)
        .map(|f| short_path(f.0))
        .collect();
        let words = keywords(nodes, 4);
        let zh = to_lower(self.lang).starts_with("zh");
        let sep = if zh { "、" } else { ", " };
        let file_text = if files.is_empty() {
            pick(self.lang, "未标注源文件", "unmapped files").to_string()
        } else {
            files.join(sep)
        };
        let word_text = if words.is_empty() {
            s.name.clone()
        } else {
            words.join(sep)
        };
        let (name, count) = (&s.name, nodes.len());
        let text = if zh {
            format!(
                "{name} 汇集了与 {word_text} 相关的实现，主要分布在 {file_text}。本节覆盖 {count} 个节点、{edges} 条内部边，图中只展示最有代表性的调用关系以保持可读性。"
            )
        } else {
            format!(
                "{name} groups implementation around {word_text}, mostly in {file_text}. This section covers {count} nodes and {edges} internal edges; the diagram shows only representative relationships to stay readable."
            )
        };
        format!("<p>{}</p>", escape(&text))
    }

    fn cards(&self, nodes: &[&Node], edges: &[&Edge]) -> String {
        let lang = self.lang;
        let mut files = most_common(
            nodes
                .iter()
                .map(|n| n.source_file.as_str())
                .filter(|f| !f.is_empty()),
        );
        files.sort_by_key(|&(f, n)| (Reverse(n), f));
        let mut rows: Vec<String> = files
            .iter()
            .take(8)
            .map(|(f, n)| {
                format!(
                    "<tr><td><code>{}</code></td><td>{n} {}</td></tr>",
                    escape(&short_path(f)),
                    pick(lang, "个节点", "nodes")
                )
            })
            .collect();
        if rows.is_empty() {
            rows.push(format!(
                "<tr><td colspan=\"2\">{}</td></tr>",
                pick(lang, "无源文件映射", "No source file mapping")
            ));
        }
        let relations = most_common(
            edges
                .iter()
                .filter(|e| included(e))
                .map(|e| e.relation.as_str()),
        );
        let mut relations = relations
            .iter()
            .take(4)
            .map(|(r, n)| format!("{} x{n}", relation_label(r, lang)))
            .collect::<Vec<_>>()
            .join(", ");
        if relations.is_empty() {
            relations = pick(
                lang,
                "未检测到高置信调用边",
                "No high-confidence call edges detected",
            )
            .to_string();
        }
        let (zh, en) = (
            format!(
                "本节由 graphify 社区聚类生成。关系概况：{relations}。图表优先展示高置信、跨节点调用或使用关系，完整节点清单位于表格中。"
            ),
            format!(
                "This section comes from graphify community clustering. Relationship summary: {relations}. The diagram prioritizes high-confidence calls or usage relationships; the table keeps the broader node inventory."
            ),
        );
        format!(
            "<div class=\"grid\">\n  <div class=\"card\">\n    <h4>{}</h4>\n    <table style=\"width:100%;font-size:0.85rem;\">\n      <tr><th>File</th><th>{}</th></tr>\n      {}\n    </table>\n  </div>\n  <div class=\"card\">\n    <h4>{}</h4>\n    <p>{}</p>\n  </div>\n</div>",
            pick(lang, "关键文件", "Key Files"),
            pick(lang, "覆盖节点", "Coverage"),
            rows.join("\n"),
            pick(lang, "设计备注", "Design Notes"),
            escape(pick(lang, &zh, &en))
        )
    }
}

fn describe(n: &Node, source: &str, lang: &str) -> String {
    let label = n.label.as_str();
    let lower = to_lower(label);
    let source = if source.is_empty() {
        pick(lang, "项目", "project")
    } else {
        source
    };
    let say = |zh: String, en: String| pick(lang, &zh, &en).to_string();
    match n.file_type.as_str() {
        "rationale" => {
            return say(
                format!("设计说明：{label}"),
                format!("Design note for {label}."),
            );
        }
        "document" => {
            return say(
                format!("文档入口，描述 {label} 相关能力。"),
                format!("Documentation node describing {label}."),
            );
        }
        _ => {}
    }
    if [".py", ".tsx", ".ts"].iter().any(|x| label.ends_with(x)) {
        return say(
            format!("{source} 中的模块文件，承载该层主要实现。"),
            format!("Module file in {source}."),
        );
    }
    const ABOUT: [(&str, &str, &str); 11] = [
        (
            "config",
            "读取、解析或持久化项目配置。",
            "Reads, resolves, or persists project configuration.",
        ),
        (
            "scan",
            "触发项目扫描或处理扫描状态。",
            "Starts scanning or handles scan status.",
        ),
        (
            "ingest clone git",
            "把本地目录或远程仓库转换为分析上下文。",
            "Turns a local path or remote repository into analysis context.",
        ),
        (
            "prompt",
            "构造发送给 LLM 的结构化提示。",
            "Builds structured prompts for model calls.",
        ),
        (
            "analy",
            "编排分析流程并产出结构化文档数据。",
            "Orchestrates analysis and returns structured documentation data.",
        ),
        (
            "graph dependency",
            "构建依赖关系并提供排序或图形化数据。",
            "Builds dependency relationships and graph data.",
        ),
        (
            "export markdown html",
            "将文档数据导出为目标格式。",
            "Exports documentation data to a target format.",
        ),
        (
            "chat rag retrieve",
            "支撑检索增强问答或流式聊天。",
            "Supports retrieval-augmented Q&A or streaming chat.",
        ),
        (
            "wiki page sidebar",
            "组织文档页面、侧边栏或内容读取。",
            "Organizes documentation pages, navigation, or content lookup.",
        ),
        (
            "cache hash",
            "缓存分析结果或生成缓存键。",
            "Caches analysis results or computes cache keys.",
        ),
        (
            "test",
            "验证导入、入口点或版本等基础行为。",
            "Verifies imports, entry points, or version behavior.",
        ),
    ];
    match ABOUT
        .iter()
        .find(|a| a.0.split(' ').any(|w| lower.contains(w)))
    {
        Some(a) => pick(lang, a.1, a.2).to_string(),
        None => say(
            format!("{source} 中的 {label} 节点。"),
            format!("{label} node in {source}."),
        ),
    }
}

/// The summary and god nodes of GRAPH_REPORT.md, six lines at most.
fn highlights(report: &str, lang: &str) -> String {
    let mut keep = Vec::new();
    let (mut gods, mut summary) = (false, false);
    for line in report.lines().map(trim_space) {
        if line.starts_with("## ") {
            summary = line == "## Summary";
            gods = line.starts_with("## God Nodes");
            continue;
        }
        let numbered = line
            .split_once('.')
            .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        if summary && let Some(item) = line.strip_prefix("- ") {
            keep.push(item);
        } else if gods && numbered {
            keep.push(line);
        }
        if keep.len() >= 6 {
            break;
        }
    }
    if keep.is_empty() {
        return String::new();
    }
    let items: Vec<String> = keep
        .iter()
        .map(|i| format!("      <li>{}</li>", escape(i)))
        .collect();
    format!(
        "<div class=\"grid\">\n  <div class=\"card\">\n    <h4>{}</h4>\n    <ul>\n{}\n    </ul>\n  </div>\n</div>",
        pick(lang, "图谱报告摘要", "Graph Report Highlights"),
        items.join("\n")
    )
}

fn hyperedge_cards(hyperedges: &[&Row]) -> String {
    let mut out =
        "<h2 id=\"hyperedges\">Group Relationships (Hyperedges)</h2>\n<div class=\"grid\">\n"
            .to_string();
    for h in hyperedges.iter().take(9) {
        let label = text(h, "label")
            .or_else(|| text(h, "id"))
            .unwrap_or_else(|| "?".to_string());
        let ids = match h.get("nodes") {
            Some(Value::Array(a)) => a.as_slice(),
            _ => &[],
        };
        out.push_str(&format!(
            "  <div class=\"card\">\n    <h4>{}</h4>\n    <p><code>{}</code> — {} participants</p>\n    <ul>",
            escape(&label),
            escape(&text(h, "relation").unwrap_or_default()),
            ids.len()
        ));
        for id in ids.iter().take(5) {
            out.push_str(&format!(
                "      <li><code>{}</code></li>",
                escape(&py_str(id))
            ));
        }
        if ids.len() > 5 {
            out.push_str(&format!("      <li>... and {} more</li>", ids.len() - 5));
        }
        out.push_str("    </ul>\n  </div>");
    }
    out.push_str("</div>\n<hr>");
    out
}

/// The name of the folder that holds the output folder (`graphify-out`, or a relative
/// `GRAPHIFY_OUT`, D-1331), else of graph.json's folder.
fn project_name(json_path: &Path) -> String {
    let path = fs::canonicalize(json_path).unwrap_or_else(|_| json_path.to_path_buf());
    let dir = path.parent();
    // An absolute `GRAPHIFY_OUT` says nothing about where its project is.
    let out = graphify_out_env()
        .map(|v| PathBuf::from(gostd::filepath::clean(&v.to_string_lossy())))
        .filter(|p| p.is_relative());
    let dir = match (dir, out) {
        (Some(d), Some(out)) if d.ends_with(&out) => d.ancestors().nth(out.components().count()),
        (Some(d), _) if d.file_name().is_some_and(|n| n == "graphify-out") => d.parent(),
        (d, _) => d,
    };
    dir.and_then(Path::file_name).map_or_else(
        || "Project".to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn now_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (y, mo, d) = civil_from_days((secs / 86_400) as i64);
    let (h, mi) = (secs % 86_400 / 3600, secs % 3600 / 60);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02} UTC")
}

/// `export callflow-html`. `labels` is `.graphify_labels.json`; without `o.output` the page is
/// `<project>-callflow.html` in `out_dir`.
pub fn callflow_from_json(
    json_path: &Path,
    labels: &Path,
    out_dir: &Path,
    o: &CallflowOptions,
) -> Result<Callflow, Error> {
    let (top, nodes, edges) = load(json_path)?;
    if nodes.is_empty() {
        return Err(Error::Other("graph.json contains 0 nodes".to_string()));
    }
    let graph = match top.get("graph") {
        Some(Value::Object(g)) => g.clone(),
        _ => Row::new(),
    };
    let hyperedges: Vec<&Row> = match top.get("hyperedges").or_else(|| graph.get("hyperedges")) {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|h| match h {
                Value::Object(h) => Some(h),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    // This tool writes no labels file, so the names in graph.json stand in for it.
    let labels: HashMap<String, String> = if labels.exists() {
        read_object(labels)?
            .into_iter()
            .filter(|(_, v)| *v != Value::Null)
            .map(|(k, v)| (k, trim_space(&py_str(&v)).to_string()))
            .filter(|(_, v)| !v.is_empty())
            .collect()
    } else {
        nodes
            .iter()
            .map(|n| (n.community.clone(), trim_space(&n.community_name)))
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| (k, v.to_string()))
            .collect()
    };
    let lang = if o.lang.is_empty() || o.lang.eq_ignore_ascii_case("auto") {
        let chinese = labels
            .values()
            .chain(nodes.iter().take(200).map(|n| &n.label))
            .chain(nodes.iter().take(100).map(|n| &n.source_file))
            .any(|s| s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)));
        if chinese { "zh-CN" } else { "en" }
    } else {
        &o.lang
    };
    let sections = match &o.sections {
        Some(path) => load_sections(path)?,
        None => derive_sections(&nodes, &labels, lang, o.max_sections),
    };
    let sections = normalize_sections(sections, lang);
    if sections.len() <= 1 {
        return Err(Error::Other("no sections defined".to_string()));
    }
    let report = o.report.clone().map_or_else(
        || json_path.with_file_name("GRAPH_REPORT.md"),
        PathBuf::from,
    );
    let report = fs::read(report).map_or_else(|_| String::new(), |b| go_lossy(&b));

    let project = text(&graph, "project_name").unwrap_or_else(|| project_name(json_path));
    let commit: String = first(&top, &["built_at_commit", "commit"])
        .or_else(|| first(&graph, &["built_at_commit", "commit"]))
        .unwrap_or_else(|| "unknown".to_string())
        .chars()
        .take(7)
        .collect();
    let community_count = nodes
        .iter()
        .map(|n| n.community.as_str())
        .collect::<HashSet<_>>()
        .len();
    let page = Page::new(lang, &sections, &nodes, &edges);

    let zh = lang.starts_with("zh");
    let title = if zh {
        format!("{project} — 完整调用流程与架构文档")
    } else {
        format!("{project} — Complete Call Flow & Architecture Documentation")
    };
    let subtitle = if zh {
        format!(
            "由 graphify 知识图谱生成：{} 个节点、{} 条边、{community_count} 个社区。Commit: {commit}",
            nodes.len(),
            edges.len()
        )
    } else {
        format!(
            "Generated from graphify knowledge graph: {} nodes, {} edges, {community_count} communities. Commit: {commit}",
            nodes.len(),
            edges.len()
        )
    };
    let nav: Vec<String> = sections
        .iter()
        .map(|s| format!("    <a href=\"#{}\">{}</a>", s.id, escape(&s.name)))
        .collect();
    let mut body = vec![
        format!(
            "<h1>{}</h1>\n<p class=\"subtitle\">{}</p>\n\n<div class=\"nav\">\n{}\n</div>\n",
            escape(&title),
            escape(&subtitle),
            nav.join("\n")
        ),
        format!(
            "<h2 id=\"overview\">1. {}</h2>\n\n<div class=\"mermaid\">\n\n{}\n</div>\n",
            escape(&sections[0].name),
            page.overview_graph(o.diagram_scale)
        ),
        page.overview_cards(),
        highlights(&report, lang),
        "<hr>".to_string(),
    ];
    let headers = [
        pick(lang, "节点", "Node"),
        pick(lang, "类型", "Type"),
        pick(lang, "调用方", "Caller"),
        pick(lang, "被调用/依赖", "Callees"),
        pick(lang, "说明", "Description"),
    ];
    for (i, (s, members, inside)) in page.sections.iter().enumerate() {
        body.push(format!(
            "<h2 id=\"{}\">{}. {}</h2>\n{}\n\n<div class=\"mermaid\">\n{}\n</div>\n\n<h3>{}</h3>\n<table class=\"call-table\">\n<tr>\n  <th style=\"width:5%\">#</th>\n  <th style=\"width:28%\">{}</th>\n  <th style=\"width:10%\">{}</th>\n  <th style=\"width:17%\">{}</th>\n  <th style=\"width:20%\">{}</th>\n  <th style=\"width:20%\">{}</th>\n</tr>\n{}\n</table>\n\n{}\n<hr>\n",
            s.id,
            i + 2,
            escape(&s.name),
            page.intro(s, members, inside.len()),
            page.flowchart(s, members, inside, o),
            pick(lang, "调用明细", "Call Details"),
            headers[0],
            headers[1],
            headers[2],
            headers[3],
            headers[4],
            page.call_rows(members),
            page.cards(members, inside)
        ));
    }
    if !hyperedges.is_empty() {
        body.push(hyperedge_cards(&hyperedges));
    }
    let confidence = |c: &str| edges.iter().filter(|e| e.confidence == c).count();
    body.push(format!(
        "<h2 id=\"stats\">Project Statistics</h2>\n\n<div class=\"grid\">\n  <div class=\"card\">\n    <h4>Graph</h4>\n    <table style=\"width:100%;font-size:0.85rem;\">\n      <tr><td>Nodes</td><td>{}</td></tr>\n      <tr><td>Edges</td><td>{}</td></tr>\n      <tr><td>Hyperedges</td><td>{}</td></tr>\n      <tr><td>Communities</td><td>{community_count}</td></tr>\n      <tr><td>Documented Sections</td><td>{}</td></tr>\n    </table>\n  </div>\n  <div class=\"card\">\n    <h4>Edge Confidence</h4>\n    <table style=\"width:100%;font-size:0.85rem;\">\n      <tr><td>EXTRACTED</td><td>{}</td></tr>\n      <tr><td>INFERRED</td><td>{}</td></tr>\n      <tr><td>AMBIGUOUS</td><td>{}</td></tr>\n    </table>\n  </div>\n</div>\n",
        nodes.len(),
        edges.len(),
        hyperedges.len(),
        page.sections.len(),
        confidence("EXTRACTED"),
        confidence("INFERRED"),
        confidence("AMBIGUOUS")
    ));
    body.push(format!(
        "<div style=\"text-align:center; padding:40px 0; color: var(--muted); font-size:0.9rem;\">\n  <p>{} — Architecture Documentation</p>\n  <p>Generated: {} · graphify callflow-html</p>\n</div>\n",
        escape(&project),
        now_utc()
    ));
    body.retain(|part| !part.is_empty());

    let slots = [
        ("lang", escape(lang)),
        ("title", escape(&title)),
        ("body", body.join("\n")),
    ];
    // One pass over the template: a label holding `@@body@@` stays a label.
    let mut out = String::new();
    for (i, part) in CALLFLOW_PAGE.split("@@").enumerate() {
        if i % 2 == 0 {
            out.push_str(part);
        } else if let Some((_, v)) = slots.iter().find(|(k, _)| *k == part) {
            out.push_str(v);
        }
    }

    let path = match &o.output {
        Some(p) => PathBuf::from(p),
        None => {
            let words: Vec<&str> = project
                .split(|c: char| !(c.is_ascii_alphanumeric() || "._-".contains(c)))
                .filter(|w| !w.is_empty())
                .collect();
            let stem = words.join("-");
            let stem = match stem.trim_matches(['-', '.', '_']) {
                "" => "project",
                s => s,
            };
            out_dir.join(format!("{stem}-callflow.html"))
        }
    };
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir).map_err(|e| path_err("mkdir", dir, &e))?;
    }
    // A linked page is replaced, not written through.
    write_file_atomic(&path, out.as_bytes(), 0o644).map_err(|e| Error::Other(e.to_string()))?;
    Ok(Callflow {
        path,
        nodes: nodes.len(),
        edges: edges.len(),
        sections: sections.len(),
        headings: out.matches("<h2 id=").count(),
        diagrams: out.matches("<div class=\"mermaid\">").count(),
        tables: out.matches("<table class=\"call-table\">").count(),
    })
}
