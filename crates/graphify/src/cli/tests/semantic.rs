//! Port of `cmd/graphify/semantic_test.go` (2 tests).

use super::core_util::{read_graph, write_tree};
use super::{cmd_build, parse_build_opts};
use crate::cli::maintenance::maint_util::args;
use crate::cli::semantic::layer_of;
use crate::semantic::{Cache, Note};
use crate::testutil::TempDir;

#[test]
fn test_parse_build_args_semantic() {
    // (args, root, semantic, backend, want_err)
    type Case = (
        &'static [&'static str],
        &'static str,
        bool,
        &'static str,
        bool,
    );
    const CASES: [Case; 5] = [
        (&[], ".", false, "", false),
        (
            &["--semantic", "--backend", "bedrock"],
            ".",
            true,
            "bedrock",
            false,
        ),
        (
            &["path", "--semantic", "--backend=bedrock"],
            "path",
            true,
            "bedrock",
            false,
        ),
        // --semantic with no --backend errors
        (&["--semantic"], ".", true, "", true),
        // backend without semantic is inert (semantic off)
        (&["--backend", "bedrock"], ".", false, "bedrock", false),
    ];
    for (a, root, semantic, backend, want_err) in CASES {
        let got = parse_build_opts(&args(a));
        assert_eq!(got.is_err(), want_err, "parse_build_opts({a:?}) = {got:?}");
        let Ok(opts) = got else { continue };
        assert!(
            opts.root == root && opts.semantic == semantic && opts.backend == backend,
            "parse_build_opts({a:?}) = {opts:?}, want root={root:?} semantic={semantic} backend={backend:?}"
        );
    }
    for (a, want) in [
        (&[][..], None),
        (&["--max-concurrency", "2"], Some(2)),
        (&["--max-concurrency=0"], Some(1)),
    ] {
        let opts = parse_build_opts(&args(a)).expect("parse");
        assert_eq!(opts.max_concurrency, want, "{a:?}");
    }
    assert!(parse_build_opts(&args(&["--max-concurrency", "x"])).is_err());
}

// A build WITHOUT --semantic produces byte-identical graph.json across runs (the
// deterministic-core invariant the semantic stage must never disturb).
#[test]
// cli test (ihc.20): needs resolve
fn test_build_off_is_deterministic() {
    let root = TempDir::new();
    write_tree(
        root.path(),
        &[
            ("a.md", "# A\n\nSee [B](b.md).\n"),
            (
                "b.md",
                "# B\n\nIsolated note about deployment bake times.\n",
            ),
        ],
    );
    let graph_path = root.join("graphify-out/graph.json");
    let r = root.path().to_str().expect("UTF-8 temp path");
    let (mut out, mut err) = (Vec::<u8>::new(), Vec::<u8>::new());
    if let Err(e) = cmd_build(&args(&[r]), &mut out, &mut err) {
        panic!("build 1: {e}");
    }
    let first = read_graph(&graph_path);
    if let Err(e) = cmd_build(&args(&[r]), &mut out, &mut err) {
        panic!("build 2: {e}");
    }
    let second = read_graph(&graph_path);
    assert!(
        first == second,
        "build without --semantic is not deterministic across runs"
    );
}

/// graph.json nodes and links, and the notes `update` finds, for [`layer_of`].
fn layer(nodes: &str, links: &str, notes: &[(&str, &str)]) -> Cache {
    let graph = format!(r#"{{"nodes":[{nodes}],"links":[{links}]}}"#);
    let notes: Vec<Note> = notes
        .iter()
        .map(|(id, file)| Note {
            id: id.to_string(),
            file: file.to_string(),
            content: String::new(),
            media: None,
        })
        .collect();
    layer_of(graph.as_bytes(), &notes.iter().collect::<Vec<_>>()).0
}

const CONCEPT: &str = r#"{"id":"concept_flux","label":"Flux","file_type":"semantic_concept"}"#;

// #790: an id can change owner between runs, so the layer follows the file.
#[test]
fn test_stored_layer_follows_the_file_not_the_id() {
    let nodes = format!(
        r#"{CONCEPT},{{"id":"docs_foo","file_type":"document","source_file":"foo.mdx"}},
{{"id":"old","file_type":"document","source_file":"gone.md"}}"#
    );
    let link = |s: &str| {
        format!(
            r#"{{"source":"{s}","target":"concept_flux","relation":"cites","confidence":"INFERRED"}}"#
        )
    };
    let links = format!("{},{}", link("docs_foo"), link("old"));
    // foo.md took `docs_foo`, and a new note took the id of the deleted one.
    let notes = [
        ("docs_foo", "foo.md"),
        ("foo_mdx", "foo.mdx"),
        ("old", "new.md"),
    ];
    let out = layer(&nodes, &links, &notes);
    assert_eq!(out.keys().collect::<Vec<_>>(), ["foo_mdx"]);
    assert_eq!(out["foo_mdx"].edges[0].source, "foo_mdx");
}

// #790: one concept node per graph, not one per link; a concept that a real node shadowed keeps
// its edge.
#[test]
fn test_stored_layer_gives_each_concept_once() {
    let nodes = format!(
        r#"{CONCEPT},{{"id":"a","file_type":"document","source_file":"a.md"}},
{{"id":"b","file_type":"document","source_file":"b.md"}},
{{"id":"concept_x","file_type":"code","source_file":"concept/x.md"}}"#
    );
    let link = |s: &str, t: &str| {
        format!(r#"{{"source":"{s}","target":"{t}","relation":"cites","confidence":"INFERRED"}}"#)
    };
    let links = [
        link("a", "concept_flux"),
        link("a", "concept_flux"),
        link("b", "concept_flux"),
        link("b", "concept_x"),
        // An id no fragment may hold: left out, or `a` is refused and the concept goes with it.
        link("a", "bad/id"),
    ]
    .join(",");
    let out = layer(&nodes, &links, &[("a", "a.md"), ("b", "b.md")]);
    let count = |id: &str| (out[id].nodes.len(), out[id].edges.len());
    assert_eq!((count("a"), count("b")), ((1, 2), (0, 2)));
}

// #447 / D-485: the text documents no extractor reads are notes of --semantic only; `.qmd` is
// Markdown in every build (upstream `DOC_EXTENSIONS`, `_DISPATCH`).
#[test]
fn test_text_documents_are_semantic_notes() {
    use crate::cli::semantic::{add_doc_nodes, collect_notes};
    use crate::model::Extraction;

    let root = TempDir::new();
    write_tree(
        root.path(),
        &[
            ("a.py", "def f():\n    pass\n"),
            ("a.txt", "plain\n"),
            ("t.html", "<h1>hi</h1>\n"),
            ("q.qmd", "# Quarto\n"),
            ("password.txt", "x\n"),
            ("graphify-out/graph.html", "<p>\n"),
        ],
    );
    let rep = crate::detect::collect_files_report(root.path(), 1).expect("walk");
    assert_eq!(rep.files, ["a.py", "q.qmd"]);
    assert_eq!(rep.docs, ["a.txt", "t.html"]);

    let r = root.path().to_str().expect("UTF-8 temp path");
    let (mut out, mut err) = (Vec::<u8>::new(), Vec::<u8>::new());
    cmd_build(&args(&[r]), &mut out, &mut err).expect("build");
    let graph = read_graph(&root.join("graphify-out/graph.json"));
    let graph = crate::detect::go_lossy(graph.as_ref());
    assert!(graph.contains("Quarto"), "{graph}");
    assert!(
        !graph.contains("a.txt") && !graph.contains("t.html"),
        "{graph}"
    );

    let mut ext = Extraction::default();
    ext.nodes.push(crate::model::Node {
        id: "a".into(),
        ..Default::default()
    });
    add_doc_nodes(&mut ext, &rep.docs);
    let got: Vec<(String, String)> = collect_notes(r, &rep.raw, &ext)
        .map(|n| (n.id, n.file))
        .collect();
    let want = |id: &str, f: &str| (id.to_string(), f.to_string());
    assert_eq!(got, [want("a_txt", "a.txt"), want("t", "t.html")]);
}

// D-485: a folder of text documents only is built under --semantic; the shrink guard lets only
// the added `document` node go; a large or colliding document is not lost silently.
#[test]
fn test_text_document_edges_of_the_walk() {
    use crate::cli::semantic::{add_doc_nodes, collect_notes};
    use crate::model::Extraction;

    let docs = TempDir::new();
    write_tree(
        docs.path(),
        &[
            ("release-notes.txt", "a\n"),
            ("release_notes.txt", "b\n"),
            ("release notes.txt", "c\n"),
            ("big.txt", &"x".repeat(200 * 1024 + 1)),
        ],
    );
    let r = docs.path().to_str().expect("UTF-8 temp path");
    let (mut out, mut err) = (Vec::<u8>::new(), Vec::<u8>::new());
    // The unknown backend is reported after the walk, so the walk found something to build.
    let a = args(&[r, "--semantic", "--backend", "none"]);
    let e = cmd_build(&a, &mut out, &mut err).expect_err("unknown backend");
    assert!(e.to_string().contains("unknown semantic backend"), "{e}");

    let mut rep = crate::detect::collect_files_report(docs.path(), 1).expect("walk");
    let mut ext = Extraction::default();
    add_doc_nodes(&mut ext, &rep.docs);
    assert_eq!(ext.nodes.len(), 4);
    assert_eq!(collect_notes(r, &rep.raw, &ext).count(), 3);
    rep.count_docs_as_read();
    assert_eq!((rep.skipped, rep.unclassified.len()), (0, 0));
    assert!(rep.skipped_exts.is_empty());

    // `notes` is the added document node's id; `notes_c4` is some other producer's.
    for (ids, refused) in [(&["notes"][..], false), (&["notes", "notes_c4"], true)] {
        let root = TempDir::new();
        let old: Vec<String> = ids
            .iter()
            .map(|id| format!(r#"{{"id":"{id}","source_file":"notes.txt"}}"#))
            .chain((0..3).map(|i| format!(r#"{{"id":"g{i}","source_file":"gone.py"}}"#)))
            .collect();
        let old = format!(r#"{{"nodes":[{}]}}"#, old.join(","));
        write_tree(
            root.path(),
            &[
                ("m.py", ""),
                ("notes.txt", "n\n"),
                ("graphify-out/graph.json", &old),
            ],
        );
        let r = root.path().to_str().expect("UTF-8 temp path");
        let (mut out, mut err) = (Vec::<u8>::new(), Vec::<u8>::new());
        // A refused write exits 1.
        let built = cmd_build(&args(&[r]), &mut out, &mut err);
        let err = crate::detect::go_lossy(&err);
        assert_eq!(built.is_err(), refused, "{err}");
        assert_eq!(err.contains("refusing to overwrite"), refused, "{err}");
    }
}

// #444, #790: `update` keeps the layer of a text document, from the cache or from graph.json.
#[test]
fn test_update_keeps_the_layer_of_text_documents() {
    let cache = r#"{"a":{"hash":"h","file":"a.txt","nodes":[{"id":"concept_flux","label":"Flux","file_type":"semantic_concept"}],"edges":[{"source":"a","target":"concept_flux","relation":"cites","confidence":"INFERRED"}]}}"#;
    let graph = r#"{"nodes":[{"id":"a","file_type":"document","source_file":"a.txt"},{"id":"concept_flux","label":"Flux","file_type":"semantic_concept"}],"links":[{"source":"a","target":"concept_flux","relation":"cites","confidence":"INFERRED"}]}"#;
    for (name, stored) in [(".graphify_semantic.json", cache), ("graph.json", graph)] {
        let root = TempDir::new();
        write_tree(
            root.path(),
            &[
                ("m.py", "def f():\n    pass\n"),
                ("a.txt", "plain\n"),
                ("bare.txt", "no layer\n"),
                (&format!("graphify-out/{name}"), stored),
            ],
        );
        let r = root.path().to_str().expect("UTF-8 temp path");
        for i in 0..2 {
            write_tree(root.path(), &[(&format!("n{i}.py"), "")]);
            let (mut out, mut err) = (Vec::<u8>::new(), Vec::<u8>::new());
            crate::cli::main::cmd_update(&args(&[r]), &mut out, &mut err).expect("update");
            let graph = read_graph(&root.join("graphify-out/graph.json"));
            let graph = crate::detect::go_lossy(graph.as_ref());
            assert!(graph.contains("concept_flux"), "{name}: {graph}");
            assert!(graph.contains("a.txt"), "{name}: {graph}");
            assert!(!graph.contains("bare.txt"), "{name}: {graph}");
        }
    }
}

// #444: a renamed document is not a no-change `update`, and a tree of documents only updates.
#[test]
fn test_update_drops_a_renamed_document() {
    let cache = r#"{"a":{"hash":"h","file":"a.txt","nodes":[{"id":"concept_flux","label":"Flux","file_type":"semantic_concept"}],"edges":[{"source":"a","target":"concept_flux","relation":"cites","confidence":"INFERRED"}]},"k":{"hash":"h","file":"k.txt","nodes":[{"id":"concept_kept","label":"Kept","file_type":"semantic_concept"}],"edges":[{"source":"k","target":"concept_kept","relation":"cites","confidence":"INFERRED"}]}}"#;
    for code in [Some(("m.py", "def f():\n    pass\n")), None] {
        let root = TempDir::new();
        let mut tree = vec![
            ("a.txt", "plain\n"),
            ("k.txt", "kept\n"),
            ("graphify-out/.graphify_semantic.json", cache),
        ];
        tree.extend(code);
        write_tree(root.path(), &tree);
        let r = root.path().to_str().expect("UTF-8 temp path");
        let update = || {
            let (mut out, mut err) = (Vec::<u8>::new(), Vec::<u8>::new());
            crate::cli::main::cmd_update(&args(&[r]), &mut out, &mut err).expect("update");
            let graph = read_graph(&root.join("graphify-out/graph.json"));
            crate::detect::go_lossy(graph.as_ref())
        };
        update();
        assert!(update().contains("a.txt"));
        std::fs::rename(root.join("a.txt"), root.join("b.txt")).expect("rename");
        let graph = update();
        assert!(!graph.contains("a.txt"), "{code:?}: {graph}");
        assert!(graph.contains("concept_kept"), "{code:?}: {graph}");
    }
}

// #447: a symlink's own name says nothing about its target, so the target is checked too.
#[test]
fn test_links_to_refused_targets_are_not_notes() {
    let root = TempDir::new();
    write_tree(
        root.path(),
        &[
            (".gitignore", "private.log\nbuild_notes/\n"),
            (".env", "KEY=1\n"),
            ("private.log", "p\n"),
            ("build_notes/n", "n\n"),
            ("ok", "o\n"),
        ],
    );
    for (link, target) in [
        ("env.txt", ".env"),
        ("env.png", ".env"),
        ("env.md", ".env"),
        ("log.txt", "private.log"),
        ("dir.md", "build_notes/n"),
        ("ok.txt", "ok"),
        ("ok.md", "ok"),
    ] {
        std::os::unix::fs::symlink(target, root.join(link)).expect("symlink");
    }
    let rep = crate::detect::collect_files_report(root.path(), 1).expect("walk");
    assert_eq!(rep.docs, ["ok.txt"]);
    assert_eq!(rep.files, ["ok.md"]);
}

// #447: the note limit holds for the decoded text, and a note dropped for it is named.
#[test]
fn test_decoded_text_over_the_limit_is_not_a_note() {
    use crate::cli::semantic::{add_doc_nodes, collect_notes};
    use crate::model::Extraction;

    let root = TempDir::new();
    std::fs::write(root.join("cp1251.txt"), vec![0xC0; 100 * 1024]).expect("write");
    let rep = crate::detect::collect_files_report(root.path(), 1).expect("walk");
    let mut ext = Extraction::default();
    add_doc_nodes(&mut ext, &rep.docs);
    let r = root.path().to_str().expect("UTF-8 temp path");
    assert_eq!(collect_notes(r, &rep.raw, &ext).count(), 0);
}

/// A zip of deflated members, as an office file is.
fn zip(parts: &[(&str, &[u8])]) -> Vec<u8> {
    let (mut out, mut dir) = (Vec::new(), Vec::new());
    for (name, body) in parts {
        let packed = deflate::encode(body, deflate::DEFAULT_COMPRESSION).expect("deflate");
        let mut sizes = Vec::new();
        for n in [0, packed.len() as u32, body.len() as u32] {
            sizes.extend(n.to_le_bytes());
        }
        sizes.extend((name.len() as u16).to_le_bytes());
        let offset = out.len() as u32;
        out.extend(b"PK\x03\x04\x14\0\0\0\x08\0\0\0\0\0");
        out.extend(&sizes);
        out.extend([0; 2]);
        out.extend(name.as_bytes());
        out.extend(&packed);
        dir.extend(b"PK\x01\x02\x14\0\x14\0\0\0\x08\0\0\0\0\0");
        dir.extend(&sizes);
        dir.extend([0; 12]);
        dir.extend(offset.to_le_bytes());
        dir.extend(name.as_bytes());
    }
    let (at, len, n) = (out.len() as u32, dir.len() as u32, parts.len() as u16);
    out.extend(dir);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(n.to_le_bytes());
    out.extend(n.to_le_bytes());
    out.extend(len.to_le_bytes());
    out.extend(at.to_le_bytes());
    out.extend([0; 2]);
    out
}

// #444: `update` keeps the layer of images, PDFs and office files.
#[test]
fn test_update_keeps_the_layer_of_media_documents() {
    let docs = [("i", "i.png"), ("p", "p.pdf"), ("w", "w.docx")];
    let cache: Vec<String> = docs
        .iter()
        .map(|(id, file)| {
            format!(
                r#""{id}":{{"hash":"h","file":"{file}","nodes":[{{"id":"concept_{id}","label":"{id}","file_type":"semantic_concept"}}],"edges":[{{"source":"{id}","target":"concept_{id}","relation":"cites","confidence":"INFERRED"}}]}}"#
            )
        })
        .collect();
    let cache = format!("{{{}}}", cache.join(","));
    let root = TempDir::new();
    write_tree(
        root.path(),
        &[
            ("m.py", "def f():\n    pass\n"),
            ("graphify-out/.graphify_semantic.json", &cache),
        ],
    );
    let docx = zip(&[(
        "word/document.xml",
        br#"<w:document xmlns:w="w"><w:p><w:r><w:t>x</w:t></w:r></w:p></w:document>"#,
    )]);
    for (file, bytes) in [
        ("i.png", &b"\x89PNG\r\n\x1a\n"[..]),
        ("p.pdf", b"%PDF-1.4\n"),
        ("w.docx", &docx),
    ] {
        std::fs::write(root.join(file), bytes).expect("write");
    }
    let r = root.path().to_str().expect("UTF-8 temp path");
    let (mut out, mut err) = (Vec::<u8>::new(), Vec::<u8>::new());
    crate::cli::main::cmd_update(&args(&[r]), &mut out, &mut err).expect("update");
    let graph = read_graph(&root.join("graphify-out/graph.json"));
    let graph = crate::detect::go_lossy(graph.as_ref());
    for (id, file) in docs {
        assert!(graph.contains(&format!("concept_{id}")), "{graph}");
        assert!(graph.contains(file), "{graph}");
    }
}

// #447 / D-486..D-488: images and PDFs are media notes, office files are notes of their text.
#[test]
fn test_media_and_office_documents_are_semantic_notes() {
    use crate::cli::semantic::{add_doc_nodes, collect_notes};
    use crate::model::Extraction;
    use crate::semantic::office_text;

    let docx = zip(&[(
        "word/document.xml",
        br#"<w:document xmlns:w="w"><w:body><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr>
<w:r><w:t>Title</w:t></w:r></w:p><w:p><w:r><w:t>Bo</w:t></w:r><w:del><w:r><w:t>gone</w:t></w:r></w:del>
<w:r><w:t>dy</w:t></w:r></w:p></w:body></w:document>"#,
    )]);
    let xlsx = zip(&[
        (
            "xl/workbook.xml",
            br#"<workbook xmlns:r="r"><sheets><sheet name="Costs" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            br#"<Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        ("xl/sharedStrings.xml", b"<sst><si><t>Flux</t></si></sst>"),
        (
            "xl/worksheets/sheet1.xml",
            br#"<worksheet><sheetData><row><c t="s"><v>0</v></c><c><v>7</v></c></row></sheetData></worksheet>"#,
        ),
    ]);
    assert_eq!(
        office_text(&docx, false).as_deref(),
        Some("# Title\nBody\n")
    );
    assert_eq!(
        office_text(&xlsx, true).as_deref(),
        Some("## Sheet: Costs\nFlux | 7\n")
    );
    // A sheet part named twice is read once.
    let twice = zip(&[
        (
            "xl/workbook.xml",
            br#"<workbook xmlns:r="r"><sheet name="A" r:id="rId1"/><sheet name="B" r:id="rId1"/></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            br#"<Relationships><Relationship Id="rId1" Target="s.xml"/></Relationships>"#,
        ),
        ("xl/s.xml", b"<row><c><v>7</v></c></row>"),
    ]);
    assert_eq!(
        office_text(&twice, true).as_deref(),
        Some("## Sheet: A\n7\n")
    );
    // The main part is where `_rels/.rels` says; a tracked old style does not win.
    let online = zip(&[
        (
            "_rels/.rels",
            br#"<Relationships><Relationship Id="rId1" Type="x/officeDocument" Target="/word/document2.xml"/></Relationships>"#,
        ),
        (
            "word/document2.xml",
            br#"<w:document xmlns:w="w"><w:p><w:pPr><w:pStyle w:val="Heading1"/><w:pPrChange><w:pPr>
<w:pStyle w:val="Normal"/></w:pPr></w:pPrChange></w:pPr><w:r><w:t>non</w:t><w:noBreakHyphen/>
<w:t>breaking</w:t><w:ptab/><w:t>tab</w:t></w:r></w:p></w:document>"#,
        ),
    ]);
    assert_eq!(
        office_text(&online, false).as_deref(),
        Some("# non-breaking tab\n")
    );
    // Unreadable shared strings fail the file; a workbook with no cells has no text.
    let book: (&str, &[u8]) = (
        "xl/workbook.xml",
        br#"<workbook xmlns:r="r"><sheet name="S" r:id="rId1"/></workbook>"#,
    );
    let rels: (&str, &[u8]) = (
        "xl/_rels/workbook.xml.rels",
        br#"<Relationships><Relationship Id="rId1" Target="s.xml"/></Relationships>"#,
    );
    let cell: (&str, &[u8]) = ("xl/s.xml", b"<row><c><v>7</v></c></row>");
    let broken = zip(&[book, rels, cell, ("xl/sharedStrings.xml", b"<sst>")]);
    assert_eq!(office_text(&broken, true), None);
    // A long folder name is copied into each relationship's part name, so those are capped.
    let dir = "d".repeat(60_000);
    let root_rels = format!(
        r#"<Relationships><Relationship Type="x/officeDocument" Target="{dir}/w.xml"/></Relationships>"#
    );
    // Bytes that do not compress keep the file under the 200:1 ratio cap.
    let noise: Vec<u8> = (0..4096u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    let long = |n: usize| {
        let many = format!(
            r#"<Relationships>{}</Relationships>"#,
            r#"<Relationship Id="rId1" Target="s.xml"/>"#.repeat(n)
        );
        zip(&[
            ("_rels/.rels", root_rels.as_bytes()),
            (&format!("{dir}/w.xml"), book.1),
            (&format!("{dir}/_rels/w.xml.rels"), many.as_bytes()),
            (&format!("{dir}/s.xml"), cell.1),
            ("noise", &noise),
        ])
    };
    assert!(office_text(&long(1), true).is_some());
    assert_eq!(office_text(&long(600), true), None);
    let empty = zip(&[book, rels, ("xl/s.xml", b"<worksheet/>")]);
    assert_eq!(office_text(&empty, true), None);
    // Over upstream's 200:1 compression ratio.
    let bomb = zip(&[("word/document.xml", &vec![b' '; 1 << 20])]);
    assert_eq!(office_text(&bomb, false), None);

    let root = TempDir::new();
    write_tree(
        root.path(),
        &[
            ("p.pdf", "%PDF-"),
            ("s.svg", "<svg/>"),
            ("x.xcassets/i.pdf", "%PDF-"),
        ],
    );
    std::fs::write(root.join("a.png"), b"\x89PNG\r\n\x1a\n").expect("write");
    // A Git LFS pointer in place of the image.
    let pointer = "version https://git-lfs.github.com/spec/v1\n";
    std::fs::write(root.join("lfs.png"), pointer).expect("write");
    std::fs::write(root.join("big.png"), vec![0; 5 * 1024 * 1024 + 1]).expect("write");
    std::fs::write(root.join("d.docx"), &docx).expect("write");
    std::fs::write(root.join("e.png"), b"").expect("write");
    let rep = crate::detect::collect_files_report(root.path(), 1).expect("walk");
    assert_eq!(
        rep.docs,
        [
            "a.png", "big.png", "d.docx", "e.png", "lfs.png", "p.pdf", "s.svg"
        ]
    );

    let mut ext = Extraction::default();
    add_doc_nodes(&mut ext, &rep.docs);
    let types: Vec<&str> = ext.nodes.iter().map(|n| n.file_type.as_str()).collect();
    assert_eq!(
        types,
        [
            "image", "image", "document", "image", "image", "paper", "image"
        ]
    );
    let r = root.path().to_str().expect("UTF-8 temp path");
    let got: Vec<(String, Option<&str>, String)> = collect_notes(r, &rep.raw, &ext)
        .map(|n| (n.file, n.media.map(|m| m.media_type), n.content))
        .collect();
    let want = |f: &str, m, c: &str| (f.to_string(), m, c.to_string());
    assert_eq!(
        got,
        [
            want("a.png", Some("image/png"), ""),
            want("d.docx", None, "# Title\nBody\n"),
            want("p.pdf", Some("application/pdf"), ""),
            want("s.svg", None, "<svg/>"),
        ]
    );
}

// A wrong-case target names the same file on a case-insensitive filesystem. `.GIT` is a real
// directory here, so the case-sensitive ones check the `.git` rule too.
#[test]
fn test_links_with_wrong_case_targets_are_not_notes() {
    let root = TempDir::new();
    write_tree(
        root.path(),
        &[
            (".gitignore", "private/\n*.local\n"),
            (".GIT/config", "c\n"),
            ("private/creds", "p\n"),
            ("cfg.local", "l\n"),
            ("ok", "o\n"),
        ],
    );
    for (link, target) in [
        ("priv.txt", "PRIVATE/creds"),
        ("priv.md", "PRIVATE/creds"),
        ("local.txt", "CFG.LOCAL"),
        ("git.txt", ".GIT/config"),
        ("ok.txt", "ok"),
    ] {
        std::os::unix::fs::symlink(target, root.join(link)).expect("symlink");
    }
    let rep = crate::detect::collect_files_report(root.path(), 1).expect("walk");
    assert_eq!(rep.docs, ["ok.txt"]);
    assert!(rep.files.is_empty(), "{:?}", rep.files);
}

// #444: `update` keeps the cached layer of a note that has grown past the size limit.
#[test]
fn test_keep_replays_a_note_over_the_size_limit() {
    use crate::cli::semantic::keep;
    use crate::model::{Extraction, Node};

    let root = TempDir::new();
    let cache = r#"{"big":{"hash":"h","nodes":[{"id":"concept_flux","label":"Flux","file_type":"concept"}],"edges":[]}}"#;
    write_tree(
        root.path(),
        &[("graphify-out/.graphify_semantic.json", cache)],
    );
    std::fs::write(root.join("big.md"), vec![b'a'; 250 * 1024]).expect("write");
    let ext = Extraction {
        nodes: vec![Node {
            id: "big".into(),
            file_type: "document".into(),
            source_file: "big.md".into(),
            ..Node::default()
        }],
        ..Extraction::default()
    };
    let r = root.path().to_str().expect("UTF-8 temp path");
    let out_dir = format!("{r}/graphify-out");
    let (out, _) = keep(r, &Default::default(), &[], ext, &out_dir);
    assert!(out.nodes.iter().any(|n| n.id == "concept_flux"));
}

// #1015: an embedded image is cited from its page; an embed of a source file is not.
#[test]
fn test_embedded_image_is_cited_from_its_page() {
    use super::{cmd_build, cmd_update};

    let root = TempDir::new();
    write_tree(
        root.path(),
        &[
            (
                "docs/a.md",
                "# A\n\n![arch](img/dia%20gram.png \"t\")\n![code](../gen.py)\n![ref][r]\n![gone](img/gone.png)\n\n[r]: img/other.png\n",
            ),
            ("docs/img/dia gram.png", "png"),
            ("docs/img/other.png", "png"),
            // The heading `Install` holds the plain id of the page `guide_install.md`.
            ("docs/guide.md", "# Guide\n\n## Install\n"),
            ("docs/guide_install.md", "# Page\n\n![o](img/other.png)\n"),
            ("gen.py", "def gen():\n    pass\n"),
        ],
    );
    let a = args(&[root.path().to_str().expect("UTF-8 temp path")]);
    let (mut out, mut err) = (Vec::<u8>::new(), Vec::<u8>::new());
    // The references of the graph whose target is the image layer or no node.
    let cited = |root: &TempDir| {
        let data = std::fs::read(root.join("graphify-out/graph.json")).expect("graph.json");
        let g: gostd::json::Value = gostd::json::unmarshal(&data).expect("JSON");
        let text = String::from_utf8(data).expect("UTF-8");
        let gostd::json::Value::Object(g) = &g else {
            panic!("no object")
        };
        let Some(gostd::json::Value::Array(links)) = g.get("links") else {
            panic!("no links: {text}")
        };
        let get = |l: &gostd::json::Value, k: &str| match l {
            gostd::json::Value::Object(m) => match m.get(k) {
                Some(gostd::json::Value::String(s)) => s.clone(),
                _ => String::new(),
            },
            _ => String::new(),
        };
        links
            .iter()
            .filter(|l| get(l, "relation") == "references")
            .map(|l| (get(l, "source"), get(l, "target")))
            .collect::<Vec<_>>()
    };

    // A plain build has no image node: no edge, no stub.
    cmd_build(&a, &mut out, &mut err).expect("build");
    assert_eq!(cited(&root), []);

    // The layer of an earlier `build --semantic`, which `update` replays.
    let layer = |id: &str| {
        format!(
            r#""{id}":{{"hash":"h","nodes":[{{"id":"c_{id}","label":"C","file_type":"concept"}}],"edges":[]}}"#
        )
    };
    let cache = format!(
        "{{{},{}}}",
        layer("docs_img_dia_gram"),
        layer("docs_img_other")
    );
    std::fs::write(root.join("graphify-out/.graphify_semantic.json"), cache).expect("write");
    cmd_update(&a, &mut out, &mut err).expect("update");
    let got = cited(&root);
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(
        got.contains(&("docs_a".into(), "docs_img_dia_gram".into())),
        "{got:?}"
    );
    assert!(
        got.iter()
            .any(|(s, t)| s.starts_with("docs_guide_install_") && t == "docs_img_other"),
        "{got:?}"
    );
}
