//! `build --exclude`, `--no-gitignore` and `--out`, and the `language.<ext>=` lines of
//! `.graphifyrc`, as upstream 0.9.133 (#915, D-664).

mod common;

use common::{TempDir, git, ok_in, read, run_in, s};

const SAVED: &str = "graphify-out/.graphify_build.json";

fn graph(d: &TempDir) -> String {
    read(&d.join("graphify-out/graph.json"))
}

/// A tree whose `gen/` git ignores.
fn tree() -> TempDir {
    let d = TempDir::new();
    git(d.path(), &["init", "-q"]);
    d.write(".gitignore", "gen/\ngraphify-out/\n");
    d.write("a.py", "def alpha(): pass\n");
    d.write("gen/g.py", "def made(): pass\n");
    d.write("plugins/v.py", "def vend(): pass\n");
    d
}

#[test]
fn update_keeps_the_scope_of_build() {
    let d = tree();
    d.write(SAVED, r#"{"code_only":true}"#);
    ok_in(
        d.path(),
        &["build", ".", "--exclude=plugins/", "--no-gitignore"],
        &[],
    );
    let has = |name: &str| graph(&d).contains(&format!("\"{name}()\""));
    assert!(has("alpha") && has("made") && !has("vend"));
    d.write("plugins/w.py", "def vend(): pass\n");
    d.write("gen/h.py", "def later(): pass\n");
    ok_in(d.path(), &["update", "."], &[]);
    assert!(has("made") && has("later") && !has("vend"));
    // A new list replaces the saved one; what is not given stays, another program's key too.
    ok_in(
        d.path(),
        &["build", ".", "--force", "--exclude", "gen/h.py"],
        &[],
    );
    assert!(has("made") && !has("later") && has("vend"));
    let saved = read(&d.join(SAVED));
    for want in [
        r#""code_only":true"#,
        r#""gitignore":false"#,
        r#"["gen/h.py"]"#,
    ] {
        assert!(saved.contains(want), "{saved}");
    }
}

/// The file can be repository content.
#[test]
fn a_linked_scope_file_is_replaced_and_a_bad_one_ignored() {
    let d = tree();
    let victim = d.write("victim.txt", "{\"auth\":\"token\"}");
    std::fs::create_dir(d.join("graphify-out")).unwrap();
    std::os::unix::fs::symlink(&victim, d.join(SAVED)).unwrap();
    ok_in(d.path(), &["build", ".", "--exclude", "plugins/"], &[]);
    assert_eq!(read(&victim), "{\"auth\":\"token\"}");
    // Nor is it read: its keys are not the project's.
    assert!(!read(&d.join(SAVED)).contains("token"));
    assert!(!graph(&d).contains("vend()"));
    d.write(SAVED, "[1");
    ok_in(d.path(), &["update", "."], &[]);
    assert!(graph(&d).contains("vend()"));
}

#[test]
fn a_scope_flag_without_a_value_builds_nothing() {
    let d = tree();
    for flag in ["--exclude", "--out", "--output="] {
        let r = run_in(d.path(), &["build", ".", flag], &[]);
        assert_ne!(r.code, Some(0));
        assert!(r.stderr.contains("requires a value"), "{}", r.stderr);
    }
    assert!(!d.join("graphify-out").exists());
}

#[test]
fn out_puts_the_output_elsewhere() {
    let d = TempDir::new();
    d.write("src/a.py", "def alpha(): pass\n");
    d.write("b.py", "def beta(): pass\n");
    let r = ok_in(d.path(), &["build", "src", "--out", "."], &[]);
    assert!(!d.join("src/graphify-out").exists(), "{}", r.stdout);
    let built = graph(&d);
    assert!(built.contains("alpha()"));
    // The tree around the output is another one.
    let r = run_in(d.path(), &["update", "."], &[]);
    assert_ne!(r.code, Some(0));
    assert!(r.stderr.contains("build --out"), "{}", r.stderr);
    assert_eq!(graph(&d), built);
    let out = d.join("graphify-out");
    d.write("src/c.py", "def gamma(): pass\n");
    ok_in(d.path(), &["update", "src"], &[("GRAPHIFY_OUT", s(&out))]);
    assert!(graph(&d).contains("gamma()"));
}

#[test]
fn out_does_not_follow_a_link_out_of_its_directory() {
    let (d, victim) = (TempDir::new(), TempDir::new());
    d.write("src/a.py", "def alpha(): pass\n");
    std::os::unix::fs::symlink(victim.path(), d.join("graphify-out")).unwrap();
    let r = run_in(d.path(), &["build", "src", "--out", "."], &[]);
    assert_ne!(r.code, Some(0));
    assert!(r.stderr.contains("is a link that leaves"), "{}", r.stderr);
    assert!(!victim.join("graph.json").exists());
}

/// A link that stays in the directory can lead to one that does not.
#[test]
fn out_does_not_follow_a_link_to_a_link() {
    use std::os::unix::fs::symlink;
    let (d, victim) = (TempDir::new(), TempDir::new());
    d.write("src/a.py", "def alpha(): pass\n");
    d.write("real/graph.json", "{}");
    symlink("real", d.join("graphify-out")).unwrap();
    // A loop is no reason to refuse.
    symlink(".", d.join("real/loop")).unwrap();
    ok_in(d.path(), &["build", "src", "--out", "."], &[]);
    let kept = victim.write("kept", "PRECIOUS=1");
    symlink(&kept, d.join("real/.graphify_semantic.json")).unwrap();
    let r = run_in(d.path(), &["build", "src", "--out", "."], &[]);
    assert_ne!(r.code, Some(0));
    assert!(r.stderr.contains("is a link that leaves"), "{}", r.stderr);
}

#[test]
fn out_does_not_follow_a_link_above_the_output() {
    let (d, victim) = (TempDir::new(), TempDir::new());
    d.write("src/a.py", "def alpha(): pass\n");
    std::os::unix::fs::symlink(victim.path(), d.join("build")).unwrap();
    let env = [("GRAPHIFY_OUT", "build/graph")];
    let r = run_in(d.path(), &["build", "src", "--out", "."], &env);
    assert_ne!(r.code, Some(0));
    assert!(r.stderr.contains("is a link that leaves"), "{}", r.stderr);
    assert!(!victim.join("graph").exists());
    // What the user names is no such link.
    let env = [("GRAPHIFY_OUT", "../out")];
    ok_in(&d.join("src"), &["build", ".", "--out", "."], &env);
    assert!(d.join("out/graph.json").exists());
}

/// The graph is that of the same tree with the usual extension.
#[test]
fn a_declared_language_reads_as_its_extension() {
    let php = |ext: &str, rc: &str| {
        let d = TempDir::new();
        d.write(".graphifyrc", rc);
        let lib = "<?php\nfunction helper() { return 1; }\n";
        d.write(&format!("lib{ext}"), lib);
        let main = "<?php\nfunction run() { return helper(); }\n";
        d.write(&format!("main{ext}"), main);
        let r = ok_in(d.path(), &["build", "."], &[]);
        let shown = ok_in(d.path(), &["explain", "helper()"], &[]).stdout;
        (
            shown.replace(ext, "").replace(&ext.replace('.', "_"), ""),
            r.stderr,
        )
    };
    let (want, _) = php(".php", "");
    let (got, stderr) = php(".inc", "language.INC = PHP\n");
    assert!(want.contains("<- calls"), "{want}");
    assert_eq!(got, want);
    assert!(
        stderr.contains("language overrides (.graphifyrc): .inc -> .php"),
        "{stderr}"
    );
}

/// An import of a file with a declared extension resolves.
#[test]
fn a_declared_language_resolves_imports() {
    let d = TempDir::new();
    d.write(".graphifyrc", "language.pyx=python\nlanguage.tpl=.ts\n");
    d.write("fast.pyx", "def speed(): pass\n");
    d.write("app.py", "from fast import speed\ndef go(): speed()\n");
    d.write("view.tpl", "export function draw() {}\n");
    d.write(
        "main.ts",
        "import { draw } from './view';\nexport function m() { draw(); }\n",
    );
    ok_in(d.path(), &["build", "."], &[]);
    for name in ["speed()", "draw()"] {
        let r = ok_in(d.path(), &["explain", name], &[]);
        assert!(r.stdout.contains("<- calls"), "{name}: {}", r.stdout);
    }
}

/// #977: a dotfile with a declared language keeps that language's imports; an absolute
/// `source` in one declared as a shell script stays outside the tree (D-107).
#[test]
fn a_declared_dotfile_keeps_its_imports() {
    use gostd::json::Value;
    let d = TempDir::new();
    d.write(
        ".graphifyrc",
        "language.pythonrc=python\nlanguage.zshrc=bash\n",
    );
    d.write("p/.pythonrc", "from helpers import greet\n");
    d.write("p/helpers.py", "def greet(): pass\n");
    d.write("z/.zshrc", "source /lib/x.sh\n");
    d.write("lib/x.sh", "a() { :; }\n");
    ok_in(d.path(), &["build", "."], &[]);
    let v: Value = gostd::json::unmarshal(graph(&d).as_bytes()).expect("JSON");
    let Value::Object(g) = &v else {
        panic!("{v:?}")
    };
    let list = |key: &str| match g.get(key) {
        Some(Value::Array(a)) => a,
        other => panic!("{key}: {other:?}"),
    };
    let text = |v: &Value, key: &str| match v {
        Value::Object(o) => match o.get(key) {
            Some(Value::String(s)) => s.clone(),
            _ => String::new(),
        },
        _ => String::new(),
    };
    let file = |id: &str| {
        let n = list("nodes").iter().find(|n| text(n, "id") == id);
        n.map_or_else(String::new, |n| text(n, "source_file"))
    };
    let imports: Vec<(String, String)> = (list("links").iter())
        .filter(|l| text(l, "relation") == "imports_from")
        .map(|l| (file(&text(l, "source")), file(&text(l, "target"))))
        .collect();
    let has = |a: &str, b: &str| imports.iter().any(|(s, t)| s == a && t == b);
    assert!(has("p/.pythonrc", "p/helpers.py"), "{imports:?}");
    assert!(!has("z/.zshrc", "lib/x.sh"), "{imports:?}");
}

#[test]
fn a_changed_language_reads_the_files_again() {
    let d = TempDir::new();
    d.write("a.py", "def alpha(): pass\n");
    d.write("b.inc", "<?php\nfunction helper() {}\n");
    ok_in(d.path(), &["build", "."], &[]);
    assert!(!graph(&d).contains("helper()"));
    d.write(".graphifyrc", "language.inc=php\n");
    ok_in(d.path(), &["update", "."], &[]);
    assert!(graph(&d).contains("helper()"));
    d.write(".graphifyrc", "language.inc=python\n");
    ok_in(d.path(), &["update", ".", "--force"], &[]);
    assert!(!graph(&d).contains("helper()"));
}

/// One warning, and the build goes on without any of the lines.
#[test]
fn a_bad_or_foreign_graphifyrc_is_ignored() {
    let d = TempDir::new();
    d.write("b.inc", "<?php\nfunction helper() {}\n");
    d.write("a.py", "def alpha(): pass\n");
    d.write(".graphifyrc", "language.inc=php\nlanguage.x=klingon\n");
    let r = ok_in(d.path(), &["build", "."], &[]);
    let warning = "warning: ignoring .graphifyrc";
    assert_eq!(r.stderr.matches(warning).count(), 1, "{}", r.stderr);
    assert!(r.stderr.contains("line 2"), "{}", r.stderr);
    assert!(!graph(&d).contains("helper()"));

    let other = TempDir::new();
    let rc = other.write("rc", "language.inc=php\nlanguage.x=secret\n");
    std::fs::remove_file(d.join(".graphifyrc")).unwrap();
    std::os::unix::fs::symlink(rc, d.join(".graphifyrc")).unwrap();
    let r = ok_in(d.path(), &["build", "."], &[]);
    assert!(r.stderr.contains(warning), "{}", r.stderr);
    assert!(!r.stderr.contains("secret"), "{}", r.stderr);
    assert!(!graph(&d).contains("helper()"));
    // The commands that read other keys of it.
    other.write("rc", "secret\n");
    for args in [["ask", "alpha"], ["def", "alpha"], ["export", "html"]] {
        let r = ok_in(d.path(), &args, &[]);
        assert!(r.stderr.contains("leaves the project"), "{}", r.stderr);
        assert!(!r.stderr.contains("secret"), "{}", r.stderr);
    }
}

/// The links of a build of `files`, without the extensions in the ids.
fn links(files: &[(&str, &str)], native: &str, declared: Option<&str>) -> Vec<String> {
    let d = TempDir::new();
    let ext = declared.unwrap_or(native);
    if declared.is_some() {
        d.write(".graphifyrc", &format!("language.{ext}=.{native}\n"));
    }
    for (f, text) in files {
        d.write(&format!("{f}.{ext}"), text);
    }
    ok_in(d.path(), &["build", ".", "--no-cluster"], &[]);
    let v: gostd::json::Value = gostd::json::unmarshal(graph(&d).as_bytes()).unwrap();
    let gostd::json::Value::Object(ref g) = v else {
        panic!("no object")
    };
    let gostd::json::Value::Array(ref all) = g["links"] else {
        panic!("no links")
    };
    let mut out: Vec<String> = (all.iter())
        .map(|l| gostd::json::marshal(l).unwrap())
        .map(|l| String::from_utf8(l).unwrap())
        .map(|l| {
            l.replace(&format!(".{ext}"), "")
                .replace(&format!("_{ext}"), "")
        })
        .collect();
    out.sort();
    out
}

/// Every edge, its ends and its `context` are those of the same files with the usual extension.
#[test]
fn a_declared_extension_changes_no_edge() {
    let rust: &[(&str, &str)] = &[
        (
            "src/main",
            "mod helper;\nmod deep;\nuse crate::helper::speed;\nfn main() { speed(); deep::low::dig(); }\n",
        ),
        ("src/helper", "pub struct T;\npub fn speed() {}\n"),
        (
            "src/deep/mod",
            "pub mod low;\nuse super::helper::T;\npub fn f(t: T) {}\n",
        ),
        (
            "src/deep/low",
            "use crate::helper;\npub fn dig() { helper::speed(); }\n",
        ),
    ];
    let lua: &[(&str, &str)] = &[
        ("util", "local M = {}\nfunction M.go() end\nreturn M\n"),
        ("pkg/init", "local M = {}\nfunction M.run() end\nreturn M\n"),
        (
            "app/main",
            "local u = require \"util\"\nlocal p = require(\"pkg\")\nfunction start() u.go() p.run() end\n",
        ),
    ];
    let ruby: &[(&str, &str)] = &[
        ("util", "module Loud\n  def shout; end\nend\n"),
        (
            "main",
            "require_relative 'util'\nclass A\n  include Loud\n  def go; shout; end\nend\n",
        ),
    ];
    let python: &[(&str, &str)] = &[
        ("p/__init__", "from .m import f\nfrom . import m\n"),
        ("p/m", "def f(): pass\n"),
    ];
    let swift: &[(&str, &str)] = &[(
        "a",
        "class B {}\nclass A {\n  init(\n    b: B,\n    n: Int\n  ) {}\n}\n",
    )];
    let csharp: &[(&str, &str)] = &[("a", "class B {}\nclass A { public B Item { get; set; } }\n")];
    let using: &[(&str, &str)] = &[
        ("a", "namespace App { public class Foo {} }\n"),
        ("b", "using App;\nusing F = App.Foo;\nclass U : F {}\n"),
    ];
    for (files, native, ext, want) in [
        (rust, "rs", "rsx", "imports_from"),
        (lua, "lua", "wlua", "imports"),
        (ruby, "rb", "rbz", "mixin"),
        (python, "py", "pyx", "\"export\""),
        (swift, "swift", "swft", "parameter_type"),
        (csharp, "cs", "csz", "\"field\""),
        (using, "cs", "csz", "\"target\":\"csharp_namespace_"),
    ] {
        let expected = links(files, native, None);
        assert!(expected.iter().any(|l| l.contains(want)), "{expected:#?}");
        assert_eq!(links(files, native, Some(ext)), expected, "{ext}");
    }
}

#[test]
fn a_section_of_a_declared_markdown_file() {
    let d = TempDir::new();
    d.write(".graphifyrc", "language.mdz=markdown\n");
    d.write("a.mdz", "# Top\n\n## Sub\n\nthe text\n");
    ok_in(d.path(), &["build", "."], &[]);
    let r = ok_in(d.path(), &["section", "Sub"], &[]);
    assert!(r.stdout.contains("the text"), "{}", r.stdout);
}
