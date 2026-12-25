//! Port of `bedrock_test.go` (4 tests). The Bedrock backend turns the model's structured tool
//! output into graph fragments. `parse_concepts` is the pure core of that translation and is
//! tested here without any network call.

use crate::semantic::{CONCEPT_TYPE, Error, Fragments, Note};

use crate::semantic::bedrock::parse_concepts;

#[test]
fn test_parse_concepts_builds_nodes_and_edges() {
    let raw = r#"{
		"concepts": [
			{"name": "AppConfig", "relation": "conceptually_related_to", "score": 0.9},
			{"name": "deployment bake time", "relation": "cites", "score": 0.7}
		]
	}"#;
    let note = Note {
        id: "notes_appconfig_bake".to_string(),
        file: "learnings/appconfig-bake.md".to_string(),
        ..Note::default()
    };
    let Fragments { nodes, edges, .. } =
        parse_concepts(&note, raw.as_bytes()).unwrap_or_else(|e| panic!("parseConcepts: {e}"));
    assert_eq!(nodes.len(), 2, "want 2 concept nodes, got {}", nodes.len());
    assert_eq!(edges.len(), 2, "want 2 edges, got {}", edges.len());
    // Concept ids are stable (idutil), edges originate from the note, and the
    // score rides ConfidenceScore.
    assert_eq!(
        nodes[0].file_type, CONCEPT_TYPE,
        "node 0 file_type = {:?}, want {:?}",
        nodes[0].file_type, CONCEPT_TYPE
    );
    for e in &edges {
        assert_eq!(
            e.source, note.id,
            "edge source = {:?}, want note id {:?}",
            e.source, note.id
        );
        assert!(e.confidence_score != 0.0, "edge {e:?} lost its score");
    }
    // An edge must point at the concept node id that parseConcepts minted.
    let want = &nodes[0].id;
    let found = edges.iter().any(|e| &e.target == want);
    assert!(
        found,
        "no edge targets the AppConfig concept node id {want:?}"
    );
}

#[test]
fn test_parse_concepts_drops_unknown_relations() {
    let raw = r#"{"concepts": [{"name": "X", "relation": "is_a", "score": 1.0}]}"#;
    let note = Note {
        id: "n".to_string(),
        ..Note::default()
    };
    let Fragments { edges, .. } =
        parse_concepts(&note, raw.as_bytes()).unwrap_or_else(|e| panic!("parseConcepts: {e}"));
    assert!(
        edges.is_empty(),
        "unknown relation should yield no edge, got {}",
        edges.len()
    );
}

#[test]
fn test_parse_concepts_tolerates_garbage() {
    let note = Note {
        id: "n".to_string(),
        ..Note::default()
    };
    assert!(
        parse_concepts(&note, b"not json").is_err(),
        "malformed tool output should error so the note is skipped"
    );
}

#[test]
fn test_parse_concepts_marks_low_score_ambiguous() {
    let raw =
        r#"{"concepts": [{"name": "Maybe", "relation": "semantically_similar_to", "score": 0.2}]}"#;
    let note = Note {
        id: "n".to_string(),
        ..Note::default()
    };
    let Fragments { edges, .. } =
        parse_concepts(&note, raw.as_bytes()).unwrap_or_else(|e| panic!("parseConcepts: {e}"));
    assert!(
        edges.len() == 1 && edges[0].confidence.to_string() == "AMBIGUOUS",
        "low-score edge should be AMBIGUOUS, got {edges:?}"
    );
}

#[test]
fn test_parse_concepts_builds_hyperedges_over_concept_ids() {
    let raw = r#"{"concepts": [], "hyperedges": [
		{"label": "Deploy Flow", "nodes": ["AppConfig", "Flux", 3], "relation": "form", "score": 0.2},
		"junk"
	]}"#;
    let Fragments { hyperedges, .. } = parse_concepts(&Note::default(), raw.as_bytes())
        .unwrap_or_else(|e| panic!("parseConcepts: {e}"));
    let got = gostd::json::marshal(&hyperedges).expect("marshal");
    assert_eq!(
        String::from_utf8(got).expect("UTF-8"),
        r#"[{"confidence":"AMBIGUOUS","confidence_score":0.2,"id":"deploy_flow","label":"Deploy Flow","nodes":["concept_appconfig","concept_flux"],"relation":"form"}]"#
    );
}

#[test]
fn test_only_a_media_400_or_413_that_names_the_file_is_a_refusal() {
    let bad = r#"{"error":{"message":"messages.0.content.0.image.source.base64.data: invalid"}}"#;
    let model = r#"{"error":{"message":"the model is not enabled in this region"}}"#;
    for (media, status, body, refused) in [
        (true, 400, bad, true),
        (true, 400, "Could not process image", true),
        (true, 413, "image exceeds 5 MB maximum", true),
        (
            true,
            400,
            "prompt is too long: 250000 tokens > 200000 maximum",
            true,
        ),
        (true, 400, model, false),
        (true, 400, "ServiceQuotaExceededException", false),
        (
            true,
            413,
            "<html>413 Request Entity Too Large</html>",
            false,
        ),
        (true, 429, bad, false),
        (false, 400, bad, false),
    ] {
        let e = ::bedrock::Error::Api(::bedrock::ApiError {
            status,
            url: String::new(),
            request_id: None,
            body: body.to_string(),
        });
        let got = crate::semantic::bedrock::invoke_error(media, &e);
        assert_eq!(
            matches!(got, Error::Refused(_)),
            refused,
            "{media} {status} {body}"
        );
    }
}

/// #903: `C`, `C++` and `C#` are three concepts, also as members of a hyperedge.
#[test]
fn test_concept_ids_keep_the_signs_of_a_name() {
    let raw = r#"{"concepts": [
		{"name": "C", "relation": "cites", "score": 0.9},
		{"name": "C++", "relation": "cites", "score": 0.9},
		{"name": "C#", "relation": "cites", "score": 0.9},
		{"name": "C++17", "relation": "cites", "score": 0.9},
		{"name": "C#12", "relation": "cites", "score": 0.9},
		{"name": "PR#12", "relation": "cites", "score": 0.9},
		{"name": "Ctrl+C", "relation": "cites", "score": 0.9}
	], "hyperedges": [{"label": "h", "nodes": ["C#", "C++"], "relation": "form", "score": 1}]}"#;
    let got = parse_concepts(&Note::default(), raw.as_bytes()).expect("parseConcepts");
    let ids: Vec<&str> = got.nodes.iter().map(|n| n.id.as_str()).collect();
    let want = [
        "concept_c",
        "concept_cplusplus",
        "concept_csharp",
        "concept_cplusplus17",
        "concept_csharp12",
        "concept_pr_12",
        "concept_ctrl_c",
    ];
    assert_eq!(ids, want);
    let hyper = gostd::json::marshal(&got.hyperedges).expect("marshal");
    let hyper = String::from_utf8(hyper).expect("UTF-8");
    assert!(
        hyper.contains(r#""nodes":["concept_csharp","concept_cplusplus"]"#),
        "{hyper}"
    );
}
