//! Added tests for the shared extractor helpers.

use std::borrow::Cow;

use crate::extract::builder::{Builder, Climber, climb, go_text, parse_root, walk};
use crate::idutil::make_id;

/// A node range that ends inside a rune gives Go's bytes (one U+FFFD per bad byte, which
/// graph.json writes as Go writes the raw byte) and no panic; valid text is borrowed.
#[test]
fn go_text_mid_rune_range() {
    let src = "aé€😀".as_bytes(); // 61 | C3 A9 | E2 82 AC | F0 9F 98 80
    assert!(matches!(go_text(src), Cow::Borrowed("aé€😀")));
    assert_eq!(go_text(&src[..2]), "a\u{fffd}"); // a, then C3 cut
    assert_eq!(go_text(&src[2..3]), "\u{fffd}"); // a lone continuation byte
    assert_eq!(go_text(&src[3..5]), "\u{fffd}\u{fffd}"); // E2 82 cut: two RuneErrors in Go
    assert_eq!(go_text(&src[6..9]), "\u{fffd}\u{fffd}\u{fffd}"); // F0 9F 98 cut
    assert_eq!(go_text(&src[7..]), "\u{fffd}\u{fffd}\u{fffd}"); // 9F 98 80: no lead byte
}

/// #371: `member_id` keeps the stub ids it has seen; a reference that comes later still counts,
/// a qualified one under `pkg.name` only.
#[test]
fn member_id_sees_references_that_come_between_calls() {
    let mut b = Builder::new("a.go");
    let id = |name: &str| make_id(&["a.go", name]);
    assert_eq!(b.member_id(id("T"), "field"), Some(id("T")));
    let mut t = crate::extract::TypeRef {
        name: "T".into(),
        file: "a.go".into(),
        ..Default::default()
    };
    b.res.type_refs.push(t.clone());
    t.name = "U".into();
    t.qual = "pkg".into();
    b.res.type_refs.push(t);
    assert_eq!(b.member_id(id("T"), "field"), Some(id("T_field")));
    assert_eq!(b.member_id(id("U"), "field"), Some(id("U")));
    assert_eq!(b.member_id(id("pkg.U"), "field"), Some(id("pkg.U_field")));
}

/// #371: the walk down from a node gives the same nodes as `Node::parent` from the file root.
#[test]
fn a_climber_gives_the_climb_to_the_root() {
    let src = b"mod m { impl T { fn f(&self) { if a() { b(|x| c(x).d()); } let y = [e(), 1]; } } }";
    let seen = parse_root(src, arborist_grammars::rust::language(), |root| {
        let mut seen = 0;
        walk(Some(root), |top| {
            let mut climber = Climber::new(top, climb(top));
            let mut all = Vec::new();
            walk(Some(top), |n| {
                all.push(n);
                assert!(climber.climb(n) == climb(n), "{}", n.kind());
                seen += 1;
                true
            });
            // Out of document order it starts again.
            for n in all.into_iter().rev().step_by(3) {
                assert!(climber.climb(n) == climb(n), "{}", n.kind());
            }
            true
        });
        seen
    });
    assert!(seen > Some(100));
}
