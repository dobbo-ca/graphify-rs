//! #1007: a construction of a class that writes a constructor is a call of the constructor, and
//! `callers`, `affected` and `chain` on the class name still answer (D-1270).

mod common;

use std::collections::HashSet;

use common::{TempDir, rg_usable, run_in};
use gostd::json::Value;

/// `(source label, target label)` of every `calls` edge, the labels with their file.
fn calls(d: &TempDir) -> HashSet<(String, String)> {
    let json = std::fs::read(d.path().join("graphify-out/graph.json")).unwrap();
    let g: Value = gostd::json::unmarshal(&json).unwrap();
    let label = |id: &str| {
        let n = list(&g, "nodes")
            .iter()
            .find(|n| text(n, "id") == id)
            .unwrap();
        format!("{}:{}", text(n, "source_file"), text(n, "label"))
    };
    (list(&g, "links").iter())
        .filter(|l| text(l, "relation") == "calls")
        .map(|l| (label(text(l, "source")), label(text(l, "target"))))
        .collect()
}

fn text<'a>(o: &'a Value, key: &str) -> &'a str {
    let Value::Object(o) = o else {
        return "";
    };
    match o.get(key) {
        Some(Value::String(s)) => s,
        _ => "",
    }
}

fn list<'a>(o: &'a Value, key: &str) -> &'a [Value] {
    let Value::Object(o) = o else {
        return &[];
    };
    match o.get(key) {
        Some(Value::Array(a)) => a,
        _ => &[],
    }
}

fn run(d: &TempDir, args: &[&str]) -> String {
    let r = run_in(d.path(), args, &[]);
    assert_eq!(r.code, Some(0), "{args:?}: {}{}", r.stdout, r.stderr);
    r.stdout
}

#[track_caller]
fn assert_call(c: &HashSet<(String, String)>, from: &str, to: &str, want: bool) {
    assert_eq!(
        c.contains(&(from.into(), to.into())),
        want,
        "{from} -> {to}: {c:#?}"
    );
}

#[test]
fn a_construction_calls_the_written_constructor() {
    let d = TempDir::new();
    d.write(
        "a.py",
        "def helper():\n    pass\n\nclass A:\n    def __init__(self):\n        helper()\n\n\
         class B:\n    pass\n\nclass C(A):\n    def __init__(self):\n        super().__init__()\n",
    );
    d.write(
        "use.py",
        "from a import A, B\n\ndef use():\n    A()\n    B()\n    A()\n",
    );
    d.write(
        "a.ts",
        "export class T { constructor() {} }\nexport class U {}\n\
         export class S { static constructor() {} }\n",
    );
    d.write(
        "use.ts",
        "import { T, U, S } from './a';\nexport function uses() { new T(); new U(); new S(); }\n",
    );
    d.write(
        "a.php",
        "<?php\nclass P { public function __Construct() {} }\nclass Q {}\n\
         function make() { new P(); new Q(); }\n",
    );
    d.write(
        "a.rb",
        "class R\n  def initialize\n  end\n  def go\n  end\nend\nclass V\nend\n\
         class W\n  def self.initialize\n  end\nend\n\
         def build\n  R.new\n  V.new\n  W.new\nend\ndef typed\n  R.new.go\nend\n",
    );
    d.write(".graphifyrc", "language.inc = php\n");
    d.write(
        "b.inc",
        "<?php\nclass I { public function __construct() {} }\nfunction inc() { new I(); }\n",
    );
    run(&d, &["build", "."]);
    let c = calls(&d);
    let init = "a.py:A.__init__()";
    assert_call(&c, "use.py:use()", init, true);
    assert_call(&c, "use.py:use()", "a.py:A", false);
    assert_call(&c, "use.py:use()", "a.py:B", true);
    assert_call(&c, "a.py:C.__init__()", init, true);
    assert_call(&c, "use.ts:uses()", "a.ts:T.constructor()", true);
    assert_call(&c, "use.ts:uses()", "a.ts:U", true);
    assert_call(&c, "use.ts:uses()", "a.ts:S", true);
    assert_call(&c, "a.php:make()", "a.php:P.__Construct()", true);
    assert_call(&c, "a.php:make()", "a.php:Q", true);
    assert_call(&c, "a.rb:build()", "a.rb:R.initialize()", true);
    assert_call(&c, "a.rb:build()", "a.rb:V", true);
    assert_call(&c, "a.rb:build()", "a.rb:W", true);
    // #1049 types the receiver of `R.new.go`.
    assert_call(&c, "a.rb:typed()", "a.rb:R.initialize()", true);
    assert_call(&c, "a.rb:typed()", "a.rb:R.go()", true);
    assert_call(&c, "b.inc:inc()", "b.inc:I.__construct()", true);

    // Both lines of the two constructions, and the subclass, under the class name.
    let out = run(&d, &["callers", "A"]);
    for at in ["use.py:4", "use.py:6", "a.py:13"] {
        assert!(out.contains(at), "{out}");
    }
    assert!(run(&d, &["callers", "I"]).contains("b.inc:3"));
    let out = run(&d, &["affected", "A"]);
    assert!(out.contains("use()"), "{out}");
    assert!(run(&d, &["chain", "use", "A"]).contains("use.py:4"));
    assert!(run(&d, &["chain", "use", "helper"]).contains("A.__init__()"));
}

#[test]
fn a_constructor_that_builds_its_own_class_stays_on_the_class() {
    let d = TempDir::new();
    d.write("a.py", "class A:\n    def __init__(self):\n        A()\n");
    run(&d, &["build", "."]);
    assert_call(&calls(&d), "a.py:A.__init__()", "a.py:A", true);
}

#[test]
fn an_update_of_the_caller_alone_gives_the_same_edges() {
    let d = TempDir::new();
    d.write("a.py", "class A:\n    def __init__(self):\n        pass\n");
    d.write("use.py", "from a import A\n\ndef use():\n    A()\n");
    run(&d, &["build", "."]);
    d.write(
        "use.py",
        "from a import A\n\ndef use():\n    A()\n    return 1\n",
    );
    run(&d, &["update", "."]);
    let c = calls(&d);
    assert_call(&c, "use.py:use()", "a.py:A.__init__()", true);
    assert_call(&c, "use.py:use()", "a.py:A", false);
}

/// The class depends on a base: the callers of its constructor stay under the base.
#[test]
fn affected_of_a_base_reaches_the_constructions_of_a_subclass() {
    let d = TempDir::new();
    d.write(
        "a.py",
        "class Base:\n    pass\n\nclass A(Base):\n    def __init__(self):\n        pass\n\n\
         def use():\n    A()\n",
    );
    run(&d, &["build", "."]);
    let out = run(&d, &["affected", "Base"]);
    assert!(out.contains("use()"), "{out}");
}

/// The queries that read one node: the calls of the constructor are calls of the class.
#[test]
fn explain_ask_and_the_rg_check_count_the_calls_of_the_constructor() {
    let d = TempDir::new();
    let repo = "class Repo:\n    def __init__(self):\n        pass\n";
    d.write("a.py", repo);
    d.write("b.py", repo);
    d.write("use_a.py", "from a import Repo\n\ndef ua():\n    Repo()\n");
    d.write("use_b.py", "from b import Repo\n\ndef ub():\n    Repo()\n");
    d.write(
        "c.py",
        "class Only:\n    def __init__(self):\n        pass\n",
    );
    d.write("use_c.py", "from c import Only\n\ndef uc():\n    Only()\n");
    run(&d, &["build", "."]);

    let out = run(&d, &["explain", "Only"]);
    assert!(out.contains("uc()"), "{out}");
    for args in [
        &["ask", "Only", "--context", "call"][..],
        &["ask", "who calls Only"],
    ] {
        let out = run(&d, args);
        assert!(out.contains("EDGE uc() --calls"), "{args:?}: {out}");
    }
    // The other `Repo` is no missed call of this one.
    if rg_usable("explain_ask_and_the_rg_check_count_the_calls_of_the_constructor") {
        let out = run(&d, &["callers", "a.py:Repo"]);
        assert!(
            out.contains("use_a.py:4") && out.contains("rg agrees"),
            "{out}"
        );
    }
}
