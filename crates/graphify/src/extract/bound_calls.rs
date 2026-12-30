//! Calls that the extractor binds itself to a method of the same file: a Scala receiver typed by
//! a class of the file (D-1200) and a Kotlin call on a call result (D-1201). A method can be
//! declared after the call, so they bind when the file is read.

use crate::fasthash::{HashMap, HashSet};

use super::builder::Builder;
use crate::model::{Confidence, Edge, Loc, Relation};

/// A call of the method declared at the byte `decl`.
pub(crate) struct Bound {
    pub(crate) caller: String,
    pub(crate) decl: u32,
    pub(crate) name: String,
    pub(crate) loc: Loc,
    /// The place in `calls` of the record that the edge replaces.
    pub(crate) call: Option<usize>,
}

impl Builder {
    /// Binds `self.bound` to the nodes `ids` has by the byte of the declaration. A call in
    /// `nested` is bound by `nested_calls` (D-168), and a call of its own caller is left alone.
    pub(crate) fn flush_bound_calls(
        &mut self,
        ids: &HashMap<u32, String>,
        nested: &HashSet<(String, String, Loc)>,
    ) {
        let mut seen: HashSet<(String, String)> = (self.res.edges.iter())
            .filter(|e| e.relation == Relation::CALLS)
            .map(|e| (e.source.to_string(), e.target.to_string()))
            .collect();
        let mut dropped: HashSet<usize> = HashSet::default();
        for b in std::mem::take(&mut self.bound) {
            let Some(tgt) = ids.get(&b.decl).filter(|t| **t != b.caller) else {
                continue;
            };
            if nested.contains(&(b.caller.clone(), b.name.clone(), b.loc)) {
                continue;
            }
            dropped.extend(b.call);
            if seen.insert((b.caller.clone(), tgt.clone())) {
                self.res.edges.push(Edge {
                    source: b.caller.into(),
                    target: tgt.into(),
                    relation: Relation::CALLS,
                    confidence: Confidence::EXTRACTED,
                    source_file: self.src,
                    source_location: b.loc,
                    ..Edge::default()
                });
            }
        }
        self.drop_calls(|i, _| dropped.contains(&i));
    }

    /// Removes the calls `gone` holds for. The `l <number>` lines of `java_ovl` name a call by
    /// its place, so they move with it.
    pub(crate) fn drop_calls(&mut self, gone: impl Fn(usize, &super::extract::Call) -> bool) {
        let mut place = Vec::with_capacity(self.res.calls.len());
        let (mut at, mut kept) = (0, 0);
        self.res.calls.retain(|c| {
            let keep = !gone(at, c);
            place.push(keep.then_some(kept));
            at += 1;
            kept += usize::from(keep);
            keep
        });
        if kept == at {
            return;
        }
        for b in &mut self.bound {
            b.call = b.call.and_then(|i| place.get(i).copied().flatten());
        }
        self.res.java_ovl.retain_mut(|s| {
            let Some(n) = s.strip_prefix("l ").and_then(|n| n.parse::<usize>().ok()) else {
                return true;
            };
            let new = place.get(n).copied().flatten();
            if let Some(new) = new {
                *s = format!("l {new}");
            }
            new.is_some()
        });
    }
}

#[cfg(test)]
#[path = "tests/jvm_bound_calls.rs"]
mod jvm_bound_calls_tests;
