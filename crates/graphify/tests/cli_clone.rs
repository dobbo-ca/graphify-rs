//! `graphify clone` (#415, D-460, D-461). `HOME` is inside a TempDir, and its `.gitconfig` sends
//! `https://github.com/` to a local directory, so no test reaches the network.

mod common;

use std::path::Path;
use std::process::Command;

use common::{Run, TempDir, graphify, write};

const URL: &str = "https://github.com/o/r";

fn run(t: &TempDir, args: &[&str]) -> Run {
    let out = graphify(args)
        .current_dir(t.join("."))
        .env("HOME", t.join("home"))
        .env("GIT_CONFIG_GLOBAL", t.join("home/.gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "file")
        .output()
        .expect("run graphify");
    Run {
        code: out.status.code(),
        stdout: String::from_utf8(out.stdout).expect("UTF-8"),
        stderr: String::from_utf8(out.stderr).expect("UTF-8"),
    }
}

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .status()
        .expect("run git")
        .success();
    assert!(ok, "git {args:?}");
}

fn commit(src: &Path, file: &str) {
    write(&src.join(file), "x\n");
    git(src, &["add", file]);
    git(src, &["commit", "-q", "-m", file]);
}

#[test]
fn rejects_parts_that_escape_and_dash_branches() {
    let t = TempDir::new();
    for url in [
        "https://github.com/../r",
        "https://github.com/o/..",
        "https://github.com/o/.",
        "https://github.com/o/...git",
        "git@github.com:./r",
        "https://example.com/o/r",
        "file:///tmp/github.com/owner/repo",
        "/tmp/github.com/owner/repo",
        "https://evil.example/github.com/owner/repo",
        "ssh://untrusted.example/github.com/owner/repo",
        "ext::sh -c touch% /tmp/pwned github.com/owner/repo",
        "https://github.com.evil.example/o/r",
        // D-460: curl reads the host of these as evil.example.
        "https://evil.example?@github.com/o/r",
        "https://evil.example#@github.com/o/r",
        // Python's `\s`, not only Go's.
        "https://a b@github.com/o/r",
        "https://a\u{b}b@github.com/o/r",
        "https://a\u{1f}b@github.com/o/r",
        "https://a\u{a0}b@github.com/o/r",
    ] {
        let r = run(&t, &["clone", url]);
        assert_eq!(r.code, Some(1), "{url}");
        assert_eq!(r.stderr, "graphify: not a recognised GitHub URL\n", "{url}");
    }
    let r = run(&t, &["clone", URL, "--branch", "--upload-pack=x"]);
    assert_eq!(r.code, Some(1));
    assert!(r.stderr.contains("invalid branch name"), "{}", r.stderr);
    assert!(!t.join("home/.graphify").exists());
}

// Upstream `test_clone_repo_accepts_valid_github_urls`.
#[test]
fn accepts_the_forms_of_a_github_url() {
    let t = TempDir::new();
    let prefixes = [
        "https://github.com/",
        "https://www.github.com/",
        "http://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
        "ssh://github.com/",
        "github.com:",
        "https://TOKEN@github.com/",
    ];
    let src = t.join("src/My-Org/next.js.git");
    std::fs::create_dir_all(&src).expect("src");
    git(&src, &["init", "-q", "-b", "main"]);
    commit(&src, "a");
    let mut config = format!("[url \"file://{}/\"]\n", t.join("src").display());
    for p in prefixes {
        config += &format!("\tinsteadOf = {p}\n");
    }
    std::fs::create_dir_all(t.join("home")).expect("home");
    write(&t.join("home/.gitconfig"), &config);
    let dest = t.join("home/.graphify/repos/My-Org/next.js");
    for p in prefixes {
        for end in ["", ".git"] {
            let r = run(&t, &["clone", &format!("{p}My-Org/next.js{end}")]);
            assert_eq!(r.code, Some(0), "{p}: {}", r.stderr);
            assert!(dest.join("a").exists(), "{p}");
            std::fs::remove_dir_all(&dest).expect("remove the clone");
        }
    }
}

#[test]
fn clones_pulls_and_refuses_a_hostile_config() {
    let t = TempDir::new();
    let src = t.join("src/o/r.git");
    std::fs::create_dir_all(&src).expect("src");
    git(&src, &["init", "-q", "-b", "main"]);
    commit(&src, "a");
    std::fs::create_dir_all(t.join("home")).expect("home");
    write(
        &t.join("home/.gitconfig"),
        &format!(
            "[url \"file://{}/\"]\n\tinsteadOf = https://github.com/\n",
            t.join("src").display()
        ),
    );
    let dest = t.join("home/.graphify/repos/o/r");

    let r = run(&t, &["clone", &format!("{URL}.git/"), "--branch", "main"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    let end = format!("Ready at: {0}\n{0}\n", dest.display());
    assert!(r.stdout.ends_with(&end), "{}", r.stdout);

    commit(&src, "b");
    let r = run(&t, &["clone", URL, "--branch", "main"]);
    assert_eq!((r.code, r.stderr.as_str()), (Some(0), ""));
    assert!(dest.join("b").exists());

    commit(&src, "c");
    git(&dest, &["config", "core.sshCommand", "false"]);
    let r = run(&t, &["clone", URL]);
    assert_eq!(r.code, Some(0));
    assert!(r.stderr.contains("core.sshcommand"), "{}", r.stderr);
    assert!(!dest.join("c").exists());

    // git appends to the reflog through a link, so a link anywhere under .git stops the pull.
    git(&dest, &["config", "--unset", "core.sshCommand"]);
    let victim = t.join("victim");
    write(&victim, "keep\n");
    let log = dest.join(".git/logs/HEAD");
    std::fs::remove_file(&log).expect("reflog");
    std::os::unix::fs::symlink(&victim, &log).expect("symlink");
    let r = run(&t, &["clone", URL]);
    assert_eq!(r.code, Some(0));
    assert!(r.stderr.contains(".git/logs/HEAD"), "{}", r.stderr);
    assert!(!dest.join("c").exists());
    assert_eq!(std::fs::read_to_string(&victim).expect("victim"), "keep\n");
}

#[test]
fn pulls_a_clone_with_the_keys_a_users_git_config_adds() {
    let t = TempDir::new();
    let src = t.join("src/o/r.git");
    std::fs::create_dir_all(&src).expect("src");
    git(&src, &["init", "-q", "-b", "main"]);
    commit(&src, "a");
    std::fs::create_dir_all(t.join("home")).expect("home");
    write(
        &t.join("home/.gitconfig"),
        &format!(
            "[url \"file://{}/\"]\n\tinsteadOf = https://github.com/\n\
             [clone]\n\tdefaultRemoteName = up\n[branch]\n\tautoSetupRebase = always\n",
            t.join("src").display()
        ),
    );
    let dest = t.join("home/.graphify/repos/o/r");

    let r = run(&t, &["clone", URL]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    // What the Git LFS filter writes.
    git(&dest, &["config", "lfs.repositoryformatversion", "0"]);
    git(
        &dest,
        &["config", "lfs.https://github.com/o/r.access", "basic"],
    );

    commit(&src, "b");
    let r = run(&t, &["clone", URL]);
    assert_eq!((r.code, r.stderr.as_str()), (Some(0), ""));
    assert!(dest.join("b").exists());
}

#[test]
fn takes_the_equals_form_of_its_options() {
    let t = TempDir::new();
    let src = t.join("src/o/r.git");
    std::fs::create_dir_all(&src).expect("src");
    git(&src, &["init", "-q", "-b", "main"]);
    commit(&src, "a");
    git(&src, &["checkout", "-q", "-b", "dev"]);
    commit(&src, "b");
    git(&src, &["checkout", "-q", "main"]);
    std::fs::create_dir_all(t.join("home")).expect("home");
    write(
        &t.join("home/.gitconfig"),
        &format!(
            "[url \"file://{}/\"]\n\tinsteadOf = https://github.com/\n",
            t.join("src").display()
        ),
    );
    let r = run(&t, &["clone", URL, "--branch=dev", "--out=here"]);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(t.join("here/b").exists(), "{}", r.stdout);
}

/// An option that is not read must not leave the clone of another branch or directory.
#[test]
fn an_unknown_argument_is_an_error() {
    let t = TempDir::new();
    for args in [&["--brnch=dev"][..], &["here"], &["--out"]] {
        let r = run(&t, &[&["clone", URL], args].concat());
        assert_eq!((r.code, r.stdout.as_str()), (Some(1), ""), "{args:?}");
    }
}
