//! C++ receiver types (graphify-rs-0gc.13): the declared types of fields, parameters and locals
//! (`Result::cpp_types`, written by `cpp.rs`) turn the receiver of a member call into the name of
//! its class, so `store_->fetchRows()` binds like `Store::fetchRows()`. A name binds only when
//! exactly one declaration of it is visible to the call:
//! - a local: the one parameter or local of that name in the function (blocks, lambda and `catch`
//!   parameters count), and no field of that name in any class, no global of that name, and the
//!   method's class (if any) is defined in the corpus;
//! - a field: no local, no global, and a field of that name in the method's own class.
//!
//! Otherwise the receiver stays as written (no edge by guess). Also no edge when
//! - the type of the one declaration is not known (`auto`, a structured binding);
//! - the class is defined more than once (two `Impl` structs in two files);
//! - the call goes through a smart pointer with `.` (`p.reset()` is the pointer's own).

use std::collections::{HashMap, HashSet};

use super::extract::Result;
use crate::model::Loc;

/// A parameter or local: its type (empty when unknown), where it is declared (0 for a
/// parameter) and the lines it is visible in.
struct Local {
    ty: String,
    decl: u32,
    from: u32,
    to: u32,
}

#[derive(Default)]
pub(crate) struct CppTypes {
    /// (class, field) to a type; "" once two types were declared. A smart pointer is `~T`.
    fields: HashMap<(String, String), String>,
    /// (function id, name) to its parameters and locals.
    locals: HashMap<(String, String), Vec<Local>>,
    /// Class name to the names of its base classes.
    bases: HashMap<String, Vec<String>>,
    /// The names of all fields, of any class, and of all namespace-scope variables.
    field_names: HashSet<String>,
    globals: HashSet<String>,
    /// Function id to the class of the method.
    class_of: HashMap<String, String>,
    /// Class name to where it is defined.
    classes: HashMap<String, HashSet<String>>,
    /// (function id, line, receiver) of the calls made with `.`.
    dots: HashSet<(String, u32, String)>,
    /// Calls in a local class's member function: `(caller, line, receiver)`, never typed.
    untyped: HashSet<(String, u32, String)>,
}

/// The line number part of a `Loc`, as `cpp.rs` writes it.
fn line_of(loc: Loc) -> u32 {
    loc.0 & ((1 << 29) - 1)
}

impl CppTypes {
    pub(crate) fn new(results: &[Result]) -> CppTypes {
        let mut x = CppTypes::default();
        for e in results.iter().flat_map(|r| &r.cpp_types) {
            let p: Vec<&str> = e.split('\t').collect();
            match p[..] {
                ["F", class, name, typ] => {
                    let k = (class.to_string(), name.to_string());
                    let t = match x.fields.get(&k) {
                        Some(old) if old != typ => "",
                        _ => typ,
                    };
                    x.field_names.insert(name.to_string());
                    x.fields.insert(k, t.to_string());
                }
                ["V", id, name, ty, decl, from, to] => {
                    let (Ok(decl), Ok(from), Ok(to)) = (decl.parse(), from.parse(), to.parse())
                    else {
                        continue;
                    };
                    x.locals
                        .entry((id.to_string(), name.to_string()))
                        .or_default()
                        .push(Local {
                            ty: ty.to_string(),
                            decl,
                            from,
                            to,
                        });
                }
                ["B", class, base] => {
                    x.bases
                        .entry(class.to_string())
                        .or_default()
                        .push(base.to_string());
                }
                ["G", name] => {
                    x.globals.insert(name.to_string());
                }
                ["M", id, class] => {
                    let c = match x.class_of.get(id) {
                        Some(old) if old != class => "",
                        _ => class,
                    };
                    x.class_of.insert(id.to_string(), c.to_string());
                }
                ["C", class, at] => {
                    x.classes
                        .entry(class.to_string())
                        .or_default()
                        .insert(at.to_string());
                }
                ["D", id, line, recv] => {
                    if let Ok(line) = line.parse() {
                        x.dots.insert((id.to_string(), line, recv.to_string()));
                    }
                }
                ["X", id, line, recv] => {
                    if let Ok(line) = line.parse() {
                        x.untyped.insert((id.to_string(), line, recv.to_string()));
                    }
                }
                _ => {}
            }
        }
        x
    }

    /// Whether `caller` is a C++ method (it has a class), not a free function.
    pub(crate) fn is_method(&self, caller: &str) -> bool {
        self.class_of.get(caller).is_some_and(|c| !c.is_empty())
    }

    /// The type of a field of `class`, unless the class is defined more than once.
    fn field(&self, class: &str, name: &str) -> &str {
        if self.classes.get(class).is_some_and(|d| d.len() > 1) {
            return "";
        }
        self.fields
            .get(&(class.to_string(), name.to_string()))
            .map_or("", String::as_str)
    }

    /// Whether the fields of `class` are all known: it and every base, however far up, are
    /// defined in the corpus. A base that is not (`ExtBase`, a template parameter) may have a
    /// field of any name.
    fn fields_known(&self, class: &str) -> bool {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut todo = vec![class];
        while let Some(c) = todo.pop() {
            if !seen.insert(c) {
                continue;
            }
            if !self.classes.contains_key(c) {
                return false;
            }
            todo.extend(self.bases.get(c).into_iter().flatten().map(String::as_str));
        }
        true
    }

    /// The type of the one parameter or local `name` of `caller` visible at `line`: `None` when
    /// there is none, `Some(None)` when it cannot be told (two declarations, another reading of
    /// the name, a call outside the block that declares it or not below the declaration, or an
    /// unknown type).
    fn local(
        &self,
        caller: &str,
        name: &str,
        line: u32,
        fields_known: bool,
    ) -> Option<Option<&str>> {
        let all = self.locals.get(&(caller.to_string(), name.to_string()))?;
        let [l] = &all[..] else {
            return Some(None);
        };
        // A parameter (declared on 0) is in scope on the whole function; any other local only
        // inside its block and below its declaration.
        let in_scope = l.decl == 0 || (l.decl < line && l.from < line && line < l.to);
        if !in_scope
            || !fields_known
            || self.field_names.contains(name)
            || self.globals.contains(name)
        {
            return Some(None);
        }
        Some((!l.ty.is_empty()).then_some(l.ty.as_str()))
    }

    /// The class named by the receiver `recv` of a call in `caller` on `loc`: `x`, `this->f`,
    /// `a.b->c`. `None` when the receiver is not such a chain or a step has no unique type.
    pub(crate) fn recv(&self, caller: &str, recv: &str, loc: Loc) -> Option<String> {
        if (self.fields.is_empty() && self.locals.is_empty()) || recv == "this" {
            return None;
        }
        let line = line_of(loc);
        if self
            .untyped
            .contains(&(caller.to_string(), line, recv.to_string()))
        {
            return None;
        }
        // The names of the chain, each with the operator that follows it.
        let mut parts: Vec<(&str, &str)> = Vec::new();
        let mut rest = recv;
        loop {
            let end = rest
                .find(|c: char| !(c == '_' || c.is_ascii_alphanumeric()))
                .unwrap_or(rest.len());
            if end == 0 {
                return None;
            }
            let name = &rest[..end];
            rest = &rest[end..];
            if rest.is_empty() {
                parts.push((name, ""));
                break;
            }
            let op = if rest.starts_with("->") { "->" } else { "." };
            rest = rest.strip_prefix(op)?;
            parts.push((name, op));
        }
        let class = self.class_of.get(caller).map_or("", String::as_str);
        // A method of a class (or with a base) no file defines: its fields are not known.
        let class_known = class.is_empty() || self.fields_known(class);
        let class = if self.classes.contains_key(class) {
            class
        } else {
            ""
        };
        let first = parts[0].0;
        let mut t: String = if first == "this" {
            class.to_string()
        } else {
            match self.local(caller, first, line, class_known) {
                // The one local of that name: its type, which is not known or not certain.
                Some(local) => local?.to_string(),
                None if class.is_empty() || self.globals.contains(first) => return None,
                None => self.field(class, first).to_string(),
            }
        };
        let mut op = parts[0].1;
        for (f, next) in &parts[1..] {
            // Only `->` reaches through a smart pointer.
            if let Some(inner) = t.strip_prefix('~') {
                if op != "->" {
                    return None;
                }
                t = inner.to_string();
            }
            if t.is_empty() {
                return None;
            }
            t = self.field(&t, f).to_string();
            op = next;
        }
        // The last operator is the call's own, which `recv` does not hold.
        if let Some(inner) = t.strip_prefix('~') {
            if self
                .dots
                .contains(&(caller.to_string(), line, recv.to_string()))
            {
                return None;
            }
            t = inner.to_string();
        }
        (!t.is_empty()).then_some(t)
    }
}
