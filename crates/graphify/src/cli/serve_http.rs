//! `serve --transport http` (#1024): MCP Streamable HTTP, after upstream 0.9.139 `serve.py`
//! (`serve_http`, `_build_http_app`, `_ApiKeyMiddleware`) and the MCP Python SDK it runs.
//! A small HTTP/1.1 server on `std::net`. No TLS.
//!
//! The server answers requests only: it sends no notifications and takes no requests of its
//! own, so there is no GET stream, no resumability and no JSON-RPC batch.
//!
//! One thread reads each connection; one thread owns the [`McpServer`] (it holds `Rc`s) and
//! answers the messages in turn.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gostd::json::{Encoder, Value, unmarshal, unmarshal_into};
use gostd::strings::trim_space;

use super::{Args, McpServer, RpcRequest, RpcResponse};
use crate::detect::go_lossy;

/// The longest request line and header line.
const MAX_LINE: usize = 8 * 1024;
const MAX_HEADERS: usize = 100;
const MAX_HEADER_BYTES: usize = 32 * 1024;
/// The SDK's limit on a message.
const MAX_BODY: usize = 4 * 1024 * 1024;
const SSE: &str = "text/event-stream";
const JSON: &str = "application/json";
/// The revisions a client can ask for over HTTP; the last one answers any other.
const PROTOCOL_VERSIONS: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];

pub(super) struct HttpOptions {
    pub host: String,
    pub port: u16,
    /// `None` asks for no key.
    pub api_key: Option<String>,
    pub path: String,
    pub json_response: bool,
    pub stateless: bool,
    /// `None` keeps idle sessions.
    pub session_timeout: Option<Duration>,
    /// The time to read one request, and again to write its answer.
    pub io_timeout: Duration,
    pub max_connections: usize,
    pub max_sessions: usize,
}

impl Default for HttpOptions {
    fn default() -> HttpOptions {
        HttpOptions {
            host: "127.0.0.1".to_string(),
            port: 8080,
            api_key: None,
            path: "/mcp".to_string(),
            json_response: false,
            stateless: false,
            session_timeout: Some(Duration::from_secs(3600)),
            io_timeout: Duration::from_secs(30),
            max_connections: 64,
            max_sessions: 1024,
        }
    }
}

/// The HTTP flags of `serve`: `None` for stdio, and the arguments left for the graph path.
pub(super) fn parse_http_args(
    args: Vec<String>,
    env_key: Option<String>,
) -> Result<(Option<HttpOptions>, Vec<String>), super::Error> {
    let err = |m: String| super::Error::Msg(m);
    let mut opts = HttpOptions::default();
    let mut http = false;
    let mut key = env_key;
    let mut rest = Vec::new();
    let mut args = args.into_iter();
    while let Some(a) = args.next() {
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        match name {
            "--json-response" if inline.is_none() => opts.json_response = true,
            "--stateless" if inline.is_none() => opts.stateless = true,
            "--transport" | "--host" | "--port" | "--api-key" | "--path" | "--session-timeout" => {
                let v = inline
                    .or_else(|| args.next())
                    .ok_or_else(|| err(format!("serve: {name} needs a value")))?;
                let bad = || err(format!("serve: invalid {name} value"));
                match name {
                    "--transport" if v == "http" => http = true,
                    "--transport" if v == "stdio" => http = false,
                    "--transport" => return Err(bad()),
                    "--host" => opts.host = v,
                    "--port" => opts.port = v.parse().map_err(|_| bad())?,
                    "--api-key" => key = Some(v),
                    "--path" if v.starts_with('/') => opts.path = v,
                    "--path" => return Err(bad()),
                    _ => {
                        let secs: f64 = v.parse().map_err(|_| bad())?;
                        opts.session_timeout = match secs {
                            s if s <= 0.0 => None,
                            s => Some(Duration::try_from_secs_f64(s).map_err(|_| bad())?),
                        };
                    }
                }
            }
            _ => rest.push(a),
        }
    }
    if !http {
        return Ok((None, rest));
    }
    // A mistyped `--api-key` must not be read as a graph path and start an open server.
    let mut skip = false;
    for a in &rest {
        if !skip && a.starts_with('-') && a != "--graph" && !a.starts_with("--graph=") {
            let name = a.split('=').next().unwrap_or(a);
            return Err(err(format!("serve: unknown flag {name}")));
        }
        skip = !skip && a == "--graph";
    }
    opts.api_key = key
        .map(|k| trim_space(&k).to_string())
        .filter(|k| !k.is_empty());
    Ok((Some(opts), rest))
}

/// One message for the thread that owns the graphs, and where its answer goes.
type Job = (Vec<u8>, Sender<Option<RpcResponse>>);

struct Shared {
    opts: HttpOptions,
    /// The `Host` values taken; `None` on a wildcard bind, which takes any.
    hosts: Option<Vec<String>>,
    /// Session id to its last use.
    sessions: Mutex<HashMap<String, Instant>>,
    ids: (RandomState, RandomState, AtomicUsize),
    open: AtomicUsize,
    jobs: Sender<Job>,
}

pub(super) struct Server {
    listener: TcpListener,
    shared: Arc<Shared>,
}

impl Server {
    /// Binds the address and starts the thread that answers about `graph`.
    pub fn bind(graph: &Path, opts: HttpOptions) -> io::Result<Server> {
        let host = opts.host.trim_matches(['[', ']']);
        let host = if host.is_empty() { "0.0.0.0" } else { host };
        let listener = TcpListener::bind((host, opts.port))?;
        let addr = listener.local_addr()?;
        let hosts = (!addr.ip().is_unspecified()).then(|| {
            let bind = if host.contains(':') {
                format!("[{host}]")
            } else {
                host.to_string()
            };
            [bind.as_str(), "localhost", "127.0.0.1"]
                .iter()
                .flat_map(|h| [h.to_string(), format!("{h}:{}", addr.port())])
                .collect()
        });
        let (jobs, queue) = channel();
        let graph = graph.to_path_buf();
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(move || answer(&graph, &queue))?;
        let shared = Arc::new(Shared {
            opts,
            hosts,
            sessions: Mutex::default(),
            ids: Default::default(),
            open: AtomicUsize::new(0),
            jobs,
        });
        Ok(Server { listener, shared })
    }

    pub fn addr(&self) -> SocketAddr {
        // `bind` read it once already.
        self.listener
            .local_addr()
            .unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0)))
    }

    /// Takes connections until the process ends.
    pub fn run(self) {
        for stream in self.listener.incoming() {
            let Ok(stream) = stream else {
                // Out of file descriptors: do not spin.
                std::thread::sleep(Duration::from_millis(50));
                continue;
            };
            let shared = Arc::clone(&self.shared);
            if shared.open.fetch_add(1, Ordering::SeqCst) >= shared.opts.max_connections {
                shared.open.fetch_sub(1, Ordering::SeqCst);
                // Short enough to fit the send buffer: the accept loop does not wait.
                let mut conn = Conn::new(stream, Duration::from_millis(100));
                let _ = Response::error(503, "Too many connections").write(&mut conn, true);
                continue;
            }
            let slot = Slot(shared);
            // A refused spawn drops the slot and the stream.
            let _ = std::thread::Builder::new().spawn(move || serve_connection(&slot.0, stream));
        }
    }
}

/// A connection's place under the cap, given back however its thread ends.
struct Slot(Arc<Shared>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.open.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Owns the graphs and answers one message at a time.
// ponytail: one tool call runs at a time, as upstream's event loop does; a pool of servers if a
// team needs more.
fn answer(graph: &Path, queue: &Receiver<Job>) {
    let open = || {
        let mut server = McpServer::open(graph);
        server.restrict_to_launch_root();
        server
    };
    let mut server = open();
    for (message, reply) in queue {
        match catch_unwind(AssertUnwindSafe(|| server.handle(&message))) {
            // A closed receiver is a client that left.
            Ok(response) => drop(reply.send(response)),
            // `reply` drops, which answers 500; the server may hold a half-done state.
            Err(_) => server = open(),
        }
    }
}

/// A socket with a deadline for the whole of one read or write, so that a peer that sends or
/// takes one byte at a time cannot hold its thread.
struct Conn {
    stream: TcpStream,
    deadline: Instant,
}

impl Conn {
    fn new(stream: TcpStream, time: Duration) -> Conn {
        Conn {
            stream,
            deadline: Instant::now() + time,
        }
    }

    fn left(&self) -> io::Result<Option<Duration>> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(Some(left))
    }
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(self.left()?)?;
        self.stream.read(buf)
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(self.left()?)?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

struct Response {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

impl Response {
    fn empty(status: u16) -> Response {
        Response {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// A JSON-RPC error with no id, as the SDK answers a request it does not take.
    fn error(status: u16, message: &str) -> Response {
        Response::rpc_error(status, -32600, message)
    }

    /// `message` is a literal of this file: nothing in it needs an escape.
    fn rpc_error(status: u16, code: i32, message: &str) -> Response {
        let body = format!(
            r#"{{"jsonrpc":"2.0","id":"server-error","error":{{"code":{code},"message":"{message}"}}}}"#
        );
        Response {
            status,
            headers: vec![("Content-Type", JSON.to_string())],
            body: body.into_bytes(),
        }
    }

    fn write(&self, conn: &mut Conn, close: bool) -> io::Result<()> {
        let reason = match self.status {
            200 => "OK",
            202 => "Accepted",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            406 => "Not Acceptable",
            408 => "Request Timeout",
            411 => "Length Required",
            413 => "Content Too Large",
            414 => "URI Too Long",
            421 => "Misdirected Request",
            431 => "Request Header Fields Too Large",
            501 => "Not Implemented",
            503 => "Service Unavailable",
            505 => "HTTP Version Not Supported",
            _ => "Internal Server Error",
        };
        let mut out = format!("HTTP/1.1 {} {reason}\r\n", self.status);
        for (name, value) in &self.headers {
            out += &format!("{name}: {value}\r\n");
        }
        if close {
            out += "Connection: close\r\n";
        }
        out += &format!("Content-Length: {}\r\n\r\n", self.body.len());
        let mut out = out.into_bytes();
        out.extend_from_slice(&self.body);
        conn.write_all(&out)
    }
}

/// The head of a request. Header names are in lower case.
struct Head {
    method: String,
    path: String,
    http_10: bool,
    headers: Vec<(String, String)>,
}

impl Head {
    fn get(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// The next CRLF line without its end; `too_long` is the status of a line over [`MAX_LINE`].
fn read_line(r: &mut impl BufRead, too_long: u16) -> Result<Vec<u8>, Fail> {
    let mut line = Vec::new();
    r.take(MAX_LINE as u64 + 2).read_until(b'\n', &mut line)?;
    if !line.ends_with(b"\n") {
        return Err(if line.len() > MAX_LINE {
            Fail::Status(too_long)
        } else {
            Fail::Gone
        });
    }
    if !line.ends_with(b"\r\n") {
        return Err(Fail::Status(400));
    }
    line.truncate(line.len() - 2);
    // A bare CR or another control byte could end a line for a proxy in front.
    if line.iter().any(|&b| b != b'\t' && (b < 0x20 || b == 0x7f)) {
        return Err(Fail::Status(400));
    }
    Ok(line)
}

/// Why no request came: an answer to send, or a connection to drop.
#[derive(Debug)]
enum Fail {
    Status(u16),
    Gone,
}

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Fail {
        match e.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => Fail::Status(408),
            _ => Fail::Gone,
        }
    }
}

fn token(s: &[u8]) -> bool {
    !s.is_empty()
        && s.iter()
            .all(|&b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

fn read_head(r: &mut impl BufRead) -> Result<Head, Fail> {
    let line = read_line(r, 414)?;
    let line = String::from_utf8(line).map_err(|_| Fail::Status(400))?;
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Fail::Status(400));
    };
    if !token(method.as_bytes()) || !target.starts_with('/') {
        return Err(Fail::Status(400));
    }
    if !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return Err(Fail::Status(505));
    }
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut total = 0;
    loop {
        let line = read_line(r, 431)?;
        if line.is_empty() {
            break;
        }
        total += line.len();
        if headers.len() == MAX_HEADERS || total > MAX_HEADER_BYTES {
            return Err(Fail::Status(431));
        }
        let colon = line.iter().position(|&b| b == b':');
        // A space before the colon, or a folded line, is no token.
        let Some(colon) = colon.filter(|&i| token(&line[..i])) else {
            return Err(Fail::Status(400));
        };
        let name = go_lossy(&line[..colon]).to_ascii_lowercase();
        let value = go_lossy(&line[colon + 1..])
            .trim_matches([' ', '\t'])
            .to_string();
        let single = [
            "host",
            "content-length",
            "content-type",
            "authorization",
            "x-api-key",
            "mcp-session-id",
        ];
        if single.contains(&name.as_str()) && headers.iter().any(|(n, _)| *n == name) {
            return Err(Fail::Status(400));
        }
        headers.push((name, value));
    }
    Ok(Head {
        method: method.to_string(),
        path: target.split('?').next().unwrap_or(target).to_string(),
        http_10: version == "HTTP/1.0",
        headers,
    })
}

/// The body length the head states; no transfer coding is taken.
fn body_length(head: &Head) -> Result<usize, Fail> {
    if head.get("transfer-encoding").is_some() {
        return Err(Fail::Status(501));
    }
    let Some(v) = head.get("content-length") else {
        return match head.method.as_str() {
            "POST" => Err(Fail::Status(411)),
            _ => Ok(0),
        };
    };
    if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Fail::Status(400));
    }
    match v.parse() {
        Ok(n) if n <= MAX_BODY => Ok(n),
        _ => Err(Fail::Status(413)),
    }
}

/// Compares in a time that depends on the length of `expected` only.
fn same_key(expected: &[u8], given: &[u8]) -> bool {
    let mut diff = expected.len() ^ given.len();
    for (i, &b) in expected.iter().enumerate() {
        diff |= usize::from(b ^ given.get(i).copied().unwrap_or(0));
    }
    std::hint::black_box(diff) == 0
}

/// What the head alone decides, in upstream's order: key, path, `Host`, `Origin`.
fn check(shared: &Shared, head: &Head) -> Result<(), Response> {
    if let Some(key) = &shared.opts.api_key {
        let given = head.get("x-api-key").or_else(|| {
            let (scheme, token) = head.get("authorization")?.split_once(' ')?;
            scheme
                .eq_ignore_ascii_case("bearer")
                .then(|| trim_space(token))
        });
        if !given.is_some_and(|g| same_key(key.as_bytes(), g.as_bytes())) {
            return Err(Response {
                status: 401,
                headers: vec![("Content-Type", JSON.to_string())],
                body: br#"{"error": "unauthorized"}"#.to_vec(),
            });
        }
    }
    if head.path != shared.opts.path {
        return Err(Response::error(404, "Not Found"));
    }
    if let Some(hosts) = &shared.hosts {
        let host = head.get("host").unwrap_or_default();
        if !hosts.iter().any(|h| h.eq_ignore_ascii_case(host)) {
            return Err(Response::error(421, "Invalid Host header"));
        }
    }
    // Only a browser sends `Origin`, and no page may call this server (DNS rebinding).
    if head.get("origin").is_some() {
        return Err(Response::error(403, "Invalid Origin header"));
    }
    if !matches!(head.method.as_str(), "POST" | "DELETE")
        || (shared.opts.stateless && head.method == "DELETE")
    {
        let mut r = Response::error(405, "Method Not Allowed");
        let allow = if shared.opts.stateless {
            "POST"
        } else {
            "POST, DELETE"
        };
        r.headers.push(("Allow", allow.to_string()));
        return Err(r);
    }
    if let Some(v) = head.get("mcp-protocol-version")
        && !PROTOCOL_VERSIONS.contains(&v)
    {
        return Err(Response::error(400, "Unsupported protocol version"));
    }
    if head.method == "POST" {
        let media = |v: &str| {
            let v = v.split(';').next().unwrap_or("");
            trim_space(v).to_ascii_lowercase()
        };
        if head.get("content-type").map(media).as_deref() != Some(JSON) {
            return Err(Response::error(400, "Invalid Content-Type header"));
        }
        let accept: Vec<String> = head
            .headers
            .iter()
            .filter(|(n, _)| n == "accept")
            .flat_map(|(_, v)| v.split(','))
            .map(media)
            .collect();
        let takes = |t: &str| {
            let any = format!("{}/*", t.split('/').next().unwrap_or(""));
            accept.iter().any(|a| a == t || *a == any || a == "*/*")
        };
        if !takes(JSON) || !(shared.opts.json_response || takes(SSE)) {
            return Err(Response::error(406, "Not Acceptable"));
        }
    }
    Ok(())
}

impl Shared {
    /// The sessions without the expired ones.
    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, Instant>> {
        // A poisoned map is still a map of ids.
        let mut s = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = self.opts.session_timeout {
            s.retain(|_, used| used.elapsed() < t);
        }
        s
    }

    /// A new session. At the cap the one idle the longest goes; its client starts again.
    fn new_session(&self) -> String {
        // SipHash of a counter under two keys the OS seeded: std has no random bytes.
        let n = self.ids.2.fetch_add(1, Ordering::SeqCst);
        let id = format!(
            "{:016x}{:016x}",
            self.ids.0.hash_one(n),
            self.ids.1.hash_one(n)
        );
        let mut sessions = self.sessions();
        while sessions.len() >= self.opts.max_sessions.max(1) {
            let oldest = sessions.iter().min_by_key(|s| s.1).map(|s| s.0.clone());
            let Some(oldest) = oldest else { break };
            sessions.remove(&oldest);
        }
        sessions.insert(id.clone(), Instant::now());
        id
    }

    /// The response to one request whose head passed [`check`].
    fn respond(&self, head: &Head, body: Vec<u8>) -> Response {
        let stateful = !self.opts.stateless;
        let sid = head.get("mcp-session-id").filter(|_| stateful);
        if let Some(id) = sid {
            let mut sessions = self.sessions();
            let Some(used) = sessions.get_mut(id) else {
                return Response::error(404, "Session not found");
            };
            *used = Instant::now();
        }
        if head.method == "DELETE" {
            return match sid {
                Some(id) => {
                    self.sessions().remove(id);
                    Response::empty(200)
                }
                None => Response::error(400, "Bad Request: Missing session ID"),
            };
        }
        let Ok(message) = unmarshal::<RpcRequest>(&body) else {
            return Response::rpc_error(400, -32700, "Parse error");
        };
        let mut members = Args::new();
        if unmarshal_into(&body, &mut members).is_err() {
            return Response::rpc_error(400, -32700, "Parse error");
        }
        let answers = members.contains_key("result") || members.contains_key("error");
        if message.method.is_empty() && !(answers && members.contains_key("id")) {
            return Response::error(400, "Validation error");
        }
        let request = !message.method.is_empty() && !message.id.0.is_empty();
        let initialize = request && message.method == "initialize";
        if stateful && sid.is_none() && !initialize {
            return Response::error(400, "Bad Request: Missing session ID");
        }
        // A notification, or a client's response: nothing to answer.
        if !request {
            return Response::empty(202);
        }
        let (reply, answered) = channel();
        let response = self
            .jobs
            .send((body, reply))
            .ok()
            .and_then(|()| answered.recv().ok());
        let Some(Some(mut response)) = response else {
            return Response::rpc_error(500, -32603, "Internal error");
        };
        if initialize {
            negotiate(&mut response, &message);
        }
        let mut json = Vec::new();
        if Encoder::new(&mut json).encode(&response).is_err() {
            return Response::rpc_error(500, -32603, "Internal error");
        }
        let mut out = Response::empty(200);
        if self.opts.json_response {
            out.headers.push(("Content-Type", JSON.to_string()));
            out.body = json;
        } else {
            out.headers.push(("Content-Type", SSE.to_string()));
            out.headers
                .push(("Cache-Control", "no-cache, no-transform".to_string()));
            // The encoded message is one line and ends in a newline.
            out.body = [&b"event: message\ndata: "[..], &json, b"\n"].concat();
        }
        if initialize && stateful {
            let id = sid.map_or_else(|| self.new_session(), str::to_string);
            out.headers.push(("mcp-session-id", id));
        }
        out
    }
}

/// Answers `initialize` with the client's revision when this transport knows it, as the SDK.
fn negotiate(response: &mut RpcResponse, request: &RpcRequest) {
    let mut params = Args::new();
    // No params, or not an object: the latest revision.
    let _ = unmarshal_into(&request.params.0, &mut params);
    let asked = super::arg_string(&params, "protocolVersion");
    let version = PROTOCOL_VERSIONS
        .iter()
        .find(|v| **v == asked)
        .unwrap_or(&PROTOCOL_VERSIONS[PROTOCOL_VERSIONS.len() - 1]);
    if let Value::Object(result) = &mut response.result {
        result.insert("protocolVersion".to_string(), super::s(version));
    }
}

/// Reads requests until the peer closes, a request is refused or the time runs out.
fn serve_connection(shared: &Shared, stream: TcpStream) {
    let time = shared.opts.io_timeout;
    let mut conn = BufReader::new(Conn::new(stream, time));
    loop {
        conn.get_mut().deadline = Instant::now() + time;
        // A connection closed or idle between requests gets no answer.
        match conn.fill_buf() {
            Ok(b) if !b.is_empty() => {}
            _ => return,
        }
        let (response, close) = match exchange(shared, &mut conn) {
            Ok(done) => done,
            Err(Fail::Status(s)) => (Response::error(s, "Bad request"), true),
            Err(Fail::Gone) => return,
        };
        let out = conn.get_mut();
        out.deadline = Instant::now() + time;
        // After a refused request the stream may hold anything: never read it as a request.
        let close = close || response.status >= 400;
        if response.write(out, close).is_err() {
            return;
        }
        if close {
            // Closing with unread input resets the connection and can lose the answer.
            let _ = out.stream.shutdown(std::net::Shutdown::Write);
            out.deadline = Instant::now() + time.min(Duration::from_secs(1));
            let _ = io::copy(&mut out.take(2 * MAX_BODY as u64), &mut io::sink());
            return;
        }
    }
}

/// Reads one request and makes its response, and says if the connection then closes.
fn exchange(shared: &Shared, conn: &mut BufReader<Conn>) -> Result<(Response, bool), Fail> {
    let head = read_head(conn)?;
    let length = body_length(&head)?;
    // Before the body: an unknown caller does not get 4 MiB of memory.
    if let Err(refused) = check(shared, &head) {
        return Ok((refused, true));
    }
    if head
        .get("expect")
        .is_some_and(|e| e.eq_ignore_ascii_case("100-continue"))
    {
        conn.get_mut().write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    let mut body = Vec::new();
    conn.take(length as u64).read_to_end(&mut body)?;
    if body.len() < length {
        return Err(Fail::Gone);
    }
    let close = head.http_10
        || head
            .get("connection")
            .is_some_and(|c| c.eq_ignore_ascii_case("close"));
    Ok((shared.respond(&head, body), close))
}

/// `serve --transport http`: binds, says where on `stderr`, and serves until the process ends.
pub(super) fn serve_http(
    graph: &Path,
    opts: HttpOptions,
    stderr: super::Out<'_>,
) -> Result<(), super::Error> {
    let (host, path) = (opts.host.clone(), opts.path.clone());
    let keyed = opts.api_key.is_some();
    let server = Server::bind(graph, opts)
        .map_err(|e| super::Error::Msg(format!("serve: cannot listen on {host}: {e}")))?;
    let addr = server.addr();
    let shown = if host.contains(':') {
        format!("[{}]", host.trim_matches(['[', ']']))
    } else {
        host
    };
    let auth = if keyed {
        "api-key required"
    } else {
        "no auth (set --api-key to require one)"
    };
    // Best effort: a closed stderr must not stop the server.
    let _ = writeln!(
        stderr,
        "graphify MCP server (streamable-http) on http://{shown}:{}{path} - {auth}",
        addr.port()
    );
    if !keyed && !addr.ip().is_loopback() {
        let _ = writeln!(
            stderr,
            "WARNING: binding {shown} with no api-key exposes the graph unauthenticated on the \
             network. Set --api-key (or GRAPHIFY_API_KEY)."
        );
    }
    let _ = stderr.flush();
    server.run();
    Ok(())
}

/// The project directory a graph.json serves: the one that holds its output directory, else its
/// own. The root marker is not read: a committed one could name any directory.
pub(super) fn served_root(graph: &Path, out: Option<&std::ffi::OsStr>) -> PathBuf {
    let dir = graph.parent().unwrap_or(graph);
    let out = out
        .map(Path::new)
        .filter(|o| !o.as_os_str().is_empty() && o.is_relative())
        .unwrap_or(Path::new("graphify-out"));
    if dir.ends_with(out) {
        let mut root = dir;
        for _ in out.components() {
            root = root.parent().unwrap_or(root);
        }
        return root.to_path_buf();
    }
    dir.to_path_buf()
}

#[cfg(test)]
#[path = "tests/serve_http.rs"]
mod tests;
