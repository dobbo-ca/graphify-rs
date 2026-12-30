//! Port of graphify-go `internal/query`. Filled by graphify-rs-ihc.13 (plan Task 12).

mod affected;
mod ask;
mod diff;
mod global;
mod merge;
#[allow(clippy::module_inception)]
mod query;
mod validate;

pub use affected::{AffectedOptions, AffectedResult, affected, affected_seeds};
pub(crate) use ask::py_repr;
pub use ask::{NO_SEED_MATCH, ask, ask_cli, ask_with};
pub use diff::{DiffEdge, DiffNode, DiffResult, diff};
pub use global::{Added, Global, Merged, distinct_repo_tags, merge_graphs};
pub use merge::merge;
pub use query::{
    AmbiguousError, Context, ERR_NO_DIRECTED_PATH, Error, Explanation, Graph, GraphAttrs, Link,
    Match, MaxHopsError, Neighbor, Node, PathEdge, PathResult, SameNodeError, explain,
    is_section_node, load, path_edges, query, query_where, resolve_section,
};
pub(crate) use query::{edges_list, is_construction, prefer_named};
pub use validate::validate;

#[cfg(test)]
mod tests;
