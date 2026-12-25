//! graphify-go `internal/extract/bash_test.go`.

use std::collections::{BTreeMap, BTreeSet};

use crate::extract::{file, kinds, resolve};
use crate::model::Extraction;
use crate::testutil::testdata;

/// Go `File` on each file of `testdata/extract/<proj>`, then `Resolve` (GOMAXPROCS workers).
fn extract_proj(proj: &str, files: &[&str]) -> Extraction {
    kinds::register_kinds();
    let root = testdata().join("extract").join(proj);
    let results: Vec<_> = files
        .iter()
        .map(|f| file(&root, f).unwrap_or_else(|e| panic!("File({f}): {e}")))
        .collect();
    let files: Vec<String> = files.iter().map(|f| f.to_string()).collect();
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    resolve(&results, &files, workers)
}

#[test]
fn test_extract_bash() {
    let ext = extract_proj("bashproj", &["util/math.sh", "app/main.sh"]);

    let labels: BTreeSet<&str> = ext.nodes.iter().map(|n| n.label.as_str()).collect();
    let id2label: BTreeMap<&str, &str> = ext
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    for want in ["math.sh", "main.sh", "add()", "double()", "boot()"] {
        assert!(labels.contains(want), "missing node label {want:?}");
    }

    let has = |src: &str, rel: &str, tgt: &str| {
        ext.edges.iter().any(|e| {
            e.relation.as_str() == rel
                && id2label.get(e.source.as_str()) == Some(&src)
                && id2label.get(e.target.as_str()) == Some(&tgt)
        })
    };

    // File defines its function (#340).
    assert!(
        has("math.sh", "defines", "add()"),
        "expected math.sh --defines--> add()"
    );
    // Same-file call: double -> add.
    assert!(
        has("double()", "calls", "add()"),
        "expected double --calls--> add"
    );
    // Cross-file call: boot (app/main.sh) -> add (util/math.sh), unique global.
    assert!(
        has("boot()", "calls", "add()"),
        "expected cross-file boot --calls--> add"
    );

    // `source "../util/math.sh"` resolves to a corpus file (imports_from).
    assert!(
        has("main.sh", "imports_from", "math.sh"),
        "expected main.sh --imports_from--> math.sh"
    );

    // `. /etc/profile` is an unresolved (external) include.
    let imports = ext
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "imports")
        .count();
    assert!(
        imports > 0,
        "no external import edges (expected /etc/profile)"
    );
}

/// Every distinct bash `(rel, src)` of `bash_scriptinvocation.rs` (the `write_script` bodies, with
/// `INVOCATION_CMDS` and `RUNNER_CASES` expanded), verbatim. The python, js and php sources are
/// left out: their extractors are stubs.
const SMOKE_SRCS: &[(&str, &str)] = &[
    ("helpers.sh", "#!/bin/bash\necho helper\n"),
    ("deploy.sh", "#!/bin/bash\n./helpers.sh\n"),
    ("deploy.sh", "#!/bin/bash\nbash ./helpers.sh\n"),
    (
        "deploy.sh",
        "#!/bin/bash\ndeploy() { bash ./helpers.sh; }\n",
    ),
    (
        "deploy.sh",
        "#!/bin/bash\nbash() { echo custom; }\nbash ./helpers.sh\n",
    ),
    ("deploy.sh", "#!/bin/bash\nbash \"./$SCRIPT.sh\"\n"),
    ("deploy.sh", "#!/bin/bash\n./missing.sh\n"),
    ("run.sh", "#!/bin/bash\npython3 build.py\n"),
    ("run.sh", "#!/bin/bash\nnode build.js\n"),
    ("run.sh", "#!/bin/bash\npython3 -u build.py\n"),
    ("run.sh", "#!/bin/bash\n\"$PY\" build.py\n"),
    ("run.sh", "#!/bin/bash\npython3 \"$X\"\n"),
    ("b1.sh", "#!/bin/bash\npython3 -m app.main\n"),
    ("deploy.sh", "#!/bin/bash\n"),
    ("ci.sh", "#!/bin/bash\nsh -e ./deploy.sh\n"),
    ("ci2.sh", "#!/bin/bash\nbash -e deploy.sh\n"),
    ("e1.sh", "#!/bin/bash\nphp -e s.php\n"),
];

/// smoke; the real checks are the ihc.18-ignored tests
///
/// Runs the extractor, without `resolve`, on the `bashproj` files and every inline bash script of
/// the resolve-dependent tests. Go's `TestExtractBash` asserts no node count, so none is asserted
/// here.
#[test]
fn smoke_extract_bash_sources() {
    kinds::register_kinds();
    let root = testdata().join("extract").join("bashproj");
    // extract_bash directly: file/file_from_bytes first run the MCP-config check, a stub until
    // graphify-rs-ihc.17. `None` is Go's parse-budget recover.
    for f in ["util/math.sh", "app/main.sh"] {
        let src = std::fs::read(root.join(f)).unwrap_or_else(|e| panic!("read {f}: {e}"));
        assert!(
            crate::extract::bash::extract_bash(f, &src).is_some(),
            "bashproj/{f}: parse over budget"
        );
    }
    for (i, (rel, src)) in SMOKE_SRCS.iter().enumerate() {
        assert!(
            crate::extract::bash::extract_bash(rel, src.as_bytes()).is_some(),
            "inline source #{i} ({rel}): parse over budget"
        );
    }
}

// #926: a command names a function of another script only where one of them sources the other or
// one script sources both.
#[test]
fn test_bash_a_command_binds_only_to_a_function_in_reach() {
    let git = ("b.sh", "git() { :; }\nlog() { :; }\n");
    let calls = |files: &[(&str, &str)]| {
        let (_, edges) = crate::extract::tests::util::resolve_src(files);
        let calls = edges.into_iter().filter(|e| e[1] == "calls");
        calls
            .map(|e| format!("{} {}", e[0], e[2]))
            .collect::<Vec<_>>()
    };
    let get = "get() { git status; log x; }\n";
    let sourced = format!("source ./b.sh\n{get}");
    let through = format!("source ./c.sh\n{get}");
    let both = ["a.sh:get() b.sh:git()", "a.sh:get() b.sh:log()"];
    assert_eq!(calls(&[("a.sh", get), git]), [""; 0]);
    assert_eq!(calls(&[("a.sh", &sourced), git]), both);
    assert_eq!(
        calls(&[("a.sh", &through), git, ("c.sh", "source ./b.sh\n")]),
        both
    );
    assert_eq!(
        calls(&[
            ("a.sh", get),
            git,
            ("c.sh", "source ./b.sh\nsource ./a.sh\n"),
            ("d.sh", "log() { :; }\n"),
        ]),
        both
    );
    // The script that sources the caller defines the function itself.
    assert_eq!(
        calls(&[("a.sh", get), ("c.sh", "log() { :; }\nsource ./a.sh\n")]),
        ["a.sh:get() c.sh:log()"]
    );
    // A path that is not known still names its file.
    for by in [
        "LIB=/opt\n. \"$LIB/b.sh\"\n",
        "source /opt/b.sh\n",
        "lib=\"${LIB}/b.sh\"\nsource \"${lib}\"\n",
    ] {
        let a = format!("{by}{get}");
        assert_eq!(calls(&[("a.sh", &a), ("lib/b.sh", git.1)]).len(), 2, "{by}");
        let twice = [("a.sh", a.as_str()), ("lib/b.sh", git.1), ("b.sh", "")];
        assert_eq!(calls(&twice), [""; 0], "{by}");
    }
    // Two sourced scripts define it: which one stays is not known.
    let two = format!("source ./d.sh\n{sourced}");
    assert_eq!(
        calls(&[("a.sh", &two), git, ("d.sh", "log() { :; }\n")]),
        ["a.sh:get() b.sh:git()"]
    );
}

// #926: a Bats `load`, a glob, a list of names and a loader function source what they name.
#[test]
fn test_bash_sources_through_load_a_loop_and_a_loader() {
    let calls = |script: &str, more: &[(&str, &str)]| {
        let script = format!("{script}\nmain() {{ api_get; log_it; }}\n");
        let mut files = vec![
            ("t/run.sh", script.as_str()),
            ("t/lib/api.sh", "api_get() { log_it; }\n"),
            ("t/lib/log.sh", "log_it() { :; }\n"),
        ];
        files.extend(more);
        let (_, edges) = crate::extract::tests::util::resolve_src(&files);
        let calls = edges.into_iter().filter(|e| e[1] == "calls");
        let mut calls: Vec<_> = calls.map(|e| format!("{} {}", e[0], e[2])).collect();
        calls.sort();
        calls
    };
    let all = [
        "t/lib/api.sh:api_get() t/lib/log.sh:log_it()",
        "t/run.sh:main() t/lib/api.sh:api_get()",
        "t/run.sh:main() t/lib/log.sh:log_it()",
    ];
    let other = [("u/lib/api.sh", "api_get() { :; }\n")];
    for by in [
        "for f in \"$DIR\"/lib/*.sh; do [ -r \"$f\" ] && . \"$f\"; done",
        "for f in ./lib/*.sh; do . $f; done",
        "LIB=\"$ROOT/lib\"\nfor f in \"${LIB}\"/*; do source \"${f}\"; done",
        "LIB=/opt/lib\nfor x in api log; do source \"$LIB/$x.sh\"; done",
        "load_lib() { . \"$LIB/$1.sh\"; }\nload_lib api\nload_lib \"log\"",
        "load_lib() { . \"$1/$2.sh\"; }\nload_lib lib api\nload_lib lib log",
    ] {
        assert_eq!(calls(by, &[]), all, "{by}");
        // Which of two such directories is meant is not known.
        let got = calls(by, &other);
        assert!(
            !got.iter().any(|c| c.ends_with("api_get()")),
            "{by} {got:?}"
        );
    }
    assert_eq!(calls("", &[]), [""; 0]);
    // The directory of the script itself is known.
    let by =
        "D=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\nfor f in \"$D\"/lib/*.sh; do . \"$f\"; done";
    assert_eq!(calls(by, &other), all);
    // As it is with a longer path.
    let by = ". \"${R?}/t/lib/log.sh\"\n. \"$R/t/lib/api.sh\"";
    assert_eq!(calls(by, &other), all);
    // One of the files, and which is not known: it sees what the script sources, no more.
    let by = ". $R/t/lib/log.sh\n. \"$R/themes/$T/$T.theme.sh\"";
    let themes = [
        ("themes/a/a.theme.sh", "git() { :; }\na() { log_it; }\n"),
        ("themes/b/b.theme.sh", "b() { git; log_it; }\n"),
    ];
    assert_eq!(
        calls(by, &themes),
        [
            all[2],
            "themes/a/a.theme.sh:a() t/lib/log.sh:log_it()",
            "themes/b/b.theme.sh:b() t/lib/log.sh:log_it()",
        ]
    );
    // Bats adds `.bash` to a name.
    let (_, edges) = crate::extract::tests::util::resolve_src(&[
        (
            "test/setup_suite.bash",
            "load helper\nload lib/log.bash\nsetup_suite() { check_ifs; log_it; }\n",
        ),
        ("test/helper.bash", "check_ifs() { :; }\n"),
        ("test/lib/log.bash", "log_it() { :; }\n"),
        ("helper.bash", "check_ifs() { :; }\n"),
    ]);
    let found = |to: &str| edges.iter().any(|e| e[1] == "calls" && e[2] == to);
    assert!(found("test/helper.bash:check_ifs()"), "{edges:?}");
    assert!(found("test/lib/log.bash:log_it()"), "{edges:?}");
    assert!(
        !edges.iter().any(|e| e[1].starts_with("imports")),
        "{edges:?}"
    );
}
