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
    /// Function id to the full path of the namespace it lies in (`proj::detail`; an anonymous
    /// namespace is `@anon:file`): its blocks, then the qualifier of an out-of-line definition.
    paths: HashMap<String, String>,
    /// The full paths of the namespaces declared in the corpus, each prefix included.
    declared: HashSet<String>,
    /// The full paths of the inline namespaces.
    inline: HashSet<String>,
    /// `(file, name)`: the file declares a namespace with `name` among its path.
    ns_decl: HashSet<(String, String)>,
    /// Names known to be namespaces: declared, named by a `using` or an alias.
    namespaces: HashSet<String>,
    /// `(file, scope, name as written, kind)` of a `using`: scope "" is the file level, a path
    /// is the block of that namespace, `f:id` the body of a function; kind `d` is `using
    /// namespace N;`, `f` is `using N::f;`.
    usings: Vec<(String, String, String, String)>,
    /// Alias to the target as written, of `namespace alias = a::b;`.
    aliases: HashMap<String, String>,
    /// `(file, path, name)`: a function declared `static` at namespace scope in that file.
    statics: HashSet<(String, String, String)>,
    /// A file to itself and the files it includes, however far.
    closure: HashMap<String, Vec<String>>,
}

/// What a C++ definition is for a bare call.
#[derive(PartialEq, Eq)]
pub(crate) enum FnKind {
    Free,
    Method,
    Unsettled,
}

/// An anonymous namespace (`@anon`) in a path is that of `file`.
fn anon(path: &str, file: &str) -> String {
    path.replace("@anon", &format!("@anon:{file}"))
}

/// Each file with the files its `#include "..."` lines name, however far.
fn include_closure(results: &[Result]) -> HashMap<String, Vec<String>> {
    let files: HashSet<&str> = results.iter().map(|r| r.file.as_str()).collect();
    let norm = |dir: &str, spec: &str| -> String {
        let mut out: Vec<&str> = dir.split('/').filter(|c| !c.is_empty()).collect();
        for c in spec.split('/') {
            match c {
                "" | "." => {}
                ".." => {
                    out.pop();
                }
                c => out.push(c),
            }
        }
        out.join("/")
    };
    let mut direct: HashMap<&str, Vec<String>> = HashMap::new();
    for r in results {
        let dir = r.file.rsplit_once('/').map_or("", |(d, _)| d);
        for i in r.imps.iter().filter(|i| i.rel) {
            let p = norm(dir, &i.spec);
            let hit = if files.contains(p.as_str()) {
                vec![p]
            } else {
                let tail = format!("/{}", i.spec.trim_start_matches("../"));
                files
                    .iter()
                    .filter(|f| f.ends_with(&tail))
                    .map(|f| f.to_string())
                    .collect()
            };
            direct.entry(&r.file).or_default().extend(hit);
        }
    }
    let mut out = HashMap::new();
    for r in results {
        let mut seen = vec![r.file.clone()];
        let mut i = 0;
        while i < seen.len() {
            for n in direct.get(seen[i].as_str()).into_iter().flatten() {
                if !seen.contains(n) {
                    seen.push(n.clone());
                }
            }
            i += 1;
        }
        out.insert(r.file.clone(), seen);
    }
    out
}

/// The line number part of a `Loc`, as `cpp.rs` writes it.
fn line_of(loc: Loc) -> u32 {
    loc.0 & ((1 << 29) - 1)
}

impl CppTypes {
    pub(crate) fn new(results: &[Result]) -> CppTypes {
        let mut x = CppTypes::default();
        for (file, e) in results
            .iter()
            .flat_map(|r| r.cpp_types.iter().map(move |e| (&r.file, e)))
        {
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
                ["P", id, path] => {
                    x.paths.insert(id.to_string(), anon(path, file));
                }
                ["S", path] => {
                    let full = anon(path, file);
                    let mut pre = String::new();
                    for part in full.split("::") {
                        if !pre.is_empty() {
                            pre.push_str("::");
                        }
                        pre.push_str(part);
                        x.declared.insert(pre.clone());
                        x.namespaces.insert(part.to_string());
                        x.ns_decl.insert((file.to_string(), part.to_string()));
                    }
                }
                ["T", path, name] => {
                    x.statics
                        .insert((file.to_string(), anon(path, file), name.to_string()));
                }
                ["I", path] => {
                    x.inline.insert(anon(path, file));
                }
                ["U", name, scope, kind] => {
                    for seg in name.split("::").filter(|s| !s.is_empty()) {
                        x.namespaces.insert(seg.to_string());
                    }
                    let scope = if scope.starts_with("f:") {
                        scope.to_string()
                    } else {
                        anon(scope, file)
                    };
                    x.usings
                        .push((file.to_string(), scope, name.to_string(), kind.to_string()));
                }
                ["A", alias, target] => {
                    x.namespaces.insert(alias.to_string());
                    x.aliases
                        .entry(alias.to_string())
                        .or_insert_with(|| target.to_string());
                }
                ["X", id, line, recv] => {
                    if let Ok(line) = line.parse() {
                        x.untyped.insert((id.to_string(), line, recv.to_string()));
                    }
                }
                _ => {}
            }
        }
        x.closure = include_closure(results);
        x
    }

    /// Whether the class `name` is defined in one of `files`.
    fn class_in(&self, name: &str, files: &[String]) -> bool {
        self.classes.get(name).is_some_and(|at| {
            at.iter().any(|a| {
                a.rsplit_once(':')
                    .is_some_and(|(f, _)| files.iter().any(|g| g == f))
            })
        })
    }

    /// What the definition `id` (owner text `owner`: "" or `dir\0qualifier`, defined in `file`)
    /// is: a function, a method, or not settled. A definition with no qualifier is a function.
    /// The qualifier just before the name is a namespace or a class: the file and its includes
    /// settle it when they declare only one of the two; otherwise the corpus does, and a name that
    /// is both a class and a namespace there is not settled. An unknown qualifier
    /// (`Derived::helper`, no class in the corpus) is a method.
    pub(crate) fn fn_kind(&self, id: &str, owner: &str, file: &str) -> FnKind {
        let Some((_, outer)) = owner.split_once('\x00') else {
            return if owner.is_empty() {
                FnKind::Free
            } else {
                FnKind::Method
            };
        };
        let q = self.class_of.get(id).map_or(outer, String::as_str);
        let files = self.closure.get(file).map_or(&[][..], Vec::as_slice);
        let cls = self.class_in(q, files);
        let ns = files
            .iter()
            .any(|f| self.ns_decl.contains(&(f.clone(), q.to_string())));
        match (cls, ns) {
            (false, true) => FnKind::Free,
            (true, false) => FnKind::Method,
            (true, true) => FnKind::Unsettled,
            (false, false) => match (self.is_class(q), self.namespaces.contains(q)) {
                (true, true) => FnKind::Unsettled,
                (false, true) => FnKind::Free,
                _ => FnKind::Method,
            },
        }
    }

    /// Whether the function `cand` is visible to a bare call to `callee` in `caller` (in `file`):
    /// its namespace path is empty (global, or an anonymous namespace of the caller's file), a
    /// prefix of the caller's own path, or exactly the path a `using` in scope names (inline
    /// namespaces below it count). A `using` is in scope at the caller file's top level, in a
    /// block of a namespace that encloses the caller, and in the caller's own body. A name that
    /// matches more than one namespace of the corpus is not resolved.
    pub(crate) fn visible(
        &self,
        cand: &str,
        cand_file: &str,
        callee: &str,
        caller: &str,
        file: &str,
    ) -> bool {
        let own_anon = format!("@anon:{file}");
        let comps = |p: &str| -> Vec<String> {
            p.split("::")
                .filter(|c| !c.is_empty() && *c != own_anon)
                .map(str::to_string)
                .collect()
        };
        // A function declared `static` and defined later without it keeps internal linkage, when
        // the declaration is in the definition's file or a file it includes.
        let mut raw = self.paths.get(cand).cloned().unwrap_or_default();
        let files = self.closure.get(cand_file).map_or(&[][..], Vec::as_slice);
        if files.iter().any(|f| {
            self.statics
                .contains(&(f.clone(), raw.clone(), callee.to_string()))
        }) {
            if !raw.is_empty() {
                raw.push_str("::");
            }
            raw.push_str(&format!("@anon:{cand_file}"));
        }
        let pc = comps(&raw);
        if pc.is_empty() {
            return true;
        }
        let pk = comps(self.paths.get(caller).map_or("", String::as_str));
        if pc.len() <= pk.len() && pk[..pc.len()] == pc[..] {
            return true;
        }
        for (f, scope, written, kind) in &self.usings {
            if f != file {
                continue;
            }
            let base: Vec<String> = if scope.is_empty() {
                Vec::new()
            } else if scope == &format!("f:{caller}") {
                pk.clone()
            } else {
                let sc = comps(scope);
                if sc.len() > pk.len() || pk[..sc.len()] != sc[..] {
                    continue;
                }
                sc
            };
            let mut w: Vec<String> = written.split("::").map(str::to_string).collect();
            let absolute = w.first().is_some_and(String::is_empty);
            w.retain(|c| !c.is_empty());
            if kind == "f" && w.pop().as_deref() != Some(callee) {
                continue;
            }
            if let Some(t) = w.first().and_then(|a| self.aliases.get(a)) {
                let mut r: Vec<String> = t
                    .split("::")
                    .filter(|c| !c.is_empty())
                    .map(str::to_string)
                    .collect();
                r.extend(w.drain(1..));
                w = r;
            }
            let mut hits: Vec<Vec<String>> = Vec::new();
            let top = if absolute { base.len() } else { 0 };
            for k in (top..=base.len()).rev() {
                let mut t: Vec<String> = base[..k].to_vec();
                t.extend(w.iter().cloned());
                if (t.is_empty() && kind == "f") || self.declared.contains(&t.join("::")) {
                    hits.push(t);
                }
                if absolute {
                    break;
                }
            }
            if absolute {
                hits.retain(|t| t.len() == w.len());
            }
            if hits.len() != 1 {
                continue;
            }
            let mut c = pc.clone();
            loop {
                if c == hits[0] {
                    return true;
                }
                if !self.inline.contains(&c.join("::")) {
                    break;
                }
                c.pop();
            }
        }
        false
    }

    /// Whether `name` is a class, struct, union or enum some file defines (not a namespace).
    pub(crate) fn is_class(&self, name: &str) -> bool {
        self.classes.contains_key(name)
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
