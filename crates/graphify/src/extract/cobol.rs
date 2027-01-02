//! D-195: upstream 0.9.126 `extractors/cobol.py`: programs, paragraphs and sections, data items,
//! `COPY` references, and `PERFORM`, `GO TO` and `CALL` edges out of fixed- and free-format
//! COBOL. Upstream's `resolve_cobol_copybook_performs` (a `PERFORM` of a paragraph that a
//! copybook or the copying program holds) runs over every file at once: [`copybook_performs`].

use crate::fasthash::{HashMap, HashSet};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::LazyLock;

use gostd::regexp::Regexp;
use gostd::strings::{to_lower, to_upper, trim_space};

use super::builder::Builder;
use super::extract::{Def, Imp, Result};
use super::groovy::text_lines;
use super::idsalt::FileIds;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Relation, file_of, line};

const NAME: &str = r"[A-Z0-9][A-Z0-9-]*";

fn re(s: &str) -> Regexp {
    Regexp::must_compile(&s.replace("NAME", NAME))
}

static PROGRAM: LazyLock<Regexp> = LazyLock::new(|| re(r"(?i)\bPROGRAM-ID\s*\.\s*(NAME)"));
static PARAGRAPH: LazyLock<Regexp> = LazyLock::new(|| re(r"(?i)^(NAME)(?:\s+(SECTION))?\s*\.\s*$"));
static PERFORM: LazyLock<Regexp> =
    LazyLock::new(|| re(r"(?i)\bPERFORM\s+(NAME)(?:\s+(?:THRU|THROUGH)\s+(NAME))?\b"));
static COPY: LazyLock<Regexp> =
    LazyLock::new(|| re(r#"(?i)\bCOPY\s+(?:'([^']+)'|"([^"]+)"|(NAME(?:\.[A-Z0-9-]+)?))"#));
static GO_TO: LazyLock<Regexp> = LazyLock::new(|| re(r"(?i)\bGO\s+TO\s+"));
static GO_TO_WORDS: LazyLock<Regexp> = LazyLock::new(|| re(r"(?i)^NAME(?:[\s,]+NAME)*"));
static CALL: LazyLock<Regexp> =
    LazyLock::new(|| re(r#"(?i)\bCALL\s+(?:'([A-Z0-9-]+)'|"([A-Z0-9-]+)")"#));
static END_PROGRAM: LazyLock<Regexp> = LazyLock::new(|| re(r"(?i)\bEND\s+PROGRAM\b"));
static DATA_ITEM: LazyLock<Regexp> =
    LazyLock::new(|| re(r"(?i)^\s*(?:0[1-9]|[1-4][0-9]|66|77|88)\s+(NAME)\b"));
static SQL_DECLARATION: LazyLock<Regexp> =
    LazyLock::new(|| re(r"^(?:INCLUDE|DECLARE|BEGIN\s+DECLARE|END\s+DECLARE)\b"));
static EXEC: LazyLock<Regexp> = LazyLock::new(|| re(r"\bEXEC\s+(SQL|CICS)\b"));
static FORCED_FREE: LazyLock<Regexp> =
    LazyLock::new(|| re(r"(?i)>>\s*SOURCE\s+FORMAT\s+(?:IS\s+)?FREE"));
static FIXED_MARK: LazyLock<Regexp> = LazyLock::new(|| re(r"^(?: {6}|[0-9]{6})[ *\-/dD]"));
static STRINGS: LazyLock<Regexp> = LazyLock::new(|| re(r#"'[^']*'|"[^"]*""#));
static LITERALS: LazyLock<Regexp> = LazyLock::new(|| re(r#"'(?:''|[^'])*'|"(?:""|[^"])*""#));
static NEXT_SENTENCE: LazyLock<Regexp> = LazyLock::new(|| re(r"^NEXT\s+SENTENCE"));

const NOT_PARAGRAPHS: &[&str] = &[
    "IDENTIFICATION",
    "ENVIRONMENT",
    "DATA",
    "PROCEDURE",
    "FILE",
    "WORKING-STORAGE",
    "LOCAL-STORAGE",
    "LINKAGE",
    "CONFIGURATION",
    "INPUT-OUTPUT",
    "STOP",
    "EXIT",
    "GOBACK",
    "CONTINUE",
    "DISPLAY",
    "MOVE",
    "COMPUTE",
    "ADD",
    "SUBTRACT",
    "MULTIPLY",
    "DIVIDE",
    "PERFORM",
    "COPY",
    "CALL",
    "IF",
    "ELSE",
    "END-IF",
    "END-PERFORM",
    "END-EXEC",
];
const PERFORM_MODIFIERS: &[&str] = &["UNTIL", "VARYING", "TIMES", "WITH", "TEST", "FOREVER"];
/// The paragraphs that the `PERFORM A THRU Z` ranges of a file reach, per line of it. Every
/// paragraph can perform all the others, which is a product of the two; past this a range reaches
/// only its last one.
const RANGE_PER_LINE: usize = 16;
/// The verbs a statement begins with (`_STATEMENT`; `NEXT SENTENCE` is [`NEXT_SENTENCE`]).
const STATEMENTS: &[&str] = &[
    "ACCEPT",
    "ADD",
    "ALLOCATE",
    "ALTER",
    "CALL",
    "CANCEL",
    "CLOSE",
    "COMMIT",
    "COMPUTE",
    "CONTINUE",
    "DELETE",
    "DISPLAY",
    "DIVIDE",
    "ENTRY",
    "EVALUATE",
    "EXIT",
    "FREE",
    "GENERATE",
    "GO",
    "GOBACK",
    "IF",
    "INITIALIZE",
    "INITIATE",
    "INSPECT",
    "INVOKE",
    "JSON",
    "MERGE",
    "MOVE",
    "MULTIPLY",
    "OPEN",
    "PERFORM",
    "RAISE",
    "READ",
    "RELEASE",
    "RESUME",
    "RETURN",
    "REWRITE",
    "ROLLBACK",
    "SEARCH",
    "SET",
    "SORT",
    "START",
    "STOP",
    "STRING",
    "SUBTRACT",
    "SUPPRESS",
    "TERMINATE",
    "UNLOCK",
    "UNSTRING",
    "VALIDATE",
    "WRITE",
    "XML",
];

fn is_name_char(c: char) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-'
}

/// Upstream `_STATEMENT.match`: a whole-word verb at the start.
fn is_statement(s: &str) -> bool {
    let tok: String = s.chars().take_while(|&c| is_name_char(c)).collect();
    if STATEMENTS.contains(&tok.as_str()) {
        return true;
    }
    NEXT_SENTENCE
        .find_string_index(s)
        .is_some_and(|(_, e)| !s[e..].chars().next().is_some_and(is_name_char))
}

fn mask_strings(code: &str) -> String {
    STRINGS.replace_all_string_func(code, |m| " ".repeat(m.chars().count()))
}

fn rstrip(s: &str) -> &str {
    s.trim_end_matches(gostd::unicode::is_space)
}

/// Upstream `_code_lines`: logical lines with fixed-format continuations joined.
fn code_lines(source: &str) -> Vec<(usize, String)> {
    let physical = text_lines(source);
    let forced_free = FORCED_FREE.match_string(source);
    let fixed_markers = physical
        .iter()
        .filter(|l| !trim_space(l).is_empty() && FIXED_MARK.match_string(l))
        .count();
    let nonempty = physical
        .iter()
        .filter(|l| !trim_space(l).is_empty())
        .count();
    let free = forced_free || fixed_markers < 1.max(nonempty / 2);

    let mut logical: Vec<(usize, String)> = Vec::new();
    for (i, l) in physical.iter().enumerate() {
        let number = i + 1;
        if free {
            let code = rstrip(l.split("*>").next().unwrap_or(""));
            if trim_space(code).is_empty()
                || code
                    .trim_start_matches(gostd::unicode::is_space)
                    .starts_with(">>")
            {
                continue;
            }
            logical.push((number, code.to_string()));
            continue;
        }
        let cs: Vec<char> = l.chars().collect();
        if cs.len() < 7 {
            continue;
        }
        let indicator = cs[6];
        if indicator == '*' || indicator == '/' {
            continue;
        }
        let body: String = cs[7..cs.len().min(72)].iter().collect();
        let code = rstrip(body.split("*>").next().unwrap_or("")).to_string();
        if trim_space(&code).is_empty() {
            continue;
        }
        match logical.last_mut() {
            Some((_, prior)) if indicator == '-' => {
                prior.truncate(rstrip(prior).len());
                if !prior.ends_with('-') {
                    prior.push(' ');
                }
                prior.push_str(code.trim_start_matches(gostd::unicode::is_space));
            }
            _ => logical.push((number, code)),
        }
    }
    logical
}

/// Upstream `_procedure_copybook_start`: the line where the procedure code of a headerless
/// copybook begins.
fn procedure_copybook_start(lines: &[(usize, String)]) -> Option<usize> {
    let mut start: Option<usize> = None;
    let mut has_statement = false;
    let mut in_exec = false;
    let mut sql_undecided = false;
    for (n, code) in lines {
        let upper = trim_space(&mask_strings(&to_upper(code))).to_string();
        if in_exec {
            if sql_undecided && !upper.is_empty() {
                sql_undecided = false;
                if start.is_some() && !SQL_DECLARATION.match_string(&upper) {
                    has_statement = true;
                }
            }
            if upper.contains("END-EXEC") {
                in_exec = false;
                sql_undecided = false;
            }
            continue;
        }
        if PROGRAM.match_string(&upper) || upper.contains("PROCEDURE DIVISION") {
            return None;
        }
        if let Some(m) = EXEC.find_string_submatch(&upper) {
            if !upper.contains("END-EXEC") {
                in_exec = true;
            }
            let end = EXEC.find_string_index(&upper).map_or(0, |(_, e)| e);
            let rest = trim_space(&upper[end..]);
            let sql = m[1] == Some("SQL");
            if sql && rest.is_empty() {
                sql_undecided = in_exec;
            } else if start.is_some() && !(sql && SQL_DECLARATION.match_string(rest)) {
                has_statement = true;
            }
            continue;
        }
        if start.is_none() {
            if let Some(h) = PARAGRAPH.find_string_submatch(&upper)
                && !NOT_PARAGRAPHS.contains(&h[1].unwrap_or_default())
            {
                start = Some(*n);
            }
        } else if is_statement(&upper) {
            has_statement = true;
        }
    }
    if has_statement { start } else { None }
}

/// Upstream `_go_to_targets`: the procedure names a GO TO jumps to, from the words after it.
fn go_to_targets<'a>(words: &[&'a str]) -> Vec<&'a str> {
    let Some(dep) = words.iter().position(|w| *w == "DEPENDING") else {
        return words.iter().take(1).copied().collect();
    };
    let mut out = Vec::new();
    let mut skip = false;
    for w in &words[..dep] {
        if skip {
            skip = false;
        } else if *w == "OF" || *w == "IN" {
            skip = true;
        } else {
            out.push(*w);
        }
    }
    out
}

/// Python `Path(name).suffix`, `.stem`.
fn split_suffix(name: &str) -> (&str, &str) {
    let base = name.rsplit('/').next().unwrap_or(name);
    match base.rfind('.') {
        Some(i) if i > 0 && i < base.len() - 1 => (&base[..i], &base[i..]),
        _ => (base, ""),
    }
}

struct Cob {
    b: Builder,
    seen_edges: HashSet<(String, String, Relation)>,
}

impl Cob {
    fn node(&mut self, id: &str, label: &str, ln: usize, callable: bool) -> String {
        self.b.add_node(id, label, line(ln as i64));
        if callable {
            self.b.res.defs.push(Def {
                id: id.into(),
                name: label.into(),
                file: (&self.b.file).into(),
                ..Def::default()
            });
        }
        id.to_string()
    }

    /// A `calls` edge with upstream's `context` (`go_to`, `perform_range`).
    fn jump(&mut self, from: &str, to: &str, ln: usize, context: &'static str) {
        let before = self.b.res.edges.len();
        self.edge(from, to, Relation::CALLS, ln);
        for e in &mut self.b.res.edges[before..] {
            e.context = context;
        }
    }

    fn edge(&mut self, from: &str, to: &str, rel: Relation, ln: usize) {
        if from.is_empty() || to.is_empty() || from == to {
            return;
        }
        if !self
            .seen_edges
            .insert((from.to_string(), to.to_string(), rel))
        {
            return;
        }
        self.b.res.edges.push(Edge {
            source: from.into(),
            target: to.into(),
            relation: rel,
            confidence: Confidence::EXTRACTED,
            source_file: self.b.src,
            source_location: line(ln as i64),
            ..Edge::default()
        });
    }
}

/// `extract_cobol`.
pub(crate) fn extract_cobol(rel: &str, src: &[u8]) -> Option<Result> {
    let source = crate::detect::go_lossy(src);
    let mut c = Cob {
        b: Builder::new(rel),
        seen_edges: HashSet::default(),
    };
    let file_id = c.b.file_id.clone();
    let lines = code_lines(&source);
    let mut current_program = file_id.clone();
    let mut current_scope = file_id.clone();
    let mut in_procedure = false;
    let mut in_exec = false;
    let mut paragraphs: HashMap<(String, String), String> = HashMap::default();
    // (scope, program, name, line)
    let mut performs: Vec<(String, String, String, usize)> = Vec::new();
    let mut go_tos: Vec<(String, String, String, usize)> = Vec::new();
    let mut order: HashMap<String, Vec<(String, bool)>> = HashMap::default();
    // (scope, program, first, last, line)
    let mut ranges: Vec<(String, String, String, String, usize)> = Vec::new();
    let mut program_stack: Vec<String> = Vec::new();
    let proc_start = procedure_copybook_start(&lines);

    for (ln, code) in &lines {
        let ln = *ln;
        let upper = trim_space(&to_upper(code)).to_string();
        if in_exec {
            if upper.contains("END-EXEC") {
                in_exec = false;
            }
            continue;
        }
        if EXEC.match_string(&upper) {
            if !upper.contains("END-EXEC") {
                in_exec = true;
            }
            continue;
        }
        if END_PROGRAM.match_string(&upper) {
            if let Some(p) = program_stack.pop() {
                current_program = p;
                current_scope = current_program.clone();
                in_procedure = true;
            }
            continue;
        }
        if let Some(m) = PROGRAM.find_string_submatch(&upper) {
            let name = to_upper(m[1].unwrap_or_default());
            program_stack.push(current_program.clone());
            let id = make_id(&[&file_id, "program", &to_lower(&name)]);
            current_program = c.node(&id, &name, ln, true);
            c.b.res.cs_types.push(format!("K {current_program}"));
            c.edge(&file_id, &current_program.clone(), Relation::CONTAINS, ln);
            current_scope = current_program.clone();
            in_procedure = false;
            continue;
        }
        if let Some(m) = COPY.find_string_submatch(code) {
            let written = m[1..4].iter().flatten().next().copied().unwrap_or_default();
            let copy_name = written.trim_end_matches('.');
            let (stem, suffix) = split_suffix(copy_name);
            let mut target = copy_name.to_string();
            if suffix.is_empty() {
                target.push_str(".cpy");
            }
            let dir = gostd::path::dir(rel);
            if dir != "." && !target.starts_with('/') {
                target = format!("{dir}/{target}");
            }
            let id = make_id(&[&current_program, "copybook", &to_lower(copy_name)]);
            let r = c.node(&id, &to_upper(stem), ln, false);
            c.edge(&current_program.clone(), &r, Relation::CONTAINS, ln);
            let key = (
                current_program.clone(),
                make_id(&[&target]),
                Relation::IMPORTS_FROM,
            );
            if !c.seen_edges.contains(&key) {
                c.seen_edges.insert(key);
                c.b.res.imps.push(Imp {
                    file_id: current_program.clone(),
                    file: c.b.file.clone(),
                    spec: target.clone(),
                    loc: line(ln as i64),
                    ..Imp::default()
                });
                c.b.res
                    .cs_types
                    .push(format!("C {current_program} {target}"));
            }
        }
        if upper.contains("PROCEDURE DIVISION") {
            in_procedure = true;
            current_scope = current_program.clone();
            continue;
        }
        if proc_start.is_some_and(|s| ln >= s) {
            in_procedure = true;
        }
        if !in_procedure {
            if let Some(m) = DATA_ITEM.find_string_submatch(&upper) {
                let name = to_upper(m[1].unwrap_or_default());
                if name != "FILLER" {
                    let id = make_id(&[&current_program, "data", &to_lower(&name)]);
                    let item = c.node(&id, &name, ln, false);
                    c.edge(&current_program.clone(), &item, Relation::CONTAINS, ln);
                }
            }
            continue;
        }
        if let Some(m) = PARAGRAPH.find_string_submatch(&upper)
            && !NOT_PARAGRAPHS.contains(&m[1].unwrap_or_default())
        {
            let name = to_upper(m[1].unwrap_or_default());
            let key = (current_program.clone(), to_lower(&name));
            let pid = match paragraphs.get(&key) {
                Some(p) => p.clone(),
                None => {
                    let id = make_id(&[&current_program, "paragraph", &to_lower(&name)]);
                    let pid = c.node(&id, &name, ln, true);
                    paragraphs.insert(key, pid.clone());
                    order
                        .entry(current_program.clone())
                        .or_default()
                        .push((pid.clone(), m[2].is_some()));
                    c.edge(&current_program.clone(), &pid, Relation::CONTAINS, ln);
                    // The owner and the label for the resolver of copybook performs.
                    c.b.res
                        .cs_types
                        .push(format!("O {pid} {current_program} {name}"));
                    pid
                }
            };
            current_scope = pid;
            continue;
        }

        let masked = mask_strings(&upper);
        for m in PERFORM.find_all_string_submatch(&masked, -1) {
            for g in [m[1], m[2]].into_iter().flatten() {
                let name = to_upper(g);
                if !PERFORM_MODIFIERS.contains(&name.as_str()) {
                    performs.push((current_scope.clone(), current_program.clone(), name, ln));
                }
            }
            if let Some(last) = m[2] {
                let (first, last) = (to_upper(m[1].unwrap_or_default()), to_upper(last));
                if !PERFORM_MODIFIERS.contains(&first.as_str())
                    && !PERFORM_MODIFIERS.contains(&last.as_str())
                {
                    ranges.push((
                        current_scope.clone(),
                        current_program.clone(),
                        first,
                        last,
                        ln,
                    ));
                }
            }
        }
        let jumps = GO_TO.find_all_string_index(&masked, -1);
        for (i, &(_, e)) in jumps.iter().enumerate() {
            let end = jumps.get(i + 1).map_or(masked.len(), |j| j.0);
            let Some((_, we)) = GO_TO_WORDS.find_string_index(&masked[e..end]) else {
                continue;
            };
            let words: Vec<&str> = masked[e..e + we]
                .split(|c: char| gostd::unicode::is_space(c) || c == ',')
                .filter(|w| !w.is_empty())
                .collect();
            for name in go_to_targets(&words) {
                go_tos.push((
                    current_scope.clone(),
                    current_program.clone(),
                    name.to_string(),
                    ln,
                ));
            }
        }
        let calls = CALL.find_all_submatch_index(upper.as_bytes(), -1);
        let literals = match calls[..] {
            [] => Vec::new(),
            _ => LITERALS.find_all_string_index(&upper, -1),
        };
        for m in calls {
            // Not one written inside a quoted literal.
            let at = m[0].map_or(0, |g| g.0);
            let literal = literals.get(literals.partition_point(|l| l.1 <= at));
            if literal.is_some_and(|l| l.0 <= at) {
                continue;
            }
            let g = m[1].or(m[2]).map_or("", |(a, z)| &upper[a..z]);
            c.b.call(&current_scope, &to_upper(g), line(ln as i64));
        }
    }

    for (caller, program, name, ln) in performs {
        match paragraphs.get(&(program, to_lower(&name))).cloned() {
            Some(t) => c.edge(&caller, &t, Relation::CALLS, ln),
            None => c.b.res.cs_types.push(format!("P {caller} {name} {ln}")),
        }
    }
    // After the PERFORMs, so that a paragraph that both performs and jumps keeps its PERFORM edge.
    for (caller, program, name, ln) in go_tos {
        if let Some(t) = paragraphs.get(&(program, to_lower(&name))).cloned() {
            c.jump(&caller, &t, ln, "go_to");
        }
    }
    // Of each paragraph, its place in its program and the last place of its section.
    let mut places: HashMap<(&str, &str), (usize, usize)> = HashMap::default();
    for (program, ord) in &order {
        let mut end = ord.len().saturating_sub(1);
        for (i, (p, section)) in ord.iter().enumerate().rev() {
            places.insert((program, p), (i, if *section { end } else { i }));
            if *section {
                end = i.saturating_sub(1);
            }
        }
    }
    let mut left = RANGE_PER_LINE * lines.len();
    for (caller, program, first, last, ln) in ranges {
        let (Some(s), Some(e)) = (
            paragraphs.get(&(program.clone(), to_lower(&first))),
            paragraphs.get(&(program.clone(), to_lower(&last))),
        ) else {
            continue;
        };
        let place = |p: &str| places[&(program.as_str(), p)];
        let ((start, _), (at, end)) = (place(s), place(e));
        if at <= start {
            continue;
        }
        let reached = &order[&program][start + 1..=end];
        let reached = match left.checked_sub(reached.len()) {
            Some(n) => {
                left = n;
                reached
            }
            None => &reached[reached.len() - 1..],
        };
        for (p, _) in reached {
            c.jump(&caller, p, ln, "perform_range");
        }
    }
    Some(c.b.res)
}

/// A COBOL program or copybook.
pub(crate) fn is_cobol(file: &str) -> bool {
    matches!(
        to_lower(crate::langfamily::lang_ext(file)).as_str(),
        ".cbl" | ".cob" | ".cobol" | ".cpy"
    )
}

/// Upstream `resolve_cobol_copybook_performs`: a `PERFORM` that names no paragraph of its own
/// program binds to the one paragraph of that name in the program's files (itself and the
/// copybooks it copies, theirs included), or in a copybook's own files when no program copies it.
/// `results` hold the facts [`extract_cobol`] left in `cs_types`; `edges` are the
/// resolved ones (calls already made).
pub(crate) fn copybook_performs(results: &[Cow<'_, Result>], edges: &[Vec<Edge>]) -> Vec<Edge> {
    let cobol: Vec<&Result> = results
        .iter()
        .map(|r| &**r)
        .filter(|r| is_cobol(&r.file))
        .collect();
    if cobol.is_empty() {
        return Vec::new();
    }
    // Kinds: a file node, a program node, a paragraph (owner and label).
    let fids = FileIds::new(results);
    let mut files: BTreeSet<String> = BTreeSet::new();
    let mut programs: BTreeSet<String> = BTreeSet::new();
    let mut owner: HashMap<&str, &str> = HashMap::default();
    let mut labels: HashMap<&str, String> = HashMap::default();
    let mut copied: HashMap<String, BTreeSet<String>> = HashMap::default();
    for r in &cobol {
        let fid = fids.of(&r.file);
        files.insert(fid.clone());
        for s in &r.cs_types {
            if let Some(id) = s.strip_prefix("K ") {
                programs.insert(id.to_string());
            }
            let p: Vec<&str> = s.splitn(4, ' ').collect();
            if p[0] == "O" && p.len() == 4 {
                owner.insert(p[1], p[2]);
                labels.insert(p[1], to_upper(p[3]));
            }
        }
    }
    for r in &cobol {
        for s in &r.cs_types {
            if let Some(rest) = s.strip_prefix("C ")
                && let Some((from, target)) = rest.split_once(' ')
            {
                let t = fids.of(target);
                if files.contains(&t) {
                    copied.entry(from.to_string()).or_default().insert(t);
                }
            }
        }
    }
    let mut existing: HashSet<(String, String)> = edges
        .iter()
        .flatten()
        .filter(|e| e.relation == Relation::CALLS)
        .map(|e| (e.source.to_string(), e.target.to_string()))
        .collect();
    // Label -> its paragraphs, each with its owner.
    let mut by_label: HashMap<&str, Vec<(&str, &str)>> = HashMap::default();
    for (&p, &scope) in &owner {
        by_label.entry(&labels[p]).or_default().push((scope, p));
    }
    let units: Vec<BTreeSet<&str>> = programs.iter().map(|p| files_of(p, &copied)).collect();
    // The one paragraph of a name in each unit of a scope: many a `PERFORM` asks the same.
    let mut found: HashMap<(&str, String), Vec<&str>> = HashMap::default();
    let mut made = Vec::new();
    for r in &cobol {
        for s in &r.cs_types {
            let Some(rest) = s.strip_prefix("P ") else {
                continue;
            };
            let p: Vec<&str> = rest.splitn(3, ' ').collect();
            let [caller, name, loc] = p[..] else { continue };
            let scope = owner.get(caller).copied().unwrap_or(caller);
            let targets = found
                .entry((scope, to_upper(name)))
                .or_insert_with_key(|key| {
                    let Some(named) = by_label.get(key.1.as_str()) else {
                        return Vec::new();
                    };
                    let one = |u: &BTreeSet<&str>| {
                        let mut here = named.iter().filter(|(o, _)| *o != scope && u.contains(o));
                        here.next().filter(|_| here.next().is_none()).map(|p| p.1)
                    };
                    let mut pick = units.iter().filter(|u| u.contains(scope)).peekable();
                    let mut ids: Vec<&str> = if pick.peek().is_none() && files.contains(scope) {
                        one(&files_of(scope, &copied)).into_iter().collect()
                    } else {
                        pick.filter_map(one).collect()
                    };
                    let mut seen: HashSet<&str> = HashSet::default();
                    ids.retain(|id| seen.insert(id));
                    ids
                });
            for &target in targets.iter() {
                if target == caller || !existing.insert((caller.to_string(), target.to_string())) {
                    continue;
                }
                let n: i64 = loc.parse().unwrap_or(0);
                made.push(Edge {
                    source: caller.into(),
                    target: target.into(),
                    relation: Relation::CALLS,
                    confidence: Confidence::EXTRACTED,
                    confidence_score: 1.0,
                    source_file: file_of(&r.file),
                    source_location: line(n),
                    context: "copybook_perform",
                    ..Edge::default()
                });
            }
        }
    }
    made
}

/// `root` and every file that it copies, theirs included.
fn files_of<'a>(root: &'a str, copied: &'a HashMap<String, BTreeSet<String>>) -> BTreeSet<&'a str> {
    let mut seen = BTreeSet::from([root]);
    let mut stack = vec![root];
    while let Some(x) = stack.pop() {
        for c in copied.get(x).into_iter().flatten() {
            if seen.insert(c) {
                stack.push(c);
            }
        }
    }
    seen
}
