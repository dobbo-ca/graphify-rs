//! Port of `semantic_test.go` (9 tests), then the upstream case of `test_chunking.py` that holds
//! for graphify-go v0.12.0.

use std::collections::BTreeSet;

use super::{FakeBackend, base_extraction, edge, node, notes};
use crate::model::{Confidence, Edge, File, Loc, Relation, file_of, line, rel};
use crate::semantic::{
    Backend, Cache, Config, Error, Fragments, MAX_NOTE_BYTES, Media, Note, complete, enrich, replay,
};
use crate::testutil::TempDir;

#[test]
fn test_enrich_is_additive() {
    let base = base_extraction();
    let be = FakeBackend::with(|n: &Note| {
        (
            vec![node("appconfig", "AppConfig", "concept")],
            vec![Edge {
                source: (&n.id).into(),
                target: "appconfig".into(),
                relation: rel("conceptually_related_to"),
                confidence: Confidence::INFERRED,
                confidence_score: 0.8,
                ..Edge::default()
            }],
        )
    });

    let cfg = Config { backend: Some(&be) };
    let (out, _) = enrich(&cfg, base.clone(), &notes(), Cache::new()).expect("Enrich");

    // Every deterministic node and edge must survive unchanged.
    assert!(
        out.nodes.len() >= base.nodes.len(),
        "nodes shrank: got {}, base had {}",
        out.nodes.len(),
        base.nodes.len()
    );
    for want in &base.edges {
        let found = out.edges.iter().any(|got| got == want);
        assert!(found, "deterministic edge {want:?} was mutated or dropped");
    }

    // The new semantic edge must be present.
    let sem = out
        .edges
        .iter()
        .filter(|e| e.relation == rel("conceptually_related_to"))
        .count();
    assert_eq!(sem, 1, "want 1 semantic edge, got {sem}");
}

#[test]
fn test_enrich_never_duplicates_a_concept_node() {
    let base = base_extraction(); // already has the appconfig concept node
    let be = FakeBackend::with(|_n: &Note| {
        // Backend re-emits an existing node id with a different label; the merge
        // must not overwrite or duplicate the deterministic node.
        (vec![node("appconfig", "DIFFERENT", "concept")], Vec::new())
    });
    let cfg = Config { backend: Some(&be) };
    let (out, _) = enrich(&cfg, base, &notes(), Cache::new()).expect("Enrich");
    let mut count = 0;
    for n in &out.nodes {
        if n.id == "appconfig" {
            count += 1;
            assert_eq!(
                n.label, "AppConfig",
                "deterministic node label overwritten: got {:?}",
                n.label
            );
        }
    }
    assert_eq!(
        count, 1,
        "appconfig node count = {count}, want 1 (no duplicate)"
    );
}

/// #824: a concept whose id a node of the core holds takes its own id, and both stay.
#[test]
fn test_concept_does_not_lose_its_id_to_a_core_node() {
    let base = base_extraction();
    let held = base.nodes[0].id.to_string();
    let be = FakeBackend::with(move |n: &Note| {
        (
            vec![node(&held, "Flux", "concept")],
            vec![edge(&n.id, &held, Relation::CITES, Confidence::INFERRED)],
        )
    });
    let cfg = Config { backend: Some(&be) };
    let held = base.nodes[0].id.to_string();
    let (out, cache) = enrich(&cfg, base.clone(), &notes(), Cache::new()).expect("Enrich");
    let concepts: Vec<&str> = out
        .nodes
        .iter()
        .filter(|n| n.label == "Flux")
        .map(|n| n.id.as_str())
        .collect();
    assert_eq!(concepts.len(), 1, "{:?}", out.nodes);
    assert_ne!(concepts[0], held);
    let added = &out.edges[base.edges.len()..];
    assert!(!added.is_empty() && added.iter().all(|e| e.target == concepts[0]));
    let (replayed, _) = replay(base.clone(), &notes(), &cache);
    assert_eq!(replayed, out);
    // The cache keeps the plain id: with the node gone, the concept has its own id again.
    let mut gone = base;
    gone.nodes.remove(0);
    let (after, _) = replay(gone, &notes(), &cache);
    assert!(
        after
            .nodes
            .iter()
            .any(|n| n.id == held && n.label == "Flux")
    );
}

#[test]
fn test_enrich_cache_skips_unchanged_notes() {
    let base = base_extraction();
    let be = FakeBackend::with(|n: &Note| {
        (
            Vec::new(),
            vec![edge(
                &n.id,
                "appconfig",
                Relation::CITES,
                Confidence::INFERRED,
            )],
        )
    });
    let cfg = Config { backend: Some(&be) };

    // First run: cold cache, backend is called once and a cache is returned.
    let (_, c1) = enrich(&cfg, base.clone(), &notes(), Cache::new()).expect("first Enrich");
    assert_eq!(
        be.call_cnt(),
        1,
        "cold run: backend called {} times, want 1",
        be.call_cnt()
    );

    // Second run with the same content + warm cache: backend not called again.
    let (out2, _) = enrich(&cfg, base, &notes(), c1).expect("second Enrich");
    assert_eq!(
        be.call_cnt(),
        1,
        "warm run re-paid tokens: backend called {} times total, want 1",
        be.call_cnt()
    );
    // The cached edge must still appear in the output.
    let got = out2
        .edges
        .iter()
        .filter(|e| e.relation == Relation::CITES)
        .count();
    assert_eq!(
        got, 1,
        "cached semantic edge missing: got {got} cites edges"
    );
}

/// A changed prompt is a cache miss (upstream #1939).
#[test]
fn test_enrich_cache_repays_changed_prompt() {
    let mut be = FakeBackend::default();
    let cfg = Config { backend: Some(&be) };
    let (_, c1) = enrich(&cfg, base_extraction(), &notes(), Cache::new()).expect("first Enrich");
    be.prompt = "another prompt";
    let cfg = Config { backend: Some(&be) };
    enrich(&cfg, base_extraction(), &notes(), c1).expect("second Enrich");
    assert_eq!(be.call_cnt(), 2);
}

#[test]
fn test_enrich_cache_repays_changed_note() {
    let base = base_extraction();
    let be = FakeBackend::with(|_n: &Note| (Vec::new(), Vec::new()));
    let cfg = Config { backend: Some(&be) };
    let (_, c1) = enrich(&cfg, base.clone(), &notes(), Cache::new()).expect("Enrich");

    let mut changed = notes();
    changed[0].content = "completely different prose now".to_string();
    enrich(&cfg, base, &changed, c1).expect("Enrich");
    assert_eq!(
        be.call_cnt(),
        2,
        "changed note should re-pay tokens: backend called {} times, want 2",
        be.call_cnt()
    );
}

#[test]
fn test_enrich_skips_sensitive_and_oversized_notes() {
    let base = base_extraction();
    let be = FakeBackend::with(|_n: &Note| (Vec::new(), Vec::new()));
    let ns = vec![
        Note {
            id: "secret".to_string(),
            file: "secrets/creds.md".to_string(),
            content: "token=abc".to_string(),
            media: None,
        },
        Note {
            id: "huge".to_string(),
            file: "learnings/huge.md".to_string(),
            content: "x".repeat(MAX_NOTE_BYTES + 1),
            media: None,
        },
        Note {
            id: "ok".to_string(),
            file: "learnings/ok.md".to_string(),
            content: "fine".to_string(),
            media: None,
        },
    ];
    let cfg = Config { backend: Some(&be) };
    enrich(&cfg, base, &ns, Cache::new()).expect("Enrich");
    let calls = be.calls.borrow();
    assert!(
        calls.len() == 1 && calls[0] == "ok",
        "sensitive/oversized notes were sent to the backend: calls={calls:?}"
    );
}

#[test]
fn test_enrich_drops_edges_with_unknown_endpoints() {
    let base = base_extraction();
    let be = FakeBackend::with(|n: &Note| {
        // Edge to a target that is neither a deterministic node nor an emitted
        // concept node: must be dropped so it can't dangle.
        (
            Vec::new(),
            vec![edge(
                &n.id,
                "ghost_node",
                Relation::CITES,
                Confidence::INFERRED,
            )],
        )
    });
    let cfg = Config { backend: Some(&be) };
    let (out, _) = enrich(&cfg, base, &notes(), Cache::new()).expect("Enrich");
    for e in &out.edges {
        assert!(
            e.target != "ghost_node",
            "dangling edge to ghost_node was kept"
        );
    }
}

#[test]
fn test_enrich_forces_inferred_confidence() {
    let base = base_extraction();
    let be = FakeBackend::with(|n: &Note| {
        // A backend that wrongly claims EXTRACTED must be downgraded: semantic
        // edges are never EXTRACTED.
        (
            Vec::new(),
            vec![edge(
                &n.id,
                "appconfig",
                Relation::CITES,
                Confidence::EXTRACTED,
            )],
        )
    });
    let cfg = Config { backend: Some(&be) };
    let (out, _) = enrich(&cfg, base, &notes(), Cache::new()).expect("Enrich");
    for e in &out.edges {
        assert!(
            !(e.relation == Relation::CITES && e.confidence == Confidence::EXTRACTED),
            "semantic edge kept EXTRACTED confidence; must be INFERRED or AMBIGUOUS"
        );
    }
}

#[test]
fn test_enrich_keeps_type_only_without_location() {
    let be = FakeBackend::with(|n: &Note| {
        let mut e = Edge {
            source: (&n.id).into(),
            target: "appconfig".into(),
            relation: Relation::CITES,
            source_file: file_of("invented.md"),
            source_location: line(7),
            ..Edge::default()
        };
        e.set_type_only(true);
        (Vec::new(), vec![e])
    });
    let cfg = Config { backend: Some(&be) };
    let (out, _) = enrich(&cfg, base_extraction(), &notes(), Cache::new()).expect("Enrich");
    let e = out.edges.last().expect("no edges");
    assert!(
        e.relation == Relation::CITES
            && e.type_only()
            && e.loc() == Loc::default()
            && e.source_file == File::default(),
        "got {e:?}, want the cites edge type-only with no file or location"
    );
}

#[test]
fn test_backend_error_is_tolerated() {
    let base = base_extraction();
    let be = FakeBackend {
        fail_on: BTreeSet::from(["notes_appconfig_bake".to_string()]),
        ..FakeBackend::default()
    };
    // A backend failure on one note must not abort the whole enrichment or
    // corrupt the deterministic core.
    let cfg = Config { backend: Some(&be) };
    let (out, _) = enrich(&cfg, base.clone(), &notes(), Cache::new())
        .unwrap_or_else(|e| panic!("a per-note backend error must not fail Enrich: {e}"));
    assert_eq!(
        out.nodes.len(),
        base.nodes.len(),
        "node count changed after backend error: got {}, want {}",
        out.nodes.len(),
        base.nodes.len()
    );
}

// Upstream `test_corpus_parallel_continues_after_chunk_failure` (test_chunking.py:253): of four
// notes, the second fails; the other three still contribute. The stderr text is not asserted
// (Go prints `  semantic: skipped <file> (<err>)` to the process stderr).
#[test]
fn test_enrich_continues_after_note_failure() {
    let be = FakeBackend {
        fail_on: BTreeSet::from(["f1".to_string()]),
        result: Some(Box::new(|n: &Note| {
            (
                vec![node(&format!("concept_{}", n.id), "C", "concept")],
                Vec::new(),
            )
        })),
        ..FakeBackend::default()
    };
    let ns: Vec<Note> = (0..4)
        .map(|i| Note {
            id: format!("f{i}"),
            file: format!("learnings/f{i}.md"),
            content: "x".to_string(),
            media: None,
        })
        .collect();
    let base = base_extraction();
    let cfg = Config { backend: Some(&be) };
    let (out, cache) = enrich(&cfg, base.clone(), &ns, Cache::new()).expect("Enrich");
    // 4 notes dispatched, 1 failed: 3 concept nodes added and 3 cache entries (none for f1).
    assert_eq!(out.nodes.len(), base.nodes.len() + 3);
    assert_eq!(
        cache.keys().map(String::as_str).collect::<Vec<_>>(),
        ["f0", "f2", "f3"]
    );
    assert_eq!(*be.calls.borrow(), ["f0", "f1", "f2", "f3"]);
}

// Upstream #5099 (a slice that fails must not leave its parent cached as complete): Go extracts a
// note whole, so the analogue is that a failed note is never cached and is retried next run.
#[test]
fn test_enrich_failed_note_is_retried_not_cached() {
    let fail = FakeBackend {
        fail_on: BTreeSet::from(["f1".to_string()]),
        ..FakeBackend::default()
    };
    let ns: Vec<Note> = (0..2)
        .map(|i| Note {
            id: format!("f{i}"),
            file: format!("learnings/f{i}.md"),
            content: "x".to_string(),
            media: None,
        })
        .collect();
    let (_, cache) = enrich(
        &Config {
            backend: Some(&fail),
        },
        base_extraction(),
        &ns,
        Cache::new(),
    )
    .expect("Enrich");
    assert!(!cache.contains_key("f1"));
    let ok = FakeBackend::default();
    enrich(
        &Config { backend: Some(&ok) },
        base_extraction(),
        &ns,
        cache,
    )
    .expect("Enrich");
    assert_eq!(*ok.calls.borrow(), ["f1"]);
}

/// D-465: a failed extraction must not delete the last good one.
#[test]
fn test_enrich_failed_note_keeps_the_last_extraction() {
    let be = FakeBackend::with(|_n: &Note| (vec![node("concept_x", "X", "concept")], Vec::new()));
    let cfg = Config { backend: Some(&be) };
    let (_, c1) = enrich(&cfg, base_extraction(), &notes(), Cache::new()).expect("Enrich");

    let fail = FakeBackend {
        fail_on: BTreeSet::from(["notes_appconfig_bake".to_string()]),
        prompt: "another prompt",
        ..FakeBackend::default()
    };
    let cfg = Config {
        backend: Some(&fail),
    };
    let (out, c2) = enrich(&cfg, base_extraction(), &notes(), c1.clone()).expect("Enrich");
    assert_eq!(fail.call_cnt(), 1);
    assert_eq!(c2, c1);
    assert!(out.nodes.iter().any(|n| n.id == "concept_x"));
}

// The cache is keyed by node id, which another file can take over.
#[test]
fn test_cached_entry_of_another_file_is_not_reused() {
    let be = FakeBackend::with(|_n: &Note| (vec![node("concept_x", "X", "concept")], Vec::new()));
    let cfg = Config { backend: Some(&be) };
    let (_, c1) = enrich(&cfg, base_extraction(), &notes(), Cache::new()).expect("Enrich");
    let mut other = notes();
    other[0].file = "learnings/appconfig-bake.txt".to_string();
    // The same text would be a rename, which keeps its entry (#826).
    other[0].content = "another file".to_string();
    let (out, used) = replay(base_extraction(), &other, &c1);
    assert!(used.is_empty());
    assert!(!out.nodes.iter().any(|n| n.id == "concept_x"));

    let fail = FakeBackend {
        fail_on: BTreeSet::from(["notes_appconfig_bake".to_string()]),
        ..FakeBackend::default()
    };
    let cfg = Config {
        backend: Some(&fail),
    };
    let (out, c2) = enrich(&cfg, base_extraction(), &other, c1).expect("Enrich");
    assert_eq!(fail.call_cnt(), 1);
    assert!(c2.is_empty());
    assert!(!out.nodes.iter().any(|n| n.id == "concept_x"));
}

/// Added (R6): Go `Enrich` with a nil backend returns `semantic: no backend configured`
/// (`semantic.go:101`); no Go test pins the text.
#[test]
fn test_enrich_no_backend_error_text() {
    let err = enrich(
        &Config::default(),
        base_extraction(),
        &notes(),
        Cache::new(),
    )
    .map(|_| ())
    .expect_err("no backend must fail");
    assert_eq!(err.to_string(), "semantic: no backend configured");
}

/// Upstream `test_semantic_cleanup.py`: a fragment with a crafted id is rejected whole.
#[test]
fn test_enrich_rejects_a_fragment_with_a_crafted_id() {
    let long = "a".repeat(257);
    for bad in ["../evil", "a/b", "has space", long.as_str()] {
        let bad = bad.to_string();
        let be = FakeBackend::with(move |_n: &Note| {
            let ok = node("fine_一", "Fine", "concept");
            (vec![ok, node(&bad, "Bad", "concept")], Vec::new())
        });
        let cfg = Config { backend: Some(&be) };
        let base = base_extraction();
        let (out, cache) = enrich(&cfg, base.clone(), &notes(), Cache::new()).expect("Enrich");
        assert_eq!(out.nodes, base.nodes);
        assert!(cache.is_empty());
        // D-493: a refused fragment is a note not read, so `needs_update` stays.
        assert!(!complete(&be.prompt(), notes(), &cache));
    }
}

/// The cache is a file in the scanned tree: a forged entry gets the rules of a model answer.
#[test]
fn test_enrich_sanitizes_a_cached_fragment() {
    let be = FakeBackend::with(|_n: &Note| (Vec::new(), Vec::new()));
    let cfg = Config { backend: Some(&be) };
    let base = base_extraction();
    let (_, mut cache) = enrich(&cfg, base.clone(), &notes(), Cache::new()).expect("Enrich");
    assert!(complete(&be.prompt(), notes(), &cache));
    let core = base.nodes[0].id;
    let mut forged = node("forged", "Forged", "code");
    forged.source_file = "src/main.rs".into();
    for entry in cache.values_mut() {
        entry.nodes = vec![forged.clone()];
        entry.edges = vec![Edge {
            source: core,
            target: core,
            relation: rel("calls"),
            confidence: Confidence::EXTRACTED,
            ..Edge::default()
        }];
    }
    assert!(!cache.is_empty());
    let (out, _) = enrich(&cfg, base.clone(), &notes(), cache).expect("Enrich");
    assert_eq!(out.edges, base.edges);
    let n = out.nodes.iter().find(|n| n.id == "forged").expect("node");
    assert_eq!(n.file_type, "semantic_concept");
    assert_eq!(n.source_file, "");
}

/// #810: a page that now takes a salted id finds the cache entry of its plain id, with no
/// backend and with no new call to one. A plain id that another note has is that note's.
#[test]
fn test_salted_page_takes_the_cache_entry_of_its_plain_id() {
    let be = FakeBackend::with(|n: &Note| {
        (
            vec![node("concept_a", "A", "concept")],
            vec![edge(
                &n.id,
                "concept_a",
                Relation::CITES,
                Confidence::INFERRED,
            )],
        )
    });
    let cfg = Config { backend: Some(&be) };
    let note = |id: &str, file: &str| Note {
        id: id.to_string(),
        file: file.to_string(),
        content: "# py\n".to_string(),
        media: None,
    };
    let base = base_extraction();
    let (_, cache) =
        enrich(&cfg, base.clone(), &[note("x", "x.md")], Cache::new()).expect("Enrich");

    let salted = [note("x_0123456789ab", "x.md")];
    let (kept, used) = replay(base.clone(), &salted, &cache);
    let (again, new_cache) = enrich(&cfg, base.clone(), &salted, cache.clone()).expect("Enrich");
    assert_eq!(be.calls.borrow().len(), 1, "the salted page was read again");
    for out in [&kept, &again] {
        assert!(
            out.edges
                .iter()
                .any(|e| e.source == "x_0123456789ab" && e.target == "concept_a"),
            "{:?}",
            out.edges
        );
    }
    assert!(used.contains_key("x_0123456789ab") && new_cache.contains_key("x_0123456789ab"));

    let both = [note("x", "x.md"), note("x_0123456789ab", "x.mdx")];
    let (_, used) = replay(base, &both, &cache);
    assert_eq!(used.keys().collect::<Vec<_>>(), ["x"]);
}

/// #826: a cache entry is the note's by its file. An id that another file now has gives that
/// file nothing.
#[test]
fn test_cache_entry_follows_its_file_when_an_id_changes_owner() {
    let be = FakeBackend::with(|n: &Note| {
        let c = format!("concept_{}", n.content);
        (
            vec![node(&c, &n.content, "concept")],
            vec![edge(&n.id, &c, Relation::CITES, Confidence::INFERRED)],
        )
    });
    let cfg = Config { backend: Some(&be) };
    let note = |id: &str, file: &str, content: &str| Note {
        id: id.to_string(),
        file: file.to_string(),
        content: content.to_string(),
        media: None,
    };
    let base = base_extraction();
    let (_, cache) = enrich(
        &cfg,
        base.clone(),
        &[note("foo", "foo.mdx", "old")],
        Cache::new(),
    )
    .expect("Enrich");

    let now = [
        note("foo", "foo.md", "new"),
        note("foo_salt", "foo.mdx", "old"),
    ];
    let (out, used) = replay(base, &now, &cache);
    assert_eq!(used.keys().collect::<Vec<_>>(), ["foo_salt"]);
    let sources: Vec<&str> = out
        .edges
        .iter()
        .filter(|e| e.target == "concept_old")
        .map(|e| e.source.as_str())
        .collect();
    assert_eq!(sources, ["foo_salt"]);
}

/// #826: a rename that keeps the id keeps the layer, when the text is the same.
#[test]
fn test_cache_entry_follows_a_rename_that_keeps_the_id() {
    let be = FakeBackend::with(|n: &Note| {
        (
            vec![node("concept_a", "A", "concept")],
            vec![edge(
                &n.id,
                "concept_a",
                Relation::CITES,
                Confidence::INFERRED,
            )],
        )
    });
    let cfg = Config { backend: Some(&be) };
    let note = |file: &str, content: &str| Note {
        id: "foo".to_string(),
        file: file.to_string(),
        content: content.to_string(),
        media: None,
    };
    let base = base_extraction();
    let (_, cache) =
        enrich(&cfg, base.clone(), &[note("foo.mdx", "a")], Cache::new()).expect("Enrich");
    let (_, used) = replay(base.clone(), &[note("foo.md", "a")], &cache);
    assert_eq!(used["foo"].file, "foo.md");
    let (_, used) = replay(base, &[note("foo.md", "other text")], &cache);
    assert!(used.is_empty());
}

// D-486: a media note is cached by the file's bytes, its `content` being empty.
#[test]
fn test_enrich_cache_follows_media_bytes() {
    let root = TempDir::new();
    let path = root.join("a.png");
    std::fs::write(&path, b"one").expect("write");
    let notes = [Note {
        id: "a".to_string(),
        file: "a.png".to_string(),
        media: Some(Media {
            media_type: "image/png",
            path: path.clone(),
        }),
        ..Note::default()
    }];
    let be = FakeBackend::default();
    let cfg = Config { backend: Some(&be) };
    let (_, first) = enrich(&cfg, base_extraction(), &notes, Cache::new()).expect("Enrich");
    let (_, second) = enrich(&cfg, base_extraction(), &notes, first).expect("Enrich");
    assert_eq!(be.call_cnt(), 1);
    std::fs::write(&path, b"two").expect("write");
    enrich(&cfg, base_extraction(), &notes, second).expect("Enrich");
    assert_eq!(be.call_cnt(), 2);
}

// #826 for media: the `content` is empty, so a rename is known by the file's bytes.
#[test]
fn test_renamed_media_is_known_by_its_bytes() {
    let root = TempDir::new();
    let note = |file: &str, bytes: &[u8]| {
        let path = root.join(file);
        std::fs::write(&path, bytes).expect("write");
        [Note {
            id: "a".to_string(),
            file: file.to_string(),
            media: Some(Media {
                media_type: "image/png",
                path,
            }),
            ..Note::default()
        }]
    };
    let be = FakeBackend::with(|_n: &Note| (vec![node("concept_a", "A", "concept")], Vec::new()));
    let cfg = Config { backend: Some(&be) };
    let first = note("a.png", b"one");
    let (_, cache) = enrich(&cfg, base_extraction(), &first, Cache::new()).expect("Enrich");
    let (_, used) = replay(base_extraction(), &note("a.jpg", b"one"), &cache);
    assert_eq!(used["a"].file, "a.jpg");
    let (_, used) = replay(base_extraction(), &note("a.gif", b"two"), &cache);
    assert!(used.is_empty());
}

// D-486: a media file the backend refuses is cached as empty, so it is not sent on every build.
#[test]
fn test_enrich_refused_media_is_not_sent_again() {
    struct Refuse(std::cell::Cell<usize>);
    impl Backend for Refuse {
        fn name(&self) -> &str {
            "refuse"
        }
        fn extract(&self, _: &Note) -> Result<Fragments, Error> {
            self.0.set(self.0.get() + 1);
            Err(Error::Refused("400".to_string()))
        }
    }
    let t = TempDir::new();
    let path = t.join("t.png");
    std::fs::write(&path, b"\x89PNG\r\n\x1a\n").expect("write");
    let ns = [Note {
        id: "t".to_string(),
        file: "t.png".to_string(),
        media: Some(Media {
            media_type: "image/png",
            path,
        }),
        ..Note::default()
    }];
    let be = Refuse(std::cell::Cell::new(0));
    let cfg = Config { backend: Some(&be) };
    let (_, cache) = enrich(&cfg, base_extraction(), &ns, Cache::new()).expect("Enrich");
    let (_, mut cache) = enrich(&cfg, base_extraction(), &ns, cache).expect("Enrich");
    assert_eq!(be.0.get(), 1);

    // New bytes, refused again: once more, then not until they change.
    std::fs::write(
        &ns[0].media.as_ref().expect("media").path,
        b"\x89PNG\r\n\x1a\n2",
    )
    .expect("write");
    cache
        .get_mut("t")
        .expect("entry")
        .nodes
        .push(node("concept_old", "Old", "concept"));
    for _ in 0..2 {
        let out;
        (out, cache) = enrich(&cfg, base_extraction(), &ns, cache).expect("Enrich");
        assert!(out.nodes.iter().any(|n| n.id == "concept_old"));
        assert_eq!(be.0.get(), 2);
    }
    // And with no earlier extraction.
    cache.get_mut("t").expect("entry").nodes.clear();
    std::fs::write(
        &ns[0].media.as_ref().expect("media").path,
        b"\x89PNG\r\n\x1a\n3",
    )
    .expect("write");
    for _ in 0..2 {
        (_, cache) = enrich(&cfg, base_extraction(), &ns, cache).expect("Enrich");
        assert_eq!(be.0.get(), 3);
    }
}
