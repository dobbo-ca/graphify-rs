//! Upstream 0.9.126 `push_to_neo4j` and `push_to_falkordb` (`exporters/graphdb.py`), by hand:
//! Bolt 4.4 over TLS (`+s`, `+ssc`) or plain TCP, and RESP over plain TCP. Without TLS only
//! loopback is accepted (D-474).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gostd::json::Value;
use gostd::strings::to_upper;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};

use super::cypher::{Row, arc, capitalize, identifier, py_str, read_graph, text};
use super::export::Error;
use crate::detect::go_lossy;

/// The parameters of one query, in the order they are sent.
type Params = Vec<(&'static str, Value)>;

/// A connected database. The outer error ends the push, the inner one is the server refusing
/// the query.
trait Sink {
    fn query(&mut self, query: &str, params: &Params) -> io::Result<Result<(), String>>;
}

/// Where `--push` connects.
struct Target {
    /// The name or address as written, without port and brackets.
    host: String,
    addrs: Vec<SocketAddr>,
    tls: Tls,
    /// Credentials written in the URI.
    user: Option<String>,
    password: Option<String>,
}

/// The end of the URI scheme, as the Neo4j drivers define it.
#[derive(Clone, Copy, PartialEq)]
enum Tls {
    None,
    /// `+s`: the certificate chain and the host name are verified.
    Verified,
    /// `+ssc`: any certificate is accepted.
    AnyCertificate,
}

/// Reads a `[scheme://][user[:password]@]host[:port]` URI. Errors name the host only, never the
/// credentials: a scheme, host or port that is not one may be a piece of a password.
fn target(uri: &str, schemes: &[&str], port: u16) -> Result<Target, String> {
    let (scheme, rest) = uri.split_once("://").unwrap_or(("", uri));
    if !schemes.contains(&scheme) {
        return Err(format!(
            "--push: unsupported URI scheme (want {})",
            schemes
                .iter()
                .filter(|s| !s.is_empty())
                .map(|s| format!("{s}://"))
                .collect::<Vec<_>>()
                .join(" or ")
        ));
    }
    let (auth, host) = match rest.rsplit_once('@') {
        Some((a, h)) => (Some(a), h),
        None => (None, rest),
    };
    let host = host.split(['/', '?']).next().unwrap_or_default();
    let (host, port) = match host.rsplit_once(':') {
        Some((h, p)) if h.ends_with(']') || !h.contains(':') => (
            h,
            p.parse().map_err(|_| "--push: invalid port".to_string())?,
        ),
        _ => (host, port),
    };
    let host = match host.trim_start_matches('[').trim_end_matches(']') {
        "" => "localhost",
        h => h,
    };
    // Only an IPv6 address, before its `%zone`, has colons: else an `@` may be mistyped as `:`.
    let address = host.split('%').next().unwrap_or_default();
    if host.contains(':') && address.parse::<Ipv6Addr>().is_err() {
        return Err("--push: invalid host".to_string());
    }
    let tls = match scheme.split_once('+') {
        Some((_, "s")) => Tls::Verified,
        Some(_) => Tls::AnyCertificate,
        None => Tls::None,
    };
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("--push: {host}: {e}"))?
        .collect();
    if addrs.is_empty() || (tls == Tls::None && !addrs.iter().all(|a| a.ip().is_loopback())) {
        return Err(format!(
            "--push: {host} is not a loopback address. The connection is not encrypted, so only \
             this machine is accepted: use bolt+s:// or neo4j+s:// (Neo4j), forward the port over \
             SSH, or load cypher.txt with your database's own client"
        ));
    }
    let (user, password) = match auth.map(|a| a.split_once(':').unwrap_or((a, ""))) {
        Some((u, p)) => (
            Some(u.to_string()).filter(|s| !s.is_empty()),
            Some(p.to_string()).filter(|s| !s.is_empty()),
        ),
        None => (None, None),
    };
    Ok(Target {
        host: host.to_string(),
        addrs,
        tls,
        user,
        password,
    })
}

fn connect(addrs: &[SocketAddr]) -> io::Result<TcpStream> {
    let s = TcpStream::connect(addrs)?;
    s.set_read_timeout(Some(Duration::from_secs(300)))?;
    s.set_write_timeout(Some(Duration::from_secs(300)))?;
    Ok(s)
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

// --- TLS ---

/// `+ssc`: accepts any certificate, but still checks that the server holds its key.
#[derive(Debug)]
struct AnyCertificate(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// The certificates of the PEM file `SSL_CERT_FILE` when it is set, as OpenSSL (so upstream)
/// reads it, else the Mozilla roots.
fn roots() -> io::Result<RootCertStore> {
    let Some(file) = std::env::var_os("SSL_CERT_FILE").filter(|f| !f.is_empty()) else {
        return Ok(RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        });
    };
    let fail = |e: String| bad(&format!("SSL_CERT_FILE {}: {e}", file.display()));
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_file_iter(&file).map_err(|e| fail(e.to_string()))? {
        let cert = cert.map_err(|e| fail(e.to_string()))?;
        roots.add(cert).map_err(|e| fail(e.to_string()))?;
    }
    if roots.is_empty() {
        return Err(fail("no certificate".to_string()));
    }
    Ok(roots)
}

trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

/// The connection to `t`. Over TLS the handshake, with its verification, is done on return.
fn open(t: &Target) -> io::Result<Box<dyn Stream>> {
    if t.tls == Tls::None {
        return Ok(Box::new(connect(&t.addrs)?));
    }
    let provider = Arc::new(rustls_graviola::default_provider());
    let config = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?;
    let config = if t.tls == Tls::Verified {
        config.with_root_certificates(roots()?)
    } else {
        config
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCertificate(provider)))
    }
    .with_no_client_auth();
    let name = ServerName::try_from(t.host.clone()).map_err(io::Error::other)?;
    let mut conn =
        rustls::ClientConnection::new(Arc::new(config), name).map_err(io::Error::other)?;
    let mut tcp = connect(&t.addrs)?;
    while conn.is_handshaking() {
        conn.complete_io(&mut tcp)?;
    }
    Ok(Box::new(rustls::StreamOwned::new(conn, tcp)))
}

// --- FalkorDB (RESP) ---

struct Falkor(BufReader<TcpStream>);

impl Falkor {
    fn command(&mut self, args: &[&str]) -> io::Result<Result<(), String>> {
        let mut out = format!("*{}\r\n", args.len());
        for a in args {
            out.push_str(&format!("${}\r\n{a}\r\n", a.len()));
        }
        self.0.get_mut().write_all(out.as_bytes())?;
        reply(&mut self.0, 0)
    }
}

/// Reads one RESP2 reply; an error anywhere inside it is the result.
fn reply(r: &mut impl BufRead, depth: u8) -> io::Result<Result<(), String>> {
    let mut line = Vec::new();
    // A status or error line is short: a peer that never ends one must not fill the memory.
    r.by_ref().take(1 << 16).read_until(b'\n', &mut line)?;
    let line = go_lossy(&line);
    let line = line
        .strip_suffix("\r\n")
        .ok_or_else(|| bad("connection closed by the server"))?;
    let (kind, body) = line.split_at_checked(1).ok_or_else(|| bad("empty reply"))?;
    let count = || body.parse::<i64>().map_err(|_| bad("not a Redis server"));
    Ok(match kind {
        "+" | ":" => Ok(()),
        "-" => Err(body.to_string()),
        "$" => {
            if let Ok(n) = u64::try_from(count()?) {
                io::copy(&mut r.take(n.saturating_add(2)), &mut io::sink())?;
            }
            Ok(())
        }
        "*" if depth < 32 => {
            let mut result = Ok(());
            for _ in 0..count()? {
                result = result.and(reply(r, depth + 1)?);
            }
            result
        }
        _ => return Err(bad("not a Redis server")),
    })
}

/// A Cypher literal for FalkorDB's `CYPHER name=value` prefix, as `falkordb-py` sends params.
fn literal(v: &Value) -> String {
    match v {
        Value::String(s) => {
            let mut q = "\"".to_string();
            for c in s.chars() {
                match c {
                    '\\' => q.push_str("\\\\"),
                    '"' => q.push_str("\\\""),
                    '\n' => q.push_str("\\n"),
                    '\r' => q.push_str("\\r"),
                    '\t' => q.push_str("\\t"),
                    c if c < ' ' => {}
                    c => q.push(c),
                }
            }
            q.push('"');
            q
        }
        Value::Bool(b) => b.to_string(),
        // `{:?}` of an f64 keeps the `.0`.
        Value::Number(n) => format!("{n:?}"),
        // The keys are identifiers: see `props`. `community` is the one integer.
        Value::Object(m) => {
            let m: Vec<String> = m
                .iter()
                .map(|(k, v)| match v {
                    Value::Number(n) if k == "community" => format!("{k}:{}", *n as i64),
                    v => format!("{k}:{}", literal(v)),
                })
                .collect();
            format!("{{{}}}", m.join(","))
        }
        _ => "null".to_string(),
    }
}

impl Sink for Falkor {
    fn query(&mut self, query: &str, params: &Params) -> io::Result<Result<(), String>> {
        let mut q = String::new();
        if !params.is_empty() {
            q.push_str("CYPHER ");
            for (k, v) in params {
                q.push_str(&format!("{k}={} ", literal(v)));
            }
        }
        q.push_str(query);
        self.command(&["GRAPH.QUERY", "graphify", &q])
    }
}

// --- Neo4j (Bolt 4.4, PackStream) ---

/// The size header of a PackStream string (`0x80`, `0xD0`) or map (`0xA0`, `0xD8`).
fn pack_len(out: &mut Vec<u8>, tiny: u8, wide: u8, n: usize) {
    if n < 16 {
        out.push(tiny + n as u8);
    } else if let Ok(n) = u8::try_from(n) {
        out.extend([wide, n]);
    } else if let Ok(n) = u16::try_from(n) {
        out.push(wide + 1);
        out.extend(n.to_be_bytes());
    } else {
        out.push(wide + 2);
        out.extend((n as u32).to_be_bytes());
    }
}

fn pack_str(out: &mut Vec<u8>, s: &str) {
    pack_len(out, 0x80, 0xD0, s.len());
    out.extend(s.as_bytes());
}

fn pack_map(out: &mut Vec<u8>, entries: &[(&str, &Value)]) {
    pack_len(out, 0xA0, 0xD8, entries.len());
    for (k, v) in entries {
        pack_str(out, k);
        match v {
            Value::String(s) => pack_str(out, s),
            Value::Bool(b) => out.push(if *b { 0xC3 } else { 0xC2 }),
            Value::Number(n) if *k == "community" => {
                out.push(0xCB);
                out.extend((*n as i64).to_be_bytes());
            }
            Value::Number(n) => {
                out.push(0xC1);
                out.extend(n.to_be_bytes());
            }
            Value::Object(m) => {
                let m: Vec<_> = m.iter().map(|(k, v)| (k.as_str(), v)).collect();
                pack_map(out, &m);
            }
            _ => out.push(0xC0),
        }
    }
}

struct Bolt(Box<dyn Stream>);

impl Bolt {
    fn connect(t: &Target, user: &str, password: &str) -> io::Result<Self> {
        let mut s = open(t)?;
        // Magic, then four proposals: 4.4 down to 4.2, and three empty ones.
        s.write_all(&[0x60, 0x60, 0xB0, 0x17, 0, 2, 4, 4])?;
        s.write_all(&[0; 12])?;
        let mut version = [0; 4];
        s.read_exact(&mut version)?;
        if version[3] != 4 {
            return Err(bad("the server does not speak Bolt 4.4"));
        }
        let mut b = Bolt(s);
        let auth = [
            ("user_agent", "graphify"),
            ("scheme", "basic"),
            ("principal", user),
            ("credentials", password),
        ]
        .map(|(k, v)| (k, Value::String(v.to_string())));
        let mut hello = vec![0xB1, 0x01];
        pack_map(
            &mut hello,
            &auth.iter().map(|(k, v)| (*k, v)).collect::<Vec<_>>(),
        );
        b.send(&hello)?;
        b.answer()?.map_err(|e| bad(&e))?;
        Ok(b)
    }

    /// Writes one message as chunks, ended by an empty one.
    fn send(&mut self, msg: &[u8]) -> io::Result<()> {
        let mut out = Vec::with_capacity(msg.len() + 8);
        for chunk in msg.chunks(0xFFFF) {
            out.extend((chunk.len() as u16).to_be_bytes());
            out.extend(chunk);
        }
        out.extend([0, 0]);
        self.0.write_all(&out)
    }

    fn receive(&mut self) -> io::Result<Vec<u8>> {
        let mut msg = Vec::new();
        loop {
            let mut len = [0; 2];
            self.0.read_exact(&mut len)?;
            let len = usize::from(u16::from_be_bytes(len));
            if len == 0 {
                // An empty chunk before any data is a keep-alive.
                if msg.is_empty() {
                    continue;
                }
                return Ok(msg);
            }
            if msg.len() + len > 1 << 24 {
                return Err(bad("reply too large"));
            }
            let at = msg.len();
            msg.resize(at + len, 0);
            self.0.read_exact(&mut msg[at..])?;
        }
    }

    /// The summary of the last request, past any records.
    fn answer(&mut self) -> io::Result<Result<(), String>> {
        loop {
            let msg = self.receive()?;
            match msg.get(1) {
                Some(0x70) => return Ok(Ok(())),
                Some(0x71) => {}
                Some(0x7F) => return Ok(Err(failure(&msg[2..]))),
                _ => return Err(bad("unexpected Bolt message")),
            }
        }
    }
}

/// The `code` and `message` of a `FAILURE`: a small map of strings.
fn failure(msg: &[u8]) -> String {
    // Past the map header.
    let mut b = msg.get(1..).unwrap_or_default();
    let mut next = || -> Option<String> {
        let (&m, rest) = b.split_first()?;
        let (n, rest) = match m {
            0x80..=0x8F => (usize::from(m - 0x80), rest),
            0xD0 => (usize::from(*rest.first()?), rest.get(1..)?),
            0xD1 => (
                usize::from(u16::from_be_bytes(rest.get(..2)?.try_into().ok()?)),
                rest.get(2..)?,
            ),
            _ => return None,
        };
        let s = go_lossy(rest.get(..n)?);
        b = rest.get(n..)?;
        Some(s)
    };
    let mut out = Vec::new();
    while let (Some(_), Some(v)) = (next(), next()) {
        out.push(v);
    }
    out.join(": ")
}

impl Sink for Bolt {
    fn query(&mut self, query: &str, params: &Params) -> io::Result<Result<(), String>> {
        let mut run = vec![0xB3, 0x10];
        pack_str(&mut run, query);
        pack_map(
            &mut run,
            &params.iter().map(|(k, v)| (*k, v)).collect::<Vec<_>>(),
        );
        run.push(0xA0);
        self.send(&run)?;
        let mut result = self.answer()?;
        if result.is_ok() {
            // PULL {n: -1}
            self.send(&[0xB1, 0x3F, 0xA1, 0x81, b'n', 0xFF])?;
            result = self.answer()?;
        }
        if result.is_err() {
            // RESET: the server ignores everything after a failure until then.
            self.send(&[0xB0, 0x0F])?;
            self.answer()?.map_err(|e| bad(&e))?;
        }
        Ok(result)
    }
}

// --- The graph ---

/// The scalar attributes of a node or link but `skip` and `_`-prefixed ones. A name that is not
/// a Cypher identifier is left out: FalkorDB takes the map as text.
fn props(row: &Row, skip: &[&str]) -> BTreeMap<String, Value> {
    row.iter()
        .filter(|(k, v)| {
            !skip.contains(&k.as_str())
                && !k.is_empty()
                && identifier(k, "") == **k
                && matches!(v, Value::String(_) | Value::Number(_) | Value::Bool(_))
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// Upstream `_safe_label`.
fn node_label(n: &Row) -> String {
    let t = text(n, "file_type").unwrap_or_default();
    identifier(&capitalize(&t), "Entity")
}

/// Upstream `_safe_rel`.
fn relation(e: &Row) -> String {
    let r = text(e, "relation").unwrap_or_default();
    let r: String = to_upper(&r)
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if r.starts_with(|c: char| c.is_ascii_alphabetic()) {
        r
    } else {
        "RELATED_TO".to_string()
    }
}

fn send(db: &mut dyn Sink, query: &str, params: &Params) -> io::Result<()> {
    db.query(query, params)?.map_err(io::Error::other)
}

/// Upserts every node, then every link; returns how many of each were sent.
fn push(
    db: &mut dyn Sink,
    nodes: &[Row],
    links: &[Row],
    if_not_exists: &str,
) -> io::Result<(usize, usize)> {
    // Without an index on (label, id) every MERGE scans the label. It may exist already.
    for label in nodes.iter().map(node_label).collect::<BTreeSet<_>>() {
        let q = format!("CREATE INDEX {if_not_exists}FOR (n:{label}) ON (n.id)");
        let _ = db.query(&q, &Vec::new())?;
    }
    for n in nodes {
        let id = Value::String(n.get("id").map(py_str).unwrap_or_default());
        let mut p = props(n, &[]);
        p.insert("id".to_string(), id.clone());
        let q = format!("MERGE (n:{} {{id: $id}}) SET n += $props", node_label(n));
        send(db, &q, &vec![("id", id), ("props", Value::Object(p))])?;
    }
    for e in links {
        let (src, tgt) = arc(e);
        let q = format!(
            "MATCH (a {{id: $src}}), (b {{id: $tgt}}) MERGE (a)-[r:{}]->(b) SET r += $props",
            relation(e)
        );
        let p = props(e, &["source", "target"]);
        let params = vec![
            ("src", Value::String(src)),
            ("tgt", Value::String(tgt)),
            ("props", Value::Object(p)),
        ];
        send(db, &q, &params)?;
    }
    Ok((nodes.len(), links.len()))
}

/// The server words part of the error: its control characters must not reach the terminal, nor
/// the password if it repeats it.
fn failed(server: &str, e: io::Error, password: Option<&str>) -> Error {
    // Without control characters first: one inside a repeated password would hide it.
    let printable = |s: &str| s.replace(char::is_control, "");
    let mut e = printable(&e.to_string());
    if let Some(p) = password.map(printable).filter(|p| !p.is_empty()) {
        e = e.replace(&p, "***");
    }
    Error::Other(format!("push to {server}: {e}"))
}

const NEO4J_SCHEMES: [&str; 6] = [
    "bolt",
    "bolt+s",
    "bolt+ssc",
    "neo4j",
    "neo4j+s",
    "neo4j+ssc",
];

/// `export neo4j --push URI`.
pub fn push_to_neo4j(
    json_path: &Path,
    uri: &str,
    user: Option<&str>,
    password: Option<&str>,
) -> Result<(usize, usize), Error> {
    let t = target(uri, &NEO4J_SCHEMES, 7687).map_err(Error::Other)?;
    let user = t.user.as_deref().or(user).unwrap_or("neo4j");
    let password = t
        .password
        .as_deref()
        .or(password)
        .ok_or_else(|| Error::Other("--password required for --push".to_string()))?;
    let (_, nodes, links) = read_graph(json_path)?;
    Bolt::connect(&t, user, password)
        .and_then(|mut db| push(&mut db, &nodes, &links, "IF NOT EXISTS "))
        .map_err(|e| failed("Neo4j", e, Some(password)))
}

/// `export falkordb --push URI`: into the graph named `graphify`. Credentials are optional.
pub fn push_to_falkordb(
    json_path: &Path,
    uri: &str,
    user: Option<&str>,
    password: Option<&str>,
) -> Result<(usize, usize), Error> {
    let t = target(uri, &["", "falkordb", "redis"], 6379).map_err(Error::Other)?;
    let user = t.user.as_deref().or(user);
    let password = t.password.as_deref().or(password);
    let (_, nodes, links) = read_graph(json_path)?;
    let run = || -> io::Result<(usize, usize)> {
        let mut db = Falkor(BufReader::new(connect(&t.addrs)?));
        if let Some(p) = password {
            let auth: Vec<&str> = ["AUTH"].into_iter().chain(user).chain([p]).collect();
            db.command(&auth)?.map_err(io::Error::other)?;
        }
        push(&mut db, &nodes, &links, "")
    };
    run().map_err(|e| failed("FalkorDB", e, password))
}
