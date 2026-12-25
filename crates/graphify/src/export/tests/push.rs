//! `--push` against a fake server on loopback.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::thread;

use crate::export::{push_to_falkordb, push_to_neo4j};
use crate::testutil::TempDir;

fn graph() -> (TempDir, PathBuf) {
    let d = TempDir::new();
    let json = d.path().join("graph.json");
    fs::write(
        &json,
        r#"{"nodes":[{"id":"a","label":"x\" RETURN 1 //","file_type":"code","community":2,"bad key}":"v","":"v"}],
        "links":[{"source":"a","target":"a","relation":"re-exports","weight":1}]}"#,
    )
    .expect("write graph.json");
    (d, json)
}

/// Answers each read with `reply` and returns every byte the client sent.
fn server(first: &'static [u8], reply: &'static [u8]) -> (u16, thread::JoinHandle<Vec<u8>>) {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = l.local_addr().expect("addr").port();
    let h = thread::spawn(move || {
        let (mut s, _): (TcpStream, _) = l.accept().expect("accept");
        let (mut got, mut buf, mut answer) = (Vec::new(), [0; 4096], first);
        loop {
            let n = s.read(&mut buf).expect("read");
            if n == 0 {
                return got;
            }
            got.extend(&buf[..n]);
            // The Bolt handshake is two writes, answered after the second.
            if answer.len() == 4 && got.len() < 20 {
                continue;
            }
            s.write_all(answer).expect("write");
            answer = reply;
        }
    });
    (port, h)
}

#[test]
fn falkordb_push_sends_quoted_params() {
    let (_d, json) = graph();
    let (port, h) = server(b"*0\r\n", b"*0\r\n");
    let uri = format!("falkordb://127.0.0.1:{port}");
    let sent = push_to_falkordb(&json, &uri, None, None).expect("push");
    assert_eq!(sent, (1, 1));
    let got = String::from_utf8(h.join().expect("join")).expect("utf8");
    assert!(got.contains("GRAPH.QUERY\r\n$8\r\ngraphify\r\n"), "{got}");
    assert!(
        got.contains(
            r#"CYPHER id="a" props={community:2,file_type:"code",id:"a",label:"x\" RETURN 1 //"} MERGE (n:Code {id: $id}) SET n += $props"#
        ),
        "{got}"
    );
    assert!(got.contains("[r:RE_EXPORTS]"), "{got}");
}

#[test]
fn falkordb_push_trusts_neither_the_length_nor_the_text_of_a_reply() {
    let (_d, json) = graph();
    let push = |reply: &'static [u8]| {
        let (port, _h) = server(reply, reply);
        let uri = format!("127.0.0.1:{port}");
        push_to_falkordb(&json, &uri, None, None)
            .expect_err("push")
            .to_string()
    };
    let e = push(b"-ERR \x1b]0;owned\x07\r\n");
    assert_eq!(e, "push to FalkorDB: ERR ]0;owned");
    // A server that repeats the password.
    let (port, _h) = server(b"-ERR args: hunter2, hun\x01ter2\r\n", b"");
    let uri = format!("redis://u:hunter2@127.0.0.1:{port}");
    let e = push_to_falkordb(&json, &uri, None, None).expect_err("auth");
    assert_eq!(e.to_string(), "push to FalkorDB: ERR args: ***, ***");
    // A status line that does not end within 64 KiB.
    let long = format!("+{}\r\n", "a".repeat(1 << 16)).into_bytes();
    push(long.leak());
}

#[test]
fn neo4j_push_speaks_bolt() {
    let (_d, json) = graph();
    // Version 4.4, then SUCCESS {} to every message.
    let (port, h) = server(&[0, 0, 4, 4], b"\x00\x03\xB1\x70\xA0\x00\x00");
    let uri = format!("bolt://127.0.0.1:{port}");
    let sent = push_to_neo4j(&json, &uri, None, Some("pw")).expect("push");
    assert_eq!(sent, (1, 1));
    let got = h.join().expect("join");
    assert_eq!(&got[..8], &[0x60, 0x60, 0xB0, 0x17, 0, 2, 4, 4]);
    let has = |w: &[u8]| got.windows(w.len()).any(|x| x == w);
    assert!(has(b"\x8Bcredentials\x82pw"));
    // community is an integer, the label stays a parameter.
    assert!(has(b"\x89community\xCB\x00\x00\x00\x00\x00\x00\x00\x02"));
    assert!(has(b"\x85label\x8Ex\" RETURN 1 //"));
}

#[test]
fn push_refuses_an_unencrypted_network_connection() {
    let (_d, json) = graph();
    for uri in [
        "bolt://192.0.2.1:7687",
        "neo4j://192.0.2.1",
        "http://u:secret@localhost",
        "u:secret://localhost",
        "bolt://u:secret",
        "bolt://u:secret:localhost:7687",
        "neo4j+s://u:secret:localhost",
    ] {
        let e = push_to_neo4j(&json, uri, None, Some("pw")).expect_err(uri);
        assert!(e.to_string().starts_with("--push: "), "{e}");
        assert!(!e.to_string().contains("secret"), "{e}");
    }
    for uri in ["rediss://localhost", "u:secret@192.0.2.1"] {
        let e = push_to_falkordb(&json, uri, None, None).expect_err(uri);
        assert!(!e.to_string().contains("secret"), "{e}");
    }
}
