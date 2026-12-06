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
        ("getcwd", "os", ""),
        ("listdir", "os", "os"),
        ("walk", "os", ""),
        ("stat", "os", "os"),
        ("chdir", "os", ""),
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
