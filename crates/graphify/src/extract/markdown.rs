//! Port of `markdown.go`: the regexp-based Markdown extractor. Filled by
//! graphify-rs-ihc.17.

use crate::fasthash::HashSet;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::LazyLock;

use gostd::regexp::Regexp;
use gostd::strings::{to_lower, trim_space};

use super::builder::{go_text, itoa};
use super::extract::{MdRef, Result};
use crate::idutil::make_id;
use crate::model::{Attributes, Confidence, Edge, Loc, NODE_KIND, Node, Relation, file_of, line};

/// Go `mdLink`: an inline link `[text](target)`; the target is `<...>` or runs to the first
/// space or `)`. With the first group it is an image embed, no link (#872).
static MD_LINK: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"(!)?\[[^\]]*\]\((?:<([^<>]+)>|([^)\s]+))"));

/// The longest path of a file, in bytes: a longer text names none, and is not copied for each use.
pub(super) const MAX_PATH: usize = 1024;

/// Upstream `IMAGE_EXTENSIONS`.
const IMAGE_EXTS: [&str; 6] = [".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg"];

/// Upstream `_MD_IMAGE_RE`: an inline image embed. Its own pattern, so that the image in
/// `[![alt](a.png)](url)` is found too.
static MD_IMAGE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"!\[[^\]]*\]\(\s*(?:<([^<>]+)>|([^)\s]+))"));

/// Go `mdRefDef`: a reference definition `[label]: target` at the start of a line.
static MD_REF_DEF: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"^\s{0,3}\[([^\]]+)\]:\s*<?([^\s>]+)>?"));
/// `[text][label]` and `[label][]`; with the first group an image embed.
static MD_REF_USE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"(!)?\[([^\]]*)\]\[([^\]]*)\]"));
/// #934: one pair of brackets; with the first group an image embed or no link.
static MD_BRACKET: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"([!\\])?\[([^\[\]]+)\]"));

/// Go `mdWikilink`: a `[[target]]` wikilink, without its `#section` or `|alias`.
static MD_WIKILINK: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"\[\[([^\]|#\\]+)\\?(?:[#|][^\]]*)?\]\]"));

/// Upstream `_MD_PREDICATE_RE` (#872): all the text of a line before a wikilink that has a
/// predicate, `predicate:: [[target]]`.
static MD_PREDICATE: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::must_compile(r"^\s*(?:[-*+]\s+)?([\p{L}\p{N}_][\p{L}\p{N}_.-]*)::\s*$")
});

/// CommonMark ATX heading (D-115): up to 3 spaces of indent, 1-6 `#`, then a space or the end.
static MD_HEADING: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"^ {0,3}(#{1,6})(?:[ \t]+(.*?))?[ \t]*$"));

/// An opening or closing code fence: the fence char and its run length, plus the rest of the
/// line.
fn fence(line: &str) -> Option<(u8, usize, &str)> {
    let t = line.trim_start_matches(gostd::unicode::is_space);
    let c = *t.as_bytes().first().filter(|c| matches!(c, b'`' | b'~'))?;
    let n = t.bytes().take_while(|&b| b == c).count();
    (n >= 3).then(|| (c, n, &t[n..]))
}

/// The block a line is read in: an open code fence (its char and length), or an open HTML
/// comment (#872, upstream `_html_comment_opens`).
#[derive(Default)]
struct Block {
    fence: Option<(u8, usize)>,
    comment: bool,
}

impl Block {
    /// `None` for a line of a fenced code block, else whether the line can be a heading: a line
    /// of an HTML comment is prose only.
    fn read(&mut self, line: &str) -> Option<bool> {
        if self.comment {
            self.comment = !line.contains("-->");
            return Some(false);
        }
        // D-115: a fence closes only on the same char, at least as long, with nothing after it.
        if let Some((oc, on)) = self.fence {
            if fence(line)
                .is_some_and(|(c, k, rest)| c == oc && k >= on && trim_space(rest).is_empty())
            {
                self.fence = None;
            }
            return None;
        }
        // a backtick fence's info string has no backtick (else it is an inline span)
        if let Some((c, k, rest)) = fence(line)
            && (c == b'~' || !rest.contains('`'))
        {
            self.fence = Some((c, k));
            return None;
        }
        // Closed on its own line (`<!-->` too), a comment opens no block.
        let t = line.trim_start_matches(' ');
        self.comment = line.len() - t.len() <= 3 && t.starts_with("<!--") && !t.contains("-->");
        Some(!self.comment)
    }
}

/// Go `mdCodeSpan`: an inline `code` span.
static MD_CODE_SPAN: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile("`([^`\n]+)`"));

/// Go `extractMarkdown` (no parse, so no parse budget).
/// D-421: upstream's `node_kind`, under `attributes`.
fn kind(k: &str) -> Attributes {
    [(NODE_KIND, k)].into_iter().collect()
}

pub(crate) fn extract_markdown(rel: &str, src: &[u8]) -> Result {
    let rel_f = file_of(rel);
    let ext = gostd::filepath::ext(rel);
    let concept_id = make_id(&[rel.strip_suffix(ext).unwrap_or(rel)]);

    let s = go_text(src);
    let s: &str = &s;
    let (fm, body) = split_frontmatter(s);
    let file_type = match fm.get("type").map(String::as_str) {
        None | Some("") => "document".to_string(),
        Some(t) => t.to_string(),
    };
    // D-196: upstream labels the page by its file name; the frontmatter title is not used.
    let label = gostd::filepath::base(rel);

    let mut res = Result::default();
    res.nodes.push(Node {
        id: (&concept_id).into(),
        label: label.into(),
        file_type: file_type.into(),
        source_file: rel.into(),
        source_location: "L1".into(),
        computed_name: computed_meta(&fm).into(),
        attributes: kind("page"),
    });

    // body is an exact suffix of s, so the count of newlines dropped with the frontmatter is the
    // offset that keeps heading/reference lines file-absolute.
    let offset = s[..s.len() - body.len()].matches('\n').count();

    let mut seen: HashSet<String> = HashSet::from_iter([concept_id.clone()]);
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut block = Block::default();
    let mut defs_block = Block::default();
    let mut ref_defs: BTreeMap<String, String> = body
        .split('\n')
        .filter(|l| defs_block.read(l).is_some())
        .filter_map(|l| MD_REF_DEF.find_string_submatch(l))
        .map(|m| (to_lower(m[1].unwrap_or("")), m[2].unwrap_or("").to_string()))
        .collect();
    // The last definition of a label counts, also where its target is too long.
    ref_defs.retain(|_, target| target.len() <= MAX_PATH);

    // #934: the links in the frontmatter (`related: "[[plan]]"`) are the page's.
    for (i, line_text) in s.split('\n').take(offset).enumerate() {
        let loc = line(i as i64 + 1);
        add_links(&mut res.md_refs, &concept_id, rel, line_text, loc);
        add_ref_uses(
            &mut res.md_refs,
            &concept_id,
            rel,
            line_text,
            loc,
            &ref_defs,
        );
    }

    let mut body_lines = body.split('\n').enumerate().peekable();
    while let Some((i, line_text)) = body_lines.next() {
        let n = (offset + i + 1) as i64;
        let loc = line(n);
        let Some(markdown) = block.read(line_text) else {
            continue;
        };

        // References anywhere in the doc (scanned on heading lines too). Inline `code` spans are
        // candidate references to a bare symbol name.
        let refs = &mut res.md_refs;
        add_links(refs, &concept_id, rel, line_text, loc);
        if let Some(m) = MD_REF_DEF.find_string_submatch(line_text) {
            add_ref(refs, &concept_id, rel, m[2].unwrap_or(""), loc, false);
            if let Some(r) = refs.last_mut() {
                r.definition = true;
            }
        }
        add_ref_uses(refs, &concept_id, rel, line_text, loc, &ref_defs);
        if !ref_defs.is_empty() {
            for label in shortcuts(line_text, body_lines.peek().map_or("", |(_, l)| l)) {
                add_ref_use(refs, &concept_id, rel, &label, loc, &ref_defs);
            }
        }
        for m in MD_CODE_SPAN.find_all_string_submatch(line_text, -1) {
            let sym = trim_space(m[1].unwrap_or(""));
            if !sym.is_empty() && !sym.contains([' ', '\t']) {
                add_ref(refs, &concept_id, rel, sym, loc, false);
            }
        }

        let Some((level, title)) = heading_of(line_text).filter(|_| markdown) else {
            continue;
        };
        let title = title.as_str();
        let mut hid = make_id(&[&concept_id, title]);
        if seen.contains(&hid) {
            // disambiguate a repeated heading title by its line
            hid = make_id(&[&concept_id, title, &itoa(n)]);
        }
        if seen.insert(hid.clone()) {
            res.nodes.push(Node {
                id: (&hid).into(),
                label: title.into(),
                file_type: "document".into(),
                attributes: kind("heading"),
                source_file: rel.into(),
                source_location: loc.to_string().into(),
                ..Node::default()
            });
        }
        // Pop headings at the same or a deeper level, then hang this heading off its nearest
        // shallower ancestor (or the concept node for a top heading).
        while stack.last().is_some_and(|(l, _)| *l >= level) {
            stack.pop();
        }
        let parent = stack.last().map_or(&concept_id, |(_, id)| id).clone();
        res.edges.push(Edge {
            source: parent.into(),
            target: (&hid).into(),
            relation: Relation::CONTAINS,
            confidence: Confidence::EXTRACTED,
            source_file: rel_f,
            source_location: loc,
            ..Edge::default()
        });
        stack.push((level, hid));
    }
    res
}

/// An ATX heading line as its level and title (closing `#` run stripped); `None` for a line that
/// is no heading or has an empty title.
fn heading_of(line_text: &str) -> Option<(usize, String)> {
    let m = MD_HEADING.find_string_submatch(line_text)?;
    let level = m[1].unwrap_or("").len();
    let mut title = trim_space(m[2].unwrap_or(""));
    // strip a closing `#` run (all of the title, or preceded by a space or tab)
    let stripped = title.trim_end_matches('#');
    if stripped.is_empty() || stripped.ends_with([' ', '\t']) {
        title = trim_space(stripped);
    }
    (!title.is_empty()).then(|| (level, title.to_string()))
}

/// The headings [`extract_markdown`] turns into nodes, as `(file-absolute line, level, title)`:
/// ATX headings outside frontmatter, code fences and HTML comments (the `section` command reads them back).
pub(crate) fn headings(s: &str) -> Vec<(usize, usize, String)> {
    let (_, body) = split_frontmatter(s);
    let offset = s[..s.len() - body.len()].matches('\n').count();
    let mut out = Vec::new();
    let mut block = Block::default();
    for (i, line_text) in body.split('\n').enumerate() {
        if block.read(line_text) == Some(true)
            && let Some((level, title)) = heading_of(line_text)
        {
            out.push((offset + i + 1, level, title));
        }
    }
    out
}

/// Records the inline links, image embeds and wikilinks of a line.
fn add_links(refs: &mut Vec<MdRef>, from_id: &str, rel: &str, line_text: &str, loc: Loc) {
    for m in MD_LINK.find_all_string_submatch(line_text, -1) {
        if m[1].is_some() {
            continue;
        }
        let target = format!("{}{}", m[2].unwrap_or(""), m[3].unwrap_or(""));
        add_ref(refs, from_id, rel, &target, loc, false);
    }
    for m in MD_IMAGE.find_all_string_submatch(line_text, -1) {
        let target = format!("{}{}", m[1].unwrap_or(""), m[2].unwrap_or(""));
        let target = target.split(['#', '?']).next().unwrap_or("");
        let ext = to_lower(gostd::filepath::ext(target));
        if IMAGE_EXTS.contains(&ext.as_str()) {
            add_ref(refs, from_id, rel, target, loc, false);
            if let Some(r) = refs.last_mut() {
                r.embed = true;
            }
        }
    }
    let mut predicate = MD_WIKILINK
        .find_string_index(line_text)
        .and_then(|(at, _)| MD_PREDICATE.find_string_submatch(&line_text[..at]))
        .and_then(|m| m[1]);
    for m in MD_WIKILINK.find_all_string_submatch(line_text, -1) {
        let had = refs.len();
        add_ref(refs, from_id, rel, m[1].unwrap_or(""), loc, true);
        if let (Some(p), Some(r)) = (predicate.take(), refs.get_mut(had)) {
            r.predicate = p.to_string();
        }
    }
}

/// #567 (upstream `evidence_owner`): a reference used in a line is evidence there, though its
/// definition line lies in another section.
fn add_ref_uses(
    refs: &mut Vec<MdRef>,
    from_id: &str,
    rel: &str,
    line_text: &str,
    loc: Loc,
    ref_defs: &BTreeMap<String, String>,
) {
    for m in MD_REF_USE.find_all_string_submatch(line_text, -1) {
        if m[1].is_some() {
            continue;
        }
        let label = m[3].filter(|l| !l.is_empty()).or(m[2]).unwrap_or("");
        add_ref_use(refs, from_id, rel, label, loc, ref_defs);
    }
}

/// Records the use of the reference `label`, if it is defined.
fn add_ref_use(
    refs: &mut Vec<MdRef>,
    from_id: &str,
    rel: &str,
    label: &str,
    loc: Loc,
    ref_defs: &BTreeMap<String, String>,
) {
    if let Some(target) = ref_defs.get(&to_lower(label)) {
        add_ref(refs, from_id, rel, target, loc, false);
        if let Some(r) = refs.last_mut() {
            r.cite_only = true;
        }
    }
}

/// #934: the labels of the links that [`MD_REF_USE`] does not find in `line_text`: the shortcut
/// `[label]`, and the `[label]` of a `[text][label]` whose text begins on the line before. A pair
/// of brackets can end on the `next` line.
fn shortcuts(line_text: &str, next: &str) -> Vec<String> {
    let mut out = Vec::new();
    if !line_text.contains('[') || MD_REF_DEF.match_string(line_text) {
        return out;
    }
    let line_text = line_text.trim_end_matches(gostd::unicode::is_space);
    let mut text = Cow::Borrowed(line_text);
    if line_text.rfind('[') > line_text.rfind(']') {
        let next = next.trim_start_matches(gostd::unicode::is_space);
        text = format!("{line_text} {next}").into();
    }
    let code = MD_CODE_SPAN.find_all_string_index(&text, -1);
    let mut end = 0;
    for m in MD_BRACKET.find_all_submatch_index(text.as_bytes(), -1) {
        let (Some((from, to)), Some((a, b))) = (m[0], m[2]) else {
            continue;
        };
        // The label of a full reference or image, whose text is on this line.
        let is_label = from == end && end > 0;
        end = to;
        let rest = &text[to..];
        // The text of an inline link or of a full reference.
        let is_text = rest.starts_with('(') || rest.starts_with('[') && !rest.starts_with("[]");
        let in_code = code[..code.partition_point(|&(s, _)| s < from)]
            .last()
            .is_some_and(|c| from < c.1);
        if m[1].is_none() && !is_label && !is_text && !in_code && from < line_text.len() {
            out.push(text[a..b].to_string());
        }
    }
    out
}

/// Go `addRef`: records `target`, trimmed, as an MDRef of the concept node unless it is empty.
fn add_ref(refs: &mut Vec<MdRef>, from_id: &str, rel: &str, target: &str, loc: Loc, wiki: bool) {
    let target = trim_space(target);
    if !target.is_empty() {
        refs.push(MdRef {
            from_id: from_id.to_string(),
            target: target.to_string(),
            file: rel.to_string(),
            loc,
            wiki,
            cite_only: false,
            definition: false,
            predicate: String::new(),
            embed: false,
        });
    }
}

/// Go `splitFrontmatter`: the flat keys of a leading `---` YAML block, closed by `---` or `...`
/// (#934), and the body after it (an
/// exact suffix of `src`). With no block, or an unterminated one, no keys and all of `src`.
pub(crate) fn split_frontmatter(src: &str) -> (BTreeMap<String, String>, &str) {
    let mut fm = BTreeMap::new();
    let mut lines = src.split('\n');
    let first = lines.next().unwrap_or("");
    if first.trim_end_matches([' ', '\t', '\r']) != "---" {
        return (fm, src);
    }
    // `end` is the offset of the '\n' after the current line (Go joins lines[i+1:] with "\n",
    // which is the suffix of src after that newline).
    let mut end = first.len();
    for l in lines {
        let start = end + 1;
        end = start + l.len();
        let l = l.trim_end_matches([' ', '\t', '\r']);
        if matches!(l, "---" | "...") {
            return (fm, src.get(end + 1..).unwrap_or(""));
        }
        let Some((key, val)) = l.split_once(':') else {
            continue;
        };
        fm.insert(
            trim_space(key).to_string(),
            unquote_fm(trim_space(val)).to_string(),
        );
    }
    // Unterminated frontmatter: treat the whole source as body.
    (BTreeMap::new(), src)
}

/// Go `computedMeta`: the description and the tags (without `[]`), space-joined.
fn computed_meta(fm: &BTreeMap<String, String>) -> String {
    let mut parts: Vec<&str> = Vec::with_capacity(2);
    if let Some(d) = fm.get("description").filter(|d| !d.is_empty()) {
        parts.push(d);
    }
    if let Some(t) = fm.get("tags").filter(|t| !t.is_empty()) {
        parts.push(t.trim_matches(['[', ']']));
    }
    parts.join(" ")
}

/// Go `unquoteFM`: strips matching surrounding single or double quotes.
fn unquote_fm(s: &str) -> &str {
    let b = s.as_bytes();
    if b.len() >= 2 && b[0] == b[b.len() - 1] && (b[0] == b'"' || b[0] == b'\'') {
        return &s[1..s.len() - 1];
    }
    s
}

#[cfg(test)]
#[path = "tests/markdown.rs"]
mod markdown_tests;

#[cfg(test)]
#[path = "tests/upstream_markdown_code_spans.rs"]
mod upstream_markdown_code_spans_tests;
