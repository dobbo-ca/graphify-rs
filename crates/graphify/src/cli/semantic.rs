//! Port of `cmd/graphify/semantic.go`: the opt-in `--semantic` stage of `build`.

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use gostd::filepath::join;
use gostd::json::Value;

use super::main::{StoredGraph, out_dir_for};
use super::{Error, Out, msg, path_error};
use crate::detect::go_lossy;
use crate::model::{Confidence, Edge, Extraction, File, Node};
use crate::semantic::{self, Backend, BedrockBackend, Config, Fragments, Note};

// Go marshals `semantic.Cache` by reflection; the semantic package gives `Entry` no JSON of its
// own, and only this file persists it.
gostd::json_fields!(decode semantic::Entry, "semantic.Entry", {
    hash => "hash",
    file => "file" omitempty,
    text_hash => "text_hash" omitempty,
    nodes => "nodes",
    edges => "edges",
    hyperedges => "hyperedges" omitempty,
});

/// Go `semanticCacheFile`: the content-hash cache of the semantic stage, written beside
/// graph.json so only changed notes re-pay LLM tokens on a rebuild.
const SEMANTIC_CACHE_FILE: &str = ".graphify_semantic.json";

/// Go `semanticOpts`: the enrichment-stage settings derived from the build flags.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SemanticOpts {
    pub enabled: bool,
    pub backend: String,
    /// `update`: keep what the last `--semantic` run cached (#444).
    pub keep: bool,
    /// `--no-dedup`: the semantic entities are not folded.
    pub no_dedup: bool,
}

/// The hyperedges of this run's semantic layer, and the files whose layer it holds.
#[derive(Default)]
pub(crate) struct Hyper {
    pub hyperedges: Vec<Value>,
    pub sources: BTreeSet<String>,
    /// Concept ids that took a salted id this run (#824).
    pub salted: HashMap<String, String>,
    /// The backend refused a note, so the layer is not complete.
    pub failed: bool,
}

/// `inner`, recording whether a note failed.
struct Watched(Box<dyn Backend>, Cell<bool>);

impl Backend for Watched {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn prompt(&self) -> String {
        self.0.prompt()
    }

    fn extract(&self, n: &Note) -> Result<Fragments, semantic::Error> {
        self.0.extract(n).inspect_err(|_| self.1.set(true))
    }
}

fn hyper(notes: &[Note], used: &semantic::Cache) -> Hyper {
    let mut out = Hyper::default();
    for n in notes {
        if let Some(e) = used.get(&n.id) {
            out.hyperedges.extend(e.hyperedges.iter().cloned());
            out.sources.insert(n.file.clone());
        }
    }
    out
}

/// The graph.json at `path` when it has a concept. Most have none, and need no parse.
fn concept_graph(path: &str) -> Option<Vec<u8>> {
    let data = std::fs::read(path).ok()?;
    let mark = semantic::CONCEPT_TYPE.as_bytes();
    data.windows(mark.len()).any(|w| w == mark).then_some(data)
}

/// The semantic layer each of `notes` has in graph.json, as cache entries (#790). A note is found
/// by its file, because an id can change owner between runs. Each concept node is given once, to
/// the first note that links it: a copy per link has no bound.
pub(crate) fn layer_of(data: &[u8], notes: &[&Note]) -> semantic::Cache {
    let mut out = semantic::Cache::new();
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    let Ok(stored) = gostd::json::unmarshal::<StoredGraph>(data) else {
        return out;
    };
    let files: HashMap<&str, &str> = stored
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.source_file.as_str()))
        .collect();
    let layer: HashMap<&str, &Node> = stored
        .nodes
        .iter()
        .filter(|n| {
            n.source_file.is_empty()
                && [semantic::CONCEPT_TYPE, semantic::RATIONALE_TYPE]
                    .contains(&n.file_type.as_str())
        })
        .map(|n| (n.id.as_str(), n))
        .collect();
    let mut owners: HashMap<&str, Vec<&Note>> = HashMap::new();
    for &n in notes {
        owners.entry(n.file.as_str()).or_default().push(n);
    }
    let mut links: HashMap<&str, Vec<&Edge>> = HashMap::new();
    for e in &stored.links {
        // A concept whose id a real node has was never added: the note's edge names that node,
        // and like every semantic edge it has no file.
        let semantic = layer.contains_key(e.target.as_str())
            || (e.source_file == File::default() && e.confidence != Confidence::EXTRACTED);
        let owner = files.get(e.source.as_str()).and_then(|f| owners.get(f));
        if let Some(owner) = owner.filter(|_| semantic) {
            let note = owner.iter().find(|n| n.id == e.source).unwrap_or(&owner[0]);
            links.entry(note.id.as_str()).or_default().push(e);
        }
    }
    let mut given = HashSet::new();
    for note in notes {
        let Some(edges) = links.get(note.id.as_str()) else {
            continue;
        };
        let entry = out.entry(note.id.clone()).or_default();
        entry.file.clone_from(&note.file);
        // A link that would get the whole note refused is left out, so that the note cannot
        // take a shared concept with it. Past the edge limit nothing is read.
        for &e in edges
            .iter()
            .filter(|e| semantic::valid_id(&e.target))
            .take(semantic::MAX_EDGES)
        {
            if let Some(&n) = layer.get(e.target.as_str())
                && given.insert(n.id.as_str())
            {
                entry.nodes.push(n.clone());
            }
            let mut e = e.clone();
            e.source = (&note.id).into();
            entry.edges.push(e);
        }
    }
    out
}

/// The semantic layer `update` keeps, with no backend: the cache beside graph.json, and for a
/// note with no entry there, what graph.json holds, as upstream (#790).
pub(crate) fn keep(
    root: &str,
    raw: &HashMap<String, PathBuf>,
    ext: Extraction,
    graph_path: &str,
) -> (Extraction, Hyper) {
    let mut prev = load_semantic_cache(&join(&[&out_dir_for(root), SEMANTIC_CACHE_FILE]));
    let graph = concept_graph(graph_path);
    if prev.is_empty() && graph.is_none() {
        return (ext, Hyper::default());
    }
    let notes = collect_notes(root, raw, &ext);
    let lookup = semantic::Lookup::new(&prev, &notes);
    let missing: Vec<&Note> = notes.iter().filter(|n| lookup.get(n).is_none()).collect();
    let stored = match graph {
        Some(data) if !missing.is_empty() => layer_of(&data, &missing),
        _ => semantic::Cache::new(),
    };
    let from_graph: Vec<String> = stored.keys().cloned().collect();
    // The note's id can be the key of another file's entry, which stays (#826).
    for (mut id, entry) in stored {
        if prev.contains_key(&id) {
            id.push('\0');
        }
        prev.insert(id, entry);
    }
    let (out, mut used) = semantic::replay(ext, &notes, &prev);
    let salted = semantic::salted_ids(&out, used.values());
    // A file whose layer came from graph.json keeps the hyperedges graph.json has for it.
    for id in from_graph {
        used.remove(&id);
    }
    let mut hyper = hyper(&notes, &used);
    hyper.salted = salted;
    (out, hyper)
}

/// Go `proseTypes`: the markdown node file_types whose source documents go to the backend.
const PROSE_TYPES: [&str; 5] = ["document", "note", "learning", "decision", "adr"];

/// Go `enrich`: runs the semantic stage over `ext` and returns the additively enriched
/// extraction, loading and saving the semantic cache beside graph.json.
pub(crate) fn enrich(
    root: &str,
    raw: &HashMap<String, PathBuf>,
    ext: Extraction,
    opts: &SemanticOpts,
    stdout: Out<'_>,
    stderr: Out<'_>,
) -> Result<(Extraction, Hyper), Error> {
    let backend = Watched(new_semantic_backend(&opts.backend)?, Cell::new(false));
    let notes = collect_notes(root, raw, &ext);
    if notes.is_empty() {
        return Ok((ext, Hyper::default()));
    }
    let cache_path = join(&[&out_dir_for(root), SEMANTIC_CACHE_FILE]);
    let prev = load_semantic_cache(&cache_path);
    let cfg = Config {
        backend: Some(&backend),
    };
    let (out, new_cache) = semantic::enrich(&cfg, ext, &notes, prev).map_err(msg)?;
    if let Err(e) = save_semantic_cache(&cache_path, &new_cache) {
        // A cache-write failure is non-fatal: the enrichment is already in the graph.
        w!(stderr, "  semantic: cache not saved ({e})\n")?;
    }
    w!(
        stdout,
        "semantic enrichment ({}): {} notes considered\n",
        backend.name(),
        notes.len()
    )?;
    let mut hyper = hyper(&notes, &new_cache);
    hyper.salted = semantic::salted_ids(&out, new_cache.values());
    hyper.failed = backend.1.get();
    Ok((out, hyper))
}

/// Go `newSemanticBackend`: only `bedrock` is implemented.
fn new_semantic_backend(name: &str) -> Result<Box<dyn Backend>, Error> {
    match name {
        "bedrock" => Ok(Box::new(BedrockBackend::new("us-east-1").map_err(msg)?)),
        _ => Err(Error::Msg(format!(
            "unknown semantic backend {} (want: bedrock)",
            gostd::strconv::quote(name.as_bytes())
        ))),
    }
}

/// Go `collectNotes`: a note per prose node with a readable source file. `raw` gives the on-disk
/// path of a non-UTF-8 name (D-008).
fn collect_notes(root: &str, raw: &HashMap<String, PathBuf>, ext: &Extraction) -> Vec<Note> {
    ext.nodes
        .iter()
        .filter(|n| {
            !n.source_file.is_empty()
                && !n.is_heading()
                && PROSE_TYPES.contains(&n.file_type.as_str())
        })
        .filter_map(|n| {
            let body = match raw.get(n.source_file.as_str()) {
                Some(r) => std::fs::read(Path::new(root).join(r)),
                None => std::fs::read(join(&[root, &n.source_file])),
            }
            .ok()?;
            Some(Note {
                id: n.id.to_string(),
                file: n.source_file.to_string(),
                content: go_lossy(&body),
            })
        })
        .collect()
}

/// Go `loadSemanticCache`: a missing or malformed file is an empty cache.
fn load_semantic_cache(path: &str) -> semantic::Cache {
    std::fs::read(path)
        .ok()
        .and_then(|data| gostd::json::unmarshal(&data).ok())
        .unwrap_or_default()
}

/// Go `saveSemanticCache`.
fn save_semantic_cache(path: &str, c: &semantic::Cache) -> Result<(), Error> {
    let data = gostd::json::marshal(c).map_err(msg)?;
    std::fs::write(path, data).map_err(|e| path_error("open", Path::new(path), &e))
}
