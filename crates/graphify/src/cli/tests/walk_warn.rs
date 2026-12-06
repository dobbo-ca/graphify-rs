//! D-119 (graphify-rs-0gc.67): the build summary's unclassified-corpus warning and the list of
//! ignored paths. Upstream `test_rebuild_code_warns_loudly_when_most_of_the_corpus_is_unclassified`.

use std::path::Path;

use super::cmd_build;
use super::core_util::write_tree;
use crate::cli::maintenance::maint_util::args;
use crate::testutil::TempDir;

/// stderr of `build <root>`.
fn build_stderr(root: &Path) -> String {
    let (mut out, mut err) = (Vec::<u8>::new(), Vec::<u8>::new());
    let a = args(&[root.to_str().expect("UTF-8 temp path")]);
    if let Err(e) = cmd_build(&a, &mut out, &mut err) {
        panic!("build: {e}");
    }
    String::from_utf8(err).expect("stderr is UTF-8")
}

/// `n` files `f<i>.xyzq` (no extractor) plus a `m.py`.
fn unclassified_tree(root: &Path, n: usize) {
    let names: Vec<String> = (1..=n).map(|i| format!("f{i}.xyzq")).collect();
    let mut files: Vec<(&str, &str)> = names.iter().map(|f| (f.as_str(), "x\n")).collect();
    files.push(("m.py", "def f():\n    pass\n"));
    write_tree(root, &files);
}

// The bead fixture v102r/unc: 25 of 26 files seen are unclassified.
#[test]
// cli test (ihc.20): needs resolve
fn test_build_warns_when_most_of_the_corpus_is_unclassified() {
    let root = TempDir::new();
    unclassified_tree(root.path(), 25);
    let stderr = build_stderr(root.path());
    assert!(
        stderr.contains(
            "[graphify] warning: 25 of 26 files seen (96%) have no supported extractor and are missing from this graph entirely."
        ),
        "stderr = {stderr:?}"
    );
}

// Below 20 files the count alone is routine: no warning.
#[test]
// cli test (ihc.20): needs resolve
fn test_build_no_warning_below_twenty_unclassified() {
    let root = TempDir::new();
    unclassified_tree(root.path(), 19);
    let stderr = build_stderr(root.path());
    assert!(
        stderr.contains("19 file(s) skipped") && !stderr.contains("files seen"),
        "stderr = {stderr:?}"
    );
}

// Ignored paths are listed sorted and capped at three, with a hint.
#[test]
// cli test (ihc.20): needs resolve
fn test_build_lists_ignored_paths() {
    let root = TempDir::new();
    write_tree(
        root.path(),
        &[
            (".gitignore", "d*/\nz.py\n"),
            ("a.py", "def a():\n    pass\n"),
            ("d1/x.py", "def x():\n    pass\n"),
            ("d2/x.py", "def x():\n    pass\n"),
            ("d3/x.py", "def x():\n    pass\n"),
            ("z.py", "def z():\n    pass\n"),
        ],
    );
    let stderr = build_stderr(root.path());
    assert!(
        stderr.contains(
            "4 path(s) ignored by ignore rules (pruned directories count once): 'd1/', 'd2/', 'd3/' (+1 more)\n"
        ) && stderr.contains("Review .gitignore"),
        "stderr = {stderr:?}"
    );
}

// Ignored files with no extractor are ignored, not unclassified (upstream order): no warning,
// and they are listed.
#[test]
// cli test (ihc.20): needs resolve
fn test_build_ignored_unclassified_files_do_not_warn() {
    let root = TempDir::new();
    let names: Vec<String> = (1..=25).map(|i| format!("f{i}.xyzq")).collect();
    let mut files: Vec<(&str, &str)> = names.iter().map(|f| (f.as_str(), "x\n")).collect();
    files.push((".gitignore", "*.xyzq\n"));
    files.push(("m.py", "def f():\n    pass\n"));
    write_tree(root.path(), &files);
    let stderr = build_stderr(root.path());
    assert!(
        !stderr.contains("files seen") && stderr.contains("25 path(s) ignored by ignore rules"),
        "stderr = {stderr:?}"
    );
}
