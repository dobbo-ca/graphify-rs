//! #341 (D-235): a Python class nested in a class, and a def or class under a class-body block,
//! are nodes. Upstream 0.9.126 `tests/test_python_nested_class_identity.py`, `test_extract.py`
//! `test_python_module_qualified_call_resolves_from_enclosing_scopes`,
//! `test_python_typed_receiver_calls.py`
//! `test_nested_functions_and_nested_class_methods_reach_the_file`, and the cases of #341.

use std::collections::BTreeSet;

use crate::extract::{Result, file_from_bytes, resolve};
use crate::model::{Confidence, Extraction};

/// The resolved nodes and edges of the sources, by id.
struct Graph {
    ext: Extraction,
    edges: BTreeSet<String>,
}

fn results(srcs: &[(&str, &str)]) -> Vec<Result> {
    crate::extract::kinds::register_kinds();
    srcs.iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect()
}

fn graph(srcs: &[(&str, &str)]) -> Graph {
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    let ext = resolve(&results(srcs), &files, 1);
    let edges = ext
        .edges
        .iter()
        .map(|e| format!("{} {} {}", e.source, e.relation.as_str(), e.target))
        .collect();
    Graph { ext, edges }
}

impl Graph {
    /// `id label line` of every node of the file but the file node, sorted.
    fn nodes(&self, file: &str) -> Vec<String> {
        let mut out: Vec<String> = self
            .ext
            .nodes
            .iter()
            .skip(1)
            .filter(|n| n.source_file == file && n.file_type == "code")
            .map(|n| format!("{} {} {}", n.id, n.label, n.source_location))
            .collect();
        out.sort();
        out
    }

    fn has(&self, want: &[&str]) {
        for w in want {
            assert!(
                self.edges.contains(*w),
                "missing {w}; got {:#?}",
                self.edges
            );
        }
    }

    fn lacks(&self, unwanted: &[&str]) {
        for w in unwanted {
            assert!(!self.edges.contains(*w), "unexpected {w}");
        }
    }

    /// The edges from `source` with one of the relations, sorted.
    fn from(&self, source: &str, rels: &[&str]) -> Vec<&str> {
        self.edges
            .iter()
            .filter(|e| {
                let mut p = e.split(' ');
                p.next() == Some(source) && p.next().is_some_and(|r| rels.contains(&r))
            })
            .map(String::as_str)
            .collect()
    }

    fn conf(&self, edge: &str) -> Confidence {
        self.ext
            .edges
            .iter()
            .find(|e| format!("{} {} {}", e.source, e.relation.as_str(), e.target) == edge)
            .unwrap_or_else(|| panic!("missing {edge}"))
            .confidence
    }
}

const SCHEDULER: &str = "class Forward:
    class Params:
        def value(self): return 1
    class Wrapper:
        class Params:
            def value(self): return 2
class Backward:
    class Params:
        def value(self): return 3
";

#[test]
fn test_same_named_nested_classes_keep_nodes_methods_and_parent() {
    let g = graph(&[("scheduler.py", SCHEDULER)]);
    assert_eq!(
        g.nodes("scheduler.py"),
        [
            "scheduler_py_backward Backward L7",
            "scheduler_py_backward_params Params L8",
            "scheduler_py_backward_params_value Params.value() L9",
            "scheduler_py_forward Forward L1",
            "scheduler_py_forward_params Params L2",
            "scheduler_py_forward_params_value Params.value() L3",
            "scheduler_py_forward_wrapper Wrapper L4",
            "scheduler_py_forward_wrapper_params Params L5",
            "scheduler_py_forward_wrapper_params_value Params.value() L6",
        ]
    );
    assert_eq!(
        g.edges.iter().map(String::as_str).collect::<Vec<_>>(),
        [
            "scheduler_py contains scheduler_py_backward",
            "scheduler_py contains scheduler_py_forward",
            "scheduler_py_backward contains scheduler_py_backward_params",
            "scheduler_py_backward_params method scheduler_py_backward_params_value",
            "scheduler_py_forward contains scheduler_py_forward_params",
            "scheduler_py_forward contains scheduler_py_forward_wrapper",
            "scheduler_py_forward_params method scheduler_py_forward_params_value",
            "scheduler_py_forward_wrapper contains scheduler_py_forward_wrapper_params",
            "scheduler_py_forward_wrapper_params method scheduler_py_forward_wrapper_params_value",
        ]
    );
}

#[test]
fn test_same_name_as_parent_has_distinct_identity() {
    let g = graph(&[(
        "scheduler.py",
        "class Params:\n    class Params:\n        pass\n",
    )]);
    assert_eq!(
        g.nodes("scheduler.py"),
        [
            "scheduler_py_params Params L1",
            "scheduler_py_params_params Params L2"
        ]
    );
    g.has(&["scheduler_py_params contains scheduler_py_params_params"]);
}

/// Two checkouts give one graph, and so does the extraction read back from its cache form.
#[test]
fn test_nested_class_identity_is_stable_across_cache_and_checkout() {
    let user = "import scheduler as S
from scheduler import Forward
class T(S.Forward.Params): pass
def f(p: Forward.Wrapper.Params): return p
class Outer:
    Alias = T
    def m(self): return 1
";
    let files = ["scheduler.py".to_string(), "user.py".to_string()];
    let checkout = || -> Vec<Result> {
        crate::extract::kinds::register_kinds();
        let root = crate::testutil::TempDir::new();
        root.write("scheduler.py", SCHEDULER.as_bytes());
        root.write("user.py", user.as_bytes());
        let read = |f: &String| crate::extract::extract::file(root.path(), f).unwrap();
        files.iter().map(read).collect()
    };
    let shape = |rs: &[Result]| {
        let ext = resolve(rs, &files, 1);
        (format!("{:?}", ext.nodes), format!("{:?}", ext.edges))
    };
    let cold = checkout();
    let warm: Vec<Result> = (cold.iter())
        .map(|r| {
            let mut b = Vec::new();
            r.append_json(&mut b).unwrap();
            gostd::json::unmarshal(&b).unwrap()
        })
        .collect();
    assert_eq!(cold, warm);
    let want = shape(&cold);
    assert_eq!(want, shape(&warm));
    assert_eq!(want, shape(&checkout()));
    for id in ["forward_wrapper_params", "forward_params"] {
        assert!(want.0.contains(&format!("\"scheduler_py_{id}\"")));
    }
    let g = graph(&[("scheduler.py", SCHEDULER), ("user.py", user)]);
    g.has(&[
        "user_py_t inherits scheduler_py_forward_params",
        "user_py_f references scheduler_py_forward_wrapper_params",
    ]);
}

#[test]
fn test_nested_class_decorators_and_docstrings_have_real_owners() {
    let g = graph(&[(
        "scheduler.py",
        r#"def decorate(cls): return cls
class Outer:
    @decorate
    class Inner:
        """This class holds the nested parameters for the outer class."""
        def value(self):
            """Return the value owned by this nested class instance."""
            return 1
"#,
    )]);
    g.has(&[
        "scheduler_py_outer contains scheduler_py_outer_inner",
        "scheduler_py_outer_inner method scheduler_py_outer_inner_value",
        "scheduler_py_outer_inner references scheduler_py_decorate",
        "scheduler_py_rationale_5 rationale_for scheduler_py_outer_inner",
        "scheduler_py_rationale_7 rationale_for scheduler_py_outer_inner_value",
    ]);
}

// s2_modcall
#[test]
fn test_python_module_qualified_call_resolves_from_enclosing_scopes() {
    let g = graph(&[
        ("scripts/mod.py", "def func():\n    return 1\n"),
        (
            "scripts/caller.py",
            "import mod

class Worker:
    def run(self):
        return mod.func()

class OuterClass:
    class InnerClass:
        def nested_run(self):
            return mod.func()

def outer():
    def inner():
        def deep_inner():
            return mod.func()
        return mod.func() + deep_inner()
    return inner()
",
        ),
    ]);
    for c in [
        "worker_run",
        "outerclass_innerclass_nested_run",
        "outer_inner",
        "outer_inner_deep_inner",
    ] {
        let e = format!("scripts_caller_py_{c} calls scripts_mod_py_func");
        assert_eq!(g.conf(&e), Confidence::EXTRACTED);
    }
}

// s3_typed
#[test]
fn test_nested_functions_and_nested_class_methods_reach_the_file() {
    let g = graph(&[
        ("client.py", "class Client:\n    def send(self): return 1\n"),
        (
            "m.py",
            "from client import Client
class Outer:
    class Inner:
        def go(self, c: Client):
            return c.send()
    if 1:
        def cgo(self, c: Client):
            return c.send()
        @property
        def pp(self): return 1
    def rd(self): return self.pp
",
        ),
    ]);
    g.has(&[
        "m_py_outer_inner_go calls client_py_client_send",
        "m_py_outer_inner_go references client_py_client",
        "m_py_outer method m_py_outer_cgo",
        "m_py_outer_cgo calls client_py_client_send",
        "m_py_outer_cgo references client_py_client",
        "m_py_outer_rd references m_py_outer_pp",
    ]);
}

#[test]
fn test_f1_class_body_blocks_belong_to_the_class() {
    let g = graph(&[(
        "k.py",
        r#"import sys
def deco(f): return f
class Dep: pass
class K:
    class Nest(Dep):
        def meth(self, d: Dep) -> Dep:
            return helper()
    if sys.platform:
        @deco
        def cond(self, d: Dep):
            """A docstring that is long enough to be a rationale node."""
            return helper()
        class CondNest:
            def cm(self): return helper()
    else:
        def cond(self): return 2
    try:
        def tried(self): return helper()
    except Exception:
        pass
def helper(): return 1
"#,
    )]);
    g.has(&[
        "k_py_k contains k_py_k_nest",
        "k_py_k_nest inherits k_py_dep",
        "k_py_k_nest method k_py_k_nest_meth",
        "k_py_k_nest_meth references k_py_dep",
        "k_py_k_nest_meth calls k_py_helper",
        "k_py_k method k_py_k_cond",
        "k_py_k method k_py_k_tried",
        "k_py_k contains k_py_k_condnest",
        "k_py_k_condnest method k_py_k_condnest_cm",
        "k_py_k_cond references k_py_deco",
        "k_py_k_cond references k_py_dep",
        "k_py_k_cond calls k_py_helper",
        "k_py_k_tried calls k_py_helper",
        "k_py_k_condnest_cm calls k_py_helper",
        "k_py_rationale_11 rationale_for k_py_k_cond",
    ]);
}

#[test]
fn test_c10_every_block_kind() {
    let g = graph(&[(
        "a.py",
        r#"class K:
    for i in range(3):
        def f1(self): return h()
    while 0:
        def f2(self): return h()
    with open("x"):
        def f3(self): return h()
    match 1:
        case 1:
            def f4(self): return h()
    if 1:
        try:
            @property
            def f5(self): return h()
        except E:
            class C5:
                def d5(self): return h()
        finally:
            def f6(self): return h()
    elif 2:
        def f7(self): return h()
    def r(self): return self.f5
def h(): return 1
"#,
    )]);
    for f in ["f1", "f2", "f3", "f4", "f5", "f6", "f7"] {
        g.has(&[
            &format!("a_py_k method a_py_k_{f}"),
            &format!("a_py_k_{f} calls a_py_h"),
        ]);
    }
    g.has(&[
        "a_py_k contains a_py_k_c5",
        "a_py_k_c5_d5 calls a_py_h",
        "a_py_k_r references a_py_k_f5",
    ]);
}

#[test]
fn test_c4_annotation_and_base_name_a_nested_class() {
    let g = graph(&[(
        "a.py",
        "class Outer:
    class Inner:
        def go(self): return 1
    class Kid(Inner):
        def go2(self): return self.go()
    def m(self, i: Inner) -> Inner:
        i.go()
        return i
def f(i: Inner): return i.go()
class Z(Inner): pass
",
    )]);
    g.has(&[
        "a_py_outer_m references a_py_outer_inner",
        "a_py_outer_kid inherits a_py_outer_inner",
        "a_py_outer_kid_go2 calls a_py_outer_inner_go",
        "a_py_outer_m calls a_py_outer_inner_go",
        // a bare `Inner` at module level names no class
        "a_py_f references a_py_inner",
        "a_py_z inherits a_py_inner",
    ]);
    g.lacks(&[
        "a_py_f references a_py_outer_inner",
        "a_py_f calls a_py_outer_inner_go",
        "a_py_z inherits a_py_outer_inner",
        "a_py_outer_m references a_py_inner",
    ]);
}

#[test]
fn test_c6_conditional_member_is_not_the_module_function() {
    let g = graph(&[(
        "a.py",
        "class Outer:
    class Inner:
        def go(self): return h()
    def inner(self): return h()
def cond(): return 0
class K:
    if 1:
        def cond(self): return h()
    def _priv(self): return 1
    class _Priv: pass
def h(): return 1
class Two:
    if 1:
        def same(self): return 1
    else:
        def same(self): return 2
    def same(self): return 3
class Three:
    if 1:
        def same(self): return 1
",
    )]);
    g.has(&[
        "a_py_k method a_py_k_cond",
        "a_py_k_cond calls a_py_h",
        "a_py_two method a_py_two_same",
        "a_py_three method a_py_three_same",
    ]);
    g.lacks(&["a_py_cond calls a_py_h"]);
    let labels: Vec<String> = g
        .nodes("a.py")
        .iter()
        .filter(|n| n.starts_with("a_py_outer_inner") || n.starts_with("a_py_k_priv"))
        .map(|n| n.split_once(' ').unwrap().1.to_string())
        .collect();
    // one node each: the casefolded ids are salted apart
    for l in [
        "Inner L2",
        "Inner.go() L3",
        "Outer.inner() L4",
        "K._priv() L9",
        "_Priv L10",
    ] {
        assert!(labels.iter().any(|x| x == l), "{l}: {labels:?}");
    }
}

#[test]
fn test_c7_nested_class_after_a_syntax_error() {
    let g = graph(&[(
        "b.py",
        "class Outer2:\n    x = (1,\n    class Inner2:\n        def go(self): return 1\n",
    )]);
    g.has(&[
        "b_py_outer2 contains b_py_outer2_inner2",
        "b_py_outer2_inner2 method b_py_outer2_inner2_go",
    ]);
}

// s1_err
#[test]
fn test_s1_broken_class_bodies() {
    let g = graph(&[
        (
            "a.py",
            "class K:
    def a(self): return 1
    ) (
    def m(self): return 1
    class I:
        def q(self): return 1
",
        ),
        (
            "c.py",
            "class K:
    @deco
    x = 1
    def m(self): return 1
    if :
        def n(self): return 1
    for x in :
        class Z:
            def zz(self): return 1
",
        ),
    ]);
    g.has(&[
        "a_py_k method a_py_k_a",
        "a_py_k method a_py_k_m",
        "a_py_k contains a_py_k_i",
        "a_py_k_i method a_py_k_i_q",
        "c_py_k method c_py_k_m",
        "c_py_k method c_py_k_n",
        "c_py_k contains c_py_k_z",
        "c_py_k_z method c_py_k_z_zz",
    ]);
}

#[test]
fn test_g3_qualified_and_shadowed_meta() {
    let g = graph(&[(
        "a.py",
        "class Meta: pass
class A:
    class Meta(Meta): pass
    def m(self, x: Meta): return x
class B(A):
    class Meta(A.Meta): pass
    def n(self, x: A.Meta): return self.Meta()
    def o(self): return A.Meta()
",
    )]);
    g.has(&[
        "a_py_a_meta inherits a_py_meta",
        "a_py_a_m references a_py_a_meta",
        "a_py_b_meta inherits a_py_a_meta",
        "a_py_b_n references a_py_a_meta",
        "a_py_b_n calls a_py_b_meta",
    ]);
    g.lacks(&[
        "a_py_a_m references a_py_meta",
        "a_py_b_n references a_py_meta",
        "a_py_b_meta inherits a_py_meta",
    ]);
}

#[test]
fn test_g4_decorated_and_redeclared_nested_classes() {
    let g = graph(&[(
        "a.py",
        "def deco(f): return f
class Reg:
    def reg(f): return f
    class R: pass
    @reg
    def h(self): return 1
    @deco
    class D:
        @deco
        def dm(self): return 1
class NoDup:
    class X:
        def m(self): return 1
    class X:
        def m(self): return 2
        def n(self): return self.m()
",
    )]);
    g.has(&[
        "a_py_reg contains a_py_reg_r",
        "a_py_reg contains a_py_reg_d",
        "a_py_reg_d references a_py_deco",
        "a_py_reg_d_dm references a_py_deco",
        "a_py_nodup contains a_py_nodup_x",
        "a_py_nodup_x_n calls a_py_nodup_x_m",
    ]);
    g.lacks(&["a_py_reg_h references a_py_reg_reg"]);
    let n = |id: &str| g.ext.nodes.iter().filter(|n| n.id == id).count();
    assert_eq!((n("a_py_nodup_x"), n("a_py_nodup_x_m")), (1, 1));
}

#[test]
fn test_i1_self_calls_and_inherited_methods() {
    let g = graph(&[(
        "a.py",
        "class A:
    if 1:
        class C: pass
        def f(self, c: C): return self.g()
    def g(self): return self.f()
class Base:
    def run(self): return 1
class Host:
    class Job(Base):
        def start(self): return self.run()
        def s2(self): return super().run()
    def mk(self): return self.Job()
    def mk2(self): return self.Job().start()
",
    )]);
    g.has(&[
        "a_py_a_f references a_py_a_c",
        "a_py_a_f calls a_py_a_g",
        "a_py_a_g calls a_py_a_f",
        "a_py_host_job inherits a_py_base",
        "a_py_host_job_start calls a_py_base_run",
        "a_py_host_job_s2 calls a_py_base_run",
        "a_py_host_mk calls a_py_host_job",
        "a_py_host_mk2 calls a_py_host_job",
    ]);
}

#[test]
fn test_h3_qualified_through_an_import() {
    let g = graph(&[
        (
            "pkg/a.py",
            "class Outer:
    class Inner:
        class Deep:
            def go(self): return 1
",
        ),
        ("pkg/__init__.py", ""),
        (
            "b.py",
            "from pkg.a import Outer as O
import pkg.a
import pkg.a as M
from pkg import a
class Inner: pass
class S(O.Inner): pass
class S2(O.Inner.Deep):
    def r(self): return self.go()
class S3(a.Outer.Inner): pass
def f(p: O.Inner): return p
def f2(q: a.Outer.Inner): return q
def f3(q: pkg.a.Outer.Inner): return q
def f4(q: M.Outer.Inner): return q
def f5(r: pkg.a.Outer, s: O.Nope): return r
",
        ),
    ]);
    g.has(&[
        "b_py_s inherits pkg_a_py_outer_inner",
        "b_py_s2 inherits pkg_a_py_outer_inner_deep",
        "b_py_s2_r calls pkg_a_py_outer_inner_deep_go",
        "b_py_s3 inherits pkg_a_py_outer_inner",
        "b_py_f references pkg_a_py_outer_inner",
        "b_py_f2 references pkg_a_py_outer_inner",
        "b_py_f3 references pkg_a_py_outer_inner",
        "b_py_f4 references pkg_a_py_outer_inner",
        "b_py_f5 references pkg_a_py_outer",
        "b_py_f5 references b_py_nope",
    ]);
    assert!(
        !g.edges
            .iter()
            .any(|e| e.ends_with(" references b_py_inner") || e.ends_with(" inherits b_py_inner"))
    );
}

#[test]
fn test_h4_declaration_order() {
    let g = graph(&[(
        "a.py",
        "class Outer:
    def m(self, i: Later): return i
    class Later: pass
    class Other:
        def z(self, l: Later): return l
        class Later2(Later): pass
class Later: pass
",
    )]);
    // a class body does not see the class around it
    g.has(&[
        "a_py_outer_m references a_py_later",
        "a_py_outer_other_z references a_py_later",
        "a_py_outer_other_later2 inherits a_py_later",
    ]);
    assert!(
        !g.edges
            .iter()
            .any(|e| e.ends_with("s a_py_outer_later") && !e.contains("contains"))
    );
}

// NEGATIVE: upstream loses or moves each of these edges.
#[test]
fn test_h2_namesakes_keep_their_edges() {
    let g = graph(&[
        (
            "a.py",
            "class Outer:
    class Inner:
        def save(self): return 1
    def save(self): return 2
def f(o: Outer):
    o.save()
class Meta:
    def top(self): return 1
class M1:
    class Meta:
        def top(self): return 2
def r(m: Meta):
    m.top()
",
        ),
        (
            "b.py",
            "from a import Outer, Meta
def g(o: Outer, m: Meta):
    o.save()
    m.top()
    return Meta()
",
        ),
        ("c.py", "def h():\n    return Meta()\n"),
    ]);
    g.has(&[
        "a_py_f calls a_py_outer_save",
        "a_py_r calls a_py_meta_top",
        "b_py imports a_py_meta",
        "b_py_g calls a_py_meta",
        "b_py_g calls a_py_meta_top",
        "b_py_g calls a_py_outer_save",
        "c_py_h calls a_py_meta",
    ]);
    assert!(!g.edges.iter().any(|e| e.contains("a_py_m1_meta")
        && !e.contains(" contains ")
        && !e.contains(" method ")));
}

// NEGATIVE
#[test]
fn test_g1_external_import_is_no_nested_class() {
    let g = graph(&[
        (
            "model.py",
            "class Settings:
    class Config:
        def get(self): return 1
    def f(self): return 1
",
        ),
        (
            "env.py",
            "from alembic.config import Config
def run(c: Config):
    c.get()
    return Config(\"x\")
class My(Config): pass
",
        ),
    ]);
    g.has(&[
        "env_py_run references env_py_config",
        "env_py_my inherits env_py_config",
    ]);
    assert!(
        !g.edges
            .iter()
            .any(|e| e.starts_with("env_py") && e.contains("model_py"))
    );
}

// NEGATIVE: a class in a function keeps its rule.
#[test]
fn test_c5_class_in_a_function() {
    let g = graph(&[(
        "a.py",
        "def fn():
    class L:
        class LL:
            def a(self): return h()
        def b(self): return h()
    return L()
class T:
    def m(self):
        class L2:
            def c(self): return h()
        return L2()
    class N:
        def k(self):
            def inner(): return h()
            return inner()
def h(): return 1
",
    )]);
    let labels: BTreeSet<&str> = g.ext.nodes.iter().map(|n| n.label.as_str()).collect();
    for l in ["L", "LL", "L2"] {
        assert!(!labels.contains(l), "{l}");
    }
    g.has(&[
        "a_py_t contains a_py_t_n",
        "a_py_t_n method a_py_t_n_k",
        "a_py_t_n_k contains a_py_t_n_k_inner",
        "a_py_t_n_k calls a_py_t_n_k_inner",
        "a_py_t_n_k_inner calls a_py_h",
    ]);
}

// r1, v1, r2: NEGATIVE. In a nested member a qualifier that does not resolve binds no namesake; a
// top-level reference keeps the binding by name it had.
#[test]
fn test_unresolved_class_qualifier_binds_no_namesake() {
    let g = graph(&[
        (
            "v.py",
            "from rest_framework.serializers import ModelSerializer
class Config:
    def load(self): return 1
class S(ModelSerializer):
    class Inner(ModelSerializer.Config):
        def go(self): return self.load()
class STop(ModelSerializer.Config):
    def go(self): return self.load()
",
        ),
        (
            "c.py",
            "from pydantic import BaseModel
from pydantic import extra
class Top(BaseModel.Setup): pass
class M(BaseModel):
    class Setup(BaseModel.Setup): pass
    class Low(extra.Setup): pass
",
        ),
        ("d.py", "class Setup: pass\n"),
        (
            "r2.py",
            "class Meta: pass
class Base:
    class Meta:
        def bm(self): return 1
class A(Base):
    pass
class B(A):
    class Meta(A.Meta):
        def z(self): return self.bm()
class T(A.Meta): pass
",
        ),
    ]);
    for id in [
        "v_py_s_inner",
        "v_py_s_inner_go",
        "c_py_m_setup",
        "c_py_m_low",
        "r2_py_b_meta",
        "r2_py_b_meta_z",
    ] {
        let got = g.from(id, &["inherits", "calls", "references"]);
        assert!(got.is_empty(), "{got:?}");
    }
    g.has(&[
        "v_py_stop inherits v_py_config",
        "v_py_stop_go calls v_py_config_load",
        "c_py_top inherits d_py_setup",
        "r2_py_t inherits r2_py_meta",
    ]);
}

// The module of a top-level reference keeps today's binding by name.
#[test]
fn test_module_qualifier_still_binds_by_name() {
    let g = graph(&[
        ("models.py", "class User: pass\n"),
        ("lib/loose.py", "class Thing: pass\n"),
        (
            "app.py",
            "import models as M
import models
import loose
from ext import db
class A(M.User): pass
class B(models.User): pass
def f(t: loose.Thing, u: db.User): return t
class C:
    class In(models.User): pass
",
        ),
        (
            "app2.py",
            "from loose import Thing
class K:
    def m(self, t: Thing): return t
    if 1:
        def m(self, t: Thing): return t
",
        ),
        ("acct/__init__.py", ""),
        ("acct/Role.py", "class Role: pass\n"),
        (
            "app3.py",
            "import acct.Role
import Ice
from nowhere import things as M
def g(r: acct.Role.Role): return r
def h(t: M.Thing): return t
def i(t: Ice.Thing): return t
",
        ),
    ]);
    g.has(&[
        "app_py_a inherits models_py_user",
        "app_py_b inherits models_py_user",
        "app_py_f references lib_loose_py_thing",
        "app_py_c_in inherits models_py_user",
        "app2_py_k_m references lib_loose_py_thing",
        "app3_py_g references acct_role_py_role",
    ]);
    // #860: a module from outside the corpus holds no class of it.
    g.lacks(&[
        "app_py_f references models_py_user",
        "app3_py_h references lib_loose_py_thing",
        "app3_py_i references lib_loose_py_thing",
    ]);
}

// r3
#[test]
fn test_external_base_of_a_nested_class_is_a_stub() {
    let g = graph(&[
        (
            "a.py",
            "from ext import Base, Inner
class Outer:
    class Base(Base): pass
    class Inner(Inner):
        def go(self): return 1
    class Kid(Inner): pass
",
        ),
        ("b.py", "class Base: pass\n"),
        (
            "d.py",
            "class NoDup:
    class X: pass
    class X(X): pass
class X: pass
",
        ),
    ]);
    g.has(&[
        "a_py_outer_base inherits a_py_base",
        "a_py_outer_inner inherits a_py_inner",
        "a_py_outer_kid inherits a_py_outer_inner",
    ]);
    assert!(g.from("d_py_nodup_x", &["inherits"]).is_empty());
}

// v3, r5: a nested member does not take the module-level spelling of its name.
#[test]
fn test_module_ids_stay_plain_beside_nested_members() {
    let a = "class A:
    class In:
        def config(self): return 1
def _config(): return 1
";
    let b = "class S:
    class Config:
        \"\"\"A docstring that is long enough to be a rationale node.\"\"\"
    if 1:
        def helper(self): return 1
def _config(): return 1
def _helper(): return 2
";
    let g = graph(&[("a.py", a), ("b.py", b)]);
    g.has(&[
        "a_py contains a_py_config",
        "b_py contains b_py_config",
        "b_py contains b_py_helper",
    ]);
}

// s6c: MUST STAY GREEN. A nested Python class is no rival of a C++, C# or Java type.
#[test]
fn test_nested_class_is_no_rival_of_another_language() {
    let py = (
        "c.py",
        "class Outer:\n    class Params:\n        pass\n    class Kid(probe): pass\n",
    );
    let cpp = [
        (
            "a.hpp",
            "class Params { public: int a; void go(); };\nint probe();\n",
        ),
        (
            "b.cpp",
            "#include \"a.hpp\"\nvoid f(Params p) {}\nclass Q : public Params {};\n",
        ),
        ("d/z.cpp", "void g(Params p) {}\n"),
    ];
    let g = graph(&[cpp[0], cpp[1], cpp[2], py]);
    g.has(&[
        "b_cpp_q inherits a_hpp_params",
        "b_cpp_f references a_hpp_params",
        "d_z_cpp_g references a_hpp_params",
    ]);
    for other in [
        vec![
            (
                "x/P.java",
                "package x;\nclass Params { Params next() { return this; } void run() {} }\n",
            ),
            (
                "y/U.java",
                "package y;\nclass U { Params make() { return null; } void u() { make().next().run(); } }\n",
            ),
        ],
        vec![
            (
                "x/P.cs",
                "namespace X { class Params { public void Run() {} } }\n",
            ),
            (
                "y/U.cs",
                "namespace Y { class U { void M(Params p) { p.Run(); } } }\n",
            ),
        ],
    ] {
        let mut with = other.clone();
        with.push(py);
        let alone = graph(&other);
        let calls = alone.edges.iter().filter(|e| e.contains(" calls "));
        assert!(calls.clone().count() > 0, "{:#?}", alone.edges);
        let both = graph(&with);
        for e in &alone.edges {
            assert!(both.edges.contains(e), "lost {e}");
        }
    }
}

// r21, s7: a receiver typed by a nested class never binds its top-level namesake.
#[test]
fn test_receiver_typed_by_a_nested_class() {
    let g = graph(&[(
        "a.py",
        "class Tag:
    def go(self): return 1
    def only(self): return 1
class Outer:
    class Tag:
        def go(self): return 2
        @property
        def p(self): return 1
    def __init__(self, t: Tag):
        self.t = t
        t.p
    def m(self, t: Tag):
        t.go()
        t.only()
        return Tag()
    def k(self): self.t.go()
    def inner(self, t: Tag):
        def cb(): t.go()
        return cb
    def local(self):
        def cb(t: Tag): t.go()
        return cb
    class Use:
        def u(self, t: Tag): t.go()
",
    )]);
    g.has(&[
        "a_py_outer_m references a_py_outer_tag",
        "a_py_outer_m calls a_py_outer_tag_go",
        "a_py_outer_m calls a_py_tag",
        "a_py_outer_init references a_py_outer_tag_p",
        "a_py_outer_k calls a_py_outer_tag_go",
        "a_py_outer_inner_cb calls a_py_outer_tag_go",
        // a function body and a sibling class body see the module's Tag
        "a_py_outer_local_cb calls a_py_tag_go",
        "a_py_outer_use_u references a_py_tag",
        "a_py_outer_use_u calls a_py_tag_go",
    ]);
    g.lacks(&[
        "a_py_outer_m calls a_py_tag_go",
        "a_py_outer_m calls a_py_tag_only",
        "a_py_outer_k calls a_py_tag_go",
        "a_py_outer_inner_cb calls a_py_tag_go",
    ]);
}

// A conditional method answers to a receiver typed as its class, and hides no other callee.
#[test]
fn test_conditional_method_by_receiver_and_bare_name() {
    let g = graph(&[
        ("m.py", "def run(): return 1\n"),
        (
            "k.py",
            "from m import *
class K:
    if 1:
        def run(self): return 2
        def cond(self): return 2
def f(k: K):
    k.cond()
    run()
    cond()
",
        ),
        ("u.py", "from k import K\ndef g(k: K):\n    k.cond()\n"),
    ]);
    g.has(&[
        "k_py_f calls k_py_k_cond",
        "k_py_f calls m_py_run",
        "u_py_g calls k_py_k_cond",
    ]);
    g.lacks(&["k_py_f calls k_py_k_run"]);
}

// r15, r16
#[test]
fn test_bare_calls_and_imports_name_no_nested_member() {
    let g = graph(&[
        (
            "m.py",
            "def run(): return 1
class K:
    if 1:
        def run(self): return 2
class K2:
    class N:
        def run(self): return 2
        def uniq2(self): return 1
    def v(self): return uniq2()
",
        ),
        (
            "u.py",
            "from m import run\ndef go():\n    run()\n    uniq2()\n",
        ),
    ]);
    g.has(&["u_py imports m_py_run", "u_py_go calls m_py_run"]);
    assert_eq!(g.from("u_py_go", &["calls"]).len(), 1);
    assert!(g.from("m_py_k2_v", &["calls"]).is_empty());
}

// r6
#[test]
fn test_r6_cls_call_of_a_nested_class() {
    let g = graph(&[(
        "a.py",
        "class Outer:
    class Inner:
        def go(self): return 1
    @classmethod
    def e(cls): return cls.Inner()
",
    )]);
    g.has(&["a_py_outer_e calls a_py_outer_inner"]);
}

// r7 NEGATIVE: no alias in a class body is a node.
#[test]
fn test_r7_aliases_in_class_bodies_are_no_nodes() {
    let g = graph(&[(
        "a.py",
        "from typing import TypeAlias, NewType
class K:
    X: TypeAlias = \"int\"
    type Y = int
    Z = NewType(\"Z\", int)
    class N:
        type W = int
    if 1:
        type V = int
",
    )]);
    assert_eq!(g.nodes("a.py"), ["a_py_k K L2", "a_py_k_n N L6"]);
}

// r8
#[test]
fn test_r8_fields_and_property_reads() {
    let g = graph(&[(
        "a.py",
        "from typing import List
class Outer:
    class Inner:
        @property
        def p(self): return 1
        def go(self): return self.p
        def nest(self):
            def k(): return self.go()
            return k()
    def __init__(self):
        self.inner = self.Inner()
    def m(self, l: List[Inner]): return l
",
    )]);
    g.has(&[
        "a_py_outer_init calls a_py_outer_inner",
        "a_py_outer_inner_nest_k calls a_py_outer_inner_go",
        "a_py_outer_inner_go references a_py_outer_inner_p",
        "a_py_outer_m references a_py_outer_inner",
    ]);
}

// s10: a nested member named like a builtin does not make a bare call bind.
#[test]
fn test_s10_builtin_names() {
    let g = graph(&[
        (
            "a.py",
            "class S:
    class filter:
        def g(self): return 1
    class Set:
        def list(self): return 1
def use(x): return filter(x) + list(x)
",
        ),
        ("b.py", "def list(x): return 1\ndef filter(x): return 2\n"),
    ]);
    assert!(g.from("a_py_use", &["calls"]).is_empty());
}

// s11, s12, r19
#[test]
fn test_overlapping_and_reopened_classes() {
    let g = graph(&[
        (
            "a.py",
            "class Outer:
    def inner(self):
        def go(): return h()
        return go()
    class Inner:
        def go(self): return h()
def h(): return 1
",
        ),
        (
            "b.py",
            "class Outer:
    class Inner:
        def a(self): return 1
class Outer:
    class Inner:
        def b(self): return self.a()
",
        ),
        (
            "c.py",
            "from typing import TYPE_CHECKING
class K:
    if TYPE_CHECKING:
        def m(self, a: \"int\") -> \"K\": ...
        class In:
            def s(self): ...
    else:
        def m(self, a): return h()
        class In:
            def t(self): return h()
def h(): return 1
",
        ),
    ]);
    g.has(&[
        "a_py_outer method a_py_outer_inner",
        "a_py_outer_inner contains a_py_outer_inner_go",
        "b_py_outer_inner_b calls b_py_outer_inner_a",
        "c_py_k_m calls c_py_h",
        "c_py_k_in method c_py_k_in_s",
        "c_py_k_in method c_py_k_in_t",
        "c_py_k_in_t calls c_py_h",
    ]);
    let inner = g
        .nodes("a.py")
        .into_iter()
        .find(|n| n.ends_with(" Inner L5"));
    assert!(inner.is_some_and(|n| n.starts_with("a_py_outer_inner_")));
}

// s13
#[test]
fn test_s13_annotation_forms() {
    let g = graph(&[
        (
            "a.py",
            "class Outer:
    class Inner: pass
    class Sub:
        def s(self, j: Outer.Inner): return j
    def k(self, u: Inner | None): return 1
    def k2(self, d: dict[str, Inner]): return 1
    @Inner
    def dd(self): return 1
def g(a: Outer.Inner | None): return a
def g2(b: list[Outer.Inner]): return b
",
        ),
        (
            "b.py",
            "from a import Outer
class X(Outer.Inner): pass
def g(a: Outer.Inner): return a
",
        ),
    ]);
    for s in ["outer_sub_s", "outer_k", "outer_k2", "outer_dd", "g", "g2"] {
        g.has(&[&format!("a_py_{s} references a_py_outer_inner")]);
    }
    g.has(&[
        "b_py_x inherits a_py_outer_inner",
        "b_py_g references a_py_outer_inner",
    ]);
}

// s8, r22
#[test]
fn test_s8_builtin_bases_are_stubs() {
    let g = graph(&[(
        "a.py",
        "class Outer:
    class Conf(dict): pass
    class E(Exception): pass
    class H(metaclass=M): pass
    class Color(Enum):
        RED = 1
",
    )]);
    g.has(&[
        "a_py_outer_conf inherits a_py_dict",
        "a_py_outer_e inherits a_py_exception",
        "a_py_outer_color inherits a_py_enum",
    ]);
    assert!(g.from("a_py_outer_h", &["inherits"]).is_empty());
}

// r17, r18
#[test]
fn test_deep_nesting_and_salted_owner() {
    let g = graph(&[
        (
            "a.py",
            "class A:
    class B:
        class C:
            class D:
                async def e(self): return self.f()
                def f(self): return 1
                if 1:
                    class G:
                        def h(self): return 1
            try:
                from b import thing
            except ImportError:
                thing = None
",
        ),
        ("b.py", "def thing(): return 1\n"),
        (
            "s.py",
            r#"def outer(): return 1
class Outer:
    class Inner:
        """Inner docstring that is long enough to count here."""
        def go(self):
            """go docstring that is long enough to count here."""
            return outer()
"#,
        ),
    ]);
    g.has(&[
        "a_py_a contains a_py_a_b",
        "a_py_a_b contains a_py_a_b_c",
        "a_py_a_b_c contains a_py_a_b_c_d",
        "a_py_a_b_c_d_e calls a_py_a_b_c_d_f",
        "a_py_a_b_c_d contains a_py_a_b_c_d_g",
        "a_py_a_b_c_d_g method a_py_a_b_c_d_g_h",
        "a_py imports b_py_thing",
    ]);
    let ids: BTreeSet<&str> = g.ext.nodes.iter().map(|n| n.id.as_str()).collect();
    let docs: Vec<_> = (g.edges.iter())
        .filter(|e| e.contains(" rationale_for "))
        .map(|e| e.rsplit(' ').next().unwrap())
        .collect();
    assert_eq!(docs.len(), 2);
    assert!(docs.iter().all(|d| ids.contains(d) && d.contains("_inner")));
}

// h1, s9: markdown spans.
#[test]
fn test_markdown_spans_of_nested_members() {
    let g = graph(&[
        (
            "a.py",
            "class K:
    if 1:
        def do_thing(self): return 1
        def helper(self): return 1
    class In:
        def in_thing(self): return 1
class M1:
    class Dup: pass
class M2:
    class Dup: pass
class T:
    class Top: pass
",
        ),
        ("b.py", "class Top: pass\ndef helper(): return 1\n"),
        (
            "n.md",
            "# N\nUse `do_thing()`, `in_thing()`, `K.In`, `Dup`, `Top`, `helper()` and `T.Top`.\n",
        ),
    ]);
    assert_eq!(
        g.from("n", &["references"]),
        [
            "n references a_py_k_do_thing",
            "n references a_py_k_in",
            "n references a_py_k_in_in_thing",
            "n references a_py_t_top",
            "n references b_py_helper",
            "n references b_py_top",
        ]
    );
}

// A capitalised qualifier can be a module: a submodule a package imports, or one a star brings in.
#[test]
fn test_capitalised_module_through_a_package() {
    let g = graph(&[
        (
            "pkg/__init__.py",
            "from .sub import Models\nfrom . import low as Low\n",
        ),
        ("pkg/sub/__init__.py", ""),
        (
            "pkg/sub/Models.py",
            "class User:
    class In: pass
    def save(self): return 1
",
        ),
        ("pkg/low.py", "class Base: pass\n"),
        (
            "m.py",
            "from pkg import Models, Low
import pkg
import pkg as P
class Admin(Models.User):
    def go(self): return self.save()
def f(u: Models.User): return u
def f2(u: P.Models.User, b: pkg.Low.Base): return u
class L(Low.Base): pass
class In2(Models.User.In): pass
class N:
    class A(Models.User):
        def go(self): return self.save()
",
        ),
        (
            "s.py",
            "from pkg import *\ndef f(b: Low.Base, i: Models.User.In): return b\n",
        ),
    ]);
    g.has(&[
        "m_py_admin inherits pkg_sub_models_py_user",
        "m_py_admin_go calls pkg_sub_models_py_user_save",
        "m_py_f references pkg_sub_models_py_user",
        "m_py_f2 references pkg_sub_models_py_user",
        "m_py_f2 references pkg_low_py_base",
        "m_py_l inherits pkg_low_py_base",
        "m_py_in2 inherits pkg_sub_models_py_user_in",
        "m_py_n_a inherits pkg_sub_models_py_user",
        "m_py_n_a_go calls pkg_sub_models_py_user_save",
        "s_py_f references pkg_low_py_base",
        "s_py_f references pkg_sub_models_py_user_in",
    ]);
    g.lacks(&["m_py_f references m_py_user", "s_py_f references s_py_base"]);
}

// `Outer` comes from a star import.
#[test]
fn test_path_through_a_star_import() {
    let g = graph(&[
        (
            "pkg/m.py",
            "from pydantic import BaseModel
class Base:
    class Args:
        def go(self): return 1
",
        ),
        ("pkg/__init__.py", "from .m import *\n"),
        ("other.py", "class Config: pass\n"),
        (
            "v.py",
            "from pkg import *
def f(x: Base.Args): return x
class Q(Base.Args):
    def q(self): return self.go()
class C(BaseModel.Config): pass
",
        ),
    ]);
    g.has(&[
        "v_py_f references pkg_m_py_base_args",
        "v_py_q inherits pkg_m_py_base_args",
        "v_py_q_q calls pkg_m_py_base_args_go",
        "v_py_c inherits other_py_config",
    ]);
}

// A name the class body assigns or imports, or `Cls.X = Y`, is no nested class: the name decides.
#[test]
fn test_class_attribute_alias_keeps_the_binding_by_name() {
    let g = graph(&[
        ("lib.py", "class Model:\n    def save(self): return 1\n"),
        (
            "a.py",
            "class Config:
    def load(self): return 1
class Outer:
    Config = Config
    if 1:
        from lib import Model
class NS: pass
NS.Config = Config
class Use(Outer.Config):
    def go(self): return self.load()
class Use2(NS.Config): pass
def f(c: Outer.Config, n: Outer.Model): return c
def f2(c: NS.Config): return c
@Outer.Config
def g(): return 1
",
        ),
        (
            "b.py",
            "from a import Outer, NS as N
def f(c: Outer.Config): return c
def f2(c: N.Config): return c
",
        ),
        (
            "c.py",
            "from a import NS
from lib import Model
if 1:
    NS.Model = Model
def f(c: NS.Model): return c
",
        ),
    ]);
    g.has(&[
        "a_py_use inherits a_py_config",
        "a_py_use_go calls a_py_config_load",
        "a_py_use2 inherits a_py_config",
        "a_py_f references a_py_config",
        "a_py_f references lib_py_model",
        "a_py_f2 references a_py_config",
        "a_py_g references a_py_config",
        "b_py_f references a_py_config",
        "b_py_f2 references a_py_config",
        "c_py_f references lib_py_model",
    ]);
}

// A capitalised variable is no class: `DB.Model` binds by name, as `db.Model` does.
#[test]
fn test_capitalised_instance_keeps_the_binding_by_name() {
    let g = graph(&[
        (
            "db.py",
            "class Model:
    def save(self): return 1
DB = make()
class User(DB.Model):
    def go(self): self.save()
def f(u: DB.Model): return u
if 1:
    Db2 = make()
def f2(u: Db2.Model): return u
",
        ),
        (
            "m.py",
            "from db import DB
class User(DB.Model):
    def go(self): self.save()
def f(u: DB.Model): return u
",
        ),
    ]);
    g.has(&[
        "db_py_user inherits db_py_model",
        "db_py_user_go calls db_py_model_save",
        "db_py_f references db_py_model",
        "db_py_f2 references db_py_model",
        "m_py_user inherits db_py_model",
        "m_py_user_go calls db_py_model_save",
        "m_py_f references db_py_model",
    ]);
}

// b1, b4, c3 and networkx `_partition`: a nested member never takes the id of a node that had it.
#[test]
fn test_nested_members_move_no_existing_id() {
    let g = graph(&[(
        "a.py",
        "def _outer_worker(): return 1
class Pool:
    def _worker(self): return self.Worker()
    class Worker:
        def run(self): return 1
    class Partition: pass
    def _partition(self): return 1
    class Job:
        def go(self): return 1
        def _go(self): return 2
    def job(self): return 1
    def job_go(self): return 1
    def _run(self): return 1
    if 1:
        def run(self): return 1
    if 1:
        def Stop(self): return 1
    def stop(self): return 1
class Outer:
    class Worker: pass
    class Last: pass
def outer_last(): return 1
",
    )]);
    for want in [
        "a_py_outer_worker _outer_worker() L1",
        "a_py_pool_worker Pool._worker() L3",
        "a_py_pool_partition Pool._partition() L7",
        "a_py_pool_job Pool.job() L11",
        "a_py_pool_job_go Pool.job_go() L12",
        "a_py_pool_run Pool.run() L15",
        "a_py_pool_stop Pool.stop() L18",
        "a_py_outer_last outer_last() L22",
    ] {
        let nodes = g.nodes("a.py");
        assert!(nodes.iter().any(|n| n == want), "{want}: {nodes:#?}");
    }
    let labels: Vec<String> = (g.nodes("a.py").iter())
        .filter_map(|n| n.split_once(' ').map(|x| x.1.to_string()))
        .collect();
    for want in [
        "Worker L4",
        "Partition L6",
        "Job L8",
        "Pool._run() L13",
        "Pool.Stop() L17",
    ] {
        assert!(labels.iter().any(|l| l == want), "{want}: {labels:#?}");
    }
}

// e1, e2, h4: `close()` in a new caller is no call of another class's method.
#[test]
fn test_bare_call_of_a_nested_member_names_no_method() {
    let g = graph(&[(
        "a.py",
        "def free(): return 1
class Pipe:
    def close(self): return 1
    def _close(self, h): return 1
class Conn:
    if win:
        def _close(self, _close=x): _close(self.h)
        def shut(self):
            for close in self.cb: close()
            def cb(): close()
            return free()
class Outer:
    class In:
        def close(self, close=x): close(self.h)
        def other(self): close(); return free()
",
    )]);
    let calls: Vec<&String> = (g.edges.iter())
        .filter(|e| e.contains(" calls ") && e.contains("a_py_pipe"))
        .collect();
    assert!(calls.is_empty(), "{calls:?}");
    g.has(&[
        "a_py_conn_shut calls a_py_free",
        "a_py_outer_in_other calls a_py_free",
    ]);
}

// d6, c5: a conditional method answers only to a receiver that names its own class.
#[test]
fn test_conditional_method_of_another_class_of_that_name() {
    let g = graph(&[
        (
            "a.py",
            "class Widget:
    if True:
        def run(self): return 1
class client:
    try:
        def send(self): return 1
    finally: pass
class Queue:
    if 1:
        def put(self): return 1
",
        ),
        ("a2.py", "class Widget:\n    def other(self): return 1\n"),
        ("pkg.py", "from a import Widget\n"),
        (
            "b.py",
            "from a2 import Widget
import client
from queue import Queue
def f(w: Widget): w.run()
def g(): Widget.run()
def h():
    w = Widget()
    w.run()
def i(): client.send()
def j(q: Queue): q.put()
def k(x): x.client.send()
",
        ),
        (
            "c.py",
            "class Widget:
    def other(self): return 1
def f(w: Widget): w.run()
",
        ),
        (
            "d.py",
            "from ext import Widget\ndef f(w: Widget): w.run()\n",
        ),
        ("e.py", "def f(w: Widget): w.run()\n"),
        (
            "ok.py",
            "from pkg import Widget as W
import a
def f(w: W): w.run()
def g(): a.Widget.run()
def h():
    from a import Queue
    q = Queue()
    q.put()
",
        ),
    ]);
    let bound: Vec<&str> = (g.edges.iter())
        .filter(|e| e.contains(" calls a_py_"))
        .map(String::as_str)
        .collect();
    assert_eq!(
        bound,
        [
            "ok_py_f calls a_py_widget_run",
            "ok_py_g calls a_py_widget_run",
            "ok_py_h calls a_py_queue",
            "ok_py_h calls a_py_queue_put",
        ]
    );
    g.has(&["b_py_i calls client"]);
}

// d7a, c7: a name imported in a class body hides the module's in that body.
#[test]
fn test_base_imported_in_the_class_body() {
    let base = "class Base:\n    def s(self): return 1\n";
    let g = graph(&[
        ("lib.py", base),
        ("other.py", base),
        (
            "a.py",
            "from other import Base
class K:
    from lib import Base
    class In(Base):
        def go(self): self.s()
    def m(self, b: Base): return b
class K2:
    if True:
        import lib as L
        from lib import Base
        class In(Base):
            def go(self): self.s()
class K3:
    class In(Base):
        def go(self): self.s()
class Z(Base): pass
",
        ),
        (
            "x.py",
            "from other import Base
class K:
    from ext import Base
    class In(Base): pass
    def m(self, b: Base): return b
",
        ),
    ]);
    g.has(&[
        "a_py_k_in inherits lib_py_base",
        "a_py_k_in_go calls lib_py_base_s",
        "a_py_k_m references lib_py_base",
        "a_py_k2_in inherits lib_py_base",
        "a_py_k3_in inherits other_py_base",
        "a_py_k3_in_go calls other_py_base_s",
        "a_py_z inherits other_py_base",
        "x_py_k_in inherits x_py_base",
        // the reference of a top-level class's method is bound by name, as before
        "x_py_k_m references other_py_base",
    ]);
}

// f1, ret_new, ret_top_only: a receiver typed by a return annotation is the nested class meant.
#[test]
fn test_receiver_typed_by_a_return_annotation() {
    let g = graph(&[
        (
            "a.py",
            "class Tag:
    def go(self): return 1
class Outer:
    class Job:
        class Tag:
            def go(self): return 2
        def mk(self) -> Tag: return 1
        def m(self):
            x = self.mk()
            x.go()
    def top(self) -> Tag: return 1
    def t(self):
        x = self.top()
        x.go()
",
        ),
        (
            "c.py",
            "class Outer:
    class Tag: pass
    def mk(self) -> Tag: return 1
    def m(self):
        x = self.mk()
        x.go()
",
        ),
    ]);
    assert_eq!(
        g.from("a_py_outer_job_m", &["calls"]),
        [
            "a_py_outer_job_m calls a_py_outer_job_mk",
            "a_py_outer_job_m calls a_py_outer_job_tag_go",
        ]
    );
    g.has(&["a_py_outer_t calls a_py_tag_go"]);
    assert_eq!(
        g.from("c_py_outer_m", &["calls"]),
        ["c_py_outer_m calls c_py_outer_mk"]
    );
}

// m1_src_alias, q3, q4: a top-level reference whose path finds no class keeps its edge by name.
#[test]
fn test_top_level_reference_with_a_failed_path_binds_by_name() {
    let g = graph(&[
        ("src/mypkg/__init__.py", "from .core import Outer, DB\n"),
        (
            "src/mypkg/core.py",
            "class Config:
    def load(self): pass
class Outer:
    Config = Config
class Model:
    def save(self): pass
DB = make()
",
        ),
        (
            "tests/t.py",
            "from mypkg import Outer, DB
from mypkg.core import Outer as O2
def f(c: Outer.Config): c.load()
def g(c: O2.Config): c.load()
class U(DB.Model):
    def go(self): self.save()
class V(Outer.Config):
    def go(self): self.load()
",
        ),
    ]);
    g.has(&[
        "tests_t_py_f references src_mypkg_core_py_config",
        "tests_t_py_g references src_mypkg_core_py_config",
        "tests_t_py_u inherits src_mypkg_core_py_model",
        "tests_t_py_u_go calls src_mypkg_core_py_model_save",
        "tests_t_py_v inherits src_mypkg_core_py_config",
        "tests_t_py_v_go calls src_mypkg_core_py_config_load",
    ]);
    let g = graph(&[
        (
            "schemas.py",
            "class UserOut:
    def dump(self): pass
class UserIn:
    def load(self): pass
",
        ),
        (
            "views.py",
            "import schemas
class UserView:
    Schemas = schemas
    def get(self) -> Schemas.UserOut: pass
    def post(self, body: Schemas.UserIn): body.load()
",
        ),
        ("models.py", "class Row:\n    def save(self): pass\n"),
        (
            "base.py",
            "from models import Row
class BaseRepo:
    Model = Row
    Row = Row
",
        ),
        (
            "repo.py",
            "from base import BaseRepo
class Repo(BaseRepo):
    pass
def f(r: Repo.Row): r.save()
class X(Repo.Row):
    def go(self): self.save()
",
        ),
    ]);
    g.has(&[
        "views_py_userview_get references schemas_py_userout",
        "views_py_userview_post references schemas_py_userin",
        "repo_py_f references models_py_row",
        "repo_py_x inherits models_py_row",
        "repo_py_x_go calls models_py_row_save",
    ]);
}

// n9b: a def in a function keeps its plain id beside a nested class.
#[test]
fn test_nested_class_moves_no_local_def() {
    let g = graph(&[(
        "a.py",
        "class X:
    class Y_Z:
        def go(self): return 1
def x_y():
    def z(): return 1
    return z()
class P:
    class Q:
        def R(self): return 1
    class Q_R:
        def go(self): return 1
    def q(self):
        def r(): return 1
        return r()
",
    )]);
    g.has(&[
        "a_py_x_y contains a_py_x_y_z",
        "a_py_p_q contains a_py_p_q_r",
    ]);
    let labels = g.nodes("a.py").join("\n");
    for want in ["a_py_x_y_z z() L5", "a_py_p_q_r r() L13"] {
        assert!(labels.contains(want), "{want}: {labels}");
    }
}

// m10_cond: a name the calling function binds is not the class of that name.
#[test]
fn test_conditional_method_and_a_local_of_the_class_name() {
    let g = graph(&[(
        "a.py",
        "class client:
    if 1:
        def send(self): pass
def f(client): client.send()
def g():
    client = mk()
    client.send()
def h():
    for client in x: client.send()
def i(client):
    def j(): client.send()
def k(): return [client.send() for client in x]
def ok(x: client): client.send()
",
    )]);
    let calls: Vec<&String> = g.edges.iter().filter(|e| e.contains(" calls ")).collect();
    assert_eq!(calls, ["a_py_ok calls a_py_client_send"]);
}

// jinja2 `nodes.Template`: a path that finds a class wins over a namesake of the file.
#[test]
fn test_top_level_reference_binds_the_class_its_path_finds() {
    let g = graph(&[
        ("j/__init__.py", ""),
        ("j/nodes.py", "class Template: pass\n"),
        (
            "j/env.py",
            "from . import nodes
class Template: pass
def f(t: nodes.Template): return t
",
        ),
        (
            "j/ext.py",
            "from . import nodes\ndef f(t: nodes.Template): return t\n",
        ),
    ]);
    for f in ["env", "ext"] {
        assert_eq!(
            g.from(&format!("j_{f}_py_f"), &["references"]),
            [format!("j_{f}_py_f references j_nodes_py_template")]
        );
    }
}

// `Path._copy_from_file` of pathlib, a known limit: behind a star import a bare builtin call binds a namesake of
// the corpus, in a conditional def as in any other.
#[test]
fn test_builtin_call_behind_a_star_import() {
    let g = graph(&[
        ("loc.py", "def open(x): return x\n"),
        (
            "a.py",
            "from os import *
class P:
    def go(self): return open(self)
    def redef(self): return 1
    if X:
        def redef(self): return open(self)
",
        ),
        (
            "b.py",
            "import os
class P:
    if X:
        def go(self): return open(self)
",
        ),
    ]);
    g.has(&[
        "a_py_p_go calls loc_py_open",
        "a_py_p_redef calls loc_py_open",
    ]);
    g.lacks(&["b_py_p_go calls loc_py_open"]);
}

// j1, j3, j4, j5 (meson `DynamicLinker._apply_prefix`): the ordinary method of one base wins over
// a conditional one, or a nested class, of a sibling base.
#[test]
fn test_ordinary_member_wins_a_tie_of_bases() {
    let g = graph(&[
        (
            "a.py",
            "class Linker:
    def _prefix(self, a): return [a]
    @property
    def size(self): return 1
    def Conf(self): return 1
class Mixin:
    if X:
        def _prefix(self, a): return a
        @property
        def size(self): return 2
    class Conf: pass
class L(Mixin, Linker):
    def go(self): return self._prefix(1)
    def up(self): return super()._prefix(1)
    def read(self): return self.size
    def conf(self): return self.Conf()
class Other:
    if X:
        def _prefix(self, a): return a
class Tie(Mixin, Other):
    def go(self): return self._prefix(1)
",
        ),
        (
            "b.py",
            "from a import Mixin
class V(Mixin):
    def go(self): return self._prefix(1)
",
        ),
    ]);
    g.has(&[
        "a_py_l_go calls a_py_linker_prefix",
        "a_py_l_up calls a_py_linker_prefix",
        "a_py_l_read references a_py_linker_size",
        "a_py_l_conf calls a_py_linker_conf",
        "b_py_v_go calls a_py_mixin_prefix",
    ]);
    assert!(g.from("a_py_tie_go", &["calls"]).is_empty());
}

// j2: a def under `if TYPE_CHECKING:` is not there at run time.
#[test]
fn test_type_checking_stub_never_beats_an_inherited_method() {
    let g = graph(&[(
        "a.py",
        "import typing as T
from typing import TYPE_CHECKING
class Base:
    def run(self): return 1
class K(Base):
    if TYPE_CHECKING:
        def run(self) -> int: ...
    def go(self): return self.run()
class S(K):
    def go(self): return self.run()
class M:
    if sys.version_info > (3, 9):
        pass
    elif T.TYPE_CHECKING:
        def only(self) -> int: ...
        def both(self) -> int: ...
    else:
        def both(self): return 1
    def go(self): return self.only()
class N(Base2):
    def both(self): return 2
class R(M, Base):
    if not TYPE_CHECKING:
        def run(self): return 2
    def go(self): return self.run()
    def go2(self): return self.both()
def f(k: K, m: M): return k.run(), m.only()
",
    )]);
    let calls: Vec<&String> = g.edges.iter().filter(|e| e.contains(" calls ")).collect();
    assert_eq!(
        calls,
        [
            "a_py_f calls a_py_base_run",
            "a_py_f calls a_py_m_only",
            "a_py_k_go calls a_py_base_run",
            "a_py_m_go calls a_py_m_only",
            "a_py_r_go calls a_py_r_run",
            "a_py_r_go2 calls a_py_m_both",
            "a_py_s_go calls a_py_base_run",
        ]
    );
}

const YAML: &str = "class Loader:\n    def go(self): pass\n";

// c5, f3, c4, b2: two module-level imports of one name that reach different targets.
#[test]
fn test_name_of_two_imports_names_nothing() {
    let user = "class A(Y.Loader):
    def m(self): self.go()
def f(l: Y.Loader): pass
class K:
    class In(Y.Loader): pass
";
    let run = |imports: &str| {
        let src = format!("{imports}{user}");
        graph(&[
            ("a.py", &src),
            ("yaml2.py", YAML),
            ("vend/__init__.py", ""),
            ("vend/yaml2.py", YAML),
            (
                "hub.py",
                "try:
    from yaml2 import Loader
except ImportError:
    from vend.yaml2 import Loader
",
            ),
        ])
    };
    let targets = |g: &Graph| {
        ["a_py_a", "a_py_f", "a_py_k_in"].map(|s| {
            let e = g.from(s, &["inherits", "references"]);
            let target = e.first().and_then(|e| e.rsplit(' ').next());
            target.unwrap_or_default().to_string()
        })
    };
    let real = "yaml2_py_loader".to_string();
    // The binding by name of a top-level reference knows the module `import m` names.
    for imports in [
        "try:\n    import yaml2 as Y\nexcept ImportError:\n    from vend import yaml2 as Y\n",
        "try:\n    import yaml2 as Y\nexcept ImportError:\n    import vend.yaml2 as Y\n",
        "import yaml2 as Y\nimport vend.yaml2 as Y\n",
    ] {
        let g = run(imports);
        let vend: Vec<&String> = (g.edges.iter())
            .filter(|e| e.starts_with("a_py_") && e.contains("vend_yaml2_py_loader"))
            .collect();
        assert!(vend.is_empty(), "{imports}: {vend:?}");
        assert_eq!(targets(&g)[2], "", "{imports}");
    }
    for imports in [
        "if X:\n    from vend import yaml2 as Y\nelse:\n    import yaml2 as Y\n",
        "import hub as Y\n",
    ] {
        assert_eq!(targets(&run(imports))[2], "", "{imports}");
    }
    // One of them is outside the corpus, or both reach one target.
    for imports in [
        "try:\n    import ext as Y\nexcept ImportError:\n    import yaml2 as Y\n",
        "try:\n    from ext import y as Y\nexcept ImportError:\n    import yaml2 as Y\n",
        "try:\n    import yaml2 as Y\nexcept ImportError:\n    from ext import y as Y\n",
        "import yaml2 as Y\nimport yaml2 as Y\n",
    ] {
        assert_eq!(
            targets(&run(imports)),
            [&real; 3].map(Clone::clone),
            "{imports}"
        );
    }
}

// c5: `import yaml2`, or its vendored copy: the graph before D-235 had the first.
#[test]
fn test_vendored_fallback_import_keeps_the_binding_by_name() {
    for second in ["from vend import yaml2", "import vend.yaml2 as yaml2"] {
        let src = format!(
            "try:
    import yaml2
except ImportError:
    {second}
class A(yaml2.Loader):
    def m(self): self.go()
"
        );
        let g = graph(&[
            ("a.py", &src),
            ("yaml2.py", YAML),
            ("vend/__init__.py", ""),
            ("vend/yaml2.py", YAML),
        ]);
        g.lacks(&[
            "a_py_a inherits vend_yaml2_py_loader",
            "a_py_a_m calls vend_yaml2_py_loader_go",
        ]);
        if second.starts_with("from") {
            g.has(&[
                "a_py_a inherits yaml2_py_loader",
                "a_py_a_m calls yaml2_py_loader_go",
            ]);
        }
    }
}

// h1, h3, h4, b8: star imports that give different definitions, and a private name.
#[test]
fn test_star_imports_that_disagree_name_nothing() {
    let t = "class T: pass\nclass _P: pass\n";
    let g = graph(&[
        ("m1.py", t),
        ("m3.py", "class U: pass\nclass _Q: pass\n"),
        (
            "hub/__init__.py",
            "from m1 import *\nfrom .m2 import *\nfrom m3 import *\n",
        ),
        ("hub/m2.py", t),
        (
            "hub/a.py",
            "import hub
class A(hub.T): pass
def f(t: hub.T): pass
class K:
    class In(hub.T): pass
    class Ok(hub.U): pass
    class Priv(hub._Q): pass
",
        ),
        ("m2.py", t),
        (
            "b.py",
            "from m1 import *
from m2 import *
class K:
    class In(T): pass
",
        ),
    ]);
    g.has(&[
        "hub_a_py_k_ok inherits m3_py_u",
        "b_py_k_in inherits b_py_t",
    ]);
    g.lacks(&[
        "hub_a_py_a inherits m1_py_t",
        "hub_a_py_f references m1_py_t",
    ]);
    for s in ["hub_a_py_k_in", "hub_a_py_k_priv"] {
        assert!(g.from(s, &["inherits"]).is_empty(), "{s}");
    }
    // h3: the graph before D-235 bound the one of the package.
    let g = graph(&[
        ("m1.py", t),
        ("hub/__init__.py", "from m1 import *\nfrom .m2 import *\n"),
        ("hub/m2.py", t),
        (
            "hub/a.py",
            "import hub\nclass A(hub.T): pass\ndef f(t: hub.T): pass\n",
        ),
    ]);
    g.has(&[
        "hub_a_py_a inherits hub_m2_py_t",
        "hub_a_py_f references hub_m2_py_t",
    ]);
}

// a1, a2, q10: a base that is a builtin, and a call through a module outside the corpus.
#[test]
fn test_nested_member_binds_no_namesake_of_an_external_name() {
    let g = graph(&[
        ("loc.py", "def str(x): return x\n"),
        (
            "dt.py",
            "class time:\n    def strftime(self): pass\nclass Message: pass\n",
        ),
        (
            "a.py",
            "import email.message
import time
class K:
    class In(str):
        def info(self): return email.message.Message()
    if X:
        def c(self): return time.strftime()
    def m(self): return time.strftime()
class Z:
    def m(self): return time.strftime()
    if X:
        def c(self): return time.strftime()
",
        ),
    ]);
    // An ordinary def keeps the guess it had.
    g.has(&[
        "a_py_k_in inherits a_py_str",
        "a_py_k_m calls dt_py_time_strftime",
        "a_py_z_m calls dt_py_time_strftime",
    ]);
    for s in ["a_py_k_in_info", "a_py_k_c", "a_py_z_c"] {
        let calls = g.from(s, &["calls"]);
        assert!(!calls.iter().any(|e| e.contains("dt_py")), "{calls:?}");
    }
}

// a3 (aiohttp `ClientSession.ws_connect`): the def of the class body is the one shown.
#[test]
fn test_unconditional_def_sets_the_location() {
    let g = graph(&[(
        "a.py",
        "class S:
    if TYPE_CHECKING:
        @overload
        def go(self, o: int) -> int: ...
    def go(self, o): return 1
    def go(self, o, p): return 1
    class In:
        if X:
            def m(self): return 1
        def m(self): return 1
    if X:
        def go(self): return 1
        def c(self): return 1
    else:
        def c(self): return 2
",
    )]);
    let nodes = g.nodes("a.py").join("\n");
    for want in [
        "a_py_s_go S.go() L5",
        "a_py_s_in_m In.m() L10",
        "a_py_s_c S.c() L13",
    ] {
        assert!(nodes.contains(want), "{want}: {nodes}");
    }
    let lines = |id: &str| -> BTreeSet<String> {
        let edges = g.ext.edges.iter().filter(|e| e.target == id);
        edges.map(|e| e.source_location.to_string()).collect()
    };
    assert_eq!(lines("a_py_s_in_m"), BTreeSet::from(["L10".to_string()]));
    assert!(!lines("a_py_s_go").contains("L4"));
}

// k1: `import client` in the function binds the name to a module.
#[test]
fn test_conditional_method_and_a_module_of_the_class_name() {
    let g = graph(&[
        (
            "a.py",
            "class client:
    if 1:
        def send(self): pass
def f():
    import client
    client.send()
def g():
    import x.y as client
    def h(): client.send()
def i():
    import client.sub
    client.send()
def ok():
    client.send()
",
        ),
        (
            "b.py",
            "def ok():\n    from a import client\n    client.send()\n",
        ),
    ]);
    let calls: Vec<&String> = g.edges.iter().filter(|e| e.contains(" calls ")).collect();
    assert_eq!(
        calls,
        [
            "a_py_ok calls a_py_client_send",
            "b_py_ok calls a_py_client_send"
        ]
    );
}

// p1, p2: an import and a fallback class of one name are two targets; the name decides.
#[test]
fn test_import_and_fallback_class_of_one_name() {
    let conn = (
        "pkg/conn.py",
        "class SSHConnection:\n    def start(self): pass\n",
    );
    for a in [
        "if crypto:
    from pkg import conn
else:
    class conn:
        class SSHConnection:
            pass
class T(conn.SSHConnection):
    def go(self): self.start()
",
        "class conn:
    class SSHConnection:
        pass
try:
    from pkg import conn
except ImportError:
    pass
class T(conn.SSHConnection):
    def go(self): self.start()
",
    ] {
        let g = graph(&[("pkg/__init__.py", ""), conn, ("a.py", a)]);
        g.has(&[
            "a_py_t inherits pkg_conn_py_sshconnection",
            "a_py_t_go calls pkg_conn_py_sshconnection_start",
        ]);
        g.lacks(&["a_py_t inherits a_py_conn_sshconnection"]);
    }
}

// p4: the same with a plain import.
#[test]
fn test_plain_import_and_fallback_class_of_one_name() {
    let g = graph(&[
        (
            "conn.py",
            "class SSHConnection:\n    def start(self): pass\n",
        ),
        (
            "a.py",
            "try:
    import conn
except ImportError:
    class conn:
        class SSHConnection:
            pass
class T(conn.SSHConnection):
    def go(self): self.start()
",
        ),
    ]);
    g.has(&[
        "a_py_t inherits conn_py_sshconnection",
        "a_py_t_go calls conn_py_sshconnection_start",
    ]);
    g.lacks(&["a_py_t inherits a_py_conn_sshconnection"]);
}

// q3: the pair is in another module.
#[test]
fn test_import_and_fallback_class_through_another_module() {
    let g = graph(&[
        ("pkg/__init__.py", ""),
        ("pkg/conn.py", "class C:\n    def start(self): pass\n"),
        (
            "compat.py",
            "try:
    from pkg import conn
except ImportError:
    class conn:
        class C: pass
",
        ),
        (
            "a.py",
            "import compat
from compat import conn
class T(conn.C):
    def go(self): self.start()
class U(compat.conn.C):
    def go(self): self.start()
",
        ),
    ]);
    g.has(&[
        "a_py_t inherits pkg_conn_py_c",
        "a_py_u inherits pkg_conn_py_c",
        "a_py_t_go calls pkg_conn_py_c_start",
        "a_py_u_go calls pkg_conn_py_c_start",
    ]);
}

// p9, p11: dropping the method must not leave the function as the only candidate.
#[test]
fn test_bare_call_in_a_nested_member_of_an_ambiguous_name() {
    let g = graph(&[
        (
            "operators.py",
            "class Operators:
    def op(self, s): pass
def op(a, b): pass
",
        ),
        (
            "a.py",
            "class P:
    class Comparator:
        def operate(self, op, other):
            return op(self, other)
    if 1:
        def reverse(self):
            op = self.x
            return op(1, 2)
    def operate(self, op, other):
        return op(self, other)
",
        ),
    ]);
    for s in [
        "a_py_p_comparator_operate",
        "a_py_p_reverse",
        "a_py_p_operate",
    ] {
        assert!(g.from(s, &["calls"]).is_empty(), "{s}: {:#?}", g.edges);
    }
}

// p8: a bare name imported from outside the corpus is no namesake of the corpus.
#[test]
fn test_bare_external_call_in_a_nested_member() {
    let g = graph(&[
        ("utils/__init__.py", ""),
        ("utils/collections.py", "class OrderedDict:\n    pass\n"),
        ("other.py", "def deque(): pass\n"),
        (
            "a.py",
            "from collections import OrderedDict, deque
class P:
    class Info:
        def __init__(self):
            OrderedDict()
            deque()
            def inner(): OrderedDict()
    if 1:
        def c(self):
            OrderedDict()
            deque()
",
        ),
    ]);
    for s in ["a_py_p_info_init", "a_py_p_c"] {
        assert!(g.from(s, &["calls"]).is_empty(), "{s}: {:#?}", g.edges);
    }
    assert!(
        !g.edges
            .iter()
            .any(|e| e.contains(" calls utils_collections") || e.contains(" calls other_py")),
        "{:#?}",
        g.edges
    );
}

// h1: matplotlib `Bbox.invalidate` under `if DEBUG:` with `DEBUG = False`.
#[test]
fn test_def_under_a_false_flag_never_beats_an_inherited_method() {
    let g = graph(&[(
        "a.py",
        "DEBUG = False
ON = False
ON = True
class Node:
    def invalidate(self): pass
    def show(self): pass
class Bbox(Node):
    if DEBUG:
        def invalidate(self): pass
    if ON:
        def show(self): pass
    def set(self): self.invalidate()
    def put(self): self.show()
",
    )]);
    g.has(&[
        "a_py_bbox_set calls a_py_node_invalidate",
        "a_py_bbox_put calls a_py_bbox_show",
    ]);
}
