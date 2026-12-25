//! Port of pass 2 of upstream `dedup.deduplicate_entities` (0.9.126): MinHash/LSH blocking,
//! then Jaro-Winkler under the guards against merging two entities. Every node here is a
//! semantic entity with no file, so upstream's cross-file rules hold for every pair. The
//! community boost is left out: upstream's `build` passes no communities.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use gostd::regexp::Regexp;
use gostd::unicode::{category, is, is_number, is_upper};

use super::dedup::{ENTROPY_THRESHOLD, SIGNS, Union, entropy, norm};
use super::minhash::{BANDS, Hasher, ROWS};
use crate::model::Node;

/// Upstream `_MERGE_THRESHOLD`, over 100.
const MERGE_THRESHOLD: f64 = 0.92;

/// The longest normalised label compared: `jaro` is quadratic in it, and the text is the
/// model's.
const MAX_LABEL_CHARS: usize = 256;

static DIGIT_RUN: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r"\p{Nd}+"));

/// Jaro similarity, 0 to 1.
pub(super) fn jaro(a: &[char], b: &[char]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return f64::from(u8::from(a.len() == b.len()));
    }
    let window = (a.len().max(b.len()) / 2).saturating_sub(1);
    let mut used = vec![false; b.len()];
    let mut from_a = Vec::new();
    for (i, &c) in a.iter().enumerate() {
        let end = (i + window + 1).min(b.len());
        if let Some(j) = (i.saturating_sub(window)..end).find(|&j| !used[j] && b[j] == c) {
            used[j] = true;
            from_a.push(c);
        }
    }
    if from_a.is_empty() {
        return 0.0;
    }
    let from_b = b.iter().zip(&used).filter(|(_, u)| **u).map(|(c, _)| c);
    let swaps = from_a.iter().zip(from_b).filter(|(x, y)| x != y).count() / 2;
    let m = from_a.len() as f64;
    (m / a.len() as f64 + m / b.len() as f64 + (m - swaps as f64) / m) / 3.0
}

/// Jaro with Winkler's bonus for up to four equal leading chars.
pub(super) fn jaro_winkler(a: &[char], b: &[char]) -> f64 {
    let j = jaro(a, b);
    if j <= 0.7 {
        return j;
    }
    let prefix = a.iter().zip(b).take(4).take_while(|(x, y)| x == y).count();
    j + prefix as f64 * 0.1 * (1.0 - j)
}

/// Same length and at most one substitution or adjacent transposition apart.
fn one_edit(a: &[char], b: &[char]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let diff: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
    match diff[..] {
        [] | [_] => true,
        [i, j] => j == i + 1 && a[i] == b[j] && a[j] == b[i],
        _ => false,
    }
}

/// Upstream `_VARIANT_SUFFIX`: `^(.*[a-z])([0-9]+[a-z]*|[a-z]{2,})$`.
fn variant_split(s: &str) -> Option<(&str, &str)> {
    let b = s.as_bytes();
    (1..b.len()).rev().find_map(|i| {
        let tail = &b[i..];
        let digits = tail.iter().take_while(|c| c.is_ascii_digit()).count();
        let letters = tail[digits..].iter().all(u8::is_ascii_lowercase);
        (b[i - 1].is_ascii_lowercase() && letters && (digits > 0 || tail.len() >= 2))
            .then(|| s.split_at(i))
    })
}

/// Upstream `_is_variant_pair`: sibling model or SKU names.
fn variant_pair(a: &str, b: &str) -> bool {
    if a == b || a.chars().count().max(b.chars().count()) >= 12 {
        return false;
    }
    match (variant_split(a), variant_split(b)) {
        (Some(x), Some(y)) => x.0 == y.0 && x.1 != y.1,
        _ => false,
    }
}

/// Upstream `_numeric_tokens_differ`: numbered siblings (#1284).
fn numbers_differ(a: &str, b: &str) -> bool {
    let numbers = |s: &str| {
        let mut v: Vec<String> = DIGIT_RUN
            .find_all_string_submatch(s, -1)
            .iter()
            .filter_map(|m| m[0])
            .map(|t| match t.trim_start_matches('0') {
                "" => "0".to_string(),
                t => t.to_string(),
            })
            .collect();
        v.sort();
        v
    };
    numbers(a) != numbers(b)
}

/// Upstream `_same_word_variant`: one word misspelt, not two words (#2576). Stricter: a changed
/// first letter (in/out), a changed last letter (employee/employer) or one letter of a short
/// word (get/set) makes another word, and so does a `+` or `#` (#903).
fn same_word(x: &str, y: &str) -> bool {
    if x.matches(SIGNS).ne(y.matches(SIGNS)) {
        return false;
    }
    let (a, b): (Vec<char>, Vec<char>) = (x.chars().collect(), y.chars().collect());
    if a.first() != b.first() || (a.len() == b.len() && a[..a.len() - 1] == b[..b.len() - 1]) {
        return false;
    }
    if a.len() >= 5 && one_edit(&a, &b) {
        return true;
    }
    let (short, long) = if a.len() <= b.len() { (x, y) } else { (y, x) };
    // Letters prepended make a derived word (re-read).
    if a.len() != b.len() && long.ends_with(short) {
        return false;
    }
    a.len().min(b.len()) >= 6 && jaro_winkler(&a, &b) >= MERGE_THRESHOLD
}

/// The label with a space at each camelCase hump, so `SessionGetCookie` is compared word by
/// word. ponytail: a label fused in one case has no hump and is compared whole.
fn humps(label: &str) -> String {
    let chars: Vec<char> = label.chars().collect();
    let lower = |c: char| category("Ll").is_some_and(|t| is(t, c));
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        let hump = i > 0 && is_upper(c) && {
            let p = chars[i - 1];
            lower(p)
                || is_number(p)
                // The last capital of an acronym starts the next word: `HTTPServer`.
                || is_upper(p) && chars.get(i + 1).is_some_and(|&n| lower(n))
        };
        if hump {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// Upstream `_content_token_swap`: template siblings differ in a word (#2576). Stricter: no
/// stopword is exempt (in, on, to, from), and an added word is a difference too. Takes the
/// normalised `humps` of each label.
fn words_differ(a: &str, b: &str) -> bool {
    let (x, y): (Vec<&str>, Vec<&str>) = (a.split(' ').collect(), b.split(' ').collect());
    if x.len() != y.len() {
        // Only the spaces may differ: "graphextractor", "graph extractor".
        return x.concat() != y.concat();
    }
    x.iter().zip(&y).any(|(x, y)| x != y && !same_word(x, y))
}

/// Whether two different normalised labels name one entity. The cheap guards run before Jaro.
fn same_entity(a: &str, b: &str) -> bool {
    if variant_pair(a, b)
        // One label extends the other (#1201).
        || a.starts_with(b)
        || b.starts_with(a)
        || numbers_differ(a, b)
    {
        return false;
    }
    let (ca, cb): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if ca.len().max(cb.len()) >= 12 {
        // Across files a long label gets no prefix bonus (#1243).
        jaro(&ca, &cb) >= MERGE_THRESHOLD
    } else {
        // A short label merges only on a one-char typo.
        one_edit(&ca, &cb) && jaro_winkler(&ca, &cb) >= 0.97
    }
}

/// Upstream pass 2 over the semantic entities `nodes`.
pub(super) fn fuzzy_pass(nodes: &[&Node], uf: &mut Union) {
    let mut seen: HashSet<String> = HashSet::new();
    // Node position, normalised label, and its words for `words_differ`.
    let mut candidates: Vec<(usize, String, String)> = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        let key = norm(&n.label);
        if !key.is_empty()
            && key.chars().count() <= MAX_LABEL_CHARS
            && seen.insert(key.clone())
            && entropy(&n.label) >= ENTROPY_THRESHOLD
        {
            candidates.push((i, key, norm(&humps(&n.label))));
        }
    }
    if candidates.len() < 2 {
        return;
    }

    let hasher = Hasher::new();
    let mut tables: Vec<HashMap<Vec<u64>, Vec<usize>>> = vec![HashMap::new(); BANDS];
    // ponytail: a shared bucket is still walked per node; cap the bucket if templated labels
    // by the hundred thousand ever show up.
    // The candidate that last judged each one: a pair shares many bands.
    let mut judged = vec![usize::MAX; candidates.len()];
    for (c, (i, label, words)) in candidates.iter().enumerate() {
        // No spaces, so "graph extractor" and "graphextractor" share shingles.
        let text: String = label.chars().filter(|&c| c != ' ').collect();
        let at: Vec<usize> = text
            .char_indices()
            .map(|(p, _)| p)
            .chain([text.len()])
            .collect();
        let k = 3.min(at.len() - 1);
        let sig = hasher.signature((0..at.len() - k).map(|s| &text.as_bytes()[at[s]..at[s + k]]));
        // Each pair is judged when its later node arrives.
        for (band, table) in sig.chunks(ROWS).zip(&mut tables) {
            let bucket = table.entry(band.to_vec()).or_default();
            for &d in bucket.iter() {
                if std::mem::replace(&mut judged[d], c) == c {
                    continue;
                }
                let (j, other, other_words) = &candidates[d];
                if uf.find(*i) != uf.find(*j)
                    && !words_differ(words, other_words)
                    && same_entity(label, other)
                {
                    uf.union(*j, *i);
                }
            }
            bucket.push(c);
        }
    }
}
