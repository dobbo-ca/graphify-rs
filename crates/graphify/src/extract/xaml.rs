//! Port of upstream 0.9.126 `extract_xaml` (D-192): a WPF/XAML file becomes a file node, its root
//! element, the named elements and their types, `x:Class`, and the `{Binding ...}` paths and
//! converters its attributes name. With a scan (`set_scan`) the code-behind class and its event
//! handlers, and the `*ViewModel` class a view names or implies (with its CommunityToolkit
//! generated members), come from the C# files of the project.

use crate::fasthash::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, RwLock};

use gostd::regexp::Regexp;
use gostd::strings::trim_space;

use super::extract::Result;
use super::xmlproj::{El, parse_xml, py_splitlines};
use crate::idutil::make_id;
use crate::model::{
    Confidence, Edge, Loc, Node, Relation, context_of, file_of, line, rel as model_rel,
};

/// Upstream `_XAML_NON_EVENT_ATTRS`.
const NON_EVENT_ATTRS: &[&str] = &[
    "Name",
    "Content",
    "Text",
    "Title",
    "Tag",
    "ToolTip",
    "Header",
    "Class",
    "Key",
    "Uid",
    "DataContext",
    "Style",
    "Source",
];

// Python's `\w` is Unicode: letters, digits and `_` (`\pL\pN_`).
static IDENT: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r"^[A-Za-z_][\pL\pN_]*$"));

static EVENT_SIGNATURE: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::must_compile(
        r"\(\s*object\??\s+[\pL\pN_]+\s*,\s*[\pL\pN_.]*EventArgs(?:<[^>]*>)?\s+[\pL\pN_]+\s*\)",
    )
});
static DESIGN_INSTANCE_TYPE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"\bType\s*=\s*(?:\{x:Type\s+)?([\pL\pN_.:+]+)"));
static TOOLKIT_FIELD: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"\b(_?m?_?[A-Za-z_][\pL\pN_]*)\s*(?:=.*)?;"));
static TOOLKIT_METHOD: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"\b([A-Za-z_][\pL\pN_]*)\s*\("));

/// The files of the run and its root: where the code-behind and the view models are looked up.
/// `vms` holds, per project directory, the `*ViewModel` nodes its C# files declare.
pub(crate) struct Scan {
    pub(super) root: PathBuf,
    files: Vec<String>,
    vms: Mutex<HashMap<String, Arc<Vec<Node>>>>,
    /// Per project directory, the digest of its C# files ([`deps_digest`]).
    deps: Mutex<HashMap<String, String>>,
    /// The Shopify themes of the run, for `liquid.rs`.
    pub(super) themes: super::liquid::Themes,
}

static SCAN: RwLock<Option<Arc<Scan>>> = RwLock::new(None);

impl Scan {
    pub(crate) fn new(root: &Path, files: &[String]) -> Scan {
        let mut files = files.to_vec();
        files.sort();
        Scan {
            root: root.to_path_buf(),
            files,
            vms: Mutex::default(),
            deps: Mutex::default(),
            themes: Default::default(),
        }
    }
}

/// Upstream `set_active_scan_root`: the run the XAML files are extracted in.
pub fn set_scan(root: &Path, files: &[String]) {
    *SCAN.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(Scan::new(root, files)));
}

/// The run, for `css.rs` and `liquid.rs`.
pub(super) fn active_scan() -> Option<Arc<Scan>> {
    SCAN.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// The digest of the C# files a XAML result reads (its code-behind and view models, all in the
/// project directory): the cache key of a `.xaml` file covers them, so a changed `.cs` re-extracts
/// the views. A `.css` file of a Shopify theme has one too (D-480): `layout/theme.liquid` decides
/// what it gives. A theme's `.liquid` and page `.json` files read the rest of the theme (D-483).
/// Empty for any other file or with no scan.
pub(crate) fn deps_digest(rel: &str) -> String {
    let scan = SCAN.read().unwrap_or_else(PoisonError::into_inner).clone();
    scan.map_or_else(String::new, |s| {
        if super::css::in_theme(&s.root, rel) {
            "shopify theme".to_string()
        } else if let Some(d) = super::liquid::theme_digest(&s, rel) {
            d
        } else {
            deps_digest_in(&s, rel)
        }
    })
}

pub(super) fn deps_digest_in(scan: &Scan, rel: &str) -> String {
    if !gostd::strings::to_lower(rel).ends_with(".xaml") {
        return String::new();
    }
    let dir = project_dir(scan, rel);
    if let Some(d) = scan
        .deps
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&dir)
    {
        return d.clone();
    }
    let prefix = if dir == "." {
        String::new()
    } else {
        format!("{dir}/")
    };
    let mut all = String::new();
    for f in scan
        .files
        .iter()
        .filter(|f| gostd::strings::to_lower(f).ends_with(".cs") && f.starts_with(&prefix))
    {
        let h = std::fs::read(scan.root.join(f))
            .map_or(String::new(), |b| crate::cache::hash_bytes(&b));
        all.push_str(&format!("{f}:{h}\n"));
    }
    let d = crate::cache::hash_bytes(all.as_bytes());
    scan.deps
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(dir, d.clone());
    d
}

/// Upstream `_xaml_codebehind_path`: `<name>.xaml.cs`, else a scanned sibling of that name in any
/// case (the first by name).
fn codebehind(scan: &Scan, rel: &str) -> Option<(String, Vec<u8>)> {
    let want = format!("{}.cs", gostd::filepath::base(rel));
    let dir = gostd::filepath::dir(rel);
    let mut name = want.clone();
    if !scan.root.join(&dir).join(&want).exists() {
        // The scanned siblings stand for the directory listing.
        name = scan
            .files
            .iter()
            .filter(|f| gostd::filepath::dir(f) == dir)
            .map(|f| gostd::filepath::base(f))
            .find(|n| gostd::strings::to_lower(n) == gostd::strings::to_lower(&want))?;
    }
    let cs = gostd::filepath::join(&[&dir, &name]);
    let src = std::fs::read(scan.root.join(&cs)).ok()?;
    Some((cs, src))
}

/// Upstream `_xaml_project_root`: the nearest directory above the view with a project or
/// solution file, else the view's own.
fn project_dir(scan: &Scan, rel: &str) -> String {
    const MARKERS: [&str; 5] = [".csproj", ".fsproj", ".vbproj", ".sln", ".slnx"];
    let mut dir = gostd::filepath::dir(rel);
    loop {
        let has =
            |f: &&String| gostd::filepath::dir(f) == dir && MARKERS.iter().any(|m| f.ends_with(m));
        if scan.files.iter().any(|f| has(&f)) {
            return dir;
        }
        if dir == "." {
            return gostd::filepath::dir(rel);
        }
        dir = gostd::filepath::dir(&dir);
    }
}

/// Upstream `_xaml_csharp_class_nodes` for one name: the nodes of the project's C# files labelled
/// `name`. Only a file that mentions `ViewModel` can declare one.
fn view_model_nodes(scan: &Scan, rel: &str, names: &[String]) -> Vec<Node> {
    let dir = project_dir(scan, rel);
    let cached = scan
        .vms
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&dir)
        .cloned();
    let all = cached.unwrap_or_else(|| {
        let prefix = if dir == "." {
            String::new()
        } else {
            format!("{dir}/")
        };
        let mut found = Vec::new();
        for f in scan
            .files
            .iter()
            .filter(|f| f.ends_with(".cs") && f.starts_with(&prefix))
        {
            let Ok(src) = std::fs::read(scan.root.join(f)) else {
                continue;
            };
            if !src.windows(9).any(|w| w == b"ViewModel") {
                continue;
            }
            for n in super::extract::file_from_bytes(f, &src).nodes {
                if n.label.ends_with("ViewModel")
                    && IDENT.match_string(&n.label)
                    && !n.source_file.is_empty()
                {
                    found.push(n);
                }
            }
        }
        let found = Arc::new(found);
        scan.vms
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(dir, found.clone());
        found
    });
    all.iter()
        .filter(|n| names.iter().any(|l| n.label == *l))
        .cloned()
        .collect()
}

/// Upstream `_xaml_pascal_name`.
fn pascal_name(name: &str) -> Option<String> {
    let name = trim_space(name).trim_start_matches('_');
    let name = name.strip_prefix("m_").unwrap_or(name);
    if !IDENT.match_string(name) {
        return None;
    }
    let mut c = name.chars();
    Some(
        std::iter::once(gostd::unicode::to_upper(c.next()?))
            .chain(c)
            .collect(),
    )
}

/// Upstream `_xaml_communitytoolkit_members`: the `[ObservableProperty]` fields and
/// `[RelayCommand]` methods of a view model file, as `(label, line, context)`.
fn toolkit_members(src: &str) -> Vec<(String, i64, &'static str)> {
    let mut out = Vec::new();
    let mut pending: Option<(bool, i64)> = None;
    for (i, l) in py_splitlines(src).into_iter().enumerate() {
        let no = i as i64 + 1;
        let mut l = l;
        let remainder = l.split_once(']').map_or("", |(_, r)| trim_space(r));
        if l.contains('[') && l.contains("ObservableProperty") {
            pending = Some((true, no));
            if remainder.is_empty() {
                continue;
            }
            l = remainder;
        }
        if l.contains('[') && l.contains("RelayCommand") {
            pending = Some((false, no));
            if remainder.is_empty() {
                continue;
            }
            l = remainder;
        }
        let Some((property, at)) = pending else {
            continue;
        };
        if trim_space(l).is_empty()
            || l.trim_start_matches(gostd::unicode::is_space)
                .starts_with('[')
        {
            continue;
        }
        pending = None;
        if property {
            let label = TOOLKIT_FIELD
                .find_string_submatch(l)
                .and_then(|m| pascal_name(m[1]?));
            if let Some(label) = label {
                out.push((label, at, "communitytoolkit_observable_property"));
            }
        } else if let Some(m) = TOOLKIT_METHOD.find_string_submatch(l) {
            let name = m[1].unwrap_or("");
            let name = name.strip_suffix("Async").unwrap_or(name);
            out.push((
                format!("{name}Command"),
                at,
                "communitytoolkit_relay_command",
            ));
        }
    }
    out
}

/// Upstream `_xaml_type_simple_name`.
fn type_simple_name(type_ref: &str) -> Option<String> {
    let t = trim_space(type_ref).trim_matches(['{', '}']);
    if t.is_empty() {
        return None;
    }
    let mut t = trim_space(t.split(',').next().unwrap_or(t));
    if let Some(r) = t.strip_prefix("x:Type ") {
        t = trim_space(r);
    }
    for sep in [':', '.', '+'] {
        t = t.rsplit(sep).next().unwrap_or(t);
    }
    IDENT.match_string(t).then(|| t.to_string())
}

/// Upstream `_xaml_inferred_viewmodel_names`.
fn inferred_view_models(view: Option<&str>) -> Vec<String> {
    let Some(view) = view.filter(|v| !v.is_empty()) else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    let mut add = |n: String| {
        if n.ends_with("ViewModel") && !names.contains(&n) {
            names.push(n);
        }
    };
    if view == "MainWindow" {
        add("MainWindowViewModel".into());
        add("MainViewModel".into());
    }
    for suffix in ["UserControl", "View", "Page", "Control"] {
        if view.len() > suffix.len() && view.ends_with(suffix) {
            add(format!("{}ViewModel", &view[..view.len() - suffix.len()]));
            break;
        }
    }
    names
}

/// Upstream `_xaml_markup_extension`: `{Name args}` as `(Name, args)`.
fn markup_extension(value: &str) -> Option<(&str, &str)> {
    let value = trim_space(value);
    if !(value.starts_with('{') && value.ends_with('}')) || value.len() < 2 {
        return None;
    }
    let inner = trim_space(&value[1..value.len() - 1]);
    if inner.is_empty() || inner.starts_with('}') {
        return None;
    }
    let (name, args) = inner.split_once(' ').unwrap_or((inner, ""));
    Some((name, trim_space(args)))
}

/// Upstream `_xaml_split_markup_args`: the arguments split at commas outside braces.
fn split_markup_args(args: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut start, mut depth) = (0, 0);
    for (i, c) in args.char_indices() {
        match c {
            '{' => depth += 1,
            '}' if depth > 0 => depth -= 1,
            ',' if depth == 0 => {
                parts.push(trim_space(&args[start..i]));
                start = i + 1;
            }
            _ => {}
        }
    }
    let tail = trim_space(&args[start..]);
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

/// Upstream `_xaml_static_resource_key`: the key of `{StaticResource Key}`.
fn static_resource_key(value: &str) -> Option<String> {
    let (name, args) = markup_extension(value)?;
    if name != "StaticResource" {
        return None;
    }
    for part in split_markup_args(args) {
        let Some((key, resource)) = part.split_once('=') else {
            return Some(trim_space(part).to_string()).filter(|s| !s.is_empty());
        };
        if trim_space(key) == "ResourceKey" {
            return Some(trim_space(resource).to_string()).filter(|s| !s.is_empty());
        }
    }
    None
}

/// Upstream `_xaml_binding_refs`: the path and the converter key of `{Binding ...}`.
fn binding_refs(value: &str) -> (Option<String>, Option<String>) {
    let Some(("Binding", args)) = markup_extension(value) else {
        return (None, None);
    };
    let (mut path, mut converter) = (None::<String>, None);
    for part in split_markup_args(args) {
        if part.is_empty() {
            continue;
        }
        let Some((key, raw)) = part.split_once('=') else {
            if path.is_none() {
                path = Some(trim_space(part).to_string());
            }
            continue;
        };
        let raw = trim_space(raw);
        match trim_space(key) {
            "Path" => path = Some(raw.to_string()),
            "Converter" => converter = static_resource_key(raw),
            _ => {}
        }
    }
    let path = path.filter(|p| !p.is_empty() && !p.contains(['{', '}']));
    (path, converter.filter(|c| !c.is_empty()))
}

/// One extraction: upstream's `add_node` / `add_edge` closures and their seen sets.
struct Xaml<'a> {
    rel: &'a str,
    lines: Vec<&'a str>,
    res: Result,
    seen_nodes: HashSet<String>,
    seen_edges: HashSet<(String, String, Relation, &'static str)>,
}

impl Xaml<'_> {
    /// Upstream `line_for`: the first line holding `value`, else 1.
    fn line_for(&self, value: &str) -> i64 {
        if value.is_empty() {
            return 1;
        }
        self.lines
            .iter()
            .position(|l| l.contains(value))
            .map_or(1, |i| i as i64 + 1)
    }

    fn node(&mut self, id: &str, label: &str, at: i64, file_type: &str) {
        let n = Node {
            id: id.into(),
            label: label.into(),
            file_type: file_type.into(),
            source_file: self.rel.into(),
            source_location: line(at).to_string().into(),
            ..Node::default()
        };
        self.existing_node(&n);
    }

    /// Upstream `add_existing_node`.
    fn existing_node(&mut self, n: &Node) {
        if !n.id.is_empty() && self.seen_nodes.insert(n.id.to_string()) {
            self.res.nodes.push(n.clone());
        }
    }

    fn edge(&mut self, src: &str, tgt: &str, relation: Relation, at: i64, ctx: &'static str) {
        self.edge_with(src, tgt, relation, line(at), ctx, Confidence::EXTRACTED);
    }

    fn edge_with(
        &mut self,
        src: &str,
        tgt: &str,
        relation: Relation,
        at: Loc,
        ctx: &'static str,
        confidence: Confidence,
    ) {
        let key = (src.to_string(), tgt.to_string(), relation, ctx);
        if !self.seen_edges.insert(key) {
            return;
        }
        self.res.edges.push(Edge {
            source: src.into(),
            target: tgt.into(),
            relation,
            confidence,
            source_file: file_of(self.rel),
            source_location: at,
            weight: 1.0,
            context: context_of(ctx),
            ..Edge::default()
        });
    }

    /// Upstream `add_existing_edge`: an edge of a C# file, as it is.
    fn existing_edge(&mut self, e: &Edge, ctx: &'static str) {
        let key = (e.source.to_string(), e.target.to_string(), e.relation, ctx);
        if self.seen_edges.insert(key) {
            let mut e = e.clone();
            if !ctx.is_empty() {
                e.context = context_of(ctx);
            }
            self.res.edges.push(e);
        }
    }
}

/// What the C# code-behind of a view gives: its class node, the class's `method` edges, and the
/// event handlers by name (upstream `_xaml_codebehind_symbols`).
struct CodeBehind {
    class: Option<Node>,
    methods: HashMap<String, Node>,
    method_edges: Vec<Edge>,
}

fn code_behind(scan: Option<&Scan>, rel: &str, class_name: Option<&str>) -> CodeBehind {
    let mut cb = CodeBehind {
        class: None,
        methods: HashMap::default(),
        method_edges: Vec::new(),
    };
    let Some((cs, src)) = scan.and_then(|s| codebehind(s, rel)) else {
        return cb;
    };
    let res = super::extract::file_from_bytes(&cs, &src);
    let simple = class_name.map(|c| c.rsplit('.').next().unwrap_or(c));
    cb.class = simple.and_then(|c| res.nodes.iter().find(|n| n.label == c).cloned());
    if let Some(class) = &cb.class {
        cb.method_edges = res
            .edges
            .iter()
            .filter(|e| e.source == class.id && e.relation == model_rel("method"))
            .cloned()
            .collect();
    }
    let method_ids: Option<HashSet<&str>> = cb
        .class
        .as_ref()
        .map(|_| cb.method_edges.iter().map(|e| e.target.as_str()).collect());
    // Only a method with an event-handler signature, `(object sender, <T>EventArgs e)`, can be
    // wired to an attribute: the C# extractor keeps no parameter list, so read it at the line.
    let text = crate::detect::go_lossy(&src);
    let cb_lines = py_splitlines(&text);
    let is_handler = |n: &Node| {
        let Some(at) = n
            .source_location
            .strip_prefix('L')
            .and_then(|d| d.parse::<usize>().ok())
        else {
            return false;
        };
        let snippet = cb_lines
            .iter()
            .skip(at.saturating_sub(1))
            .take(3)
            .copied()
            .collect::<Vec<_>>();
        at > 0 && EVENT_SIGNATURE.match_string(&snippet.join(" "))
    };
    let mut methods = HashMap::default();
    for n in &res.nodes {
        if method_ids
            .as_ref()
            .is_some_and(|ids| !ids.contains(n.id.as_str()))
        {
            continue;
        }
        let Some(head) = n.label.strip_suffix("()") else {
            continue;
        };
        if head.contains('.') && is_handler(n) {
            methods.insert(
                head.rsplit('.').next().unwrap_or(head).to_string(),
                n.clone(),
            );
        }
    }
    cb.methods = methods;
    cb
}

/// Upstream `extract_xaml`.
pub(crate) fn extract_xaml(rel: &str, src: &[u8]) -> Option<Result> {
    let scan = SCAN.read().unwrap_or_else(PoisonError::into_inner).clone();
    extract_xaml_in(scan.as_deref(), rel, src)
}

pub(crate) fn extract_xaml_in(scan: Option<&Scan>, rel: &str, src: &[u8]) -> Option<Result> {
    let tree = parse_xml(src)?;
    let text = crate::detect::go_lossy(src);
    let stem = rel.rsplit_once('.').map_or(rel, |(s, _)| s);
    let mut x = Xaml {
        rel,
        lines: py_splitlines(&text),
        res: Result {
            file: rel.to_string(),
            ..Result::default()
        },
        seen_nodes: HashSet::default(),
        seen_edges: HashSet::default(),
    };
    let file_id = make_id(&[rel]);
    let root_id = make_id(&[stem, &tree.local]);
    x.node(&file_id, &gostd::filepath::base(rel), 1, "code");
    x.node(&root_id, &tree.local, 1, "code");
    x.edge(&file_id, &root_id, Relation::CONTAINS, 1, "");

    let attr_value = |e: &El, local: &str| {
        e.attrs
            .iter()
            .find(|a| a.1 == local && !a.2.is_empty())
            .map(|a| trim_space(&a.2).to_string())
    };
    let refs = model_rel("references");
    let class_name = attr_value(&tree, "Class");
    let cb = code_behind(scan, rel, class_name.as_deref());
    if let Some(class_name) = &class_name {
        let at = x.line_for(class_name);
        let class_id = match &cb.class {
            Some(c) => {
                x.existing_node(c);
                c.id.to_string()
            }
            None => {
                let label = class_name.rsplit('.').next().unwrap_or(class_name);
                let id = make_id(&[stem, label]);
                x.node(&id, label, at, "code");
                id
            }
        };
        x.edge(&root_id, &class_id, refs, at, "x_class");
    }

    // The view model: named by a DataContext, else inferred from the view's name.
    let (mut has_context, mut vm_names) = (false, Vec::<String>::new());
    let mut prism = false;
    for e in tree.iter() {
        if e.local.ends_with(".DataContext") || e.local == "DataContext" {
            has_context = true;
            for k in &e.kids {
                if let Some(n) = type_simple_name(&k.local).filter(|n| !vm_names.contains(n)) {
                    vm_names.push(n);
                }
            }
        }
        for (_, local, value) in &e.attrs {
            if local == "DataContext" && !value.is_empty() {
                has_context = true;
                let n = DESIGN_INSTANCE_TYPE
                    .find_string_submatch(value)
                    .and_then(|m| type_simple_name(m[1]?))
                    .filter(|n| !vm_names.contains(n));
                vm_names.extend(n);
            }
            if local.ends_with("ViewModelLocator.AutoWireViewModel")
                && trim_space(value).eq_ignore_ascii_case("true")
            {
                prism = true;
            }
        }
    }
    let mut vm_confidence = Confidence::EXTRACTED;
    if !has_context {
        let simple = class_name
            .as_deref()
            .map(|c| c.rsplit('.').next().unwrap_or(c).to_string());
        let view = simple.or_else(|| prism.then(|| py_stem_of(rel)));
        vm_names = inferred_view_models(view.as_deref());
        vm_confidence = Confidence::INFERRED;
    }
    let mut members: HashMap<String, Node> = HashMap::default();
    if let (false, Some(scan)) = (vm_names.is_empty(), scan) {
        let mut by_id: Vec<Node> = Vec::new();
        for n in view_model_nodes(scan, rel, &vm_names) {
            if !by_id.iter().any(|b| b.id == n.id) {
                by_id.push(n);
            }
        }
        if let [vm] = by_id.as_slice() {
            x.existing_node(vm);
            let at = x.line_for(&vm.label);
            x.edge_with(
                &root_id,
                &vm.id,
                refs,
                line(at),
                "view_model",
                vm_confidence,
            );
            let src = std::fs::read(scan.root.join(&*vm.source_file)).unwrap_or_default();
            for (label, at, ctx) in toolkit_members(&crate::detect::go_lossy(&src)) {
                let n = Node {
                    id: make_id(&[&vm.id, &label]).into(),
                    label: (&label).into(),
                    file_type: "code".into(),
                    source_file: vm.source_file,
                    source_location: line(at).to_string().into(),
                    ..Node::default()
                };
                x.existing_node(&n);
                let defines = Edge {
                    source: vm.id,
                    target: n.id,
                    relation: model_rel("defines"),
                    confidence: Confidence::INFERRED,
                    source_file: file_of(&vm.source_file),
                    source_location: line(at),
                    weight: 1.0,
                    ..Edge::default()
                };
                x.existing_edge(&defines, ctx);
                members.insert(label, n);
            }
        }
    }

    for elem in tree.iter() {
        let mut owner = root_id.clone();
        if let Some(name) = attr_value(elem, "Name") {
            owner = make_id(&[stem, &name]);
            let at = x.line_for(&name);
            x.node(&owner, &name, at, "code");
            x.edge(&root_id, &owner, Relation::CONTAINS, at, "");
            let type_id = make_id(&[stem, "xaml", &elem.local]);
            x.node(&type_id, &elem.local, at, "concept");
            x.edge(&owner, &type_id, refs, at, "type");
        }
        for (_, local, value) in &elem.attrs {
            // Event wiring: a bare identifier that is no free-form property and names a handler
            // of the code-behind (so `Content="Save"` fabricates no edge).
            if !NON_EVENT_ATTRS.contains(&local.as_str())
                && IDENT.match_string(value)
                && let Some(m) = cb.methods.get(value.as_str())
            {
                x.existing_node(m);
                let at = x.line_for(value);
                x.edge(&owner, &m.id, refs, at, "event");
                if let Some(me) = cb.method_edges.iter().find(|e| e.target == m.id)
                    && let Some(c) = &cb.class
                {
                    x.existing_node(c);
                    x.existing_edge(me, "");
                }
            }
            let (path, converter) = binding_refs(value);
            let is_binding = elem.local == "Binding" && (local == "Path" || local == "Converter");
            let at = if path.is_some() || converter.is_some() || is_binding {
                x.line_for(value)
            } else {
                1
            };
            if let Some(path) = path {
                let id = make_id(&[stem, "binding", &path]);
                x.node(&id, &path, at, "concept");
                let ctx = if local == "Command" || local.ends_with(".Command") {
                    "binding_command"
                } else {
                    "binding_path"
                };
                x.edge(&owner, &id, refs, at, ctx);
                if let Some(m) = members.get(&path) {
                    x.existing_node(m);
                    x.edge_with(&owner, &m.id, refs, line(at), ctx, Confidence::INFERRED);
                }
            }
            if let Some(conv) = converter {
                let id = make_id(&[stem, "binding_converter", &conv]);
                x.node(&id, &conv, at, "concept");
                x.edge(&owner, &id, refs, at, "binding_converter");
            }
            if elem.local == "Binding" && local == "Path" {
                let direct = trim_space(value);
                if !direct.is_empty() && !direct.contains(['{', '}']) {
                    let id = make_id(&[stem, "binding", direct]);
                    x.node(&id, direct, at, "concept");
                    x.edge(&owner, &id, refs, at, "binding_path");
                }
            }
            if elem.local == "Binding"
                && local == "Converter"
                && let Some(conv) = static_resource_key(value)
            {
                let id = make_id(&[stem, "binding_converter", &conv]);
                x.node(&id, &conv, at, "concept");
                x.edge(&owner, &id, refs, at, "binding_converter");
            }
        }
    }
    Some(x.res)
}

/// Python `Path(rel).stem`.
fn py_stem_of(rel: &str) -> String {
    let base = gostd::filepath::base(rel);
    match base.rfind('.') {
        Some(i) if i > 0 => base[..i].to_string(),
        _ => base,
    }
}
