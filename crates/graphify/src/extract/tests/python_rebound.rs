//! D-366 (#860): the import that a module leaves a name bound to; upstream
//! `tests/test_python_package_reexport_module_call.py` (#6030, #6079) and the annotation cases of
//! `tests/test_python_external_import_calls.py` (#6176).

use crate::extract::{file_from_bytes, resolve};
use crate::model::{Extraction, Relation};

const CORE: &str = "class Engine:\n    pass\n\n\ndef helper():\n    return 1\n";
const ALT: &str = "def helper():\n    return 3\n";
const DEF: &str = "def helper():\n    return 0\n";
const IMPORT: &str = "from .core import helper\n";
const TYPING: &str = "from typing import TYPE_CHECKING\n\n";
const MODELS: &str = "class Config: pass\nclass Local: pass\nclass Request: pass\n";

fn graph(srcs: &[(&str, &str)]) -> Extraction {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    resolve(&results, &files, 1)
}

/// The file of every callee of `go()` in main.py, but for `load()`.
fn callees(init: &str, main: &str) -> Vec<String> {
    let ext = graph(&[
        ("pkg/__init__.py", init),
        ("pkg/core.py", CORE),
        ("pkg/alt.py", ALT),
        ("main.py", main),
    ]);
    let calls = ext.edges.iter().filter(|e| e.relation == Relation::CALLS);
    let mut v: Vec<String> = calls
        .filter(|e| e.source.ends_with("_go"))
        .filter_map(|e| ext.nodes.iter().find(|n| n.id == e.target))
        .map(|n| format!("{}:{}", n.source_file, n.label))
        .collect();
    v.sort();
    let load = v.iter().position(|c| c == "pkg/__init__.py:load()");
    v.remove(load.expect("the control call"));
    v
}

#[test]
fn test_a_name_resolves_to_what_the_package_leaves_it_bound_to() {
    let imp = |rest: &str| format!("{IMPORT}{rest}");
    let tc = |rest: &str| format!("{TYPING}{rest}");
    let (core, alt, init) = ("pkg/core.py", "pkg/alt.py", "pkg/__init__.py");
    let cases: Vec<(String, &str)> = vec![
        (format!("{DEF}\n\n{IMPORT}"), core),
        (imp(&format!("\n\n{DEF}")), init),
        (
            format!("try:\n    {IMPORT}except ImportError:\n    def helper():\n        return 0\n"),
            core,
        ),
        (
            format!("{DEF}\n\ntry:\n    {IMPORT}except ImportError:\n    pass\n"),
            core,
        ),
        (
            format!("try:\n    {IMPORT}except ImportError:\n    helper = None\n"),
            core,
        ),
        (imp("\nhelper = print\n"), ""),
        (imp("\nversion, helper = 1, print\n"), ""),
        (format!("helper = None\n{IMPORT}"), core),
        (imp("\nhelper: object\n"), core),
        (
            tc(&format!("\n{DEF}\n\nif TYPE_CHECKING:\n    {IMPORT}")),
            init,
        ),
        (
            tc(&format!(
                "if TYPE_CHECKING:\n    helper = None\nelse:\n    {IMPORT}"
            )),
            core,
        ),
        (format!("class Box:\n    {IMPORT}"), ""),
        (imp("import json as helper\n"), ""),
        (imp("from . import alt as helper\n"), ""),
        (imp("for helper in []:\n    pass\n"), ""),
        (imp("with open(__file__) as helper:\n    pass\n"), ""),
        (
            imp("try:\n    pass\nexcept Exception as helper:\n    pass\n"),
            "",
        ),
        (imp("del helper\n"), ""),
        (imp("if (helper := None):\n    pass\n"), ""),
        (imp("names = [(helper := v) for v in []]\n"), ""),
        (imp("helper += 1\n"), ""),
        (imp("first, *helper = [1, 2]\n"), ""),
        (imp("match 1:\n    case helper:\n        pass\n"), ""),
        (
            imp("match 1:\n    case [first, *helper]:\n        pass\n"),
            "",
        ),
        (imp("match 1:\n    case {'k': helper}:\n        pass\n"), ""),
        (
            imp("match 1:\n    case Box(size=helper):\n        pass\n"),
            "",
        ),
        (imp("match 1:\n    case 1 as helper:\n        pass\n"), ""),
        (imp("from .alt import helper\n"), alt),
        (imp("names = [helper for helper in []]\n"), core),
        (imp("f = lambda: (helper := 1)\n"), core),
        (
            imp("def setup():\n    helper = 1\n    return helper\n"),
            core,
        ),
        (imp("class Box:\n    helper = None\n"), core),
        (
            tc(&imp(
                "if TYPE_CHECKING:\n    from .alt import helper\n",
            )),
            core,
        ),
        (imp("import os.helper\n"), core),
        (imp("match 1:\n    case helper():\n        pass\n"), core),
        (
            imp("match 1:\n    case Color.helper | _:\n        pass\n"),
            core,
        ),
        (
            format!("try:\n    {IMPORT}except ImportError:\n    from .alt import helper\n"),
            core,
        ),
        (
            format!("import sys\nif sys.x:\n    {IMPORT}else:\n    from .alt import helper\n"),
            "",
        ),
        (
            format!("import sys\nif sys.x:\n    {IMPORT}elif sys.y:\n    from .alt import helper\n"),
            "",
        ),
        (
            format!(
                "import sys\nmatch sys.x:\n    case 'win32':\n        {IMPORT}    case _:\n        from .alt import helper\n"
            ),
            "",
        ),
        (
            "import os\nif os.x:\n    from .alt import helper\nelse:\n    try:\n        from ._speedups import helper\n    except ImportError:\n        from .alt import helper\n".into(),
            alt,
        ),
        // Not as upstream, which has no edge: the module of the `try` is not in the corpus.
        (
            "try:\n    from ._speedups import helper\nexcept ImportError:\n    from .alt import helper\n".into(),
            alt,
        ),
        (
            format!("import sys\nif sys.x:\n    {IMPORT}    from .alt import helper\n"),
            alt,
        ),
        (
            format!("for _ in []:\n    {IMPORT}else:\n    from .alt import helper\n"),
            alt,
        ),
        (
            tc(&format!("if TYPE_CHECKING or DEBUG:\n    {IMPORT}")),
            core,
        ),
        (
            "def setup():\n    from .core import helper\n    return helper()\n".into(),
            "",
        ),
    ];
    let module = "import pkg\n\n\ndef go():\n    pkg.load()\n    return pkg.helper()\n";
    let name = "from pkg import helper, load\n\n\ndef go():\n    load()\n    return helper()\n";
    let mut wrong = Vec::new();
    for (init, file) in cases {
        let init = format!("{init}\n\ndef load():\n    return 2\n");
        let want: Vec<String> = (!file.is_empty())
            .then(|| format!("{file}:helper()"))
            .into_iter()
            .collect();
        for main in [module, name] {
            let got = callees(&init, main);
            if got != want {
                wrong.push(format!("{main}\n{init}\n{got:?}, not {want:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n----\n"));
}

#[test]
fn test_an_import_for_type_checkers_binds_no_attribute() {
    for guard in [
        "TYPE_CHECKING",
        "TYPE_CHECKING and DEBUG",
        "(t.TYPE_CHECKING)",
    ] {
        let init = format!("if {guard}:\n    {IMPORT}\n\ndef load():\n    return 2\n");
        let main = "import pkg\n\n\ndef go():\n    pkg.load()\n    return pkg.helper()\n";
        assert!(callees(&init, main).is_empty(), "{guard}");
        // As upstream: a package that loads its names on demand lists them this way.
        let main = "from pkg import helper, load\n\n\ndef go():\n    load()\n    return helper()\n";
        assert_eq!(callees(&init, main), ["pkg/core.py:helper()"], "{guard}");
    }
}

/// numpy: `_core/__init__.py` has `from .memmap import *`, which hides the module by its class.
#[test]
fn test_a_star_import_hides_the_submodule_of_that_name() {
    let ext = graph(&[
        ("pkg/__init__.py", "from .sub import helper\n"),
        ("pkg/sub/__init__.py", "from .helper import *\n"),
        ("pkg/sub/helper.py", DEF),
        (
            "main.py",
            "from pkg import helper\n\ndef go():\n    helper()\n",
        ),
    ]);
    let calls = ext.edges.iter().filter(|e| e.relation == Relation::CALLS);
    let targets: Vec<_> = calls.map(|e| e.target.to_string()).collect();
    assert_eq!(targets, ["pkg_sub_helper_py_helper"]);
}

#[test]
fn test_a_type_alias_rebinds_a_reexport() {
    for alias in ["type helper = list\n", "type helper[T] = list[T]\n"] {
        let init = format!("{IMPORT}{alias}\n\ndef load():\n    return 2\n");
        let main = "import pkg\n\n\ndef go():\n    pkg.load()\n    return pkg.helper()\n";
        assert_eq!(callees(&init, main), ["pkg/__init__.py:helper"]);
    }
}

/// The file and label of the target of every reference out of app.py.
fn refs(app: &str, models: &str) -> Vec<String> {
    let ext = graph(&[("app.py", app), (models, MODELS)]);
    (ext.edges.iter())
        .filter(|e| e.relation == Relation::REFERENCES && e.source_file.to_string() == "app.py")
        .filter_map(|e| ext.nodes.iter().find(|n| n.id == e.target))
        .map(|n| format!("{}:{}", n.source_file, n.label))
        .collect()
}

#[test]
fn test_an_annotation_respects_an_external_import() {
    let sig = "def handler(req: Request) -> list[Request]: pass\n";
    for (import, sig, want) in [
        ("from fastapi import Request", sig, ":Request"),
        ("from fastapi import Incoming as Request", sig, ":Request"),
        (
            "if TYPE_CHECKING:\n    from fastapi import Request",
            sig,
            ":Request",
        ),
        ("from models import Request", sig, "models.py:Request"),
        ("", sig, "models.py:Request"),
        (
            "import fastapi",
            "def f(x: fastapi.Request): pass\n",
            ":Request",
        ),
        (
            "import fastapi.requests",
            "def f(x: fastapi.requests.Request): pass\n",
            ":Request",
        ),
        (
            "import fastapi as f",
            "def f(x: f.Request): pass\n",
            ":Request",
        ),
        (
            "from ext import api as f",
            "def f(x: f.Request): pass\n",
            ":Request",
        ),
        (
            "import models as m",
            "def f(x: m.Request): pass\n",
            "models.py:Request",
        ),
    ] {
        let got = refs(&format!("{import}\n{sig}"), "models.py");
        assert!(
            !got.is_empty() && got.iter().all(|t| t == want),
            "{import}: {got:?}"
        );
    }
}

#[test]
fn test_an_annotation_finds_a_package_under_another_source_root() {
    let lib = "lib/pkg/__init__.py";
    for app in [
        "from pkg import Request\ndef handle(req: Request): pass\n",
        "import pkg\ndef handle(req: pkg.Request): pass\n",
    ] {
        assert_eq!(refs(app, lib), [format!("{lib}:Request")], "{app}");
    }
}

#[test]
fn test_an_annotation_follows_a_module_rebinding() {
    let after = "from __future__ import annotations\nfrom ext import Config\n";
    let sig = "def handle(c: Config): pass\n";
    for (binding, want) in [
        ("def Config(): pass\n", "app.py:Config()"),
        ("if True:\n    class Config: pass\n", "app.py:Config"),
        (
            "import models\nConfig = models.Config\n",
            "models.py:Config",
        ),
        (
            "from models import Local\nConfig = Local\n",
            "models.py:Local",
        ),
        (
            "from models import Local\nConfig = Local\nclass Config: pass\n",
            "app.py:Config",
        ),
        ("Config = make()\n", ":Config"),
    ] {
        for app in [
            format!("{after}{sig}{binding}"),
            format!("{after}{binding}{sig}"),
        ] {
            assert_eq!(refs(&app, "models.py"), [want], "{app}");
        }
    }
}

#[test]
fn test_an_annotation_finds_a_module_of_the_package_that_is_the_scan_root() {
    let user = "class User: pass\n";
    let (init, models, db) = ("__init__.py", "models.py", "db/models.py");
    let sig = "def f(u: User) -> list[User]: pass\n";
    let qual = |q: &str| format!("def f(u: {q}.User): pass\n");
    let from = |m: &str| format!("from {m} import User\n{sig}");
    let own = "import myapp.models\n";
    for (files, app, want) in [
        (
            vec![(init, ""), (models, user)],
            from("myapp.models"),
            models,
        ),
        (vec![(models, user)], from("myapp.models"), models),
        (vec![(init, ""), (db, user)], from("myapp.db.models"), db),
        (
            vec![(init, "from .models import User\n"), (models, user)],
            format!("{own}{}", from("myapp")),
            models,
        ),
        (
            vec![(models, user)],
            format!("{own}{}", qual("myapp.models")),
            models,
        ),
        (
            vec![(models, user)],
            format!("{own}from myapp import models\n{}", qual("models")),
            models,
        ),
        // `a.b` is the scan root when two modules of it are.
        (
            vec![(models, user), ("util.py", "")],
            format!("import a.b.util\n{}", from("a.b.models")),
            models,
        ),
        // Most modules of `ext` are no file at the root.
        (
            vec![(models, user)],
            format!("import ext.requests\n{}", from("ext.models")),
            "",
        ),
        // The module of the root has no such name.
        (
            vec![(models, ""), ("other.py", user)],
            from("ext.models"),
            "",
        ),
        (vec![(models, user)], from("django.db.models"), ""),
        (vec![(init, user)], from("ext"), ""),
        (vec![("path.py", user)], from("os.path"), ""),
    ] {
        let mut srcs = files;
        srcs.push(("app.py", &app));
        let ext = graph(&srcs);
        let got: Vec<&str> = (ext.edges.iter())
            .filter(|e| e.relation == Relation::REFERENCES && e.source == "app_py_f")
            .filter_map(|e| ext.nodes.iter().find(|n| n.id == e.target))
            .map(|n| &*n.source_file)
            .collect();
        assert!(
            !got.is_empty() && got.iter().all(|f| *f == want),
            "{app}: {got:?}"
        );
    }
}

#[test]
fn test_a_renamed_annotation_keeps_its_context() {
    for (binding, want) in [
        (
            "from models import Local\nConfig = Local\n",
            "models_py_local",
        ),
        ("import models\nConfig = models.Local\n", "models_py_local"),
        ("Config = Gone\n", "app_py_gone"),
    ] {
        for (sig, context) in [
            ("def handle(c: Config): pass\n", "parameter_type"),
            ("def handle() -> Config: pass\n", "return_type"),
            (
                "def handle(\n    c: list[Config],\n): pass\n",
                "generic_arg",
            ),
        ] {
            let app = format!("from ext import Config\n{binding}{sig}");
            let ext = graph(&[("app.py", &app), ("models.py", MODELS)]);
            let got: Vec<(&str, &str)> = (ext.edges.iter())
                .filter(|e| e.relation == Relation::REFERENCES)
                .map(|e| (&*e.target, e.context))
                .collect();
            assert_eq!(got, [(want, context)], "{app}");
        }
    }
}

/// A name with an import in each of many branches: a scan of all its bindings for each import
/// takes minutes here.
#[test]
fn test_many_exclusive_imports_of_a_name_take_linear_time() {
    let mut src = String::from("if a: from a import x\n");
    src.push_str(&"elif b: from a import x\n".repeat(60_000));
    let start = std::time::Instant::now();
    let r = file_from_bytes("app.py", src.as_bytes());
    assert_eq!(r.import_aliases.len(), 60_001);
    assert!(r.import_aliases.iter().all(|a| a.lost == 0));
    assert!(start.elapsed().as_secs() < 60, "{:?}", start.elapsed());
}

/// Each call of `x` followed every import of it: minutes here.
#[test]
fn test_many_calls_of_a_name_with_many_imports_follow_them_once() {
    let init = format!(
        "if a:\n    from .a import x\n{}",
        "elif b:\n    from .a import x\n".repeat(8000)
    );
    let calls: String = (0..8000)
        .map(|i| format!("def f{i}():\n    x()\n"))
        .collect();
    let main = format!("from pkg import x\n{calls}");
    let srcs = [
        ("pkg/__init__.py", init.as_str()),
        ("pkg/a.py", "def x(): pass\n"),
        ("main.py", &main),
    ];
    let start = std::time::Instant::now();
    let ext = graph(&srcs);
    let calls = ext.edges.iter().filter(|e| e.relation == Relation::CALLS);
    assert_eq!(calls.filter(|e| e.target == "pkg_a_py_x").count(), 8000);
    assert!(start.elapsed().as_secs() < 60, "{:?}", start.elapsed());
}
