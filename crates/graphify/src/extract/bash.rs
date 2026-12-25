//! Port of `bash.go`. Filled by graphify-rs-ihc.35.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use arborist::Node;
use arborist_grammars::bash;

use super::builder::{Builder, line, node_text, parse_root, walk_kinds};
use super::extract::Result;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Relation, line as model_line, rel};

/// Go `bashFuncKinds` (`bash.go:43`): the mask of `function_definition`.
static BASH_FUNC_KINDS: OnceLock<u32> = OnceLock::new();

/// Go `extractBash`: `None` when the parse budget stops the parse (see `builder`). Function
/// definitions, `source`/`.` includes and call edges out of a shell script.
pub(crate) fn extract_bash(rel: &str, src: &[u8]) -> Option<Result> {
    extract_bash_with(rel, src, HashMap::new())
}

/// [`extract_bash`] with directory variables set from outside, each relative to the script's
/// own directory (a workflow step's `GITHUB_WORKSPACE`).
pub(super) fn extract_bash_with(
    rel: &str,
    src: &[u8],
    vars: HashMap<String, String>,
) -> Option<Result> {
    parse_root(src, bash::language(), |root| {
        let mut b = Builder::new(rel);
        // Collect all function names first so a command that invokes a script is not
        // mistaken for one, and a forward-defined function still shadows a runner.
        let funcs = collect_bash_funcs(root, src);
        let set = collect_bash_sets(root, src);
        // D-184: upstream's entry node `<name> script` (`extractors/bash.py:389-393`).
        let entry = format!("{}__entry", b.file_id);
        let label = format!("{} script", gostd::filepath::base(rel));
        b.add_node(&entry, &label, model_line(1));
        b.contains(&entry, model_line(1));
        bash_items(&mut b, root, src, &funcs, &set, vars);
        b.res
    })
}

/// Names this language's kinds in Go's init order and stores its masks (see `kinds`).
pub(super) fn register_kinds() {
    BASH_FUNC_KINDS.get_or_init(|| bash::language().kind_mask(&["function_definition"]));
}

/// Go `fieldText`.
fn field_text(n: Node<'_>, field: &str, src: &[u8]) -> String {
    n.child_by_field_name(field)
        .map_or_else(String::new, |c| node_text(c, src).into_owned())
}

/// Go `unquote`: `strings.Trim(s, "`\"'")`.
fn unquote(s: &str) -> &str {
    s.trim_matches(['`', '"', '\''])
}

/// Go `collectBashFuncs`: the function names defined anywhere in the file.
fn collect_bash_funcs(n: Node<'_>, src: &[u8]) -> HashSet<String> {
    let mask = *BASH_FUNC_KINDS
        .get()
        .expect("kinds::register_kinds was not called");
    let mut funcs = HashSet::new();
    walk_kinds(Some(n), mask, |cv| {
        let name = field_text(cv, "name", src);
        if !name.is_empty() {
            funcs.insert(name);
        }
        true
    });
    funcs
}

/// D-238: the variables the file may point away from the script's own directory: assigned
/// anything but a spelling of it, a `for`, a bare `local`/`declare`, `unset`, or a non-empty
/// `${V:=d}` / `${V:-d}` default. #926: each with the one file name its values end in, else "".
// ponytail: `read V` and `printf -v V` are not seen.
fn collect_bash_sets(n: Node<'_>, src: &[u8]) -> HashMap<String, String> {
    let mut set = HashMap::new();
    let mut insert = |name: String, value: &str| {
        let file = unquote(value).rsplit('/').next().unwrap_or("");
        let old = set.entry(name).or_insert_with(|| file.to_string());
        if old != file {
            old.clear();
        }
    };
    n.preorder(|c| {
        match c.kind() {
            "variable_assignment"
                if !(bash_own_dir(&field_text(c, "value", src)) && bash_pwd_after_cd(c, src)) =>
            {
                insert(field_text(c, "name", src), &field_text(c, "value", src));
            }
            "for_statement" => {
                insert(field_text(c, "variable", src), "");
            }
            // `export V` and `readonly V` leave the value.
            "declaration_command" | "unset_command"
                if !node_text(c, src).starts_with(['e', 'r']) =>
            {
                let mut kids: Vec<Node<'_>> = Vec::new();
                c.children(&mut kids);
                for k in kids {
                    if matches!(k.kind(), "variable_name" | "word") {
                        insert(node_text(k, src).into_owned(), "");
                    }
                }
            }
            "expansion" => {
                let t = node_text(c, src);
                if let Some(t) = t.strip_prefix("${") {
                    let (name, op) = bash_var_name(t);
                    let op = op.strip_prefix(':').unwrap_or(op);
                    if op.strip_prefix(['=', '-']).is_some_and(|d| d != "}") {
                        insert(name.to_string(), "");
                    }
                }
            }
            _ => {}
        }
        true
    });
    set
}

/// D-238: `value` is one substitution that names the script's own directory, in a spelling
/// `script_dir_path` may not read (`cd --`, `; pwd`, `pwd -P`, `readlink -f`).
fn bash_own_dir(value: &str) -> bool {
    let v = unquote(value);
    v.starts_with("$(")
        && v.ends_with(')')
        && v.matches("dirname ").count() == 1
        && v.matches("cd ").count() <= 1
        && (v.contains("$0") || v.contains("BASH_SOURCE"))
        && !v.replace("/dev/null", "").contains('/')
}

/// D-238: every command of `n` that follows its `cd` is a `pwd` with flags only.
fn bash_pwd_after_cd(n: Node<'_>, src: &[u8]) -> bool {
    let mut cd_end = None;
    let mut ok = true;
    n.preorder(|c| {
        if c.kind() == "command" {
            match cd_end {
                None if field_text(c, "name", src) == "cd" => cd_end = Some(c.end_byte()),
                // one inside the `cd`'s own argument is not after it
                Some(end) if c.start_byte() >= end => {
                    let text = node_text(c, src);
                    let mut words = gostd::strings::fields(&text).into_iter();
                    ok &= words.next() == Some("pwd") && words.all(|w| w.starts_with('-'));
                }
                _ => {}
            }
        }
        true
    });
    ok
}

/// `s` split after its leading variable name.
fn bash_var_name(s: &str) -> (&str, &str) {
    s.split_at(
        s.find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(s.len()),
    )
}

/// Go `bashItems`, with `bashFunc` folded in and the recursion on tree depth made a stack:
/// walks the statements directly under `n`. A caller is the id of the enclosing function
/// (`""` at file scope). Source/`.` commands always record an import; other commands record a
/// call only inside a function. Control-flow wrappers are descended so nested commands show.
fn bash_items(
    b: &mut Builder,
    n: Node<'_>,
    src: &[u8],
    funcs: &HashSet<String>,
    set: &HashMap<String, String>,
    // D-145: file-scope variables holding a directory relative to the script's own.
    mut vars: HashMap<String, String>,
) {
    // callers[0] is file scope; each stack entry is a statement with its caller's index.
    let mut callers: Vec<String> = vec![String::new()];
    let mut stack: Vec<(Node<'_>, usize)> = Vec::new();
    let mut buf: Vec<Node<'_>> = Vec::new();
    n.children(&mut buf);
    // D-184: `export`/`readonly`/`declare`/`local` commands directly under the program.
    let top: HashSet<u32> = buf
        .iter()
        .filter(|c| c.kind() == "declaration_command")
        .map(|c| c.start_byte())
        .collect();
    stack.extend(buf.iter().rev().map(|&c| (c, 0)));
    while let Some((c, caller)) = stack.pop() {
        if c.kind() == "declaration_command" && top.contains(&c.start_byte()) {
            // `bash.py:944-960`: a node and a `defines` edge per `NAME=value` operand; a bare
            // `export NAME` has none. The id is the function id's shape, so a variable and a
            // function of one name share the node (upstream keeps the first, edges both).
            let mut kids: Vec<Node<'_>> = Vec::new();
            c.children(&mut kids);
            for a in kids.iter().filter(|a| a.kind() == "variable_assignment") {
                let name = field_text(*a, "name", src);
                let name = gostd::strings::trim_space(&name);
                if !name.is_empty() {
                    let id = b.plain_id(&[name]);
                    b.add_node(&id, name, line(*a));
                    // `bash.py:958`: the file `defines` the variable.
                    let loc = line(*a);
                    b.res.edges.push(Edge {
                        source: (&b.file_id).into(),
                        target: id.into(),
                        relation: rel("defines"),
                        confidence: Confidence::EXTRACTED,
                        source_file: b.src,
                        source_location: loc,
                        ..Edge::default()
                    });
                }
            }
        }
        match c.kind() {
            "variable_assignment" if caller == 0 => {
                let name = field_text(c, "name", src);
                match script_dir_path(&field_text(c, "value", src), &vars, false) {
                    Some(dir) => vars.insert(name, dir),
                    None => vars.remove(&name),
                };
                buf.clear();
                c.children(&mut buf);
                stack.extend(buf.iter().rev().map(|&k| (k, caller)));
            }
            "function_definition" => {
                let name = field_text(c, "name", src);
                if name.is_empty() {
                    continue;
                }
                let id = b.id(&[&name]);
                b.def(&id, &name, &format!("{name}()"), line(c));
                // #340: upstream `bash.py:820` writes `defines`, not `def`'s `contains`.
                if let Some(e) = b.res.edges.last_mut() {
                    e.relation = rel("defines");
                }
                if let Some(body) = c.child_by_field_name("body") {
                    callers.push(id);
                    let idx = callers.len() - 1;
                    buf.clear();
                    body.children(&mut buf);
                    stack.extend(buf.iter().rev().map(|&k| (k, idx)));
                }
            }
            "command" => {
                bash_command(b, c, src, &callers[caller], funcs, &vars, set);
                // D-145: a `$(fn)` in an argument runs fn; one as the command name does not.
                let name = c.child_by_field_name("name");
                buf.clear();
                c.children(&mut buf);
                let mut subs: Vec<Node<'_>> = Vec::new();
                let mut walk: Vec<Node<'_>> =
                    buf.iter().copied().filter(|&k| Some(k) != name).collect();
                while let Some(k) = walk.pop() {
                    if k.kind() == "command_substitution" {
                        subs.push(k);
                    } else {
                        let mut kids: Vec<Node<'_>> = Vec::new();
                        k.children(&mut kids);
                        walk.extend(kids);
                    }
                }
                subs.sort_by_key(|k| std::cmp::Reverse(k.start_byte()));
                stack.extend(subs.into_iter().map(|k| (k, caller)));
            }
            _ => {
                buf.clear();
                c.children(&mut buf);
                stack.extend(buf.iter().rev().map(|&k| (k, caller)));
            }
        }
    }
}

/// Go `bashCommand`: `source x` / `. x` records an import of x; a script runner (`bash x.sh`)
/// or a bare `./x.sh` records a script_invocation calls edge to the invoked script's file
/// node; any other command inside a function records a call by the command's leading word.
fn bash_command(
    b: &mut Builder,
    n: Node<'_>,
    src: &[u8],
    caller_id: &str,
    funcs: &HashSet<String>,
    vars: &HashMap<String, String>,
    set: &HashMap<String, String>,
) {
    let name = field_text(n, "name", src);
    if name.is_empty() {
        return;
    }
    if name == "source" || name == "." {
        let raw = first_arg(n, src);
        // A script-dir path is relative to this file: `./` keeps a zero-hop `lib/x.sh` from
        // being read as a root-level corpus path.
        let spec = match script_dir_path(&raw, vars, true) {
            Some(p) if !p.starts_with('.') => format!("./{p}"),
            Some(p) => p,
            None => unquote(&raw).to_string(),
        };
        // D-238: a `$VAR` path on a variable the file sets to something not read above is not
        // guessed to be beside the script.
        let unknown = spec
            .split('$')
            .skip(1)
            .any(|v| set.contains_key(bash_var_name(v.trim_start_matches('{')).0));
        let spec = if unknown {
            // #926: only the name of the file is left, as evidence for a call.
            let var = spec.trim_start_matches(['$', '{']).trim_end_matches('}');
            let file = set
                .get(var)
                .map_or_else(|| gostd::path::base(&spec), String::clone);
            format!("$/{file}")
        } else {
            spec
        };
        // D-107: a spec that leaves the scan root is dropped, not bound.
        if !spec.is_empty() && !leaves_root(&b.file, &spec) {
            b.imp(&spec, line(n));
            // `bash.py:786-798`: a bare name that binds no file is `imports` of its id; D-238: a
            // `$VAR` path that binds no file is no edge at all (an empty name).
            if let Some(im) = b.res.imps.last_mut() {
                im.from_import = true;
                if spec.contains('$') {
                    im.up = vec![String::new()];
                } else if !spec.starts_with(['.', '/']) {
                    im.up = vec![spec];
                }
            }
        }
        return;
    }
    // A command whose name shadows a defined function is that function, not a
    // program invoking another script: skip the script-invocation edge (#1756).
    if !funcs.contains(&name) {
        let (tgt, invokes) = script_invocation_target(b, n, &name, src, vars);
        if !tgt.is_empty() {
            let at = b.res.edges.len();
            b.res.path_refs.push(format!("{at}\t{tgt}"));
            let tgt = make_id(&[&tgt]);
            // At file scope, the script's own file node is the caller.
            let caller = if caller_id.is_empty() {
                b.file_id.clone()
            } else {
                caller_id.to_string()
            };
            b.res.edges.push(Edge {
                source: caller.into(),
                target: tgt.into(),
                // D-225: a non-shell interpreter `invokes` the script (upstream #3802).
                relation: if invokes {
                    rel("invokes")
                } else {
                    Relation::CALLS
                },
                confidence: if invokes {
                    Confidence::INFERRED
                } else {
                    Confidence::EXTRACTED
                },
                weight: 1.0,
                source_file: b.src,
                source_location: line(n),
                context: "script_invocation",
                ..Edge::default()
            });
        }
    }
    if !caller_id.is_empty() {
        b.call(caller_id, &name, line(n));
    }
}

/// Go `scriptInvocationTarget`: the file-node id of a script this command runs, or `""` when
/// the command is not a static script invocation (a bare `./x.sh`, or a runner `bash x.sh`
/// with a literal first argument), resolved against the invoking script's directory. The flag
/// is set when a non-shell interpreter runs it (D-225: `invokes`, not `calls`).
fn script_invocation_target(
    b: &Builder,
    n: Node<'_>,
    cmd_name: &str,
    src: &[u8],
    vars: &HashMap<String, String>,
) -> (String, bool) {
    let none = (String::new(), false);
    let Some(name_node) = n.child_by_field_name("name") else {
        return none;
    };
    // D-225, upstream #3802: a bare `$VAR` command word (`"$PYTHON" x.py`) stands for an
    // interpreter; `$(...)` and a path (`"$DIR/run.sh" x.py`) do not.
    let var = unquote(cmd_name);
    // A workflow's `${{ }}` as the command word names no interpreter (upstream `gha_mode`).
    let var_interp = var.starts_with('$')
        && !var.contains("$(")
        && !var.contains('/')
        && !var.contains("__GHA_EXPR__");
    let invokes = var_interp || is_interpreter(cmd_name);
    let raw = if let Some(p) = script_dir_path(cmd_name, vars, true).filter(|p| p.ends_with(".sh"))
    {
        // D-145: a bare `$(dirname "$0")/x.sh` or `$ROOT/x.sh` in the script's own tree.
        p
    } else if cmd_name.ends_with(".sh") {
        // Bare `./x.sh`: the command name is the script and must be a literal
        // (no $VAR/command-substitution in the name).
        if bash_has_expansion(name_node) {
            return none;
        }
        cmd_name.to_string()
    } else if invokes || is_shell(cmd_name) {
        match first_arg_literal(n, src, cmd_name, vars) {
            // A variable may stand for any program: only upstream's script extensions count.
            Some(lit)
                if !var_interp
                    || [".py", ".js", ".mjs", ".cjs", ".rb", ".pl", ".sh"]
                        .iter()
                        .any(|e| lit.ends_with(e)) =>
            {
                lit
            }
            _ => return none,
        }
    } else {
        return none;
    };
    // A bare command must be a .sh; a runner argument may be any file.
    if gostd::path::ext(&raw).is_empty() {
        return none;
    }
    // An absolute script path would be joined onto the script's own directory: no edge.
    if raw.starts_with('/') || leaves_root(&b.file, &raw) {
        return none;
    }
    let dir = gostd::path::dir(&b.file);
    (gostd::path::join(&[&dir, &raw]), invokes)
}

/// D-107 (GHSA-g6c9-j4vm-mwq4): whether `spec`, taken relative to `file`'s directory, can name a
/// file outside the scan root: a UNC or backslash-rooted path, a drive path, or a `..` chain that
/// climbs above the root. Such a target is never bound to a corpus file. A single leading `/`
/// is left to the caller (`source /etc/profile` stays an external include).
fn leaves_root(file: &str, spec: &str) -> bool {
    let b = spec.as_bytes();
    if spec.starts_with(['\\'])
        || spec.starts_with("//")
        || (b.len() >= 3 && b[1] == b':' && matches!(b[2], b'/' | b'\\'))
    {
        return true;
    }
    let joined = gostd::path::join(&[&gostd::path::dir(file), spec]);
    joined == ".." || joined.starts_with("../")
}

/// Go `bashScriptRunners`, shell half: a shell whose first non-flag argument is a script it
/// `calls`.
fn is_shell(name: &str) -> bool {
    matches!(name, "bash" | "sh" | "zsh" | "ksh" | "dash")
}

/// Go `bashScriptRunners`, interpreter half, plus upstream's `python2` and `nodejs`: the first
/// non-flag argument is a script it `invokes` (D-225). php, deno and bun are Go's; upstream has
/// none of them, but they do run the file.
fn is_interpreter(name: &str) -> bool {
    matches!(
        name,
        "python"
            | "python2"
            | "python3"
            | "node"
            | "nodejs"
            | "ruby"
            | "perl"
            | "php"
            | "deno"
            | "bun"
    )
}

/// Go `firstArg` without the quote strip: the text of a command's first argument.
fn first_arg(n: Node<'_>, src: &[u8]) -> String {
    match n.child_by_field_name("argument") {
        Some(arg) => node_text(arg, src).into_owned(),
        None => String::new(),
    }
}

/// D-145 (upstream #5560, #5562, #5575, #2596): `word`, a double-quoted or bare path built from
/// the script's own directory, as a path relative to that directory: `$(dirname "$0")/x.sh`,
/// `$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib/x.sh`, or `$VAR/x.sh` where `VAR` was
/// assigned one of those at file scope. `None` for anything else, and for a literal tail that
/// has an expansion or a `..`. With `file` set the tail must be non-empty (a file, not a dir).
fn script_dir_path(word: &str, vars: &HashMap<String, String>, file: bool) -> Option<String> {
    let w = word.trim_matches(' ');
    let w = w
        .strip_prefix('"')
        .and_then(|x| x.strip_suffix('"'))
        .unwrap_or(w);
    let (base, rest) = if let Some(r) = w.strip_prefix("$(cd ") {
        let r = dirname_call(r.trim_start_matches(' ').trim_start_matches('"'))?;
        let mut hops = 0;
        let mut r = r;
        while let Some(x) = r.strip_prefix("/..") {
            hops += 1;
            r = x;
        }
        let r = r.trim_start_matches('"').trim_start_matches(' ');
        let r = r
            .strip_prefix("&&")?
            .trim_start_matches(' ')
            .strip_prefix("pwd")?;
        let r = r.trim_start_matches(' ').strip_prefix(')')?;
        (vec![".."; hops].join("/"), r)
    } else if w.starts_with("$(dirname ") {
        (String::new(), dirname_call(w)?)
    } else {
        let r = w.strip_prefix('$')?;
        let (name, r) = match r.strip_prefix('{') {
            Some(b) => b.split_once('}')?,
            None => r.split_at(
                r.find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .unwrap_or(r.len()),
            ),
        };
        (vars.get(name)?.clone(), r)
    };
    let tail = match rest {
        "" => "",
        _ => rest.strip_prefix('/')?,
    };
    if tail.split('/').any(|s| s == "..")
        || !tail
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._/-".contains(c))
        || (file && tail.is_empty())
    {
        return None;
    }
    Some(gostd::path::join(&[&base, tail]))
}

/// `$(dirname X)` at the start of `s`, `X` being `$0` or `$BASH_SOURCE` (quoted or braced, with
/// an optional `[0]`): the text after the closing paren.
fn dirname_call(s: &str) -> Option<&str> {
    let (arg, rest) = s.strip_prefix("$(dirname ")?.split_once(')')?;
    let arg = arg.trim_matches(' ').trim_matches('"');
    let arg = arg.strip_prefix('$')?;
    let arg = arg
        .strip_prefix('{')
        .and_then(|a| a.strip_suffix('}'))
        .unwrap_or(arg);
    matches!(arg, "0" | "BASH_SOURCE" | "BASH_SOURCE[0]").then_some(rest)
}

/// Go `firstArgLiteral`: the first argument's text, only when that argument is a static
/// literal (no shell expansion) and not a code flag; leading `-` flags are skipped.
fn first_arg_literal(
    n: Node<'_>,
    src: &[u8],
    runner: &str,
    vars: &HashMap<String, String>,
) -> Option<String> {
    let mut cur = n.walk();
    for arg in n.children_by_field_name("argument", &mut cur) {
        if bash_has_expansion(arg) {
            return script_dir_path(&node_text(arg, src), vars, true);
        }
        let txt = node_text(arg, src);
        let txt = unquote(&txt);
        if bash_code_flag(runner, txt) {
            return None;
        }
        if !txt.starts_with('-') {
            return Some(txt.to_string());
        }
    }
    None
}

/// Go `bashCodeFlag`: whether `flag` makes `runner` take a module or code string instead of a
/// file. `-e` is errexit for shells, so it only counts elsewhere.
fn bash_code_flag(runner: &str, flag: &str) -> bool {
    match runner {
        "bash" | "sh" | "zsh" | "ksh" | "dash" => flag == "-c",
        "python" | "python2" | "python3" => flag == "-m" || flag == "-c",
        "php" => flag == "-r", // php -e is a debugger flag
        _ => flag == "-e",
    }
}

/// Go `bashHasExpansion`: whether `n` contains any shell expansion or substitution.
fn bash_has_expansion(n: Node<'_>) -> bool {
    let mut found = false;
    n.preorder(|c| {
        if found {
            return false;
        }
        found = matches!(
            c.kind(),
            "expansion"
                | "simple_expansion"
                | "command_substitution"
                | "arithmetic_expansion"
                | "process_substitution"
        );
        !found
    });
    found
}

#[cfg(test)]
#[path = "tests/bash.rs"]
mod bash_tests;

#[cfg(test)]
#[path = "tests/bash_scriptinvocation.rs"]
mod bash_scriptinvocation_tests;

#[cfg(test)]
#[path = "tests/bash_scriptdir.rs"]
mod bash_scriptdir_tests;

#[cfg(test)]
#[path = "tests/bash_entry_vars.rs"]
mod bash_entry_vars_tests;
