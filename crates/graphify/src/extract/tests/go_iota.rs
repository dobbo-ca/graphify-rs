//! An `iota` const block of a named type gives enum members with `case_of` edges from the type
//! (graphify-rs-a9n.27; direction as TS D-TS-002 and upstream).

use crate::extract::file_from_bytes;

fn case_of(src: &str) -> Vec<(String, String)> {
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes("p/c.go", src.as_bytes());
    let label = |id: &str| {
        r.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.to_string())
    };
    r.edges
        .iter()
        .filter(|e| e.relation.as_str() == "case_of")
        .map(|e| (label(&e.source), label(&e.target)))
        .collect()
}

#[test]
fn iota_block_members_are_cases_of_the_type() {
    let got = case_of(
        "package p\ntype Color int\nconst (\n\tColorRed Color = iota\n\tColorGreen\n\tColorBlue\n)\n",
    );
    for m in ["ColorRed", "ColorGreen", "ColorBlue"] {
        assert!(got.contains(&("Color".into(), m.into())), "{m}: {got:?}");
    }
    assert_eq!(got.len(), 3, "{got:?}");
}

#[test]
fn plain_consts_and_untyped_iota_are_no_cases() {
    // A typed const without iota, an untyped iota block and a block that changes its type
    // by an explicit value are not enum members of the type before them.
    let got = case_of(
        "package p\ntype Kind int\nconst Max Kind = 4\nconst (\n\tA = iota\n\tB\n)\nconst (\n\tK1 Kind = iota\n\tOther = 9\n\tK3\n)\n",
    );
    assert_eq!(got, vec![("Kind".to_string(), "K1".to_string())], "{got:?}");
}

#[test]
fn type_in_another_file_makes_no_edge() {
    let got = case_of("package p\nconst (\n\tX Elsewhere = iota\n\tY\n)\n");
    assert!(got.is_empty(), "{got:?}");
}

#[test]
fn a_package_qualified_const_type_is_not_a_local_type() {
    // `time.Duration` values are no cases of a local `Duration`.
    let got = case_of(
        "package p\nimport (\n\t\"time\"\n\ttm \"time\"\n)\ntype Duration int\nconst (\n\tD0 time.Duration = iota\n\tD1\n\tD2 tm.Duration = iota\n)\n",
    );
    assert!(got.is_empty(), "{got:?}");
}

#[test]
fn an_enum_member_steps_aside_for_a_node_of_its_id() {
    // `State` casefolds to the type `state`; `Token_String` is the id of the method.
    crate::extract::kinds::register_kinds();
    let r = file_from_bytes(
        "p/collide.go",
        b"package p\ntype state int\nconst (\n\tState state = iota\n\tStateIdle\n)\ntype Token int\nfunc (t Token) String() string { return \"\" }\nconst (\n\tToken_String Token = iota\n\tToken_Other\n)\n",
    );
    let label = |id: &str| {
        r.nodes
            .iter()
            .find(|n| n.id == id)
            .map_or(id.to_string(), |n| n.label.to_string())
    };
    let cases: Vec<(String, String)> = r
        .edges
        .iter()
        .filter(|e| e.relation.as_str() == "case_of")
        .map(|e| (label(&e.source), label(&e.target)))
        .collect();
    for (s, t) in [
        ("state", "State"),
        ("state", "StateIdle"),
        ("Token", "Token_String"),
        ("Token", "Token_Other"),
    ] {
        assert!(
            cases.contains(&(s.to_string(), t.to_string())),
            "{s}->{t}: {cases:?}"
        );
    }
    // No self loop and no method node as a member.
    assert!(
        r.edges.iter().all(|e| e.source != e.target),
        "{:?}",
        r.edges
    );
    assert!(
        !cases.iter().any(|(_, t)| t == "Token.String()"),
        "{cases:?}"
    );
}

#[test]
fn single_line_iota_and_later_typed_runs() {
    let got = case_of("package p\ntype Kind int\nconst Solo Kind = iota\n");
    assert_eq!(got, vec![("Kind".to_string(), "Solo".to_string())]);
    // a later typed iota spec starts a new run
    let got = case_of("package p\ntype Mode int\nconst (\n\tM0 Mode = iota + 1\n\tM1\n)\n");
    assert_eq!(got.len(), 2, "{got:?}");
}

#[test]
fn a_function_that_owns_the_type_id_is_no_enum() {
    // `func level()` casefolds to the id of `type Level`. Since graphify-rs-0gc.1 (D-040) the
    // type takes a salted id, so it is a node of its own and is the enum in either order; the
    // function never becomes the enum.
    let got = case_of(
        "package p\nfunc level() int { return 0 }\ntype Level int\nconst (\n\tDebug Level = iota\n\tInfo\n)\n",
    );
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got.iter().all(|(s, _)| s == "Level"), "{got:?}");
    // With the type first, the type is the enum.
    let got = case_of(
        "package p\ntype Level int\nfunc level() int { return 0 }\nconst (\n\tDebug Level = iota\n\tInfo\n)\n",
    );
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got.iter().all(|(s, _)| s == "Level"), "{got:?}");
}
