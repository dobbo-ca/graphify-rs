//! D-100 (graphify-rs-0gc.82): a name a lambda or a def binds hides the module of that name only
//! inside it. D-101 (graphify-rs-0gc.83): an aliased from-import binds a call in a method and in
//! a decorated function as it does in a plain one.

use std::collections::HashMap;

use crate::extract::{file_from_bytes, resolve};
use crate::model::Relation;

/// The (callee, receiver, module) of each call of the file, in walk order.
fn calls(src: &str) -> Vec<(String, String, String)> {
    crate::extract::kinds::register_kinds();
    let res = file_from_bytes("pkg/m.py", src.as_bytes());
    res.calls
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let c = res.call(n);
            let module = res.call_mods.get(i).cloned().unwrap_or_default();
            (c.callee, c.recv, module)
        })
        .collect()
}

// A parameter of a lambda or of a nested def shadows the module in that scope alone.
#[test]
fn test_py_param_shadow_stays_in_its_scope() {
    let src = concat!(
        "import os\n",
        "def run():\n",
        "    f = lambda os: os.getcwd()\n",
        "    os.listdir()\n",
        "    def inner(os):\n",
        "        os.walk()\n",
        "    os.stat()\n",
        "def own(os):\n",
        "    os.chdir()\n",
        "def plain():\n",
        "    os.mkdir()\n"
    );
    let got = calls(src);
    let want = [
        ("getcwd", "\0pl:os", ""),
        ("listdir", "os", "os"),
        ("walk", "\0pl:os", ""),
        ("stat", "os", "os"),
        ("chdir", "\0pl:os", ""),
        ("mkdir", "os", "os"),
    ];
    assert_eq!(got.len(), want.len(), "calls = {got:?}\nwant {want:?}");
    for (g, w) in got.iter().zip(want) {
        assert_eq!((g.0.as_str(), g.1.as_str(), g.2.as_str()), w);
    }
}

// An assignment in the function still hides the module in the whole function, a def inside it
// included.
#[test]
fn test_py_local_binding_reaches_nested_def() {
    let src = concat!(
        "import os\n",
        "def run():\n",
        "    def inner():\n",
        "        os.walk()\n",
        "    os = object()\n"
    );
    let got = calls(src);
    let walk = got.iter().find(|c| c.0 == "walk").expect("walk call");
    assert_eq!(walk.2, "", "calls = {got:?}");
}

/// The "caller -> file:callee" lines of the calls edges of the resolved sources.
fn call_edges(srcs: &[(&str, &str)]) -> Vec<String> {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    let ext = resolve(&results, &files, 1);
    let nodes: HashMap<&str, (&str, &str)> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), (n.label.as_str(), n.source_file.as_str())))
        .collect();
    let mut out: Vec<String> = ext
        .edges
        .iter()
        .filter(|e| e.relation == Relation::CALLS)
        .map(|e| {
            let (s, _) = nodes[e.source.as_str()];
            let (t, tf) = nodes[e.target.as_str()];
            format!("{s} -> {tf}:{t}")
        })
        .collect();
    out.sort();
    out
}

// helper.py and a/dup.py both define transform, so only the import tells them apart.
#[test]
fn test_py_aliased_import_call_in_method_and_decorated_bodies() {
    let got = call_edges(&[
        ("helper.py", "def transform(x):\n    return x\n"),
        ("a/dup.py", "def transform(y):\n    return y\n"),
        (
            "main.py",
            concat!(
                "from helper import transform as tx\n",
                "def deco(f):\n",
                "    return f\n",
                "class K:\n",
                "    def m(self):\n",
                "        return tx(1)\n",
                "    @deco\n",
                "    def n(self):\n",
                "        return tx(2)\n",
                "@deco\n",
                "def d():\n",
                "    return tx(3)\n"
            ),
        ),
    ]);
    let want = [
        "K.m() -> helper.py:transform()",
        "K.n() -> helper.py:transform()",
        "d() -> helper.py:transform()",
    ];
    assert_eq!(got, want, "edges:\n got {got:?}\nwant {want:?}");
}

// #5229: a from-import of a module no scanned file provides is the call's evidence; a same-named
// symbol elsewhere in the corpus must not capture it.
#[test]
fn test_py_external_from_import_does_not_bind_same_named_local() {
    for (decl, callee, def) in [
        (
            "from sqlalchemy import text",
            "text",
            "def text(*args): pass\n",
        ),
        (
            "from sqlalchemy import text as render",
            "render",
            "def render(*args): pass\n",
        ),
        ("from rdflib import Graph", "Graph", "class Graph: pass\n"),
    ] {
        let main = format!("{decl}\n\ndef check():\n    return {callee}()\n");
        let got = call_edges(&[("app/migrate.py", &main), ("tools/convert.py", def)]);
        assert!(got.is_empty(), "{decl}: {got:?}");
    }
}

// A package the corpus holds, imported from a non-ancestor directory, still binds.
#[test]
fn test_py_from_import_of_package_init_binds() {
    let got = call_edges(&[
        ("src/mypkg/__init__.py", "def f():\n    pass\n"),
        (
            "tests/test_a.py",
            "from mypkg import f\n\ndef t():\n    f()\n",
        ),
    ]);
    assert_eq!(got, vec!["t() -> src/mypkg/__init__.py:f()".to_string()]);
}

// Importing another symbol from a decoy module is not evidence for the external name.
#[test]
fn test_py_other_symbol_from_decoy_is_not_call_evidence() {
    let got = call_edges(&[
        (
            "app/migrate.py",
            concat!(
                "from sqlalchemy import text\n",
                "from tools.convert import helper\n",
                "\n",
                "def check():\n",
                "    return text()\n"
            ),
        ),
        ("tools/convert.py", "def text(): pass\ndef helper(): pass\n"),
    ]);
    assert!(got.is_empty(), "{got:?}");
}

// A local def still shadows the external import.
#[test]
fn test_py_local_def_shadows_external_import() {
    let got = call_edges(&[
        (
            "app/migrate.py",
            concat!(
                "from sqlalchemy import text\n",
                "def check():\n",
                "    def text(): return 1\n",
                "    return text()\n"
            ),
        ),
        ("other.py", "def text(): pass\n"),
    ]);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].ends_with("app/migrate.py:text()"), "{got:?}");
}

// #5253: `import b` after sys.path.insert of a non-package directory binds b.f() to the function.
#[test]
fn test_py_sys_path_insert_import_binds_member_call() {
    for (ins, imp, recv) in [
        ("sys.path.insert(0, '../../bin')", "import b", "b"),
        (
            "sys.path.append('../../bin')",
            "import b as helper",
            "helper",
        ),
    ] {
        let main = format!("import sys\n{ins}\n{imp}\n\ndef other():\n    return {recv}.f()\n");
        let got = call_edges(&[
            ("bin/b.py", "def f():\n    return 1\n"),
            ("skills/s/scripts/c.py", &main),
        ]);
        assert_eq!(got, ["other() -> bin/b.py:f()"], "{ins} {imp}");
    }
}

// Two sys.path directories each holding b.py: the module name is ambiguous, nothing binds.
#[test]
fn test_py_sys_path_ambiguous_stem_does_not_bind() {
    let got = call_edges(&[
        ("bin/b.py", "def f():\n    return 1\n"),
        ("tools/b.py", "def f():\n    return 2\n"),
        (
            "scripts/c.py",
            concat!(
                "import sys\n",
                "sys.path.insert(0, '../bin')\n",
                "sys.path.insert(0, '../tools')\n",
                "import b\n",
                "\n",
                "def other():\n",
                "    return b.f()\n"
            ),
        ),
    ]);
    assert!(got.iter().all(|e| !e.ends_with(":f()")), "{got:?}");
}

/// The "source -> target" labels of the inherits edges.
fn inherits(srcs: &[(&str, &str)]) -> Vec<String> {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    let ext = resolve(&results, &files, 1);
    let lab: HashMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    let mut out: Vec<String> = ext
        .edges
        .iter()
        .filter(|e| e.relation == Relation::INHERITS)
        .map(|e| format!("{} -> {}", lab[e.source.as_str()], lab[e.target.as_str()]))
        .collect();
    out.sort();
    out
}

// #5318: a parameterized base keeps its inherits edge and inherited calls.
#[test]
fn test_py_parameterized_base_inherits() {
    let src = concat!(
        "from typing import Generic, TypeVar\n",
        "T = TypeVar('T')\n",
        "class Base(Generic[T]):\n",
        "    def ping(self):\n",
        "        return 1\n",
        "class C(Base[int]):\n",
        "    def run(self):\n",
        "        return self.ping()\n"
    );
    let got = inherits(&[("m.py", src)]);
    assert!(got.contains(&"C -> Base".to_string()), "{got:?}");
    let calls = call_edges(&[("m.py", src)]);
    assert!(
        calls.contains(&"C.run() -> m.py:Base.ping()".to_string()),
        "{calls:?}"
    );
}

// #5229: a dotted external module is not a local file that shares its last segment.
#[test]
fn test_py_external_dotted_from_import_does_not_bind_last_segment_file() {
    for (decl, callee, file) in [
        ("from os.path import join", "join", "util/path.py"),
        (
            "from celery.utils.log import get_logger",
            "get_logger",
            "app/log.py",
        ),
    ] {
        let main = format!("{decl}\n\ndef g():\n    return {callee}()\n");
        let def = format!("def {callee}(): pass\n");
        let got = call_edges(&[("main.py", &main), (file, &def)]);
        assert!(got.is_empty(), "{decl}: {got:?}");
    }
}

// An internal from-import still binds to its declared module, not to a same-named decoy.
#[test]
fn test_py_internal_import_still_resolves_to_its_declared_module() {
    for alias in ["text", "render"] {
        let main = format!(
            "from tools.convert import text as {alias}\ndef check():\n    return {alias}()\n"
        );
        let decoy = format!("def {alias}(): pass\n");
        let got = call_edges(&[
            ("app/migrate.py", &main),
            ("tools/convert.py", "def text(): pass\n"),
            ("other.py", &decoy),
        ]);
        assert_eq!(got, ["check() -> tools/convert.py:text()"], "{alias}");
    }
}

#[test]
fn test_py_internal_import_in_classmethod_is_preserved() {
    let got = call_edges(&[
        (
            "app/migrate.py",
            concat!(
                "from tools.convert import text as render\n",
                "class Runner:\n",
                "    @classmethod\n",
                "    def check(cls):\n",
                "        return render()\n"
            ),
        ),
        ("tools/convert.py", "def text(): pass\n"),
    ]);
    assert_eq!(got, ["Runner.check() -> tools/convert.py:text()"]);
}

#[test]
fn test_py_function_local_import_shadows_module_alias() {
    let got = call_edges(&[
        (
            "app/migrate.py",
            concat!(
                "from original import text as render\n",
                "def check():\n",
                "    from replacement import text as render\n",
                "    return render()\n"
            ),
        ),
        ("original.py", "def text(): pass\n"),
        ("replacement.py", "def text(): pass\n"),
    ]);
    assert_eq!(got, ["check() -> replacement.py:text()"]);
}

// #5253: a package on the sys.path directory binds through its __init__.py.
#[test]
fn test_py_sys_path_package_import_binds_member_call() {
    let got = call_edges(&[
        ("bin/helpers/__init__.py", "def f():\n    return 1\n"),
        (
            "scripts/c.py",
            concat!(
                "import sys\n",
                "sys.path.insert(0, '../bin')\n",
                "import helpers as h\n",
                "\n",
                "def other():\n",
                "    return h.f()\n"
            ),
        ),
    ]);
    assert_eq!(got, ["other() -> bin/helpers/__init__.py:f()"]);
}

// #5318: a parameterized base imported from another file keeps its inherited calls.
#[test]
fn test_py_parameterized_base_cross_file() {
    let got = call_edges(&[
        (
            "base.py",
            concat!(
                "from typing import Generic, TypeVar\n",
                "T = TypeVar('T')\n",
                "class Base(Generic[T]):\n",
                "    def m(self):\n",
                "        return 1\n"
            ),
        ),
        (
            "use.py",
            concat!(
                "from .base import Base\n",
                "class C(Base[int]):\n",
                "    def run(self):\n",
                "        return self.m()\n"
            ),
        ),
    ]);
    assert_eq!(got, ["C.run() -> base.py:Base.m()"]);
}
