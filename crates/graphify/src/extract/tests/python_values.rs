//! D-265 (#559): Python module variables, class fields and Enum members are nodes.

use crate::extract::{Result, file_from_bytes, resolve};

fn extract(rel: &str, src: &str) -> Result {
    crate::extract::kinds::register_kinds();
    file_from_bytes(rel, src.as_bytes())
}

/// `source -relation-> target [id of the target]` of every edge into a node D-265 makes.
fn values(r: &Result) -> Vec<String> {
    let mut out = Vec::new();
    for n in &r.nodes {
        if !n.attributes.contains_key("py_value") {
            continue;
        }
        let into: Vec<_> = r.edges.iter().filter(|e| e.target == n.id).collect();
        assert_eq!(into.len(), 1, "{}", n.id);
        let owner = r.nodes.iter().find(|o| o.id == into[0].source).unwrap();
        out.push(format!(
            "{} -{}-> {} {} [{}]",
            owner.label,
            into[0].relation.as_str(),
            n.label,
            n.source_location,
            n.id
        ));
        assert!(!r.edges.iter().any(|e| e.source == n.id));
        assert!(!r.defs.iter().any(|d| d.id == n.id));
    }
    out
}

#[test]
fn variables_fields_and_enum_members_are_nodes() {
    let r = extract(
        "m.py",
        "import enum\n\
from dataclasses import dataclass\n\
MAX_RETRIES = 3\n\
A = B = 1\n\
(C, [D, *E]) = f()\n\
limit: int\n\
_ = 0\n\
B = 2\n\
x.y = z[0] = 1\n\
if DEBUG:\n    LATE = 1\n\
for i in A:\n    pass\n\
def f():\n    local = 1\n\
@dataclass\nclass Holder:\n    size: int\n    name: str = ''\n    def go(self):\n        self.z = 1\n\
\x20   class Inner:\n        deep = 1\n\
class Mode(str, enum.Enum):\n    FAST = 'f'\n    _hidden_ = 1\n    note: int = 3\n",
    );
    assert_eq!(
        values(&r),
        [
            "m.py -contains-> MAX_RETRIES L3 [m_py_max_retries]",
            "m.py -contains-> A L4 [m_py_a]",
            "m.py -contains-> B L4 [m_py_b]",
            "m.py -contains-> C L5 [m_py_c]",
            "m.py -contains-> D L5 [m_py_d]",
            "m.py -contains-> E L5 [m_py_e]",
            "m.py -contains-> limit L6 [m_py_limit]",
            "m.py -contains-> LATE L11 [m_py_late]",
            "Holder -defines-> Holder.size L18 [m_py_holder_size]",
            "Holder -defines-> Holder.name L19 [m_py_holder_name]",
            "Inner -defines-> Inner.deep L23 [m_py_holder_inner_deep]",
            "Mode -case_of-> Mode.FAST L25 [m_py_mode_fast]",
            "Mode -defines-> Mode._hidden_ L26 [m_py_mode_hidden]",
            "Mode -defines-> Mode.note L27 [m_py_mode_note]",
        ]
    );
}

#[test]
fn a_value_steps_aside_for_every_other_node_and_stub() {
    let r = extract(
        "m.py",
        "from typing import NewType, TypeAlias, Union\n\
CONFIG = 1\nconfig_ = 2\n_config = 3\n\
def config(): pass\n\
T = Union[int, str]\n\
def g(x: T) -> T: pass\n\
UserId = NewType('UserId', int)\n\
Al: TypeAlias = int\n\
try:\n    import json\nexcept ImportError:\n    json = None\n\
def h(): pass\n\
h = wrap(h)\n\
class K:\n    Go = 1\n    run: int\n    def go(self): pass\n    def run(self): pass\n",
    );
    assert_eq!(
        values(&r),
        [
            "m.py -contains-> CONFIG L2 [m_py_config_var]",
            "m.py -contains-> config_ L3 [m_py_config_var_2]",
            "m.py -contains-> _config L4 [m_py_config_var_3]",
            "m.py -contains-> T L6 [m_py_t_var]",
            "K -defines-> K.Go L17 [m_py_k_go_field]",
        ]
    );
}

/// `a.py`'s variable `py_b` folds to the id of the class `B` of `a/py.py`: the class keeps it.
#[test]
fn a_value_never_takes_an_id_of_another_file() {
    let rs = [
        extract("a.py", "py_b = 1\nkept = 2\n"),
        extract("a/py.py", "class B: pass\n"),
        extract("a_py_c.py", "x = 1\n"),
    ];
    assert_eq!(rs[0].nodes[1].id, "a_py_py_b");
    let files: Vec<String> = rs.iter().map(|r| r.file.clone()).collect();
    let g = resolve(&rs, &files, 1);
    let at = |id: &str| -> Vec<&str> {
        let ns = g.nodes.iter().filter(|n| n.id == id);
        ns.map(|n| n.source_file.as_str()).collect()
    };
    assert_eq!(at("a_py_py_b"), ["a/py.py"]);
    assert_eq!(at("a_py_kept"), ["a.py"]);
    let into: Vec<String> = (g.edges.iter())
        .filter(|e| e.target == "a_py_py_b")
        .map(|e| e.source_file.to_string())
        .collect();
    assert_eq!(into, ["a/py.py"]);
}

/// #667: the value `Handle` of another file is no type, so the reference keeps its stub.
#[test]
fn a_value_hides_no_stub_of_another_file() {
    for (value, ty) in [
        ("class Buffer:\n    Handle = 1\n", "Buffer_Handle"),
        ("Handle = 1\n", "Handle"),
        (
            "from enum import Enum\nclass Mode(Enum):\n    FAST = 1\n",
            "Mode_FAST",
        ),
    ] {
        let user = format!("class Sub({ty}):\n    pass\ndef run(x: {ty}):\n    pass\n");
        let value_file = extract("gl/native.py", value);
        let user_file = extract("gl_native.py", &user);
        for rs in [
            [value_file.clone(), user_file.clone()],
            [user_file, value_file],
        ] {
            let files: Vec<String> = rs.iter().map(|r| r.file.clone()).collect();
            let g = resolve(&rs, &files, 1);
            let stub = (g.nodes.iter())
                .find(|n| n.label == ty && n.source_file.is_empty())
                .unwrap_or_else(|| panic!("no stub {ty}"));
            let mut into: Vec<&str> = (g.edges.iter())
                .filter(|e| e.target == stub.id)
                .map(|e| e.relation.as_str())
                .collect();
            into.sort_unstable();
            assert_eq!(into, ["inherits", "references"], "{ty}");
        }
    }
}
