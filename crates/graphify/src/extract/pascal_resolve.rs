//! D-193: what a Pascal file leaves to the corpus (`Result::pas`, see `pascal.rs`), and upstream
//! 0.9.126's cross-file passes for Pascal and Delphi: `_pascal_resolve_unit` and
//! `_pascal_resolve_class` (`extractors/resolution.py:5912-5988`, which scan the disk; here the
//! files of the corpus), `pascal_class_resolution.py` (a base class declared in a unit not named
//! after it), `pascal_resolution.py` (a call to a method of a base class in another file) and
//! `dfm_resolution.py` (a form's class and event handlers to the unit beside it).
//! `pascal_singleton_resolution.py` needs the `global_vars` and call qualifiers only the
//! `tree-sitter-pascal` path records, so it has nothing to do here.
//! Tests: `src/extract/tests/pascal.rs`.

use crate::fasthash::{HashMap, HashSet};
use std::borrow::Cow;

use gostd::path;
use gostd::strings::{to_lower as lower, trim_space};

use super::extract::Result;
use super::idsalt::FileIds;
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Node, Relation, file_of, line, loc_of};

/// `_pascal_resolve_unit`'s extensions, the later one winning a name.
const UNIT_EXTS: [&str; 5] = [".pas", ".pp", ".dpr", ".dpk", ".inc"];
/// `_pascal_resolve_class`'s.
const CLASS_EXTS: [&str; 4] = [".pas", ".pp", ".dpr", ".dpk"];

/// The files upstream's scans of the disk see.
struct Disk<'a> {
    files: &'a [String],
    /// Directory -> the names of its files.
    dirs: HashMap<String, Vec<&'a str>>,
    /// Project root -> unit name -> file.
    units: HashMap<String, HashMap<String, &'a str>>,
    /// Project root -> class file name -> file.
    stems: HashMap<String, HashMap<String, &'a str>>,
}

impl<'a> Disk<'a> {
    fn new(files: &'a [String]) -> Disk<'a> {
        let mut dirs: HashMap<String, Vec<&str>> = HashMap::default();
        for f in files {
            dirs.entry(path::dir(f)).or_default().push(f);
        }
        Disk {
            files,
            dirs,
            units: HashMap::default(),
            stems: HashMap::default(),
        }
    }

    /// `_pascal_project_root`: the highest ancestor directory (at most twelve levels up) with two
    /// `.pas` files or one `.dpr`; the file's own directory when there is none.
    fn root(&self, from: &str) -> String {
        let mut best = path::dir(from);
        let mut cur = best.clone();
        for _ in 0..12 {
            let n = |ext: &str| {
                self.dirs
                    .get(&cur)
                    .map_or(0, |v| v.iter().filter(|f| f.ends_with(ext)).count())
            };
            if n(".pas") >= 2 || n(".dpr") >= 1 {
                best = cur.clone();
            }
            if cur == "." || cur == "/" {
                break;
            }
            cur = path::dir(&cur);
        }
        best
    }

    /// The files under `root` with a suffix of `exts`, by lowercase name, a later extension
    /// replacing an earlier one.
    fn by_stem(&self, root: &str, exts: &[&str]) -> HashMap<String, &'a str> {
        let mut map = HashMap::default();
        for ext in exts {
            for f in self.files {
                let under = root == "." || f.strip_prefix(root).is_some_and(|r| r.starts_with('/'));
                if under && let Some(stem) = path::base(f).strip_suffix(ext) {
                    map.insert(lower(stem), f.as_str());
                }
            }
        }
        map
    }

    /// `_pascal_resolve_unit`: the file of the unit `name`, as seen from `from`.
    fn unit(&mut self, from: &str, name: &str) -> Option<&'a str> {
        let root = self.root(from);
        if !self.units.contains_key(&root) {
            let map = self.by_stem(&root, &UNIT_EXTS);
            self.units.insert(root.clone(), map);
        }
        self.units[&root].get(&lower(name)).copied()
    }

    /// `_pascal_resolve_class`: `TFooBar` and `IFooBar` live in `FooBar.pas`.
    fn class_file(&mut self, from: &str, class: &str) -> Option<&'a str> {
        let name = match class.chars().next() {
            Some('T' | 'I') => &class[1..],
            _ => class,
        };
        let root = self.root(from);
        if !self.stems.contains_key(&root) {
            let map = self.by_stem(&root, &CLASS_EXTS);
            self.stems.insert(root.clone(), map);
        }
        self.stems[&root].get(&lower(name)).copied()
    }
}

/// `_is_pascal` of `pascal_class_resolution.py`.
fn is_pascal(file: &str) -> bool {
    let f = lower(file);
    UNIT_EXTS.iter().any(|e| f.ends_with(e))
}

/// The suffixes `pascal_resolution.py` takes raw calls of: case sensitive, no `.lpr`.
fn is_raw_call_file(file: &str) -> bool {
    UNIT_EXTS.iter().any(|e| file.ends_with(e))
}

fn edge(src: &str, tgt: &str, relation: Relation, file: &str, loc: crate::model::Loc) -> Edge {
    Edge {
        source: src.into(),
        target: tgt.into(),
        relation,
        confidence: Confidence::EXTRACTED,
        source_file: file_of(file),
        source_location: loc,
        ..Edge::default()
    }
}

/// The nodes and edges the Pascal files leave to the corpus, given the nodes and edges of the
/// rest.
pub(crate) fn resolve_pascal(
    results: &[Cow<'_, Result>],
    files: &[String],
    nodes: &[Vec<Node>],
    edges: &[Vec<Edge>],
) -> (Vec<Node>, Vec<Edge>) {
    let is_form = |f: &str| {
        let f = lower(f);
        f.ends_with(".dfm") || f.ends_with(".lfm")
    };
    if !results
        .iter()
        .any(|r| !r.pas.is_empty() || is_form(&r.file))
    {
        return (Vec::new(), Vec::new());
    }
    let fids = FileIds::new(results);
    let mut disk = Disk::new(files);
    // Upstream names a file node by the path without its extension, so `X.pas` and `X.dfm` share
    // a node id until its disambiguation salts them apart, and an edge that names one of them
    // from another file (`uses X`, a base class declared in X) is left on the unsalted id.
    let stem_of = |f: &str| make_id(&[f.strip_suffix(path::ext(f)).unwrap_or(f)]);
    let mut stems: HashMap<String, Vec<&str>> = HashMap::default();
    for r in results.iter().filter(|r| !r.nodes.is_empty()) {
        stems.entry(stem_of(&r.file)).or_default().push(&r.file);
    }
    // A base class no file names by convention is a stub node, one per file when several files
    // inherit it (their ids are salted), else the bare id.
    let mut stub_files: HashMap<String, HashSet<&str>> = HashMap::default();
    for r in results {
        for l in r.pas.iter().filter(|l| l.starts_with("b\t")) {
            let name = l.rsplit('\t').next().unwrap_or_default();
            if disk.class_file(&r.file, name).is_none() {
                stub_files
                    .entry(make_id(&[name]))
                    .or_default()
                    .insert(&r.file);
            }
        }
    }
    // `_alias_index` (`build.py:1417`): an endpoint no node has is bound to the one node that
    // claims it as the old spelling of its id (the stem, or the parent directory and the stem).
    // Each file node claims its two, and so does a node whose id is not prefixed by the file's
    // (an unsalted stub). A claim by two nodes binds nothing.
    let mut alias: HashMap<String, Option<String>> = HashMap::default();
    for r in results.iter().filter(|r| !r.nodes.is_empty()) {
        let new_stem = stem_of(&r.file);
        let dir = path::dir(&r.file);
        let base = path::base(&r.file);
        let stem = base.strip_suffix(path::ext(&base)).unwrap_or(&base);
        let mut keys = Vec::new();
        if dir != "." && !path::base(&dir).is_empty() {
            keys.push(make_id(&[&format!("{}.{stem}", path::base(&dir))]));
        }
        keys.push(make_id(&[stem]));
        let stubbed = r.pas.iter().filter(|l| l.starts_with("b\t")).any(|l| {
            let name = l.rsplit('\t').next().unwrap_or_default();
            stub_files
                .get(&make_id(&[name]))
                .is_some_and(|f| f.len() == 1 && f.contains(r.file.as_str()))
        });
        for k in keys.into_iter().filter(|k| !k.is_empty() && *k != new_stem) {
            for owner in
                std::iter::once(r.file.clone()).chain(stubbed.then(|| format!("{}\0stub", r.file)))
            {
                match alias.entry(k.clone()) {
                    std::collections::hash_map::Entry::Vacant(v) => {
                        v.insert(Some(owner));
                    }
                    std::collections::hash_map::Entry::Occupied(mut o) => {
                        if o.get().as_deref() != Some(owner.as_str()) {
                            o.insert(None);
                        }
                    }
                }
            }
        }
    }
    // The node an import edge to `key` ends on, and the stub it makes when none.
    let attach = |key: String, new_nodes: &mut Vec<Node>, ids: &mut HashSet<String>| -> String {
        if let Some([f]) = stems.get(&key).map(Vec::as_slice) {
            return fids.of(f);
        }
        if let Some(Some(f)) = alias.get(&key)
            && !f.contains('\0')
        {
            return fids.of(f);
        }
        if ids.insert(key.clone()) {
            new_nodes.push(Node {
                id: (&key).into(),
                label: (&key).into(),
                file_type: "concept".into(),
                ..Node::default()
            });
        }
        key
    };
    let by_file: HashMap<&str, &Result> = results.iter().map(|r| (r.file.as_str(), &**r)).collect();
    let mut new_nodes: Vec<Node> = Vec::new();
    let mut new_edges: Vec<Edge> = Vec::new();
    let mut ids: HashSet<String> = nodes.iter().flatten().map(|n| n.id.to_string()).collect();
    let mut seen: HashSet<(String, String, Relation)> = HashSet::default();
    // The `inherits` edges to a stub, which the repair below may retarget.
    let mut stub_edges: Vec<usize> = Vec::new();
    // The files each file's `uses` reached by name alone (the nodes of the others do not exist
    // yet when upstream's resolvers run, the alias lookup being the last step of the build).
    let mut visible: HashMap<&str, HashSet<&str>> = HashMap::default();

    // What the extractor left: `uses` units and base classes.
    for r in results {
        for l in &r.pas {
            let p: Vec<&str> = l.splitn(4, '\t').collect();
            let [kind, from, n, name] = p[..] else {
                continue;
            };
            let at = line(n.parse().unwrap_or(0));
            match kind {
                "u" => {
                    let found = disk.unit(&r.file, name);
                    if let Some(f) = found
                        && stems.get(&stem_of(f)).is_some_and(|g| g.len() == 1)
                    {
                        visible.entry(r.file.as_str()).or_default().insert(f);
                    }
                    let key = found.map_or_else(|| make_id(&[name]), stem_of);
                    let tgt = attach(key, &mut new_nodes, &mut ids);
                    if seen.insert((from.to_string(), tgt.clone(), Relation::IMPORTS)) {
                        new_edges.push(edge(from, &tgt, Relation::IMPORTS, &r.file, at));
                    }
                }
                "b" => {
                    let (tgt, stub) = match disk.class_file(&r.file, name) {
                        // The class of that file, when it declares one; upstream's edge to a
                        // node nobody made is dropped.
                        Some(f) => {
                            let id = make_id(&[f, name]);
                            // Dropped too when a node of a file with the same stem has the id.
                            let want = make_id(&[name]);
                            let salted = stems.get(&stem_of(f)).is_some_and(|g| {
                                g.iter().filter(|&&o| o != f).any(|o| {
                                    by_file.get(o).is_some_and(|r| {
                                        r.nodes.iter().skip(1).any(|n| {
                                            make_id(&[n
                                                .label
                                                .strip_suffix("()")
                                                .unwrap_or(&n.label)])
                                                == want
                                        })
                                    })
                                })
                            });
                            if salted || !ids.contains(&id) {
                                continue;
                            }
                            (id, false)
                        }
                        None => {
                            let id = make_id(&[&r.file, "base", name]);
                            if ids.insert(id.clone()) {
                                new_nodes.push(Node {
                                    id: (&id).into(),
                                    label: name.into(),
                                    file_type: "code".into(),
                                    source_file: (&r.file).into(),
                                    source_location: at.to_string().into(),
                                    ..Node::default()
                                });
                            }
                            (id, true)
                        }
                    };
                    if seen.insert((from.to_string(), tgt.clone(), Relation::INHERITS)) {
                        if stub {
                            stub_edges.push(new_edges.len());
                        }
                        new_edges.push(edge(from, &tgt, Relation::INHERITS, &r.file, at));
                    }
                }
                _ => {}
            }
        }
    }

    // `resolve_pascal_base_classes`: a stub base class is retargeted onto the one class of that
    // name some Pascal file declares (declared: a `contains` edge reaches it), the one in a unit
    // the file `uses` when there are several.
    let retargets = {
        let all_nodes = || nodes.iter().flatten().chain(new_nodes.iter());
        let all_edges = || edges.iter().flatten().chain(new_edges.iter());
        let node_by_id: HashMap<&str, &Node> = all_nodes().map(|n| (n.id.as_str(), n)).collect();
        let declared: HashSet<&str> = all_edges()
            .filter(|e| e.relation == Relation::CONTAINS)
            .map(|e| e.target.as_str())
            .collect();
        let mut by_name: HashMap<String, Vec<&str>> = HashMap::default();
        for n in all_nodes() {
            if declared.contains(n.id.as_str())
                && is_pascal(&n.source_file)
                && !n.label.is_empty()
                && !n.label.ends_with("()")
            {
                by_name.entry(lower(&n.label)).or_default().push(&n.id);
            }
        }
        let mut pairs: HashSet<(&str, &str)> = all_edges()
            .filter(|e| e.relation == Relation::INHERITS)
            .map(|e| (e.source.as_str(), e.target.as_str()))
            .collect();
        let mut out: Vec<(usize, String)> = Vec::new();
        for &i in &stub_edges {
            let e = &new_edges[i];
            let (Some(stub), Some(src)) = (
                node_by_id.get(e.target.as_str()),
                node_by_id.get(e.source.as_str()),
            ) else {
                continue;
            };
            let Some(cands) = by_name.get(&lower(&stub.label)) else {
                continue;
            };
            let decl = if cands.len() == 1 {
                cands[0]
            } else {
                let seen = visible.get(src.source_file.as_str());
                let scoped: Vec<&&str> = cands
                    .iter()
                    .filter(|c| {
                        seen.is_some_and(|v| {
                            node_by_id
                                .get(**c)
                                .is_some_and(|n| v.contains(n.source_file.as_str()))
                        })
                    })
                    .collect();
                if scoped.len() != 1 {
                    continue;
                }
                scoped[0]
            };
            if decl == e.source || !pairs.insert((e.source.as_str(), decl)) {
                continue;
            }
            out.push((i, decl.to_string()));
        }
        out
    };
    for (i, t) in retargets {
        new_edges[i].target = t.into();
    }

    // `resolve_pascal_inherited_calls`: a call a file could not place binds to the method of the
    // nearest ancestor class that has exactly one of that name.
    let mut pairs: HashSet<(String, String)> = edges
        .iter()
        .flatten()
        .chain(new_edges.iter())
        .map(|e| (e.source.to_string(), e.target.to_string()))
        .collect();
    let mut calls: Vec<Edge> = Vec::new();
    {
        let all_nodes = || nodes.iter().flatten().chain(new_nodes.iter());
        let all_edges = || edges.iter().flatten().chain(new_edges.iter());
        let node_by_id: HashMap<&str, &Node> = all_nodes().map(|n| (n.id.as_str(), n)).collect();
        let mut bases: HashMap<&str, Vec<&str>> = HashMap::default();
        let mut owner_of: HashMap<&str, &str> = HashMap::default();
        let mut procs: HashMap<&str, HashMap<String, Vec<&str>>> = HashMap::default();
        for e in all_edges() {
            if e.relation == Relation::INHERITS {
                bases.entry(&e.source).or_default().push(&e.target);
            } else if e.relation == Relation::METHOD {
                owner_of.insert(&e.target, &e.source);
                let Some(m) = node_by_id.get(e.target.as_str()) else {
                    continue;
                };
                let name = lower(m.label.strip_suffix("()").unwrap_or(&m.label));
                let bucket = procs.entry(&e.source).or_default().entry(name).or_default();
                if !bucket.contains(&e.target.as_str()) {
                    bucket.push(&e.target);
                }
            }
        }
        // The last class with a call, and the methods of its nearest ancestor that has the name.
        let mut inherited: Option<(&str, HashMap<&str, &Vec<&str>>)> = None;
        for r in results.iter().filter(|r| is_raw_call_file(&r.file)) {
            for l in &r.pas {
                let p: Vec<&str> = l.splitn(4, '\t').collect();
                let [kind, caller, n, callee] = p[..] else {
                    continue;
                };
                if kind != "c" {
                    continue;
                }
                let Some(&owner) = owner_of.get(caller) else {
                    continue;
                };
                // The calls of one class come together.
                if inherited.as_ref().is_none_or(|(o, _)| *o != owner) {
                    let mut methods: HashMap<&str, &Vec<&str>> = HashMap::default();
                    let mut seen_bases: HashSet<&str> = HashSet::default();
                    let mut queue: std::collections::VecDeque<&str> =
                        bases.get(owner).into_iter().flatten().copied().collect();
                    while let Some(base) = queue.pop_front() {
                        if !seen_bases.insert(base) {
                            continue;
                        }
                        for (name, c) in procs.get(base).into_iter().flatten() {
                            methods.entry(name).or_insert(c);
                        }
                        queue.extend(bases.get(base).into_iter().flatten().copied());
                    }
                    inherited = Some((owner, methods));
                }
                let target = (inherited.as_ref())
                    .and_then(|(_, methods)| methods.get(callee))
                    .filter(|c| c.len() == 1)
                    .map(|c| c[0]);
                let Some(target) = target.filter(|&t| t != caller) else {
                    continue;
                };
                if pairs.insert((caller.to_string(), target.to_string())) {
                    calls.push(edge(
                        caller,
                        target,
                        Relation::CALLS,
                        &r.file,
                        line(n.parse().unwrap_or(0)),
                    ));
                }
            }
        }
    }
    new_edges.extend(calls);

    // `resolve_dfm_handlers`: a form's class and its event handlers to the class and the
    // methods of the unit beside it, when each is the only one of its name.
    let mut forms: Vec<Edge> = Vec::new();
    {
        let all_nodes = || nodes.iter().flatten().chain(new_nodes.iter());
        let all_edges = || edges.iter().flatten().chain(new_edges.iter());
        let node_by_id: HashMap<&str, &Node> = all_nodes().map(|n| (n.id.as_str(), n)).collect();
        let mut by_file: HashMap<&str, Vec<&Node>> = HashMap::default();
        for n in all_nodes().filter(|n| !n.source_file.is_empty()) {
            by_file.entry(&n.source_file).or_default().push(n);
        }
        let mut methods_of: HashMap<&str, HashMap<String, Vec<&str>>> = HashMap::default();
        for e in all_edges().filter(|e| e.relation == Relation::METHOD) {
            let Some(m) = node_by_id.get(e.target.as_str()) else {
                continue;
            };
            let name = lower(trim_space(m.label.strip_suffix("()").unwrap_or(&m.label)));
            let bucket = methods_of
                .entry(&e.source)
                .or_default()
                .entry(name)
                .or_default();
            if !bucket.contains(&e.target.as_str()) {
                bucket.push(&e.target);
            }
        }
        let mut done: HashSet<&str> = HashSet::default();
        for r in results.iter().filter(|r| is_form(&r.file)) {
            let form_file = r.file.as_str();
            let Some(form_nodes) = by_file.get(form_file) else {
                continue;
            };
            if !done.insert(form_file) {
                continue;
            }
            let base = &form_file[..form_file.len() - 4];
            let mut unit_classes: HashMap<String, Vec<&str>> = HashMap::default();
            for ext in [".pas", ".pp"] {
                for n in by_file
                    .get(format!("{base}{ext}").as_str())
                    .into_iter()
                    .flatten()
                {
                    if methods_of.contains_key(n.id.as_str()) {
                        unit_classes
                            .entry(lower(trim_space(&n.label)))
                            .or_default()
                            .push(&n.id);
                    }
                }
            }
            let mut emit = |src: &str, tgt: &str, n: &Node, context: &'static str| {
                if src != tgt && pairs.insert((src.to_string(), tgt.to_string())) {
                    forms.push(Edge {
                        confidence: Confidence::INFERRED,
                        confidence_score: 0.85,
                        context,
                        ..edge(
                            src,
                            tgt,
                            Relation::REFERENCES,
                            form_file,
                            loc_of(&n.source_location),
                        )
                    });
                }
            };
            let mut matched: Vec<&str> = Vec::new();
            for n in form_nodes.iter().filter(|n| !n.label.ends_with("()")) {
                let Some(c) = unit_classes.get(&lower(trim_space(&n.label))) else {
                    continue;
                };
                if c.len() == 1 {
                    matched.push(c[0]);
                    emit(&n.id, c[0], n, "form class");
                }
            }
            if matched.is_empty() {
                continue;
            }
            for n in form_nodes.iter().filter(|n| n.label.ends_with("()")) {
                let name = lower(trim_space(n.label.strip_suffix("()").unwrap_or(&n.label)));
                let mut targets: Vec<&str> = Vec::new();
                for c in &matched {
                    for m in methods_of
                        .get(c)
                        .and_then(|m| m.get(&name))
                        .into_iter()
                        .flatten()
                    {
                        if !targets.contains(m) {
                            targets.push(m);
                        }
                    }
                }
                if let [t] = targets[..] {
                    emit(&n.id, t, n, "event impl");
                }
            }
        }
    }
    new_edges.extend(forms);
    (new_nodes, new_edges)
}
