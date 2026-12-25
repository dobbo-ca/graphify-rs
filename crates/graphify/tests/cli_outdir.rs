//! Port of graphify-go `cmd/graphify/outdir_test.go` (9 tests). Each changes the working
//! directory or sets `GRAPHIFY_OUT`, so each runs the binary with that directory and
//! environment. The asserts on private functions are made through the commands: `outDir()`
//! (`TestOutDirHonoursEnv`) by which graph `explain` loads, `scanRoot()`
//! (`TestScanRootIgnoresForeignMarker`) by where `update` writes, and `updateRoot` plus
//! `watchTick` (`TestWatchTickIdleAfterRedirect`) by `update` from the subdirectory followed by an
//! idle `update` of the same root (`watchTick` is cli-maint's, graphify-rs-ihc.21).

mod common;

use std::io::Write;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{TempDir, ok_in, read, run_in, s, write};

const ALPHA: &str = r#"{"nodes":[{"id":"alpha","label":"alpha"}],"links":[]}"#;

fn exists(p: &Path) -> bool {
    std::fs::metadata(p).is_ok()
}

// Read commands find the repo's graph from a nested subdirectory.
#[test]
fn test_out_dir_walks_up_from_subdir() {
    let dir = TempDir::new();
    write(&dir.join("graphify-out/graph.json"), ALPHA);
    let sub = dir.join("internal/deep");
    std::fs::create_dir_all(&sub).expect("mkdir");
    ok_in(&sub, &["explain", "alpha"], &[]);
}

// GRAPHIFY_OUT overrides both the upward walk and the cwd-local default.
#[test]
fn test_out_dir_honours_env() {
    let dir = TempDir::new();
    write(&dir.join("graphify-out/graph.json"), ALPHA);
    let alt = dir.join("elsewhere");
    write(
        &alt.join("graph.json"),
        r#"{"nodes":[{"id":"beta","label":"beta"}],"links":[]}"#,
    );
    let env = [("GRAPHIFY_OUT", s(&alt))];
    ok_in(dir.path(), &["explain", "beta"], &env);
    let r = run_in(dir.path(), &["explain", "alpha"], &env);
    assert_ne!(
        r.code,
        Some(0),
        "explain alpha = ok, want miss (env graph has no alpha)"
    );
}

// `update` with no path argument refreshes the graph the read commands load rather than building
// a stray second one rooted at the cwd.
#[test]
// cli test (ihc.20): needs resolve
fn test_update_from_subdir_updates_repo_graph() {
    let dir = TempDir::new();
    dir.write("a.go", "package a\n\nfunc Alpha() {}\n");
    ok_in(dir.path(), &["build"], &[]);
    let root = read(&dir.join("graphify-out/.graphify_root"));
    assert!(!root.is_empty(), ".graphify_root is empty");

    let sub = dir.join("nested");
    std::fs::create_dir_all(&sub).expect("mkdir");
    ok_in(&sub, &["update"], &[]);
    assert!(
        !exists(&sub.join("graphify-out")),
        "update from a subdirectory built a stray graphify-out under the cwd"
    );
}

// A .graphify_root recording a tree that does not contain the cwd is ignored rather than
// redirecting the scan (and clobbering) that unrelated tree.
#[test]
// cli test (ihc.20): needs resolve
fn test_scan_root_ignores_foreign_marker() {
    let dir = TempDir::new();
    let victim = TempDir::new();
    dir.write("a.go", "package a\n\nfunc Alpha() {}\n");
    ok_in(dir.path(), &["build"], &[]);
    write(
        &dir.join("graphify-out/.graphify_root"),
        &format!("{}\n", s(victim.path())),
    );
    ok_in(dir.path(), &["update"], &[]);
    assert!(
        !exists(&victim.join("graphify-out")),
        "update wrote a graphify-out into the tree named by the foreign marker"
    );
    // Go asserts scanRoot() == dir: the update scanned dir, so it recorded dir.
    assert_eq!(
        read(&dir.join("graphify-out/.graphify_root")),
        format!("{}\n", s(dir.path())),
        "scan root"
    );
}

// `build` writes under the tree it scanned instead of walking up and overwriting the repo's
// graph with a subtree-only one.
#[test]
// cli test (ihc.20): needs resolve
fn test_build_from_subdir_keeps_subdir_out() {
    let dir = TempDir::new();
    dir.write("a.go", "package a\n\nfunc Alpha() {}\n");
    dir.write("nested/b.go", "package b\n\nfunc Beta() {}\n");
    let sub = dir.join("nested");
    ok_in(dir.path(), &["build"], &[]);
    let before = read(&dir.join("graphify-out/graph.json"));
    ok_in(&sub, &["build"], &[]);
    let after = read(&dir.join("graphify-out/graph.json"));
    assert!(
        before == after,
        "build from a subdirectory overwrote the parent tree's graph"
    );
    assert!(
        exists(&sub.join("graphify-out/graph.json")),
        "build from a subdirectory did not write its own graphify-out"
    );
}

// An explicit path inside the recorded scan root updates the repo graph instead of forking a
// subdir one.
#[test]
// cli test (ihc.20): needs resolve
fn test_update_explicit_subdir_redirects_to_root() {
    for env_on in [false, true] {
        let dir = TempDir::new();
        let out_tmp = TempDir::new();
        dir.write("sub/a.go", "package a\n\nfunc Alpha() {}\n");
        dir.write("other/b.go", "package b\n\nfunc Beta() {}\n");
        let sub = dir.join("sub");
        let out = if env_on {
            out_tmp.join("out")
        } else {
            dir.join("graphify-out")
        };
        let env_val = if env_on {
            s(&out).to_string()
        } else {
            String::new()
        };
        let env = [("GRAPHIFY_OUT", env_val.as_str())];
        ok_in(dir.path(), &["build", "."], &env);
        if env_on {
            ok_in(dir.path(), &["update", "sub"], &env);
        } else {
            ok_in(&sub, &["update", "."], &env);
        }
        assert!(
            !exists(&sub.join("graphify-out")),
            "env={env_on}: stray sub/graphify-out created"
        );
        let g = std::fs::read_to_string(out.join("graph.json")).unwrap_or_default();
        assert!(
            g.contains("Beta"),
            "env={env_on}: sibling symbol lost from graph"
        );
    }
}

// `update .` never widens to the parent of GRAPHIFY_OUT when no trusted marker exists.
#[test]
// cli test (ihc.20): needs resolve
fn test_update_dot_with_sibling_out_keeps_root() {
    for marker in ["", "."] {
        let base = TempDir::new();
        let repo = base.join("repo");
        base.write("repo/a.go", "package a\n\nfunc Alpha() {}\n");
        base.write("unrelated/u.go", "package u\n\nfunc Foreign() {}\n");
        let out = base.join("out");
        let env = [("GRAPHIFY_OUT", s(&out))];
        ok_in(&repo, &["build", "."], &env);
        if marker.is_empty() {
            let _ = std::fs::remove_file(out.join(".graphify_root"));
        } else {
            write(&out.join(".graphify_root"), marker);
        }
        ok_in(&repo, &["update", "."], &env);
        let g = std::fs::read_to_string(out.join("graph.json")).unwrap_or_default();
        assert!(
            !g.contains("Foreign") && g.contains("Alpha"),
            "marker={marker:?}: update . scanned outside the repo"
        );
    }
}

// A committed .graphify_root naming an ancestor of the repository cannot widen an update above
// the work tree.
#[test]
// cli test (ihc.20): needs resolve
fn test_scan_root_stays_inside_git_work_tree() {
    for explicit in [false, true] {
        let base = TempDir::new();
        let repo = base.join("repo");
        let sub = repo.join("sub");
        base.write("repo/a.go", "package a\n\nfunc Alpha() {}\n");
        base.write("repo/sub/b.go", "package b\n\nfunc Beta() {}\n");
        base.write("private/u.go", "package u\n\nfunc Foreign() {}\n");
        common::git(&repo, &["init"]);
        let env = [("GRAPHIFY_OUT", "")];
        ok_in(&repo, &["build", "."], &env);
        let out = repo.join("graphify-out");
        write(&out.join(".graphify_root"), "..");
        if explicit {
            ok_in(&sub, &["update", "."], &env);
        } else {
            ok_in(&repo, &["update"], &env);
        }
        assert!(
            !exists(&base.join("graphify-out")),
            "explicit={explicit}: update wrote a graph above the work tree"
        );
        let g = std::fs::read_to_string(out.join("graph.json")).unwrap_or_default();
        assert!(
            !g.contains("Foreign") && g.contains("Beta"),
            "explicit={explicit}: update scanned above the work tree"
        );
    }
}

// watch polls the redirected root, so an unchanged tree reads as idle. Go: `updateRoot(".",
// true)` from sub gives dir, `cmdUpdate([dir])`, then `watchTick(dir)` is false. Here: `update .`
// from sub (the redirect), then a second `update` of dir reparses and removes nothing and writes
// no stray sub/graphify-out.
#[test]
// cli test (ihc.20): needs resolve
fn test_watch_tick_idle_after_redirect() {
    let dir = TempDir::new();
    dir.write("sub/a.go", "package a\n\nfunc Alpha() {}\n");
    dir.write("b.go", "package b\n\nfunc Beta() {}\n");
    let sub = dir.join("sub");
    let env = [("GRAPHIFY_OUT", "")];
    ok_in(dir.path(), &["build", "."], &env);
    ok_in(&sub, &["update", "."], &env);
    assert!(
        !exists(&sub.join("graphify-out")),
        "stray sub/graphify-out created"
    );
    let r = ok_in(dir.path(), &["update", s(dir.path())], &env);
    assert!(
        r.stdout.contains("(0 reparsed, 2 reused, 0 removed)"),
        "idle tree: {:?}",
        r.stdout
    );
}

// D-243 (#331): with a shared GRAPHIFY_OUT, `update sub` under a marker that does not vouch
// for `sub` writes nothing.
#[test]
fn test_update_wrong_root_keeps_graph() {
    for marker in [
        "keep",
        ".",
        "link",
        "none",
        "/nonexistent",
        "other",
        "grown",
        "nested",
    ] {
        let base = TempDir::new();
        let (repo, out) = (base.join("repo"), base.join("out"));
        let sub = repo.join("sub");
        base.write("repo/a.go", "package a\n\nfunc Alpha() {}\n");
        base.write("repo/sub/b.go", "package b\n\nfunc Beta() {}\n");
        let env = [("GRAPHIFY_OUT", s(&out))];
        ok_in(&repo, &["build", "."], &env);
        let root = out.join(".graphify_root");
        match marker {
            "keep" => {}
            "link" => {
                std::os::unix::fs::symlink(&repo, base.join("link")).expect("symlink");
                write(&root, s(&base.join("link")));
            }
            "none" => std::fs::remove_file(&root).expect("rm marker"),
            // another project
            "other" => {
                base.write("other/o.go", "package o\n\nfunc Other() {}\n");
                write(&root, s(&base.join("other")));
            }
            // the partial scan is bigger than the old graph
            "grown" => {
                write(&root, ".");
                let many: String = (0..20).map(|i| format!("func F{i}() {{}}\n")).collect();
                base.write("repo/sub/c.go", &format!("package b\n\n{many}"));
            }
            // the marker is good and `sub` has a graph of its own
            "nested" => {
                ok_in(&sub, &["build", "."], &[("GRAPHIFY_OUT", "")]);
            }
            m => write(&root, m),
        }
        let before = read(&out.join("graph.json"));
        let r = run_in(&repo, &["update", "sub"], &env);
        let g = read(&out.join("graph.json"));
        if marker == "keep" {
            assert_eq!(r.code, Some(0), "{}", r.stderr);
        } else {
            assert_eq!(r.code, Some(1), "marker={marker}: {}", r.stderr);
            assert_eq!(before, g, "marker={marker}");
        }
        assert!(
            g.contains("\"Alpha()\"") && g.contains("\"Beta()\""),
            "marker={marker}: {}\n{g}",
            r.stderr
        );
    }
}

// D-243: a file name shared with the graph's tree does not make a subdirectory that tree.
#[test]
fn test_update_new_subdir_with_shared_name_keeps_graph() {
    for marker in [".", "none"] {
        let base = TempDir::new();
        let (repo, out) = (base.join("repo"), base.join("out"));
        base.write("repo/README.md", "# Top\n");
        base.write("repo/a.go", "package a\n\nfunc Alpha() {}\n");
        let env = [("GRAPHIFY_OUT", s(&out))];
        ok_in(&repo, &["build", "."], &env);
        match marker {
            "none" => std::fs::remove_file(out.join(".graphify_root")).expect("rm marker"),
            m => write(&out.join(".graphify_root"), m),
        }
        base.write("repo/newpkg/README.md", "# Pkg\n");
        base.write("repo/newpkg/n.go", "package n\n\nfunc New() {}\n");
        let before = read(&out.join("graph.json"));
        let r = run_in(&repo, &["update", "newpkg"], &env);
        assert_eq!(r.code, Some(1), "marker={marker}: {}", r.stderr);
        assert_eq!(before, read(&out.join("graph.json")), "marker={marker}");
    }
}

// D-243: `--force` and `GRAPHIFY_FORCE` only skip the refusal; the root is the one Go picks,
// never the cwd in its place.
#[test]
fn test_update_force_scans_the_picked_root() {
    for by_env in [false, true] {
        let base = TempDir::new();
        let (repo, out) = (base.join("repo"), base.join("out"));
        base.write("repo/a.go", "package a\n\nfunc Alpha() {}\n");
        base.write("repo/sub/b.go", "package b\n\nfunc Beta() {}\n");
        base.write("repo/sub/deep/c.go", "package c\n\nfunc Deep() {}\n");
        let env = [("GRAPHIFY_OUT", s(&out))];
        ok_in(&repo, &["build", "."], &env);
        write(&out.join(".graphify_root"), "repo/sub");
        for f in ["a.go", "sub/b.go", "sub/deep/c.go"] {
            set_mtime(
                &repo.join(f),
                UNIX_EPOCH + Duration::from_secs(1_000_000_000),
            );
        }
        let cwd = repo.join("sub/deep");
        let before = read(&out.join("graph.json"));
        let r = run_in(&cwd, &["update"], &env);
        assert_eq!(r.code, Some(1), "{}", r.stderr);
        assert_eq!(before, read(&out.join("graph.json")));
        if by_env {
            let env = [("GRAPHIFY_OUT", s(&out)), ("GRAPHIFY_FORCE", "1")];
            ok_in(&cwd, &["update"], &env);
        } else {
            ok_in(&cwd, &["update", "--force"], &env);
        }
        let g = read(&out.join("graph.json"));
        assert!(
            g.contains("\"Beta()\"") && g.contains("\"Deep()\"") && !g.contains("\"Alpha()\""),
            "env={by_env}: {g}"
        );
    }
}

// D-243: the tree that owns the output directory passes, whatever the cwd and with no other
// evidence: it holds `GRAPHIFY_OUT`, or `GRAPHIFY_OUT` is that relative path under it.
#[test]
fn test_update_tree_owning_the_output_passes() {
    for (out, cwd, path, marker) in [
        ("abs", "sub", None, "."),
        ("abs", "sub", None, "/nonexistent"),
        ("graphify-out/", "", Some("."), "/nonexistent"),
        (".cache/graphify", "", Some("."), "/nonexistent"),
        (".cache/graphify/", "", Some("."), "/nonexistent"),
    ] {
        let base = TempDir::new();
        let repo = base.join("clone");
        base.write("clone/a.go", "package a\n\nfunc Alpha() {}\n");
        base.write("clone/sub/b.go", "package b\n\nfunc Beta() {}\n");
        let abs = repo.join("graphify-out");
        let out = if out == "abs" { s(&abs) } else { out };
        let env = [("GRAPHIFY_OUT", out)];
        ok_in(&repo, &["build", "."], &env);
        // `join` keeps an absolute `out` as it is.
        let out_dir = repo.join(out);
        write(&out_dir.join(".graphify_root"), marker);
        for f in ["a.go", "sub/b.go"] {
            set_mtime(
                &repo.join(f),
                UNIX_EPOCH + Duration::from_secs(1_000_000_000),
            );
        }
        let args: Vec<&str> = ["update"].into_iter().chain(path).collect();
        let r = ok_in(&repo.join(cwd), &args, &env);
        let g = read(&out_dir.join("graph.json"));
        assert!(
            g.contains("\"Alpha()\"") && g.contains("\"Beta()\""),
            "{out} marker={marker}: {}\n{g}",
            r.stderr
        );
    }
}

// D-243: a relative `GRAPHIFY_OUT` with `..` that leaves the picked root does not make it the owner.
#[test]
fn test_update_output_outside_the_root_keeps_graph() {
    for (out, path) in [
        ("../graphify-out", Some(".")),
        ("../graphify-out", Some("../sub2")),
        ("../graphify-out/", None),
    ] {
        let base = TempDir::new();
        let repo = base.join("repo");
        base.write("repo/a.go", "package a\n\nfunc Alpha() {}\n");
        base.write("repo/sub/b.go", "package b\n\nfunc Beta() {}\n");
        base.write("repo/sub2/c.go", "package c\n\nfunc Deep() {}\n");
        let abs = repo.join("graphify-out");
        ok_in(&repo, &["build", "."], &[("GRAPHIFY_OUT", s(&abs))]);
        write(&abs.join(".graphify_root"), "/nonexistent");
        let before = read(&abs.join("graph.json"));
        let args: Vec<&str> = ["update"].into_iter().chain(path).collect();
        let r = run_in(&repo.join("sub"), &args, &[("GRAPHIFY_OUT", out)]);
        assert_eq!(r.code, Some(1), "{out} {path:?}: {}", r.stderr);
        assert_eq!(before, read(&abs.join("graph.json")), "{out} {path:?}");
    }
}

// D-243: the owner is the parent of the directory `GRAPHIFY_OUT` really is, not of its spelling.
#[cfg(unix)]
#[test]
fn test_update_output_spelling_does_not_make_an_owner() {
    let base = TempDir::new();
    let repo = base.join("repo");
    base.write("repo/a.go", "package a\n\nfunc Alpha() {}\n");
    base.write("repo/sub/b.go", "package b\n\nfunc Beta() {}\n");
    let abs = repo.join("graphify-out");
    ok_in(&repo, &["build", "."], &[("GRAPHIFY_OUT", s(&abs))]);
    std::os::unix::fs::symlink(&abs, repo.join("sub/link")).expect("symlink");
    write(&abs.join(".graphify_root"), "/nonexistent");
    for f in ["a.go", "sub/b.go"] {
        set_mtime(
            &repo.join(f),
            UNIX_EPOCH + Duration::from_secs(1_000_000_000),
        );
    }
    let before = read(&abs.join("graph.json"));
    let r = run_in(
        &repo.join("sub"),
        &["update", "."],
        &[("GRAPHIFY_OUT", "link")],
    );
    assert_eq!(r.code, Some(1), "{}", r.stderr);
    assert_eq!(before, read(&abs.join("graph.json")));
}

// D-243 Limits: a second git worktree sharing one external `GRAPHIFY_OUT` is refused until
// one `build`.
#[test]
fn test_update_second_worktree_needs_one_build() {
    let base = TempDir::new();
    let (repo, wt, out) = (base.join("repo"), base.join("wt"), base.join("shared/out"));
    base.write("repo/a.go", "package a\n\nfunc Alpha() {}\n");
    common::git(&repo, &["init"]);
    common::git(&repo, &["add", "."]);
    common::git(&repo, &[&common::COMMIT[..], &["-m", "a"]].concat());
    common::git(&repo, &["worktree", "add", s(&wt)]);
    set_mtime(
        &wt.join("a.go"),
        UNIX_EPOCH + Duration::from_secs(1_000_000_000),
    );
    let env = [("GRAPHIFY_OUT", s(&out))];
    ok_in(&repo, &["build", "."], &env);
    let before = read(&out.join("graph.json"));
    let r = run_in(&wt, &["update", "."], &env);
    assert_eq!(r.code, Some(1), "{}", r.stderr);
    assert_eq!(before, read(&out.join("graph.json")));
    ok_in(&wt, &["build", "."], &env);
    ok_in(&wt, &["update", "."], &env);
}

// D-243: the check never moves the scan root, and passes every run below.
#[test]
fn test_update_keeps_the_root_it_is_given() {
    for case in [
        "copied-readme",
        "linked-readme",
        "all-edited",
        "fresh-clone",
        "outside",
        "own-git-repo",
        "renamed-subdir",
    ] {
        let base = TempDir::new();
        let (repo, mut out) = (base.join("repo"), base.join("out"));
        base.write("repo/README.md", "# Top\n");
        base.write("repo/a.go", "package a\n\nfunc Alpha() {}\n");
        base.write("repo/sub/b.go", "package b\n\nfunc Beta() {}\n");
        base.write("away/w.go", "package w\n\nfunc Away() {}\n");
        if case == "outside" || case == "fresh-clone" {
            out = repo.join("graphify-out");
        }
        let readme = repo.join("sub/README.md");
        match case {
            // a graph of `sub`, an ignored copy of what is around it
            "copied-readme" => {
                base.write("repo/.gitignore", "sub/\n");
                std::fs::copy(repo.join("README.md"), &readme).expect("cp");
                let m = std::fs::metadata(repo.join("README.md")).and_then(|m| m.modified());
                set_mtime(&readme, m.expect("mtime"));
            }
            "linked-readme" => {
                std::os::unix::fs::symlink("../README.md", &readme).expect("symlink");
            }
            _ => {}
        }
        let of_sub = ["copied-readme", "linked-readme", "renamed-subdir"].contains(&case);
        let env = [("GRAPHIFY_OUT", s(&out))];
        ok_in(&repo, &["build", if of_sub { "sub" } else { "." }], &env);
        let edit = || {
            for f in ["README.md", "a.go", "sub/b.go"] {
                let p = repo.join(f);
                write(&p, &format!("{}\n", read(&p)));
            }
        };
        let (cwd, args): (_, &[&str]) = match case {
            "copied-readme" | "linked-readme" => (repo.clone(), &["update", "sub"]),
            "all-edited" => {
                edit();
                std::fs::create_dir(repo.join("sub2")).expect("mkdir");
                (repo.clone(), &["update", "sub2"])
            }
            "fresh-clone" => {
                write(&out.join(".graphify_root"), "/nonexistent");
                edit();
                out = "graphify-out".into();
                (repo.clone(), &["update"])
            }
            "outside" => {
                edit();
                (base.join("away"), &["update"])
            }
            "own-git-repo" => {
                common::git(&repo, &["init"]);
                common::git(&repo.join("sub"), &["init"]);
                edit();
                (repo.clone(), &["update", "sub"])
            }
            _ => {
                std::fs::rename(repo.join("sub"), repo.join("sub2")).expect("mv");
                (repo.clone(), &["update", "sub2"])
            }
        };
        ok_in(&cwd, args, &[("GRAPHIFY_OUT", s(&out))]);
        let g = read(&repo.join(&out).join("graph.json"));
        // `repo.join` keeps an absolute `out` as it is.
        assert!(g.contains("\"Beta()\""), "{case}: {g}");
        assert_eq!(g.contains("\"Alpha()\""), !of_sub, "{case}: {g}");
    }
}

fn set_mtime(path: &Path, t: SystemTime) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .and_then(|f| f.set_modified(t))
        .expect("set mtime");
}

// D-243: a moved repo is found by its unchanged files.
#[test]
fn test_update_moved_repo_applies_deletion() {
    let base = TempDir::new();
    let (repo, moved, out) = (base.join("repo"), base.join("moved"), base.join("out"));
    base.write("repo/a.go", "package a\n\nfunc Gone() {}\n");
    base.write("repo/k.go", "package a\n\nfunc Kept() {}\n");
    let env = [("GRAPHIFY_OUT", s(&out))];
    ok_in(&repo, &["build", "."], &env);
    std::fs::rename(&repo, &moved).expect("mv");
    std::fs::remove_file(moved.join("a.go")).expect("rm a.go");
    let r = ok_in(&moved, &["update", "."], &env);
    let g = read(&out.join("graph.json"));
    assert!(
        !g.contains("\"Gone()\"") && g.contains("\"Kept()\""),
        "{}\n{g}",
        r.stderr
    );
}

// D-243: a stat index written by another version still tells which tree the graph is of.
#[test]
fn test_update_old_stamp_applies_deletion() {
    let base = TempDir::new();
    let (repo, out) = (base.join("repo"), base.join("out"));
    base.write("repo/a.go", "package a\n\nfunc Alpha() {}\n");
    base.write("repo/gone.go", "package a\n\nfunc Gone() {}\n");
    base.write("repo/sub/b.go", "package b\n\nfunc Beta() {}\n");
    let env = [("GRAPHIFY_OUT", s(&out))];
    ok_in(&repo, &["build", "."], &env);
    let stat = out.join(".graphify_stat.json");
    let text = read(&stat);
    let (_, files) = text.split_once(r#"","files""#).expect("stamped index");
    write(&stat, &format!(r#"{{"v":"0.9.0","files"{files}"#));
    write(&out.join(".graphify_root"), ".");
    std::fs::remove_file(repo.join("gone.go")).expect("rm gone.go");
    let r = ok_in(&repo, &["update", "."], &env);
    let g = read(&out.join("graph.json"));
    assert!(
        !g.contains("\"Gone()\"") && g.contains("\"Alpha()\"") && g.contains("\"Beta()\""),
        "{}\n{g}",
        r.stderr
    );
}

// D-243: with every file touched and no absolute marker nothing identifies the tree; one
// `build` does, and a deletion applies again.
#[test]
fn test_update_every_file_touched_needs_one_build() {
    let base = TempDir::new();
    let (repo, out) = (base.join("repo"), base.join("out"));
    base.write("repo/a.go", "package a\n\nfunc Gone() {}\n");
    base.write("repo/k.go", "package a\n\nfunc Kept() {}\n");
    let env = [("GRAPHIFY_OUT", s(&out))];
    ok_in(&repo, &["build", "."], &env);
    write(&out.join(".graphify_root"), ".");
    for f in ["a.go", "k.go"] {
        set_mtime(
            &repo.join(f),
            UNIX_EPOCH + Duration::from_secs(1_000_000_000),
        );
    }
    let before = read(&out.join("graph.json"));
    let r = run_in(&repo, &["update", "."], &env);
    assert_eq!(r.code, Some(1), "{}", r.stderr);
    assert!(
        r.stderr.contains("graphify build") && r.stderr.contains("--force"),
        "{}",
        r.stderr
    );
    assert_eq!(before, read(&out.join("graph.json")));
    ok_in(&repo, &["build", "."], &env);
    std::fs::remove_file(repo.join("a.go")).expect("rm a.go");
    let r = ok_in(&repo, &["update", "."], &env);
    let g = read(&out.join("graph.json"));
    assert!(
        !g.contains("\"Gone()\"") && g.contains("\"Kept()\""),
        "{}\n{g}",
        r.stderr
    );
}

// D-243: an unrelated tree stops `update`; `--force` replaces the graph.
#[test]
fn test_update_unrelated_tree_needs_force() {
    let base = TempDir::new();
    let (repo, away, out) = (base.join("repo"), base.join("away"), base.join("out"));
    base.write("repo/a.go", "package a\n\nfunc Alpha() {}\n");
    base.write("away/u.go", "package u\n\nfunc Foreign() {}\n");
    let env = [("GRAPHIFY_OUT", s(&out))];
    ok_in(&repo, &["build", "."], &env);
    let before = read(&out.join("graph.json"));
    let r = run_in(&away, &["update", "."], &env);
    assert_eq!(r.code, Some(1), "{}", r.stderr);
    assert_eq!(before, read(&out.join("graph.json")));
    ok_in(&away, &["update", ".", "--force"], &env);
    let g = read(&out.join("graph.json"));
    assert!(
        g.contains("\"Foreign()\"") && !g.contains("\"Alpha()\""),
        "{g}"
    );
}

// D-243: a real deletion is applied, also where a directory above holds a file of that name.
#[test]
fn test_update_real_deletion_applies() {
    for (scan, marker) in [
        ("repo", "."),
        ("repo", "/nonexistent"),
        ("repo/sub", "keep"),
    ] {
        let base = TempDir::new();
        let out = base.join("out");
        let dir = base.join(scan);
        base.write("a.go", "package a\n\nfunc Outer() {}\n");
        base.write("repo/a.go", "package a\n\nfunc Outer() {}\n");
        base.write(&format!("{scan}/a.go"), "package a\n\nfunc Gone() {}\n");
        base.write(&format!("{scan}/k.go"), "package a\n\nfunc Kept() {}\n");
        let env = [("GRAPHIFY_OUT", s(&out))];
        ok_in(&dir, &["build", "."], &env);
        if marker != "keep" {
            write(&out.join(".graphify_root"), marker);
        }
        std::fs::remove_file(dir.join("a.go")).expect("rm a.go");
        let r = ok_in(&dir, &["update", s(&dir)], &env);
        let g = read(&out.join("graph.json"));
        assert!(
            !g.contains("\"Gone()\"") && g.contains("\"Kept()\""),
            "{scan} marker={marker}: {}\n{g}",
            r.stderr
        );
    }
}

// D-243: a directory of the same name inside the scan root (app/app) is not a sign of a wrong
// root, and without GRAPHIFY_OUT the graph is the scan root's own, so nothing is refused.
#[test]
fn test_update_real_deletion_applies_same_name_dirs() {
    for shared_out in [true, false] {
        let base = TempDir::new();
        let (out, dir) = (base.join("out"), base.join("app"));
        base.write("README.md", "# Outer\n");
        base.write("app/README.md", "# Gone\n");
        base.write("app/setup.py", "def setup():\n    pass\n");
        base.write("app/app/__init__.py", "def kept():\n    pass\n");
        let env = [("GRAPHIFY_OUT", s(&out))];
        let env: &[_] = if shared_out { &env } else { &[] };
        ok_in(&dir, &["build", "."], env);
        std::fs::remove_file(dir.join("README.md")).expect("rm README.md");
        let r = ok_in(&dir, &["update"], env);
        let out = if shared_out {
            out
        } else {
            dir.join("graphify-out")
        };
        let g = read(&out.join("graph.json"));
        assert!(!g.contains("\"Gone\""), "{shared_out}: {}\n{g}", r.stderr);
    }
}

// D-243: a rename of every file, a parent directory holding the old name.
#[test]
fn test_update_rename_every_file_applies() {
    for shared_out in [true, false] {
        let base = TempDir::new();
        let (out, dir) = (base.join("out"), base.join("repo"));
        base.write("main.go", "package a\n\nfunc Outer() {}\n");
        base.write("repo/main.go", "package a\n\nfunc Moved() {}\n");
        let env = [("GRAPHIFY_OUT", s(&out))];
        let env: &[_] = if shared_out { &env } else { &[] };
        ok_in(&dir, &["build", "."], env);
        std::fs::rename(dir.join("main.go"), dir.join("app.go")).expect("mv");
        let r = ok_in(&dir, &["update"], env);
        let out = if shared_out {
            out
        } else {
            dir.join("graphify-out")
        };
        let g = read(&out.join("graph.json"));
        assert!(g.contains("\"app.go\""), "{shared_out}: {}\n{g}", r.stderr);
    }
}

// MCP `project_path` reads GRAPHIFY_OUT as `build` does.
#[test]
fn test_project_path_normalises_graphify_out() {
    let dir = TempDir::new();
    write(&dir.join("m/graphify-out/graph.json"), ALPHA);
    // the graph the server starts with
    write(
        &dir.join("graphify-out/graph.json"),
        r#"{"nodes":[],"links":[]}"#,
    );
    let call = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"get_node","arguments":{{"label":"alpha","project_path":"{}"}}}}}}"#,
        s(&dir.join("m"))
    );
    let mut child = common::graphify(&["serve"])
        .current_dir(dir.path())
        .env("GRAPHIFY_OUT", "..")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn");
    let mut stdin = child.stdin.take().expect("stdin");
    writeln!(stdin, "{call}").expect("write");
    drop(stdin);
    let out = child.wait_with_output().expect("wait");
    let out = String::from_utf8(out.stdout).unwrap();
    assert!(out.contains("Node: alpha"), "{out}");
}
