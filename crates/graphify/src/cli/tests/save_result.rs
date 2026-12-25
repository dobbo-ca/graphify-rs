//! Port of `save_result_test.go` (3 tests). `maintenance_test.go` and `save_result_test.go` name
//! "golang" in the test map only because of `.go` file names and `query.Load` in strings: neither
//! parses Go source, so these need no grammar. `t.Chdir` becomes `cmd_save_result_in(cwd, ..)`.

use super::{MEMORY_DIR_PATH, cmd_save_result_in, save_result};
use crate::cli::maintenance::maint_util::{args, must, names};
use crate::testutil::TempDir;

// Covers the frontmatter, body sections and the unique filename of a saved Q&A result.
#[test]
fn test_save_result_writes_memory_doc() {
    let base = TempDir::new();
    let dir = base.join("memory");
    let q = r#"Where is "Load" defined?"#;
    let path = must(
        "save_result",
        save_result(
            &dir,
            q,
            "In internal/query.",
            "query",
            "useful",
            "it was query.Load",
            &["Load()", "query.go"],
        ),
    );
    let got = std::fs::read_to_string(&path).unwrap();
    for want in [
        r#"question: "Where is \"Load\" defined?""#,
        r#"type: "query""#,
        r#"contributor: "graphify""#,
        r#"outcome: "useful""#,
        r#"correction: "it was query.Load""#,
        r#"source_nodes: ["Load()", "query.go"]"#,
        "## Answer\n\nIn internal/query.",
        "- Signal: useful",
        "- Correction: it was query.Load",
        "## Source Nodes\n\n- Load()\n- query.go",
    ] {
        assert!(
            got.contains(want),
            "saved doc missing {want:?}; got:\n{got}"
        );
    }
    let name = path.file_name().unwrap().to_str().unwrap();
    assert!(
        name.starts_with("query_") && name.ends_with("_where_is_load_defined.md"),
        "filename = {name:?}, want query_<ts>_<hex>_<slug>.md"
    );

    // A second save of the same question in the same second is its own file.
    let other = must(
        "save_result",
        save_result(&dir, q, "again", "query", "", "", &[]),
    );
    assert_ne!(
        other,
        path,
        "concurrent saves collided on {}",
        path.display()
    );
}

// Keeps a minimal save minimal.
#[test]
fn test_save_result_omits_optional_sections() {
    let dir = TempDir::new();
    let path = must(
        "save_result",
        save_result(dir.path(), "q?", "a", "query", "", "", &[]),
    );
    let body = std::fs::read_to_string(path).unwrap_or_default();
    for unwanted in [
        "outcome:",
        "correction:",
        "source_nodes:",
        "## Outcome",
        "## Source Nodes",
    ] {
        assert!(
            !body.contains(unwanted),
            "minimal save contains {unwanted:?}:\n{body}"
        );
    }
}

// Covers argument parsing, including the variadic --nodes list and the required/validated flags.
#[test]
fn test_cmd_save_result_flags() {
    let cwd = TempDir::new();
    let mut out = Vec::<u8>::new();

    must(
        "cmd_save_result",
        cmd_save_result_in(
            cwd.path(),
            &args(&[
                "--question",
                "How?",
                "--answer=Like this",
                "--nodes",
                "a()",
                "b()",
                "--outcome",
                "dead_end",
            ]),
            &mut out,
        ),
    );
    let mem = cwd.join(MEMORY_DIR_PATH);
    let entries = names(&mem).unwrap_or_default();
    assert_eq!(
        entries.len(),
        1,
        "ReadDir({MEMORY_DIR_PATH}) = {entries:?}; want 1 file"
    );
    let body = std::fs::read_to_string(mem.join(&entries[0])).unwrap_or_default();
    assert!(
        body.contains(r#"source_nodes: ["a()", "b()"]"#) && body.contains("Like this"),
        "unexpected doc:\n{body}"
    );

    for a in [
        &["--answer", "a"][..],
        &["--question", "q"],
        &["--question", "q", "--answer", "a", "--outcome", "maybe"],
        &["--question", "q", "--answer", "a", "--bogus"],
        &["--question"],
    ] {
        let r = cmd_save_result_in(cwd.path(), &args(a), &mut out);
        assert!(r.is_err(), "cmd_save_result({a:?}) = Ok, want error");
    }
}

// #411 (upstream cli.py:2451-2480): --answer-file reads the answer (stripped) and overrides
// --answer; --memory-dir picks the write dir; one of --answer and --answer-file is required.
#[test]
fn test_cmd_save_result_answer_file_and_memory_dir() {
    let cwd = TempDir::new();
    let mut out = Vec::<u8>::new();
    std::fs::write(cwd.join("a.txt"), "line1\nline2\n").unwrap();
    must(
        "cmd_save_result",
        cmd_save_result_in(
            cwd.path(),
            &args(&[
                "--question",
                "q",
                "--answer",
                "ignored",
                "--answer-file",
                "a.txt",
            ]),
            &mut out,
        ),
    );
    let mem = cwd.join(MEMORY_DIR_PATH);
    let entries = names(&mem).unwrap_or_default();
    assert_eq!(entries.len(), 1, "{entries:?}");
    let body = std::fs::read_to_string(mem.join(&entries[0])).unwrap_or_default();
    assert!(
        body.contains("## Answer\n\nline1\nline2\n") && !body.contains("ignored"),
        "unexpected doc:\n{body}"
    );

    let abs = TempDir::new();
    for (dir, want) in [
        ("m", cwd.join("m")),
        (abs.path().to_str().unwrap(), abs.path().to_path_buf()),
    ] {
        must(
            "cmd_save_result",
            cmd_save_result_in(
                cwd.path(),
                &args(&["--question", "q", "--answer", "a", "--memory-dir", dir]),
                &mut out,
            ),
        );
        assert_eq!(
            names(&want).unwrap_or_default().len(),
            1,
            "--memory-dir {dir}"
        );
    }

    let r = cmd_save_result_in(cwd.path(), &args(&["--question", "q"]), &mut out);
    let Err(e) = r else {
        panic!("no answer: Ok, want error")
    };
    assert!(
        e.to_string()
            .starts_with("--answer or --answer-file is required"),
        "{e}"
    );
}

/// #382: a `--memory-dir` that is not UTF-8 is used as its bytes, not as its U+FFFD form. APFS
/// refuses such a name, so only the wrong directory is asserted absent.
#[test]
fn test_save_result_keeps_non_utf8_memory_dir() {
    use std::os::unix::ffi::OsStrExt;
    let cwd = TempDir::new();
    let mut a = args(&["--question", "q", "--answer", "a", "--memory-dir"]);
    a.push(std::ffi::OsStr::from_bytes(b"mem\xff").to_os_string());
    let _ = cmd_save_result_in(cwd.path(), &a, &mut Vec::new());
    assert!(!cwd.path().join("mem\u{fffd}").exists());
}

// Newlines and long values survive the frontmatter; LESSONS.md keeps each on one line.
#[test]
fn test_save_result_keeps_newlines_and_long_text() {
    let base = TempDir::new();
    let memory_dir = base.join("memory");
    let correction = format!("do not use Auth\n## {}THE END", "word ".repeat(80));
    let path = must(
        "save_result",
        save_result(
            &memory_dir,
            "a\nb",
            "x",
            "query",
            "corrected",
            &correction,
            &[],
        ),
    );
    let got = std::fs::read_to_string(&path).unwrap();
    assert!(got.contains(r#"question: "a\nb""#), "{got}");
    let out = base.join("LESSONS.md");
    let o = crate::reflect::Options {
        memory_dir,
        out: out.clone(),
        graph: None,
        half_life_days: 30.0,
        min_corroboration: 2,
    };
    crate::reflect::reflect(&o).unwrap();
    let md = std::fs::read_to_string(out).unwrap();
    let want = format!("- \"a b\" → {}\n", correction.replace('\n', " "));
    assert!(md.contains(&want), "{md}");
}
