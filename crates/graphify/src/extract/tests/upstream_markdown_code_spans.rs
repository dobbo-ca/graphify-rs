//! Upstream graphify v0.9.107 `tests/test_markdown_code_spans.py`: 36 of 46 tests, asserting
//! graphify-go v0.12.0 (sources inline, no fixture).
//!
//! Go's model of a code span differs from upstream's in three ways that every case reflects:
//! - The source of a `references` edge is the document's concept node (`make_id` of the path
//!   without `.md`, `markdown.go` MDRef `FromID`); upstream draws it from the heading that holds
//!   the span. A case that asserts a heading's edges asserts the document's.
//! - Go binds a span that is an identifier or a `.`/`::` chain of them
//!   (`resolve.go:1057` `mdCodeSymbol`) to the one code definition of that name whose
//!   qualifiers match, as EXTRACTED. Since D-044 (B08) a bare function or method span also needs
//!   evidence, as upstream asks; since D-158 (B48, B47) a trailing `()` is evidence, `App\Ns\Type`
//!   binds, and source files and vault-wide wikilinks are linked; since #872 a `path::Sym` span
//!   binds in its file.
//! - A link resolves to any corpus file (`resolve.go:1373`), and its edge targets
//!   `make_id(path without extension)` for markdown and `make_id(path)` for any other file (D-158).
//!
//! Each case that asserts another value carries `pins Go v0.12.0 (...)` with its bead.
//!
//! Not ported (10): `test_code_span_mentions_are_classified` (`_code_span_mention`),
//! `test_cited_file_matching` (`_match_cited_file`),
//! `test_extract_markdown_reports_mentions_as_markdown_raw_calls` (the `raw_calls` channel and
//! its heading owners and path qualifiers), `test_owner_evidence_survives_an_edge_that_already_
//! exists` and `test_target_with_no_source_file_is_safely_skipped`
//! (`resolve_markdown_mentions` on hand-made dicts), `test_cited_file_fallback_respects_explicit_
//! relative_discipline` and `test_escaping_citation_does_not_match_in_corpus_file`
//! (`_match_cited_file_any_form`): Python internals; `test_mentions_survive_a_rebuild_over_an_
//! existing_graph`, `test_file_citation_evidence_survives_a_rebuild` (`watch._rebuild_code`) and
//! `test_mentions_survive_the_extraction_cache` (Python's cache): the Python pipeline.

use std::collections::BTreeSet;

use super::extract_markdown;
use crate::extract::{Result, file_from_bytes, resolve};
use crate::idutil::make_id;
use crate::model::{Confidence, Extraction, Relation};

const WIDGET_PY: &str = "class Widget:
    def render(self):
        return \"w\"


def helper():
    return Widget()
";

const GADGET_PY: &str = "class Gadget:
    def render(self):
        return \"g\"


def helper():
    return Gadget()
";

const GUIDE_MD: &str = "# Guide

Start with `Widget`; `str` and `print()` are built-ins.

## Rendering

`Widget` draws through `Widget.render()`; `helper()` is defined twice.

```python
print(Widget)
```

## Pinned

See `src/widget.py::Widget::render` and `src/gadget.py::helper`.
Also `../src/widget.py::Widget` and the missing `src/nowhere.py::Widget`.
";

/// Upstream `_extract`: every file extracted and resolved together.
struct Run {
    results: Vec<Result>,
    ext: Extraction,
}

fn run(files: &[(&str, &str)]) -> Run {
    let results: Vec<Result> = files
        .iter()
        .map(|(rel, src)| file_from_bytes(rel, src.as_bytes()))
        .collect();
    let names: Vec<String> = files.iter().map(|(rel, _)| rel.to_string()).collect();
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    let ext = resolve(&results, &names, workers);
    Run { results, ext }
}

impl Run {
    /// The id of the definition `name` in `file` (upstream `_node(r, label, file)`).
    fn def(&self, file: &str, name: &str) -> String {
        self.results
            .iter()
            .flat_map(|r| &r.defs)
            .find(|d| d.file == file && d.name == name)
            .map(|d| d.id)
            .unwrap_or_else(|| panic!("no definition {name} in {file}"))
            .to_string()
    }

    /// The targets of the `references` edges from `src`.
    fn refs(&self, src: &str) -> BTreeSet<String> {
        self.ext
            .edges
            .iter()
            .filter(|e| e.relation == Relation::REFERENCES && e.source == src)
            .map(|e| e.target.to_string())
            .collect()
    }
}

/// The concept node id of the markdown file `rel`.
fn doc(rel: &str) -> String {
    make_id(&[rel.strip_suffix(".md").unwrap_or(rel)])
}

fn set<S: AsRef<str>>(ids: &[S]) -> BTreeSet<String> {
    ids.iter().map(|s| s.as_ref().to_string()).collect()
}

// pins Go v0.12.0 (the span is an MDRef of the document's concept node); upstream 0.9.107 owns
// it by the heading -> P3
#[test]
fn test_extract_markdown_heading_code_span_belongs_to_that_heading() {
    let r = extract_markdown("api.md", b"# API\n\n## `Widget`\n\nText.\n");
    assert!(
        r.nodes.iter().any(|n| n.label == "`Widget`"),
        "{:?}",
        r.nodes
    );
    let refs: Vec<(&str, &str)> = r
        .md_refs
        .iter()
        .map(|m| (m.from_id.as_str(), m.target.as_str()))
        .collect();
    assert_eq!(refs, [("api", "Widget")]);
}

// pins Go v0.12.0 (`Widget` and `Widget.render()` bind from the document, EXTRACTED; `helper()`
// is defined twice); upstream 0.9.107 binds them per heading, INFERRED for bare names -> P3
// (B48). #872: `src/gadget.py::helper` binds in its file
// nogrammar test (ihc.17): needs resolve
#[test]
fn test_mentions_resolve_to_references_edges_end_to_end() {
    let r = run(&[
        ("src/widget.py", WIDGET_PY),
        ("src/gadget.py", GADGET_PY),
        ("docs/guide.md", GUIDE_MD),
    ]);
    let guide = doc("docs/guide.md");
    let widget = r.def("src/widget.py", "Widget");
    let render = r.def("src/widget.py", "render");
    let helper = r.def("src/gadget.py", "helper");
    assert_eq!(r.refs(&guide), set(&[&widget, &render, &helper]));
    let e = r
        .ext
        .edges
        .iter()
        .find(|e| e.relation == Relation::REFERENCES && e.source == guide)
        .unwrap();
    assert_eq!(e.confidence, Confidence::EXTRACTED);
    // No mention becomes a call.
    assert!(
        !r.ext
            .edges
            .iter()
            .any(|e| e.relation == Relation::CALLS && e.source == guide)
    );
}

// nogrammar test (ihc.17): needs resolve
#[test]
fn test_ambiguous_bare_name_yields_no_edge() {
    let r = run(&[
        ("a/thing.py", "class Thing:\n    pass\n"),
        ("b/thing.py", "class Thing:\n    pass\n"),
        ("notes.md", "# Notes\n\nUse `Thing`.\n"),
    ]);
    assert!(r.refs(&doc("notes.md")).is_empty());
}

// nogrammar test (ihc.17): needs resolve
#[test]
fn test_dotted_mentions_need_qualifier_evidence() {
    let widget_py = format!("{WIDGET_PY}\n\ndef sleep():\n    pass\n");
    let gadget_py = format!("{GADGET_PY}\n\ndef toml():\n    pass\n");
    let r = run(&[
        ("src/widget.py", widget_py.as_str()),
        ("src/gadget.py", gadget_py.as_str()),
        (
            "docs/notes.md",
            concat!(
                "# Notes\n\n",
                "`time.sleep` and `pyproject.toml` are not this repo's sleep or toml.\n",
                "`widget.Widget`, `src.gadget.Gadget` and `Widget.render` are.\n",
                "`Gadget.helper` is not: `helper` is not owned by `Gadget`.\n"
            ),
        ),
    ]);
    let widget = r.def("src/widget.py", "Widget");
    let gadget = r.def("src/gadget.py", "Gadget");
    let widget_render = r.def("src/widget.py", "render");
    assert_eq!(
        r.refs(&doc("docs/notes.md")),
        set(&[&widget, &gadget, &widget_render])
    );
}

// D-158: `App\Services\Mailer` binds after dropping the namespace no file spells, and
// `Mailer::send()` binds `send` owned by `Mailer`; `Foo::CONST` and `Foo::class` bind nothing
// nogrammar test (ihc.17): needs resolve
#[test]
fn test_namespace_and_member_chains_resolve() {
    let r = run(&[
        (
            "mailer.py",
            "class Mailer:\n    def send(self):\n        return 1\n",
        ),
        (
            "gadget.py",
            "class Gadget:\n    def send(self):\n        return 2\n",
        ),
        (
            "README.md",
            concat!(
                "# Mail\n\n",
                "See `App\\Services\\Mailer` and `Mailer::send()`.\n\n",
                "## Constants\n\n",
                "`Foo::CONST` and `Foo::class` land on nothing.\n"
            ),
        ),
    ]);
    assert_eq!(
        r.refs(&doc("README.md")),
        set(&[r.def("mailer.py", "Mailer"), r.def("mailer.py", "send")])
    );
}

// D-158: a leading `\` and `Type::UPPER`, `Type::class` without `()` bind nothing; with `()` a
// constant-looking name is a call
#[test]
fn test_leading_backslash_and_class_constants_bind_nothing() {
    let r = run(&[
        (
            "src/Mailer.php",
            concat!(
                "<?php\n",
                "namespace App\\Services;\n",
                "class Mailer {\n",
                "    const MAXV = 3;\n",
                "    public function send() {}\n",
                "}\n",
                "function MAXV() {}\n"
            ),
        ),
        (
            "README.md",
            concat!(
                "# Docs\n\n",
                "Use `\\App\\Services\\Mailer` and `Mailer::MAXV` and `Mailer::class`.\n"
            ),
        ),
    ]);
    assert!(r.refs(&doc("README.md")).is_empty());
}

// D-044: a bare method span binds only when the document cites its class (was Go: any unique name)
// nogrammar test (ihc.17): needs resolve
#[test]
fn test_bare_lowercase_word_does_not_link_to_an_unrelated_method() {
    let r = run(&[
        (
            "cache.py",
            "class Cache:\n    def redis(self):\n        return 'connection'\n",
        ),
        (
            "README.md",
            "# Queue\n\nJobs run on `redis` (the server, not our code).\n",
        ),
    ]);
    assert!(r.refs(&doc("README.md")).is_empty());
}

// nogrammar test (ihc.17): needs resolve
#[test]
fn test_bare_method_mention_survives_when_the_document_cites_its_class() {
    let r = run(&[
        (
            "handler.py",
            "class HandlerResult:\n    def successWithWarnings(self):\n        return 1\n",
        ),
        (
            "notes.md",
            "# Notes\n\n`HandlerResult` returns `successWithWarnings`.\n",
        ),
    ]);
    let method = r.def("handler.py", "successWithWarnings");
    assert!(r.refs(&doc("notes.md")).contains(&method));
}

// D-158: a span ending in `()` is the name, and the parentheses are evidence (upstream pass 1)
// nogrammar test (ihc.17): needs resolve
#[test]
fn test_bare_method_with_parentheses_still_resolves() {
    let r = run(&[
        (
            "cache.py",
            "class Cache:\n    def redis(self):\n        return 'connection'\n",
        ),
        ("notes.md", "# Notes\n\nCall `redis()` on the cache.\n"),
    ]);
    assert_eq!(r.refs(&doc("notes.md")), set(&[r.def("cache.py", "redis")]));
}

// D-044: a bare lowercase function span needs evidence (was Go: any unique name)
// nogrammar test (ihc.17): parses javascript (ihc.26); also needs resolve (ihc.18)
#[test]
fn test_bare_lowercase_word_does_not_link_to_an_unrelated_function() {
    let r = run(&[
        (
            "web/charts.js",
            "export function token(name) {\n  return name;\n}\n",
        ),
        (
            "docs/feed.md",
            "# Quote feed\n\nThe client sends the API key as the `token` query parameter.\n",
        ),
    ]);
    assert!(r.refs(&doc("docs/feed.md")).is_empty());
}

// D-158 and D-044: `palette()` binds, and as a cited symbol of the file licenses `token`
// nogrammar test (ihc.17): parses javascript (ihc.26); also needs resolve (ihc.18)
#[test]
fn test_bare_function_mention_survives_when_the_document_cites_another_symbol_from_its_file() {
    let r = run(&[
        (
            "web/charts.js",
            concat!(
                "export function palette() { return 'dark'; }\n",
                "export function token(name) { return name; }\n"
            ),
        ),
        (
            "docs/feed.md",
            "# Quote feed\n\nWalks through charts, mentions `palette()` and then `token`.\n",
        ),
    ]);
    assert_eq!(
        r.refs(&doc("docs/feed.md")),
        set(&[
            r.def("web/charts.js", "palette"),
            r.def("web/charts.js", "token")
        ])
    );
}

// D-158: `deploy()` binds, the parentheses being evidence
// nogrammar test (ihc.17): needs resolve
#[test]
fn test_bare_function_with_parentheses_still_resolves() {
    let r = run(&[
        ("deploy.py", "def deploy():\n    pass\n"),
        ("notes.md", "# Notes\n\nRun `deploy()` after the tests.\n"),
    ]);
    assert_eq!(
        r.refs(&doc("notes.md")),
        set(&[r.def("deploy.py", "deploy")])
    );
}

// nogrammar test (ihc.17): needs resolve
#[test]
fn test_bare_function_survives_when_a_class_in_its_file_is_cited() {
    let r = run(&[
        (
            "deploy.py",
            "class Deployer:\n    pass\n\ndef deploy():\n    pass\n",
        ),
        ("notes.md", "# Notes\n\nUse `Deployer` then run `deploy`.\n"),
    ]);
    assert!(
        r.refs(&doc("notes.md"))
            .contains(&r.def("deploy.py", "deploy"))
    );
}

// D-044: evidence cited in another document does not count (was Go: any unique name)
// nogrammar test (ihc.17): parses javascript (ihc.26); also needs resolve (ihc.18)
#[test]
fn test_function_evidence_cited_in_another_document_does_not_count() {
    let r = run(&[
        (
            "web/charts.js",
            concat!(
                "export function palette() { return 'dark'; }\n",
                "export function token(name) { return name; }\n"
            ),
        ),
        ("a.md", "# A\n\nUses `palette()`.\n"),
        ("b.md", "# B\n\nSends `token`.\n"),
    ]);
    assert!(r.refs(&doc("b.md")).is_empty());
}

// D-044: an owner cited in another document does not count (was Go: any unique name)
// nogrammar test (ihc.17): needs resolve
#[test]
fn test_owner_cited_in_another_document_does_not_count() {
    let r = run(&[
        (
            "handler.py",
            "class HandlerResult:\n    def successWithWarnings(self):\n        return 1\n",
        ),
        ("a.md", "# A\n\n`HandlerResult` is the result type.\n"),
        ("b.md", "# B\n\nReads `successWithWarnings`.\n"),
    ]);
    assert!(r.refs(&doc("b.md")).is_empty());
}

// nogrammar test (ihc.17): needs resolve
#[test]
fn test_dotted_mention_resolves_when_method_name_is_a_builtin() {
    let r = run(&[
        (
            "src/repo.py",
            concat!(
                "class Repository:\n",
                "    def open(self):\n",
                "        return 1\n",
                "    def connect(self):\n",
                "        return 2\n"
            ),
        ),
        (
            "docs/notes.md",
            "# Notes\n\nSee `Repository.open` and `Repository.connect`.\n",
        ),
    ]);
    let cited = r.refs(&doc("docs/notes.md"));
    assert!(cited.contains(&r.def("src/repo.py", "open")));
    assert!(cited.contains(&r.def("src/repo.py", "connect")));
}

// nogrammar test (ihc.17): parses javascript (ihc.26); also needs resolve (ihc.18)
#[test]
fn test_bare_function_survives_when_file_is_cited() {
    let r = run(&[
        (
            "web/charts.js",
            "export function token(name) { return name; }\n",
        ),
        (
            "docs/span.md",
            "# Span\n\n- `web/charts.js` \u{2014} uses `token` to read styles.\n",
        ),
        (
            "docs/link.md",
            "# Link\n\nSee [charts](../web/charts.js). Uses `token`.\n",
        ),
    ]);
    let token = r.def("web/charts.js", "token");
    assert!(r.refs(&doc("docs/span.md")).contains(&token));
    assert!(r.refs(&doc("docs/link.md")).contains(&token));
}

// D-044: two bare single-word functions of one file with no other citation bind nothing (was Go: both)
// nogrammar test (ihc.17): parses javascript (ihc.26); also needs resolve (ihc.18)
#[test]
fn test_two_bare_functions_from_one_file_with_no_other_citation_yield_no_edge() {
    let r = run(&[
        (
            "web/charts.js",
            concat!(
                "export function palette() { return 'dark'; }\n",
                "export function token(name) { return name; }\n"
            ),
        ),
        ("notes.md", "# Notes\n\nCalls `palette` then `token`.\n"),
    ]);
    assert!(r.refs(&doc("notes.md")).is_empty());
}

// nogrammar test (ihc.17): needs resolve
#[test]
fn test_bare_function_resolves_when_class_is_cited_after_it_in_document() {
    let r = run(&[
        (
            "deploy.py",
            "class Deployer:\n    pass\n\ndef deploy():\n    pass\n",
        ),
        (
            "notes.md",
            "# Notes\n\nRun `deploy` first. Then use `Deployer`.\n",
        ),
    ]);
    let refs = r.refs(&doc("notes.md"));
    assert!(refs.contains(&r.def("deploy.py", "deploy")));
    assert!(refs.contains(&r.def("deploy.py", "Deployer")));
}

// #872: the path-qualified span binds, and is the evidence of `deploy`, as upstream (Go: no edge)
// nogrammar test (ihc.17): needs resolve
#[test]
fn test_bare_function_survives_with_path_qualified_evidence() {
    let r = run(&[
        (
            "deploy.py",
            "class Deployer:\n    pass\n\ndef deploy():\n    pass\n",
        ),
        (
            "notes.md",
            "# Notes\n\nSee `deploy.py::Deployer`. Then run `deploy`.\n",
        ),
    ]);
    assert_eq!(
        r.refs(&doc("notes.md")),
        set(&[r.def("deploy.py", "Deployer"), r.def("deploy.py", "deploy")])
    );
}

// D-235 (#341): a class nested in a class is a definition, as upstream; Go reads none.
// nogrammar test (ihc.17): needs resolve
#[test]
fn test_nested_class_resolves_standalone() {
    let r = run(&[
        ("tree.py", "class Outer:\n    class Inner:\n        pass\n"),
        ("notes.md", "# Notes\n\nUse `Inner`.\n"),
    ]);
    assert!(r.refs(&doc("notes.md")).contains("tree_py_outer_inner"));
}

// nogrammar test (ihc.17): needs resolve
#[test]
fn test_bare_function_with_snake_case_or_camel_case_resolves_without_file_citation() {
    let r = run(&[
        (
            "build.py",
            concat!(
                "def deduplicate_by_label():\n    pass\n\n",
                "def buildFromJson():\n    pass\n"
            ),
        ),
        (
            "notes.md",
            "# Notes\n\nCalls `deduplicate_by_label` and `buildFromJson`.\n",
        ),
    ]);
    let refs = r.refs(&doc("notes.md"));
    assert!(refs.contains(&r.def("build.py", "deduplicate_by_label")));
    assert!(refs.contains(&r.def("build.py", "buildFromJson")));
}

// D-158: `palette()` binds, and the bare `palette` in the next section is the same edge
// nogrammar test (ihc.17): parses javascript (ihc.26); also needs resolve (ihc.18)
#[test]
fn test_bare_function_mention_survives_when_symbol_itself_cited_with_parentheses() {
    let r = run(&[
        (
            "web/charts.js",
            "export function palette() { return 'dark'; }\n",
        ),
        (
            "docs/guide.md",
            concat!(
                "# Overview\n\n",
                "Call `palette()` to configure theme.\n\n",
                "## Details\n\n",
                "Reads `palette` for current colors.\n"
            ),
        ),
    ]);
    assert_eq!(
        r.refs(&doc("docs/guide.md")),
        set(&[r.def("web/charts.js", "palette")])
    );
}

// D-158: the link edge targets the file node make_id("web/charts.js")
// nogrammar test (ihc.17): parses javascript (ihc.26); also needs resolve (ihc.18)
#[test]
fn test_link_to_scanned_source_file_is_a_reference_and_licenses_bare_mentions() {
    let r = run(&[
        (
            "web/charts.js",
            "export function token(name) { return name; }\n",
        ),
        (
            "docs/guide.md",
            "# Guide\n\nSee [charts](../web/charts.js). Sends `token`.\n",
        ),
    ]);
    let guide = doc("docs/guide.md");
    let refs = r.refs(&guide);
    assert!(refs.contains(&r.def("web/charts.js", "token")));
    let link = make_id(&["web/charts.js"]);
    let e = r
        .ext
        .edges
        .iter()
        .find(|e| e.relation == Relation::REFERENCES && e.source == guide && e.target == link)
        .unwrap_or_else(|| panic!("no link edge; refs {refs:?}"));
    assert_eq!(e.confidence, Confidence::EXTRACTED);
    assert!(!refs.contains(&make_id(&["web/charts"])));
}

// pins Go v0.12.0 (the link and the span are MDRefs of the document, targets as written);
// upstream 0.9.107 records the link as a `file_link` citation raw call -> P3 (B47)
#[test]
fn test_extract_markdown_records_a_source_file_link_as_a_citation() {
    let r = extract_markdown(
        "docs/guide.md",
        b"# Guide\n\nSee [charts](../web/charts.js) and `token`.\n",
    );
    assert!(r.edges.iter().all(|e| e.relation == Relation::CONTAINS));
    let refs: Vec<(&str, &str)> = r
        .md_refs
        .iter()
        .map(|m| (m.from_id.as_str(), m.target.as_str()))
        .collect();
    assert_eq!(
        refs,
        [("docs_guide", "../web/charts.js"), ("docs_guide", "token")]
    );
}

// nogrammar test (ihc.17): needs resolve
#[test]
fn test_link_to_unscanned_source_file_yields_no_edge_or_phantom() {
    // ../outside/script.py exists on disk upstream but is not in the corpus.
    let r = run(&[(
        "docs/guide.md",
        "# Guide\n\nSee [script](../outside/script.py).\n",
    )]);
    assert!(
        r.ext.edges.iter().all(|e| e.relation == Relation::CONTAINS),
        "{:?}",
        r.ext.edges
    );
}

// D-158: `[[setup.py]]` misses docs/ and resolves anywhere in the vault: the page links the file
// node
// nogrammar test (ihc.17): needs resolve
#[test]
fn test_wikilink_to_scanned_source_file_yields_only_a_file_edge() {
    let r = run(&[
        ("setup.py", "def setup():\n    pass\n"),
        ("docs/guide.md", "# Guide\n\nSee [[setup.py]].\n"),
    ]);
    assert_eq!(
        r.refs(&doc("docs/guide.md")),
        set(&[make_id(&["setup.py"])])
    );
}

// D-158 (upstream a93/vault, vault2): a wikilink resolves vault-wide, the shallowest path first
// then byte order; a path-qualified link whose path is missing links nothing (no scan-root retry)
#[test]
fn test_wikilinks_resolve_vault_wide() {
    let r = run(&[
        (
            "notes/home.md",
            "# Home\nSee [[notes/sub/Page]] and [[Other]] and [[sub/Page]].\n",
        ),
        ("notes/other/Other.md", "# Other\n"),
        ("notes/sub/Page.md", "# Page\n"),
        (
            "sub/home.md",
            "# Home\nSee [[Corp/wiki/Fox]] and [[Dup]].\n",
        ),
        ("wiki/Fox.md", "# Fox\n"),
        ("a/b/Dup.md", "# Dup\n"),
        ("a/Dup.md", "# Dup\n"),
        ("z/Dup.md", "# Dup\n"),
    ]);
    assert_eq!(
        r.refs(&doc("notes/home.md")),
        set(&[doc("notes/sub/Page.md"), doc("notes/other/Other.md")])
    );
    assert_eq!(r.refs(&doc("sub/home.md")), set(&[doc("a/Dup.md")]));
}

// nogrammar test (ihc.17): needs resolve
#[test]
fn test_single_word_pascal_case_function_resolves_standalone() {
    let r = run(&[
        ("worker.go", "package worker\n\nfunc Serve() {}\n"),
        ("docs/guide.md", "# Guide\n\n`Serve` starts the server.\n"),
    ]);
    assert!(
        r.refs(&doc("docs/guide.md"))
            .contains(&r.def("worker.go", "Serve"))
    );
}

// D-044: a bare lowercase Go function needs evidence (was Go: any unique name)
// nogrammar test (ihc.17): needs resolve
#[test]
fn test_single_word_lowercase_function_still_needs_evidence() {
    let r = run(&[
        ("worker.go", "package worker\n\nfunc serve() {}\n"),
        ("docs/guide.md", "# Guide\n\n`serve` starts the server.\n"),
    ]);
    assert!(r.refs(&doc("docs/guide.md")).is_empty());
}

// D-044 and D-158: `palette()` binds from its own section; the bare `token` of a sibling section
// does not (#567, as upstream 0.9.107)
// nogrammar test (ihc.17): parses javascript (ihc.26); also needs resolve (ihc.18)
#[test]
fn test_bare_function_mention_in_a_sibling_section_needs_its_own_evidence() {
    let charts_js = concat!(
        "export function palette() { return 'dark'; }\n",
        "export function token(name) { return name; }\n"
    );
    let r = run(&[
        ("web/charts.js", charts_js),
        (
            "docs/guide.md",
            concat!(
                "# Charts\n\n",
                "`palette()` configures the theme.\n\n",
                "# Token notes\n\n",
                "The API key travels as the `token` query parameter.\n"
            ),
        ),
    ]);
    assert_eq!(
        r.refs(&doc("docs/guide.md")),
        set(&[r.def("web/charts.js", "palette")])
    );

    // ...and the bare `palette` is the same edge.
    let r = run(&[
        ("web/charts.js", charts_js),
        (
            "docs/guide.md",
            concat!(
                "# Charts\n\n",
                "`palette()` configures the theme.\n\n",
                "## Colors\n\n",
                "Reads `palette` for the current scheme.\n"
            ),
        ),
    ]);
    assert_eq!(
        r.refs(&doc("docs/guide.md")),
        set(&[r.def("web/charts.js", "palette")])
    );
}

// D-044: PascalCase is no evidence in a language that does not export by case (was Go: any unique
// name binds)
// nogrammar test (ihc.17): needs resolve
#[test]
fn test_pascal_case_in_a_lowercase_convention_language_needs_evidence() {
    let r = run(&[
        ("build.py", "def Token():\n    pass\n"),
        ("notes.md", "# Notes\n\n`Token` builds the response.\n"),
    ]);
    assert!(r.refs(&doc("notes.md")).is_empty());

    // With the defining file cited, the same mention resolves.
    let r = run(&[
        ("build.py", "def Token():\n    pass\n"),
        (
            "notes.md",
            "# Notes\n\nSee `build.py`. `Token` builds the response.\n",
        ),
    ]);
    assert!(
        r.refs(&doc("notes.md"))
            .contains(&r.def("build.py", "Token"))
    );
}

// nogrammar test (ihc.17): parses javascript (ihc.26); also needs resolve (ihc.18)
#[test]
fn test_file_span_is_evidence_but_not_a_doc_file_edge() {
    let r = run(&[
        (
            "web/charts.js",
            "export function token(name) { return name; }\n",
        ),
        (
            "docs/span.md",
            "# Span\n\n- `web/charts.js` \u{2014} uses `token` to read styles.\n",
        ),
    ]);
    assert!(
        r.refs(&doc("docs/span.md"))
            .contains(&r.def("web/charts.js", "token"))
    );
    let refs = r
        .ext
        .edges
        .iter()
        .filter(|e| e.relation == Relation::REFERENCES)
        .count();
    assert_eq!(refs, 1, "a span is evidence, not a link: no doc->file edge");
}

// #567: a link in one section does not license a mention in a sibling one (upstream 0.9.107)
// nogrammar test (ihc.17): parses javascript (ihc.26); also needs resolve (ihc.18)
#[test]
fn test_source_file_link_in_heading_does_not_license_sibling_heading() {
    let r = run(&[
        (
            "web/charts.js",
            "export function token(name) { return name; }\n",
        ),
        (
            "docs/guide.md",
            concat!(
                "# Charts\n\n",
                "See [charts](../web/charts.js).\n\n",
                "# Authentication\n\n",
                "Sends `token` for auth.\n"
            ),
        ),
    ]);
    assert!(
        !r.refs(&doc("docs/guide.md"))
            .contains(&r.def("web/charts.js", "token"))
    );
}

// nogrammar test (ihc.17): parses javascript (ihc.26); also needs resolve (ihc.18)
#[test]
fn test_missing_source_link_does_not_reference_other_files() {
    let r = run(&[
        (
            "web/charts.js",
            "export function token(name) { return name; }\n",
        ),
        ("docs/guide.md", "# Guide\n\nSee [charts](web/charts.js).\n"),
    ]);
    let refs = r.refs(&doc("docs/guide.md"));
    assert!(!refs.contains(&make_id(&["web/charts.js"])), "{refs:?}");
    assert!(!refs.contains(&make_id(&["web/charts"])), "{refs:?}");
}

// D-158: the definition's link edge targets the file node make_id("web/charts.js")
// nogrammar test (ihc.17): parses javascript (ihc.26); also needs resolve (ihc.18)
#[test]
fn test_reference_style_use_licenses_its_own_section() {
    let r = run(&[
        (
            "web/charts.js",
            "export function token(name) { return name; }\n",
        ),
        (
            "docs/guide.md",
            concat!(
                "# Charts\n\n",
                "See [charts][source]. Uses `token`.\n\n",
                "# Authentication\n\n",
                "[source]: ../web/charts.js\n"
            ),
        ),
    ]);
    let refs = r.refs(&doc("docs/guide.md"));
    assert!(refs.contains(&r.def("web/charts.js", "token")));
    assert!(refs.contains(&make_id(&["web/charts.js"])), "{refs:?}");
}

// #567: a definition nothing uses is no evidence (upstream 0.9.107)
// nogrammar test (ihc.17): parses javascript (ihc.26); also needs resolve (ihc.18)
#[test]
fn test_reference_definition_section_does_not_license_bare_mention() {
    let r = run(&[
        (
            "web/charts.js",
            "export function token(name) { return name; }\n",
        ),
        (
            "docs/guide.md",
            concat!(
                "# Charts\n\n",
                "Uses `token`.\n\n",
                "# Authentication\n\n",
                "Sends `token` for auth.\n\n",
                "[source]: ../web/charts.js\n"
            ),
        ),
    ]);
    assert!(
        !r.refs(&doc("docs/guide.md"))
            .contains(&r.def("web/charts.js", "token"))
    );
}

// nogrammar test (ihc.17): parses javascript (ihc.26); also needs resolve (ihc.18)
#[test]
fn test_reference_style_use_shared_by_multiple_sections() {
    let r = run(&[
        (
            "web/charts.js",
            "export function token(name) { return name; }\n",
        ),
        (
            "docs/guide.md",
            concat!(
                "# Charts\n\n",
                "See [charts][source]. Uses `token`.\n\n",
                "# Token notes\n\n",
                "Also [charts][source]. Sends `token`.\n\n",
                "[source]: ../web/charts.js\n"
            ),
        ),
    ]);
    assert!(
        r.refs(&doc("docs/guide.md"))
            .contains(&r.def("web/charts.js", "token"))
    );
}

// D-044 (B08), fixture a93/mdm: a bare `redis` with no class cited binds nothing; the document
// that cites `Cache` and `Cache.redis` keeps both edges.
#[test]
fn test_b08_bare_method_needs_its_class_cited() {
    let r = run(&[
        (
            "cache.py",
            "class Cache:\n    def redis(self):\n        pass\n    def flush(self):\n        pass\n",
        ),
        ("a.md", "# Notes\n\nWe use `redis` for storage.\n"),
        (
            "b.md",
            "# Design\n\nThe `Cache` class has `flush` and `Cache.redis`.\n",
        ),
    ]);
    assert!(r.refs(&doc("a.md")).is_empty());
    assert_eq!(
        r.refs(&doc("b.md")),
        set(&[
            &r.def("cache.py", "Cache"),
            &r.def("cache.py", "flush"),
            &r.def("cache.py", "redis")
        ])
    );
}

// D-044 (B08), fixture v102r/md3: `open` and `filter` are language built-ins, so a bare span
// never binds them; the dotted `Repository.open` does.
#[test]
fn test_b08_bare_builtin_name_never_binds() {
    let r = run(&[
        (
            "src/repo.py",
            concat!(
                "class Repository:\n",
                "    def open(self):\n        return 1\n",
                "    def connect(self):\n        return 2\n",
                "    def filter(self):\n        return 3\n"
            ),
        ),
        (
            "notes.md",
            concat!(
                "# Notes\n\nSee `Repository.open` and `Repository.connect`.\n\n",
                "## Bare\n\nCall `open` or `filter`.\n"
            ),
        ),
    ]);
    assert_eq!(
        r.refs(&doc("notes.md")),
        set(&[
            &r.def("src/repo.py", "open"),
            &r.def("src/repo.py", "connect")
        ])
    );
}

// D-044 (B08), fixture v105adv/mdcite2: a Go PascalCase function is exported by convention. Evidence
// is section-scoped (#567): the cited class `Widget` of web/charts.js sits in a sibling section
// of `Render`, so `Render` does not bind.
#[test]
fn test_b08_pascal_case_function_in_javascript_needs_evidence() {
    let r = run(&[
        ("gopkg/s.go", "package gopkg\nfunc Serve() {}\n"),
        (
            "web/charts.js",
            "export function Render(n) { return n; }\nexport class Widget {}\n",
        ),
        (
            "docs/guide.md",
            "# One\n\nCalls `Render` here.\n\n# Two\n\nUses `Widget` here.\n\n# Three\n\nCalls `Serve` here.\n",
        ),
    ]);
    assert_eq!(
        r.refs(&doc("docs/guide.md")),
        set(&[
            &r.def("web/charts.js", "Widget"),
            &r.def("gopkg/s.go", "Serve")
        ])
    );
}

// #567: evidence reaches the section it is in and those nested in it, not a sibling.
#[test]
fn test_evidence_is_scoped_to_the_section_chain() {
    let files = |doc: &'static str| {
        run(&[
            (
                "srv/s.go",
                "package srv\ntype Server struct{}\nfunc (s *Server) Close() {}\n",
            ),
            ("notes.md", doc),
        ])
    };
    let r = files("# N\n\nUse `Server`.\n\n## Sub\n\nThen `Close`.\n");
    let close = r.def("srv/s.go", "Close");
    assert!(r.refs(&doc("notes.md")).contains(&close));
    for d in [
        "# A\n\nUse `Server`.\n\n# B\n\nThen `Close`.\n",
        "# A\n\n## Sub\n\nUse `Server`.\n\n## Other\n\nThen `Close`.\n",
    ] {
        let r = files(d);
        assert!(!r.refs(&doc("notes.md")).contains(&close), "{d}");
    }
}

// D-044: a Go method binds only when its receiver type is cited.
#[test]
fn test_go_method_needs_its_receiver_cited() {
    let files = |doc: &'static str| {
        run(&[
            (
                "srv/s.go",
                "package srv\ntype Server struct{}\nfunc (s *Server) Close() {}\n",
            ),
            ("notes.md", doc),
        ])
    };
    let r = files("# N\n\nCall `Close`.\n");
    assert!(r.refs(&doc("notes.md")).is_empty());
    let r = files("# N\n\nUse `Server`, then `Close`.\n");
    assert!(
        r.refs(&doc("notes.md"))
            .contains(&r.def("srv/s.go", "Close"))
    );
}

// D-092 (graphify-rs-0gc.74), fixture v102r/md2: `Mailer::MAXV` names a class constant, so it
// never binds the free function `MAXV()` that shares the file; `Mailer::send` still binds (was
// Go: an EXTRACTED edge to `MAXV()`).
#[test]
fn test_type_const_span_never_binds_a_free_function_d092() {
    let r = run(&[
        (
            "src/Services/Mailer.php",
            concat!(
                "<?php\nnamespace App\\Services;\nclass Mailer {\n  const MAXV = 3;\n",
                "  public function send() {}\n  public function deliver() {}\n}\n",
                "class Repository {\n  public function open() {}\n}\nfunction MAXV() {}\n"
            ),
        ),
        (
            "README.md",
            "# Docs\n\nCall `Mailer::send` here.\n\nUse `Mailer::MAXV` now.\n",
        ),
    ]);
    assert_eq!(
        r.refs(&doc("README.md")),
        set(&[&r.def("src/Services/Mailer.php", "send")])
    );
}

/// A repeated heading title can make a heading its own parent: the walk still ends.
#[test]
fn test_evidence_walk_ends_on_a_self_parented_heading() {
    let r = run(&[
        ("a.js", "export function token() {}\n"),
        ("doc.md", "# B\n## B 4\n\n### B\n\nUse `token`.\n"),
    ]);
    assert!(r.refs(&doc("doc.md")).is_empty());
}

/// A definition line in another section cites nothing there.
#[test]
fn test_reference_definition_is_no_evidence() {
    let r = run(&[
        ("web/charts.js", "export function token(n) { return n; }\n"),
        (
            "guide.md",
            "# Charts\nSee [charts][c].\n\n# Authentication\nThe `token` is sent.\n\n[c]: web/charts.js\n",
        ),
    ]);
    assert!(
        !r.refs(&doc("guide.md"))
            .contains(&r.def("web/charts.js", "token"))
    );
}

/// The same for a definition whose path resolves only against the root, not the document.
#[test]
fn test_reference_definition_by_root_path_is_no_evidence() {
    let r = run(&[
        ("web/charts.js", "export function token(n) { return n; }\n"),
        (
            "docs/guide.md",
            "# Charts\nSee [charts][c].\n\n# Authentication\nThe `token` is sent.\n\n[c]: web/charts.js\n",
        ),
    ]);
    assert!(
        !r.refs(&doc("docs/guide.md"))
            .contains(&r.def("web/charts.js", "token"))
    );
}

// #791: `deploy.md` and `deploy.skill` are two pages, not one node.
#[test]
fn test_skill_and_md_of_one_name_are_two_pages() {
    let r = run(&[
        ("ops/deploy.md", "# Deploy\n"),
        ("ops/deploy.skill", "# Deploy\n"),
    ]);
    let ids: Vec<_> = (r.ext.nodes.iter())
        .filter(|n| n.label.starts_with("deploy."))
        .map(|n| (&n.label, &n.id))
        .collect();
    assert!(ids.len() == 2 && ids[0].1 != ids[1].1, "{:?}", r.ext.nodes);
}

/// The targets of the `references` edges from `docs/guide.md`, which holds `span`.
fn span_refs(files: &[(&str, &str)], span: &str) -> BTreeSet<String> {
    let text = format!("# T\nSee `{span}` here.\n");
    let mut files = files.to_vec();
    files.push(("docs/guide.md", &text));
    run(&files).refs("docs_guide")
}

// #872 (upstream 0.9.130 #5883): `File.cs::Name` binds in its file, the class before its own
// constructor, and each owner written is the direct one
#[test]
fn test_path_qualified_mention_872() {
    let widget = "public class Widget { public Widget() {} public void Draw() {} }\n\
                  public class Host { public class Inner { public void Draw() {} } }\n";
    let other = "public class Widget { public void Draw() {} }\n";
    let files = [("src/File.cs", widget), ("other/Other.cs", other)];
    let class = "src_file_cs_widget";
    for (span, want) in [
        ("File.cs::Widget", vec![class]),
        ("src/File.cs::Widget", vec![class]),
        ("../src/File.cs::Widget", vec![class]),
        ("File.cs::Widget::Draw", vec!["src_file_cs_widget_draw"]),
        ("File.cs::Widget::Draw()", vec!["src_file_cs_widget_draw"]),
        ("Other.cs::Draw", vec!["other_other_cs_widget_draw"]),
        (
            "File.cs::Host::Inner::Draw",
            vec!["src_file_cs_host_inner_draw"],
        ),
        // two owners, no direct owner, another directory, no such file
        ("File.cs::Draw", vec![]),
        ("File.cs::Host::Draw", vec![]),
        ("File.cs::cs", vec![]),
        ("./File.cs::Widget", vec![]),
        ("Nowhere.cs::Widget", vec![]),
    ] {
        assert_eq!(span_refs(&files, span), set(&want), "{span}");
    }
}

// #872: a field, a namespace or a route is no rival of the definition of its last name, and no
// span names one by it
#[test]
fn test_path_qualified_mention_reads_whole_labels_872() {
    let go = "package p\ntype Config struct { Port int }\ntype App struct { Config Config }\n\
              func Run() {}\ntype Hooks struct { Run func() }\n";
    let ts = "export class Pool { run: number = 0; }\nexport function run() {}\n";
    let rs = "pub struct App { pub run: u8, pub solo: u8 }\npub fn run() {}\n";
    let widget = "namespace Acme.Widget;\npublic class Widget { public void Draw() {} }\n";
    let service = "namespace Shop.Orders;\npublic class Service { public void Go() {} }\n";
    let php = "<?php\nRoute::get('/sitemap.xml', function () {});\n\
               Route::get('/users/:id', function () {});\n";
    let rb = "module Mod\n  class Rb\n    def im; end\n  end\nend\n";
    let files = [
        ("app.go", go),
        ("a.ts", ts),
        ("lib.rs", rs),
        ("Widget.cs", widget),
        ("Service.cs", service),
        ("web.php", php),
        ("r.rb", rb),
    ];
    for (span, want) in [
        ("app.go::Config", vec![("app.go", "Config")]),
        ("app.go::Run", vec![("app.go", "Run")]),
        ("a.ts::run", vec![("a.ts", "run")]),
        ("lib.rs::run", vec![("lib.rs", "run")]),
        ("Widget.cs::Widget", vec![("Widget.cs", "Widget")]),
        ("Widget.cs::Widget::Draw", vec![("Widget.cs", "Draw")]),
        ("r.rb::Rb", vec![("r.rb", "Rb")]),
        ("r.rb::Mod::Rb::im", vec![("r.rb", "im")]),
        ("app.go::Port", vec![]),
        ("lib.rs::solo", vec![]),
        ("Service.cs::Orders", vec![]),
        ("web.php::xml", vec![]),
        ("web.php::id", vec![]),
    ] {
        let want: Vec<String> = want.iter().map(|(f, n)| run(&files).def(f, n)).collect();
        assert_eq!(span_refs(&files, span), set(&want), "{span}");
    }
}

// #872: a dotted type before `::` names no file, so the span binds by its qualifiers (D-158)
#[test]
fn test_dotted_type_before_a_member_is_no_file_872() {
    let java = "package com.example;\npublic class Widget {\n  void render() {}\n  \
                static class Entry { String getKey() { return null; } }\n}\n";
    let files = [("com/example/Widget.java", java)];
    let r = run(&files);
    let of = |n| vec![r.def("com/example/Widget.java", n)];
    for (span, want) in [
        ("com.example.Widget::render", of("render")),
        ("com.example.Widget::render()", of("render")),
        ("Widget.Entry::getKey", of("getKey")),
        ("com.example.widget::render", vec![]),
    ] {
        assert_eq!(span_refs(&files, span), set(&want), "{span}");
    }
}

// #872: a predicate belongs to the link right after its `::` only
#[test]
fn test_predicate_of_a_skipped_link_goes_to_no_other_872() {
    let r = run(&[
        ("a.md", "supports:: [[#sec]] [[other]]\n"),
        ("other.md", "# O\n"),
    ]);
    let e = r.ext.edges.iter().find(|e| e.target == "other").unwrap();
    assert_eq!(e.predicates, "");
}

// #872 (upstream #5887): an image embed of a document or a source file is no link
#[test]
fn test_image_embed_of_a_non_image_is_no_reference_872() {
    let r = run(&[
        ("gen.py", "def a():\n    pass\n"),
        ("other.md", "# O\n"),
        ("third.md", "# T\n"),
        (
            "doc.md",
            "# T\n![code](gen.py) ![d](other.md)[t](third.md) and `a`.\n",
        ),
    ]);
    assert_eq!(r.refs("doc"), set(&["third"]));
}

// #872 (upstream #6072): each `predicate:: [[target]]` stays on the one edge to its target
#[test]
fn test_declared_wikilink_predicates_survive_an_earlier_plain_link() {
    let r = run(&[
        ("Note.md", "# Note\n"),
        (
            "index.md",
            "See [[Note]].\n- is_a::[[Note|alias]]\n- Derived-From:: [[Note]] and [[Other]]\n\
             Example: ignored::[[Note]]\n```\n- fenced::[[Note]]\n```\n",
        ),
        ("Other.md", "# Other\n"),
    ]);
    let refs: Vec<(&str, String, &str)> = r
        .ext
        .edges
        .iter()
        .filter(|e| e.relation == Relation::REFERENCES)
        .map(|e| {
            (
                e.target.as_str(),
                e.loc().to_string(),
                e.predicates.as_str(),
            )
        })
        .collect();
    assert_eq!(
        refs,
        [
            ("note", "L1".to_string(), "is_a L2 Derived-From L3"),
            ("other", "L3".to_string(), ""),
        ]
    );
}
