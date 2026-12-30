//! graphify-rs-0gc.35 (D-152): upstream 0.9.126 `test_go_method_value_indirect_calls.py` and the
//! d99/gomv and d99/pydisp fixtures. A method value passed as an argument, and a `mod.func` in a
//! module-level dispatch table, are `indirect_call` edges.

use crate::extract::kinds;
use crate::extract::tests::util::extract_all;

type E = (String, String, String);

fn edge(s: &str, r: &str, t: &str) -> E {
    (s.into(), r.into(), t.into())
}

fn indirect(edges: &[E]) -> Vec<&E> {
    edges.iter().filter(|e| e.1 == "indirect_call").collect()
}

// d99/gomv: Wrap(s.Health) and Wrap(s.handler.Middleware).
#[test]
fn go_method_values_on_the_receiver_and_its_field() {
    kinds::register_kinds();
    let edges = extract_all(&[(
        "m/svc.go",
        "package m\n\ntype Handler struct{}\n\nfunc (h *Handler) Middleware() {}\n\ntype Server struct {\n\thandler *Handler\n}\n\nfunc Wrap(f func()) {}\n\nfunc (s *Server) Health() {}\n\nfunc (s *Server) Routes() {\n\tWrap(s.Health)\n\tWrap(s.handler.Middleware)\n}\n",
    )]);
    for want in [
        edge("Server.Routes()", "indirect_call", "Server.Health()"),
        edge("Server.Routes()", "indirect_call", "Handler.Middleware()"),
        edge("Server.Routes()", "calls", "Wrap()"),
    ] {
        assert!(edges.contains(&want), "{want:?} in {edges:?}");
    }
    assert!(
        !edges.contains(&edge("Server.Routes()", "calls", "Server.Health()")),
        "{edges:?}"
    );
}

#[test]
fn go_method_value_on_a_typed_parameter() {
    kinds::register_kinds();
    let edges = extract_all(&[(
        "m/r.go",
        "package m\n\ntype Server struct{}\n\nfunc (s *Server) Health() {}\n\nfunc Wrap(f func()) {}\n\nfunc Register(s *Server) {\n\tWrap(s.Health)\n}\n",
    )]);
    assert!(
        edges.contains(&edge("Register()", "indirect_call", "Server.Health()")),
        "{edges:?}"
    );
}

#[test]
fn go_fields_untyped_receivers_and_package_values_link_nothing() {
    kinds::register_kinds();
    let edges = extract_all(&[(
        "m/h.go",
        "package m\n\ntype Server struct{}\n\nfunc (s *Server) Health() {}\n\ntype Holder struct {\n\tname string\n}\n\nfunc (h *Holder) Use(u *Unknown, x other) {\n\tprintln(h.name)\n\tkeep(u.Health)\n\tkeep(x.Health)\n\tkeep(routing.Wrap)\n}\n\nfunc keep(v any) {}\n",
    )]);
    assert!(indirect(&edges).is_empty(), "{edges:?}");
}

// d99/pydisp: `K` is a class, so only func_a and func_b link.
#[test]
fn python_dispatch_table_values_are_indirect_calls_of_functions_only() {
    kinds::register_kinds();
    let edges = extract_all(&[
        (
            "handlers.py",
            "def func_a():\n    return 1\n\ndef func_b():\n    return 2\n\nclass K:\n    pass\n",
        ),
        (
            "main.py",
            "import handlers\n\nTABLE = {\"a\": handlers.func_a, \"b\": [handlers.func_b], \"k\": handlers.K}\n\ndef run(name):\n    return TABLE[name]()\n",
        ),
    ]);
    assert_eq!(
        indirect(&edges),
        vec![
            &edge("main.py", "indirect_call", "func_a()"),
            &edge("main.py", "indirect_call", "func_b()"),
        ],
        "{edges:?}"
    );
}

#[test]
fn python_table_value_of_an_unimported_or_rebound_module_links_nothing() {
    kinds::register_kinds();
    let handlers = ("handlers.py", "def func_a():\n    return 1\n");
    for main in [
        "TABLE = {\"a\": handlers.func_a}\n",
        "import handlers\nhandlers = None\nTABLE = [handlers.func_a]\n",
    ] {
        let edges = extract_all(&[handlers, ("main.py", main)]);
        assert!(indirect(&edges).is_empty(), "{main}\n{edges:?}");
    }
}

// Upstream test_module_level_registry_links_from_the_file: from-imports of modules.
#[test]
fn python_table_through_from_imports_and_aliases() {
    kinds::register_kinds();
    let edges = extract_all(&[
        ("payments/__init__.py", ""),
        ("payments/card.py", "def card_charge():\n    return 1\n"),
        ("payments/cash.py", "def cash_charge():\n    return 2\n"),
        ("handlers.py", "def func_a():\n    return 1\n"),
        (
            "main.py",
            "from payments import card, cash\nimport handlers as h\n\nPROVIDERS = [card.card_charge, cash.cash_charge]\nT = {\"a\": h.func_a}\n",
        ),
    ]);
    let mut got: Vec<_> = indirect(&edges).iter().map(|e| e.2.clone()).collect();
    got.sort();
    assert_eq!(
        got,
        ["card_charge()", "cash_charge()", "func_a()"],
        "{edges:?}"
    );
}

#[test]
fn python_table_only_for_collections_never_a_bare_attribute() {
    kinds::register_kinds();
    let edges = extract_all(&[
        ("handlers.py", "def func_a():\n    return 1\n"),
        (
            "main.py",
            "import handlers\n\nX = handlers.func_a\nREG = {}\nREG[\"k\"] = handlers.func_a\n",
        ),
    ]);
    assert!(indirect(&edges).is_empty(), "{edges:?}");
}

#[test]
fn python_table_binds_the_module_function_not_a_method() {
    kinds::register_kinds();
    let both = extract_all(&[
        (
            "handlers.py",
            "def run():\n    return 1\n\nclass W:\n    def run(self):\n        return 2\n",
        ),
        ("main.py", "import handlers\n\nT = [handlers.run]\n"),
    ]);
    assert_eq!(
        indirect(&both),
        vec![&edge("main.py", "indirect_call", "run()")],
        "{both:?}"
    );
    let method_only = extract_all(&[
        (
            "handlers.py",
            "class W:\n    def run(self):\n        return 2\n",
        ),
        ("main.py", "import handlers\n\nT = [handlers.run]\n"),
    ]);
    assert!(indirect(&method_only).is_empty(), "{method_only:?}");
}

#[test]
fn python_table_under_if_augmented_and_call_argument() {
    kinds::register_kinds();
    let edges = extract_all(&[
        (
            "handlers.py",
            "def func_a():\n    return 1\n\ndef func_b():\n    return 2\n\ndef func_c():\n    return 3\n",
        ),
        (
            "main.py",
            "import handlers\n\nT = []\nif True:\n    T += [handlers.func_a]\nregister((handlers.func_b,))\nA = B = {\"c\": handlers.func_c}\n",
        ),
    ]);
    let mut got: Vec<_> = indirect(&edges).iter().map(|e| e.2.clone()).collect();
    got.sort();
    assert_eq!(got, ["func_a()", "func_b()", "func_c()"], "{edges:?}");
}

// #929: a function passed by name to a call in a function body.
#[test]
fn python_function_passed_as_an_argument() {
    kinds::register_kinds();
    let b = (
        "b.py",
        "def work(x): return x\ndef other(x): return x\ndef late(x): return x\ndef free(x): return x\nclass K: pass\ndata = 1\n",
    );
    let edges = extract_all(&[
        b,
        (
            "a.py",
            "from b import work, other, K, data
def local(x): return x
def run(f): return f
def f(items):
    items.sort(key=local)
    run(run)
    return list(map(work, items))
def nest():
    def inner(): pass
    def seen(): return run(inner)
    run(inner)
    from b import late as l8
    run(l8)
def deco():
    def cb(): pass
    cb = run(cb)
    run(cb)
class C:
    def go(self):
        run(self.cb)
        run(cb)
        run(lambda: run(other))
    def cb(self): pass
",
        ),
    ]);
    let mut got: Vec<_> = indirect(&edges).iter().map(|e| (&*e.0, &*e.2)).collect();
    got.sort();
    // `deco()` passes `cb` on two lines: two sites, which the graph folds (#1017).
    got.dedup();
    assert_eq!(
        got,
        [
            ("C.go()", "other()"),
            ("deco()", "cb()"),
            ("f()", "local()"),
            ("f()", "work()"),
            ("nest()", "inner()"),
            ("nest()", "late()"),
            ("seen()", "inner()"),
        ],
        "{edges:?}"
    );
    // A parameter, a local, a class, a value, a name nothing here binds, and a name an import
    // takes from outside the corpus are no function; nor does a called function get a second edge.
    for body in [
        "from b import work\ndef f(work): run(work)\n",
        "from b import work\ndef f():\n    for work in x: run(work)\n",
        "from b import work\ndef f(): return [run(work) for work in x]\n",
        "from b import work\ndef f(): return lambda work: run(work)\n",
        "from b import K, data\ndef f(): run(K, data)\n",
        "def f(): run(free)\n",
        "free = make()\ndef f(): run(free)\n",
        "from sqlalchemy import free\ndef f(): run(free)\n",
        "from b import work\ndef f():\n    run(work)\n    work(1)\n",
        "def f():\n    def cb(): pass\n    cb = 3\n    run(cb)\n",
    ] {
        let edges = extract_all(&[b, ("a.py", body)]);
        assert!(indirect(&edges).is_empty(), "{body}\n{edges:?}");
    }
}
