//! Port of `ask.go`: answer a question by TF-IDF seeding and a bounded BFS or DFS, rendered as a
//! token-budgeted text block. The IDF uses `gostd::math::log` (plan R10, Go's amd64 `archLog`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use gostd::regexp::Regexp;
use gostd::strings::{fields, to_lower, trim_space};
use gostd::unicode::{is_letter, is_number};

use super::query::{AmbiguousError, Error, Graph, Link, Node, ambiguous};
use crate::extract::is_schema_id;
use crate::security::sanitize_label;

/// Go `map[string]map[string]bool` adjacency: node id to its neighbour ids.
pub(super) type Adj = BTreeMap<String, Vec<String>>;

/// What `bfs_traverse` and `dfs_traverse` return: the visited node set and the traversed
/// (then induced) edges, in Go's order.
pub(super) type Traversal = (BTreeSet<String>, Vec<(String, String)>);

/// Go `Ask`: the answer to `question` (`depth` hops, `token_budget` tokens, edges limited to
/// `relations` when it is not empty).
pub fn ask(
    g: &Graph,
    question: &str,
    dfs: bool,
    depth: i64,
    token_budget: i64,
    relations: &[String],
) -> String {
    ask_with(g, question, dfs, depth, token_budget, relations, true)
}

/// [`ask`] with the document demotion of [`ask_cli`] as a choice (the MCP `demote_docs`).
pub fn ask_with(
    g: &Graph,
    question: &str,
    dfs: bool,
    depth: i64,
    token_budget: i64,
    relations: &[String],
    demote_docs: bool,
) -> String {
    let run = |from: &Graph| {
        ask_inner(
            from,
            g,
            question,
            dfs,
            depth,
            token_budget,
            relations,
            None,
            demote_docs,
        )
    };
    if let Some(named) = without_values(g, question, relations) {
        let out = run(&named);
        if out != NO_MATCH {
            return out;
        }
    }
    run(g)
}

const NO_MATCH: &str = "No matching nodes found.";

/// D-265, D-266: `g` without the Python values and the Ruby constants and `attr_*` names, `None`
/// when it has none. `ask` reads this graph first, so a value takes no seed, score or budget from
/// another node and makes no hub of its class; it reads `g` when nothing matches, and `None` is
/// also the answer when only `g` has a link the filter `relations` keeps. Also without the SQL
/// schemas that `question` does not name as a word: `sales.users` names a table (D-972).
fn without_values(g: &Graph, question: &str, relations: &[String]) -> Option<Graph> {
    let ruby = g.ruby_members();
    let words: HashSet<String> = fields(question)
        .iter()
        .map(|w| fold(w.trim_matches(|c| !(is_letter(c) || is_number(c) || c == '_'))))
        .collect();
    let value = |n: &Node| {
        n.is_value()
            || ruby.contains(n.id.as_str())
            || is_schema_id(&n.id) && !words.contains(&fold(&n.label))
    };
    let named = g.nodes.iter().any(value).then(|| g.without_nodes(value))?;
    let lost = relation_set(relations).is_some_and(|w| {
        !named.links.iter().any(|l| keeps(&w, l)) && g.links.iter().any(|l| keeps(&w, l))
    });
    (!lost).then_some(named)
}

/// The "No unique node match" line `ask_cli` returns when no `--seed` resolves.
pub const NO_SEED_MATCH: &str = "No unique node match for --seed: ";

/// `graphify ask` (graphify-rs-0td.16, graphify-rs-a9n.6): [`ask`] with explicit `--seed`s and a
/// leading `[!] TRUNCATED` notice when the budget cuts nodes. Each seed resolves like an
/// `explain` argument; a seed that matches no node or more than one is skipped and named as
/// unresolved, and no seed resolving is the [`NO_SEED_MATCH`] answer. Unresolved seeds are named in the header.
/// With no `seeds` the traversal starts where `ask` does, and a question that is exactly the name
/// of two or more nodes is refused as [`Error::Ambiguous`] (graphify-rs-0gc.65). `demote_docs`
/// is `false` for `--no-doc-demotion`.
#[allow(clippy::too_many_arguments)]
pub fn ask_cli(
    g: &Graph,
    question: &str,
    dfs: bool,
    depth: i64,
    token_budget: i64,
    relations: &[String],
    seeds: &[String],
    demote_docs: bool,
) -> Result<String, Error> {
    if seeds.is_empty() {
        let run = |from: &Graph| {
            if let Some(e) = name_refusal(from, question) {
                return Err(Error::Ambiguous(e));
            }
            Ok(ask_inner(
                from,
                g,
                question,
                dfs,
                depth,
                token_budget,
                relations,
                Some(None),
                demote_docs,
            ))
        };
        if let Some(named) = without_values(g, question, relations) {
            let out = run(&named);
            if !matches!(&out, Ok(s) if s == NO_MATCH) {
                return out;
            }
        }
        return run(g);
    }
    let (mut ids, mut unresolved) = (Vec::<String>::new(), Vec::<String>::new());
    for s in seeds {
        match g.resolve(s) {
            Ok(Some(n)) if !ids.contains(&n.id) => ids.push(n.id.clone()),
            Ok(Some(_)) => {}
            // no match or a tie: skipped like upstream `serve.py:2044-2058`
            Ok(None) | Err(_) => unresolved.push(s.clone()),
        }
    }
    if ids.is_empty() {
        return Ok(format!("{NO_SEED_MATCH}{}", seeds.join(", ")));
    }
    // a seed that is a value needs the whole graph
    let named = without_values(g, question, relations)
        .filter(|named| ids.iter().all(|id| named.node(id).is_some()));
    Ok(ask_inner(
        named.as_ref().unwrap_or(g),
        g,
        question,
        dfs,
        depth,
        token_budget,
        relations,
        Some(Some((ids, unresolved))),
        demote_docs,
    ))
}

/// Upstream `_query_name_refusal`: the question names two or more nodes exactly, by bare label
/// or by member tail (`nonce` and `A.nonce()` both end in the tail `nonce`). graphify-go labels
/// are `Class.member()`, so whole-label equality alone would never fire.
fn name_refusal(g: &Graph, question: &str) -> Option<AmbiguousError> {
    let q = fold(&fields(question).join(" "));
    let q = q.trim_end_matches(['(', ')']);
    if q.is_empty() {
        return None;
    }
    let key = search_tokens(q).join(" ");
    let hits: Vec<&Node> = g
        .nodes
        .iter()
        .filter(|n| {
            let norm = norm_label(n);
            norm.trim_end_matches(['(', ')']) == q
                || qualified_tail(&norm).is_some_and(|(_, tail)| tail == key)
        })
        .collect();
    (hits.len() > 1).then(|| ambiguous(question, &hits, hits.len()))
}

/// `explicit`: `None` is plain [`ask`]; `Some(None)` is `ask_cli` without seeds; `Some(Some(..))`
/// starts at the given node ids and lists the unresolved seeds. `Some(_)` adds the notice.
type Explicit = Option<Option<(Vec<String>, Vec<String>)>>;

#[allow(clippy::too_many_arguments)]
fn ask_inner(
    g: &Graph,
    // `g` with the values that `g` may lack
    all: &Graph,
    question: &str,
    dfs: bool,
    depth: i64,
    token_budget: i64,
    relations: &[String],
    explicit: Explicit,
    demote_docs: bool,
) -> String {
    let notice = explicit.is_some();
    let mut scores = None;
    let (seeds, unresolved) = match explicit.flatten() {
        Some(x) => x,
        None => {
            let terms = split_words(all, &query_terms(question));
            let mut qs = score_query(g, &terms, Some((question, demote_docs)));
            // D-120: a relation word seeds no node of its own beside other words, so
            // `who calls Record` does not start at `calls_total()`
            let relational = |t: &str| CONTEXT_HINTS.iter().any(|(_, h)| h.contains(&t));
            if terms.iter().any(|t| !relational(t)) {
                qs.per_term.retain(|(t, _)| !relational(t));
            }
            let seeds = pick_seeds_per_term(g, &qs.ranked, &qs.per_term);
            scores = Some(
                qs.ranked
                    .into_iter()
                    .map(|s| (s.id, s.score))
                    .collect::<HashMap<_, _>>(),
            );
            (seeds, Vec::new())
        }
    };
    if seeds.is_empty() {
        return NO_MATCH.to_string();
    }
    let mut want = relation_set(relations);
    let mut context = String::new();
    if let Some(w) = &want {
        let none = if g.links.iter().any(|l| keeps(w, l)) {
            ""
        } else {
            ", matched 0 edges"
        };
        let mut names = Vec::new();
        for r in relations.iter().map(|r| fold(trim_space(r))) {
            let name = context_alias(&r).to_string();
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
        context = format!("Context: {} (explicit{none}) | ", names.join(", "));
    } else {
        // D-161: inferred only from the clear relation words, and dropped when it would leave
        // the seeds without an edge
        let names = infer_context(question);
        let w: BTreeSet<String> = names.iter().map(|n| n.to_string()).collect();
        let class_of = g.constructor_classes();
        let of_seed = |l: &Link| {
            seeds.contains(&l.source)
                || seeds.contains(&l.target)
                || constructed(&class_of, l).is_some_and(|c| seeds.iter().any(|s| s == c))
        };
        if g.links.iter().any(|l| keeps(&w, l) && of_seed(l)) {
            context = format!("Context: {} (heuristic) | ", names.join(", "));
            want = Some(w);
        }
    }
    let (adj, deg) = relation_adj(g, want.as_ref());
    let (mode, (nodes, edges)) = if dfs {
        ("DFS", dfs_traverse(g, &adj, &deg, &seeds, depth))
    } else {
        ("BFS", bfs_traverse(g, &adj, &deg, &seeds, depth))
    };
    // a Python list repr, as upstream (#435)
    let seed_labels: Vec<String> = seeds.iter().map(|id| py_repr(node_label(g, id))).collect();
    let skipped = if unresolved.is_empty() {
        String::new()
    } else {
        // a Python list repr, as upstream `serve.py:2118-2123`
        let names: Vec<String> = unresolved.iter().map(|u| format!("'{u}'")).collect();
        format!(" | Unresolved seeds (skipped): [{}]", names.join(", "))
    };
    let header = format!(
        "Traversal: {mode} depth={depth} | Start: [{}] | {context}{} nodes found{skipped}\n\n",
        seed_labels.join(", "),
        nodes.len()
    );
    // only the subgraph's links, to keep big graphs cheap
    let mut pairs: HashMap<(&str, &str), Vec<&Link>> = HashMap::new();
    let class_of = g.constructor_classes();
    for l in &g.links {
        if want.as_ref().is_some_and(|w| !keeps(w, l)) || !nodes.contains(&l.source) {
            continue;
        }
        if nodes.contains(&l.target) {
            pairs
                .entry(pair_key(&l.source, &l.target))
                .or_default()
                .push(l);
        }
        // D-1270: the edge also shows where the walk went from the class to its caller.
        if let Some(class) = constructed(&class_of, l)
            && let Some(class) = nodes.get(class)
        {
            pairs.entry(pair_key(&l.source, class)).or_default().push(l);
        }
    }
    let (flag, body) = subgraph_to_text(
        g,
        &adj,
        &deg,
        &pairs,
        &nodes,
        &edges,
        (token_budget, notice),
        &seeds,
        scores.as_ref(),
    );
    flag + &header + &body
}

/// Go `wordRe`: Unicode-aware, as Python's `\w+`.
static WORD_RE: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r"[\p{L}\p{N}_]+"));

/// Go `queryStopwords`: question and filler words dropped from the query terms.
const QUERY_STOPWORDS: &[&str] = &[
    // English
    "how",
    "what",
    "why",
    "when",
    "where",
    "which",
    "who",
    "whom",
    "whose",
    "does",
    "did",
    "is",
    "are",
    "was",
    "were",
    "be",
    "been",
    "being",
    "can",
    "could",
    "should",
    "would",
    "will",
    "shall",
    "may",
    "might",
    "must",
    "has",
    "have",
    "had",
    "the",
    "and",
    "but",
    "not",
    "for",
    "from",
    "with",
    "without",
    "into",
    "onto",
    "off",
    "that",
    "this",
    "these",
    "those",
    "there",
    "here",
    "its",
    "their",
    "them",
    "they",
    "about",
    "any",
    "all",
    "some",
    "work",
    "works",
    "working",
    "get",
    "gets",
    "got",
    "getting",
    // German
    "der",
    "die",
    "das",
    "den",
    "dem",
    "ein",
    "eine",
    "und",
    "oder",
    "nicht",
    "wie",
    "wer",
    "wann",
    "wo",
    "warum",
    "wieso",
    "welche",
    "welcher",
    "welches",
    "ist",
    "sind",
    "wird",
    "wurde",
    "hat",
    "haben",
    "kann",
    "koennen",
    "können",
    "soll",
    "muss",
    "sich",
    "bei",
    "mit",
    "von",
    "fuer",
    "für",
    "ueber",
    "über",
    "nach",
    "aus",
    "gibt",
    "es",
    "funktioniert",
    "geaendert",
    "geändert",
    "aendert",
    "ändert",
    // French
    "pourquoi",
    "quand",
    "quel",
    "quelle",
    "quels",
    "quelles",
    "quoi",
    "qui",
    "que",
    "est",
    "sont",
    "fonctionne",
    "cette",
    "dans",
    "avec",
    "où",
    // Spanish
    "cómo",
    "como",
    "qué",
    "cuál",
    "cuáles",
    "cuándo",
    "dónde",
    "donde",
    "porque",
    "por",
    "para",
    "funciona",
    "está",
    "están",
    "hay",
    // Portuguese
    "qual",
    "quais",
    "quando",
    "onde",
    "são",
    "estão",
    "tem",
    "uma",
    "não",
    // Italian
    "perché",
    "cosa",
    "quale",
    "quali",
    "dove",
    "funziona",
    "sono",
    "che",
    "della",
];

/// Go `queryTerms`: the searchable lowercase tokens of a question without stopwords (all of them
/// when every token is a stopword).
pub(super) fn query_terms(question: &str) -> Vec<String> {
    let mut searchable = Vec::new();
    for raw in fields(question) {
        for tok in WORD_RE.find_all_string(&to_lower(raw), -1) {
            // Chinese has no spaces: two-character pieces, then the whole word (upstream
            // `_segment_chinese` without jieba)
            let chinese = tok.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
            if chinese {
                let chars: Vec<char> = tok.chars().collect();
                if chars.len() > 2 {
                    let pieces = chars.windows(2).map(String::from_iter);
                    searchable.extend(pieces.filter(|s| is_searchable(s)));
                }
            }
            if chinese || is_searchable(tok) {
                searchable.push(tok.to_string());
            }
        }
    }
    let terms: Vec<String> = searchable
        .iter()
        .filter(|t| !QUERY_STOPWORDS.contains(&t.as_str()))
        .cloned()
        .collect();
    if terms.is_empty() {
        return searchable; // all-stopword query: keep seeding on something
    }
    terms
}

/// Go `isSearchable`: an all-ASCII-letter word must be longer than two chars.
fn is_searchable(term: &str) -> bool {
    if term.chars().any(|ch| !ch.is_ascii_lowercase()) {
        return true;
    }
    term.len() > 2
}

const EXACT_MATCH_BONUS: f64 = 1000.0;
const PREFIX_MATCH_BONUS: f64 = 100.0;
const SUBSTRING_MATCH_BONUS: f64 = 1.0;
const SOURCE_MATCH_BONUS: f64 = 0.5;

/// Go `computeIDF`: IDF weights for the query terms.
fn compute_idf<'t>(g: &Graph, terms: &'t [String]) -> HashMap<&'t str, f64> {
    let mut n = g.nodes.len() as f64;
    if n == 0.0 {
        n = 1.0;
    }
    let mut df: HashMap<&str, i64> = terms.iter().map(|t| (t.as_str(), 0)).collect();
    for (i, nd) in g.nodes.iter().enumerate() {
        if i % 256 == 0 && crate::deadline::passed() {
            break;
        }
        let norm = norm_label(nd);
        for (t, d) in df.iter_mut() {
            if norm.contains(*t) {
                *d += 1;
            }
        }
    }
    df.into_iter()
        .map(|(t, d)| (t, gostd::math::log(1.0 + n / (1 + d) as f64)))
        .collect()
}

/// Go `scoredNode`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ScoredNode {
    pub score: f64,
    pub id: String,
    pub label_len: i64,
}

/// Go `scoreNodes`: the nodes with a positive score for `terms`, best first (ties: shorter
/// label, then id).
#[cfg(test)]
pub(super) fn score_nodes(g: &Graph, terms: &[String]) -> Vec<ScoredNode> {
    score_query(g, terms, None).ranked
}

/// What [`score_query`] returns: the ranking, and for each term the node that matches it best,
/// strongest term first (upstream `_QueryScores`).
pub(super) struct QueryScores {
    pub ranked: Vec<ScoredNode>,
    pub per_term: Vec<(String, String)>,
}

const QUALIFIED_MATCH_BONUS: f64 = 500.0;
const QUALIFIED_MAX_TOKENS: usize = 4;
const DEMOTE_WEIGHT: f64 = 0.3;
const TEST_WORDS: &[&str] = &["test", "tests", "testing", "testcase", "unittest"];
const DOC_WORDS: &[&str] = &["doc", "docs", "documentation", "readme"];
const DOC_SUFFIXES: &[&str] = &[
    ".md", ".rst", ".txt", ".yml", ".yaml", ".toml", ".cfg", ".ini", ".json",
];
const DOC_DIRS: &[&str] = &["doc", "docs", "example", "examples"];
const FILE_SUFFIXES: &[&str] = &[
    "py", "pyi", "js", "jsx", "ts", "tsx", "mjs", "cjs", "go", "rs", "java", "kt", "kts", "c", "h",
    "cc", "cpp", "hpp", "cs", "rb", "php", "swift", "scala", "lua", "sh", "bash", "sql", "md",
    "rst", "txt", "yaml", "yml", "toml", "json", "ini", "cfg", "html", "htm", "css", "scss", "vue",
    "svelte", "ex", "exs", "erl", "hs", "ml", "clj", "dart", "proto", "graphql",
];

/// Upstream `_search_tokens` of an already lowercased text: letter and digit runs, `_` a separator.
pub(super) fn search_tokens(low: &str) -> Vec<String> {
    WORD_RE
        .find_all_string(low, -1)
        .iter()
        .flat_map(|w| w.split('_'))
        .filter(|t| !t.is_empty())
        .map(String::from)
        .collect()
}

/// Upstream `_qualified_tail` of a lowercased label: `(qualifier token count, tail words)` for
/// `public.sweep_widget_state()` -> `(1, "sweep widget state")`, `None` when unqualified. The
/// CamelCase fallback is dead upstream for a lowercased label and is not ported.
fn qualified_tail(norm: &str) -> Option<(usize, String)> {
    let mut parts: Vec<&str> = norm
        .split(['.', ':', '/', '\\', '@'])
        .filter(|p| !p.is_empty())
        .collect();
    // trailing non-name segments: an extension or a number
    while parts
        .last()
        .is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit()) || FILE_SUFFIXES.contains(p))
    {
        parts.pop();
    }
    let (tail, head) = parts.split_last()?;
    let n = search_tokens(&head.join(" ")).len();
    (n > 0).then(|| (n, search_tokens(tail).join(" ")))
}

/// Upstream `_query_path_weight`: tests, docs and images count `DEMOTE_WEIGHT` unless the question asks
/// for them (`config` is no keep word).
fn path_weight(n: &Node, keep_tests: bool, keep_docs: bool) -> f64 {
    let path = n.source_file.replace('\\', "/");
    let low = to_lower(&path);
    let parts: Vec<&str> = low.split('/').collect();
    let (dirs, file) = parts.split_at(parts.len() - 1);
    if !keep_tests
        && (crate::cli::lookup::is_test_path(&path)
            || dirs.contains(&"testing")
            || file[0] == "conftest.py")
    {
        return DEMOTE_WEIGHT;
    }
    if !keep_docs
        && (path.is_empty()
            || n.file_type == "document"
            || n.file_type == "paper"
            || n.file_type == "image"
            || DOC_SUFFIXES.iter().any(|s| file[0].ends_with(s))
            || dirs.iter().any(|d| DOC_DIRS.contains(d)))
    {
        return DEMOTE_WEIGHT;
    }
    1.0
}

/// D-120: `terms`, folded, a word with `_` split into its parts when no node has it in a scored
/// field (label, source file, attributes) or as its id, so `parse_config` finds `parseConfig`;
/// upstream splits every one. The stopword and length filters of `query_terms` run before, on
/// the words as typed.
fn split_words(g: &Graph, terms: &[String]) -> Vec<String> {
    let held = |t: &str| {
        crate::deadline::passed()
            || g.nodes.iter().any(|n| {
                norm_label(n).contains(t)
                    || fold(&n.source_file).contains(t)
                    || attributes_text(n).contains(t)
                    || fold(&n.id) == t
            })
    };
    terms
        .iter()
        .map(|t| fold(t))
        .flat_map(|t| {
            if t.contains('_') && !held(&t) {
                search_tokens(&t)
            } else {
                vec![t]
            }
        })
        .collect()
}

/// Upstream `_score_query`. `query` is `Some((question, demote_docs))` for `ask`: tests and docs
/// are demoted, a question that is a qualified name (`A.nonce()`) outranks its tail twins, and
/// the best node of each term is recorded; `None` scores as Go does.
pub(super) fn score_query(g: &Graph, terms: &[String], query: Option<(&str, bool)>) -> QueryScores {
    // Folded as the labels are (upstream `_score_query`).
    let raw: Vec<String> = terms.iter().map(|t| fold(t)).collect();
    let mut seen = HashSet::new();
    let terms: Vec<String> = raw
        .iter()
        .filter(|t| seen.insert(t.as_str()))
        .cloned()
        .collect();
    let terms = terms.as_slice();
    let idf = compute_idf(g, terms);
    let joined = terms.join(" ");
    let mut joined_w = 1.0;
    for t in terms {
        let w = idf[t.as_str()];
        if w > joined_w {
            joined_w = w;
        }
    }
    let (mut keep_tests, mut keep_docs, mut qname) = (true, true, String::new());
    if let Some((question, demote)) = query {
        let words: HashSet<String> = terms.iter().flat_map(|t| search_tokens(t)).collect();
        keep_tests = TEST_WORDS.iter().any(|w| words.contains(*w));
        keep_docs = !demote || DOC_WORDS.iter().any(|w| words.contains(*w));
        let q = fold(&fields(question).join(" "));
        if q.contains(['.', ':']) {
            qname = q.trim_end_matches(['(', ')']).to_string();
        }
    }
    // Upstream #6185: two adjacent terms as one identifier (`selection report` is SelectionReport),
    // as (spaced, fused, weight). From the terms as typed: no pair skips a repeated word.
    let mut pairs: Vec<(String, String, f64)> = Vec::new();
    if query.is_some() {
        for w in raw.windows(2) {
            let (spaced, fused) = (format!("{} {}", w[0], w[1]), w.concat());
            if !pairs.iter().any(|p| p.0 == spaced) {
                pairs.push((
                    spaced,
                    fused,
                    idf[w[0].as_str()].max(idf[w[1].as_str()]).max(1.0),
                ));
            }
        }
    }
    // per term: (singleton score, degree, label length, id), the best by score, degree desc,
    // shorter label, id
    let mut best: HashMap<&str, (f64, usize, usize, &str)> = HashMap::new();
    let mut out = Vec::new();
    for (i, nd) in g.nodes.iter().enumerate() {
        if i % 256 == 0 && crate::deadline::passed() {
            break;
        }
        let norm = norm_label(nd);
        let bare = norm.trim_end_matches(['(', ')']);
        let source = fold(&nd.source_file);
        let attrs = attributes_text(nd);
        let nid_lower = fold(&nd.id);
        let weight = if query.is_some() {
            path_weight(nd, keep_tests, keep_docs)
        } else {
            1.0
        };
        let degree = g.adj().get(&nd.id).map_or(0, BTreeSet::len);
        let label_len = label_of(nd).len();
        let mut score = 0.0;
        // D-381: the label as words, so `parse config` names `parse_config()` (#565)
        let words = query.map(|_| search_tokens(&norm).join(" "));
        let words = words.as_deref();
        if !joined.is_empty() {
            if joined == norm || joined == bare || joined == nid_lower || words == Some(&joined) {
                score += EXACT_MATCH_BONUS * 10.0 * joined_w;
            } else if norm.starts_with(&joined)
                || bare.starts_with(&joined)
                || words.is_some_and(|w| w.starts_with(&joined))
            {
                score += PREFIX_MATCH_BONUS * 10.0 * joined_w;
            } else if let Some((q, tail)) = qualified_tail(&norm)
                && q <= QUALIFIED_MAX_TOKENS
                && tail == joined
            {
                score += QUALIFIED_MATCH_BONUS * joined_w / q as f64;
            }
        }
        for (spaced, fused, w) in &pairs {
            if words == Some(spaced) || *fused == norm || fused == bare {
                score += EXACT_MATCH_BONUS * 5.0 * w;
            } else if words.is_some_and(|l| l.starts_with(spaced)) || norm.starts_with(fused) {
                score += PREFIX_MATCH_BONUS * 10.0 * w;
            }
        }
        if !qname.is_empty() && (qname == norm || qname == bare) {
            score += EXACT_MATCH_BONUS * 10.0 * joined_w;
        }
        for t in terms {
            let t = t.as_str();
            let w = idf[t];
            let mut term_score = 0.0;
            let mut single = 0.0;
            if t == norm || t == bare {
                term_score += EXACT_MATCH_BONUS * w;
            } else if norm.starts_with(t) || bare.starts_with(t) {
                term_score += PREFIX_MATCH_BONUS * w;
            } else if norm.contains(t) {
                term_score += SUBSTRING_MATCH_BONUS * w;
            }
            if t == norm || t == bare || t == nid_lower {
                single = EXACT_MATCH_BONUS * 10.0 * w;
            } else if norm.starts_with(t) || bare.starts_with(t) {
                single = PREFIX_MATCH_BONUS * 10.0 * w;
            }
            if source.contains(t) {
                term_score += SOURCE_MATCH_BONUS * w;
            }
            if !attrs.is_empty() && attrs.contains(t) {
                term_score += SOURCE_MATCH_BONUS * w;
            }
            score += term_score;
            single = (single + term_score) * weight;
            if query.is_some() && single > 0.0 {
                let cand = (single, degree, label_len, nd.id.as_str());
                let better = best
                    .get(t)
                    .is_none_or(|c| (cand.0, cand.1, c.2, c.3) > (c.0, c.1, cand.2, cand.3));
                if better {
                    best.insert(t, cand);
                }
            }
        }
        score *= weight;
        if score > 0.0 {
            out.push(ScoredNode {
                score,
                id: nd.id.clone(),
                label_len: label_len as i64,
            });
        }
    }
    gostd::sort::slice(&mut out, |a, b| {
        if a.score != b.score {
            return a.score > b.score;
        }
        if a.label_len != b.label_len {
            return a.label_len < b.label_len;
        }
        a.id < b.id
    });
    let mut per_term: Vec<_> = best.into_iter().collect();
    per_term.sort_by(|(ta, a), (tb, b)| {
        b.0.total_cmp(&a.0)
            .then(b.1.cmp(&a.1))
            .then(a.2.cmp(&b.2))
            .then(a.3.cmp(b.3))
            .then(ta.cmp(tb))
    });
    QueryScores {
        ranked: out,
        per_term: per_term
            .into_iter()
            .map(|(t, c)| (t.to_string(), c.3.to_string()))
            .collect(),
    }
}

/// Upstream `_pick_seeds` with `best_seed_by_term`: [`pick_seeds`], then the best node of each
/// term no seed already carries in its label, so one term's collision cannot starve the others
/// (#1445). Upstream skips a winner only when a seed shares its label; here a seed that holds
/// the term in its label covers it, so `A.nonce()` does not pull in `B.nonce()` (D-120). A
/// winner named exactly by the term is covered only by a seed of that name, so `UserService`
/// does not hide `User`.
fn pick_seeds_per_term(
    g: &Graph,
    scored: &[ScoredNode],
    per_term: &[(String, String)],
) -> Vec<String> {
    let mut seeds = pick_seeds(g, scored, 3, 0.2);
    for (term, id) in per_term {
        let named = |id: &String| {
            g.node(id)
                .is_some_and(|n| norm_label(n).trim_end_matches(['(', ')']) == term)
        };
        let exact = named(id);
        let covered = seeds.iter().any(|s| {
            if exact {
                named(s)
            } else {
                g.node(s)
                    .is_some_and(|n| norm_label(n).contains(term.as_str()))
            }
        });
        if !covered && !seeds.contains(id) {
            seeds.push(id.clone());
        }
    }
    seeds
}

/// Go `pickSeeds`: up to `max_k` seeds, stopping below `gap_ratio` of the top score, one per
/// normalised label.
pub(super) fn pick_seeds(
    g: &Graph,
    scored: &[ScoredNode],
    max_k: usize,
    gap_ratio: f64,
) -> Vec<String> {
    let Some(first) = scored.first() else {
        return Vec::new();
    };
    let top = first.score;
    let mut seeds = Vec::new();
    let mut seen_label = HashSet::new();
    for s in scored {
        if seeds.len() >= max_k {
            break;
        }
        if !seeds.is_empty() && s.score < top * gap_ratio {
            break;
        }
        // Key on the normalised label, but keep label-less nodes distinct by the id.
        let mut label = s.id.clone();
        if let Some(nd) = g.node(&s.id) {
            let nl = norm_label(nd);
            if !nl.is_empty() {
                label = nl;
            }
        }
        if !seen_label.insert(label) {
            continue; // a homonym already holds a seed slot
        }
        seeds.push(s.id.clone());
    }
    seeds
}

/// Upstream `_CONTEXT_FILTER_ALIASES`: the context a filter value names.
fn context_alias(value: &str) -> &str {
    match value {
        "param" | "params" | "parameter" | "parameters" | "argument" | "arguments" | "arg"
        | "args" => "parameter_type",
        "return" | "returns" | "returned" => "return_type",
        "generic" | "generics" | "template" | "templates" => "generic_arg",
        "annotation" | "annotations" | "decorator" | "decorators" => "attribute",
        "calls" | "called" | "invoke" | "invocation" => "call",
        "fields" | "property" | "properties" | "member" | "members" => "field",
        "imports" | "imported" | "module" | "modules" => "import",
        "exports" | "exported" => "export",
        "inherit" | "inherited" | "inheritance" | "subclass" | "subclasses" | "superclass" => {
            "inherits"
        }
        "implemented" | "interface" | "interfaces" => "implements",
        other => other,
    }
}

/// The relations and contexts to keep, each value as given and as its alias, `None` (Go `nil`)
/// for all links.
fn relation_set(relations: &[String]) -> Option<BTreeSet<String>> {
    let mut want = BTreeSet::new();
    for r in relations.iter().map(|r| fold(trim_space(r))) {
        if !r.is_empty() {
            want.insert(context_alias(&r).to_string());
            want.insert(r);
        }
    }
    (!want.is_empty()).then_some(want)
}

/// Whether the filter `want` keeps the link: by its context or its relation; `call` keeps every
/// `calls` edge whatever its context (upstream `_CONTEXT_RELATIONS`).
fn keeps(want: &BTreeSet<String>, l: &Link) -> bool {
    want.contains(l.context.as_str())
        || l.matches(|r| want.contains(r) || (r == "calls" && want.contains("call")))
}

/// D-1270: the class that the call `l` constructs.
fn constructed<'g>(class_of: &HashMap<&str, &'g str>, l: &Link) -> Option<&'g str> {
    class_of
        .get(l.target.as_str())
        .copied()
        .filter(|_| l.is_call())
}

/// The relation words of a question, by the context they name.
const CONTEXT_HINTS: [(&str, &[&str]); 2] = [
    (
        "call",
        &[
            "call", "calls", "called", "caller", "callers", "invoke", "invokes", "invoked",
        ],
    ),
    ("import", &["import", "imports", "imported"]),
];

/// The context filters a question asks for: upstream `_infer_context_filters` with the call and
/// import words only.
fn infer_context(question: &str) -> Vec<&'static str> {
    let low = to_lower(&question.replace(['?', ','], " "));
    let words = fields(&low);
    CONTEXT_HINTS
        .iter()
        .filter(|(_, h)| h.iter().any(|w| words.contains(w)))
        .map(|(name, _)| *name)
        .collect()
}

/// Go `relationAdj`: the adjacency and degree to traverse, the whole graph's when `want` is
/// `None` (Go `nil`), otherwise only the links whose relation is in `want`. D-382: the neighbours
/// of a node are in link order, as upstream's adjacency, where Go sorts them by id.
pub(super) fn relation_adj<'g>(
    g: &'g Graph,
    want: Option<&BTreeSet<String>>,
) -> (Adj, BTreeMap<String, i64>) {
    let mut adj = Adj::new();
    let mut deg: BTreeMap<String, i64> = BTreeMap::new();
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    let class_of = g.constructor_classes();
    let mut join = |a: &'g str, b: &'g str| {
        for (a, b) in [(a, b), (b, a)] {
            if seen.insert((a, b)) {
                adj.entry(a.to_string()).or_default().push(b.to_string());
            }
        }
    };
    for l in &g.links {
        if want.is_some_and(|w| !keeps(w, l)) {
            continue;
        }
        join(&l.source, &l.target);
        *deg.entry(l.source.clone()).or_default() += 1;
        *deg.entry(l.target.clone()).or_default() += 1;
        // D-1270: a construction also joins its caller to the class.
        if let Some(class) = constructed(&class_of, l) {
            join(&l.source, class);
            *deg.entry(class.to_string()).or_default() += 1;
        }
    }
    (adj, deg)
}

/// Go `pairKey`.
fn pair_key<'a>(a: &'a str, b: &'a str) -> (&'a str, &'a str) {
    if b < a { (b, a) } else { (a, b) }
}

/// Go `deg[id]`.
fn deg_of(deg: &BTreeMap<String, i64>, id: &str) -> i64 {
    deg.get(id).copied().unwrap_or(0)
}

/// Go `hubThreshold`: the p99 of the degrees of every node, floored at 50.
fn hub_threshold(g: &Graph, deg: &BTreeMap<String, i64>) -> i64 {
    let mut degrees: Vec<i64> = g.by_id.keys().map(|id| deg_of(deg, id)).collect();
    for id in g.adj().keys() {
        if !g.by_id.contains_key(id) {
            // dangling endpoints are nodes upstream
            degrees.push(deg_of(deg, id));
        }
    }
    if degrees.is_empty() {
        return 50;
    }
    degrees.sort();
    let p99 = ((degrees.len() as f64 * 0.99) as usize).min(degrees.len() - 1);
    degrees[p99].max(50)
}

/// Go `bfsTraverse`.
pub(super) fn bfs_traverse(
    g: &Graph,
    adj: &Adj,
    deg: &BTreeMap<String, i64>,
    seeds: &[String],
    depth: i64,
) -> Traversal {
    let hub = hub_threshold(g, deg);
    let seed_set: HashSet<&str> = seeds.iter().map(String::as_str).collect();
    let mut visited: BTreeSet<String> = seeds.iter().cloned().collect();
    let mut frontier: Vec<String> = seeds.to_vec();
    let mut edges = Vec::new();
    for _ in 0..depth {
        let mut next: Vec<String> = Vec::new();
        let mut next_set = HashSet::new();
        for n in &frontier {
            if !seed_set.contains(n.as_str()) && deg_of(deg, n) >= hub {
                continue;
            }
            for nb in neighbors(adj, n) {
                if !visited.contains(nb) {
                    if next_set.insert(nb) {
                        next.push(nb.clone());
                    }
                    edges.push((n.clone(), nb.clone()));
                }
            }
        }
        visited.extend(next.iter().cloned());
        frontier = next;
    }
    let edges = complete_induced_edges(adj, &visited, edges);
    (visited, edges)
}

/// Go `dfsTraverse`.
pub(super) fn dfs_traverse(
    g: &Graph,
    adj: &Adj,
    deg: &BTreeMap<String, i64>,
    seeds: &[String],
    depth: i64,
) -> Traversal {
    let hub = hub_threshold(g, deg);
    let seed_set: HashSet<&str> = seeds.iter().map(String::as_str).collect();
    let mut visited = BTreeSet::new();
    let mut edges = Vec::new();
    let mut stack: Vec<(&str, i64)> = seeds.iter().rev().map(|s| (s.as_str(), 0)).collect();
    while let Some((node, d)) = stack.pop() {
        if visited.contains(node) || d > depth {
            continue;
        }
        visited.insert(node.to_string());
        if !seed_set.contains(node) && deg_of(deg, node) >= hub {
            continue;
        }
        for nb in neighbors(adj, node) {
            if !visited.contains(nb) {
                stack.push((nb.as_str(), d + 1));
                edges.push((node.to_string(), nb.clone()));
            }
        }
    }
    let edges = complete_induced_edges(adj, &visited, edges);
    (visited, edges)
}

/// Go `completeInducedEdges`: appends every edge between two visited nodes the traversal did
/// not record (self-loops skipped), scanning the visited nodes in sorted order.
fn complete_induced_edges(
    adj: &Adj,
    visited: &BTreeSet<String>,
    mut edges: Vec<(String, String)>,
) -> Vec<(String, String)> {
    let mut seen: HashSet<(String, String)> = HashSet::with_capacity(edges.len() * 2);
    for (u, v) in &edges {
        seen.insert((u.clone(), v.clone()));
        seen.insert((v.clone(), u.clone()));
    }
    // BTreeSet iterates in sort.Strings order.
    for u in visited {
        for v in neighbors(adj, u) {
            if u == v || !visited.contains(v) || seen.contains(&(u.clone(), v.clone())) {
                continue;
            }
            seen.insert((u.clone(), v.clone()));
            seen.insert((v.clone(), u.clone()));
            edges.push((u.clone(), v.clone()));
        }
    }
    edges
}

/// Go `subgraphToText`: NODE and EDGE lines, seeds first, then the rest by hop distance from the
/// seeds and degree, cut at the token budget (~3 chars per token).
#[allow(clippy::too_many_arguments)]
fn subgraph_to_text(
    g: &Graph,
    adj: &Adj,
    deg: &BTreeMap<String, i64>,
    pairs: &HashMap<(&str, &str), Vec<&Link>>,
    nodes: &BTreeSet<String>,
    edges: &[(String, String)],
    (token_budget, notice): (i64, bool),
    seeds: &[String],
    scores: Option<&HashMap<String, f64>>,
) -> (String, String) {
    let char_budget = token_budget * 3;
    let seed_set: HashSet<&str> = seeds.iter().map(String::as_str).collect();
    let mut ordered: Vec<&str> = seeds
        .iter()
        .filter(|s| nodes.contains(*s))
        .map(String::as_str)
        .collect();
    // keeps the answer above incidental hubs (upstream #BUG2)
    let mut dist: HashMap<&str, i64> = ordered.iter().map(|&s| (s, 0)).collect();
    let mut frontier = ordered.clone();
    let mut hop = 1;
    while !frontier.is_empty() {
        let mut next = Vec::new();
        for n in &frontier {
            for nb in adj.get(*n).into_iter().flatten() {
                if nodes.contains(nb) && !dist.contains_key(nb.as_str()) {
                    dist.insert(nb.as_str(), hop);
                    next.push(nb.as_str());
                }
            }
        }
        frontier = next;
        hop += 1;
    }
    let mut rest: Vec<&str> = Vec::new();
    for id in nodes {
        if !seed_set.contains(id.as_str()) {
            rest.push(id.as_str());
            dist.entry(id.as_str()).or_insert(1 << 30);
        }
    }
    let file_of = |id: &str| g.node(id).map_or("", |n| n.source_file.as_str());
    let by_file = scores.filter(|s| !s.is_empty()).map(|scores| {
        let mut best: HashMap<&str, f64> = HashMap::new();
        for id in nodes {
            let sc = scores.get(id).copied().unwrap_or(0.0);
            if sc > 0.0 {
                let e = best.entry(file_of(id)).or_insert(0.0);
                *e = e.max(sc);
            }
        }
        let mut files: Vec<(&str, f64)> = best.into_iter().collect();
        files.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
        let rank: HashMap<&str, usize> = files
            .iter()
            .enumerate()
            .map(|(i, (f, _))| (*f, i))
            .collect();
        (scores, rank)
    });
    if let Some((scores, rank)) = &by_file {
        // file-first (upstream `_subgraph_to_text` with scores): the best-scoring file first,
        // then score, hop, degree and id; nodes the question did not match come last
        let key = |id: &str| {
            let sc = scores.get(id).copied().unwrap_or(0.0);
            let fr = if sc > 0.0 {
                rank.get(file_of(id)).copied().unwrap_or(rank.len())
            } else {
                rank.len()
            };
            (fr, sc, dist[id], deg_of(deg, id))
        };
        let less = |a: &&str, b: &&str| {
            let (ka, kb) = (key(a), key(b));
            if ka.0 != kb.0 {
                return ka.0 < kb.0;
            }
            if ka.1 != kb.1 {
                return ka.1 > kb.1;
            }
            if ka.2 != kb.2 {
                return ka.2 < kb.2;
            }
            if ka.3 != kb.3 {
                return ka.3 > kb.3;
            }
            a < b
        };
        gostd::sort::slice(&mut ordered, less);
        gostd::sort::slice(&mut rest, less);
    } else {
        gostd::sort::slice(&mut rest, |a, b| {
            if dist[a] != dist[b] {
                return dist[a] < dist[b];
            }
            let (da, db) = (deg_of(deg, a), deg_of(deg, b));
            if da != db {
                return da > db;
            }
            a < b
        });
    }
    ordered.extend(rest);

    let mut lines = Vec::new();
    let overlay = crate::reflect::load_overlay(&g.path, None);
    for id in ordered {
        let (mut label, mut src, mut loc, mut comm) = (id, "", "", String::new());
        let mut attrs = String::new();
        if let Some(nd) = g.node(id) {
            label = label_of(nd);
            (src, loc) = (nd.source_file.as_str(), nd.source_location.as_str());
            if !nd.community_name.is_empty() {
                comm.clone_from(&nd.community_name);
            } else if let Some(c) = nd.community {
                comm = c.to_string();
            }
            attrs = attrs_suffix(nd);
        }
        let learning = match overlay.get(id) {
            Some(e) if !e.status.is_empty() => {
                let stale = if e.stale { ":stale" } else { "" };
                format!(" learning={}{stale}", e.status)
            }
            _ => String::new(),
        };
        lines.push(format!(
            "NODE {} [src={} loc={} community={}{learning}{attrs}]",
            sanitize_label(label),
            sanitize_label(src),
            sanitize_label(loc),
            sanitize_label(&comm)
        ));
    }
    for (u, v) in edges {
        if !nodes.contains(u) || !nodes.contains(v) {
            continue;
        }
        for l in pairs.get(&pair_key(u, v)).into_iter().flatten() {
            let mut at = String::new();
            if !l.source_location.is_empty() {
                at = format!(
                    " at={}:{}",
                    sanitize_label(&l.source_file),
                    sanitize_label(&l.source_location)
                );
            }
            let context = if l.context.is_empty() {
                String::new()
            } else {
                format!(" context={}", sanitize_label(&l.context))
            };
            lines.push(format!(
                "EDGE {} --{} [{}{context}]--> {}{at}",
                sanitize_label(node_label(g, &l.source)),
                sanitize_label(&l.relation),
                sanitize_label(&l.confidence),
                sanitize_label(node_label(g, &l.target))
            ));
        }
    }
    let output = lines.join("\n");
    if char_budget > 0 && output.len() as i64 > char_budget {
        let b = output.as_bytes();
        let budget = char_budget as usize;
        let cut = match b[..budget].iter().rposition(|&c| c == b'\n') {
            Some(i) if i > 0 => i,
            // no whole line fits: `ask_cli` answers in full with an `[i]` line, as upstream
            // `serve.py:1873-1885`; plain `ask` cuts the bytes, as Go
            _ if notice => {
                let need = output.len().div_ceil(3);
                return (
                    format!(
                        "[i] Complete answer over budget: it needs ~{need} tokens, the budget is ~{token_budget}. Showing all of it.\n\n"
                    ),
                    output,
                );
            }
            _ => budget,
        };
        let total = lines.iter().filter(|l| l.starts_with("NODE ")).count();
        // Go cuts bytes: with no newline in the budget the cut can split a rune, which a Rust
        // `String` cannot hold, so each byte of the partial rune becomes U+FFFD (D-008).
        let head = crate::detect::go_lossy(&b[..cut]);
        let mut shown = head.matches("\nNODE ").count();
        if output.starts_with("NODE ") {
            shown += 1;
        }
        let cut_nodes = total - shown;
        // the smallest budget that keeps every node line: the node text and its newline
        let node_chars: usize = lines
            .iter()
            .filter(|l| l.starts_with("NODE "))
            .map(|l| l.len() + 1)
            .sum::<usize>();
        let every = output.len().div_ceil(3);
        let full = node_chars.min(output.len()).div_ceil(3);
        let flag = if !notice {
            String::new()
        } else if cut_nodes > 0 {
            format!(
                "[!] TRUNCATED: showing {shown} of {total} nodes (~{token_budget}-token budget); the answer may be among the {cut_nodes} cut nodes. To see all {total}, raise --budget to {full}, or use `graphify explain` for one symbol.\n\n"
            )
        } else {
            format!(
                "[!] TRUNCATED: showing all {total} nodes but cut edge lines (~{token_budget}-token budget); to see every edge, raise --budget to {every}.\n\n"
            )
        };
        return (
            flag,
            format!(
                "{head}\n... (truncated — {} more nodes cut by ~{token_budget}-token budget. Narrow the question or use `graphify explain` for a specific symbol)",
                total - shown
            ),
        );
    }
    (String::new(), output)
}

/// Python `repr` of a str: single quotes unless the text has a `'` and no `"`.
pub(crate) fn py_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(q);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == q => {
                out.push('\\');
                out.push(c);
            }
            // Go's `IsPrint` and Python's `isprintable` name the same characters.
            c if gostd::strconv::is_print(c) => out.push(c),
            c => {
                let n = u32::from(c);
                out.push_str(&match n {
                    ..=0xff => format!("\\x{n:02x}"),
                    0x100..=0xffff => format!("\\u{n:04x}"),
                    _ => format!("\\U{n:08x}"),
                });
            }
        }
    }
    out.push(q);
    out
}

/// Go `attributesText`: a node's attributes as one lowercased "key value ..." string; empty for
/// a node with none.
// D-009: Go joins the pairs in map order (ask.go:574); here they are in sorted key order, which
// changes Go's answer only when a term spans two attributes.
fn attributes_text(n: &Node) -> String {
    if n.attributes.is_empty() || n.is_value() {
        return String::new();
    }
    let parts: Vec<&str> = n
        .attributes
        .iter()
        // `node_kind` is on every Markdown node: no word of it says anything about one (D-421).
        .filter(|(k, _)| *k != crate::model::NODE_KIND)
        .flat_map(|(k, v)| [k, v])
        .collect();
    fold(&parts.join(" "))
}

/// Upstream's ` attrs={k="v", ...}` of a NODE line: at most 10 attributes, 60 characters each
/// and 200 in all.
fn attrs_suffix(n: &Node) -> String {
    let cut = |s: String, max: usize| match s.chars().nth(max) {
        Some(_) => format!("{}...", s.chars().take(max - 3).collect::<String>()),
        None => s,
    };
    // `node_kind` says nothing about a node (D-421), so it takes none of the budget.
    let kept: Vec<_> = (n.attributes.iter())
        .filter(|(k, _)| *k != crate::model::NODE_KIND)
        .collect();
    if kept.is_empty() {
        return String::new();
    }
    let mut pairs: Vec<String> = (kept.iter().take(10))
        .map(|(k, v)| format!("{k}={}", cut(format!("\"{v}\""), 60)))
        .collect();
    if kept.len() >= 10 {
        pairs.push("...".to_string());
    }
    format!(" attrs={{{}}}", sanitize_label(&cut(pairs.join(", "), 200)))
}

/// `s` as graph.json's `norm_label` writes a label: NFKD without marks, lowercased (upstream
/// `_strip_diacritics`). Both sides of a comparison go through it.
pub(super) fn fold(s: &str) -> String {
    if s.is_ascii() {
        return to_lower(s);
    }
    crate::export::norm_label(s)
}

/// Go `normLabel`: the folded norm_label, else the folded label.
fn norm_label(n: &Node) -> String {
    if !n.norm_label.is_empty() {
        return fold(&n.norm_label);
    }
    fold(&n.label)
}

/// Go `labelOf`: the label, else the id.
fn label_of(n: &Node) -> &str {
    if n.label.is_empty() { &n.id } else { &n.label }
}

/// Go `nodeLabel`: the label for a node id, else the id.
fn node_label<'a>(g: &'a Graph, id: &'a str) -> &'a str {
    g.node(id).map_or(id, label_of)
}

/// Go `neighbors`: a node's neighbour ids, in link order.
fn neighbors<'a>(adj: &'a Adj, id: &str) -> impl Iterator<Item = &'a String> {
    adj.get(id).into_iter().flatten()
}
