//! D-523, D-1320: the pages follow graph.json, and `graph.html` is written when missing (#375,
//! #1059).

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

    // `graph.html` is written when missing; a call-flow page never.
    assert!(html.exists() && !flow.exists());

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

/// D-1320, D-1322: which runs write a missing `graph.html`, and what `--no-viz` and the limit do.
#[test]
fn a_missing_graph_page_is_written_unless_turned_off() {
    let t = TempDir::new();
    write(&t.join("a.py"), "def a():\n    b()\n\ndef b():\n    a()\n");
    write(&t.join("c.py"), "def c():\n    d()\n\ndef d():\n    c()\n");
    let run = |args: &[&str], limit: &str| {
        let env = [
            ("GRAPHIFY_VIZ_NODE_LIMIT", limit),
            ("GRAPHIFY_MTIME_GRANULARITY_MS", "0"),
        ];
        let r = run_in(t.path(), args, &env);
        assert_eq!(r.code, Some(0), "{args:?}: {}", r.stderr);
        r
    };
    let html = t.join("graphify-out/graph.html");
    run(&["build", ".", "--no-viz"], "");
    assert!(!html.exists());
    run(&["update", ".", "--no-viz"], "");
    assert!(!html.exists());
    // Nothing changed: the page is written all the same.
    run(&["update", "."], "");
    assert!(html.exists());
    run(&["update", "."], "0");
    assert!(!html.exists());
    run(&["build", "."], "0");
    run(&["cluster-only", "."], "-1");
    assert!(!html.exists());
    run(&["cluster-only", "."], "x");
    assert!(html.exists());
    run(&["build", ".", "--no-viz"], "");
    assert!(!html.exists());
    // A limit below the graph shows communities.
    run(&["build", "."], "2");
    assert!(
        common::read(&html).contains("AGGREGATED") || common::read(&html).contains("member_count")
    );

    // A user's own page stays, whatever the run.
    fs::write(&html, "mine").expect("own");
    for limit in ["", "0"] {
        run(&["build", "."], limit);
        run(&["update", "."], limit);
        run(&["cluster-only", ".", "--no-viz"], limit);
        assert_eq!(common::read(&html), "mine");
    }
    // A link with no target is not written through.
    #[cfg(unix)]
    {
        fs::remove_file(&html).expect("unlink");
        std::os::unix::fs::symlink(t.join("gone.html"), &html).expect("symlink");
        run(&["build", "."], "");
        assert!(html.is_symlink() && !t.join("gone.html").exists());
    }
    // A page that cannot be written does not fail the run.
    fs::remove_file(&html).expect("unlink");
    write(&t.join("graphify-out/.graphify_labels.json"), "not json");
    let r = run(&["build", "."], "");
    assert!(r.stderr.contains("graph.html not written"), "{}", r.stderr);
    assert!(!html.exists());
}

/// D-1321: a refresh keeps the limit of a Canvas page.
#[test]
fn a_refresh_keeps_the_limit_of_a_canvas_page() {
    let t = TempDir::new();
    // Two files, so two communities at least: one community has no page at the default limit.
    for file in ["a.py", "b.py"] {
        let funcs: String = (0..2600)
            .map(|i| format!("def f{i}():\n    pass\n"))
            .collect();
        write(&t.join(file), &funcs);
    }
    let run = |args: &[&str], limit: &str| {
        let env = [
            ("GRAPHIFY_VIZ_NODE_LIMIT", limit),
            ("GRAPHIFY_MTIME_GRANULARITY_MS", "0"),
        ];
        let r = run_in(t.path(), args, &env);
        assert_eq!(r.code, Some(0), "{args:?}: {}", r.stderr);
    };
    let html = t.join("graphify-out/graph.html");
    let large = || common::read(&html).contains(r#"data-graphify-node-limit="20000""#);
    run(&["build", "."], "");
    assert!(common::read(&html).contains("vis-network"));
    // Nothing changed, a higher limit: the Canvas page.
    run(&["update", "."], "20000");
    assert!(large());
    // A change with no variable set keeps it.
    write(&t.join("e.py"), "def later_added():\n    pass\n");
    run(&["update", "."], "");
    assert!(large());
    run(&["cluster-only", "."], "");
    assert!(large());
    // A run that changes nothing leaves it as it is.
    run(&["update", "."], "");
    assert!(large());
}

/// `--no-viz` on a tree with no change removes our page; a number too large for the limit is no
/// limit; a commit with no source change leaves `graph.html` alone.
#[test]
fn an_unchanged_tree_follows_no_viz_and_a_moved_head_keeps_the_page() {
    let t = TempDir::new();
    let root = t.path();
    let commit = || {
        let mut c = vec!["-c", "core.hooksPath=/dev/null"];
        c.extend_from_slice(&COMMIT);
        c.extend_from_slice(&["--allow-empty", "-m", "x"]);
        git(root, &c);
    };
    let run = |args: &[&str], limit: &str| {
        let env = [
            ("GRAPHIFY_VIZ_NODE_LIMIT", limit),
            ("GRAPHIFY_MTIME_GRANULARITY_MS", "0"),
        ];
        let r = run_in(root, args, &env);
        assert_eq!(r.code, Some(0), "{args:?}: {}", r.stderr);
        r
    };
    git(root, &["init", "-q"]);
    write(&t.join("a.py"), "def a():\n    b()\n\ndef b():\n    a()\n");
    git(root, &["add", "."]);
    commit();
    run(&["build", "."], "99999999999999999999999999");
    let html = t.join("graphify-out/graph.html");
    let stamp = || {
        fs::metadata(&html)
            .and_then(|m| m.modified())
            .expect("page")
    };
    let before = stamp();
    std::thread::sleep(std::time::Duration::from_millis(20));
    commit();
    run(&["update", "."], "");
    assert_eq!(stamp(), before, "rendered again");
    let r = run(&["update", ".", "--no-viz"], "");
    assert!(!html.exists());
    assert!(r.stderr.contains("turned off"), "{}", r.stderr);
    // Also with `--no-cluster`: our page beside such a graph goes.
    run(&["update", ".", "--no-cluster"], "");
    run(&["export", "html", "."], "");
    run(&["update", ".", "--no-cluster"], "");
    assert!(html.exists(), "the run was not the unchanged one");
    run(&["update", ".", "--no-cluster", "--no-viz"], "");
    assert!(!html.exists());
}

/// Both the graph and that of its communities can be a Canvas page: a changed limit picks again.
#[test]
fn a_changed_limit_picks_between_the_two_canvas_pages() {
    let t = TempDir::new();
    let funcs: Vec<String> = (0..10_002)
        .map(|i| format!("def f{i}():\n    pass\n"))
        .collect();
    // One file each two functions: over 5000 communities.
    for (i, pair) in funcs.chunks(2).enumerate() {
        write(&t.join(&format!("m{i}.py")), &pair.concat());
    }
    let run = |limit: &str| {
        let env = [
            ("GRAPHIFY_VIZ_NODE_LIMIT", limit),
            ("GRAPHIFY_MTIME_GRANULARITY_MS", "0"),
        ];
        let r = run_in(t.path(), &["update", "."], &env);
        assert_eq!(r.code, Some(0), "{}", r.stderr);
        common::read(&t.join("graphify-out/graph.html"))
    };
    let communities = run("8000");
    let graph = run("20000");
    assert!(graph.contains(r#"data-graphify-node-limit="20000""#));
    assert_ne!(graph, communities);
    let again = run("8000");
    assert!(
        again.contains(r#"data-graphify-node-limit="8000""#),
        "kept the full graph"
    );
    assert_eq!(again, communities);
}
