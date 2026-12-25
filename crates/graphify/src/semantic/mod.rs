//! Port of graphify-go `internal/semantic`. Filled by graphify-rs-ihc.1 (plan Task 19).

mod bedrock;
mod cleanup;
mod office;
#[allow(clippy::module_inception)]
mod semantic;

pub use bedrock::BedrockBackend;
pub use cleanup::{MAX_EDGES, valid_id};
pub(crate) use office::{MAX_OFFICE_BYTES, office_text};
pub use semantic::{
    Backend, CONCEPT_TYPE, Cache, Config, Entry, Error, Fragments, MAX_NOTE_BYTES, Media, Note,
    RATIONALE_TYPE, complete, enrich, replay,
};
pub(crate) use semantic::{Lookup, enrich_each, replay_each, respelled, salted_ids};

#[cfg(test)]
mod tests;
