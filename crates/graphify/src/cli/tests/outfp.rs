//! Port of `outfp_test.go`: `TestOutFPChangesWithBinary` and `TestSigOfSeesReplacedFile` here.
//! `TestNoChangeUpdateSkipsWrites`, `TestChangedInputsTakeFullPath` (10 `t.Run` cases) and
//! `TestOverBudgetUpdateRepeatsWarning` set `GRAPHIFY_MTIME_GRANULARITY_MS=0` for whole runs, so
//! they run the binary (`crates/graphify/tests/cli_outfp.rs`).

use super::{out_fp_with, sig_of};
use crate::cli::maintenance::maint_util::git_run;
use crate::detect::WalkReport;
use crate::testutil::TempDir;

// Go `fpRoot` makes a committed git repo; `outFP` reads only its path here.
#[test]
fn test_out_fp_changes_with_binary() {
    let root = TempDir::new();
    git_run(root.path(), &["init", "-q"]);
    let r = root.path().to_str().expect("UTF-8 temp path");
    let walk = WalkReport::default();
    let a = out_fp_with(super::bin_id(), r, &walk, "c", "");
    assert!(
        out_fp_with("other", r, &walk, "c", "") != a,
        "fingerprint ignores binary identity"
    );
}

// An ignore rule moves a file out of `unclassified` only, and the report names that count.
#[test]
fn test_out_fp_changes_with_unclassified() {
    let root = TempDir::new();
    let r = root.path().to_str().expect("UTF-8 temp path");
    let mut walk = WalkReport::default();
    let a = out_fp_with("bin", r, &walk, "c", "");
    walk.unclassified.insert(".lean".to_string(), 1);
    assert!(
        out_fp_with("bin", r, &walk, "c", "") != a,
        "fingerprint ignores unclassified files"
    );
}

#[test]
fn test_sig_of_sees_replaced_file() {
    let dir = TempDir::new();
    let p = dir.write("g", b"a");
    let s = sig_of(&p);
    dir.write("g", b"bb");
    assert!(
        sig_of(&p) != s && sig_of(&dir.join("gx")).is_empty(),
        "sig did not change"
    );
}

// D-172: switching GRAPHIFY_PRETTY_JSON must change the fingerprint so `update` rewrites graph.json.
#[test]
fn test_out_flags_include_json_form() {
    for no_manifests in [true, false] {
        let r = [crate::extract::Result::default()];
        assert!(
            super::out_flags_in(true, no_manifests, false, false, &r)
                != super::out_flags_in(false, no_manifests, false, false, &r),
            "json form missing from out_flags (no_manifests={no_manifests})"
        );
    }
}

#[test]
fn test_out_fp_records_the_theme_of_the_walk() {
    let root = TempDir::new();
    root.write("layout/theme.liquid", b"");
    root.write(".gitignore", b"assets/bundle.js\n");
    let walk = || crate::detect::collect_files_report(root.path(), 1).expect("walk");
    let r = root.path().to_str().expect("utf8");
    let before = walk();
    let a = out_fp_with("bin", r, &before, "c", "");
    root.write("assets/bundle.js", b"x");
    assert_eq!(out_fp_with("bin", r, &before, "c", ""), a);
    assert!(out_fp_with("bin", r, &walk(), "c", "") != a);
}
