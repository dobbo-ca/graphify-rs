//! #446: `graphify tree`, after upstream 0.9.126 `tests/test_tree_html.py`.

mod common;

use std::process::Stdio;
use std::time::{Duration, Instant};

use common::{TempDir, ok_in, read, run_in};

const GRAPH: &str = r#"{"nodes":[
  {"id":"f","label":"a.py","file_type":"code","source_file":"pkg/a.py"},
  {"id":"x","label":"</script><b>é","file_type":"code","source_file":"pkg/a.py"},
  {"id":"y","label":"_y","file_type":"code","src":"pkg/sub/b.py"},
  {"id":"z","label":"z","file_type":"code","source_file":"pkg/sub/b.py"}],"links":[]}"#;

#[test]
fn test_tree_builds_hierarchy_and_escapes_graph_strings() {
    let dir = TempDir::new();
    dir.write("graphify-out/graph.json", GRAPH);
    ok_in(dir.path(), &["tree", "--label", "<i>\"p\""], &[]);
    let html = read(&dir.join("graphify-out/GRAPH_TREE.html"));
    assert!(html.contains("<title>&lt;i&gt;&quot;p&quot; — graphify tree viewer</title>"));
    let leaf = |n: &str| format!(r#"{{"name":"{n}","total_count":1,"children":[]}}"#);
    let data = format!(
        r#"const initialJsonData = {{"name":"\u003ci>\"p\"","total_count":3,"children":[{{"name":"a.py","total_count":1,"children":[{}]}},{{"name":"sub","total_count":2,"children":[{{"name":"b.py","total_count":2,"children":[{},{}]}}]}}]}};"#,
        leaf(r"\u003c/script>\u003cb>\u00e9"),
        leaf("_y"),
        leaf("z"),
    );
    assert!(html.contains(&data), "{html}");
    assert!(html.contains(r#"d3@7.9.0/dist/d3.min.js" integrity="sha384-"#));

    ok_in(
        dir.path(),
        &["tree", "--max-children", "1", "--output", "o/t.html"],
        &[],
    );
    let html = read(&dir.join("o/t.html"));
    assert!(html.contains(r#"{"name":"(+1 more)","total_count":2,"children":[]}"#));

    let run = run_in(dir.path(), &["tree", "--root", "/elsewhere"], &[]);
    assert_eq!(run.code, Some(1));
    assert!(
        run.stderr.contains("matched 0 of 2 source files"),
        "{}",
        run.stderr
    );
}

#[test]
fn test_tree_splits_a_merged_graph_and_refuses_bad_input() {
    let dir = TempDir::new();
    dir.write(
        "graphify-out/graph.json",
        r#"{"nodes":[
          {"id":"a","label":"A","repo":"one","source_file":"src/a.py"},
          {"id":"b","label":"B","repo":"two","source_file":"src/a.py"},
          {"id":"c","label":"C","source_file":"c.py"}]}"#,
    );
    // A link at the output path is replaced, not written through.
    dir.write("victim", "kept");
    std::os::unix::fs::symlink("../victim", dir.join("graphify-out/GRAPH_TREE.html")).unwrap();
    ok_in(dir.path(), &["tree"], &[]);
    assert_eq!(read(&dir.join("victim")), "kept");
    let html = read(&dir.join("graphify-out/GRAPH_TREE.html"));
    for repo in ["(merged graph)", "one", "two", "(no repo)"] {
        let name = format!(r#"{{"name":"{repo}","total_count":"#);
        assert!(html.contains(&name), "{repo}: {html}");
    }

    let args = ["tree", "--max-children", "-1", "--output", "n.html"];
    let run = run_in(dir.path(), &args, &[]);
    assert_eq!(run.code, Some(1));
    assert!(!dir.join("n.html").exists());

    let deep = format!(
        r#"{{"nodes":[{{"id":"d","source_file":"{}d.py"}}]}}"#,
        "a/".repeat(20_000)
    );
    dir.write("deep.json", &deep);
    let run = run_in(dir.path(), &["tree", "--graph", "deep.json"], &[]);
    assert_eq!(run.code, Some(1));
    assert!(run.stderr.contains("path components"), "{}", run.stderr);
}

/// #1013: `--graph=PATH` renders that graph, not the default one.
#[test]
fn test_tree_takes_flags_with_an_equals_sign() {
    let dir = TempDir::new();
    dir.write("graphify-out/graph.json", GRAPH);
    dir.write(
        "b.json",
        r#"{"nodes":[{"id":"q","label":"only_in_b","source_file":"b.py"}],"links":[]}"#,
    );
    ok_in(
        dir.path(),
        &["tree", "--graph=b.json", "--output=o.html"],
        &[],
    );
    assert!(read(&dir.join("o.html")).contains("only_in_b"));
}

/// An unknown `--flag=value` is skipped. It was read again forever.
#[test]
fn test_tree_skips_an_unknown_flag_with_an_equals_sign() {
    let dir = TempDir::new();
    dir.write("graphify-out/graph.json", GRAPH);
    let mut child = common::graphify(&["tree", "--foo=bar", "--max-child=5", "--output=o.html"])
        .current_dir(dir.path())
        .stdout(Stdio::null())
        .spawn()
        .expect("run graphify");
    let start = Instant::now();
    while child.try_wait().expect("wait").is_none() {
        if start.elapsed().as_secs() > 30 {
            let _ = child.kill();
            panic!("tree did not end");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(child.wait().expect("wait").success());
    assert!(dir.join("o.html").exists());
}
