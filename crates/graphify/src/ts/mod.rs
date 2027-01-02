//! Port of graphify-go `internal/ts`: the parser pool and the parse budget over arborist-rs.
//! Filled by graphify-rs-ihc.15 (plan Task 14). The
//! signatures are shared API.
#[allow(clippy::module_inception)]
mod ts;

pub(crate) use ts::{MAX_DEPTH, too_deep_line};
pub use ts::{budget, limit, parse, with_budget};

#[cfg(test)]
mod tests;
