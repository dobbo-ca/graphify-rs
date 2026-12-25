//! `check-update` and `provider` (upstream `cli.py`, #446; D-493).

mod common;

use common::{TempDir, run_in};

#[test]
fn check_update_reports_the_flag_and_provider_registers_nothing() {
    let d = TempDir::new();
    let env = [("GRAPHIFY_OUT", ""), ("HOME", common::s(d.path()))];
    let run = |args: &[&str]| run_in(d.path(), args, &env);

    let r = run(&["check-update", "."]);
    assert_eq!((r.code, r.stdout.as_str()), (Some(0), ""), "{}", r.stderr);
    d.write("graphify-out/needs_update", "1");
    let r = run(&["check-update", "."]);
    assert_eq!(r.code, Some(0));
    assert!(
        r.stdout.contains("Pending non-code changes in "),
        "{}",
        r.stdout
    );
    assert_eq!(run(&["check-update"]).code, Some(1));
    let r = run(&["check-update", ""]);
    assert!(r.stdout.contains("Pending"), "{}{}", r.stdout, r.stderr);

    // A relative GRAPHIFY_OUT is read under <path>, not under the current directory.
    let out = [("GRAPHIFY_OUT", "out")];
    let pending = |path: &str| {
        let r = run_in(d.path(), &["check-update", path], &out);
        assert_eq!(r.code, Some(0), "{}", r.stderr);
        r.stdout.contains("Pending")
    };
    d.write("repo/out/needs_update", "1");
    d.write("clean/x", "");
    assert!(pending("repo"));
    d.write("out/needs_update", "1");
    assert!(!pending("clean"));

    for args in [["check-update", "--help"], ["provider", "-h"]] {
        let r = run(&args);
        assert_eq!(r.code, Some(0), "{}", r.stderr);
        assert!(r.stdout.contains("usage:"), "{}", r.stdout);
    }

    assert_eq!(run(&["provider", "list"]).code, Some(0));
    let r = run(&["provider", "add", "x", "--base-url", "https://x"]);
    assert_eq!(r.code, Some(1));
    assert!(r.stderr.contains("not supported"), "{}", r.stderr);
    assert!(!d.join(".graphify").exists());
}
