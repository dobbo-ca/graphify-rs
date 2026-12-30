//! D-1113: `GRAPHIFY_REBUILD_TIMEOUT` stops an `update` or a `watch` rebuild that hangs. The hang
//! is a FIFO in place of the root marker, which `update` reads and nobody writes.

mod common;

use common::{TempDir, graphify, run_in};
use std::fs;
use std::process::Stdio;
use std::time::{Duration, Instant};

fn hang(marker: &std::path::Path) {
    fs::remove_file(marker).unwrap();
    let made = std::process::Command::new("mkfifo").arg(marker).status();
    assert!(made.unwrap().success());
}

#[test]
fn a_hung_update_stops_and_keeps_the_graph() {
    let d = TempDir::new();
    d.write("a.go", "package a\nfunc A() {}\n");
    assert_eq!(run_in(d.path(), &["build", "."], &[]).code, Some(0));
    let graph = fs::read(d.join("graphify-out/graph.json")).unwrap();
    d.write("b.go", "package a\nfunc B() {}\n");
    let marker = d.join("graphify-out/.graphify_root");
    let root = fs::read(&marker).unwrap();
    hang(&marker);
    let r = run_in(
        d.path(),
        &["update", "."],
        &[("GRAPHIFY_REBUILD_TIMEOUT", "1")],
    );
    assert_eq!(r.code, Some(1), "{}", r.stderr);
    assert!(r.stderr.contains("rebuild exceeded 1s"), "{}", r.stderr);
    assert_eq!(fs::read(d.join("graphify-out/graph.json")).unwrap(), graph);
    // 0 is no limit
    fs::remove_file(&marker).unwrap();
    fs::write(&marker, root).unwrap();
    let r = run_in(
        d.path(),
        &["update", "."],
        &[("GRAPHIFY_REBUILD_TIMEOUT", "0")],
    );
    assert_eq!(r.code, Some(0), "{}", r.stderr);
}

#[test]
fn a_hung_watch_rebuild_stops_the_watch() {
    let d = TempDir::new();
    d.write("a.go", "package a\nfunc A() {}\n");
    let out = d.join("out.log");
    let mut child = graphify(&["watch", "."])
        .current_dir(d.path())
        .env("GRAPHIFY_REBUILD_TIMEOUT", "1")
        .stdout(Stdio::from(fs::File::create(&out).unwrap()))
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let wait = || {
        assert!(start.elapsed() < Duration::from_secs(60), "watch hangs");
        std::thread::sleep(Duration::from_millis(50));
    };
    while !common::read(&out).contains("watching for changes") {
        wait();
    }
    hang(&d.join("graphify-out/.graphify_root"));
    d.write("b.go", "package a\nfunc B() {}\n");
    d.write("notes.md", "# notes\n");
    let status = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status,
            None => wait(),
        }
    };
    assert_eq!(status.code(), Some(1));
    assert!(d.join("graphify-out/needs_update").exists());
}

#[test]
fn a_wait_for_another_writer_is_not_counted() {
    let d = TempDir::new();
    d.write("a.go", "package a\nfunc A() {}\n");
    assert_eq!(run_in(d.path(), &["build", "."], &[]).code, Some(0));
    d.write("b.go", "package a\nfunc B() {}\n");
    let held = fs::File::open(d.join("graphify-out")).unwrap();
    held.lock().unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(4));
        drop(held);
    });
    let r = run_in(
        d.path(),
        &["update", "."],
        &[("GRAPHIFY_REBUILD_TIMEOUT", "2")],
    );
    release.join().unwrap();
    assert_eq!(r.code, Some(0), "{}", r.stderr);
}

/// D-1250: an `update` removes the temp file that a killed write left.
#[test]
fn an_update_removes_a_left_temp_file() {
    let d = TempDir::new();
    d.write("a.go", "package a\nfunc A() {}\n");
    assert_eq!(run_in(d.path(), &["build", "."], &[]).code, Some(0));
    d.write("graphify-out/.gfy-4242", "left");
    let r = run_in(d.path(), &["update", "."], &[]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(!d.join("graphify-out/.gfy-4242").exists());
}
