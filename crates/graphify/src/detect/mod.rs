//! Port of graphify-go `internal/detect`: the corpus walk, ignore files and sensitive files.

#[allow(clippy::module_inception)]
mod detect;
mod gitignore;

pub(crate) use detect::dir_names;
pub(crate) use detect::doc_node_ids;
pub(crate) use detect::parse_language;
pub use detect::{
    Error, SUPPORTED_EXTENSIONS, WalkReport, collect_files, collect_files_report,
    collect_manifests, go_lossy, is_document, is_lock_file, is_sensitive, shebang_ext,
};
pub(crate) use detect::{Scope, collect_files_in_scope, collect_manifests_in, is_dotfile};
pub(crate) use detect::{graphify_out_env, graphify_out_name};
pub(crate) use gitignore::{git_may_fetch, hardened_git, output_within};

#[cfg(test)]
mod tests;
