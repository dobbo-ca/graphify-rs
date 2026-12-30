//! `build --semantic` against a local HTTP server in place of Bedrock (D-108, #874).

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;

use common::{TempDir, graphify, write};
use gostd::strings::trim_space;

/// Answers one request with no tool call and returns its body.
fn serve_one(listener: &TcpListener) -> String {
    serve(listener, r#"{"content":[]}"#)
}

/// Answers one request with `answer` and returns its body.
fn serve(listener: &TcpListener, answer: &str) -> String {
    let (stream, _) = listener.accept().expect("accept");
    let mut reader = BufReader::new(stream);
    let mut len = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("header");
        let line = trim_space(&line).to_ascii_lowercase();
        if line.is_empty() {
            break;
        }
        if let Some(v) = line.strip_prefix("content-length:") {
            len = trim_space(v).parse().expect("length");
        }
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body).expect("body");
    write!(
        reader.get_mut(),
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
        answer.len()
    )
    .expect("answer");
    String::from_utf8(body).expect("UTF-8")
}

// Upstream #6087.
#[test]
fn semantic_build_sends_no_credentials() {
    let t = TempDir::new();
    // In parts, so that no scanner reads this file as a leak.
    let github = format!("ghp_{}", "a1".repeat(18));
    let aws = format!("AKIA{}", "Z9".repeat(8));
    write(
        &t.join("runbook.md"),
        &format!(
            "# Runbook\n\nDeploy with token {github} and\npostgres://admin:hunter2pass@db.internal/prod\nAWS {aws}\n"
        ),
    );
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    let server = std::thread::spawn(move || serve_one(&listener));
    let out = graphify(&[
        "build",
        ".",
        "--semantic",
        "--backend",
        "bedrock",
        "--max-concurrency",
        "2",
    ])
    .current_dir(t.join("."))
    .env("AWS_BEARER_TOKEN_BEDROCK", "dummy")
    .env("ANTHROPIC_BEDROCK_MANTLE_BASE_URL", url)
    .env("NO_PROXY", "127.0.0.1")
    .output()
    .expect("run graphify");
    // Before the join, which has no end when no request came.
    assert!(out.status.success(), "{out:?}");
    let body = server.join().expect("server");
    let want = r"Deploy with token [redacted] and\npostgres://[redacted]@db.internal/prod\nAWS [redacted]\n";
    assert!(body.contains(want), "{body}");
}

/// The output directory can be repository content: a link there is replaced, not written through.
#[test]
fn the_semantic_cache_is_not_written_through_a_link() {
    let t = TempDir::new();
    t.write("a.md", "# Notes\n\nSome text.\n");
    let victim = t.write("victim.txt", "PRECIOUS=1");
    let cache = t.join("graphify-out/.graphify_semantic.json");
    std::fs::create_dir(t.join("graphify-out")).expect("mkdir");
    std::os::unix::fs::symlink(&victim, &cache).expect("symlink");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    let server = std::thread::spawn(move || serve_one(&listener));
    let out = graphify(&["build", ".", "--semantic", "--backend", "bedrock"])
        .current_dir(t.path())
        .env("AWS_BEARER_TOKEN_BEDROCK", "dummy")
        .env("ANTHROPIC_BEDROCK_MANTLE_BASE_URL", url)
        .env("NO_PROXY", "127.0.0.1")
        .output()
        .expect("run graphify");
    assert!(out.status.success(), "{out:?}");
    server.join().expect("server");
    assert_eq!(common::read(&victim), "PRECIOUS=1");
    assert!(cache.symlink_metadata().expect("cache").is_file());
}

/// D-541: under `--google-workspace` the text `gws` exports is the note of the shortcut.
#[test]
fn a_google_shortcut_is_exported_with_gws() {
    let t = TempDir::new();
    t.write(
        "plan.gdoc",
        r#"{"url":"https://docs.google.com/document/d/abc123/edit"}"#,
    );
    // A fake `gws`: the text is its own arguments, so the request shows them.
    let gws = t.write(
        "bin/gws",
        "#!/bin/sh\nfor a; do out=$a; done\necho \"EXPORTED $5\" > \"$out\"\n",
    );
    std::fs::set_permissions(&gws, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("chmod");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    let server = std::thread::spawn(move || serve_one(&listener));
    let path = format!("{}:/bin:/usr/bin", t.join("bin").display());
    let out = graphify(&[
        "build",
        ".",
        "--semantic",
        "--backend",
        "bedrock",
        "--google-workspace",
    ])
    .current_dir(t.path())
    .env("PATH", path)
    .env("AWS_BEARER_TOKEN_BEDROCK", "dummy")
    .env("ANTHROPIC_BEDROCK_MANTLE_BASE_URL", url)
    .env("NO_PROXY", "127.0.0.1")
    .output()
    .expect("run graphify");
    assert!(out.status.success(), "{out:?}");
    let body = server.join().expect("server");
    assert!(body.contains("EXPORTED"), "{body}");
    assert!(body.contains("abc123"), "{body}");
}

/// D-541: a shortcut takes no id, and what an opted-in build read of it outlives a failed export,
/// a build without the flag and `update`.
#[test]
fn a_google_shortcut_keeps_its_last_extraction() {
    let t = TempDir::new();
    t.write("plan.gdoc", r#"{"doc_id":"abc123"}"#);
    t.write("plan.txt", "The plain plan.\n");
    let gws = t.write(
        "bin/gws",
        "#!/bin/sh\nfor a; do out=$a; done\necho Zeta > \"$out\"\n",
    );
    std::fs::set_permissions(&gws, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .expect("chmod");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    let server = std::thread::spawn(move || {
        let answer = r#"{"content":[{"type":"tool_use","name":"record_concepts","input":{"concepts":[{"name":"Zeta","relation":"cites","score":0.9},{"name":"Eta","relation":"cites","score":0.9},{"name":"Theta","relation":"cites","score":0.9}],"hyperedges":[{"label":"Trio","nodes":["Zeta","Eta","Theta"],"relation":"form","score":0.9}]}}]}"#;
        for _ in 0..2 {
            serve(&listener, answer);
        }
    });
    let run = |args: &[&str]| {
        let out = graphify(args)
            .current_dir(t.path())
            .env("PATH", format!("{}:/bin:/usr/bin", t.join("bin").display()))
            .env("AWS_BEARER_TOKEN_BEDROCK", "dummy")
            .env("ANTHROPIC_BEDROCK_MANTLE_BASE_URL", &url)
            .env("NO_PROXY", "127.0.0.1")
            .output()
            .expect("run graphify");
        assert!(out.status.success(), "{args:?} {out:?}");
        let graph = common::read(&t.join("graphify-out/graph.json"));
        let cache = common::read(&t.join("graphify-out/.graphify_semantic.json"));
        for want in [r#""id":"plan""#, r#""id":"plan_gdoc""#, "concept_zeta"] {
            assert!(graph.contains(want), "{args:?} {want} {out:?} {graph}");
        }
        assert!(cache.contains("plan.gdoc"), "{args:?} {cache}");
        // One hyperedge of each note.
        assert_eq!(
            graph.matches(r#""label":"Trio""#).count(),
            2,
            "{args:?} {graph}"
        );
    };
    let build = ["build", ".", "--semantic", "--backend", "bedrock"];
    let opted = [&build[..], &["--google-workspace"]].concat();
    run(&opted);
    server.join().expect("server");
    t.write("bin/gws", "#!/bin/sh\nexit 1\n");
    run(&opted);
    run(&["update", "."]);
    // What `watch` flagged is settled by a run without the flag, which reads no shortcut.
    let flag = t.write("graphify-out/needs_update", "1");
    run(&build);
    assert!(!flag.exists());
    run(&["update", "."]);
    // With graph.json gone, the cache is what holds the hyperedge.
    std::fs::remove_file(t.join("graphify-out/graph.json")).expect("remove");
    run(&build);
}
