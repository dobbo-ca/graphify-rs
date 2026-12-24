//! #442: a function that calls itself has a `calls` edge to itself where upstream 0.9.126 emits
//! one, and a call on another value that only falls back to the caller's name has none.

use crate::extract::tests::util::resolve_src;

/// The labels of the functions of `src` that call themselves.
fn recursive(path: &str, src: &str) -> Vec<String> {
    let mut found: Vec<String> = resolve_src(&[(path, src)])
        .1
        .into_iter()
        .filter(|[s, r, t]| r == "calls" && s == t)
        .map(|[s, ..]| s.rsplit(':').next().unwrap_or("").to_string())
        .collect();
    found.sort();
    found
}

#[test]
fn self_calls_keep_their_edge() {
    let cases: [(&str, &str, &[&str]); 7] = [
        (
            "a.py",
            "def f(n):\n    return f(n - 1)\nclass K:\n    def m(self):\n        self.m()\n",
            &["K.m()", "f()"],
        ),
        (
            "a.js",
            "function G() { return new G() }\nclass K { m() { this.m() } }\n",
            &["G()", "K.m()"],
        ),
        ("a.c", "int f(int n) { return f(n - 1); }\n", &["f()"]),
        ("K.java", "class K { void m() { m(); } }\n", &["K.m()"]),
        (
            "a.rb",
            "def f(n)\n  f(n - 1)\nend\nclass K\n  def m\n    m()\n  end\n  def t\n    self.t\n  end\nend\n",
            &["K.m()", "K.t()", "f()"],
        ),
        (
            "a.go",
            "package p\nfunc f(n int) int { return f(n - 1) }\n",
            &[],
        ),
        ("a.rs", "fn f(n: u32) -> u32 { f(n - 1) }\n", &[]),
    ];
    for (path, src, want) in cases {
        assert_eq!(recursive(path, src), want, "{path}");
    }
}

#[test]
fn a_call_on_another_value_is_no_recursion() {
    for (path, src) in [
        (
            "a.py",
            "class K:\n    def close(self):\n        self.res.close()\n        items[0].close()\n        super().close()\n        close()\n",
        ),
        (
            "a.js",
            "class K { close() { this.res.close(); super.close(); close() } }\nfunction h(x) { x.h() }\n",
        ),
        (
            "K.java",
            "class K { void close() { res.close(); super.close(); this.res.close(); } }\n",
        ),
        (
            "a.kt",
            "class K { fun close() { res.close()\n super.close() } }\n",
        ),
        (
            "a.php",
            "<?php\nclass K { function close() { $this->res->close(); parent::close(); Other::close(); close(); } }\n",
        ),
        (
            "a.rb",
            "def puts(x)\n  $stderr.puts(x)\nend\ndef log\n  puts 1\nend\nclass K\n  def close\n    @res.close\n    super\n  end\nend\n",
        ),
    ] {
        assert_eq!(recursive(path, src), Vec::<String>::new(), "{path}");
    }
}
