//! `graphify prs` and the MCP PR tools (#446) against a fake `gh` on `PATH`.

#![cfg(unix)]

mod common;

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt as _;
use std::process::Stdio;

use common::{TempDir, graphify, s, write};

/// PR 1 has an escape sequence and a newline in its title; PR 2 targets another base.
const GH: &str = r#"#!/bin/sh
case "$1 $2" in
"repo view") echo '{"defaultBranchRef":{"name":"main"}}' ;;
"pr list") cat <<'END'
[{"number":1,"title":"evil\u001b[2J\ntitle","headRefName":"a","baseRefName":"main","author":{"login":"ann"},"statusCheckRollup":[{"status":"COMPLETED","conclusion":"SUCCESS"}]},
 {"number":2,"title":"other","headRefName":"b","baseRefName":"dev","author":null},
 {"number":3,"title":"second","headRefName":"c","baseRefName":"main","reviewDecision":"APPROVED"}]
END
;;
"pr view") echo '{"number":1,"title":"one","baseRefName":"main","author":{"login":"ann"}}' ;;
"pr diff") echo 'src/a.py' ;;
*) exit 1 ;;
esac
"#;

const GRAPH: &str =
    r#"{"nodes":[{"id":"a","label":"Alpha","source_file":"src/a.py","community":7}],"links":[]}"#;

#[test]
fn prs_dashboard_conflicts_triage_and_mcp() {
    let dir = TempDir::new();
    let root = dir.path();
    write(&root.join("bin/gh"), GH);
    std::fs::set_permissions(root.join("bin/gh"), std::fs::Permissions::from_mode(0o755))
        .expect("chmod");
    write(&root.join("graphify-out/graph.json"), GRAPH);
    let path = format!(
        "{}:{}",
        s(&root.join("bin")),
        std::env::var("PATH").unwrap_or_default()
    );

    // A one-request stand-in for Bedrock.
    let server = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", server.local_addr().expect("addr"));
    let asked = std::thread::spawn(move || {
        let (stream, _) = server.accept().expect("accept");
        let mut r = BufReader::new(stream);
        let (mut line, mut len) = (String::new(), 0);
        while r.read_line(&mut line).expect("header") > 2 {
            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                len = v.trim_ascii().parse().expect("length");
            }
            line.clear();
        }
        let mut body = vec![0; len];
        r.read_exact(&mut body).expect("body");
        let reply = r##"{"content":[{"type":"text","text":"#1 \u001b[31mfirst"}]}"##;
        write!(
            r.get_mut(),
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{reply}",
            reply.len()
        )
        .expect("reply");
        String::from_utf8(body).expect("UTF-8")
    });

    let run = |args: &[&str], stdin: &str| {
        let mut child = graphify(args)
            .current_dir(root)
            .env("HOME", root)
            .env("PATH", &path)
            .env_remove("GRAPHIFY_OUT")
            .env("AWS_BEARER_TOKEN_BEDROCK", "x")
            .env("ANTHROPIC_BEDROCK_MANTLE_BASE_URL", &url)
            .env("NO_PROXY", "127.0.0.1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(stdin.as_bytes())
            .expect("write");
        let out = child.wait_with_output().expect("run graphify");
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).expect("UTF-8")
    };

    let out = run(&["prs", "--conflicts"], "");
    assert!(out.contains("base: main  ·  2 PRs"), "{out}");
    assert!(out.contains("1 node / 1 community"), "{out}");
    assert!(out.contains("evil[2Jtitle"), "{out}");
    assert!(!out.contains('\u{1b}'), "{out}");
    assert!(
        out.contains("Community 7  — Alpha  (2 PRs overlap)"),
        "{out}"
    );

    let out = run(&["prs", "--triage"], "");
    assert!(out.contains("  #1 [31mfirst\n"), "{out}");
    assert!(!out.contains('\u{1b}'), "{out}");
    let body = asked.join().expect("server");
    assert!(body.contains("PR #1 [READY] CI=SUCCESS"), "{body}");

    let calls: String = [
        ("list_prs", "{}"),
        ("get_pr_impact", r#"{"pr_number":1}"#),
        ("triage_prs", "{}"),
    ]
    .iter()
    .map(|(name, args)| {
        format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{{\"name\":\"{name}\",\"arguments\":{args}}}}}\n"
        )
    })
    .collect();
    let out = run(&["serve"], &calls);
    assert!(
        out.contains("Open PRs targeting main: 2  (1 on wrong base"),
        "{out}"
    );
    assert!(
        out.contains("Graph impact: 1 nodes across 1 communities"),
        "{out}"
    );
    assert!(out.contains("Actionable PRs targeting main: 2"), "{out}");
}
