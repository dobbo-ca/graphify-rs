//! Port of `bash.go`. Filled by graphify-rs-ihc.35.

use crate::fasthash::{HashMap, HashSet};
use std::cell::{Cell, OnceCell};
use std::rc::Rc;
use std::sync::OnceLock;

use arborist::Node;
use arborist_grammars::bash;

use super::builder::{Builder, line, node_text, parse_root, walk_kinds};
use super::extract::Result;
use super::markdown::MAX_PATH;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Loc, Relation, line as model_line, rel};

/// Go `bashFuncKinds` (`bash.go:43`): the mask of `function_definition`.
static BASH_FUNC_KINDS: OnceLock<u32> = OnceLock::new();

/// The most paths that one `source` in `for` loops and functions names, and all of a file: nested
/// loops multiply them.
const SOURCE_PATHS: usize = 1024;
const FILE_PATHS: usize = 1 << 16;

/// Go `extractBash`: `None` when the parse budget stops the parse (see `builder`). Function
/// definitions, `source`/`.` includes and call edges out of a shell script.
pub(crate) fn extract_bash(rel: &str, src: &[u8]) -> Option<Result> {
    extract_bash_with(rel, src, HashMap::default())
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
        let set = BashSets {
            values: collect_bash_sets(root, src),
            root,
            calls: OnceCell::new(),
            left: Cell::new(FILE_PATHS),
        };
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

/// What a script assigns and calls.
struct BashSets<'t> {
    /// See [`collect_bash_sets`].
    values: HashMap<String, String>,
    root: Node<'t>,
    /// See [`bash_args`].
    calls: OnceCell<HashMap<String, Vec<Vec<String>>>>,
    /// What is left of [`FILE_PATHS`].
    left: Cell<usize>,
}

/// A function or a `for` around a statement; the file, without a node, is the first.
struct Scope<'t> {
    /// The id of the function around it, `""` at file scope.
    caller: Rc<str>,
    node: Option<Node<'t>>,
    /// The place of the scope around this one.
    up: usize,
}

/// Go `collectBashFuncs`: the function names defined anywhere in the file.
fn collect_bash_funcs(n: Node<'_>, src: &[u8]) -> HashSet<String> {
    let mask = *BASH_FUNC_KINDS
        .get()
        .expect("kinds::register_kinds was not called");
    let mut funcs = HashSet::default();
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
/// `${V:=d}` / `${V:-d}` default. #926: each with its one value, or `/` and the one file name its
/// values end in, else "".
// ponytail: `read V` and `printf -v V` are not seen.
fn collect_bash_sets(n: Node<'_>, src: &[u8]) -> HashMap<String, String> {
    let mut set = HashMap::default();
    let mut insert = |name: String, value: &str| {
        let file = |v: &str| unquote(v).rsplit('/').next().unwrap_or("").to_string();
        let old = set.entry(name).or_insert_with(|| value.to_string());
        if old != value {
            *old = match file(value) {
                f if !f.is_empty() && f == file(old) => format!("/{f}"),
                _ => String::new(),
            };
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
    set: &BashSets<'_>,
    // D-145: file-scope variables holding a directory relative to the script's own.
    mut vars: HashMap<String, String>,
) {
    // Each stack entry is a statement with the index of its scope.
    let mut scopes = vec![Scope {
        caller: "".into(),
        node: None,
        up: 0,
    }];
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
    while let Some((c, at)) = stack.pop() {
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
            "variable_assignment" if scopes[at].caller.is_empty() => {
                let name = field_text(c, "name", src);
                match script_dir_path(&field_text(c, "value", src), &vars, false) {
                    Some(dir) if dir.len() <= MAX_PATH => vars.insert(name, dir),
                    _ => vars.remove(&name),
                };
                buf.clear();
                c.children(&mut buf);
                stack.extend(buf.iter().rev().map(|&k| (k, at)));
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
                    scopes.push(Scope {
                        caller: id.into(),
                        node: Some(c),
                        up: at,
                    });
                    let idx = scopes.len() - 1;
                    buf.clear();
                    body.children(&mut buf);
                    stack.extend(buf.iter().rev().map(|&k| (k, idx)));
                }
            }
            "command" => {
                bash_command(b, c, src, (&scopes, at), funcs, &vars, set);
                // D-145: a `$(fn)` in an argument runs fn; one as the command name does not.
                let name = c.child_by_field_name("name");
                buf.clear();
                c.children(&mut buf);
                let mut subs: Vec<(Node<'_>, usize)> = Vec::new();
                let args = buf.iter().filter(|&&k| Some(k) != name);
                let mut walk: Vec<(Node<'_>, usize)> = args.map(|&k| (k, at)).collect();
                while let Some((k, mut at)) = walk.pop() {
                    if k.kind() == "command_substitution" {
                        subs.push((k, at));
                    } else {
                        if matches!(k.kind(), "for_statement" | "function_definition") {
                            scopes.push(Scope {
                                caller: scopes[at].caller.clone(),
                                node: Some(k),
                                up: at,
                            });
                            at = scopes.len() - 1;
                        }
                        let mut kids: Vec<Node<'_>> = Vec::new();
                        k.children(&mut kids);
                        walk.extend(kids.into_iter().map(|k| (k, at)));
                    }
                }
                subs.sort_by_key(|(k, _)| std::cmp::Reverse(k.start_byte()));
                stack.extend(subs);
            }
            "for_statement" => {
                scopes.push(Scope {
                    caller: scopes[at].caller.clone(),
                    node: Some(c),
                    up: at,
                });
                buf.clear();
                c.children(&mut buf);
                let idx = scopes.len() - 1;
                stack.extend(buf.iter().rev().map(|&k| (k, idx)));
            }
            _ => {
                buf.clear();
                c.children(&mut buf);
                stack.extend(buf.iter().rev().map(|&k| (k, at)));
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
    scope: (&[Scope<'_>], usize),
    funcs: &HashSet<String>,
    vars: &HashMap<String, String>,
    set: &BashSets<'_>,
) {
    let caller_id: &str = &scope.0[scope.1].caller;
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
            .any(|v| (set.values).contains_key(bash_var_name(v.trim_start_matches('{')).0));
        // #926: what is known of the files is left, as evidence for a call.
        let found = if unknown || spec.match_indices('$').any(|(i, _)| i > 0) {
            bash_sourced(n, src, &b.file, scope, vars, set)
        } else {
            Vec::new()
        };
        let spec = match found.split_first() {
            Some((first, more)) => {
                more.iter().for_each(|s| bash_evidence(b, s, line(n)));
                first.clone()
            }
            None if unknown => format!("$/{}", gostd::path::base(&spec)),
            None => spec,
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
    // #926: Bats `load helper` sources `helper.bash` beside the script.
    if name == "load" && !funcs.contains("load") {
        let word = first_arg(n, src).replace(['"', '\''], "");
        let dirs = ["$BATS_TEST_DIRNAME/", "${BATS_TEST_DIRNAME}/"];
        let path = dirs.iter().find_map(|d| word.strip_prefix(d));
        let path = path.unwrap_or(&word);
        let ext = if path.ends_with(".bash") || path.ends_with(".sh") {
            ""
        } else {
            ".bash"
        };
        if !path.is_empty() && !path.contains('$') && !path.starts_with('/') {
            let file = gostd::path::join(&[&gostd::path::dir(&b.file), path]);
            bash_evidence(b, &format!("$/./{file}{ext}"), line(n));
        }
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

/// #926: records that the script sources `spec` (see [`bash_sourced`]), which draws no edge.
fn bash_evidence(b: &mut Builder, spec: &str, loc: Loc) {
    b.imp(spec, loc);
    if let Some(im) = b.res.imps.last_mut() {
        im.from_import = true;
        im.up = vec![String::new()];
    }
}

/// #926: what is known of the files that the `source` command `n` reads when its path has
/// variables: each value of a `for` around it, each argument in the calls of the function
/// around it, and else what the file assigns. `$/lib/x.sh` is the one script `x.sh`,
/// of several the one with that path,
/// `$/lib/*.sh` the scripts of the one such directory, and `$/./lib/*.sh` those of that path from
/// the root. A `$` in a name stands for text that is not known: any one of the files.
// ponytail: `while read`, an array, a `$(ls)`, a `[ab]` and a `{a,b}` name no file.
fn bash_sourced(
    n: Node<'_>,
    src: &[u8],
    file: &str,
    (scopes, mut at): (&[Scope<'_>], usize),
    vars: &HashMap<String, String>,
    set: &BashSets<'_>,
) -> Vec<String> {
    // Whether a step that makes `n` paths is made. Where it is not, its variable stays in the
    // path, as text that is not known.
    let take = |n: usize| {
        let ok = n <= SOURCE_PATHS.min(set.left.get());
        let n = if ok { n.max(1) } else { 1 };
        set.left.set(set.left.get().saturating_sub(n));
        ok
    };
    let word = first_arg(n, src).replace(['"', '\''], "");
    if word.len() > MAX_PATH {
        return Vec::new();
    }
    let mut words = vec![word];
    while let Some(up) = scopes[at].node.filter(|_| set.left.get() > 0) {
        at = scopes[at].up;
        match up.kind() {
            "for_statement" if take(words.len() * up.named_child_count() as usize) => {
                let var = field_text(up, "variable", src);
                let vals = (0..up.named_child_count()).filter_map(|i| up.named_child(i));
                let vals: Vec<String> = vals
                    .filter(|v| !matches!(v.kind(), "variable_name" | "do_group"))
                    .map(|v| node_text(v, src).replace(['"', '\''], ""))
                    .collect();
                words = (words.iter())
                    .flat_map(|w| bash_put(w, &var, &vals))
                    .collect();
            }
            "function_definition" => {
                let calls = set.calls.get_or_init(|| bash_args(set.root, src));
                let calls = calls.get(&field_text(up, "name", src));
                // The arguments past `$99` are not read.
                let given = |w: &String, args: &[String]| {
                    (args.iter().zip(1..100)).fold(w.clone(), |w, (arg, i)| {
                        bash_put(&w, &i.to_string(), std::slice::from_ref(arg)).concat()
                    })
                };
                if let Some(calls) = calls.filter(|c| take(words.len() * c.len())) {
                    words = (words.iter())
                        .flat_map(|w| calls.iter().map(move |args| given(w, args)))
                        .collect();
                }
            }
            _ => {}
        }
    }
    let mut seen = HashSet::default();
    let found = words.into_iter();
    let found = found.filter_map(|w| bash_pattern(w, file, vars, set));
    found.filter(|f| seen.insert(f.clone())).collect()
}

/// `word` with each of `vals` for the variable `var`; `word` itself when it has no `$var` or
/// there are no values. No path is longer than [`MAX_PATH`].
fn bash_put(word: &str, var: &str, vals: &[String]) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut rest = word;
    while let Some(i) = rest.find('$') {
        let after = &rest[i + 1..];
        let (name, end) = match after.strip_prefix('{') {
            Some(b) => (b.split('}').next().unwrap_or(b), 2),
            None if var.parse::<u8>().is_ok() && after.starts_with(var) => (var, 0),
            None => (bash_var_name(after).0, 0),
        };
        let last = parts.len() - 1;
        parts[last].push_str(&rest[..i]);
        if name == var {
            parts.push(String::new());
            rest = after.get(name.len() + end..).unwrap_or("");
        } else {
            parts[last].push('$');
            rest = after;
        }
    }
    if parts.len() == 1 || vals.is_empty() {
        return vec![word.to_string()];
    }
    let last = parts.len() - 1;
    parts[last].push_str(rest);
    let uses = parts.len() - 1;
    let vals = vals.iter();
    let vals = vals.filter(|v| word.len() + uses * v.len() <= MAX_PATH);
    vals.map(|v| parts.join(v)).collect()
}

/// The arguments of each command of the file `root`, by the name of the command.
fn bash_args(root: Node<'_>, src: &[u8]) -> HashMap<String, Vec<Vec<String>>> {
    let mut out: HashMap<String, Vec<Vec<String>>> = HashMap::default();
    root.preorder(|c| {
        if c.kind() == "command" {
            let args = (0..c.named_child_count()).filter_map(|i| c.named_child(i));
            let args = args.filter(|a| a.kind() != "command_name");
            let args = args.map(|a| node_text(a, src).replace(['"', '\''], ""));
            let calls = out.entry(field_text(c, "name", src)).or_default();
            calls.push(args.collect());
        }
        true
    });
    out
}

/// The spec of [`bash_sourced`] for one path.
fn bash_pattern(
    mut path: String,
    file: &str,
    vars: &HashMap<String, String>,
    set: &BashSets<'_>,
) -> Option<String> {
    let mut exact = false;
    // A value can start with a variable too.
    for _ in 0..4 {
        let Some(r) = path.strip_prefix('$') else {
            break;
        };
        let (name, rest) = if r.starts_with('(') {
            ("", &r[r.rfind(')')? + 1..])
        } else if let Some(b) = r.strip_prefix('{') {
            let (v, rest) = b.split_once('}')?;
            (bash_var_name(v).0, rest)
        } else {
            bash_var_name(r)
        };
        if !(rest.is_empty() || rest.starts_with('/')) {
            break;
        }
        let value = set.values.get(name);
        let value = value.filter(|v| !v.is_empty() && v.len() <= MAX_PATH);
        let dir = vars.get(name).filter(|_| !set.values.contains_key(name));
        path = if let Some(dir) = dir {
            exact = true;
            gostd::path::join(&[&gostd::path::dir(file), dir, &rest[rest.len().min(1)..]])
        } else if let Some(v) = value {
            format!("{}{rest}", v.replace(['"', '\''], ""))
        } else {
            rest.to_string()
        };
    }
    let mut known = String::new();
    let mut rest = path.trim_start_matches("./").trim_start_matches('/');
    while let Some((head, r)) = rest.split_once('$') {
        known.push_str(head);
        known.push('$');
        rest = match r.strip_prefix('{') {
            Some(b) => b.split_once('}').filter(|(v, _)| !v.contains('$'))?.1,
            None if r.starts_with('(') => return None,
            None if r.starts_with(|c: char| c.is_ascii_digit() || "@*#".contains(c)) => &r[1..],
            None => bash_var_name(r).1,
        };
    }
    known.push_str(rest);
    let (dir, base) = known.rsplit_once('/').unwrap_or(("", &known));
    if base.is_empty()
        || known.contains(['?', '[', '{', '}', '(', ')', '`', '\\', '~', ' ', '\n'])
        || known.split('/').any(|s| s == "..")
    {
        return None;
    }
    if exact {
        Some(format!("$/./{known}"))
    } else {
        let named = |d: &str| !d.is_empty() && !d.contains(['*', '$']);
        let ok = named(base) || dir.split('/').any(named);
        ok.then(|| format!("$/{known}"))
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
