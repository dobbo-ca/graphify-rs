//! D-168 (#493, upstream 0.9.110 #5185): calls from a nested C# or Scala method
//! and calls through `Outer.Inner.m()`, bound to the nested method of the same file.
//!
//! A nested type has no def, so the call resolver cannot bind to it. The extractor keeps a table
//! of the file's nested types and their methods and binds each call it can name there once the
//! file is read. A call it cannot (another file's nested type, a bare name that is no sibling)
//! is left to the resolver. #506 (D-230): a nested member records its calls for the resolver as
//! any member does; a call bound here is taken back from the resolver, so a sibling still wins
//! over a namesake of another file.

use crate::fasthash::{HashMap, HashSet};

use super::builder::Builder;
use crate::model::{Confidence, Edge, Loc, Relation};

/// A call site to bind at the end of the file.
struct Pending {
    caller: String,
    /// The type path the call is made in (`Outer.Inner`), or "" outside a type.
    scope: String,
    /// The receiver path (`Outer.Inner` of `Outer.Inner.m()`), empty for a bare or `this` call.
    segs: Vec<String>,
    /// #493: the methods called on the receiver before `name` (`make` of `x.make().done()`).
    calls: Vec<String>,
    name: String,
    loc: Loc,
}

#[derive(Default)]
pub(crate) struct Nested {
    /// The type path whose members are being read.
    pub(crate) scope: String,
    /// Nested type path (`Left.Builder`) -> method name -> node id.
    types: HashMap<String, HashMap<String, String>>,
    /// #493: (nested type path, method name) -> the declared return type, as written.
    rets: HashMap<(String, String), Vec<String>>,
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

    /// #493: the declared return type of a nested method.
    pub(crate) fn add_ret(&mut self, path: &str, name: &str, ret: Vec<String>) {
        self.rets.insert((path.to_string(), name.to_string()), ret);
    }

    pub(crate) fn call(
        &mut self,
        caller: &str,
        scope: &str,
        segs: Vec<String>,
        name: &str,
        loc: Loc,
    ) {
        self.call_chain(caller, scope, segs, Vec::new(), name, loc);
    }

    /// #493: a call of `name` on what `calls`, in turn, return from the receiver `segs`.
    pub(crate) fn call_chain(
        &mut self,
        caller: &str,
        scope: &str,
        segs: Vec<String>,
        calls: Vec<String>,
        name: &str,
        loc: Loc,
    ) {
        self.pending.push(Pending {
            caller: caller.to_string(),
            scope: scope.to_string(),
            segs,
            calls,
            name: name.to_string(),
            loc,
        });
    }

    /// The method `name` of the nested type the receiver `segs` names from `scope`: the nearest
    /// enclosing type that has such a nested type, else a type of that whole path. A path no scope
    /// reaches (a top-level or imported type) binds nothing.
    /// #493: a call in `calls` first moves to the nested type its method returns, read from
    /// that method's type outward.
    fn target(&self, scope: &str, segs: &[String], calls: &[String], name: &str) -> Option<&str> {
        let mut ty = self.type_path(scope, segs)?;
        for c in calls {
            let ret = self.rets.get(&(ty.clone(), c.clone()))?;
            ty = self.type_path(&ty, ret)?;
        }
        self.types.get(&ty)?.get(name).map(String::as_str)
    }

    /// The nested type path `segs` names from `scope` (`scope` itself when empty).
    fn type_path(&self, scope: &str, segs: &[String]) -> Option<String> {
        if segs.is_empty() {
            return self.types.contains_key(scope).then(|| scope.to_string());
        }
        let tail = segs.join(".");
        let mut q = scope;
        loop {
            let full = if q.is_empty() {
                tail.clone()
            } else {
                format!("{q}.{tail}")
            };
            if self.types.contains_key(&full) {
                return Some(full);
            }
            if q.is_empty() {
                return None;
            }
            q = q.rfind('.').map_or("", |i| &q[..i]);
        }
    }
}

impl Builder {
    /// Binds the pending calls of the file to the nested methods it declares.
    pub(crate) fn flush_nested_calls(&mut self) -> HashSet<(String, String, Loc)> {
        let pending = std::mem::take(&mut self.nested.pending);
        let mut seen: HashSet<(String, String)> = HashSet::default();
        let mut bound: HashSet<(String, String, Loc)> = HashSet::default();
        for p in pending {
            let Some(tgt) = self
                .nested
                .target(&p.scope, &p.segs, &p.calls, &p.name)
                .map(str::to_string)
            else {
                continue;
            };
            bound.insert((p.caller.clone(), p.name.clone(), p.loc));
            if tgt == p.caller || !seen.insert((p.caller.clone(), tgt.clone())) {
                continue;
            }
            self.res.edges.push(Edge {
                source: p.caller.into(),
                target: tgt.into(),
                relation: Relation::CALLS,
                confidence: Confidence::EXTRACTED,
                source_file: self.src,
                source_location: p.loc,
                ..Edge::default()
            });
        }
        if !bound.is_empty() {
            let text = std::mem::take(&mut self.res.call_text);
            self.drop_calls(|_, c| {
                bound.contains(&(
                    text[c.caller_id as usize].clone(),
                    text[c.callee as usize].clone(),
                    c.loc,
                ))
            });
            self.res.call_text = text;
        }
        bound
    }
}
