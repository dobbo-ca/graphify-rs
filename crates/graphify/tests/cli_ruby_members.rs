//! D-266 (#562): Ruby constants and `attr_*` names answer a lookup only when nothing else does.

#![allow(clippy::disallowed_methods)] // no graphify-go twin

mod common;

use common::{TempDir, run_in};

#[test]
fn a_ruby_member_answers_only_when_nothing_else_does() {
    let d = TempDir::new();
    d.write(
        "a.rb",
        "class Repo\n  LIMIT = 5\n  attr_reader :go\n  attr_reader :only\n  Names = 1\nend\nclass Rate\n  RATE = 2\nend\n",
    );
    d.write(
        "b.rb",
        "def go\n  Repo.new\nend\ndef limit; go; end\ndef names; end\n",
    );
    let run = |args: &[&str]| run_in(d.path(), args, &[]);
    let ok = |args: &[&str]| {
        let r = run(args);
        assert_eq!(r.code, Some(0), "{args:?}: {} {}", r.stdout, r.stderr);
        r.stdout
    };
    ok(&["build", "."]);

    // the names that had an answer keep it
    let out = ok(&["def", "go"]);
    assert!(
        out.starts_with("b.rb:1") && out.lines().count() == 1,
        "{out}"
    );
    let out = ok(&["callers", "go"]);
    assert!(out.contains("b.rb:4  limit()"), "{out}");
    let out = ok(&["explain", "go"]);
    assert!(out.contains("go()"), "{out}");
    let out = ok(&["explain", "limit"]);
    assert!(out.contains("limit()"), "{out}");
    // a prefix, too
    let out = ok(&["explain", "Rep"]);
    assert!(out.contains("Repo") && !out.contains("ambiguous"), "{out}");
    ok(&["path", "limit", "Rat", "--undirected"]);
    ok(&["affected", "names"]);

    // the others now have one
    let out = ok(&["def", "LIMIT"]);
    assert!(out.contains("a.rb:2  LIMIT = 5"), "{out}");
    let out = ok(&["def", "Repo.go"]);
    assert!(out.contains("a.rb:3"), "{out}");
    let out = ok(&["explain", "Repo.only"]);
    assert!(out.contains("Repo.only"), "{out}");
    assert_eq!(ok(&["show", "RATE"]), "a.rb:8-8\n  RATE = 2\n");
    let out = ok(&["callers", "Repo"]);
    assert!(out.contains("b.rb:2  go()"), "{out}");
}
