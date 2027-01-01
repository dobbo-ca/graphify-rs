//! Port of `cmd/graphify/semantic.go`: the opt-in `--semantic` stage of `build`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use gostd::filepath::join;
use gostd::json::Value;

use super::main::{StoredGraph, out_dir_for, out_dir_under};
use super::{Error, Out, msg};
use crate::detect::{doc_node_ids, go_lossy};
use crate::fsutil;
use crate::model::{Confidence, Edge, Extraction, File, Node};
use crate::semantic::{
    self, Backend, BedrockBackend, Config, MAX_NOTE_BYTES, MAX_OFFICE_BYTES, Media, Note,
    office_text,
};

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
    /// `build --out DIR`: the directory the output directory is in, instead of the root.
    pub out: Option<String>,
    /// `--max-concurrency`: the requests in flight.
    pub max_concurrency: Option<usize>,
}

impl SemanticOpts {
    /// The output directory of a build of `root`.
    pub fn out_dir(&self, root: &str) -> String {
        (self.out.as_deref()).map_or_else(|| out_dir_for(root), out_dir_under)
    }
}

/// The hyperedges of this run's semantic layer, and the files whose layer it holds.
#[derive(Default)]
pub(crate) struct Hyper {
    pub hyperedges: Vec<Value>,
    pub sources: BTreeSet<String>,
    /// Concept ids that took a salted id this run (#824).
    pub salted: HashMap<String, String>,
    /// Concept ids of graph.json from before #903, and the ids of now.
    pub respelled: HashMap<String, String>,
    /// A note was refused, so the layer is not complete.
    pub failed: bool,
}

/// `notes` is the id and file of each note read.
fn hyper(notes: &[(String, String)], used: &semantic::Cache) -> Hyper {
    let mut out = Hyper::default();
    for (id, file) in notes {
        if let Some(e) = used.get(id) {
            out.hyperedges.extend(e.hyperedges.iter().cloned());
            out.sources.insert(file.clone());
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

/// Whether `out_dir` has a semantic layer that `update` would [`keep`].
pub(crate) fn has_layer(out_dir: &str) -> bool {
    Path::new(&join(&[out_dir, SEMANTIC_CACHE_FILE])).is_file()
        || concept_graph(&join(&[out_dir, "graph.json"])).is_some()
}

/// The semantic layer each of `notes` has in graph.json, as cache entries (#790). A note is found
/// by its file, because an id can change owner between runs. Each concept node is given once, to
/// the first note that links it: a copy per link has no bound. Also the ids that it changed.
pub(crate) fn layer_of(data: &[u8], notes: &[&Note]) -> (semantic::Cache, HashMap<String, String>) {
    let mut out = semantic::Cache::new();
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    let Ok(stored) = StoredGraph::read(data) else {
        return (out, HashMap::new());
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
    let respelled: HashMap<String, String> = (layer.values())
        .filter_map(|n| semantic::respelled(n))
        .collect();
    let mut owners: HashMap<&str, Vec<&Note>> = HashMap::new();
    for &n in notes {
        owners.entry(n.file.as_str()).or_default().push(n);
    }
    let mut links: HashMap<&str, Vec<&Edge>> = HashMap::new();
    for e in stored.links.iter().flatten() {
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
                let mut n = n.clone();
                if let Some(id) = respelled.get(n.id.as_str()) {
                    n.id = id.into();
                }
                entry.nodes.push(n);
            }
            let mut e = e.clone();
            if let Some(id) = respelled.get(e.target.as_str()) {
                e.target = id.into();
            }
            e.source = (&note.id).into();
            entry.edges.push(e);
        }
    }
    (out, respelled)
}

/// The note's id can be the key of another file's entry, which stays (#826).
fn add_entries(prev: &mut semantic::Cache, stored: semantic::Cache) {
    for (mut id, entry) in stored {
        if prev.contains_key(&id) {
            id.push('\0');
        }
        prev.insert(id, entry);
    }
}

/// The semantic layer `update` keeps, with no backend: the cache beside graph.json, and for a
/// note with no entry there, what graph.json holds, as upstream (#790).
pub(crate) fn keep(
    root: &str,
    raw: &HashMap<String, PathBuf>,
    docs: &[String],
    mut ext: Extraction,
    out_dir: &str,
) -> (Extraction, Hyper) {
    let mut prev = load_semantic_cache(&join(&[out_dir, SEMANTIC_CACHE_FILE]));
    let graph = concept_graph(&join(&[out_dir, "graph.json"]));
    if prev.is_empty() && graph.is_none() {
        return (ext, Hyper::default());
    }
    // A text document keeps its `document` node only if it has a layer to keep.
    let own = ext.nodes.len();
    add_doc_nodes(&mut ext, docs);
    let added: HashSet<String> = ext.nodes[own..].iter().map(|n| n.id.to_string()).collect();
    // Replay needs content only to know a renamed note, so one that outgrew the size limit
    // keeps its layer (#444). Contents are read one at a time.
    let mut files = prose_files(root, raw, &ext);
    files.retain(|(_, _, path)| path.is_file());
    let names: Vec<(String, String)> = files
        .iter()
        .map(|(id, file, _)| (id.clone(), file.clone()))
        .collect();
    let notes = || {
        files.iter().map(|(id, file, path)| {
            read_note(id.clone(), file.clone(), path.clone()).unwrap_or_else(|| Note {
                id: id.clone(),
                file: file.clone(),
                ..Note::default()
            })
        })
    };
    let missing: Vec<Note> = match graph {
        Some(_) => {
            let lookup = semantic::Lookup::new(&prev, pairs(&names));
            notes()
                .filter(|n| lookup.get(n).is_none())
                .map(|n| Note {
                    content: String::new(),
                    ..n
                })
                .collect()
        }
        None => Vec::new(),
    };
    let (stored, respelled) = match graph {
        Some(data) if !missing.is_empty() => layer_of(&data, &missing.iter().collect::<Vec<_>>()),
        _ => Default::default(),
    };
    let from_graph: Vec<String> = stored.keys().cloned().collect();
    add_entries(&mut prev, stored);
    let lookup = semantic::Lookup::new(&prev, pairs(&names));
    let bare: HashSet<String> = notes()
        .filter(|n| added.contains(&n.id) && lookup.get(n).is_none())
        .map(|n| n.id)
        .collect();
    ext.nodes.retain(|n| !bare.contains(n.id.as_str()));
    let (out, mut used) = semantic::replay_each(ext, &names, notes(), &prev);
    let salted = semantic::salted_ids(&out, used.values());
    // A file whose layer came from graph.json keeps the hyperedges graph.json has for it.
    for id in from_graph {
        used.remove(&id);
    }
    let mut hyper = hyper(&names, &used);
    hyper.salted = salted;
    hyper.respelled = respelled;
    (out, hyper)
}

/// Go `proseTypes`: the node file_types whose source documents go to the backend, plus `image`
/// and `paper` (D-486).
const PROSE_TYPES: [&str; 7] = [
    "document", "note", "learning", "decision", "adr", "image", "paper",
];

/// Upstream `_MAX_IMAGE_BYTES`.
const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;
/// A PDF travels base64 in the request body, which Bedrock caps at 20 MB.
const MAX_PDF_BYTES: u64 = 10 * 1024 * 1024;

/// Go `enrich`: runs the semantic stage over `ext` and returns the additively enriched
/// extraction, loading and saving the semantic cache beside graph.json.
pub(crate) fn enrich(
    root: &str,
    raw: &HashMap<String, PathBuf>,
    docs: &[String],
    mut ext: Extraction,
    opts: &SemanticOpts,
    stdout: Out<'_>,
    stderr: Out<'_>,
) -> Result<(Extraction, Hyper), Error> {
    let backend = new_semantic_backend(&opts.backend)?;
    add_doc_nodes(&mut ext, docs);
    // Notes are read one at a time; only the id and file of each are kept.
    let mut seen: Vec<(String, String)> = Vec::new();
    let files = prose_files(root, raw, &ext);
    let names: Vec<(String, String)> = files
        .iter()
        .map(|(id, file, _)| (id.clone(), file.clone()))
        .collect();
    // A shortcut with no text: a note that cannot be read, so its last extraction stands.
    let held: Vec<Note> = files
        .iter()
        .filter(|(_, file, path)| is_google(file) && !path.is_file())
        .map(|(id, file, path)| Note {
            id: id.clone(),
            file: file.clone(),
            media: Some(Media {
                media_type: "",
                path: path.clone(),
            }),
            ..Note::default()
        })
        .collect();
    let mut notes = read_notes(files.clone())
        .inspect(|n| seen.push((n.id.clone(), n.file.clone())))
        .chain(held.iter().cloned())
        .peekable();
    if notes.peek().is_none() {
        drop(notes);
        report_skipped(docs, &seen, stderr)?;
        return Ok((ext, Hyper::default()));
    }
    let cache_path = join(&[&opts.out_dir(root), SEMANTIC_CACHE_FILE]);
    let mut prev = load_semantic_cache(&cache_path);
    // With the cache lost, what graph.json holds (#790).
    let lookup = semantic::Lookup::new(&prev, pairs(&names));
    let missing: Vec<&Note> = held.iter().filter(|n| lookup.get(n).is_none()).collect();
    if !missing.is_empty()
        && let Some(data) = concept_graph(&join(&[&opts.out_dir(root), "graph.json"]))
    {
        add_entries(&mut prev, layer_of(&data, &missing).0);
    }
    let cfg = Config {
        backend: Some(&*backend),
    };
    // Upstream's default.
    let workers = opts.max_concurrency.unwrap_or(4);
    // A failure is reported by the last save.
    let mut checkpoint = |c: &semantic::Cache| {
        let _ = save_semantic_cache(&cache_path, c);
    };
    let (out, new_cache) =
        semantic::enrich_each(&cfg, ext, &names, notes, prev, workers, &mut checkpoint)
            .map_err(msg)?;
    report_skipped(docs, &seen, stderr)?;
    if let Err(e) = save_semantic_cache(&cache_path, &new_cache) {
        // A cache-write failure is non-fatal: the enrichment is already in the graph.
        w!(stderr, "  semantic: cache not saved ({e})\n")?;
    }
    w!(
        stdout,
        "semantic enrichment ({}): {} notes considered\n",
        backend.name(),
        seen.len()
    )?;
    // A held shortcut's hyperedges are of this run too. One with none keeps what graph.json has.
    let mut layered = seen.clone();
    layered.extend(
        (held.iter())
            .filter(|n| {
                new_cache
                    .get(&n.id)
                    .is_some_and(|e| !e.hyperedges.is_empty())
            })
            .map(|n| (n.id.clone(), n.file.clone())),
    );
    let mut hyper = hyper(&layered, &new_cache);
    hyper.salted = semantic::salted_ids(&out, new_cache.values());
    hyper.failed = !semantic::complete(&backend.prompt(), read_notes(files), &new_cache);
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

/// A node for each document no extractor reads (`.txt`, `.html`, `.docx`, `.pdf`, `.png`, ...),
/// so it becomes a note (D-485, D-486).
pub(crate) fn add_doc_nodes(ext: &mut Extraction, docs: &[String]) {
    let mut taken: HashSet<String> = ext.nodes.iter().map(|n| n.id.to_string()).collect();
    // Shortcuts last: one never takes the id of another document (D-541).
    let others = docs.iter().filter(|d| !is_google(d));
    for rel in others.chain(docs.iter().filter(|d| is_google(d))) {
        let [stem, full, salted] = doc_node_ids(rel);
        let id = [stem, full]
            .into_iter()
            .find(|id| !id.is_empty() && !taken.contains(id))
            .unwrap_or(salted);
        taken.insert(id.clone());
        ext.nodes.push(Node {
            id: id.into(),
            label: gostd::filepath::base(rel).into(),
            file_type: match lower_ext(rel).as_str() {
                ".png" | ".jpg" | ".jpeg" | ".gif" | ".webp" | ".svg" => "image",
                ".pdf" => "paper",
                _ => "document",
            }
            .into(),
            source_file: rel.into(),
            source_location: "L1".into(),
            ..Node::default()
        });
    }
}

/// Google Drive's shortcut files. Each is a pointer in JSON, not the document.
const GOOGLE_EXTS: [&str; 3] = [".gdoc", ".gsheet", ".gslides"];

/// Upstream `google_workspace_enabled`, of `GRAPHIFY_GOOGLE_WORKSPACE`.
pub(crate) fn google_env() -> bool {
    let v = std::env::var("GRAPHIFY_GOOGLE_WORKSPACE").unwrap_or_default();
    matches!(
        gostd::strings::trim_space(&v).to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// The directory of the exported texts, removed on drop.
pub(crate) struct Exports(PathBuf);

impl Drop for Exports {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The path in `raw` of a shortcut that the run does not export: no such file.
pub(crate) const NOT_EXPORTED: &str = "/dev/null/not-exported";

fn is_google(rel: &str) -> bool {
    GOOGLE_EXTS.contains(&lower_ext(rel).as_str())
}

/// Without the opt-in a shortcut is no document, unless an opted-in build put it in `out_dir`.
pub(crate) fn settle_google(out_dir: &str, enabled: bool, docs: &mut Vec<String>) {
    if enabled || !docs.iter().any(|d| is_google(d)) {
        return;
    }
    let cache = load_semantic_cache(&join(&[out_dir, SEMANTIC_CACHE_FILE]));
    let mut held: HashSet<String> = cache.values().map(|e| e.file.clone()).collect();
    // A node with no cache entry: searched for as text, as `watch` comes here each second.
    if docs.iter().any(|d| is_google(d) && !held.contains(d))
        && let Ok(data) = std::fs::read(join(&[out_dir, "graph.json"]))
        && let Ok(text) = std::str::from_utf8(&data)
    {
        for d in docs.iter().filter(|d| is_google(d)) {
            let quoted = gostd::json::marshal(d).map(|q| go_lossy(&q));
            if quoted.is_ok_and(|q| text.contains(&format!("\"source_file\":{q}"))) {
                held.insert(d.clone());
            }
        }
    }
    docs.retain(|d| !is_google(d) || held.contains(d));
}

/// Upstream `convert_google_workspace_file` (D-541): under `--google-workspace` each shortcut in
/// `docs` is exported with the `gws` CLI, and `raw` points its note at the text. A shortcut with
/// no text, because the export failed or is off, keeps its last extraction.
pub(crate) fn export_google(
    root: &str,
    out_dir: &str,
    enabled: bool,
    docs: &mut Vec<String>,
    raw: &mut HashMap<String, PathBuf>,
    stderr: Out<'_>,
) -> Result<Option<Exports>, Error> {
    if !docs.iter().any(|d| is_google(d)) {
        return Ok(None);
    }
    if !enabled {
        w!(
            stderr,
            "  Google Workspace shortcuts not exported: pass --google-workspace or set GRAPHIFY_GOOGLE_WORKSPACE=1\n"
        )?;
        settle_google(out_dir, false, docs);
        // No such file: the JSON of the shortcut is never sent as the document.
        for rel in docs.iter().filter(|d| is_google(d)) {
            raw.insert(rel.clone(), PathBuf::from(NOT_EXPORTED));
        }
        return Ok(None);
    }
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("graphify-gws-{}-{nanos}", std::process::id()));
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
        .create(&dir)
        .map_err(msg)?;
    let exports = Exports(dir);
    for (i, rel) in docs.iter().filter(|d| is_google(d)).enumerate() {
        let shortcut = note_path(root, raw, rel);
        let text = exports.0.join(format!("{i}.txt"));
        let done = export_one(&shortcut, &lower_ext(rel), &exports.0, i)
            .and_then(|body| std::fs::write(&text, body).map_err(|e| e.to_string()));
        if let Err(why) = done {
            w!(stderr, "  Google Workspace export of {rel} failed: {why}\n")?;
        }
        // Also on failure, where there is no file: the JSON is never sent.
        raw.insert(rel.clone(), text);
    }
    Ok(Some(exports))
}

/// The Drive file id a shortcut names (upstream `read_google_shortcut`).
pub(crate) fn drive_file_id(data: &[u8]) -> Option<String> {
    let v: Value = gostd::json::unmarshal(data).ok()?;
    let Value::Object(m) = &v else {
        return None;
    };
    let get = |k: &str| match m.get(k) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
        _ => None,
    };
    if let Some(id) = ["doc_id", "file_id", "fileId", "id"]
        .into_iter()
        .find_map(get)
    {
        return Some(id.to_string());
    }
    let url = get("url").unwrap_or_default();
    let url = url.split('#').next().unwrap_or_default();
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let from_url = (query.split('&'))
        .find_map(|p| p.strip_prefix("id="))
        .or_else(|| {
            ["document", "spreadsheets", "presentation", "file"]
                .iter()
                .find_map(|kind| path.split_once(&format!("/{kind}/d/")))
                .and_then(|(_, rest)| rest.split('/').next())
        })
        .filter(|id| !id.is_empty());
    from_url
        .or_else(|| get("resource_id")?.split_once(':').map(|(_, id)| id))
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

/// The text of the shortcut at `path`, exported into `dir`.
fn export_one(path: &Path, ext: &str, dir: &Path, i: usize) -> Result<String, String> {
    let mut data = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_NOTE_BYTES as u64).read_to_end(&mut data))
        .map_err(|e| e.to_string())?;
    let id = drive_file_id(&data).ok_or("no Drive file ID in the shortcut")?;
    let mime = match ext {
        ".gdoc" => "text/markdown",
        ".gslides" => "text/plain",
        _ => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    };
    let params = Value::Object(
        [("fileId", id), ("mimeType", mime.to_string())]
            .map(|(k, v)| (k.to_string(), Value::String(v)))
            .into(),
    );
    let params = gostd::json::marshal(&params).map_err(|e| e.to_string())?;
    let name = format!("{i}.export");
    let out = dir.join(&name);
    run_gws(&go_lossy(&params), &name, dir)?;
    let meta = std::fs::metadata(&out).map_err(|e| e.to_string())?;
    if meta.len() > MAX_OFFICE_BYTES {
        return Err("the export is over the size limit".into());
    }
    let body = std::fs::read(&out).map_err(|e| e.to_string())?;
    let text = if ext == ".gsheet" {
        office_text(&body, true).ok_or("the export is not a readable .xlsx")?
    } else {
        go_lossy(&body)
    };
    // As a failure, so that the last extraction stands.
    if gostd::strings::trim_space(&text).is_empty() || text.len() > MAX_NOTE_BYTES {
        return Err("the export is empty or over the size limit".into());
    }
    Ok(text)
}

/// `gws drive files export` with `dir` as the working directory, stopped after
/// `GRAPHIFY_GOOGLE_WORKSPACE_TIMEOUT` seconds (120).
fn run_gws(params: &str, name: &str, dir: &Path) -> Result<(), String> {
    let secs = std::env::var("GRAPHIFY_GOOGLE_WORKSPACE_TIMEOUT")
        .ok()
        .and_then(|v| gostd::strings::trim_space(&v).parse().ok())
        .unwrap_or(120);
    let log = dir.join("gws.log");
    let file = std::fs::File::create(&log).map_err(|e| e.to_string())?;
    let mut child = Command::new("gws")
        .args(["drive", "files", "export", "--params", params, "-o", name])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(file.try_clone().map_err(|e| e.to_string())?)
        .stderr(file)
        .spawn()
        .map_err(|e| {
            format!("gws is required ({e}). Install it from https://github.com/googleworkspace/cli and run `gws auth login -s drive`")
        })?;
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if start.elapsed() >= Duration::from_secs(secs) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("gws did not finish in {secs} s"));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if status.success() {
        return Ok(());
    }
    let mut head = Vec::new();
    let _ = std::fs::File::open(&log).and_then(|f| f.take(1200).read_to_end(&mut head));
    Err(gostd::strings::trim_space(&go_lossy(&head)).to_string())
}

/// The on-disk path of `rel`; `raw` gives it for a non-UTF-8 name (D-008).
fn note_path(root: &str, raw: &HashMap<String, PathBuf>, rel: &str) -> PathBuf {
    match raw.get(rel) {
        Some(r) => Path::new(root).join(r),
        None => PathBuf::from(join(&[root, rel])),
    }
}

/// Says which text documents made no note: the size limit holds for the decoded text too, which
/// is longer than a legacy 8-bit file.
fn report_skipped(
    docs: &[String],
    seen: &[(String, String)],
    stderr: Out<'_>,
) -> Result<(), Error> {
    let read: HashSet<&str> = seen.iter().map(|(_, f)| f.as_str()).collect();
    for rel in docs.iter().filter(|d| !read.contains(d.as_str())) {
        w!(
            stderr,
            "  semantic: skipped {rel} (unreadable, no text, not the type its name says, or over the size limit)\n"
        )?;
    }
    Ok(())
}

fn lower_ext(rel: &str) -> String {
    gostd::strings::to_lower(gostd::filepath::ext(rel))
}

/// The media type of a file the backend reads itself; `None` for one sent as text. `.svg` is
/// markup, so text (upstream `_VISION_IMAGE_EXTENSIONS`).
fn media_type(ext: &str) -> Option<&'static str> {
    Some(match ext {
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".gif" => "image/gif",
        ".webp" => "image/webp",
        ".pdf" => "application/pdf",
        _ => return None,
    })
}

/// Whether the file starts as `media_type` says. The API refuses an empty file, a Git LFS pointer
/// or a misnamed image, and a refused file is not cached, so it would be sent on every build.
fn has_magic(media_type: &str, path: &Path) -> bool {
    let mut head = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(12).read_to_end(&mut head))
        .is_ok()
        && match media_type {
            "image/png" => head.starts_with(b"\x89PNG\r\n\x1a\n"),
            "image/jpeg" => head.starts_with(b"\xFF\xD8\xFF"),
            "image/gif" => head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a"),
            "image/webp" => {
                head.starts_with(b"RIFF") && head.get(8..).is_some_and(|t| t == b"WEBP")
            }
            _ => head.starts_with(b"%PDF-"),
        }
}

/// The note of file `file`, or `None` for one that is unreadable, over its size cap or not the
/// media type its name says. An oversized file is never read into memory.
fn read_note(id: String, file: String, path: PathBuf) -> Option<Note> {
    let ext = lower_ext(&file);
    let media_type = media_type(&ext);
    let cap = match ext.as_str() {
        ".pdf" => MAX_PDF_BYTES,
        ".docx" | ".xlsx" => MAX_OFFICE_BYTES,
        _ if media_type.is_some() => MAX_IMAGE_BYTES,
        _ => MAX_NOTE_BYTES as u64,
    };
    let meta = std::fs::metadata(&path).ok()?;
    if meta.len() > cap || media_type.is_some_and(|t| !has_magic(t, &path)) {
        return None;
    }
    let (content, media) = match media_type {
        Some(media_type) => (String::new(), Some(Media { media_type, path })),
        None => {
            let body = std::fs::read(path).ok()?;
            let content = match ext.as_str() {
                ".docx" => office_text(&body, false)?,
                ".xlsx" => office_text(&body, true)?,
                _ => go_lossy(&body),
            };
            (content, None)
        }
    };
    // The limit holds for the decoded text too.
    (content.len() <= MAX_NOTE_BYTES).then_some(Note {
        id,
        file,
        content,
        media,
    })
}

/// Each file is read when the iterator reaches it.
fn read_notes(files: Vec<(String, String, PathBuf)>) -> impl Iterator<Item = Note> {
    files
        .into_iter()
        .filter_map(|(id, file, path)| read_note(id, file, path))
}

/// Go `collectNotes`: a note per prose node with a readable source file within its size cap.
#[cfg(test)]
pub(crate) fn collect_notes(
    root: &str,
    raw: &HashMap<String, PathBuf>,
    ext: &Extraction,
) -> impl Iterator<Item = Note> + use<> {
    read_notes(prose_files(root, raw, ext))
}

/// `(id, file)` as [`semantic::Lookup`] takes them.
fn pairs(names: &[(String, String)]) -> impl Iterator<Item = (&str, &str)> {
    names.iter().map(|(id, file)| (id.as_str(), file.as_str()))
}

/// The id, source file and on-disk path of each prose node that has a source file.
fn prose_files(
    root: &str,
    raw: &HashMap<String, PathBuf>,
    ext: &Extraction,
) -> Vec<(String, String, PathBuf)> {
    ext.nodes
        .iter()
        .filter(|n| {
            !n.source_file.is_empty()
                && !n.is_heading()
                && PROSE_TYPES.contains(&n.file_type.as_str())
        })
        .map(|n| {
            let path = note_path(root, raw, &n.source_file);
            (n.id.to_string(), n.source_file.to_string(), path)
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
    // Atomic: a link committed as the file is replaced, not written through.
    fsutil::write_file_atomic(Path::new(path), &data, 0o644).map_err(msg)
}
