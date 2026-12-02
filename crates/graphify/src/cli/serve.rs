//! Port of `serve.go`: `serve [graph.json] [--graph path]`, a minimal MCP server speaking
//! newline-delimited JSON-RPC 2.0 over stdio. Owner: graphify-rs-ihc.22 (plan Task 22).
//! Filled by its code PR.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gostd::json::{RawMessage, Value};

use super::{Error, Out};
use crate::{model, query};

/// Go `mcpProtocolVersion`: the MCP revision this server speaks.
const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Go `maxContexts`: how many other projects' graphs stay loaded.
const MAX_CONTEXTS: usize = 8;

/// A tool call's arguments (Go `map[string]any`).
type Args = BTreeMap<String, Value>;

/// Go `cmdServe`: `serve [graph.json] [--graph path]` over the process's stdin and stdout.
pub fn cmd_serve(args: &[OsString], stdout: Out<'_>, _stderr: Out<'_>) -> Result<(), Error> {
    todo!("graphify-rs-ihc.22")
}

/// Go `cmdServe` after its argument parsing: loads `graph`, then answers the requests on
/// `stdin` until it ends.
pub fn serve(graph: &Path, stdin: impl BufRead, stdout: Out<'_>) -> Result<(), Error> {
    todo!("graphify-rs-ihc.22")
}

/// Go `graphCtx`: everything a tool call needs about one project's graph.
struct GraphCtx {
    g: query::Graph,
    /// Community id to node ids, from the persisted node fields.
    communities: BTreeMap<i64, Vec<String>>,
    /// The graph as a `model::Graph`, for `analyze`.
    god: model::Graph,
}

/// Go `mcpServer`. `ctx` is the graph in scope for the current call (Go's embedded `graphCtx`);
/// it is shared by `Rc` as Go shares the pointers inside the struct it copies.
struct McpServer {
    ctx: Rc<GraphCtx>,
    /// Absolute project directory to its loaded graph.
    contexts: BTreeMap<PathBuf, Rc<GraphCtx>>,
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

impl McpServer {
    /// Go `newMCPServer`.
    fn new(g: query::Graph) -> McpServer {
        todo!("graphify-rs-ihc.22")
    }

    /// Go `contextFor`: loads (and caches) the graph of another project directory.
    fn context_for(&mut self, project: &str) -> Result<Rc<GraphCtx>, Error> {
        todo!("graphify-rs-ihc.22")
    }

    /// Go `run`: reads newline-delimited requests from `r` and writes the responses to `out`.
    fn run(&mut self, r: impl BufRead, out: Out<'_>) -> Result<(), Error> {
        todo!("graphify-rs-ihc.22")
    }

    /// Go `handle`: the response to one message, `None` for a notification.
    fn handle(&mut self, line: &[u8]) -> Option<RpcResponse> {
        todo!("graphify-rs-ihc.22")
    }

    /// Go `callTool`.
    fn call_tool(&mut self, req: &RpcRequest) -> RpcResponse {
        todo!("graphify-rs-ihc.22")
    }

    /// Go `toolQueryGraph`.
    fn tool_query_graph(&self, args: &Args) -> String {
        todo!("graphify-rs-ihc.22")
    }

    /// Go `toolGetNode`.
    fn tool_get_node(&self, args: &Args) -> String {
        todo!("graphify-rs-ihc.22")
    }

    /// Go `toolGetNeighbors`.
    fn tool_get_neighbors(&self, args: &Args) -> String {
        todo!("graphify-rs-ihc.22")
    }

    /// Go `toolGetCommunity`.
    fn tool_get_community(&self, args: &Args) -> String {
        todo!("graphify-rs-ihc.22")
    }

    /// Go `toolGodNodes`.
    fn tool_god_nodes(&self, args: &Args) -> String {
        todo!("graphify-rs-ihc.22")
    }

    /// Go `toolSurprising`.
    fn tool_surprising(&self, args: &Args) -> String {
        todo!("graphify-rs-ihc.22")
    }

    /// Go `toolGraphStats`.
    fn tool_graph_stats(&self, args: &Args) -> String {
        todo!("graphify-rs-ihc.22")
    }

    /// Go `toolShortestPath`.
    fn tool_shortest_path(&self, args: &Args) -> String {
        todo!("graphify-rs-ihc.22")
    }
}

/// Go `commitLine`: whether the graph still matches the repo, as a line (or `""`).
fn commit_line(g: &query::Graph) -> String {
    todo!("graphify-rs-ihc.22")
}

/// Go `explainError`: a `query::explain` failure for MCP callers.
fn explain_error(label: &str, err: &query::Error) -> String {
    todo!("graphify-rs-ihc.22")
}

/// Go `toolDefs`: the tool definitions `tools/list` advertises.
fn tool_defs() -> Vec<BTreeMap<String, Value>> {
    todo!("graphify-rs-ihc.22")
}

#[cfg(test)]
#[path = "tests/serve.rs"]
mod serve_tests;
