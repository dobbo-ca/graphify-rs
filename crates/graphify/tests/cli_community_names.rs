//! #353: `build` names each community after its hub, and `merge-driver` keeps the names.

mod common;

use common::{TempDir, ok_in, s};

#[test]
fn test_build_writes_community_names() {
    let root = TempDir::new();
    root.write(
        "a.py",
        "def util(): pass\ndef make_alpha(): util(); util()\ndef make_beta(): util()\n",
    );
    ok_in(root.path(), &["build", s(root.path())], &[]);
    let graph = root.path().join("graphify-out/graph.json");
    // The file node ties with util() on degree and wins on id, as upstream.
    let named = || {
        let doc = std::fs::read_to_string(&graph).unwrap();
        doc.matches(r#""community_name":"a.py""#).count()
    };
    assert_eq!(named(), 4);
    let other = root.path().join("other.json");
    std::fs::copy(&graph, &other).unwrap();
    ok_in(
        root.path(),
        &["merge-driver", "base", s(&graph), s(&other)],
        &[],
    );
    assert_eq!(named(), 4);

    ok_in(
        root.path(),
        &["build", s(root.path()), "--no-cluster", "--force"],
        &[],
    );
    assert_eq!(named(), 0);
}
