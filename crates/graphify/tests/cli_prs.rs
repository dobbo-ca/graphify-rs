//! `graphify prs` and the MCP PR tools (#446) against a fake `gh` on `PATH`.

#![cfg(unix)]

mod common;

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt as _;
use std::process::Stdio;

use common::{TempDir, graphify, s, write};

/// PR 1 has an escape sequence and a newline in its title; PR 2 targets another base, PR 4 fails
/// CI, PR 5 is old and PR 6 is pending. Each call is logged with its directory and git settings.
const GH: &str = r#"#!/bin/sh
# As gh does when colour is forced: the reply is no longer JSON.
[ -z "$CLICOLOR_FORCE$GH_FORCE_TTY" ] || printf '\033[1;37m'
echo "gh pwd=$(pwd -P) lazy=$GIT_NO_LAZY_FETCH allow=${GIT_ALLOW_PROTOCOL-unset} n=$GIT_CONFIG_COUNT $GIT_CONFIG_KEY_0=$GIT_CONFIG_VALUE_0 $GIT_CONFIG_KEY_1=$GIT_CONFIG_VALUE_1 dir=${GIT_DIR-unset} args=$*" >> "$HOME/calls.log"
case "$1 $2" in
"repo view") echo '{"defaultBranchRef":{"name":"main"}}' ;;
"pr list") cat <<'END'
[{"number":1,"title":"evil\u001b[2J\ntitle","headRefName":"a","baseRefName":"main","author":{"login":"ann"},"statusCheckRollup":[{"status":"COMPLETED","conclusion":"SUCCESS"}]},
 {"number":2,"title":"other","headRefName":"b","baseRefName":"dev","author":null},
 {"number":3,"title":"second","headRefName":"c","baseRefName":"main","reviewDecision":"APPROVED"},
 {"number":4,"title":"red","headRefName":"d","baseRefName":"main","statusCheckRollup":[{"status":"COMPLETED","conclusion":"FAILURE"}]},
 {"number":5,"title":"old","headRefName":"e","baseRefName":"main","updatedAt":"2000-01-01T00:00:00Z"},
 {"number":6,"title":"wait","headRefName":"f","baseRefName":"main","statusCheckRollup":[{"status":"IN_PROGRESS"}]}]
END
;;
"pr view") echo '{"number":1,"title":"one","baseRefName":"main","author":{"login":"ann"}}' ;;
"pr diff") [ -e "$HOME/fail$3" ] && exit 1; [ -e "$HOME/diff$3" ] && exec cat "$HOME/diff$3"
  printf 'diff --git a/src/a.py b/src/a.py\n--- a/src/a.py\n+++ b/src/a.py\n@@ -1 +1 @@\n-rename to x\n+y\n' ;;
*) exit 1 ;;
esac
"#;

const GIT: &str = r#"#!/bin/sh
echo "git pwd=$(pwd -P) lazy=$GIT_NO_LAZY_FETCH allow=${GIT_ALLOW_PROTOCOL-unset} dir=${GIT_DIR-unset} args=$*" >> "$HOME/calls.log"
case "$*" in
*"worktree list"*) printf 'worktree /wt/a\nbranch refs/heads/a\n\n' ;;
*) exit 1 ;;
esac
"#;

/// The second node's values have the wrong types: only they are dropped.
const GRAPH: &str = r#"{"nodes":[{"id":"a","label":"Alpha","source_file":"src/a.py","community":"7"},
{"id":"b","label":404,"source_file":123,"community":true},"junk",
{"id":"c","source_file":"src/café.py","community":8}],"links":[]}"#;
const SERVED: &str =
    r#"{"nodes":[{"id":"a","label":"Alpha","source_file":"src/a.py","community":7}],"links":[]}"#;

#[test]
fn prs_dashboard_conflicts_triage_and_mcp() {
    let dir = TempDir::new();
    let root = dir.path();
    for (name, script) in [("gh", GH), ("git", GIT)] {
        let p = root.join("bin").join(name);
        write(&p, script);
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    write(&root.join("graphify-out/graph.json"), GRAPH);
    // The graph of another project, in a shared output directory outside it.
    let proj = root.join("proj");
    std::fs::create_dir(&proj).expect("proj");
    let proj = proj.canonicalize().expect("canonicalize");
    write(&root.join("ext/graph.json"), SERVED);
    write(&root.join("ext/.graphify_root"), s(&proj));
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
            .env("CLICOLOR_FORCE", "1")
            .env("GH_FORCE_TTY", "1")
            .env("GIT_DIR", root.join("elsewhere"))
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
    assert!(out.contains("base: main  ·  5 PRs"), "{out}");
    assert!(out.contains("1 node / 1 community"), "{out}");
    assert!(out.contains("evil[2Jtitle"), "{out}");
    assert!(!out.contains('\u{1b}'), "{out}");
    assert!(
        out.contains("Community 7  — Alpha  (5 PRs overlap)"),
        "{out}"
    );

    for status in ["CI-FAIL", "STALE", "PENDING", "APPROVED", "READY"] {
        assert!(out.contains(status), "{status}: {out}");
    }

    // A file list that `gh` cannot give is unknown impact, never "safe to merge".
    for n in [3, 4, 5, 6] {
        write(&root.join(format!("fail{n}")), "");
    }
    let out = run(&["prs", "--conflicts"], "");
    assert!(!out.contains("safe to merge"), "{out}");
    assert!(out.contains("file list of PR #3, #4, #5, #6:"), "{out}");
    assert!(out.contains("unknown: files unread"), "{out}");
    let out = run(&["prs", "3"], "");
    assert!(
        out.contains("Graph impact:  unknown: files unread"),
        "{out}"
    );
    for n in [3, 4, 5, 6] {
        std::fs::remove_file(root.join(format!("fail{n}"))).expect("remove");
    }

    // A rename counts under its old name too, and a C-quoted name is read.
    write(
        &root.join("diff3"),
        "diff --git a/src/a.py b/src/new.py\nsimilarity index 100%\nrename from src/a.py\nrename to src/new.py\n",
    );
    write(
        &root.join("diff4"),
        "diff --git \"a/src/caf\\303\\251.py\" \"b/src/caf\\303\\251.py\"\nold mode 100644\nnew mode 100755\n",
    );
    let out = run(&["prs", "3"], "");
    assert!(out.contains("files changed: 2"), "{out}");
    assert!(out.contains("src/a.py"), "{out}");
    assert!(out.contains("src/new.py"), "{out}");
    let out = run(&["prs", "4"], "");
    assert!(out.contains("communities: [8]"), "{out}");
    assert!(out.contains("src/café.py\n"), "{out}");
    for n in [3, 4] {
        std::fs::remove_file(root.join(format!("diff{n}"))).expect("remove");
    }

    // No list at all: the graph is not blamed.
    for n in [1, 3, 4, 5, 6] {
        write(&root.join(format!("fail{n}")), "");
    }
    let out = run(&["prs", "--conflicts"], "");
    assert!(out.contains("file list of PR #1, #3, #4, #5, #6:"), "{out}");
    assert!(!out.contains("valid graph.json"), "{out}");
    let out = run(
        &["serve", s(&root.join("ext/graph.json"))],
        concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_pr_impact","arguments":{"pr_number":1}}}"#,
            "\n"
        ),
    );
    assert!(out.contains("PR #1: could not read its file list"), "{out}");
    for n in [1, 3, 4, 5, 6] {
        std::fs::remove_file(root.join(format!("fail{n}"))).expect("remove");
    }

    let out = run(&["prs", "--worktrees"], "");
    assert!(
        out.contains("/wt/a\n    branch: a  ->  PR #1  [READY]"),
        "{out}"
    );
    let out = run(&["prs", "1"], "");
    assert!(out.contains("PR #1  ·  READY"), "{out}");
    assert!(out.contains("worktree: /wt/a"), "{out}");
    assert!(out.contains("1 node / 1 community"), "{out}");
    run(&["prs", "--repo", "-x"], "");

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
    assert!(!body.contains("PR #5"), "{body}");

    // What `gh` and `git` were given, and no flag from `--repo` in `gh repo view`.
    let log = || std::fs::read_to_string(root.join("calls.log")).expect("log");
    for line in log().lines() {
        assert!(line.contains(" lazy=1 allow= "), "{line}");
        if line.starts_with("gh ") {
            assert!(
                line.contains(" n=2 core.fsmonitor=false core.hooksPath=/dev/null "),
                "{line}"
            );
        } else {
            assert!(line.contains("-c core.fsmonitor=false"), "{line}");
        }
    }
    assert!(log().contains("args=repo view --json"), "{}", log());
    assert!(!log().contains("repo view -x"), "{}", log());

    std::fs::remove_file(root.join("calls.log")).expect("remove log");
    let out = run(&["serve", s(&root.join("ext/graph.json"))], &calls);
    // In the marked project, without the server's own `GIT_DIR`.
    let (gh, git) = (format!("gh pwd={} ", s(&proj)), format!("-C {} ", s(&proj)));
    for line in log().lines() {
        assert!(
            line.starts_with(&gh) || (line.starts_with("git ") && line.contains(&git)),
            "{line}"
        );
        assert!(line.contains(" dir=unset "), "{line}");
    }

    assert!(
        out.contains("Open PRs targeting main: 5  (1 on wrong base"),
        "{out}"
    );
    assert!(
        out.contains("Graph impact: 1 nodes across 1 communities"),
        "{out}"
    );
    assert!(out.contains("Actionable PRs targeting main: 4"), "{out}");
}

/// `graphify args` with the fake `gh` script, a `git` that fails and the graph `SERVED`:
/// its stdout, and the calls of `gh`.
fn with_gh(gh: &str, args: &[&str]) -> (String, String) {
    let dir = TempDir::new();
    let root = dir.path();
    for (name, script) in [("gh", gh), ("git", GIT)] {
        let p = root.join("bin").join(name);
        write(&p, script);
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    write(&root.join("graphify-out/graph.json"), SERVED);
    let path = std::env::var("PATH").unwrap_or_default();
    let out = graphify(args)
        .current_dir(root)
        .env("HOME", root)
        .env("PATH", format!("{}:{path}", s(&root.join("bin"))))
        .env_remove("GRAPHIFY_OUT")
        .output()
        .expect("run graphify");
    assert!(out.status.success(), "{args:?}: {out:?}");
    let log = std::fs::read_to_string(root.join("calls.log")).expect("log");
    let calls: Vec<&str> = log.lines().filter(|l| l.starts_with("gh ")).collect();
    (
        String::from_utf8(out.stdout).expect("UTF-8"),
        calls.join("\n"),
    )
}

#[test]
fn prs_takes_the_equals_form_of_repo() {
    let (_, calls) = with_gh(GH, &["prs", "--base=main", "--repo=o/r"]);
    assert!(calls.contains("--repo o/r"), "{calls}");
}

/// PR 51 touches the file of PR 1: a list that `--limit` cut must not be called safe.
#[test]
fn conflicts_do_not_call_a_cut_list_safe() {
    let gh = r#"#!/bin/sh
echo "gh $*" >> "$HOME/calls.log"
case "$1 $2" in
"pr list")
  while [ "$1" != --limit ]; do shift; done
  n=1; sep='['
  while [ $n -le 51 ] && [ $n -le "$2" ]; do
    printf '%s{"number":%d,"title":"t","headRefName":"b%d","baseRefName":"main"}' "$sep" $n $n
    n=$((n+1)); sep=,
  done
  echo ']' ;;
"pr diff") f=other; case $3 in 1|51) f=a ;; esac
  echo "diff --git a/src/$f.py b/src/$f.py" ;;
*) exit 1 ;;
esac
"#;
    let (out, _) = with_gh(gh, &["prs", "--conflicts", "--base", "main"]);
    assert!(!out.contains("safe to merge"), "{out}");
}
