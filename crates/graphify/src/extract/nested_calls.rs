//! D-168 (graphify-rs-0gc.75, upstream 0.9.110 #5185): calls from a nested C# or Scala method
//! and calls through `Outer.Inner.m()`, bound to the nested method of the same file.
//!
//! A nested type has no def, so the call resolver cannot bind to it. The extractor keeps a table
//! of the file's nested types and their methods and binds each call it can name there once the
//! file is read. A call it cannot (another file's nested type, a bare name that is no sibling)
//! is left to the resolver, or dropped for a caller that is itself a nested method.

use std::collections::{HashMap, HashSet};

use super::builder::Builder;
use crate::model::{Confidence, Edge, Loc, Relation};

/// A call site to bind at the end of the file.
struct Pending {
    caller: String,
    /// The type path the call is made in (`Outer.Inner`), or "" outside a type.
    scope: String,
    /// The receiver path (`Outer.Inner` of `Outer.Inner.m()`), empty for a bare or `this` call.
    segs: Vec<String>,
    name: String,
    loc: Loc,
}

#[derive(Default)]
pub(crate) struct Nested {
    /// The type path whose members are being read.
    pub(crate) scope: String,
    /// Nested type path (`Left.Builder`) -> method name -> node id.
    types: HashMap<String, HashMap<String, String>>,
    pending: Vec<Pending>,
}

impl Nested {
    pub(crate) fn add_type(&mut self, path: &str) {
        self.types.entry(path.to_string()).or_default();
    }

    pub(crate) fn add_method(&mut self, path: &str, name: &str, id: &str) {
        self.types
            .entry(path.to_string())
            .or_default()
            .insert(name.to_string(), id.to_string());
    }

    pub(crate) fn call(
        &mut self,
        caller: &str,
        scope: &str,
        segs: Vec<String>,
        name: &str,
        loc: Loc,
    ) {
        self.pending.push(Pending {
            caller: caller.to_string(),
            scope: scope.to_string(),
            segs,
            name: name.to_string(),
            loc,
        });
    }

    /// The method `name` of the nested type the receiver `segs` names from `scope`: the nearest
    /// enclosing type that has such a nested type, else a type of that whole path, else the one
    /// nested type the path ends.
    fn target(&self, scope: &str, segs: &[String], name: &str) -> Option<&str> {
        let ty = if segs.is_empty() {
            self.types.get(scope)
        } else {
            let tail = segs.join(".");
            let mut q = scope;
            loop {
                let full = if q.is_empty() {
                    tail.clone()
                } else {
                    format!("{q}.{tail}")
                };
                if let Some(t) = self.types.get(&full) {
                    break Some(t);
                }
                if q.is_empty() {
                    let suffix = format!(".{tail}");
                    let mut hit = self.types.iter().filter(|(k, _)| k.ends_with(&suffix));
                    break match (hit.next(), hit.next()) {
                        (Some((_, t)), None) => Some(t),
                        _ => None,
                    };
                }
                q = q.rfind('.').map_or("", |i| &q[..i]);
            }
        };
        ty?.get(name).map(String::as_str)
    }
}

impl Builder {
    /// Binds the pending calls of the file to the nested methods it declares.
    pub(crate) fn flush_nested_calls(&mut self) {
        let pending = std::mem::take(&mut self.nested.pending);
        let mut seen: HashSet<(String, String)> = HashSet::new();
        for p in pending {
            let Some(tgt) = self
                .nested
                .target(&p.scope, &p.segs, &p.name)
                .map(str::to_string)
            else {
                continue;
            };
            if tgt == p.caller || !seen.insert((p.caller.clone(), tgt.clone())) {
                continue;
            }
            self.res.edges.push(Edge {
                source: p.caller,
                target: tgt,
                relation: Relation::CALLS,
                confidence: Confidence::EXTRACTED,
                source_file: self.src,
                source_location: p.loc,
                ..Edge::default()
            });
        }
    }
}
