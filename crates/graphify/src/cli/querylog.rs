//! Upstream `querylog.py` (#444): an opt-in, append-only JSONL log of queries. Off unless
//! `GRAPHIFY_QUERY_LOG=<path>` or `GRAPHIFY_QUERY_LOG_ENABLE=1` is set, and
//! `GRAPHIFY_QUERY_LOG_DISABLE=1` wins. `GRAPHIFY_QUERY_LOG_RESPONSES=1` adds the full answer.
//! A log that cannot be written is ignored.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use gostd::json::{Encoder, Value};
use gostd::regexp::Regexp;
use gostd::strings::trim_space;

use super::save_result::civil_from_days;

fn flag(name: &str) -> bool {
    std::env::var(name)
        .is_ok_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn log_path() -> Option<PathBuf> {
    if flag("GRAPHIFY_QUERY_LOG_DISABLE") {
        return None;
    }
    // D-467: with no HOME these paths would be relative, so inside the scanned repository.
    let home = || {
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty());
        home.map(PathBuf::from)
    };
    let over = std::env::var_os("GRAPHIFY_QUERY_LOG").unwrap_or_default();
    let over = over.to_string_lossy();
    let over = trim_space(&over);
    if !over.is_empty() {
        return match over.strip_prefix("~/") {
            Some(rest) => Some(home()?.join(rest)),
            None => Some(PathBuf::from(over)),
        };
    }
    if !flag("GRAPHIFY_QUERY_LOG_ENABLE") {
        return None;
    }
    Some(home()?.join(".cache/graphify-queries.log"))
}

/// The fields of a traversal record.
pub(super) fn traversal(
    dfs: bool,
    depth: i64,
    budget: i64,
    started: Instant,
) -> Vec<(&'static str, Value)> {
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    vec![
        (
            "mode",
            Value::String(if dfs { "dfs" } else { "bfs" }.to_string()),
        ),
        ("depth", Value::Number(depth as f64)),
        ("token_budget", Value::Number(budget as f64)),
        ("duration_ms", Value::Number((ms * 1000.0).round() / 1000.0)),
    ]
}

/// Appends one record. `nodes` is read from `result`'s "N nodes found" when `None`.
pub(super) fn log_query(
    kind: &str,
    question: &str,
    corpus: &Path,
    result: Option<&str>,
    nodes: Option<usize>,
    extra: Vec<(&str, Value)>,
) {
    let Some(path) = log_path() else {
        return;
    };
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = since.as_secs();
    let (y, mo, d) = civil_from_days((secs / 86_400) as i64);
    let (h, mi, s) = (secs % 86_400 / 3600, secs % 3600 / 60, secs % 60);
    let ts = format!(
        "{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{:06}+00:00",
        since.subsec_micros()
    );
    let corpus = std::fs::canonicalize(corpus).unwrap_or_else(|_| corpus.to_path_buf());
    let nodes = nodes.map(|n| n as f64).or_else(|| {
        let re = Regexp::must_compile(r"(\d+)\s+nodes?\s+found");
        re.find_string_submatch(result?)?[1]?.parse().ok()
    });
    let text = |s: &str| Value::String(s.to_string());
    let mut rec: BTreeMap<String, Value> = [
        ("ts", text(&ts)),
        ("kind", text(kind)),
        ("question", text(question)),
        ("corpus", text(&corpus.to_string_lossy())),
        ("nodes_returned", nodes.map_or(Value::Null, Value::Number)),
    ]
    .into_iter()
    .chain(extra)
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    if let Some(r) = result {
        let chars = Value::Number(r.chars().count() as f64);
        rec.insert("result_chars".to_string(), chars);
        if flag("GRAPHIFY_QUERY_LOG_RESPONSES") {
            rec.insert("response".to_string(), text(r));
        }
    }
    let mut line = Vec::new();
    let mut enc = Encoder::new(&mut line);
    enc.set_escape_html(false);
    if enc.encode(&Value::Object(rec)).is_err() {
        return;
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut f) = std::fs::File::options()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = f.write_all(&line);
    }
}
