//! Port of upstream 0.9.126 `.sln` (`extractors/sln.py`), `.slnx`, `.csproj`/`.fsproj`/`.vbproj`
//! and Lazarus `.lpk` (`extract.py` `extract_slnx`, `extract_csproj`, `extract_lazarus_package`)
//! (D-192). Also the small ElementTree the XAML extractor reads its tree from.

use crate::fasthash::HashSet;
use std::sync::{Arc, LazyLock};

use gostd::regexp::Regexp;
use gostd::strings::trim_space;
use gostd::xml::{Token, tokens};

use super::extract::Result;
use crate::detect::SUPPORTED_EXTENSIONS;
use crate::idutil::{make_id, salt_id};
use crate::model::{Confidence, Edge, Loc, Relation, file_of, line, rel as model_rel};

/// Upstream `_PROJECT_XML_MAX_BYTES`.
const MAX_BYTES: usize = 2 * 1024 * 1024;

/// An ElementTree element: `xmlns` declarations are not attributes, as in ElementTree.
pub(super) struct El {
    pub(super) space: Arc<str>,
    pub(super) local: String,
    /// `(namespace, local name, value)`, in document order.
    pub(super) attrs: Vec<(Arc<str>, String, String)>,
    /// Upstream `.text`: the text before the first child.
    pub(super) text: String,
    pub(super) kids: Vec<El>,
}

impl El {
    /// `Element.get(name)`: an attribute with no namespace.
    pub(super) fn get(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(s, l, _)| s.is_empty() && l == name)
            .map(|a| a.2.as_str())
    }

    /// `Element.iter()`: this element, then its descendants, in document order.
    pub(super) fn iter(&self) -> Vec<&El> {
        let mut out = vec![self];
        for k in &self.kids {
            out.extend(k.iter());
        }
        out
    }

    /// `Element.iter(f"{ns}{tag}")`.
    fn iter_tag(&self, space: &Arc<str>, tag: &str) -> Vec<&El> {
        let mut v = self.iter();
        v.retain(|e| e.space == *space && e.local == tag);
        v
    }

    /// `Element.find(tag)`: the first child with no namespace and this name.
    fn child(&self, tag: &str) -> Option<&El> {
        self.kids
            .iter()
            .find(|k| k.space.is_empty() && k.local == tag)
    }
}

/// Upstream `_project_xml_is_safe` and the size cap, then `ET.fromstring`; `None` is an error
/// result upstream (no nodes at all).
pub(super) fn parse_xml(src: &[u8]) -> Option<El> {
    if src.len() > MAX_BYTES {
        return None;
    }
    let lower = src.to_ascii_lowercase();
    let has = |p: &[u8]| lower.windows(p.len()).any(|w| w == p);
    if has(b"<!doctype") || has(b"<!entity") {
        return None;
    }
    let src = src.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(src);
    let mut stack: Vec<El> = Vec::new();
    // The namespace URIs each open element declares; Go leaves an unbound prefix as the space.
    let mut scopes: Vec<Vec<String>> = Vec::new();
    let mut root = None;
    for t in tokens(src).ok()? {
        match t {
            Token::StartElement { name, attr } => {
                if stack.is_empty() && root.is_some() {
                    return None;
                }
                scopes.push(
                    attr.iter()
                        .filter(|a| {
                            &*a.name.space == "xmlns"
                                || (a.name.space.is_empty() && a.name.local == "xmlns")
                        })
                        .map(|a| a.value.clone())
                        .collect(),
                );
                let bound = |space: &str| {
                    space.is_empty()
                        || space == "xmlns"
                        || space == "http://www.w3.org/XML/1998/namespace"
                        || scopes.iter().flatten().any(|u| u == space)
                };
                if !bound(&name.space) || !attr.iter().all(|a| bound(&a.name.space)) {
                    return None;
                }
                let attrs = attr
                    .into_iter()
                    .filter(|a| {
                        &*a.name.space != "xmlns"
                            && !(a.name.space.is_empty() && a.name.local == "xmlns")
                    })
                    // XML 1.0 3.3.3: a literal tab or line break in a value is a space.
                    .map(|a| {
                        let v = a.value.replace(['\t', '\n', '\r'], " ");
                        (a.name.space, a.name.local, v)
                    })
                    .collect();
                stack.push(El {
                    space: name.space,
                    local: name.local,
                    attrs,
                    text: String::new(),
                    kids: Vec::new(),
                });
            }
            Token::EndElement { .. } => {
                scopes.pop();
                let e = stack.pop()?;
                match stack.last_mut() {
                    Some(p) => p.kids.push(e),
                    None => root = Some(e),
                }
            }
            Token::CharData(b) => match stack.last_mut() {
                Some(top) if top.kids.is_empty() => top.text.push_str(&crate::detect::go_lossy(&b)),
                Some(_) => {}
                None if !trim_space(&crate::detect::go_lossy(&b)).is_empty() => return None,
                None => {}
            },
            _ => {}
        }
    }
    root
}

/// Python `str.splitlines()`.
pub(super) fn py_splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if !matches!(
            c,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        ) {
            continue;
        }
        out.push(&s[start..i]);
        start = i + c.len_utf8();
        if c == '\r' && it.peek().is_some_and(|&(_, n)| n == '\n') {
            it.next();
            start += 1;
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// `p` without its last extension, and that extension lowercased with its dot.
fn no_ext(p: &str) -> &str {
    p.rsplit_once('.').map_or(p, |(s, _)| s)
}

fn ext_of(p: &str) -> String {
    gostd::strings::to_lower(gostd::filepath::ext(p))
}

/// Python `Path(p).stem` for a `/`-separated name.
fn py_stem(p: &str) -> &str {
    let name = p.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => &name[..i],
        _ => name,
    }
}

/// Upstream `(path.parent / ref).resolve()` as the graph holds it: the source file and node id
/// of a project path. A target outside the scan root keeps a walk-up relative form (the bare
/// name past three levels), as upstream's `_portable_out_of_root_sf`, and an `ext_` id.
pub(super) fn project_ref(rel: &str, p: &str) -> (String, String) {
    let (sf, outside) = if p.starts_with('/') {
        (gostd::filepath::base(p), true)
    } else {
        let joined = gostd::filepath::join(&[&gostd::filepath::dir(rel), p]);
        let ups = joined.split('/').take_while(|s| *s == "..").count();
        if ups == 0 {
            (joined, false)
        } else if ups > 3 {
            (gostd::filepath::base(&joined), true)
        } else {
            (joined, true)
        }
    };
    let id = if outside {
        make_id(&["ext", &sf])
    } else {
        make_id(&[&sf])
    };
    (sf, id)
}

/// The nodes and edges of one project file.
struct Out {
    rel: String,
    res: Result,
    seen: HashSet<String>,
}

impl Out {
    fn new(rel: &str, loc: Loc) -> Out {
        let mut o = Out {
            rel: rel.to_string(),
            res: Result {
                file: rel.to_string(),
                ..Result::default()
            },
            seen: HashSet::default(),
        };
        let id = make_id(&[rel]);
        o.node(&id, &gostd::filepath::base(rel), "code", rel, loc);
        o
    }

    /// A node once per id; whether it was new.
    fn node(&mut self, id: &str, label: &str, file_type: &str, sf: &str, loc: Loc) -> bool {
        if id.is_empty() || !self.seen.insert(id.to_string()) {
            return false;
        }
        self.res.nodes.push(crate::model::Node {
            id: id.into(),
            label: label.into(),
            file_type: file_type.into(),
            source_file: sf.into(),
            source_location: loc.to_string().into(),
            ..crate::model::Node::default()
        });
        true
    }

    fn edge(&mut self, src: &str, tgt: &str, relation: Relation, loc: Loc) {
        self.res.edges.push(Edge {
            source: src.into(),
            target: tgt.into(),
            relation,
            confidence: Confidence::EXTRACTED,
            source_file: file_of(&self.rel),
            source_location: loc,
            weight: 1.0,
            ..Edge::default()
        });
    }

    /// [`project_ref`], salted when another path of this file holds the id (D-041). Paths
    /// that differ in case alone stay one project.
    fn project(&self, p: &str) -> (String, String) {
        let (sf, id) = project_ref(&self.rel, p);
        let taken = |n: &crate::model::Node| {
            n.id == *id && !gostd::strings::equal_fold(&n.source_file, &sf)
        };
        if self.res.nodes.iter().any(taken) {
            let id = salt_id(&id, &sf);
            (sf, id)
        } else {
            (sf, id)
        }
    }

    fn file_id(&self) -> String {
        make_id(&[&self.rel])
    }
}

static SLN_PROJECT: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::must_compile(r#"Project\("[^"]*"\)\s*=\s*"([^"]+)"\s*,\s*"([^"]+)"\s*,\s*"([^"]*)""#)
});
static SLN_DEP: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"\{([0-9a-fA-F-]+)\}\s*=\s*\{([0-9a-fA-F-]+)\}"));
static SLN_PROJECT_LINE: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::must_compile(r#"Project\("[^"]*"\)\s*=\s*"[^"]+"\s*,\s*"[^"]+"\s*,\s*"\{([^}]+)\}""#)
});

/// Upstream `extract_sln`: the projects of a solution and their build dependencies.
pub(crate) fn extract_sln(rel: &str, src: &[u8]) -> Option<Result> {
    let src = crate::detect::go_lossy(src);
    let mut o = Out::new(rel, Loc::default());
    let mut file_id = o.file_id();
    let mut guids: crate::fasthash::HashMap<String, String> = Default::default();
    for m in SLN_PROJECT.find_all_string_submatch(&src, -1) {
        let name = m[1].unwrap_or("");
        let path = m[2].unwrap_or("").replace('\\', "/");
        let guid = m[3].unwrap_or("").trim_matches(['{', '}']);
        // A solution folder is a virtual grouping, named as its own path (#1789).
        let (sf, id) = if path == name {
            (name.to_string(), make_id(&[name]))
        } else {
            o.project(&path)
        };
        // Upstream gives the solution's own node and the node of an unscanned project in its
        // directory with its stem (`curl.sln` and `curl.vcxproj`) one id: the project node
        // replaces the file node, which keeps a self-loop `contains` edge.
        if path != name
            && !SUPPORTED_EXTENSIONS.contains(&ext_of(&path).as_str())
            && no_ext(&sf) == no_ext(rel)
        {
            let n = &mut o.res.nodes[0];
            (n.id, n.label, n.source_file) = (id.as_str().into(), name.into(), sf.as_str().into());
            o.seen.insert(id.clone());
            file_id.clone_from(&id);
            o.edge(&file_id, &id, Relation::CONTAINS, Loc::default());
        } else if o.node(&id, name, "code", &sf, Loc::default()) {
            o.edge(&file_id, &id, Relation::CONTAINS, Loc::default());
        }
        if !guid.is_empty() {
            guids.insert(guid.to_ascii_lowercase(), id);
        }
    }
    let mut in_deps = false;
    let mut current: Option<String> = None;
    for l in py_splitlines(&src) {
        if let Some(m) = SLN_PROJECT_LINE.find_string_submatch(l) {
            current = Some(m[1].unwrap_or("").to_ascii_lowercase());
            continue;
        }
        if trim_space(l) == "EndProject" {
            current = None;
            continue;
        }
        if l.contains("ProjectSection(ProjectDependencies)") {
            in_deps = true;
            continue;
        }
        if in_deps && l.contains("EndProjectSection") {
            in_deps = false;
            continue;
        }
        if let (true, Some(cur)) = (in_deps, &current)
            && let Some(m) = SLN_DEP.find_string_submatch(l)
            && let (Some(from), Some(to)) = (
                guids.get(cur),
                guids.get(&m[1].unwrap_or("").to_ascii_lowercase()),
            )
            && from != to
        {
            let (from, to) = (from.clone(), to.clone());
            o.edge(&from, &to, Relation::IMPORTS, Loc::default());
        }
    }
    Some(o.res)
}

/// Upstream `extract_slnx`: `<Project Path>` elements and their `<BuildDependency Project>`.
pub(crate) fn extract_slnx(rel: &str, src: &[u8]) -> Option<Result> {
    let tree = parse_xml(src)?;
    let mut o = Out::new(rel, Loc::default());
    let file_id = o.file_id();
    let ns = tree.space.clone();
    let mut projects: HashSet<String> = HashSet::default();
    let mut ids = Vec::new();
    for p in tree.iter_tag(&ns, "Project") {
        let Some(path) = p.get("Path").filter(|s| !s.is_empty()) else {
            ids.push(None);
            continue;
        };
        let (sf, id) = o.project(&path.replace('\\', "/"));
        if o.node(&id, py_stem(path), "code", &sf, Loc::default()) {
            o.edge(&file_id, &id, Relation::CONTAINS, Loc::default());
        }
        if !id.is_empty() {
            projects.insert(id.clone());
        }
        ids.push(Some(id));
    }
    for (p, from) in tree.iter_tag(&ns, "Project").into_iter().zip(ids) {
        let Some(from) = from.filter(|f| !f.is_empty()) else {
            continue;
        };
        for d in p.iter_tag(&ns, "BuildDependency") {
            let Some(dep) = d.get("Project").filter(|s| !s.is_empty()) else {
                continue;
            };
            let (_, to) = o.project(&dep.replace('\\', "/"));
            if !to.is_empty() && from != to && projects.contains(&to) {
                o.edge(&from, &to, Relation::IMPORTS, Loc::default());
            }
        }
    }
    Some(o.res)
}

/// Upstream `extract_csproj`: target frameworks, packages, project references and the SDK.
pub(crate) fn extract_csproj(rel: &str, src: &[u8]) -> Option<Result> {
    let tree = parse_xml(src)?;
    let mut o = Out::new(rel, Loc::default());
    let file_id = o.file_id();
    let ns = tree.space.clone();
    let none = Loc::default();
    let references = model_rel("references");
    let stem = no_ext(rel);
    let concept = |o: &mut Out, kind: &str, label: &str| {
        let id = make_id(&[stem, kind, label]);
        if o.node(&id, label, "concept", rel, none) {
            o.edge(&file_id, &id, references, none);
        }
    };
    for tf in tree.iter_tag(&ns, "TargetFramework") {
        if !tf.text.is_empty() {
            concept(&mut o, "framework", trim_space(&tf.text));
        }
    }
    for tf in tree.iter_tag(&ns, "TargetFrameworks") {
        for fw in tf.text.split(';').map(trim_space).filter(|f| !f.is_empty()) {
            concept(&mut o, "framework", fw);
        }
    }
    let attr = |e: &El, n: &str, n2: &str| {
        e.get(n)
            .filter(|s| !s.is_empty())
            .or_else(|| e.get(n2))
            .unwrap_or("")
            .to_string()
    };
    for p in tree.iter_tag(&ns, "PackageReference") {
        let name = attr(p, "Include", "include");
        let version = attr(p, "Version", "version");
        if name.is_empty() {
            continue;
        }
        let id = make_id(&[stem, "nuget", &name]);
        let label = if version.is_empty() {
            name
        } else {
            format!("{name} ({version})")
        };
        o.node(&id, &label, "code", rel, none);
        o.edge(&file_id, &id, Relation::IMPORTS, none);
    }
    for p in tree.iter_tag(&ns, "ProjectReference") {
        let path = attr(p, "Include", "include").replace('\\', "/");
        if path.is_empty() {
            continue;
        }
        let (sf, id) = o.project(&path);
        o.node(&id, &gostd::filepath::base(&path), "code", &sf, none);
        o.edge(&file_id, &id, Relation::IMPORTS, none);
    }
    if let Some(sdk) = tree.get("Sdk").filter(|s| !s.is_empty()) {
        concept(&mut o, "sdk", sdk);
    }
    Some(o.res)
}

/// Upstream `extract_lazarus_package`: the package, its required packages and its units.
pub(crate) fn extract_lpk(rel: &str, src: &[u8]) -> Option<Result> {
    let tree = parse_xml(src)?;
    let mut o = Out::new(rel, line(1));
    let file_id = o.file_id();
    let l1 = line(1);
    let stem = no_ext(rel);
    // `.//Package/Name`
    let name = tree
        .iter()
        .into_iter()
        .skip(1)
        .filter(|e| e.space.is_empty() && e.local == "Package")
        .find_map(|p| p.child("Name"));
    let pkg_name = match name {
        Some(n) => n.get("Value")?.to_string(),
        None => py_stem(rel).to_string(),
    };
    let pkg_id = make_id(&[stem, &pkg_name]);
    o.node(&pkg_id, &pkg_name, "code", rel, l1);
    o.edge(&file_id, &pkg_id, Relation::CONTAINS, l1);
    // `.//RequiredPkgs/` and `.//Files/`: the children of each such element.
    let items = |tag: &str, sub: &str| -> Vec<String> {
        let mut v = Vec::new();
        for e in tree.iter().into_iter().skip(1) {
            if e.space.is_empty() && e.local == tag {
                for item in &e.kids {
                    if let Some(c) = item.child(sub) {
                        v.push(c.get("Value").unwrap_or("").to_string());
                    }
                }
            }
        }
        v
    };
    for dep in items("RequiredPkgs", "PackageName")
        .iter()
        .filter(|d| !d.is_empty())
    {
        let id = make_id(&[stem, dep]);
        o.node(&id, dep, "code", rel, l1);
        o.edge(&pkg_id, &id, Relation::IMPORTS, l1);
    }
    for unit in items("Files", "UnitName").iter().filter(|u| !u.is_empty()) {
        // ponytail: upstream resolves the unit to its `.pas` file's id when one is on disk; no
        // Pascal extractor here, so the unit is a node of this package file alone.
        let id = make_id(&[stem, unit]);
        o.node(&id, unit, "code", rel, l1);
        o.edge(&pkg_id, &id, Relation::CONTAINS, l1);
    }
    Some(o.res)
}
