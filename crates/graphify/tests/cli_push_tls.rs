//! `export neo4j --push` over TLS (#375), against a server with a certificate for `localhost`
//! from the test-only CA of `crates/bedrock/testdata/tls`.

mod common;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use common::{Run, TempDir, run_in, s};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../bedrock/testdata/tls")
        .join(name)
}

/// Speaks Bolt until the client goes; returns every byte it got.
fn bolt(mut s: impl Read + Write) -> Vec<u8> {
    let (mut got, mut buf) = (Vec::new(), [0; 4096]);
    let mut answer: &[u8] = &[0, 0, 4, 4];
    while let Ok(n @ 1..) = s.read(&mut buf) {
        got.extend(&buf[..n]);
        if got.len() < 20 {
            continue;
        }
        if s.write_all(answer).is_err() {
            break;
        }
        // SUCCESS {}
        answer = b"\x00\x03\xB1\x70\xA0\x00\x00";
    }
    got
}

/// Pushes to `SCHEME://neo4j:hunter2@HOST` on a server for one connection. Returns the run and
/// what the server read: the decrypted bytes, or the bytes of the socket when it has no TLS.
fn push(scheme: &str, host: &str, ca: &str, tls: bool) -> (Run, Vec<u8>) {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = l.local_addr().expect("addr").port();
    let server = thread::spawn(move || {
        let (tcp, _) = l.accept().expect("accept");
        if !tls {
            return bolt(tcp);
        }
        let chain = CertificateDer::pem_file_iter(fixture("end.fullchain"))
            .expect("chain")
            .collect::<Result<_, _>>()
            .expect("chain");
        let key = PrivateKeyDer::from_pem_file(fixture("end.key")).expect("key");
        let provider = Arc::new(rustls_graviola::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("versions")
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .expect("certificate");
        let conn = rustls::ServerConnection::new(Arc::new(config)).expect("server");
        bolt(rustls::StreamOwned::new(conn, tcp))
    });
    let root = TempDir::new();
    root.write(
        "graphify-out/graph.json",
        r#"{"nodes":[{"id":"a"}],"links":[]}"#,
    );
    let uri = format!("{scheme}://neo4j:hunter2@{host}:{port}");
    let args = ["export", "neo4j", "--push", &uri];
    let run = run_in(
        root.path(),
        &args,
        &[("GRAPHIFY_OUT", ""), ("SSL_CERT_FILE", ca)],
    );
    assert!(!run.stderr.contains("hunter2"), "{}", run.stderr);
    assert!(!run.stdout.contains("hunter2"), "{}", run.stdout);
    (run, server.join().expect("server"))
}

fn has(got: &[u8], what: &[u8]) -> bool {
    got.windows(what.len()).any(|w| w == what)
}

#[test]
fn test_push_over_verified_tls() {
    let ca = fixture("ca.cert");
    for scheme in ["bolt+s", "neo4j+s"] {
        let (run, got) = push(scheme, "localhost", s(&ca), true);
        assert_eq!(run.stdout, "Pushed to Neo4j: 1 nodes, 0 edges\n");
        assert_eq!(run.code, Some(0), "{}", run.stderr);
        assert!(has(&got, b"\x8Bcredentials\x87hunter2"));
    }
}

#[test]
fn test_push_sends_nothing_to_an_unverified_server() {
    let ca = fixture("ca.cert");
    // The CA is not trusted; the certificate has another name.
    for (host, ca, why) in [
        ("localhost", "", "UnknownIssuer"),
        ("127.0.0.1", s(&ca), "not valid for name"),
    ] {
        let (run, got) = push("bolt+s", host, ca, true);
        assert_ne!(run.code, Some(0));
        assert!(run.stderr.contains(why), "{}", run.stderr);
        assert_eq!(got, b"", "sent before the verification");
    }
}

#[test]
fn test_push_does_not_fall_back_to_plain_text() {
    for scheme in ["bolt+s", "bolt+ssc"] {
        let (run, got) = push(scheme, "localhost", "", false);
        assert_ne!(run.code, Some(0));
        assert!(!got.is_empty() && !has(&got, b"hunter2"));
    }
}

#[test]
fn test_push_ssc_accepts_any_certificate() {
    for scheme in ["bolt+ssc", "neo4j+ssc"] {
        let (run, got) = push(scheme, "127.0.0.1", "", true);
        assert_eq!(run.code, Some(0), "{}", run.stderr);
        assert!(has(&got, b"hunter2"));
    }
}

#[test]
fn test_push_needs_a_readable_ssl_cert_file() {
    let root = TempDir::new();
    root.write("graphify-out/graph.json", r#"{"nodes":[],"links":[]}"#);
    root.write("empty.pem", "");
    for file in ["empty.pem", "none.pem"] {
        let run = run_in(
            root.path(),
            &["export", "neo4j", "--push", "bolt+s://u:hunter2@localhost"],
            &[("GRAPHIFY_OUT", ""), ("SSL_CERT_FILE", file)],
        );
        assert_ne!(run.code, Some(0));
        let want = format!("push to Neo4j: SSL_CERT_FILE {file}: ");
        assert!(run.stderr.contains(&want), "{}", run.stderr);
    }
}
