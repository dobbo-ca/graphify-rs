use super::{GRAPHIFY, OLD_GRAPHIFY};

#[test]
fn skill_is_embedded() {
    assert!(GRAPHIFY.starts_with("---\nname: graphify\n"));
    assert_eq!(GRAPHIFY.lines().count(), 70);
    assert!(GRAPHIFY.ends_with('\n'));
}

// #999: every installed instruction text names the precise lookups.
#[test]
fn instructions_route_to_the_precise_lookups() {
    for text in [
        GRAPHIFY,
        include_str!("platform/antigravity-rules.md"),
        include_str!("platform/cursor.mdc"),
        include_str!("platform/kiro-steering.md"),
    ] {
        for cmd in [
            "def",
            "callers",
            "callees",
            "chain",
            "importers",
            "tests",
            "outline",
        ] {
            assert!(text.contains(&format!("graphify {cmd} ")), "{cmd}: {text}");
        }
    }
    assert!(OLD_GRAPHIFY.iter().all(|old| *old != GRAPHIFY));
}
