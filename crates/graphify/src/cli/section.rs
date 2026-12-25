//! `section` and `cycles` (upstream graphify 0.9.126, D-147): the text of a Markdown section read
//! from its source file, and the file-level import cycles of a graph.json.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use gostd::strconv::atoi;

use super::main::{
    encode_indented, ensure_graph, load_graph_at, lookup_err, model_of, parse_graph_flag, strs,
};
use super::{Error, Out, querylog};
use crate::{analyze, query, security};

const DEFAULT_MAX_CHARS: usize = 8000;

const SECTION_USAGE: &str = "usage: graphify section \"<heading>\" | \"path/file.md::<heading>\" [--max-chars N] [--graph path]";

/// `section` and `cycles` read the current tree only: a skipped `--ref` would answer for it.
fn reject_ref(args: &[String]) -> Result<(), Error> {
    match args
        .iter()
        .find(|a| *a == "--ref" || a.starts_with("--ref="))
    {
        Some(a) => Err(Error::Msg(format!("unknown flag {a}"))),
        None => Ok(()),
    }
}

/// `section "<heading>" [--max-chars N] [--graph path]`: the heading's text through the line
/// before the next heading of the same or a shallower level, read from the file as it is now.
pub fn cmd_section(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let args = strs(args);
    if matches!(args.as_slice(), [a] if a == "--help" || a == "-h") {
        return w!(stdout, "{SECTION_USAGE}\n");
    }
    let (positionals, graph_path) = parse_graph_flag(args);
    reject_ref(&positionals)?;
    let Some((label, flags)) = positionals.split_first() else {
        return Err(Error::Msg(SECTION_USAGE.to_string()));
    };
    let mut max_chars = DEFAULT_MAX_CHARS;
    let mut i = 0;
    while i < flags.len() {
        if let (Some(v), "--max-chars") = (flags.get(i + 1), flags[i].as_str()) {
            let n = atoi(v)
                .map_err(|_| Error::Msg(format!("--max-chars needs an integer, got '{v}'")))?;
            max_chars = n.max(1) as usize;
            i += 1;
        }
        i += 1;
    }
    ensure_graph(&graph_path, std::slice::from_ref(label), stderr)?;
    let g = load_graph_at(graph_path.clone())?;
    let n = query::resolve_section(&g, label).map_err(|e| lookup_err(e, stderr))?;
    // Reads stay inside the project root of the graph (its `.graphify_root` marker, else the
    // parent of graphify-out), as `explain` and `lookup` resolve it.
    let root = PathBuf::from(super::lookup::source_root(&graph_path));
    let text = read_section(n, &root, max_chars).map_err(Error::Msg)?;
    w!(stdout, "{text}\n")?;
    querylog::log_query("section", label, &g.path, None, Some(1), Vec::new());
    Ok(())
}

/// `read_section` + `format_section`: the printed section of heading node `n`.
fn read_section(n: &query::Node, root: &Path, max_chars: usize) -> Result<String, String> {
    let (label, source_file) = (&n.label, &n.source_file);
    if !query::is_section_node(n) {
        return Err(format!(
            "'{label}' is not a Markdown heading. get_section reads Markdown sections only."
        ));
    }
    // Its `source_file` is in another repo's tree: the file of that path here is not it.
    if !n.repo.is_empty() {
        return Err(format!(
            "'{label}' comes from a merged multi-repo graph. Read it from that repo's own graph."
        ));
    }
    let outside = || format!("Refusing to read '{source_file}': it is outside the project.");
    let root = root.canonicalize().map_err(|_| outside())?;
    let path = root
        .join(source_file)
        .canonicalize()
        .map_err(|_| outside())?;
    if !path.starts_with(&root) {
        return Err(outside());
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("Could not read {source_file}: {e}"))?;
    let src = crate::detect::go_lossy(&bytes);
    let lines: Vec<&str> = src.lines().collect();
    let heads = crate::extract::markdown_headings(&src);

    let recorded: usize = gostd::strings::trim_space(&n.source_location)
        .strip_prefix('L')
        .and_then(|d| d.parse().ok())
        .unwrap_or(0);
    let same: Vec<_> = heads
        .iter()
        .filter(|h| {
            h.2 == *label || security::sanitize_label(&h.2) == security::sanitize_label(label)
        })
        .collect();
    // The recorded line wins. A heading that moved is followed only when its title is unique in
    // the file; with several, guessing could return the wrong one.
    let hit = same
        .iter()
        .find(|h| h.0 == recorded)
        .or_else(|| (same.len() == 1).then(|| &same[0]));
    let Some(&&(start, level, _)) = hit else {
        return Err(format!(
            "'{label}' is no longer at line {recorded} of {source_file}. \
             Run `graphify update .` to refresh the graph."
        ));
    };
    let moved = start != recorded;
    let mut end = heads
        .iter()
        .find(|h| h.0 > start && h.1 <= level)
        .map_or(lines.len(), |h| h.0 - 1);
    while end > start
        && lines
            .get(end - 1)
            .is_none_or(|l| gostd::strings::trim_space(l).is_empty())
    {
        end -= 1;
    }
    if end < start {
        return Err(format!("{source_file} has no text for '{label}'."));
    }
    let body = lines[start - 1..end]
        .iter()
        .map(|l| {
            l.chars()
                .filter(|c| !matches!(c, '\0'..='\x08' | '\x0b'..='\x1f' | '\x7f'))
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    let body = security::redact_secrets(&body);
    let truncated = body.chars().count() > max_chars;
    let body: String = if truncated {
        body.chars().take(max_chars).collect()
    } else {
        body
    };

    let sf = security::sanitize_label(source_file);
    let mut out = format!("Section: {label}  [{sf}:L{start}-L{end}]\n");
    if moved {
        out.push_str(
            "Note: The heading moved since indexing; run `graphify update .` to refresh the graph.\n",
        );
    }
    if truncated {
        out.push_str(&format!(
            "Note: Truncated; read {sf} lines {start}-{end} for the rest.\n"
        ));
    }
    out.push('\n');
    out.push_str(&body);
    Ok(out)
}

/// One cycle as `cycles --json` prints it.
struct CycleRecord {
    cycle: Vec<String>,
    length: i64,
    why: &'static str,
}

gostd::json_fields!(CycleRecord, "cli.CycleRecord", {
    cycle => "cycle",
    length => "length",
    why => "why",
});

/// `cycles [--max-length N] [--top N] [--graph path] [--json]` (also `import-cycles`): circular
/// import dependencies at the file level.
pub fn cmd_cycles(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let (positionals, graph_path) = parse_graph_flag(strs(args));
    reject_ref(&positionals)?;
    let (mut max_len, mut top, mut as_json) = (5, 20, false);
    let int =
        |flag: &str, v: &str| atoi(v).map_err(|_| Error::Msg(format!("{flag} must be an integer")));
    let mut i = 0;
    while i < positionals.len() {
        let a = positionals[i].as_str();
        let next = positionals.get(i + 1);
        if next.is_none() && matches!(a, "--max-length" | "--top" | "--graph") {
            return Err(Error::Msg(format!("{a} requires a value")));
        }
        if a == "--json" {
            as_json = true;
        } else if let (Some(v), "--max-length") = (next, a) {
            max_len = int("--max-length", v)?;
            i += 1;
        } else if let Some(v) = a.strip_prefix("--max-length=") {
            max_len = int("--max-length", v)?;
        } else if let (Some(v), "--top") = (next, a) {
            top = int("--top", v)?;
            i += 1;
        } else if let Some(v) = a.strip_prefix("--top=") {
            top = int("--top", v)?;
        }
        i += 1;
    }
    if max_len < 1 {
        return Err(Error::Msg("--max-length must be >= 1".to_string()));
    }
    if top < 0 {
        return Err(Error::Msg("--top must be >= 0".to_string()));
    }
    ensure_graph(&graph_path, &[], stderr)?;
    let g = load_graph_at(graph_path)?;
    let out = cycles_report(&g, max_len, top, as_json)?;
    w!(stdout, "{out}\n")
}

/// The text `cycles` prints for the loaded graph `g`.
pub(super) fn cycles_report(
    g: &query::Graph,
    max_len: i64,
    top: i64,
    as_json: bool,
) -> Result<String, Error> {
    let cycles = if top < 1 {
        Vec::new()
    } else {
        let m = model_of(g);
        // Two-file cycles first, as upstream: the capped analysis could otherwise fill with
        // longer cycles before it reaches one.
        let mut cycles = if max_len >= 2 {
            analyze::import_cycles(&m, 2, top)
        } else {
            Vec::new()
        };
        if max_len > 2 {
            cycles.extend(
                analyze::import_cycles(&m, max_len, top)
                    .into_iter()
                    .filter(|c| c.files.len() > 2),
            );
        }
        if max_len < 2 {
            cycles = analyze::import_cycles(&m, max_len, top);
        }
        cycles.truncate(top as usize);
        // Upstream shows each cycle from its smallest filename; the analysis starts at the largest.
        for c in &mut cycles {
            if let Some(at) = (0..c.files.len()).min_by_key(|&i| &c.files[i]) {
                c.files.rotate_left(at);
            }
        }
        cycles
    };
    if as_json {
        let recs: Vec<CycleRecord> = cycles
            .into_iter()
            .map(|c| CycleRecord {
                length: c.files.len() as i64,
                cycle: c.files,
                why: "circular dependency",
            })
            .collect();
        let mut buf = Vec::new();
        encode_indented(&mut buf, &recs)?;
        return Ok(crate::detect::go_lossy(&buf)
            .trim_end_matches('\n')
            .to_string());
    }
    if cycles.is_empty() {
        return Ok("No circular import dependencies detected.".to_string());
    }
    let mut lines = vec![format!("Import cycles ({} found):", cycles.len())];
    for (rank, c) in cycles.iter().enumerate() {
        let mut chain: Vec<String> = c
            .files
            .iter()
            .map(|f| security::sanitize_label(f))
            .collect();
        chain.push(chain[0].clone());
        lines.push(format!(
            "  {}. {} (length {})",
            rank + 1,
            chain.join(" -> "),
            c.files.len()
        ));
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
#[path = "tests/section.rs"]
mod section_tests;
