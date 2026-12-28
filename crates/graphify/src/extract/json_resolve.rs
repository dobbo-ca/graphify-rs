//! #924: the files that JSON configs name by path (upstream `extractors/json_config.py`, #5223).

use crate::fasthash::{HashMap, HashSet};
use std::borrow::Cow;

use gostd::path;

use super::extract::Result;
use super::idsalt::{FileIds, path_of};
use super::resolve::{Corpus, resolve_js_path};
use crate::model::{Confidence, Edge, Loc, Relation, file_of, rel};

/// The `extends` edge of a config to each relative base, and the `references` edge to the module of
/// each exact `compilerOptions.paths` alias. A path that names no file of the corpus gives none.
pub(super) fn config_edges(
    results: &[Cow<'_, Result>],
    corpus: &Corpus,
    fids: &FileIds<'_>,
) -> Vec<Edge> {
    let facts: HashMap<&str, &[String]> = results
        .iter()
        .filter(|r| !r.json_refs.is_empty())
        .map(|r| (path_of(r), r.json_refs.as_slice()))
        .collect();
    let mut out = Vec::new();
    if facts.is_empty() {
        return out;
    }
    // A data JSON file is in the corpus but has no node.
    let known: HashSet<&str> = (results.iter())
        .filter(|r| !r.nodes.is_empty())
        .map(|r| path_of(r))
        .collect();
    for r in results.iter().filter(|r| !r.json_refs.is_empty()) {
        let file = path_of(r);
        let base = paths_base(file, &facts, corpus);
        let mut seen = HashSet::default();
        for fact in &r.json_refs {
            let f: Vec<&str> = fact.split('\t').collect();
            let (from, at, to, relation) = match f[..] {
                ["e", node, at, name] => {
                    let from = node.parse().ok().and_then(|n: usize| r.nodes.get(n));
                    (from, at, local_config(file, name, corpus), rel("extends"))
                }
                ["p", at, ref targets @ ..] => {
                    let hit = base.as_ref().and_then(|base| {
                        (targets.iter())
                            .filter(|t| !t.is_empty() && !t.contains('*') && !t.starts_with('/'))
                            .map(|t| resolve_js_path(&path::join(&[base, t]), "x.ts", corpus))
                            .find(|t| !t.is_empty())
                    });
                    (r.nodes.first(), at, hit, Relation::REFERENCES)
                }
                _ => continue,
            };
            if let Some(from) = from
                && let Some(to) = to.filter(|t| t != file && known.contains(t.as_str()))
                && seen.insert((from.id, to.clone()))
            {
                out.push(Edge {
                    source: from.id,
                    target: fids.of(&to).into(),
                    relation,
                    confidence: Confidence::EXTRACTED,
                    source_file: file_of(file),
                    source_location: Loc(at.parse().unwrap_or(0)),
                    ..Edge::default()
                });
            }
        }
    }
    out
}

/// Upstream `_local_extends_target`: the corpus file a relative `extends` names, with `.json`
/// appended when the name as written is no file. `None` for a package.
fn local_config(from: &str, name: &str, corpus: &Corpus) -> Option<String> {
    if !(name.starts_with("./") || name.starts_with("../")) {
        return None;
    }
    let p = path::join(&[&path::dir(from), name]);
    [p.clone(), format!("{p}.json")]
        .into_iter()
        .find(|p| corpus.contains(p))
}

/// Upstream `_paths_base`: the directory the `paths` of a config are relative to: the nearest
/// `baseUrl` of it and the configs it extends, a later one before an earlier one, else its own
/// directory. `None` when a config out of the corpus, which could hold a `baseUrl`, comes first,
/// or when a config extends itself.
fn paths_base(config: &str, facts: &HashMap<&str, &[String]>, corpus: &Corpus) -> Option<String> {
    // Each config read, and whether all that it extends is read too.
    let mut seen: HashMap<String, bool> = HashMap::default();
    let mut todo = vec![(Some(config.to_string()), false)];
    while let Some((at, done)) = todo.pop() {
        let at = at?;
        if done {
            seen.insert(at, true);
            continue;
        }
        match seen.insert(at.clone(), false) {
            None => {}
            Some(false) => return None,
            Some(true) => {
                seen.insert(at, true);
                continue;
            }
        }
        let own = facts.get(at.as_str()).copied().unwrap_or_default();
        let base = own.iter().find_map(|f| f.strip_prefix("b\t"));
        if let Some(b) = base.filter(|b| !b.is_empty()) {
            // An absolute one is outside the corpus.
            return (!b.starts_with('/')).then(|| path::join(&[&path::dir(&at), b]));
        }
        let extends = own.iter().filter_map(|f| f.strip_prefix("x\t"));
        let bases: Vec<_> = extends
            .map(|n| (local_config(&at, n, corpus), false))
            .collect();
        todo.push((Some(at), true));
        todo.extend(bases);
    }
    Some(path::dir(config))
}
