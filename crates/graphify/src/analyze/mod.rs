//! Port of graphify-go `internal/analyze`. Filled by graphify-rs-ihc.10 (plan Task 9).

#[allow(clippy::module_inception)]
mod analyze;
mod questions;

pub use analyze::{
    Cycle, GodNode, Surprise, god_nodes, god_nodes_by, import_cycles, link_degrees, surprising,
};
pub(crate) use analyze::{UPSTREAM_CODE_EXTS, is_real_node, method_ids};
pub use questions::{Question, isolated_nodes, suggest_questions};
pub(crate) use questions::{bridge_scores, questions_from};

#[cfg(test)]
mod tests;
