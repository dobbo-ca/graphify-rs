//! Port of `jsmodules.go`: resolves what the import and export statements of JS/TS files name.
//!
//! Helpers only. The functions `resolve.rs` calls are shared API: their signatures are
//! stubbed with the resolve tests (graphify-rs-ihc.18).
//!
//! Go's `edges(fc *fileMemo)` takes the `fileMemo` of `resolve.go:1417`; here it takes the
//! closure `of` that memo's `of` method is (a path to its `File`), so this file does not
//! depend on a type `resolve.rs` has not got yet.

use crate::fasthash::{HashMap, HashSet};
use std::borrow::Cow;

use super::extract::{Imp, Result, TypeRef};
use super::idsalt::FileIds;
use super::resolve::{
    Corpus, NamesIn, ids2, import_targets, js_imports, runs, side_by_side, text, type_defs,
    workspace_target,
};
use crate::model::{Confidence, Edge, File, Relation, Text};

/// Go `jsLike`: reports whether a file's imports are JS/TS ones (see `js_imp`).
pub(crate) fn js_like(file: &str) -> bool {
    crate::langfamily::of(file) == "jsts"
}

/// D-240: file -> local name -> what an import binds that name to only through a workspace
/// package, and whether it is an `import type`.
pub(crate) type WsNames = HashMap<String, HashMap<String, (String, bool)>>;

/// Go `jsRe`: one `export ... from` of a file, or an export of an imported name: it exports
/// `name` of `target` as `as_`. Both are empty for `export *`.
#[derive(Clone, Default)]
struct JsRe {
    target: String,
    name: String,
    /// Go `as`.
    as_: String,
    /// D-240: only a workspace names `target`. An empty `target` is a name from no corpus file, or one
    /// the file exports of its own.
    ws: bool,
}

/// Go `jsMods`: resolves what the import and export statements of JS/TS files name.
pub(crate) struct JsMods<'a> {
    results: &'a [Cow<'a, Result>],
    corpus: &'a Corpus,
    local: &'a NamesIn,
    id_file: &'a HashMap<Text, Text>,
    /// File -> local name of its default export.
    defaults: HashMap<String, String>,
    /// File -> (method name -> id) of its anonymous default object literal.
    default_objs: HashMap<String, HashMap<String, String>>,
    /// File -> the name that it exports, empty for `export *` -> its re-exports of that name.
    reex: HashMap<String, HashMap<String, Vec<JsRe>>>,
    /// #925: file -> the `Y` of each `export { X as Y }` of its own X -> X.
    renamed: HashMap<String, HashMap<String, String>>,
    /// File -> index in `results`, made by `is_fn`.
    by_file: Option<HashMap<String, usize>>,
    /// #863: the id of `ns` in `export * as ns from './m'` -> the file of `./m`, and whether only
    /// a workspace names it. An `ns` with no node (`_`, `$`) has the id `*` and that file.
    spaces: HashMap<String, (String, bool)>,
    /// File -> its exports of imported names, no `names`.
    exp: HashMap<String, Vec<Imp>>,
    /// Ids of the value defs (consts) of the JS/TS files: no call target.
    values: HashSet<String>,
    memo: Memo,
}

/// ((file, name), ws) -> what [`JsMods::find`] gives, and whether it gives that inside another search too:
/// no cycle was cut on the way.
type Memo = HashMap<([String; 2], bool), (Option<String>, bool)>;

impl<'a> JsMods<'a> {
    /// Go `newJSMods`.
    pub(crate) fn new(
        results: &'a [Cow<'a, Result>],
        corpus: &'a Corpus,
        local: &'a NamesIn,
        id_file: &'a HashMap<Text, Text>,
    ) -> JsMods<'a> {
        let mut m = JsMods {
            results,
            corpus,
            local,
            id_file,
            defaults: HashMap::default(),
            default_objs: HashMap::default(),
            reex: HashMap::default(),
            renamed: HashMap::default(),
            spaces: HashMap::default(),
            by_file: None,
            exp: HashMap::default(),
            values: HashSet::default(),
            memo: HashMap::default(),
        };
        for r in results {
            if !js_like(&r.file) {
                continue;
            }
            m.values
                .extend(r.defs.iter().filter(|d| d.value).map(|d| d.id.to_string()));
            if !r.default.is_empty() {
                m.defaults.insert(r.file.clone(), r.default.clone());
            }
            if !r.default_members.is_empty() {
                let members = r
                    .nodes
                    .iter()
                    .filter(|n| r.default_members.iter().any(|m| n.id == *m))
                    .map(|n| (n.label.trim_end_matches("()").to_string(), n.id.to_string()))
                    .collect();
                m.default_objs.insert(r.file.clone(), members);
            }
            for im in &r.imps {
                if !im.export {
                    continue;
                }
                let (target, ws) = m.target(im).unwrap_or_default();
                if im.names.is_empty() && !target.is_empty() {
                    m.re_export(
                        &r.file,
                        JsRe {
                            target: target.clone(),
                            ws,
                            ..JsRe::default()
                        },
                    );
                }
                for n in &im.names {
                    let (name, as_) = n.split_once(" as ").unwrap_or((n, ""));
                    let as_ = if as_.is_empty() { name } else { as_ };
                    if name == "*" && !target.is_empty() {
                        let ids = type_defs(m.local_of(&r.file, as_), as_, id_file);
                        let id = (ids.first()).map_or(format!("*{target}"), Text::to_string);
                        m.spaces.insert(id, (target.clone(), ws));
                    }
                    m.re_export(
                        &r.file,
                        JsRe {
                            target: target.clone(),
                            name: name.to_string(),
                            as_: as_.to_string(),
                            ws,
                        },
                    );
                }
            }
            m.exports(r);
        }
        m
    }

    /// Go's `importTargets(im, m.corpus, nil, nil, nil)`.
    fn targets(&self, im: &Imp) -> Vec<String> {
        import_targets(
            im,
            self.corpus,
            &Default::default(),
            &Default::default(),
            &mut Default::default(),
        )
    }

    /// D-240: the file `im` names, and whether only its workspace names it.
    fn target(&self, im: &Imp) -> Option<(String, bool)> {
        if let Some(t) = self.targets(im).into_iter().next() {
            return Some((t, false));
        }
        let t = workspace_target(im, self.corpus);
        (!t.is_empty()).then_some((t, true))
    }

    /// Go `m.local[[2]string{file, name}]`: nil when there is none.
    fn local_of(&self, file: &str, name: &str) -> &'a [Text] {
        ids2(self.local, file, name)
    }

    fn re_export(&mut self, file: &str, re: JsRe) {
        let of_file = self.reex.entry(file.to_string()).or_default();
        of_file.entry(re.as_.clone()).or_default().push(re);
    }

    /// Go `exports`: finds the names `export { x as y }` of `r` takes from its imports and files
    /// them as re-exports of the imported module.
    fn exports(&mut self, r: &Result) {
        for e in &r.exports {
            let (local, as_) = e.split_once(" as ").unwrap_or((e, ""));
            let as_ = if as_.is_empty() { local } else { as_ };
            let mut imported = false;
            for im in &r.imps {
                for n in &im.names {
                    let (name, l) = n.split_once(" as ").unwrap_or((n, ""));
                    let l = if l.is_empty() { name } else { l };
                    if im.export || l != local || name == "*" {
                        continue;
                    }
                    imported = true;
                    let (target, ws) = self.target(im).unwrap_or_default();
                    let found = !target.is_empty();
                    self.re_export(
                        &r.file,
                        JsRe {
                            target,
                            name: name.to_string(),
                            as_: as_.to_string(),
                            ws,
                        },
                    );
                    if !found {
                        continue;
                    }
                    let mut ex = im.clone();
                    ex.export = true;
                    ex.names = Vec::new();
                    self.exp.entry(r.file.clone()).or_default().push(ex);
                }
            }
            // A name of the file itself hides `export *` too.
            if !imported {
                if local != as_ && !self.local_of(&r.file, local).is_empty() {
                    let of = self.renamed.entry(r.file.clone()).or_default();
                    of.entry(as_.to_string()).or_insert(local.to_string());
                }
                self.re_export(
                    &r.file,
                    JsRe {
                        as_: as_.to_string(),
                        ..JsRe::default()
                    },
                );
            }
        }
    }

    /// Go `def`: the top-level definition of `name` that `file` exports: its own, else one a
    /// chain of re-exports leads to. "default" is the file's own default export. D-240: `ws`
    /// also follows the re-exports of workspace packages.
    pub(crate) fn def(&mut self, file: &str, name: &str, ws: bool) -> String {
        self.look(file, name, ws)
            .filter(|id| !id.starts_with('*'))
            .unwrap_or_default()
    }

    /// [`find`](Self::find) with the memo.
    fn look(&mut self, file: &str, name: &str, ws: bool) -> Option<String> {
        let mut memo = std::mem::take(&mut self.memo);
        let id = self.look_in(&mut memo, file, name, ws);
        self.memo = memo;
        id
    }

    fn look_in(&self, memo: &mut Memo, file: &str, name: &str, ws: bool) -> Option<String> {
        let key = ([file.to_string(), name.to_string()], ws);
        if let Some((id, _)) = memo.get(&key) {
            return id.clone();
        }
        let id = self.find(memo, file, name, ws, &mut HashSet::default(), &mut false);
        memo.entry(key).or_insert((id, false)).0.clone()
    }

    /// Go `find`: `def` without the memo of whole searches. `seen` stops a cycle of `export *`
    /// barrels; `cut` tells that it did, so that what was found on the way is not for the memo.
    /// `None` is a name that an explicit export takes from no corpus file, or from a workspace
    /// package without `ws`. A module with no node is its key in `spaces`.
    fn find<'s>(
        &'s self,
        memo: &mut Memo,
        mut file: &'s str,
        mut name: &'s str,
        ws: bool,
        seen: &mut HashSet<([String; 2], bool)>,
        cut: &mut bool,
    ) -> Option<String> {
        // The names of a chain of re-exports: one answer for all.
        let mut chain = Vec::new();
        let mut cut_here = false;
        let id = 'chain: loop {
            let key = ([file.to_string(), name.to_string()], ws);
            if let Some((id, true)) = memo.get(&key) {
                break id.clone();
            }
            if !seen.insert(key.clone()) {
                cut_here = true;
                break Some(String::new());
            }
            chain.push(key);
            let own = if name == "default" {
                self.defaults.get(file).cloned().unwrap_or_default()
            } else {
                let renamed = self.renamed.get(file).and_then(|m| m.get(name));
                renamed.map_or(name, String::as_str).to_string()
            };
            let ids = type_defs(self.local_of(file, &own), &own, self.id_file);
            if !own.is_empty() && !ids.is_empty() {
                break Some(ids[0].to_string());
            }
            let of = |as_: &str| {
                let all = self.reex.get(file).and_then(|m| m.get(as_));
                all.map_or(&[][..], Vec::as_slice)
            };
            // An explicit export of the name hides every `export *` (ES).
            let named = of(name);
            // D-240: with the workspaces, a name that no `export {..} from` a package takes is first
            // what it is without them.
            if ws && !named.iter().any(|re| re.ws) {
                let id = self.find(memo, file, name, false, seen, &mut cut_here);
                if id.as_ref().is_some_and(|id| !id.is_empty()) {
                    break id;
                }
            }
            let (from, stars) = match named {
                [] if name == "default" => (&[][..], true),
                [] => (of(""), true),
                _ => (named, false),
            };
            for (i, re) in from.iter().enumerate() {
                if re.target.is_empty() || (re.ws && !ws) {
                    if !stars {
                        break 'chain None;
                    }
                    continue;
                }
                let from_name = if stars { name } else { re.name.as_str() };
                if from_name == "*" {
                    break 'chain Some(format!("*{}", re.target));
                }
                if i + 1 == from.len() {
                    (file, name) = (&re.target, from_name);
                    continue 'chain;
                }
                let id = self.find(memo, &re.target, from_name, ws, seen, &mut cut_here);
                if id.as_ref().is_none_or(|id| !id.is_empty()) {
                    break 'chain id;
                }
            }
            break Some(String::new());
        };
        if !cut_here {
            memo.extend(chain.into_iter().map(|key| (key, (id.clone(), true))));
        }
        *cut |= cut_here;
        id
    }

    /// Go `each`: calls `f` for every name an import or re-export of `r` binds to a definition:
    /// the import (or re-export), the local name, the definition id and the target file. A
    /// re-export of a whole module has no name, so `f` gets an empty id and the target file.
    /// D-240: without `ws`, the workspace packages name no file.
    pub(crate) fn each(
        &mut self,
        r: &Result,
        ws: bool,
        f: &mut impl FnMut(&Imp, &str, &str, &str),
    ) {
        let mut memo = std::mem::take(&mut self.memo);
        self.each_in(&mut memo, r, ws, f);
        self.memo = memo;
    }

    fn each_in(
        &self,
        memo: &mut Memo,
        r: &Result,
        ws: bool,
        f: &mut impl FnMut(&Imp, &str, &str, &str),
    ) {
        for im in &r.imps {
            if !im.export && im.names.is_empty() {
                continue;
            }
            let Some((t, by_ws)) = self.target(im) else {
                continue;
            };
            if by_ws && !ws {
                continue;
            }
            if im.export {
                f(im, "", "", &t);
            }
            for n in &im.names {
                let (name, local) = n.split_once(" as ").unwrap_or((n, ""));
                let local = if local.is_empty() { name } else { local };
                if name == "*" || (im.export && name == "default") {
                    continue;
                }
                let id = self
                    .look_in(memo, &t, name, ws)
                    .filter(|id| !id.starts_with('*'))
                    .unwrap_or_default();
                if !id.is_empty() {
                    f(im, local, &id, &t);
                }
            }
        }
    }

    /// Go `edges`: the imports and re_exports edges of the JS/TS files and `.js.liquid` assets. `of` is the `fileMemo`
    /// of Go's `fc`: the `File` of a path.
    pub(crate) fn edges(&mut self, of: &mut impl FnMut(&str) -> File) -> Vec<Edge> {
        let mut out = Vec::new();
        let results = self.results;
        let fids = FileIds::new(results);
        for r in results {
            if !js_imports(&r.file) {
                continue;
            }
            self.each(r, true, &mut |im, _, id, file| {
                let mut e = Edge {
                    source: (&im.file_id).into(),
                    target: id.into(),
                    relation: Relation::IMPORTS,
                    confidence: Confidence::EXTRACTED,
                    source_file: of(&im.file),
                    source_location: im.loc,
                    ..Edge::default()
                };
                if im.export && id.is_empty() {
                    e.target = fids.of(file).into();
                    e.relation = Relation::RE_EXPORTS;
                    // upstream: `export` to a file, `re-export` to a name (`link_context`)
                    e.context = "export";
                } else if im.export {
                    e.relation = Relation::RE_EXPORTS;
                }
                out.push(e);
            });
            // #637: the names a `require` in a function takes.
            for im in r.imps.iter().filter(|im| !im.binds.is_empty()) {
                let Some((t, _)) = self.target(im) else {
                    continue;
                };
                for name in &im.binds {
                    let target = self.def(&t, name, true);
                    if target.is_empty() {
                        continue;
                    }
                    out.push(Edge {
                        source: (&im.file_id).into(),
                        target: target.into(),
                        relation: Relation::IMPORTS,
                        confidence: Confidence::EXTRACTED,
                        source_file: of(&im.file),
                        source_location: im.loc,
                        ..Edge::default()
                    });
                }
            }
            for im in self.exp.get(&r.file).map_or(&[][..], Vec::as_slice) {
                out.push(Edge {
                    source: (&im.file_id).into(),
                    target: fids.of(&self.target(im).unwrap_or_default().0).into(),
                    relation: Relation::RE_EXPORTS,
                    confidence: Confidence::EXTRACTED,
                    source_file: of(&im.file),
                    source_location: im.loc,
                    context: "export",
                    ..Edge::default()
                });
            }
        }
        out
    }

    /// graphify-rs-0gc.41: maps each local name a default import of `r` binds to the methods of
    /// the anonymous default object literal it imports.
    pub(crate) fn default_objs(&mut self, r: &Result) -> HashMap<String, HashMap<String, String>> {
        let mut out = HashMap::default();
        for im in r.imps.iter().filter(|im| !im.export) {
            let Some(local) = im.names.iter().find_map(|n| n.strip_prefix("default as ")) else {
                continue;
            };
            let t = self.target(im);
            if let Some(m) = t.and_then(|(f, _)| self.default_objs.get(&f)) {
                out.insert(local.to_string(), m.clone());
            }
        }
        out
    }

    /// graphify-rs-0gc.2: maps each local name `r` binds to a whole module (`import * as ns`,
    /// `const m = require('./m')`) to the file it names. #863: also `import { ns }` of an
    /// `export * as ns from './m'`.
    pub(crate) fn modules(&mut self, r: &Result, ws: bool) -> HashMap<String, String> {
        let mut out = HashMap::default();
        for im in r.imps.iter().filter(|im| !im.export) {
            if self.spaces.is_empty() && !im.names.iter().any(|n| n.starts_with("* as ")) {
                continue;
            }
            let Some((f, _)) = self.target(im).filter(|(_, by_ws)| ws || !by_ws) else {
                continue;
            };
            for n in &im.names {
                let (name, local) = n.split_once(" as ").unwrap_or((n, n));
                let file = if name == "*" {
                    Some(f.clone())
                } else {
                    let id = self.look(&f, name, ws).unwrap_or_default();
                    let space = self.spaces.get(&id).filter(|(_, by_ws)| ws || !by_ws);
                    space.map(|(t, _)| t.clone())
                };
                if let Some(file) = file {
                    out.insert(local.to_string(), file);
                }
            }
        }
        out
    }

    /// #863: the names `r` binds by an import that leads to no file of the corpus, at once or by
    /// a barrel's explicit re-export.
    pub(crate) fn outside(&mut self, r: &Result) -> HashSet<String> {
        let mut out = HashSet::default();
        for im in r.imps.iter().filter(|im| !im.export) {
            let target = self.target(im).map(|(t, _)| t);
            for n in &im.names {
                let (name, local) = n.split_once(" as ").unwrap_or((n, n));
                let found = (target.as_ref())
                    .is_some_and(|t| name == "*" || self.look(t, name, true).is_some());
                if !found {
                    out.insert(local.to_string());
                }
            }
        }
        out
    }

    /// #569: the file of the relative `require(spec)` in `r`.
    pub(crate) fn required(&self, r: &Result, spec: &str) -> Option<String> {
        let im = r.imps.iter().find(|im| !im.export && im.spec == spec)?;
        self.target(im).filter(|(_, ws)| !ws).map(|(f, _)| f)
    }

    /// #925: the file of the module `spec` that `r` takes a value from.
    pub(crate) fn file_of(&self, r: &Result, spec: &str) -> Option<String> {
        let im = Imp {
            file: r.file.clone(),
            spec: spec.to_string(),
            rel: spec.starts_with('.'),
            ..Imp::default()
        };
        self.target(&im).map(|(f, _)| f)
    }

    /// graphify-rs-0gc.2: whether `id` is a value def (a const) of a JS/TS file.
    pub(crate) fn is_value(&self, id: &str) -> bool {
        self.values.contains(id)
    }

    /// graphify-rs-0gc.2: [`def`](Self::def) for a call: "" when the definition is a value (a
    /// const), which no call binds. A class stays callable.
    pub(crate) fn callable(&mut self, file: &str, name: &str) -> String {
        let id = self.def(file, name, true);
        if self.values.contains(&id) {
            return String::new();
        }
        id
    }

    /// Go `bound`: maps the local names `r`'s named imports bind to their definitions.
    pub(crate) fn bound(&mut self, r: &Result) -> HashMap<String, String> {
        let mut out = HashMap::default();
        self.each(r, false, &mut |im, local, id, _| {
            if !im.export && !id.is_empty() {
                out.insert(local.to_string(), id.to_string());
            }
        });
        out
    }

    /// Go `aliases`: maps (file, local name) to the definition of every name a file imports: a
    /// barrel can export it under a name no definition has. And D-240: what only a workspace
    /// package binds, beside it. The files are read side by side.
    pub(crate) fn names(&mut self, workers: usize) -> (HashMap<[String; 2], String>, WsNames) {
        let m = &*self;
        let runs = runs(m.results, workers, |r| r.imps.len());
        let parts = side_by_side(&runs, |run| {
            let mut memo = Memo::default();
            let mut aliases: HashMap<[String; 2], String> = HashMap::default();
            let mut names = WsNames::default();
            for r in run.iter().filter(|r| js_like(&r.file)) {
                m.each_in(&mut memo, r, false, &mut |im, local, id, _| {
                    if !im.export && !id.is_empty() {
                        aliases.insert([r.file.clone(), local.to_string()], id.to_string());
                    }
                });
                m.each_in(&mut memo, r, true, &mut |im, local, id, _| {
                    let had = aliases.get(&[r.file.clone(), local.to_string()]);
                    if !im.export && !id.is_empty() && had.is_none_or(|h| h != id) {
                        let of_file = names.entry(r.file.clone()).or_default();
                        of_file.insert(local.to_string(), (id.to_string(), im.type_only));
                    }
                });
            }
            (aliases, names, memo)
        });
        let (mut aliases, mut names) = (HashMap::default(), WsNames::default());
        for (a, n, memo) in parts {
            aliases.extend(a);
            for (file, of_file) in n {
                names.entry(file).or_default().extend(of_file);
            }
            self.memo.extend(memo);
        }
        (aliases, names)
    }

    /// Go `supertype`: the id a heritage clause in `r` names. Upstream binds a name declared in
    /// the file or imported by name, nothing else, and a function is no base. A type inside a
    /// namespace is no Def, so the file's nodes are read.
    pub(crate) fn supertype(
        &mut self,
        t: &TypeRef,
        r: &Result,
        bound: &HashMap<String, String>,
    ) -> String {
        let ids = type_defs(self.local_of(&t.file, &t.name), &t.name, self.id_file);
        let id = if !ids.is_empty() {
            ids[0].to_string()
        } else {
            let mut id = bound.get(t.name.as_str()).cloned().unwrap_or_default();
            if id.is_empty()
                && let Some(n) = r
                    .nodes
                    .iter()
                    .find(|n| n.label == t.name && n.id != t.from_id)
            {
                id = n.id.to_string();
            }
            id
        };
        if id.is_empty() || self.is_fn(&id) {
            return String::new();
        }
        id
    }

    /// #863: the base `name` of a heritage clause that qualifies it by the module `file`
    /// (`extends ns.Base`); a function is no base.
    pub(crate) fn qualified_base(&mut self, file: &str, name: &str) -> String {
        let id = self.def(file, name, true);
        if id.is_empty() || self.is_fn(&id) {
            return String::new();
        }
        id
    }

    /// Go `isFn`: reports whether the node of `id` is labelled as a function.
    fn is_fn(&mut self, id: &str) -> bool {
        let results = self.results;
        let by_file = self.by_file.get_or_insert_with(|| {
            results
                .iter()
                .enumerate()
                .map(|(i, r)| (r.file.clone(), i))
                .collect()
        });
        let file = text(self.id_file, id);
        let i = by_file.get(file).copied().unwrap_or(0);
        for n in &results[i].nodes {
            if n.id == id {
                return n.label.ends_with("()");
            }
        }
        false
    }
}
