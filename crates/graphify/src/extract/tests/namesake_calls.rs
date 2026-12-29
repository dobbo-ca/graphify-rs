//! #943: a bare call among namesakes follows upstream `disambiguate_ambiguous_candidates`
//! (`paths.py`): the test rule, then the longest shared path.

use super::nested_owner::run;

/// The files of the functions that `caller()` calls.
fn called(srcs: &[(&str, &str)]) -> Vec<String> {
    let (nodes, edges) = run(srcs);
    let node = |id| nodes.iter().find(|n| n.id == id);
    edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .filter(|e| node(e.source).is_some_and(|n| n.label == "caller()"))
        .filter_map(|e| node(e.target).map(|n| n.source_file.to_string()))
        .collect()
}

const DEF: &str = "def tool():\n    pass\n";
const CALL: &str = "def caller():\n    tool()\n";

#[test]
fn namesake_call_skips_test_mocks() {
    let got = called(&[
        ("tests/mock.py", DEF),
        ("lib/real.py", DEF),
        ("app/main.py", CALL),
    ]);
    assert_eq!(got, ["lib/real.py"]);
}

#[test]
fn namesake_call_of_a_test_stays_with_the_tests() {
    let got = called(&[
        ("app/real.py", DEF),
        ("tests/mock.py", DEF),
        ("app/test_main.py", CALL),
    ]);
    assert_eq!(got, ["tests/mock.py"]);
}

#[test]
fn namesake_call_takes_the_longest_shared_path() {
    let got = called(&[
        ("pkg/a/far.py", DEF),
        ("other/b/far.py", DEF),
        ("pkg/c/main.py", CALL),
    ]);
    assert_eq!(got, ["pkg/a/far.py"]);
}

#[test]
fn namesake_call_with_no_nearest_path_is_not_bound() {
    let got = called(&[("a/x.py", DEF), ("b/x.py", DEF), ("c/main.py", CALL)]);
    assert_eq!(got, [""; 0]);
}
