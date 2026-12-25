//! D-265 (#559): Python variables, fields and Enum members answer lookups, and never tie with or
//! hide a node that answered before.

#![allow(clippy::disallowed_methods)] // no graphify-go twin

mod common;

use common::{TempDir, run_in};

#[test]
fn values_are_found_and_make_no_tie() {
    let d = TempDir::new();
    d.write(
        "m.py",
        "from enum import Enum\nMAX_RETRIES = 3\nclass Holder:\n    size: int\n    size2 = 0\nclass Mode(Enum):\n    FAST = 1\n",
    );
    // the same names, as functions and a class
    d.write(
        "n.py",
        "def size():\n    return 1\n\ndef use():\n    return size()\n\nclass Conf:\n    pass\n",
    );
    d.write(
        "o.py",
        "from n import size as sz\nsize = 2\nConf = None\nuse_it = 1\n",
    );
    d.write(
        "p.py",
        "from n import size\nclass W:\n    size = size()\n\ndef mode_name():\n    pass\n",
    );
    let run = |args: &[&str]| {
        let r = run_in(d.path(), args, &[]);
        assert_eq!(r.code, Some(0), "{args:?}: {} {}", r.stdout, r.stderr);
        r.stdout
    };
    run(&["build", "."]);

    assert_eq!(run(&["def", "MAX_RETRIES"]), "m.py:2  MAX_RETRIES = 3\n");
    assert_eq!(run(&["def", "Holder.size"]), "m.py:4  size: int\n");
    assert_eq!(run(&["def", "Mode.FAST"]), "m.py:7  FAST = 1\n");
    assert_eq!(run(&["def", "size2"]), "m.py:5  size2 = 0\n");
    assert!(run(&["explain", "Holder.size"]).starts_with("Holder.size  [code]\n  m.py L4"));
    assert!(run(&["explain", "MAX_RETRIES"]).starts_with("MAX_RETRIES  [code]"));

    // `size` is still the function alone, `Conf` the class.
    assert_eq!(run(&["def", "size"]), "n.py:1  def size():\n");
    let out = run(&["callers", "size"]);
    assert!(out.starts_with("n.py:5  use()\n"), "{out}");
    // the call on the line of the field `W.size` is not hidden by it
    assert!(
        out.contains("p.py:3") || out.contains("cross-check skipped"),
        "{out}"
    );
    assert!(run(&["explain", "size"]).starts_with("size()  [code]"));
    assert!(run(&["explain", "Conf"]).starts_with("Conf  [code]\n  n.py"));
    assert!(run(&["explain", "o.py::use_it"]).starts_with("use_it"));
    assert!(run(&["path", "use", "size"]).contains("use() --calls"));
    assert!(run(&["affected", "size"]).contains("use()"));
    assert!(run(&["ask", "size"]).contains("Start: ['size()'"));
    // a prefix still names what it named, though the variable starts with it too
    assert!(run(&["explain", "mode_na"]).starts_with("mode_name()"));
    assert!(run(&["explain", "MODE"]).starts_with("Mode  [code]"));
}

/// `ask` answers from the graph without the values, so a value takes no seed and no line from a
/// node that answered before; it answers from them when nothing else does.
#[test]
fn a_value_moves_no_ask_answer() {
    let d = TempDir::new();
    d.write(
        "layer.py",
        "class Layer:\n    def is_3d(self):\n        return check(self)\n\ndef check(x):\n    return x\n\ndef csrf():\n    pass\n\ndef csrf_exempt():\n    return check(1)\n",
    );
    d.write(
        "values.py",
        "is_3d = object()\nEXEMPT_ROLES = 1\nQUX_RUN_TIMEOUT = 1\nONLY_VALUE = 1\nchecker = 2\n",
    );
    d.write("other.py", "checker = 3\n");
    d.write(
        "j.py",
        "class J:\n    timeout = 1\n    def qux_run(self):\n        pass\n",
    );
    let run = |args: &[&str]| {
        let r = run_in(d.path(), args, &[]);
        assert_eq!(r.code, Some(0), "{args:?}: {} {}", r.stdout, r.stderr);
        r.stdout
    };
    run(&["build", "."]);

    for (args, start) in [
        (&["ask", "is_3d"][..], "Start: ['Layer.is_3d()'] | 5 nodes"),
        (&["ask", "qux_run"], "Start: ['J.qux_run()'] | 3 nodes"),
        (
            &["ask", "how does csrf exempt work"],
            // D-381: `csrf_exempt` leads; the word `csrf` names `csrf()`, as upstream (D-120)
            "Start: ['csrf_exempt()', 'csrf()'] |",
        ),
        // two variables `checker` make no refusal of their own
        (&["ask", "checker layer"], "Start: ['Layer'"),
        (&["ask", "--seed", "J", "x"], "Start: ['J'] | 3 nodes"),
        (&["ask", "ONLY_VALUE"], "Start: ['ONLY_VALUE'] |"),
        (
            &["ask", "--seed", "ONLY_VALUE", "x"],
            "Start: ['ONLY_VALUE'] |",
        ),
    ] {
        let out = run(args);
        assert!(out.contains(start), "{args:?}: {out}");
    }
}
