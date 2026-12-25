//! Port of `bedrock.go`: the Bedrock-backed [`Backend`] and `parseConcepts`.
//!
//! Go's `bedrockModel`, `conceptTool`, `systemPrompt` and `notePrompt` (with its `MaxNoteBytes`
//! cut) build the request; they live in the `bedrock` crate (`MODEL`, `request_body`), which
//! `record_concepts` calls with the note's path and content.

use std::collections::HashSet;
use std::io::Write;
use std::sync::Once;

use gostd::json::Value;

use super::semantic::{Backend, CONCEPT_TYPE, Error, Fragments, Note, VALID_RELATIONS};
use crate::graph::norm;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Node, rel};
use crate::security::redact_secrets;

/// Go `ambiguousScore` (bedrock.go:22): the score floor below which a semantic edge is recorded
/// AMBIGUOUS rather than INFERRED.
const AMBIGUOUS_SCORE: f64 = 0.5;

/// Go `concept` (bedrock.go:67): one item the model returns through the record_concepts tool.
#[derive(Default)]
struct Concept {
    name: String,
    relation: String,
    score: f64,
}

gostd::json_fields!(decode Concept, "semantic.concept", {
    name => "name",
    relation => "relation",
    score => "score",
});

/// Go `conceptsPayload` (bedrock.go:73).
#[derive(Default)]
struct ConceptsPayload {
    concepts: Vec<Concept>,
    /// Read by hand: a bad shape drops the hyperedge, not the note.
    hyperedges: Value,
}

gostd::json_fields!(decode ConceptsPayload, "semantic.conceptsPayload", {
    concepts => "concepts",
    hyperedges => "hyperedges",
});

/// Go `BedrockBackend` (bedrock.go:78): Anthropic Claude on Amazon Bedrock, over
/// `bedrock::Client::record_concepts`.
pub struct BedrockBackend {
    client: ::bedrock::Client,
}

impl BedrockBackend {
    /// Go `NewBedrockBackend` (bedrock.go:86): `region` defaults to `us-east-1` when empty. Error
    /// text `bedrock: <err>`. Go takes a `context.Context` for credential resolution; it is
    /// dropped (no cancellation in this API).
    pub fn new(region: &str) -> Result<BedrockBackend, Error> {
        let region = if region.is_empty() {
            "us-east-1"
        } else {
            region
        };
        let client = ::bedrock::Client::new(::bedrock::Config::new(region))
            .map_err(|e| Error::Msg(format!("bedrock: {e}")))?;
        Ok(BedrockBackend { client })
    }
}

impl Backend for BedrockBackend {
    /// Go `Name` (bedrock.go:97).
    fn name(&self) -> &str {
        "bedrock"
    }

    /// The request for an empty note: the model, the system prompt and the tool schema.
    fn prompt(&self) -> String {
        ::bedrock::request_body("", b"")
    }

    /// Go `Extract` (bedrock.go:102): asks Claude to record the concepts the note is about and
    /// turns the tool call into concept nodes and edges. A note with no usable tool call yields
    /// nothing rather than an error. Go checks `ctx` only inside the SDK call; it is dropped.
    /// Credentials are redacted here, as in upstream `_wrap_untrusted`: the cache hashes the note
    /// as it is on disk.
    fn extract(&self, n: &Note) -> Result<Fragments, Error> {
        let reply = match &n.media {
            None => (self.client).record_concepts(&n.file, &redact_secrets(&n.content)),
            Some(m) => {
                let data = std::fs::read(&m.path).map_err(|e| Error::Msg(e.to_string()))?;
                self.client
                    .record_media_concepts(&n.file, m.media_type, &data)
            }
        };
        match reply {
            Err(e) => Err(invoke_error(n.media.is_some(), &e)),
            Ok(Some(raw)) => parse_concepts(n, raw.as_bytes()),
            Ok(None) => Ok(Fragments::default()),
        }
    }
}

const FILE_FAULTS: [&str; 11] = [
    "image.source.base64",
    "document.source.base64",
    "could not process image",
    "could not process pdf",
    "the pdf specified",
    "pdf pages",
    "password protected",
    "password-protected",
    "image dimensions",
    "image exceeds",
    "prompt is too long",
];

/// A 400 or 413 for a media file is about the file (truncated, encrypted, too large) only when
/// the body says so; the account, the model or a gateway give the same statuses.
pub(super) fn invoke_error(media: bool, e: &::bedrock::Error) -> Error {
    let msg = format!("bedrock invoke: {e}");
    match e {
        ::bedrock::Error::Api(a) if media && matches!(a.status, 400 | 413) => {
            let body = a.body.to_ascii_lowercase();
            if FILE_FAULTS.iter().any(|f| body.contains(f)) {
                return Error::Refused(msg);
            }
            static SAID: Once = Once::new();
            SAID.call_once(|| {
                let _ = writeln!(
                    std::io::stderr(),
                    "  semantic: a 400 or 413 reply that does not name the file is not cached; such files are sent again on the next build"
                );
            });
            Error::Msg(msg)
        }
        _ => Error::Msg(msg),
    }
}

/// The id of the concept `name`. The signs that tell `C`, `C++` and `C#` apart are spelled out:
/// `make_id` drops them (#903).
pub(super) fn concept_id(name: &str) -> String {
    let words = norm(name);
    if !words.contains(['+', '#']) {
        return make_id(&["concept", name]);
    }
    let words = words.replace('+', "plus").replace('#', "sharp");
    make_id(&["concept", &words])
}

/// Go `parseConcepts` (bedrock.go:142): converts the record_concepts tool input into concept
/// nodes and the note's edges. Each concept becomes a stable concept node (id via `concept_id`, so
/// notes naming the same concept converge on one node) and an edge from the note carrying the
/// relation and score. Unknown relations are dropped; low-score edges are AMBIGUOUS. Malformed
/// JSON is `bedrock: bad tool output: <err>` so the caller skips the note.
pub(super) fn parse_concepts(n: &Note, raw: &[u8]) -> Result<Fragments, Error> {
    let p: ConceptsPayload = gostd::json::unmarshal(raw)
        .map_err(|e| Error::Msg(format!("bedrock: bad tool output: {e}")))?;
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for c in p.concepts {
        if c.name.is_empty() || !VALID_RELATIONS.contains(&c.relation.as_str()) {
            continue;
        }
        let id = concept_id(&c.name);
        if id.is_empty() {
            continue;
        }
        if seen.insert(id.clone()) {
            nodes.push(Node {
                id: (&id).into(),
                label: c.name.into(),
                file_type: CONCEPT_TYPE.into(),
                ..Node::default()
            });
        }
        let confidence = if c.score < AMBIGUOUS_SCORE {
            Confidence::AMBIGUOUS
        } else {
            Confidence::INFERRED
        };
        edges.push(Edge {
            source: (&n.id).into(),
            target: id.into(),
            relation: rel(&c.relation),
            confidence,
            confidence_score: c.score,
            ..Edge::default()
        });
    }
    let hyperedges = match &p.hyperedges {
        Value::Array(a) => a.iter().filter_map(hyperedge).collect(),
        _ => Vec::new(),
    };
    Ok(Fragments {
        nodes,
        edges,
        hyperedges,
    })
}

/// One `hyperedges` item of the tool input in upstream's shape (`llm.py`): an id from the label,
/// and the concept ids of the member names.
fn hyperedge(h: &Value) -> Option<Value> {
    let Value::Object(h) = h else { return None };
    let text = |k: &str| match h.get(k) {
        Some(Value::String(s)) => s.as_str(),
        _ => "",
    };
    let (label, relation) = (text("label"), text("relation"));
    let Some(Value::Array(names)) = h.get("nodes") else {
        return None;
    };
    let members = names.iter().filter_map(|m| match m {
        Value::String(name) => Some(Value::String(concept_id(name))),
        _ => None,
    });
    let score = match h.get("score") {
        Some(Value::Number(s)) => *s,
        _ => 0.0,
    };
    let confidence = if score < AMBIGUOUS_SCORE {
        "AMBIGUOUS"
    } else {
        "INFERRED"
    };
    let s = |v: &str| Value::String(v.to_string());
    let fields = [
        ("id", s(&make_id(&[label]))),
        ("label", s(label)),
        ("nodes", Value::Array(members.collect())),
        ("relation", s(relation)),
        ("confidence", s(confidence)),
        ("confidence_score", Value::Number(score)),
    ];
    Some(Value::Object(
        fields.map(|(k, v)| (k.to_string(), v)).into(),
    ))
}
