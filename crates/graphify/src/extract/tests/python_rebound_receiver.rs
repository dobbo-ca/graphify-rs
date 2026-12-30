//! #1020: statement order decides what `M.run()` calls when a module import and another
//! module-level statement bind `M`.

use crate::extract::{file_from_bytes, resolve};
use crate::model::Relation;

const SVC: &str = "class M:\n    @staticmethod\n    def run():\n        return 3\n\nclass C(M):\n    @staticmethod\n    def run():\n        return 4\n";

/// The files that hold the targets of the `calls` edges of `use()`.
fn callees(head: &str) -> Vec<String> {
    crate::extract::kinds::register_kinds();
    let run = "def run():\n    return 1\n";
    let src = format!("{head}\ndef use():\n    return M.run()\n");
    let srcs = [
        ("mathlib.py", run),
        ("M.py", run),
        ("pkg/__init__.py", ""),
        ("pkg/mathlib.py", run),
        ("svc.py", SVC),
        ("caller.py", &src),
    ];
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    let ext = resolve(&results, &files, 1);
    let node = |id: &str| ext.nodes.iter().find(|n| n.id == id);
    (ext.edges.iter())
        .filter(|e| e.relation == Relation::CALLS)
        .filter(|e| node(&e.source).is_some_and(|n| n.label == "use()"))
        .filter_map(|e| Some(node(&e.target)?.source_file.to_string()))
        .collect()
}

const CLASS: &str = "class M:\n    @staticmethod\n    def run():\n        return 2\n";

fn indented() -> String {
    CLASS.lines().map(|l| format!("    {l}\n")).collect()
}

#[test]
fn a_class_after_the_import_wins() {
    for import in [
        "import mathlib as M",
        "from pkg import mathlib as M",
        "import M",
    ] {
        assert_eq!(
            callees(&format!("{import}\n\n{CLASS}")),
            ["caller.py"],
            "{import}"
        );
    }
}

#[test]
fn an_import_after_the_class_wins() {
    for (import, file) in [
        ("import mathlib as M", "mathlib.py"),
        ("from pkg import mathlib as M", "pkg/mathlib.py"),
        ("import M", "M.py"),
    ] {
        assert_eq!(callees(&format!("{CLASS}\n{import}\n")), [file], "{import}");
    }
}

#[test]
fn an_except_fallback_class_keeps_the_module() {
    let head = format!(
        "try:\n    import mathlib as M\nexcept ImportError:\n{}",
        indented()
    );
    assert_eq!(callees(&head), ["mathlib.py"]);
}

#[test]
fn a_branch_or_an_assignment_gives_no_edge() {
    let class = indented();
    for head in [
        format!("if x:\n    import mathlib as M\nelse:\n{class}"),
        format!("if x:\n    import M\nelse:\n{class}"),
        "import mathlib as M\nM = None\n".into(),
        "import M\nM = None\n".into(),
    ] {
        assert_eq!(callees(&head), Vec::<String>::new(), "{head}");
    }
}

// A from-import of a class is a class reference, not a module: order drops no edge.
#[test]
fn a_rebound_class_import_keeps_its_call() {
    let class = indented();
    for head in [
        "from svc import M\nfrom tracing import trace\nM = trace(M)\n".to_string(),
        "if x:\n    from svc import M\nelse:\n    M = object\n".into(),
        format!("if x:\n    from enum import M\nelse:\n{class}"),
        format!("if x:\n    from svc import M as M\nelse:\n{class}"),
    ] {
        assert_eq!(callees(&head).len(), 1, "{head}");
    }
    let head = format!("if x:\n    from svc import C as M\nelse:\n{class}");
    assert_eq!(callees(&head).len(), 1, "{head}");
}

// With no module of the corpus behind the import, the local class is what can be called.
#[test]
fn an_external_import_leaves_the_fallback_class() {
    for head in [
        format!(
            "try:\n    import _fast as M\nexcept ImportError:\n{}",
            indented()
        ),
        format!("{CLASS}\nimport _fast as M\n"),
    ] {
        assert_eq!(callees(&head), ["caller.py"], "{head}");
    }
}

#[test]
fn many_rebound_imports_are_not_quadratic() {
    let head = format!(
        "{}M = 1\n",
        "if x:\n    import mathlib as M\n".repeat(20_000)
    );
    let start = std::time::Instant::now();
    assert_eq!(callees(&head), Vec::<String>::new());
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}
