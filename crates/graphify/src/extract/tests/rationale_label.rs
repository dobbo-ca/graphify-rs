//! D-185: rationale labels follow upstream 0.9.126 `_shorten_rationale_label`
//! (`extract.py:1990-2007`): whitespace collapsed, `textwrap.shorten(width=80, placeholder="…")`.

use crate::extract::builder::rationale_label;

#[test]
fn short_text_is_collapsed_not_cut() {
    assert_eq!(
        rationale_label("  Line one\n    line\ttwo \r\n"),
        "Line one line two"
    );
}

#[test]
fn exactly_eighty_chars_is_kept() {
    let t = format!("{} {}", "a".repeat(40), "b".repeat(39));
    assert_eq!(rationale_label(&t), t);
}

#[test]
fn long_text_cuts_on_a_word_boundary_with_ellipsis() {
    let t =
        "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi rho";
    assert_eq!(
        rationale_label(t),
        "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi…"
    );
}

#[test]
fn ellipsis_must_fit_inside_eighty() {
    // 79 chars of word then more text: the word plus "…" would be 80 chars, so it fits; 79 + `…` fits too.
    let t = format!("{} tail", "w".repeat(78));
    assert_eq!(rationale_label(&t), format!("{}…", "w".repeat(78)));
    let t = format!("{} tail", "w".repeat(79));
    assert_eq!(rationale_label(&t), format!("{}…", "w".repeat(79)));
}

#[test]
fn first_word_over_eighty_falls_back_to_a_plain_cut() {
    // Quirk: textwrap would give only "…"; upstream then cuts flat[:79] + "…".
    let t = format!("{} more", "w".repeat(81));
    assert_eq!(rationale_label(&t), format!("{}…", "w".repeat(79)));
}

#[test]
fn hyphenated_words_may_break_after_the_hyphen() {
    let t = format!("{} well-known thing", "a".repeat(70));
    assert_eq!(rationale_label(&t), format!("{} well-…", "a".repeat(70)));
}

#[test]
fn secret_is_redacted_before_shortening() {
    let t = "tokens ghp_abcdefghijklmnopqrstuvwxyz0123456789 and more padding words to exceed the width limit";
    assert_eq!(
        rationale_label(t),
        "tokens [redacted] and more padding words to exceed the width limit"
    );
}

#[test]
fn hyphen_break_after_underscore_and_non_decimal_numbers() {
    // Python `[^\d\W]` keeps `_`, `²` (No) and `Ⅻ` (Nl); only Nd digits are excluded.
    for w in ["foo_-bar", "x²-yz", "ⅫⅫ-ab"] {
        let head = w.split_once('-').unwrap().0;
        // pad so `head-` plus `…` ends exactly at 80, while the whole word would not fit
        let pad = "a".repeat(80 - 3 - head.chars().count());
        let t = format!("{pad} {w} tail");
        assert_eq!(rationale_label(&t), format!("{pad} {head}-…"), "{w}");
    }
    // decimal digits still block the break
    let t = format!("{} x1-yz tail", "a".repeat(75));
    assert_eq!(rationale_label(&t), format!("{}…", "a".repeat(75)));
}
