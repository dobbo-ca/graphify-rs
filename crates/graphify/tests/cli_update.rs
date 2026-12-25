//! graphify-go `cmd/graphify/update_test.go`: `TestReportTitleMatchesBetweenBuildAndUpdate` (8
//! cases x 2 `GRAPHIFY_OUT` settings) and the `GRAPHIFY_FORCE=1` step of
//! `TestForceBypassesCache`, which change the working directory or the environment, so they run
//! the binary. The other update tests are unit tests (`src/cli/tests/update.rs`).

mod common;

use std::path::Path;

use common::{TempDir, ok_in, read, run_in, s};

// `update` titles the report like `build` does for the same root argument.
#[cfg(unix)]
#[test]
// cli test (ihc.20): needs resolve
fn test_report_title_matches_between_build_and_update() {
    let holder = TempDir::new();
    let dir = holder.join("d");
    std::fs::create_dir_all(dir.join("sub")).expect("mkdir");
    common::write(&dir.join("a.go"), "package p\n\nfunc A() {}\n");
    let link = holder.join("link");
    std::os::unix::fs::symlink(&dir, &link).expect("symlink");
    let sub = dir.join("sub");
    let cases: [(&str, &Path, &[&str]); 8] = [
        ("bare", &dir, &[]),
        ("dot", &dir, &["."]),
        ("dot slash", &dir, &["./"]),
        ("unclean", &dir, &["sub/.."]),
        ("abs", &dir, &[s(&dir)]),
        ("parent", &sub, &[".."]),
        ("bare in symlinked cwd", &link, &[]),
        ("dot in symlinked cwd", &link, &["."]),
    ];
    for (name, cwd, args) in cases {
        for env_on in [false, true] {
            let out_tmp = TempDir::new();
            let mut out = dir.join("graphify-out");
            let _ = std::fs::remove_dir_all(&out);
            let env_val = if env_on {
                out = out_tmp.join("out");
                s(&out).to_string()
            } else {
                String::new()
            };
            // Go's t.Chdir sets PWD, which os.Getwd returns when it names the cwd: the
            // symlinked spelling survives.
            let env = [("GRAPHIFY_OUT", env_val.as_str()), ("PWD", s(cwd))];
            let title = || {
                let b = read(&out.join("GRAPH_REPORT.md"));
                b.split('\n').next().unwrap_or("").to_string()
            };
            let mut a = vec!["build"];
            a.extend_from_slice(args);
            ok_in(cwd, &a, &env);
            let built = title();
            a[0] = "update";
            ok_in(cwd, &a, &env);
            assert_eq!(
                title(),
                built,
                "{name}/GRAPHIFY_OUT={env_on}: update title vs build title"
            );
        }
    }
}

// The GRAPHIFY_FORCE=1 step of TestForceBypassesCache: with the cache poisoned (a.go's entry
// holds the result of a version without C), the env var makes update re-parse and restore C.
#[test]
// cli test (ihc.20): needs resolve
fn test_force_bypasses_cache_env() {
    use graphify::cache;
    let root = TempDir::new();
    let r = root.path();
    root.write("a.go", "package p\n\nfunc A() {}\n\nfunc C() {}\n");
    ok_in(r, &["build", s(r)], &[]);
    let graph_path = root.join("graphify-out/graph.json");
    let full = read(&graph_path);
    assert!(full.contains("\"C()\""), "build lacks C()");

    // Go `cacheStamp()`: the stamp of version "dev" and the default parse budget.
    let stamp = format!("{}-b{}", cache::stamp("dev"), graphify::ts::budget());
    let cache_path = root.join(&format!("graphify-out/{}", cache::FILE_NAME));
    let mut c = cache::load(&cache_path, &stamp, 1);
    let e = c.get_mut("a.go").expect("a.go cached");
    e.result = graphify::extract::file_from_bytes("a.go", b"package p\n\nfunc A() {}\n");
    if let Err(e) = cache::save(&cache_path, &stamp, &c) {
        panic!("save cache: {e}");
    }

    ok_in(r, &["update", s(r)], &[("GRAPHIFY_FORCE", "1")]);
    assert!(
        read(&graph_path).contains("\"C()\""),
        "GRAPHIFY_FORCE=1 update kept the poisoned entry"
    );
}

// #412: upstream update exits 2 on an unknown option or a second path (cli.py:2779-2797), and
// export takes `--graph PATH` (cli.py:3204-3240).
#[test]
fn test_update_rejects_unknown_option_and_export_takes_graph() {
    let root = TempDir::new();
    let r = root.path();
    root.write("a.go", "package a\n\nfunc F() {}\n");
    ok_in(r, &["build", "."], &[]);

    let bad = run_in(r, &["update", "--bogus"], &[]);
    assert_eq!(bad.code, Some(2), "stdout {:?}", bad.stdout);
    assert_eq!(bad.stderr, "error: unknown update option: --bogus\n");
    let two = run_in(r, &["update", ".", "."], &[]);
    assert_eq!(two.code, Some(2));
    assert_eq!(
        two.stderr,
        "error: update accepts at most one path argument\n"
    );
    // #842: no semantic stage runs, so the flags that ask for one are refused.
    for flag in ["--semantic", "--backend", "--backend=bedrock"] {
        let r = run_in(r, &["update", ".", flag], &[]);
        assert_eq!(r.code, Some(2), "{flag}");
        assert!(r.stderr.contains("runs no semantic stage"), "{}", r.stderr);
    }
    ok_in(r, &["update", ".", "--force", "--no-cluster"], &[]);

    let other = TempDir::new();
    let out = ok_in(
        other.path(),
        &[
            "export",
            "graphml",
            "--graph",
            s(&r.join("graphify-out/graph.json")),
        ],
        &[],
    );
    assert!(out.stdout.starts_with("wrote "), "{:?}", out.stdout);
    assert!(read(&r.join("graphify-out/graph.graphml")).contains("F()"));
}

// `--password=x` and `--push=uri` were taken for the folder and printed back, password and all.
#[test]
fn test_export_reads_equals_options_and_prints_no_credential() {
    let root = TempDir::new();
    let r = root.path();
    let push = "--push=bolt://u:hunter2@192.0.2.1:7687";
    let args = ["export", "neo4j", "--password=hunter2", push];
    let none = run_in(r, &args, &[("GRAPHIFY_OUT", "")]);
    assert!(!none.stderr.contains("hunter2"), "{}", none.stderr);
    root.write("graphify-out/graph.json", r#"{"nodes":[],"links":[]}"#);
    let far = run_in(r, &args, &[("GRAPHIFY_OUT", "")]);
    assert!(far.stderr.contains("not a loopback"), "{}", far.stderr);
    assert!(!far.stderr.contains("hunter2"), "{}", far.stderr);
    let typo = run_in(r, &["export", "neo4j", "--pasword=hunter2"], &[]);
    assert_eq!(typo.code, Some(2));
    assert_eq!(typo.stderr, "error: unknown export option: --pasword\n");
    let first = run_in(r, &["export", "--password=hunter2", "neo4j"], &[]);
    assert_eq!(first.stderr, "error: unknown export option: --password\n");
}

// #542: the cached wrapper module keeps its null-label inputs, so an update that re-extracts only
// the caller composes the same computed_name as a clean build.
#[test]
fn test_update_keeps_null_label_computed_name() {
    let root = TempDir::new();
    let r = root.path();
    std::fs::create_dir_all(root.join("modules/label")).expect("mkdir");
    std::fs::create_dir_all(root.join("root")).expect("mkdir");
    root.write(
        "modules/label/main.tf",
        "variable \"name\" {}\n\nmodule \"this\" {\n  source = \"cloudposse/label/null\"\n  stage  = \"prod\"\n  name   = var.name\n}\n",
    );
    let caller = "module \"label\" {\n  source = \"../modules/label\"\n  name   = \"app\"\n}\n";
    root.write("root/main.tf", caller);
    let graph = root.join("graphify-out/graph.json");
    let computed = || {
        let g = read(&graph);
        let at = g.find("\"computed_name\":").expect("computed_name");
        g[at..].split(',').next().unwrap_or("").to_string()
    };
    ok_in(r, &["build", s(r)], &[]);
    let built = computed();
    assert!(built.contains("\"prod-app\""), "{built}");

    root.write("root/main.tf", &format!("{caller}# touched\n"));
    ok_in(r, &["update", s(r)], &[]);
    assert_eq!(computed(), built);
}

/// #712: a community that outgrows another keeps its id on `update`; `build` numbers by size.
#[test]
fn update_keeps_community_ids() {
    let two = "def b():\n    c()\n\ndef c():\n    b()\n";
    for force in [&[][..], &["--force"]] {
        let t = TempDir::new();
        let r = t.path();
        t.write(
            "a.py",
            "def x():\n    y()\n    z()\n\ndef y():\n    z()\n\ndef z():\n    x()\n",
        );
        t.write("b.py", two);
        // The id of the community of `b()`.
        let id = || {
            let g = read(&t.join("graphify-out/graph.json"));
            let at = g.find("\"label\":\"b()\"").expect("b()");
            let node = &g[at..at + g[at..].find('}').expect("node end")];
            let at = node.find("\"community\":").expect("community");
            node[at + 12..].split(',').next().unwrap_or("").to_string()
        };
        ok_in(r, &["build", "."], &[]);
        assert_eq!(id(), "1");
        let grown: String = (0..4)
            .map(|i| format!("\ndef d{i}():\n    b()\n"))
            .collect();
        t.write("b.py", &format!("{two}{grown}"));
        ok_in(r, &[&["update", "."][..], force].concat(), &[]);
        assert_eq!(id(), "1", "{force:?}");
        ok_in(r, &["build", "."], &[]);
        assert_eq!(id(), "0");
    }
}

/// D-233: `build` and `update`, with its cached C# files, split the halves of a nested `partial` type
/// by the project files on disk now, one that is no XML too.
#[test]
fn update_splits_nested_csharp_halves_by_the_project_files() {
    let t = TempDir::new();
    let r = t.path();
    for (dir, m) in [("p1", "A"), ("p2", "B")] {
        t.write(
            &format!("{dir}/Program.cs"),
            &format!("partial class Program {{ partial class Options {{ void {m}() {{}} }} }}\n"),
        );
    }
    let halves = |cmd: &str| {
        ok_in(r, &[cmd, "."], &[]);
        let g = read(&t.join("graphify-out/graph.json"));
        g.matches("\"label\":\"Options\"").count()
    };
    assert_eq!(halves("build"), 1);
    t.write(
        "p1/P1.csproj",
        "<Project Sdk=\"Microsoft.NET.Sdk\"></Project>\n",
    );
    t.write("p2/P2.csproj", "not a project");
    assert_eq!(
        [halves("update"), halves("update"), halves("build")],
        [2; 3]
    );
    for f in ["p1/P1.csproj", "p2/P2.csproj"] {
        std::fs::remove_file(t.join(f)).expect("remove");
    }
    assert_eq!([halves("update"), halves("build")], [1; 2]);
}

/// #613: `update` of a path in another graphed tree updates that tree's graph; a git repository
/// of its own inside it still takes its own.
#[test]
fn test_update_path_in_another_graphed_tree() {
    let holder = TempDir::new();
    for t in ["a", "b"] {
        std::fs::create_dir_all(holder.join(t).join("sub")).expect("mkdir");
        common::write(
            &holder.join(t).join("sub/x.go"),
            "package p\n\nfunc A() {}\n",
        );
        ok_in(&holder.join(t), &["build", "."], &[]);
    }
    let (a, b) = (holder.join("a"), holder.join("b"));
    common::write(&b.join("sub/y.go"), "package p\n\nfunc Added() {}\n");
    // from a tree with a graph, and from a directory with none
    for (cwd, arg) in [(a.as_path(), "../b/sub"), (holder.path(), "b/sub")] {
        ok_in(cwd, &["update", arg], &[]);
        assert!(!b.join("sub/graphify-out").exists(), "{arg}");
        assert!(!holder.join("graphify-out").exists(), "{arg}");
        assert!(
            read(&b.join("graphify-out/graph.json")).contains("Added()"),
            "{arg}"
        );
    }
    std::fs::create_dir_all(b.join("vendor/.git")).expect("mkdir");
    common::write(&b.join("vendor/z.go"), "package v\n\nfunc Z() {}\n");
    ok_in(&a, &["update", "../b/vendor"], &[]);
    assert!(b.join("vendor/graphify-out/graph.json").exists());
}

// #642: a second writer says that it waits, and it scans only after the lock, so it cannot write
// an older scan.
#[cfg(unix)]
#[test]
fn update_waits_for_the_lock_before_its_scan() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    let root = TempDir::new();
    let r = root.path();
    root.write("a.go", "package p\n\nfunc A() {}\n");
    // old enough for the stat cache to trust it
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    std::fs::File::options()
        .write(true)
        .open(root.join("a.go"))
        .and_then(|f| f.set_modified(old))
        .expect("set mtime");
    ok_in(r, &["build", s(r)], &[]);
    let held = std::fs::File::open(root.join("graphify-out")).expect("open");
    held.lock().expect("lock");
    // nothing to write: no wait
    let mut idle = common::graphify(&["update", s(r)])
        .stdout(Stdio::null())
        .spawn()
        .expect("run graphify");
    let start = std::time::Instant::now();
    while idle.try_wait().expect("wait").is_none() {
        if start.elapsed().as_secs() > 60 {
            let _ = idle.kill();
            panic!("an update with nothing to do waits for the lock");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(idle.wait().expect("wait").success());
    root.write("c.go", "package p\n\nfunc Early() {}\n");
    let mut child = common::graphify(&["update", s(r)])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run graphify");
    let mut err = BufReader::new(child.stderr.take().expect("stderr"));
    // read on a thread, so a child that blocks without a word fails the test and does not hang it
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = err.read_line(&mut line);
        let _ = tx.send(line);
        let _ = std::io::copy(&mut err, &mut std::io::sink());
    });
    let line = rx.recv_timeout(std::time::Duration::from_secs(60));
    if !line
        .as_ref()
        .is_ok_and(|l| l.contains("waiting for another graphify"))
    {
        let _ = child.kill();
        panic!("no wait message: {line:?}");
    }
    root.write("b.go", "package p\n\nfunc Late() {}\n");
    drop(held);
    assert!(child.wait().expect("wait").success());
    assert!(read(&root.join("graphify-out/graph.json")).contains("\"Late()\""));
}
