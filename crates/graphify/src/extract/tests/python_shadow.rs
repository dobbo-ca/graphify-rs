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

/// (caller, target file, confidence) of every `calls` edge.
fn member_calls(srcs: &[(&str, &str)]) -> Vec<(String, String, String)> {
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
                e.confidence.to_string(),
            ))
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

const CONFIG: &str = "def get(key):\n    return key\n";

/// Upstream `tests/test_python_receiver_shadows_import.py` (#6163), #859: a local value is no
/// module of its name.
#[test]
fn test_rebound_receiver_does_not_resolve_into_the_module() {
    for body in [
        "def load(config: dict):\n    return config.get('x')\n",
        "def load(config):\n    return config.get('x')\n",
        "def load(**config):\n    return config.get('x')\n",
        "def load():\n    config = {}\n    return config.get('x')\n",
        "def load():\n    config = config.sub\n    return config.get('x')\n",
        "def load():\n    config += 1\n    return config.get('x')\n",
        "def load():\n    del config\n    return config.get('x')\n",
        "def load(v):\n    config, y = v\n    return config.get('x')\n",
        "def load(items):\n    for config in items:\n        return config.get('x')\n",
        "def load(v):\n    if (config := v):\n        return config.get('x')\n",
        "def load(v):\n    any((config := x) for x in v)\n    return config.get('x')\n",
        "def load(p):\n    with open(p) as config:\n        return config.get('x')\n",
        "def load(p):\n    with open(p) as (config, y):\n        return config.get('x')\n",
        "def load():\n    try:\n        pass\n    except Exception as config:\n        config.get('x')\n",
        "def load(v):\n    match v:\n        case [config]:\n            config.get('x')\n",
        "def load(v):\n    match v:\n        case [1] as config:\n            config.get('x')\n",
        "def load(v):\n    match v:\n        case [*config]:\n            config.get('x')\n",
        "def load():\n    def config():\n        pass\n    config.get('x')\n",
        "def load(settings):\n    def inner():\n        return config.get('x')\n    config = settings\n    return inner\n",
        "def load(config):\n    class Record:\n        value = config.get('x')\n    return Record\n",
        "def load(config):\n    class Record:\n        def render(self):\n            return config.get('x')\n",
        "def load():\n    return lambda config: config.get('x')\n",
        "def load(items):\n    return [config.get('x') for config in items]\n",
        "def load(items):\n    return [row for config in items for row in config.get('x')]\n",
        "def load():\n    import other as config\n    return config.get('x')\n",
    ] {
        let src = format!("import config\n\n{body}\ndef real():\n    config.get('x')\n");
        let got = member_calls(&[
            ("app.py", &src),
            ("config.py", CONFIG),
            ("other.py", "def other():\n    pass\n"),
        ]);
        let real = [("real()".into(), "config.py".into(), "EXTRACTED".into())];
        assert_eq!(got, real, "{body}");
    }
    // `from pkg import config`, and an imported class.
    let src = "from pkg import config\n\ndef load(config):\n    config.get('x')\n";
    let pkg = [
        ("app.py", src),
        ("pkg/__init__.py", ""),
        ("pkg/config.py", CONFIG),
    ];
    assert_eq!(member_calls(&pkg), []);
    let src = "from models import User\n\ndef f(User):\n    User.save()\n\ndef real():\n    User.save()\n";
    let models = "class User:\n    def save(self):\n        pass\n";
    assert_eq!(
        member_calls(&[("app.py", src), ("models.py", models)]),
        [("real()".into(), "models.py".into(), "EXTRACTED".into())]
    );
    // `import pkg.sub` binds `pkg`, and a parameter hides both.
    let src = "import pkg.sub\n\ndef go(sub):\n    sub.get('x')\n";
    let pkg = [
        ("app.py", src),
        ("pkg/__init__.py", ""),
        ("pkg/sub.py", CONFIG),
    ];
    assert_eq!(member_calls(&pkg), []);
}

#[test]
fn test_receiver_that_reads_the_module_is_extracted() {
    for (body, caller) in [
        (
            "def load(items):\n    names = [config for config in items]\n    config.get('x')\n",
            "load()",
        ),
        (
            "def load(items):\n    any(config for config in items)\n    config.get('x')\n",
            "load()",
        ),
        (
            "def load(items):\n    {config: 1 for config in items}\n    config.get('x')\n",
            "load()",
        ),
        (
            "def load():\n    return [config for config in config.get('x')]\n",
            "load()",
        ),
        (
            "def load():\n    return {config: 1 for config in config.get('x')}\n",
            "load()",
        ),
        (
            "def load():\n    return lambda config=config.get('x'): config\n",
            "load()",
        ),
        (
            "def load(config):\n    def inner():\n        global config\n        config.get('x')\n",
            "inner()",
        ),
        (
            "def load():\n    config.debug = True\n    config.get('x')\n",
            "load()",
        ),
    ] {
        let src = format!("import config\n\n{body}");
        assert_eq!(
            member_calls(&[("app.py", &src), ("config.py", CONFIG)]),
            [(caller.into(), "config.py".into(), "EXTRACTED".into())],
            "{body}"
        );
    }
}

fn dotted(caller: &str) -> Vec<(String, String, String)> {
    member_calls(&[
        ("a/__init__.py", ""),
        ("a/b/__init__.py", ""),
        ("a/b/c.py", "def f():\n    pass\n"),
        ("c.py", caller),
        ("pkg/__init__.py", ""),
        ("pkg/mod.py", "def f():\n    pass\n\nclass K:\n    pass\n"),
        ("pkg/other.py", "def f():\n    pass\n"),
        ("x/__init__.py", ""),
        ("x/y.py", "def f():\n    pass\n"),
    ])
}

/// Upstream `tests/test_python_dotted_import_calls.py` (#6161), #859.
#[test]
fn test_dotted_module_path_call_is_extracted() {
    for (src, files) in [
        (
            "import pkg.mod\n\ndef h():\n    pkg.mod.f()\n",
            &["pkg/mod.py"][..],
        ),
        (
            "import pkg.mod\n\ndef h():\n    pkg.mod.K()\n",
            &["pkg/mod.py"],
        ),
        ("import a.b.c\n\ndef h():\n    a.b.c.f()\n", &["a/b/c.py"]),
        (
            "import pkg.mod\nimport pkg.other\n\ndef h():\n    pkg.mod.f()\n    pkg.other.f()\n",
            &["pkg/mod.py", "pkg/other.py"],
        ),
        (
            "import pkg.mod\n\npkg.mod.debug = 1\n\ndef h():\n    pkg.mod.f()\n",
            &["pkg/mod.py"],
        ),
        (
            "def h():\n    import pkg.mod\n    pkg.mod.f()\n",
            &["pkg/mod.py"],
        ),
    ] {
        let want: Vec<_> = files
            .iter()
            .map(|f| ("h()".to_string(), f.to_string(), "EXTRACTED".to_string()))
            .collect();
        assert_eq!(dotted(src), want, "{src}");
    }
}

#[test]
fn test_dotted_call_without_a_clean_binding_has_no_edge() {
    for src in [
        "import pkg.mod as m\n\ndef h():\n    pkg.mod.f()\n",
        "import pkg.mod\n\ndef h(pkg):\n    pkg.mod.f()\n",
        "import pkg.mod\n\ndef h():\n    pkg = object()\n    pkg.mod.f()\n",
        "import pkg.mod\nimport x.y as pkg\n\ndef h():\n    pkg.mod.f()\n",
        "import pkg.mod\nfrom q import pkg\n\ndef h():\n    pkg.mod.f()\n",
        "import pkg.mod\n\npkg = object()\n\ndef h():\n    pkg.mod.f()\n",
        "import pkg.other\n\ndef h():\n    pkg.mod.f()\n",
        "import pkg.mod\n\ndef h():\n    pkg.mod.get().f()\n",
        "def h():\n    import pkg.mod\n    import x.y as pkg\n    pkg.mod.f()\n",
        "import pkg.mod\n\ndef h():\n    import pkg.other\n    pkg = 1\n    pkg.mod.f()\n",
    ] {
        assert_eq!(dotted(src), [], "{src}");
    }
}

/// The module lies off the import path of its caller, as `src/pkg` does for `tests/`.
#[test]
fn test_dotted_module_of_a_src_layout_is_extracted() {
    let module = "def f():\n    pass\n\nclass K:\n    pass\n";
    let top = "import pkg.mod\n\ndef h():\n    pkg.mod.f()\n";
    let class = "import pkg.mod\n\ndef h():\n    pkg.mod.K()\n";
    let inner = "def h():\n    import pkg.mod\n    pkg.mod.f()\n";
    let alias = "import pkg.mod as m\n\ndef h():\n    m.f()\n";
    for caller in ["tests/c.py", "run.py", "tools/x/run.py"] {
        for src in [top, class, inner, alias] {
            // A package under `src/`, a package elsewhere, and a directory with no `__init__.py`.
            for (root, init) in [("src", true), ("backend", true), ("backend", false)] {
                let file = format!("{root}/pkg/mod.py");
                let pkg = format!("{root}/pkg/__init__.py");
                let mut srcs = vec![(caller, src), (file.as_str(), module)];
                if init {
                    srcs.push((&pkg, ""));
                }
                let want = [("h()".to_string(), file.clone(), "EXTRACTED".to_string())];
                assert_eq!(member_calls(&srcs), want, "{caller} {file} {init} {src}");
            }
        }
    }
    // Two such modules, one of them without `f`, and `app.pkg.mod`, which is no `pkg.mod`.
    for srcs in [
        [("a/pkg/mod.py", module), ("b/pkg/mod.py", "")],
        [("app/__init__.py", ""), ("app/pkg/mod.py", module)],
    ] {
        let srcs = [&[("tests/c.py", top)][..], &srcs].concat();
        assert_eq!(member_calls(&srcs), [], "{srcs:?}");
    }
}

/// D-366: an import under `if TYPE_CHECKING:` binds nothing in a module off the import path too.
#[test]
fn test_type_checking_import_of_a_src_layout_has_no_edge() {
    let run = "from pkg.impl import f\n";
    let types =
        "from typing import TYPE_CHECKING\n\nif TYPE_CHECKING:\n    from pkg.impl import f\n";
    for src in [
        "import pkg.tc\n\ndef h():\n    pkg.tc.f()\n",
        "import pkg.tc as q\n\ndef h():\n    q.f()\n",
        "def h():\n    import pkg.tc\n    pkg.tc.f()\n",
    ] {
        let calls = |tc| {
            let mut v = member_calls(&[
                ("app/main.py", src),
                ("src/pkg/__init__.py", ""),
                ("src/pkg/impl.py", "def f():\n    pass\n"),
                ("src/pkg/tc.py", tc),
            ]);
            // `q.f()` still names the external node of the import.
            v.retain(|(_, file, _)| !file.is_empty());
            v
        };
        assert_eq!(calls(types), [], "{src}");
        let want = ("h()".into(), "src/pkg/impl.py".into(), "EXTRACTED".into());
        assert_eq!(calls(run), [want], "{src}");
    }
}

/// The work must not grow with the depth or the number of the `global` statements: at the former
/// cost (2^depth) this test does not end.
#[test]
fn test_nested_and_repeated_globals_are_read_once() {
    let mut nested = String::from("import config\n\n");
    for i in 0..60 {
        nested += &format!("{0}def f{i}():\n{0} global config\n", " ".repeat(i));
    }
    let read = format!("{nested}{}config.get('x')\n", " ".repeat(60));
    let srcs = [("app.py", read.as_str()), ("config.py", CONFIG)];
    let want = ("f59()".into(), "config.py".into(), "EXTRACTED".into());
    assert_eq!(member_calls(&srcs), [want]);
    // The innermost def rebinds it.
    let bound = format!("{read}{}config = 1\n", " ".repeat(60));
    assert_ne!(
        member_calls(&[("app.py", &bound), srcs[1]]),
        member_calls(&srcs)
    );
}
