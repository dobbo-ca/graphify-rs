//! Port of `semantic.go`: the opt-in enrichment stage (`Enrich`, `sanitize`, `collect`).

use std::borrow::{Borrow, Cow};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::PathBuf;
use std::sync::mpsc;

use gostd::json::Value;

use super::bedrock::concept_id;
use super::cleanup::validate_fragment;
use crate::cache::hash_bytes;
use crate::detect::is_sensitive;
use crate::graph::remap_members;
use crate::idutil::{make_id, salt_id};
use crate::model::{Confidence, Edge, Extraction, File, Loc, Node, Text};

/// Go `ConceptType`: the file_type of semantic concept nodes.
pub const CONCEPT_TYPE: &str = "semantic_concept";

/// Go `RationaleType`: the file_type of rationale nodes a backend may emit.
pub const RATIONALE_TYPE: &str = "rationale";

/// Go `MaxNoteBytes`: notes larger than this are skipped before any backend sees them.
pub const MAX_NOTE_BYTES: usize = 200 * 1024;

/// Go `validRelations` (semantic.go:45): the only edge relations the semantic stage emits. Go's
/// map is only looked up, never iterated.
pub(super) const VALID_RELATIONS: [&str; 3] = [
    "cites",
    "conceptually_related_to",
    "semantically_similar_to",
];

/// A file the backend reads itself: a raster image or a PDF (D-486).
#[derive(Clone, Debug, PartialEq)]
pub struct Media {
    pub media_type: &'static str,
    pub path: PathBuf,
}

/// Go `Note`: one prose document handed to the backend.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Note {
    pub id: String,
    pub file: String,
    pub content: String,
    /// Set for a media file; `content` is then empty.
    pub media: Option<Media>,
}

/// Go `error` values of this package. `Display` is Go's text byte for byte (plan R6).
#[derive(Debug, PartialEq)]
pub enum Error {
    /// `semantic: no backend configured`.
    NoBackend,
    /// Any other Go error text, verbatim (`bedrock: ...`, `bedrock invoke: ...`).
    Msg(String),
    /// The backend refuses this media file itself, so sending it again cannot help (D-486).
    Refused(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NoBackend => f.write_str("semantic: no backend configured"),
            Error::Msg(m) | Error::Refused(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}

/// What a backend infers from one note. Hyperedges are upstream's JSON objects (D-465).
#[derive(Debug, Default)]
pub struct Fragments {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub hyperedges: Vec<Value>,
}

/// Go `Backend` interface: an LLM concept-extraction provider. `Sync`: [`enrich_each`] sends
/// several notes at once.
pub trait Backend: Sync {
    /// Go `Name`: identifies the backend (e.g. "bedrock"), for diagnostics.
    fn name(&self) -> &str;
    /// What the backend asks besides the note. It is part of the cache key (upstream
    /// `prompt_fingerprint`, #1939).
    fn prompt(&self) -> String {
        String::new()
    }
    /// Go `Extract`: nodes, edges and hyperedges inferred from one note. An `Err` is a per-note failure:
    /// that note contributes nothing, but the run continues.
    fn extract(&self, n: &Note) -> Result<Fragments, Error>;
}

/// Go `Config`. `backend: None` is Go's nil interface.
#[derive(Clone, Copy, Default)]
pub struct Config<'a> {
    pub backend: Option<&'a dyn Backend>,
}

/// Go `Cache`: note id to its content hash and last extracted fragments.
pub type Cache = BTreeMap<String, Entry>;

/// Go `Entry` (JSON keys `hash`, `nodes`, `edges`), plus upstream's `hyperedges`. `hash` covers
/// the backend's prompt and the note. `file` is the note's file (#826): an id can change owner
/// between runs. `text_hash` covers the note alone (a media file's bytes), so a renamed note is
/// known with no backend.
/// Both are empty in a cache of an older version.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub hash: String,
    pub file: String,
    pub text_hash: String,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub hyperedges: Vec<Value>,
}

/// Go `Enrich` (semantic.go:98): runs the semantic stage over `notes` and merges the result
/// additively into `base`. Returns the enriched extraction and the cache to persist. `prev` is the
/// previous run's cache (empty for a cold run, Go nil).
///
/// Go takes a `context.Context` and passes it to `Backend.Extract` only; nothing in `Enrich`
/// checks it. It is dropped here (no cancellation in this API). Go returns `(base, prev, err)` on
/// the no-backend error; the `Err` carries only the error.
pub fn enrich(
    cfg: &Config,
    base: Extraction,
    notes: &[Note],
    prev: Cache,
) -> Result<(Extraction, Cache), Error> {
    enrich_each(cfg, base, &names(notes), notes, prev, 1, &mut |_| {})
}

/// [`enrich`] over notes that are read one at a time; `names` is the id and file of them all.
/// Up to `workers` requests are in flight, so no more than that many notes and one are held.
/// After each paid answer `checkpoint` gets `prev` with every answer so far, so that a stopped
/// run does not pay again. The result is merged in note order.
pub(crate) fn enrich_each<N: Borrow<Note> + Send>(
    cfg: &Config,
    base: Extraction,
    names: &[(String, String)],
    notes: impl IntoIterator<Item = N>,
    prev: Cache,
    workers: usize,
    checkpoint: &mut dyn FnMut(&Cache),
) -> Result<(Extraction, Cache), Error> {
    let Some(backend) = cfg.backend else {
        return Err(Error::NoBackend);
    };

    let prompt = backend.prompt();
    let lookup = Lookup::new(
        &prev,
        names.iter().map(|(id, file)| (id.as_str(), file.as_str())),
    );
    // By note number: the answers come in any order.
    let mut done: BTreeMap<usize, (String, Entry)> = BTreeMap::new();
    let mut saved: Option<Cache> = None;

    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel::<(Job, N, std::thread::Result<Result<Fragments, Error>>)>();
        let mut settle = |done: &mut BTreeMap<usize, (String, Entry)>| {
            let (job, note, reply) = rx.recv().expect("a sender is held");
            let note = note.borrow();
            let reply: Result<Fragments, Error> = reply.unwrap_or_else(|p| resume_unwind(p));
            let mut refused = false;
            let answer = reply
                .map_err(|e| {
                    refused = matches!(e, Error::Refused(_));
                    e.to_string()
                })
                .and_then(|f| {
                    let (nodes, edges) = sanitize(note, f.nodes, f.edges);
                    valid(Entry {
                        hash: job.hash.clone(),
                        file: note.file.clone(),
                        text_hash: job.text_hash.clone(),
                        nodes,
                        edges,
                        hyperedges: sanitize_hyperedges(note, f.hyperedges),
                    })
                });
            let (entry, paid) = match answer {
                Ok(entry) => (entry, true),
                Err(why) => {
                    skip(note, &why);
                    // D-465: the last extraction stands, under its old hash, so that the note is
                    // tried again. A refused file is not (D-486): what there is, if anything, is
                    // cached under the new hash.
                    let old = job.last.and_then(|e| valid(checked(note, &e)).ok());
                    if refused {
                        let entry = Entry {
                            hash: job.hash,
                            file: note.file.clone(),
                            text_hash: job.text_hash,
                            ..old.unwrap_or_default()
                        };
                        (entry, true)
                    } else {
                        let Some(e) = old else {
                            return;
                        };
                        (e, false)
                    }
                }
            };
            if paid {
                let cache = saved.get_or_insert_with(|| {
                    // The entries of this run that cost nothing, such as a renamed note's.
                    let mut cache = prev.clone();
                    for (id, e) in done.values() {
                        put(&mut cache, id, e.clone());
                    }
                    cache
                });
                put(cache, &note.id, entry.clone());
                // ponytail: the whole file after each answer; batch it if a large corpus shows it.
                checkpoint(cache);
            }
            done.insert(job.at, (note.id.clone(), entry));
        };

        let mut running = 0;
        for (at, item) in notes.into_iter().enumerate() {
            let note = item.borrow();
            if is_sensitive(&note.file) || note.content.len() > MAX_NOTE_BYTES {
                continue;
            }
            let Some(body) = body(note) else {
                // D-465: the last extraction of a note that cannot be read stands.
                if let Some(Ok(e)) = lookup.get(note).map(|e| valid(checked(note, &e))) {
                    done.insert(at, (note.id.clone(), e));
                }
                continue;
            };
            let hash = note_hash(&prompt, &body);
            let text_hash = hash_bytes(&body);
            drop(body);
            let last = lookup.get(note);
            if let Some(e) = last.as_deref().filter(|e| e.hash == hash) {
                match valid(Entry {
                    text_hash,
                    ..checked(note, e)
                }) {
                    Ok(e) => {
                        done.insert(at, (note.id.clone(), e));
                    }
                    Err(why) => skip(note, &why),
                }
                continue;
            }
            if running >= workers.max(1) {
                settle(&mut done);
                running -= 1;
            }
            let job = Job {
                at,
                hash,
                text_hash,
                last,
            };
            let tx = tx.clone();
            scope.spawn(move || {
                // A panic is sent too: with no reply the run has no end.
                let reply = catch_unwind(AssertUnwindSafe(|| backend.extract(item.borrow())));
                // The receiver is gone only when the run is over.
                let _ = tx.send((job, item, reply));
            });
            running += 1;
        }
        for _ in 0..running {
            settle(&mut done);
        }
    });

    let mut new_cache = Cache::new();
    let mut entries = Vec::new();
    for (id, entry) in done.into_values() {
        new_cache.insert(id, entry.clone());
        entries.push(entry);
    }
    Ok((merge(base, entries), new_cache))
}

/// What a request of [`enrich_each`] keeps for its answer.
struct Job<'a> {
    /// The number of the note.
    at: usize,
    hash: String,
    text_hash: String,
    last: Option<Cow<'a, Entry>>,
}

/// Adds `entry` to a checkpoint. The entry of another file under `id` can be of a note that is
/// still to come (#826), so it stays under another key.
fn put(cache: &mut Cache, id: &str, entry: Entry) {
    let file = entry.file.clone();
    if let Some(old) = cache.insert(id.to_string(), entry)
        && !old.file.is_empty()
        && old.file != file
    {
        let mut key = format!("{id}\0");
        while cache.contains_key(&key) {
            key.push('\0');
        }
        cache.insert(key, old);
    }
}

fn note_hash(prompt: &str, body: &[u8]) -> String {
    hash_bytes(&[prompt.as_bytes(), b"\0", body].concat())
}

/// Whether `cache`, as [`enrich`] returned it, holds every note it reads as that note is now. A
/// note the backend or the validation refused is missing, or under its old hash (D-465).
pub fn complete(
    prompt: &str,
    notes: impl IntoIterator<Item = impl Borrow<Note>>,
    cache: &Cache,
) -> bool {
    notes.into_iter().all(|n| {
        let n = n.borrow();
        is_sensitive(&n.file)
            || n.content.len() > MAX_NOTE_BYTES
            || body(n).is_some_and(|b| {
                cache
                    .get(&n.id)
                    .is_some_and(|e| e.hash == note_hash(prompt, &b))
            })
    })
}

/// Upstream keeps the semantic layer on an AST-only update (#444): the cached fragments of every
/// note that is still there, changed or not, with no backend. Returns the enriched extraction and
/// the entries used.
pub fn replay(base: Extraction, notes: &[Note], prev: &Cache) -> (Extraction, Cache) {
    replay_each(base, &names(notes), notes, prev)
}

/// [`replay`] over notes that are read one at a time; `names` is the id and file of them all.
pub(crate) fn replay_each(
    base: Extraction,
    names: &[(String, String)],
    notes: impl IntoIterator<Item = impl Borrow<Note>>,
    prev: &Cache,
) -> (Extraction, Cache) {
    let mut used = Cache::new();
    let lookup = Lookup::new(
        prev,
        names.iter().map(|(id, file)| (id.as_str(), file.as_str())),
    );
    let mut entries = Vec::new();
    for note in notes {
        let note = note.borrow();
        let Some(e) = lookup.get(note) else {
            continue;
        };
        if is_sensitive(&note.file) {
            continue;
        }
        let entry = match valid(checked(note, &e)) {
            Ok(entry) => entry,
            Err(why) => {
                skip(note, &why);
                continue;
            }
        };
        used.insert(note.id.clone(), entry.clone());
        entries.push(entry);
    }
    (merge(base, entries), used)
}

/// What the hashes of `note` cover: its text, or the bytes of its media file.
fn body(note: &Note) -> Option<Cow<'_, [u8]>> {
    match &note.media {
        None => Some(Cow::Borrowed(note.content.as_bytes())),
        Some(m) => std::fs::read(&m.path).ok().map(Cow::Owned),
    }
}

fn names(notes: &[Note]) -> Vec<(String, String)> {
    notes
        .iter()
        .map(|n| (n.id.clone(), n.file.clone()))
        .collect()
}

/// Finds the cache entry of each note.
pub(crate) struct Lookup<'a> {
    prev: &'a Cache,
    /// File to cache key, of the entries that have a file.
    files: HashMap<&'a str, &'a str>,
    /// The ids of the notes.
    ids: HashSet<&'a str>,
    /// The files of the notes.
    notes: HashSet<&'a str>,
}

impl<'a> Lookup<'a> {
    /// `names` is the id and file of every note.
    pub(crate) fn new(
        prev: &'a Cache,
        names: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Self {
        let (ids, notes) = names.into_iter().unzip();
        Lookup {
            prev,
            files: prev
                .iter()
                .filter(|(_, e)| !e.file.is_empty())
                .map(|(k, e)| (e.file.as_str(), k.as_str()))
                .collect(),
            ids,
            notes,
        }
    }

    /// The entry of `note`, with its edges from the note's id: the one of its file (#826), or
    /// the one of its id when that entry's file is gone and the text is the same (a rename that
    /// keeps the id, `foo.mdx` to `foo.md`). An entry with no file is matched by id. For a page with a salted id (#810) that is also the
    /// plain id, unless another note has it.
    pub(crate) fn get(&self, note: &Note) -> Option<Cow<'a, Entry>> {
        let own = self.prev.get(&note.id);
        if let Some(e) = own.filter(|e| e.file == note.file) {
            return Some(Cow::Borrowed(e));
        }
        let e = match self.files.get(note.file.as_str()) {
            Some(&key) => &self.prev[key],
            None => match own.filter(|e| e.file.is_empty() || self.renamed(e, note)) {
                Some(e) => return Some(Cow::Borrowed(e)),
                None => {
                    let ext = gostd::filepath::ext(&note.file);
                    let plain = make_id(&[note.file.strip_suffix(ext).unwrap_or(&note.file)]);
                    if self.ids.contains(plain.as_str()) {
                        return None;
                    }
                    self.prev.get(&plain).filter(|e| e.file.is_empty())?
                }
            },
        };
        let mut e = e.clone();
        for edge in &mut e.edges {
            edge.source = (&note.id).into();
        }
        Some(Cow::Owned(e))
    }

    fn renamed(&self, e: &Entry, note: &Note) -> bool {
        !self.notes.contains(e.file.as_str())
            && body(note).is_some_and(|b| e.text_hash == hash_bytes(&b))
    }
}

/// A cache entry whose hash was not checked: the cache file is in the tree, so it is sanitized
/// again. A concept that an older version cached without its `+` and `#` takes its id of now.
fn checked(note: &Note, e: &Entry) -> Entry {
    let (mut nodes, mut edges) = sanitize(note, e.nodes.clone(), e.edges.clone());
    let mut hyperedges = sanitize_hyperedges(note, e.hyperedges.clone());
    let ids: HashMap<String, String> = nodes.iter().filter_map(respelled).collect();
    remap_members(&mut hyperedges, &ids);
    let nodes_at = nodes.iter_mut().map(|n| &mut n.id);
    for id in nodes_at.chain(edges.iter_mut().map(|e| &mut e.target)) {
        if let Some(new) = ids.get(id.as_str()) {
            *id = new.into();
        }
    }
    Entry {
        hash: e.hash.clone(),
        file: note.file.clone(),
        text_hash: e.text_hash.clone(),
        nodes,
        edges,
        hyperedges,
    }
}

/// The id of `n` and its id of now, for a concept that an older version wrote without its `+`
/// and `#` (#903).
pub(crate) fn respelled(n: &Node) -> Option<(String, String)> {
    let new = concept_id(&n.label);
    (n.file_type == CONCEPT_TYPE && n.id != new && n.id == make_id(&["concept", &n.label]))
        .then(|| (n.id.to_string(), new))
}

/// Upstream `_normalize_hyperedge_members` and `_fold_confidence` (`build.py`): each object's
/// member list under `nodes` as distinct ids, INFERRED or AMBIGUOUS, sourced from the note. One
/// with no member is dropped. Members that are not nodes are dropped when the graph is built
/// ([`crate::model::Graph::set_hyperedges`]).
fn sanitize_hyperedges(note: &Note, hyperedges: Vec<Value>) -> Vec<Value> {
    hyperedges
        .into_iter()
        .filter_map(|mut h| {
            let Value::Object(m) = &mut h else {
                return None;
            };
            let list = ["nodes", "members", "node_ids"]
                .iter()
                .find_map(|k| match m.get(*k) {
                    Some(Value::Array(a)) => Some(a),
                    _ => None,
                })?;
            let mut seen = HashSet::new();
            let members: Vec<Value> = list
                .iter()
                .filter_map(|v| match v {
                    Value::String(s) => Some(s),
                    Value::Object(o) => match o.get("id") {
                        Some(Value::String(s)) => Some(s),
                        _ => None,
                    },
                    _ => None,
                })
                .filter(|s| !s.is_empty() && seen.insert((*s).clone()))
                .map(|s| Value::String(s.clone()))
                .collect();
            if members.is_empty() {
                return None;
            }
            m.remove("members");
            m.remove("node_ids");
            let confidence = match m.get("confidence") {
                Some(Value::String(c)) if c == "AMBIGUOUS" => "AMBIGUOUS",
                _ => "INFERRED",
            };
            for (k, v) in [("confidence", confidence), ("source_file", &note.file)] {
                m.insert(k.to_string(), Value::String(v.to_string()));
            }
            m.insert("nodes".to_string(), Value::Array(members));
            Some(h)
        })
        .collect()
}

/// The fragment, or why [`validate_fragment`] refuses it (D-470).
fn valid(entry: Entry) -> Result<Entry, String> {
    let errors = validate_fragment(&entry.nodes, &entry.edges);
    if errors.is_empty() {
        Ok(entry)
    } else {
        Err(errors[..errors.len().min(3)].join("; "))
    }
}

fn skip(note: &Note, why: &dyn fmt::Display) {
    // Go ignores the write error of Fprintf(os.Stderr, ...).
    let _ = writeln!(
        std::io::stderr(),
        "  semantic: skipped {} ({why})",
        note.file
    );
}

/// Go `sanitize` (semantic.go:163): coerces a backend's raw output into safe semantic fragments.
/// Every emitted node is a concept/rationale node (file_type forced so it can never masquerade as
/// a code node); every edge is from the note, carries a valid semantic relation and an
/// INFERRED|AMBIGUOUS confidence. Anything else is dropped. Endpoint existence is enforced later
/// in [`collect`].
fn sanitize(note: &Note, nodes: Vec<Node>, edges: Vec<Edge>) -> (Vec<Node>, Vec<Edge>) {
    let mut out_n = Vec::new();
    for mut n in nodes {
        if n.id.is_empty() {
            continue;
        }
        if n.file_type != RATIONALE_TYPE {
            n.file_type = CONCEPT_TYPE.into();
        }
        // Concept/rationale nodes are model inferences, not file-located facts: strip any source
        // provenance a backend invented (computed_name, which can carry the model's rationale
        // text, is kept).
        n.source_file = Text::EMPTY;
        n.source_location = Text::EMPTY;
        out_n.push(n);
    }
    let mut out_e = Vec::new();
    for mut e in edges {
        if !VALID_RELATIONS.contains(&e.relation.as_str()) {
            continue;
        }
        if e.source != note.id {
            // edges originate from the note being read
            continue;
        }
        if e.confidence != Confidence::AMBIGUOUS {
            e.confidence = Confidence::INFERRED;
        }
        // Strip any source-file provenance a backend invented; the type-only flag rides the
        // location bits and is kept.
        let type_only = e.type_only();
        e.source_file = File::default();
        e.source_location = Loc::default();
        e.set_type_only(type_only);
        out_e.push(e);
    }
    (out_n, out_e)
}

/// Adds the layer of `entries`, in their order, to `base`. A concept whose id a node of the core
/// holds takes a salted id (#824: the concept "flux" and the page `concept/flux.md` are both
/// `concept_flux`), in every entry: an entry can link a concept that another entry carries. The
/// entries themselves stay as they are, so the cache does not outlive the collision.
fn merge(mut base: Extraction, entries: Vec<Entry>) -> Extraction {
    // IDs of the deterministic core. An emitted edge may only target one of them or a concept
    // node emitted this run.
    let known: HashSet<&str> = base.nodes.iter().map(|n| n.id.as_str()).collect();
    let salted: HashMap<Text, Text> = entries
        .iter()
        .flat_map(|e| &e.nodes)
        .filter(|n| known.contains(n.id.as_str()))
        .map(|n| (n.id, (&salt_id(&n.id, CONCEPT_TYPE)).into()))
        .collect();
    let (mut add_nodes, mut add_edges) = (Vec::new(), Vec::new());
    let mut emitted = HashSet::new();
    for mut entry in entries {
        for id in entry
            .nodes
            .iter_mut()
            .map(|n| &mut n.id)
            .chain(entry.edges.iter_mut().map(|e| &mut e.target))
        {
            if let Some(&new) = salted.get(id) {
                *id = new;
            }
        }
        collect(
            &mut add_nodes,
            &mut add_edges,
            &mut emitted,
            &known,
            &entry.nodes,
            &entry.edges,
        );
    }
    base.nodes.extend(add_nodes);
    base.edges.extend(add_edges);
    base
}

/// The concept ids that [`merge`] salted: the plain id of each concept of `used` whose salted id
/// `out` has. A hyperedge names its members by the plain ids.
pub(crate) fn salted_ids<'a>(
    out: &Extraction,
    used: impl Iterator<Item = &'a Entry>,
) -> HashMap<String, String> {
    let ids: HashSet<&str> = out.nodes.iter().map(|n| n.id.as_str()).collect();
    used.flat_map(|e| &e.nodes)
        .filter_map(|n| {
            let new = salt_id(&n.id, CONCEPT_TYPE);
            ids.contains(new.as_str()).then(|| (n.id.to_string(), new))
        })
        .collect()
}

/// Go `collect` (semantic.go:204): folds one note's sanitized fragments into the run
/// accumulators. Appends each concept node once (never overwriting a deterministic node), then
/// keeps only edges whose target resolves to a known core node or a concept node emitted this run,
/// dropping danglers so the additive layer cannot introduce a phantom endpoint. Go returns the
/// accumulators and takes an unused `note`; here they are `&mut` and `note` is dropped.
fn collect(
    add_nodes: &mut Vec<Node>,
    add_edges: &mut Vec<Edge>,
    emitted: &mut HashSet<String>,
    known: &HashSet<&str>,
    nodes: &[Node],
    edges: &[Edge],
) {
    for n in nodes {
        if known.contains(n.id.as_str()) || emitted.contains(n.id.as_str()) {
            continue; // concept already added (`merge` moved it off a deterministic node's id)
        }
        emitted.insert(n.id.to_string());
        add_nodes.push(n.clone());
    }
    for e in edges {
        if !known.contains(e.target.as_str()) && !emitted.contains(e.target.as_str()) {
            continue; // dangling: target is neither core nor an emitted concept
        }
        add_edges.push(e.clone());
    }
}
