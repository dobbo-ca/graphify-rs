//! D-179: a file node with a colliding basename carries a qualified label (`a/models.py`);
//! the file-node checks must still see it as a file node.

#![allow(clippy::disallowed_methods)] // no graphify-go twin

mod common;

use common::{TempDir, run_in};

fn node(id: &str, label: &str, file: &str, loc: &str) -> String {
    format!(
        r#"{{"id":"{id}","label":"{label}","file_type":"code","source_file":"{file}","source_location":"{loc}"}}"#
    )
}

fn project() -> TempDir {
    let d = TempDir::new();
    d.write("a/models.py", "def fa():\n    pass\n");
    d.write("b/models.py", "def fb():\n    pass\n");
    d.write(
        "graphify-out/graph.json",
        &format!(
            r#"{{"directed":true,"multigraph":false,"graph":{{}},"nodes":[{}],"links":[]}}"#,
            [
                node("fa_file", "a/models.py", "a/models.py", "L1"),
                node("fa", "fa()", "a/models.py", "L1"),
                node("fb_file", "b/models.py", "b/models.py", "L1"),
                node("fb", "fb()", "b/models.py", "L1"),
            ]
            .join(",")
        ),
    );
    d
}

#[test]
fn def_does_not_treat_a_qualified_file_node_as_a_symbol() {
    let d = project();
    let r = run_in(d.path(), &["def", "a/models.py"], &[]);
    assert!(
        !r.stdout.contains("a/models.py:1"),
        "stdout = {:?}, stderr = {:?}",
        r.stdout,
        r.stderr
    );
}

#[test]
fn outline_skips_the_qualified_file_node() {
    let d = project();
    let r = run_in(d.path(), &["outline", "a/models.py"], &[]);
    assert!(
        r.stdout.contains("fa()") && !r.stdout.contains("a/models.py  a/models.py"),
        "stdout = {:?}, stderr = {:?}",
        r.stdout,
        r.stderr
    );
}
