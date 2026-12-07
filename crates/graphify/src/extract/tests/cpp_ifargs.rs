//! graphify-rs-0gc.32 (D-151; upstream 0.9.126 #5115, `tests/test_cpp_conditional_initializers.py`):
//! the parity fixture `c105/cppcond`. A `#if` inside an argument list or initializer list makes
//! tree-sitter drop the outer call; one view per branch recovers it.

use std::collections::BTreeSet;

use crate::extract::file_from_bytes;

fn calls(rel: &str, src: &str) -> BTreeSet<(String, String)> {
    let r = file_from_bytes(rel, src.as_bytes());
    r.calls
        .iter()
        .map(|c| {
            (
                r.call_text[c.caller_id as usize].clone(),
                r.call_text[c.callee as usize].clone(),
            )
        })
        .collect()
}

const COND: &str = "int First() { return 1; }\nint Second() { return 2; }\n\
void Run() {\n  int values[] = {\n#if FEATURE\n    First()\n#else\n    Second()\n#endif\n  };\n}\n\
void Call(int a, int b) {}\nvoid Run2() {\n  Call(1,\n#ifdef X\n    First()\n#else\n    Second()\n#endif\n  );\n}\n\
void After() {}\n";

#[test]
fn test_if_split_argument_list() {
    let c = calls("conditional.cpp", COND);
    let has = |from: &str, to: &str| c.iter().any(|(a, b)| a.ends_with(from) && b == to);
    assert!(has("run2", "Call"), "{c:?}");
    assert!(has("run2", "First"), "{c:?}");
    assert!(has("run2", "Second"), "{c:?}");
    assert!(has("run", "First"), "{c:?}");
    assert!(has("run", "Second"), "{c:?}");
}

#[test]
fn test_if_in_statement_position_is_left_alone() {
    let src =
        "void A() {}\nvoid B() {}\nvoid Run() {\n#ifdef X\n  A();\n#else\n  B();\n#endif\n}\n";
    let c = calls("s.cpp", src);
    assert!(c.iter().any(|(_, b)| b == "A") && c.iter().any(|(_, b)| b == "B"));
}

#[test]
fn test_file_scope_if_is_not_recovered() {
    let src = "void Use(int a, int b) {}\nvoid A(int) {}\nvoid B(int) {}\nvoid C(int) {}\n\
void Run(){ Use(1,\n#if ONE\n A(1,\n#elif TWO\n B(2,\n#else\n C(3,\n#endif\n 4)); }\n\
#ifdef _WIN32\nvoid WinOnly() { A(5); }\n#else\nvoid PosixOnly() { B(6); }\n#endif\n";
    let r = file_from_bytes("t.cpp", src.as_bytes());
    let labels: Vec<_> = r.nodes.iter().map(|n| n.label.as_str()).collect();
    assert!(labels.contains(&"WinOnly()"), "{labels:?}");
    assert!(labels.contains(&"PosixOnly()"), "{labels:?}");
}
