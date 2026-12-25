//! #679: a typed local under a function-local import, and a package object over its submodule.

use crate::extract::{file_from_bytes, resolve};
use crate::model::Relation;

/// (target file, target label, confidence) of the `calls` edges of `main.py` to a method or `other`.
fn calls(srcs: &[(&str, &str)]) -> Vec<(String, String, String)> {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    let ext = resolve(&results, &files, 1);
    let node = |id: &str| ext.nodes.iter().find(|n| n.id == id);
    let mut v: Vec<_> = (ext.edges.iter())
        .filter(|e| e.relation == Relation::CALLS)
        .filter_map(|e| {
            let t = node(&e.target)?;
            let named = t.label.ends_with("inst()") || t.label == "other()";
            (e.source_file.to_string() == "main.py" && named).then(|| {
                (
                    t.source_file.to_string(),
                    t.label.to_string(),
                    e.confidence.to_string(),
                )
            })
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

fn typed(a: &str, body: &str) -> Vec<(String, String, String)> {
    let b = "class K:\n    def inst(self):\n        pass\n";
    let main = format!("from b import K\n\n{body}");
    calls(&[("a.py", a), ("b.py", b), ("main.py", &main)])
}

const A: &str = "class K:\n    def inst(self):\n        pass\n";

fn hit(file: &str) -> Vec<(String, String, String)> {
    vec![(file.into(), "K.inst()".into(), "INFERRED".into())]
}

#[test]
fn test_typed_local_reads_the_import_of_its_function() {
    for body in [
        "def h():\n    from a import K\n    k = K()\n    k.inst()\n",
        "def h():\n    from a import K\n    k: K = make()\n    k.inst()\n",
        "def h():\n    from a import K\n    k = K()\n    def go():\n        k.inst()\n",
    ] {
        assert_eq!(typed(A, body), hit("a.py"), "{body}");
    }
    let none = "class K:\n    pass\n";
    let body = "def h():\n    from a import K\n    k = K()\n    k.inst()\n";
    assert_eq!(typed(none, body), []);
}

#[test]
fn test_typed_local_keeps_the_class_read_outside_the_import() {
    for body in [
        "def h(k: K):\n    from a import K\n    k.inst()\n",
        "def h():\n    k = K()\n    def inner():\n        from a import K\n    k.inst()\n",
        "def mk() -> K:\n    pass\n\ndef h():\n    from a import K\n    k = mk()\n    k.inst()\n",
    ] {
        assert_eq!(typed(A, body), hit("b.py"), "{body}");
    }
}

#[test]
fn test_typed_local_with_two_classes_of_one_name_has_no_edge() {
    let body = "def h(k: K):\n    k.inst()\n    from a import K\n    k = K()\n";
    assert_eq!(typed(A, body), []);
    let body = "def h(k: K = None):\n    k = K()\n    k.inst()\n";
    assert_eq!(typed(A, body), hit("b.py"));
}

#[test]
fn test_an_import_of_the_submodule_in_another_file_keeps_the_edge() {
    for other in [
        "from .sub import other\n",
        "import pkg.sub\n",
        "def g():\n    from pkg.sub import other\n",
    ] {
        let got = calls(&[
            ("pkg/__init__.py", "sub = object()\n"),
            ("pkg/sub.py", "def other():\n    pass\n"),
            ("pkg/core.py", other),
            (
                "main.py",
                "from pkg import sub\n\ndef f():\n    sub.other()\n",
            ),
        ]);
        assert_eq!(got.len(), 1, "{other}");
    }
}

#[test]
fn test_self_field_reads_the_import_of_its_method() {
    for (class, file) in [
        (
            "    def go(self):\n        from a import K\n        self.k = K()\n        self.k.inst()\n",
            "a.py",
        ),
        (
            "    def set(self):\n        from a import K\n        k = K()\n        self.k = k\n    def go(self):\n        self.k.inst()\n",
            "a.py",
        ),
        (
            "    def set(self, k: K):\n        from a import K\n        self.k = k\n    def go(self):\n        self.k.inst()\n",
            "b.py",
        ),
        (
            "    def set(self):\n        self.k = K()\n    def go(self):\n        self.k.inst()\n",
            "b.py",
        ),
    ] {
        assert_eq!(
            typed(A, &format!("class Z:\n{class}")),
            hit(file),
            "{class}"
        );
    }
    // One class under a module import and a lazy one.
    for class in [
        "    def __init__(self, k: K = None):\n        self.k = k\n    def ensure(self):\n        from b import K\n        self.k = K()\n    def go(self):\n        self.k.inst()\n",
        "    def __init__(self, k: K = None):\n        from b import K\n        if k is None:\n            k = K()\n        self.k = k\n    def go(self):\n        self.k.inst()\n",
        "    def set(self):\n        self.k = K()\n    def reset(self):\n        from b import K\n        self.k = K()\n    def go(self):\n        self.k.inst()\n",
    ] {
        assert_eq!(
            typed(A, &format!("class Z:\n{class}")),
            hit("b.py"),
            "{class}"
        );
    }
    // An external class is no class of the corpus.
    for body in [
        "class Z:\n    def go(self):\n        from redis import K\n        self.k = K()\n        self.k.inst()\n",
        "def h():\n    from redis import K\n    k = K()\n    k.inst()\n",
    ] {
        let k = "class K:\n    def inst(self):\n        pass\n";
        assert_eq!(
            calls(&[("billing/client.py", k), ("main.py", body)]),
            [],
            "{body}"
        );
    }
    let two = "class Z:\n    def set(self):\n        from a import K\n        self.k = K()\n    def reset(self):\n        self.k = K()\n    def go(self):\n        self.k.inst()\n";
    assert_eq!(typed(A, two), []);
}

#[test]
fn test_package_object_hides_the_submodule() {
    let sub = "def other():\n    pass\n";
    let main = "from pkg import sub\n\ndef f():\n    sub.other()\n";
    let run = |init: &str| {
        calls(&[
            ("pkg/__init__.py", init),
            ("pkg/sub.py", sub),
            ("main.py", main),
        ])
    };
    for init in ["sub = object()\n", "sub = Sub()\n", "sub: object = '1.0'\n"] {
        assert_eq!(run(init), [], "{init}");
    }
    let want = [("pkg/sub.py".into(), "other()".into(), "EXTRACTED".into())];
    for init in [
        "sub = importlib.import_module('pkg.sub')\n",
        "sub = LazyLoader('sub', globals())\n",
        "sub = None\n",
        "sub = object()\nfrom .sub import other\n",
    ] {
        assert_eq!(run(init), want, "{init}");
    }
}
