//! D-480: upstream 0.9.126 `extractors/css.py`: the class, id and custom-element selectors of
//! a Shopify theme's `.css` files, one node per `(file, selector)`. Outside a theme a `.css`
//! file gives nothing, not even its file node. A scanner, no grammar.

use crate::fasthash::HashSet;
use std::collections::BTreeSet;
use std::path::Path;

use super::builder::Builder;
use super::extract::Result;
use crate::idutil::{make_id, salt_id};
use crate::model::line;

/// Pseudo-classes whose argument is itself a selector list: the argument is scanned.
const SELECTOR_PSEUDOS: [&str; 7] = [
    "is",
    "where",
    "not",
    "has",
    "matches",
    "-webkit-any",
    "-moz-any",
];

/// Whether `rel` is a `.css` file of a Shopify theme: an ancestor at most three levels up
/// holds `layout/theme.liquid` (upstream `_find_theme_root`).
pub(super) fn in_theme(root: &Path, rel: &str) -> bool {
    if !gostd::strings::to_lower(rel).ends_with(".css") {
        return false;
    }
    let Ok(path) = std::path::absolute(root.join(rel)) else {
        return false;
    };
    // `join` cleans `..`, as upstream's `abspath` does.
    let path = gostd::filepath::join(&[&path.to_string_lossy()]);
    Path::new(&path)
        .ancestors()
        .skip(1)
        .take(3)
        .any(|d| d.join("layout/theme.liquid").is_file())
}

pub(crate) fn theme_state(root: &Path, files: &[String]) -> BTreeSet<(String, String)> {
    let mut dirs = HashSet::default();
    files
        .iter()
        .filter_map(|f| {
            let dir = f.rsplit_once('/').map_or("", |(d, _)| d);
            (in_theme(root, f) && dirs.insert(dir)).then(|| (dir.to_string(), "css".to_string()))
        })
        .chain(super::liquid::theme_digests(root, files))
        .collect()
}

/// `raw` is the file's own bytes, decoded as upstream's `_read_source_text`: the cp1252
/// fallback, then universal newlines.
pub(super) fn extract_css(rel: &str, raw: &[u8]) -> Option<Result> {
    if !super::xaml::active_scan().is_some_and(|s| in_theme(&s.root, rel)) {
        return Some(Result::default());
    }
    let text = super::pascal::source_text(raw)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut b = Builder::new(rel);
    for (selector, at) in selectors(&text) {
        let id = selector_id(rel, &selector);
        b.add_node(&id, &selector, line(at));
        b.contains(&id, line(at));
    }
    Some(b.res)
}

/// The id of `selector` in the file `rel` (upstream `css_selector_id`).
pub(super) fn selector_id(rel: &str, selector: &str) -> String {
    salt_id(&make_id(&["css_selector", rel, selector]), selector)
}

fn blank(chars: &mut [char]) {
    for c in chars {
        if *c != '\n' {
            *c = ' ';
        }
    }
}

/// Blanks comments and string literals, keeping newlines. An unterminated comment runs to the
/// end, an unterminated string to the end of its line.
fn mask_noise(text: &mut [char]) {
    let n = text.len();
    let mut i = 0;
    while i < n {
        let end = match text[i] {
            '/' if text.get(i + 1) == Some(&'*') => {
                let mut e = i + 2;
                while e < n && !(text[e] == '*' && text.get(e + 1) == Some(&'/')) {
                    e += 1;
                }
                (e + 2).min(n)
            }
            quote @ ('"' | '\'') => {
                let mut e = i + 1;
                while e < n && text[e] != quote && text[e] != '\n' {
                    e += if text[e] == '\\' { 2 } else { 1 };
                }
                if e < n && text[e] == quote {
                    e += 1;
                }
                e.min(n)
            }
            _ => {
                i += 1;
                continue;
            }
        };
        blank(&mut text[i..end]);
        i = end;
    }
}

fn is_word(c: char) -> bool {
    gostd::unicode::is_letter(c) || gostd::unicode::is_number(c) || c == '_'
}

/// Blanks attribute selectors and pseudo-classes; keeps the arguments of [`SELECTOR_PSEUDOS`].
fn blank_pseudos(view: &mut [char]) {
    let n = view.len();
    let mut i = 0;
    while i < n {
        if view[i] != '[' {
            i += 1;
            continue;
        }
        let mut e = i + 1;
        while e < n && view[e] != ']' && view[e] != '\n' {
            e += 1;
        }
        if e < n && view[e] == ']' {
            blank(&mut view[i..=e]);
        }
        // With no `]` on the line, no later `[` of it has one either.
        i = e + 1;
    }
    let work = view.to_vec();
    let mut i = 0;
    while i < n {
        if work[i] != ':' || (i > 0 && work[i - 1] == '\\') {
            i += 1;
            continue;
        }
        let start = if work.get(i + 1) == Some(&':') {
            i + 2
        } else {
            i + 1
        };
        let mut end = start;
        while end < n && (is_word(work[end]) || work[end] == '-') {
            end += 1;
        }
        if end == start {
            i += 1;
            continue;
        }
        if work.get(end) == Some(&'(') {
            let name: String = work[start..end].iter().collect();
            end += 1;
            if !SELECTOR_PSEUDOS.contains(&gostd::strings::to_lower(&name).as_str()) {
                let mut depth = 1;
                while end < n && depth > 0 {
                    match work[end] {
                        '(' => depth += 1,
                        ')' => depth -= 1,
                        _ => {}
                    }
                    end += 1;
                }
            }
        }
        blank(&mut view[i..end]);
        i = end;
    }
}

/// The end of the `.class` or `#id` token at `i`, or of the hyphenated custom element name.
fn token_end(v: &[char], i: usize) -> Option<usize> {
    let prev = i.checked_sub(1).map(|p| v[p]);
    let at = |j: usize| v.get(j).copied().unwrap_or(' ');
    let escape = |j: usize| at(j) == '\\' && v.get(j + 1).is_some_and(|c| *c != '\n');
    if matches!(v[i], '.' | '#') {
        let first = at(i + 1);
        if prev == Some('\\')
            || !(first.is_ascii_alphabetic() || matches!(first, '_' | '-') || escape(i + 1))
        {
            return None;
        }
        let mut e = i + 1;
        loop {
            if escape(e) {
                e += 2;
            } else if is_word(at(e)) || at(e) == '-' {
                e += 1;
            } else {
                return Some(e);
            }
        }
    }
    if !v[i].is_ascii_alphabetic()
        || prev.is_some_and(|c| is_word(c) || matches!(c, '.' | '#' | '\\' | '-'))
    {
        return None;
    }
    let mut e = i + 1;
    while at(e).is_ascii_alphanumeric() {
        e += 1;
    }
    let mut hyphen = false;
    while at(e) == '-' && at(e + 1).is_ascii_alphanumeric() {
        hyphen = true;
        e += 2;
        while at(e).is_ascii_alphanumeric() {
            e += 1;
        }
    }
    (hyphen && !is_word(at(e)) && at(e) != '-').then_some(e)
}

/// Every class, id and custom-element selector in selector position, as `(selector, line)`,
/// once per appearance. Comments, strings, declaration values, at-rule preludes and
/// pseudo-classes give nothing.
pub(super) fn selectors(text: &str) -> Vec<(String, i64)> {
    let mut clean: Vec<char> = text.chars().collect();
    mask_noise(&mut clean);
    let mut found = Vec::new();
    let (mut start, mut at) = (0, 1);
    for i in 0..clean.len() {
        if !matches!(clean[i], '{' | '}' | ';') {
            continue;
        }
        let at_rule = clean[start..i]
            .iter()
            .find(|c| !gostd::unicode::is_space(**c))
            == Some(&'@');
        // `at` is the line of the prelude's next unread character.
        let mut read = 0;
        if clean[i] == '{' && !at_rule {
            let view = &mut clean[start..i];
            blank_pseudos(view);
            let mut j = 0;
            while j < view.len() {
                let Some(end) = token_end(view, j) else {
                    j += 1;
                    continue;
                };
                at += view[read..j].iter().filter(|c| **c == '\n').count() as i64;
                read = j;
                let mut name = String::new();
                let mut token = view[j..end].iter();
                while let Some(&c) = token.next() {
                    name.push(match c {
                        '\\' => token.next().copied().unwrap_or(c),
                        _ => c,
                    });
                }
                found.push((name, at));
                j = end;
            }
        }
        // Blanking keeps newlines, so the rest of the prelude counts the same.
        at += clean[start + read..=i]
            .iter()
            .filter(|c| **c == '\n')
            .count() as i64;
        start = i + 1;
    }
    found
}
