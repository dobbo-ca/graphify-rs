//! Port of graphify-go `internal/graph`: assembles extraction output into the graph.

mod build;
mod dedup;
mod fuzzy;
mod minhash;

pub(crate) use build::is_file_node_label;
pub use build::{build, build_parts};
pub(crate) use dedup::norm;
pub use dedup::{dedup, remap_members};

#[cfg(test)]
mod tests;
