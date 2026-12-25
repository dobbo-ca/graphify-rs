//! D-364 (#389): a call of a shadowed name; upstream `tests/test_python_param_call_shadowing.py`
//! (#5418). D-365: the import of the receiver binds it.

use crate::extract::{file_from_bytes, resolve};
use crate::model::Relation;

/// (caller, target file, target label) of every `calls` edge.
fn calls(srcs: &[(&str, &str)]) -> Vec<(String, String, String)> {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    let ext = resolve(&results, &files, 1);
    let node = |id: &str| ext.nodes.iter().find(|n| n.id == id);
    let mut v: Vec<_> = ext
        .edges
        .iter()
        .filter(|e| e.relation == Relation::CALLS)
        .filter_map(|e| {
            let (s, t) = (node(&e.source)?, node(&e.target)?);
            Some((
                s.label.to_string(),
                t.source_file.to_string(),
                t.label.to_string(),
            ))
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

fn callers(body: &str) -> Vec<String> {
    let lib = "def handler():\n    pass\n";
    let src = format!("from lib import handler\n\n{body}");
    calls(&[("lib.py", lib), ("user.py", &src)])
        .into_iter()
        .map(|c| c.0)
        .collect()
}

#[test]
fn test_call_of_a_shadowed_name_has_no_edge() {
    for body in [
        "def plain(handler):\n    handler()\n",
        "def kwonly(*, handler=None):\n    handler()\n",
        "def star(*handler):\n    handler()\n",
        "def outer(handler):\n    def inner():\n        handler()\n",
        "def outer(handler):\n    class C:\n        def run(self):\n            handler()\n",
        "def lam():\n    f = lambda handler: handler()\n",
        "def assigned():\n    handler = make()\n    handler()\n",
        "def loop(xs):\n    for handler in xs:\n        handler()\n",
        "def comp(xs):\n    [handler() for handler in xs]\n",
        "def outer():\n    def handler():\n        pass\n    def inner(handler):\n        handler()\n",
        "def walrus(x):\n    if handler := x.get:\n        handler()\n",
    ] {
        assert_eq!(callers(body), Vec::<String>::new(), "{body}");
    }
}

#[test]
fn test_call_that_reads_the_import_keeps_its_edge() {
    for (body, want) in [
        ("def real():\n    handler()\n", "real()"),
        (
            "def outer(handler):\n    def inner():\n        global handler\n        handler()\n",
            "inner()",
        ),
        (
            "def outer(handler):\n    def inner():\n        from lib import handler\n        handler()\n",
            "inner()",
        ),
        (
            "def outer(cb=handler()):\n    pass\n\ndef run():\n    handler()\n",
            "run()",
        ),
        (
            "def attr(x):\n    handler.go = x\n    handler()\n",
            "attr()",
        ),
        (
            "def comp(xs):\n    [x for handler in xs]\n    handler()\n",
            "comp()",
        ),
        (
            "def it():\n    [handler for handler in handler()]\n",
            "it()",
        ),
        (
            "def same(mod):\n    handler = mod.handler\n    handler()\n",
            "same()",
        ),
    ] {
        assert!(callers(body).contains(&want.to_string()), "{body}");
    }
}

#[test]
fn test_imported_definition_answers_for_the_receiver() {
    let k = "class K:\n    def make():\n        pass\n";
    let main = "from b import K\n\ndef f():\n    from a import K\n    K.make()\n";
    assert_eq!(
        calls(&[("a.py", k), ("b.py", k), ("main.py", main)]),
        [("f()".into(), "a.py".into(), "K.make()".into())]
    );
    // What the import binds has no `make`: no namesake answers.
    let bare = "class K:\n    pass\n";
    assert_eq!(calls(&[("a.py", bare), ("b.py", k), ("main.py", main)]), []);
    // A module outside the corpus.
    let ext = "from b import K\n\ndef f():\n    from ext import K\n    K.make()\n";
    assert_eq!(calls(&[("b.py", k), ("main.py", ext)]), []);
    // The package binds the name, so it is not the submodule.
    let main = "from pkg import sub\n\ndef f():\n    sub.other()\n";
    for init in [
        "from .impl import sub\n",
        "def sub():\n    pass\n",
        "class sub:\n    pass\n",
    ] {
        let got = calls(&[
            ("main.py", main),
            ("pkg/__init__.py", init),
            ("pkg/impl.py", "def sub():\n    pass\n"),
            ("pkg/sub.py", "def other():\n    pass\n"),
        ]);
        assert_eq!(got, [], "{init}");
    }
}
