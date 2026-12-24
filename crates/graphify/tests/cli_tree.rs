//! #446: `graphify tree`, after upstream 0.9.126 `tests/test_tree_html.py`.

mod common;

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
