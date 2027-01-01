//! Bitemporal history of graph.json: port of upstream graphify 0.9.139 `bitemporal.py`.
//!
//! The store is `graphify-out/history.json` (schema `bitemporal-1`). Each node id and each edge
//! key (`source\x1ftarget\x1frelation`) holds a list of versions with a valid-time interval
//! (when the fact was true in the code), a transaction-time interval (when graphify believed
//! it) and, for an ingest with a commit, a commit-ordinal interval. Nothing is deleted: a
//! replaced version only has an interval closed. The file is input from disk, so nothing in it
//! is trusted. No graphify-go twin.

#![allow(clippy::disallowed_methods)] // no graphify-go twin: Go string semantics buy nothing

pub(crate) mod sqlite;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use gostd::json::Value;

use crate::cli::save_result::civil_from_days;

pub(crate) const SCHEMA: &str = "bitemporal-1";
const SEP: char = '\u{1f}';
/// Attributes that are bookkeeping, not facts. `source_location` moves when code above does,
/// and clustering renumbers `community` when any file changes.
const NODE_SKIP: [&str; 7] = [
    "_origin",
    "_src",
    "_tgt",
    "community",
    "community_name",
    "id",
    "source_location",
];
const EDGE_SKIP: [&str; 6] = [
    "_origin",
    "_src",
    "_tgt",
    "source",
    "target",
    "source_location",
];
const LOC: &str = "source_location";

pub(crate) type Obj = BTreeMap<String, Value>;
type Bucket = BTreeMap<String, Vec<Obj>>;

#[derive(Default)]
pub(crate) struct History {
    /// Top-level keys of the file that this version does not know; a save keeps them.
    extra: Obj,
    nodes: Bucket,
    edges: Bucket,
    commits: Vec<Obj>,
}

/// Which versions a query sees.
pub(crate) enum View {
    /// As the graph stood at this commit ordinal.
    Commit(i64),
    /// At these normalized valid and transaction instants.
    At { valid: String, tx: String },
    /// Both intervals open.
    Live,
}

#[derive(Default)]
pub(crate) struct Report {
    pub added: usize,
    pub reappeared: usize,
    pub revised: usize,
    pub superseded: usize,
    pub unchanged: usize,
    pub relocated: usize,
    pub tombstoned: usize,
    pub kept: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Policy {
    TxLatest,
    Confidence,
    ValidLatest,
}

impl Policy {
    pub(crate) fn parse(s: &str) -> Option<Policy> {
        match s {
            "tx-latest" => Some(Policy::TxLatest),
            "confidence" => Some(Policy::Confidence),
            "valid-latest" => Some(Policy::ValidLatest),
            _ => None,
        }
    }
}

pub(crate) struct Ingest<'a> {
    /// Both normalized ([`normalize`]).
    pub valid: &'a str,
    pub tx: &'a str,
    pub commit: Option<&'a str>,
    pub policy: Policy,
    /// The graph is a whole snapshot: a fact it lacks is gone.
    pub full: bool,
}

// ---- timestamps ----

/// `s` (ISO 8601, no zone means UTC) as `YYYY-MM-DDTHH:MM:SS[.f]+00:00`, so that text order is
/// time order. Digits past microseconds are kept. `None` if `s` is not a timestamp.
pub(crate) fn normalize(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let num = |i: usize, n: usize| -> Option<i64> {
        let t = b.get(i..i + n)?;
        t.iter()
            .all(u8::is_ascii_digit)
            .then(|| t.iter().fold(0, |acc, c| acc * 10 + i64::from(c - b'0')))
    };
    let at = |i: usize, c: u8| b.get(i) == Some(&c);
    let (y, mo, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let month_len = match mo {
        2 => 28 + i64::from(leap),
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if !at(4, b'-') || !at(7, b'-') || !(1..=12).contains(&mo) || !(1..=month_len).contains(&d) {
        return None;
    }
    let (mut h, mut mi, mut sec, mut frac, mut off) = (0, 0, 0, "", 0);
    let mut i = 10;
    if i < b.len() {
        if !matches!(b[i], b'T' | b't' | b' ') {
            return None;
        }
        h = num(11, 2)?;
        i = 13;
        if at(i, b':') {
            mi = num(i + 1, 2)?;
            i += 3;
            if at(i, b':') {
                sec = num(i + 1, 2)?;
                i += 3;
                if at(i, b'.') || at(i, b',') {
                    let start = i + 1;
                    i = start;
                    while b.get(i).is_some_and(u8::is_ascii_digit) {
                        i += 1;
                    }
                    if i == start {
                        return None;
                    }
                    frac = &s[start..i];
                }
            }
        }
        match b.get(i) {
            Some(b'Z' | b'z') => i += 1,
            Some(&c @ (b'+' | b'-')) => {
                let oh = num(i + 1, 2)?;
                i += 3;
                let (mut om, mut os) = (0, 0);
                if i < b.len() {
                    i += usize::from(at(i, b':'));
                    om = num(i, 2)?;
                    i += 2;
                    if i < b.len() {
                        i += usize::from(at(i, b':'));
                        os = num(i, 2)?;
                        i += 2;
                    }
                }
                if oh > 23 || om > 59 || os > 59 {
                    return None;
                }
                off = oh * 3600 + om * 60 + os;
                if c == b'-' {
                    off = -off;
                }
            }
            _ => {}
        }
    }
    if i != b.len() || h > 23 || mi > 59 || sec > 59 {
        return None;
    }
    // Howard Hinnant's `days_from_civil`.
    let y2 = if mo <= 2 { y - 1 } else { y };
    let yoe = y2.rem_euclid(400);
    let doy = (153 * ((mo + 9) % 12) + 2) / 5 + d - 1;
    let days = y2.div_euclid(400) * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    utc_text(days * 86_400 + h * 3600 + mi * 60 + sec - off, frac)
}

/// `secs` since 1970 and the fraction digits, as [`normalize`] writes them.
fn utc_text(secs: i64, frac: &str) -> Option<String> {
    let (y, mo, d) = civil_from_days(secs.div_euclid(86_400));
    if !(1..=9999).contains(&y) {
        return None;
    }
    let t = secs.rem_euclid(86_400);
    let mut out = format!(
        "{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}",
        t / 3600,
        t / 60 % 60,
        t % 60
    );
    let extra = frac.get(6..).unwrap_or("").trim_end_matches('0');
    let micro = format!("{:0<6}", &frac[..frac.len().min(6)]);
    if !extra.is_empty() || micro != "000000" {
        out.push('.');
        out.push_str(&micro);
        out.push_str(extra);
    }
    out.push_str("+00:00");
    Some(out)
}

/// The transaction clock: `GRAPHIFY_NOW`, else the system time.
pub(crate) fn now() -> String {
    if let Some(t) = std::env::var("GRAPHIFY_NOW")
        .ok()
        .and_then(|v| normalize(&v))
    {
        return t;
    }
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let micros = format!("{:06}", t.subsec_micros());
    utc_text(i64::try_from(t.as_secs()).unwrap_or(0), &micros).unwrap_or_default()
}

/// The order key of a stored timestamp. A value that is none sorts as its text.
fn key(v: Option<&str>) -> String {
    v.map_or_else(String::new, |s| {
        normalize(s).unwrap_or_else(|| s.to_string())
    })
}

// ---- field access ----

pub(crate) fn text<'a>(o: &'a Obj, k: &str) -> Option<&'a str> {
    match o.get(k) {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}

pub(crate) fn int(o: &Obj, k: &str) -> Option<i64> {
    match o.get(k) {
        #[allow(clippy::cast_possible_truncation)]
        Some(Value::Number(n)) if n.fract() == 0.0 && n.abs() < 9e15 => Some(*n as i64),
        _ => None,
    }
}

/// `true` for JSON `null` and for no value.
fn is_null(o: &Obj, k: &str) -> bool {
    matches!(o.get(k), None | Some(Value::Null))
}

fn attrs(v: &Obj) -> Option<&Obj> {
    match v.get("attrs") {
        Some(Value::Object(m)) => Some(m),
        _ => None,
    }
}

fn str_value(s: &str) -> Value {
    Value::String(s.to_string())
}

#[allow(clippy::cast_precision_loss)]
fn num_value(n: i64) -> Value {
    Value::Number(n as f64)
}

/// The first item with the largest key.
fn first_max<T, K: Ord>(items: impl Iterator<Item = T>, key: impl Fn(&T) -> K) -> Option<T> {
    let mut best: Option<(K, T)> = None;
    for item in items {
        let k = key(&item);
        if best.as_ref().is_none_or(|(b, _)| k > *b) {
            best = Some((k, item));
        }
    }
    best.map(|(_, item)| item)
}

// ---- views ----

fn is_live(v: &Obj) -> bool {
    is_null(v, "tx_to") && is_null(v, "valid_to")
}

/// Is `instant` in `[v[from], v[to])`?
fn contains(v: &Obj, from: &str, to: &str, instant: &str) -> bool {
    key(text(v, from)).as_str() <= instant
        && (is_null(v, to) || instant < key(text(v, to)).as_str())
}

fn commit_visible(v: &Obj, seq: i64) -> bool {
    int(v, "commit_from").is_some_and(|from| from <= seq)
        && (is_null(v, "commit_to") || int(v, "commit_to").is_some_and(|to| seq < to))
}

/// The version of one entity that `view` sees.
pub(crate) fn pick<'a>(versions: &'a [Obj], view: &View) -> Option<&'a Obj> {
    match view {
        View::Commit(seq) => first_max(versions.iter().filter(|v| commit_visible(v, *seq)), |v| {
            int(v, "commit_from")
        }),
        View::At { valid, tx } => first_max(
            versions.iter().filter(|v| {
                contains(v, "valid_from", "valid_to", valid) && contains(v, "tx_from", "tx_to", tx)
            }),
            |v| key(text(v, "tx_from")),
        ),
        View::Live => versions.iter().find(|v| is_live(v)),
    }
}

fn loc_log(version: &Obj) -> impl Iterator<Item = &Obj> {
    let log = match version.get("loc") {
        Some(Value::Array(a)) => a.as_slice(),
        _ => &[],
    };
    log.iter().filter_map(|e| match e {
        Value::Object(m) => Some(m),
        _ => None,
    })
}

/// The `loc` entry that `view` sees, or `None` when the version's own location applies.
fn loc_entry<'a>(version: &'a Obj, view: &View) -> Option<&'a Obj> {
    let (valid, tx) = match view {
        View::Commit(seq) => {
            let hits = loc_log(version)
                .enumerate()
                .filter(|(_, e)| int(e, "commit").is_some_and(|c| c <= *seq));
            return hits
                .max_by_key(|(i, e)| (int(e, "commit"), *i))
                .map(|h| h.1);
        }
        View::At { valid, tx } => (Some(valid), Some(tx)),
        View::Live => (None, None),
    };
    let base = key(text(version, "valid_from"));
    loc_log(version)
        .enumerate()
        .filter(|(_, e)| text(e, "axis") != Some("commit"))
        .map(|(i, e)| {
            let when = (key(text(e, "valid_from")), key(text(e, "tx_from")), i);
            (when, e)
        })
        .filter(|((vf, tf, _), _)| {
            *vf >= base && valid.is_none_or(|v| vf <= v) && tx.is_none_or(|t| tf <= t)
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|h| h.1)
}

/// The version's attributes with the location that `view` sees.
pub(crate) fn view_attrs(version: &Obj, view: &View) -> Obj {
    let mut out = attrs(version).cloned().unwrap_or_default();
    if let Some(e) = loc_entry(version, view) {
        match e.get(LOC) {
            Some(l) => out.insert(LOC.to_string(), l.clone()),
            None => out.remove(LOC),
        };
    }
    out
}

/// The location that `view` shows, as [`view_attrs`] without the copy.
fn view_loc<'a>(version: &'a Obj, view: &View) -> Option<&'a Value> {
    match loc_entry(version, view) {
        Some(e) => e.get(LOC),
        None => attrs(version)?.get(LOC),
    }
}

// ---- ingest ----

fn new_version(a: &Obj, run: &Ingest<'_>, seq: Option<i64>) -> Obj {
    let mut v = Obj::new();
    v.insert("valid_from".into(), str_value(run.valid));
    v.insert("valid_to".into(), Value::Null);
    v.insert("tx_from".into(), str_value(run.tx));
    v.insert("tx_to".into(), Value::Null);
    v.insert("attrs".into(), Value::Object(a.clone()));
    if let Some(seq) = seq {
        v.insert("commit_from".into(), num_value(seq));
        v.insert("commit_to".into(), Value::Null);
    }
    v
}

fn close_commit(v: &mut Obj, seq: Option<i64>) {
    if let Some(seq) = seq
        && v.contains_key("commit_from")
        && is_null(v, "commit_to")
    {
        v.insert("commit_to".into(), num_value(seq));
    }
}

/// A version of an older snapshot: it is on the commit axis only. Its valid interval is empty,
/// so no time view sees it.
fn commit_only(v: &Obj) -> bool {
    text(v, "axis") == Some("commit")
}

fn commit_open(v: &Obj) -> bool {
    v.contains_key("commit_from") && is_null(v, "commit_to")
}

/// Makes the commit axis show `want` from this run on, and leaves the other axes alone.
fn sync_commit(
    versions: &mut Vec<Obj>,
    want: Option<&Obj>,
    same: impl Fn(&Obj, &Obj) -> bool,
    run: &Ingest<'_>,
    seq: Option<i64>,
    older: bool,
) {
    if seq.is_none() {
        return;
    }
    let mut kept = false;
    for v in versions.iter_mut().rev().filter(|v| commit_open(v)) {
        match want {
            Some(a) if !kept && attrs(v).is_some_and(|old| same(old, a)) => {
                kept = true;
                note_location(v, a, run, seq, older);
            }
            _ => close_commit(v, seq),
        }
    }
    if let Some(a) = want
        && !kept
    {
        let mut v = new_version(a, run, seq);
        v.insert("valid_to".into(), str_value(run.valid));
        v.insert("axis".into(), str_value("commit"));
        versions.push(v);
    }
}

/// Records a move of an unchanged fact: a `loc` entry when this run's location is not the one
/// its own views show now.
fn note_location(
    version: &mut Obj,
    a: &Obj,
    run: &Ingest<'_>,
    seq: Option<i64>,
    older: bool,
) -> bool {
    let new = a.get(LOC);
    let latest = loc_log(version)
        .filter(|e| text(e, "axis") != Some("commit"))
        .map(|e| key(text(e, "valid_from")))
        .chain([key(text(version, "valid_from")), key(text(version, "seen"))])
        .max()
        .unwrap_or_default();
    // An older snapshot cannot know when its line stopped being true: commit axis only.
    let backfill = older || run.valid < latest.as_str();
    if !backfill && run.valid > latest.as_str() {
        version.insert("seen".into(), str_value(run.valid));
    }
    let now_view = View::At {
        valid: run.valid.to_string(),
        tx: run.tx.to_string(),
    };
    let stale = (!backfill && view_loc(version, &now_view) != new)
        || seq.is_some_and(|s| view_loc(version, &View::Commit(s)) != new);
    if !stale {
        return false;
    }
    let mut e = Obj::new();
    e.insert("commit".into(), seq.map_or(Value::Null, num_value));
    e.insert("valid_from".into(), str_value(run.valid));
    e.insert("tx_from".into(), str_value(run.tx));
    if backfill {
        e.insert("axis".into(), str_value("commit"));
    }
    if let Some(l) = new {
        e.insert(LOC.into(), l.clone());
    }
    let mut log = match version.get_mut("loc") {
        Some(Value::Array(a)) => std::mem::take(a),
        _ => Vec::new(),
    };
    log.push(Value::Object(e));
    version.insert("loc".into(), Value::Array(log));
    true
}

/// `(confidence rank, weight)`.
fn rank(a: &Obj) -> (u8, f64) {
    let confidence = match text(a, "confidence") {
        Some("EXTRACTED") => 2,
        Some("INFERRED") => 1,
        _ => 0,
    };
    let weight = match a.get("weight") {
        Some(Value::Number(n)) => *n,
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    };
    (confidence, weight)
}

fn ingest_bucket(
    bucket: &mut Bucket,
    incoming: &BTreeMap<String, &Obj>,
    skip: &[&str],
    run: &Ingest<'_>,
    seq: Option<i64>,
    older: bool,
    report: &mut Report,
) {
    let material = |a: &Obj, b: &Obj| {
        let keep = |(k, _): &(&String, &Value)| !skip.contains(&k.as_str());
        a.iter().filter(keep).eq(b.iter().filter(keep))
    };
    for (id, &a) in incoming {
        let versions = bucket.entry(id.clone()).or_default();
        let live = versions.iter().position(is_live);
        if older {
            // An older snapshot writes the commit axis only, for every fact.
            let same =
                live.is_some_and(|i| attrs(&versions[i]).is_some_and(|old| material(old, a)));
            if same {
                report.unchanged += 1;
            } else {
                report.kept += 1;
            }
            sync_commit(versions, Some(a), material, run, seq, older);
            continue;
        }
        let mut want = a.clone();
        if let Some(i) = live {
            let cur = &mut versions[i];
            let old = attrs(cur);
            if old.is_some_and(|old| material(old, a)) {
                report.unchanged += 1;
                if note_location(cur, a, run, seq, older) {
                    report.relocated += 1;
                }
            } else if run.policy == Policy::Confidence && old.is_some_and(|old| rank(a) < rank(old))
            {
                report.kept += 1;
                want = view_attrs(cur, &View::Live);
            } else {
                if run.valid > key(text(cur, "valid_from")).as_str() {
                    // The code changed: the old value was true until now.
                    cur.insert("valid_to".into(), str_value(run.valid));
                    report.revised += 1;
                } else {
                    // The same snapshot gave another answer: correct the belief.
                    cur.insert("tx_to".into(), str_value(run.tx));
                    report.superseded += 1;
                }
                close_commit(cur, seq);
                versions.push(new_version(a, run, seq));
            }
        } else {
            // Never reopen a closed interval: the fact was absent in the gap.
            if versions.iter().all(commit_only) {
                report.added += 1;
            } else {
                report.reappeared += 1;
            }
            versions.iter_mut().for_each(|v| close_commit(v, seq));
            versions.push(new_version(a, run, seq));
        }
        // The two axes parted at an older snapshot: bring the commit axis back.
        let parted = versions.iter().any(commit_only)
            || versions
                .iter()
                .any(|v| is_live(v) && v.contains_key("commit_from") && !commit_open(v));
        if parted {
            sync_commit(versions, Some(&want), material, run, seq, older);
        }
    }
    if run.full {
        for (id, versions) in bucket.iter_mut() {
            if incoming.contains_key(id) {
                continue;
            }
            if let Some(cur) = versions.iter_mut().find(|v| is_live(v)) {
                if older {
                    report.kept += 1;
                } else {
                    if run.valid > key(text(cur, "valid_from")).as_str() {
                        cur.insert("valid_to".into(), str_value(run.valid));
                    } else {
                        cur.insert("tx_to".into(), str_value(run.tx));
                    }
                    report.tombstoned += 1;
                }
            }
            versions.iter_mut().for_each(|v| close_commit(v, seq));
        }
    }
    // An older run with no commit leaves nothing of a new fact.
    bucket.retain(|_, versions| !versions.is_empty());
}

/// `source\x1ftarget\x1frelation`.
fn edge_key(e: &Obj) -> String {
    let end = |a: &str, b: &str| text(e, a).or_else(|| text(e, b)).unwrap_or("").to_string();
    format!(
        "{}{SEP}{}{SEP}{}",
        end("_src", "source"),
        end("_tgt", "target"),
        text(e, "relation").unwrap_or("")
    )
}

fn objects<'a>(graph: &'a Obj, k: &str) -> impl Iterator<Item = &'a Obj> {
    let list = match graph.get(k) {
        Some(Value::Array(a)) => a.as_slice(),
        _ => &[],
    };
    list.iter().filter_map(|v| match v {
        Value::Object(m) => Some(m),
        _ => None,
    })
}

// ---- the store ----

impl History {
    /// The store at `path`; empty when there is no file.
    pub(crate) fn load(path: &Path) -> Result<History, String> {
        let data = match fs::read(path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(History::default());
            }
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        Self::parse(&data)
            .ok_or_else(|| format!("{} is not a bitemporal history file", path.display()))
    }

    fn parse(data: &[u8]) -> Option<History> {
        let mut root: Value = gostd::json::unmarshal(data).ok()?;
        let Value::Object(root) = &mut root else {
            return None;
        };
        fn object(v: &mut Value) -> Option<Obj> {
            match v {
                Value::Object(m) => Some(std::mem::take(m)),
                _ => None,
            }
        }
        fn list(v: &mut Value) -> Option<Vec<Obj>> {
            match v {
                Value::Array(a) => std::mem::take(a).iter_mut().map(object).collect(),
                _ => None,
            }
        }
        let mut bucket = |k: &str| -> Option<Bucket> {
            object(root.get_mut(k)?)?
                .into_iter()
                .map(|(id, mut v)| {
                    let versions = list(&mut v)?;
                    versions
                        .iter()
                        .all(|v| attrs(v).is_some())
                        .then_some((id, versions))
                })
                .collect()
        };
        let (nodes, edges) = (bucket("nodes")?, bucket("edges")?);
        match root.remove("schema") {
            None => {}
            Some(Value::String(ref s)) if s == SCHEMA => {}
            Some(_) => return None,
        }
        let commits = match root.remove("commits") {
            Some(mut c) => list(&mut c)?,
            None => Vec::new(),
        };
        root.remove("nodes");
        root.remove("edges");
        Some(History {
            extra: std::mem::take(root),
            nodes,
            edges,
            commits,
        })
    }

    /// The compact JSON of the store.
    pub(crate) fn into_json(self) -> Result<Vec<u8>, gostd::json::Error> {
        let list = |v: Vec<Obj>| Value::Array(v.into_iter().map(Value::Object).collect());
        let bucket = |b: Bucket| Value::Object(b.into_iter().map(|(k, v)| (k, list(v))).collect());
        let mut root = self.extra;
        root.insert("schema".into(), str_value(SCHEMA));
        root.insert("nodes".into(), bucket(self.nodes));
        root.insert("edges".into(), bucket(self.edges));
        root.insert("commits".into(), list(self.commits));
        gostd::json::marshal(&Value::Object(root))
    }

    /// The newest valid time ingested so far, by a run with a commit or without.
    fn newest(&self) -> Option<String> {
        let versions = (self.nodes.values().chain(self.edges.values()))
            .flatten()
            .flat_map(|v| ["valid_from", "valid_to", "seen"].map(|k| text(v, k)));
        let commits = self.commits.iter().map(|c| text(c, "valid_time"));
        versions
            .chain(commits)
            .flatten()
            .filter_map(normalize)
            .max()
    }

    /// Folds the graph.json object `graph` into the store.
    pub(crate) fn ingest(&mut self, graph: &Obj, run: &Ingest<'_>) -> Report {
        let mut report = Report::default();
        // Decided once for the run, before it records anything.
        let older = self.newest().is_some_and(|t| run.valid < t.as_str());
        let seq = run.commit.filter(|c| !c.is_empty()).map(|sha| {
            let seq = i64::try_from(self.commits.len()).unwrap_or(i64::MAX);
            let mut c = Obj::new();
            c.insert("seq".into(), num_value(seq));
            c.insert("sha".into(), str_value(sha));
            c.insert(
                "short".into(),
                Value::String(sha.chars().take(12).collect()),
            );
            c.insert("valid_time".into(), str_value(run.valid));
            c.insert("tx_time".into(), str_value(run.tx));
            self.commits.push(c);
            seq
        });
        let nodes = objects(graph, "nodes")
            .filter_map(|n| Some((text(n, "id").filter(|id| !id.is_empty())?.to_string(), n)))
            .collect();
        let links = if graph.contains_key("links") {
            "links"
        } else {
            "edges"
        };
        let edges = objects(graph, links).map(|e| (edge_key(e), e)).collect();
        for (bucket, incoming, skip) in [
            (&mut self.nodes, &nodes, &NODE_SKIP[..]),
            (&mut self.edges, &edges, &EDGE_SKIP[..]),
        ] {
            ingest_bucket(bucket, incoming, skip, run, seq, older, &mut report);
        }
        report
    }

    /// The ordinal of the newest run that recorded the full or short (4 or more) `sha`.
    pub(crate) fn commit_seq(&self, sha: &str) -> Result<i64, String> {
        let mut shas = BTreeSet::new();
        let mut seq = None;
        for c in &self.commits {
            let (Some(s), Some(n)) = (text(c, "sha"), int(c, "seq")) else {
                continue;
            };
            if s == sha || (sha.len() >= 4 && s.starts_with(sha)) {
                shas.insert(s);
                seq = seq.max(Some(n));
            }
        }
        match seq {
            None => Err(format!("no ingested commit matches '{sha}'")),
            Some(_) if shas.len() > 1 => {
                let short: Vec<String> =
                    shas.iter().map(|s| s.chars().take(12).collect()).collect();
                Err(format!(
                    "ambiguous commit '{sha}': matches {}",
                    short.join(", ")
                ))
            }
            Some(n) => Ok(n),
        }
    }

    /// The full sha of the run `seq`.
    pub(crate) fn commit_sha(&self, seq: i64) -> Option<&str> {
        self.commits
            .iter()
            .find(|c| int(c, "seq") == Some(seq))
            .and_then(|c| text(c, "sha"))
    }

    /// The graph.json object that `view` sees.
    pub(crate) fn graph(&self, view: &View) -> Value {
        let side = |b: &Bucket| {
            Value::Array(
                b.values()
                    .filter_map(|v| pick(v, view))
                    .map(|v| Value::Object(view_attrs(v, view)))
                    .collect(),
            )
        };
        Value::Object(Obj::from([
            ("nodes".into(), side(&self.nodes)),
            ("links".into(), side(&self.edges)),
            ("directed".into(), Value::Bool(true)),
            ("multigraph".into(), Value::Bool(false)),
        ]))
    }

    /// `(kind, name, versions)` of what `selector` names: a node id, any label a node ever had,
    /// or a part of an edge key.
    pub(crate) fn select<'a>(
        &'a self,
        selector: &'a str,
    ) -> impl Iterator<Item = (&'static str, String, &'a [Obj])> {
        let label = |v: &'a Obj| attrs(v).and_then(|a| text(a, "label"));
        let nodes = self
            .nodes
            .iter()
            .filter(move |(id, versions)| {
                *id == selector || versions.iter().any(|v| label(v) == Some(selector))
            })
            .map(move |(id, versions)| {
                let newest = versions.iter().rev().find(|v| !commit_only(v));
                let name = newest.and_then(label).unwrap_or(id);
                ("node", name.to_string(), versions.as_slice())
            });
        let edges = self
            .edges
            .iter()
            .filter(move |(k, _)| k.contains(selector))
            .map(|(k, versions)| ("edge", k.replace(SEP, " -> "), versions.as_slice()));
        nodes.chain(edges)
    }

    /// The version rows of what `selector` names, by (entity, transaction time). A node is
    /// listed by its id.
    pub(crate) fn timeline<'a>(&'a self, selector: &str) -> Vec<(&'static str, String, &'a Obj)> {
        let mut rows = Vec::new();
        for (id, versions) in &self.nodes {
            let named = |v: &Obj| attrs(v).and_then(|a| text(a, "label")) == Some(selector);
            if id == selector || versions.iter().any(named) {
                let seen = versions.iter().filter(|v| !commit_only(v));
                rows.extend(seen.map(|v| ("node", id.clone(), v)));
            }
        }
        for (k, versions) in &self.edges {
            if k.contains(selector) {
                let name = k.replace(SEP, " -> ");
                let seen = versions.iter().filter(|v| !commit_only(v));
                rows.extend(seen.map(|v| ("edge", name.clone(), v)));
            }
        }
        rows.sort_by_cached_key(|(_, name, v)| (name.clone(), key(text(v, "tx_from"))));
        rows
    }

    /// The node `id`, the edges that touch it and the nodes at their other ends, in `view`.
    pub(crate) fn neighbors(&self, id: &str, view: &View) -> (Option<Obj>, Vec<Obj>, usize) {
        let node = |id: &str| {
            self.nodes
                .get(id)
                .and_then(|v| pick(v, view))
                .map(|v| view_attrs(v, view))
        };
        let mut edges = Vec::new();
        let mut others = BTreeSet::new();
        for (k, versions) in &self.edges {
            let mut parts = k.split(SEP);
            let (Some(s), Some(t)) = (parts.next(), parts.next()) else {
                continue;
            };
            if s != id && t != id {
                continue;
            }
            if let Some(v) = pick(versions, view) {
                edges.push(view_attrs(v, view));
                others.insert(if s == id { t } else { s });
            }
        }
        let count = others
            .iter()
            .filter(|o| self.nodes.get(**o).and_then(|v| pick(v, view)).is_some())
            .count();
        (node(id), edges, count)
    }

    /// `(entities, versions, live)` of the nodes and of the edges.
    pub(crate) fn counts(&self) -> [(usize, usize, usize); 2] {
        [&self.nodes, &self.edges].map(|b| {
            (
                b.len(),
                b.values().map(Vec::len).sum(),
                b.values().filter(|v| v.iter().any(is_live)).count(),
            )
        })
    }

    pub(crate) fn commits(&self) -> &[Obj] {
        &self.commits
    }
}

#[cfg(test)]
mod tests;
