//! Port of graphify-go `internal/graph`: assembles extraction output into the graph.

mod build;

pub use build::{build, build_parts};
pub(crate) use build::is_file_node_label;

#[cfg(test)]
mod tests;
