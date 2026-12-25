//! D-484: Robot Framework (`.robot`, `.resource`). The expectations are what upstream's
//! `extract_robot`, on `robot.api` 7.5, gave for the same source.

use std::collections::BTreeSet;

use crate::extract::{file_from_bytes, kinds, resolve};
use crate::graph::build;
use crate::idutil::salt_id;

/// The edges of the resolved files as `source -relation-> target@location`, by node id. An edge
/// to no node is left out, as the graph build drops it.
fn run(files: &[(&str, &str)]) -> BTreeSet<String> {
    kinds::register_kinds();
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(rel, _)| rel.to_string()).collect();
    let ext = resolve(&results, &names, 1);
    ext.edges
        .iter()
        .filter(|e| ext.nodes.iter().any(|n| n.id == e.target))
        .map(|e| {
            format!(
                "{} -{}-> {}@{}",
                e.source,
                e.relation.as_str(),
                e.target,
                e.source_location
            )
        })
        .collect()
}

fn set(edges: &[&str]) -> BTreeSet<String> {
    edges.iter().map(ToString::to_string).collect()
}

#[test]
fn robot_suite_keywords_imports_and_calls() {
    let suite = "\
*** Settings ***
Library    SeleniumLibrary
Library    Collections
Resource    ${CURDIR}${/}..${/}res/c.resource
Suite Setup    Open_Session

*** Test Cases ***
Login
    [Setup]    Prepare
    ${a}    ${b}=    Given Get Pair    # Comment Kw
    IF    ${a}    Yes Kw    ELSE IF    ${b}    Other Kw    ELSE    No Kw
    FOR    ${i}    IN    x    y
        common.Visit    ${i}
    END
    Log
    ...    Not A Call
Templated
    [Template]    Row Kw
    Not A Call    b

*** Keywords ***
| Piped |
|    | ${x}= | Inner Kw | arg |
|    | [Teardown] | Close All |
";
    let res = "\
*** Keywords ***
Open Session
    Log
Visit
    Log
Get Pair
    Log
";
    let got = run(&[("t/s.robot", suite), ("res/c.resource", res)]);
    // Calls to keywords no file defines are dropped, `Collections` is a standard library.
    for want in [
        "t_s_robot -imports-> res_c_resource@L4",
        "t_s_robot -imports-> robot_library_seleniumlibrary@L2",
        "t_s_robot -calls-> opensession@L5",
        "t_s_robot -contains-> t_s_robot_login@L8",
        "t_s_robot -contains-> t_s_robot_templated@L17",
        "t_s_robot_login -calls-> getpair@L10",
        "t_s_robot_login -calls-> visit@L13",
    ] {
        assert!(got.contains(want), "missing {want}: {got:#?}");
    }
    assert!(!got.iter().any(|e| e.contains("collections")), "{got:#?}");

    // The dangling targets too, from the file alone: no comment, argument or template row.
    let extracted: BTreeSet<String> = file_from_bytes("t/s.robot", suite.as_bytes())
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .map(|e| e.target.to_string())
        .collect();
    assert_eq!(
        extracted,
        set(&[
            "opensession",
            "prepare",
            "givengetpair",
            "getpair",
            "yeskw",
            "otherkw",
            "nokw",
            "visit",
            "log",
            "rowkw",
            "innerkw",
            "closeall",
        ])
    );
}

#[test]
fn robot_keyword_of_two_files_is_split_and_an_outside_call_dangles() {
    let a = "*** Keywords ***\nLogin\n    Helper\nHelper\n    Log\n";
    let b = "*** Keywords ***\nLogin\n    Log\n";
    let s = "*** Test Cases ***\nT\n    Login\n    Helper\n";
    let got = run(&[("a.resource", a), ("b.resource", b), ("s.robot", s)]);
    let [la, lb] = ["a.resource", "b.resource"].map(|f| salt_id("login", f));
    assert_eq!(
        got,
        set(&[
            &format!("a_resource -contains-> {la}@L2"),
            "a_resource -contains-> helper@L4",
            &format!("{la} -calls-> helper@L3"),
            &format!("b_resource -contains-> {lb}@L2"),
            "s_robot -contains-> s_robot_t@L2",
            "s_robot_t -calls-> helper@L4",
        ])
    );
}

#[test]
fn robot_colliding_keyword_ids_split_once() {
    // A test and a keyword of one name, in two files and in two paths that fold to one id.
    let src = "*** Test Cases ***\nLogin\n    Login\n*** Keywords ***\nLogin\n    Log\n";
    let kw = "*** Keywords ***\nLogin\n    Log\n";
    for files in [
        [("a.robot", src), ("b.robot", src)],
        [("a.robot", src), ("b.resource", kw)],
        [("my-kw.resource", kw), ("my_kw.resource", kw)],
    ] {
        assert!(!run(&files).is_empty());
    }
    // The dispatch ignores the case of an extension; so does the split.
    let got = run(&[("A.RESOURCE", kw), ("b.resource", kw)]);
    let la = salt_id("login", "A.RESOURCE");
    assert!(
        got.contains(&format!("a_resource -contains-> {la}@L2")),
        "{got:#?}"
    );
}

#[test]
fn robot_keyword_takes_the_id_from_a_markdown_page() {
    let got = run(&[
        ("login.md", "# Hello\n"),
        (
            "suite.robot",
            "*** Test Cases ***\nT\n    Login\n*** Keywords ***\nLogin\n    Log\n",
        ),
        ("other.robot", "*** Test Cases ***\nU\n    Login\n"),
    ]);
    // The page moves, as for any symbol; both calls reach the one keyword.
    let heading = got.iter().find(|e| e.ends_with("login_hello@L1")).unwrap();
    assert!(!heading.starts_with("login -contains->"), "{got:#?}");
    assert!(got.contains("suite_robot_t -calls-> login@L3"), "{got:#?}");
    assert!(got.contains("other_robot_u -calls-> login@L3"), "{got:#?}");
}

#[test]
fn robot_template_none_is_no_call() {
    let suite = "\
*** Settings ***
Test Template    NONE
*** Test Cases ***
A
    [Template]    none
    Kw
B
    Other
";
    let targets: BTreeSet<String> = file_from_bytes("a.robot", suite.as_bytes())
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "calls")
        .map(|e| e.target.to_string())
        .collect();
    assert_eq!(targets, set(&["kw", "other"]));
}

#[test]
fn robot_import_outside_the_root_has_no_edge() {
    let suite = "\
*** Settings ***
Resource    ../common.robot
Resource    /common.robot
Resource    ${CURDIR}/../common.robot
Library    ../helpers.py
Resource    ..\\\\common.robot
Resource    \\\\common.robot
Library    ${CURDIR}\\\\..\\\\helpers.py
";
    let edges = run(&[
        ("login.robot", suite),
        ("common.robot", "*** Variables ***\n"),
        ("helpers.py", "x = 1\n"),
    ]);
    assert!(
        !edges
            .iter()
            .any(|e| e.starts_with("login_robot -imports->")),
        "{edges:?}"
    );
}

#[test]
fn robot_backslash_and_package_imports() {
    let suite = "\
*** Settings ***
Resource    ..\\\\res\\\\common.robot
Library    ../libs/
Library    ../bare
";
    let got = run(&[
        ("tests/login.robot", suite),
        ("res/common.robot", "*** Variables ***\n"),
        ("tests/res/common.robot", "*** Variables ***\n"),
        ("libs/__init__.py", "x = 1\n"),
        ("libs.md", "# Libs\n"),
        ("bare.md", "# Bare\n"),
    ]);
    let imports: BTreeSet<String> = got
        .into_iter()
        .filter(|e| e.starts_with("tests_login_robot -imports->"))
        .collect();
    assert_eq!(
        imports,
        set(&[
            "tests_login_robot -imports-> res_common_robot@L2",
            "tests_login_robot -imports-> libs_init_py@L3",
        ])
    );
}

fn graph(files: &[(&str, &str)]) -> crate::model::Graph {
    kinds::register_kinds();
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(rel, _)| rel.to_string()).collect();
    build(resolve(&results, &names, 1))
}

#[test]
fn robot_keyword_takes_no_import_from_another_language() {
    let g = graph(&[
        (
            "kw.resource",
            "*** Keywords ***\nClick\n    Log\nLogin\n    Log\n",
        ),
        ("cli.py", "import click\nimport login\n"),
        ("A.cs", "using Login;\n"),
    ]);
    assert!(g.index("click").is_some() && g.index("login").is_some());
    for from in ["cli_py", "a_cs"] {
        assert!(!g.has_edge(from, "click") && !g.has_edge(from, "login"));
    }
}

#[test]
fn robot_call_targets_robot_keywords_only() {
    let suite = "*** Test Cases ***\nT\n    Log    hello\n    Sleep    1\n";
    let g = graph(&[
        ("s.robot", suite),
        ("log.md", "text\n"),
        ("sleep.md", "# S\n"),
    ]);
    assert!(g.index("log").is_some() && g.index("sleep").is_some());
    assert!(!g.has_edge("s_robot_t", "log") && !g.has_edge("s_robot_t", "sleep"));
}

#[test]
fn robot_call_follows_a_keyword_a_script_takes_the_id_from() {
    let suite = "*** Settings ***\nResource    kw.resource\n*** Test Cases ***\nT\n    Deploy\n";
    let g = graph(&[
        ("deploy", "#!/bin/sh\necho hi\n"),
        ("kw.resource", "*** Keywords ***\nDeploy\n    Log\n"),
        ("s.robot", suite),
    ]);
    assert!(g.index("deploy").is_some());
    assert!(g.has_edge("s_robot_t", &salt_id("deploy", "kw.resource")));
    assert!(!g.has_edge("s_robot_t", "deploy"));
}

// #794 and #1749: graph::build keeps a suite's calls and its import of a Python library.
#[test]
fn robot_calls_and_library_import_survive_the_graph_build() {
    let g = graph(&[
        (
            "s.robot",
            "*** Settings ***\nLibrary    ./helpers.py\n*** Test Cases ***\nT\n    Login\n",
        ),
        ("k.resource", "*** Keywords ***\nLogin\n    Log\n"),
        ("helpers.py", "def helper():\n    pass\n"),
    ]);
    assert!(g.has_edge("s_robot_t", "login"));
    assert!(g.has_edge("s_robot", "helpers_py"));
}
