//! Port of `export.go`: graph.json, the shrink guard and `norm_label`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs::{self, DirBuilder};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use gostd::json::{Error as JsonError, RawMessage, Value, marshal, marshal_indent, unmarshal};
use gostd::strings::{bytes_trim_space, to_lower};
use gostd::unicode::{self, MN};
use gostd::xtext::norm::nfkd;

use super::cypher::py_str;
use super::oldnodes::{OldNode, old_nodes};
use crate::cluster::{label_communities_by_hub, node_community};
use crate::detect;
use crate::detect::doc_node_ids;
use crate::fsutil::{write_atomic_then, write_file_atomic};
use crate::idutil::{make_id, salt_id};
use crate::model::{Edge, Graph, Loc, Node, Text, append_json_float, append_json_string};
use crate::query::Context;
use crate::security::sanitize_label;

/// Go `ErrGraphShrink`: `to_json` would replace a larger graph.json with a smaller one.
pub const ERR_GRAPH_SHRINK: &str = "refusing to overwrite graph.json with a smaller graph";

/// Go `ErrGraphUnverifiable`: the existing graph.json cannot be parsed to compare sizes.
pub const ERR_GRAPH_UNVERIFIABLE: &str = "refusing to overwrite unparseable graph.json";

/// The errors of this module. `Display` is Go's text byte for byte (plan R6); the two guard
/// errors hold the whole wrapped message, which starts with their sentinel text.
#[derive(Debug)]
pub enum Error {
    /// Go `fmt.Errorf("%w: ...", ErrGraphShrink, ...)`.
    GraphShrink(String),
    /// Go `fmt.Errorf("%w %s to verify ...", ErrGraphUnverifiable, ...)`.
    GraphUnverifiable(String),
    Io(io::Error),
    Json(JsonError),
    /// Any other Go `errors.New` or `fmt.Errorf` text (`export.go:137`, `okf.go:278`).
    Other(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::GraphShrink(s) | Error::GraphUnverifiable(s) | Error::Other(s) => f.write_str(s),
            Error::Io(e) => write!(f, "{e}"),
            Error::Json(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Error {
        Error::Io(e)
    }
}

/// Go's `*os.PathError` text for a failed `op` on `path` (plan hazard "Go I/O error text").
pub(super) fn path_err(op: &str, path: &Path, e: &io::Error) -> Error {
    Error::Other(crate::goerr::path_error(op, path, e).to_string())
}

/// Writes an export file through a rename, so that a symbolic link at `path` (a repository can
/// commit one in `graphify-out`) is replaced and its target is not written (#728, D-450; Go uses
/// `os.WriteFile`, which follows it).
pub(super) fn write_file(path: &Path, data: &[u8]) -> Result<(), Error> {
    write_file_atomic(path, data, 0o644).map_err(|e| Error::Other(e.to_string()))
}

/// Go `os.MkdirAll(path, 0o755)` (os/path.go): an existing non-directory is ENOTDIR on `path`;
/// otherwise the parent is made first, so an error names the component that failed, as Go's do.
/// The recursion is one level per path component, not per input byte.
pub(super) fn mkdir_all(path: &Path) -> Result<(), Error> {
    use std::os::unix::ffi::OsStrExt;
    if let Ok(m) = fs::metadata(path) {
        if m.is_dir() {
            return Ok(());
        }
        return Err(path_err(
            "mkdir",
            path,
            &io::Error::from_raw_os_error(20), // ENOTDIR
        ));
    }
    // Slow path: make sure the parent exists, then make `path`.
    let b = path.as_os_str().as_bytes();
    let mut i = b.len();
    while i > 0 && b[i - 1] == b'/' {
        i -= 1; // skip trailing separators
    }
    let mut j = i;
    while j > 0 && b[j - 1] != b'/' {
        j -= 1; // scan back over the last element
    }
    if j > 1 {
        let parent = Path::new(std::ffi::OsStr::from_bytes(&b[..j - 1]));
        mkdir_all(parent)?;
    }
    if let Err(e) = DirBuilder::new().mode(0o755).create(path) {
        // Handle arguments like "foo/." by double-checking that the directory does not exist.
        if fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
            return Ok(());
        }
        return Err(path_err("mkdir", path, &e));
    }
    Ok(())
}

/// Go `jsonNode` (`export.go:43`).
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct JsonNode {
    pub(super) id: String,
    pub(super) label: String,
    pub(super) file_type: String,
    pub(super) source_file: String,
    pub(super) source_location: String,
    pub(super) community: Option<i64>,
    pub(super) community_name: String,
    pub(super) norm_label: String,
    pub(super) computed_name: String,
    pub(super) attributes: crate::model::Attributes,
}

gostd::json_fields!(decode JsonNode, "export.jsonNode", {
    id => "id",
    label => "label",
    file_type => "file_type",
    source_file => "source_file",
    source_location => "source_location" omitempty,
    community => "community",
    community_name => "community_name" omitempty,
    norm_label => "norm_label",
    computed_name => "computed_name" omitempty,
    attributes => "attributes" omitempty = crate::model::read_attributes,
});

/// Go `jsonLink` (`export.go:55`). `source_location` is the text of Go's `model.Loc`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct JsonLink {
    pub(super) source: String,
    pub(super) target: String,
    pub(super) relation: String,
    pub(super) confidence: String,
    /// Upstream's `context`; see [`link_context`].
    pub(super) context: Context,
    /// D-228: a type-only import (Go keeps it in memory only).
    pub(super) type_only: bool,
    pub(super) deferred: bool,
    pub(super) source_file: String,
    pub(super) source_location: Loc,
    pub(super) weight: f64,
    pub(super) confidence_score: f64,
}

gostd::json_fields!(decode JsonLink, "export.jsonLink", {
    source => "source",
    target => "target",
    relation => "relation",
    confidence => "confidence",
    context => "context" omitempty,
    type_only => "type_only" omitempty,
    deferred => "deferred" omitempty,
    source_file => "source_file" omitempty,
    source_location => "source_location" omitempty,
    weight => "weight" omitempty,
    confidence_score => "confidence_score",
});

/// Go `graphAttrs` (`export.go:70`).
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct GraphAttrs {
    pub(super) unclassified_files: i64,
    pub(super) unclassified_exts: BTreeMap<String, i64>,
}

gostd::json_fields!(decode GraphAttrs, "export.graphAttrs", {
    unclassified_files => "unclassified_files",
    unclassified_exts => "unclassified_extensions" omitempty,
});

/// Go `jsonGraph` (`export.go:75`). A Go nil slice is `None`, which encodes as `null`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct JsonGraph {
    pub(super) directed: bool,
    pub(super) multigraph: bool,
    pub(super) graph: GraphAttrs,
    pub(super) nodes: Option<Vec<JsonNode>>,
    pub(super) links: Option<Vec<JsonLink>>,
    /// The older name of `links`; `read_graph_json` parses it into an absent `links`.
    pub(super) edges: RawMessage,
    pub(super) hyperedges: Option<Vec<Value>>,
    pub(super) built_at_commit: String,
}

gostd::json_fields!(decode JsonGraph, "export.jsonGraph", {
    directed => "directed",
    multigraph => "multigraph",
    graph => "graph",
    nodes => "nodes",
    links => "links",
    edges => "edges" omitempty,
    hyperedges => "hyperedges",
    built_at_commit => "built_at_commit" omitempty,
});

#[derive(Default)]
struct StoredHyper {
    hyperedges: Value,
    graph: Value,
}

gostd::json_fields!(decode StoredHyper, "export.storedHyper", {
    hyperedges => "hyperedges",
    graph => "graph",
});

/// The bytes of graph.json that [`read_hyperedges`] looks at before it reads the whole file.
const HYPEREDGES_TAIL: u64 = 64 << 10;

/// The last `n` bytes of the file at `path`, all of it if it is shorter.
fn tail(path: &Path, n: u64) -> io::Result<Vec<u8>> {
    let mut f = fs::File::open(path)?;
    let at = f.metadata()?.len().saturating_sub(n);
    f.seek(SeekFrom::Start(at))?;
    let mut data = Vec::new();
    f.read_to_end(&mut data)?;
    Ok(data)
}

/// Upstream `build._load_existing_graph`: the hyperedges of the graph.json at `path`, at the top
/// level or under `graph`. None for a file that is absent or does not parse.
pub fn read_hyperedges(path: &Path) -> Vec<Value> {
    // An empty set, the usual case, needs no parse. The top-level key is near the end.
    let empty = |data: &[u8]| {
        [br#""hyperedges":[]"#.as_slice(), br#""hyperedges": []"#]
            .iter()
            .any(|w| data.windows(w.len()).rev().any(|x| x == *w))
    };
    // A match in the tail is one in the file, which then is not read in full (#764).
    if tail(path, HYPEREDGES_TAIL).is_ok_and(|t| empty(&t)) {
        return Vec::new();
    }
    let Ok(data) = fs::read(path) else {
        return Vec::new();
    };
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data);
    if empty(data) {
        return Vec::new();
    }
    let Ok(stored) = unmarshal::<StoredHyper>(data) else {
        return Vec::new();
    };
    let nested = match &stored.graph {
        Value::Object(g) => g.get("hyperedges"),
        _ => None,
    };
    match (&stored.hyperedges, nested) {
        (Value::Array(h), _) | (_, Some(Value::Array(h))) => h.clone(),
        _ => Vec::new(),
    }
}

/// A hyperedge's `source_file`, empty when it has none.
pub fn hyperedge_source(h: &Value) -> &str {
    match h {
        Value::Object(m) => match m.get("source_file") {
            Some(Value::String(s)) => s,
            _ => "",
        },
        _ => "",
    }
}

/// Go `confidenceScore` (`export.go:29`): a map, so an unknown confidence is 0.
fn confidence_score(confidence: &str) -> f64 {
    match confidence {
        "EXTRACTED" => 1.0,
        "INFERRED" => 0.5,
        "AMBIGUOUS" => 0.2,
        _ => 0.0,
    }
}

/// Go `jsonChunk` (`export.go:109`): nodes or links one worker encodes at a time.
pub(super) const JSON_CHUNK: usize = 512;

/// Go `envelopeSplit` (`export.go:114`): where the node and link arrays sit in the indented
/// envelope when both are nil.
const ENVELOPE_SPLIT: &[u8] = b"\n  \"nodes\": null,\n  \"links\": null,\n";

/// Go `ToJSON` (`export.go:94`). `workers` is the encoder fan-out (plan R5).
pub fn to_json(
    g: &Graph,
    c: &BTreeMap<i64, Vec<Text>>,
    path: &Path,
    built_at_commit: &str,
    force: bool,
    workers: usize,
    // Given the new file while `path` still holds the old one.
    before_replace: impl FnOnce(&Path),
) -> Result<(), Error> {
    if !force {
        guard_no_shrink(path, g.num_nodes())?;
    }

    // `write_atomic` carries `io::Error`: the export error of `write_json` waits here.
    let mut failed = None;
    let write = |w: &mut dyn Write| {
        let compact = !pretty_json();
        let res = write_json(w, g, c, built_at_commit, workers, JSON_CHUNK, compact);
        res.map_err(|e| match e {
            Error::Io(e) => e,
            e => {
                failed = Some(e);
                io::Error::other("write_json")
            }
        })
    };
    write_atomic_then(path, 0o644, write, before_replace)
        // fsutil's errors already carry Go's text for their step (open/write/chmod/rename/createtemp).
        .map_err(|e| failed.take().unwrap_or_else(|| Error::Other(e.to_string())))
}

/// `cluster-only` (D-462): writes `doc`, the decoded graph.json it read, with only `community` and
/// `community_name` of its nodes changed, so a field the model does not have is kept. Never over a
/// graph.json with more nodes than `g`.
pub fn write_communities(
    mut doc: Value,
    g: &Graph,
    communities: &BTreeMap<i64, Vec<Text>>,
    path: &Path,
    before_replace: impl FnOnce(&Path),
) -> Result<(), Error> {
    guard_no_shrink(path, g.num_nodes())?;
    let nc = node_community(communities);
    let names = label_communities_by_hub(g, communities);
    if let Value::Object(doc) = &mut doc
        && let Some(Value::Array(nodes)) = doc.get_mut("nodes")
    {
        for n in nodes {
            let Value::Object(n) = n else { continue };
            let community = match n.get("id") {
                // a numeric id of a foreign graph.json keeps its community (#911)
                Some(id) => nc.get(py_str(id).as_str()).copied(),
                None => None,
            };
            n.remove("community_name");
            if let Some(c) = community {
                n.insert("community_name".into(), Value::String(names[&c].clone()));
            }
            let community = community.map_or(Value::Null, |c| Value::Number(c as f64));
            n.insert("community".into(), community);
        }
    }
    let data = if pretty_json() {
        marshal_indent(&doc, "", "  ")
    } else {
        marshal(&doc)
    }
    .map_err(Error::Json)?;
    write_atomic_then(path, 0o644, |w| w.write_all(&data), before_replace)
        .map_err(|e| Error::Other(e.to_string()))
}

/// D-172: graph.json is written compact (upstream 0.9.126, separators `,` and `:`); the Go
/// indented form stays behind `GRAPHIFY_PRETTY_JSON=1` (1, true or yes, any case, spaces trimmed,
/// like `GRAPHIFY_FORCE`).
pub fn pretty_json() -> bool {
    std::env::var_os("GRAPHIFY_PRETTY_JSON").is_some_and(|v| v.to_str().is_some_and(pretty_flag))
}

pub(crate) fn pretty_flag(v: &str) -> bool {
    matches!(
        to_lower(gostd::strings::trim_space(v)).as_str(),
        "1" | "true" | "yes"
    )
}

/// Drops the whitespace outside strings from indented JSON. `in_str` and `esc` carry the state
/// from one part of a document to the next.
fn strip_whitespace(buf: &mut Vec<u8>, in_str: &mut bool, esc: &mut bool) {
    buf.retain(|&b| {
        if *in_str {
            if *esc {
                *esc = false;
            } else if b == b'\\' {
                *esc = true;
            } else if b == b'"' {
                *in_str = false;
            }
        } else if b == b'"' {
            *in_str = true;
        } else if matches!(b, b' ' | b'\n' | b'\t' | b'\r') {
            return false;
        }
        true
    });
}

/// Writes `part` of an indented document, which starts and ends outside a string, without its
/// whitespace if `compact`.
fn write_part(w: &mut dyn Write, part: &[u8], compact: bool) -> io::Result<()> {
    if !compact {
        return w.write_all(part);
    }
    let mut out = part.to_vec();
    strip_whitespace(&mut out, &mut false, &mut false);
    w.write_all(&out)
}

/// Go `writeJSON` (`export.go:119`): streams the document `marshal_indent(JsonGraph, "", "  ")`
/// would produce, with chunks of `chunk` records on `workers` threads. `compact` leaves out the
/// whitespace outside strings, each chunk on the thread that encodes it.
pub(super) fn write_json(
    w: &mut dyn Write,
    g: &Graph,
    communities: &BTreeMap<i64, Vec<Text>>,
    built_at_commit: &str,
    workers: usize,
    chunk: usize,
    compact: bool,
) -> Result<(), Error> {
    let nc = node_community(communities);
    let names = label_communities_by_hub(g, communities);
    let mut out = JsonGraph {
        hyperedges: Some(g.hyperedges.clone()),
        built_at_commit: built_at_commit.to_string(),
        ..JsonGraph::default()
    };
    for (ext, n) in &g.unclassified {
        out.graph.unclassified_exts.insert(ext.clone(), *n);
        out.graph.unclassified_files += *n;
    }
    let edges = g.edges();
    out.multigraph = has_parallel_links(edges);
    let env = marshal_indent(&out, "", "  ").map_err(Error::Json)?;
    let Some(at) = env
        .windows(ENVELOPE_SPLIT.len())
        .position(|win| win == ENVELOPE_SPLIT)
    else {
        return Err(Error::Other(
            "export: graph.json envelope has an unexpected shape".to_string(),
        ));
    };

    write_part(w, &env[..at], compact)?;
    write_part(w, b"\n  \"nodes\": ", compact)?;
    let ids = g.node_ids();
    let stubs = import_stubs(edges);
    write_chunks(w, ids.len(), workers, chunk, compact, &|b, i| {
        let n = g.node(&ids[i]).expect("node of node_ids");
        let mut jn = to_json_node(n, &nc);
        if let Some(c) = jn.community {
            jn.community_name.clone_from(&names[&c]);
        }
        // Upstream `_mint_external_stub`, derived again on every write as there.
        let stub =
            jn.source_file.is_empty() && jn.file_type == "concept" && stubs.contains(n.id.as_str());
        let partial = g.partial.get(&jn.source_file).filter(|_| {
            jn.file_type == "code" && crate::graph::is_file_node_label(&jn.label, &jn.source_file)
        });
        append_json_node(b, &jn, stub, partial)
    })?;
    write_part(w, b",\n  \"links\": ", compact)?;
    write_chunks(w, edges.len(), workers, chunk, compact, &|b, i| {
        let e = &edges[i];
        append_json_link(b, &to_json_link(e), e.predicates(), e.also_seen())
    })?;
    write_part(w, b",\n", compact)?;
    write_part(w, &env[at + ENVELOPE_SPLIT.len()..], compact)?;
    Ok(())
}

/// The targets of the relations upstream mints an external stub for (`_EXTERNAL_STUB_RELATIONS`).
fn import_stubs(edges: &[Edge]) -> std::collections::HashSet<&str> {
    edges
        .iter()
        .filter(|e| {
            matches!(
                e.relation.as_str(),
                "imports" | "imports_from" | "re_exports"
            )
        })
        .map(|e| e.target.as_str())
        .collect()
}

/// Upstream `build.has_parallel_links` for an undirected graph (graph.json always says
/// `directed: false`): two links share an unordered endpoint pair (D-116).
pub(super) fn has_parallel_links(edges: &[Edge]) -> bool {
    let mut seen = std::collections::HashSet::with_capacity(edges.len());
    edges.iter().any(|e| {
        let (a, b) = (e.source.as_str(), e.target.as_str());
        !seen.insert(if a <= b { (a, b) } else { (b, a) })
    })
}

/// The per-record encoder of [`write_chunks`]: appends record `i` to the buffer. `'a` lets it
/// borrow the caller's data (an alias's bare `dyn` would default to `'static`).
type ChunkEncoder<'a> = dyn Fn(&mut Vec<u8>, usize) -> Result<(), JsonError> + Sync + 'a;

/// Go `writeChunks` (`export.go:172`): writes the indented top-level array of `n` records. `enc`
/// appends record `i`, led by a comma, and runs on several threads, as does the stripping of a
/// `compact` chunk. One chunk of `chunk` records
/// per worker is encoded at a time, each into a buffer its worker keeps, and the batch is written
/// in order.
fn write_chunks(
    w: &mut dyn Write,
    n: usize,
    workers: usize,
    chunk: usize,
    compact: bool,
    enc: &ChunkEncoder<'_>,
) -> Result<(), Error> {
    if n == 0 {
        // D-663: an empty list, as upstream writes; Go writes its nil slice as `null`.
        w.write_all(b"[]")?;
        return Ok(());
    }
    let workers = workers.max(1);
    let mut datas: Vec<Vec<u8>> = vec![Vec::new(); workers];
    for i in (0..n).step_by(workers * chunk) {
        let results: Vec<Result<(), JsonError>> = std::thread::scope(|s| {
            let handles: Vec<_> = datas
                .iter_mut()
                .zip((i..n).step_by(chunk))
                .map(|(b, lo)| {
                    s.spawn(move || {
                        b.clear();
                        (lo..n.min(lo + chunk)).try_for_each(|j| enc(b, j))?;
                        if compact {
                            strip_whitespace(b, &mut false, &mut false);
                        }
                        Ok(())
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|p| std::panic::resume_unwind(p)))
                .collect()
        });
        for (c, r) in results.into_iter().enumerate() {
            r.map_err(Error::Json)?;
            if i == 0 && c == 0 {
                datas[c][0] = b'[';
            }
            w.write_all(&datas[c])?;
        }
    }
    write_part(w, b"\n  ]", compact)?;
    Ok(())
}

// The append functions below write what `marshal_indent` writes for one record of the nodes or
// links array; anything past the plain cases goes through gostd's json itself.
// `test_write_json_matches_marshal_indent` holds them to the whole-document encoder.

/// Go `appendJSONNode` (`export.go:217`). `stub` adds upstream's `type` and `external` of an
/// import stub (#789); no export reads them back, so [`JsonNode`] does not decode them.
/// `partial` is the file's entry in [`Graph::partial`].
fn append_json_node(
    b: &mut Vec<u8>,
    n: &JsonNode,
    stub: bool,
    partial: Option<&(u32, usize)>,
) -> Result<(), JsonError> {
    b.extend_from_slice(b",\n    {\n      \"id\": ");
    append_json_string(b, &n.id);
    b.extend_from_slice(b",\n      \"label\": ");
    append_json_string(b, &n.label);
    b.extend_from_slice(b",\n      \"file_type\": ");
    append_json_string(b, &n.file_type);
    if stub {
        b.extend_from_slice(b",\n      \"type\": \"external\",\n      \"external\": true");
    }
    b.extend_from_slice(b",\n      \"source_file\": ");
    append_json_string(b, &n.source_file);
    if !n.source_location.is_empty() {
        b.extend_from_slice(b",\n      \"source_location\": ");
        append_json_string(b, &n.source_location);
    }
    b.extend_from_slice(b",\n      \"community\": ");
    match n.community {
        None => b.extend_from_slice(b"null"),
        Some(c) => b.extend_from_slice(c.to_string().as_bytes()),
    }
    if !n.community_name.is_empty() {
        b.extend_from_slice(b",\n      \"community_name\": ");
        append_json_string(b, &n.community_name);
    }
    b.extend_from_slice(b",\n      \"norm_label\": ");
    append_json_string(b, &n.norm_label);
    if !n.computed_name.is_empty() {
        b.extend_from_slice(b",\n      \"computed_name\": ");
        append_json_string(b, &n.computed_name);
    }
    if !n.attributes.is_empty() {
        let q = marshal_indent(&n.attributes, "      ", "  ")?;
        b.extend_from_slice(b",\n      \"attributes\": ");
        b.extend_from_slice(&q);
    }
    if let Some((line, kept)) = partial {
        let p = format!(
            ",\n      \"partial_extraction\": {{\n        \"error_line\": {line},\n        \"symbols_extracted\": {kept}\n      }}"
        );
        b.extend_from_slice(p.as_bytes());
    }
    b.extend_from_slice(b"\n    }");
    Ok(())
}

/// Go `appendJSONLink` (`export.go:253`). `predicates` is [`Edge::predicates`] and `also_seen`
/// [`Edge::also_seen`]; no export reads them back, so [`JsonLink`] does not decode them.
fn append_json_link(
    b: &mut Vec<u8>,
    l: &JsonLink,
    predicates: &str,
    also_seen: &[Loc],
) -> Result<(), JsonError> {
    b.extend_from_slice(b",\n    {\n      \"source\": ");
    append_json_string(b, &l.source);
    b.extend_from_slice(b",\n      \"target\": ");
    append_json_string(b, &l.target);
    b.extend_from_slice(b",\n      \"relation\": ");
    append_json_string(b, &l.relation);
    b.extend_from_slice(b",\n      \"confidence\": ");
    append_json_string(b, &l.confidence);
    if !l.context.is_empty() {
        b.extend_from_slice(b",\n      \"context\": ");
        append_json_string(b, &l.context);
    }
    if !predicates.is_empty() {
        b.extend_from_slice(b",\n      \"declared_predicates\": [");
        let mut words = predicates.split(' ');
        let mut sep = "";
        while let (Some(p), Some(at)) = (words.next(), words.next()) {
            b.extend_from_slice(sep.as_bytes());
            b.extend_from_slice(b"\n        {\n          \"predicate\": ");
            append_json_string(b, p);
            b.extend_from_slice(b",\n          \"source_location\": ");
            append_json_string(b, at);
            b.extend_from_slice(b"\n        }");
            sep = ",";
        }
        b.extend_from_slice(b"\n      ]");
    }
    if !also_seen.is_empty() {
        b.extend_from_slice(b",\n      \"also_seen\": [");
        let mut sep = "";
        for at in also_seen {
            b.extend_from_slice(sep.as_bytes());
            b.extend_from_slice(b"\n        {\n          \"source_location\": ");
            at.append_json(b);
            b.extend_from_slice(b"\n        }");
            sep = ",";
        }
        b.extend_from_slice(b"\n      ]");
    }
    if l.type_only {
        b.extend_from_slice(b",\n      \"type_only\": true");
    }
    if l.deferred {
        b.extend_from_slice(b",\n      \"deferred\": true");
    }
    if !l.source_file.is_empty() {
        b.extend_from_slice(b",\n      \"source_file\": ");
        append_json_string(b, &l.source_file);
    }
    if l.source_location.0 != 0 {
        b.extend_from_slice(b",\n      \"source_location\": ");
        l.source_location.append_json(b);
    }
    if l.weight != 0.0 {
        b.extend_from_slice(b",\n      \"weight\": ");
        append_json_float(b, l.weight)?;
    }
    b.extend_from_slice(b",\n      \"confidence_score\": ");
    append_json_float(b, l.confidence_score)?;
    b.extend_from_slice(b"\n    }");
    Ok(())
}

/// Go `toJSONNode` (`export.go:286`).
pub(super) fn to_json_node(n: &Node, nc: &HashMap<Text, i64>) -> JsonNode {
    let comm = nc.get(n.id.as_str()).copied();
    let mut nl = norm_label(&n.label);
    // Computed names are built from repo content (null-label inputs, frontmatter); cap and strip
    // them once here, where every producer converges on serialization.
    let cn = sanitize_label(&n.computed_name);
    if !cn.is_empty() {
        nl = format!("{nl} {}", norm_label(&cn));
    }
    JsonNode {
        id: n.id.to_string(),
        label: n.label.to_string(),
        file_type: n.file_type.to_string(),
        source_file: n.source_file.to_string(),
        source_location: n.source_location.to_string(),
        community: comm,
        community_name: String::new(),
        norm_label: nl,
        computed_name: cn,
        attributes: n.attributes.clone(),
    }
}

/// The `context` upstream writes on an edge, where the relation and the language of the source
/// file give it (#487). Any other comes from extraction.
fn link_context(relation: &str, file: &str) -> &'static str {
    let ext = crate::langfamily::lang_ext(file).to_ascii_lowercase();
    let ext = ext.trim_start_matches('.');
    let cobol = crate::extract::cobol::is_cobol(file);
    match relation {
        // upstream's zig and razor extractors write none, nor its zig and verilog imports, a
        // COBOL `PERFORM` or `COPY`, or a .NET project file's references
        "calls" if cobol || matches!(ext, "zig" | "razor" | "cshtml") => "",
        "imports_from" if cobol || matches!(ext, "zig" | "v" | "sv" | "vh" | "svh") => "",
        "imports" if matches!(ext, "csproj" | "fsproj" | "vbproj" | "sln" | "slnx") => "",
        "calls" | "dispatches_to" => "call",
        "imports" | "imports_from" => "import",
        // a Python package re-exports modules, which are files
        "re_exports" if ext == "py" => "export",
        "re_exports" => "re-export",
        "crate_depends_on" => "cargo_dependency",
        "mixes_in" if matches!(ext, "rb" | "rake") => "mixin",
        "extends" if ext == "json" => "import",
        // a member of a C++ class, a C# property or indexer
        "defines" if ext == "cs" || crate::langfamily::of(file) == "native" => "field",
        _ => "",
    }
}

/// Go `toJSONLink` (`export.go:307`).
pub(super) fn to_json_link(e: &Edge) -> JsonLink {
    let mut score = e.confidence_score;
    if score == 0.0 {
        score = confidence_score(e.confidence.as_str());
    }
    JsonLink {
        source: e.source.to_string(),
        target: e.target.to_string(),
        relation: e.relation.as_str().to_string(),
        confidence: e.confidence.as_str().to_string(),
        context: Context(
            match e.context {
                "" => link_context(e.relation.as_str(), e.source_file.as_str()),
                c => c,
            }
            .to_string(),
        ),
        type_only: e.type_only(),
        deferred: e.deferred(),
        source_file: e.source_file.as_str().to_string(),
        source_location: e.loc(),
        weight: e.weight,
        confidence_score: score,
    }
}

/// Go `CheckShrink` (`export.go:338`).
pub fn check_shrink(
    path: &Path,
    g: &Graph,
    skipped: &BTreeSet<String>,
    root: &str,
    force: bool,
) -> Result<(), Error> {
    if force {
        return Ok(());
    }
    read_guard(path).check(g, skipped, root, &[])
}

/// Go `ShrinkGuard` (`export.go:347`): the old graph.json read while the new graph is built.
pub struct ShrinkGuard {
    path: PathBuf,
    nodes: Vec<OldNode>,
    err: Option<JsonError>,
    /// The walk's text documents. The `document` node `--semantic` adds for one may go
    /// without `--force`; any other node from it may not (D-485).
    pub(crate) docs: BTreeSet<String>,
}

impl ShrinkGuard {
    /// Upstream `watch._node_community_map`: the community id of each node on disk that has one.
    pub fn communities(&self) -> BTreeMap<String, i64> {
        self.nodes
            .iter()
            .filter_map(|n| match n.community {
                Value::Number(c) => Some((n.id.clone(), c as i64)),
                _ => None,
            })
            .collect()
    }

    /// Go `ShrinkGuard.Check` (`export.go:365`).
    ///
    /// `excluded` is what the walk pruned or ignored (D-122): a path, or a directory ending in
    /// `/`, relative to the root. A lost node from a file under one of them was excluded on
    /// purpose, so it may go without `--force`. The caller lists the walked files there too: a
    /// processed file may have no node left.
    pub fn check(
        &self,
        g: &Graph,
        skipped: &BTreeSet<String>,
        root: &str,
        excluded: &[&[String]],
    ) -> Result<(), Error> {
        // An absent, unreadable or empty file has no nodes to lose.
        let (path, existing) = (&self.path, &self.nodes);
        if let Some(err) = &self.err {
            return Err(Error::GraphUnverifiable(format!(
                "{ERR_GRAPH_UNVERIFIABLE} {} to verify the new graph is not smaller ({err}); pass --force to override",
                path.display()
            )));
        }
        let new_n = g.num_nodes();
        // Growth (or same size) is a shrink only when a file failed: new nodes can offset the
        // ones it lost (#545).
        let grew = new_n >= existing.len();
        if grew && skipped.is_empty() {
            return Ok(());
        }
        // Sources present in the freshly built graph: a lost node from one of these is a normal
        // in-file refactor (the file was rebuilt, its nodes changed), not an eviction, so it
        // never blocks the write.
        let current_sources: BTreeSet<&str> = g
            .node_ids()
            .iter()
            .filter_map(|id| g.node(id))
            .map(|nd| nd.source_file.as_str())
            .filter(|s| !s.is_empty())
            .collect();
        // Net shrink. A lost node is legitimate only when its source was rebuilt in place or
        // truly deleted from disk. Refuse a lost node whose source failed to process (skipped)
        // or left the corpus while still on disk (excluded).
        for n in existing {
            if g.node(&n.id).is_some() {
                continue; // node survived
            }
            if n.source_file.is_empty() || is_renamed_or_external(n, g) {
                continue; // derived node: not an eviction
            }
            // Before `current_sources`: a Terraform directory anchor (D-244) puts the path of a
            // failed file among them.
            if skipped.contains(&n.source_file) {
                let net = if grew {
                    String::new()
                } else {
                    format!(" (net -{})", existing.len() - new_n)
                };
                return Err(Error::GraphShrink(format!(
                    "{ERR_GRAPH_SHRINK}: existing has {} nodes, new has {new_n}{net}; a lost node belongs to {}, which failed to process this run; pass --force to override",
                    existing.len(),
                    n.source_file
                )));
            }
            if grew || current_sources.contains(n.source_file.as_str()) {
                continue; // source rebuilt in place
            }
            // Only a real file on disk is eviction evidence. A synthetic node whose SourceFile
            // names a directory (e.g. a Terraform local-module reference) is not an extractable
            // source, so a still-present directory must not block the shrink: mirrors upstream
            // skipping nodes with no file extractor.
            let on_disk = gostd::filepath::join(&[root, n.source_file.as_str()]);
            let doc_node =
                self.docs.contains(&n.source_file) && doc_node_ids(&n.source_file).contains(&n.id);
            if !doc_node
                && fs::metadata(on_disk).is_ok_and(|m| m.is_file())
                && !walk_excluded(excluded, &n.source_file)
            {
                // Source still on disk but absent from the corpus: excluded by a new ignore
                // rule, not deleted. Fail closed so its nodes are not evicted.
                return Err(Error::GraphShrink(format!(
                    "{ERR_GRAPH_SHRINK}: existing has {} nodes, new has {new_n} (net -{}); a lost node belongs to {}, which still exists on disk but left the corpus (excluded, not deleted); pass --force to override",
                    existing.len(),
                    existing.len() - new_n,
                    n.source_file
                )));
            }
        }
        Ok(())
    }
}

/// Whether the walk pruned or ignored `source`. `excluded` is as in [`ShrinkGuard::check`].
pub fn walk_excluded(excluded: &[&[String]], source: &str) -> bool {
    excluded
        .iter()
        .flat_map(|l| l.iter())
        .any(|e| e == source || (e.ends_with('/') && source.starts_with(e.as_str())))
}

/// Whether a lost node is no content of its `source_file`: the node a `.sln` or a project file
/// makes for a project outside the root (`ext_<name>`, its bare name as `source_file`), the node
/// of a file the walk never collects, or a
/// Terraform directory anchor whose id changed while the directory still has one (#545).
fn is_renamed_or_external(n: &OldNode, g: &Graph) -> bool {
    if n.id == make_id(&["ext", &n.source_file]) {
        return true;
    }
    let ext = to_lower(crate::langfamily::lang_ext(&n.source_file));
    if n.id == make_id(&[&n.source_file])
        && (!detect::SUPPORTED_EXTENSIONS.contains(&ext.as_str())
            || detect::is_sensitive(&n.source_file)
            || detect::is_lock_file(&n.source_file))
    {
        return true;
    }
    // The id of the anchor itself, plain or salted: a resource of a directory `tfmodule-x`
    // starts with `tfmodule_` too.
    let anchor = |id: &str, sf: &str| {
        let dir = gostd::filepath::dir(sf);
        let plain = make_id(&["tfmodule", &dir]);
        sf.ends_with(".tf") && (id == plain || id == salt_id(&plain, &dir))
    };
    anchor(&n.id, &n.source_file)
        && g.node_ids().iter().filter_map(|id| g.node(id)).any(|new| {
            anchor(&new.id, &new.source_file)
                && gostd::filepath::dir(&new.source_file) == gostd::filepath::dir(&n.source_file)
        })
}

/// Go `ReadShrinkGuard` (`export.go:355`). Go reads on a goroutine while the caller builds the
/// graph; this reads before it returns (a caller that wants the overlap runs it on a thread).
/// Go's pointer is never nil here, so this is always `Some`.
pub fn read_shrink_guard(path: &Path) -> Option<ShrinkGuard> {
    Some(read_guard(path))
}

/// The body of Go `ReadShrinkGuard`.
fn read_guard(path: &Path) -> ShrinkGuard {
    let (nodes, err) = match old_nodes(path) {
        Ok(nodes) => (nodes, None),
        Err(e) => (Vec::new(), Some(e)),
    };
    ShrinkGuard {
        path: path.to_path_buf(),
        nodes,
        err,
        docs: BTreeSet::new(),
    }
}

/// Go `struct { Nodes []json.RawMessage }` of `guardNoShrink`.
#[derive(Default)]
struct ExistingRaw {
    nodes: Vec<RawMessage>,
}

gostd::json_fields!(decode ExistingRaw, "struct { Nodes []jsontext.Value \"json:\\\"nodes\\\"\" }", {
    nodes => "nodes",
});

/// Go `guardNoShrink` (`export.go:417`): refuses to overwrite an existing graph.json at `path`
/// when the new graph (`new_n` nodes) would drop nodes relative to what is on disk. An absent,
/// unreadable, or empty file is treated as nothing-to-lose.
pub fn guard_no_shrink(path: &Path, new_n: usize) -> Result<(), Error> {
    let Ok(raw) = fs::read(path) else {
        // Absent (or unreadable) target: no nodes to lose, write normally.
        return Ok(());
    };
    if bytes_trim_space(&raw).is_empty() {
        // Empty/whitespace file (e.g. a freshly touched path): proceed.
        return Ok(());
    }
    let existing = unmarshal::<ExistingRaw>(&raw).map_err(|err| {
        Error::GraphUnverifiable(format!(
            "{ERR_GRAPH_UNVERIFIABLE} {} to verify the new graph is not smaller ({err}); pass force to override",
            path.display()
        ))
    })?;
    let existing_n = existing.nodes.len();
    if new_n < existing_n {
        return Err(Error::GraphShrink(format!(
            "{ERR_GRAPH_SHRINK}: existing has {existing_n} nodes, new has {new_n} (net -{}); pass force to override",
            existing_n - new_n
        )));
    }
    Ok(())
}

/// Go `normLabel` (`export.go:441`): NFKD (x/text, Unicode 15), drop `unicode.Mn` (Unicode 17),
/// `strings.ToLower` (Unicode 17).
pub(crate) fn norm_label(label: &str) -> String {
    let b: String = nfkd(label)
        .chars()
        .filter(|&r| !unicode::is(&MN, r))
        .collect();
    to_lower(&b)
}
