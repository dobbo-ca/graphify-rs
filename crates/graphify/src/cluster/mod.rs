//! Port of graphify-go `internal/cluster`. Filled by graphify-rs-ihc.9 (plan Task 8).

#[allow(clippy::module_inception)]
mod cluster;
mod louvain;

pub use cluster::{
    Knobs, cluster, cluster_with, cohesion, label_communities_by_hub, node_community,
    remap_to_previous, scores,
};

#[cfg(test)]
pub(crate) mod tests;
