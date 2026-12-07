//! Port of graphify-go `internal/langfamily/langfamily_rake_test.go`.

use crate::langfamily::{cross, of};

/// .rake is plain Ruby: it must join the ruby interop family so a call in a .rake file can bind
/// to a .rb definition, but not to a different-family def (#1784).
#[test]
fn test_rake_is_ruby_family() {
    assert_eq!(of("tasks/build.rake"), "ruby", "of(.rake)");
    assert!(
        !cross("a.rake", "b.rb"),
        ".rake and .rb must be the same (ruby) family — a cross-resolve must not be blocked"
    );
    assert!(
        cross("a.rake", "b.go"),
        ".rake and .go must be different families — a name collision must be blocked"
    );
}

/// D-160 (upstream #5247): the extensions upstream `_LANG_FAMILY_BY_EXT` knows join their family,
/// so a Python import never binds to a Dart file and a Swift call may bind to Objective-C.
#[test]
fn test_upstream_family_extensions() {
    assert!(cross("app/controller.py", "lib/app.dart"));
    assert!(!cross("lib/main.dart", "lib/app.dart"));
    assert!(!cross("a.swift", "b.m"));
    assert!(!cross("a.kt", "b.gradle"));
    assert!(!cross("a.cs", "b.cshtml"));
    assert!(cross("a.go", "b.sql"));
    for (f, fam) in [
        ("a.cu", "native"),
        ("a.groovy", "jvm"),
        ("a.vb", "dotnet"),
        ("a.php5", "php"),
        ("a.luau", "lua"),
        ("a.cbl", "cobol"),
        ("a.hrl", "erlang"),
        ("a.exs", "elixir"),
        ("a.psm1", "powershell"),
        ("a.sol", "solidity"),
        ("a.liquid", "liquid"),
        ("a.r", "r"),
    ] {
        assert_eq!(of(f), fam, "{f}");
    }
}
