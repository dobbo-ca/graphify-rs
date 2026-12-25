//! `check-update`, its `needs_update` flag and `provider` (upstream `cli.py` and `watch.py`, #446;
//! D-493).

mod common;

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Stdio};
use std::sync::mpsc;
use std::time::Duration;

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

/// Kills `watch` on drop, so a failed assert leaves none running.
struct Watch(Child);

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn watch_flags_a_changed_document_and_not_changed_code() {
    let d = TempDir::new();
    d.write("repo/a.py", "def a():\n    pass\n");
    d.write("repo/n.md", "# N\n");
    d.write("victim", "keep");
    std::fs::create_dir_all(d.join("repo/graphify-out")).expect("out dir");
    let flag = d.join("repo/graphify-out/needs_update");
    let mut cmd = common::graphify(&["watch", "."]);
    cmd.current_dir(d.join("repo"))
        .env("GRAPHIFY_OUT", "")
        .env("HOME", d.path())
        .stdout(Stdio::piped());
    let mut watch = Watch(cmd.spawn().expect("spawn watch"));
    let out = watch.0.stdout.take().expect("stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let wait = |start: &str| {
        while !rx
            .recv_timeout(Duration::from_secs(60))
            .unwrap_or_else(|e| panic!("no {start:?} line: {e}"))
            .starts_with(start)
        {}
    };

    wait("watching for changes");
    d.write("repo/a.py", "def a():\n    pass\n\ndef b():\n    pass\n");
    wait("updated graph");
    // A link committed as the flag is replaced, not written through.
    std::os::unix::fs::symlink(d.join("victim"), &flag).expect("symlink");
    d.write("repo/n.md", "# N\n\n## More\n");
    // The first notice line after the edit: none came from the code change.
    let next = loop {
        let line = rx.recv_timeout(Duration::from_secs(60)).expect("notice");
        if line.starts_with("[graphify watch]") {
            break line;
        }
        assert!(!line.starts_with("watching"), "{line}");
    };
    assert!(next.contains("New or changed files"), "{next}");
    wait("[graphify watch] Flag written to ");
    assert!(!flag.is_symlink());
    assert_eq!(common::read(&flag), "1");
    assert_eq!(common::read(&d.join("victim")), "keep");
}

#[test]
fn a_semantic_run_clears_the_flag_and_a_failed_or_plain_one_keeps_it() {
    let d = TempDir::new();
    // Nothing listens on port 1, so a note fails; a tree with no note calls nothing.
    let env = [
        ("GRAPHIFY_OUT", ""),
        ("HOME", common::s(d.path())),
        ("AWS_REGION", "us-east-1"),
        ("AWS_BEARER_TOKEN_BEDROCK", "x"),
        ("ANTHROPIC_BEDROCK_MANTLE_BASE_URL", "http://127.0.0.1:1"),
        ("NO_PROXY", "127.0.0.1"),
    ];
    let semantic = ["build", ".", "--semantic", "--backend", "bedrock"];
    for (dir, file, body, cleared) in [
        ("code", "a.py", "def a():\n    pass\n", true),
        ("docs", "n.md", "# N\n\nbody\n", false),
    ] {
        d.write(&format!("{dir}/{file}"), body);
        let flag = d.write(&format!("{dir}/graphify-out/needs_update"), "1");
        let root = d.join(dir);
        common::ok_in(&root, &["build", "."], &env);
        common::ok_in(&root, &["update", "."], &env);
        assert!(flag.exists(), "{dir}: a plain run kept the flag");
        common::ok_in(&root, &semantic, &env);
        assert_eq!(!flag.exists(), cleared, "{dir}");
    }

    // A document that cannot be read was never sent: the flag stays.
    let note = d.write("locked/m.md", "# M\n\nbody\n");
    let flag = d.write("locked/graphify-out/needs_update", "1");
    let root = d.join("locked");
    std::fs::set_permissions(&note, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    common::ok_in(&root, &semantic, &env);
    assert!(flag.exists(), "locked: an unread document kept the flag");
}
