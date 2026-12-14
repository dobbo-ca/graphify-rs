//! Port of graphify-go `internal/graph`: assembles extraction output into the graph.

mod build;

pub(crate) use build::is_file_node_label;
pub use build::{build, build_parts};

#[cfg(test)]
mod tests;
