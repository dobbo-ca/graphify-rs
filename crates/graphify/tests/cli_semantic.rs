//! `build --semantic` against a local HTTP server in place of Bedrock (D-108, #874).

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;

use common::{TempDir, graphify, write};
use gostd::strings::trim_space;

/// Answers one request with no tool call and returns its body.
fn serve_one(listener: &TcpListener) -> String {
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
    let answer = r#"{"content":[]}"#;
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
    let out = graphify(&["build", ".", "--semantic", "--backend", "bedrock"])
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
