//! D-041 (B50): a symbol whose id is another file's file id or markdown heading id takes a
//! salted id, so `a.js`'s class `Js` and the file `a_js.js` (both `a_js_js`) stay two nodes.
//! Tests: `src/extract/tests/idsalt.rs`.

use crate::fasthash::{HashMap, HashSet};
use std::borrow::Cow;
use std::cell::Cell;
use std::collections::BTreeSet;

use gostd::strings::to_lower;
use gostd::unicode::{is_letter, is_number};

use super::extract::{Result, is_kotlin};
use super::resolve::stub_id;
use crate::idutil::{make_id, salt_id};
use crate::langfamily;
use crate::model::{Edge, Node, Relation, Text};

/// `results` with each colliding symbol renamed, or `None` when nothing collides. Only a file
/// with a renamed id is copied (#764). A code file node keeps its id.
pub(crate) fn salt_file_collisions<'a>(
    results: &[Cow<'a, Result>],
) -> Option<Vec<Cow<'a, Result>>> {
    let mut owner: HashMap<&str, usize> = HashMap::default();
    for (i, r) in results.iter().enumerate() {
        // The first node is the file's own; a hand-made result with no file has none.
        if let Some(n) = r.nodes.first().filter(|_| !r.file.is_empty()) {
            owner.entry(&n.id).or_insert(i);
        }
        for n in r.nodes.iter().filter(|n| n.is_heading()) {
            owner.entry(&n.id).or_insert(i);
        }
    }
    let mut renames: Vec<(usize, &str, String)> = Vec::new();
    for (i, r) in results.iter().enumerate() {
        for n in r.nodes.iter().skip(1) {
            if n.file_type == "code"
                && n.source_file == r.file
                && owner.get(n.id.as_str()).is_some_and(|&o| o != i)
            {
                renames.push((i, &n.id, salt_id(&n.id, &r.file)));
            }
        }
    }
    // D-266, D-390, D-391: so does a Ruby constant or `attr_*`, or a Java or C# field, whose id a
    // node of another file holds (`X` of `a-b.rb` and `class X` of `a_b.rb`; the XAML property of
    // an `[ObservableProperty]` field), or the stub another file's type reference may make: it
    // never takes the place of that node.
    let mut late: HashMap<&str, Vec<usize>> = HashMap::default();
    for (i, r) in results.iter().enumerate() {
        if matches!(langfamily::of(&r.file), "ruby" | "jvm" | "dotnet") {
            for id in &r.rust_only {
                late.entry(id).or_default().push(i);
            }
        }
    }
    if !late.is_empty() {
        let mut taken: HashSet<(usize, &str)> = HashSet::default();
        let keys: BTreeSet<&str> = late.keys().copied().collect();
        // The last file of a stub, and whether no key starts as its ids do.
        let mut last: (&str, bool) = ("", false);
        for (j, r) in results.iter().enumerate() {
            let nodes = r.nodes.iter().map(|n| Cow::from(n.id.as_str()));
            let stubs = r.type_refs.iter().filter(|t| {
                // A bare or `std` stub id is not built from its file (`stub_id`).
                if !t.stub || t.bare || t.qual == "std" || !t.name.is_ascii() {
                    return t.stub;
                }
                if last.0 != t.file {
                    let p = make_id(&[&t.file]);
                    let next = keys.range(p.as_str()..).next();
                    let none = next.is_none_or(|k| !k.starts_with(&p));
                    last = (&t.file, t.file.is_ascii() && !p.is_empty() && none);
                }
                !last.1
            });
            for id in nodes.chain(stubs.map(|t| stub_id(t).into())) {
                let Some((&id, files)) = late.get_key_value(id.as_ref()) else {
                    continue;
                };
                for &i in files {
                    if i != j && taken.insert((i, id)) {
                        renames.push((i, id, salt_id(id, &results[i].file)));
                    }
                }
            }
        }
    }
    // D-196: a markdown node (a page or a heading) whose id another markdown file already holds
    // (`_OUTPUT.md` and `output.md` are both `docs_cmdline_opts_output`; the heading `DEFAULT` of
    // `CURLOPT_SSLENGINE.md` and the page `CURLOPT_SSLENGINE_DEFAULT.md`) takes a salted id. A
    // markdown result carries no `file`, so a node's own source file salts it.
    // A `.skill` page too (#791); it is no link target, so `is_markdown` leaves it out.
    // The nodes of a file are together: the answer for the last one is kept.
    let last = Cell::new((Text::default(), false));
    let markdown = |n: &&Node| {
        let (file, yes) = last.get();
        if file == n.source_file {
            return yes;
        }
        let yes = super::resolve::is_markdown(&n.source_file)
            || langfamily::has_ext(&n.source_file, ".skill");
        last.set((n.source_file, yes));
        yes
    };
    // #810: nor may it take a code file node's id (`x.md` and a script `x`; the heading `py` of
    // `x.md` and `x.py`). The code file keeps it. A symbol that meets a heading moved above.
    let code_files: HashSet<&str> = results
        .iter()
        .filter_map(|r| r.nodes.first())
        .filter(|n| !markdown(n))
        .map(|n| n.id.as_str())
        .collect();
    // A page may not take a symbol's id either (`run()` of a script `deploy` and `deploy-run.md`):
    // no heading meets the symbol, so D-041 left it, and the page moves.
    let pages: HashSet<&str> = results
        .iter()
        .filter_map(|r| r.nodes.first())
        .filter(markdown)
        .map(|n| n.id.as_str())
        .collect();
    let symbols: HashSet<&str> = results
        .iter()
        .filter(|_| !pages.is_empty())
        .flat_map(|r| &r.nodes)
        .filter(|n| n.file_type == "code" && !markdown(n) && pages.contains(n.id.as_str()))
        .map(|n| n.id.as_str())
        .collect();
    // D-482: a Dart concept node (`cartprovider`, `route_home`) has no file prefix in its id, so
    // neither a page nor a heading may take it.
    let concepts: HashSet<&str> = results
        .iter()
        .filter(|r| langfamily::lang_ext(&r.file).eq_ignore_ascii_case(".dart"))
        .flat_map(|r| &r.nodes)
        .filter(|n| n.file_type == "concept")
        .map(|n| n.id.as_str())
        .collect();
    let mut md_owner: HashMap<&str, usize> = HashMap::default();
    for (i, r) in results.iter().enumerate() {
        for n in r.nodes.iter().filter(markdown) {
            let id = n.id.as_str();
            if md_owner.entry(id).or_insert(i) != &i
                || code_files.contains(id)
                || concepts.contains(id)
                || (!n.is_heading() && symbols.contains(id))
            {
                renames.push((i, &n.id, salt_id(&n.id, &n.source_file)));
            }
        }
    }
    // #535, #707: files whose paths fold to one id (`grpc/grpc.h` and `grpc++/grpc++.h`,
    // `pkg/__main__.py` and `pkg/main.py`) each take a salted file id, as upstream; resolve
    // reads it back through [`FileIds`].
    let mut files: HashMap<&str, Vec<usize>> = HashMap::default();
    for (i, r) in results.iter().enumerate() {
        if let Some(n) = r.nodes.first()
            && n.id == make_id(&[path_of(r)])
        {
            files.entry(&n.id).or_default().push(i);
        }
    }
    // The path of each file that moves, to its new id; and each (path, old id) that does.
    let mut moved: HashMap<&str, String> = HashMap::default();
    let mut gone: HashMap<(&str, &str), String> = HashMap::default();
    let file = |i: usize| path_of(&results[i]);
    for (id, same) in files {
        if same.iter().any(|&i| file(i) != file(same[0])) {
            for &i in &same {
                let new = salt_id(id, file(i));
                renames.push((i, id, new.clone()));
                gone.insert((file(i), id), new.clone());
                moved.insert(file(i), new);
            }
            // #650: a C-family symbol id is built from the file id, so one name in two of these
            // files is one id too. An id that does not start with the file id is shared on
            // purpose. Fortran (`x.f90` and `x.F90`) and Common Lisp too. Other languages keep one
            // symbol node (D-041): their references recompute the plain id.
            let first = file(same[0]);
            if !matches!(langfamily::of(first), "native" | "commonlisp")
                && !super::fortran::is_fortran(first)
            {
                continue;
            }
            let prefix = format!("{id}_");
            let mut holders: HashMap<&str, Vec<usize>> = HashMap::default();
            for &i in &same {
                for n in &results[i].nodes {
                    if n.id.starts_with(&prefix) && *n.source_file == *file(i) {
                        holders.entry(&n.id).or_default().push(i);
                    }
                }
            }
            for (sym, held) in holders {
                if held.iter().any(|&i| file(i) != file(held[0])) {
                    for i in held {
                        let new = salt_id(sym, file(i));
                        gone.insert((file(i), sym), new.clone());
                        renames.push((i, sym, new));
                    }
                }
            }
        }
    }
    // Robot keyword names and library stubs are bare ids. One that two files hold is split by
    // path, as upstream `_disambiguate_colliding_node_ids`: a call from a third file is ambiguous
    // and its edge dangles. A page that meets one moved above. A keyword that alone holds an id
    // moved above when another file's id took it: calls from the other Robot files follow it.
    let robot = |r: &Result| {
        let ext = gostd::strings::to_lower(langfamily::lang_ext(&r.file));
        matches!(ext.as_str(), ".robot" | ".resource")
    };
    // id -> the first result that holds it, and whether another file does
    let mut bare: HashMap<&str, (usize, bool)> = HashMap::default();
    for (i, r) in results.iter().enumerate().filter(|(_, r)| robot(r)) {
        for n in r.nodes.iter().skip(1) {
            let held = bare.entry(&n.id).or_insert((i, false));
            held.1 |= results[held.0].file != r.file;
        }
    }
    // One map and one pass per file: `rename` once per id is quadratic in a large resource file.
    let split: Vec<(usize, HashMap<&str, String>)> = results
        .iter()
        .enumerate()
        .filter(|(_, r)| robot(r))
        .filter_map(|(i, r)| {
            let calls = r.edges.iter().filter(|e| e.relation == Relation::CALLS);
            let map: HashMap<&str, String> = (r.nodes.iter().skip(1).map(|n| &n.id))
                .chain(calls.map(|e| &e.target))
                .filter_map(|id| {
                    let &(holder, many) = bare.get(id.as_str())?;
                    let by = if many {
                        &r.file
                    } else if owner.get(id.as_str()).is_some_and(|&o| o != holder) {
                        &results[holder].file
                    } else {
                        return None;
                    };
                    Some((id.as_str(), salt_id(id, by)))
                })
                .collect();
            (!map.is_empty()).then_some((i, map))
        })
        .collect();
    // #707: a result may hold another file's node, under that file's id and path: a project
    // that a solution names, the code-behind of a XAML view. A project id salted for a path
    // that no file node took goes back to the plain one, so no second node is made.
    let own: HashSet<&str> = (results.iter())
        .filter_map(|r| Some(&*r.nodes.first()?.id))
        .collect();
    for (i, r) in results.iter().enumerate() {
        for n in &r.nodes {
            let sf = &*n.source_file;
            if *sf == *path_of(r) {
                continue;
            }
            if let Some(new) = gone.get(&(sf, &*n.id)) {
                renames.push((i, &n.id, new.clone()));
            } else if !moved.contains_key(sf)
                && !own.contains(&*n.id)
                && *n.id == *salt_id(&make_id(&[sf]), sf)
            {
                renames.push((i, &n.id, make_id(&[sf])));
            }
        }
    }
    if renames.is_empty() && split.is_empty() {
        return None;
    }
    let mut out = results.to_vec();
    for (i, old, new) in renames {
        rename(out[i].to_mut(), old, &new);
    }
    // A Robot result holds ids in its nodes and edges only.
    for (i, map) in split {
        let fix = |s: &mut Text| {
            if let Some(new) = map.get(s.as_str()) {
                *s = Text::from(new.as_str());
            }
        };
        let r = out[i].to_mut();
        r.nodes.iter_mut().for_each(|n| fix(&mut n.id));
        for e in &mut r.edges {
            fix(&mut e.source);
            fix(&mut e.target);
        }
    }
    // #707: an edge the extractor wrote to a path it names (a script call, a `run:` step)
    // follows that file. The id of a path that does not move is not the rename's to change: a
    // script's own id may be the same one.
    for (i, r) in results.iter().enumerate() {
        for p in &r.path_refs {
            let Some((at, path)) = p.split_once('\t') else {
                continue;
            };
            let Ok(at) = at.parse::<usize>() else {
                continue;
            };
            let Some(e) = r.edges.get(at) else {
                continue;
            };
            let to = moved.get(path).map_or(e.target, Text::from);
            if out[i].edges[at].target != to {
                out[i].to_mut().edges[at].target = to;
            }
        }
    }
    Some(out)
}

/// The path of a result's file. Terraform, YAML, JSON and MCP results carry no `file`: the
/// first node, the file's own, has it.
pub(super) fn path_of(r: &Result) -> &str {
    match r.nodes.first() {
        Some(n) if r.file.is_empty() => &n.source_file,
        _ => &r.file,
    }
}

/// #707: the id of the file at a path: the one [`salt_file_collisions`] gave it, else its plain
/// id.
pub(crate) struct FileIds<'a>(HashMap<&'a str, &'a str>);

impl<'a> FileIds<'a> {
    pub(crate) fn new(results: &'a [Cow<'_, Result>]) -> Self {
        let salted = results.iter().filter_map(|r| {
            let id: &str = &r.nodes.first()?.id;
            let f = path_of(r);
            // A salted id ends in `_` and 12 hex digits: no hash for one that does not.
            let salted = id.len() >= 13 && id.as_bytes()[id.len() - 13] == b'_';
            (salted && id == salt_id(&make_id(&[f]), f)).then_some((f, id))
        });
        FileIds(salted.collect())
    }

    pub(crate) fn of(&self, path: &str) -> String {
        let salted = self.0.get(path).map(|id| (*id).to_string());
        salted.unwrap_or_else(|| make_id(&[path]))
    }
}

/// #349, D-233: the halves of a C# `partial` type, one node per file, made one node: the first by
/// (file, location, id), as upstream `_merge_csharp_partial_class_nodes`. Halves meet by namespace
/// and name with arity. Each file keeps its `contains` edge, now to the merged node. `None` when
/// nothing merges.
/// ponytail: no assembly split (upstream keeps halves under different `.csproj` dirs apart).
pub(crate) fn merge_cs_partials<'a>(results: &[Cow<'a, Result>]) -> Option<Vec<Cow<'a, Result>>> {
    // (file, location, id, result index) of a half
    type Half<'a> = (&'a str, &'a str, &'a str, usize);
    // (namespace, name`arity) -> its halves
    let mut groups: HashMap<(&str, &str), Vec<Half<'_>>> = HashMap::default();
    for (i, r) in results.iter().enumerate() {
        for p in &r.cs_nested {
            let ["P", id, ns, path] = p.splitn(4, ' ').collect::<Vec<_>>()[..] else {
                continue;
            };
            if let Some(n) = r.nodes.iter().find(|n| n.id == id) {
                groups.entry((ns, path)).or_default().push((
                    &n.source_file,
                    &n.source_location,
                    &n.id,
                    i,
                ));
            }
        }
    }
    let mut renames: Vec<(usize, &str, &str)> = Vec::new();
    for halves in groups.values_mut().filter(|h| h.len() > 1) {
        halves.sort();
        let canon = halves[0].2;
        for &(_, _, id, i) in &halves[1..] {
            if id != canon {
                renames.push((i, id, canon));
            }
        }
    }
    if renames.is_empty() {
        return None;
    }
    let mut out = results.to_vec();
    for (i, old, canon) in renames {
        let r = out[i].to_mut();
        // An edge between two halves would be a self-loop the merge makes: dropped, as upstream.
        let half = |x: &str| x == old || x == canon;
        r.edges
            .retain(|e| !(half(&e.source) && half(&e.target) && e.source != e.target));
        rename(r, old, canon);
        for p in &mut r.cs_nested {
            let mut f: Vec<&str> = p.split(' ').collect();
            if f.len() > 1 && f[1] == old && f[0] != "P" {
                f[1] = canon;
            }
            if matches!(f[0], "M" | "R" | "T" | "H" | "O" | "I") && f.len() > 1 {
                *p = f.join(" ");
            }
        }
        for t in &mut r.cs_types {
            if let Some(rest) = t.strip_prefix(old).filter(|x| x.starts_with(' ')) {
                *t = format!("{canon}{rest}");
            }
        }
        // The merged node and its definition live in the canonical half's file.
        r.nodes.retain(|n| n.id != canon);
        r.defs.retain(|d| d.id != canon);
    }
    Some(out)
}

/// The directories of the file `f`, the nearest first; "" is the root.
fn dirs(f: &str) -> impl Iterator<Item = &str> {
    let ends = f.rmatch_indices('/').map(|(i, _)| i);
    ends.map(|i| &f[..i]).chain([""])
}

/// D-233: the directories of the .NET project files of `files`.
pub(crate) fn cs_projects(files: &[String]) -> HashSet<&str> {
    (files.iter())
        .filter(|f| {
            let ext = to_lower(langfamily::lang_ext(f));
            matches!(ext.as_str(), ".csproj" | ".fsproj" | ".vbproj")
        })
        .filter_map(|f| dirs(f).next())
        .collect()
}

/// D-233: the project of the file `f`: the nearest directory of `projects` above it, or "".
pub(crate) fn cs_project<'f>(f: &'f str, projects: &HashSet<&str>) -> &'f str {
    dirs(f).find(|d| projects.contains(d)).unwrap_or("")
}

/// #349, D-233: each half of a C# `partial` type nested in `partial` types to the half whose node
/// the type keeps: the first by (file, location, id). Halves meet by namespace and path, with
/// arities, in one project: the nearest directory above the file with a project file of `files`, or
/// none, as upstream. An id that stands for anything else too (`Cfg` and `Cfg<T>` of one file, a
/// node of a file whose path spells the same) is no half.
pub(crate) fn cs_nested_halves(
    results: &[Cow<'_, Result>],
    files: &[String],
) -> HashMap<String, String> {
    // id -> its namespace and path, `None` when it is no half
    let mut types: HashMap<&str, Option<&str>> = HashMap::default();
    for e in results.iter().flat_map(|r| &r.cs_nested) {
        if let ["N", id, path] = e.splitn(3, ' ').collect::<Vec<_>>()[..] {
            let at = types.entry(id).or_insert(Some(path));
            if *at != Some(path) {
                *at = None;
            }
        }
    }
    if types.is_empty() {
        return HashMap::default();
    }
    for r in results {
        // id -> how many nested types of the file have it, less those that are halves
        let mut others: HashMap<&str, i32> = HashMap::default();
        for e in &r.cs_nested {
            match e.splitn(4, ' ').collect::<Vec<_>>()[..] {
                ["T", _, _, id] => *others.entry(id).or_default() += 1,
                ["N", id, ..] => *others.entry(id).or_default() -= 1,
                _ => {}
            }
        }
        for n in &r.nodes {
            if let Some(at) = types.get_mut(n.id.as_str())
                && others.get(n.id.as_str()) != Some(&0)
            {
                *at = None;
            }
        }
    }
    let projects = cs_projects(files);
    // project, namespace and path -> (file, location, id) of each half
    let mut groups: HashMap<(&str, &str), Vec<[&str; 3]>> = HashMap::default();
    for n in results.iter().flat_map(|r| &r.nodes) {
        if let Some(&Some(path)) = types.get(n.id.as_str()) {
            let half = [&*n.source_file, &*n.source_location, &*n.id];
            let key = (cs_project(&n.source_file, &projects), path);
            groups.entry(key).or_default().push(half);
        }
    }
    let mut to = HashMap::default();
    for halves in groups.values_mut().filter(|h| h.len() > 1) {
        halves.sort();
        for h in halves.iter() {
            to.insert(h[2].to_string(), halves[0][2].to_string());
        }
    }
    to
}

/// #349, D-233: makes the halves `to` maps ([`cs_nested_halves`]) one node each. This runs last:
/// one type before the calls are bound would lose those that two halves declare a target of
/// (D-252). An edge between two halves goes; it would be a self-loop.
pub(crate) fn fold_cs_nested(
    to: &HashMap<String, String>,
    nodes: &mut [Vec<Node>],
    edges: &mut [Vec<Edge>],
) {
    if to.is_empty() {
        return;
    }
    for part in nodes {
        part.retain(|n| to.get(n.id.as_str()).is_none_or(|c| *c == n.id));
    }
    for e in edges {
        e.retain_mut(|e| {
            let own = e.source == e.target;
            for end in [&mut e.source, &mut e.target] {
                if let Some(c) = to.get(end.as_str()) {
                    *end = c.into();
                }
            }
            own || e.source != e.target
        });
    }
}

/// Every id of one file's result that names `old`. ponytail: `call_text` also holds callee
/// names, so a callee spelled exactly like a colliding id would be renamed too.
fn rename(r: &mut Result, old: &str, new: &str) {
    let (from, to) = (Text::from(old), Text::from(new));
    let ends = r
        .edges
        .iter_mut()
        .flat_map(|e| [&mut e.source, &mut e.target]);
    for s in (r.nodes.iter_mut().map(|n| &mut n.id))
        .chain(ends)
        .chain(r.defs.iter_mut().map(|d| &mut d.id))
        .chain(r.type_refs.iter_mut().map(|t| &mut t.from_id))
    {
        if *s == from {
            *s = to;
        }
    }
    let fix = |s: &mut String| {
        if *s == old {
            *s = new.to_string();
        }
    };
    r.call_text.iter_mut().for_each(fix);
    r.rust_only.iter_mut().for_each(fix);
    r.py_rebound.iter_mut().for_each(fix);
    r.rb_classes.iter_mut().for_each(fix);
    r.rb_unsafe.iter_mut().for_each(fix);
    for m in &mut r.mod_refs {
        fix(&mut m.from_id);
    }
    for m in &mut r.md_refs {
        fix(&mut m.from_id);
    }
    for m in &mut r.imps {
        fix(&mut m.file_id);
    }
    r.py_props.iter_mut().for_each(fix);
    r.default_members.iter_mut().for_each(fix);
    for n in &mut r.null_labels {
        fix(&mut n.node_id);
    }
    for m in &mut r.mod_invokes {
        fix(&mut m.node_id);
    }
    // #707: these facts hold an id among other words (`id type`, `owner_id.name`, `#id/1/2`).
    let word = |c: char| is_letter(c) || is_number(c) || c == '_';
    for s in (r.java_rets.iter_mut())
        .chain(&mut r.java_ovl)
        .chain(&mut r.cs_types)
        .chain(&mut r.cs_nested)
        .chain(&mut r.pas)
        .chain(&mut r.objc)
    {
        if s.contains(old) {
            *s = s
                .split_inclusive(|c| !word(c))
                .map(|p| match p.strip_prefix(old) {
                    Some(end) if !end.starts_with(word) => format!("{new}{end}"),
                    _ => p.to_string(),
                })
                .collect();
        }
    }
    // #650: C++ facts name a function as a tab field, `f:`-prefixed for a `using` scope.
    for t in &mut r.cpp_types {
        if t.contains(old) {
            let field = |f: &str| match f.strip_prefix("f:") {
                Some(id) if id == old => format!("f:{new}"),
                _ if f == old => new.to_string(),
                _ => f.to_string(),
            };
            *t = t.split('\t').map(field).collect::<Vec<_>>().join("\t");
        }
    }
    // Elixir facts: `m id name`, and the caller of `u` and `q` is their third field.
    for t in &mut r.ex_refs {
        let at = if t.starts_with('m') { 1 } else { 2 };
        if t.split('\t').nth(at) == Some(old) {
            let field = |(i, f)| if i == at { new } else { f };
            let parts: Vec<&str> = t.split('\t').enumerate().map(field).collect();
            *t = parts.join("\t");
        }
    }
    // Solidity and Blood facts hold an id as a whole tab field.
    for t in r.sol_refs.iter_mut().chain(&mut r.blood_refs) {
        if t.split('\t').any(|f| f == old) {
            let field = |f| if f == old { new } else { f };
            *t = t.split('\t').map(field).collect::<Vec<_>>().join("\t");
        }
    }
    // VB.NET facts: an id is a whole tab field.
    for t in &mut r.vb_refs {
        if t.split('\t').any(|f| f == old) {
            let fields = t.split('\t').map(|f| if f == old { new } else { f });
            *t = fields.collect::<Vec<_>>().join("\t");
        }
    }
    r.no_recursion
        .iter_mut()
        .for_each(|s| match s.strip_prefix(old) {
            Some("") => *s = new.to_string(),
            Some(callee) if callee.starts_with('\0') => *s = format!("{new}{callee}"),
            _ => {}
        });
    for g in &mut r.go_generics {
        if let Some(rest) = g.strip_prefix(old).filter(|x| x.starts_with(' ')) {
            *g = format!("{new}{rest}");
        }
    }
    for f in r.py_fixtures.iter_mut().chain(&mut r.ts_fields) {
        if let Some(rest) = f.strip_prefix(old).filter(|x| x.starts_with('\t')) {
            *f = format!("{new}{rest}");
        }
    }
}

/// D-040 pre-scan: the spelling that takes each plain id of the file being extracted. The
/// extractor runs once to record every claim, then again with the winners known.
#[derive(Default)]
struct Scan {
    record: Option<Vec<(String, String, String)>>,
    prefer: HashMap<String, String>,
}

thread_local! {
    static SCAN: std::cell::RefCell<Scan> = std::cell::RefCell::new(Scan::default());
}

/// [`Builder::claim`](super::builder::Builder::claim) tells the first pass what it claimed
/// and the id it gave. An empty `raw` is a Python def in a function, which claims no id (D-235).
pub(crate) fn note(plain: &str, raw: &str, id: &str) {
    SCAN.with(|s| {
        if let Some(r) = s.borrow_mut().record.as_mut() {
            r.push((plain.to_string(), raw.to_string(), id.to_string()));
        }
    });
}

/// The spelling the scan chose for `plain`, if it chose one.
pub(crate) fn preferred(plain: &str) -> Option<String> {
    SCAN.with(|s| s.borrow().prefer.get(plain).cloned())
}

/// Upstream `_python_underscore_salted_nid` / go.py:283: of the spellings that share a plain
/// id, the single one without a leading underscore (Go: the single exported one) keeps it,
/// whatever the declaration order; with none or several, the first declared keeps it. D-235: a
/// nested class of a Python file, and what is declared in it, takes a plain id only when nothing
/// else of the file spells it; a method under a class-body `if` is never the first declared.
/// D-394: a type nested in a Kotlin type likewise (`class Builder` beside `fun builder()`).
pub(crate) fn two_pass(rel: &str, run: impl Fn() -> Option<Result>) -> Option<Result> {
    SCAN.with(|s| *s.borrow_mut() = Scan::default());
    SCAN.with(|s| s.borrow_mut().record = Some(Vec::new()));
    let first = run();
    let recorded = SCAN
        .with(|s| s.borrow_mut().record.take())
        .unwrap_or_default();
    let go = langfamily::has_ext(rel, ".go");
    // Python, Kotlin: the spellings of the nested classes, and of the conditional methods.
    let (mut nested, mut cond) = (HashSet::default(), HashSet::default());
    if let Some(r) = (first.as_ref()).filter(|_| langfamily::has_ext(rel, ".py") || is_kotlin(rel))
    {
        let ids = |nested: bool| -> HashSet<&str> {
            let defs = r.defs.iter().filter(|d| d.nested == nested);
            defs.map(|d| d.id.as_str()).collect()
        };
        let (inner, plain) = (ids(true), ids(false));
        let fns = r.nodes.iter().filter(|n| n.label.ends_with(')'));
        let fns: HashSet<&str> = fns.map(|n| n.id.as_str()).collect();
        for (_, raw, id) in &recorded {
            if inner.contains(&**id) && !plain.contains(&**id) {
                let set = if fns.contains(&**id) {
                    &mut cond
                } else {
                    &mut nested
                };
                set.insert(raw.as_str());
            }
        }
    }
    let in_nested = |raw: &str| {
        let mut ends = raw.match_indices('\0').map(|(i, _)| i).chain([raw.len()]);
        !nested.is_empty() && ends.any(|i| nested.contains(&raw[..i]))
    };
    let mut spellings: HashMap<&str, Vec<&str>> = HashMap::default();
    for (plain, raw, _) in &recorded {
        let v = spellings.entry(plain).or_default();
        if !v.contains(&raw.as_str()) {
            v.push(raw);
        }
    }
    let prefer: HashMap<String, String> = spellings
        .into_iter()
        .filter(|(_, v)| v.len() > 1)
        .filter_map(|(plain, v)| {
            let old: Vec<&str> = v.iter().copied().filter(|raw| !in_nested(raw)).collect();
            let mut v = if old.is_empty() { v } else { old };
            // A def in a function takes the id before a nested class alone.
            if v.len() > 1 {
                v.retain(|raw| !raw.is_empty());
            }
            let public = |raw: &&str| {
                let name = raw.rsplit('\0').next().unwrap_or(*raw);
                if go {
                    name.chars().next().is_some_and(gostd::unicode::is_upper)
                } else {
                    !name.starts_with('_')
                }
            };
            let mut it = v.iter().copied().filter(|raw| public(raw));
            match (it.next(), it.next()) {
                (Some(one), None) => Some((plain.to_string(), one.to_string())),
                _ if !nested.is_empty() || !cond.is_empty() => {
                    let one = v.iter().find(|raw| !cond.contains(*raw)).unwrap_or(&v[0]);
                    Some((plain.to_string(), (*one).to_string()))
                }
                _ => None,
            }
        })
        .collect();
    // Each spelling that already holds its plain id is the preferred one: the claims of a second
    // run would give the same ids. Go's late claims are not recorded, so a Go file runs again.
    let settled = !go
        && recorded
            .iter()
            .all(|(plain, raw, id)| id != plain || prefer.get(plain).is_none_or(|one| one == raw));
    if prefer.is_empty() || settled {
        return first;
    }
    SCAN.with(|s| s.borrow_mut().prefer = prefer);
    let second = run();
    SCAN.with(|s| *s.borrow_mut() = Scan::default());
    second
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::builder::Builder;

    /// The second run of [`two_pass`] is only for a plain id that went to another spelling than
    /// the preferred one, and the preferred one has it either way.
    #[test]
    fn two_pass_runs_again_only_to_move_a_plain_id() {
        for (first, second, runs) in [("run", "_run", 1), ("_run", "run", 2)] {
            let count = Cell::new(0);
            let ids = std::cell::RefCell::new(Vec::new());
            two_pass("a.py", || {
                count.set(count.get() + 1);
                let b = Builder::new("a.py");
                *ids.borrow_mut() = [first, second].map(|n| (n, b.id(&[n]))).to_vec();
                Some(b.res)
            });
            assert_eq!(count.get(), runs, "{first} then {second}");
            let plain = Builder::new("a.py").plain_id(&["run"]);
            for (name, id) in ids.borrow().iter() {
                assert_eq!(*id == plain, *name == "run", "{name} {id}");
            }
        }
    }
}
