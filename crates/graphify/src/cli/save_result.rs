//! Port of `save_result.go`: `save-result`.

use std::collections::hash_map::RandomState;
use std::ffi::{OsStr, OsString};
use std::hash::{BuildHasher, Hasher};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use gostd::strconv::quote;

use super::maintenance::{join_raw, mkdir_all, write_file};
use super::{Error, Out};
use crate::detect::go_lossy;

/// Go `memoryDirPath`: where the Q&A docs go, relative to the working directory.
pub(crate) const MEMORY_DIR_PATH: &str = "graphify-out/memory";

const USAGE: &str = "usage: graphify save-result --question Q (--answer A | --answer-file F) [--memory-dir D] [--type T] [--nodes N...] [--outcome useful|dead_end|corrected] [--correction TEXT]";

/// Go `cmdSaveResult`.
pub fn cmd_save_result(args: &[OsString], stdout: Out<'_>, _stderr: Out<'_>) -> Result<(), Error> {
    cmd_save_result_in(Path::new("."), args, stdout)
}

/// Go's `next` closure in `cmdSaveResult`: the flag's `=value`, else the next argument.
fn value(args: &[String], i: &mut usize, name: &str, val: Option<&str>) -> Result<String, Error> {
    if let Some(v) = val {
        return Ok(v.to_string());
    }
    if *i + 1 >= args.len() {
        return Err(Error::Msg(format!("{name} needs a value\n{USAGE}")));
    }
    *i += 1;
    Ok(args[*i].clone())
}

/// The bytes of the value [`value`] just read from `args[i]`, for a path: the Go string is the
/// raw bytes (#382).
fn raw(args: &[OsString], i: usize, inline: bool) -> PathBuf {
    let b = args[i].as_bytes();
    let start = match b.iter().position(|&c| c == b'=') {
        Some(eq) if inline => eq + 1,
        _ => 0,
    };
    PathBuf::from(OsStr::from_bytes(&b[start..]))
}

/// Go `cmdSaveResult` with the working directory replaced by `cwd`, so a test does not
/// `set_current_dir` (Go's `t.Chdir`, process-global, races the other tests). `cmd_save_result` is
/// this with `.`.
fn cmd_save_result_in(cwd: &Path, args: &[OsString], stdout: Out<'_>) -> Result<(), Error> {
    let strs: Vec<String> = args
        .iter()
        .map(|a| go_lossy(a.as_encoded_bytes()))
        .collect();
    let (mut question, mut answer, mut correction, mut outcome) =
        (String::new(), String::new(), String::new(), String::new());
    let mut query_type = "query".to_string();
    let (mut answer_file, mut memory_dir) = (PathBuf::new(), PathBuf::from(MEMORY_DIR_PATH));
    let mut nodes: Vec<String> = Vec::new();
    let mut i = 0;
    while i < strs.len() {
        let a = &strs[i];
        let (name, val) = match a.find('=') {
            Some(eq) if a.starts_with("--") && eq > 0 => (&a[..eq], Some(&a[eq + 1..])),
            _ => (a.as_str(), None),
        };
        match name {
            "--question" => question = value(&strs, &mut i, name, val)?,
            "--answer" => answer = value(&strs, &mut i, name, val)?,
            "--answer-file" => {
                value(&strs, &mut i, name, val)?;
                answer_file = raw(args, i, val.is_some());
            }
            "--memory-dir" => {
                value(&strs, &mut i, name, val)?;
                memory_dir = raw(args, i, val.is_some());
            }
            "--type" => query_type = value(&strs, &mut i, name, val)?,
            "--outcome" => outcome = value(&strs, &mut i, name, val)?,
            "--correction" => correction = value(&strs, &mut i, name, val)?,
            // variadic: every following non-flag argument is a node id
            "--nodes" => match val {
                Some(v) => nodes.push(v.to_string()),
                None => {
                    while i + 1 < strs.len() && !strs[i + 1].starts_with("--") {
                        i += 1;
                        nodes.push(strs[i].clone());
                    }
                }
            },
            _ => {
                return Err(Error::Msg(format!(
                    "unknown flag {}\n{USAGE}",
                    quote(args[i].as_encoded_bytes())
                )));
            }
        }
        i += 1;
    }
    if question.is_empty() {
        return Err(Error::Msg(format!("--question is required\n{USAGE}")));
    }
    // Upstream (#411, cli.py:2465-2468): the file's stripped text overrides --answer.
    let in_cwd = |p: &Path| {
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            join_raw(cwd, p)
        }
    };
    if !answer_file.as_os_str().is_empty() {
        let text = std::fs::read_to_string(in_cwd(&answer_file)).map_err(|e| {
            let shown = go_lossy(answer_file.as_os_str().as_bytes());
            Error::Msg(format!("--answer-file {shown}: {e}"))
        })?;
        answer = gostd::strings::trim_space(&text).to_string();
    } else if answer.is_empty() {
        return Err(Error::Msg(format!(
            "--answer or --answer-file is required\n{USAGE}"
        )));
    }
    if !outcome.is_empty() && !["useful", "dead_end", "corrected"].contains(&outcome.as_str()) {
        return Err(Error::Msg(format!(
            "--outcome must be one of useful, dead_end, corrected (got {})",
            quote(outcome.as_bytes())
        )));
    }

    let dir = in_cwd(&memory_dir);
    let nodes: Vec<&str> = nodes.iter().map(String::as_str).collect();
    let path = save_result(
        &dir,
        &question,
        &answer,
        &query_type,
        &outcome,
        &correction,
        &nodes,
    )?;
    w!(
        stdout,
        "Saved to {}\n",
        go_lossy(path.as_os_str().as_encoded_bytes())
    )
}

/// Go `saveResult`: writes the memory doc into `dir` and returns its path.
fn save_result(
    dir: &Path,
    question: &str,
    answer: &str,
    query_type: &str,
    outcome: &str,
    correction: &str,
    nodes: &[&str],
) -> Result<PathBuf, Error> {
    mkdir_all(dir)?;
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (y, mo, d) = civil_from_days((secs / 86_400) as i64);
    let (h, mi, s) = (secs % 86_400 / 3600, secs % 3600 / 60, secs % 60);
    // The second-granularity stamp plus the slug is not unique: the random suffix makes every
    // save its own file (upstream 2f743ae). Go reads crypto/rand; a fresh std `RandomState` is
    // randomly keyed per thread and its key moves on every call, which is enough for a name.
    let rnd = RandomState::new().build_hasher().finish() as u32;
    let name = format!(
        "query_{y:04}{mo:02}{d:02}_{h:02}{mi:02}{s:02}_{rnd:08x}_{}.md",
        slugify(question)
    );
    let path = join_raw(dir, Path::new(&name));

    let mut b = String::from("---\n");
    b += &format!("type: {}\n", yaml_str(query_type));
    let date = format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z");
    b += &format!("date: {}\n", yaml_str(&date));
    b += &format!("question: {}\n", yaml_str(question));
    b += "contributor: \"graphify\"\n";
    if !outcome.is_empty() {
        b += &format!("outcome: {}\n", yaml_str(outcome));
    }
    if !correction.is_empty() {
        b += &format!("correction: {}\n", yaml_str(correction));
    }
    if !nodes.is_empty() {
        let quoted: Vec<String> = nodes.iter().take(10).map(|n| yaml_str(n)).collect();
        b += &format!("source_nodes: [{}]\n", quoted.join(", "));
    }
    b += "---\n\n";
    b += &format!("# Q: {question}\n\n## Answer\n\n{answer}\n");
    if !outcome.is_empty() || !correction.is_empty() {
        b += "\n## Outcome\n\n";
        if !outcome.is_empty() {
            b += &format!("- Signal: {outcome}\n");
        }
        if !correction.is_empty() {
            b += &format!("- Correction: {correction}\n");
        }
    }
    if !nodes.is_empty() {
        b += "\n## Source Nodes\n\n";
        for n in nodes {
            b += &format!("- {n}\n");
        }
    }
    let path = PathBuf::from(path);
    write_file(&path, b.as_bytes(), 0o644)?;
    Ok(path)
}

/// Howard Hinnant's `civil_from_days`: the UTC `(year, month, day)` of a day count since 1970.
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Go `yamlStr`: `s` as a YAML double-quoted scalar, its control characters dropped.
fn yaml_str(s: &str) -> String {
    let s = crate::security::sanitize_label(s)
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!("\"{s}\"")
}

/// Go `slugify`: `[^0-9a-zA-Z_]+` to `_` over the lowercased question, at most 50 bytes, `_`
/// trimmed.
fn slugify(q: &str) -> String {
    let mut s = String::new();
    let mut run = false;
    for c in gostd::strings::to_lower(q).chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            s.push(c);
            run = false;
        } else if !run {
            s.push('_');
            run = true;
        }
    }
    s.truncate(50); // ASCII only, so any byte is a char boundary
    s.trim_matches('_').to_string()
}

#[cfg(test)]
#[path = "tests/save_result.rs"]
mod save_result_tests;
