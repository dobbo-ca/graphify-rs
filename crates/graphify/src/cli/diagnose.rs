//! `diagnose multigraph` (upstream `diagnostics.py`) and `benchmark` (upstream `benchmark.py`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use gostd::json::{self, Value};
use gostd::regexp::Regexp;
use gostd::strings::trim_space;
use gostd::unicode::is_space;

use super::main::{default_graph_path, strs};
use super::{Error, Out, msg, path_error};
use crate::model::{Edge, Extraction, Node, conf, file_of, rel};
use crate::query::{self, py_repr};
use crate::reflect::py_float;

type Object = BTreeMap<String, Value>;

/// Starts the string that stands for a JSON number in a decoded input.
const NUMBER: char = '\0';

/// With `mark`, `raw` with each number as a [`NUMBER`] string of its Python `repr`: an `f64`
/// would merge `1` with `1.0`, and two integers above 2^53. `NaN` and `±Infinity`, which
/// Python reads, are numbers too. Without `mark`, each of those three is `null`, so that
/// `json::valid` says what Python accepts.
fn mark_numbers(raw: &[u8], mark: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let (mut i, mut in_string) = (0, false);
    while i < raw.len() {
        let c = raw[i];
        if in_string {
            out.push(c);
            if c == b'\\' {
                i += 1;
                out.extend(raw.get(i));
            }
            in_string = c != b'"';
        } else if let Some((lit, repr)) =
            [("NaN", "nan"), ("Infinity", "inf"), ("-Infinity", "-inf")]
                .into_iter()
                .find(|(lit, _)| raw[i..].starts_with(lit.as_bytes()))
        {
            match mark {
                true => out.extend_from_slice(format!("\"\\u0000{repr}\"").as_bytes()),
                false => out.extend_from_slice(b"null"),
            }
            i += lit.len();
            continue;
        } else if mark && (c == b'-' || c.is_ascii_digit()) {
            let len = raw[i..]
                .iter()
                .take_while(|b| matches!(b, b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E'))
                .count();
            let lit = std::str::from_utf8(&raw[i..i + len]).unwrap_or_default();
            let repr = match lit.parse::<f64>() {
                Ok(f) if lit.contains(['.', 'e', 'E']) => match f.is_finite() {
                    true => py_float(f),
                    false => f.to_string(),
                },
                _ if lit == "-0" => "0".to_string(),
                _ => lit.to_string(),
            };
            out.extend_from_slice(format!("\"\\u0000{repr}\"").as_bytes());
            i += len;
            continue;
        } else {
            out.push(c);
            in_string = c == b'"';
        }
        i += 1;
    }
    out
}

/// Upstream `_safe_text`.
fn text(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.strip_prefix(NUMBER).unwrap_or(s).to_string(),
        Some(Value::Bool(b)) => py_bool(*b).to_string(),
        Some(v) => dumps(v, ", ", ": "),
    }
}

/// Python `json.dumps(v, sort_keys=True, ensure_ascii=False, separators=(item, key))`.
fn dumps(v: &Value, item: &str, key: &str) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(), // none left after `mark_numbers`
        Value::String(s) => match s.strip_prefix(NUMBER) {
            // Python `json.dumps` spells the three constants this way.
            Some("nan") => "NaN".to_string(),
            Some("inf") => "Infinity".to_string(),
            Some("-inf") => "-Infinity".to_string(),
            Some(n) => n.to_string(),
            None => quoted(s, false),
        },
        Value::Array(a) => {
            let items: Vec<String> = a.iter().map(|v| dumps(v, item, key)).collect();
            format!("[{}]", items.join(item))
        }
        Value::Object(m) => {
            let items: Vec<String> = m
                .iter()
                .map(|(k, v)| format!("{}{key}{}", quoted(k, false), dumps(v, item, key)))
                .collect();
            format!("{{{}}}", items.join(item))
        }
    }
}

fn py_bool(b: bool) -> &'static str {
    if b { "True" } else { "False" }
}

/// Python `str(Path(path))`.
fn py_path(path: &str) -> String {
    let p: PathBuf = Path::new(path)
        .components()
        .filter(|c| *c != Component::CurDir)
        .collect();
    match p.to_str() {
        Some("") | None => ".".to_string(),
        Some(p) => p.to_string(),
    }
}

/// One object edge, endpoints and attributes as text.
struct Canonical {
    source: String,
    target: String,
    relation: String,
    confidence: String,
    source_file: String,
    source_location: String,
    context: String,
}

fn canonical(e: &Object) -> Canonical {
    let end = |k: &str, alias: &str| text(e.get(k).or_else(|| e.get(alias)));
    Canonical {
        source: end("source", "from"),
        target: end("target", "to"),
        relation: text(e.get("relation")),
        confidence: text(e.get("confidence")),
        source_file: text(e.get("source_file")),
        source_location: text(e.get("source_location")),
        context: text(e.get("context")),
    }
}

/// Upstream `_exact_signature`: the edge with `from`/`to` folded, keys sorted.
fn signature(e: &Value) -> String {
    let Value::Object(m) = e else {
        return "<non-object>".to_string();
    };
    let mut m = m.clone();
    for (alias, key) in [("from", "source"), ("to", "target")] {
        if let Some(v) = m.remove(alias) {
            m.entry(key.to_string()).or_insert(v);
        }
    }
    dumps(&Value::Object(m), ",", ":")
}

/// Endpoint pairs with their edges, in first-seen order (Python `Counter`).
#[derive(Default)]
struct Pairs<'a> {
    at: HashMap<(&'a str, &'a str), usize>,
    groups: Vec<Vec<&'a Canonical>>,
}

impl<'a> Pairs<'a> {
    fn add(&mut self, key: (&'a str, &'a str), e: &'a Canonical) {
        let i = *self.at.entry(key).or_insert(self.groups.len());
        if i == self.groups.len() {
            self.groups.push(Vec::new());
        }
        self.groups[i].push(e);
    }

    fn extra(&self) -> usize {
        self.groups.iter().map(|g| g.len() - 1).sum()
    }

    /// Upstream `_variant_group_count` with `relation_sensitive`: groups where one relation has
    /// two or more values of `field`.
    fn variants(&self, field: fn(&Canonical) -> &str) -> usize {
        self.groups
            .iter()
            .filter(|g| {
                let mut first = HashMap::new();
                g.iter()
                    .any(|e| *first.entry(&e.relation).or_insert(field(e)) != field(e))
            })
            .count()
    }
}

/// The edges a build of this input keeps: `(nodes, links)`.
fn post_build(nodes: &[Value], edges: &[Value]) -> (usize, usize) {
    // no labels: the counts do not need them, and relabelling is quadratic in the path length
    let mut ext = Extraction::default();
    for n in nodes {
        let Value::Object(n) = n else { continue };
        if matches!(n.get("id"), None | Some(Value::Null)) {
            continue;
        }
        ext.nodes.push(Node {
            id: text(n.get("id")).into(),
            source_file: text(n.get("source_file")).into(),
            ..Node::default()
        });
    }
    for e in edges {
        let Value::Object(e) = e else { continue };
        let e = canonical(e);
        ext.edges.push(Edge {
            relation: rel(&e.relation),
            confidence: conf(&e.confidence),
            source_file: file_of(&e.source_file),
            source: e.source.into(),
            target: e.target.into(),
            ..Edge::default()
        });
    }
    let g = crate::graph::build(ext);
    (g.num_nodes(), g.num_edges())
}

/// A `seen_*` set of an extractor source file.
struct Site {
    line: usize,
    name: String,
    arity: usize,
    sample: String,
}

/// Upstream `scan_producer_suppression_sites`: the sites of `path`, or `None` when it is not there.
fn suppression_sites(path: &str) -> Result<Option<Vec<Site>>, Error> {
    if !Path::new(path).exists() {
        return Ok(None);
    }
    let src = std::fs::read_to_string(path).map_err(|e| path_error("open", Path::new(path), &e))?;
    let decl = Regexp::compile(r"^(seen_[A-Za-z0-9_]+)(.*)$").map_err(msg)?;
    let tuple = Regexp::compile(r"set\[tuple\[([^\]]+)\]\]").map_err(msg)?;
    Ok(Some(
        // Python `str.splitlines`
        src.replace("\r\n", "\n")
            .split([
                '\n', '\r', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}',
                '\u{2029}',
            ])
            .enumerate()
            .filter_map(|(i, line)| {
                // trimmed here: Python's `\s` is Unicode, this engine's is ASCII
                let m = decl.find_string_submatch(line.trim_start_matches(is_space))?;
                let rest = m.get(2).copied().flatten().unwrap_or_default();
                if !rest.trim_start_matches(is_space).starts_with([':', '=']) {
                    return None;
                }
                let name = (*m.get(1)?)?.to_string();
                let arity = tuple.find_string_submatch(line).map_or(0, |m| {
                    let inside = trim_space(m.get(1).copied().flatten().unwrap_or_default());
                    usize::from(!inside.is_empty()) + inside.matches(',').count()
                });
                Some(Site {
                    line: i + 1,
                    name,
                    arity,
                    sample: trim_space(line).chars().take(120).collect(),
                })
            })
            .collect(),
    ))
}

/// Python `json.dumps` of a str.
pub(super) fn quoted(s: &str, ensure_ascii: bool) -> String {
    let mut out = String::from('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(c),
            c if !ensure_ascii && c >= ' ' => out.push(c),
            c => {
                for u in c.encode_utf16(&mut [0; 2]) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
        }
    }
    out.push('"');
    out
}

/// Python `json.dumps(indent=2)` layout of rendered `items` between `open` and `close`.
fn block(open: char, items: Vec<String>, close: char) -> String {
    if items.is_empty() {
        return format!("{open}{close}");
    }
    let body = items.join(",\n").replace('\n', "\n  ");
    format!("{open}\n  {body}\n{close}")
}

fn object(fields: &[(&str, String)]) -> String {
    let items = fields
        .iter()
        .map(|(k, v)| format!("{}: {v}", quoted(k, true)));
    block('{', items.collect(), '}')
}

fn array(items: impl Iterator<Item = String>) -> String {
    block('[', items.collect(), ']')
}

fn list(v: Option<&Value>) -> &[Value] {
    match v {
        Some(Value::Array(a)) => a,
        _ => &[],
    }
}

const DIAGNOSE_USAGE: &str = "usage: graphify diagnose multigraph [--graph path] [--json] [--max-examples N] [--directed] [--undirected] [--extract-path path]";

/// Upstream `diagnose multigraph`: same-endpoint edge collapse risk of a graph or extraction JSON.
/// Read-only.
pub fn cmd_diagnose(args: &[OsString], stdout: Out<'_>) -> Result<(), Error> {
    let args = strs(args);
    if args.first().map(String::as_str) != Some("multigraph") {
        return Err(Error::Msg(DIAGNOSE_USAGE.to_string()));
    }
    let mut graph_path = default_graph_path();
    let mut max_examples = 5usize;
    let mut directed = None;
    let mut as_json = false;
    let mut extract_path = None;
    let mut rest = args[1..].iter();
    while let Some(a) = rest.next() {
        let mut value = |what: &str| {
            rest.next()
                .ok_or_else(|| Error::Msg(format!("{a} requires {what}")))
        };
        match a.as_str() {
            _ if a.starts_with("--graph=") => graph_path = a["--graph=".len()..].to_string(),
            "--graph" => graph_path = value("a path")?.clone(),
            "--extract-path" => extract_path = Some(value("a path")?.clone()),
            "--json" => as_json = true,
            "--max-examples" => {
                let n: i64 = value("an integer")?
                    .parse()
                    .map_err(|_| Error::Msg(format!("{a} requires an integer")))?;
                max_examples =
                    usize::try_from(n).map_err(|_| Error::Msg(format!("{a} must be >= 0")))?;
            }
            "--directed" | "--undirected" => {
                let on = a == "--directed";
                if directed.is_some_and(|d| d != on) {
                    return Err(Error::Msg(
                        "--directed and --undirected are mutually exclusive".to_string(),
                    ));
                }
                directed = Some(on);
            }
            _ => return Err(Error::Msg(format!("unknown diagnose option {a}"))),
        }
    }

    let graph_path = py_path(&graph_path);
    let path = Path::new(&graph_path);
    crate::security::check_graph_file_size(path).map_err(msg)?;
    let raw = std::fs::read(path).map_err(|e| path_error("open", path, &e))?;
    let raw = if json::valid(&mark_numbers(&raw, false)) {
        mark_numbers(&raw, true)
    } else {
        raw
    };
    let mut data = Value::Null;
    json::unmarshal_into(&raw, &mut data).map_err(|e| {
        Error::Msg(format!(
            "Cannot parse {graph_path}: {e}. The file may be corrupted — re-run 'graphify extract'."
        ))
    })?;
    let Value::Object(data) = &data else {
        return Err(Error::Msg(
            "diagnostic input must be a JSON object".to_string(),
        ));
    };
    let directed = directed.unwrap_or(match data.get("directed") {
        Some(Value::Bool(b)) => *b,
        _ => true,
    });

    let nodes = list(data.get("nodes"));
    let edges = match data.get("edges") {
        None | Some(Value::Null) => list(data.get("links")),
        v => list(v),
    };

    let (mut ids, mut unverified) = (HashSet::new(), 0);
    for n in nodes {
        let Value::Object(n) = n else { continue };
        if !matches!(n.get("id"), None | Some(Value::Null)) {
            ids.insert(text(n.get("id")));
        }
        if matches!(n.get("verification"), Some(Value::String(s)) if s == "unverified") {
            unverified += 1;
        }
    }

    let canon: Vec<Canonical> = edges
        .iter()
        .filter_map(|e| match e {
            Value::Object(m) => Some(canonical(m)),
            _ => None,
        })
        .collect();
    let (mut missing, mut dangling, mut external, mut loops, mut valid) = (0, 0, 0, 0, 0);
    let (mut forward, mut unordered) = (Pairs::default(), Pairs::default());
    for e in &canon {
        let (s, t) = (e.source.as_str(), e.target.as_str());
        if s.is_empty() || t.is_empty() {
            missing += 1;
        } else if !ids.contains(s) || !ids.contains(t) {
            if ids.contains(s) && t.starts_with("ref_") {
                external += 1;
            } else {
                dangling += 1;
            }
        } else {
            loops += usize::from(s == t);
            valid += 1;
            forward.add((s, t), e);
            unordered.add(if s <= t { (s, t) } else { (t, s) }, e);
        }
    }
    let exact = edges.len() - edges.iter().map(signature).collect::<HashSet<_>>().len();
    let relation_variants = forward
        .groups
        .iter()
        .filter(|g| g.iter().any(|e| e.relation != g[0].relation))
        .count();

    let mut collapsed: Vec<&Vec<&Canonical>> =
        forward.groups.iter().filter(|g| g.len() > 1).collect();
    let same_endpoint_groups = collapsed.len();
    collapsed.sort_by_key(|g| std::cmp::Reverse(g.len())); // stable, as `most_common`
    collapsed.truncate(max_examples);
    let distinct = |g: &[&Canonical], field: fn(&Canonical) -> &str| -> Vec<String> {
        let set: BTreeSet<&str> = g.iter().map(|e| field(e)).collect();
        set.into_iter().map(String::from).collect()
    };

    let (built_nodes, built_edges) = post_build(nodes, edges);
    let extract_path = extract_path.map(|p| py_path(&p));
    let sites = match &extract_path {
        Some(p) => suppression_sites(p)?,
        None => Some(Vec::new()), // D-491: no extractor source ships with the binary
    };
    let suppression_error = if sites.is_none() {
        "file not found"
    } else {
        ""
    };
    let sites = sites.unwrap_or_default();
    let suppression_path = extract_path.unwrap_or_default();

    let counts = [
        ("node_count", ids.len()),
        ("unverified_node_count", unverified),
        ("raw_edge_count", edges.len()),
        ("non_object_edges", edges.len() - canon.len()),
        ("missing_endpoint_edges", missing),
        ("dangling_endpoint_edges", dangling),
        ("external_reference_edges", external),
        ("self_loop_edges", loops),
        ("valid_candidate_edges", valid),
        ("exact_duplicate_edges", exact),
        ("directed_unique_endpoint_pairs", forward.groups.len()),
        ("directed_same_endpoint_collapsed_edges", forward.extra()),
        ("undirected_unique_endpoint_pairs", unordered.groups.len()),
        (
            "undirected_same_endpoint_collapsed_edges",
            unordered.extra(),
        ),
        ("same_endpoint_group_count", same_endpoint_groups),
        ("relation_variant_groups", relation_variants),
        (
            "source_file_variant_groups",
            forward.variants(|e| &e.source_file),
        ),
        (
            "source_location_variant_groups",
            forward.variants(|e| &e.source_location),
        ),
        ("context_variant_groups", forward.variants(|e| &e.context)),
    ];

    if as_json {
        let strings = |v: Vec<String>| array(v.iter().map(|s| quoted(s, true)));
        let mut summary: Vec<(&str, String)> =
            counts.iter().map(|(k, v)| (*k, v.to_string())).collect();
        summary.extend([
            ("post_build_graph_type", quoted("Graph", true)),
            ("post_build_node_count", built_nodes.to_string()),
            ("post_build_edge_count", built_edges.to_string()),
            ("post_build_error", quoted("", true)),
            ("input_path", quoted(&graph_path, true)),
            ("effective_directed", directed.to_string()),
        ]);
        let examples = array(collapsed.iter().map(|g| {
            object(&[
                ("source", quoted(&g[0].source, true)),
                ("target", quoted(&g[0].target, true)),
                ("edge_count", g.len().to_string()),
                ("relations", strings(distinct(g, |e| &e.relation))),
                ("source_files", strings(distinct(g, |e| &e.source_file))),
                (
                    "source_locations",
                    strings(distinct(g, |e| &e.source_location)),
                ),
                ("contexts", strings(distinct(g, |e| &e.context))),
            ])
        }));
        let suppression = object(&[
            ("path", quoted(&suppression_path, true)),
            ("total_sites", sites.len().to_string()),
            (
                "sites",
                array(sites.iter().map(|s| {
                    object(&[
                        ("line", s.line.to_string()),
                        ("name", quoted(&s.name, true)),
                        ("tuple_arity", s.arity.to_string()),
                        ("sample", quoted(&s.sample, true)),
                    ])
                })),
            ),
            ("error", quoted(suppression_error, true)),
        ]);
        let notes = [
            "Diagnostics are read-only.",
            "A normal graph.json is already post-build and cannot recover raw producer edges.",
            "Producer suppression sites are heuristic source-code evidence.",
        ];
        return w!(
            stdout,
            "{}\n",
            object(&[
                ("schema_version", "1".to_string()),
                ("summary", object(&summary)),
                ("examples", examples),
                ("producer_suppression", suppression),
                ("notes", array(notes.iter().map(|s| quoted(s, true)))),
            ])
        );
    }

    w!(
        stdout,
        "[graphify] MultiDiGraph edge-collapse diagnostic\ninput: {graph_path}\ninput_stage: provided JSON (normal graph.json is post-build)\neffective_directed: {}\n",
        py_bool(directed)
    )?;
    let mut report = counts.to_vec();
    // upstream's text report has this one right after `raw_edges`
    let valid_row = report.remove(8);
    report.insert(3, valid_row);
    for (k, v) in report {
        let k = match k {
            "node_count" => "nodes",
            "unverified_node_count" => "unverified_code_nodes",
            "raw_edge_count" => "raw_edges",
            "non_object_edges" => continue, // not in upstream's text report
            k => k,
        };
        w!(stdout, "{k}: {v}\n")?;
    }
    w!(
        stdout,
        "post_build_graph_type: Graph\npost_build_edges: {built_edges}\nproducer_suppression_sites: {}\n",
        sites.len()
    )?;
    if !suppression_error.is_empty() {
        w!(stdout, "producer_suppression_error: {suppression_error}\n")?;
    }
    if !sites.is_empty() {
        w!(stdout, "producer_suppression_examples:\n")?;
        for s in sites.iter().take(8) {
            let arity = match s.arity {
                0 => "unknown".to_string(),
                n => n.to_string(),
            };
            w!(stdout, "  - L{} {} arity={arity}\n", s.line, s.name)?;
        }
    }
    if !collapsed.is_empty() {
        w!(stdout, "examples:\n")?;
        let list = |v: Vec<String>| {
            let items: Vec<String> = v.iter().map(|s| py_repr(s)).collect();
            format!("[{}]", items.join(", "))
        };
        // ids come from an untrusted graph.json and go to a terminal
        let shown = |s: &str| s.replace(char::is_control, "");
        for g in &collapsed {
            w!(
                stdout,
                "  - {} -> {} edges={} relations={} locations={} contexts={}\n",
                shown(&g[0].source),
                shown(&g[0].target),
                g.len(),
                list(distinct(g, |e| &e.relation)),
                list(distinct(g, |e| &e.source_location)),
                list(distinct(g, |e| &e.context))
            )?;
        }
    }
    w!(
        stdout,
        "note: normal graph.json is post-build; raw producer loss must be measured earlier.\n"
    )
}

const SAMPLE_QUESTIONS: [&str; 5] = [
    "how does authentication work",
    "what is the main entry point",
    "how are errors handled",
    "what connects the data layer to the api",
    "what are the core abstractions",
];

/// Python `{:,}`.
fn commas(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Upstream `benchmark [graph.json]`: corpus tokens against the tokens of the answers
/// `query_graph` gives (BFS, depth 3, 2000-token budget) to the sample questions.
pub fn cmd_benchmark(args: &[OsString], stdout: Out<'_>) -> Result<(), Error> {
    let graph_path = strs(args)
        .into_iter()
        .next()
        .unwrap_or_else(default_graph_path);
    let g = query::load(Path::new(&graph_path)).map_err(msg)?;
    // networkx counts the endpoints of dangling links as nodes
    let node_count = (g.nodes.iter().map(|n| &n.id))
        .chain(g.links.iter().flat_map(|l| [&l.source, &l.target]))
        .collect::<HashSet<_>>()
        .len();
    let mut detect = Value::Null;
    let words = std::fs::read(".graphify_detect.json")
        .ok()
        .filter(|raw| json::unmarshal_into(raw, &mut detect).is_ok())
        .and_then(|_| match &detect {
            Value::Object(m) => match m.get("total_words") {
                Some(Value::Number(n)) => Some(*n as usize),
                _ => None,
            },
            _ => None,
        })
        // Rough estimate: each node label is ~3 words, plus source context.
        .unwrap_or(node_count * 50);
    let corpus_tokens = words.saturating_mul(100) / 75;

    let per_question: Vec<(&str, usize)> = SAMPLE_QUESTIONS
        .iter()
        .filter_map(|q| {
            let answer = query::ask(&g, q, false, 3, 2000, &[]);
            (answer != "No matching nodes found.")
                .then(|| (*q, (answer.chars().count() / 4).max(1)))
        })
        .collect();
    if per_question.is_empty() {
        return w!(
            stdout,
            "Benchmark error: No matching nodes found for sample questions. Build the graph first.\n"
        );
    }
    let avg = per_question.iter().map(|(_, t)| t).sum::<usize>() / per_question.len();
    let times = |t: usize| format!("{:.1}", corpus_tokens as f64 / t as f64);
    w!(
        stdout,
        "\ngraphify token reduction benchmark\n{}\n  Corpus:          {} words → ~{} tokens (naive)\n  Graph:           {} nodes, {} edges\n  Avg query cost:  ~{} tokens\n  Reduction:       {}x fewer tokens per query\n\n  Per question:\n",
        "─".repeat(50),
        commas(words),
        commas(corpus_tokens),
        commas(node_count),
        commas(g.links.len()),
        commas(avg),
        times(avg)
    )?;
    for (q, t) in per_question {
        w!(stdout, "    [{}x] {q}\n", times(t))?;
    }
    w!(stdout, "\n")
}
