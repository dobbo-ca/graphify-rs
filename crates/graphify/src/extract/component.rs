//! Port of `component.go`.
//!
//! Single-file components (.vue/.svelte/.astro) wrap a JS/TS script region in markup a JS
//! grammar cannot parse. Feeding the whole file to the parser yields a top-level ERROR node,
//! so defs and imports are silently dropped. Instead we mask every non-script region with
//! blanks (newlines preserved so line numbers stay accurate) and run the existing JS/TS
//! extractor over the masked source, then a regex pass recovers dynamic `import('…')` calls
//! the AST does not edge (including template-layer imports the mask blanked out). Mirrors
//! upstream extract_vue/extract_svelte/extract_astro.

use std::sync::LazyLock;

use arborist::Language;
use gostd::regexp::Regexp;
use gostd::strings::to_lower;

use super::builder::go_text;
use super::extract::{DYN_IMPORT, Imp, Result};
use super::javascript::extract_js;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Loc, file_of, line as model_line, rel as relation};

/// Go `componentScriptRE`: matches a <script> block, capturing its open tag, body, and close
/// tag. The open-tag matcher skips over quoted attribute values so a `>` inside one (e.g.
/// `<script setup lang="ts" generic="T extends A<B>">`) does not prematurely end the tag.
static COMPONENT_SCRIPT_RE: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::must_compile(r#"(?i)(<script\b(?:"[^"]*"|'[^']*'|[^>"'])*>)([\s\S]*?)(</script\s*>)"#)
});

/// Go `componentScriptLangRE`: reads the declared `lang` from a script open tag.
static COMPONENT_SCRIPT_LANG_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r#"(?i)\blang\s*=\s*['"]?([A-Za-z]+)['"]?"#));

/// Go `astroFrontmatterRE`: matches the leading `---\n…\n---` TypeScript frontmatter fence of
/// an .astro file, capturing the code between the fences.
static ASTRO_FRONTMATTER_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"\A\s*---\s*\r?\n([\s\S]*?)\r?\n---\s*(?:\r?\n|\z)"));

/// Go `dynamicImportRE`: matches a dynamic `import('…')` specifier.
static DYNAMIC_IMPORT_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r#"import\(\s*['"]([^'"]+)['"]\s*\)"#));

/// Go `extractComponent`: extracts a single-file component. `is_astro` also keeps the leading
/// `---…---` frontmatter fence as a script region. `None` when the parse budget stops the parse
/// (see `builder`).
pub(crate) fn extract_component(rel: &str, src: &[u8], is_astro: bool) -> Option<Result> {
    let (masked, lang) = mask_component_script(src, is_astro);
    let mut res = extract_js(rel, &masked, component_lang_ptr(&lang))?;

    dynamic_imports(&mut res, rel, src);
    Some(res)
}

/// Regex fallback for dynamic imports the AST never reaches, whether they live in the script
/// body or the template layer the mask blanked out.
fn dynamic_imports(res: &mut Result, rel: &str, src: &[u8]) {
    let file_id = make_id(&[rel]);
    let mut line_of = lines(src);
    for m in DYNAMIC_IMPORT_RE.find_all_submatch_index(src, -1) {
        let (Some((at, _)), Some((s0, s1))) = (m[0], m[1]) else {
            continue;
        };
        let spec = go_text(&src[s0..s1]).into_owned();
        // upstream drops an empty package name
        if spec.starts_with('/') {
            continue;
        }
        if spec.is_empty() {
            continue;
        }
        res.imps.push(Imp {
            file_id: file_id.clone(),
            file: rel.to_string(),
            spec,
            loc: line_of(at),
            dynamic: DYN_IMPORT,
            ..Imp::default()
        });
    }
}

/// Upstream `_EJS_INCLUDE_RE`: `<%- include('partial') %>`.
static EJS_INCLUDE_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r#"<%(?:_|[-=])?\s*include\s*\(\s*['"]([^'"]+)['"]"#));

/// Upstream `_NON_JS_SCRIPT_TYPE_RE` has a look-ahead; this takes the `type` value.
static SCRIPT_TYPE_RE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r#"(?i)\btype\s*=\s*["']?([^\s"'>]*)"#));

/// The target of an `includes` edge until resolve knows the corpus files (#424).
pub(super) const EJS_INCLUDE: &str = "ejs_include:";

/// Upstream `extract_ejs` (#424): the scriptlets and `<script>` bodies of an EJS template, read
/// as TypeScript, its dynamic imports, and an `includes` edge per `include()`.
pub(crate) fn extract_ejs(rel: &str, src: &[u8]) -> Option<Result> {
    let masked = mask_ejs(src);
    let mut res = extract_js(rel, &masked, component_lang_ptr("ts"))?;
    dynamic_imports(&mut res, rel, src);
    let mut line_of = lines(src);
    for m in EJS_INCLUDE_RE.find_all_submatch_index(src, -1) {
        let (Some((at, _)), Some((s0, s1))) = (m[0], m[1]) else {
            continue;
        };
        res.edges.push(Edge {
            source: make_id(&[rel]).into(),
            target: format!("{EJS_INCLUDE}{}", go_text(&src[s0..s1])).into(),
            relation: relation("includes"),
            confidence: Confidence::EXTRACTED,
            source_file: file_of(rel),
            source_location: line_of(at),
            ..Edge::default()
        });
    }
    Some(res)
}

/// Upstream `_ejs_mask_non_script`: keeps the bodies of `<% %>`, `<%_ %>` and of JavaScript
/// `<script>` blocks; all else becomes spaces, the line breaks stay. An output tag inside a
/// script reads as `0`, so the statement around it still parses.
fn mask_ejs(src: &[u8]) -> Vec<u8> {
    const KEEP: u8 = 1;
    const OUTPUT: u8 = 2;
    let n = src.len();
    let mut mark = vec![0u8; n];
    for m in COMPONENT_SCRIPT_RE.find_all_submatch_index(src, -1) {
        let (Some((o0, o1)), Some((b0, b1))) = (m[1], m[2]) else {
            continue;
        };
        let other = SCRIPT_TYPE_RE
            .find_submatch(&src[o0..o1])
            .and_then(|t| t[1])
            .is_some_and(|t| {
                !["module", "text/javascript", "application/javascript"]
                    .contains(&to_lower(&go_text(t)).as_str())
            });
        if !other {
            mark[b0..b1].fill(KEEP);
        }
    }
    let find = |from: usize, two: &[u8]| {
        let at = src.get(from..)?.windows(2).position(|w| w == two)?;
        Some(from + at)
    };
    let mut i = 0;
    while let Some(j) = find(i, b"<%") {
        // `<%%` is a literal `<%`
        if src.get(j + 2) == Some(&b'%') {
            mark[j..(j + 3).min(n)].fill(0);
            i = j + 3;
            continue;
        }
        let Some(close) = find(j + 2, b"%>") else {
            break;
        };
        mark[j..j + 2].fill(0);
        mark[close..close + 2].fill(0);
        // the `-` or `_` of `-%>` and `_%>` is whitespace slurp, not code
        let slurp = close > j + 2 && matches!(src[close - 1], b'-' | b'_');
        match src[j + 2] {
            b'=' | b'-' if j + 2 < close => {
                for m in &mut mark[j + 2..close] {
                    if *m == KEEP {
                        *m = OUTPUT;
                    }
                }
            }
            b'#' => mark[j..close + 2].fill(0),
            c => {
                // `<%_` is the whitespace slurp, not code
                let body = if c == b'_' { j + 3 } else { j + 2 };
                mark[j + 2..body.min(close)].fill(0);
                if body < close {
                    mark[body..close].fill(KEEP);
                }
            }
        }
        if slurp {
            mark[close - 1] = 0;
        }
        i = close + 2;
    }
    let mut in_output = false;
    src.iter()
        .zip(mark)
        .map(|(&c, m)| {
            let out = match m {
                _ if c == b'\n' || c == b'\r' => c,
                KEEP => c,
                OUTPUT if !in_output => b'0',
                _ => b' ',
            };
            in_output = m == OUTPUT && c != b'\n' && c != b'\r';
            out
        })
        .collect()
}

/// Go `maskComponentScript`: blanks everything outside script regions, replacing each
/// non-newline byte with a space so the JS/TS grammar sees only the script while preserved \r/\n
/// keep line numbers accurate. It returns the masked source and the first script block's
/// declared lang (lowercased, "" when unset). For .astro the leading frontmatter fence is also
/// kept.
fn mask_component_script(src: &[u8], is_astro: bool) -> (Vec<u8>, String) {
    let mut masked: Vec<u8> = src
        .iter()
        .map(|&c| if c == b'\n' || c == b'\r' { c } else { b' ' })
        .collect();
    if is_astro
        && let Some(m) = ASTRO_FRONTMATTER_RE.find_submatch_index(src)
        && let Some((a, b)) = m[1]
    {
        masked[a..b].copy_from_slice(&src[a..b]);
    }
    let mut lang = String::new();
    for m in COMPONENT_SCRIPT_RE.find_all_submatch_index(src, -1) {
        let (Some((o0, o1)), Some((b0, b1))) = (m[1], m[2]) else {
            continue;
        };
        // script body, verbatim
        masked[b0..b1].copy_from_slice(&src[b0..b1]);
        if lang.is_empty()
            && let Some(lm) = COMPONENT_SCRIPT_LANG_RE.find_submatch(&src[o0..o1])
            && let Some(l) = lm[1]
        {
            lang = to_lower(&go_text(l));
        }
    }
    (masked, lang)
}

/// Go `componentLangPtr`: picks the grammar for a script block's declared lang: TS for `ts`,
/// TSX for `tsx`, else JS (js/jsx/unset). TS is a superset of JS, so JS is a safe default for a
/// script that declares no lang.
fn component_lang_ptr(lang: &str) -> &'static Language {
    match lang {
        "ts" => arborist_grammars::typescript::language(),
        "tsx" => arborist_grammars::tsx::language(),
        _ => arborist_grammars::javascript::language(),
    }
}

/// Go `lineOf`: the 1-based line of a byte offset in `src`. Counted from the offset before, as each
/// caller asks in order.
fn lines(src: &[u8]) -> impl FnMut(usize) -> Loc {
    let (mut at, mut line) = (0, 1);
    move |off| {
        line += src[at..off].iter().filter(|&&c| c == b'\n').count() as i64;
        at = off;
        model_line(line)
    }
}

#[cfg(test)]
#[path = "tests/component.rs"]
mod component_tests;
