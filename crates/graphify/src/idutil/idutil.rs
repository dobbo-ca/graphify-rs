//! Port of `idutil.go`: node ids.

use std::borrow::Cow;
use std::sync::LazyLock;

use gostd::regexp::Regexp;
use gostd::xtext::cases::fold;
use gostd::xtext::norm::{compose_nfc, nfkc};

/// Go `nonWord` (`idutil.go:17`).
static NON_WORD: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r"[^\p{L}\p{N}_]+"));
/// Go `underscores` (`idutil.go:21`).
static UNDERSCORES: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile("_+"));

/// Go `idutil.MakeID`: joins the name parts into a canonical node id. Empty parts are skipped;
/// each part loses its leading and trailing `_` and `.` before the join.
pub fn make_id(parts: &[&str]) -> String {
    let kept: Vec<&str> = parts
        .iter()
        .map(|p| p.trim_matches(['_', '.']))
        .filter(|p| !p.is_empty())
        .collect();
    clean(&kept.join("_"))
}

/// Go `idutil.NormalizeID`: canonicalizes an already-joined id the same way [`make_id`] does.
pub fn normalize_id(s: &str) -> String {
    clean(s)
}

/// An id longer than this is cut. The id of a member holds that of its owner, so without a limit
/// the ids of a file grow with the square of its nesting, or of the length of one name.
const MAX_ID: usize = 1024;

/// D-1360: `s`, or the first half of [`MAX_ID`] with a hash of all of it when it is longer.
pub(crate) fn bound_id(s: &str) -> Cow<'_, str> {
    if s.len() <= MAX_ID {
        return Cow::Borrowed(s);
    }
    let head = &s[..s.floor_char_boundary(MAX_ID / 2)];
    Cow::Owned(salt_id(head.trim_end_matches('_'), s))
}

/// Go `clean`: casefold then NFKC to a fixpoint before the non-word filter (the two do not
/// commute: folding can expand a letter into a base plus a combining mark).
fn clean(s: &str) -> String {
    let id = clean_ascii(s).unwrap_or_else(|| clean_unicode(s));
    match bound_id(&id) {
        Cow::Borrowed(_) => id,
        Cow::Owned(short) => short,
    }
}

/// Go `cleanASCII`: [`clean_unicode`] for an ASCII-only string, where folding lowercases A-Z,
/// NFKC changes nothing and the regexps leave runs of `[a-z0-9]` joined by one `_`; `None` for
/// any other string.
pub(super) fn clean_ascii(s: &str) -> Option<String> {
    let mut b = String::with_capacity(s.len());
    let mut gap = false;
    for &c in s.as_bytes() {
        let c = match c {
            0x80.. => return None,
            b'A'..=b'Z' => c + (b'a' - b'A'),
            b'a'..=b'z' | b'0'..=b'9' => c,
            _ => {
                gap = true;
                continue;
            }
        };
        if gap && !b.is_empty() {
            b.push('_');
        }
        gap = false;
        b.push(char::from(c));
    }
    Some(b)
}

/// Go `cleanUnicode`: `NFKC(fold(s))` until it no longer changes, at most 6 rounds, then every
/// run of non-letter, non-digit, non-underscore runes becomes `_`, runs of `_` become one, and
/// the ends lose their `_`.
pub(super) fn clean_unicode(s: &str) -> String {
    let mut s = s.to_string();
    for _ in 0..6 {
        let next = nfkc(&fold(&s));
        if next == s {
            break;
        }
        s = next;
    }
    let s = NON_WORD.replace_all_string(&s, "_");
    let s = UNDERSCORES.replace_all_string(&s, "_");
    s.trim_matches('_').to_string()
}

/// Upstream `label_name` (`ids.py`): the name in a node label. It drops the ASCII characters
/// outside `[A-Za-z0-9_]` and keeps every other character. D-1140: the NFC is [`compose_nfc`].
pub fn label_name(label: &str) -> String {
    compose_nfc(label)
        .chars()
        .filter(|&c| !c.is_ascii() || c.is_ascii_alphanumeric() || c == '_')
        .collect()
}

/// Upstream `decl_salt` (`ids.py`): the id of a declaration whose plain id another spelling
/// holds is `<plain>_<12 hex>`. Upstream hashes the name with SHA-1; this is the first 6 bytes
/// of SHA-256 of `raw`, the same shape (D-040).
pub fn salt_id(plain: &str, raw: &str) -> String {
    let h = gostd::sha256::sum256(raw.as_bytes());
    let mut s = String::with_capacity(plain.len() + 13);
    s.push_str(plain);
    s.push('_');
    for b in &h[..6] {
        s.push_str(&format!("{b:02x}"));
    }
    s
}
