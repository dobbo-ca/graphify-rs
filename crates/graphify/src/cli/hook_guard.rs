//! `graphify hook-guard search` (#354, D-246): a Claude Code PreToolUse hook that points a code
//! search at the graph. A port of upstream 0.9.126 `cli.py` `_run_hook_guard`, search only.
//! It never blocks: every path prints a nudge or nothing, and exits 0.

use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use gostd::json::{self, DecodeState, Unmarshal, Value};
use gostd::regexp::Regexp;
use gostd::strings::{fields, to_lower, trim_space};

use super::main::{out_dir, worktree_root};
use super::{Error, Out};
use crate::{detect::go_lossy, fsutil};

const SEARCH_COMMANDS: [&str; 10] = [
    "grep", "egrep", "fgrep", "zgrep", "rg", "ripgrep", "find", "fd", "ack", "ag",
];
/// Prefix words that wrap another command; the real executable follows them.
const WRAPPERS: [&str; 12] = [
    "sudo", "command", "exec", "nohup", "time", "nice", "ionice", "env", "xargs", "timeout",
    "stdbuf", "doas",
];
/// grep/rg/ag/ack options whose value is the next argument, never the pattern.
const VALUE_FLAGS: [&str; 24] = [
    "-t",
    "-T",
    "-g",
    "--type",
    "--type-not",
    "--glob",
    "--iglob",
    "-A",
    "-B",
    "-C",
    "-m",
    "--max-count",
    "-j",
    "--threads",
    "-f",
    "--file",
    "--include",
    "--exclude",
    "--exclude-dir",
    "--max-depth",
    "-d",
    "-D",
    "--color",
    "--colour",
];
/// Declaration keywords a pattern like `def load_config` carries; never the target.
const KEYWORDS: [&str; 17] = [
    "def",
    "class",
    "function",
    "func",
    "const",
    "let",
    "var",
    "import",
    "export",
    "async",
    "return",
    "struct",
    "interface",
    "type",
    "enum",
    "impl",
    "pub",
];
const DEFAULT_GRAPH: &str = "graphify-out/graph.json";
const NUDGE: &str = "graphify: this project has a knowledge graph at graphify-out/graph.json. \
`graphify ask \"<question>\"` returns the files and relations that matter for a question, \
usually in far fewer tokens than grepping raw files. Finding where something lives is what the \
graph answers; grep finds exact text in files the graph has already named. For one symbol, \
`graphify def <name>` and `graphify callers <name>` print file:line.";
const HINT_MAX_NODES: usize = 5;
const HINT_GRAPH_MAX_BYTES: u64 = 24 << 20;

/// `hook-guard <kind> [--strict]`. `search` and `gemini` speak: hooks that upstream `claude
/// install` committed also call `read` and `compact`, which must do nothing here.
pub(super) fn cmd_hook_guard(rest: &[std::ffi::OsString], stdout: Out<'_>) -> Result<(), Error> {
    if rest.first().is_some_and(|k| k == "gemini") {
        // Gemini CLI's BeforeTool hook must always decide, or the tool is blocked.
        let mut b = br#"{"decision":"allow""#.to_vec();
        if Path::new(&out_dir()).join("graph.json").is_file() {
            b.extend_from_slice(br#","additionalContext":"#);
            json::append_string(&mut b, NUDGE.as_bytes(), false);
        }
        b.push(b'}');
        let _ = stdout.write_all(&b);
    } else if rest.first().is_some_and(|k| k == "search") {
        // A bug must not surface as a failed hook.
        if let Ok(Some(text)) = std::panic::catch_unwind(search) {
            let mut b =
                br#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","additionalContext":"#
                    .to_vec();
            json::append_string(&mut b, text.as_bytes(), false);
            b.extend_from_slice(b"}}\n");
            let _ = stdout.write_all(&b);
        }
    }
    Ok(())
}

/// The nudge for the tool call on stdin, or `None` to stay silent.
fn search() -> Option<String> {
    let mut input = Vec::new();
    io::stdin().read_to_end(&mut input).ok()?;
    let payload = json::unmarshal::<Value>(&input).ok()?;
    let Value::Object(d) = &payload else {
        return None;
    };
    let t = match d.get("tool_input") {
        None => d,
        Some(Value::Object(t)) => t,
        Some(_) => return None,
    };
    let command = match t.get("command") {
        None | Some(Value::Null) => "",
        Some(Value::String(s)) => s,
        Some(_) => return None,
    };
    let pattern = match t.get("pattern") {
        Some(Value::String(s)) => s.as_str(),
        _ => "",
    };
    let is_grep = command.is_empty()
        && !pattern.is_empty()
        && match d.get("tool_name") {
            None | Some(Value::Null) => true,
            Some(Value::String(n)) => n == "Grep",
            Some(_) => false,
        };
    if !is_grep && !invokes_search(command) {
        return None;
    }
    let out = out_dir();
    let graph = Path::new(&out).join("graph.json");
    // D-310: in a worktree with no graph yet, the first query builds it.
    if !graph.is_file() && worktree_root(".").is_none() {
        return None;
    }

    let cwd = fs::canonicalize(".").ok()?;
    let project = std::env::var_os("CLAUDE_PROJECT_DIR").filter(|v| !v.is_empty());
    let root = project.map_or_else(|| cwd.clone(), |p| resolve(&cwd, Path::new(&p)));
    if is_grep {
        let path = match t.get("path") {
            None => ".",
            Some(Value::String(s)) => s,
            Some(_) => return None,
        };
        let target = resolve(&root, Path::new(path));
        let in_output = [out.as_str(), "graphify-out"]
            .iter()
            .any(|o| target.starts_with(resolve(&root, Path::new(o))));
        if in_output || !target.starts_with(&root) {
            return None;
        }
    } else if outside_project(command, &cwd, &root) {
        return None;
    }
    if !nudge_allowed(d, Path::new(&out)) {
        return None;
    }

    let mut text = NUDGE.to_string();
    if crate::detect::graphify_out_env().is_some() {
        text = text.replace(DEFAULT_GRAPH, &graph.display().to_string());
    }
    let terms = if is_grep {
        pattern_terms(pattern)
    } else {
        command_terms(command)
    };
    text.push_str(&hint(&graph, &terms));
    Some(text)
}

/// `(name, args, piped)` for each command a Bash string executes: heredoc bodies are dropped, a
/// quoted span is one word `Q`, and the string is split at shell operators.
fn bash_commands(command: &str) -> Vec<(String, Vec<String>, bool)> {
    let heredoc = Regexp::must_compile(r#"<<-?\s*(?:'(\w+)'|"(\w+)"|(\w+))"#);
    let mut text = command.to_string();
    let mut from = 0;
    while let Some((start, end)) = heredoc.find_string_index_at(&text, from) {
        let Some(nl) = text[end..].find('\n').map(|i| end + i + 1) else {
            break;
        };
        let word = text[start..end]
            .trim_start_matches(['<', '-'])
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_');
        // The body ends at the line that is the word; unterminated, it runs to the end.
        let mut body = 0;
        for line in text[nl..].split_inclusive('\n') {
            body += line.len();
            if trim_space(line) == word {
                break;
            }
        }
        text.replace_range(nl..nl + body, "");
        from = nl;
    }
    for quoted in ["'[^']*'", r#""[^"]*""#] {
        text = Regexp::must_compile(quoted).replace_all_string(&text, "Q");
    }

    let operators = Regexp::must_compile(r"\|\|?|[;&\n]|\$\(|`|\(|\)|\{|\}");
    let mut found = operators.find_all_string_index(&text, -1);
    found.push((text.len(), text.len()));
    let (mut out, mut piped, mut at, mut before) = (Vec::new(), false, 0, "");
    for (start, end) in found {
        let tokens = fields(&text[at..start]);
        if before == "|" || before == "||" {
            piped = before == "|";
        }
        (at, before) = (end, &text[start..end]);
        if tokens.is_empty() {
            continue;
        }
        let segment_piped = std::mem::take(&mut piped);
        let mut i = 0;
        while let Some(tok) = tokens.get(i) {
            i += 1;
            let last = tok.rsplit('/').next().unwrap_or(tok);
            if last.contains('=') && !tok.starts_with(['-', '/']) {
                continue; // VAR=value prefix
            }
            let name = base_name(tok);
            if WRAPPERS.contains(&name.as_str()) {
                while tokens.get(i).is_some_and(|t| t.starts_with('-')) {
                    i += 1;
                }
                continue;
            }
            let args = tokens[i..].iter().map(|s| s.to_string()).collect();
            out.push((name, args, segment_piped));
            break;
        }
    }
    out
}

/// A token's executable name: basename, lower case, no `.exe`.
fn base_name(token: &str) -> String {
    let name = to_lower(token.rsplit(['/', '\\']).next().unwrap_or(token));
    name.strip_suffix(".exe").unwrap_or(&name).to_string()
}

/// Whether a Bash command runs a search tool, or a `sed`/`awk` that opens files itself.
fn invokes_search(command: &str) -> bool {
    bash_commands(command).iter().any(|(name, args, piped)| {
        let name = name.as_str();
        if SEARCH_COMMANDS.contains(&name) {
            return true;
        }
        if name == "git" {
            return args.iter().take(3).any(|a| a == "grep");
        }
        if !matches!(name, "sed" | "awk") || *piped {
            return false;
        }
        let in_place = args.iter().any(|a| {
            a.starts_with("--in-place")
                || if name == "awk" {
                    a.starts_with("-i")
                } else {
                    a.starts_with('-') && !a.starts_with("--") && a.contains('i')
                }
        });
        // The program and at least one file.
        let operands = args
            .iter()
            .filter(|a| !a.starts_with('-') && !a.contains('='));
        !in_place && operands.count() >= 2
    })
}

/// Python `shlex.split`; `None` on an unterminated quote or a trailing backslash.
fn shell_split(s: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\r' | '\n' => out.extend(word.take()),
            '\\' => word.get_or_insert_default().push(chars.next()?),
            '\'' | '"' => {
                let w = word.get_or_insert_default();
                loop {
                    match chars.next()? {
                        q if q == c => break,
                        '\\' if c == '"' => {
                            let next = chars.next()?;
                            if next != '"' && next != '\\' {
                                w.push('\\');
                            }
                            w.push(next);
                        }
                        other => w.push(other),
                    }
                }
            }
            _ => word.get_or_insert_default().push(c),
        }
    }
    out.extend(word);
    Some(out)
}

/// Python `Path.resolve()`: `path` against the resolved `base`, symlinks followed as far as the
/// path exists.
fn resolve(base: &Path, path: &Path) -> PathBuf {
    let mut out = base.to_path_buf();
    for part in path.components() {
        match part {
            Component::CurDir => continue,
            Component::ParentDir => {
                out.pop();
            }
            _ => out.push(part),
        }
        if let Ok(real) = fs::canonicalize(&out) {
            out = real;
        }
    }
    out
}

/// Whether every literal target of a simple grep/rg command is outside the project. Anything
/// this cannot read (composition, expansion, wrappers, unknown options) is not.
fn outside_project(command: &str, cwd: &Path, root: &Path) -> bool {
    if command.contains(['$', '`', ';', '&', '|', '<', '>', '\n', '\\']) {
        return false;
    }
    let Some(tokens) = shell_split(command) else {
        return false;
    };
    let grep = |t: &String| {
        let name = t.rsplit('/').next().unwrap_or(t);
        SEARCH_COMMANDS[..6].contains(&name)
    };
    if !tokens.first().is_some_and(grep) {
        return false;
    }
    let short = Regexp::must_compile("^-[nriIvVwxlLchHqsoEFGPRUa]+$");
    let (mut positional, mut explicit_pattern, mut options) = (Vec::new(), false, true);
    let mut args = tokens[1..].iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if !options || !arg.starts_with('-') {
            positional.push(arg);
        } else if arg == "--" {
            options = false;
        } else if matches!(arg, "-e" | "--regexp" | "-f" | "--file") {
            if args.next().is_none() {
                return false;
            }
            explicit_pattern = true;
        } else if arg.starts_with("--regexp=") || arg.starts_with("--file=") {
            explicit_pattern = true;
        } else if VALUE_FLAGS.contains(&arg) {
            if args.next().is_none() {
                return false;
            }
        } else if arg.starts_with("--") {
            let joined = arg
                .split_once('=')
                .is_some_and(|(flag, _)| VALUE_FLAGS.contains(&flag));
            let known = matches!(
                arg,
                "--ignore-case"
                    | "--line-number"
                    | "--recursive"
                    | "--fixed-strings"
                    | "--word-regexp"
                    | "--invert-match"
            );
            if !joined && !known {
                return false;
            }
        } else if !short.match_string(arg) {
            return false;
        }
    }
    let paths = &positional[usize::from(!explicit_pattern).min(positional.len())..];
    let unreadable = |p: &&str| {
        p.is_empty() || *p == "-" || p.contains(['$', '`', '*', '?', '[', ']', '{', '}', '~'])
    };
    !paths.is_empty()
        && !paths.iter().any(unreadable)
        && paths
            .iter()
            .all(|p| !resolve(cwd, Path::new(p)).starts_with(root))
}

/// At most GRAPHIFY_HOOK_NUDGE_CAP (5) nudges per session and agent; a call without a session id cannot be
/// counted, and a counter that cannot be written never costs the nudge.
fn nudge_allowed(payload: &std::collections::BTreeMap<String, Value>, out: &Path) -> bool {
    let text = |k| match payload.get(k) {
        Some(Value::String(s)) => s.as_str(),
        _ => "",
    };
    let mut key: String = text("session_id")
        .chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if key.is_empty() {
        return true;
    }
    let agent = text("agent_id");
    if !agent.is_empty() {
        // Hashed so long ids cannot truncate two agents into one key.
        key.push('-');
        for b in &gostd::sha256::sum256(agent.as_bytes())[..8] {
            key.push_str(&format!("{b:02x}"));
        }
    }
    // 0 or a non-number disables the cap.
    let cap = std::env::var_os("GRAPHIFY_HOOK_NUDGE_CAP").map_or(5, |v| {
        trim_space(&go_lossy(v.as_encoded_bytes()))
            .parse::<i64>()
            .unwrap_or(0)
    });
    let cache = out.join("cache");
    let dir = cache.join("hook_sessions");
    let marker = dir.join(format!("{key}.nudges"));
    // The out directory is repository content: a committed link or FIFO there is never followed.
    if escapes(out)
        || cache.is_symlink()
        || dir.is_symlink()
        || fs::symlink_metadata(&marker).is_ok_and(|m| !m.is_file())
    {
        return true;
    }
    let count = fs::read_to_string(&marker)
        .ok()
        .and_then(|s| trim_space(&s).parse::<i64>().ok())
        .unwrap_or(0);
    if 0 < cap && cap <= count {
        return false;
    }
    let next = count.saturating_add(1).to_string();
    let written = fs::create_dir_all(&dir)
        .and_then(|()| fsutil::write_file_atomic(&marker, next.as_bytes(), 0o644));
    if written.is_ok() && count == 0 {
        remove_old_counters(&dir);
    }
    true
}

/// Whether `out` is a symlink that leaves the directory holding it.
pub(super) fn escapes(out: &Path) -> bool {
    // Without a trailing `/`, which would make the test follow the link.
    let out = &out.components().collect::<std::path::PathBuf>();
    if !out.is_symlink() {
        return false;
    }
    let parent = out.parent().filter(|p| !p.as_os_str().is_empty());
    !fs::canonicalize(parent.unwrap_or(Path::new(".")))
        .is_ok_and(|p| fs::canonicalize(out).is_ok_and(|o| o.starts_with(p)))
}

#[allow(clippy::disallowed_methods)] // read_dir: every old file goes, in any order
fn remove_old_counters(dir: &Path) {
    let Some(cutoff) = SystemTime::now().checked_sub(Duration::from_secs(86400)) else {
        return;
    };
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        // `metadata` here does not follow a symlink, so only regular files pass.
        if entry.path().extension().is_some_and(|e| e == "nudges")
            && entry
                .metadata()
                .is_ok_and(|m| m.is_file() && m.modified().is_ok_and(|t| t < cutoff))
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Identifier-like words in a search pattern (regex escapes and declaration keywords dropped),
/// at most three.
fn pattern_terms(pattern: &str) -> Vec<String> {
    let bare = Regexp::must_compile(r"\\.").replace_all_string(pattern, " ");
    Regexp::must_compile("[A-Za-z_][A-Za-z0-9_]{2,}")
        .find_all_string(&bare, -1)
        .into_iter()
        .filter(|w| !KEYWORDS.contains(&to_lower(w).as_str()))
        .take(3)
        .map(String::from)
        .collect()
}

/// The words of a shell content search's pattern argument.
fn command_terms(command: &str) -> Vec<String> {
    let tokens = shell_split(command).unwrap_or_default();
    for (i, token) in tokens.iter().enumerate() {
        let name = base_name(token);
        // find/fd match file names, which labels do not, and a search fed by a pipe filters
        // that output, not the code.
        if !SEARCH_COMMANDS.contains(&name.as_str())
            || name == "find"
            || name == "fd"
            || (i > 0 && tokens[i - 1] == "|")
        {
            continue;
        }
        let mut args = tokens[i + 1..].iter();
        while let Some(arg) = args.next() {
            if arg == "-e" || arg == "--regexp" {
                return args.next().map_or_else(Vec::new, |p| pattern_terms(p));
            }
            if VALUE_FLAGS.contains(&arg.as_str()) {
                args.next();
            } else if !arg.starts_with('-') {
                return pattern_terms(arg); // the first positional argument is the pattern
            }
        }
        break;
    }
    Vec::new()
}

/// The three fields of a graph.json node the hint reads.
#[derive(Default)]
struct HintNode {
    label: String,
    file: String,
    location: String,
}

#[derive(Default)]
struct HintGraph(Vec<HintNode>);

impl Unmarshal for HintGraph {
    const GO_TYPE: &'static str = "HintGraph";

    fn unmarshal_json(&mut self, d: &mut DecodeState<'_>) -> Result<(), json::Error> {
        d.read_object(|d, name| {
            if name != "nodes" {
                return d.skip_value();
            }
            d.read_array(|d, _| {
                let mut n = HintNode::default();
                d.read_object(|d, name| match name.as_str() {
                    "label" => d.value(&mut n.label),
                    "source_file" => d.value(&mut n.file),
                    "source_location" => d.value(&mut n.location),
                    _ => d.skip_value(),
                })?;
                self.0.push(n);
                Ok(())
            })
        })
    }
}

/// A graph field as one inert line: graph.json is repository content, so no newline, control
/// character or backtick may reach the model-facing hint.
fn hint_text(value: &str, cap: usize) -> String {
    let clean: String = value
        .chars()
        .map(|c| {
            // Controls, and the bidi and zero-width characters that hide or reorder text.
            let hidden = matches!(c, '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}')
                || matches!(c, '\u{2060}'..='\u{2069}' | '\u{feff}');
            if c.is_control() || hidden || c == '`' {
                ' '
            } else {
                c
            }
        })
        .collect();
    let text = fields(&clean).join(" ");
    if text.chars().count() <= cap {
        return text;
    }
    let head: String = text.chars().take(cap - 1).collect();
    head + "…"
}

/// A command to run and the nodes whose label matches the searched terms; empty for no match,
/// an oversized graph or one that cannot be read.
fn hint(graph: &Path, terms: &[String]) -> String {
    if terms.is_empty() || !fs::metadata(graph).is_ok_and(|m| m.len() <= HINT_GRAPH_MAX_BYTES) {
        return String::new();
    }
    let Ok(data) = fs::read(graph) else {
        return String::new();
    };
    let mut g = HintGraph::default();
    // A syntax error leaves it empty; a field of the wrong type is only skipped.
    let _ = json::unmarshal_into(&data, &mut g);
    let lowered: Vec<String> = terms.iter().map(|t| to_lower(t)).collect();
    // Exact label matches first, then labels containing a term; shorter labels first. Short
    // terms (`src`, `app`) only match exactly: as substrings they hit every path.
    let mut ranked: Vec<(bool, usize, &HintNode)> =
        g.0.iter()
            .filter_map(|n| {
                let label = to_lower(&n.label);
                let key = label
                    .strip_suffix("()")
                    .unwrap_or(&label)
                    .trim_start_matches('.');
                let exact = lowered.iter().any(|t| t == key);
                let near = lowered
                    .iter()
                    .any(|t| t.len() >= 5 && key.contains(t.as_str()));
                (exact || near).then(|| (!exact, key.chars().count(), n))
            })
            .collect();
    ranked.sort_by_key(|r| (r.0, r.1));
    let Some(&(partial, _, first)) = ranked.first() else {
        return String::new();
    };
    // An exact label is a search term plus "." or "()", safe to quote. `query` is a regex.
    // `explain` refuses a label that two nodes share.
    let shared =
        g.0.iter()
            .filter(|n| n.label == first.label)
            .nth(1)
            .is_some();
    let command = if partial || shared {
        format!("graphify query \"{}\"", terms.join("|"))
    } else {
        format!("graphify explain \"{}\"", first.label)
    };
    let mut text = format!("\nStart with: `{command}`\nWhat the graph already has for this call:");
    for (_, _, n) in ranked.iter().take(HINT_MAX_NODES) {
        let file = if n.file.is_empty() { "?" } else { &n.file };
        let mut location = hint_text(&n.location, 20);
        if !location.is_empty() {
            location.insert(0, ' ');
        }
        text.push_str(&format!(
            "\n- {} ({}{location})",
            hint_text(&n.label, 80),
            hint_text(file, 120)
        ));
    }
    text
}
