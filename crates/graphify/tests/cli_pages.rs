//! D-523: `update` and `cluster-only` refresh the pages graphify made (#375).

mod common;

use std::fs;
#[cfg(target_os = "linux")]
use std::{process::Command, thread, time::Duration};

use common::{COMMIT, TempDir, git, run_in, write};

#[test]
fn update_and_cluster_only_refresh_only_our_pages() {
    let t = TempDir::new();
    write(&t.join("a.py"), "def a():\n    b()\n\ndef b():\n    a()\n");
    write(&t.join("c.py"), "def c():\n    d()\n\ndef d():\n    c()\n");
    let run = |args: &[&str]| {
        let r = run_in(&t.join("."), args, &[]);
        assert_eq!(r.code, Some(0), "{args:?}: {}", r.stderr);
    };
    run(&["build", "."]);
    let out = t.join("graphify-out");
    let html = out.join("graph.html");
    let flow = out.join("x-callflow.html");
    let own = out.join("own-callflow.html");
    let read = |p: &std::path::Path| fs::read_to_string(p).expect("page");

    // None is created.
    write(&t.join("e.py"), "def first_added():\n    pass\n");
    run(&["update", "."]);
    assert!(!html.exists() && !flow.exists());

    run(&["export", "html", "."]);
    run(&[
        "export",
        "callflow-html",
        ".",
        "--output",
        "graphify-out/x-callflow.html",
    ]);
    fs::write(&own, "mine").expect("own");
    write(&t.join("e.py"), "def later_added():\n    pass\n");
    run(&["update", "."]);
    assert!(read(&html).contains("later_added"));
    assert!(read(&flow).contains("later_added"));
    assert_eq!(read(&own), "mine");

    fs::write(&html, "mine").expect("own");
    run(&["cluster-only", "."]);
    assert_eq!(read(&html), "mine");

    run(&["export", "html", "."]);
    run(&["cluster-only", ".", "--no-viz"]);
    assert!(!html.exists() && flow.exists());

    // A file that only quotes a marker is the user's own.
    for (page, text) in [
        (&html, "<html><title>graphify - my notes</title></html>"),
        (
            &own,
            "<pre><p>Generated: X · graphify callflow-html</p></pre>",
        ),
    ] {
        fs::write(page, text).expect("own");
    }
    write(&t.join("e.py"), "def quoted_added():\n    pass\n");
    run(&["update", "."]);
    run(&["cluster-only", ".", "--no-viz"]);
    assert!(read(&html).contains("my notes"));
    assert!(read(&own).contains("<pre>"));
    fs::write(&own, "mine").expect("own");
    fs::remove_file(&html).expect("unlink");

    // A link is not written through, nor removed.
    #[cfg(unix)]
    {
        let target = t.join("elsewhere.html");
        run(&["export", "html", "."]);
        fs::rename(&html, &target).expect("target");
        let before = read(&target);
        std::os::unix::fs::symlink(&target, &html).expect("symlink");
        write(&t.join("e.py"), "def linked_added():\n    pass\n");
        run(&["update", "."]);
        assert_eq!(read(&target), before);
        assert!(html.is_symlink());
        fs::remove_file(&html).expect("unlink");
    }

    run(&["export", "html", "."]);
    write(&t.join("e.py"), "def last_added():\n    pass\n");
    run(&["update", ".", "--no-cluster"]);
    assert!(!html.exists() && !flow.exists());
    assert_eq!(read(&own), "mine");

    // A copy whose name is not UTF-8 is removed, not rendered to a new file.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        run(&["update", "."]);
        run(&[
            "export",
            "callflow-html",
            ".",
            "--output",
            "graphify-out/y-callflow.html",
        ]);
        let made = out.join("y-callflow.html");
        let odd = out.join(std::ffi::OsStr::from_bytes(b"x\xff-callflow.html"));
        fs::rename(&made, &odd).expect("rename");
        write(&t.join("e.py"), "def odd_added():\n    pass\n");
        run(&["update", "."]);
        assert!(!odd.exists());
        assert!(!out.join("x\u{fffd}-callflow.html").exists());
    }
}

/// The path of #432, which writes graph.json when only `HEAD` moved.
#[test]
fn update_of_a_moved_head_refreshes_the_callflow_page() {
    let t = TempDir::new();
    let root = t.path();
    let commit = || {
        // No hooks: a developer's global hook would rebuild the graph itself.
        let mut c = vec!["-c", "core.hooksPath=/dev/null"];
        c.extend_from_slice(&COMMIT);
        c.extend_from_slice(&["--allow-empty", "-m", "x"]);
        git(root, &c);
    };
    let run = |args: &[&str]| {
        let r = run_in(root, args, &[("GRAPHIFY_MTIME_GRANULARITY_MS", "0")]);
        assert_eq!(r.code, Some(0), "{args:?}: {}", r.stderr);
    };
    git(root, &["init", "-q"]);
    write(&t.join("a.py"), "def a():\n    b()\n\ndef b():\n    a()\n");
    write(&t.join("c.py"), "def c():\n    d()\n\ndef d():\n    c()\n");
    git(root, &["add", "."]);
    commit();
    run(&["build", "."]);
    let out = t.join("graphify-out");
    let flow = out.join("x-callflow.html");
    run(&[
        "export",
        "callflow-html",
        ".",
        "--output",
        "graphify-out/x-callflow.html",
    ]);
    let read = |p: &std::path::Path| fs::read_to_string(p).expect("file");
    let (old, cache) = (read(&flow), out.join(".graphify_cache.json"));
    let cached = fs::metadata(&cache)
        .and_then(|m| m.modified())
        .expect("cache");
    commit();
    run(&["update", "."]);
    assert_eq!(
        fs::metadata(&cache)
            .and_then(|m| m.modified())
            .expect("cache"),
        cached,
        "full path taken"
    );
    assert_ne!(read(&flow), old);
}

/// A run killed while it renders is not current, so the next `update` renders again. A FIFO as
/// the labels file holds the render.
#[cfg(target_os = "linux")]
#[test]
fn update_after_a_killed_refresh_renders_again() {
    let t = TempDir::new();
    write(&t.join("a.py"), "def a():\n    b()\n\ndef b():\n    a()\n");
    write(&t.join("c.py"), "def c():\n    d()\n\ndef d():\n    c()\n");
    // Else files this new are read again, and no `update` takes the skip path.
    let env = [("GRAPHIFY_MTIME_GRANULARITY_MS", "0")];
    let run = |args: &[&str]| {
        let r = run_in(t.path(), args, &env);
        assert_eq!(r.code, Some(0), "{args:?}: {}", r.stderr);
    };
    run(&["build", "."]);
    run(&["export", "html", "."]);
    let out = t.join("graphify-out");
    let labels = out.join(".graphify_labels.json");
    let _ = fs::remove_file(&labels);
    let made = Command::new("mkfifo")
        .arg(&labels)
        .status()
        .expect("mkfifo");
    assert!(made.success());
    write(&t.join("e.py"), "def killed_added():\n    pass\n");
    let mut update = Command::new(env!("CARGO_BIN_EXE_graphify"))
        .args(["update", "."])
        .envs(env)
        .current_dir(t.path())
        .spawn()
        .expect("spawn");
    let graph = out.join("graph.json");
    for _ in 0..600 {
        if fs::read_to_string(&graph).is_ok_and(|g| g.contains("killed_added")) {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    thread::sleep(Duration::from_secs(1));
    assert!(update.try_wait().expect("wait").is_none(), "not held");
    update.kill().expect("kill");
    update.wait().expect("wait");
    fs::remove_file(&labels).expect("unlink");
    run(&["update", "."]);
    let page = fs::read_to_string(out.join("graph.html")).expect("page");
    assert!(page.contains("killed_added"));
}

/// #1014: `cluster-only --no-hulls` renders the page with the hulls off, as `export html` does.
#[test]
fn cluster_only_takes_no_hulls() {
    let t = TempDir::new();
    write(&t.join("a.py"), "def a():\n    b()\n\ndef b():\n    a()\n");
    let run = |args: &[&str]| {
        let r = run_in(&t.join("."), args, &[]);
        assert_eq!(r.code, Some(0), "{args:?}: {}", r.stderr);
        fs::read_to_string(t.join("graphify-out/graph.html")).unwrap_or_default()
    };
    run(&["build", "."]);
    let on = run(&["export", "html", "."]);
    let off = run(&["export", "html", ".", "--no-hulls"]);
    assert_ne!(on, off);
    assert_eq!(run(&["cluster-only", "."]), on);
    assert_eq!(run(&["cluster-only", ".", "--no-hulls"]), off);
}
