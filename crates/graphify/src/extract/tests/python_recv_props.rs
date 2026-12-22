//! graphify-rs-0gc.40 and 0gc.59 (D-137): upstream 0.9.126 `test_python_property_reads.py` and the
//! d102/py1 (module singleton) and d96/pyinj (injected field, annotated return) fixtures.
//! The cache-schema case of the upstream file is not ported: its cache is not ours.

use std::collections::HashMap;

use crate::extract::{file_from_bytes, resolve};
use crate::model::Relation;

/// The calls and references edges of the sources as `source -relation-> target` labels.
fn edges(srcs: &[(&str, &str)]) -> Vec<String> {
    crate::extract::kinds::register_kinds();
    let results: Vec<_> = srcs
        .iter()
        .map(|(f, s)| file_from_bytes(f, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(f, _)| (*f).to_string()).collect();
    let ext = resolve(&results, &files, 1);
    let label: HashMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    let mut out: Vec<String> = ext
        .edges
        .iter()
        .filter(|e| e.relation == Relation::CALLS || e.relation == Relation::REFERENCES)
        .map(|e| {
            let rel = if e.relation == Relation::CALLS {
                "calls"
            } else {
                "references"
            };
            format!(
                "{} -{rel}-> {}",
                label[e.source.as_str()],
                label[e.target.as_str()]
            )
        })
        .collect();
    out.sort();
    out
}

fn has(got: &[String], want: &str) -> bool {
    got.iter().any(|g| g == want)
}

const SVC: &str = concat!("class Service:\n", "    def run(self):\n", "        pass\n");

// d102/py1: g = Service() at module level, g.run() in a function.
#[test]
fn test_module_singleton_receiver() {
    let app = concat!(
        "from svc import Service\n",
        "\n",
        "g = Service()\n",
        "\n",
        "def use():\n",
        "    g.run()\n"
    );
    let got = edges(&[("svc.py", SVC), ("app.py", app)]);
    assert!(has(&got, "use() -calls-> Service.run()"), "{got:?}");
}

#[test]
fn test_module_singleton_fails_closed() {
    // rebound at module level, bound by the function, a parameter of that name
    for app in [
        "from svc import Service\ng = Service()\ng = None\n\ndef use():\n    g.run()\n",
        "from svc import Service\ng = Service()\n\ndef use():\n    g = other()\n    g.run()\n",
        "from svc import Service\ng = Service()\n\ndef use(g):\n    g.run()\n",
        "from svc import Service\ng = Service()\n\ndef set_it():\n    global g\n    g = 1\n\ndef use():\n    g.run()\n",
    ] {
        let got = edges(&[("svc.py", SVC), ("app.py", app)]);
        assert!(!has(&got, "use() -calls-> Service.run()"), "{app}\n{got:?}");
    }
}

const INJ: &str = concat!(
    "class Repo:\n",
    "    def save(self):\n",
    "        pass\n",
    "\n",
    "class Svc:\n",
    "    def __init__(self, repo: Repo):\n",
    "        self.repo = repo\n",
    "\n",
    "    def factory(self) -> Repo:\n",
    "        return Repo()\n",
    "\n",
    "    def go(self):\n",
    "        self.repo.save()\n",
    "\n",
    "    def go2(self):\n",
    "        r = self.factory()\n",
    "        r.save()\n"
);

// d96/pyinj: a field typed by an annotated __init__ parameter, a local typed by a return
// annotation.
#[test]
fn test_injected_field_and_annotated_return() {
    let got = edges(&[("a.py", INJ)]);
    assert!(has(&got, "Svc.go() -calls-> Repo.save()"), "{got:?}");
    assert!(has(&got, "Svc.go2() -calls-> Repo.save()"), "{got:?}");
}

#[test]
fn test_field_bound_twice_is_untyped() {
    let src = INJ.replace(
        "        self.repo = repo\n",
        "        self.repo = repo\n        self.repo = Other()\n",
    ) + "\nclass Other:\n    def save(self):\n        pass\n";
    let got = edges(&[("a.py", &src)]);
    assert!(!has(&got, "Svc.go() -calls-> Repo.save()"), "{got:?}");
}

#[test]
fn test_rebound_parameter_does_not_type_field() {
    let src = INJ.replace(
        "        self.repo = repo\n",
        "        repo = Other(repo)\n        self.repo = repo\n",
    ) + "\nclass Other:\n    def __init__(self, r):\n        pass\n";
    let got = edges(&[("a.py", &src)]);
    assert!(!has(&got, "Svc.go() -calls-> Repo.save()"), "{got:?}");
}

#[test]
fn test_local_carry_types_field() {
    let src = INJ.replace(
        "    def __init__(self, repo: Repo):\n        self.repo = repo\n",
        "    def __init__(self):\n        r = Repo()\n        self.repo = r\n",
    );
    let got = edges(&[("a.py", &src)]);
    assert!(has(&got, "Svc.go() -calls-> Repo.save()"), "{got:?}");
}

const RESPONSE: &str = concat!(
    "class Response:\n",
    "    def __init__(self):\n",
    "        self.count = 0\n",
    "        self._items = []\n",
    "\n",
    "    @property\n",
    "    def text(self):\n",
    "        return ''\n",
    "\n",
    "    @property\n",
    "    def items(self):\n",
    "        return self._items\n",
    "\n",
    "    def handle(self):\n",
    "        return self.text\n"
);

#[test]
fn test_self_property_read() {
    let got = edges(&[("resp.py", RESPONSE)]);
    assert!(
        has(&got, "Response.handle() -references-> Response.text()"),
        "{got:?}"
    );
}

#[test]
fn test_typed_local_and_parameter_reads() {
    let usr = concat!(
        "from resp import Response\n",
        "\n",
        "def fetch():\n",
        "    r = Response()\n",
        "    return r.text\n",
        "\n",
        "def show(r: Response):\n",
        "    return r.items\n"
    );
    let got = edges(&[("resp.py", RESPONSE), ("use.py", usr)]);
    assert!(
        has(&got, "fetch() -references-> Response.text()"),
        "{got:?}"
    );
    assert!(
        has(&got, "show() -references-> Response.items()"),
        "{got:?}"
    );
}

#[test]
fn test_self_field_typed_receiver() {
    let client = concat!(
        "from resp import Response\n",
        "\n",
        "class Client:\n",
        "    def __init__(self):\n",
        "        self.last = Response()\n",
        "\n",
        "    def body(self):\n",
        "        return self.last.text\n"
    );
    let got = edges(&[("resp.py", RESPONSE), ("client.py", client)]);
    assert!(
        has(&got, "Client.body() -references-> Response.text()"),
        "{got:?}"
    );
}

#[test]
fn test_fields_method_references_and_stores_are_not_reads() {
    let usr = concat!(
        "from resp import Response\n",
        "\n",
        "def poke():\n",
        "    r = Response()\n",
        "    r.count\n",
        "    cb = r.handle\n",
        "    r.text = 'x'\n",
        "    return cb\n"
    );
    let got = edges(&[("resp.py", RESPONSE), ("use.py", usr)]);
    assert!(
        !got.iter().any(|g| g.starts_with("poke() -references")),
        "{got:?}"
    );
}

#[test]
fn test_augmented_assignment_reads_the_property() {
    let usr = concat!(
        "from resp import Response\n",
        "\n",
        "def extend():\n",
        "    r = Response()\n",
        "    r.text += 'x'\n"
    );
    let got = edges(&[("resp.py", RESPONSE), ("use.py", usr)]);
    assert!(
        has(&got, "extend() -references-> Response.text()"),
        "{got:?}"
    );
}

#[test]
fn test_underscored_field_does_not_reach_the_property() {
    let usr = concat!(
        "from resp import Response\n",
        "\n",
        "def raw():\n",
        "    r = Response()\n",
        "    return r._items\n"
    );
    let got = edges(&[("resp.py", RESPONSE), ("use.py", usr)]);
    assert!(
        !got.iter().any(|g| g.starts_with("raw() -references")),
        "{got:?}"
    );
}

#[test]
fn test_property_inherited_from_a_base_in_another_file() {
    let base = concat!(
        "class Base:\n",
        "    @property\n",
        "    def name(self):\n",
        "        return 'b'\n"
    );
    let child = concat!(
        "from base import Base\n",
        "\n",
        "class Child(Base):\n",
        "    def greet(self):\n",
        "        return self.name\n"
    );
    let got = edges(&[("base.py", base), ("child.py", child)]);
    assert!(
        has(&got, "Child.greet() -references-> Base.name()"),
        "{got:?}"
    );
}

/// A property read binds in whichever worker's run holds the reading file.
#[test]
fn test_property_read_does_not_depend_on_the_worker_split() {
    let srcs = [
        (
            "model.py",
            "class Response:\n    @property\n    def status(self): return code()\n\ndef code(): return 200\n",
        ),
        (
            "log.py",
            "from model import Response\n\ndef fmt(response: Response): return response.status\n",
        ),
    ];
    let results: Vec<_> = srcs
        .iter()
        .map(|(p, s)| file_from_bytes(p, s.as_bytes()))
        .collect();
    let files: Vec<String> = srcs.iter().map(|(p, _)| (*p).to_string()).collect();
    let n = |workers| {
        resolve(&results, &files, workers)
            .edges
            .iter()
            .filter(|e| e.relation == Relation::REFERENCES || e.relation == Relation::CALLS)
            .count()
    };
    assert!(n(1) > 1);
    assert_eq!(n(1), n(8));
}
