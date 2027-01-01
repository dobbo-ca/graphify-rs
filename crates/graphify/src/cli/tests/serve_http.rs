//! `serve --transport http` (#1024) over a real loopback socket. Cases follow upstream
//! `tests/test_serve_http.py`, plus the limits of this server.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use super::{HttpOptions, Server, parse_http_args};
use crate::testutil::TempDir;

const INIT: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#;
const LIST: &str = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#;
const NOTIFY: &str = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;

fn graph(nodes: usize) -> String {
    let nodes: Vec<String> = (0..nodes)
        .map(|i| format!(r#"{{"id":"n{i}","label":"N{i}","community":0}}"#))
        .collect();
    format!(
        r#"{{"directed":true,"nodes":[{}],"links":[]}}"#,
        nodes.join(",")
    )
}

/// A served project of two nodes, with `sub` (three nodes) inside it.
struct Fixture {
    dir: TempDir,
    addr: SocketAddr,
}

fn start(tweak: impl FnOnce(&mut HttpOptions)) -> Fixture {
    let dir = TempDir::new();
    let launch = dir.write("root/graphify-out/graph.json", graph(2).as_bytes());
    dir.write("root/sub/graphify-out/graph.json", graph(3).as_bytes());
    dir.write("other/graphify-out/graph.json", graph(4).as_bytes());
    let mut opts = HttpOptions {
        port: 0,
        json_response: true,
        ..HttpOptions::default()
    };
    tweak(&mut opts);
    let server = Server::bind(&launch, opts).expect("bind");
    let addr = server.addr();
    std::thread::spawn(move || server.run());
    Fixture { dir, addr }
}

fn connect(addr: SocketAddr) -> TcpStream {
    let s = TcpStream::connect(addr).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s
}

/// Sends `raw` as it is and reads until the server closes.
fn raw(addr: SocketAddr, raw: &[u8]) -> String {
    let mut s = connect(addr);
    // The server may answer and close before it reads everything.
    let _ = s.write_all(raw);
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    crate::detect::go_lossy(&out)
}

fn request(addr: SocketAddr, method: &str, path: &str, headers: &[&str], body: &str) -> String {
    let mut req = format!("{method} {path} HTTP/1.1\r\n");
    if !headers.iter().any(|h| h.starts_with("Host:")) {
        req += &format!("Host: {addr}\r\n");
    }
    for h in headers {
        req += h;
        req += "\r\n";
    }
    req += &format!(
        "Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    raw(addr, req.as_bytes())
}

const TYPES: [&str; 2] = [
    "Content-Type: application/json",
    "Accept: application/json, text/event-stream",
];

fn post(addr: SocketAddr, extra: &[&str], body: &str) -> String {
    let headers: Vec<&str> = TYPES.iter().copied().chain(extra.iter().copied()).collect();
    request(addr, "POST", "/mcp", &headers, body)
}

fn status(resp: &str) -> u16 {
    resp.split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("no status: {resp:?}"))
}

fn session(resp: &str) -> String {
    resp.lines()
        .find_map(|l| l.strip_prefix("mcp-session-id: "))
        .unwrap_or_else(|| panic!("no session: {resp}"))
        .to_string()
}

fn body(resp: &str) -> &str {
    resp.split_once("\r\n\r\n").map_or("", |(_, b)| b)
}

fn stats(addr: SocketAddr, sid: &str, project: Option<&Path>) -> String {
    let args = project.map_or_else(String::new, |p| {
        format!(r#""project_path":"{}""#, p.display())
    });
    let call = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"graph_stats","arguments":{{{args}}}}}}}"#
    );
    let resp = post(addr, &[&format!("mcp-session-id: {sid}")], &call);
    assert_eq!(status(&resp), 200, "{resp}");
    body(&resp).to_string()
}

#[test]
fn initialize_then_tools_list() {
    let f = start(|_| {});
    let init = post(f.addr, &[], INIT);
    assert_eq!(status(&init), 200, "{init}");
    assert!(init.contains("Content-Type: application/json"), "{init}");
    assert!(
        body(&init).contains(r#""protocolVersion":"2025-03-26""#),
        "{init}"
    );
    let sid = format!("mcp-session-id: {}", session(&init));
    let n = post(f.addr, &[&sid], NOTIFY);
    assert_eq!((status(&n), body(&n)), (202, ""), "{n}");
    let list = post(f.addr, &[&sid], LIST);
    assert_eq!(status(&list), 200, "{list}");
    assert!(body(&list).contains(r#""query_graph""#), "{list}");
}

#[test]
fn sse_is_the_default_response() {
    let f = start(|o| o.json_response = false);
    let init = post(f.addr, &[], INIT);
    assert!(init.contains("Content-Type: text/event-stream"), "{init}");
    assert!(body(&init).starts_with("event: message\ndata: {"), "{init}");
    assert!(body(&init).ends_with("}\n\n"), "{init}");
}

#[test]
fn one_connection_serves_two_requests() {
    let f = start(|o| o.stateless = true);
    let one = |close: &str| {
        format!(
            "POST /mcp HTTP/1.1\r\nHost: {}\r\n{}\r\n{}\r\n{close}Content-Length: {}\r\n\r\n{LIST}",
            f.addr,
            TYPES[0],
            TYPES[1],
            LIST.len()
        )
    };
    let out = raw(f.addr, (one("") + &one("Connection: close\r\n")).as_bytes());
    assert_eq!(out.matches("HTTP/1.1 200").count(), 2, "{out}");
}

#[test]
fn stateful_session_rules() {
    let f = start(|_| {});
    assert_eq!(status(&post(f.addr, &[], LIST)), 400);
    assert_eq!(status(&post(f.addr, &["mcp-session-id: nope"], LIST)), 404);
    let sid = format!("mcp-session-id: {}", session(&post(f.addr, &[], INIT)));
    let del = request(f.addr, "DELETE", "/mcp", &[&sid], "");
    assert_eq!(status(&del), 200, "{del}");
    assert_eq!(status(&post(f.addr, &[&sid], LIST)), 404);
}

#[test]
fn stateless_mode_has_no_session() {
    let f = start(|o| o.stateless = true);
    let init = post(f.addr, &[], INIT);
    assert_eq!(status(&init), 200);
    assert!(!init.contains("mcp-session-id"), "{init}");
    assert_eq!(status(&post(f.addr, &[], LIST)), 200);
    assert_eq!(status(&request(f.addr, "DELETE", "/mcp", &[], "")), 405);
}

#[test]
fn idle_sessions_expire_and_the_cap_drops_the_oldest() {
    let f = start(|o| o.session_timeout = Some(Duration::from_millis(100)));
    let sid = format!("mcp-session-id: {}", session(&post(f.addr, &[], INIT)));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(status(&post(f.addr, &[&sid], LIST)), 404);

    let f = start(|o| o.max_sessions = 2);
    let ids: Vec<String> = (0..3)
        .map(|_| format!("mcp-session-id: {}", session(&post(f.addr, &[], INIT))))
        .collect();
    assert_ne!(ids[0], ids[1]);
    assert_eq!(status(&post(f.addr, &[&ids[0]], LIST)), 404);
    assert_eq!(status(&post(f.addr, &[&ids[2]], LIST)), 200);
}

#[test]
fn api_key() {
    let f = start(|o| o.api_key = Some("s3cret".to_string()));
    for (headers, want) in [
        (&[] as &[&str], 401),
        (&["Authorization: Bearer nope"], 401),
        (&["Authorization: Bearer s3cre"], 401),
        (&["Authorization: Bearer s3cretx"], 401),
        (&["X-API-Key: "], 401),
        (&["Authorization: Bearer s3cret"], 200),
        (&["Authorization: bearer s3cret"], 200),
        (&["X-API-Key: s3cret"], 200),
    ] {
        assert_eq!(status(&post(f.addr, headers, INIT)), want, "{headers:?}");
    }
    // The key is asked for before the path is looked at.
    assert_eq!(status(&request(f.addr, "POST", "/nope", &TYPES, INIT)), 401);
}

#[test]
fn foreign_host_and_any_origin_are_refused() {
    let f = start(|_| {});
    let port = f.addr.port();
    assert_eq!(status(&post(f.addr, &["Host: evil.example"], INIT)), 421);
    assert_eq!(
        status(&post(f.addr, &["Host: 127.0.0.1.evil.example"], INIT)),
        421
    );
    let local = format!("Host: localhost:{port}");
    assert_eq!(status(&post(f.addr, &[&local], INIT)), 200);
    for origin in [
        "Origin: http://evil.example",
        "Origin: null",
        "Origin: http://localhost",
    ] {
        assert_eq!(status(&post(f.addr, &[origin], INIT)), 403, "{origin}");
    }
    let no_host = format!(
        "POST /mcp HTTP/1.1\r\n{}\r\n{}\r\nContent-Length: {}\r\n\r\n{INIT}",
        TYPES[0],
        TYPES[1],
        INIT.len()
    );
    assert_eq!(status(&raw(f.addr, no_host.as_bytes())), 421);
}

#[test]
fn wildcard_bind_takes_any_host_but_no_origin() {
    let f = start(|o| o.host = "0.0.0.0".to_string());
    let addr = SocketAddr::from(([127, 0, 0, 1], f.addr.port()));
    assert_eq!(status(&post(addr, &["Host: team.example"], INIT)), 200);
    assert_eq!(
        status(&post(addr, &["Origin: http://evil.example"], INIT)),
        403
    );
}

#[test]
fn path_method_and_media_types() {
    let f = start(|o| o.path = "/graph".to_string());
    let a = f.addr;
    assert_eq!(status(&post(a, &[], INIT)), 404);
    assert_eq!(status(&request(a, "POST", "/graph?x=1", &TYPES, INIT)), 200);
    let get = request(a, "GET", "/graph", &["Accept: text/event-stream"], "");
    assert_eq!(status(&get), 405);
    assert!(get.contains("Allow: POST, DELETE"), "{get}");
    assert_eq!(status(&request(a, "PUT", "/graph", &TYPES, INIT)), 405);
    let text = ["Content-Type: text/plain", TYPES[1]];
    assert_eq!(status(&request(a, "POST", "/graph", &text, INIT)), 400);
    let html = [TYPES[0], "Accept: text/html"];
    assert_eq!(status(&request(a, "POST", "/graph", &html, INIT)), 406);
    let old = [TYPES[0], TYPES[1], "mcp-protocol-version: 1999-01-01"];
    assert_eq!(status(&request(a, "POST", "/graph", &old, INIT)), 400);
}

#[test]
fn bad_json_rpc_is_400_and_the_server_goes_on() {
    let f = start(|o| o.stateless = true);
    let deep = "[".repeat(200_000);
    for bad in [
        "",
        "{",
        "[]",
        "42",
        "{}",
        r#"{"method":7,"id":1}"#,
        "\u{0}",
        &deep,
    ] {
        let resp = post(f.addr, &[], bad);
        assert_eq!(
            status(&resp),
            400,
            "{:?}: {resp}",
            &bad[..bad.len().min(20)]
        );
    }
    // A response of the client is accepted and dropped.
    let reply = r#"{"jsonrpc":"2.0","id":9,"result":{}}"#;
    assert_eq!(status(&post(f.addr, &[], reply)), 202);
    assert_eq!(status(&post(f.addr, &[], LIST)), 200);
}

#[test]
fn bad_framing_is_refused() {
    let f = start(|o| o.stateless = true);
    let long = "a".repeat(9000);
    let many: String = (0..101).map(|i| format!("x-{i}: 1\r\n")).collect();
    let big: String = (0..8)
        .map(|i| format!("x-{i}: {}\r\n", "a".repeat(5000)))
        .collect();
    let post = |head: &str| format!("POST /mcp HTTP/1.1\r\nHost: {}\r\n{head}\r\n", f.addr);
    let cases = [
        (post("Content-Length: 2\r\nContent-Length: 2\r\n"), 400),
        (post("Content-Length: 2\r\nContent-Length: 30\r\n"), 400),
        (post("Content-Length: +2\r\n"), 400),
        (post("Content-Length: 2, 2\r\n"), 400),
        (post("Content-Length: -1\r\n"), 400),
        (post("Content-Length : 2\r\n"), 400),
        (post("Content-Length: 99999999999999999999999\r\n"), 413),
        (post("Content-Length: 4194305\r\n"), 413),
        (post("Transfer-Encoding: gzip\r\n"), 501),
        (post("Transfer-Encoding: gzip, chunked\r\n"), 501),
        (
            post("Transfer-Encoding: chunked\r\nContent-Length: 2\r\n"),
            400,
        ),
        (
            post("Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n"),
            400,
        ),
        (post("Host: second\r\n"), 400),
        (post("X: a\r\n folded\r\n"), 400),
        (post("X: a\rb\r\n"), 400),
        (post(""), 411),
        (format!("POST /{long} HTTP/1.1\r\n\r\n"), 414),
        (post(&format!("x: {long}\r\n")), 431),
        (post(&many), 431),
        (post(&big), 431),
        ("POST /mcp HTTP/2.0\r\n\r\n".to_string(), 505),
        ("POST  /mcp HTTP/1.1\r\n\r\n".to_string(), 400),
        ("POST /mcp HTTP/1.1\nHost: x\n\n".to_string(), 400),
        ("\u{16}\u{3}\u{1}\r\n\r\n".to_string(), 400),
    ];
    for (req, want) in cases {
        let resp = raw(f.addr, req.as_bytes());
        assert_eq!(
            status(&resp),
            want,
            "{:?}: {resp}",
            &req[..req.len().min(120)]
        );
    }
    // A second request hidden behind a refused one is never run.
    let smuggle =
        post("Transfer-Encoding: chunked\r\nContent-Length: 5\r\n") + "0\r\n\r\n" + &post("");
    let out = raw(f.addr, smuggle.as_bytes());
    assert_eq!(out.matches("HTTP/1.1 ").count(), 1, "{out}");
    assert_eq!(status(&self::post(f.addr, &[], LIST)), 200);
}

#[test]
fn slow_and_idle_connections_are_closed() {
    let f = start(|o| {
        o.head_timeout = Duration::from_millis(200);
        o.io_timeout = Duration::from_millis(200);
    });
    // Idle: closed with no answer.
    assert_eq!(raw(f.addr, b""), "");
    // Half a request.
    assert_eq!(status(&raw(f.addr, b"POST /mcp HTTP/1.1\r\nHo")), 408);
    // One byte at a time does not extend the time of the request.
    let mut s = connect(f.addr);
    let started = std::time::Instant::now();
    while s.write_all(b"a").is_ok() && started.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn connections_over_the_cap_get_503() {
    let f = start(|o| {
        o.max_connections = 1;
        o.stateless = true;
    });
    let held = connect(f.addr);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(status(&raw(f.addr, b"")), 503);
    drop(held);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(status(&post(f.addr, &[], LIST)), 200);
}

#[test]
fn project_path_stays_under_the_served_root() {
    let f = start(|_| {});
    let sid = session(&post(f.addr, &[], INIT));
    let root = f.dir.path().join("root");
    assert!(stats(f.addr, &sid, None).contains("Nodes: 2"));
    assert!(stats(f.addr, &sid, Some(&root)).contains("Nodes: 2"));
    assert!(stats(f.addr, &sid, Some(&root.join("sub"))).contains("Nodes: 3"));
    let refused = "outside the served root";
    for p in [
        f.dir.path().join("other"),
        root.join("../other"),
        root.join("nope"),
    ] {
        let out = stats(f.addr, &sid, Some(&p));
        assert!(out.contains(refused), "{}: {out}", p.display());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let other = f.dir.path().join("other");
        symlink(&other, root.join("link")).unwrap();
        assert!(stats(f.addr, &sid, Some(&root.join("link"))).contains(refused));
        std::fs::create_dir(root.join("out_link")).unwrap();
        symlink(
            other.join("graphify-out"),
            root.join("out_link/graphify-out"),
        )
        .unwrap();
        assert!(stats(f.addr, &sid, Some(&root.join("out_link"))).contains(refused));
    }
    // The default graph still answers.
    assert!(stats(f.addr, &sid, None).contains("Nodes: 2"));
}

#[test]
fn flags() {
    let parse = |args: &[&str], env: Option<&str>| {
        parse_http_args(
            &args.iter().map(OsString::from).collect::<Vec<_>>(),
            env.map(OsString::from),
        )
    };
    let (http, rest) = parse(&["g.json"], None).unwrap();
    assert!(http.is_none(), "stdio is the default");
    assert_eq!(rest, ["g.json"]);

    let (http, rest) = parse(
        &["--transport", "http", "--graph", "g.json"],
        Some("from-env"),
    )
    .unwrap();
    let o = http.unwrap();
    assert_eq!(
        (o.host.as_str(), o.port, o.path.as_str()),
        ("127.0.0.1", 8080, "/mcp")
    );
    assert_eq!(o.session_timeout, Some(Duration::from_secs(3600)));
    assert_eq!(o.api_key.as_deref(), Some("from-env"));
    assert_eq!(rest, ["--graph", "g.json"]);

    let (http, _) = parse(
        &[
            "--transport=http",
            "--host=0.0.0.0",
            "--port=9000",
            "--api-key",
            "k",
            "--path",
            "/g",
            "--json-response",
            "--stateless",
            "--session-timeout",
            "0",
        ],
        Some("from-env"),
    )
    .unwrap();
    let o = http.unwrap();
    assert_eq!(
        (
            o.host.as_str(),
            o.port,
            o.path.as_str(),
            o.api_key.as_deref()
        ),
        ("0.0.0.0", 9000, "/g", Some("k"))
    );
    assert!(o.json_response && o.stateless && o.session_timeout.is_none());

    // A blank key is an error, never a server with no key.
    for (args, env) in [
        (&["--transport", "http", "--api-key", "  "] as &[&str], None),
        (&["--transport", "http", "--api-key="], Some("from-env")),
        (&["--transport", "http"], Some("")),
    ] {
        assert!(parse(args, env).is_err(), "{args:?} {env:?}");
    }
    // stdio does not read the variable.
    assert!(parse(&[], Some("")).is_ok());
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let bad = || OsString::from_vec(vec![b'k', 0xff]);
        let http = [OsString::from("--transport"), "http".into()];
        assert!(parse_http_args(&http, Some(bad())).is_err());
        let flag = [&http[..], &["--api-key".into(), bad()]].concat();
        assert!(parse_http_args(&flag, None).is_err());
        let mut inline = OsString::from("--api-key=").into_vec();
        inline.push(0xff);
        let inline = [&http[..], &[OsString::from_vec(inline)]].concat();
        assert!(parse_http_args(&inline, None).is_err());
    }
    // HTTP flags mean nothing over stdio.
    for flag in [
        "--port=9",
        "--api-key=k",
        "--stateless",
        "--host=0.0.0.0",
        "--json-response",
    ] {
        assert!(parse(&["g.json", flag], None).is_err(), "{flag}");
    }
    // A mistyped flag must not start a server without a key.
    assert!(parse(&["--transport", "http", "--apikey=x"], None).is_err());
    assert!(parse(&["--transport", "http", "--api-key"], None).is_err());
    assert!(parse(&["--transport", "http", "--port", "x"], None).is_err());
    assert!(parse(&["--transport", "sse"], None).is_err());
}

fn call(tool: &str, args: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"{tool}","arguments":{{{args}}}}}}}"#
    )
}

#[test]
fn pr_tools_take_no_repo() {
    let f = start(|o| o.stateless = true);
    for tool in ["list_prs", "get_pr_impact", "triage_prs"] {
        let out = post(f.addr, &[], &call(tool, r#""repo":"o/r","pr_number":1"#));
        assert!(
            out.contains("repo is not accepted over HTTP"),
            "{tool}: {out}"
        );
    }
}

#[test]
fn errors_name_no_path_of_the_host() {
    let f = start(|o| o.stateless = true);
    std::fs::create_dir(f.dir.path().join("root/bare")).unwrap();
    let bare = f.dir.path().join("root/bare");
    let args = format!(r#""project_path":"{}""#, bare.display());
    let out = post(f.addr, &[], &call("graph_stats", &args));
    assert!(out.contains("Error:"), "{out}");
    let host = f.dir.path().file_name().unwrap().to_str().unwrap();
    assert!(!out.contains(host), "{out}");
}

#[test]
fn a_slow_call_times_out_and_frees_its_connection() {
    let f = start(|o| {
        o.stateless = true;
        o.max_connections = 1;
        o.delay = Duration::from_millis(600);
        o.request_timeout = Duration::from_millis(200);
    });
    assert_eq!(status(&post(f.addr, &[], &call("graph_stats", ""))), 503);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(status(&post(f.addr, &[], LIST)), 200);
}

#[test]
fn a_call_over_its_work_time_is_an_error_not_a_partial_answer() {
    let f = start(|o| {
        o.stateless = true;
        o.work_timeout = Duration::ZERO;
    });
    let out = post(f.addr, &[], &call("query_graph", r#""question":"n1""#));
    assert!(out.contains("took longer than the server allows"), "{out}");
}

#[test]
fn a_call_whose_client_left_is_not_run() {
    let f = start(|o| {
        o.stateless = true;
        o.delay = Duration::from_millis(1000);
    });
    let body = call("graph_stats", "");
    let send = || {
        let mut s = connect(f.addr);
        let req = format!(
            "POST /mcp HTTP/1.1\r\nHost: {}\r\n{}\r\n{}\r\nContent-Length: {}\r\n\r\n{body}",
            f.addr,
            TYPES[0],
            TYPES[1],
            body.len()
        );
        s.write_all(req.as_bytes()).unwrap();
        s
    };
    let started = std::time::Instant::now();
    let first = send();
    std::thread::sleep(Duration::from_millis(50));
    drop(send());
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(status(&post(f.addr, &[], &body)), 200);
    // Two calls of 1 s, not three.
    assert!(started.elapsed() < Duration::from_millis(2600));
    drop(first);
}

#[test]
fn answers_with_no_graph_do_not_wait_for_a_tool_call() {
    let f = start(|o| o.delay = Duration::from_secs(3));
    let sid = format!("mcp-session-id: {}", session(&post(f.addr, &[], INIT)));
    let (addr, slow) = (f.addr, sid.clone());
    let busy = std::thread::spawn(move || post(addr, &[&slow], &call("graph_stats", "")));
    std::thread::sleep(Duration::from_millis(100));
    let started = std::time::Instant::now();
    assert_eq!(status(&post(f.addr, &[], INIT)), 200);
    for method in ["ping", "tools/list", "resources/list"] {
        let body = format!(r#"{{"jsonrpc":"2.0","id":5,"method":"{method}"}}"#);
        assert_eq!(status(&post(f.addr, &[&sid], &body)), 200, "{method}");
    }
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(status(&busy.join().unwrap()), 200);
}

#[test]
fn a_session_does_not_expire_while_its_call_runs() {
    let f = start(|o| {
        o.delay = Duration::from_millis(600);
        o.session_timeout = Some(Duration::from_millis(300));
    });
    let sid = format!("mcp-session-id: {}", session(&post(f.addr, &[], INIT)));
    let (addr, slow) = (f.addr, sid.clone());
    let busy = std::thread::spawn(move || post(addr, &[&slow], &call("graph_stats", "")));
    std::thread::sleep(Duration::from_millis(450));
    // Reaps the idle sessions.
    assert_eq!(status(&post(f.addr, &[], INIT)), 200);
    assert_eq!(status(&busy.join().unwrap()), 200);
    assert_eq!(status(&post(f.addr, &[&sid], LIST)), 200);
}

#[test]
fn bodies_are_bounded_before_they_are_decoded() {
    let f = start(|_| {});
    let sid = format!("mcp-session-id: {}", session(&post(f.addr, &[], INIT)));
    let many = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"ping","params":[{}0]}}"#,
        r#"{"":0},"#.repeat(20_000)
    );
    assert_eq!(status(&post(f.addr, &[&sid], &many)), 400);
    // Brackets inside a string are text.
    let text = call("get_node", &format!(r#""label":"{}""#, "[{,".repeat(9000)));
    assert_eq!(status(&post(f.addr, &[&sid], &text)), 200);
    // An unknown session is refused on the head alone; without one only a small body is read.
    let head = |extra: &str| {
        format!(
            "POST /mcp HTTP/1.1\r\nHost: {}\r\n{}\r\n{}\r\n{extra}Content-Length: 100000\r\n\r\n",
            f.addr, TYPES[0], TYPES[1]
        )
    };
    let unknown = head("mcp-session-id: nope\r\n");
    assert_eq!(status(&raw(f.addr, unknown.as_bytes())), 404);
    assert_eq!(status(&raw(f.addr, head("").as_bytes())), 413);

    let f = start(|o| {
        o.stateless = true;
        o.max_in_flight = 200;
    });
    let big = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"ping","x":"{}"}}"#,
        "a".repeat(300)
    );
    assert_eq!(status(&post(f.addr, &[], &big)), 503);
    assert_eq!(status(&post(f.addr, &[], LIST)), 200);
}

#[test]
fn declared_bytes_are_not_charged_and_one_peer_has_a_cap() {
    const { assert!(super::MAX_PEER_IN_FLIGHT < super::MAX_IN_FLIGHT) };
    let f = start(|o| {
        o.stateless = true;
        o.max_in_flight = 1000;
        o.max_peer_in_flight = 600;
    });
    let head = |length: &str| {
        format!(
            "POST /mcp HTTP/1.1\r\nHost: {}\r\n{}\r\n{}\r\n{length}\r\n\r\n",
            f.addr, TYPES[0], TYPES[1]
        )
    };
    let open = |request: String| {
        let mut s = connect(f.addr);
        s.write_all(request.as_bytes()).unwrap();
        s
    };
    let big = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"ping","x":"{}"}}"#,
        "a".repeat(300)
    );

    // Four bodies that are only declared leave the budget free.
    let silent: Vec<TcpStream> = (0..4).map(|_| open(head("Content-Length: 500"))).collect();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(status(&post(f.addr, &[], &big)), 200);
    drop(silent);

    // Bytes that did arrive count against their peer, under the limit for all.
    for request in [
        head("Content-Length: 600") + &"a".repeat(500),
        head("Transfer-Encoding: chunked") + "1F4\r\n" + &"a".repeat(500),
    ] {
        let held = open(request);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(status(&post(f.addr, &[], &big)), 503);
        drop(held);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(status(&post(f.addr, &[], &big)), 200);
    }
}

#[test]
fn chunked_bodies() {
    let f = start(|o| o.stateless = true);
    let head = format!(
        "POST /mcp HTTP/1.1\r\nHost: {}\r\n{}\r\n{}\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n",
        f.addr, TYPES[0], TYPES[1]
    );
    let send = |chunks: &str| raw(f.addr, format!("{head}{chunks}").as_bytes());
    let (a, b) = LIST.split_at(10);
    let two = format!(
        "a;ext=1\r\n{a}\r\n{:X}\r\n{b}\r\n0\r\nX-T: 1\r\n\r\n",
        b.len()
    );
    let out = send(&two);
    assert_eq!(status(&out), 200, "{out}");
    assert!(out.contains("query_graph"), "{out}");
    for (chunks, want) in [
        ("zz\r\n", 400),
        ("-1\r\n", 400),
        ("\r\n", 400),
        ("2\r\n{}x\r\n0\r\n\r\n", 400),
        ("400001\r\n", 413),
        ("ffffffffffffffffff\r\n", 413),
    ] {
        assert_eq!(status(&send(chunks)), want, "{chunks:?}");
    }
}

#[test]
fn silent_connections_are_dropped_early_and_one_address_has_a_cap() {
    let o = HttpOptions::default();
    assert!(o.head_timeout <= Duration::from_secs(5));
    assert!(o.max_per_peer < o.max_connections);

    let f = start(|o| {
        o.max_per_peer = 1;
        o.stateless = true;
    });
    let held = connect(f.addr);
    std::thread::sleep(Duration::from_millis(100));
    // The refused request is read, so its answer is not lost to a reset.
    assert_eq!(status(&post(f.addr, &[], &"a".repeat(1 << 20))), 503);
    drop(held);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(status(&post(f.addr, &[], LIST)), 200);
}

#[cfg(unix)]
#[test]
fn the_report_resource_follows_no_link_out_of_the_root() {
    let f = start(|o| o.stateless = true);
    let read = r#"{"jsonrpc":"2.0","id":6,"method":"resources/read","params":{"uri":"graphify://report"}}"#;
    let report = f.dir.path().join("root/graphify-out/GRAPH_REPORT.md");
    let secret = f.dir.write("secret.txt", b"topsecret");
    std::os::unix::fs::symlink(&secret, &report).unwrap();
    let out = post(f.addr, &[], read);
    assert!(
        out.contains("not found") && !out.contains("topsecret"),
        "{out}"
    );
    std::fs::remove_file(&report).unwrap();
    std::fs::write(&report, "x".repeat(5 << 20)).unwrap();
    assert!(post(f.addr, &[], read).contains("not found"));
    std::fs::write(&report, "the report").unwrap();
    assert!(post(f.addr, &[], read).contains("the report"));
}
