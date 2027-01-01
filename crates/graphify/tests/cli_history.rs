//! `graphify history` and `update --history` (#1022): a port of upstream `bitemporal.py`.

#![allow(clippy::disallowed_methods)] // no graphify-go twin: Go string semantics buy nothing

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use common::{Run, TempDir, run_in};

fn git(dir: &Path, args: &[&str], date: &str) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .env("GIT_COMMITTER_DATE", date)
        .env("GIT_AUTHOR_DATE", date)
        .env_remove("GIT_DIR")
        .output()
        .expect("git");
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn history(dir: &Path, args: &[&str]) -> Run {
    let mut all = vec!["history"];
    all.extend(args);
    run_in(dir, &all, &[])
}

fn ok(r: Run) -> String {
    assert_eq!(r.code, Some(0), "{}{}", r.stdout, r.stderr);
    r.stdout
}

/// The node ids and edge ends of a graph.json text.
fn shape(json: &str) -> BTreeSet<String> {
    use gostd::json::Value;
    let Ok(Value::Object(ref g)) = gostd::json::unmarshal::<Value>(json.as_bytes()) else {
        panic!("not a graph: {json}")
    };
    let mut out = BTreeSet::new();
    for (key, fields) in [
        ("nodes", &["id"][..]),
        ("links", &["source", "relation", "target"]),
    ] {
        let Some(Value::Array(list)) = g.get(key) else {
            panic!("no {key}")
        };
        for item in list {
            let Value::Object(m) = item else { continue };
            let parts: Vec<String> = fields
                .iter()
                .map(|f| match m.get(*f) {
                    Some(Value::String(s)) => s.clone(),
                    _ => String::new(),
                })
                .collect();
            out.insert(parts.join(" "));
        }
    }
    out
}

const V1: &str = "def alpha():\n    return beta()\n\n\ndef beta():\n    return 1\n";
const V2: &str = "# moved\n\n\ndef alpha():\n    return 2\n";
const V3: &str = "def alpha():\n    return beta()\n\n\ndef beta():\n    return 3\n";

#[test]
fn three_commits() {
    let t = TempDir::new();
    let d = t.path();
    git(d, &["init", "-q"], "");
    let mut shas = Vec::new();
    let mut graphs = Vec::new();
    // The second date is earlier as an instant than its text says.
    for (source, date) in [
        (V1, "2024-01-01T10:00:00+00:00"),
        (V2, "2024-01-02T01:00:00+05:00"),
        (V3, "2024-01-03T10:00:00+00:00"),
    ] {
        t.write("app.py", source);
        git(d, &["add", "app.py"], date);
        git(d, &["commit", "-qm", "c"], date);
        shas.push(git(d, &["rev-parse", "HEAD"], date));
        let r = run_in(d, &["update", ".", "--history"], &[]);
        assert_eq!(r.code, Some(0), "{}{}", r.stdout, r.stderr);
        assert!(r.stdout.contains("History updated ("), "{}", r.stdout);
        graphs.push(shape(
            &fs::read_to_string(d.join("graphify-out/graph.json")).unwrap(),
        ));
    }
    assert_ne!(graphs[0], graphs[1]);

    for (sha, graph) in shas.iter().zip(&graphs) {
        let out = ok(history(d, &["at-commit", &sha[..8]]));
        assert_eq!(&shape(&out), graph);
    }
    // 01:00+05:00 on 2 January is 20:00 UTC on 1 January.
    let at = ok(history(d, &["as-of", "2024-01-01T21:00:00Z"]));
    assert_eq!(shape(&at), graphs[1]);

    let timeline = ok(history(d, &["timeline", "beta()"]));
    assert!(timeline.contains("valid: 2024-01-01T10:00:00+00:00 -> 2024-01-01T20:00:00+00:00"));
    assert!(timeline.contains("valid: 2024-01-03T10:00:00+00:00 -> open"));
    let stats = ok(history(d, &["stats"]));
    assert!(stats.contains("commits recorded: 3"), "{stats}");
    let near = ok(history(
        d,
        &["neighbors", "app_py_alpha", "--at-commit", &shas[0]],
    ));
    assert!(
        near.contains("[calls] app_py_alpha -> app_py_beta"),
        "{near}"
    );

    let cite = ok(history(d, &["cite", "alpha()", "--at-commit", &shas[1]]));
    assert!(cite.contains("app.py:4 @ "), "{cite}");
    assert!(cite.contains("    4  def alpha():"), "{cite}");
    let cite = ok(history(d, &["cite", "alpha()", "--context", "1"]));
    assert!(cite.contains("app.py:1 @ worktree"), "{cite}");
    assert!(cite.contains("    2      return beta()"), "{cite}");

    // An update with nothing to rebuild still records the run.
    let r = run_in(d, &["update", ".", "--history"], &[]);
    assert!(r.stdout.contains("0 reparsed") && r.stdout.contains("History updated"));

    let out = ok(history(d, &["as-of", "2030-01-01", "--out", "sub/g.json"]));
    assert!(out.starts_with("wrote "), "{out}");
    assert!(d.join("sub/g.json").is_file());

    let out = ok(history(d, &["export-sqlite", "h.db"]));
    assert!(out.contains("4 commits to h.db"), "{out}");
    sqlite_check(d);

    for (args, code) in [
        (&["at-commit", "ffffffff"][..], 4),
        (&["as-of", "yesterday"], 4),
        (&["as-of"], 2),
        (&["nonsense"], 2),
        (&["neighbors", "x", "--store", "h.db"], 2),
        (&["ingest", "no.json"], 1),
        (&["ingest", "sub/g.json", "--policy", "loudest"], 2),
        (&[], 2),
    ] {
        assert_eq!(history(d, args).code, Some(code), "{args:?}");
    }
}

fn sqlite_check(d: &Path) {
    let query = "PRAGMA integrity_check; SELECT count(*) FROM commits; \
                 SELECT count(*) > 0 FROM versions WHERE kind = 'edge' AND src = 'app_py';";
    match Command::new("sqlite3")
        .arg(d.join("h.db"))
        .arg(query)
        .output()
    {
        Ok(out) => assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "ok\n4\n1\n",
            "{}",
            String::from_utf8_lossy(&out.stderr)
        ),
        Err(e) => eprintln!("skipped: no sqlite3 binary ({e})"),
    }
}

/// history.json is input: `cite` reads only under the repository, and gives git no option.
#[test]
fn cite_stays_in_the_repository() {
    let t = TempDir::new();
    t.write("outside.txt", "SECRET\n");
    let d = t.path().join("repo");
    fs::create_dir_all(&d).unwrap();
    git(&d, &["init", "-q"], "");
    fs::write(d.join("a.py"), "x = 1\n").unwrap();
    git(&d, &["add", "a.py"], "2024-01-01T00:00:00Z");
    git(&d, &["commit", "-qm", "c"], "2024-01-01T00:00:00Z");
    let sha = git(&d, &["rev-parse", "HEAD"], "");

    let absolute = t.path().join("outside.txt");
    let version = |file: &str| {
        format!(
            r#"[{{"valid_from":"2024-01-01T00:00:00+00:00","valid_to":null,"tx_from":"2024-01-01T00:00:00+00:00","tx_to":null,"commit_from":0,"commit_to":null,"attrs":{{"label":"hit","source_file":"{file}","source_location":"L1"}}}}]"#
        )
    };
    let write = |sha: &str| {
        let json = format!(
            r#"{{"schema":"bitemporal-1","nodes":{{"abs":{},"dots":{}}},"edges":{{}},"commits":[{{"seq":0,"sha":"{sha}"}}]}}"#,
            version(&absolute.to_string_lossy()),
            version("../outside.txt"),
        );
        fs::write(d.join("h.json"), json).unwrap();
    };
    write(&sha);
    for args in [&[][..], &["--at-commit", &sha]] {
        let mut all = vec!["cite", "hit", "--history", "h.json", "--repo", "."];
        all.extend(args);
        let out = ok(history(&d, &all));
        assert!(!out.contains("SECRET"), "{out}");
        assert_eq!(out.matches("  -- file ").count(), 2, "{out}");
    }
    // A "commit id" that would be a git option.
    write("--output=pwned");
    let out = ok(history(
        &d,
        &[
            "cite",
            "hit",
            "--at-commit",
            "--output=pwned",
            "--history",
            "h.json",
        ],
    ));
    assert!(out.contains("no valid commit id"), "{out}");
    assert!(!d.join("pwned").exists());
}

const GRAPH: &str = r#"{"nodes":[{"id":"a","label":"first"}],"links":[]}"#;

#[test]
fn ingest_refuses_what_is_not_a_graph_and_two_views_at_once() {
    let t = TempDir::new();
    let d = t.path();
    t.write("g.json", GRAPH);
    ok(history(d, &["ingest", "g.json", "--history", "h.json"]));
    let before = fs::read(d.join("h.json")).unwrap();
    for bad in [
        "{}",
        r#"{"nodes":[]}"#,
        r#"{"nodes":{},"links":[]}"#,
        r#"{"links":[]}"#,
    ] {
        t.write("bad.json", bad);
        let r = history(d, &["ingest", "bad.json", "--history", "h.json"]);
        assert_eq!(r.code, Some(1), "{bad} {}", r.stdout);
    }
    assert_eq!(fs::read(d.join("h.json")).unwrap(), before);
    for sub in [["cite", "first"], ["neighbors", "a"]] {
        for other in ["--as-of", "--tx"] {
            let mut args = sub.to_vec();
            args.extend([
                "--at-commit",
                "abcd",
                other,
                "2024-01-01",
                "--history",
                "h.json",
            ]);
            assert_eq!(history(d, &args).code, Some(2), "{args:?}");
        }
    }
}

#[test]
fn a_file_named_head_does_not_change_the_valid_time() {
    let t = TempDir::new();
    let d = t.path();
    git(d, &["init", "-q"], "");
    t.write("HEAD", "x\n");
    t.write("g.json", GRAPH);
    git(d, &["add", "HEAD"], "2020-05-05T00:00:00Z");
    git(d, &["commit", "-qm", "c"], "2020-05-05T00:00:00Z");
    let out = ok(history(d, &["ingest", "g.json", "--history", "h.json"]));
    assert!(
        out.contains("valid_time=2020-05-05T00:00:00+00:00"),
        "{out}"
    );
}

#[cfg(unix)]
#[test]
fn a_run_that_waited_for_the_lock_reads_the_graph_after_it() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;

    let t = TempDir::new();
    let d = t.path();
    t.write("g.json", GRAPH);
    fs::create_dir(d.join("out")).unwrap();
    let held = fs::File::open(d.join("out")).unwrap();
    held.lock().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_graphify"))
        .current_dir(d)
        .args(["history", "ingest", "g.json", "--history", "out/h.json"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stderr.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(
        line.contains("waiting for another graphify process"),
        "{line}"
    );
    t.write("g.json", &GRAPH.replace("first", "second"));
    held.unlock().unwrap();
    assert!(child.wait().unwrap().success());
    let saved = fs::read_to_string(d.join("out/h.json")).unwrap();
    assert!(
        saved.contains("second") && !saved.contains("first"),
        "{saved}"
    );
}

#[test]
fn ingest_takes_links_over_edges() {
    let t = TempDir::new();
    let d = t.path();
    t.write("bad.json", r#"{"nodes":[],"links":{},"edges":[]}"#);
    let r = history(d, &["ingest", "bad.json", "--history", "h.json"]);
    assert_eq!(r.code, Some(1), "{}", r.stdout);
    t.write("ok.json", r#"{"nodes":[],"edges":[]}"#);
    ok(history(d, &["ingest", "ok.json", "--history", "h.json"]));
}
