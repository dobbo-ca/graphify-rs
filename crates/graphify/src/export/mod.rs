//! Port of graphify-go `internal/export`. Filled by graphify-rs-ihc.12 (plan Task 11).

mod callflow;
mod cypher;
#[allow(clippy::module_inception)]
mod export;
mod formats;
mod html;
mod html_large;
mod lenient;
mod obsidian;
mod okf;
mod oldnodes;
mod push;
mod svg;
mod tree;
mod view;
mod wiki;

pub(crate) use callflow::CALLFLOW_PAGE;
pub use callflow::{CallflowOptions, callflow_from_json};
pub use cypher::cypher_from_json;
pub(crate) use export::norm_label;
pub use export::{
    ERR_GRAPH_SHRINK, ERR_GRAPH_UNVERIFIABLE, Error, ShrinkGuard, check_shrink, guard_no_shrink,
    hyperedge_source, pretty_json, read_hyperedges, read_shrink_guard, to_json, walk_excluded,
    write_communities,
};
pub use formats::{csv_from_json, dot_from_json, graphml_from_json};
pub(crate) use html::HTML_PAGE;
pub use html::{Html, MAX_NODES_FOR_VIZ, html_from_graph, html_from_json};
pub(crate) use html_large::HTML_LARGE_PAGE;
pub(crate) use lenient::decode_graph;
pub use obsidian::obsidian_from_json;
pub(crate) use obsidian::yaml;
pub use okf::okf_from_json;
pub use push::{push_to_falkordb, push_to_neo4j};
pub use svg::svg_from_json;
pub use tree::tree_from_json;
pub use view::prune_labels;
pub(crate) use wiki::md;
#[cfg(test)]
pub(crate) use wiki::md_files;
pub use wiki::{wiki_from_json, wiki_gods};

#[cfg(test)]
mod tests;
