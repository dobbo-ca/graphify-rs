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
    let victim = d.write("victim.txt", "keep");
    std::fs::create_dir(d.join("graphify-out")).unwrap();
    std::os::unix::fs::symlink(&victim, d.join(SAVED)).unwrap();
    ok_in(d.path(), &["build", ".", "--exclude", "plugins/"], &[]);
    assert_eq!(read(&victim), "keep");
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
}
