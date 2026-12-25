//! Upstream graphify v0.9.107 `tests/test_security.py` and
//! `tests/test_frontmatter_and_ssrf_hardening.py`: the cases that hold for graphify-go, with
//! Go's error texts. Not ported (Go differs or has no such function): `safe_fetch*`,
//! `sanitize_metadata*`, `redact_secrets*`, embedded credentials, ports 0 and 65536 (Go's
//! `url.Parse` takes any digits), the accept cases (they need DNS for example.com), the default
//! graph base, `sanitize_label(None)`, the monkeypatched stat error, `239.1.1.1` (Go blocks only
//! link-local multicast), and the Obsidian/YAML helpers.

use std::net::IpAddr;

use crate::security::security::{check_size, is_blocked_ip, max_graph_file_bytes_from};
use crate::security::{MAX_GRAPH_FILE_BYTES, sanitize_label, validate_graph_path, validate_url};
use crate::testutil::TempDir;

fn err_text(r: Result<(), crate::security::Error>) -> String {
    r.expect_err("want an error").to_string()
}

#[test]
fn validate_url_rejects_schemes() {
    for (url, scheme) in [
        ("file:///etc/passwd", "file"),
        ("ftp://files.example.com/data.zip", "ftp"),
        ("data:text/html,<script>alert(1)</script>", "data"),
        ("//no-scheme.example.com", ""),
    ] {
        assert_eq!(
            err_text(validate_url(url)),
            format!("blocked URL scheme \"{scheme}\" - only http and https are allowed"),
            "{url}"
        );
    }
}

#[test]
fn validate_url_rejects_missing_hostname() {
    for url in [
        "http://",
        "https://",
        "http:///etc/passwd",
        "https:///example.com/path",
    ] {
        assert_eq!(
            err_text(validate_url(url)),
            format!("URL \"{url}\" has no host")
        );
    }
}

#[test]
fn validate_url_rejects_invalid_port() {
    let url = "http://example.com:abc/path";
    assert_eq!(
        err_text(validate_url(url)),
        format!("invalid URL \"{url}\": parse \"{url}\": invalid port \":abc\" after host")
    );
}

#[test]
fn validate_graph_path_cases() {
    let tmp = TempDir::new();
    let base = tmp.join("graphify-out");
    std::fs::create_dir(&base).unwrap();
    let base_s = base.to_str().unwrap();
    // allows inside base: the absolute path comes back
    let graph = tmp.write("graphify-out/graph.json", b"{}");
    assert_eq!(
        validate_graph_path(graph.to_str().unwrap(), base_s).unwrap(),
        graph.to_str().unwrap()
    );
    // blocks traversal
    let evil = format!("{base_s}/../etc_passwd");
    let e = validate_graph_path(&evil, base_s).unwrap_err().to_string();
    assert_eq!(
        e,
        format!("path \"{evil}\" escapes the allowed directory {base_s}")
    );
    // requires base to exist
    let missing_base = tmp.join("nope");
    let mb = missing_base.to_str().unwrap();
    let e = validate_graph_path(&format!("{mb}/graph.json"), mb)
        .unwrap_err()
        .to_string();
    assert_eq!(e, format!("graph base directory does not exist: {mb}"));
    // the file must exist
    let missing = format!("{base_s}/missing.json");
    let e = validate_graph_path(&missing, base_s)
        .unwrap_err()
        .to_string();
    assert_eq!(e, format!("graph file not found: {missing}"));
}

#[test]
fn sanitize_label_cases() {
    // no HTML escaping
    assert_eq!(sanitize_label("<script>"), "<script>");
    assert_eq!(sanitize_label("foo & bar"), "foo & bar");
    assert_eq!(sanitize_label("hello\x00\x1fworld"), "helloworld");
    assert_eq!(sanitize_label(&"a".repeat(300)).len(), 256);
    assert_eq!(sanitize_label("MyClass"), "MyClass");
    assert_eq!(sanitize_label("extract_python"), "extract_python");
}

#[test]
fn graph_size_cap_default_is_512_mib() {
    assert_eq!(MAX_GRAPH_FILE_BYTES, 512 * 1024 * 1024);
}

#[test]
fn max_graph_bytes_parse() {
    const G: i64 = 1024 * 1024 * 1024;
    let cases: &[(Option<&str>, i64)] = &[
        (None, MAX_GRAPH_FILE_BYTES),
        (Some("   "), MAX_GRAPH_FILE_BYTES),
        (Some("671088640"), 671_088_640),
        (Some("640MB"), 640 * 1024 * 1024),
        (Some("2GB"), 2 * G),
        (Some("3gb"), 3 * G),
        (Some("5 GB"), 5 * G),
        (Some("not-a-number"), MAX_GRAPH_FILE_BYTES),
        (Some("1.5GB"), MAX_GRAPH_FILE_BYTES),
        (Some("0x10"), MAX_GRAPH_FILE_BYTES),
        (Some("640KB"), MAX_GRAPH_FILE_BYTES),
        (Some("0"), MAX_GRAPH_FILE_BYTES),
        (Some("-1"), MAX_GRAPH_FILE_BYTES),
        (Some("-4GB"), MAX_GRAPH_FILE_BYTES),
    ];
    for &(env, want) in cases {
        assert_eq!(max_graph_file_bytes_from(env), want, "{env:?}");
    }
}

#[test]
fn graph_size_cap_cases() {
    let tmp = TempDir::new();
    let p = tmp.write("graph.json", b"AAAAAAAAAAAAAAAA"); // 16 bytes
    assert!(
        check_size(&p, MAX_GRAPH_FILE_BYTES).is_ok(),
        "under the limit"
    );
    assert_eq!(
        check_size(&p, 8).unwrap_err().to_string(),
        format!("graph file {} is 16 bytes, exceeds 8-byte cap", p.display())
    );
    assert!(check_size(&p, 16).is_ok(), "equal to the cap passes");
    assert!(check_size(&p, 15).is_err(), "one byte over fails");
    assert!(
        check_size(&tmp.join("does_not_exist.json"), 8).is_ok(),
        "a missing file is the caller's concern"
    );
}

/// test_ip_is_blocked_rejects_multicast_and_unspecified, the rows that hold for Go.
#[test]
fn ip_blocklist() {
    for bad in [
        "224.0.0.1",
        "ff02::1",
        "0.0.0.0",
        "::",
        "127.0.0.1",
        "10.1.2.3",
        "169.254.169.254",
        "100.64.0.1",
    ] {
        assert!(
            is_blocked_ip(bad.parse::<IpAddr>().unwrap()),
            "{bad} should be blocked"
        );
    }
    for good in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111", "239.1.1.1"] {
        assert!(
            !is_blocked_ip(good.parse::<IpAddr>().unwrap()),
            "{good} should pass"
        );
    }
}

// ── redact_secrets (D-108, graphify 0.9.126 #4566/#4647) ──────────────────────

#[test]
fn redact_secrets_each_shape() {
    use crate::security::redact_secrets;
    let cases: &[(&str, &str)] = &[
        (
            "https://admin:hunter2@example.com/x",
            "https://[redacted]@example.com/x",
        ),
        ("postgres://u:p@ss@db/x", "postgres://[redacted]@db/x"),
        (
            "token ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZabcdef123456 end",
            "token [redacted] end",
        ),
        ("gho_ABCDEFGHIJKLMNOPQRSTUVWXYZabcdef123456", "[redacted]"),
        ("ghs_ABCDEFGHIJKLMNOPQRSTUVWXYZabcdef123456", "[redacted]"),
        (
            "MY_ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZabcdef123456",
            "MY_[redacted]",
        ),
        (
            "github_pat_11ABCDEFG0123456789_abcdefghijklmnopqrstuvwxyz",
            "[redacted]",
        ),
        ("key AKIAIOSFODNN7EXAMPLE here", "key [redacted] here"),
        ("ASIAIOSFODNN7EXAMPLE", "[redacted]"),
        (concat!("xo", "xb-123456789012-abcdefghijkl"), "[redacted]"),
        (concat!("xo", "xp-123456789012-abcdefghijkl"), "[redacted]"),
        (concat!("xo", "xe-1-abcdefghijklmnop"), "[redacted]"),
        (concat!("xo", "xe.xoxp-1-abcdefghijklmnop"), "[redacted]"),
        ("sk_live_abcdefghij1234567890", "[redacted]"),
        ("sk_test_abcdefghij1234567890", "[redacted]"),
        ("sk-abcdefghijklmnopqrstuvwxyz0123", "[redacted]"),
        ("key sk-proj-a1a1a1a1a1a1a1a1a1a1a1a1", "key [redacted]"),
        ("https://svc:ab/cd@host", "https://[redacted]@host"),
        (
            "redis://:s3cretpass@cache.internal",
            "redis://[redacted]@cache.internal",
        ),
        (
            "sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            "[redacted]",
        ),
        ("AIzaSyA-abcdefghijklmnopqrstuvwxyz01234", "[redacted]"),
        (
            "jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.abc_def-123 x",
            "jwt [redacted] x",
        ),
        ("short eyJhbGci.eyJzdWIi. x", "short [redacted] x"),
        (
            "Authorization: Bearer abcdefghijklmnopqrstuvwxyz0123456789",
            "Authorization: Bearer [redacted]",
        ),
        ("bearer abcdefghijklmnop", "bearer [redacted]"),
        (
            "a -----BEGIN RSA PRIVATE KEY-----\nMIIEow\nabc\n-----END RSA PRIVATE KEY----- b",
            "a [redacted] b",
        ),
        ("-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBg", "[redacted]"),
    ];
    for &(input, want) in cases {
        assert_eq!(redact_secrets(input), want, "redact_secrets({input:?})");
    }
}

#[test]
fn redact_secrets_keeps_benign_text() {
    use crate::security::redact_secrets;
    for s in [
        "commit 3f2a9c1d4e5b6a7c8d9e0f1a2b3c4d5e6f7a8b9c fixed it",
        "id 123e4567-e89b-12d3-a456-426614174000",
        "https://example.com/a/b?x=1#frag",
        "mail me at bob@example.com",
        "Bearer short",
        "the bearer of bad news",
        "ghp_short and sk-short and AKIA123",
        "# NOTE: use the sk-learn-compatible-estimator-wrapper here",
        "chunked processing because the dataset exceeds RAM",
    ] {
        assert_eq!(redact_secrets(s), s);
    }
}

/// #371: the texts that let a pattern run miss no shape of it.
#[test]
fn redact_secrets_runs_for_every_token_prefix() {
    use crate::security::redact_secrets;
    let tail = "0A1B2C3D4E5F6G7H";
    for head in ["AKIA", "ASIA"] {
        assert_eq!(redact_secrets(&format!("x {head}{tail}")), "x [redacted]");
    }
    let tail = "0a1b2c3d4e5f6g7h8i9j0a1b2c3d4e5f6g7";
    for head in [
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "xoxa-",
        "xoxe-",
        "xoxe.xoxb-",
        "sk_live_",
        "sk_test_",
        "rk_live_",
        "rk_test_",
        "AIza",
        "sk-",
        "eyJhbGci.eyJzdWIi.",
    ] {
        assert_eq!(
            redact_secrets(&format!("x {head}{tail}")),
            "x [redacted]",
            "{head}"
        );
    }
    for head in ["Bearer", "bearer", "BEARER", "bEaReR"] {
        let got = redact_secrets(&format!("{head} {tail}"));
        assert_eq!(got, format!("{head} [redacted]"));
    }
    let pem = "a\n-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----\nb";
    assert_eq!(redact_secrets(pem), "a\n[redacted]\nb");
}
