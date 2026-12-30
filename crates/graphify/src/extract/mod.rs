//! Port of graphify-go `internal/extract`: the per-file extractors and the cross-file resolver.
//!
//! Shared API (plan Task 1): the `Result` types are fixed; the bodies come with
//! graphify-rs-ihc.16 (plan Task 15).
#![allow(dead_code, unused_variables, clippy::ptr_arg)]

mod apex;
mod bash;
mod blade;
mod blood;
mod bound_calls;
pub(crate) mod builder;
mod c;
mod cargo;
pub(crate) mod cobol;
mod commonlisp;
mod component;
mod cpp;
mod cpp_blank;
mod cpp_resolve;
mod csharp;
mod csharp_resolve;
mod css;
mod dart;
mod dispatch;
mod dm;
mod elixir;
mod erlang;
#[allow(clippy::module_inception)]
mod extract;
mod fortran;
mod golang;
mod groovy;
mod idsalt;
mod java;
mod java_fqn;
mod javascript;
mod jsmodules;
mod jsnew;
mod json;
mod json_resolve;
mod jsworkspace;
mod julia;
pub mod kinds;
mod kotlin;
mod kotlin_calls;
mod kotlin_chains;
mod liquid;
mod lua;
mod manifest;
mod markdown;
mod mcpconfig;
mod nested_calls;
mod nulllabel;
mod nulllabel_resolve;
mod objc;
mod scala_receivers;
pub(crate) use objc::is_objc;
mod ocaml;
mod pascal;
mod pascal_forms;
mod pascal_resolve;
mod php;
mod powershell;
mod python;
mod r;
mod razor;
mod resolve;
mod resultjson;
mod robot;
mod ruby;
mod rust;
mod scala;
mod shopify_json;
mod solidity;
mod sql;
pub(crate) use sql::is_schema_id;
mod swift;
mod terraform;
mod type_context;
mod vbnet;
mod verilog;
mod xaml;
mod xmlproj;
mod yaml;
mod zig;

pub use cargo::introspect_cargo;
pub(crate) use cargo::introspect_cargo_in;
pub(crate) use css::theme_state;
pub(crate) use extract::is_cpp_header;
pub use extract::{
    Call, Def, Imp, ImportAlias, LabelInputs, MdRef, ModInvoke, ModRef, NullLabelRef, Result,
    SegVal, TypeRef, file, file_from_bytes,
};
pub use manifest::introspect_manifests;
pub(crate) use markdown::headings as markdown_headings;
pub use mcpconfig::is_mcp_config_path;
pub(crate) use resolve::bind_embeds;
pub use resolve::{join, resolve, resolve_parts};
pub(crate) use xaml::deps_digest;
pub use xaml::set_scan;

#[cfg(test)]
mod tests;
