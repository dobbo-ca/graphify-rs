//! SQL (`.sql`) as upstream 0.9.133 `extractors/sql.py`: tables, views, routines, triggers and
//! indexes of the tree-sitter-sql grammar, and a text scan for what the grammar cannot parse.
//! Python's lookarounds, which `gostd::regexp` lacks, are checks on the match here. [`bind_stubs`]
//! is the SQL part of upstream `_rewire_unique_stub_nodes`; D-970. [`bind_schemas`] gives each
//! schema one node that contains the objects named in it (D-972).

use crate::fasthash::{HashMap, HashSet};
use crate::idutil::label_name;
use std::borrow::Cow;
use std::sync::LazyLock;

use arborist::Node;
use gostd::regexp::Regexp;
use gostd::strings::{fields, to_lower, to_upper, to_valid_utf8, trim_space};
use gostd::unicode::{is_letter, is_number, is_space};

use super::builder::{Builder, parse_root};
use super::extract::Result;
use crate::idutil::make_id;
use crate::langfamily;
use crate::model::{Confidence, Edge, Loc, Node as GraphNode, Relation, line, rel};

/// One name part: double-quoted, T-SQL bracketed (`]]` is a literal `]`) or bare.
const PART: &str = r#"(?:"(?:[^"\n]|"")+"|\[(?:[^\]\n]|\]\])+\]|[\p{L}\p{N}_$]+)"#;

/// A `CREATE SCHEMA` up to the name, which is the group; a backticked name can hold what `IDENT`
/// cannot.
const CREATE_SCHEMA: &str = r"CREATE\s+(?:OR\s+(?:REPLACE|ALTER)\s+)?(?:(?:TRANSIENT|EXTERNAL)\s+)?SCHEMA\s+(?:IF\s+NOT\s+EXISTS\s+)?(?:AUTHORIZATION\s+)?((?:`[^`\n]+`|IDENT)(?:\s*\.\s*`[^`\n]+`)*)";

/// A `CREATE TRIGGER` up to the name, which is the group.
const CREATE_TRIGGER: &str = r"\bCREATE\s+(?:OR\s+(?:REPLACE|ALTER)\s+)?(?:(?:NON)?EDITIONABLE\s+)?TRIGGER\s+(?:IF\s+NOT\s+EXISTS\s+)?(IDENT)";

/// The characters of Python's `\s`; RE2's is ASCII, without `\v`.
const SPACE: &str = r"\t-\r\x1c-\x1f \x{85}\p{Z}";

/// A pattern with `NONWORD` (`\W`), `WORD` (Python's `[\w$]`), `IDENT` (a dotted name) and `TABLE` (a name with
/// an optional dblink suffix) filled in, and `\s` as Python reads it.
fn re(pattern: &str) -> Regexp {
    let ident = format!(r"{PART}(?:\s*\.\s*{PART})*");
    let link = r#"(?:@(?:"(?:[^"\n]|"")+"|\[(?:[^\]\n]|\]\])+\]|[\p{L}\p{N}_$.]+))"#;
    let table = format!("{ident}(?:{link})?");
    Regexp::must_compile(
        &pattern
            .replace("NONWORD", r"[^\p{L}\p{N}_]")
            .replace("WORD", r"[\p{L}\p{N}_$]")
            .replace("IDENT", &ident)
            .replace("TABLE_NAME", &table)
            .replace(r"\s", &format!("[{SPACE}]"))
            .replace(r"\S", &format!("[^{SPACE}]")),
    )
}

macro_rules! patterns {
    ($($name:ident = $pattern:expr;)*) => {
        $(static $name: LazyLock<Regexp> = LazyLock::new(|| re($pattern));)*
    };
}

/// What marks a schema node and its edge to an object until [`bind_schemas`], so that no name
/// resolution before it sees them: the node's `file_type` and the edge's relation.
const SCHEMA_MARK: &str = "sql_schema";
/// No [`make_id`] id holds a `:`, so a schema id is no table, file or symbol.
const SCHEMA_ID: &str = "sql:schema:";

/// Whether `id` is a schema node, also with the prefix of a merged graph.
pub(crate) fn is_schema_id(id: &str) -> bool {
    id.contains(SCHEMA_ID)
}

patterns! {
    NAME_PART = &format!("`[^`\n]+`|{PART}");
    SCHEMA_DDL = &format!(r"(?i)\b{CREATE_SCHEMA}");
    // T-SQL cannot run CREATE SCHEMA inside a batch, so scripts put it in a string.
    SCHEMA_EXEC = &format!(r"(?i)\bEXEC(?:UTE)?\s*(?:IMMEDIATE\s+)?\(?\s*(?:(?:\[?sys\]?\s*\.\s*)?\[?sp_executesql\]?\s+)?N?'\s*{CREATE_SCHEMA}");
    DOTTED = r"^IDENT";
    ROUTINE = r"(?i)\bCREATE\s+(?:OR\s+(?:REPLACE|ALTER)\s+)?(?:(?:NON)?EDITIONABLE\s+)?(?:FUNCTION|PROC(?:EDURE)?)\s+(?:IF\s+NOT\s+EXISTS\s+)?(IDENT)";
    TRIGGER_HEAD = &format!("(?i){CREATE_TRIGGER}");
    TRIGGER = &format!(r"(?is){CREATE_TRIGGER}(?:\b|.*?NONWORD)ON\s+(IDENT)");
    TABLE = r"(?i)\bCREATE\s+(?:OR\s+(?:REPLACE|ALTER)\s+)?TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?(IDENT)";
    PACKAGE = r"(?i)\bCREATE\s+(?:OR\s+REPLACE\s+)?(?:(?:NON)?EDITIONABLE\s+)?PACKAGE\s+(BODY\s+)?(?:IF\s+NOT\s+EXISTS\s+)?(IDENT)";
    BODY_END = r"(?im)^[ \t]*(?:GO(?:[ \t]+\p{Nd}+)?[ \t\r]*;?[ \t\r]*$|CREATE|ALTER)";
    TEMP_TABLE = r"(?i)^\s+TABLE\s+[#@]";
    BODY_READ = r"(?i)\b(?:FROM|JOIN)\s+(TABLE_NAME)";
    BODY_WRITE = r"(?i)\b(INSERT(?:\s+INTO)?|UPDATE(?:\s+TOP\s*\([^()]*\))?|DELETE(?:\s+TOP\s*\([^()]*\))?(?:\s+FROM)?|MERGE(?:\s+INTO)?|INTO)\s+(TABLE_NAME)";
    BODY_COMMA_TABLE = r"(?i)^\s*,\s*(TABLE_NAME)";
    BODY_ALIAS = r"(?i)^\s+(?:AS\s+)?([A-Za-z_]WORD*)";
    CTE = r"(?i)(?:\bWITH\s+(?:RECURSIVE\s+)?|,\s*)(WORD+)\s*(?:\([^()]*\))?\s+AS\s*\(";
    EVENT = r"(?i)(?:(?:^|NONWORD)(?:ON|FOR|AFTER|BEFORE|OF)|,)\s*$";
    FROM_NOT_TABLE = r"(?i)(?:(?:^|NONWORD)(?:EXTRACT|TRIM|SUBSTRING|OVERLAY|POSITION)\s*\([^()]*|(?:^|NONWORD)DISTINCT\s+|(?:^|NONWORD)FETCH\s+(?:NEXT|PRIOR|FIRST|LAST|(?:ABSOLUTE|RELATIVE)\s+\S+)\s+)$";
    PLSQL_BLOCK = r#"(?i)(?:(?:PROCEDURE|FUNCTION)\s+("(?:[^"\n]|"")+"|[\p{L}\p{N}_$#]+)|(BEGIN|CASE)|END(?:\s+(IF|LOOP)|\s+CASE)?)"#;
    PLSQL_HEAD_END = r"(?i);|IS|AS";
    PLSQL_CALL_SPEC = r"(?i)^\s*(?:LANGUAGE|EXTERNAL)\b";
    GO_LINE = r"(?im)^[ \t]*(GO(?:[ \t]+\p{Nd}+)?)[ \t\r]*;?[ \t\r]*$";
    COLUMN_REFERENCES = r"(?i)\bREFERENCES\s+(WORD+)";
    CREATE_TABLE_PAREN = r"(?i)CREATE\s+TABLE\s+(WORD+)\s*\(";
    STATEMENT_START = r"(?i)(?:^|\n)(?:CREATE|SET\s+TERM|ALTER)\s";
    FB_HEAD = r"(?i)^CREATE\s+(?:OR\s+(?:REPLACE|ALTER)\s+)?(PROCEDURE|TRIGGER|FUNCTION)\s+(WORD+)";
    FB_FOR = r"(?i)\bFOR\s+(WORD+)";
    FB_READ = r"(?i)\b(?:FROM|JOIN|INTO)\s+(WORD+)";
    FB_UPDATE = r"(?i)\bUPDATE\s+(WORD+)";
}

/// Words that can follow FROM/JOIN/INTO/UPDATE without naming a table, or cannot be an alias.
const BODY_NON_TABLES: &str = "select where set dual null true false first skip rows next only \
    lateral values when then output default cascade with top statistics into as on using not \
    exists inserted deleted openquery openrowset opendatasource inner left right full cross \
    outer join group order having union except intersect option for from pivot unpivot \
    tablesample natural apply";

type Span = (usize, usize);

/// The leftmost match at or after `pos`, with the spans of its groups in `s`.
fn find(re: &Regexp, s: &str, pos: usize) -> Option<Vec<Option<Span>>> {
    let (start, _) = re.find_string_index_at(s, pos)?;
    let groups = re.find_submatch_index(&s.as_bytes()[start..])?;
    Some(
        groups
            .into_iter()
            .map(|g| g.map(|(a, b)| (a + start, b + start)))
            .collect(),
    )
}

/// Python `finditer`: every non-overlapping match `keep` accepts, giving the end it accepted. A
/// refused match is retried one character on, as a failed lookaround is. So is a keyword right
/// after a letter that is not ASCII, which RE2's `\b` takes for a boundary.
fn find_all(
    re: &Regexp,
    s: &str,
    mut pos: usize,
    mut keep: impl FnMut(&[Option<Span>]) -> Option<usize>,
) {
    while pos <= s.len() {
        let Some(m) = find(re, s, pos) else { return };
        let Some((start, _)) = m[0] else { return };
        let glued = s[start..].starts_with(|c: char| c.is_ascii_alphabetic())
            && s[..start].ends_with(|c| is_word(c) && !c.is_ascii());
        pos = match (!glued).then(|| keep(&m)).flatten() {
            Some(end) if end > start => end,
            _ => start + s[start..].chars().next().map_or(1, char::len_utf8),
        };
    }
}

fn captures(re: &Regexp, s: &str) -> Vec<Vec<Option<Span>>> {
    let mut out = Vec::new();
    find_all(re, s, 0, |m| {
        out.push(m.to_vec());
        m[0].map(|(_, end)| end)
    });
    out
}

/// The matches of `TRIGGER`. Its table can be far from the head, so it is read only for a head
/// that counts.
fn triggers(s: &str) -> Vec<Vec<Option<Span>>> {
    let mut out = Vec::new();
    find_all(&TRIGGER_HEAD, s, 0, |head| {
        // A head with no table after it is followed by none that has one.
        let m = find(&TRIGGER, s, head[0]?.0);
        let end = m
            .as_ref()
            .and_then(|m| m[0])
            .map_or(s.len(), |(_, end)| end);
        out.extend(m);
        Some(end)
    });
    out
}

fn group<'s>(s: &'s str, m: &[Option<Span>], i: usize) -> &'s str {
    m[i].map_or("", |(a, b)| &s[a..b])
}

fn is_word(c: char) -> bool {
    is_letter(c) || is_number(c) || c == '_'
}

/// Upstream `_BODY_TAIL`: the name is not a prefix of a longer one.
fn name_ends(s: &str, end: usize) -> bool {
    let rest = &s[end..];
    !rest.starts_with(|c| is_word(c) || c == '$' || c == '@')
        && !rest.trim_start_matches(is_space).starts_with('.')
}

/// The end of upstream `_BODY_END_RX`'s first match at or after `pos`, as its start.
fn body_end(masked: &str, pos: usize) -> usize {
    let mut out = masked.len();
    let mut found = false;
    find_all(&BODY_END, masked, pos, |m| {
        let (start, end) = m[0]?;
        if masked[end..].starts_with(is_word) {
            return None;
        }
        let temp = !to_upper(&masked[start..end])
            .trim_start_matches(is_space)
            .starts_with("GO")
            && TEMP_TABLE.match_string(&masked[end..]);
        if found || temp {
            return found.then_some(masked.len());
        }
        (out, found) = (start, true);
        Some(masked.len())
    });
    out
}

/// Upstream `_scan_sql`: `text` with comments and string literals blanked, byte for byte, and
/// the spans of the delimited identifiers it kept.
fn scan_sql(text: &str) -> (String, Vec<Span>) {
    let b = text.as_bytes();
    let n = b.len();
    let mut out = b.to_vec();
    let mut idents = Vec::new();
    let at = |k: usize, pair: &[u8]| b[k..].starts_with(pair);
    let line_end = |k: usize| b[k..].iter().position(|&c| c == b'\n').map_or(n, |p| k + p);
    let mut blank = |from: usize, to: usize| {
        for c in &mut out[from..to] {
            if *c != b'\n' {
                *c = b' ';
            }
        }
    };
    // The end of a quoted run from `i`: past its closer (a doubled one is an escape) and
    // `true`, or the end of the line.
    let quoted = |i: usize, closer: u8| {
        let mut j = i + 1;
        while j < n && b[j] != b'\n' {
            if b[j] == closer {
                if b.get(j + 1) == Some(&closer) {
                    j += 2;
                    continue;
                }
                return (j + 1, true);
            }
            j += 1;
        }
        (j, false)
    };
    // The end of a nesting block comment whose text starts at `j`, `depth` deep.
    let comment_end = |mut j: usize, mut depth: usize| {
        while j < n && depth > 0 {
            if at(j, b"/*") {
                depth += 1;
                j += 2;
            } else if at(j, b"*/") {
                depth -= 1;
                j += 2;
            } else {
                j += 1;
            }
        }
        j
    };
    let mut i = 0;
    while i < n {
        let c = b[i];
        if c == b'\'' {
            let (end, _) = quoted(i, b'\'');
            blank(i, end);
            i = end;
        } else if c == b'"' || c == b'[' {
            let (end, closed) = quoted(i, if c == b'"' { b'"' } else { b']' });
            let span = &b[i..end];
            if closed && !span.windows(2).any(|w| w == b"--" || w == b"/*") {
                idents.push((i, end));
                i = end;
                continue;
            }
            // A stray delimiter: blank the rest of the line, and what a `/*` on it opens.
            loop {
                let eol = line_end(i);
                let mut depth = 0usize;
                let mut k = i;
                while k < eol {
                    if at(k, b"/*") {
                        depth += 1;
                        k += 2;
                    } else if at(k, b"*/") {
                        depth = depth.saturating_sub(1);
                        k += 2;
                    } else {
                        k += 1;
                    }
                }
                blank(i, eol);
                i = eol;
                if depth == 0 {
                    break;
                }
                let end = comment_end(i, depth);
                blank(i, end);
                i = end;
                if i >= n {
                    break;
                }
            }
        } else if at(i, b"--") {
            let end = line_end(i);
            blank(i, end);
            i = end;
        } else if at(i, b"/*") {
            let end = comment_end(i + 2, 1);
            blank(i, end);
            i = end;
        } else {
            i += 1;
        }
    }
    // Blanked runs start and end at ASCII bytes, so no character is cut.
    (to_valid_utf8(&out, "\u{fffd}"), idents)
}

fn clean_part(part: &str) -> String {
    let part = part.strip_prefix('[').unwrap_or(part);
    part.strip_suffix(']').unwrap_or(part).replace("]]", "]")
}

/// The schema a qualified name (`schema.obj`, `db.schema.obj`) is in, as written. Text that is no
/// dotted name (`tempdb.dbo.#t`, a name the grammar cut) has none.
fn schema_of(name: &str) -> Option<&str> {
    // The grammar takes the opening backtick of BigQuery's `` `project.dataset.table` `` for a
    // part of the first name. With less than three parts the name may be cut at a `-`.
    let open = name.matches('`').count() == 1 && name.starts_with('`');
    let name = if open { &name[1..] } else { name };
    let (mut parts, mut end) = (Vec::new(), 0);
    for m in captures(&NAME_PART, name) {
        let (a, b) = m[0]?;
        let gap: String = name[end..a].split(is_space).collect();
        match gap.as_str() {
            "" if parts.is_empty() => {}
            "." if !parts.is_empty() => {}
            // T-SQL `db..obj` names no schema.
            ".." => parts.clear(),
            // An Oracle database link.
            "@" => break,
            _ => return None,
        }
        parts.push(&name[a..b]);
        end = b;
    }
    let rest = trim_space(&name[end..]);
    let whole = rest.is_empty() || rest.starts_with('@');
    let least = if open { 3 } else { 2 };
    (whole && parts.len() >= least).then(|| parts[parts.len() - 2])
}

/// A name part without its quotes.
fn unquote(part: &str) -> String {
    for q in ["\"", "`"] {
        if let Some(p) = part.strip_prefix(q).and_then(|p| p.strip_suffix(q)) {
            return p.replace(&q.repeat(2), q);
        }
    }
    clean_part(part)
}

/// Whether `name` is a path into the alias of a table (`FROM orders o, o.items`), so what stands
/// before its dot is no schema. `FROM hr.emp hr JOIN hr.dept` names the schema.
fn aliased<'a>(name: &str, table: impl Fn(&str) -> Option<&'a str>) -> bool {
    let first = captures(&NAME_PART, name)
        .first()
        .map(|m| to_lower(&unquote(group(name, m, 0))));
    name.contains('.')
        && first.is_some_and(|first| {
            table(&first)
                .is_some_and(|t| schema_of(t).is_none_or(|s| to_lower(&unquote(s)) != first))
        })
}

/// Upstream `_clean_ident`: the label of a name, T-SQL brackets removed.
fn clean_ident(name: &str) -> String {
    if let Some((table, link)) = name.split_once('@') {
        return format!("{}@{link}", clean_ident(table));
    }
    if !name.contains(['[', ']']) {
        return name.to_string();
    }
    let parts: Vec<String> = name
        .split('.')
        .map(trim_space)
        .map(|p| {
            if p.starts_with('"') {
                p.to_string()
            } else {
                clean_part(p)
            }
        })
        .collect();
    parts.join(".")
}

/// Upstream `_norm_ident`: the key a reference finds a definition by.
fn norm_ident(name: &str) -> String {
    let links: Vec<String> = name.split('@').map(norm_link).collect();
    links.join("@")
}

/// [`norm_ident`] of a name with no `@`.
fn norm_link(name: &str) -> String {
    let parts: Vec<String> = name
        .split('.')
        .map(trim_space)
        .map(|p| {
            let quoted = p.len() >= 2
                && ['"', '`']
                    .iter()
                    .any(|&q| p.starts_with(q) && p.ends_with(q));
            to_lower(&if quoted {
                p[1..p.len() - 1].to_string()
            } else {
                clean_part(p)
            })
        })
        .collect();
    parts.join(".")
}

/// Upstream `_go_separators`: the spans of the `GO [n]` batch separator lines.
fn go_separators(text: &str) -> Vec<Span> {
    let masked = scan_sql(text).0;
    let mut spans = Vec::new();
    for m in captures(&GO_LINE, &masked) {
        let (Some((start, end)), Some(go)) = (m[0], m[1]) else {
            continue;
        };
        let before = masked[..start]
            .trim_end_matches(is_space)
            .chars()
            .next_back();
        let after = masked[end..].trim_start_matches(is_space).chars().next();
        if before != Some(',') && !matches!(after, Some(',' | ')')) {
            spans.push(go);
        }
    }
    spans
}

/// The last `n` characters of `s`.
fn tail(s: &str, n: usize) -> &str {
    let start = s.char_indices().rev().take(n).last();
    &s[start.map_or(s.len(), |(i, _)| i)..]
}

/// Upstream `_routine_body_refs`: `(relation, table, offset)` of each table a masked routine
/// body reads or writes, and whether the table is a path into an alias. With `plsql` a bare `INTO`
/// names a variable.
fn body_refs(masked: &str, plsql: bool) -> Vec<(&'static str, String, usize, bool)> {
    let mut non_tables: HashSet<String> = fields(BODY_NON_TABLES)
        .into_iter()
        .map(str::to_string)
        .collect();
    for m in captures(&CTE, masked) {
        non_tables.insert(norm_ident(group(masked, &m, 1)));
    }
    let usable = |name: &str| !non_tables.contains(&norm_ident(name));

    let mut writes: Vec<(usize, usize, &str)> = Vec::new();
    find_all(&BODY_WRITE, masked, 0, |m| {
        let (start, end) = m[0]?;
        if !name_ends(masked, end) {
            return None;
        }
        let verb = to_upper(group(masked, m, 1));
        if plsql && verb == "INTO" {
            return Some(end);
        }
        if verb != "INTO" && EVENT.match_string(tail(&masked[..start], 30)) {
            return Some(end);
        }
        let name = group(masked, m, 2);
        if usable(name) {
            writes.push((start, end, name));
        }
        Some(end)
    });

    let mut reads: Vec<(usize, &str)> = Vec::new();
    let mut aliases: HashMap<String, &str> = HashMap::default();
    // The `writes` before a read are passed once: both lists are in source order.
    let mut w = 0;
    find_all(&BODY_READ, masked, 0, |m| {
        let (start, end) = m[0]?;
        if !name_ends(masked, end) {
            return None;
        }
        while writes.get(w).is_some_and(|&(_, e, _)| e <= start) {
            w += 1;
        }
        // The FROM right after DELETE names the write target.
        if writes.get(w).is_some_and(|&(s, _, _)| s <= start) {
            return Some(end);
        }
        if FROM_NOT_TABLE.match_string(tail(&masked[..start], 200)) {
            return Some(end);
        }
        let name = group(masked, m, 1);
        // `FROM dbo.fn_split(@x)` calls a function.
        if !usable(name) || masked[end..].trim_start_matches(is_space).starts_with('(') {
            return Some(end);
        }
        reads.push((start, name));
        let mut pos = end;
        let mut alias = |pos: &mut usize, table| {
            if let Some(am) = find(&BODY_ALIAS, &masked[*pos..], 0) {
                let alias = to_lower(group(&masked[*pos..], &am, 1));
                if !non_tables.contains(&alias) {
                    aliases.entry(alias).or_insert(table);
                    *pos += am[0].map_or(0, |(_, e)| e);
                }
            }
        };
        alias(&mut pos, name);
        if to_upper(&masked[start..end]).starts_with("FROM") {
            while let Some(cm) = find(&BODY_COMMA_TABLE, &masked[pos..], 0) {
                let (Some((_, len)), Some((a, b))) = (cm[0], cm[1]) else {
                    break;
                };
                let table = &masked[pos + a..pos + b];
                if !name_ends(masked, pos + len)
                    || !usable(table)
                    || masked[pos + len..]
                        .trim_start_matches(is_space)
                        .starts_with('(')
                {
                    break;
                }
                reads.push((pos + a, table));
                pos += len;
                alias(&mut pos, table);
            }
        }
        Some(end)
    });

    let mut refs: Vec<(usize, &'static str, String)> = reads
        .into_iter()
        .map(|(at, name)| (at, "reads_from", name.to_string()))
        .collect();
    for (at, _, name) in writes {
        let name = match aliases.get(&to_lower(name)) {
            Some(table) if !name.contains('.') => table,
            _ => name,
        };
        refs.push((at, "writes_to", name.to_string()));
    }
    refs.sort();
    refs.into_iter()
        .map(|(at, relation, name)| {
            let path = aliased(&name, |a| aliases.get(a).copied());
            (relation, name, at, path)
        })
        .collect()
}

/// A subprogram declared at package level.
struct Member<'s> {
    name: &'s str,
    at: usize,
    body: Option<Span>,
    is_def: bool,
}

/// Upstream `_package_members`: the subprograms between `start` (the end of the package name)
/// and `limit`. A member whose END is not found has no body.
fn package_members(masked: &str, start: usize, limit: usize) -> Vec<Member<'_>> {
    let s = &masked[..limit];
    // The header end found last holds for each `pos` up to it.
    let mut last: Option<(usize, Option<Span>)> = None;
    let mut head_end = |pos: usize| {
        if let Some((from, found)) = last
            && from <= pos
            && found.is_none_or(|(a, _)| pos <= a)
        {
            return found;
        }
        let mut found = None;
        find_all(&PLSQL_HEAD_END, s, pos, |m| {
            let (a, b) = m[0]?;
            let inside = |c: char| is_word(c) || matches!(c, '$' | '#');
            let word = &s[a..b] != ";"
                && (s[..a].ends_with(|c| inside(c) || c == '.') || s[b..].starts_with(inside));
            if word {
                return None;
            }
            found = Some((a, b));
            Some(s.len() + 1)
        });
        last = Some((pos, found));
        found
    };
    let mut members: Vec<Member<'_>> = Vec::new();
    let Some((a, pkg_head)) = head_end(start) else {
        return members;
    };
    if &s[a..pkg_head] == ";" {
        return members;
    }
    // Per open block: true while in a declarative part.
    let mut stack: Vec<bool> = Vec::new();
    let mut open: Option<(usize, usize)> = None;
    let mut in_init = false;
    let mut done = false;
    find_all(&PLSQL_BLOCK, s, pkg_head, |m| {
        let (a, mut b) = m[0]?;
        let inside = |c: char| is_word(c) || matches!(c, '$' | '#' | '"');
        if done {
            return Some(s.len() + 1);
        }
        if s[..a].ends_with(|c| inside(c) || matches!(c, '.' | ':')) {
            return None;
        }
        let mut suffix = m[3].is_some();
        if s[b..].starts_with(inside) {
            // `END IFX`: only the END is a word.
            if m[1].is_some() || m[2].is_some() || !s[a + 3..b].starts_with(is_space) {
                return None;
            }
            (b, suffix) = (a + 3, false);
        }
        if m[1].is_some() {
            if stack.last() == Some(&false) {
                return Some(b);
            }
            let head = head_end(b);
            let is_def = head.is_some_and(|(x, y)| &s[x..y] != ";");
            if stack.is_empty() {
                members.push(Member {
                    name: group(s, m, 1),
                    at: a,
                    body: None,
                    is_def,
                });
            }
            if let Some((_, end)) = head
                && is_def
                && !PLSQL_CALL_SPEC.match_string(&s[end..])
            {
                if stack.is_empty() {
                    open = Some((members.len() - 1, end));
                }
                stack.push(true);
            }
        } else if m[2].is_some() {
            let begin = to_upper(group(s, m, 2)) == "BEGIN";
            if begin && let Some(top @ true) = stack.last_mut() {
                *top = false;
            } else {
                in_init |= stack.is_empty() && begin;
                stack.push(false);
            }
        } else if !suffix {
            if stack.pop().is_none() || (stack.is_empty() && in_init) {
                done = true;
            } else if stack.is_empty()
                && let Some((i, body)) = open.take()
            {
                members[i].body = Some((body, a));
            }
        }
        Some(b)
    });
    members
}

fn kids(n: Node<'_>) -> Vec<Node<'_>> {
    let mut out = Vec::new();
    n.children(&mut out);
    out
}

/// Every node under `top` and `top`, parents first; no recursion, so depth costs no stack.
fn preorder<'t>(top: Node<'t>, mut f: impl FnMut(Node<'t>)) {
    let mut stack = vec![top];
    let mut buf = Vec::new();
    while let Some(n) = stack.pop() {
        f(n);
        n.children(&mut buf);
        stack.extend(buf.drain(..).rev());
    }
}

/// Whether an id can hold `name`. `_`, `$$` and the empty name of a parse error leave nothing, so
/// the id would be the file's own.
fn names(name: &str) -> bool {
    !make_id(&[name]).is_empty()
}

fn row(n: Node<'_>) -> usize {
    n.start_position().row as usize + 1
}

/// `#t` / `##t` / `@t`: a temp table or a table variable.
fn is_temp(table: &str) -> bool {
    table.trim_start_matches('[').starts_with(['#', '@'])
}

struct Sql<'s> {
    b: Builder,
    /// The file as written; the parse reads it with `GO` lines as `;`, byte for byte.
    src: &'s str,
    newlines: Vec<usize>,
    /// `norm_ident` -> node id, for reference resolution.
    tables: HashMap<String, String>,
    routines: HashMap<String, String>,
    /// Structured routine id -> line, so recovery can drop a misread duplicate.
    routine_lines: HashMap<String, usize>,
    /// Structured routines whose node holds an ERROR.
    error_routines: HashSet<String>,
    /// Dropped ids -> how many nodes and edges there were: [`Sql::sweep`] takes those out.
    dropped: HashMap<String, (usize, usize)>,
}

impl<'s> Sql<'s> {
    fn read(&self, n: Node<'_>) -> &'s str {
        &self.src[n.start_byte() as usize..n.end_byte() as usize]
    }

    fn line_at(&self, at: usize) -> usize {
        self.newlines.partition_point(|&p| p < at) + 1
    }

    fn object_ref<'t>(&self, n: Node<'t>) -> Option<Node<'t>> {
        kids(n).into_iter().find(|c| c.kind() == "object_reference")
    }

    /// The name `n` declares, unless it [`names`] nothing.
    fn name_of(&self, n: Node<'_>) -> Option<&'s str> {
        let name = self.object_ref(n).map(|c| self.read(c));
        name.filter(|name| names(name))
    }

    /// The first `object_reference` after the `keyword_references` of `n`.
    fn referenced(&self, n: Node<'_>) -> Option<&'s str> {
        kids(n)
            .into_iter()
            .skip_while(|c| c.kind() != "keyword_references")
            .find(|c| c.kind() == "object_reference")
            .map(|c| self.read(c))
    }

    fn loc(at: usize) -> Loc {
        line(at as i64)
    }

    fn push_node(&mut self, id: &str, label: &str, at: Option<usize>) {
        let (source_file, source_location) = match at {
            Some(at) => ((&self.b.file).into(), Self::loc(at).to_string().into()),
            None => Default::default(),
        };
        self.b.res.nodes.push(GraphNode {
            id: id.into(),
            label: label.into(),
            file_type: "code".into(),
            source_file,
            source_location,
            ..GraphNode::default()
        });
    }

    /// `name` is the object's name as written, which says its schema.
    fn add_node(&mut self, id: &str, label: &str, name: &str, at: usize) {
        if self.b.seen.insert(id.to_string()) {
            self.push_node(id, label, Some(at));
            self.b.contains(id, Self::loc(at));
            self.in_schema(id, name, Self::loc(at));
        }
    }

    /// The node of the schema called `part`, made on first use; `None` when `part` names nothing.
    fn schema(&mut self, part: &str, at: Option<usize>) -> Option<String> {
        if !names(part) {
            return None;
        }
        let id = format!("{SCHEMA_ID}{}", make_id(&[part]));
        if self.b.seen.insert(id.clone()) {
            self.push_node(&id, &unquote(part), at);
            if let Some(n) = self.b.res.nodes.last_mut() {
                n.file_type = SCHEMA_MARK.into();
            }
            if let Some(at) = at {
                self.b.contains(&id, Self::loc(at));
            }
        }
        Some(id)
    }

    /// The edge from the schema of a qualified `name` to `id`.
    fn in_schema(&mut self, id: &str, name: &str, at: Loc) {
        if let Some(schema) = schema_of(name).and_then(|part| self.schema(part, None)) {
            self.b.res.edges.push(Edge {
                source: schema.into(),
                target: id.into(),
                relation: rel(SCHEMA_MARK),
                confidence: Confidence::EXTRACTED,
                source_file: self.b.src,
                source_location: at,
                ..Edge::default()
            });
        }
    }

    fn add_edge(&mut self, source: &str, target: &str, relation: &str, at: usize) {
        // An empty id is a name the grammar could not read.
        if source.is_empty() || target.is_empty() {
            return;
        }
        self.b.res.edges.push(Edge {
            source: source.into(),
            target: target.into(),
            relation: rel(relation),
            confidence: Confidence::EXTRACTED,
            source_file: self.b.src,
            source_location: Self::loc(at),
            ..Edge::default()
        });
    }

    fn drop_node(&mut self, id: &str) {
        let counts = (self.b.res.nodes.len(), self.b.res.edges.len());
        self.dropped.insert(id.to_string(), counts);
        self.b.seen.remove(id);
    }

    /// Takes the dropped nodes and their edges out, all in one pass. What came after the drop stays.
    fn sweep(&mut self) {
        let dropped = &self.dropped;
        let mut i = 0;
        self.b.res.nodes.retain(|n| {
            i += 1;
            dropped
                .get(n.id.as_str())
                .is_none_or(|&(count, _)| i > count)
        });
        let mut i = 0;
        self.b.res.edges.retain(|e| {
            i += 1;
            let keep = |id: &str| dropped.get(id).is_none_or(|&(_, count)| i > count);
            keep(&e.source) && keep(&e.target)
        });
    }

    /// The node of a table named here: the definition in this file, else a node with no source
    /// file (upstream `_ref_stub`), which [`bind_stubs`] binds across files.
    fn table_ref(&mut self, name: &str) -> String {
        self.table_in(name, name)
    }

    /// [`Sql::table_ref`], where `written` says the schema.
    fn table_in(&mut self, name: &str, written: &str) -> String {
        if let Some(id) = self.tables.get(&norm_ident(name)) {
            return id.clone();
        }
        self.stub(name, written)
    }

    fn stub(&mut self, name: &str, written: &str) -> String {
        let id = make_id(&[name]);
        if !id.is_empty() && self.b.seen.insert(id.clone()) {
            self.push_node(&id, &clean_ident(name), None);
            // `SELECT .. INTO NEW.total` writes a column of the trigger's row.
            let record = ["new.", "old."]
                .iter()
                .any(|r| to_lower(written).starts_with(r));
            if !record {
                self.in_schema(&id, written, Loc::default());
            }
        }
        id
    }

    /// The statement `n`: upstream `walk`, without its recursion.
    fn statement(&mut self, n: Node<'_>) {
        let at = row(n);
        match n.kind() {
            "create_table" => {
                if let Some(name) = self.name_of(n) {
                    let id = make_id(&[&self.b.file, name]);
                    self.add_node(&id, &clean_ident(name), name, at);
                    self.tables.insert(norm_ident(name), id.clone());
                    for col in kids(n) {
                        if col.kind() == "column_definitions" {
                            self.columns(&id, col, at);
                        }
                    }
                }
            }
            "create_view" => {
                if let Some(name) = self.name_of(n) {
                    let id = make_id(&[&self.b.file, name]);
                    self.add_node(&id, &clean_ident(name), name, at);
                    self.tables.insert(norm_ident(name), id.clone());
                    self.reads(n, &id);
                }
            }
            "create_function" | "create_procedure" => {
                if let Some(obj) = self.object_ref(n)
                    && let Some(name) = self.name_of(n)
                {
                    // The name's line: junk before the statement can open the node.
                    let at = row(obj);
                    let id = make_id(&[&self.b.file, name]);
                    self.add_node(&id, &format!("{}()", clean_ident(name)), name, at);
                    self.routines.insert(norm_ident(name), id.clone());
                    self.routine_lines.insert(id.clone(), at);
                    self.reads(n, &id);
                    self.writes(n, &id);
                    if n.has_error() {
                        self.error_routines.insert(id);
                    }
                }
            }
            "alter_table" => {
                if let Some(name) = self.name_of(n) {
                    let table = self.table_ref(name);
                    self.tables.insert(norm_ident(name), table.clone());
                    for child in kids(n) {
                        if child.kind() != "add_constraint" {
                            continue;
                        }
                        for c in kids(child) {
                            if c.kind() == "constraint"
                                && let Some(name) = self.referenced(c)
                            {
                                let target = self.table_ref(name);
                                self.add_edge(&table, &target, "references", at);
                            }
                        }
                    }
                }
            }
            "create_trigger" => self.trigger(n, at),
            "create_index" => {
                let (mut index, mut table, mut after_on) = (None, None, false);
                for c in kids(n) {
                    match c.kind() {
                        "keyword_on" => after_on = true,
                        "identifier" | "literal" if !after_on && index.is_none() => {
                            index = Some(self.read(c).trim_matches(['"', '`']));
                        }
                        "object_reference" if after_on && table.is_none() => {
                            table = Some(self.read(c));
                        }
                        _ => {}
                    }
                }
                if let Some(index) = index.filter(|i| names(i)) {
                    let id = make_id(&[&self.b.file, index]);
                    self.add_node(&id, index, index, at);
                    if let Some(table) = table {
                        let target = self.table_ref(table);
                        self.add_edge(&id, &target, "indexes", at);
                    }
                }
            }
            "fb_proc_or_trigger" => self.firebird(n, at),
            _ => {}
        }
    }

    /// The REFERENCES of a table's columns and table constraints.
    fn columns(&mut self, table: &str, col: Node<'_>, at: usize) {
        let mut seen = HashSet::default();
        let mut has_error = false;
        let mut names = Vec::new();
        for cd in kids(col) {
            match cd.kind() {
                "column_definition" => names.extend(self.referenced(cd)),
                "constraints" => names.extend(
                    kids(cd)
                        .into_iter()
                        .filter(|c| c.kind() == "constraint")
                        .filter_map(|c| self.referenced(c)),
                ),
                "ERROR" => has_error = true,
                _ => {}
            }
        }
        for name in names {
            let target = self.table_ref(name);
            self.add_edge(table, &target, "references", at);
            seen.insert(norm_ident(name));
        }
        // Dialect syntax in a column (Firebird `COMPUTED BY`) drops the constraints.
        if has_error {
            let text = self.read(col);
            for m in captures(&COLUMN_REFERENCES, text) {
                let name = group(text, &m, 1);
                if seen.insert(norm_ident(name)) {
                    let target = self.table_ref(name);
                    self.add_edge(table, &target, "references", at);
                }
            }
        }
    }

    fn trigger(&mut self, n: Node<'_>, at: usize) {
        let (mut name, mut table, mut routine) = (None, None, None);
        let (mut after_trigger, mut after_on, mut after_execute) = (false, false, false);
        for c in kids(n) {
            match c.kind() {
                "keyword_trigger" => after_trigger = true,
                // The table follows ON, not FOR (`FOR EACH ROW`).
                "keyword_on" => after_on = true,
                "keyword_execute" => after_execute = true,
                "object_reference" if !self.read(c).is_empty() => {
                    if after_trigger && name.is_none() {
                        name = Some(self.read(c));
                    } else if after_on && table.is_none() {
                        table = Some(self.read(c));
                    } else if after_execute && routine.is_none() {
                        routine = Some(self.read(c));
                    }
                }
                _ => {}
            }
        }
        let Some(name) = name.filter(|n| names(n)) else {
            return;
        };
        let id = make_id(&[&self.b.file, name]);
        self.add_node(&id, name, name, at);
        if let Some(table) = table {
            let target = self.table_ref(table);
            self.add_edge(&id, &target, "triggers", at);
        }
        // Only a routine of this file: a stub could not rewire onto a `name()` node.
        if let Some(target) = routine.and_then(|r| self.routines.get(&norm_ident(r)).cloned()) {
            self.add_edge(&id, &target, "executes", at);
        }
    }

    /// A Firebird procedure or trigger, read as text.
    fn firebird(&mut self, n: Node<'_>, at: usize) {
        let text = self.read(n);
        let Some(head) = find(&FB_HEAD, text, 0) else {
            return;
        };
        let (kind, name) = (to_upper(group(text, &head, 1)), group(text, &head, 2));
        if !names(name) {
            return;
        }
        let id = make_id(&[&self.b.file, name]);
        if kind == "TRIGGER" {
            self.add_node(&id, name, name, at);
            if let Some(m) = find(&FB_FOR, text, 0) {
                let target = self.table_ref(group(text, &m, 1));
                self.add_edge(&id, &target, "triggers", at);
            }
        } else {
            self.add_node(&id, &format!("{name}()"), name, at);
        }
        let mut skip: HashSet<String> =
            "select where set dual null true false first skip rows next only lateral"
                .split(' ')
                .map(str::to_string)
                .collect();
        for m in captures(&CTE, text) {
            skip.insert(norm_ident(group(text, &m, 1)));
        }
        for re in [&FB_READ, &FB_UPDATE] {
            for m in captures(re, text) {
                let table = group(text, &m, 1);
                if skip.insert(norm_ident(table)) {
                    let target = self.table_ref(table);
                    self.add_edge(&id, &target, "reads_from", at);
                }
            }
        }
    }

    /// `(table as written, alias)` of a `relation`, a bare `from` or an `object_reference`.
    fn table_of(&self, n: Node<'_>) -> (Option<String>, Option<&'s str>) {
        let has_siblings = matches!(n.kind(), "relation" | "from");
        let mut obj = n;
        if has_siblings {
            match self.object_ref(n) {
                Some(o) => obj = o,
                // `DELETE p FROM ...`: only the alias is here.
                None => {
                    let alias = kids(n)
                        .into_iter()
                        .filter(|c| c.kind() == "identifier")
                        .map(|c| self.read(c))
                        .find(|t| !t.starts_with('@'));
                    return (None, alias);
                }
            }
        } else if n.kind() != "object_reference" {
            return (None, None);
        }
        let name = self.read(obj);
        let (mut suffix, mut alias) = ("", None);
        if has_siblings {
            let children = kids(n);
            for c in &children {
                if c.start_byte() == obj.start_byte() || c.kind() != "identifier" {
                    continue;
                }
                let text = self.read(*c);
                if text.starts_with('@') {
                    suffix = text; // dblink
                } else {
                    alias = Some(text);
                }
            }
            // `UPDATE o SET ... FROM x o`: the relation is nothing but an alias.
            if alias.is_none() && !is_temp(name) && children.len() == 1 {
                let parts = kids(obj);
                if parts.len() == 1 && parts[0].kind() == "identifier" {
                    return (None, Some(name));
                }
            }
        }
        if !suffix.is_empty() && name.starts_with('@') {
            return (Some(name.to_string()), alias);
        }
        (Some(format!("{name}{suffix}")), alias)
    }

    /// The table a DELETE/UPDATE/INSERT/MERGE writes.
    fn write_table(&self, n: Node<'_>) -> Option<String> {
        let children = kids(n);
        if n.kind() == "insert" && !children.iter().any(|c| c.kind() == "keyword_into") {
            return None;
        }
        // `INSERT INTO ##shared` parses as an ERROR `##` beside the name.
        if let Some(i) = children
            .iter()
            .position(|c| matches!(c.kind(), "object_reference" | "relation"))
            && let Some(marker) = children[..i]
                .iter()
                .rev()
                .find(|c| !c.kind().starts_with("keyword_"))
            && matches!(trim_space(self.read(*marker)), "#" | "##" | "@")
        {
            return Some(format!("#{}", trim_space(self.read(children[i]))));
        }
        let target = children
            .into_iter()
            .find(|c| matches!(c.kind(), "relation" | "object_reference" | "from"));
        let (table, alias) = target.map_or((None, None), |t| self.table_of(t));
        if table.is_some() {
            return table;
        }
        let parent = n.parent()?;
        if target.is_none() {
            // `DELETE FROM dbo.T`: the table is in the sibling FROM.
            return kids(parent)
                .into_iter()
                .filter(|c| c.kind() == "from")
                .flat_map(kids)
                .find(|c| matches!(c.kind(), "object_reference" | "relation"))
                .and_then(|r| self.table_of(r).0);
        }
        // Only an alias was named: the FROM relation that declares it.
        let alias = to_lower(alias?);
        for scope in [n, parent] {
            for clause in kids(scope) {
                let relations = match clause.kind() {
                    "from" => kids(clause),
                    "join" => kids(clause)
                        .into_iter()
                        .filter(|c| c.kind() == "relation")
                        .collect(),
                    _ => continue,
                };
                for relation in relations {
                    if let (Some(table), Some(a)) = self.table_of(relation)
                        && to_lower(a) == alias
                    {
                        return Some(table);
                    }
                }
            }
        }
        None
    }

    /// `writes_to` for the writes of a structurally parsed routine.
    fn writes(&mut self, top: Node<'_>, caller: &str) {
        preorder(top, |n| match n.kind() {
            "delete" | "update" | "insert" | "merge" => {
                if let Some(table) = self.write_table(n).filter(|t| !t.is_empty() && !is_temp(t)) {
                    let target = self.table_ref(&table);
                    self.add_edge(caller, &target, "writes_to", row(n));
                }
            }
            // `SELECT ... INTO <table>`: keyword and target are siblings of `select`.
            "statement" => {
                let children = kids(n);
                let mut rest = children.iter().skip_while(|c| c.kind() != "keyword_into");
                if let Some(into) = rest.next()
                    && let Some(target) = rest.find(|c| c.kind() == "select_expression")
                {
                    let table = trim_space(self.read(*target));
                    if !table.is_empty() && !is_temp(table) {
                        let target = self.table_ref(table);
                        self.add_edge(caller, &target, "writes_to", row(*into));
                    }
                }
            }
            _ => {}
        });
    }

    /// `reads_from` for the FROM/JOIN tables under `top`. A CTE name is no table, inside the
    /// query that declares it.
    fn reads(&mut self, top: Node<'_>, caller: &str) {
        // The CTE names in force, and per node how many of them it sees.
        let mut ctes: Vec<String> = Vec::new();
        // Per FROM clause, the table of each alias; a node knows the clause that it is in.
        let mut scopes: Vec<HashMap<String, String>> = vec![HashMap::default()];
        let mut stack = vec![(top, 0, 0)];
        while let Some((n, depth, mut scope)) = stack.pop() {
            ctes.truncate(depth);
            let children = kids(n);
            for c in children.iter().filter(|c| c.kind() == "cte") {
                // The first identifier is the name; later ones are its columns.
                if let Some(name) = kids(*c)
                    .into_iter()
                    .find(|c| matches!(c.kind(), "identifier" | "object_reference"))
                {
                    ctes.push(norm_ident(self.read(name)));
                }
            }
            if n.kind() == "from" {
                let joined = children.iter().filter(|c| c.kind() == "join");
                let relations = joined
                    .flat_map(|c| kids(*c))
                    .chain(children.iter().copied());
                scope = scopes.len();
                scopes.push(
                    relations
                        .filter(|c| c.kind() == "relation")
                        .filter_map(|c| match self.table_of(c) {
                            (Some(table), Some(alias)) => Some((to_lower(&unquote(alias)), table)),
                            _ => None,
                        })
                        .collect(),
                );
            }
            if matches!(n.kind(), "from" | "join") {
                let mut prev: Option<Node<'_>> = None;
                for &c in &children {
                    let before = prev.replace(c);
                    if c.kind() != "relation" {
                        continue;
                    }
                    if let Some(before) = before {
                        let text = trim_space(self.read(before));
                        // A `#` or `@` split off the name, or the alias of a subquery the
                        // grammar failed on.
                        if matches!(text, "#" | "##" | "@")
                            || (before.kind() == "ERROR"
                                && text.starts_with('(')
                                && text.ends_with(')'))
                        {
                            continue;
                        }
                    }
                    let (mut name, mut link, mut end) = (None, "", 0);
                    for cc in kids(c) {
                        if cc.kind() == "object_reference" {
                            name = Some(self.read(cc));
                            end = cc.end_byte() as usize;
                        } else if cc.kind() == "identifier" && self.read(cc).starts_with('@') {
                            link = self.read(cc);
                        }
                    }
                    let Some(name) = name else { continue };
                    let table = format!("{name}{link}");
                    if !is_temp(&table) && !ctes.contains(&norm_ident(&table)) {
                        let mut written = table.as_str();
                        // The grammar cuts `server.db.schema.obj` after three parts.
                        let start = end - name.len();
                        if self.src[end..].starts_with('.')
                            && let Some(m) = find(&DOTTED, &self.src[start..], 0)
                        {
                            written = group(&self.src[start..], &m, 0);
                        }
                        if aliased(written, |a| scopes[scope].get(a).map(String::as_str)) {
                            written = "";
                        }
                        let target = self.table_in(&table, written);
                        self.add_edge(caller, &target, "reads_from", row(c));
                    }
                }
            }
            let depth = ctes.len();
            stack.extend(children.into_iter().rev().map(|c| (c, depth, scope)));
        }
    }

    fn walk(&mut self, root: Node<'_>) {
        // Every table and view of the file first, so a forward reference finds it.
        preorder(root, |n| {
            if matches!(n.kind(), "create_table" | "create_view")
                && let Some(name) = self.name_of(n)
            {
                let id = make_id(&[&self.b.file, name]);
                self.tables.insert(norm_ident(name), id);
            }
        });
        let scan = root.has_error().then(|| scan_sql(self.src));
        self.create_schemas(scan.as_ref());
        // A CREATE TABLE inside an ERROR never reaches the walk; its node comes later.
        if let Some((masked, idents)) = &scan {
            for m in captures(&TABLE, masked) {
                let name = group(masked, &m, 1);
                if !in_ident(idents, &m) && names(name) {
                    let id = make_id(&[&self.b.file, name]);
                    self.tables.entry(norm_ident(name)).or_insert(id);
                }
            }
        }
        // A bare name finds its one schema-qualified definition.
        let mut bare: HashMap<String, Option<String>> = HashMap::default();
        for (key, id) in &self.tables {
            if let Some((_, name)) = key.rsplit_once('.') {
                let one = bare.entry(name.to_string()).or_insert(Some(id.clone()));
                if one.as_ref() != Some(id) {
                    *one = None;
                }
            }
        }
        for (name, id) in bare {
            if let Some(id) = id {
                self.tables.entry(name).or_insert(id);
            }
        }

        for stmt in kids(root) {
            match stmt.kind() {
                "statement" => {
                    for child in kids(stmt) {
                        preorder(child, |n| self.statement(n));
                    }
                }
                "transaction"
                | "block"
                | "fb_proc_or_trigger"
                | "set_term"
                | "declare_external_function"
                | "ERROR" => preorder(stmt, |n| self.statement(n)),
                _ => {}
            }
        }

        self.late_references();
        if let Some((masked, idents)) = &scan {
            self.recover(masked, idents);
        }
    }

    /// The `CREATE SCHEMA` statements, by text: the grammar fails on some forms.
    fn create_schemas(&mut self, scan: Option<&(String, Vec<Span>)>) {
        if !to_lower(self.src).contains("schema") {
            return;
        }
        let own = scan.is_none().then(|| scan_sql(self.src));
        let Some((masked, idents)) = scan.or(own.as_ref()) else {
            return;
        };
        let src = self.src;
        for (re, text) in [(&SCHEMA_DDL, masked.as_str()), (&SCHEMA_EXEC, src)] {
            for m in captures(re, text) {
                let Some((start, end)) = m[0] else { continue };
                // An EXEC in a comment or a string is blank in the scan.
                if in_ident(idents, &m) || masked.as_bytes()[start] == b' ' {
                    continue;
                }
                let shown = to_upper(tail(&masked[..start], 20))
                    .trim_end_matches(is_space)
                    .ends_with("SHOW");
                // `EXEC('CREATE SCHEMA app_' + @name)` gives a part of the name.
                let more = text[end..]
                    .trim_start_matches(is_space)
                    .strip_prefix('\'')
                    .map(|r| r.trim_start_matches(is_space));
                let cut = more.is_some_and(|r| r.starts_with(['+', '|']));
                let name = group(text, &m, 1);
                // `GRANT CREATE SCHEMA TO joe`, `CREATE SCHEMA IF NOT EXISTS {{ name }}`.
                let keyword = matches!(
                    to_upper(name).as_str(),
                    "AUTHORIZATION" | "FROM" | "IF" | "ON" | "TO"
                );
                if let Some(part) = captures(&NAME_PART, name).last()
                    && !(shown || cut || keyword)
                {
                    let at = self.line_at(start);
                    self.schema(group(name, part, 0), Some(at));
                }
            }
        }
    }

    /// The REFERENCES an ERROR pushed out of the tree, by text.
    fn late_references(&mut self) {
        let src = self.src;
        let references = rel("references");
        let mut emitted: HashSet<(String, String)> = self
            .b
            .res
            .edges
            .iter()
            .filter(|e| e.relation == references)
            .map(|e| (e.source.to_string(), e.target.to_string()))
            .collect();
        let tables = captures(&CREATE_TABLE_PAREN, src);
        for (i, m) in tables.iter().enumerate() {
            let Some((start, _)) = m[0] else { continue };
            let Some(table) = self.tables.get(&norm_ident(group(src, m, 1))).cloned() else {
                continue;
            };
            let at = self.line_at(start);
            // D-971: a CREATE TABLE further on in the line ends the block too.
            let next = tables.get(i + 1).and_then(|m| m[0]);
            let tail = &src[start..next.map_or(src.len(), |(next, _)| next)];
            let end = STATEMENT_START
                .find_string_index(&tail[1..])
                .map_or(tail.len(), |(a, _)| a + 1);
            let block = &tail[..end];
            for r in captures(&COLUMN_REFERENCES, block) {
                let target = self.table_ref(group(block, &r, 1));
                if emitted.insert((table.clone(), target.clone())) {
                    self.add_edge(&table, &target, "references", at);
                }
            }
        }
    }

    /// The edges of the body `masked[from..to]` of `caller`, those in `seen` left out.
    fn body(
        &mut self,
        caller: &str,
        masked: &str,
        (from, to): Span,
        plsql: bool,
        seen: &mut HashSet<(&'static str, String)>,
    ) {
        // An END inside a broken header ends the body before it starts.
        let text = masked.get(from..to).unwrap_or("");
        for (relation, table, at, path) in body_refs(text, plsql) {
            let target = match self.tables.get(&norm_ident(&table)) {
                Some(id) => id.clone(),
                None => self.stub(&clean_ident(&table), if path { "" } else { &table }),
            };
            if seen.insert((relation, target.clone())) {
                let at = self.line_at(from + at);
                self.add_edge(caller, &target, relation, at);
            }
        }
    }

    /// What a failed parse lost: routines, packages, triggers and tables, from the text.
    fn recover(&mut self, masked: &str, idents: &[Span]) {
        let mut starts = Vec::new();
        let routines: Vec<(usize, usize, &str)> = captures(&ROUTINE, masked)
            .iter()
            .filter(|m| !in_ident(idents, m) && names(group(masked, m, 1)))
            .filter_map(|m| {
                let (start, end) = m[0]?;
                starts.push(start);
                Some((self.line_at(start), end, group(masked, m, 1)))
            })
            .collect();
        let mut packages: Vec<(bool, usize, usize, &str)> = Vec::new();
        for m in captures(&PACKAGE, masked) {
            if in_ident(idents, &m) || !names(group(masked, &m, 2)) {
                continue;
            }
            let (Some((start, mut end)), mut name) = (m[0], group(masked, &m, 2)) else {
                continue;
            };
            let mut is_body = m[1].is_some();
            // `CREATE PACKAGE body IS` names a package called body.
            if let Some((a, b)) = m[1]
                && ["is", "as"].iter().any(|w| {
                    let rest = &masked[b..];
                    rest.get(..2).is_some_and(|r| r.eq_ignore_ascii_case(w))
                        && !rest[2..].starts_with(is_word)
                })
            {
                (is_body, end) = (false, a + 4);
                name = &masked[a..end];
            }
            packages.push((is_body, start, end, name));
        }
        starts.extend(packages.iter().map(|p| p.1));
        starts.sort();
        // D-971: a routine or package further on in the line ends the body too.
        let body_end = |pos: usize| {
            let next = starts.get(starts.partition_point(|&s| s < pos));
            body_end(&masked[..next.map_or(masked.len(), |&s| s)], pos)
        };
        // Two routines can share a line.
        let mut on_line: HashMap<usize, HashSet<String>> = HashMap::default();
        for &(at, _, name) in &routines {
            (on_line.entry(at).or_default()).insert(make_id(&[&self.b.file, name]));
        }
        // The walk's routines by line: one under another id than the scan's is a misread header.
        let mut walked: HashMap<usize, Vec<String>> = HashMap::default();
        for (id, at) in &self.routine_lines {
            walked.entry(*at).or_default().push(id.clone());
        }
        // What the walk found of each routine with an ERROR; the scan adds the rest.
        let mut refs: HashMap<String, HashSet<(&'static str, String)>> = HashMap::default();
        for e in &self.b.res.edges {
            let relation = ["reads_from", "writes_to"]
                .into_iter()
                .find(|r| e.relation == rel(r));
            if let Some(relation) = relation
                && self.error_routines.contains(e.source.as_str())
            {
                let seen = refs.entry(e.source.to_string()).or_default();
                seen.insert((relation, e.target.to_string()));
            }
        }
        for &(at, end, name) in &routines {
            for dup in walked.remove(&at).unwrap_or_default() {
                if on_line[&at].contains(&dup) {
                    continue;
                }
                self.drop_node(&dup);
                self.routine_lines.remove(&dup);
                refs.remove(&dup);
            }
            let id = make_id(&[&self.b.file, name]);
            // A routine the tree parsed cleanly keeps the tree's edges.
            let from_tree = self.b.seen.contains(&id);
            self.add_node(&id, &format!("{}()", clean_ident(name)), name, at);
            if from_tree && !self.error_routines.contains(&id) {
                continue;
            }
            let seen = refs.entry(id.clone()).or_default();
            let to = body_end(end);
            self.body(&id, masked, (end, to), false, seen);
        }

        // Bodies before specs, so a member has the line of its definition.
        packages.sort_by_key(|p| !p.0);
        let mut member_seen: HashMap<String, HashSet<(&'static str, String)>> = HashMap::default();
        for (is_body, start, end, package) in packages {
            let package_id = make_id(&[&self.b.file, package]);
            let first = self.line_at(start);
            self.add_node(&package_id, &clean_ident(package), package, first);
            let limit = body_end(end);
            let last = self.line_at(limit);
            for m in package_members(masked, end, limit) {
                if is_body && !m.is_def {
                    continue;
                }
                let id = make_id(&[&self.b.file, &format!("{package}.{}", m.name)]);
                // A member the walk also read as a plain routine.
                let plain = make_id(&[&self.b.file, m.name]);
                if plain != id
                    && (self.routine_lines.get(&plain)).is_some_and(|&at| first <= at && at <= last)
                {
                    self.drop_node(&plain);
                    self.routine_lines.remove(&plain);
                }
                // Overloads share one node.
                if self.b.seen.insert(id.clone()) {
                    let at = self.line_at(m.at);
                    let label = format!("{}.{}()", clean_ident(package), m.name);
                    self.push_node(&id, &label, Some(at));
                    // A member is in the schema of its package.
                    self.in_schema(&id, package, Self::loc(at));
                    self.add_edge(&package_id, &id, "contains", at);
                }
                if let Some(span) = m.body {
                    let seen = member_seen.entry(id.clone()).or_default();
                    self.body(&id, masked, span, true, seen);
                }
            }
        }

        for m in triggers(masked) {
            if in_ident(idents, &m) {
                continue;
            }
            let Some((start, _)) = m[0] else { continue };
            let name = group(masked, &m, 1);
            let id = make_id(&[&self.b.file, name]);
            // A trigger the tree parsed has its own edge.
            if self.b.seen.contains(&id) {
                continue;
            }
            let at = self.line_at(start);
            self.add_node(&id, name, name, at);
            let target = self.table_ref(group(masked, &m, 2));
            self.add_edge(&id, &target, "triggers", at);
        }

        for m in captures(&TABLE, masked) {
            if in_ident(idents, &m) {
                continue;
            }
            let Some((start, end)) = m[0] else { continue };
            let name = group(masked, &m, 1);
            let at = self.line_at(start);
            let id = make_id(&[&self.b.file, name]);
            // `tempdb.dbo.#t` is cut before the `#`.
            let written = if name_ends(masked, end) { name } else { "" };
            self.add_node(&id, &clean_ident(name), written, at);
        }
        self.sweep();
    }
}

/// Whether the match starts inside a delimited identifier: identifier text, not DDL.
fn in_ident(idents: &[Span], m: &[Option<Span>]) -> bool {
    let Some((start, _)) = m[0] else { return false };
    let i = idents.partition_point(|&(_, end)| end <= start);
    idents.get(i).is_some_and(|&(s, _)| s <= start)
}

/// `raw` is the file's own bytes, decoded as upstream's `_read_source_bytes`.
pub(super) fn extract_sql(rel_path: &str, raw: &[u8]) -> Option<Result> {
    let src = super::pascal::source_text(raw);
    // `GO` is not SQL; as `;` it ends the statement.
    let mut patched = src.clone().into_bytes();
    for (start, end) in go_separators(&src) {
        patched[start..end].fill(b' ');
        patched[start] = b';';
    }
    let mut sql = Sql {
        b: Builder::new(rel_path),
        src: &src,
        newlines: src.match_indices('\n').map(|(i, _)| i).collect(),
        tables: HashMap::default(),
        routines: HashMap::default(),
        routine_lines: HashMap::default(),
        error_routines: HashSet::default(),
        dropped: HashMap::default(),
    };
    parse_root(&patched, arborist_grammars::sql::language(), |root| {
        sql.walk(root)
    })?;
    Some(sql.b.res)
}

/// Upstream `_rewire_unique_stub_nodes` for the tables a `.sql` file names and does not define:
/// each binds to the one definition of the corpus with its label, unless that is of another
/// language. The stubs of one name share an id, so an unbound one is one node, but each file binds
/// its own spelling: `Users` and `users` can be two tables.
pub(crate) fn bind_stubs(
    results: &[Cow<'_, Result>],
    nodes: &mut [Vec<GraphNode>],
    edges: &mut [Vec<Edge>],
) {
    let is_sql = |f: &str| to_lower(langfamily::lang_ext(f)) == ".sql";
    let stubs: Vec<(&str, &GraphNode)> = results
        .iter()
        .filter(|r| is_sql(&r.file))
        .flat_map(|r| r.nodes.iter().map(|n| (r.file.as_str(), n)))
        .filter(|(_, n)| n.source_file.is_empty() && n.file_type != SCHEMA_MARK)
        .collect();
    if stubs.is_empty() {
        return;
    }
    let folds = |file: &str| {
        matches!(
            to_lower(langfamily::lang_ext(file)).as_str(),
            ".php"
                | ".phtml"
                | ".php3"
                | ".php4"
                | ".php5"
                | ".php7"
                | ".phps"
                | ".sql"
                | ".nim"
                | ".nims"
                | ".nimble"
                | ".cbl"
                | ".cob"
                | ".cobol"
                | ".cpy"
                | ".vb"
        )
    };
    // Only the ids and the names of the stubs are looked up: no other node is indexed.
    let ids: HashSet<&str> = stubs.iter().map(|(_, n)| n.id.as_str()).collect();
    let names: HashSet<String> = stubs
        .iter()
        .map(|(_, n)| to_lower(&label_name(&n.label)))
        .collect();
    let mut defined: HashSet<&str> = HashSet::default();
    let mut types: HashMap<String, Vec<&GraphNode>> = HashMap::default();
    let mut folded: HashMap<String, Vec<&GraphNode>> = HashMap::default();
    let mut functions: HashMap<String, Vec<&GraphNode>> = HashMap::default();
    for n in nodes.iter().flatten().filter(|n| !n.source_file.is_empty()) {
        if ids.contains(n.id.as_str()) {
            defined.insert(n.id.as_str());
        }
        let (label, file) = (trim_space(&n.label), n.source_file.as_str());
        let k = label_name(label);
        if k.is_empty()
            || n.file_type != "code"
            || label.starts_with('.')
            || langfamily::is_yaml(file)
            || !names.contains(&to_lower(&k))
        {
            continue;
        }
        if label.ends_with(')') {
            if !label.contains('.') {
                functions.entry(k).or_default().push(n);
            }
        } else if !label.contains('.') || to_lower(file).ends_with(".sql") {
            if folds(file) {
                folded.entry(to_lower(&k)).or_default().push(n);
            }
            types.entry(k).or_default().push(n);
        }
    }
    let remap: HashMap<(&str, &str), String> = stubs
        .into_iter()
        .filter(|(_, n)| !defined.contains(n.id.as_str()))
        .filter_map(|(from, n)| {
            let k = label_name(&n.label);
            let one = |m: &HashMap<String, Vec<&GraphNode>>, k: &str| match m.get(k)?.as_slice() {
                [n] => Some((n.id.to_string(), n.source_file.to_string())),
                _ => None,
            };
            let (to, file) = one(&types, &k)
                .or_else(|| one(&folded, &to_lower(&k)))
                .or_else(|| one(&functions, &k))?;
            (matches!(langfamily::of(&file), "" | "sql") && !k.is_empty())
                .then_some(((from, n.id.as_str()), to))
        })
        .collect();
    if remap.is_empty() {
        return;
    }
    // The definition a stub binds to has its own schema.
    let mark = rel(SCHEMA_MARK);
    for part in edges.iter_mut() {
        part.retain(|e| {
            e.relation != mark || !remap.contains_key(&(e.source_file.as_str(), e.target.as_str()))
        });
    }
    for e in edges.iter_mut().flatten() {
        let from = e.source_file;
        if let Some(to) = remap.get(&(from.as_str(), e.source.as_str())) {
            e.source = to.into();
        }
        if let Some(to) = remap.get(&(from.as_str(), e.target.as_str())) {
            e.target = to.into();
        }
    }
    // The bound stubs that no edge names any more.
    let mut dead: HashSet<&str> = remap.keys().map(|&(_, id)| id).collect();
    for e in edges.iter().flatten() {
        dead.remove(e.source.as_str());
        dead.remove(e.target.as_str());
    }
    for part in nodes {
        part.retain(|n| !(n.source_file.is_empty() && dead.contains(n.id.as_str())));
    }
}

/// D-972: one node per schema name in the corpus, the one a `CREATE SCHEMA` made when there is
/// one, and `contains` for the marked edges. A schema left with no file and no object goes.
pub(crate) fn bind_schemas(nodes: &mut [Vec<GraphNode>], edges: &mut [Vec<Edge>]) {
    let mut best: HashMap<String, bool> = HashMap::default();
    for n in nodes
        .iter()
        .flatten()
        .filter(|n| n.file_type == SCHEMA_MARK)
    {
        *best.entry(n.id.to_string()).or_default() |= !n.source_file.is_empty();
    }
    if best.is_empty() {
        return;
    }
    let mark = rel(SCHEMA_MARK);
    let mut used: HashSet<String> = HashSet::default();
    for e in edges.iter_mut().flatten().filter(|e| e.relation == mark) {
        e.relation = Relation::CONTAINS;
        used.insert(e.source.to_string());
    }
    let mut made: HashSet<String> = HashSet::default();
    for part in nodes {
        part.retain_mut(|n| {
            if n.file_type != SCHEMA_MARK {
                return true;
            }
            let id = n.id.as_str();
            let sourced = !n.source_file.is_empty();
            let keep =
                sourced == best[id] && (sourced || used.contains(id)) && made.insert(id.into());
            if keep {
                n.file_type = "code".into();
            }
            keep
        });
    }
}
