//! The opt-in query log (#444, upstream `querylog.py`).

mod common;

use common::{TempDir, graphify, write};

const GRAPH: &str = r#"{"directed":true,"multigraph":false,"graph":{},"nodes":[
{"id":"a","label":"alpha","file_type":"code","source_file":"a.py"},
{"id":"b","label":"beta","file_type":"code","source_file":"b.py"}],
"links":[{"source":"a","target":"b","relation":"calls","confidence":"EXTRACTED"}]}"#;

fn run(t: &TempDir, args: &[&str], env: &[(&str, &str)]) {
    let mut c = graphify(args);
    c.current_dir(t.join(".")).env("HOME", t.join("home"));
    for k in ["", "_ENABLE", "_DISABLE", "_RESPONSES"] {
        c.env_remove(format!("GRAPHIFY_QUERY_LOG{k}"));
    }
    c.envs(env.iter().copied());
    let out = c.output().expect("run graphify");
    assert!(out.status.success(), "{args:?}: {:?}", out.stderr);
}

#[test]
fn query_log_is_opt_in_and_records_each_command() {
    let t = TempDir::new();
    std::fs::create_dir_all(t.join("graphify-out")).expect("dir");
    write(&t.join("graphify-out/graph.json"), GRAPH);
    let log = t.join("home/.cache/graphify-queries.log");

    run(&t, &["ask", "alpha"], &[]);
    let off = [
        ("GRAPHIFY_QUERY_LOG_ENABLE", "1"),
        ("GRAPHIFY_QUERY_LOG_DISABLE", "true"),
    ];
    run(&t, &["ask", "alpha"], &off);
    assert!(!log.exists());
    // D-472: with no HOME there is no default path, not one under the current directory.
    let no_home = [("GRAPHIFY_QUERY_LOG_ENABLE", "1"), ("HOME", "")];
    run(&t, &["ask", "alpha"], &no_home);
    assert!(!t.join(".cache").exists());

    let on = [("GRAPHIFY_QUERY_LOG_ENABLE", "1")];
    run(&t, &["ask", "alpha"], &on);
    run(&t, &["path", "alpha", "beta"], &on);
    run(&t, &["explain", "alpha"], &on);
    let text = std::fs::read_to_string(&log).expect("log");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    for (line, want) in lines.iter().zip([
        [r#""kind":"query""#, r#""nodes_returned":2"#],
        [r#""question":"alpha -> beta""#, r#""nodes_returned":1"#],
        [r#""kind":"explain""#, r#""nodes_returned":1"#],
    ]) {
        for w in want {
            assert!(line.contains(w), "{w}: {line}");
        }
    }
    assert!(!text.contains(r#""response""#), "{text}");

    let to = t.join("deep/q.log");
    let env = [
        ("GRAPHIFY_QUERY_LOG", to.to_str().expect("UTF-8")),
        ("GRAPHIFY_QUERY_LOG_RESPONSES", "1"),
    ];
    run(&t, &["ask", "alpha"], &env);
    let text = std::fs::read_to_string(&to).expect("log");
    assert!(text.contains(r#""response":"Graph: "#), "{text}");
}
