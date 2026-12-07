//! Calls and type references in a package-level Go `var` initialiser are the file's
//! (graphify-rs-0gc.34, upstream #4867 and #4932; D-136).

use crate::extract::kinds;
use crate::extract::tests::util::extract_all;

type E = (String, String, String);

fn edge(s: &str, r: &str, t: &str) -> E {
    (s.into(), r.into(), t.into())
}

#[test]
fn closure_and_initialiser_calls_and_types_belong_to_the_file() {
    kinds::register_kinds();
    let edges = extract_all(&[(
        "m/hooks.go",
        "package m\n\ntype Impl struct{}\ntype Iface interface{ Do() }\n\nfunc build() int { return 1 }\nfunc helper() int { return 2 }\n\nvar provider = func() int {\n\treturn helper()\n}\n\nvar x = build()\n\nvar set = []any{new(Impl), &Impl{}}\n\nvar typed Iface\n",
    )]);
    for want in [
        edge("hooks.go", "calls", "helper()"),
        edge("hooks.go", "calls", "build()"),
        edge("hooks.go", "references", "Impl"),
        edge("hooks.go", "references", "Iface"),
    ] {
        assert!(edges.contains(&want), "{want:?} in {edges:?}");
    }
}

#[test]
fn a_type_inside_a_closure_body_and_a_local_var_stay_off_the_file() {
    kinds::register_kinds();
    let edges = extract_all(&[(
        "svc/hook.go",
        "package svc\n\ntype Conn struct{}\n\nfunc helper() int { return 1 }\n\nvar dial = func() any {\n\treturn &Conn{}\n}\n\nfunc Run() int {\n\tvar x = helper()\n\treturn x\n}\n",
    )]);
    assert!(
        !edges.contains(&edge("hook.go", "references", "Conn")),
        "{edges:?}"
    );
    assert!(
        edges.contains(&edge("Run()", "calls", "helper()")),
        "{edges:?}"
    );
    assert!(
        !edges.contains(&edge("hook.go", "calls", "helper()")),
        "{edges:?}"
    );
}
