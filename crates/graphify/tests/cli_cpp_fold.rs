//! D-260 (#557): a C++ member folded into its declaration keeps the header as `source_file`;
//! the commands that read a file or a line follow its `definition_file` too.

#![allow(clippy::disallowed_methods)] // no graphify-go twin

mod common;

use common::{TempDir, run_in};

#[test]
fn a_folded_member_is_found_by_its_definition_file() {
    let d = TempDir::new();
    d.write(
        "inc/svc.h",
        "class Svc {\npublic:\n  int go(int n);\n  int run();\n};\n",
    );
    d.write(
        "src/svc.cpp",
        "#include \"../inc/svc.h\"\nint Svc::go(int n) {\n  return n + 41;\n}\nint Svc::run() {\n  return go(1);\n}\n",
    );
    d.write(
        "src/use.cpp",
        "#include \"../inc/svc.h\"\nint use(Svc& s) {\n  return s.go(3);\n}\n",
    );
    let ok = |args: &[&str]| {
        let r = run_in(d.path(), args, &[]);
        assert_eq!(r.code, Some(0), "{args:?}: {} {}", r.stdout, r.stderr);
        r.stdout
    };
    ok(&["build", "."]);

    let out = ok(&["show", "Svc.go"]);
    assert!(out.starts_with("src/svc.cpp:2-4\n"), "{out}");
    assert!(out.contains("n + 41"), "{out}");
    let out = ok(&["show", "svc.h:Svc.go"]);
    assert!(out.starts_with("inc/svc.h:3-"), "{out}");

    let out = ok(&["def", "Svc.go"]);
    assert!(
        out.contains("inc/svc.h:3") && out.contains("src/svc.cpp:2"),
        "{out}"
    );
    ok(&["def", "svc.cpp:Svc.go"]);

    let out = ok(&["outline", "svc.cpp"]);
    assert!(out.contains("src/svc.cpp:2  Svc.go()"), "{out}");
    let out = ok(&["outline", "svc.h"]);
    assert!(out.contains("inc/svc.h:3  Svc.go()"), "{out}");

    // A changed implementation file still reaches the callers of its methods.
    let out = ok(&["affected", "src/svc.cpp"]);
    assert!(out.contains("Svc.go()") && out.contains("use()"), "{out}");

    let out = ok(&["explain", "Svc.go"]);
    assert!(out.contains("defined in src/svc.cpp L2"), "{out}");
}
