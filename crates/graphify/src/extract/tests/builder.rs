//! Added tests for the shared extractor helpers.

use std::borrow::Cow;

use crate::extract::builder::{Builder, go_text};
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
        name: "T".to_string(),
        file: "a.go".to_string(),
        ..Default::default()
    };
    b.res.type_refs.push(t.clone());
    t.name = "U".to_string();
    t.qual = "pkg".to_string();
    b.res.type_refs.push(t);
    assert_eq!(b.member_id(id("T"), "field"), Some(id("T_field")));
    assert_eq!(b.member_id(id("U"), "field"), Some(id("U")));
    assert_eq!(b.member_id(id("pkg.U"), "field"), Some(id("pkg.U_field")));
}
