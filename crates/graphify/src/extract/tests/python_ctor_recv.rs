//! #861: upstream `tests/test_python_constructor_receiver_calls.py` (#5927),
//! `tests/test_python_overload_impl_location.py` (#5892, #5955) and the submodule import of a
//! function (#6197).

use crate::extract::{file_from_bytes, resolve};
use crate::model::{Extraction, Relation};

const MOD: &str = "class Base:\n    def up(self):\n        return 0\n\n\nclass Cls(Base):\n    def m(self):\n        return 1\n\n    @classmethod\n    def from_url(cls, url):\n        return cls()\n\n\ndef make():\n    return Cls()\n";

fn extract(srcs: &[(&str, &str)]) -> Extraction {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    resolve(&results, &files, 1)
}

/// (target label, confidence) of the calls of `caller.py`, less those of a function or a class.
fn calls(body: &str) -> Vec<(String, String)> {
    let ext = extract(&[
        ("caller.py", body),
        ("pkg/__init__.py", ""),
        ("pkg/mod.py", MOD),
    ]);
    let mut v: Vec<_> = (ext.edges.iter())
        .filter(|e| e.relation == Relation::CALLS && e.source_file.to_string() == "caller.py")
        .filter_map(|e| {
            let t = ext.nodes.iter().find(|n| n.id == e.target)?;
            Some((t.label.to_string(), e.confidence.to_string()))
        })
        .filter(|(l, _)| l.contains('.') && l != "Cls.from_url()")
        .collect();
    v.sort();
    v
}

#[test]
fn test_a_method_called_on_a_fresh_instance_is_a_call() {
    for (body, want) in [
        (
            "from pkg.mod import Cls\n\n\ndef run():\n    return Cls().m()\n",
            "Cls.m()",
        ),
        (
            "from pkg.mod import Cls\n\n\ndef run():\n    return Cls().up()\n",
            "Base.up()",
        ),
        (
            "from pkg import mod\n\n\ndef run():\n    return mod.Cls().m()\n",
            "Cls.m()",
        ),
        (
            "import pkg.mod as m\n\n\ndef run():\n    return m.Cls().m()\n",
            "Cls.m()",
        ),
        (
            "import pkg.mod\n\n\ndef run():\n    return pkg.mod.Cls().m()\n",
            "Cls.m()",
        ),
        (
            "class Local:\n    def go(self):\n        return 1\n\n\ndef run():\n    return Local().go()\n",
            "Local.go()",
        ),
        (
            "from pkg.mod import Cls\nys = [Cls for Cls in xs]\n\n\ndef run():\n    return Cls().m()\n",
            "Cls.m()",
        ),
        (
            "def run():\n    from pkg.mod import Cls\n    return Cls().m()\n",
            "Cls.m()",
        ),
        (
            "from pkg.mod import Cls\n\n\ndef run():\n    from pkg.mod import Cls\n    return Cls().m()\n",
            "Cls.m()",
        ),
        (
            "from pkg.mod import Cls\n\n\ndef other(Cls):\n    return Cls\n\n\ndef run():\n    return Cls().m()\n",
            "Cls.m()",
        ),
    ] {
        assert_eq!(calls(body), [(want.into(), "INFERRED".into())], "{body}");
    }
}

#[test]
fn test_an_unproven_constructor_receiver_gets_no_edge() {
    let imp = "from pkg.mod import Cls\n";
    let run = "\n\ndef run():\n    return Cls().m()\n";
    let mut bodies: Vec<String> = [
        "def run():\n    return make().m()\n",
        "def run():\n    return Cls.from_url('x').m()\n",
        "def run():\n    return Cls().missing()\n",
        "def run(Cls):\n    return Cls().m()\n",
        "def run():\n    Cls = pick()\n    return Cls().m()\n",
        "def run(xs):\n    for Cls in xs:\n        Cls().m()\n",
        "def run(xs):\n    return [Cls().m() for Cls in xs]\n",
        "def run():\n    return lambda Cls: Cls().m()\n",
        "def outer(Cls):\n    def run():\n        return Cls().m()\n    return run\n",
        "def outer():\n    Cls = pick()\n    def run():\n        return Cls().m()\n    return run\n",
    ]
    .iter()
    .map(|b| format!("{imp}from pkg.mod import make\n\n\n{b}"))
    .collect();
    for rebind in [
        "Cls = pick()\n",
        "if FLAG:\n    Cls = pick()\n",
        "for Cls in xs:\n    pass\n",
    ] {
        bodies.push(format!("{imp}{rebind}{run}"));
    }
    for local in [
        "from ext import Cls",
        "from ext import Other as Cls",
        "from pkg.mod import make as Cls",
        "import ext as Cls",
    ] {
        bodies.push(format!(
            "{imp}\n\ndef run():\n    {local}\n    return Cls().m()\n"
        ));
        bodies.push(format!("{imp}\n\ndef outer():\n    {local}\n    def run():\n        return Cls().m()\n    return run\n"));
    }
    for body in [
        // Not visible from the caller, and visible in another function alone.
        run,
        "def other():\n    from pkg.mod import Cls\n\n\ndef run():\n    return Cls().m()\n",
        "from pkg import mod\n\n\ndef run(mod):\n    return mod.Cls().m()\n",
        "from pkg import mod\n\n\ndef run():\n    import ext as mod\n    return mod.Cls().m()\n",
        "from ext import Cls\n\n\ndef run():\n    return Cls().m()\n",
        "class Local:\n    def go(self):\n        return 1\n\n\ndef run():\n    from ext import Local\n    return Local().go()\n",
    ] {
        bodies.push(body.to_string());
    }
    for body in bodies {
        assert_eq!(calls(&body), [], "{body}");
    }
}

#[test]
fn test_a_class_name_that_the_module_binds_again_gets_no_edge() {
    let class = "class Cls:\n    def m(self):\n        pass\n";
    let run = "def r():\n    return Cls().m()\n";
    let hits = |srcs: &[(&str, &str)]| {
        let ext = extract(srcs);
        let is_m =
            |e: &&crate::model::Edge| e.relation == Relation::CALLS && e.target.ends_with("_cls_m");
        ext.edges.iter().filter(is_m).count()
    };
    for again in [
        "class Other:\n    def m(self):\n        pass\nCls = Other\n",
        "Cls = make()\n",
        "for Cls in [1]:\n    pass\n",
        "from ext import Cls\n",
        "def Cls():\n    return 3\n",
        "def wrap():\n    global Cls\n    Cls = make()\n",
        "if X:\n    Cls = make()\n",
        "del Cls\n",
    ] {
        let module = format!("{class}{again}");
        assert_eq!(hits(&[("a.py", &format!("{module}{run}"))]), 0, "{again}");
        // Nor through an import of the name.
        let caller = format!("from a import Cls\n{run}");
        assert_eq!(hits(&[("a.py", &module), ("b.py", &caller)]), 0, "{again}");
    }
    let wrap = "from a import Cls, make\ndef wrap():\n    global Cls\n    Cls = make()\n";
    assert_eq!(
        hits(&[("a.py", class), ("b.py", &format!("{wrap}{run}"))]),
        0
    );
    // The class is what the name ends with.
    for module in [
        format!("Cls = None\n{class}"),
        format!("{class}{class}"),
        format!("{class}def other():\n    Cls = 1\n"),
        format!("{class}def other():\n    global Cls\n    print(Cls)\n"),
    ] {
        assert_eq!(hits(&[("a.py", &format!("{module}{run}"))]), 1, "{module}");
    }
}

/// The locations of the node `label` of `m.py` and of the edge from its owner.
fn located(src: &str, label: &str) -> (String, String) {
    let ext = extract(&[("m.py", src)]);
    let n = ext.nodes.iter().find(|n| n.label == label).unwrap();
    let mut es = (ext.edges.iter()).filter(|e| {
        e.target == n.id && matches!(e.relation, Relation::CONTAINS | Relation::METHOD)
    });
    (
        n.source_location.to_string(),
        es.next().unwrap().source_location.to_string(),
    )
}

#[test]
fn test_an_overloaded_callable_is_located_at_its_implementation() {
    let def = "@overload\ndef f(x: int) -> int: ...\n@t.overload\ndef f(x: str) -> str: ...\n";
    let nested = def.replace('\n', "\n    ");
    for (src, label, want) in [
        (format!("{def}def f(x):\n    return x\n"), "f()", "L5"),
        (format!("class C:\n    {nested}def f(self, x):\n        return x\n"), "C.f()", "L6"),
        (format!("def o():\n    {nested}def f(x):\n        return x\n"), "f()", "L6"),
        // With no implementation the first stub stays, as does the getter of a property.
        (format!("class P(Protocol):\n    {nested}pass\n"), "P.f()", "L3"),
        ("class C:\n    @property\n    def x(self):\n        return 1\n    @x.setter\n    def x(self, v):\n        pass\n".into(), "C.x()", "L3"),
    ] {
        assert_eq!(located(&src, label), (want.into(), want.into()), "{src}");
    }
}

#[test]
fn test_a_submodule_import_in_a_function_is_an_import_of_the_file() {
    let imports = |v: &str| -> Vec<(String, String)> {
        let ext = extract(&[
            ("v.py", v),
            ("a/__init__.py", ""),
            ("a/b/__init__.py", "x = 1\n"),
            ("a/b/c.py", "def f():\n    pass\n"),
        ]);
        (ext.edges.iter())
            .filter(|e| e.relation == Relation::IMPORTS_FROM && e.target == "a_b_c_py")
            .map(|e| (e.context.to_string(), e.source_location.to_string()))
            .collect()
    };
    let want = |l: &str| [("submodule_import".to_string(), l.to_string())];
    assert_eq!(
        imports("def r():\n    from a.b import c\n    c.f()\n"),
        want("L2")
    );
    // Once, beside the import of the module level.
    let both = "from a.b import c\n\n\ndef r():\n    from a.b import c\n    c.f()\n";
    assert_eq!(imports(both), want("L1"));
    assert_eq!(imports("def r():\n    from a.b import x\n"), []);
}
