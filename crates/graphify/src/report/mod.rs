//! Port of graphify-go `internal/report`. Filled by graphify-rs-ihc.11 (plan Task 10).

#[allow(clippy::module_inception)]
mod report;

pub use report::{Corpus, generate, generate_excluding};

#[cfg(test)]
mod tests;
