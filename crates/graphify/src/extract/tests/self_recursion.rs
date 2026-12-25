//! #442: a function that calls itself has a `calls` edge to itself where upstream 0.9.126 emits
//! one, and a call on another value that only falls back to the caller's name has none.

use crate::extract::{file_from_bytes, resolve};
use crate::model::Relation;

/// The labels of the functions of `src` that call themselves, by node id: two overloads have one
/// label.
fn recursive(path: &str, src: &str) -> Vec<String> {
    crate::extract::kinds::register_kinds();
    let results = [file_from_bytes(path, src.as_bytes())];
    let ext = resolve(&results, &[path.to_string()], 1);
    let mut found: Vec<String> = ext
        .edges
        .iter()
        .filter(|e| e.relation == Relation::CALLS && e.source == e.target)
        .filter_map(|e| ext.nodes.iter().find(|n| n.id == e.source))
        .map(|n| n.label.to_string())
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

/// Each of these calls looks like the caller's own name and is another function.
#[test]
fn an_untrusted_self_call_is_no_recursion() {
    for (path, src) in [
        (
            "K.cs",
            "class K { K With<T>() where T : new() { return With(new T()); }\n  K With(params object[] f) { return this; } }\n",
        ),
        ("K.cs", "class K { void m(int a) {} void m() { m(1); } }\n"),
        (
            "K.java",
            "class K { void m(int a) { m(\"x\"); } void m(String s) {} }\n",
        ),
        // Functions outside a type: the overloads share a node, the argument count tells them.
        ("a.cs", "void m(int p) { }\nvoid m() { m(1); }\n"),
        (
            "a.cs",
            "int With<T>() where T : new() { return With(new T()); }\n",
        ),
        (
            "a.cpp",
            "class File { int read(int fd) { return ::read(fd); } };\n",
        ),
        (
            "a.php",
            "<?php\nnamespace A;\nfunction json_encode($v) { return \\json_encode($v); }\n",
        ),
        // The parser recovered from an error: the call can be from the next function.
        ("a.c", "int f(int n) { int x = ) ; return f(n); }\n"),
        ("a.py", "def f(n):\n    x = )\n    return f(n)\n"),
    ] {
        assert_eq!(recursive(path, src), Vec::<String>::new(), "{path}: {src}");
    }
}
