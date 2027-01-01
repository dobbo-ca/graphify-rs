use super::*;

fn graph(nodes: &[(&str, &str, &str)]) -> Obj {
    let nodes: Vec<String> = nodes
        .iter()
        .map(|(id, label, at)| {
            format!(r#"{{"id":"{id}","label":"{label}","source_location":"{at}"}}"#)
        })
        .collect();
    let mut v: Value =
        gostd::json::unmarshal(format!(r#"{{"nodes":[{}]}}"#, nodes.join(",")).as_bytes()).unwrap();
    match &mut v {
        Value::Object(m) => std::mem::take(m),
        _ => unreachable!(),
    }
}

fn run<'a>(valid: &'a str, tx: &'a str, commit: &'a str) -> Ingest<'a> {
    Ingest {
        valid,
        tx,
        commit: Some(commit),
        policy: Policy::TxLatest,
        full: true,
    }
}

const T1: &str = "2024-01-01T00:00:00+00:00";
const T2: &str = "2024-02-01T00:00:00+00:00";
const T3: &str = "2024-03-01T00:00:00+00:00";

fn labels(h: &History, view: &View) -> Vec<String> {
    let Value::Object(g) = &h.graph(view) else {
        unreachable!()
    };
    objects(g, "nodes")
        .map(|n| format!("{}@{}", text(n, "label").unwrap(), text(n, LOC).unwrap()))
        .collect()
}

#[test]
fn normalize_orders_by_instant() {
    let n = |s| normalize(s).unwrap();
    assert_eq!(n("2024-01-01T12:00:00+02:00"), "2024-01-01T10:00:00+00:00");
    assert_eq!(n("2024-01-01"), "2024-01-01T00:00:00+00:00");
    assert_eq!(n("2024-03-01 00:30-0100"), "2024-03-01T01:30:00+00:00");
    assert_eq!(
        n("2024-01-01T00:00:00.5Z"),
        "2024-01-01T00:00:00.500000+00:00"
    );
    assert_eq!(
        n("2024-01-01T00:00:00.12345678+00:00"),
        "2024-01-01T00:00:00.12345678+00:00"
    );
    assert!(n("2024-01-01T00:00:00+00:00") < n("2024-01-01T00:00:00.000001+00:00"));
    for bad in [
        "",
        "yesterday",
        "2024-13-01",
        "2023-02-29",
        "2024-01-01T25:00",
        "2024-01-01T00:00:00+",
        "2024-01-01x",
        "9999-12-31T23:00:00-02:00",
        "2024-01-01T00:00é",
    ] {
        assert_eq!(normalize(bad), None, "{bad}");
    }
}

#[test]
fn a_change_a_removal_and_a_return() {
    let mut h = History::default();
    let r = h.ingest(&graph(&[("a", "a()", "L1")]), &run(T1, T1, "aaaa1111"));
    assert_eq!(r.added, 1);
    let r = h.ingest(&graph(&[("a", "a2()", "L1")]), &run(T2, T2, "bbbb2222"));
    assert_eq!(r.revised, 1);
    let r = h.ingest(&graph(&[]), &run(T3, T3, "cccc3333"));
    assert_eq!(r.tombstoned, 1);
    let r = h.ingest(&graph(&[("a", "a()", "L9")]), &run(T3, T3, "dddd4444"));
    assert_eq!(r.reappeared, 1);

    let at = |sha| View::Commit(h.commit_seq(sha).unwrap());
    assert_eq!(labels(&h, &at("aaaa")), ["a()@L1"]);
    assert_eq!(labels(&h, &at("bbbb2222")), ["a2()@L1"]);
    assert!(labels(&h, &at("cccc")).is_empty());
    assert_eq!(labels(&h, &at("dddd")), ["a()@L9"]);
    assert_eq!(h.counts()[0], (1, 3, 1));
    assert_eq!(h.select("a2()").count(), 1, "an old label still names it");
}

#[test]
fn the_same_snapshot_again_is_a_correction_and_a_partial_run_keeps_the_rest() {
    let mut h = History::default();
    h.ingest(
        &graph(&[("a", "a", "L1"), ("b", "b", "L2")]),
        &run(T1, T1, "x"),
    );
    let partial = Ingest {
        full: false,
        ..run(T1, T2, "x")
    };
    let r = h.ingest(&graph(&[("a", "fixed", "L1")]), &partial);
    assert_eq!((r.superseded, r.tombstoned), (1, 0));
    assert_eq!(labels(&h, &View::Live), ["fixed@L1", "b@L2"]);
    let before = View::At {
        valid: T1.into(),
        tx: T1.into(),
    };
    assert_eq!(labels(&h, &before), ["a@L1", "b@L2"]);
}

#[test]
fn a_moved_line_adds_no_version() {
    let mut h = History::default();
    h.ingest(&graph(&[("a", "a", "L1")]), &run(T1, T1, "c1c1"));
    let r = h.ingest(&graph(&[("a", "a", "L5")]), &run(T2, T2, "c2c2"));
    assert_eq!((r.unchanged, r.relocated), (1, 1));
    assert_eq!(h.counts()[0], (1, 1, 1));
    assert_eq!(labels(&h, &View::Commit(0)), ["a@L1"]);
    assert_eq!(labels(&h, &View::Commit(1)), ["a@L5"]);
    let old = View::At {
        valid: T1.into(),
        tx: T3.into(),
    };
    assert_eq!(labels(&h, &old), ["a@L1"]);
    assert_eq!(labels(&h, &View::Live), ["a@L5"]);
    // The store reads its own file back.
    let data = h.into_json().unwrap();
    let h = History::parse(&data).unwrap();
    assert_eq!(labels(&h, &View::Commit(1)), ["a@L5"]);
}

#[test]
fn an_ambiguous_or_unknown_sha_is_an_error() {
    let mut h = History::default();
    h.ingest(&graph(&[]), &run(T1, T1, "abcd1111"));
    h.ingest(&graph(&[]), &run(T2, T2, "abcd2222"));
    assert!(h.commit_seq("abcd").unwrap_err().contains("ambiguous"));
    assert!(h.commit_seq("abc").is_err(), "under 4 characters");
    assert!(h.commit_seq("ffff").is_err());
    assert_eq!(h.commit_seq("abcd2"), Ok(1));
}

#[test]
fn a_file_of_another_shape_is_refused() {
    for bad in [
        "[]",
        "{}",
        r#"{"nodes":{},"edges":[]}"#,
        r#"{"nodes":{"a":[1]},"edges":{}}"#,
        r#"{"nodes":{"a":[{}]},"edges":{}}"#,
        r#"{"nodes":{},"edges":{},"commits":{}}"#,
    ] {
        assert!(History::parse(bad.as_bytes()).is_none(), "{bad}");
    }
}
