//! D-195: COBOL (`.cbl`, `.cob`, `.cobol`, `.cpy`) as upstream 0.9.126 `extractors/cobol.py`.
//! Each expectation is what upstream gave for the same source.

use std::collections::BTreeSet;

use crate::extract::{file_from_bytes, kinds, resolve};

fn run(files: &[(&str, &str)]) -> (BTreeSet<String>, BTreeSet<String>) {
    kinds::register_kinds();
    let results: Vec<_> = files
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(rel, _)| rel.to_string()).collect();
    let ext = resolve(&results, &names, 1);
    let label = |id: &str| {
        ext.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.to_string())
    };
    let nodes = ext
        .nodes
        .iter()
        .filter(|n| !n.source_location.is_empty())
        .map(|n| format!("{}@{}", n.label, n.source_location))
        .collect();
    let edges = ext
        .edges
        .iter()
        .map(|e| {
            format!(
                "{} -{}-> {}@{}",
                label(&e.source),
                e.relation.as_str(),
                label(&e.target),
                e.source_location
            )
        })
        .collect();
    (nodes, edges)
}

fn has(set: &BTreeSet<String>, want: &[&str]) {
    for w in want {
        assert!(set.contains(*w), "missing {w:?} in {set:#?}");
    }
}

const FIXED: &str = "       IDENTIFICATION DIVISION.
       PROGRAM-ID. OUTER.
       DATA DIVISION.
       WORKING-STORAGE SECTION.
       01  WS-REC.
           05 WS-NAME     PIC X(10).
           05 FILLER      PIC X.
       PROCEDURE DIVISION.
       A-PARA.
           PERFORM B-PARA THRU D-PARA.
           GO TO C-PARA.
           CALL 'SUBPRG' USING A.
           DISPLAY 'CALL \"NOTACALL\"'.
       B-PARA.
           DISPLAY 'X'.
       C-PARA.
           PERFORM LOOP-PARA UNTIL DONE.
       D-PARA.
           STOP RUN.
       LOOP-PARA.
           EXIT.
";

#[test]
fn programs_paragraphs_data_items_and_performs() {
    let (nodes, edges) = run(&[("t/prog.cbl", FIXED)]);
    has(
        &nodes,
        &[
            "prog.cbl@L1",
            "OUTER@L2",
            "WS-REC@L5",
            "WS-NAME@L6",
            "A-PARA@L9",
            "B-PARA@L14",
            "C-PARA@L16",
            "D-PARA@L18",
        ],
    );
    assert!(!nodes.iter().any(|n| n.starts_with("FILLER")), "{nodes:#?}");
    has(
        &edges,
        &[
            "prog.cbl -contains-> OUTER@L2",
            "OUTER -contains-> A-PARA@L9",
            "OUTER -contains-> WS-REC@L5",
            // PERFORM B THRU D: both ends, and C between them (the GO TO C made that edge first).
            "A-PARA -calls-> B-PARA@L10",
            "A-PARA -calls-> D-PARA@L10",
            "A-PARA -calls-> C-PARA@L11",
            "C-PARA -calls-> LOOP-PARA@L17",
        ],
    );
}

#[test]
fn a_call_to_a_program_of_the_corpus_is_an_edge_and_a_string_is_not() {
    let other = "       IDENTIFICATION DIVISION.
       PROGRAM-ID. SUBPRG.
       PROCEDURE DIVISION.
       S-PARA.
           STOP RUN.
";
    let (_, edges) = run(&[("t/prog.cbl", FIXED), ("t/sub.cbl", other)]);
    has(&edges, &["A-PARA -calls-> SUBPRG@L12"]);
    assert!(!edges.iter().any(|e| e.contains("NOTACALL")), "{edges:#?}");
}

#[test]
fn free_format_copy_and_go_to() {
    let src = ">>SOURCE FORMAT FREE
identification division.
program-id. freeprog.
procedure division.
start-para.
    perform work-para.
    go to finish.
work-para.
    display \"x\". *> comment
finish.
    stop run.
";
    let (nodes, edges) = run(&[("t/free.cob", src)]);
    has(
        &nodes,
        &["FREEPROG@L3", "START-PARA@L5", "WORK-PARA@L8", "FINISH@L10"],
    );
    has(
        &edges,
        &[
            "START-PARA -calls-> WORK-PARA@L6",
            "START-PARA -calls-> FINISH@L7",
        ],
    );
}

#[test]
fn copy_makes_a_reference_node_and_an_import_of_the_copybook_file() {
    let prog = "       IDENTIFICATION DIVISION.
       PROGRAM-ID. MAINPRG.
       DATA DIVISION.
       WORKING-STORAGE SECTION.
       COPY BOOK1.
       PROCEDURE DIVISION.
       MAIN-PARA.
           PERFORM SHARED-PARA.
";
    let book = "       SHARED-PARA.
           DISPLAY 'S'.
           PERFORM MAIN-PARA.
";
    let (nodes, edges) = run(&[("t/main.cbl", prog), ("t/book1.cpy", book)]);
    has(&nodes, &["BOOK1@L5", "SHARED-PARA@L1"]);
    has(
        &edges,
        &[
            "MAINPRG -contains-> BOOK1@L5",
            "MAINPRG -imports_from-> book1.cpy@L5",
            // The PERFORMs that name a paragraph of the other file, in both directions.
            "MAIN-PARA -calls-> SHARED-PARA@L8",
            "SHARED-PARA -calls-> MAIN-PARA@L3",
        ],
    );
}

#[test]
fn a_nested_program_restores_its_parent_at_end_program() {
    let src = "       IDENTIFICATION DIVISION.
       PROGRAM-ID. OUTER.
       PROCEDURE DIVISION.
       O-PARA.
           CONTINUE.
       IDENTIFICATION DIVISION.
       PROGRAM-ID. INNER.
       PROCEDURE DIVISION.
       I-PARA.
           PERFORM O-PARA.
       END PROGRAM INNER.
       E-PARA.
           CONTINUE.
       END PROGRAM OUTER.
";
    let (_, edges) = run(&[("t/nest.cbl", src)]);
    has(
        &edges,
        &[
            "OUTER -contains-> O-PARA@L4",
            "OUTER -contains-> E-PARA@L12",
            "INNER -contains-> I-PARA@L9",
            "nest.cbl -contains-> INNER@L7",
        ],
    );
}

/// Each `PERFORM A THRU Z` has an edge per paragraph between the two.
#[test]
fn performs_of_all_paragraphs_make_a_bounded_number_of_edges() {
    let n = 500;
    let mut src = FIXED[..FIXED.find("       DATA DIVISION").unwrap()].to_string();
    src.push_str("       PROCEDURE DIVISION.\n");
    for i in 0..n {
        src.push_str(&format!(
            "       P{i}.\n           PERFORM P0 THRU P{}.\n",
            n - 1
        ));
    }
    let res = file_from_bytes("a.cbl", src.as_bytes());
    assert!(res.edges.len() < 20 * 2 * n, "{} edges", res.edges.len());
    // Past the limit a range still reaches its first and its last paragraph.
    let reached = |from: &str| {
        let id = |l: &str| &res.nodes.iter().find(|n| n.label == l).unwrap().id;
        let all = res.edges.iter().filter(|e| e.source == *id(from));
        [*id("P0"), *id("P499")].map(|t| all.clone().any(|e| e.target == t))
    };
    assert_eq!(reached("P498"), [true, true]);
}

/// Each `CALL` read the literals of its line again.
#[test]
fn calls_on_one_long_line_are_linear() {
    let src = format!(
        "       >>SOURCE FORMAT FREE\nIDENTIFICATION DIVISION.\nPROGRAM-ID. X.\n\
         PROCEDURE DIVISION.\nP1.\n{}DISPLAY \"CALL 'B' \" CALL 'C'\n",
        "CALL 'A' ".repeat(5000)
    );
    let start = std::time::Instant::now();
    let res = file_from_bytes("a.cbl", src.as_bytes());
    assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
    assert_eq!(res.calls.len(), 5001);
    assert!(!res.call_text.contains(&"B".to_string()));
}
