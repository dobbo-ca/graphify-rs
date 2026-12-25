//! Port of graphify-go `internal/model`: nodes, edges, the graph, and their JSON.

mod attributes;
mod code;
mod jsonenc;
#[allow(clippy::module_inception)]
mod model;
mod text;

pub use attributes::Attributes;
pub use code::{Confidence, File, Loc, Relation, conf, file_of, line, loc_of, rel};
pub use jsonenc::{append_json_float, append_json_string};
pub(crate) use model::read_attributes;
pub use model::{
    Edge, EdgeExtra, Extraction, Graph, JS_VALUE, MEMBER_VALUE, NO_NODE, NODE_KIND, Node, PY_VALUE,
    context_of, is_value,
};
pub use text::Text;

#[cfg(test)]
mod tests;
