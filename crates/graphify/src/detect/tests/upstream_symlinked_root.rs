//! Upstream graphify 0.9.126 #4624 (`tests/test_symlinked_root_source_file.py`, D-163): a scan
//! root reached through a symlink is the same corpus as its target, with repo-relative paths.
//! Go's `WalkDir` lstats the root and never descends into a symlink.

use std::os::unix::fs::symlink;

use super::must_write;
use crate::detect::{collect_files, collect_manifests};
use crate::testutil::TempDir;

const PAGE: &str = "export default function ListPage() {\n  return helper();\n}\nfunction helper() {\n  return 1;\n}\n";

/// `tmp/real` with two same-named pages and a manifest, and `tmp/link -> real`.
fn linked_root() -> (TempDir, std::path::PathBuf) {
    let d = TempDir::new();
    let real = d.join("real");
    must_write(&real.join("web/app/a/page.tsx"), PAGE);
    must_write(&real.join("web/app/b/page.tsx"), PAGE);
    must_write(&real.join("pyproject.toml"), "[project]\nname = \"x\"\n");
    let link = d.join("link");
    symlink(&real, &link).expect("symlink");
    (d, link)
}

/// `test_same_basename_files_stay_distinct_under_a_symlinked_root`.
#[test]
fn symlinked_root_lists_repo_relative_files() {
    let (_d, link) = linked_root();
    let mut got = collect_files(&link).expect("collect");
    got.sort();
    assert_eq!(got, ["web/app/a/page.tsx", "web/app/b/page.tsx"]);
}

#[test]
fn symlinked_root_lists_manifests() {
    let (_d, link) = linked_root();
    assert_eq!(
        collect_manifests(&link).expect("manifests"),
        ["pyproject.toml"]
    );
}

/// A symlinked root pointing at a file stays a non-directory: nothing to scan.
#[test]
fn symlink_to_a_file_is_not_a_root() {
    let d = TempDir::new();
    must_write(&d.join("f.py"), "x = 1\n");
    symlink(d.join("f.py"), d.join("l")).expect("symlink");
    assert!(collect_files(&d.join("l")).expect("collect").is_empty());
}

/// `test_prune_only_named_corpus_path` / `test_cli_exclusion_keeps_included_target` (#5273,
/// #5617): an in-root alias is its own corpus entry; excluding it leaves its target.
#[test]
fn alias_is_a_distinct_entry_and_exclusion_keeps_the_target() {
    let d = TempDir::new();
    must_write(&d.join("b.py"), "def beta():\n    return 2\n");
    symlink("b.py", d.join("link.py")).expect("symlink");
    let mut got = collect_files(d.path()).expect("collect");
    got.sort();
    assert_eq!(got, ["b.py", "link.py"]);
    must_write(&d.join(".graphifyignore"), "link.py\n");
    assert_eq!(collect_files(d.path()).expect("collect"), ["b.py"]);
}

#[test]
fn apm_manifests_are_collected() {
    let d = TempDir::new();
    must_write(&d.join("apm.yml"), "name: a\n");
    must_write(&d.join("sub/apm.yaml"), "name: b\n");
    assert_eq!(
        collect_manifests(d.path()).expect("manifests"),
        ["apm.yml", "sub/apm.yaml"]
    );
}
