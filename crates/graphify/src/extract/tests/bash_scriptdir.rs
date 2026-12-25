//! D-145: upstream graphify 0.9.126 `tests/test_extract.py` (#5560, #5561, #5562, #5575, #2596).

use crate::extract::{file, kinds, resolve};
use crate::idutil::make_id;
use crate::model::{Edge, Extraction, Relation};
use crate::testutil::TempDir;

fn resolve_files(root: &TempDir, files: &[&str]) -> Extraction {
    kinds::register_kinds();
    let results: Vec<_> = files
        .iter()
        .map(|f| file(root.path(), f).unwrap_or_else(|e| panic!("File({f}): {e}")))
        .collect();
    let files: Vec<String> = files.iter().map(|f| f.to_string()).collect();
    resolve(&results, &files, 1)
}

fn has(edges: &[Edge], rel: &str, from: &str, to: &str) -> bool {
    edges
        .iter()
        .any(|e| e.relation.as_str() == rel && e.source == from && e.target == to)
}

#[test]
fn test_dirname_invocation_in_own_folder() {
    for cmd in [
        r#""$(dirname "$0")/helpers.sh" --flag"#,
        r#"bash "$(dirname "$0")/helpers.sh" build"#,
        r#""$(dirname "${BASH_SOURCE[0]}")/helpers.sh""#,
        r#"$(dirname "$0")/helpers.sh"#,
    ] {
        let root = TempDir::new();
        root.write("helpers.sh", b"#!/bin/bash\necho helper\n");
        root.write("deploy.sh", format!("#!/bin/bash\n{cmd}\n").as_bytes());
        let ext = resolve_files(&root, &["deploy.sh", "helpers.sh"]);
        let (from, to) = (make_id(&["deploy.sh"]), make_id(&["helpers.sh"]));
        assert!(
            ext.edges
                .iter()
                .any(|e| e.relation == Relation::CALLS && e.source == from && e.target == to),
            "{cmd}: {:?}",
            ext.edges
        );
    }
}

#[test]
fn test_dirname_invocation_with_dotdot_not_followed() {
    let root = TempDir::new();
    root.write("helpers.sh", b"#!/bin/bash\necho helper\n");
    root.write(
        "bin/deploy.sh",
        b"#!/bin/bash\n\"$(dirname \"$0\")/../helpers.sh\"\n",
    );
    let ext = resolve_files(&root, &["bin/deploy.sh", "helpers.sh"]);
    assert!(!ext.edges.iter().any(|e| e.relation == Relation::CALLS));
}

#[test]
fn test_source_via_directory_variable_and_inline_idiom() {
    let root = TempDir::new();
    root.write("lib/x.sh", b"x() { :; }\n");
    root.write("lib/y.sh", b"y() { :; }\n");
    root.write(
        "bin/tool.sh",
        concat!(
            "#!/bin/bash\n",
            "ROOT=\"$(cd \"$(dirname \"${BASH_SOURCE[0]}\")/..\" && pwd)\"\n",
            "source \"${ROOT}/lib/x.sh\"\n",
            ". \"$(cd \"$(dirname \"$0\")/..\" && pwd)/lib/y.sh\"\n",
            "bash \"$ROOT/lib/x.sh\"\n",
        )
        .as_bytes(),
    );
    let ext = resolve_files(&root, &["bin/tool.sh", "lib/x.sh", "lib/y.sh"]);
    let tool = make_id(&["bin/tool.sh"]);
    for f in ["lib/x.sh", "lib/y.sh"] {
        assert!(
            has(&ext.edges, "imports_from", &tool, &make_id(&[f])),
            "{f}: {:?}",
            ext.edges
        );
    }
    assert!(has(&ext.edges, "calls", &tool, &make_id(&["lib/x.sh"])));
}

#[test]
fn test_unknown_or_reassigned_variable_binds_nothing() {
    let root = TempDir::new();
    root.write("lib/x.sh", b"x() { :; }\n");
    // D-238: such a path binds only a file beside the script, and `lib/x.sh` is not beside it.
    root.write(
        "bin/tool.sh",
        b"D=\"$(dirname \"$0\")\"\nD=\"$OTHER\"\nsource \"$D/lib/x.sh\"\nsource \"$NOPE/lib/x.sh\"\n",
    );
    let ext = resolve_files(&root, &["bin/tool.sh", "lib/x.sh"]);
    assert!(!has(
        &ext.edges,
        "imports_from",
        &make_id(&["bin/tool.sh"]),
        &make_id(&["lib/x.sh"])
    ));
}

#[test]
fn test_command_substitution_call_in_argument_and_test() {
    let root = TempDir::new();
    root.write(
        "a.sh",
        concat!(
            "helper() { :; }\n",
            "build() { :; }\n",
            "run() {\n",
            "  echo \"at $(helper)\"\n",
            "  if [ \"$(helper)\" = x ]; then :; fi\n",
            "  $(build)\n",
            "}\n",
        )
        .as_bytes(),
    );
    let ext = resolve_files(&root, &["a.sh"]);
    let run = make_id(&["a.sh", "run"]);
    assert!(
        has(&ext.edges, "calls", &run, &make_id(&["a.sh", "helper"])),
        "{:?}",
        ext.edges
    );
    assert!(!has(
        &ext.edges,
        "calls",
        &run,
        &make_id(&["a.sh", "build"])
    ));
}

#[test]
fn test_unquoted_root_variable_invocation() {
    let root = TempDir::new();
    root.write("helpers.sh", b"echo helper\n");
    root.write(
        "deploy.sh",
        b"ROOT=\"$(dirname \"$0\")\"\n$ROOT/helpers.sh --x\n",
    );
    let ext = resolve_files(&root, &["deploy.sh", "helpers.sh"]);
    assert!(
        has(
            &ext.edges,
            "calls",
            &make_id(&["deploy.sh"]),
            &make_id(&["helpers.sh"])
        ),
        "{:?}",
        ext.edges
    );
}

#[test]
fn test_zero_hop_source_binds_sibling_not_root_file() {
    let root = TempDir::new();
    root.write("lib.sh", b"r() { :; }\n");
    root.write("lib/x.sh", b"r() { :; }\n");
    root.write("bin/lib.sh", b"l() { :; }\n");
    root.write("bin/lib/x.sh", b"l() { :; }\n");
    root.write(
        "bin/tool.sh",
        concat!(
            "source \"$(dirname \"$0\")/lib.sh\"\n",
            "D=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\n",
            "source \"$D/lib/x.sh\"\n",
        )
        .as_bytes(),
    );
    let fs = [
        "bin/tool.sh",
        "bin/lib.sh",
        "bin/lib/x.sh",
        "lib.sh",
        "lib/x.sh",
    ];
    let ext = resolve_files(&root, &fs);
    let tool = make_id(&["bin/tool.sh"]);
    for f in ["bin/lib.sh", "bin/lib/x.sh"] {
        assert!(
            has(&ext.edges, "imports_from", &tool, &make_id(&[f])),
            "{f}: {:?}",
            ext.edges
        );
    }
    for f in ["lib.sh", "lib/x.sh"] {
        assert!(
            !has(&ext.edges, "imports_from", &tool, &make_id(&[f])),
            "{f}"
        );
    }
}

/// D-238 (#335): a bare name is the file beside the script before the root-relative one, and a
/// `$VAR` path is the file beside the script or nothing.
#[test]
fn test_source_binds_the_file_beside_the_script_d238() {
    let root = TempDir::new();
    for f in ["util.sh", "bin/util.sh", "bin/lib/x.sh", "shared/y.sh"] {
        root.write(f, b"f() { :; }\n");
    }
    root.write(
        "bin/run.sh",
        concat!(
            "source util.sh\n",
            "source \"$D/lib/x.sh\"\n",
            "source shared/y.sh\n",
            ". \"$NVM_DIR/nvm.sh\"\n",
            "source \"${D}/../util.sh\"\n",
            "source \"$1\"\n",
        )
        .as_bytes(),
    );
    // A shebang script with no extension follows the same rule, a Lua one does not.
    root.write("bin/go", b"#!/bin/bash\n. util.sh\n");
    root.write(
        "bin/l",
        b"#!/usr/bin/env lua\nlocal c = require(\"cjson\")\n",
    );
    root.write("bin/cjson", b"#!/usr/bin/env python3\n");
    let fs = [
        "bin/run.sh",
        "bin/go",
        "bin/l",
        "bin/cjson",
        "util.sh",
        "bin/util.sh",
        "bin/lib/x.sh",
        "shared/y.sh",
    ];
    let ext = resolve_files(&root, &fs);
    let imported = |from: &str| -> Vec<String> {
        let from = make_id(&[from]);
        let mut to: Vec<String> = ext
            .edges
            .iter()
            .filter(|e| e.source == from && e.relation.as_str().starts_with("imports"))
            .map(|e| e.target.to_string())
            .collect();
        to.sort();
        to
    };
    let mut want = ["bin/util.sh", "bin/lib/x.sh", "shared/y.sh"].map(|f| make_id(&[f]));
    want.sort();
    assert_eq!(imported("bin/run.sh"), want);
    assert_eq!(imported("bin/go"), [make_id(&["bin/util.sh"])]);
    assert_eq!(imported("bin/l"), ["cjson"]);
    assert!(
        !ext.nodes.iter().any(|n| n.label.contains('$')),
        "{:?}",
        ext.nodes
    );
}

/// D-238: a variable the file sets to something not read is no script directory: no guess.
#[test]
fn test_source_of_a_variable_the_file_sets_makes_no_edge_d238() {
    let root = TempDir::new();
    for f in ["lib/common.sh", "scripts/lib/common.sh"] {
        root.write(f, b"common() { :; }\n");
    }
    for set in [
        r#"ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)""#,
        r#"ROOT="$(cd "$(dirname "$0")/.."; pwd)""#,
        r#"ROOT="$(dirname "$0")/..""#,
        r#"export ROOT=..; :"#,
        r#"f() { local ROOT; }"#,
        r#"unset ROOT"#,
        r#"for ROOT in a b; do :; done"#,
        r#": ${ROOT:="$HOME/x"}"#,
        r#"echo "${ROOT:-/opt}""#,
        r#"ROOT="$(dirname "$(dirname "$0")")""#,
        r#"ROOT="$(cd "$(dirname "$0")" && cd .. && pwd)""#,
        r#"D="$(dirname "$0")"; ROOT="$D/..""#,
        r#"ROOT=$(pwd)"#,
        r#"ROOT="$(cd "$(dirname "$0")" && git rev-parse --show-toplevel)""#,
        r#"ROOT="$(cd "$(dirname "$BASH_SOURCE")" && find_root)""#,
        r#"ROOT="$(cd "$(dirname "$0")"; pushd .. >/dev/null; pwd)""#,
        r#"ROOT="$(cd "$(dirname "$0")" && pwd | xargs dirname)""#,
    ] {
        let src = format!("{set}\nfoo() {{ source \"$ROOT/lib/common.sh\"; common; }}\n");
        root.write("scripts/x.sh", src.as_bytes());
        let fs = ["scripts/x.sh", "lib/common.sh", "scripts/lib/common.sh"];
        let ext = resolve_files(&root, &fs);
        let beside = make_id(&["scripts/lib/common.sh"]);
        let script = make_id(&["scripts/x.sh"]);
        assert!(
            !ext.edges
                .iter()
                .any(|e| e.source.starts_with(&script) && e.target.starts_with(&beside)),
            "{set}: {:?}",
            ext.edges
        );
    }
    // Other spellings of the script's own directory keep the guess, as does an empty default.
    for set in [
        r#"ROOT="$(cd -- "$(dirname -- "$0")" && pwd)"; export ROOT"#,
        r#"ROOT="$(cd "$(dirname "$0")"; pwd)""#,
        r#"ROOT="$(cd "$(dirname "$0")" >/dev/null 2>&1 && pwd -P)""#,
        r#"ROOT="$(dirname "$(readlink -f "$BASH_SOURCE")")""#,
        r#"ROOT="$(CDPATH= cd -- "$(dirname -- "$0")" >/dev/null && pwd -P 2>/dev/null)""#,
        r#"[ -n "${ROOT:-}" ]"#,
    ] {
        let src = format!("{set}\nsource \"$ROOT/lib/common.sh\"\n");
        root.write("scripts/x.sh", src.as_bytes());
        let ext = resolve_files(&root, &["scripts/x.sh", "scripts/lib/common.sh"]);
        assert!(
            has(
                &ext.edges,
                "imports_from",
                &make_id(&["scripts/x.sh"]),
                &make_id(&["scripts/lib/common.sh"])
            ),
            "{set}"
        );
    }
}
