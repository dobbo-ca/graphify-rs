//! A name with many definitions goes through an index (#371): the calls and the types bind as they
//! do when it has few.

use std::collections::BTreeSet;

use crate::extract::tests::util::resolve_src;

/// `source -relation-> target` of each edge of the files in `d0` when `n` directories define the
/// same names.
fn edges(n: usize) -> BTreeSet<String> {
    let mut srcs = vec![("go.mod".to_string(), "x.io/m".to_string())];
    for i in 0..n {
        let j = (i + 1) % n;
        srcs.extend([
            (
                format!("d{i}/a.go"),
                format!(
                    "package d{i}\n\nimport \"x.io/m/d{j}\"\n\ntype Conf struct{{ a int }}\n\n\
                     type Svc{i} interface {{\n\tRun{i}()\n}}\n\nfunc (c *Conf) Run() {{ help() }}\n\n\
                     func help() {{}}\n\nfunc (c *Conf) Run{i}() {{}}\n\nfunc Use(c *d{j}.Conf) {{ c.Run() }}\n"
                ),
            ),
            (format!("d{i}/b.php"), "<?php\nfunction go() { work(); }\n".to_string()),
            (format!("d{i}/c.php"), "<?php\nfunction work() { }\n".to_string()),
            (
                format!("d{i}/e.hpp"),
                format!("namespace n{i} {{\nclass K {{ public: void run(); }};\n}}\n"),
            ),
            (
                format!("d{i}/e.cpp"),
                format!(
                    "#include \"e.hpp\"\n#include \"../d{j}/e.hpp\"\nnamespace n{i} {{\n\
                     static void tool() {{ }}\nvoid K::run() {{ tool(); }}\n}}\n"
                ),
            ),
            (
                format!("d{i}/f.cs"),
                format!("namespace N{i} {{ class C {{ void Go() {{ Do(1); }} void Do(int a) {{ }} void Do() {{ }} }} }}\n"),
            ),
            (
                format!("d{i}/J{i}.java"),
                format!(
                    "package d{i};\nimport static d{j}.H{j}.far;\nclass J{i} extends Outside {{\n\
                     void go() {{ far(1); lost(); }}\n\
                     void own() {{ new Maker().make().stop(); }}\n\
                     static class Maker {{ Made make() {{ return null; }} }}\n\
                     static class Made {{ void stop() {{ }} }}\n}}\n\
                     class Other{i} {{ void lost() {{ }} }}\n"
                ),
            ),
            (
                format!("d{i}/H{i}.java"),
                format!("package d{i};\nclass H{i} {{ static int far(int a) {{ return 1; }} }}\n"),
            ),
            (
                format!("src/m{i}.rs"),
                "pub struct S;\nimpl S { pub fn new() -> S { aid(); S } }\nfn aid() {}\nfn mk() { S::new(); }\n"
                    .to_string(),
            ),
        ]);
    }
    let srcs: Vec<_> = srcs.iter().map(|(f, s)| (f.as_str(), s.as_str())).collect();
    (resolve_src(&srcs).1.iter())
        .filter(|e| e[0].starts_with("d0/") || e[0].starts_with("src/m0.rs"))
        .map(|e| e.join(" "))
        .collect()
}

#[test]
fn many_namesakes_bind_as_few_do() {
    let few = edges(3);
    assert_eq!(edges(12), few);
    for want in [
        "d0/a.go:Use() calls d1/a.go:Conf.Run()",
        "d0/a.go:Use() references d1/a.go:Conf",
        "d0/b.php:go() calls d0/c.php:work()",
        "d0/J0.java:J0.go() calls d1/H1.java:H1.far()",
        "d0/J0.java:J0.own() calls d0/J0.java:Made.stop()",
        "src/m0.rs:mk() calls src/m0.rs:S.new()",
        "src/m0.rs:S.new() calls src/m0.rs:aid()",
    ] {
        assert!(few.contains(want), "no {want}: {few:#?}");
    }
}
