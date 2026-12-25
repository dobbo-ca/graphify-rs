//! Port of the label passes (exact here, `fuzzy` second) of upstream `dedup.deduplicate_entities` (0.9.126), run over the
//! semantic stage's entities only (D-471). Ids are already one node each there; this folds
//! distinct ids that name one entity.

use std::collections::{HashMap, HashSet};

use gostd::json::Value;
use gostd::unicode::{category, is, is_letter, is_number};
use gostd::xtext::cases::fold;
use gostd::xtext::norm::nfkc;

use super::fuzzy::fuzzy_pass;
use crate::model::{Edge, Node};
use crate::semantic::CONCEPT_TYPE;

/// Upstream `_ENTROPY_THRESHOLD`: bits per char under which a label is too generic to join.
pub(super) const ENTROPY_THRESHOLD: f64 = 2.5;

/// The signs that tell `C`, `C++` and `C#` apart.
pub(super) const SIGNS: [char; 2] = ['+', '#'];

/// Upstream `_norm`: NFKC, casefold, then every run of non-word chars is one space. Combining
/// marks are part of the word. So is a `+` or `#` on its end, unlike upstream (`C++`, `C#`;
/// #903), and the `#` between one letter and a number (`C#12`), but not another one that joins
/// two words (`a+b`, `PR#12`).
pub(crate) fn norm(label: &str) -> String {
    let marks = category("M");
    let word = |c: char| is_letter(c) || is_number(c) || marks.is_some_and(|m| is(m, c));
    let mut out = String::new();
    let mut gap = false;
    let label = fold(&nfkc(label));
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        let mut on_end = || {
            let mut back = out.chars().rev();
            let letter = back.next().is_some_and(is_letter) && back.next().is_none_or(|p| p == ' ');
            !gap && !out.is_empty()
                && (out.ends_with(SIGNS)
                    || chars
                        .peek()
                        .is_none_or(|&n| !word(n) || c == '#' && letter && is_number(n)))
        };
        if word(c) || SIGNS.contains(&c) && on_end() {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.push(c);
        } else {
            gap = true;
        }
    }
    out
}

/// Upstream `_entropy`: Shannon entropy of the normalised label.
pub(super) fn entropy(label: &str) -> f64 {
    let mut freq: std::collections::BTreeMap<char, u32> = Default::default();
    for c in norm(label).chars() {
        *freq.entry(c).or_default() += 1;
    }
    let n = f64::from(freq.values().sum::<u32>());
    -freq
        .values()
        .map(|&c| f64::from(c) / n * (f64::from(c) / n).log2())
        .sum::<f64>()
}

/// Union-find over node positions.
pub(super) struct Union(Vec<usize>);

impl Union {
    pub(super) fn new(n: usize) -> Union {
        Union((0..n).collect())
    }

    pub(super) fn find(&mut self, mut x: usize) -> usize {
        while self.0[x] != x {
            self.0[x] = self.0[self.0[x]];
            x = self.0[x];
        }
        x
    }

    pub(super) fn union(&mut self, x: usize, y: usize) {
        let (x, y) = (self.find(x), self.find(y));
        self.0[y] = x;
    }
}

/// A node the semantic stage made: an LLM entity, which carries no file. Extractor nodes
/// (headings, pages, code, anything with a source line) are facts of the tree and are never
/// folded: upstream `update` keeps them too.
fn is_entity(n: &Node) -> bool {
    n.file_type == CONCEPT_TYPE && n.source_file.is_empty()
}

/// Upstream pass 1 across files (#2182): one concept label is one entity.
fn exact_pass(nodes: &[&Node], uf: &mut Union) {
    let mut first: HashMap<String, usize> = HashMap::new();
    for (i, n) in nodes.iter().enumerate() {
        if entropy(&n.label) >= ENTROPY_THRESHOLD {
            let f = *first.entry(norm(&n.label)).or_insert(i);
            uf.union(f, i);
        }
    }
}

/// Upstream `_pick_winner`'s key for nodes with no file: no chunk suffix, more content, a
/// short id.
fn rank(n: &Node) -> (bool, std::cmp::Reverse<usize>, usize) {
    let chunk =
        n.id.rsplit_once("_c")
            .is_some_and(|(_, d)| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()));
    (
        chunk,
        std::cmp::Reverse(n.attributes.len() + usize::from(!n.computed_name.is_empty())),
        n.id.chars().count(),
    )
}

/// Upstream `_merge_missing_attributes`: fills what `keep` lacks, overriding nothing.
fn fill(keep: &mut Node, lose: &Node) {
    if keep.computed_name.is_empty() {
        keep.computed_name.clone_from(&lose.computed_name);
    }
    for (k, v) in lose.attributes.iter() {
        if !keep.attributes.contains_key(k) {
            keep.attributes.insert(k, v);
        }
    }
}

/// Folds duplicate semantic entities into one node each and rewires `parts` onto the survivors.
/// Returns folded id to surviving id, for [`remap_members`], and how many of the folds were
/// exact.
pub fn dedup(nodes: &mut [Vec<Node>], parts: &mut [Vec<Edge>]) -> (HashMap<String, String>, usize) {
    // The semantic stage emits each id once, and never one of an extractor node.
    let entities: Vec<&Node> = nodes.iter().flatten().filter(|n| is_entity(n)).collect();

    let mut uf = Union::new(entities.len());
    exact_pass(&entities, &mut uf);
    let exact = (0..entities.len()).filter(|&i| uf.find(i) != i).count();
    fuzzy_pass(&entities, &mut uf);

    let mut groups: HashMap<usize, Vec<&Node>> = HashMap::new();
    for (i, n) in entities.iter().enumerate() {
        groups.entry(uf.find(i)).or_default().push(n);
    }
    let mut remap: HashMap<String, String> = HashMap::new();
    let mut enriched: HashMap<String, Node> = HashMap::new();
    for group in groups.into_values().filter(|g| g.len() > 1) {
        let Some(&winner) = group.iter().min_by_key(|n| rank(n)) else {
            continue;
        };
        let mut merged = winner.clone();
        for n in group.iter().filter(|n| n.id != winner.id) {
            fill(&mut merged, n);
            remap.insert(n.id.to_string(), winner.id.to_string());
        }
        enriched.insert(winner.id.to_string(), merged);
    }
    if remap.is_empty() {
        return (remap, exact);
    }

    for part in nodes {
        part.retain(|n| !remap.contains_key(n.id.as_str()));
        for n in part {
            if let Some(m) = enriched.remove(n.id.as_str()) {
                *n = m;
            }
        }
    }
    for part in parts {
        part.retain_mut(|e| {
            let (s, t) = (remap.get(e.source.as_str()), remap.get(e.target.as_str()));
            let was_loop = e.source == e.target;
            if let Some(s) = s {
                e.source = s.into();
            }
            if let Some(t) = t {
                e.target = t.into();
            }
            // Only the self-loops the merge made are dropped (#3809).
            was_loop || e.source != e.target
        });
    }
    (remap, exact)
}

/// Moves hyperedge members of a folded id onto its survivor, once each.
pub fn remap_members(hyperedges: &mut [Value], remap: &HashMap<String, String>) {
    if remap.is_empty() {
        return;
    }
    for h in hyperedges {
        let Value::Object(m) = h else {
            continue;
        };
        let Some(Value::Array(members)) = m.get_mut("nodes") else {
            continue;
        };
        let mut seen = HashSet::new();
        members.retain_mut(|v| {
            let Value::String(id) = v else {
                return true;
            };
            if let Some(winner) = remap.get(id) {
                id.clone_from(winner);
            }
            seen.insert(id.clone())
        });
    }
}
