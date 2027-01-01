//! Port of graphify-go `cmd/graphify`: the command line.
//!
//! Shared API (plan Task 1): `Error`, `Out`, `run` and the `cmd_*` signatures are fixed. The
//! `hook`, `watch`, `install` and `save-result` commands are graphify-rs-ihc.21; the rest is
//! graphify-rs-ihc.20 (plan Tasks 21 and 20).

/// Go `fmt.Fprintf(w, ...)` to stdout or stderr, as a `Result` for `?`: see [`put`].
macro_rules! w {
    ($w:expr, $($arg:tt)*) => {
        $crate::cli::put(&mut *$w, format_args!($($arg)*))
    };
}

mod backup;
mod claude;
mod clone;
mod diagnose;
mod githead;
mod gitref;
mod global;
mod history;
mod hook_guard;
pub mod install;
pub(crate) mod lookup;
pub mod main;
pub mod maintenance;
mod outfp;
mod pages;
mod platform;
mod prof;
mod prs;
mod querylog;
mod reflect;
pub mod save_result;
mod section;
mod semantic;
pub mod serve;
mod sigpipe;

use std::ffi::OsString;
use std::fmt;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

/// Where a command writes: stdout or stderr, or a buffer in tests.
pub type Out<'a> = &'a mut dyn Write;

/// A command error. `Display` is Go's error text, printed as `graphify: <err>` (`main.go:216-222`).
#[derive(Debug)]
pub enum Error {
    /// Any Go error, as its text.
    Msg(String),
    /// The command already printed its message: exit with this code (3 ambiguous, 4 no match).
    Exit(i32),
    /// A write hit a closed pipe (Go `isBrokenPipe`): the process exits 0.
    BrokenPipe,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Msg(s) => f.write_str(s),
            Error::Exit(_) => Ok(()),
            Error::BrokenPipe => f.write_str("write /dev/stdout: broken pipe"),
        }
    }
}

impl std::error::Error for Error {}

/// Any Go error value as a command error, its text kept.
pub(crate) fn msg(e: impl fmt::Display) -> Error {
    Error::Msg(e.to_string())
}

/// Go's `*os.PathError` text, `<op> <path>: <errno text>` (for example
/// `open x.json: no such file or directory`), for an I/O error; `BrokenPipe` for EPIPE.
pub fn path_error(op: &str, path: &Path, e: &io::Error) -> Error {
    if sigpipe::is_broken_pipe(e) {
        return Error::BrokenPipe;
    }
    msg(crate::goerr::path_error(op, path, e))
}

/// Go `fmt.Fprintf` to stdout or stderr. A closed pipe is [`Error::BrokenPipe`] (Go's SIGPIPE
/// handler exits 0, `sigpipe_unix.go:16-23`); Go ignores any other write error, and so does this.
pub(crate) fn put(w: &mut dyn Write, args: fmt::Arguments<'_>) -> Result<(), Error> {
    match w.write_fmt(args) {
        Err(e) if sigpipe::is_broken_pipe(&e) => Err(Error::BrokenPipe),
        _ => Ok(()),
    }
}

/// The binary's entry (`src/main.rs` calls it): [`run`] over `std::env::args_os`, stdout and
/// stderr, on a thread with [`crate::STACK_BYTES`] of stack (plan hazard "Stack depth").
pub fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().collect();
    let cmd = std::thread::Builder::new()
        .stack_size(crate::STACK_BYTES)
        .spawn(move || run(&args, &mut io::stdout(), &mut io::stderr()))
        .unwrap_or_else(|e| panic!("start the command thread: {e}"));
    let code = cmd.join().unwrap_or_else(|p| std::panic::resume_unwind(p));
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

/// Go `main`: runs the command in `args` (`args[0]` is the program) and returns the exit code
/// (`main.go:159-223`: 2 for usage, 1 for an error, 0 otherwise and on a broken pipe).
pub fn run(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> i32 {
    let code = dispatch(args, stdout, stderr);
    match stdout.flush() {
        Err(e) if sigpipe::is_broken_pipe(&e) => 0,
        _ => code,
    }
}

/// The body of Go `main` (`main.go:160-222`). SIGPIPE needs no handler: Rust starts with it
/// ignored, so a closed pipe is an EPIPE write error, which exits 0 here.
fn dispatch(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> i32 {
    let Some(cmd) = args.get(1) else {
        return match usage(stdout) {
            Err(_) => 0,
            Ok(()) => 2,
        };
    };
    let rest = &args[2..];
    let result = match cmd.as_encoded_bytes() {
        b"version" | b"--version" | b"-v" => w!(
            stdout,
            "graphify {} (commit {}, built {})\n",
            main::VERSION,
            main::COMMIT,
            main::DATE
        ),
        // Go `startProf` around build and update: D-005 (`prof.rs`).
        b"build" => main::cmd_build(rest, stdout, stderr),
        b"update" => {
            let _limit = maintenance::rebuild_watchdog(0, || {});
            main::cmd_update(rest, stdout, stderr)
        }
        b"cluster-only" => main::cmd_cluster_only(rest, stdout, stderr),
        b"history" => history::cmd_history(rest, stdout, stderr),
        b"watch" => maintenance::cmd_watch(rest, stdout, stderr),
        b"hook" => maintenance::cmd_hook(rest, stdout, stderr),
        b"hook-guard" => hook_guard::cmd_hook_guard(rest, stdout),
        b"install" => install::cmd_install(rest, stdout, stderr),
        b"claude" => claude::cmd_claude(rest, stdout),
        b"clone" => clone::cmd_clone(rest, stdout, stderr),
        other if platform::is_command(other) => platform::cmd_platform(other, rest, stdout),
        // D-112: a lone --help/-h prints usage (Go reads it as the pattern/question/node).
        b"query" | b"ask" | b"explain" if matches!(rest, [a] if a == "--help" || a == "-h") => {
            usage(stdout)
        }
        // D-493: as upstream's help guard, a help flag anywhere runs nothing.
        // D-1330: `export` too.
        b"check-update" | b"provider" | b"serve" | b"export"
            if rest.iter().any(|a| a == "--help" || a == "-h" || a == "-?") =>
        {
            usage(stdout)
        }
        b"query" if rest.is_empty() => return must_arg(stderr, "query <pattern>"),
        b"query" => main::cmd_query(rest, stdout, stderr),
        b"ask" => main::cmd_ask(rest, stdout, stderr),
        b"explain" => main::cmd_explain(rest, stdout, stderr),
        b"path" => main::cmd_path(rest, stdout, stderr),
        b"def" | b"callers" | b"callees" | b"chain" | b"importers" | b"tests" | b"outline"
        | b"show" => lookup::cmd_lookup(cmd.as_encoded_bytes(), rest, stdout, stderr),
        b"god-nodes" | b"god_nodes" => main::cmd_god_nodes(rest, stdout, stderr),
        // D-147 (upstream 0.9.126): the text of a Markdown section; file-level import cycles.
        b"section" => section::cmd_section(rest, stdout, stderr),
        b"cycles" | b"import-cycles" | b"import_cycles" => {
            section::cmd_cycles(rest, stdout, stderr)
        }
        b"extract" if rest.is_empty() => return must_arg(stderr, "extract <file>"),
        // D-1290: a directory is built.
        b"extract" if Path::new(&rest[0]).is_dir() => main::cmd_build(rest, stdout, stderr),
        b"extract" => main::cmd_extract(rest, stdout, stderr),
        b"export" if rest.is_empty() => {
            return must_arg(
                stderr,
                "export <graphml|dot|csv|okf|neo4j|falkordb|wiki|obsidian|html|svg|callflow-html> [path]",
            );
        }
        b"export" => main::cmd_export(rest, stdout, stderr),
        b"tree" => main::cmd_tree(rest, stdout, stderr),
        b"affected" => main::cmd_affected(rest, stdout, stderr),
        b"diff" => main::cmd_diff(rest, stdout, stderr),
        b"merge-driver" => main::cmd_merge_driver(rest, stdout, stderr),
        b"merge-graphs" => global::cmd_merge_graphs(rest, stdout, stderr),
        b"global" => global::cmd_global(rest, stdout, stderr),
        b"validate" => main::cmd_validate(rest, stdout, stderr),
        b"diagnose" => diagnose::cmd_diagnose(rest, stdout),
        b"benchmark" => diagnose::cmd_benchmark(rest, stdout),
        // Go `cmdServe` (`serve.go`): plan Task 22.
        b"serve" => serve::cmd_serve(rest, stdout, stderr),
        b"save-result" => save_result::cmd_save_result(rest, stdout, stderr),
        b"reflect" => reflect::cmd_reflect(rest, stdout),
        // Upstream `prs.py` (#446).
        b"prs" => prs::cmd_prs(rest, stdout, stderr),
        b"check-update" => maintenance::cmd_check_update(rest, stdout, stderr),
        b"provider" => cmd_provider(rest, stdout, stderr),
        b"-h" | b"--help" | b"help" => usage(stdout),
        // D-1290: last, so that a command name wins over a directory of that name.
        other if !other.starts_with(b"-") && Path::new(cmd).is_dir() => {
            main::cmd_build(&args[1..], stdout, stderr)
        }
        other => Err(Error::Msg(format!(
            "unknown command {}",
            gostd::strconv::quote(other)
        ))),
    };
    match result {
        Ok(()) | Err(Error::BrokenPipe) => 0,
        Err(Error::Exit(code)) => code,
        Err(e) => match w!(stderr, "graphify: {e}\n") {
            Err(_) => 0,
            Ok(()) => 1,
        },
    }
}

/// Go `mustArg` with the argument missing: the usage line on stderr, exit 2.
fn must_arg(stderr: Out<'_>, usage: &str) -> i32 {
    match w!(stderr, "usage: graphify {usage}\n") {
        Err(_) => 0,
        Ok(()) => 2,
    }
}

/// Upstream `provider`, D-493: no semantic backend here takes a registered provider.
fn cmd_provider(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    const ONLY: &str = "the only semantic backend is bedrock, with a fixed model and region";
    let sub = args.first().map(|a| a.as_encoded_bytes());
    match sub {
        Some(b"list") => w!(stdout, "No custom providers: {ONLY}.\n"),
        Some(b"add" | b"show" | b"remove") => Err(Error::Msg(format!(
            "custom providers are not supported: {ONLY}"
        ))),
        _ => {
            w!(stderr, "Usage: graphify provider [add|list|show|remove]\n")?;
            sub.map_or(Ok(()), |_| Err(Error::Exit(1)))
        }
    }
}

/// Go `usage`.
fn usage(stdout: Out<'_>) -> Result<(), Error> {
    w!(
        stdout,
        "{}\n",
        r#"graphify - code knowledge graph

usage:
  graphify build [path] [--cargo] [--force] [--no-cluster] [--no-viz]  build graph.json, report and graph.html under <path>/graphify-out (--no-viz skips graph.html and removes ours, as does GRAPHIFY_VIZ_NODE_LIMIT=0; --cargo adds Rust crate-dependency edges; --force overwrites even if the rebuild has fewer nodes, also GRAPHIFY_FORCE=1; --no-cluster skips community detection; --no-dedup keeps semantic concepts that name one entity apart; --max-concurrency N, with --semantic, sends up to N notes at once, default 4; --google-workspace, with --semantic, exports .gdoc/.gsheet/.gslides shortcuts with the gws CLI, also GRAPHIFY_GOOGLE_WORKSPACE=1)
  graphify update [path] [--cargo] [--force] [--no-cluster] [--no-viz]  rebuild incrementally, re-parsing only changed files (--force ignores the cache and re-parses everything, also GRAPHIFY_FORCE=1)
  (update --history also adds the new graph to graphify-out/history.json)
  graphify history <stats|timeline|as-of|at-commit|cite|neighbors|export-sqlite|ingest>  query the graph's history (`graphify history` lists the options)
  (build and update take [--no-dedup] [--resolution X --exclude-hubs P]: more, smaller communities above 1.0; degree-percentile hubs stay out of communities and god nodes)
  (build also takes [--exclude PATTERN]... [--no-gitignore] [--out DIR]: gitignore-style patterns to leave out; do not read .gitignore; write DIR/graphify-out. update, watch and the hooks keep the first two)
  (graphify <dir> and graphify extract <dir> are build with the same options; --code-only calls no model and keeps the semantic layer)
  (before build, update, watch or cluster-only replaces a semantic graph or one with named communities, they copy it to graphify-out/<YYYY-MM-DD>/; GRAPHIFY_NO_BACKUP=1 turns this off)
  graphify cluster-only [path] [--graph path] [--resolution X] [--exclude-hubs P] [--no-viz] [--no-hulls]  cluster graph.json again, keeping the community ids
  graphify watch [path] [--no-viz]  rebuild incrementally as files change (Ctrl-C to stop)
  graphify hook <install|uninstall|status> [path]  manage git hooks that update the graph after commits
  graphify hook-guard search   Claude Code PreToolUse hook: reads the tool call on stdin and points a code search at the graph; always exits 0
  graphify install [--uninstall] [--platform P]  copy the graphify skill into ~/.claude/skills (Claude Code; $CLAUDE_CONFIG_DIR/skills when set), or where agent P (codex, opencode, copilot, aider, ...; --help lists all) reads skills
  graphify claude <install|uninstall>  add the search hook to ./.claude/settings.json and a ## graphify section to ./CLAUDE.md (this project only)
  graphify <agent> <install|uninstall>  set up agent codex, opencode, aider, claw, droid, trae, trae-cn, hermes, amp, agents (skills), kilo, kiro, cursor, gemini, codebuddy, vscode, copilot, devin, pi or antigravity: its skill, and its rules file, hook or plugin in this project
  graphify query <pattern>     find nodes by name (regex, case-insensitive) [--no-docs --no-tests]; exit 4 when nothing matches
  graphify ask "<question>"    NL retrieval: relevant subgraph as text [--dfs --budget N --context REL --graph path]
  graphify explain <node>      show a node and its neighbours [--graph path]
  graphify path <from> <to>    shortest dependency path between two nodes [--directed|--undirected --graph path]
  graphify def NAME            file:line and source line of a definition [--no-docs --no-tests --graph path]; NAME is Name, Class.method or FILE:NAME; exit 3 ambiguous, 4 no match
  graphify callers NAME        every call site of NAME, checked against rg [--depth N --no-docs --no-tests --graph path]
  graphify callees NAME        what NAME calls [--no-docs --no-tests --graph path]
  graphify chain FROM TO       call path from FROM to TO [--graph path]
  graphify importers FILE      files that import FILE or a module [--graph path]
  graphify tests NAME          test call sites of NAME [--graph path]
  graphify outline FILE        symbols of FILE by line [--graph path]
  graphify show NAME           the full source body of a symbol [--graph path]
  (def, callers, callees, chain, importers, tests, outline, show and query also take --ref REV: answer for another git revision, without a checkout)
  graphify god-nodes           most-connected nodes [--top N --exclude-hubs P --graph path --json]
  graphify section "X"         print the text of a Markdown section (heading and subsections) [--max-chars N --graph path]; "docs/api.md::X" picks X in one file; exit 3 ambiguous, 4 no match
  graphify cycles              circular import dependencies at the file level [--max-length N --top N --graph path --json]
  graphify affected [file...|-] nodes defined in changed files + their dependents [--depth N --relation R]
  graphify diff <old> <new>    node/edge delta between two graph.json snapshots
  graphify merge-driver <base> <current> <other>  git merge driver: union-merge two graph.json files
  graphify merge-graphs <g1> <g2>... merge graph.json files of several repos into one, ids prefixed by repo [--out F --previous F]
  graphify global <add|remove|list|path>  one graph of many repos in ~/.graphify (add <graph.json> [--as TAG])
  graphify validate [graph.json]  check graph.json for structural problems [--graph path]
  graphify diagnose multigraph report same-endpoint edge collapse risk [--graph path --json --max-examples N --directed|--undirected --extract-path path]
  graphify benchmark [graph.json]  token reduction of graph queries against reading the whole corpus
  graphify serve [graph.json]  MCP stdio server over graph.json, read again when it changes [--graph path]; GRAPHIFY_MAX_CONTEXTS (8) other project graphs stay loaded
      --transport http         Streamable HTTP instead [--host 127.0.0.1 --port 8080 --path /mcp --api-key K (or GRAPHIFY_API_KEY) --json-response --stateless --session-timeout 3600]; project_path stays under the served project. No TLS: the key and the answers travel in clear text, so put a TLS proxy in front of a non-loopback bind
  graphify prs [number]        open PRs with CI, review, worktree and graph impact (needs gh) [--triage --worktrees --conflicts --wrong-base --base B --repo R --graph path]
  graphify extract <file>      print one file's extracted nodes/edges (debug)
  graphify export <fmt> [path] convert graph.json to graphml, dot, csv, okf, Cypher (neo4j, falkordb) a Markdown wiki, an Obsidian vault, graph.html, graph.svg or a call-flow page (callflow-html: [--report f] [--sections f] [--output f] [--lang l] [--max-sections n] [--diagram-scale x] [--max-diagram-nodes n] [--max-diagram-edges n]) [--graph path] [--labels path] [--dir path] [--node-limit n] [--no-viz] [--no-hulls] [--push uri --user u --password p: this machine only, but any host with bolt+s:// or neo4j+s:// (TLS, verified; +ssc:// accepts any certificate)]
  graphify tree                collapsible-tree HTML of graph.json [--graph path --output html --root path --max-children N --label name]
  graphify save-result --question Q --answer A  file a Q&A result into graphify-out/memory/ so the next update graphs it [--answer-file F --memory-dir D --type T --nodes N... --outcome useful|dead_end|corrected --correction TEXT]
  graphify reflect             aggregate the save-result outcomes into graphify-out/reflections/LESSONS.md [--memory-dir D --out F --graph path --half-life-days N --min-corroboration N --if-stale]
  graphify clone <github-url>  clone a GitHub repo into ~/.graphify/repos/<owner>/<repo> (pull if it is there) and print the path [--branch B --out DIR]
  graphify check-update <path>  say if <path>/graphify-out/needs_update flags a pending semantic re-extraction (watch writes it for a changed document; a build --semantic clears it); exits 0 pending or not
  graphify provider list       custom LLM providers are not supported (the only semantic backend is bedrock)
  graphify version             print version"#
    )
}
