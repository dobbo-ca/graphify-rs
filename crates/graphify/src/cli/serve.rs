//! Port of `serve.go`: `serve [graph.json] [--graph path]`, a minimal MCP server speaking
//! newline-delimited JSON-RPC 2.0 over stdio, or over HTTP (`serve_http.rs`). Owner: graphify-rs-ihc.22 (plan Task 22).
//!
//! `renderPathChain`, `modelOf` and `parseGraphFlag` are also ported in `main.rs`
//! (graphify-rs-ihc.20) for `path` and `god-nodes`; the copies here leave that file alone.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use gostd::filepath::{abs, base, dir, join};
use gostd::json::{Encoder, RawMessage, Value, unmarshal, unmarshal_into};
use gostd::strings::{to_lower, trim_space};

#[path = "serve_http.rs"]
mod http;

use super::githead::git_head;
use super::{Error, Out, msg, path_error, querylog};
use crate::detect::{git_may_fetch, go_lossy, hardened_git, output_within};
use crate::security::sanitize_label;
use crate::{analyze, model, model::Text, query};

/// Go `mcpProtocolVersion`: the MCP revision this server speaks.
const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Go `maxContexts`: how many other projects' graphs stay loaded.
const MAX_CONTEXTS: usize = 8;

/// Upstream `_max_server_contexts`: `GRAPHIFY_MAX_CONTEXTS`, at least 1; [`MAX_CONTEXTS`] when
/// blank or no integer.
fn max_contexts(env: Option<&str>) -> usize {
    env.and_then(|v| trim_space(v).parse::<i64>().ok())
        .map_or(MAX_CONTEXTS, |n| {
            usize::try_from(n.max(1)).unwrap_or(usize::MAX)
        })
}

/// The largest GRAPH_REPORT.md a network client is sent.
const MAX_REPORT: u64 = 4 * 1024 * 1024;

/// The limits of a `tools/call` from the network: numbers, then the length of a string, the words
/// of `question` and the entries of a list.
const MAX_NUMBERS: [(&str, i64); 4] = [
    ("max_cycle_length", 20),
    ("top_n", 100),
    ("token_budget", 100_000),
    ("max_hops", 64),
];
const MAX_TEXT: usize = 1024;
const MAX_WORDS: usize = 64;
const MAX_ITEMS: usize = 32;

/// Cuts the work a network client can ask for down to the limits above.
fn clamp_args(args: &mut Args) {
    let cut = |s: &mut String| s.truncate(s.floor_char_boundary(MAX_TEXT));
    for value in args.values_mut() {
        match value {
            Value::String(s) => cut(s),
            Value::Array(a) => {
                a.truncate(MAX_ITEMS);
                for v in a {
                    if let Value::String(s) = v {
                        cut(s);
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(Value::String(q)) = args.get_mut("question") {
        let words = gostd::strings::fields(q);
        if words.len() > MAX_WORDS {
            *q = words[..MAX_WORDS].join(" ");
        }
    }
    for (key, max) in MAX_NUMBERS {
        // A value that is no number is left for the tool to refuse.
        let n = match args.get(key) {
            Some(Value::Number(v)) => *v,
            Some(Value::String(v)) => v.parse::<i64>().map_or(0.0, |n| n as f64),
            _ => continue,
        };
        if n > max as f64 {
            args.insert(key.to_string(), Value::Number(max as f64));
        }
    }
}

/// `text` with `root` taken out where it stands as a path: at the start of one, and up to the end
/// of a component. The same letters inside another path stay.
fn hide_root(text: &str, root: &str) -> String {
    let word = |c: char| gostd::unicode::is_letter(c) || gostd::unicode::is_number(c);
    let in_name = |c: char| word(c) || matches!(c, '_' | '-' | '.' | '/' | '\\');
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (at, _) in text.match_indices(root) {
        let before = &text[..at];
        if !before.ends_with("://") && before.chars().next_back().is_some_and(in_name) {
            continue;
        }
        let mut end = at + root.len();
        let mut after = text[end..].chars();
        let with = match after.next() {
            Some('/') => {
                end += 1;
                ""
            }
            // The stop of a sentence.
            Some('.') if !after.next().is_some_and(word) => ".",
            Some(c) if in_name(c) => continue,
            _ => ".",
        };
        out.push_str(before.get(done..).unwrap_or_default());
        out.push_str(with);
        done = end;
    }
    out.push_str(&text[done..]);
    out
}

/// The answers that need no graph; `None` for any other method.
fn static_reply(req: &RpcRequest) -> Option<RpcResponse> {
    let result = match req.method.as_str() {
        "initialize" => object(vec![
            ("protocolVersion", s(MCP_PROTOCOL_VERSION)),
            (
                "capabilities",
                object(vec![
                    ("tools", object(vec![])),
                    ("resources", object(vec![])),
                ]),
            ),
            (
                "serverInfo",
                object(vec![
                    ("name", s("graphify")),
                    ("version", s(super::main::VERSION)),
                ]),
            ),
        ]),
        "tools/list" => object(vec![(
            "tools",
            Value::Array(tool_defs().into_iter().map(Value::Object).collect()),
        )]),
        "resources/list" => resource_list(),
        "ping" if !req.id.0.is_empty() => object(vec![]),
        _ => return None,
    };
    Some(reply(req, result))
}

/// Go `nodeArgHelp`.
const NODE_ARG_HELP: &str = "Provide a node label or id (accepted keys: label, node_id, id).";

/// Upstream `list_resources`: (URI after `graphify://`, name, MIME type, description) of each `graphify://` resource.
const RESOURCES: [(&str, &str, &str, &str); 6] = [
    (
        "report",
        "Graph Report",
        "text/markdown",
        "Full GRAPH_REPORT.md",
    ),
    (
        "stats",
        "Graph Stats",
        "text/plain",
        "Node/edge/community counts and confidence breakdown",
    ),
    (
        "god-nodes",
        "God Nodes",
        "text/plain",
        "Top 10 most-connected nodes",
    ),
    (
        "surprises",
        "Surprising Connections",
        "text/plain",
        "Cross-community surprising connections",
    ),
    (
        "audit",
        "Confidence Audit",
        "text/plain",
        "EXTRACTED/INFERRED/AMBIGUOUS edge breakdown",
    ),
    (
        "questions",
        "Suggested Questions",
        "text/plain",
        "Suggested questions for this codebase",
    ),
];

/// A tool call's arguments (Go `map[string]any`).
type Args = BTreeMap<String, Value>;

/// Go `cmdServe`: `serve [graph.json] [--graph path]` over the process's stdin and stdout, or
/// over HTTP with `--transport http`.
pub fn cmd_serve(args: &[OsString], stdout: Out<'_>, stderr: Out<'_>) -> Result<(), Error> {
    let (http, args) = http::parse_http_args(args, std::env::var_os("GRAPHIFY_API_KEY"))?;
    let (positionals, mut graph_path) = parse_graph_flag(args);
    if positionals.len() > 1 {
        return Err(Error::Msg(
            "usage: graphify serve [graph.json] [--graph path]".to_string(),
        ));
    }
    match positionals.into_iter().next() {
        Some(p) => graph_path = p,
        // A server with no graph still answers `project_path`, and reads the graph once built.
        None => {
            if let Err(e) = super::main::ensure_graph(&graph_path, &[], stderr) {
                // Best effort: a closed stderr must not stop the server.
                let _ = writeln!(stderr, "graphify: {e}");
            }
        }
    }
    match http {
        Some(opts) => http::serve_http(Path::new(&graph_path), opts, stderr),
        None => serve(Path::new(&graph_path), io::stdin().lock(), stdout),
    }
}

/// Go `cmdServe` after its argument parsing: answers the requests on `stdin` about `graph`
/// until it ends. A graph that does not load is the answer of each call that needs it.
pub fn serve(graph: &Path, stdin: impl BufRead, stdout: Out<'_>) -> Result<(), Error> {
    McpServer::open(graph).run(stdin, stdout)
}

/// Go `parseGraphFlag` (as `main.rs` ports it): the positionals and the `--graph` value,
/// `defaultGraphPath()` when there is none. A trailing `--graph` is a positional, as in Go.
fn parse_graph_flag(args: Vec<String>) -> (Vec<String>, String) {
    let mut graph_path = join(&[&super::main::out_dir(), "graph.json"]);
    let mut positionals = Vec::new();
    let mut args = args.into_iter();
    while let Some(a) = args.next() {
        if a == "--graph"
            && let Some(v) = args.next()
        {
            graph_path = v;
        } else if let Some(v) = a.strip_prefix("--graph=") {
            graph_path = v.to_string();
        } else {
            positionals.push(a);
        }
    }
    (positionals, graph_path)
}

/// Go `graphCtx`: everything a tool call needs about one project's graph.
struct GraphCtx {
    g: query::Graph,
    /// Community id to node ids, from the persisted node fields.
    communities: BTreeMap<i64, Vec<Text>>,
    /// The graph as a `model::Graph`, for `analyze`.
    god: model::Graph,
    /// The networkx degree of each node, as upstream's MCP loads the graph (#911).
    degrees: std::collections::HashMap<String, usize>,
}

impl GraphCtx {
    /// Go `newGraphCtx`.
    fn new(g: query::Graph) -> GraphCtx {
        let communities = communities_of(&g);
        let god = model_of(&g);
        let ends = g
            .links
            .iter()
            .map(|l| (l.source.as_str(), l.target.as_str()));
        let degrees = analyze::link_degrees(ends);
        GraphCtx {
            g,
            communities,
            god,
            degrees,
        }
    }
}

impl GraphCtx {
    fn degree(&self, id: &str) -> usize {
        self.degrees.get(id).copied().unwrap_or(0)
    }
}

/// A loaded graph with the modification time and size of the file it came from.
type Cached = ((SystemTime, u64), Rc<GraphCtx>);

/// `cached` while the file at `graph` is unchanged, else what it holds now (upstream
/// `_GraphContextCache.load`).
fn fresh(graph: &Path, cached: Option<&Cached>) -> Result<Cached, Error> {
    let stat = std::fs::metadata(graph).and_then(|m| Ok((m.modified()?, m.len())));
    let stamp = stat.map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => {
            super::main::no_graph(&go_lossy(graph.as_os_str().as_encoded_bytes()))
        }
        _ => path_error("stat", graph, &e),
    })?;
    if let Some(c) = cached.filter(|c| c.0 == stamp) {
        return Ok(c.clone());
    }
    let g = query::load(graph).map_err(msg)?;
    Ok((stamp, Rc::new(GraphCtx::new(g))))
}

/// `<project>/<GRAPHIFY_OUT>/graph.json` (upstream `_resolve_graph_path`). An absolute
/// GRAPHIFY_OUT would answer every project from one graph, so only a relative one applies.
fn project_graph(project: &Path, out: Option<&OsStr>) -> PathBuf {
    let out = out.filter(|o| !o.is_empty() && Path::new(o).is_relative());
    project
        .join(out.unwrap_or(OsStr::new("graphify-out")))
        .join("graph.json")
}

/// Go `mcpServer`. `ctx` is the graph in scope for the current call (Go's embedded `graphCtx`);
/// it is shared by `Rc` as Go shares the pointers inside the struct it copies.
struct McpServer {
    ctx: Rc<GraphCtx>,
    /// The launch graph's path and, once loaded, what `ctx` holds; `None` for a graph in memory.
    launch: Option<(PathBuf, Option<Cached>)>,
    /// Absolute project directory to its loaded graph.
    contexts: BTreeMap<PathBuf, Cached>,
    max_contexts: usize,
    /// The directory a `project_path` must stay under; `None` (stdio) takes any.
    root: Option<PathBuf>,
}

/// Go `rpcRequest`: `id` is kept raw so it round-trips unchanged.
#[derive(Debug, Default)]
struct RpcRequest {
    jsonrpc: String,
    id: RawMessage,
    method: String,
    params: RawMessage,
}

gostd::json_fields!(decode RpcRequest, "main.rpcRequest", {
    jsonrpc => "jsonrpc",
    id => "id" omitempty,
    method => "method",
    params => "params" omitempty,
});

/// Go `rpcResponse`; `result` is Go's `any` (`Null` is the nil interface).
#[derive(Debug, Default)]
struct RpcResponse {
    jsonrpc: String,
    id: RawMessage,
    result: Value,
    error: Option<RpcError>,
}

gostd::json_fields!(decode RpcResponse, "main.rpcResponse", {
    jsonrpc => "jsonrpc",
    id => "id" omitempty,
    result => "result" omitempty,
    error => "error" omitempty,
});

/// Go `rpcError`.
#[derive(Debug, Default)]
struct RpcError {
    code: i64,
    message: String,
}

gostd::json_fields!(decode RpcError, "main.rpcError", {
    code => "code",
    message => "message",
});

/// The anonymous struct `callTool` decodes `params` into.
#[derive(Default)]
struct ToolParams {
    name: String,
    arguments: RawMessage,
}

gostd::json_fields!(decode ToolParams, "struct { Name string; Arguments json.RawMessage }", {
    name => "name",
    arguments => "arguments",
});

/// A tool handler (Go `toolHandlers` value).
type Handler = fn(&McpServer, &Args) -> String;

/// Go `toolHandlers`.
fn tool_handler(name: &str) -> Option<Handler> {
    let h: Handler = match name {
        "query_graph" => McpServer::tool_query_graph,
        "get_node" => McpServer::tool_get_node,
        "get_neighbors" => McpServer::tool_get_neighbors,
        "get_community" => McpServer::tool_get_community,
        "god_nodes" => McpServer::tool_god_nodes,
        "surprising_connections" => McpServer::tool_surprising,
        "graph_stats" => McpServer::tool_graph_stats,
        "shortest_path" => McpServer::tool_shortest_path,
        "affected" => McpServer::tool_affected,
        "import_cycles" => McpServer::tool_import_cycles,
        "list_prs" => McpServer::tool_list_prs,
        "get_pr_impact" => McpServer::tool_get_pr_impact,
        "triage_prs" => McpServer::tool_triage_prs,
        _ => return None,
    };
    Some(h)
}

impl McpServer {
    /// Go `newMCPServer`.
    fn new(g: query::Graph) -> McpServer {
        McpServer {
            ctx: Rc::new(GraphCtx::new(g)),
            launch: None,
            contexts: BTreeMap::new(),
            max_contexts: max_contexts(std::env::var("GRAPHIFY_MAX_CONTEXTS").ok().as_deref()),
            root: None,
        }
    }

    /// A server over the graph.json at `graph`, loaded now when it can be.
    fn open(graph: &Path) -> McpServer {
        let mut server = McpServer::new(query::Graph::default());
        server.launch = Some((graph.to_path_buf(), None));
        // Each call tries again and reports the error.
        let _ = server.refresh();
        server
    }

    /// Keeps `project_path` inside the launch graph's project: for a client on the network.
    fn restrict_to_launch_root(&mut self) {
        if let Some((graph, _)) = &self.launch {
            let graph = std::path::absolute(graph).unwrap_or_else(|_| graph.clone());
            let out = crate::detect::graphify_out_env();
            self.root = Some(http::served_root(&graph, out.as_deref()));
        }
    }

    /// The graph.json of `project` when both are inside `root`, symlinks resolved.
    fn graph_under_root(root: &Path, project: &Path) -> Result<PathBuf, Error> {
        // One answer for "outside" and "missing": a client learns nothing about other paths.
        let outside = || Error::Msg("project_path is outside the served root".to_string());
        let root = root.canonicalize().map_err(|_| outside())?;
        let project = project.canonicalize().map_err(|_| outside())?;
        if !project.starts_with(&root) {
            return Err(outside());
        }
        let graph = project_graph(&project, crate::detect::graphify_out_env().as_deref());
        match graph.canonicalize() {
            Ok(g) if g.starts_with(&root) && g.is_file() => Ok(g),
            Ok(_) => Err(outside()),
            Err(_) => Err(super::main::no_graph(&go_lossy(
                graph.as_os_str().as_encoded_bytes(),
            ))),
        }
    }

    /// Puts the launch graph, as its file is now, in `ctx`.
    fn refresh(&mut self) -> Result<(), Error> {
        if let Some((graph, cached)) = &mut self.launch {
            let c = fresh(graph, cached.as_ref())?;
            self.ctx = Rc::clone(&c.1);
            *cached = Some(c);
        }
        Ok(())
    }

    /// Go `contextFor`: loads (and caches) the graph of another project directory. The fixed
    /// `graph.json` in the output directory keeps a `project_path` from reaching any other JSON.
    fn context_for(&mut self, project: &str) -> Result<Rc<GraphCtx>, Error> {
        let key = abs(Path::new(project)).map_err(msg)?;
        let mut graph = project_graph(&key, crate::detect::graphify_out_env().as_deref());
        // A network client reads what is built; it never makes the server build.
        if let Some(root) = &self.root {
            graph = Self::graph_under_root(root, Path::new(project))?;
        } else if !graph.is_file() {
            // D-310: a graphless worktree passed as `project_path` is built as a read there is.
            // Never with GRAPHIFY_OUT set.
            let root = go_lossy(key.as_os_str().as_encoded_bytes());
            if let Some(d) = super::main::worktree_to_build(&root) {
                super::main::build_worktree(&d, &mut std::io::stderr())?;
            }
        }
        let c = fresh(&graph, self.contexts.get(&key))?;
        if self.contexts.len() >= self.max_contexts && !self.contexts.contains_key(&key) {
            // Go's own shortcut: flush all instead of LRU eviction.
            self.contexts.clear();
        }
        let ctx = Rc::clone(&c.1);
        self.contexts.insert(key, c);
        Ok(ctx)
    }

    /// Go `run`: reads newline-delimited requests from `r` and writes each response to `out`
    /// (Go `json.NewEncoder(out).Encode`). Notifications get no reply; blank lines are skipped.
    fn run(&mut self, mut r: impl BufRead, out: Out<'_>) -> Result<(), Error> {
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = r.read_until(b'\n', &mut line);
            if !trim_space(&go_lossy(&line)).is_empty()
                && let Some(resp) = self.handle(&line)
            {
                let mut buf = Vec::new();
                Encoder::new(&mut buf).encode(&resp).map_err(msg)?;
                out.write_all(&buf)
                    .and_then(|()| out.flush())
                    .map_err(|e| path_error("write", Path::new("/dev/stdout"), &e))?;
            }
            match read {
                Ok(0) => return Ok(()),
                Ok(_) => {}
                Err(e) => return Err(path_error("read", Path::new("/dev/stdin"), &e)),
            }
        }
    }

    /// Go `handle`: the response to one message, `None` for a notification.
    fn handle(&mut self, line: &[u8]) -> Option<RpcResponse> {
        let Ok(req) = unmarshal::<RpcRequest>(line) else {
            return Some(RpcResponse {
                jsonrpc: "2.0".to_string(),
                error: Some(RpcError {
                    code: -32700,
                    message: "parse error".to_string(),
                }),
                ..Default::default()
            });
        };
        let notification = req.id.0.is_empty();
        if let Some(response) = static_reply(&req) {
            return Some(response);
        }
        match req.method.as_str() {
            "tools/call" => Some(self.call_tool(&req)),
            "resources/read" => Some(self.read_resource(&req)),
            "notifications/initialized" | "notifications/cancelled" => None,
            _ if notification => None,
            m => Some(fail(&req, -32601, &format!("method not found: {m}"))),
        }
    }

    /// Go `callTool`: routes a `tools/call` request to its handler. A `project_path` argument
    /// retargets this one call at another project's graph and is not passed to the handler.
    fn call_tool(&mut self, req: &RpcRequest) -> RpcResponse {
        let Ok(p) = unmarshal::<ToolParams>(&req.params.0) else {
            return fail(req, -32602, "invalid params");
        };
        let Some(h) = tool_handler(&p.name) else {
            return fail(req, -32602, &format!("unknown tool: {}", p.name));
        };
        let mut args = Args::new();
        if !p.arguments.0.is_empty() && unmarshal_into(&p.arguments.0, &mut args).is_err() {
            return fail(req, -32602, "invalid arguments");
        }
        let network = self.root.is_some();
        if network {
            // `repo` would point the server's `gh` login at any repository it can read.
            if matches!(p.name.as_str(), "list_prs" | "get_pr_impact" | "triage_prs")
                && !matches!(args.get("repo"), None | Some(Value::Null))
            {
                return text_result(req, "Error: repo is not accepted over HTTP".to_string());
            }
            // `project_path` is checked as it is.
            let project = args.remove("project_path");
            clamp_args(&mut args);
            args.extend(project.map(|p| ("project_path".to_string(), p)));
        }
        let project = arg_string(&args, "project_path").to_string();
        let prev = if project.is_empty() {
            if let Err(e) = self.refresh() {
                return text_result(req, self.scrub(format!("Error: {e}")));
            }
            None
        } else {
            match self.context_for(&project) {
                Ok(c) => Some(std::mem::replace(&mut self.ctx, c)),
                Err(e) => return text_result(req, self.scrub(format!("Error: {e}"))),
            }
        };
        args.remove("project_path");
        let mut text = h(self, &args);
        // A loop that stopped left a partial answer.
        if crate::deadline::cut() {
            text = "Error: the call took longer than the server allows; narrow it".to_string();
        }
        let text = self.scrub(text);
        if let Some(prev) = prev {
            self.ctx = prev;
        }
        text_result(req, text)
    }

    /// Upstream `read_resource`: always about the launch graph, never a `project_path` one.
    fn read_resource(&mut self, req: &RpcRequest) -> RpcResponse {
        let mut params = Args::new();
        if unmarshal_into(&req.params.0, &mut params).is_err() {
            return fail(req, -32602, "invalid params");
        }
        let uri = arg_string(&params, "uri");
        let name = uri.strip_prefix("graphify://");
        let Some(&(name, _, mime, _)) = RESOURCES.iter().find(|r| Some(r.0) == name) else {
            return fail(req, -32602, &format!("Unknown resource: {uri}"));
        };
        // The report is a file of its own: it reads without a graph.
        let text = if name == "report" {
            self.report_text()
        } else if self.refresh().is_err() {
            "No graph loaded. Run graphify build to generate graphify-out/graph.json first."
                .to_string()
        } else {
            match name {
                "stats" => self.tool_graph_stats(&Args::new()),
                "god-nodes" => self.tool_god_nodes(&Args::new()),
                "surprises" => self.surprises_text(),
                "audit" => self.audit_text(),
                _ => self.questions_text(),
            }
        };
        reply(
            req,
            object(vec![(
                "contents",
                Value::Array(vec![object(vec![
                    ("uri", s(uri)),
                    ("mimeType", s(mime)),
                    ("text", Value::String(text)),
                ])]),
            )]),
        )
    }

    /// The GRAPH_REPORT.md beside the launch graph.
    fn report_text(&self) -> String {
        self.launch
            .as_ref()
            .and_then(|(graph, _)| self.read_report(&graph.with_file_name("GRAPH_REPORT.md")))
            .map_or_else(
                || "GRAPH_REPORT.md not found. Run graphify build first.".to_string(),
                |b| go_lossy(&b),
            )
    }

    /// The report file; for a network client only a regular file under the root, of at most
    /// [`MAX_REPORT`] bytes: a committed link could name any file of the host.
    fn read_report(&self, path: &Path) -> Option<Vec<u8>> {
        let Some(root) = &self.root else {
            return std::fs::read(path).ok();
        };
        let path = path.canonicalize().ok()?;
        let meta = std::fs::metadata(&path).ok()?;
        if !path.starts_with(root.canonicalize().ok()?)
            || !meta.is_file()
            || meta.len() > MAX_REPORT
        {
            return None;
        }
        std::fs::read(path).ok()
    }

    /// `text` without the root of a network server: its clients need no path of this host.
    fn scrub(&self, text: String) -> String {
        let Some(root) = &self.root else { return text };
        let mut text = text;
        for root in [root.canonicalize().ok(), Some(root.clone())]
            .into_iter()
            .flatten()
        {
            let root = go_lossy(root.as_os_str().as_encoded_bytes());
            if root.len() > 1 {
                text = hide_root(&text, &root);
            }
        }
        text
    }

    fn surprises_text(&self) -> String {
        let found = analyze::surprising(&self.ctx.god, &self.ctx.communities, 10);
        if found.is_empty() {
            return "No surprising connections found.".to_string();
        }
        let mut lines = vec!["Surprising cross-community connections:".to_string()];
        lines.extend(found.iter().map(|c| {
            format!(
                "  {} <-> {} [{}]",
                sanitize_label(&c.source),
                sanitize_label(&c.target),
                c.relation
            )
        }));
        lines.join("\n")
    }

    fn audit_text(&self) -> String {
        let links = &self.ctx.g.links;
        let mut out = format!("Total edges: {}\n", links.len());
        for kind in ["EXTRACTED", "INFERRED", "AMBIGUOUS"] {
            let n = links
                .iter()
                .filter(|l| {
                    l.confidence == kind || (l.confidence.is_empty() && kind == "EXTRACTED")
                })
                .count();
            // Python `round`: half to even.
            let pct = (n as f64 / links.len().max(1) as f64 * 100.0).round_ties_even();
            out += &format!("{kind}: {n} ({pct}%)\n");
        }
        out
    }

    fn questions_text(&self) -> String {
        let names = self
            .ctx
            .g
            .nodes
            .iter()
            .filter(|n| !n.community_name.is_empty())
            .filter_map(|n| Some((n.community?, n.community_name.clone())))
            .collect();
        let lines: Vec<String> =
            analyze::suggest_questions(&self.ctx.god, &self.ctx.communities, &names, 10)
                .iter()
                .filter(|q| !q.question.is_empty())
                .map(|q| format!("  - {}", sanitize_label(&q.question)))
                .collect();
        if lines.is_empty() {
            return "No suggested questions available.".to_string();
        }
        format!("Suggested questions:\n{}", lines.join("\n"))
    }

    /// Go `toolQueryGraph`.
    fn tool_query_graph(&self, args: &Args) -> String {
        let question = arg_string(args, "question");
        if question.is_empty() {
            return "Error: question is required.".to_string();
        }
        let dfs = arg_string(args, "mode") == "dfs";
        let depth = match safe_int_arg(args, "depth", 3) {
            Ok(d) => d.clamp(1, 6),
            Err(e) => return e,
        };
        let budget = match safe_int_arg(args, "token_budget", 2000) {
            Ok(b) if b >= 1 => b,
            Ok(_) => 2000,
            Err(e) => return e,
        };
        // Upstream `seeds`: a list of non-empty strings, or one string.
        let seeds = match args.get("seeds") {
            None | Some(Value::Null) => Some(Vec::new()),
            Some(Value::String(v)) => Some(vec![v.clone()]),
            Some(Value::Array(a)) => a
                .iter()
                .map(|v| match v {
                    Value::String(s) => Some(s.clone()),
                    _ => None,
                })
                .collect(),
            Some(_) => None,
        };
        let Some(seeds) = seeds.filter(|s| s.iter().all(|s| !trim_space(s).is_empty())) else {
            return "error: seeds must be a list of non-empty strings (node id, label or file path)"
                .to_string();
        };
        let relations = arg_strings(args, "context_filter");
        // Upstream: default true; a client may send the strings false, 0 or no.
        let demote_docs = match args.get("demote_docs") {
            Some(Value::Bool(v)) => *v,
            Some(Value::String(v)) => {
                !["false", "0", "no"].contains(&gostd::strings::to_lower(v).as_str())
            }
            Some(Value::Number(v)) => go_int(*v) != 0,
            _ => true,
        };
        let started = Instant::now();
        let g = &self.ctx.g;
        // only with seeds: without them `ask_cli` refuses ambiguous names, the tool does not
        let out = if seeds.is_empty() {
            query::ask_with(g, question, dfs, depth, budget, &relations, demote_docs)
        } else {
            match query::ask_cli(
                g,
                question,
                dfs,
                depth,
                budget,
                &relations,
                &seeds,
                demote_docs,
            ) {
                Ok(out) => {
                    out.replacen(query::NO_SEED_MATCH, "No unique node match for seeds: ", 1)
                }
                Err(e) => e.to_string(),
            }
        };
        let extra = querylog::traversal(dfs, depth, budget, started);
        let corpus = &self.ctx.g.path;
        querylog::log_query("mcp_query", question, corpus, Some(&out), None, extra);
        out
    }

    /// Go `toolGetNode`.
    fn tool_get_node(&self, args: &Args) -> String {
        let label = node_arg(args);
        if label.is_empty() {
            return NODE_ARG_HELP.to_string();
        }
        let ex = match query::explain(&self.ctx.g, label) {
            Ok(ex) => ex,
            Err(e) => return explain_error(label, &e),
        };
        let n = &ex.node;
        let comm = if n.community_name.is_empty() {
            n.community.map_or_else(String::new, |c| c.to_string())
        } else {
            n.community_name.clone()
        };
        // Upstream `Defined in`: the source is the header of a folded C++ member (D-260).
        let defined = n.definition().map_or_else(String::new, |(f, l)| {
            format!(
                "\n  Defined in: {} {}",
                sanitize_label(f),
                sanitize_label(l)
            )
        });
        let mut lines = vec![
            format!("Node: {}", sanitize_label(label_or_id(n))),
            format!("  ID: {}", sanitize_label(&n.id)),
            format!(
                "  Source: {} {}{defined}",
                sanitize_label(&n.source_file),
                sanitize_label(&n.source_location)
            ),
            format!("  Type: {}", sanitize_label(&n.file_type)),
            format!("  Community: {}", sanitize_label(&comm)),
            format!("  Degree: {}", self.ctx.degree(&n.id)),
        ];
        lines.extend(attributes_line(n));
        lines.join("\n")
    }

    /// Go `toolGetNeighbors`.
    fn tool_get_neighbors(&self, args: &Args) -> String {
        let label = node_arg(args);
        if label.is_empty() {
            return NODE_ARG_HELP.to_string();
        }
        let ex = match query::explain(&self.ctx.g, label) {
            Ok(ex) => ex,
            Err(e) => return explain_error(label, &e),
        };
        let rel_filter = to_lower(arg_string(args, "relation_filter"));
        let mut items = Vec::new();
        for nb in &ex.neighbors {
            if !rel_filter.is_empty()
                && !to_lower(&nb.relation).contains(&rel_filter)
                && !(nb.construction && "calls".contains(&rel_filter))
            {
                continue;
            }
            let arrow = if nb.direction == "<-" { "<--" } else { "-->" };
            // Upstream `_neighbor_lines` (#402): the edge's site, left off with no location.
            let at = if nb.edge_location.is_empty() {
                String::new()
            } else {
                let (f, l) = (&nb.edge_file, &nb.edge_location);
                format!(" at={}:{}", sanitize_label(f), sanitize_label(l))
            };
            items.push(format!(
                "  {arrow} {} [{}] [{}]{at}",
                sanitize_label(&nb.label),
                sanitize_label(&nb.relation),
                sanitize_label(&nb.confidence)
            ));
        }
        let header = format!("Neighbors of {}:", sanitize_label(label_or_id(&ex.node)));
        match arg_token_budget(args) {
            Ok(budget) => budget_lines(&header, &items, budget),
            Err(e) => e,
        }
    }

    /// Go `toolGetCommunity`. Go sorts the community's slice in place; the order is not read
    /// anywhere else (`analyze::surprising` only maps node to community), so a sorted copy.
    fn tool_get_community(&self, args: &Args) -> String {
        // Upstream: a missing id is not an integer either.
        if matches!(args.get("community_id"), None | Some(Value::Null)) {
            return "error: community_id must be an integer".to_string();
        }
        let cid = match safe_int_arg(args, "community_id", 0) {
            Ok(c) => c,
            Err(e) => return e,
        };
        let mut nodes = match self.ctx.communities.get(&cid) {
            Some(nodes) if !nodes.is_empty() => nodes.clone(),
            _ => return format!("Community {cid} not found."),
        };
        nodes.sort();
        let items: Vec<String> = nodes
            .iter()
            .map(|id| {
                let (label, src) = match self.ctx.god.node(id) {
                    Some(n) => (n.label.as_str(), n.source_file.as_str()),
                    None => (id.as_str(), ""),
                };
                format!("  {} [{}]", sanitize_label(label), sanitize_label(src))
            })
            .collect();
        // Upstream `_community_header`: the first member's name, unless it is the placeholder.
        let mut header = format!("Community {cid}");
        let first = &self.ctx.communities[&cid][0];
        if let Some(n) = self.ctx.g.nodes.iter().find(|n| n.id == *first) {
            let name = sanitize_label(&n.community_name);
            if !name.is_empty() && name != header {
                header = format!("{header} — {name}");
            }
        }
        let header = format!("{header} ({} nodes):", nodes.len());
        match arg_token_budget(args) {
            Ok(budget) => budget_lines(&header, &items, budget),
            Err(e) => e,
        }
    }

    /// Go `toolGodNodes`.
    fn tool_god_nodes(&self, args: &Args) -> String {
        let hubs = match hubs_arg(args) {
            Ok(p) => p,
            Err(e) => return e,
        };
        let top_n = match safe_int_arg(args, "top_n", 10) {
            Ok(n) => n,
            Err(e) => return e,
        };
        let degree = |id: &str| self.ctx.degree(id);
        let nodes = analyze::god_nodes_by(&self.ctx.god, &degree, top_n, hubs);
        let mut lines = vec!["God nodes (most connected):".to_string()];
        for (i, n) in nodes.iter().enumerate() {
            lines.push(format!(
                "  {}. {} - {} edges",
                i + 1,
                sanitize_label(&n.label),
                n.degree
            ));
        }
        lines.join("\n")
    }

    /// Go `toolSurprising`: the report's "surprising connections".
    fn tool_surprising(&self, args: &Args) -> String {
        let top_n = match safe_int_arg(args, "top_n", 5) {
            Ok(n) => n,
            Err(e) => return e,
        };
        let found = analyze::surprising(&self.ctx.god, &self.ctx.communities, top_n);
        if found.is_empty() {
            return "No surprising connections found.".to_string();
        }
        let mut lines = vec!["Surprising connections (ranked by how non-obvious):".to_string()];
        for (i, c) in found.iter().enumerate() {
            let note = if c.note.is_empty() {
                String::new()
            } else {
                format!(" ({})", c.note)
            };
            lines.push(format!(
                "  {}. {} --{}--> {} [{}]",
                i + 1,
                sanitize_label(&c.source),
                c.relation,
                sanitize_label(&c.target),
                c.confidence
            ));
            lines.push(format!(
                "     {} -> {}{note}",
                c.source_files[0], c.source_files[1]
            ));
        }
        lines.join("\n")
    }

    /// Go `toolGraphStats`.
    fn tool_graph_stats(&self, _args: &Args) -> String {
        let g = &self.ctx.g;
        let total = g.links.len().max(1);
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for l in &g.links {
            let c = if l.confidence.is_empty() {
                "EXTRACTED"
            } else {
                l.confidence.as_str()
            };
            *counts.entry(c).or_default() += 1;
        }
        // Go `int(float64(counts[k])/float64(total)*100 + 0.5)`.
        let pct = |k: &str| {
            go_int(counts.get(k).copied().unwrap_or(0) as f64 / total as f64 * 100.0 + 0.5)
        };
        let mut out = format!(
            "Nodes: {}\nEdges: {}\nCommunities: {}\nEXTRACTED: {}%\nINFERRED: {}%\nAMBIGUOUS: {}%\n",
            g.nodes.len(),
            g.links.len(),
            self.ctx.communities.len(),
            pct("EXTRACTED"),
            pct("INFERRED"),
            pct("AMBIGUOUS")
        );
        // Corpus coverage: how much of the repo no extractor could read.
        let u = g.unclassified_summary();
        if !u.is_empty() {
            out += &u;
            out.push('\n');
        }
        out + &commit_line(g)
    }

    /// Upstream 0.9.126 `_tool_affected` (#376): what `graphify affected <target>` prints, depth
    /// 1-6 (default 2), `relations` a list (or one string) of relations.
    fn tool_affected(&self, args: &Args) -> String {
        let target = trim_space(arg_string(args, "target"));
        if target.is_empty() {
            return "Provide a target (node id, label or file path).".to_string();
        }
        let depth = match safe_int_arg(args, "depth", 2) {
            Ok(d) => d.clamp(1, 6),
            Err(e) => return e,
        };
        let relations = match args.get("relations") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::String(r)) => vec![r.clone()],
            Some(Value::Array(a)) if a.iter().all(|v| matches!(v, Value::String(_))) => {
                arg_strings(args, "relations")
            }
            Some(_) => return "error: relations must be a list of strings".to_string(),
        };
        let g = &self.ctx.g;
        let (mut files, mut seeds) = (Vec::new(), Vec::new());
        let mut err = Vec::new();
        if super::lookup::affected_seed(g, target, &mut files, &mut seeds, &mut err).is_err() {
            let e = go_lossy(&err).trim_end_matches('\n').to_string();
            return if e.is_empty() {
                format!("No unique node match for {target}")
            } else {
                e
            };
        }
        let opts = query::AffectedOptions { depth, relations };
        let out = super::main::affected_text(g, &files, &seeds, &opts);
        out.trim_end_matches('\n').to_string()
    }

    /// Upstream 0.9.126 `_import_cycles_text` (#376): `graphify cycles` as an MCP tool.
    fn tool_import_cycles(&self, args: &Args) -> String {
        let max_len = match safe_int_arg(args, "max_cycle_length", 5) {
            Ok(n) => n.max(1),
            Err(e) => return e,
        };
        let top = match safe_int_arg(args, "top_n", 20) {
            Ok(n) => n.max(0),
            Err(e) => return e,
        };
        match super::section::cycles_report(&self.ctx.g, max_len, top, false) {
            Ok(s) => s,
            Err(e) => format!("Error: {e}"),
        }
    }

    /// Where `gh` and `git` run for the PR tools: the project of the graph in scope, as the server
    /// may start elsewhere; `None` with `repo`. For a network client it is the directory of that
    /// graph, under the root: the root marker could name any directory.
    fn gh_cwd(&self, args: &Args) -> Result<Option<PathBuf>, String> {
        if !arg_string(args, "repo").is_empty() {
            return Ok(None);
        }
        let graph = std::path::absolute(&self.ctx.g.path).ok();
        let Some(root) = &self.root else {
            return Ok(graph.and_then(|g| Some(super::main::graph_root_for(g.to_str()?).into())));
        };
        let out = crate::detect::graphify_out_env();
        graph
            .map(|g| http::served_root(&g, out.as_deref()))
            .and_then(|d| d.canonicalize().ok())
            .filter(|d| root.canonicalize().is_ok_and(|r| d.starts_with(r)))
            .map(Some)
            .ok_or_else(|| "Error: the project is outside the served root".to_string())
    }

    /// Upstream `_tool_list_prs`.
    fn tool_list_prs(&self, args: &Args) -> String {
        match self.gh_cwd(args) {
            Ok(cwd) => {
                super::prs::list_text(opt_arg(args, "repo"), opt_arg(args, "base"), cwd.as_deref())
            }
            Err(e) => e,
        }
    }

    /// Upstream `_tool_get_pr_impact`.
    fn tool_get_pr_impact(&self, args: &Args) -> String {
        match safe_int_arg(args, "pr_number", 0) {
            Ok(n) if n > 0 => match self.gh_cwd(args) {
                Ok(cwd) => {
                    super::prs::impact_text(n, opt_arg(args, "repo"), cwd.as_deref(), &self.ctx.g)
                }
                Err(e) => e,
            },
            Ok(_) => "Error: pr_number is required.".to_string(),
            Err(e) => e,
        }
    }

    /// Upstream `_tool_triage_prs`.
    fn tool_triage_prs(&self, args: &Args) -> String {
        match self.gh_cwd(args) {
            Ok(cwd) => super::prs::triage_text(
                opt_arg(args, "repo"),
                opt_arg(args, "base"),
                cwd.as_deref(),
                &self.ctx.g,
                self.root.is_none(),
            ),
            Err(e) => e,
        }
    }

    /// Go `toolShortestPath`.
    fn tool_shortest_path(&self, args: &Args) -> String {
        let (src, tgt) = (arg_string(args, "source"), arg_string(args, "target"));
        let undirected = matches!(args.get("undirected"), Some(Value::Bool(true)));
        // At least 1, as upstream: `path_edges` reads 0 as no cap.
        let max_hops = match at_least_one(args, "max_hops", 8) {
            Ok(n) => n,
            Err(e) => return e,
        };
        match query::path_edges(&self.ctx.g, src, tgt, max_hops, undirected) {
            Ok(res) => format!(
                "Shortest path ({} hops):\n  {}\n{}",
                res.edges.len(),
                res.chain(),
                res.confidence_line()
            ),
            Err(e @ query::Error::NoDirectedPath(_)) => format!("{e}; retry with undirected=true"),
            // advisory, not a hard error
            Err(e @ (query::Error::SameNode(_) | query::Error::MaxHops(_))) => e.to_string(),
            Err(e) => format!("Error: {e}"),
        }
    }
}

/// Go `communitiesOf`: community id to node ids, from each node's persisted community.
fn communities_of(g: &query::Graph) -> BTreeMap<i64, Vec<Text>> {
    let mut out: BTreeMap<i64, Vec<Text>> = BTreeMap::new();
    for n in &g.nodes {
        if let Some(c) = n.community {
            out.entry(c).or_default().push((&n.id).into());
        }
    }
    out
}

/// Go `modelOf`: a `model::Graph` of the loaded graph.json, for `analyze`.
fn model_of(g: &query::Graph) -> model::Graph {
    let mut m = model::Graph::new();
    for n in &g.nodes {
        m.add_node(model::Node {
            id: (&n.id).into(),
            label: (&n.label).into(),
            file_type: (&n.file_type).into(),
            source_file: (&n.source_file).into(),
            source_location: (&n.source_location).into(),
            attributes: n.attributes.clone(),
            ..Default::default()
        });
    }
    for l in &g.links {
        m.add_edge(model::Edge {
            source: (&l.source).into(),
            target: (&l.target).into(),
            relation: model::rel(&l.relation),
            confidence: model::conf(&l.confidence),
            ..Default::default()
        });
    }
    m
}

/// Go `mcpServer.reply`.
fn reply(req: &RpcRequest, result: Value) -> RpcResponse {
    RpcResponse {
        jsonrpc: "2.0".to_string(),
        id: req.id.clone(),
        result,
        error: None,
    }
}

/// Go `mcpServer.fail`.
fn fail(req: &RpcRequest, code: i64, message: &str) -> RpcResponse {
    RpcResponse {
        jsonrpc: "2.0".to_string(),
        id: req.id.clone(),
        result: Value::Null,
        error: Some(RpcError {
            code,
            message: message.to_string(),
        }),
    }
}

/// Go `mcpServer.textResult`: a tool's text in the MCP content envelope.
fn text_result(req: &RpcRequest, text: String) -> RpcResponse {
    reply(
        req,
        object(vec![(
            "content",
            Value::Array(vec![object(vec![
                ("type", s("text")),
                ("text", Value::String(text)),
            ])]),
        )]),
    )
}

/// The `resources/list` result.
fn resource_list() -> Value {
    let list = RESOURCES.iter().map(|&(uri, name, mime, description)| {
        object(vec![
            ("uri", Value::String(format!("graphify://{uri}"))),
            ("name", s(name)),
            ("description", s(description)),
            ("mimeType", s(mime)),
        ])
    });
    object(vec![("resources", Value::Array(list.collect()))])
}

/// Go `map[string]any{...}`.
fn map(kv: Vec<(&str, Value)>) -> BTreeMap<String, Value> {
    kv.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

fn object(kv: Vec<(&str, Value)>) -> Value {
    Value::Object(map(kv))
}

fn s(v: &str) -> Value {
    Value::String(v.to_string())
}

/// Upstream's `token_budget` of `get_neighbors` and `get_community`: 2000 when absent, at least 1.
fn arg_token_budget(args: &Args) -> Result<i64, String> {
    at_least_one(args, "token_budget", 2000)
}

/// An integer argument raised to 1. A number past `i64` saturates, so a huge "unlimited" value
/// does not become 1 as through `go_int`.
fn at_least_one(args: &Args, key: &str, def: i64) -> Result<i64, String> {
    match args.get(key) {
        Some(Value::Number(v)) => Ok((*v as i64).max(1)),
        _ => safe_int_arg(args, key, def).map(|n| n.max(1)),
    }
}

/// Go `budgetLines`: `header` and the `items` that fit in about 3 characters per token, with a
/// truncation notice first when some are cut.
fn budget_lines(header: &str, items: &[String], token_budget: i64) -> String {
    let char_budget = token_budget.saturating_mul(3);
    let (mut used, mut shown) = (header.len() as i64, items.len());
    for (i, l) in items.iter().enumerate() {
        used = used.wrapping_add(l.len() as i64 + 1);
        if used > char_budget {
            shown = i;
            break;
        }
    }
    let mut out = Vec::with_capacity(shown + 2);
    if shown < items.len() {
        out.push(format!(
            "Truncated: {shown} of {} shown (~{token_budget}-token budget; raise token_budget or narrow the query)",
            items.len()
        ));
    }
    out.push(header.to_string());
    out.extend_from_slice(&items[..shown]);
    out.join("\n")
}

/// Go `commitLine`: whether the graph still matches the repo. A graph built at an ancestor of
/// HEAD is fresh when nothing outside the graph dir changed since.
fn commit_line(g: &query::Graph) -> String {
    let built = g.built_at_commit.as_str();
    // Go `shaRe` (`^[0-9a-f]{7,40}$`): graph.json is untrusted, only a sha reaches git and the
    // client.
    if !(7..=40).contains(&built.len())
        || !built
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return String::new();
    }
    let d = dir(&go_lossy(g.path.as_os_str().as_encoded_bytes()));
    let head = git_head(Path::new(&d));
    if head.is_empty() {
        return format!("Built at commit: {built}\n");
    }
    // Go `exec.Command(...).Run() == nil`.
    let git = |a: &[&str]| {
        let mut cmd = hardened_git(Path::new(&d));
        output_within(cmd.args(a), Duration::from_secs(10)).is_ok_and(|o| o.status.success())
    };
    // Only a graphify-out dir is safe to exclude: any other dir may hold source.
    let head = head.as_str();
    let mut diff = vec![
        "diff",
        "--quiet",
        "--no-ext-diff",
        "--no-textconv",
        built,
        head,
        "--",
        ":/",
    ];
    if base(&d) == "graphify-out" {
        diff.push(":(exclude).");
    }
    if built == head
        || (!git_may_fetch(Path::new(&d))
            && git(&["merge-base", "--is-ancestor", built, head])
            && git(&diff))
    {
        return format!("Built at commit: {built} (matches HEAD)\n");
    }
    format!(
        "HEAD is {}, graph built at {}: graph may be stale\n",
        short(head),
        short(built)
    )
}

/// Go `s[:7]` when longer: bytes, so a cut through a character is U+FFFD per byte (R3).
fn short(s: &str) -> String {
    go_lossy(&s.as_bytes()[..s.len().min(7)])
}

/// Go `explainError`: a `query::explain` failure for MCP callers. An ambiguous query keeps its
/// candidate list (already sanitized by `query`) so the caller can disambiguate.
fn explain_error(label: &str, err: &query::Error) -> String {
    match err {
        query::Error::Ambiguous(amb) => amb.to_string(),
        _ => format!("No node matching '{label}' found."),
    }
}

/// Upstream `_tool_get_node`'s last line: the attributes as `json.dumps(sort_keys=True)` writes
/// them, at most 1000 characters. The `definition_*` pair is the `Defined in` line (D-260).
fn attributes_line(n: &query::Node) -> Option<String> {
    let quoted = |s: &str| super::diagnose::quoted(s, true);
    let items: Vec<String> = n
        .attributes
        .iter()
        .filter(|(k, _)| !matches!(*k, "definition_file" | "definition_location"))
        .map(|(k, v)| format!("{}: {}", quoted(k), quoted(v)))
        .collect();
    if items.is_empty() {
        return None;
    }
    // All ASCII, with every control character escaped.
    let mut json = format!("{{{}}}", items.join(", "));
    if json.len() > 1000 {
        json.truncate(997);
        json.push_str("...");
    }
    Some(format!("  Attributes: {json}"))
}

/// Go `labelOrID`.
fn label_or_id(n: &query::Node) -> &str {
    if n.label.is_empty() { &n.id } else { &n.label }
}

/// Go `nodeArg`: the first non-empty of `label`, `node_id`, `id`.
fn node_arg(args: &Args) -> &str {
    ["label", "node_id", "id"]
        .into_iter()
        .map(|k| arg_string(args, k))
        .find(|v| !v.is_empty())
        .unwrap_or_default()
}

/// Go `argString`: a string argument, `""` when absent or not a string.
fn arg_string<'a>(args: &'a Args, key: &str) -> &'a str {
    match args.get(key) {
        Some(Value::String(v)) => v,
        _ => "",
    }
}

/// [`arg_string`], `None` when empty.
fn opt_arg<'a>(args: &'a Args, key: &str) -> Option<&'a str> {
    Some(arg_string(args, key)).filter(|v| !v.is_empty())
}

/// Upstream `_safe_int_arg` (D-155): a number argument as Go `int(v)`, `def` when absent. A bool or
/// non-numeric value is the error text `error: <key> must be an integer`. Numeric strings parse as
/// ints (no trimming).
fn safe_int_arg(args: &Args, key: &str, def: i64) -> Result<i64, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(def),
        Some(Value::Number(v)) => Ok(go_int(*v)),
        Some(Value::String(v)) => v
            .parse()
            .map_err(|_| format!("error: {key} must be an integer")),
        Some(_) => Err(format!("error: {key} must be an integer")),
    }
}

/// `exclude_hubs_percentile` of `god_nodes`, checked as upstream does (D-155): a whole number from
/// 0 to 100, 0 when absent.
fn hubs_arg(args: &Args) -> Result<i64, String> {
    let err = |what: &str| Err(format!("error: exclude_hubs_percentile must be {what}"));
    let p = match args.get("exclude_hubs_percentile") {
        None | Some(Value::Null) => return Ok(0),
        Some(Value::Number(v)) => *v,
        Some(Value::String(v)) => match v.parse::<f64>() {
            Ok(p) => p,
            Err(_) => return err("a number"),
        },
        Some(_) => return err("a number"),
    };
    if !p.is_finite() {
        return err("a finite number");
    }
    if !(0.0..=100.0).contains(&p) {
        return err("between 0 and 100");
    }
    // `analyze::god_nodes` takes Go's int, as `--exclude-hubs` does (D-206).
    if p.fract() != 0.0 {
        return err("a whole number");
    }
    Ok(p as i64)
}

/// Go `int(f)` on amd64 (`CVTTSD2SQ`): toward zero, and `i64::MIN` for NaN or out of range,
/// where Rust `as` saturates. Same on every arch (Go arm64 saturates): see D-010 in parity/DIVERGENCES.md.
fn go_int(f: f64) -> i64 {
    const LIM: f64 = 9_223_372_036_854_775_808.0;
    if (-LIM..LIM).contains(&f) {
        f as i64
    } else {
        i64::MIN
    }
}

/// Go `argStrings`: a string-array argument, skipping non-string elements.
fn arg_strings(args: &Args, key: &str) -> Vec<String> {
    match args.get(key) {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| match v {
                Value::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Go `toolDefs`: the tool definitions `tools/list` advertises. Every tool also takes
/// `project_path`.
fn tool_defs() -> Vec<BTreeMap<String, Value>> {
    let schema = |props: Vec<(&str, Value)>, required: &[&str]| {
        let mut props = map(props);
        props.insert(
            "project_path".to_string(),
            typed(
                "string",
                "Optional: path to another project containing graphify-out/graph.json (default: the project serve was launched with)",
            ),
        );
        let mut schema = map(vec![
            ("type", s("object")),
            ("properties", Value::Object(props)),
        ]);
        if !required.is_empty() {
            schema.insert(
                "required".to_string(),
                Value::Array(required.iter().copied().map(s).collect()),
            );
        }
        Value::Object(schema)
    };
    let str_ = || object(vec![("type", s("string"))]);
    let int = || object(vec![("type", s("integer"))]);
    let tool = |name: &str, description: &str, input: Value| {
        map(vec![
            ("name", s(name)),
            ("description", s(description)),
            ("inputSchema", input),
        ])
    };
    vec![
        tool(
            "query_graph",
            "Search the knowledge graph using BFS or DFS. Returns relevant nodes and edges as text context.",
            schema(
                vec![
                    (
                        "question",
                        typed("string", "Natural language question or keyword search"),
                    ),
                    (
                        "mode",
                        object(vec![
                            ("type", s("string")),
                            ("enum", Value::Array(vec![s("bfs"), s("dfs")])),
                            (
                                "description",
                                s("bfs=broad context, dfs=trace a specific path"),
                            ),
                        ]),
                    ),
                    ("depth", typed("integer", "Traversal depth (1-6)")),
                    ("token_budget", typed("integer", "Max output tokens")),
                    (
                        "demote_docs",
                        object(vec![
                            ("type", s("boolean")),
                            ("default", Value::Bool(true)),
                            (
                                "description",
                                s(
                                    "Rank source code above docs/config (default). Set false for a docs-first corpus so documents are not soft-demoted.",
                                ),
                            ),
                        ]),
                    ),
                    (
                        "context_filter",
                        object(vec![
                            ("type", s("array")),
                            ("items", str_()),
                            (
                                "description",
                                s(
                                    "Optional: restrict traversal to these edge contexts or relations (e.g. [\"call\"], [\"import\"], [\"inherits\"]); without it, call and import words of the question filter",
                                ),
                            ),
                        ]),
                    ),
                    (
                        "seeds",
                        object(vec![
                            ("type", s("array")),
                            ("items", str_()),
                            (
                                "description",
                                s(
                                    "Optional: explicit start nodes (node id, unique label or file path); skips keyword matching",
                                ),
                            ),
                        ]),
                    ),
                ],
                &["question"],
            ),
        ),
        tool(
            "get_node",
            "Get full details for a specific node by label or ID.",
            schema(vec![("label", str_()), ("node_id", str_())], &[]),
        ),
        tool(
            "get_neighbors",
            "Get all direct neighbors of a node with edge details.",
            schema(
                vec![
                    ("label", str_()),
                    ("node_id", str_()),
                    (
                        "relation_filter",
                        typed("string", "Optional: filter by relation type"),
                    ),
                    (
                        "token_budget",
                        typed("integer", "Max output tokens (default 2000)"),
                    ),
                ],
                &[],
            ),
        ),
        tool(
            "get_community",
            "Get all nodes in a community by community ID.",
            schema(
                vec![
                    (
                        "community_id",
                        typed("integer", "Community ID (0-indexed by size)"),
                    ),
                    (
                        "token_budget",
                        typed("integer", "Max output tokens (default 2000)"),
                    ),
                ],
                &["community_id"],
            ),
        ),
        tool(
            "god_nodes",
            "Return the most connected nodes - the core abstractions of the knowledge graph.",
            schema(
                vec![
                    ("top_n", int()),
                    (
                        "exclude_hubs_percentile",
                        typed(
                            "integer",
                            "Suppress nodes whose degree exceeds this percentile (0-100) of the degree distribution, matching cluster()'s hub exclusion",
                        ),
                    ),
                ],
                &[],
            ),
        ),
        tool(
            "surprising_connections",
            "Return non-obvious cross-file connections, ranked by how surprising they are (uncertain links across file types and directories rank highest). Use to discover what unexpectedly couples two subsystems. With no cross-file connection, returns edges that bridge two communities.",
            schema(vec![("top_n", int())], &[]),
        ),
        tool(
            "graph_stats",
            "Return summary statistics: node count, edge count, communities, confidence breakdown.",
            schema(vec![], &[]),
        ),
        tool(
            "shortest_path",
            "Find the shortest path between two concepts in the knowledge graph, following edge direction. Each hop is annotated with its relation and confidence.",
            schema(
                vec![
                    ("source", typed("string", "Source concept label or keyword")),
                    ("target", typed("string", "Target concept label or keyword")),
                    (
                        "max_hops",
                        typed(
                            "integer",
                            "Reject paths longer than this many hops (default 8)",
                        ),
                    ),
                    (
                        "undirected",
                        typed(
                            "boolean",
                            "Ignore edge direction (default false: follow edges forwards only)",
                        ),
                    ),
                ],
                &["source", "target"],
            ),
        ),
        tool(
            "affected",
            "Reverse traversal: list the nodes that would be impacted by changing a node (callers, importers, referencing files). Like `graphify affected`.",
            schema(
                vec![
                    (
                        "target",
                        typed("string", "Node id, unique label, or file path"),
                    ),
                    ("depth", typed("integer", "Reverse traversal depth")),
                    (
                        "relations",
                        object(vec![
                            ("type", s("array")),
                            ("items", str_()),
                            (
                                "description",
                                s("Optional relation filter; defaults to the same set as the CLI"),
                            ),
                        ]),
                    ),
                ],
                &["target"],
            ),
        ),
        tool(
            "import_cycles",
            "Detect circular import dependencies at the file level (shortest cycles first).",
            schema(
                vec![
                    (
                        "max_cycle_length",
                        typed("integer", "Maximum cycle length to report"),
                    ),
                    (
                        "top_n",
                        typed("integer", "Maximum number of cycles to return"),
                    ),
                ],
                &[],
            ),
        ),
        tool(
            "list_prs",
            "List open GitHub PRs with CI status, review state, and graph impact (which communities each PR touches, blast radius). Use this before starting work to check if a PR already covers the area you're about to change.",
            schema(
                vec![
                    (
                        "base",
                        typed(
                            "string",
                            "Base branch to filter PRs by (auto-detected if omitted)",
                        ),
                    ),
                    (
                        "repo",
                        typed(
                            "string",
                            "GitHub repo (owner/repo). Defaults to current repo.",
                        ),
                    ),
                ],
                &[],
            ),
        ),
        tool(
            "get_pr_impact",
            "Get detailed graph impact for a specific PR: which files it changes, which knowledge-graph communities are affected, and how many nodes are touched. Use this to assess merge risk or check for overlap with your current work.",
            schema(
                vec![
                    ("pr_number", typed("integer", "PR number to analyse")),
                    (
                        "repo",
                        typed(
                            "string",
                            "GitHub repo (owner/repo). Defaults to current repo.",
                        ),
                    ),
                ],
                &["pr_number"],
            ),
        ),
        tool(
            "triage_prs",
            "Return all actionable open PRs (correct base, not stale) with full graph impact data so you can reason about review priority, merge order, and conflict risk. Call this when the user asks 'what PRs should I review?' or 'what's ready to merge?'",
            schema(
                vec![
                    (
                        "base",
                        typed(
                            "string",
                            "Base branch to filter PRs by (auto-detected if omitted)",
                        ),
                    ),
                    (
                        "repo",
                        typed(
                            "string",
                            "GitHub repo (owner/repo). Defaults to current repo.",
                        ),
                    ),
                ],
                &[],
            ),
        ),
    ]
}

/// `{"type": t, "description": description}`.
fn typed(t: &str, description: &str) -> Value {
    object(vec![("type", s(t)), ("description", s(description))])
}

#[cfg(test)]
#[path = "tests/serve.rs"]
mod serve_tests;
