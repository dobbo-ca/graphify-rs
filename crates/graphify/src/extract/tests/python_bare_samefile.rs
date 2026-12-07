//! graphify-rs-0gc.38 (D-129), upstream f3e5022 (#4933): a bare Python call in a method names the
//! free function of its own file, never one of another file, and never from a class body.

use crate::extract::tests::util::resolve_src;

fn calls(srcs: &[(&str, &str)]) -> Vec<[String; 3]> {
    resolve_src(srcs)
        .1
        .into_iter()
        .filter(|e| e[1] == "calls")
        .collect()
}

fn has(got: &[[String; 3]], s: &str, t: &str) -> bool {
    got.iter().any(|e| e[0] == s && e[2] == t)
}

// d99/pybare2: `helper` is a free function and a method of two classes.
#[test]
fn test_py_bare_call_prefers_same_file_function() {
    let got = calls(&[(
        "a.py",
        concat!(
            "def helper():\n",
            "    return 2\n",
            "\n",
            "class T:\n",
            "    def helper(self):\n",
            "        return helper()\n",
            "\n",
            "class U:\n",
            "    def helper(self):\n",
            "        return 1\n",
            "\n",
            "    def other(self):\n",
            "        return helper()\n",
        ),
    )]);
    assert!(has(&got, "a.py:T.helper()", "a.py:helper()"), "{got:?}");
    assert!(has(&got, "a.py:U.other()", "a.py:helper()"), "{got:?}");
}

// pyb4: the only free function is in another file; no edge to it.
#[test]
fn test_py_bare_call_never_corpus_wide() {
    let got = calls(&[
        (
            "a.py",
            concat!(
                "class T:\n",
                "    def helper(self):\n",
                "        return helper()\n",
            ),
        ),
        ("b.py", "def helper():\n    return 2\n"),
    ]);
    assert!(!has(&got, "a.py:T.helper()", "b.py:helper()"), "{got:?}");
}

// A call in a class body is not a method call. The extractor records no
// class-body call sites, so this guards the extractor, not the resolver.
#[test]
fn test_py_bare_call_skips_class_body() {
    let got = calls(&[(
        "a.py",
        concat!(
            "def helper():\n",
            "    return 2\n",
            "\n",
            "class T:\n",
            "    x = helper()\n",
            "\n",
            "    def helper(self):\n",
            "        return 1\n",
        ),
    )]);
    assert!(got.is_empty(), "{got:?}");
}
