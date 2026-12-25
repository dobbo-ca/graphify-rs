//! #446: `merge-graphs` and `global`, under a temp HOME.

mod common;

use common::{TempDir, ok_in, read, run_in, s};

const GRAPH: &str = r#"{"directed":false,"multigraph":false,"graph":{},"nodes":[
{"id":"app","label":"app.py","source_file":"app.py","community":0},
{"id":"os","label":"os","source_file":""}],
"links":[{"source":"os","target":"app","relation":"imports"}]}"#;

#[test]
fn merge_graphs_prefixes_ids_by_repo() {
    let dir = TempDir::new();
    let a = dir.write("a/graphify-out/graph.json", GRAPH);
    let b = dir.write("b/graphify-out/graph.json", GRAPH);
    let out = dir.join("out/merged.json");
    let r = ok_in(
        dir.path(),
        &["merge-graphs", s(&a), s(&b), "--out", s(&out)],
        &[],
    );
    assert!(
        r.stdout.contains("Merged 2 graphs -> 4 nodes, 2 edges"),
        "{}",
        r.stdout
    );
    let merged = read(&out);
    for want in [
        r#""id":"a::app""#,
        r#""id":"b::app""#,
        // The second repo's community 0 is offset.
        r#""community":1"#,
        r#""source":"b::os","target":"b::app""#,
    ] {
        assert!(merged.contains(want), "{want} in {merged}");
    }
}

#[test]
fn global_add_list_remove() {
    let dir = TempDir::new();
    let home = [("HOME", s(dir.path()))];
    dir.write("a/graphify-out/graph.json", GRAPH);
    dir.write("b/graphify-out/graph.json", GRAPH);
    let add = |repo: &str| {
        let graph = format!("{repo}/graphify-out/graph.json");
        ok_in(dir.path(), &["global", "add", &graph], &home).stdout
    };
    assert!(add("a").contains("Added 'a' to global graph: +2 nodes, -0 pruned"));
    // The sourceless `os` joins the one already there.
    assert!(add("b").contains("+1 nodes, -0 pruned"));
    assert!(add("b").contains("unchanged since last add"));
    let global = dir.join(".graphify/global-graph.json");
    let graph = read(&global);
    assert!(
        graph.contains(r#""source":"a::os","target":"b::app""#),
        "{graph}"
    );

    let list = ok_in(dir.path(), &["global", "list"], &home).stdout;
    assert!(list.contains("  a: 2 nodes, added "), "{list}");
    let removed = ok_in(dir.path(), &["global", "remove", "a"], &home).stdout;
    // `os` stays: `b` imports it.
    assert!(removed.contains("(1 nodes pruned)"), "{removed}");
    assert!(!read(&global).contains("a::"));
    let again = run_in(dir.path(), &["global", "remove", "a"], &home);
    assert_eq!(again.code, Some(1));
    assert!(
        again.stderr.contains("not in global graph"),
        "{}",
        again.stderr
    );
}

#[test]
fn merge_graphs_externals_hyperedges_tags_and_previous() {
    let dir = TempDir::new();
    // Same directory names twice over, and mixed `directed`/`multigraph` flags.
    let a = dir.write(
        "1/p/src/graphify-out/graph.json",
        r#"{"directed":true,"nodes":[{"id":1,"community":0},{"id":"ext","external":true}],
"links":[],"hyperedges":[{"id":5,"nodes":[1,"ext"]},{"id":5,"nodes":[1]}]}"#,
    );
    let b = dir.write(
        "2/p/src/graphify-out/graph.json",
        r#"{"multigraph":true,"graph":{},"nodes":[{"id":"new","community":0},
{"id":"ext","external":true}],"links":[]}"#,
    );
    let previous = dir.write(
        "previous.json",
        r#"{"nodes":[{"id":"p_src::1","community":7},{"id":"gone","community":9}]}"#,
    );
    let out = dir.join("merged.json");
    let args = [
        "merge-graphs",
        s(&a),
        s(&b),
        "--out",
        s(&out),
        "--previous",
        s(&previous),
    ];
    let r = ok_in(dir.path(), &args, &[]).stdout;
    for want in [
        "using distinct tags: p_src, p_src-2",
        "restored the previous merged community on 1 node(s)",
        "unified 1 external node(s)",
        "Merged 2 graphs -> 3 nodes",
    ] {
        assert!(r.contains(want), "{want} in {r}");
    }
    let merged = read(&out);
    assert!(
        merged.contains(r#"{"id":"p_src::5","nodes":["p_src::1","ext"]}"#),
        "{merged}"
    );
    assert!(merged.contains(r#""id":"ext""#), "{merged}");
    assert!(merged.contains(r#""community":7"#), "{merged}");
    assert!(!merged.contains(r#""community":1"#), "{merged}");
    ok_in(dir.path(), &args, &[]);
    assert_eq!(read(&out), merged);

    // A link a repository committed at the output is replaced, its target untouched.
    let victim = dir.write("victim", "mine");
    std::fs::remove_file(&out).unwrap();
    std::os::unix::fs::symlink(&victim, &out).unwrap();
    ok_in(dir.path(), &args, &[]);
    assert!(!out.is_symlink());
    assert_eq!(read(&victim), "mine");

    dir.write("previous.json", "{ not json");
    let bad = run_in(dir.path(), &args, &[]);
    assert_eq!(bad.code, Some(1));
    assert!(
        bad.stderr.contains("--previous file is not readable JSON"),
        "{}",
        bad.stderr
    );
}

#[test]
fn global_store_keeps_what_it_did_not_write() {
    let dir = TempDir::new();
    let home = [("HOME", s(dir.path()))];
    dir.write(
        "a/graphify-out/graph.json",
        r#"{"multigraph":true,"nodes":[{"id":"callee","source_file":"a.py"},
{"id":"caller","source_file":"a.py"}],"links":[
{"source":"caller","target":"callee","relation":"calls"},
{"source":"caller","target":"callee","relation":"uses"}]}"#,
    );
    let manifest = dir.join(".graphify/global-manifest.json");
    let linked = dir.write("elsewhere/manifest.json", "not json");
    std::fs::create_dir_all(dir.join(".graphify")).unwrap();
    std::fs::rename(&linked, &manifest).unwrap();
    let list = run_in(dir.path(), &["global", "list"], &home);
    assert!(list.stderr.contains("failed to parse"), "{}", list.stderr);
    let backup = list.stderr.split_once("moved to ").expect("a backup").1;
    let backup = std::path::PathBuf::from(backup.split_once(';').expect("a path").0);
    assert!(s(&backup).contains(".corrupt."), "{}", list.stderr);
    assert_eq!(read(&backup), "not json");

    dir.write(
        "elsewhere/manifest.json",
        r#"{"version":2,"note":"mine","repos":{}}"#,
    );
    std::os::unix::fs::symlink(&linked, &manifest).unwrap();
    // `a/graphify-out/..` is the repo `a`, not `..`.
    let add = ok_in(
        &dir.join("a/graphify-out"),
        &["global", "add", "../graphify-out/graph.json"],
        &home,
    );
    assert!(add.stdout.contains("Added 'a'"), "{}", add.stdout);
    assert!(manifest.is_symlink());
    let saved = read(&linked);
    for want in [r#""note": "mine""#, r#""version": 2"#, r#""edge_count": 2"#] {
        assert!(saved.contains(want), "{want} in {saved}");
    }
    let graph = read(&dir.join(".graphify/global-graph.json"));
    assert!(
        graph.contains(r#""_src":"a::caller","_tgt":"a::callee""#),
        "{graph}"
    );
}

#[test]
fn global_readd_and_remove_keep_other_repos_links_to_a_shared_stub() {
    let dir = TempDir::new();
    let home = [("HOME", s(dir.path()))];
    let a = dir.write("a/graphify-out/graph.json", GRAPH);
    dir.write("b/graphify-out/graph.json", GRAPH);
    let run = |args: &[&str]| ok_in(dir.path(), args, &home).stdout;
    let add = |repo: &str| {
        let graph = format!("{repo}/graphify-out/graph.json");
        run(&["global", "add", &graph])
    };
    add("a");
    add("b");
    let global = dir.join(".graphify/global-graph.json");
    let kept = r#""source":"os","target":"b::app""#;

    std::fs::write(&a, GRAPH.replace("app.py", "main.py")).unwrap();
    add("a");
    let graph = read(&global);
    assert!(graph.contains(kept), "{graph}");
    assert!(
        graph.contains(r#""source":"os","target":"a::app""#),
        "{graph}"
    );

    run(&["global", "remove", "a"]);
    let graph = read(&global);
    assert!(graph.contains(kept), "{graph}");
    assert!(!graph.contains("a::"), "{graph}");
    // The last repo takes its links with it, and the stub kept for them.
    run(&["global", "remove", "b"]);
    let graph = read(&global);
    assert!(!graph.contains(r#""id""#), "{graph}");
}

#[test]
fn global_remove_does_not_merge_stubs_of_different_labels() {
    let dir = TempDir::new();
    let home = [("HOME", s(dir.path()))];
    let run = |args: &[&str]| ok_in(dir.path(), args, &home).stdout;
    for (repo, label) in [
        ("q1", "UUID"),
        ("q2", "UUID"),
        ("q3", "Uuid"),
        ("q4", "Uuid"),
    ] {
        let graph = format!(
            r#"{{"nodes":[{{"id":"k","label":"{repo}","source_file":"m.py"}},
{{"id":"uuid","label":"{label}","source_file":""}}],
"links":[{{"source":"k","target":"uuid","relation":"inherits"}}]}}"#
        );
        let path = dir.write(&format!("{repo}/graphify-out/graph.json"), &graph);
        run(&["global", "add", s(&path)]);
    }
    run(&["global", "remove", "q1"]);
    run(&["global", "remove", "q3"]);
    let graph = read(&dir.join(".graphify/global-graph.json"));
    for want in [
        r#""source":"q2::k","target":"uuid""#,
        r#""source":"q4::k","target":"q3::uuid""#,
        r#""id":"uuid","label":"UUID""#,
        r#""id":"q3::uuid","label":"Uuid""#,
    ] {
        assert!(graph.contains(want), "{want} in {graph}");
    }
    run(&["global", "remove", "q2"]);
    run(&["global", "remove", "q4"]);
    let graph = read(&dir.join(".graphify/global-graph.json"));
    assert!(!graph.contains(r#""id""#), "{graph}");
}

#[test]
fn global_add_does_not_overwrite_a_kept_stub_with_an_external_one() {
    let dir = TempDir::new();
    let home = [("HOME", s(dir.path()))];
    let run = |args: &[&str]| ok_in(dir.path(), args, &home).stdout;
    let add = |repo: &str, label: &str, mark: &str| {
        let graph = format!(
            r#"{{"nodes":[{{"id":"k","label":"{repo}","source_file":"m"}},
{{"id":"bar","label":"{label}","source_file":""{mark}}}],
"links":[{{"source":"k","target":"bar","relation":"imports"}}]}}"#
        );
        let path = dir.write(&format!("{repo}/graphify-out/graph.json"), &graph);
        run(&["global", "add", s(&path)]);
    };
    add("j1", "org.Bar", "");
    add("j2", "org.Bar", "");
    run(&["global", "remove", "j1"]);
    add("cs", "bar", r#","external":true"#);
    let global = dir.join(".graphify/global-graph.json");
    let graph = read(&global);
    for want in [
        r#""id":"bar","label":"org.Bar""#,
        r#""source":"j2::k","target":"bar""#,
        r#""source":"cs::k","target":"cs::bar""#,
    ] {
        assert!(graph.contains(want), "{want} in {graph}");
    }
    run(&["global", "remove", "j2"]);
    run(&["global", "remove", "cs"]);
    let graph = read(&global);
    assert!(!graph.contains(r#""id""#), "{graph}");
}

#[test]
fn exports_ignore_a_foreign_type_or_external_on_a_node() {
    let dir = TempDir::new();
    dir.write(
        "graphify-out/graph.json",
        r#"{"nodes":[{"id":"q","label":"q","type":["x"],"external":"yes"}],"links":[]}"#,
    );
    for kind in ["csv", "okf", "dot"] {
        ok_in(dir.path(), &["export", kind], &[("HOME", s(dir.path()))]);
    }
}

#[test]
fn global_add_waits_for_the_store_lock() {
    use std::io::{BufRead, BufReader};

    let dir = TempDir::new();
    dir.write("a/graphify-out/graph.json", GRAPH);
    let store = dir.join(".graphify");
    std::fs::create_dir_all(&store).unwrap();
    let lock = std::fs::File::open(&store).unwrap();
    lock.lock().unwrap();
    let mut child = common::graphify(&["global", "add", "a/graphify-out/graph.json"])
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stderr.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.contains("waiting for another graphify"), "{line}");
    assert!(!store.join("global-graph.json").exists());
    drop(lock);
    assert!(child.wait().unwrap().success());
    assert!(store.join("global-graph.json").exists());
}

#[test]
fn parallel_links_of_a_multigraph_survive_merge_and_global_add() {
    let dir = TempDir::new();
    let home = [("HOME", s(dir.path()))];
    let graph = r#"{"multigraph":true,"nodes":[{"id":"f","source_file":"a.py"},
{"id":"g","source_file":"a.py"}],"links":[
{"source":"f","target":"g","relation":"calls"},
{"source":"g","target":"f","relation":"calls"},
{"source":"f","target":"g","relation":"references"}]}"#;
    let a = dir.write("a/graphify-out/graph.json", graph);
    let b = dir.write("b/graphify-out/graph.json", GRAPH);
    let out = dir.join("merged.json");
    // The multigraph comes second: the first input does not decide.
    let r = ok_in(
        dir.path(),
        &["merge-graphs", s(&b), s(&a), "--out", s(&out)],
        &[],
    );
    assert!(r.stdout.contains("4 edges"), "{}", r.stdout);
    for path in [&b, &a] {
        ok_in(dir.path(), &["global", "add", s(path)], &home);
    }
    // A removal reloads and rewrites the store.
    ok_in(dir.path(), &["global", "remove", "b"], &home);
    for file in [out, dir.join(".graphify/global-graph.json")] {
        let text = read(&file);
        assert!(text.contains(r#""multigraph":true"#), "{text}");
        assert_eq!(text.matches(r#""relation":"calls""#).count(), 2, "{text}");
        assert!(text.contains(r#""relation":"references""#), "{text}");
    }

    // A false flag over parallel links (`merge-driver` writes one) drops none.
    let unflagged = graph.replace(r#""multigraph":true"#, r#""multigraph":false"#);
    let c = dir.write("c/graphify-out/graph.json", &unflagged);
    let out = dir.join("unflagged.json");
    let r = ok_in(
        dir.path(),
        &["merge-graphs", s(&b), s(&c), "--out", s(&out)],
        &[],
    );
    assert!(r.stdout.contains("4 edges"), "{}", r.stdout);
}

#[test]
fn built_import_stubs_are_external_and_unify() {
    let dir = TempDir::new();
    let home = [("HOME", s(dir.path()))];
    let graphs: Vec<_> = ["a", "b"]
        .iter()
        .map(|repo| {
            dir.write(
                &format!("{repo}/app.py"),
                "import os\n\ndef f():\n    pass\n",
            );
            let path = dir.join(repo);
            ok_in(dir.path(), &["build", s(&path)], &home);
            path.join("graphify-out/graph.json")
        })
        .collect();
    let first = read(&graphs[0]);
    assert_eq!(first.matches(r#""external":true"#).count(), 1, "{first}");
    assert!(
        first.contains(r#""type":"external","external":true,"source_file":"""#),
        "{first}"
    );
    let out = dir.join("merged.json");
    ok_in(
        dir.path(),
        &[
            "merge-graphs",
            s(&graphs[0]),
            s(&graphs[1]),
            "--out",
            s(&out),
        ],
        &home,
    );
    let merged = read(&out);
    assert_eq!(merged.matches(r#""id":"os""#).count(), 1, "{merged}");
    assert!(!merged.contains("::os"), "{merged}");
}

#[test]
fn merge_graphs_offsets_the_community_of_a_stub() {
    let dir = TempDir::new();
    let graph = |stub: &str| {
        format!(
            r#"{{"nodes":[{{"id":"app","source_file":"a.py","community":0}},
{{"id":"{stub}","source_file":"","external":true,"community":0}}],
"links":[{{"source":"app","target":"{stub}","relation":"imports"}}]}}"#
        )
    };
    let a = dir.write("a/graphify-out/graph.json", &graph("os"));
    let b = dir.write("b/graphify-out/graph.json", &graph("zlib"));
    let out = dir.join("merged.json");
    ok_in(
        dir.path(),
        &["merge-graphs", s(&a), s(&b), "--out", s(&out)],
        &[],
    );
    let merged = read(&out);
    assert!(
        merged.contains(r#""community":1,"external":true,"id":"zlib","local_community":0"#),
        "{merged}"
    );
}

#[test]
fn global_drops_an_external_stub_with_its_last_link() {
    let dir = TempDir::new();
    let home = [("HOME", s(dir.path()))];
    let run = |args: &[&str]| ok_in(dir.path(), args, &home).stdout;
    let add = |repo: &str, stubs: &[&str]| {
        let nodes: String = stubs
            .iter()
            .map(|id| {
                format!(r#",{{"id":"{id}","label":"{id}","source_file":"","external":true}}"#)
            })
            .collect();
        let links: Vec<String> = stubs
            .iter()
            .map(|id| format!(r#"{{"source":"k","target":"{id}","relation":"imports"}}"#))
            .collect();
        let graph = format!(
            r#"{{"nodes":[{{"id":"k","source_file":"m.py"}}{nodes}],"links":[{}]}}"#,
            links.join(",")
        );
        let path = dir.write(&format!("{repo}/graphify-out/graph.json"), &graph);
        run(&["global", "add", s(&path)]);
        read(&dir.join(".graphify/global-graph.json"))
    };
    add("a", &["os", "gone", "mine"]);
    add("b", &["os"]);
    // A re-add that drops an import drops its stub.
    let graph = add("a", &["os", "mine"]);
    assert!(!graph.contains(r#""id":"gone""#), "{graph}");
    run(&["global", "remove", "a"]);
    let graph = read(&dir.join(".graphify/global-graph.json"));
    assert!(!graph.contains(r#""id":"mine""#), "{graph}");
    for want in [r#""id":"os""#, r#""source":"b::k","target":"os""#] {
        assert!(graph.contains(want), "{want} in {graph}");
    }
    run(&["global", "remove", "b"]);
    let graph = read(&dir.join(".graphify/global-graph.json"));
    assert!(!graph.contains(r#""id""#), "{graph}");
}
