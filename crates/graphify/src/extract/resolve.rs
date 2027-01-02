//! Port of `resolve.go`: stitches the per-file results into one extraction (plan Task 17).
//!
//! Go runs the index builds, the import edges and the markdown pass on goroutines beside each
//! other; each reads only finished inputs, so here they run one after another. The type
//! references and the calls are bound on `workers` threads, one run of files each, and the runs
//! are joined in file order, so the output does not depend on `workers`. Go's `map` iteration
//! never reaches the output: every map below is only looked up (`jm.bound` is ranged over into a
//! set).

use crate::cli::lookup::is_test_path;
use crate::fasthash::{HashMap, HashSet};
use crate::idutil::label_name;
use std::borrow::{Borrow, Cow};
use std::cell::{LazyCell, OnceCell, Ref, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::Hash;
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};
use std::thread::{Scope, ScopedJoinHandle};

use gostd::path;
use gostd::regexp::Regexp;
use gostd::strings::{equal_fold, to_lower, trim_space};

use super::builder::{base_type_name, short_label};
use super::cpp_resolve::{CIncludes, CppTypes, FnKind};
use super::csharp_resolve::{CsIndex, CsMemo, new_cs_index};
use super::dispatch::{
    UNSURE, resolve_c_sharp_dispatch, resolve_go_dispatch, resolve_jvm_dispatch,
    resolve_swift_dispatch,
};
use super::extract::{
    CallText, DYN_DEFERRED, DYN_IMPORT, Def, INDIRECT_RECV, Imp, ImportAlias, MdRef, PY_FALLBACK,
    PY_REBOUND, PY_TYPE_ONLY, Result, TypeRef, is_kotlin,
};
use super::golang::{GO_CALLED, GO_STORED_RECV};
use super::idsalt::FileIds;
use super::java::{
    JAVA_ANON_BASE, Overloads, java_argc, java_arities, java_later, java_overloads, java_pick,
    java_type_path, java_without_later, jvm_local_calls, resolve_java_chains,
};
use super::javascript::{
    JS_FACTORY_RECV, JS_GIVEN_RECV, JS_NEW_RECV, JS_REQUIRE_RECV, TS_BASE_RECV,
    TS_DESTRUCTURED_RECV, TS_RETURNED_RECV, TS_TYPED_RECV,
};
use super::jsmodules::{JsMods, WsNames, js_like};
use super::jsworkspace::Workspaces;
use super::kotlin::kt_upper;
use super::kotlin_calls::{KtCall, KtSig, kt_classes, kt_file_calls, kt_own, kt_pick, kt_sigs};
use super::nulllabel_resolve::resolve_null_labels;
use super::python::{
    PY_CTOR_RECV, PY_FIXTURE_RECV, PY_LOCAL_RECV, PY_NESTED_RECV, PY_ORDER_RECV, PY_PROP_RECV,
    py_spec_stem,
};
use super::ruby::{RB_CLASS_RECV, RB_NEW_RECV, RbConsts, ruby_const_calls};
use super::rust::{
    RS_DEREF_TYPES, RS_FREE, RS_GENERIC, RS_LITERAL_RECV, RS_LOCAL_RECV, RS_MACRO_ARG_RECV,
    RS_MACRO_RECV, RS_MADE, RS_MODULE_RECV, RS_OTHER_DEREF, RS_POINTER, RS_POINTER_METHODS,
    RS_SHADOWED_RECV, RS_THEN, RS_USED_RECV, rs_root_path, rs_unmark, rust_builtin,
};
use crate::idutil::{make_id, salt_id};
use crate::langfamily::{self, declared, has_ext, lang_ext, native_name};
use crate::model::{
    Confidence, Edge, Extraction, Loc, MEMBER_VALUE, NODE_KIND, Node, PY_VALUE, Relation, Text,
    context_of, file_of, rel,
};

/// Go's `corpus map[string]bool` (only ever `true`): the slash-relative paths of the corpus.
/// The `src/` namespace index sits beside the set and is built on the first Python miss.
#[derive(Default)]
pub(crate) struct Corpus {
    files: HashSet<String>,
    py_modules: std::sync::OnceLock<HashMap<String, Vec<(String, bool)>>>,
    headers: std::sync::OnceLock<HashMap<String, Vec<String>>>,
    named: std::sync::OnceLock<HashMap<String, Vec<String>>>,
    /// The shell scripts by the name of their directory.
    scripts: OnceLock<HashMap<String, Vec<String>>>,
    dirs: std::sync::OnceLock<HashSet<String>>,
    pub(super) workspaces: Workspaces,
    /// #977: the scripts that only their shebang makes shell (no extension, or a dotfile).
    shell: HashSet<String>,
}

impl std::ops::Deref for Corpus {
    type Target = HashSet<String>;
    fn deref(&self) -> &HashSet<String> {
        &self.files
    }
}

impl FromIterator<String> for Corpus {
    fn from_iter<I: IntoIterator<Item = String>>(it: I) -> Self {
        Corpus {
            files: it.into_iter().collect(),
            ..Corpus::default()
        }
    }
}

impl Corpus {
    /// The extension the resolvers read `file` as: `.sh` for a shell script its path does not
    /// tell, `""` for any other dotfile (upstream's `Path.suffix`) that no `.graphifyrc` line
    /// declares, else [`lang_ext`].
    fn ext_of<'f>(&self, file: &'f str) -> &'f str {
        let ext = lang_ext(file);
        if self.shell.contains(file) {
            ".sh"
        } else if crate::detect::is_dotfile(file)
            && !crate::detect::SUPPORTED_EXTENSIONS.contains(&to_lower(ext).as_str())
        {
            ""
        } else {
            ext
        }
    }

    /// [`langfamily::of`], with the shell scripts of the corpus.
    fn family(&self, file: &str) -> &'static str {
        if self.shell.contains(file) {
            "shell"
        } else {
            langfamily::of(file)
        }
    }

    /// [`langfamily::cross`], with the shell scripts of the corpus.
    fn cross(&self, a: &str, b: &str) -> bool {
        let (a, b) = (self.family(a), self.family(b));
        !a.is_empty() && !b.is_empty() && a != b
    }

    /// Dotted module path (as `a/b`) -> the files claiming it, flagged true when the file is a
    /// PEP 420 namespace module under a `src/` root (no `__init__.py` beside it, nearest `src`)
    /// and false when it is a regular package copy (its whole `__init__.py` chain spells the
    /// path, upstream `_repoint_python_package_imports`).
    fn py_modules(&self) -> &HashMap<String, Vec<(String, bool)>> {
        self.py_modules.get_or_init(|| {
            let mut idx: HashMap<String, Vec<(String, bool)>> = HashMap::default();
            for f in &self.files {
                let Some(stem) = py_stem(f) else {
                    continue;
                };
                let comps: Vec<&str> = stem.split('/').collect();
                let n = comps.len();
                // Contiguous ancestor dirs carrying an `__init__.py`.
                let mut run = 0;
                while run + 1 < n
                    && self.is_py_package(&format!("{}/", comps[..n - 1 - run].join("/")))
                {
                    run += 1;
                }
                if run > 0 {
                    let pkg = comps[n - 1 - run..].join("/");
                    let key = match pkg.strip_suffix("/__init__") {
                        Some(dir) => dir.to_string(),
                        None => pkg,
                    };
                    idx.entry(key).or_default().push((f.clone(), false));
                } else if let Some(i) = comps[..n - 1].iter().rposition(|c| *c == "src") {
                    idx.entry(comps[i + 1..].join("/"))
                        .or_default()
                        .push((f.clone(), true));
                }
            }
            idx
        })
    }

    /// Whether the directory `dir` (ending in `/`, or "") holds an `__init__` file of Python.
    fn is_py_package(&self, dir: &str) -> bool {
        let is = |ext: &str| {
            let f = format!("{dir}__init__{ext}");
            self.files.contains(&f) && has_ext(&f, ".py")
        };
        is(".py") || declared(&[".py"]).iter().any(|e| is(e))
    }

    /// The Python package `stem` or module `stem`: the package first, the `.py` files before
    /// those of an extension that `.graphifyrc` declares (upstream
    /// `_probe_python_module_candidate`).
    fn py_file(&self, stem: &str) -> Option<String> {
        let probe = |ext: &str| {
            [
                path::join(&[stem, &format!("__init__{ext}")]),
                format!("{stem}{ext}"),
            ]
            .into_iter()
            .find(|f| self.files.contains(f) && has_ext(f, ".py"))
        };
        probe(".py").or_else(|| declared(&[".py"]).iter().find_map(|e| probe(e)))
    }

    /// The corpus file that `name`, spelled with a native extension, means: that file, else the one
    /// of the same stem with an extension that `.graphifyrc` declares to be that one.
    fn native(&self, name: &str) -> Option<String> {
        let ext = path::ext(name);
        let is = |f: &String| self.files.contains(f) && has_ext(f, ext);
        let stem = no_ext(name);
        (Some(name.to_string()).filter(is)).or_else(|| {
            (declared(&[ext]).iter())
                .map(|e| format!("{stem}{e}"))
                .find(is)
        })
    }

    /// The files by base name, a markdown file also by the name without its extension. Built on
    /// the first wikilink that names no path.
    fn named(&self, name: &str) -> &[String] {
        let named = self.named.get_or_init(|| {
            let mut idx: HashMap<String, Vec<String>> = HashMap::default();
            for f in &self.files {
                let base = path::base(f);
                if is_markdown(f) && no_ext(&base) != base {
                    let stem = no_ext(&base).to_string();
                    idx.entry(stem).or_default().push(f.clone());
                }
                idx.entry(base).or_default().push(f.clone());
            }
            idx
        });
        named.get(name).map_or(&[], Vec::as_slice)
    }

    /// #926: the shell scripts that the path `pat` matches, where `*` and `$` in a name stand for any
    /// text: from the root for `./lib/*.sh`, else below the one directory that has such files.
    fn scripts(&self, pat: &str) -> Vec<String> {
        let exact = pat.strip_prefix("./");
        let segs: Vec<&str> = exact.unwrap_or(pat).split('/').collect();
        let dirs = self.scripts.get_or_init(|| {
            let mut idx: HashMap<String, Vec<String>> = HashMap::default();
            for f in self.files.iter().filter(|f| self.family(f) == "shell") {
                let dir = f.rsplit('/').nth(1).unwrap_or("");
                idx.entry(dir.to_string()).or_default().push(f.clone());
            }
            idx
        });
        let dir = segs.iter().rev().nth(1).copied().unwrap_or("");
        let any = dir.contains(['*', '$']);
        let one = dirs.get(dir).filter(|_| !any);
        let all = dirs.values().filter(|_| any).flatten();
        let mut below = None;
        let mut out = Vec::new();
        for f in one.into_iter().flatten().chain(all) {
            let parts: Vec<&str> = f.split('/').collect();
            let Some(at) = parts.len().checked_sub(segs.len()) else {
                continue;
            };
            if exact.is_some() && at > 0 || !segs.iter().zip(&parts[at..]).all(|(p, s)| glob(p, s))
            {
                continue;
            }
            if *below.get_or_insert_with(|| parts[..at].join("/")) != parts[..at].join("/") {
                return Vec::new();
            }
            out.push(f.clone());
        }
        out.sort();
        out
    }

    /// The Python files named `stem` in any directory.
    fn py_named(&self, stem: &str) -> impl Iterator<Item = &String> + use<'_> {
        let mut exts = declared(&[".py"]);
        exts.insert(0, ".py".to_string());
        exts.into_iter()
            .map(|e| format!("{stem}{e}"))
            .collect::<Vec<_>>()
            .into_iter()
            .flat_map(|name| self.named(&name))
            .filter(|f| has_ext(f, ".py"))
    }

    /// Whether a file lies in `dir`, however deep. The set is built on the first question.
    fn has_dir(&self, dir: &str) -> bool {
        let dirs = self.dirs.get_or_init(|| {
            let mut dirs = HashSet::default();
            for f in &self.files {
                for (i, _) in f.match_indices('/').rev() {
                    if !dirs.insert(f[..i].to_string()) {
                        break;
                    }
                }
            }
            dirs
        });
        dirs.contains(dir)
    }

    /// Lowercased base name -> the C/C++ headers of that name. Built on the first include miss.
    fn headers(&self) -> &HashMap<String, Vec<String>> {
        self.headers.get_or_init(|| {
            let mut idx: HashMap<String, Vec<String>> = HashMap::default();
            for f in &self.files {
                if is_c_header(&to_lower(lang_ext(f))) {
                    idx.entry(to_lower(&path::base(f)))
                        .or_default()
                        .push(f.clone());
                }
            }
            idx
        })
    }
}

/// A Go `[2]string` map key.
type Key2 = [String; 2];
/// See [`Py::followed`].
type Followed = Mutex<HashMap<(Key2, bool), (String, bool)>>;

/// Go `callSite`: caller, callee, location.
type CallSite = (String, String, Loc);

fn k2(a: &str, b: &str) -> Key2 {
    [a.to_string(), b.to_string()]
}

/// `m[k]` of a Go `map[string][]string`: empty when absent.
fn ids<'m, K: Borrow<str> + Eq + Hash, T>(m: &'m HashMap<K, Vec<T>>, k: &str) -> &'m [T] {
    m.get(k).map_or(&[], Vec::as_slice)
}

/// The definitions of each name, by file or by owner: Go's `map[[2]string][]string`. A lookup
/// builds no key.
pub(crate) type NamesIn = HashMap<Text, HashMap<Text, Vec<Text>>>;

/// `m[[2]string{a, b}]` of a Go `map[[2]string][]string`.
pub(crate) fn ids2<'m>(m: &'m NamesIn, a: &str, b: &str) -> &'m [Text] {
    m.get(a).map_or(&[], |m| ids(m, b))
}

/// `m[k]` of a Go `map[string]string`: "" when absent.
pub(crate) fn text<'m, K: Borrow<str> + Eq + Hash>(
    m: &'m HashMap<K, impl AsRef<str>>,
    k: &str,
) -> &'m str {
    m.get(k).map_or("", AsRef::as_ref)
}

/// The extensions of an extensionless JS/TS import, in upstream `_JS_RESOLVE_EXTS` order (#428).
const JS_RESOLVE_EXTS: [&str; 9] = [
    ".ts", ".tsx", ".mts", ".cts", ".svelte", ".js", ".jsx", ".mjs", ".cjs",
];

/// The extensions of a directory index: upstream `_JS_INDEX_FILES`, then the three it lacks
/// (D-371).
const JS_INDEX_EXTS: [&str; 9] = [
    ".ts", ".tsx", ".svelte", ".js", ".jsx", ".mjs", ".mts", ".cts", ".cjs",
];

/// Go `extract.Resolve`: the call, import and reference edges that need the whole corpus.
/// `files` are the slash-relative paths of the corpus; `workers` is Go's GOMAXPROCS (plan R5).
pub fn resolve(results: &[Result], files: &[String], workers: usize) -> Extraction {
    let (nodes, edges) = resolve_parts(results, files, workers);
    join(nodes, edges)
}

/// Go `extract.Join`: the parts copied into one extraction.
pub fn join(nodes: Vec<Vec<Node>>, edges: Vec<Vec<Edge>>) -> Extraction {
    let mut out = Extraction {
        nodes: Vec::with_capacity(nodes.iter().map(Vec::len).sum()),
        edges: Vec::with_capacity(edges.iter().map(Vec::len).sum()),
    };
    for p in nodes {
        out.nodes.extend(p);
    }
    for p in edges {
        out.edges.extend(p);
    }
    out
}

/// One import edge held until the calls are bound (Go `impRec`).
struct ImpRec<'r> {
    imp: &'r Imp,
    tgt: String,
    /// `Relation::default()` is Go's 0: imports_from, or imports when external.
    rel: Relation,
    type_only: bool,
    external: bool,
    deferred: bool,
    /// A line of its own, where the import's is not the edge's (D-181 Rust `use` groups).
    loc: Option<Loc>,
    /// The last statement that names the target is an `export ... from` (upstream `context`).
    reexport: bool,
    /// A Python from-import of a submodule file (upstream `context` `submodule_import`).
    submodule: bool,
}

/// Go `extract.ResolveParts`: [`resolve`] without the join, the parts in the order `resolve`
/// joins them (`resolve.go:922-1044`).
pub fn resolve_parts(
    results: &[Result],
    files: &[String],
    workers: usize,
) -> (Vec<Vec<Node>>, Vec<Vec<Edge>>) {
    let all = resolve_all(results.iter().map(Cow::Borrowed).collect(), files, workers);
    if results.iter().all(|r| r.go_early.is_empty()) {
        return all;
    }
    // ponytail: resolves twice, only for a corpus with such a file; two views of the indexes if
    // that is ever too slow.
    let early = results.iter().map(Result::go_without_late).collect();
    keep_early(resolve_all(early, files, workers), all)
}

/// #424: an `includes` edge of an EJS template names the template beside it, `x`, `x.ejs` or
/// `x/index.ejs`; one that names no corpus file is a stub node labelled as written, as upstream
/// `_emit_ejs_include`.
fn resolve_ejs_includes(
    edges: &mut [Vec<Edge>],
    nodes: &[Vec<Node>],
    out_nodes: &mut Vec<Node>,
    files: &[String],
    fids: &FileIds<'_>,
) {
    let mut pending: Vec<&mut Edge> = edges
        .iter_mut()
        .flatten()
        .filter(|e| e.target.starts_with(super::component::EJS_INCLUDE))
        .collect();
    if pending.is_empty() {
        return;
    }
    let files: HashSet<&str> = files.iter().map(String::as_str).collect();
    let ids: HashSet<&str> = nodes.iter().flatten().map(|n| n.id.as_str()).collect();
    let mut stubs: HashSet<String> = HashSet::default();
    for e in &mut pending {
        let raw = e.target[super::component::EJS_INCLUDE.len()..].to_string();
        let from = e.source_file.to_string();
        let base = path::join(&[&path::dir(&from), &raw]);
        let found = (!raw.starts_with('/') && base != ".." && !base.starts_with("../"))
            .then(|| {
                [
                    base.clone(),
                    format!("{base}.ejs"),
                    format!("{base}/index.ejs"),
                ]
                .into_iter()
                .find(|c| files.contains(c.as_str()))
            })
            .flatten();
        e.target = match found {
            Some(f) => fids.of(&f).into(),
            None => {
                let mut id = make_id(&[&raw]);
                // another node's id (the page of `x.md` is `x`) is not the missing template
                if ids.contains(id.as_str()) {
                    id = make_id(&["include", &raw]);
                }
                if stubs.insert(id.clone()) {
                    out_nodes.push(Node {
                        id: (&id).into(),
                        label: raw.into(),
                        file_type: "code".into(),
                        source_file: from.into(),
                        source_location: e.source_location.to_string().into(),
                        ..Node::default()
                    });
                }
                id.into()
            }
        };
    }
}

/// D-263: `all` with every edge of `early`, the corpus without the declarations that come back
/// when the type parameters of Go methods are blanked: one of those makes a name a tie, and is
/// never a better target than the one the name had. An edge of `early` goes only with a node
/// that is not in `all`, or when a type that came back takes the place of its stub.
fn keep_early(
    early: (Vec<Vec<Node>>, Vec<Vec<Edge>>),
    all: (Vec<Vec<Node>>, Vec<Vec<Edge>>),
) -> (Vec<Vec<Node>>, Vec<Vec<Edge>>) {
    type Link = (Text, Text, Relation, Loc);
    fn link(e: &Edge) -> Link {
        let at = e.source_location;
        (e.source, e.target, e.relation, at)
    }
    let (early_nodes, mut edges) = early;
    let (mut nodes, mut new) = all;
    let node: HashMap<&str, &Node> = (nodes.iter().flatten())
        .map(|n| (n.id.as_str(), n))
        .collect();
    // The site of an edge: what a source names in a line, whatever the name binds to.
    let site = |e: &Edge| {
        let label = node.get(e.target.as_str()).map_or("", |n| &n.label);
        let name = label.strip_suffix("()").unwrap_or(label);
        let name = name.rsplit('.').next().unwrap_or(name).into();
        (e.source, name, e.relation, e.source_location)
    };
    // Sized at once: a set that grows holds its old table too.
    let mut in_all: HashSet<Link> =
        HashSet::with_capacity_and_hasher(new.iter().map(Vec::len).sum(), Default::default());
    in_all.extend(new.iter().flatten().map(link));
    let mut lost: HashSet<Link> = HashSet::default();
    for part in &mut edges {
        part.retain(|e| {
            let same = in_all.contains(&link(e));
            let back = !same
                && node.contains_key(e.source.as_str())
                && (node.get(e.target.as_str())).is_some_and(|n| !n.source_file.is_empty());
            if back {
                lost.insert(site(e));
            }
            same || back
        });
    }
    drop(in_all);
    let mut had: HashSet<Link> =
        HashSet::with_capacity_and_hasher(edges.iter().map(Vec::len).sum(), Default::default());
    had.extend(edges.iter().flatten().map(link));
    for part in &mut new {
        part.retain(|e| !had.contains(&link(e)) && !lost.contains(&site(e)));
    }
    edges.extend(new);
    // The stubs only a tie made.
    let old: HashSet<&str> = (early_nodes.iter().flatten())
        .map(|n| n.id.as_str())
        .collect();
    let used: HashSet<&str> = (edges.iter().flatten())
        .flat_map(|e| [e.source.as_str(), e.target.as_str()])
        .collect();
    for part in &mut nodes {
        part.retain(|n| {
            !n.source_file.is_empty() || old.contains(n.id.as_str()) || used.contains(n.id.as_str())
        });
    }
    (nodes, edges)
}

/// `few` as a part of its own, without the edges on a pair that `edges` links. The set is of the
/// pairs of `few`: one of every edge's pair was the peak of a Python corpus (#764).
fn push_unlinked(edges: &mut Vec<Vec<Edge>>, mut few: Vec<Edge>) {
    if few.is_empty() {
        return;
    }
    let mut open: HashSet<(Text, Text)> = few.iter().map(|e| (e.source, e.target)).collect();
    for e in edges.iter().flatten() {
        open.remove(&(e.source, e.target));
    }
    few.retain(|e| open.contains(&(e.source, e.target)));
    edges.push(few);
}

/// What the type references of one run of files bind to; [`TypeRefs::join`] puts the runs
/// together in file order, so the result is that of one walk over all files.
#[derive(Default)]
struct TypeRefs {
    inherit: Vec<Edge>,
    /// D-248: added last, to the pairs that no other edge links.
    py_uses: Vec<Edge>,
    /// (type, base, whether a base it already has is left out)
    supers: Vec<(String, String, bool)>,
    open_super: HashSet<String>,
    edged_super: HashSet<String>,
    /// D-392: the C# types with a base no C# name lookup from there finds.
    cs_unsure: HashSet<String>,
    /// #930: C# type, `TypeRef::qual` and name of a base -> what it binds to, "" for none
    cs_bases: HashMap<[Text; 3], Text>,
    /// 0gc.95 (D-144): the traits a PHP type uses, for `php_trait_methods`.
    php_traits: Vec<(String, String)>,
    /// D-361: (class, base) where the source itself names the base.
    named_bases: HashSet<Key2>,
    stubs: Vec<Node>,
    stub_seen: HashSet<String>,
    /// D-247: the stub a Rust file's capitalised `use`d name got, by (file, the module node's
    /// id); and the module nodes something else reaches.
    rs_use_stub: HashMap<Key2, String>,
    rs_use_kept: HashSet<String>,
    groovy_ref: HashMap<Key2, String>,
    /// D-195: the stubs of Groovy references, which an `import` of the same name shares.
    groovy_stubs: HashSet<String>,
}

impl TypeRefs {
    fn join(parts: Vec<TypeRefs>) -> TypeRefs {
        let mut all = TypeRefs::default();
        // Upstream draws no second mixin edge between two Ruby constants.
        let mut mixed: HashSet<(String, String)> = HashSet::default();
        for p in parts {
            all.inherit.extend(p.inherit.into_iter().filter(|e| {
                e.relation.as_str() != "mixes_in"
                    || langfamily::of(e.source_file.as_str()) != "ruby"
                    || mixed.insert((e.source.to_string(), e.target.to_string()))
            }));
            all.py_uses.extend(p.py_uses);
            all.supers.extend(p.supers);
            all.open_super.extend(p.open_super);
            all.edged_super.extend(p.edged_super);
            all.cs_unsure.extend(p.cs_unsure);
            all.cs_bases.extend(p.cs_bases);
            all.php_traits.extend(p.php_traits);
            all.named_bases.extend(p.named_bases);
            for n in p.stubs {
                if all.stub_seen.insert(n.id.to_string()) {
                    all.stubs.push(n);
                }
            }
            all.rs_use_stub.extend(p.rs_use_stub);
            all.rs_use_kept.extend(p.rs_use_kept);
            for (k, v) in p.groovy_ref {
                all.groovy_ref.entry(k).or_insert(v);
            }
            all.groovy_stubs.extend(p.groovy_stubs);
        }
        all
    }
}

/// `items` in at most `workers` runs of about the same total `weight`, in order.
pub(super) fn runs<T>(items: &[T], workers: usize, weight: impl Fn(&T) -> usize) -> Vec<&[T]> {
    let per_run = items.iter().map(&weight).sum::<usize>() / workers.max(1) + 1;
    let mut runs = Vec::new();
    let (mut lo, mut n) = (0, 0);
    for (hi, r) in items.iter().enumerate() {
        n += weight(r);
        if n >= per_run || hi + 1 == items.len() {
            runs.push(&items[lo..=hi]);
            (lo, n) = (hi + 1, 0);
        }
    }
    runs
}

/// `f` of each run on a thread of its own, the answers in the order of the runs.
pub(super) fn side_by_side<T: Sync, R: Send>(
    runs: &[&[T]],
    f: impl Fn(&[T]) -> R + Sync,
) -> Vec<R> {
    let f = &f;
    std::thread::scope(|s| {
        let handles: Vec<_> = runs.iter().map(|&run| spawn(s, move || f(run))).collect();
        handles.into_iter().map(joined).collect()
    })
}

/// `f` on a resolve thread.
pub(super) fn spawn<'scope, T: Send + 'scope>(
    s: &'scope Scope<'scope, '_>,
    f: impl FnOnce() -> T + Send + 'scope,
) -> ScopedJoinHandle<'scope, T> {
    std::thread::Builder::new()
        .stack_size(crate::STACK_BYTES)
        .spawn_scoped(s, f)
        .expect("spawn a resolve thread")
}

/// The answer of a resolve thread; its panic goes on here.
pub(super) fn joined<T>(h: ScopedJoinHandle<'_, T>) -> T {
    h.join().unwrap_or_else(|e| std::panic::resume_unwind(e))
}

/// owner, name -> the ids of the method defs.
fn def_methods(results: &[Cow<'_, Result>], owner: &HashMap<Text, Text>) -> NamesIn {
    let mut methods = NamesIn::default();
    for r in results {
        for d in &r.defs {
            let o = text(owner, &d.id);
            if o.is_empty() {
                continue;
            }
            let ms = (methods.entry(o.into()).or_default().entry(d.name)).or_default();
            if !contains(ms, &d.id) {
                ms.push(d.id);
            }
        }
    }
    methods
}

/// [`resolve_parts`] with every fact of `results`.
fn resolve_all(
    mut results: Vec<Cow<'_, Result>>,
    files: &[String],
    workers: usize,
) -> (Vec<Vec<Node>>, Vec<Vec<Edge>>) {
    // A pass that rewrites results starts again, without the vector it replaces (#764). A few
    // rounds settle what an extractor wrote. A cache that holds one path twice never settles: both
    // nodes take the same salt again, so the rounds end.
    for _ in 0..MAX_ROUNDS {
        let Some(fixed) = super::idsalt::salt_file_collisions(&results)
            .or_else(|| super::idsalt::merge_cs_partials(&results))
        else {
            break;
        };
        results = fixed;
    }
    // D-128: only the first overload of a Java method is a def; calls move to theirs below.
    let jovl = java_overloads(&results);
    let jlater = java_later(&jovl);
    // These two only remove defs, which no pass above reads: no new start.
    if let Some(fixed) = java_without_later(&results, &jlater) {
        results = fixed;
    }
    while let Some(fixed) = php_without_stubs(&results) {
        results = fixed;
    }
    let results = &results[..];
    std::thread::scope(|s| resolve_scoped(s, results, files, workers, jovl, jlater))
}

/// [`resolve_all`] once no pass rewrites `results`; `s` is for the threads it does not wait for
/// at once.
fn resolve_scoped<'scope, 'env: 'scope, 'a: 'env>(
    s: &'scope Scope<'scope, 'env>,
    results: &'env [Cow<'a, Result>],
    files: &'env [String],
    workers: usize,
    jovl: Overloads,
    jlater: HashSet<String>,
) -> (Vec<Vec<Node>>, Vec<Vec<Edge>>) {
    // These read `results` alone: beside the indexes below.
    let cpp = spawn(s, || CppTypes::new(results));
    let owned = spawn(s, || {
        let owner = def_owners(results);
        let methods = def_methods(results, &owner);
        (owner, methods)
    });
    // D-480: a `.css` file that gave no node is no import target.
    let is_css = |f: &str| lang_ext(f).eq_ignore_ascii_case(".css");
    let css: HashSet<&str> = results
        .iter()
        .filter(|r| is_css(&r.file))
        .map(|r| r.file.as_str())
        .collect();
    let mut corpus: Corpus = files
        .iter()
        .filter(|f| !is_css(f) || css.contains(f.as_str()))
        .cloned()
        .collect();
    for line in results.iter().flat_map(|r| &r.js_workspaces) {
        corpus.workspaces.add(line);
    }
    corpus.shell = results
        .iter()
        .filter(|r| r.sh_script)
        .map(|r| r.file.clone())
        .collect();
    let rs_crates = RsCrates::new(results, &corpus);
    let fids = FileIds::new(results);

    let mut quals = def_qualifiers(results);
    let (owner, mut methods) = joined(owned);

    // The methods of an interface have a node and a `contains` edge but no def, so no call binds
    // to them by name; a receiver of a known type finds them here.
    let mut typed_methods = methods.clone();
    for r in results {
        let label: HashMap<&str, &str> = r
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n.label.as_str()))
            .collect();
        for e in r
            .edges
            .iter()
            .filter(|e| e.relation == Relation::CONTAINS || e.relation == Relation::METHOD)
        {
            if let (Some(ls), Some(lt)) =
                (label.get(e.source.as_str()), label.get(e.target.as_str()))
                && let Some(name) = lt
                    .strip_prefix(ls)
                    .and_then(|x| x.strip_prefix('.'))
                    .and_then(|x| x.strip_suffix("()"))
            {
                let ms = typed_methods.entry(e.source).or_default();
                let ms = ms.entry(name.into()).or_default();
                if !contains(ms, &e.target) && !jlater.contains(e.target.as_str()) {
                    ms.push(e.target);
                }
                // #927: a class that `php_without_stubs` left without defs keeps its `$this->m()`.
                if langfamily::of(&r.file) == "php" {
                    let ms = methods.entry(e.source).or_default();
                    let ms = ms.entry(name.into()).or_default();
                    if !contains(ms, &e.target) {
                        ms.push(e.target);
                    }
                }
            }
        }
    }

    // D-414: a Rust method of an `impl` away from its type is one of that type too.
    let outside = rs_crates.outside_methods(&corpus);
    if !outside.is_empty() {
        let mut types: HashMap<(&str, &str), Vec<&str>> = HashMap::default();
        for r in results.iter().filter(|r| has_ext(&r.file, ".rs")) {
            for d in r.defs.iter().filter(|d| text(&owner, &d.id).is_empty()) {
                types
                    .entry((r.file.as_str(), d.name.as_str()))
                    .or_default()
                    .push(&d.id);
            }
        }
        for (file, ty, name, id) in &outside {
            if let Some([cls]) = types.get(&(file.as_str(), ty.as_str())).map(Vec::as_slice) {
                let ms = typed_methods.entry((*cls).into()).or_default();
                let ms = ms.entry(name.into()).or_default();
                if !contains(ms, id) {
                    ms.push(id.into());
                }
            }
        }
        let all = typed_methods.values_mut().flat_map(HashMap::values_mut);
        for ms in all.filter(|ms| ms.len() > 1) {
            if let Some(one) = rs_crates.inherent_of(ms) {
                *ms = vec![one];
            }
        }
    }

    // Definitions by name (global) and by file and name (local); each definition's file.
    let mut global: HashMap<Text, Vec<Text>> = HashMap::default();
    let mut local: NamesIn = HashMap::default();
    let mut id_file: HashMap<Text, Text> = HashMap::default();
    // Concrete-only indexes, kept for names that have a bodiless declaration.
    let mut local_c: NamesIn = HashMap::default();
    let mut global_c: HashMap<Text, Vec<Text>> = HashMap::default();
    // Go interface method id -> its interface: a receiver binds to it only by that name.
    let mut abs_go: HashMap<Text, Text> = HashMap::default();
    // Go file -> the name in its `package` clause.
    let go_pkg_of: HashMap<String, String> = results
        .iter()
        .filter(|r| !r.go_pkg.is_empty())
        .map(|r| (r.file.clone(), r.go_pkg.clone()))
        .collect();
    let mut value: HashSet<Text> = HashSet::default();
    let mut nested: HashSet<Text> = HashSet::default();
    // D-394: see `Def::inner`, `Def::is_static` and `Def::extension`.
    let mut kt_inner: HashSet<&str> = HashSet::default();
    let mut kt_static: HashSet<&str> = HashSet::default();
    let mut js_instance: HashSet<&str> = HashSet::default();
    let mut kt_ext: HashSet<&str> = HashSet::default();
    let mut private: HashSet<&str> = HashSet::default();
    let mut py_stubs: HashSet<Text> = HashSet::default();
    // D-235: the nested members of the Python classes by name. `local` and `global` leave them
    // out: a name alone reaches none, and one there would tie with the top-level definition meant.
    let mut inner: HashMap<Text, Vec<Text>> = HashMap::default();
    let mut export: HashSet<Text> = HashSet::default();
    {
        let mut abstract_: HashSet<&str> = HashSet::default();
        for r in results {
            for d in &r.defs {
                if d.is_abstract {
                    abstract_.insert(&d.name);
                }
            }
        }
        for r in results {
            for d in &r.defs {
                if d.inner {
                    kt_inner.insert(&d.id);
                }
                if d.is_static {
                    kt_static.insert(&d.id);
                }
                if d.is_instance {
                    js_instance.insert(&d.id);
                }
                if d.extension {
                    kt_ext.insert(&d.id);
                }
                if d.private {
                    private.insert(&d.id);
                }
                // D-242: nor does one reach the members of a Java anonymous class; D-394: nor a
                // nested Kotlin type or its members.
                if d.no_rival() || d.nested && has_ext(&d.file, ".java") {
                    id_file.insert(d.id, d.file);
                    nested.insert(d.id);
                    if d.is_abstract {
                        py_stubs.insert(d.id);
                    }
                    if has_ext(&d.file, ".py") {
                        let v = inner.entry(d.name).or_default();
                        if !contains(v, &d.id) {
                            v.push(d.id);
                        }
                    }
                    continue;
                }
                // One definition in both branches of an #ifdef is one candidate. Only an id seen
                // before is looked for: a file can have 100,000 definitions of one name.
                let seen = id_file.insert(d.id, d.file).is_some();
                let l = (local.entry(d.file).or_default().entry(d.name)).or_default();
                if !seen || !contains(l, &d.id) {
                    l.push(d.id);
                    global.entry(d.name).or_default().push(d.id);
                }
                if d.is_abstract && !d.owner.is_empty() && has_ext(&d.file, ".go") {
                    abs_go.insert(d.id, d.owner);
                }
                if d.value {
                    value.insert(d.id);
                }
                if d.nested {
                    nested.insert(d.id);
                }
                if d.export {
                    export.insert(d.id);
                }
                if !d.is_abstract && abstract_.contains(d.name.as_str()) {
                    let lc = (local_c.entry(d.file).or_default().entry(d.name)).or_default();
                    if !contains(lc, &d.id) {
                        lc.push(d.id);
                        global_c.entry(d.name).or_default().push(d.id);
                    }
                }
            }
        }
    }

    // D-394: the types nested in a Java type, which have no def, by owner and name.
    let mut java_types = NamesIn::default();
    {
        let anon = anon_ids(results);
        for r in results.iter().filter(|r| has_ext(&r.file, ".java")) {
            let label: HashMap<&str, &str> = (r.nodes.iter())
                .map(|n| (n.id.as_str(), n.label.as_str()))
                .collect();
            for e in r.edges.iter().filter(|e| e.relation == Relation::CONTAINS) {
                if let Some(l) = label.get(e.target.as_str()).filter(|l| !l.ends_with(')'))
                    && !id_file.contains_key(e.target.as_str())
                    && !anon.contains(e.target.as_str())
                {
                    let v = java_types.entry(e.source).or_default();
                    v.entry((*l).into()).or_default().push(e.target);
                }
            }
        }
    }

    // D-263: the Go methods with type parameters of their own by name; `global` leaves them out.
    let mut go_generics: HashMap<Text, Vec<Text>> = HashMap::default();
    for r in results {
        for [id, _, name] in r.go_generics.iter().filter_map(|g| go_generic(g)) {
            id_file.insert(id.into(), (&r.file).into());
            go_generics.entry(name.into()).or_default().push(id.into());
        }
    }

    // D-235: a method declared in the class body and again under an `if` of it is an ordinary one.
    for r in results.iter().filter(|r| has_ext(&r.file, ".py")) {
        for d in &r.defs {
            if !d.nested {
                nested.remove(d.id.as_str());
            }
            if !d.is_abstract {
                py_stubs.remove(d.id.as_str());
            }
        }
    }

    // Go import path -> the files of that package.
    let mut go_mods: BTreeMap<String, String> = BTreeMap::new();
    for r in results {
        for (dir, m) in &r.go_mods {
            go_mods.insert(dir.clone(), m.clone());
        }
    }
    // Go file -> the name in its `package` clause.
    let go_pkg_of: HashMap<String, String> = results
        .iter()
        .filter(|r| !r.go_pkg.is_empty())
        .map(|r| (r.file.clone(), r.go_pkg.clone()))
        .collect();
    // `go_pkgs` is what a receiver type is looked up in, so it has no test files; `go_imp` is
    // what an import reaches, D-175: test files too (upstream extract.py:14985-15009).
    let mut go_pkgs: HashMap<String, Vec<String>> = HashMap::default();
    let mut go_imp: HashMap<String, Vec<String>> = HashMap::default();
    for f in files {
        if go_mods.is_empty() || !has_ext(f, ".go") {
            continue;
        }
        let pkg = path::dir(f);
        let dir = go_mod_dir(&go_mods, f);
        if !dir.is_empty() {
            let rel: &str = if dir != "." {
                pkg.strip_prefix(dir.as_str()).unwrap_or(pkg.as_str())
            } else {
                pkg.as_str()
            };
            let ip = path::join(&[&go_mods[&dir], rel]);
            if !f.ends_with("_test.go") {
                go_pkgs.entry(ip.clone()).or_default().push(f.clone());
            }
            go_imp.entry(ip).or_default().push(f.clone());
        }
    }

    // graphify-rs-0gc.24 (D-097): a Java or Kotlin import of `pkg.Type` that names exactly one
    // top-level type of the corpus. `jvm_imp` is (file, simple name) -> type id; the edges are
    // the file's `imports` of the type and of the type's .java file.
    let mut jvm_imp: HashMap<Key2, String> = HashMap::default();
    let mut jvm_hit: HashSet<Key2> = HashSet::default();
    let mut jvm_edges: Vec<Edge> = Vec::new();
    // The top-level types of the Java and Kotlin files by `pkg.Type`.
    let mut fqn: HashMap<String, Vec<String>> = HashMap::default();
    // D-195: the Groovy import edges, each with its target or the (file, name) of the bare
    // reference whose target it takes.
    let mut groovy_imps: Vec<(Edge, Option<String>, Key2)> = Vec::new();
    {
        // D-195: the types by simple name with their file and line, for a Groovy import.
        let mut simple: HashMap<String, Vec<(&str, &Result, Loc)>> = HashMap::default();
        let groovy = |f: &str| matches!(lang_ext(f), ".groovy" | ".gradle");
        for r in results
            .iter()
            .filter(|r| is_jvm(&r.file) || groovy(&r.file))
        {
            let label: HashMap<&str, &Node> = r.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
            for d in (r.defs.iter()).filter(|d| d.owner.is_empty() && !d.nested) {
                if let Some(n) = label.get(d.id.as_str()).filter(|n| n.label == d.name) {
                    // A Java or Kotlin import of a Groovy type is not given the file edge.
                    if is_jvm(&r.file) {
                        fqn.entry(jvm_fqn(r, &d.name))
                            .or_default()
                            .push(d.id.to_string());
                    }
                    let at = crate::model::loc_of(&n.source_location);
                    simple
                        .entry(d.name.to_string())
                        .or_default()
                        .push((d.id.as_str(), r, at));
                }
            }
        }
        // D-195: a Groovy `import a.b.T` is the id `T` (`_import_java`), which upstream resolves
        // through the declared ids first: the node the file's own bare reference to `T` creates
        // or binds (the edge is added once the references are resolved). Else the alias index
        // of `build.py` names the one file of the corpus whose stem is `T` (the file itself, or
        // a file of another known language family, binds nothing), else a type `T` defined
        // after a reference to it in its own file. The one type `T` of the corpus comes before
        // the file stem when any JVM file references `T` without a definition of it. Any other is an external node. A repeated
        // import of one target keeps the last line.
        let mut by_stem: HashMap<String, Vec<(&str, &str)>> = HashMap::default();
        for n in results.iter().flat_map(|r| &r.nodes) {
            if !n.source_file.is_empty() && n.label == path::base(&n.source_file) {
                by_stem
                    .entry(make_id(&[&stem_name(&n.source_file)]))
                    .or_default()
                    .push((&n.source_file, &n.id));
            }
        }
        // The names that a JVM file references and does not define: upstream has a corpus-wide
        // stub of each, which it rewires to the one type, and every import of the name with it.
        let mut stubbed: HashSet<&str> = HashSet::default();
        for r in results
            .iter()
            .filter(|r| is_jvm(&r.file) || groovy(&r.file))
        {
            let own: HashSet<&str> = r.defs.iter().map(|d| d.name.as_str()).collect();
            stubbed.extend(
                r.type_refs
                    .iter()
                    .filter(|t| t.qual.is_empty() && !own.contains(t.name.as_str()))
                    .map(|t| t.name.as_str()),
            );
        }
        for r in results.iter().filter(|r| groovy(&r.file)) {
            for im in r.imps.iter().filter(|im| im.dynamic == 0) {
                let name = im.spec.rsplit('.').next().unwrap_or_default();
                let stem = by_stem
                    .get(&make_id(&[name]))
                    .map_or(&[][..], Vec::as_slice);
                let defs = simple.get(name).map_or(&[][..], Vec::as_slice);
                let own_ref = r.type_refs.iter().any(|t| t.bare && t.name == name);
                let target = match (stem, defs) {
                    _ if own_ref => None,
                    (_, [(id, d, _)]) if d.file != r.file && stubbed.contains(name) => {
                        Some((*id).to_string())
                    }
                    ([(f, _)], _) if *f == r.file => {
                        jvm_hit.insert(k2(&r.file, &im.spec));
                        continue;
                    }
                    ([(f, id)], _) if !corpus.cross(f, &r.file) => Some((*id).to_string()),
                    (_, [(id, d, at)])
                        if d.type_refs.iter().any(|t| t.name == name && t.loc < *at) =>
                    {
                        Some((*id).to_string())
                    }
                    _ => continue,
                };
                jvm_hit.insert(k2(&r.file, &im.spec));
                groovy_imps.push((
                    Edge {
                        source: (&im.file_id).into(),
                        relation: Relation::IMPORTS,
                        confidence: Confidence::EXTRACTED,
                        source_file: file_of(&im.file),
                        source_location: im.loc,
                        ..Edge::default()
                    },
                    target,
                    k2(&r.file, name),
                ));
            }
        }
        for r in results.iter().filter(|r| is_jvm(&r.file)) {
            let mut files: HashSet<&str> = HashSet::default();
            for im in r.imps.iter().filter(|im| im.dynamic == 0) {
                let [id] = ids(&fqn, &im.spec) else { continue };
                let tf = text(&id_file, id);
                if tf == r.file {
                    continue;
                }
                let name = im.spec.rsplit('.').next().unwrap_or_default();
                jvm_imp.insert(k2(&r.file, name), id.clone());
                for alias in &im.binds {
                    jvm_imp.insert(k2(&r.file, alias), id.clone());
                }
                jvm_hit.insert(k2(&r.file, &im.spec));
                let mut edge = |target: String| {
                    jvm_edges.push(Edge {
                        source: (&im.file_id).into(),
                        target: target.into(),
                        relation: Relation::IMPORTS,
                        confidence: Confidence::EXTRACTED,
                        source_file: file_of(&im.file),
                        source_location: im.loc,
                        ..Edge::default()
                    });
                };
                edge(id.clone());
                if has_ext(tf, ".java") && files.insert(tf) {
                    edge(fids.of(tf));
                }
            }
        }
    }

    // The corpus files of each import, the per-file lists the calls read, and which imports
    // are external.
    let mut imp_targets: HashMap<String, Vec<Vec<String>>> = HashMap::default();
    let mut external: HashMap<Key2, bool> = HashMap::default();
    let mut sh_sources: HashMap<&str, Vec<String>> = HashMap::default();
    let mut sh_maybe: HashMap<&str, Vec<String>> = HashMap::default();
    let mut sh_found: HashMap<&str, Vec<String>> = HashMap::default();
    let mut go_targets: HashMap<Key2, Vec<String>> = HashMap::default();
    // The import edge's own cache: `go_targets` must stay test-free for the lookups below.
    let mut go_targets_imp: HashMap<Key2, Vec<String>> = HashMap::default();
    // #380: a Go file -> the directories of the packages it dot-imports.
    let mut go_dots: HashMap<&str, BTreeSet<String>> = HashMap::default();
    let node_ids: OnceCell<HashSet<&str>> = OnceCell::new();
    let ps_files = OnceCell::new();
    let mut targets: Vec<Vec<Vec<String>>> = Vec::with_capacity(results.len());
    for r in results {
        let mut per = Vec::with_capacity(r.imps.len());
        let ps = langfamily::of(&r.file) == "powershell";
        for im in &r.imps {
            let mut t = import_targets(im, &corpus, &go_pkgs, &go_mods, &mut go_targets);
            let ps_module = ps
                .then(|| {
                    ps_files
                        .get_or_init(|| PsFiles::new(results))
                        .module(&im.spec)
                })
                .flatten();
            match ps_module {
                Some((f, _)) if f == r.file => {
                    jvm_hit.insert(k2(&r.file, &im.spec));
                }
                Some((f, true)) => t.push(f.to_string()),
                _ => {}
            }
            // Only the Go import edge reaches test files (D-175); the call evidence does not.
            let mut te = if has_ext(&im.file, ".go") {
                import_targets(im, &corpus, &go_imp, &go_mods, &mut go_targets_imp)
            } else {
                t.clone()
            };
            external.insert(k2(&im.file, &im.spec), te.is_empty());
            if corpus.family(&r.file) == "shell" {
                let pat = im.spec.strip_prefix("$/").unwrap_or("");
                // A `$` in it: one of these files, and which is not known.
                let of = if pat.contains('$') {
                    &mut sh_maybe
                } else {
                    &mut sh_sources
                };
                let of = of.entry(r.file.as_str()).or_default();
                of.extend(t.iter().cloned());
                if let Some(path) = pat.strip_prefix("./").filter(|p| !p.contains(['*', '$'])) {
                    of.extend(Some(path.to_string()).filter(|p| corpus.contains(p)));
                } else if pat.contains(['*', '$']) {
                    let found = sh_found.entry(pat);
                    of.extend(found.or_insert_with(|| corpus.scripts(pat)).iter().cloned());
                } else if t.is_empty() {
                    // `. "$ROOT/lib/api.sh"`: the one script of that name, or of that path.
                    let named = corpus.named(&path::base(&im.spec)).iter();
                    let mut named: Vec<_> = named.filter(|f| corpus.family(f) == "shell").collect();
                    if let (2.., Some((_, tail))) = (named.len(), im.spec.split_once('/')) {
                        named.retain(|f| {
                            (f.strip_suffix(tail)).is_some_and(|d| d.is_empty() || d.ends_with('/'))
                        });
                    }
                    if let [f] = named[..] {
                        of.push(f.clone());
                    }
                }
            }
            if has_ext(&im.file, ".go") && im.binds == ["."] {
                go_dots
                    .entry(r.file.as_str())
                    .or_default()
                    .extend(t.iter().map(|f| path::dir(f)));
            }
            // function import() runs late
            if !t.is_empty()
                && (im.dynamic == 0
                    || (im.dynamic == DYN_DEFERRED && im.file_id == fids.of(&im.file)))
            {
                imp_targets
                    .entry(im.file.clone())
                    .or_default()
                    .push(t.clone());
            }
            // D-238: a header found by path suffix gets the import edge and nothing else: it is
            // set after `external` and `imp_targets`, which the calls read.
            // D-240: a workspace package likewise.
            if te.is_empty()
                && let Some((f, _)) = ps_module.filter(|(f, _)| *f != r.file)
            {
                te.push(f.to_string());
            }
            if te.is_empty() {
                let mut found = resolve_c_header(im, &corpus);
                if found.is_empty() {
                    found = workspace_target(im, &corpus);
                    // A file with no node of its id (JSON, YAML, Markdown) would lose the
                    // edge: the stub stays.
                    let id = fids.of(&found);
                    let known = || {
                        let nodes = results.iter().flat_map(|r| &r.nodes);
                        nodes.map(|n| n.id.as_str()).collect()
                    };
                    if !found.is_empty() && !node_ids.get_or_init(known).contains(id.as_str()) {
                        found.clear();
                    }
                }
                if !found.is_empty() {
                    te.push(found);
                }
            }
            per.push(te);
        }
        targets.push(per);
    }
    drop(node_ids);
    // #927: `use A\B\C;` imports the class of that full name.
    let php_types = php_types(results);
    let mut php_imps: Vec<Edge> = Vec::new();
    for r in results.iter().filter(|r| langfamily::of(&r.file) == "php") {
        let mut seen: HashSet<Text> = HashSet::default();
        for im in r.imps.iter().filter(|im| im.binds.is_empty()) {
            let [id] = php_class(&php_types, &im.spec, &r.file)[..] else {
                continue;
            };
            jvm_hit.insert(k2(&r.file, &im.spec));
            if text(&id_file, &id) != r.file && seen.insert(id) {
                php_imps.push(Edge {
                    source: (&im.file_id).into(),
                    target: id,
                    relation: Relation::IMPORTS,
                    confidence: Confidence::EXTRACTED,
                    source_file: file_of(&im.file),
                    source_location: im.loc,
                    ..Edge::default()
                });
            }
        }
    }
    // graphify-rs-0gc.5: a Rust `use` of a name that the file of its module declares: file ->
    // declaration, as upstream. A name declared twice there stays unresolved.
    let mut rs_syms: Vec<Edge> = Vec::new();
    // #932: the names among them of a module that is no file in the path (`crate`, `super`), by
    // file and path: no import of them ends on a stub.
    let mut rs_root_names: HashSet<[String; 3]> = HashSet::default();
    for r in results.iter().filter(|r| has_ext(&r.file, ".rs")) {
        let mut seen: HashSet<String> = HashSet::default();
        for im in &r.imps {
            let spec = rs_spec(&r.file, &im.spec, &corpus);
            for name in &im.names {
                let mut f = resolve_rust_path(&r.file, &format!("{spec}::{name}"), &corpus);
                let mut leaf = name.rsplit("::").next().unwrap_or(name).to_string();
                let at_root = f.is_empty() && rs_root_path(&spec);
                if at_root && let Some(at) = rs_crates.root_item(&r.file, &spec, name, &corpus) {
                    (f, leaf) = at;
                }
                if f.is_empty() || f == r.file {
                    continue;
                }
                let decl = keep(ids2(&local, &f, &leaf), |id| {
                    let o = text(&owner, id);
                    (o.is_empty() || o == fids.of(&f))
                        && !nested.contains(id)
                        && !rs_crates.mods.contains_key(id)
                });
                if decl.len() == 1 && at_root {
                    rs_root_names.insert([r.file.clone(), im.spec.clone(), name.clone()]);
                }
                if decl.len() != 1 || !seen.insert(decl[0].to_string()) {
                    continue;
                }
                rs_syms.push(Edge {
                    source: fids.of(&r.file).into(),
                    target: decl[0],
                    relation: Relation::IMPORTS_FROM,
                    confidence: Confidence::EXTRACTED,
                    source_file: file_of(&r.file),
                    source_location: im.loc,
                    ..Edge::default()
                });
            }
        }
    }
    let cs_decls: OnceLock<CsDecls> = OnceLock::new();
    let scala_packages: OnceLock<HashMap<&str, Vec<&str>>> = OnceLock::new();
    // Markdown reads nothing the import edges write: beside them.
    let (md_edges, (imp_nodes, imp_edges)) = std::thread::scope(|s| {
        let md = spawn(s, || {
            resolve_markdown(
                results,
                files,
                &corpus,
                &quals,
                [&global, &inner],
                &value,
                &owner,
            )
        });
        let i = import_edges(
            results,
            &targets,
            &jvm_hit,
            &rs_root_names,
            &corpus,
            &cs_decls,
        );
        (joined(md), i)
    });
    drop(targets);
    // A Python module gives a name it imports to its own importers.
    let mut reexports: HashMap<Key2, Vec<&ImportAlias>> = HashMap::default();
    let mut in_body: HashMap<Key2, Vec<&ImportAlias>> = HashMap::default();
    let mut py_imps: HashMap<&str, &[Imp]> = HashMap::default();
    let mut py_plain: HashMap<(&str, &str), Vec<&Imp>> = HashMap::default();
    let mut classes: HashSet<&str> = HashSet::default();
    for r in results {
        for a in &r.import_aliases {
            if !a.in_func {
                reexports.entry(k2(&r.file, &a.local)).or_default().push(a);
            } else {
                let all = in_body.entry(k2(&r.file, &a.local)).or_default();
                // Each test function of a file can have the same import.
                let same = |b: &&ImportAlias| b.spec == a.spec && b.imported == a.imported;
                if all.len() < MAX_NAMESAKES && !all.iter().any(same) {
                    all.push(a);
                }
            }
        }
        if has_ext(&r.file, ".py") {
            py_imps.insert(&r.file, &r.imps);
            for im in r.imps.iter().filter(|im| !im.from_import) {
                let root = im.spec.split('.').next().filter(|_| im.binds.is_empty());
                for name in root.into_iter().chain(im.binds.iter().map(String::as_str)) {
                    py_plain.entry((&r.file, name)).or_default().push(im);
                }
            }
            let not_fn = r.nodes.iter().filter(|n| !n.label.ends_with(')'));
            classes.extend(not_fn.map(|n| n.id.as_str()));
        }
    }
    // D-366: (file, name) of each Python module-level type alias, and of each other variable.
    let py_values = |kind: &str| -> HashSet<Key2> {
        results
            .iter()
            .flat_map(|r| {
                (r.nodes.iter())
                    .filter(|n| n.attributes.get(PY_VALUE).is_some_and(|v| v == kind))
                    .map(|n| k2(&r.file, &n.label))
            })
            .collect()
    };
    // #679: an object is a variable too.
    let (py_alias, mut py_vars) = (py_values("alias"), py_values("var"));
    let mut py_objects = py_values("object");
    py_vars.extend(py_objects.iter().cloned());
    // D-368: an import of the submodule, or of a module in it, puts the module in place of the
    // object, whichever file has the import.
    if !py_objects.is_empty() {
        let loaded: HashSet<String> = (results.iter())
            .filter(|r| has_ext(&r.file, ".py"))
            .flat_map(|r| {
                let inner = r.import_aliases.iter().filter(|a| a.in_func);
                (r.imps.iter().map(|i| &i.spec))
                    .chain(inner.map(|a| &a.spec))
                    .map(|spec| resolve_py_module(&r.file, spec, &corpus))
            })
            .collect();
        py_objects.retain(|[file, name]| {
            let sub = path::join(&[&path::dir(file), name]);
            let inside = format!("{sub}/");
            !(loaded.iter()).any(|m| py_stem(m) == Some(&sub) || m.starts_with(&inside))
        });
    }
    let py = Py {
        corpus: &corpus,
        local: &local,
        owner: &owner,
        reexports: &reexports,
        in_body: &in_body,
        methods: &typed_methods,
        nested: &nested,
        classes: &classes,
        imps: &py_imps,
        plain: &py_plain,
        objects: &py_objects,
        root_names: &OnceLock::new(),
        followed: &Mutex::default(),
        elsewhere: &Mutex::default(),
        stars: &Mutex::default(),
    };
    let (guided, resolved) = resolve_import_guided(results, &id_file, py);

    // Upstream indexes all nodes, not defs (Go `newIndex`).
    let mut new_ids: HashMap<Text, Vec<Text>> = HashMap::default();
    let mut new_file: HashMap<Text, Text> = HashMap::default();
    let mut new_pos: HashMap<Text, usize> = HashMap::default();
    let mut new_here: NamesIn = HashMap::default();
    let mut new_callers: HashSet<String> = HashSet::default();
    {
        let mut names: HashSet<&str> = HashSet::default();
        for r in results {
            if let Some(k) = r.call_text.iter().position(|t| t == JS_NEW_RECV)
                && k > 0
            {
                for n in &r.calls {
                    if n.recv as usize == k {
                        names.insert(&r.call_text[n.callee as usize]);
                        new_callers.insert(r.call_text[n.caller_id as usize].clone());
                    }
                }
            }
        }
        for r in results {
            if !js_like(&r.file) {
                continue;
            }
            // member labels carry the owner
            for d in &r.defs {
                if names.contains(d.name.as_str()) && !new_file.contains_key(d.id.as_str()) {
                    new_ids.entry(d.name).or_default().push(d.id);
                    new_here
                        .entry((&r.file).into())
                        .or_default()
                        .entry(d.name)
                        .or_default()
                        .push(d.id);
                    new_file.insert(d.id, (&r.file).into());
                }
            }
            for (i, n) in r.nodes.iter().enumerate() {
                if new_file.contains_key(n.id.as_str()) {
                    new_pos.insert(n.id, i);
                } else if n.file_type != "rationale" {
                    let l = n.label.trim_matches(['(', ')']).trim_start_matches('.');
                    if names.contains(l) {
                        new_ids.entry(l.into()).or_default().push(n.id);
                        new_here
                            .entry((&r.file).into())
                            .or_default()
                            .entry(l.into())
                            .or_default()
                            .push(n.id);
                        new_file.insert(n.id, (&r.file).into());
                        new_pos.insert(n.id, i);
                    }
                }
            }
        }
    }

    // Inheritance: a declared supertype name binds the way a call does.
    let mut jm = JsMods::new(results, &corpus, &local, &id_file);
    let (js_alias, ws_names) = jm.names(workers);
    // Every node id, true for a function; made for the first reference.
    let node_fn: OnceLock<HashMap<&str, bool>> = OnceLock::new();
    let node = |id: &str| -> Option<bool> {
        node_fn
            .get_or_init(|| {
                let mut m = HashMap::default();
                for r in results {
                    for n in &r.nodes {
                        // #667: a Python value (D-265) holds no id against a stub or a definition;
                        // `drop_taken_py_values` drops it where one of them takes its id.
                        if !n.attributes.contains_key(PY_VALUE) {
                            m.insert(n.id.as_str(), n.label.ends_with(')'));
                        }
                    }
                }
                m
            })
            .get(id)
            .copied()
    };
    let is_type = |id: &str| !node(id).unwrap_or(false) && !value.contains(id);
    // D-197: the module nodes a Rust file's `use` declarations make (`use libc::c_int` is `c_int`).
    let rs_use_ids: HashMap<&str, HashSet<String>> = results
        .iter()
        .filter(|r| has_ext(&r.file, ".rs"))
        .map(|r| {
            let ids = r
                .imps
                .iter()
                .flat_map(|im| &im.up)
                .map(|u| make_id(&[u.split('\t').next().unwrap_or_default()]))
                .collect();
            (r.file.as_str(), ids)
        })
        .collect();
    let mut cpp = joined(cpp);
    cpp.index_ns_fns(global.iter().flat_map(|(name, ids)| {
        ids.iter().map(|id| {
            (
                name.as_str(),
                id.as_str(),
                text(&owner, id),
                text(&id_file, id),
            )
        })
    }));
    let cpp = cpp;
    let c_includes: Mutex<Option<CIncludes>> = Mutex::new(None);
    // Files of plain C: upstream makes no type node for them, so none is a reference target.
    let plain_c: HashSet<&str> = results
        .iter()
        .filter(|r| r.plain_c)
        .map(|r| r.file.as_str())
        .collect();
    // Names used as a base type: a stub for one is never bound to a function.
    // Upstream `_is_type_like_definition`: every sourced code node whose label has no `(` and no
    // `.` is one (a struct field too), by its label without punctuation.
    let type_like: OnceLock<HashMap<String, Vec<(&str, &str)>>> = OnceLock::new();
    let qual_index = OnceLock::new();
    let rb_consts: OnceLock<RbConsts> = OnceLock::new();
    // #869: the namespace of each PHP type that has one.
    let php_ns: OnceLock<HashMap<&str, &str>> = OnceLock::new();
    let kt_class = kt_classes(results.iter().map(|r| &**r));
    // D-394: the superclass of each Kotlin and Java type, as its name is written there; and D-162:
    // by Java file and place, what each type reference written with a qualifier names, "" outside
    // the corpus.
    type JavaPaths<'a> = HashMap<&'a str, HashMap<usize, String>>;
    let java_nested: HashSet<Text> = java_types
        .values()
        .flat_map(HashMap::keys)
        .copied()
        .collect();
    let kt_bases: OnceLock<(HashMap<String, Vec<String>>, JavaPaths<'_>)> = OnceLock::new();
    // The type `n` that `k`, or a type it inherits from (`bases`), declares.
    let kt_on = |bases: &HashMap<String, Vec<String>>, k: &str, n: &str| {
        let (none, open) = (HashSet::default(), HashSet::default());
        let sets = [&nested, &none];
        let id = self_target_where(k, n, false, &methods, bases, &open, sets, &is_type);
        if !id.is_empty() || java_types.is_empty() {
            return id;
        }
        self_target(k, n, false, &java_types, bases, &open, sets)
    };
    let kt_bases_of = || {
        // The top-level types that `fqn` leaves out: Groovy and Scala ones.
        let mut other: HashMap<String, Vec<String>> = HashMap::default();
        for r in (results.iter()).filter(|r| langfamily::of(&r.file) == "jvm" && !is_jvm(&r.file)) {
            // Of a Scala file with several clauses, the one a type is in is not recorded.
            let tags = r.java_ovl.iter().filter_map(|s| s.strip_prefix("p "));
            let mut pkgs: Vec<&str> = tags.collect();
            let whole = pkgs.join(".");
            pkgs.push(if whole.is_empty() { &r.go_pkg } else { &whole });
            pkgs.sort();
            pkgs.dedup();
            for d in r.defs.iter().filter(|d| is_type(&d.id)) {
                for pkg in &pkgs {
                    let name = [pkg, d.name.as_str()].join(".");
                    let all = other
                        .entry(name.trim_start_matches('.').to_string())
                        .or_default();
                    // A Scala class and its companion are one.
                    if !contains(all, &d.id) {
                        all.push(d.id.to_string());
                    }
                }
            }
        }
        let near = ImportedSet::new(&imp_targets);
        // The type or method around each Java one; one nested in a type has no def.
        let java_owner: HashMap<Text, Text> = (results.iter())
            .filter(|r| has_ext(&r.file, ".java"))
            .flat_map(|r| &r.edges)
            .filter(|e| {
                use Relation as R;
                matches!(e.relation, R::CONTAINS | R::METHOD | R::CASE_OF)
            })
            .map(|e| (e.target, e.source))
            .collect();
        // The superclasses of each type, and those with the interfaces of the Java types, where a
        // type inherits the member types of its bases in `up`.
        let round = |up: &HashMap<String, Vec<String>>| {
            let mut m: HashMap<String, Vec<String>> = HashMap::default();
            let mut all: HashMap<String, Vec<String>> = HashMap::default();
            let mut written = JavaPaths::default();
            let on = |k: &str, n: &str| kt_on(up, k, n);
            for r in results.iter().filter(|r| is_jvm(&r.file)) {
                let java = !is_kotlin(&r.file);
                let tagged = |tag| r.java_ovl.iter().filter_map(move |s| s.strip_prefix(tag));
                let wild: BTreeSet<&str> = tagged("w ").collect();
                // A wildcard import is in both lists.
                let mut specs: Vec<&str> = r.imps.iter().map(|im| im.spec.as_str()).collect();
                for w in tagged("w ") {
                    if let Some(at) = specs.iter().position(|s| *s == w) {
                        specs.remove(at);
                    }
                }
                // A Java base has no qualifier in its reference.
                let paths: HashMap<&str, &str> =
                    tagged("q ").filter_map(|s| s.split_once(' ')).collect();
                // The type of a full name; of several the one the `inherits` edge takes.
                let named = |full: &str| {
                    let ids = ids(&fqn, full).iter().chain(ids(&other, full));
                    let ids: Vec<Text> = ids.map(Text::from).collect();
                    (!ids.is_empty()).then(|| disambiguate(&ids, &r.file, &id_file, &near))
                };
                let top = |n: &str| {
                    if !java {
                        return kt_top_type(n, r, &fqn, &id_file, on);
                    }
                    let full = jvm_fqn(r, n);
                    let own = unique(ids(&fqn, &full), |id| text(&id_file, id) == r.file);
                    if !own.is_empty() {
                        return own;
                    }
                    if let Some(s) = specs.iter().find(|s| s.rsplit('.').next() == Some(n)) {
                        return jvm_type(s, named, on);
                    }
                    named(&full).unwrap_or_else(|| {
                        let all: Vec<String> = (wild.iter())
                            .map(|w| jvm_type(&format!("{w}.{n}"), named, on))
                            .filter(|id| !id.is_empty())
                            .collect();
                        unique(&all, |_| true)
                    })
                };
                for (i, t) in r.type_refs.iter().enumerate() {
                    let base = t.relation == "inherits";
                    let parent = base || java && t.relation == "implements";
                    if !parent && !(java && (!t.qual.is_empty() || t.name.contains('.') || t.bare))
                    {
                        continue;
                    }
                    let path = match paths.get(i.to_string().as_str()) {
                        Some(p) => (*p).to_string(),
                        None if java => java_type_path(&[t.qual.as_str(), &t.name].join(".")),
                        None => [t.qual.as_str(), &t.name].join("."),
                    };
                    let path = path.trim_start_matches('.');
                    let root = path.split('.').next().unwrap_or_default();
                    // The members of a Java type are in scope in its body only.
                    let around = if java { &java_owner } else { &owner };
                    let from = if java && parent {
                        text(around, &t.from_id)
                    } else {
                        &t.from_id
                    };
                    let mut id = kt_path(path, from, around, on, top);
                    if !id.is_empty() {
                    } else if java {
                        // `pkg.Type`
                        if path.contains('.') && !kt_upper(root) {
                            id = jvm_type(path, named, on);
                        }
                    } else if !path.contains('.') && kt_import(root, r, &fqn, true, on).is_none() {
                        // A wildcard import leaves only the name.
                        let ids = keep(ids(&global, path), is_type);
                        id = disambiguate(&ids, &r.file, &id_file, &near);
                    }
                    // A path that starts at a type binds no namesake of its last name. The types
                    // nested in a Groovy or Scala one are known by name only.
                    if java && path.contains('.') && (!id.is_empty() || kt_upper(root)) {
                        let outer = kt_path(root, from, around, on, top);
                        let file = text(&id_file, &outer);
                        if !id.is_empty() || file.is_empty() || is_jvm(file) {
                            let at = written.entry(r.file.as_str()).or_default();
                            at.insert(i, id.clone());
                        }
                    } else if java
                        && !id.is_empty()
                        && (t.bare || !id_file.contains_key(id.as_str()))
                    {
                        // #931: a base named without a qualifier: a member type in scope. A
                        // bare name may also be nested out of scope: then the top-level type.
                        let at = written.entry(r.file.as_str()).or_default();
                        at.insert(i, id.clone());
                    }
                    if parent && !id.is_empty() {
                        if base {
                            m.entry(t.from_id.to_string()).or_default().push(id.clone());
                        }
                        all.entry(t.from_id.to_string()).or_default().push(id);
                    }
                }
            }
            (m, all, written)
        };
        // A base can itself be a type that a type around inherits: again until none changes.
        let mut got = round(&HashMap::default());
        for _ in 0..16 {
            let next = round(&got.1);
            let done = next.1 == got.1;
            got = next;
            if done {
                break;
            }
        }
        (got.0, got.2)
    };
    let base_names: HashSet<&str> = results
        .iter()
        .flat_map(|r| &r.type_refs)
        .filter(|t| !(has_ext(&t.file, ".py") && nested.contains(t.from_id.as_str())))
        .filter(|t| matches!(t.relation.as_str(), "inherits" | "implements" | "extends"))
        .map(|t| t.name.as_str())
        .collect();
    let jm_lock = Mutex::new(jm);
    let jm = || jm_lock.lock().unwrap_or_else(PoisonError::into_inner);
    // The types of each name with many definitions: with functions for a decorator or a supertype,
    // and without.
    type Tops<'a> = [OnceLock<(Vec<Text>, Namesakes<'a>)>; 2];
    let tops: HashMap<&str, Tops<'_>> = (many(&global)).map(|n| (n, Tops::default())).collect();
    let bind_refs = |r: &Result,
                     out: &mut TypeRefs,
                     go_targets: &mut HashMap<[String; 2], Vec<String>>,
                     py_use_mods: &mut HashMap<Key2, String>| {
        let imported = ImportedSet::new(&imp_targets);
        let js = !r.type_refs.is_empty() && js_like(&r.file);
        let js_modules: OnceCell<HashMap<String, String>> = OnceCell::new();
        // The nodes of this file by label, without the `()` of a function.
        let named: OnceCell<HashMap<&str, Vec<&Node>>> = OnceCell::new();
        let mut bound = if js {
            jm().bound(r)
        } else {
            HashMap::default()
        };
        if js && let Some(names) = ws_names.get(&r.file) {
            bound.extend(names.iter().map(|(n, (id, _))| (n.clone(), id.clone())));
        }
        let mut alias: HashMap<&str, Vec<&ImportAlias>> = HashMap::default(); // local name -> imports
        for a in &r.import_aliases {
            // An import inside a function binds no module-level name.
            if !r.type_refs.is_empty() && !a.in_func {
                alias.entry(&a.local).or_default().push(a);
            }
        }
        // Each node's place in the walk: a reference binds to a function of its file that
        // came before it (upstream `ensure_named_node`).
        let npos: HashMap<&str, usize> = if r.type_refs.is_empty() {
            HashMap::default()
        } else {
            r.nodes
                .iter()
                .enumerate()
                .map(|(i, n)| (n.id.as_str(), i))
                .collect()
        };
        // What the imports of this file bind each alias name to, by (name, reference, decorator):
        // the answer and whether it is all there is.
        let mut as_memo: HashMap<(String, bool, bool), (String, bool)> = HashMap::default();
        let cs_scopes: OnceCell<CsScopes> = OnceCell::new();
        let java_members: OnceCell<JavaMembers> = OnceCell::new();
        // What the imports of this file say of a Python type reference, by its path and scope.
        let mut py_outside: HashMap<(Text, Text, bool), bool> = HashMap::default();
        // The modules that the imports of a name are from, unless one can pass any class on.
        let mut py_stems: HashMap<String, Option<HashSet<&str>>> = HashMap::default();
        // The classes that the imports of a `uses` reference bind.
        let mut py_used: HashMap<Text, Vec<String>> = HashMap::default();
        // D-199: where a Go file's walk first meets a method on a type: from there the file has a
        // node for the type (upstream `ensure_named_node` asks the nodes made so far).
        let mut go_recv: HashMap<&str, usize> = HashMap::default();
        if has_ext(&r.file, ".go") {
            for d in r.defs.iter().filter(|d| !d.owner.is_empty()) {
                if let Some(&at) = npos.get(d.id.as_str()) {
                    let e = go_recv.entry(&d.owner).or_insert(at);
                    *e = (*e).min(at);
                }
            }
        }
        // D-162: what the Java references written with a qualifier, and the bases that a nested type
        // may be (#931), name.
        let written = (has_ext(&r.file, ".java")
            && (r.java_ovl.iter().any(|s| s.starts_with("q "))
                || r.type_refs.iter().any(|t| {
                    !t.qual.is_empty()
                        || t.name.contains('.')
                        || t.bare
                        || matches!(t.relation.as_str(), "inherits" | "implements")
                            && java_nested.contains(&t.name)
                })))
        .then(|| kt_bases.get_or_init(kt_bases_of).1.get(r.file.as_str()))
        .flatten();
        for (at, t) in r.type_refs.iter().enumerate() {
            // A Java name that a nested type has binds what Java's scopes name, or nothing.
            if t.bare
                && has_ext(&t.file, ".java")
                && !written
                    .and_then(|w| w.get(&at))
                    .is_some_and(|id| !id.is_empty() && *id != *t.from_id)
            {
                continue;
            }
            // D-231: a Ruby mixin binds by its constant path only (upstream ruby_resolution).
            if t.relation == "mixes_in" && langfamily::of(&t.file) == "ruby" {
                let rb = rb_consts.get_or_init(|| RbConsts::new(results));
                if let Some(tgt) = rb.mixin(&t.from_id, &t.name) {
                    out.inherit.push(Edge {
                        source: t.from_id,
                        target: tgt.into(),
                        relation: rel(&t.relation),
                        confidence: Confidence::EXTRACTED,
                        source_file: file_of(&t.file),
                        source_location: t.loc,
                        ..Edge::default()
                    });
                }
                continue;
            }
            // D-248: the one imported class or constant of another file; never a stub.
            if t.relation == "uses" && has_ext(&t.file, ".py") {
                let hits = py_used.entry(t.qual).or_insert_with(|| {
                    let mut hits: Vec<String> = (t.qual.split(' '))
                        .filter_map(|from| from.split_once(':'))
                        .filter(|(_, name)| !name.starts_with('_'))
                        .map(|(spec, name)| py.symbol(&r.file, spec, name, py_use_mods))
                        .filter(|id| {
                            classes.contains(id.as_str()) && text(&id_file, id) != r.file.as_str()
                        })
                        .collect();
                    hits.sort_by(Ord::cmp);
                    hits.dedup();
                    hits
                });
                if let [tgt] = hits.as_slice() {
                    out.py_uses.push(Edge {
                        source: t.from_id,
                        target: tgt.into(),
                        relation: rel(&t.relation),
                        confidence: Confidence::INFERRED,
                        confidence_score: 0.95,
                        source_file: file_of(&t.file),
                        source_location: t.loc,
                        ..Edge::default()
                    });
                }
                continue;
            }
            // D-237: a Go embedded type is a type position too, and so is a PHP `new Foo` (#869).
            let is_ref = matches!(t.relation.as_str(), "references" | "embeds" | "calls");
            let ext = to_lower(lang_ext(&t.file));
            let qual_files = ext == ".java";
            let php_new = t.relation == "calls";
            let php = !php_new && langfamily::of(&t.file) == "php";
            // #927: the class of the full name, or `None` for a plain name that its namespace
            // lacks, which binds by name.
            let php_id = (php && !t.qual.is_empty())
                .then(|| php_class(&php_types, &t.qual, &t.file))
                .filter(|ids| t.qual.starts_with('\\') || !ids.is_empty())
                .map(|ids| disambiguate(&ids, &t.file, &id_file, &imported));
            let c_fam = is_c_source(&ext) || is_c_header(&ext);
            // #932: a C++ base with the arguments of a specialization is that.
            let spec = if c_fam && t.relation == "inherits" && t.qual.ends_with('>') {
                cpp.base_spec(&t.qual)
            } else {
                None
            };
            let name = spec.map_or(t.name, |s| s.as_str().into());
            // A supertype or a type position names a type; a decorator can name a function.
            let cands = |ids: &[Text], name: &str| -> Vec<Text> {
                let mut ids = type_defs(ids, name, &id_file);
                if is_ref && !t.deco {
                    ids = keep(&ids, is_type);
                }
                // `org.x.Bar`: only a type whose file or directory has the
                // name of the last qualifier is meant.
                if php_new {
                    // #869: `new Foo` names the one full name PHP gives it.
                    let ns = php_ns.get_or_init(|| {
                        let defs = results.iter().flat_map(|r| &r.defs);
                        defs.filter(|d| langfamily::of(&d.file) == "php" && !d.mods.is_empty())
                            .map(|d| (d.id.as_str(), d.mods.as_str()))
                            .collect()
                    });
                    ids = keep(&ids, |id| {
                        equal_fold(ns.get(id).copied().unwrap_or_default(), &t.qual)
                    });
                } else if qual_files && !t.qual.is_empty() {
                    let q = to_lower(&t.qual[t.qual.rfind('.').map_or(0, |i| i + 1)..]);
                    ids = keep(&ids, |id| {
                        let f = text(&id_file, id);
                        to_lower(&stem_name(f)) == q || to_lower(&path::base(&path::dir(f))) == q
                    });
                }
                // Upstream makes no type node for plain C, and a forward declaration that folds
                // into its definition is one type with it.
                if c_fam {
                    ids = keep(&ids, |id| {
                        !plain_c.contains(text(&id_file, id)) && !cpp.is_folded_forward(id)
                    });
                }
                ids
            };
            // The candidates of the corpus, when they are many.
            let top = || {
                let cells = tops.get(name.as_str()).filter(|_| {
                    // A path or a C file narrows them further.
                    !(c_fam || php_new || qual_files && !t.qual.is_empty())
                })?;
                Some(cells[usize::from(is_ref && !t.deco)].get_or_init(|| {
                    let ids = cands(ids(&global, &name), &name);
                    let s = Namesakes::new(&ids, &id_file, &quals, &owner);
                    (ids, s)
                }))
            };
            let mut tgt = String::new();
            let mut stub_only = false;
            let mut go_ahead = false;
            // D-242: "-", an anonymous class's base that is a member type in scope.
            if t.relation == JAVA_ANON_BASE && name == "-" {
                if let Some(id) = java_members
                    .get_or_init(|| JavaMembers::new(r))
                    .base(&t.from_id)
                {
                    out.supers.push((t.from_id.to_string(), id, false));
                }
                continue;
            }
            let own = ids2(&local, &t.file, &name);
            // A function of this file already walked when the reference was.
            let own_fn = npos
                .get(t.from_id.as_str())
                .filter(|_| c_fam)
                .and_then(|&at| {
                    type_defs(own, &name, &id_file).into_iter().find(|id| {
                        node(id) == Some(true) && npos.get(id.as_str()).is_some_and(|&p| p < at)
                    })
                })
                .unwrap_or_default();
            let go_qual = !t.qual.is_empty() && has_ext(&t.file, ".go");
            // graphify-rs-0gc.79: a `std::`-qualified C++ type is the standard library's.
            let std_ref = t.qual == "std" && c_fam;
            // Upstream `ensure_named_node` hands back the referrer's own id when the name's id in
            // this file is it: no edge, whatever type the corpus holds under that name.
            let self_ref = c_fam && t.stub && !std_ref && make_id(&[&t.file, &t.name]) == t.from_id;
            // graphify-rs-0gc.24: a type the file imports by its full name.
            // D-394: only a nested Kotlin type looks at the types that qualify a name.
            let kt_in = is_kotlin(&t.file) && nested.contains(t.from_id.as_str());
            let bare = t.qual.is_empty() || is_kotlin(&t.file) && !kt_in;
            let jvm_id = if bare && !t.deco && is_jvm(&t.file) {
                jvm_imp.get(&k2(&t.file, &t.name))
            } else {
                None
            };
            // D-394: what a nested Kotlin type names: a member of the types around it or of their
            // superclasses, else what the file imports by the name; a base and a qualified
            // reference also a top-level type the file sees. "" is outside the corpus, `None`
            // leaves a bare name to the binding by name.
            let kt_base = kt_in && !is_ref;
            let kt_type = if kt_in {
                let bases = &kt_bases.get_or_init(kt_bases_of).0;
                // The member types of a type, inherited ones too.
                let on = |k: &str, n: &str| kt_on(bases, k, n);
                let top = |n: &str| {
                    if kt_base || !bare {
                        kt_top_type(n, r, &fqn, &id_file, on)
                    } else {
                        String::new()
                    }
                };
                let path = [t.qual.as_str(), &t.name].join(".");
                let id = kt_path(path.trim_start_matches('.'), &t.from_id, &owner, on, top);
                let id = if !bare || !id.is_empty() {
                    Some(id)
                } else {
                    kt_import(&t.name, r, &fqn, false, on)
                };
                // One nested in a Java type has no def, so no reference binds to it.
                id.map(|id| {
                    if id_file.contains_key(id.as_str()) {
                        id
                    } else {
                        String::new()
                    }
                })
            } else {
                None
            };
            // D-1141: upstream binds a qualified C++ type only to a definition whose
            // qualified name ends with what is written, the file's own one first.
            let cpp_qual = c_fam && is_ref && !std_ref && !t.qual.is_empty();
            let type_like_of = || {
                let rust_only: HashSet<&str> = results
                    .iter()
                    .flat_map(|r| r.rust_only.iter().map(String::as_str))
                    .collect();
                // An ObjC implementation is one class with its header.
                let objc = super::objc::folded(results);
                // D-242: a Java anonymous class, or a member type of one, is no type here.
                // A type's `contains` edge comes before those of its members.
                let mut java_anon = anon_ids(results);
                for e in results.iter().flat_map(|r| &r.edges) {
                    if e.relation == Relation::CONTAINS && java_anon.contains(e.source.as_str()) {
                        java_anon.insert(&e.target);
                    }
                }
                let mut m: HashMap<String, Vec<(&str, &str)>> = HashMap::default();
                for n in results.iter().flat_map(|r| &r.nodes) {
                    let l = n.label.as_str();
                    if n.file_type != "code"
                        // a package name is no type
                        || n.is_package()
                        || n.source_file.is_empty()
                        || langfamily::is_yaml(&n.source_file)
                        || l.ends_with(')')
                        || l.starts_with('.')
                        || l.contains('.')
                        || (plain_c.contains(n.source_file.as_str())
                            && is_plain_or_salted(&n.id, &make_id(&[&n.source_file, l])))
                        || cpp.is_folded_forward(&n.id)
                        || objc.contains(n.id.as_str())
                        || rust_only.contains(n.id.as_str())
                        || nested.contains(n.id.as_str())
                            && (has_ext(&n.source_file, ".py") || is_kotlin(&n.source_file))
                        || java_anon.contains(n.id.as_str())
                    {
                        continue;
                    }
                    let v = m.entry(label_name(l)).or_default();
                    if !v.iter().any(|(id, _)| *id == n.id) {
                        v.push((&n.id, &n.source_file));
                    }
                }
                m
            };
            let py_type = if has_ext(&t.file, ".py") {
                py.type_path(r, t, nested.contains(t.from_id.as_str()))
            } else {
                None
            };
            let py_typed = py_type.as_ref().is_some_and(|id| !id.is_empty());
            if let Some(id) = kt_type {
                stub_only = id.is_empty();
                tgt = id;
            } else if cpp_qual {
                let index = qual_index.get_or_init(|| {
                    let tl = type_like.get_or_init(type_like_of);
                    cpp.qual_index(tl.values().flatten().copied())
                });
                let hit = cpp.qualified_target(index, &t.qual, &t.name, &t.file);
                tgt = hit.unwrap_or_default().to_string();
                stub_only = true;
            } else if let Some(id) = written.and_then(|w| w.get(&at)) {
                stub_only = id.is_empty();
                tgt.clone_from(id);
            } else if let Some(id) = jvm_id {
                tgt.clone_from(id);
            } else if let Some(id) = py_type.or(php_id) {
                tgt = id;
                stub_only = true;
            } else if js && is_ref && !t.deco {
                // A type position binds a type the file imports by name.
                tgt = bound.get(t.name.as_str()).cloned().unwrap_or_default();
                if !tgt.is_empty() && !is_type(&tgt) {
                    tgt.clear();
                }
            } else if js && is_ref {
                // A decorator: the file's own name, an import, or the one definition of the
                // corpus.
                let own_ids = type_defs(own, &name, &id_file);
                if let Some(id) = own_ids.first() {
                    tgt = id.to_string();
                } else {
                    tgt = bound.get(t.name.as_str()).cloned().unwrap_or_default();
                    if tgt.is_empty() {
                        // A definition in a namespace of the file is no Def.
                        let named = named.get_or_init(|| {
                            let mut m: HashMap<&str, Vec<&Node>> = HashMap::default();
                            for n in &r.nodes {
                                let l = n.label.as_str();
                                m.entry(l.strip_suffix("()").unwrap_or(l))
                                    .or_default()
                                    .push(n);
                            }
                            m
                        });
                        let mut same = named.get(name.as_str()).into_iter().flatten();
                        if let Some(n) = same.find(|n| n.id != t.from_id) {
                            tgt = n.id.to_string();
                        }
                        let g = type_defs(ids(&global, &name), &name, &id_file);
                        if tgt.is_empty() && g.len() == 1 {
                            tgt = g[0].to_string();
                        }
                    }
                }
            } else if js && !t.qual.is_empty() {
                // #863: `extends ns.Base`.
                let file = js_modules
                    .get_or_init(|| jm().modules(r, true))
                    .get(t.qual.as_str());
                tgt = file.map_or(String::new(), |f| jm().qualified_base(f, &t.name));
            } else if js {
                tgt = jm().supertype(t, r, &bound);
            } else if go_qual {
                // pkg.T names T in the package of that import path only.
                let im = Imp {
                    file: t.file.to_string(),
                    spec: t.qual.to_string(),
                    ..Imp::default()
                };
                let files = import_targets(&im, &corpus, &go_pkgs, &go_mods, go_targets);
                tgt = if let Some((all, s)) = top() {
                    let at = files.iter().filter_map(|f| s.file.get(f.as_str()));
                    lone(all, at.flatten()).unwrap_or_default()
                } else {
                    unique(&cands(ids(&global, &name), &name), |id| {
                        contains(&files, text(&id_file, id))
                    })
                };
                stub_only = true;
            } else if std_ref || self_ref {
                stub_only = true;
            } else {
                let c = cands(own, &name);
                // D-199: a Go type declared further down its own file is no node yet, so the
                // reference is a stub unless the corpus holds one such type.
                go_ahead = is_ref
                    && has_ext(&t.file, ".go")
                    && c.len() == 1
                    && matches!((npos.get(c[0].as_str()), npos.get(t.from_id.as_str())),
                        (Some(d), Some(f)) if d > f);
                if c.len() == 1 && !go_ahead {
                    tgt = c[0].to_string();
                } else if !own_fn.is_empty() {
                    tgt = own_fn.to_string();
                } else if !type_defs(own, &name, &id_file).is_empty() && !c_fam {
                    // The file's own N is no type: N names nothing elsewhere.
                    stub_only = c.is_empty();
                    // D-366: `from ext import N`, then `def N()`: the annotation reads the def.
                    if is_ref
                        && !t.deco
                        && t.qual.is_empty()
                        && !t.scoped
                        && let [id] = type_defs(own, &name, &id_file).as_slice()
                        && let Some(as_) = alias.get(name.as_str())
                        && as_.iter().any(|a| a.lost == PY_REBOUND)
                    {
                        tgt = id.to_string();
                    }
                } else if t.qual.is_empty() && !t.scoped && py_alias.contains(&k2(&t.file, &name)) {
                    // D-366 (#391): a type alias of this file is no class of another.
                    stub_only = true;
                } else if t.qual.is_empty()
                    && let Some((id, stub)) = as_memo.get(&(name.to_string(), is_ref, t.deco))
                {
                    (tgt, stub_only) = (id.clone(), *stub);
                } else if t.qual.is_empty() {
                    // `from m import Real as R`: R names Real in the files that import
                    // statement resolved to, or nothing. The last import of R that binds wins.
                    let as_ = alias.get(name.as_str()).map_or(&[][..], Vec::as_slice);
                    let mut i = as_.len();
                    while i > 0 && tgt.is_empty() {
                        i -= 1;
                        let a = as_[i];
                        for im in &r.imps {
                            if im.loc != a.loc
                                || py_spec_stem(&im.spec) != a.module_stem
                                || !contains(&im.names, &a.imported)
                            {
                                continue;
                            }
                            let files = import_targets(im, &corpus, &go_pkgs, &go_mods, go_targets);
                            tgt = unique(&cands(ids(&global, &a.imported), &a.imported), |id| {
                                contains(&files, text(&id_file, id))
                            });
                        }
                        stub_only = a.imported != name;
                        if tgt.is_empty() && has_ext(&t.file, ".py") {
                            // D-366: an imported type alias is no class of that name; else what
                            // the module's own imports make of it (#391).
                            let module = resolve_py_module(&t.file, &a.spec, &corpus);
                            if py_alias.contains(&k2(&module, &a.imported)) {
                                stub_only = true;
                            } else if let PyName::Def(id) =
                                py.imported(&t.file, a, &mut HashSet::default())
                                && (t.deco || py.classes.contains(id.as_str()))
                            {
                                tgt = id;
                            }
                        }
                        if !stub_only {
                            break;
                        }
                    }
                    as_memo.insert((name.to_string(), is_ref, t.deco), (tgt.clone(), stub_only));
                }
            }
            // graphify-rs-0gc.5: a Rust name that a `use` brings in is a type of the crate the
            // path starts in; a crate outside the corpus makes it a stub. A scan with no
            // manifest knows no crate and keeps the binding by name.
            // graphify-rs-02k (B05): a name with no use root defaults to the crate of its file.
            if tgt.is_empty()
                && !stub_only
                && has_ext(&t.file, ".rs")
                && rs_crates.known()
                && (!t.qual.is_empty() || !rs_crates.of(&t.file).is_empty())
            {
                let root = if t.qual.is_empty() { "crate" } else { &t.qual };
                let dirs = rs_crates.reach(&t.file, root, &corpus);
                let all = cands(ids(&global, &name), &name);
                let here = keep(&all, |id| dirs.contains(&rs_crates.of(text(&id_file, id))));
                // A crate that only re-exports the name holds no definition of it.
                let from: Vec<&String> = dirs
                    .iter()
                    .filter_map(|d| rs_crates.imported.get(&(d.clone(), name.to_string())))
                    .flatten()
                    .collect();
                let via = keep(&all, |id| from.contains(&&rs_crates.of(text(&id_file, id))));
                tgt = if !here.is_empty() {
                    disambiguate(&here, &t.file, &id_file, &imported)
                } else if !via.is_empty() {
                    disambiguate(&via, &t.file, &id_file, &imported)
                } else {
                    String::new()
                };
                stub_only = true;
            }
            if tgt.is_empty() && !js && !stub_only && c_fam {
                // Upstream binds a name only to the one type of the corpus; else to its one
                // function, unless the name is a base type.
                let tl = type_like.get_or_init(type_like_of);
                let all = tl.get(&label_name(&name)).map_or(&[][..], Vec::as_slice);
                tgt = if let [(one, file)] = all {
                    // Another language family's lone node is no such type: a stub stays. The
                    // node's own file says so, for a node with no definition.
                    if corpus.cross(&t.file, file) {
                        String::new()
                    } else {
                        (*one).to_string()
                    }
                } else if base_names.contains(name.as_str()) {
                    String::new()
                } else {
                    let fns = keep(&type_defs(ids(&global, &name), &name, &id_file), |id| {
                        node(id) == Some(true)
                    });
                    if fns.len() == 1 {
                        fns[0].to_string()
                    } else {
                        String::new()
                    }
                };
                // Upstream rewires a stub within one language family: a type that only another
                // family declares leaves the reference on its stub.
                if !tgt.is_empty() && corpus.cross(&t.file, text(&id_file, &tgt)) {
                    tgt.clear();
                }
            }
            // D-254: no type or function upstream has, so the struct the typedef names.
            if tgt.is_empty() && !stub_only && plain_c.contains(t.file.as_str()) {
                let bodies = |tag: &str| {
                    type_defs(ids(&global, tag), tag, &id_file)
                        .into_iter()
                        .filter(|id| is_type(id))
                        .map(|id| (text(&id_file, &id).to_string(), id))
                        .filter(|(f, _)| plain_c.contains(f.as_str()) || cpp.has_body(f, tag))
                        .map(|(f, id)| (id.to_string(), f))
                        .collect()
                };
                tgt = cpp.c_typedef(&t.file, &name, bodies, |from, to| cpp.reaches(from, to));
                if tgt.is_empty() && cpp.is_c_typedef(&name) {
                    let mut inc = c_includes.lock().unwrap_or_else(PoisonError::into_inner);
                    let inc = inc.get_or_insert_with(|| CIncludes::new(results));
                    tgt = cpp.c_typedef(&t.file, &name, bodies, |from, to| inc.reaches(from, to));
                }
            }
            if tgt.is_empty() && !js && !stub_only && !c_fam {
                let top = top();
                let all = top.map_or_else(
                    || Cow::Owned(cands(ids(&global, &name), &name)),
                    |(all, _)| Cow::Borrowed(all.as_slice()),
                );
                // D-199: a Go type name binds only to the one type of the corpus (upstream
                // `_rewire_unique_stub_nodes`); a sibling file of the package is no tie-break,
                // unless the file has a method on the type, which gives it a node of its own
                // (upstream `ensure_named_node`): then the one of its directory is it.
                tgt = if is_ref && has_ext(&t.file, ".go") {
                    let dir = path::dir(&t.file);
                    let from_at = npos.get(t.from_id.as_str());
                    if all.len() > 1
                        && matches!((go_recv.get(name.as_str()), from_at), (Some(m), Some(f)) if m <= f)
                    {
                        unique(&all, |id| path::dir(text(&id_file, id)) == dir)
                    } else {
                        unique(&all, |_| true)
                    }
                } else if let Some((all, s)) = top {
                    s.nearest(all, &t.file, &imported)
                } else {
                    disambiguate(&all, &t.file, &id_file, &imported)
                };
                // D-366: an import names the module: its directory is no evidence for another.
                if has_ext(&t.file, ".py")
                    && t.qual.is_empty()
                    && !t.scoped
                    && all.len() > 1
                    && let Some(imports) = alias.get(name.as_str())
                    && let f = text(&id_file, &tgt)
                    && let Some(stems) = py_stems.entry(name.to_string()).or_insert_with(|| {
                        // a module that assigns the name (`N = _impl.N`) can pass any class on
                        let passes = imports.iter().any(|a| {
                            let module = resolve_py_module(&t.file, &a.spec, &corpus);
                            py_vars.contains(&k2(&module, &a.imported))
                        });
                        (!passes).then(|| imports.iter().map(|a| a.module_stem.as_str()).collect())
                    })
                    // any of the imports: a `try` or `TYPE_CHECKING` fallback names another;
                    // `from . import N` names no module to compare with
                    && !stems.contains("")
                    && !stems.contains(stem_name(f).as_str())
                    && !stems.contains(path::base(&path::dir(f)).as_str())
                {
                    tgt.clear();
                }
                // D-366: an annotation names what the import does, also outside the corpus.
                if !tgt.is_empty()
                    && is_ref
                    && !t.deco
                    && has_ext(&t.file, ".py")
                    && *(py_outside.entry((t.qual, t.name, t.scoped)))
                        .or_insert_with(|| py.outside(r, t, &alias))
                {
                    tgt.clear();
                }
                // D-393: several declarations of one C# type.
                if tgt.is_empty() && all.len() > 1 && has_ext(&t.file, ".cs") {
                    let decls = cs_decls.get_or_init(|| cs_decls_of(results));
                    let scopes = cs_scopes.get_or_init(|| CsScopes::new(r));
                    tgt = cs_first_decl(&all, t, scopes, decls, &id_file);
                }
            }
            // #930, #921: the type that C# finds for the name as written.
            let (mut cs_found, mut cs_unsure, mut cs_other) = (false, false, false);
            if has_ext(&t.file, ".cs") {
                let decls = cs_decls.get_or_init(|| cs_decls_of(results));
                let scopes = cs_scopes.get_or_init(|| CsScopes::new(r));
                match cs_nested_type(t, scopes, decls) {
                    CsNested::Is(id) => (tgt, cs_found) = (id.to_string(), true),
                    CsNested::Unsure => {
                        tgt.clear();
                        (cs_unsure, cs_other) = (true, true);
                    }
                    CsNested::No if ids(&global, &name).len() > 1 => {
                        if let Some((id, arity, _)) = cs_seen_type(t, scopes, decls) {
                            cs_found = true;
                            // Of several declarations of it, the one that the name alone gave.
                            let ns = decls.kinds.get(id).copied().flatten();
                            if ns.is_none_or(|(ns, _)| {
                                decls.kinds.get(tgt.as_str()) != Some(&Some((ns, arity)))
                            }) {
                                tgt = id.to_string();
                            }
                        }
                    }
                    CsNested::No => {}
                }
            }
            // #674: the name as written is another type's.
            if !cs_found && !tgt.is_empty() && tgt != t.from_id && has_ext(&t.file, ".cs") {
                let decls = cs_decls.get_or_init(|| cs_decls_of(results));
                let scopes = cs_scopes.get_or_init(|| CsScopes::new(r));
                cs_other = cs_names_other(&tgt, t, scopes, decls, &id_file);
                if cs_other {
                    tgt.clear();
                }
            }
            // #871: the type its `using` alias stands for.
            let mut cs_alias = false;
            if tgt.is_empty() && !cs_unsure && has_ext(&t.file, ".cs") {
                let decls = cs_decls.get_or_init(|| cs_decls_of(results));
                let scopes = cs_scopes.get_or_init(|| CsScopes::new(r));
                if let Some(id) = cs_alias_type(t, ids(&global, &name), scopes, decls, &id_file) {
                    tgt = id.to_string();
                    (cs_other, cs_alias) = (false, true);
                }
            }
            // D-235: no function is a base, so the name is one of outside the corpus.
            if t.relation == "inherits"
                && has_ext(&t.file, ".py")
                && nested.contains(t.from_id.as_str())
                && !classes.contains(tgt.as_str())
            {
                tgt.clear();
            }
            // #938: a Scala nested type names a type of the package `qual`, else of its own file
            // or package, else a stub.
            if t.scoped && matches!(lang_ext(&t.file), ".scala" | ".sc") {
                let of = scala_packages.get_or_init(|| scala_packages_of(results));
                // Two files with no `package` clause are no evidence.
                let own = of.get(t.file.as_str());
                let ok = |id: &str| {
                    let file = text(&id_file, id);
                    if t.qual.is_empty() {
                        file == t.file || own.is_some() && of.get(file) == own
                    } else {
                        of.get(file).is_some_and(|p| p.join(".") == *t.qual)
                    }
                };
                if !tgt.is_empty() && !ok(&tgt) {
                    tgt = unique(&cands(ids(&global, &name), &name), ok);
                    // The stub is apart from a namesake of this file, as for C# (#674).
                    cs_other = tgt.is_empty();
                }
            }
            // D-564: a class with only secondary constructors names its superclass without `()`.
            let superclass;
            let t = if t.relation == "implements"
                && kt_class.contains(tgt.as_str())
                && kt_class.contains(t.from_id.as_str())
            {
                superclass = TypeRef {
                    relation: "inherits".into(),
                    ..t.clone()
                };
                &superclass
            } else {
                t
            };
            if has_ext(&t.file, ".cs") && matches!(t.relation.as_str(), "inherits" | "implements") {
                let written = [t.from_id, t.qual, t.name];
                out.cs_bases.insert(written, tgt.as_str().into());
            }
            let mut bound = false;
            if tgt.is_empty() || tgt == t.from_id || corpus.cross(&t.file, text(&id_file, &tgt)) {
                if t.relation == "inherits" {
                    out.open_super.insert(t.from_id.to_string());
                    // Upstream draws no edge to a builtin.
                    if t.stub || !tgt.is_empty() {
                        out.edged_super.insert(t.from_id.to_string());
                    }
                }
                if !t.stub || tgt == t.from_id {
                    continue;
                }
                // The stub id is the id a definition of Name in this file has; a node that
                // already has that id owns it.
                let label = if go_qual {
                    format!("{}.{}", t.qual, t.name)
                } else {
                    t.name.to_string()
                };
                tgt = stub_id(t);
                // A name that folds to nothing (Scala `?`, `<:<`) gives the file's plain id: the
                // file node owns it, and a salted file (#707) must not leave a stub there.
                if !c_fam && ext != ".java" && tgt == make_id(&[&t.file]) {
                    continue;
                }
                // Upstream finds the referrer itself under that id: a reference to itself.
                if c_fam && tgt == t.from_id {
                    continue;
                }
                // A salted type of the file (D-040) owns it too.
                let type_owned = !cpp_qual
                    && !go_qual
                    && !std_ref
                    && !t.bare
                    && !type_defs(own, &name, &id_file).is_empty();
                // D-197: a lower-case name the file `use`s (`c_int`) is that module's node, not a
                // stub of its own. A capitalised one (`LanguageFn`) keeps its stub, and the import
                // ends on it too (D-247): upstream's import and reference both name it.
                let used = !go_qual
                    && label == make_id(&[&label])
                    && !std_ref
                    && !t.bare
                    && !type_owned
                    && node(&tgt).is_none()
                    && rs_use_ids
                        .get(t.file.as_str())
                        .is_some_and(|ids| ids.contains(&make_id(&[&label])));
                if used {
                    tgt = make_id(&[&label]);
                    out.rs_use_kept.insert(tgt.clone());
                }
                // D-197: the node an `impl` of a type declared elsewhere makes is no definition the
                // global index knows, but a reference to its name is still to it.
                let impl_node = ext == ".rs"
                    && !go_qual
                    && !std_ref
                    && !t.bare
                    && !type_owned
                    && node(&tgt) == Some(false);
                if !impl_node && (node(&tgt).is_some() || type_owned) {
                    // A C or C++ stub is a different node from it: it takes a salted id, and so
                    // does a Java one when a file-level function `size()` owns the id of `Size`,
                    // and a C# one of another type (#674).
                    if !c_fam
                        && !go_ahead
                        && !cs_other
                        && !(ext == ".java" && !type_owned && node(&tgt) == Some(true))
                    {
                        continue;
                    }
                    tgt = salt_id(&tgt, &t.file);
                }
                if t.bare && matches!(lang_ext(&t.file), ".groovy" | ".gradle") {
                    out.groovy_stubs.insert(tgt.clone());
                }
                let id = make_id(&[&label]);
                if !used
                    && !impl_node
                    && !go_qual
                    && !std_ref
                    && !t.bare
                    && rs_use_ids
                        .get(t.file.as_str())
                        .is_some_and(|ids| ids.contains(&id))
                {
                    out.rs_use_stub.insert(k2(&t.file, &id), tgt.clone());
                }
                if !used && !impl_node && out.stub_seen.insert(tgt.clone()) {
                    out.stubs.push(Node {
                        id: (&tgt).into(),
                        label: label.into(),
                        file_type: "code".into(),
                        ..Node::default()
                    });
                }
            } else if t.relation == JAVA_ANON_BASE {
                // D-242: an anonymous class's base is searched for its calls; no edge. A `T` of
                // another package is outside the corpus.
                let file = text(&id_file, &tgt);
                let label = r.nodes.iter().find(|n| n.id == t.from_id);
                if is_jvm(file)
                    && label.is_some_and(|n| {
                        let pkg = go_pkg_of.get(file).map_or("", String::as_str);
                        java_foreign(&n.label, &r.imps, pkg)
                    })
                {
                    continue;
                }
                out.supers.push((t.from_id.to_string(), tgt, false));
                continue;
            } else {
                bound = true;
                // D-394: a nested Kotlin type has the default methods of its interfaces; #931: a
                // Scala type those of its traits.
                if t.relation == "inherits"
                    || kt_base
                    || t.relation == "mixes_in" && ext == ".scala"
                {
                    // D-392: no C# name lookup from here finds that type.
                    if has_ext(&t.file, ".cs") && !cs_alias && !cs_found {
                        let decls = cs_decls.get_or_init(|| cs_decls_of(results));
                        let scopes = cs_scopes.get_or_init(|| CsScopes::new(r));
                        if !cs_sure_base(&tgt, ids(&global, &name), t, scopes, &decls.kinds) {
                            out.cs_unsure.insert(t.from_id.to_string());
                        }
                    }
                    out.supers.push((t.from_id.to_string(), tgt.clone(), true));
                } else if t.relation == "mixes_in" && langfamily::of(&t.file) == "php" {
                    out.php_traits.push((t.from_id.to_string(), tgt.clone()));
                }
            }
            // graphify-rs-02k (B05): a Rust name bound with no `use` of this crate or of a corpus
            // package behind it is a guess.
            let by_name = bound
                && has_ext(&t.file, ".rs")
                && text(&id_file, &tgt) != t.file
                && (t.qual.is_empty() || rs_crates.reach(&t.file, &t.qual, &corpus).is_empty());
            // D-361 (#377): a Python base the source names, by scope or import, is EXTRACTED, and
            // so is a stub, as upstream. A base bound by name alone stays a guess.
            let py_inh = t.relation == "inherits" && has_ext(&t.file, ".py");
            let py_sure = py_inh
                && bound
                && py.classes.contains(tgt.as_str())
                && (py_typed || {
                    let segs: Vec<&str> = (t.qual.split('.').filter(|s| !s.is_empty()))
                        .chain([t.name.as_str()])
                        .collect();
                    py.path(r, &segs, None) == PyName::Def(tgt.clone())
                });
            // D-1240 (#1018): a JS/TS base binds by the file or an import only
            // ([`JsModules::supertype`]); a PHP base or trait is named by its full class name.
            let sure = py_sure
                || bound && js && t.relation == "inherits"
                || bound
                    && langfamily::of(&t.file) == "php"
                    && matches!(t.relation.as_str(), "inherits" | "mixes_in")
                    && {
                        let full = if t.qual.is_empty() { &t.name } else { &t.qual };
                        matches!(php_class(&php_types, full, &t.file)[..], [id] if id.as_str() == tgt)
                    };
            if sure {
                out.named_bases.insert(k2(&t.from_id, &tgt));
            }
            let confidence = if by_name {
                Confidence::INFERRED
            } else if js
                || is_ref
                || py_sure
                || py_inh && !bound
                || jvm_id.is_some()
                // D-423: a hierarchy edge is EXTRACTED, as upstream; D-361 keeps a Python base
                // bound by name alone a guess
                || !py_inh && matches!(t.relation.as_str(), "inherits" | "implements" | "mixes_in")
                || matches!(t.relation.as_str(), "requires" | "imports_from")
            {
                // D-226: a Scala self-type names its required types; D-227: a Verilog package
                // import names its package. Both as upstream.
                Confidence::EXTRACTED
            } else {
                Confidence::INFERRED
            };
            if t.bare && matches!(lang_ext(&t.file), ".groovy" | ".gradle") {
                out.groovy_ref
                    .entry(k2(&t.file, &t.name))
                    .or_insert_with(|| tgt.clone());
            }
            out.inherit.push(Edge {
                source: t.from_id,
                target: tgt.into(),
                relation: rel(&t.relation),
                confidence,
                source_file: file_of(&t.file),
                source_location: t.loc,
                // upstream: the heritage of a JS/TS type that resolves to a node is `type`
                context: if js && bound && matches!(t.relation.as_str(), "inherits" | "implements")
                {
                    "type"
                } else {
                    context_of(&t.context)
                },
                ..Edge::default()
            });
        }
    };
    let refs_runs = runs(results, workers, |r| r.type_refs.len());
    let TypeRefs {
        inherit,
        py_uses,
        supers: super_list,
        open_super,
        edged_super,
        cs_unsure,
        cs_bases,
        php_traits: trait_list,
        named_bases,
        stubs,
        stub_seen: _,
        rs_use_stub,
        mut rs_use_kept,
        groovy_ref,
        groovy_stubs,
    } = TypeRefs::join(side_by_side(&refs_runs, |run| {
        let mut out = TypeRefs::default();
        let (mut go_targets, mut py_use_mods) = (HashMap::default(), HashMap::default());
        for r in run {
            bind_refs(r, &mut out, &mut go_targets, &mut py_use_mods);
        }
        out
    }));
    drop(tops);
    let explicit = cs_explicit(results, &cs_bases, &cs_decls, &global, &id_file);
    drop(cs_bases);
    let mut supers: HashMap<String, Vec<String>> = HashMap::default();
    for (from, base, once) in super_list {
        // D-233: two halves of a partial type can name one base.
        let bs = supers.entry(from).or_default();
        if !once || !bs.contains(&base) {
            bs.push(base);
        }
    }
    let walk_supers = related_supers(results, &supers, &inherit);
    let same_name = swift_same_name(results);
    // D-394: the bases that the calls of nested Kotlin types follow: a Java one only when its name
    // as written is that type, else it is outside the corpus.
    let (mut kt_supers, mut kt_open) = (Cow::Borrowed(&supers), Cow::Borrowed(&open_super));
    if (results.iter()).any(|r| is_kotlin(&r.file) && r.defs.iter().any(|d| d.nested)) {
        let bases = &kt_bases.get_or_init(kt_bases_of).0;
        for r in results.iter().filter(|r| has_ext(&r.file, ".java")) {
            for t in r.type_refs.iter().filter(|t| t.relation == "inherits") {
                if let Some(b) = bases.get(t.from_id.as_str()) {
                    kt_supers.to_mut().insert(t.from_id.to_string(), b.clone());
                } else {
                    kt_supers.to_mut().remove(t.from_id.as_str());
                    kt_open.to_mut().insert(t.from_id.to_string());
                }
            }
        }
    }
    let mut php_traits: HashMap<String, Vec<String>> = HashMap::default();
    for (from, used) in trait_list {
        php_traits.entry(from).or_default().push(used);
    }

    // D-144: `Child::m()` cites the using type by its label, so a trait method answers to it too.
    // A tie (several ids for one name) gets no label: it binds nothing, as in upstream.
    let labels: HashMap<&str, &str> = results
        .iter()
        .filter(|_| !php_traits.is_empty())
        .flat_map(|r| &r.nodes)
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    let from_traits: Vec<(Text, Text, Vec<Text>)> = php_trait_methods(&methods, &php_traits)
        .into_iter()
        .map(|(cls, name, v)| (cls.into(), name.into(), v))
        .collect();
    let (mut met, mut told): (HashSet<Text>, HashSet<(Text, Text)>) = Default::default();
    for (cls, name, v) in from_traits {
        if let Some(l) = labels.get(cls.as_str()) {
            for id in v.iter().filter(|_| v.len() == 1) {
                if let Some(q) = quals.get_mut(id) {
                    if met.insert(*id) {
                        told.extend(q.own.iter().map(|o| (*id, Text::from(o.as_str()))));
                    }
                    if told.insert((*id, Text::from(*l))) {
                        q.own.push((*l).to_string());
                    }
                }
            }
        }
        let ms = methods.entry(cls).or_default();
        ms.entry(name).or_default().extend(v);
    }

    let cs_halves = super::idsalt::cs_nested_halves(results, files);
    let cs = new_cs_index(
        results,
        &owner,
        &local,
        &id_file,
        &methods,
        &supers,
        &open_super,
        &cs_unsure,
        &cs_halves,
        files,
    );

    // #466: the Julia methods that extend `Base` (`Base.length(x::Mine) = 1`).
    let jl_base: HashSet<&str> = results
        .iter()
        .filter(|r| has_ext(&r.file, ".jl"))
        .flat_map(|r| r.nodes.iter().map(move |n| (r, n)))
        // `Base.length(..)`, or `length(..)` after `import Base: length`.
        .filter(|(r, n)| {
            let name = n.label.strip_suffix("()");
            n.label.starts_with("Base.") || name.is_some_and(|l| r.jl_base.iter().any(|x| x == l))
        })
        .map(|(_, n)| n.id.as_str())
        .collect();

    // A Python file imports each top-level definition its from-imports name.
    let mut py_syms: Vec<Edge> = Vec::new();
    {
        let mut py_mod: HashMap<Key2, String> = HashMap::default();
        for r in results {
            let mut seen: HashSet<String> = HashSet::default();
            let mut reexported: HashSet<String> = HashSet::default();
            for a in &r.import_aliases {
                // D-363 (#390): what a package's `__init__.py` imports, it re-exports.
                if is_py_init(&r.file) && !a.in_func {
                    let f = resolve_py_module(&r.file, &a.spec, &corpus);
                    let stem = a.spec.strip_suffix('.').unwrap_or(&a.spec);
                    // `from . import sub` names a module, not a symbol the package passes on.
                    let submodule = is_py_init(&f)
                        && !resolve_py_module(&r.file, &format!("{stem}.{}", a.imported), &corpus)
                            .is_empty();
                    if !f.is_empty() && f != r.file && !submodule && reexported.insert(f.clone()) {
                        py_syms.push(Edge {
                            source: fids.of(&r.file).into(),
                            target: fids.of(&f).into(),
                            relation: Relation::RE_EXPORTS,
                            confidence: Confidence::EXTRACTED,
                            source_file: file_of(&r.file),
                            source_location: a.loc,
                            ..Edge::default()
                        });
                    }
                }
                let tgt = py.symbol(&r.file, &a.spec, &a.imported, &mut py_mod);
                // #861 (upstream #6197): `from pkg import sub` in a function names a file, as at the
                // module level. No import of the file has it, unless `imp_targets` does.
                if tgt.is_empty() && a.in_func {
                    let stem = a.spec.strip_suffix('.').unwrap_or(&a.spec);
                    let sub = format!("{stem}.{}", a.imported);
                    let f = resolve_py_module(&r.file, &sub, &corpus);
                    let known = ids(&imp_targets, &r.file);
                    if !f.is_empty()
                        && f != r.file
                        && !known.iter().any(|t| contains(t, &f))
                        && seen.insert(f.clone())
                    {
                        py_syms.push(Edge {
                            source: make_id(&[&r.file]).into(),
                            target: make_id(&[&f]).into(),
                            relation: Relation::IMPORTS_FROM,
                            context: "submodule_import",
                            confidence: Confidence::EXTRACTED,
                            source_file: file_of(&r.file),
                            source_location: a.loc,
                            ..Edge::default()
                        });
                    }
                }
                if tgt.is_empty() || text(&id_file, &tgt) == r.file || seen.contains(&tgt) {
                    continue;
                }
                seen.insert(tgt.clone());
                py_syms.push(Edge {
                    source: fids.of(&r.file).into(),
                    target: tgt.into(),
                    relation: Relation::IMPORTS,
                    confidence: Confidence::EXTRACTED,
                    source_file: file_of(&r.file),
                    source_location: a.loc,
                    ..Edge::default()
                });
            }
        }
    }

    // Go `refd`: the signature already links these.
    let mut refd: HashSet<Key2> = HashSet::default();
    for e in &inherit {
        if new_callers.contains(e.source.as_str()) {
            refd.insert(k2(&e.source, &e.target));
        }
    }

    // Calls: each run of files binds against the indexes above, side by side; the edges are
    // joined in file order.
    let call_runs = runs(results, workers, |r| r.calls.len());
    // Go struct field types by package directory, struct and field.
    let mut go_fields: HashMap<String, String> = HashMap::default();
    let mut go_types: HashMap<String, GoType> = HashMap::default();
    let clauses = go_clauses(results);
    for r in results {
        for f in &r.go_fields {
            let mut p = f.splitn(3, ' ');
            if let (Some(o), Some(n), Some(t)) = (p.next(), p.next(), p.next()) {
                let key = format!("{}\0{o}", go_owner_dir(&r.file, &r.go_pkg, &clauses));
                let ty = go_types.entry(key).or_insert_with(|| GoType {
                    file: &r.file,
                    pkg: &r.go_pkg,
                    ..GoType::default()
                });
                ty.twice |= ty.file != r.file;
                if n == "=" {
                    continue;
                }
                if n.starts_with('+') {
                    ty.embeds.push(t);
                }
                // A second declaration of the owner (a build-tag file pair) leaves it unknown.
                let e = go_fields
                    .entry(format!(
                        "{}\0{o}\0{n}",
                        go_owner_dir(&r.file, &r.go_pkg, &clauses)
                    ))
                    .or_insert_with(|| t.to_string());
                if e != t {
                    e.clear();
                }
            }
        }
    }
    // D-261: Go package variables by package directory, `package` clause and name.
    let mut go_vars: HashMap<String, String> = HashMap::default();
    for r in results.iter().filter(|r| !r.go_pkg.is_empty()) {
        for (n, t) in r.go_vars.iter().filter_map(|v| v.split_once(' ')) {
            // Declarations of two types (a build-tag file pair) leave it unknown.
            let e = go_vars
                .entry(format!("{}\0{}\0{n}", path::dir(&r.file), r.go_pkg))
                .or_insert_with(|| t.to_string());
            if e != t {
                e.clear();
            }
        }
    }
    let mut ts_fields: HashMap<String, String> = HashMap::default();
    for f in results.iter().flat_map(|r| &r.ts_fields) {
        let mut p = f.splitn(4, '\t');
        if let (Some(c), Some(k), Some(n), Some(t)) = (p.next(), p.next(), p.next(), p.next()) {
            ts_fields.insert(format!("{c}\0{k}"), String::new());
            ts_fields.insert(format!("{c}\0{k}\0{n}"), t.to_string());
        }
    }
    let rs_trait_method: HashSet<String> = results
        .iter()
        .flat_map(|r| &r.defs)
        .filter(|d| d.trait_method)
        .map(|d| d.id.to_string())
        .collect();
    let rs_not_fn: HashSet<String> = results
        .iter()
        // D-152: Python too, for a class listed as a value; D-394: Kotlin, for `Obj.m()`.
        .filter(|r| has_ext(&r.file, ".rs") || has_ext(&r.file, ".py") || is_kotlin(&r.file))
        .flat_map(|r| &r.defs)
        .filter(|d| node(&d.id) == Some(false))
        .map(|d| d.id.to_string())
        .collect();
    // Built from every file: a run holds only some, and the file of a property can be in another.
    let py_props: HashSet<&str> = results
        .iter()
        .flat_map(|r| r.py_props.iter().map(String::as_str))
        .collect();
    let py_rebound: HashSet<&str> = results
        .iter()
        .flat_map(|r| r.py_rebound.iter().map(String::as_str))
        .collect();
    // D-373, D-419: what a function returns; empty for two Rust ones of one id (under `cfg`)
    // that return different types.
    let mut returns: HashMap<&str, &str> = HashMap::default();
    for d in results.iter().flat_map(|r| &r.defs) {
        match returns.entry(&d.id) {
            std::collections::hash_map::Entry::Occupied(mut e) if has_ext(&d.file, ".rs") => {
                if **e.get() != *d.returns {
                    e.insert("");
                }
            }
            // An unknown type first is a different one too.
            e if has_ext(&d.file, ".rs") => {
                e.insert_entry(&d.returns);
            }
            e if !d.returns.is_empty() => {
                e.insert_entry(&d.returns);
            }
            _ => {}
        }
    }
    // D-236: (module file or class id, fixture name) -> the fixture's id and the class it gives,
    // or "". Built from every file, as above. The last definition of a name wins. A `name=`
    // fixture is also under (scope, "\t" + its def) -> its id and fixture name.
    let mut py_fixtures: HashMap<Key2, (&str, String)> = HashMap::default();
    for r in results {
        for f in &r.py_fixtures {
            let mut p = f.splitn(4, '\t');
            let (Some(id), Some(name)) = (p.next(), p.next()) else {
                continue;
            };
            // `scope\tname`: a binding that is no known fixture; it never replaces one.
            let Some(typ) = p.next() else {
                let scope = Some(id).filter(|o| !o.is_empty()).unwrap_or(&r.file);
                (py_fixtures.entry(k2(scope, name))).or_insert(("", String::new()));
                continue;
            };
            let class = if typ.is_empty() {
                String::new()
            } else {
                py.class_of(r, typ)
            };
            let scope = Some(text(&owner, id)).filter(|o| !o.is_empty());
            let scope = scope.unwrap_or(&r.file);
            py_fixtures.insert(k2(scope, name), (id, class));
            // the def of a `name=` fixture, for an import of it
            if let Some(def) = p.next() {
                py_fixtures.insert(k2(scope, &format!("\t{def}")), (id, name.to_string()));
            }
        }
    }
    let anon = anon_ids(results);
    let arities = java_arities(results);
    let kt_sigs = kt_sigs(results.iter().map(|r| &**r));
    let kt_types = KtTypes::new(results, &inherit, &id_file);
    let no_recursion: HashSet<&str> = results
        .iter()
        .flat_map(|r| r.no_recursion.iter().map(String::as_str))
        .collect();
    let mut path_files: HashMap<&str, Vec<&str>> = HashMap::default();
    for f in id_file.values().map(|f| f.as_str()).collect::<HashSet<_>>() {
        for tok in path_tokens(f).collect::<HashSet<_>>() {
            path_files.entry(tok).or_default().push(f);
        }
    }
    let binder = Binder {
        fids: &fids,
        namesakes: [&global_c, &global]
            .map(|index| many(index).map(|n| (n, OnceLock::new())).collect()),
        path_files,
        named_bases: &named_bases,
        anon: &anon,
        arities: &arities,
        py_fixtures: &py_fixtures,
        py_passed: Mutex::default(),
        py_props: &py_props,
        py_rebound: &py_rebound,
        abs_go: &abs_go,
        go_fields: &go_fields,
        go_types: &go_types,
        go_clauses: &clauses,
        go_vars: &go_vars,
        go_generics: &go_generics,
        ts_fields: &ts_fields,
        go_pkg_of: &go_pkg_of,
        go_pkgs: &go_pkgs,
        resolved: &resolved,
        py,
        global: &global,
        local: &local,
        global_c: &global_c,
        local_c: &local_c,
        id_file: &id_file,
        returns: &returns,
        nested: &nested,
        kt_inner: &kt_inner,
        kt_static: &kt_static,
        js_instance: &js_instance,
        kt_ext: &kt_ext,
        private: &private,
        sh_sources: &sh_sources,
        sh_maybe: &sh_maybe,
        sh_sourcers: OnceLock::new(),
        sh_reach: Mutex::default(),
        stubs: &py_stubs,
        inner: &inner,
        owner: &owner,
        export: &export,
        quals: &quals,
        methods: &methods,
        typed_methods: &typed_methods,
        supers: &supers,
        walk_supers: &walk_supers,
        same_name: &same_name,
        open_super: &open_super,
        kt_supers: &kt_supers,
        kt_open: &kt_open,
        imp_targets: &imp_targets,
        go_dots: &go_dots,
        external: &external,
        cs: &cs,
        jl_base: &jl_base,
        cpp: &cpp,
        js_alias: &js_alias,
        ws_names: &ws_names,
        new_ids: &new_ids,
        new_here: &new_here,
        new_file: &new_file,
        new_pos: &new_pos,
        refd: &refd,
        jvm_imp: &jvm_imp,
        php_types: &php_types,
        fqn: &fqn,
        java_types: &java_types,
        jovl: &jovl,
        kt_sigs: &kt_sigs,
        kt_types: &kt_types,
        no_recursion: &no_recursion,
        rs_not_fn: &rs_not_fn,
        rs_trait_method: &rs_trait_method,
        rs_crates: &rs_crates,
        jm: &jm_lock,
    };
    let call_edges: Vec<Vec<Vec<Edge>>> = side_by_side(&call_runs, |run| binder.bind(run));
    drop(binder);
    // Only the calls needed these, and the copies of the nodes and edges come next (#764).
    drop((quals, typed_methods, global, global_c, local_c));
    drop((go_fields, go_vars, export, imp_targets));
    drop((refd, returns, labels));
    let mut jm = jm_lock
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let mut nodes: Vec<Vec<Node>> = Vec::with_capacity(results.len() + 1);
    let mut edges: Vec<Vec<Edge>> = Vec::with_capacity(results.len() + imp_edges.len() + 8);
    // D-177: a Go method edge comes from the node of its receiver type in its own file. A type
    // declared in a sibling file of the package is that file's node (upstream folds same-id
    // nodes, resolution.py); a type of no corpus file gets a node here, as upstream mints one
    // (go.py:699-700).
    let mut go_types: HashMap<String, &str> = HashMap::default();
    for r in results.iter().filter(|r| has_ext(&r.file, ".go")) {
        let label: HashMap<&str, &str> = r
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n.label.as_str()))
            .collect();
        for d in r.defs.iter().filter(|d| d.owner.is_empty()) {
            if label.get(d.id.as_str()) == Some(&d.name.as_str()) {
                let dir = go_owner_dir(&r.file, &r.go_pkg, &clauses);
                go_types
                    .entry(format!("{dir}\x00{}", d.name))
                    .or_insert(&d.id);
            }
        }
    }
    // A C# namespace is one node for every file that declares it, the first file's.
    let mut cs_ns: HashSet<String> = HashSet::default();
    for r in results {
        let mut ns = r.nodes.clone();
        let mut es = r.edges.clone();
        if has_ext(&r.file, ".cs") {
            ns.retain(|n| !n.id.starts_with("csharp_namespace_") || cs_ns.insert(n.id.to_string()));
        }
        if has_ext(&r.file, ".go") {
            let have: HashMap<&str, &str> = r
                .nodes
                .iter()
                .map(|n| (n.id.as_str(), n.label.as_str()))
                .collect();
            let mut minted: HashSet<String> = HashSet::default();
            for e in es.iter_mut().filter(|e| e.relation == Relation::METHOD) {
                let o = text(&owner, &e.target);
                // The plain receiver id can be a var's or a function's too (casefolding), so
                // the type's own node is always looked up.
                if let Some(t) = go_types.get(o) {
                    e.source = (*t).into();
                } else if let Some((_, ty)) = o.split_once('\x00') {
                    // An id held by a node that is not this type is no type node: mint a
                    // separate one beside it (ponytail: `_type` suffix, not collision-proofed).
                    if have.get(e.source.as_str()).is_some_and(|l| *l != ty) {
                        e.source = format!("{}_type", e.source).into();
                    }
                    if !have.contains_key(e.source.as_str()) && minted.insert(e.source.to_string())
                    {
                        ns.push(Node {
                            id: e.source,
                            label: ty.into(),
                            file_type: "code".into(),
                            source_file: e.source_file.to_string().into(),
                            source_location: e.source_location.to_string().into(),
                            ..Node::default()
                        });
                    }
                }
            }
        }
        nodes.push(ns);
        edges.push(es);
    }
    edges.push(guided); // import-guided
    for parts in call_edges {
        edges.extend(parts);
    }
    edges.push(inherit);
    let mut at: HashMap<(String, String), usize> = HashMap::default();
    for (mut e, target, key) in groovy_imps {
        e.target = target
            .unwrap_or_else(|| {
                groovy_ref
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| make_id(&[&key[1]]))
            })
            .into();
        match at.entry((e.source.to_string(), e.target.to_string())) {
            std::collections::hash_map::Entry::Occupied(o) => jvm_edges[*o.get()] = e,
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert(jvm_edges.len());
                jvm_edges.push(e);
            }
        }
    }
    edges.push(jvm_edges);
    edges.push(php_imps);
    edges.push(jm.edges(&mut |s: &str| file_of(s)));
    edges.push(py_syms);
    edges.push(rs_syms);
    // D-248 (upstream build.py): a specific relation on the pair wins over `uses`.
    push_unlinked(&mut edges, py_uses);
    // D-266, #928: `Repo.new` calls the class, `App::Repo.find` its method; upstream adds it only to a pair that has no edge.
    push_unlinked(&mut edges, ruby_const_calls(results, &supers, &open_super));
    // A method whose type is in the sibling file of the same stem.
    let mut owned: Vec<Edge> = Vec::new();
    for r in results {
        // method id -> type id, and whether the edge is a C/C++ `method` (#311, D-167): not for a
        // constructor or destructor, which upstream makes no node of
        let mut in_sibling: HashMap<&str, (&str, bool)> = HashMap::default();
        let ext = to_lower(lang_ext(&r.file));
        let c_fam = is_c_source(&ext) || is_c_header(&ext);
        for d in &r.defs {
            let o = text(&owner, &d.id);
            if !d.owner.is_empty() && !o.contains('\x00') {
                let class = super::cpp::cpp_split_qual(&d.owner).1;
                let class = if c_fam {
                    super::cpp::cpp_base_name(class)
                } else {
                    class
                };
                let ctor = d.name.starts_with('~') || class == d.name;
                in_sibling.insert(&d.id, (o, c_fam && !ctor));
            }
        }
        if in_sibling.is_empty() {
            continue;
        }
        for e in &r.edges {
            // the file's contains edge gives the location
            if let Some(&(o, method)) = in_sibling.get(e.target.as_str())
                && !o.is_empty()
                && e.relation == Relation::CONTAINS
            {
                let mut e = e.clone();
                e.source = o.into();
                if method {
                    e.relation = Relation::METHOD;
                }
                owned.push(e);
            }
        }
    }
    edges.push(owned);

    // D-247: the module nodes whose import moved to a stub.
    let mut rs_use_moved: HashSet<String> = HashSet::default();
    let rs_use_names: HashSet<&str> = rs_use_stub.keys().map(|k| k[1].as_str()).collect();
    // A Go corpus has as many import edges as all the rest, so they go in parts too.
    for recs in imp_edges {
        let mut part = Vec::with_capacity(recs.len());
        for mut e in recs {
            if e.external && rs_use_names.contains(e.tgt.as_str()) {
                if let Some(stub) = rs_use_stub.get(&k2(&e.imp.file, &e.tgt)) {
                    rs_use_moved.insert(std::mem::replace(&mut e.tgt, stub.clone()));
                } else {
                    rs_use_kept.insert(e.tgt.clone());
                }
            }
            let mut relation = e.rel;
            if relation == Relation::default() {
                relation = if e.external {
                    Relation::IMPORTS
                } else {
                    Relation::IMPORTS_FROM
                };
            }
            let mut edge = Edge {
                source: (&e.imp.file_id).into(),
                target: e.tgt.into(),
                relation,
                confidence: Confidence::EXTRACTED,
                source_file: file_of(&e.imp.file),
                source_location: e.loc.unwrap_or(e.imp.loc),
                ..Edge::default()
            };
            if relation == Relation::DYNAMIC_IMPORT {
                edge.source_location = Loc::default(); // upstream writes none
            }
            if e.reexport && super::jsmodules::js_like(&e.imp.file) {
                edge.context = "re-export";
            }
            if e.submodule {
                edge.context = "submodule_import";
            }
            edge.set_type_only(e.type_only);
            edge.set_deferred(e.deferred);
            part.push(edge);
        }
        edges.push(part);
    }
    let mut out_nodes: Vec<Node> = imp_nodes;
    out_nodes.retain(|n| {
        !groovy_stubs.contains(n.id.as_str())
            && (!rs_use_moved.contains(n.id.as_str()) || rs_use_kept.contains(n.id.as_str()))
    });
    out_nodes.extend(stubs);
    let mut out_edges: Vec<Edge> = Vec::new();

    // D-244: each directory with `.tf` files is a `Terraform module: <dir>` anchor that
    // contains them, and a local module source that names one is a `module_source` edge to it,
    // as upstream `resolve_terraform_modules`. A non-local source is a concept node.
    let mut tf_dirs: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for f in files.iter().filter(|f| has_ext(f, ".tf")) {
        tf_dirs.entry(path::dir(f)).or_default().push(f);
    }
    // Directories whose names fold to one id (`a-b`, `a_b`) each take a salted anchor id.
    let mut folded: HashMap<String, usize> = HashMap::default();
    for dir in tf_dirs.keys() {
        *folded.entry(make_id(&["tfmodule", dir])).or_default() += 1;
    }
    // An anchor never overwrites a node a file made (a directory named `tfmodule`).
    let taken: HashSet<Text> = nodes
        .iter()
        .flatten()
        .chain(&out_nodes)
        .filter(|_| !tf_dirs.is_empty())
        .map(|n| n.id)
        .collect();
    let mut anchors: HashMap<&str, String> = HashMap::default();
    let mut anchor_ids: HashSet<String> = HashSet::default();
    for (dir, members) in &tf_dirs {
        let mut dir_id = make_id(&["tfmodule", dir]);
        if folded[&dir_id] > 1 || taken.contains(dir_id.as_str()) {
            dir_id = salt_id(&dir_id, dir);
        }
        out_nodes.push(Node {
            id: (&dir_id).into(),
            label: format!("Terraform module: {dir}").into(),
            file_type: "code".into(),
            source_file: members.iter().min().map_or("", |f| f).into(),
            ..Node::default()
        });
        for f in members {
            out_edges.push(Edge {
                source: (&dir_id).into(),
                target: fids.of(f).into(),
                relation: Relation::CONTAINS,
                confidence: Confidence::EXTRACTED,
                source_file: file_of(f),
                ..Edge::default()
            });
        }
        anchor_ids.insert(dir_id.clone());
        anchors.insert(dir, dir_id);
    }
    let mut mod_seen: HashSet<String> = HashSet::default();
    // The null-label wrapper chain keeps Go's caller relation, which is wider than the edges:
    // every module call with a source, literal or not, local or not, is a caller of its cleaned
    // source, labelled with the first spelling seen for that id.
    let mut mod_dirs: HashMap<String, String> = HashMap::default();
    let mut callers: Vec<(&str, String)> = Vec::new();
    for r in results {
        for m in &r.mod_refs {
            let target = &m.source;
            let local = is_local_source(target);
            let dir = if local {
                path::clean(&path::join(&[&path::dir(&m.file), target]))
            } else {
                target.clone()
            };
            let called = mod_dirs
                .entry(make_id(&["tfmodule", &dir]))
                .or_insert_with(|| dir.clone());
            callers.push((&m.from_id, called.clone()));
            if !m.plain {
                continue;
            }
            if local {
                // An absolute path, or a directory the corpus has no `.tf` file in, gives nothing.
                if !m.source.starts_with('/')
                    && let Some(anchor) = anchors.get(dir.as_str())
                {
                    out_edges.push(Edge {
                        source: (&m.from_id).into(),
                        target: anchor.into(),
                        relation: crate::model::rel("module_source"),
                        confidence: Confidence::EXTRACTED,
                        source_file: file_of(&m.file),
                        source_location: m.loc,
                        ..Edge::default()
                    });
                }
                continue;
            }
            let mut ext_id = make_id(&["tfmodule", target]);
            // A source spelled as a scanned directory must not be its anchor.
            if anchor_ids.contains(&ext_id) {
                ext_id = make_id(&["tfsource", target]);
            }
            if mod_seen.insert(ext_id.clone()) {
                out_nodes.push(Node {
                    id: (&ext_id).into(),
                    label: target.into(),
                    file_type: "concept".into(),
                    ..Node::default()
                });
            }
            out_edges.push(Edge {
                source: (&m.from_id).into(),
                target: ext_id.into(),
                relation: Relation::REFERENCES,
                confidence: Confidence::EXTRACTED,
                source_file: file_of(&m.file),
                source_location: m.loc,
                ..Edge::default()
            });
        }
    }

    resolve_ejs_includes(&mut edges, &nodes, &mut out_nodes, files, &fids);
    nodes.push(out_nodes);
    edges.push(out_edges);
    edges.push(md_edges);
    edges.push(super::json_resolve::config_edges(results, &corpus, &fids));

    // Stage C: complete partial null-label ids; it writes to the nodes, so it gets a joined copy.
    if results.iter().any(|r| !r.null_labels.is_empty()) {
        let mut out = join(std::mem::take(&mut nodes), std::mem::take(&mut edges));
        resolve_null_labels(results, &callers, &mut out);
        nodes = vec![out.nodes];
        edges = vec![out.edges];
    }

    nested.retain(|id| is_kotlin(text(&id_file, id)));
    // The passes only read the graph, and the chains add calls alone, which no dispatch reads:
    // side by side.
    let (chains, mut dispatch) = std::thread::scope(|s| {
        let chains = spawn(s, || {
            resolve_java_chains(
                results,
                &owner,
                &id_file,
                &methods,
                &supers,
                &edged_super,
                &edges,
            )
        });
        // graphify-rs-0gc.91 (D-105): the same for Java and Kotlin interfaces.
        let jvm = spawn(s, || {
            resolve_jvm_dispatch(&nodes, &edges, &jlater, &nested, &kt_sigs)
        });
        // D-204: and Swift protocols (`swift_dispatch.py`).
        let swift = spawn(s, || resolve_swift_dispatch(&nodes, &edges));
        // D-136: Go interfaces are implemented implicitly, by method set.
        let go = spawn(s, || resolve_go_dispatch(results, &nodes));
        // C# interface dispatch: join a single-implementer interface's method to the
        // implementing method so directed walks do not stop at the interface.
        let mut dispatch = resolve_c_sharp_dispatch(results, &nodes, &edges, &explicit);
        dispatch.extend(joined(jvm));
        dispatch.extend(joined(swift));
        dispatch.extend(joined(go));
        (joined(chains), dispatch)
    });
    edges.push(chains);
    // D-195: a COBOL `PERFORM` of a paragraph of a copybook, or of the program that copies it.
    dispatch.extend(super::cobol::copybook_performs(results, &edges));
    edges.push(dispatch);
    let (ex_nodes, ex_edges) = super::elixir::resolve(results, &nodes);
    nodes.push(ex_nodes);
    edges.push(ex_edges);
    // B12, D-260: an out-of-line C++ definition becomes its in-class declaration.
    cpp.fold_members(&mut nodes, &mut edges);
    // D-150: a class forward declaration becomes the definition its file includes.
    cpp.fold_forwards(&mut nodes, &mut edges);
    super::objc::resolve(results, &mut nodes, &mut edges);
    super::razor::bind_csharp(results, &cs, &mut nodes, &mut edges);
    super::dart::bind_files(results, &mut nodes, &mut edges);
    super::sql::bind_stubs(results, &mut nodes, &mut edges);
    super::erlang::bind(results, &mut nodes, &mut edges);
    super::ocaml::bind_stubs(results, &mut nodes, &mut edges);
    super::r::bind(results, &mut nodes, &mut edges);
    super::fortran::bind(results, &mut nodes, &mut edges);
    super::solidity::bind(results, &mut nodes, &mut edges);
    super::blood::bind(results, &nodes, &mut edges);
    super::vbnet::resolve(results, &mut nodes, &mut edges);
    super::commonlisp::bind(results, &mut nodes, &mut edges);
    super::razor::rewire_injects(&mut nodes, &mut edges);
    // After every pass that binds a name (D-542).
    super::blade::bind(results, &mut nodes, &mut edges);
    // D-201: a Java type an explicit import names that no file of the corpus holds.
    super::java_fqn::rewire(results, &mut nodes, &mut edges);
    // D-193: the `uses` units, base classes and inherited calls of Pascal files, and form handlers.
    let (pas_nodes, pas_edges) =
        super::pascal_resolve::resolve_pascal(results, files, &nodes, &edges);
    nodes.push(pas_nodes);
    edges.push(pas_edges);
    drop_taken_py_values(&mut nodes, &mut edges);
    rust_constructions(&nodes, &mut edges);
    super::idsalt::fold_cs_nested(&cs_halves, &mut nodes, &mut edges);
    super::sql::bind_schemas(&mut nodes, &mut edges);
    // After every pass that adds a call.
    redirect_constructions(results, &mut edges);
    (nodes, edges)
}

/// The constructor method of the language `file` is read as. Java (D-128) and C# (D-127) bind a
/// construction in their own passes.
fn constructor_name(file: &str) -> Option<&'static str> {
    Some(match to_lower(lang_ext(file)).as_ref() {
        ".py" | ".pyi" => "__init__",
        ".js" | ".jsx" | ".mjs" | ".cjs" | ".ts" | ".tsx" | ".mts" | ".cts" => "constructor",
        ".php" | ".phtml" => "__construct",
        ".rb" | ".rake" => "initialize",
        _ => return None,
    })
}

/// #1007, upstream `_redirect_construction_calls_to_constructors`: a `calls` edge on a class that
/// writes a constructor moves to the constructor, unless the constructor would then call itself.
/// The `method` edge of a constructor gets the context `constructor`, so that the queries on the
/// class find its callers (D-1270). The graph build merges the edges that become one.
fn redirect_constructions(results: &[Cow<'_, Result>], edges: &mut [Vec<Edge>]) {
    // Method id -> its constructor name; `init` can share the id of `__init__`. A JS/TS
    // `static constructor()` is no constructor; one node can hold it and the real one.
    let names: HashMap<&str, &str> = (results.iter().flat_map(|r| &r.defs))
        .filter(|d| !d.is_static || d.is_instance)
        .filter(|d| {
            matches!(d.name.as_str(), "__init__" | "constructor" | "initialize")
                || d.name.eq_ignore_ascii_case("__construct")
        })
        .map(|d| (d.id.as_str(), d.name.as_str()))
        .collect();
    let mut ctor_of: HashMap<Text, Text> = HashMap::default();
    for e in (edges.iter_mut().flatten()).filter(|e| e.relation == Relation::METHOD) {
        let Some(want) = constructor_name(e.source_file.as_str()) else {
            continue;
        };
        // PHP method names match in any ASCII case.
        let is_ctor = names
            .get(e.target.as_str())
            .is_some_and(|n| *n == want || want == "__construct" && n.eq_ignore_ascii_case(want));
        if is_ctor {
            e.context = "constructor";
            ctor_of.insert(e.source, e.target);
        }
    }
    if ctor_of.is_empty() {
        return;
    }
    for e in (edges.iter_mut().flatten()).filter(|e| e.relation == Relation::CALLS) {
        if let Some(&ctor) = ctor_of.get(&e.target)
            && ctor != e.source
        {
            e.target = ctor;
        }
    }
}

/// #845: a Rust call of a type (`Point(1, 2)`) is a `references` edge with context
/// `constructor`, as upstream marks it: the target of a `.rs` call is no `name()` node. A
/// graph holds one `references` edge per pair, and this one comes first, so it takes the
/// confidence of a signature reference it replaces.
fn rust_constructions(nodes: &[Vec<Node>], edges: &mut [Vec<Edge>]) {
    let rust = |e: &Edge| has_ext(e.source_file.as_str(), ".rs");
    let call = |e: &Edge| e.relation == Relation::CALLS && rust(e);
    if !edges.iter().flatten().any(call) {
        return;
    }
    let values: HashSet<&str> = (nodes.iter().flatten())
        .filter(|n| !n.label.ends_with(')'))
        .map(|n| n.id.as_str())
        .collect();
    let extracted: HashSet<(Text, Text)> = (edges.iter().flatten())
        .filter(|e| {
            e.relation == Relation::REFERENCES && e.confidence == Confidence::EXTRACTED && rust(e)
        })
        .map(|e| (e.source, e.target))
        .collect();
    for e in edges.iter_mut().flatten() {
        if call(e) && values.contains(e.target.as_str()) {
            e.relation = Relation::REFERENCES;
            e.context = "constructor";
            if extracted.contains(&(e.source, e.target)) {
                e.confidence = Confidence::EXTRACTED;
                e.confidence_score = 1.0;
            }
        }
    }
}

/// D-265, D-390, D-391: takes out a Python variable, field or Enum member, or a Java or C# field,
/// whose id a node of another file or a stub also has (`a.py`'s `b_py` and the file `a/py/b.py`),
/// with its edge: an earlier node never loses its id to one.
fn drop_taken_py_values(nodes: &mut [Vec<Node>], edges: &mut [Vec<Edge>]) {
    // JS/TS consts (D-340) do not step aside here.
    let is_value =
        |n: &&Node| n.attributes.contains_key(PY_VALUE) || n.attributes.contains_key(MEMBER_VALUE);
    let mut file: HashMap<&str, &str> = HashMap::default();
    let mut lost: HashSet<(String, String)> = HashSet::default();
    for n in nodes.iter().flatten().filter(is_value) {
        if file.contains_key(n.id.as_str()) {
            lost.insert((n.id.to_string(), n.source_file.to_string()));
        } else {
            file.insert(&n.id, &n.source_file);
        }
    }
    if file.is_empty() {
        return;
    }
    for n in nodes.iter().flatten().filter(|n| !is_value(n)) {
        if let Some(f) = file.get(n.id.as_str()) {
            lost.insert((n.id.to_string(), (*f).to_string()));
        }
    }
    if lost.is_empty() {
        return;
    }
    for ns in nodes {
        ns.retain(|n| {
            !is_value(&n) || !lost.contains(&(n.id.to_string(), n.source_file.to_string()))
        });
    }
    for es in edges {
        es.retain(|e| {
            !matches!(e.relation.as_str(), "contains" | "defines" | "case_of")
                || !lost.contains(&(e.target.to_string(), e.source_file.to_string()))
        });
    }
}

/// The import edges and the external dependency nodes (the goroutine of `resolve.go:175`, run
/// in the same order). `targets` holds the targets of each import, per result.
fn import_edges<'r>(
    results: &'r [Cow<'_, Result>],
    targets: &[Vec<Vec<String>>],
    jvm_hit: &HashSet<Key2>,
    rs_root_names: &HashSet<[String; 3]>,
    corpus: &Corpus,
    cs_decls: &OnceLock<CsDecls<'r>>,
) -> (Vec<Node>, Vec<Vec<ImpRec<'r>>>) {
    fn push<'r>(parts: &mut Vec<Vec<ImpRec<'r>>>, n: &mut usize, e: ImpRec<'r>) {
        if (*n).is_multiple_of(IMP_PART) {
            parts.push(Vec::with_capacity(IMP_PART));
        }
        parts[*n / IMP_PART].push(e);
        *n += 1;
    }
    let mut imp_nodes: Vec<Node> = Vec::new();
    let mut parts: Vec<Vec<ImpRec<'r>>> = Vec::new();
    let mut ext_seen: HashSet<String> = HashSet::default();
    // A file can import from one module twice (a type import and a value import); only one
    // imports_from edge survives, so TypeOnly is the AND over every import of that target.
    let mut imp_edge: HashMap<u64, u32> = HashMap::default();
    let mut src_num: HashMap<&str, u32> = HashMap::default();
    let mut tgt_num: HashMap<String, u32> = HashMap::default();
    let mut tgt_ids: HashMap<&str, (String, u32)> = HashMap::default();
    let mut dyn_seen: HashSet<(String, String, Relation)> = HashSet::default();
    let mut up_seen: HashSet<(String, String, Relation)> = HashSet::default();
    let mut n = 0usize;
    // D-107: the ids of the corpus files, which an absolute bash `source` never takes.
    let file_ids: HashSet<String> = results.iter().map(|r| make_id(&[&r.file])).collect();
    // #535, #707: the files `idsalt` gave another id than their path's.
    let fids = FileIds::new(results);
    let dep_node = |spec: &str, id: &str| Node {
        id: id.into(),
        label: spec.into(),
        file_type: "concept".into(),
        ..Node::default()
    };
    for (r, tg) in results.iter().zip(targets) {
        // a file-level import hides dynamic_import
        let mut file_has: Option<HashSet<String>> = None;
        if r.imps.iter().any(|im| im.dynamic == DYN_IMPORT) {
            let mut fh = HashSet::default();
            for (im, ts) in r.imps.iter().zip(tg) {
                if im.dynamic == DYN_IMPORT
                    || (im.dynamic == DYN_DEFERRED && im.file_id != fids.of(&im.file))
                    || (im.dynamic == 0 && js_self_fallback(im, ts))
                {
                    continue;
                }
                for t in ts {
                    fh.insert(fids.of(t));
                }
                if ts.is_empty() && im.dynamic == DYN_DEFERRED {
                    fh.insert(make_id(&[&im.spec]));
                }
            }
            file_has = Some(fh);
        }
        let c_fam = {
            let ext = to_lower(lang_ext(&r.file));
            is_c_source(&ext) || is_c_header(&ext)
        };
        // D-201: the specifiers a file's rescued `import()` calls name.
        let rescued: HashSet<&str> = r
            .imps
            .iter()
            .filter(|o| o.dynamic == DYN_IMPORT)
            .map(|o| o.spec.as_str())
            .collect();
        for (im, targets) in r.imps.iter().zip(tg) {
            let next = src_num.len() as u32;
            let src = *src_num.entry(&im.file_id).or_insert(next);
            if im.dynamic == 0 && js_self_fallback(im, targets) {
                continue;
            }
            if im.dynamic != 0 {
                let relation = if im.dynamic == DYN_DEFERRED {
                    Relation::IMPORTS_FROM
                } else {
                    Relation::DYNAMIC_IMPORT
                };
                let mut tgts: Vec<String> = targets.iter().map(|t| fids.of(t)).collect();
                let external = tgts.is_empty();
                if external {
                    // D-181: an external JS/TS specifier is `ref_<package>`, as upstream.
                    // A deferred `import()` is `ref_`; a rescued `import()` is the bare
                    // package id (`_resolve_rescued_specifier`), labelled by the specifier.
                    let bare_dyn = relation == Relation::DYNAMIC_IMPORT
                        && plain_js(&im.file)
                        && !im.spec.starts_with('.');
                    // D-201: a rescued `import('./x')` of a file the corpus lacks is a code node
                    // labelled by the specifier at the path it names (`extract.py:2902`); the
                    // deferred edge of a function that makes the same call ends on it.
                    let dyn_file = (plain_js(&im.file)
                        && im.spec.starts_with('.')
                        && (relation == Relation::DYNAMIC_IMPORT
                            || rescued.contains(im.spec.as_str())))
                    .then(|| path::clean(&path::join(&[&path::dir(&im.file), &im.spec])));
                    let dep = if let Some(sf) = &dyn_file {
                        make_id(&[sf])
                    } else if bare_dyn {
                        make_id(&[&js_pkg_root(&im.spec)])
                    } else if plain_js(&im.file) {
                        js_ref_id(&im.spec).unwrap_or_default()
                    } else {
                        make_id(&[&im.spec])
                    };
                    if dep.is_empty() {
                        continue;
                    }
                    if ext_seen.insert(dep.clone()) {
                        let label = if plain_js(&im.file) && !bare_dyn {
                            &dep
                        } else {
                            &im.spec
                        };
                        let mut node = dep_node(label, &dep);
                        if let Some(sf) = dyn_file {
                            node.label = (&im.spec).into();
                            node.file_type = "code".into();
                            node.source_file = sf.into();
                        }
                        imp_nodes.push(node);
                    }
                    tgts.push(dep);
                }
                for t in tgts {
                    let key = (im.file_id.clone(), t.clone(), relation);
                    if dyn_seen.contains(&key)
                        || (relation == Relation::DYNAMIC_IMPORT
                            && file_has.as_ref().is_some_and(|f| f.contains(&t)))
                    {
                        continue;
                    }
                    dyn_seen.insert(key);
                    // deferred wins, as upstream
                    if let Some(&tn) = tgt_num.get(&t)
                        && let Some(&i) = imp_edge.get(&((u64::from(src) << 32) | u64::from(tn)))
                        && im.dynamic == DYN_DEFERRED
                    {
                        let e = &mut parts[i as usize / IMP_PART][i as usize % IMP_PART];
                        // import() site wins
                        (e.deferred, e.imp, e.type_only, e.reexport) = (true, im, false, false);
                        continue;
                    }
                    push(
                        &mut parts,
                        &mut n,
                        ImpRec {
                            imp: im,
                            reexport: im.export,
                            submodule: false,
                            tgt: t,
                            rel: relation,
                            type_only: false,
                            external,
                            deferred: im.dynamic == DYN_DEFERRED,
                            loc: None,
                        },
                    );
                }
                continue;
            }
            for target in targets {
                let (tid, tnum) = match tgt_ids.get(target.as_str()) {
                    Some(v) => v.clone(),
                    None => {
                        let id = fids.of(target);
                        let next = tgt_num.len() as u32;
                        let num = *tgt_num.entry(id.clone()).or_insert(next);
                        tgt_ids.insert(target, (id.clone(), num));
                        (id, num)
                    }
                };
                if dyn_seen.contains(&(im.file_id.clone(), tid.clone(), Relation::IMPORTS_FROM)) {
                    continue;
                }
                let submodule = im.from_import && has_ext(&im.file, ".py") && {
                    let m = py_stem(target).map(|m| m.strip_suffix("/__init__").unwrap_or(m));
                    m.is_some_and(|m| im.names.iter().any(|n| path::base(m) == *n))
                        && *target != resolve_py_module(&im.file, &im.spec, corpus)
                };
                let ekey = (u64::from(src) << 32) | u64::from(tnum);
                if let Some(&i) = imp_edge.get(&ekey) {
                    let rec = &mut parts[i as usize / IMP_PART][i as usize % IMP_PART];
                    rec.reexport = im.export;
                    rec.submodule |= submodule;
                    if !im.type_only {
                        rec.type_only = false;
                    }
                    continue;
                }
                imp_edge.insert(ekey, n as u32);
                push(
                    &mut parts,
                    &mut n,
                    ImpRec {
                        imp: im,
                        reexport: im.export,
                        submodule,
                        tgt: tid,
                        // D-134: a resolved C include is `imports`, as upstream; so is a Lua
                        // `require` (#788).
                        rel: if c_fam || matches!(lang_ext(&im.file), ".lua" | ".luau" | ".toc") {
                            Relation::IMPORTS
                        } else {
                            Relation::default()
                        },
                        type_only: im.type_only,
                        external: false,
                        deferred: false,
                        loc: None,
                    },
                );
            }
            // D-181: an import outside the corpus is the node upstream names it, by the rule of
            // its language (`upstream_imports`).
            if targets.is_empty()
                && !jvm_hit.contains(&k2(&im.file, &im.spec))
                && let Some(ups) = upstream_imports(im, corpus, &fids)
            {
                // A Rust `use` group binding carries its own line after a tab. By id, read once:
                // a group of n names else reads all n for each.
                let mut lines: HashMap<String, Loc> = HashMap::default();
                // #932: a declaration of the corpus has its own edge.
                let bound: HashSet<String> = (im.up.iter())
                    .map(|u| u.split('\t').next().unwrap_or_default())
                    .filter(|_| !rs_root_names.is_empty())
                    .filter(|m| {
                        let key = [&im.file, &im.spec, *m].map(str::to_string);
                        rs_root_names.contains(&key)
                    })
                    .map(|m| make_id(&[m]))
                    .collect();
                for u in &im.up {
                    if let Some((m, at)) = u.split_once('\t')
                        && let Ok(at) = at.parse()
                    {
                        lines.entry(make_id(&[m])).or_insert(Loc(at));
                    }
                }
                // #871: a C# `using` of a namespace or type of the corpus ends on its node.
                let cs = (im.up.first()).filter(|_| has_ext(&im.file, ".cs"));
                let cs = cs.and_then(|up| {
                    let decls = cs_decls.get_or_init(|| cs_decls_of(results));
                    decls.using(up, &im.file)
                });
                for (dep, relation) in ups {
                    let known = cs.is_some();
                    let dep = cs.clone().unwrap_or(dep);
                    if bound.contains(&dep)
                        // The id of a missing `#include` can be the id of another file.
                        || is_dm(&im.file) && file_ids.contains(&dep)
                        || !up_seen.insert((im.file_id.clone(), dep.clone(), relation))
                    {
                        continue;
                    }
                    if !known && ext_seen.insert(dep.clone()) {
                        imp_nodes.push(dep_node(&dep, &dep));
                    }
                    let loc = lines.get(dep.as_str()).copied();
                    push(
                        &mut parts,
                        &mut n,
                        ImpRec {
                            imp: im,
                            reexport: im.export,
                            submodule: false,
                            tgt: dep,
                            rel: relation,
                            type_only: im.type_only,
                            external: true,
                            deferred: false,
                            loc,
                        },
                    );
                }
                continue;
            }
            // D-175: a Go import outside the corpus is the sink `go_pkg_<path>`, labelled by its
            // id and reached by `imports_from` (upstream go.py:854-868); Go made a concept node
            // labelled with the path and the relation `imports`.
            let go_ext = has_ext(&im.file, ".go");
            let dep = if go_ext {
                make_id(&["go", "pkg", &im.spec])
            } else {
                make_id(&[&im.spec])
            };
            // A bare `from . import x` has no module name to mint a node from.
            if !targets.is_empty() || dep.is_empty() || jvm_hit.contains(&k2(&im.file, &im.spec)) {
                continue;
            }
            // D-107: an absolute bash `source /x.sh` stays external, but its node id must not be
            // the id of the in-root file of the same relative path.
            if im.spec.starts_with('/')
                && corpus.family(&im.file) == "shell"
                && file_ids.contains(&dep)
            {
                continue;
            }
            if ext_seen.insert(dep.clone()) {
                // D-134: a C include is labelled by its normalised module stem
                // (`make_id(stem)`: `my-lib.h` -> `my_lib`), as upstream.
                let label = if go_ext {
                    dep.clone()
                } else if c_fam {
                    let base = im.spec.rsplit('/').next().unwrap_or_default();
                    make_id(&[base.split('.').next().unwrap_or_default()])
                } else {
                    im.spec.clone()
                };
                imp_nodes.push(dep_node(
                    if label.is_empty() { &im.spec } else { &label },
                    &dep,
                ));
            }
            push(
                &mut parts,
                &mut n,
                ImpRec {
                    imp: im,
                    reexport: im.export,
                    submodule: false,
                    tgt: dep,
                    rel: if go_ext {
                        Relation::IMPORTS_FROM
                    } else {
                        Relation::default()
                    },
                    type_only: false,
                    external: true,
                    deferred: false,
                    loc: None,
                },
            );
        }
    }
    (imp_nodes, parts)
}

/// A JS or TS source file; a Vue, Svelte or Astro component has its own stubs upstream
/// (`extract.py:2855-2955`) and keeps the rule it had.
fn plain_js(file: &str) -> bool {
    matches!(
        to_lower(lang_ext(file)).as_str(),
        ".js" | ".jsx" | ".mjs" | ".cjs" | ".ts" | ".tsx" | ".mts" | ".cts"
    ) || file.ends_with(".js.liquid")
}

/// Whether the specifiers `file` imports resolve as JS/TS ones: [`js_like`], or a `.js.liquid`
/// asset, which is Liquid for name binding (D-483).
pub(super) fn js_imports(file: &str) -> bool {
    js_like(file) || file.ends_with(".js.liquid")
}

/// D-181: `ref_<package>` of an external JS/TS specifier, or `ref_<specifier>` for a relative one
/// (upstream `resolution.py:982-1033`, `extract.py:1186-1194`); `None` for `pkg/`, which has no
/// module name.
fn js_ref_id(spec: &str) -> Option<String> {
    if spec.starts_with('.') {
        return Some(make_id(&["ref", spec]));
    }
    if spec.rsplit('/').next().is_none_or(str::is_empty) {
        return None;
    }
    Some(make_id(&["ref", &js_pkg_root(spec)]))
}

/// The package a bare/scoped specifier names (`@a/b/c` -> `@a/b`, `lodash/fp` -> `lodash`).
fn js_pkg_root(spec: &str) -> String {
    let mut segs = spec.split('/');
    let first = segs.next().unwrap_or_default();
    match (spec.starts_with('@'), segs.next()) {
        (true, Some(second)) => format!("{first}/{second}"),
        _ => first.to_string(),
    }
}

/// Whether `file` is DreamMaker source.
fn is_dm(file: &str) -> bool {
    [".dm", ".dme"]
        .iter()
        .any(|e| equal_fold(lang_ext(file), e))
}

/// D-181: the (node id, relation) pairs upstream 0.9.126 makes for an import that names no corpus
/// file. The id is `make_id` of the module name its language's `_import_*` reads; the node is a
/// leaf stub labelled by its id (`build.py:353-377`). `None`: the language keeps the rule it had.
fn upstream_imports(
    im: &Imp,
    corpus: &Corpus,
    fids: &FileIds<'_>,
) -> Option<Vec<(String, Relation)>> {
    let one = |relation: Relation, name: &str| {
        let id = make_id(&[name]);
        if id.is_empty() {
            Vec::new()
        } else {
            vec![(id, relation)]
        }
    };
    let ext = to_lower(corpus.ext_of(&im.file));
    // An extractor that read the modules itself (Rust `use`, C# `using`, Lua `require`).
    let named = |relation: Relation| {
        let mut out = Vec::new();
        for name in &im.up {
            out.extend(one(relation, name.split('\t').next().unwrap_or_default()));
        }
        out
    };
    let relation = match ext.as_str() {
        ".rs" => Relation::IMPORTS_FROM,
        _ => Relation::IMPORTS,
    };
    // A bare Bash `source lib.sh` (`bash.py:786-798`) carries its spec; the script may have no
    // extension (a shebang).
    if !im.up.is_empty()
        && matches!(
            ext.as_str(),
            ".rs" | ".cs" | ".lua" | ".luau" | ".toc" | ".sh" | ".bash" | ""
        )
    {
        return Some(named(relation));
    }
    Some(match ext.as_str() {
        // `extract.py:1280-1316`: the last segment of the path (D-195: Groovy's `_import_java` too).
        ".java" | ".groovy" | ".gradle" => one(
            Relation::IMPORTS,
            im.spec.rsplit('.').next().unwrap_or_default(),
        ),
        // `extractors/cobol.py`: the copybook file a `COPY` names.
        ".cbl" | ".cob" | ".cobol" | ".cpy" => Some(fids.of(&im.spec))
            .filter(|id| !id.is_empty())
            .map(|id| (id, Relation::IMPORTS_FROM))
            .into_iter()
            .collect(),
        // `extract.py:1408-1463`: the last segment, none for a wildcard (not recorded).
        ".kt" | ".kts" => one(
            Relation::IMPORTS,
            trim_space(im.spec.rsplit('.').next().unwrap_or_default()),
        ),
        // `extract.py:1466-1483`: the first identifier of the declaration, so `scala.a.B` is `scala`.
        ".scala" | ".sc" => {
            let first = im
                .spec
                .split('.')
                .next()
                .unwrap_or_default()
                .trim_matches(['{', '}', ' ']);
            if first == "_" {
                Vec::new()
            } else {
                one(Relation::IMPORTS, first)
            }
        }
        // D-204: `_import_swift` (`extract.py:1920`): the module, whose node the extractor made.
        ".cs" | ".lua" | ".luau" | ".toc" | ".swift" => one(Relation::IMPORTS, &im.spec),
        // #932: a file that imports itself.
        ".zig" | ".dm" | ".dme" if path::join(&[&path::dir(&im.file), &im.spec]) == im.file => {
            Vec::new()
        }
        // `zig.py:62-82`: the file name of the path, up to its first dot.
        ".zig" => one(
            Relation::IMPORTS_FROM,
            im.spec
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .split('.')
                .next()
                .unwrap_or_default(),
        ),
        ".py" => py_external(im, corpus),
        ".dm" | ".dme" => one(Relation::IMPORTS, &im.spec),
        ".ps1" | ".psm1" | ".psd1" => one(Relation::IMPORTS_FROM, &im.spec),
        // A `source()` of no corpus file: upstream's edge dangles and its build drops it.
        ".r" => Vec::new(),
        ".rs" => one(Relation::IMPORTS_FROM, &im.spec),
        // An empty `up`: a `require` outside a declarator, which upstream drops.
        _ if plain_js(&im.file) && im.up.is_empty() => js_ref_id(&im.spec)
            .map(|id| vec![(id, Relation::IMPORTS_FROM)])
            .unwrap_or_default(),
        _ if plain_js(&im.file) => Vec::new(),
        _ => return None,
    })
}

/// D-181 (upstream `extract.py:974-1143`): an external Python import is `imports` of the dotted
/// module for `import m`, and `imports_from` for `from m import ...`. A relative `from` that
/// names no file is the module path under the scan root (`_missing_relative_module_name`, or
/// `ref:<spec>` above it); an absolute one naming a directory with no `__init__.py` makes no
/// edge (a namespace package, upstream's marker).
fn py_external(im: &Imp, corpus: &Corpus) -> Vec<(String, Relation)> {
    let spec = im.spec.as_str();
    let id = |name: &str, relation| {
        let id = make_id(&[name]);
        if id.is_empty() {
            Vec::new()
        } else {
            vec![(id, relation)]
        }
    };
    if !im.from_import {
        return id(spec.trim_start_matches('.'), Relation::IMPORTS);
    }
    if !spec.starts_with('.') {
        // `_resolve_python_namespace_dir`: the root, then each non-package ancestor of the importer.
        let dir = spec.replace('.', "/");
        let mut base = path::dir(&im.file);
        let mut bases = vec![String::new()];
        while base != "." && base != "/" && !base.is_empty() {
            bases.push(format!("{base}/"));
            base = path::dir(&base);
        }
        for b in bases {
            if !b.is_empty() && corpus.is_py_package(&b) {
                continue;
            }
            let dir = format!("{b}{dir}");
            if !corpus.is_py_package(&format!("{dir}/")) && corpus.has_dir(&dir) {
                return Vec::new();
            }
        }
        return id(spec, Relation::IMPORTS_FROM);
    }
    let module = spec.trim_start_matches('.');
    let dots = spec.len() - module.len();
    let dir = path::dir(&im.file);
    let mut segs: Vec<&str> = if dir == "." {
        Vec::new()
    } else {
        dir.split('/').collect()
    };
    let mut above = false;
    for _ in 1..dots {
        above |= segs.pop().is_none();
    }
    let name = if above {
        String::new()
    } else {
        segs.extend(module.split('.').filter(|m| !m.is_empty()));
        if segs.last() == Some(&"__init__") {
            segs.pop();
        }
        segs.join(".")
    };
    if name.is_empty() {
        return id(&format!("ref:{spec}"), Relation::IMPORTS_FROM);
    }
    id(&name, Relation::IMPORTS_FROM)
}

/// #867: a Go type that a file of the corpus declares.
#[derive(Default)]
struct GoType<'a> {
    file: &'a str,
    pkg: &'a str,
    /// Two files declare it (build tags): which fields and embedded types it has is unknown.
    twice: bool,
    /// The embedded types, as in [`Result::go_fields`].
    embeds: Vec<&'a str>,
}

/// Where the type of a Go field call must be declared.
#[derive(Clone)]
enum GoScope {
    None,
    /// The package of the struct: its directory and its `package` clause (`p_test` is no `p`).
    Dir(String, String),
    /// An import path: the directories of the corpus packages of that path, without test files
    /// (an importer never sees their types).
    Path(Vec<String>),
}

impl GoScope {
    fn has(&self, file: &str, pkg_of: &HashMap<String, String>) -> bool {
        match self {
            GoScope::None => true,
            GoScope::Dir(d, pkg) => {
                path::dir(file) == d.as_str()
                    && !pkg.is_empty()
                    && pkg_of.get(file).is_some_and(|p| p == pkg)
            }
            GoScope::Path(ds) => !file.ends_with("_test.go") && ds.contains(&path::dir(file)),
        }
    }

    fn key(&self) -> String {
        match self {
            GoScope::None => String::new(),
            GoScope::Dir(d, p) => format!("d{d}\0{p}"),
            GoScope::Path(ds) => format!("p{}", ds.join("\0")),
        }
    }
}

/// The scope in which a free function of a Rust file is visible: the package `src/` for a file
/// under `src/`, and the `tests/`, `examples/` or `benches/` directory for a file of one. `None`
/// for any other file.
fn rs_scope(file: &str) -> Option<&str> {
    let at = |d: &str| {
        file.strip_prefix(&d[1..])
            .map(|_| &file[..d.len() - 2])
            .or_else(|| file.find(d).map(|i| &file[..i + d.len() - 1]))
    };
    ["/src/", "/tests/", "/examples/", "/benches/"]
        .iter()
        .find_map(|d| at(d))
}

/// Whether `caller` is in the parent module of the module of `file`, or below it: `a.rs` and
/// `a/**` for `a/store.rs`, the directory above for `store/mod.rs`.
fn rs_in_parent(caller: &str, file: &str) -> bool {
    let (caller, file) = (native_name(caller), native_name(file));
    let dir = path::dir(&file);
    let up = match path::base(&file).as_str() {
        "mod.rs" => path::dir(&dir),
        _ => dir,
    };
    up == "." || caller == format!("{up}.rs") || caller.starts_with(&format!("{up}/"))
}

/// Whether `file` is in the module of `of` or below it, where the private items of `of` are seen.
fn rs_below(file: &str, of: &str) -> bool {
    let native = native_name(of);
    let below = match path::base(&native).as_str() {
        base @ ("mod.rs" | "lib.rs" | "main.rs") => native.trim_end_matches(base).to_string(),
        _ => format!("{}/", native.trim_end_matches(".rs")),
    };
    file == of || file.starts_with(&below)
}

/// Whether a free function in `callee` is a candidate for a bare call made in `caller`: the same
/// file, or a file of the same scope (the package `src/`, or the target tree of a test).
fn rs_visible(caller: &str, callee: &str) -> bool {
    caller == callee || rs_scope(caller).is_some_and(|c| rs_scope(callee) == Some(c))
}

/// Whether a run of whole parts of the path `file` is in `paths`. One lookup per run: a scan of
/// `paths` for each call was most of the resolve time of a Rust corpus (#371).
pub(crate) fn holds_path(paths: &HashSet<String>, file: &str) -> bool {
    if paths.is_empty() {
        return false;
    }
    let file = format!("/{file}/");
    let cuts: Vec<usize> = file.match_indices('/').map(|(i, _)| i).collect();
    (cuts.iter().enumerate())
        .any(|(n, &a)| (cuts[n + 1..].iter()).any(|&b| paths.contains(&file[a + 1..b])))
}

/// Each name that the `use`s of a block or an inline `mod` take, `*` for a glob -> its paths.
type RsUses<'a> = HashMap<&'a str, HashSet<&'a str>>;

/// The [`RsUses`] of a text that `rs_near_uses` wrote.
fn rs_uses(text: &str) -> RsUses<'_> {
    let mut out = RsUses::default();
    for (path, name) in text.split('\x05').filter_map(|u| u.split_once('\x06')) {
        out.entry(name).or_default().insert(path);
    }
    out
}

/// The Cargo packages of the corpus (graphify-rs-0gc.5, 0gc.26).
#[derive(Default)]
struct RsCrates {
    /// The directory of each manifest.
    dirs: HashSet<String>,
    /// Package name, `-` read as `_`, to the directories of its manifests.
    names: HashMap<String, Vec<String>>,
    /// (manifest directory, name) to the package the manifest takes under that name; empty for
    /// two packages, so that the name is no package of the corpus.
    dep_renames: HashMap<(String, String), String>,
    /// (manifest directory, name) to the directory of the package that a dependency's `path`
    /// gives that name.
    dep_dirs: HashMap<(String, String), String>,
    /// A manifest directory to the root of its library, for a `[lib] path` of its own.
    libs: HashMap<String, String>,
    /// A free function's id to the inline modules around it (`b::c`).
    mods: HashMap<String, String>,
    /// (file, name) of each `#[proc_macro]` function: all that a macro call can bind.
    procs: HashSet<(String, String)>,
    /// (manifest directory, name) to the directories of the packages a bare `pub use` of the
    /// crate takes the name from.
    imported: HashMap<(String, String), Vec<String>>,
    /// A file to the modules it declares with a plain `mod x;` (D-300).
    decls: HashMap<String, HashSet<String>>,
    /// A file and a name that it mounts inline or by `#[path]`.
    inline: HashSet<(String, String)>,
    /// The `#[path]` targets of the corpus, without `.` and `..` segments.
    paths: HashSet<String>,
    /// Files that something beside a plain `mod` from `lib.rs` or `main.rs` may mount: another
    /// crate root, a `mod` in an inline module or in a macro.
    odd: HashSet<String>,
    /// A file and a name that a top-level `use` or `type` of it binds.
    rebound: HashSet<(String, String)>,
    /// The ids that two definitions share (`fn f` and `mod t { fn f }`).
    twice: HashSet<String>,
    /// A file and a name that a `type` of it declares.
    aliases: HashSet<(String, String)>,
    /// A name and what a `type` or a `use .. as` of the corpus makes it stand for.
    renames: Vec<(String, String)>,
    /// A default method that takes `self` to each trait that has it, and how it takes `self`.
    default_traits: HashMap<String, Vec<(String, char)>>,
    /// Each `impl` of a trait, with its file.
    trait_impls: Vec<(String, RsTraitImpl)>,
    /// The method names that an inherent `impl` of the corpus gives `Arc`, `Rc` or `Box`.
    pointer_methods: HashSet<String>,
    /// A method name to the [`RsCrates::trait_impls`] that write it on a wrapper.
    written: HashMap<String, Vec<usize>>,
    /// A trait name to the [`RsCrates::trait_impls`] of it on a wrapper or on every type.
    of_trait: HashMap<String, Vec<usize>>,
    /// A type and a trait that an `impl` of that type gives it.
    concrete: HashSet<(String, String)>,
    /// D-410: a method id to its file, `T.m` and each `impl` that gives it.
    methods: HashMap<String, (String, String, Vec<RsImpl>)>,
    /// The methods of a trait's `impl` that call the type's own method of their name.
    delegates: HashSet<String>,
    /// A file and a type it declares.
    types: HashSet<(String, String)>,
    /// A type name to the files that declare it.
    type_files: HashMap<String, HashSet<String>>,
    /// `T.m` to the ids of the methods of that label.
    by_label: HashMap<String, Vec<String>>,
    /// A trait and the name of a default method of it, with the ids and files of its nodes.
    default_ids: HashMap<(String, String), Vec<(String, String)>>,
    /// A file and a type at its top, to whether it is `pub` and whether it is under `cfg`.
    top: HashMap<(String, String), (bool, bool)>,
    /// A file and a name a `use` at its top binds, to each such binding.
    uses: HashMap<(String, String), Vec<RsUse>>,
    /// A file and a name that a `use` at its top binds or renames, with the names it binds.
    named: HashMap<(String, String), Vec<String>>,
    /// The globs at the top of each file.
    globs: HashMap<String, Vec<RsUse>>,
    /// [`RsCrates::find_type`] by asker, path and name: many typed calls ask the same, and each
    /// answer reads every glob on the way.
    found: Mutex<HashMap<[String; 3], Option<RsTypes>>>,
    /// The mark of a long list of globs to the list (`.G` of [`Result::rs_mods`]).
    glob_lists: HashMap<String, String>,
    /// [`RsCrates::listed`] by asker and list, and [`RsCrates::globbed`] by file: distinct names
    /// ask the same globs.
    listed: Mutex<HashMap<(String, String), RsFiles>>,
    globbed: Mutex<HashMap<String, Arc<RsGlobbed>>>,
    /// The files with a macro call among their items.
    macros: HashSet<String>,
    /// A file, a struct at its top and a field to the key of the field's type.
    fields: HashMap<(String, String, String), String>,
    /// A file and a `mod` it declares under `cfg`.
    cfg_mods: HashSet<(String, String)>,
    /// The files under an inner `#![cfg(..)]`.
    inner_cfg: HashSet<String>,
    /// A trait and the name of a default method of it, with how it takes `self`.
    defaults: HashMap<(String, String), char>,
    /// The name of a default method to the traits that have it.
    defaulting: HashMap<String, HashSet<String>>,
    /// A type name and a trait to the files with an `impl Tr for` it.
    implers: HashMap<String, HashMap<String, RsImplFiles>>,
    /// A package and `T.m` to the `impl`s of it in files that declare no `T` of their own.
    foreign: HashMap<(String, String), Vec<(String, RsImpl)>>,
}

/// Types, each as the file that declares it and its name there.
type RsTypes = HashSet<(String, String)>;

/// A binding of a `use` at the top of a file: the path (empty out of the crate) and the name
/// there, `pub` and under `cfg`.
struct RsUse {
    path: String,
    orig: String,
    public: bool,
    cfg: bool,
    /// The module path of a name out of the crate.
    root: String,
}

/// The files that a list of globs brings names from.
type RsFiles = Arc<Vec<String>>;

/// What the globs at the top of a file bring names from.
#[derive(Default)]
struct RsGlobbed {
    /// One of them is `pub`.
    public: bool,
    /// One of them is under `cfg`: `files` is then not read.
    cfg: bool,
    /// The files of the `pub` ones, and of all, each once and in order.
    files: [Vec<String>; 2],
}

/// The wrapper kinds of each name that `edges` lead to from `todo`, the start names and kinds.
fn rs_spread<'a>(
    mut todo: Vec<(&'a str, u8)>,
    edges: &HashMap<&'a str, Vec<&'a str>>,
) -> HashMap<&'a str, u8> {
    let mut kinds: HashMap<&str, u8> = HashMap::default();
    while let Some((name, kind)) = todo.pop() {
        let at = kinds.entry(name).or_default();
        if *at | kind != *at {
            *at |= kind;
            todo.extend(edges.get(name).into_iter().flatten().map(|n| (*n, kind)));
        }
    }
    kinds
}

/// The `.w` fact of an `impl Tr for T`.
struct RsTraitImpl {
    ty: String,
    of: String,
    /// The type is written from `std`.
    std: bool,
    /// 1: the type is a type parameter, so every type and every wrapper. 2: it is a reference to
    /// one (`&T`), which reaches a wrapper only by a method that takes `self` by value.
    blanket: u8,
    methods: Vec<String>,
    /// The traits that the type parameter must have: the type itself when `blanket`, else the one
    /// inside the wrapper.
    bounds: Vec<String>,
    /// The wrapper kinds it is on, and `of` with each name `of` may be renamed from; both set by
    /// [`RsCrates::wrapper_methods`].
    kinds: u8,
    traits: Vec<String>,
}

/// The files with an `impl` of a trait for a type name, and those that declare no type of it.
#[derive(Default)]
struct RsImplFiles {
    all: HashSet<String>,
    away: Vec<String>,
}

/// The methods a `derive` gives.
const RS_DERIVED: [&str; 7] = ["fmt", "eq", "ne", "cmp", "partial_cmp", "clone", "hash"];

/// One `impl` of a method: a trait's, its `self` (see `rust_self_kind`), `pub`, and whether the
/// impl writes the type as a path.
#[derive(Clone)]
struct RsImpl {
    /// The trait, empty for an inherent `impl`.
    of: String,
    on: char,
    /// 1: `pub`; 3: `pub(crate)`; 2: `pub(super)`; 0: private.
    seen: u8,
    scoped: bool,
    /// The key of the type, for a plain `impl` of a type of another file.
    owner: Option<String>,
}

impl RsCrates {
    fn new(results: &[Cow<'_, Result>], corpus: &Corpus) -> Self {
        let mut dirs: HashSet<String> = corpus
            .iter()
            .filter(|f| path::base(f).eq_ignore_ascii_case("Cargo.toml"))
            .map(|f| path::dir(f))
            .collect();
        let pkgs: Vec<&Node> = results
            .iter()
            .flat_map(|r| &r.nodes)
            .filter(|n| {
                n.is_package() && path::base(&n.source_file).eq_ignore_ascii_case("Cargo.toml")
            })
            .collect();
        for n in &pkgs {
            dirs.insert(path::dir(&n.source_file));
        }
        // A dependency stub carries the manifest of the package that needs it.
        let pkg_file: HashMap<&str, &str> = pkgs
            .iter()
            .map(|n| (n.id.as_str(), n.source_file.as_str()))
            .collect();
        let stubs: HashSet<(&str, &str)> = results
            .iter()
            .flat_map(|r| &r.edges)
            .filter(|e| e.relation == Relation::DEPENDS_ON)
            .filter_map(|e| {
                pkg_file
                    .get(e.source.as_str())
                    .map(|f| (*f, e.target.as_str()))
            })
            .collect();
        let mut names: HashMap<String, Vec<String>> = HashMap::default();
        for n in &pkgs {
            if !stubs.contains(&(n.source_file.as_str(), n.id.as_str())) {
                let ds = names.entry(n.label.replace('-', "_")).or_default();
                let d = path::dir(&n.source_file);
                if !contains(ds, &d) {
                    ds.push(d);
                }
            }
        }
        let mut lib_names: HashMap<String, &str> = HashMap::default();
        for l in results.iter().flat_map(|r| &r.rs_mods) {
            if let Some((lib, manifest)) = l.strip_prefix(".L\t").and_then(|l| l.split_once('\t')) {
                let ds = names.entry(lib.to_string()).or_default();
                let d = path::dir(manifest);
                lib_names.insert(d.clone(), lib);
                if !contains(ds, &d) {
                    ds.push(d);
                }
            }
        }
        let mut me = RsCrates {
            dirs,
            names,
            ..RsCrates::default()
        };
        for l in results.iter().flat_map(|r| &r.rs_mods) {
            let p: Vec<&str> = l.split('\t').collect();
            match p.as_slice() {
                [".R", name, package, manifest] => {
                    let key = (path::dir(manifest), (*name).to_string());
                    me.dep_renames.insert(key, (*package).to_string());
                }
                [".B", lib, manifest] => {
                    let dir = path::dir(manifest);
                    let lib = path::join(&[&dir, lib]);
                    // ponytail: only a root directly in `src/`, where `rs_module_files` looks.
                    let src = path::join(&[&dir, "src"]);
                    if path::dir(&lib) == src && lib != path::join(&[&src, "lib.rs"]) {
                        me.libs.insert(dir, lib);
                    }
                }
                _ => {}
            }
        }
        // #904: a dependency with a `path` is the package there. Code names it by the `[lib] name`
        // of that package, and not by the package name, unless the manifest renames it.
        for l in results.iter().flat_map(|r| &r.rs_mods) {
            if let [".Q", name, dir, manifest] = l.split('\t').collect::<Vec<_>>()[..]
                && me.dirs.contains(dir)
            {
                let mut key = (path::dir(manifest), name.to_string());
                if let Some(lib) = lib_names.get(dir)
                    && !me.dep_renames.contains_key(&key)
                {
                    key.1 = lib.to_string();
                }
                me.dep_dirs.insert(key, dir.to_string());
            }
        }
        for r in results.iter().filter(|r| has_ext(&r.file, ".rs")) {
            for d in r.defs.iter().filter(|d| !d.mods.is_empty()) {
                me.mods.insert(d.id.to_string(), d.mods.to_string());
            }
            me.mount(r, corpus);
            me.impls(r);
            let mut seen = HashSet::default();
            for d in &r.defs {
                if !seen.insert(&d.id) {
                    me.twice.insert(d.id.to_string());
                }
            }
            // A name that the crate takes from another package of the corpus may be a re-export.
            let at = me.of(&r.file);
            for im in r.imps.iter().filter(|im| im.export) {
                let root = im.spec.split("::").next().unwrap_or("");
                let from: Vec<String> = me
                    .dirs_of(&r.file, root)
                    .unwrap_or_default()
                    .iter()
                    .filter(|d| **d != at)
                    .cloned()
                    .collect();
                if from.is_empty() {
                    continue;
                }
                for n in &im.names {
                    let leaf = n.rsplit("::").next().unwrap_or(n);
                    let e = me
                        .imported
                        .entry((at.clone(), leaf.to_string()))
                        .or_default();
                    e.extend(
                        from.iter()
                            .filter(|d| !e.contains(d))
                            .cloned()
                            .collect::<Vec<_>>(),
                    );
                }
            }
        }
        for (label, ids) in &me.by_label {
            if let Some(("Arc" | "Rc" | "Box", m)) = label.split_once('.')
                && ids.iter().any(|id| {
                    let impls = me.methods.get(id).map(|(.., v)| v);
                    impls.is_some_and(|v| v.iter().any(|i| i.of.is_empty()))
                })
            {
                me.pointer_methods.insert(m.to_string());
            }
        }
        me.wrapper_methods(corpus);
        me
    }

    /// Reads which trait `impl`s are on a wrapper, and indexes what they give it. A wrapper is a
    /// name of [`RS_DEREF_TYPES`], or one that stands for such a name, unless the file of the
    /// `impl` means a corpus type.
    // ponytail: by kind, not by type: an `impl` on `Cow` also takes a call through a guard. Mark
    // each wrapper in the key if a corpus loses an edge to it.
    fn wrapper_methods(&mut self, corpus: &Corpus) {
        let mut impls = std::mem::take(&mut self.trait_impls);
        let mut stands_for: HashMap<&str, Vec<&str>> = HashMap::default();
        let mut named_by: HashMap<&str, Vec<&str>> = HashMap::default();
        for (name, of) in &self.renames {
            stands_for.entry(name).or_default().push(of);
            named_by.entry(of).or_default().push(name);
        }
        let std_types = RS_DEREF_TYPES.iter().map(|t| match *t {
            "Arc" | "Rc" | "Box" => (*t, RS_POINTER),
            _ => (*t, RS_OTHER_DEREF),
        });
        let kinds = rs_spread(std_types.collect(), &named_by);
        // One lookup for each file and name: many `impl`s of one file take the same `use`.
        let mut own: HashMap<(String, String), bool> = HashMap::default();
        for (at, (file, i)) in impls.iter_mut().enumerate() {
            i.kinds = match kinds.get(i.ty.as_str()) {
                _ if i.blanket != 0 => RS_POINTER | RS_OTHER_DEREF,
                Some(k)
                    if i.std
                        || !*own
                            .entry((file.clone(), i.ty.clone()))
                            .or_insert_with(|| self.corpus_type(file, &i.ty, corpus)) =>
                {
                    *k
                }
                // The corpus's own `Arc`: what its `impl` writes is the pointer's.
                _ if matches!(i.ty.as_str(), "Arc" | "Rc" | "Box") => RS_POINTER,
                _ => 0,
            };
            if i.blanket == 0 {
                self.concrete.insert((i.ty.clone(), i.of.clone()));
            }
            // A `type` or `use .. as` chain of 16 names at most.
            i.traits = vec![i.of.clone()];
            let mut next = 0;
            while next < i.traits.len() && i.traits.len() < 16 {
                for of in stands_for
                    .get(i.traits[next].as_str())
                    .into_iter()
                    .flatten()
                {
                    if !i.traits.iter().any(|t| t == of) {
                        i.traits.push((*of).to_string());
                    }
                }
                next += 1;
            }
            if i.kinds != 0 {
                for t in &i.traits {
                    self.of_trait.entry(t.clone()).or_default().push(at);
                }
                for m in &i.methods {
                    self.written.entry(m.clone()).or_default().push(at);
                }
            }
        }
        self.trait_impls = impls;
    }

    /// Whether the receiver of `m`, of the type `ty` behind wrappers of `kinds`, has `m` on a
    /// wrapper before `rustc` derefs to the method `tgt` of `ty`: an inherent `impl` of a corpus
    /// pointer, or an `impl` of another trait whose bounds hold.
    fn wrapper_takes(
        &self,
        kinds: u8,
        ty: &str,
        m: &str,
        tgt: &str,
        caller: &str,
        near: &[Rc<RsUses<'_>>],
    ) -> bool {
        if kinds & RS_POINTER != 0 && self.pointer_methods.contains(m) {
            return true;
        }
        let written = self.written.get(m).into_iter().flatten();
        let defaults = self
            .default_traits
            .get(m)
            .into_iter()
            .flatten()
            .flat_map(|(tr, on)| {
                let impls = self.of_trait.get(tr).into_iter().flatten();
                impls.filter(move |at| *on == 'v' || self.trait_impls[**at].1.blanket != 2)
            });
        let mut memo = HashMap::default();
        written.chain(defaults).any(|at| {
            let (file, i) = &self.trait_impls[*at];
            i.kinds & kinds != 0
                // The same trait's method: right whichever `Self` `rustc` picks.
                && !i.traits.iter().any(|tr| {
                    let key = (tr.clone(), m.to_string());
                    ty == tr
                        || self.methods.get(tgt).is_some_and(|(.., v)| v.iter().any(|x| x.of == *tr))
                        || self.default_ids.get(&key).is_some_and(|d| d.iter().any(|d| d.0 == tgt))
                })
                // A blanket one only of a trait that the caller can name.
                && (i.blanket == 0 || self.may_name(caller, file, &i.traits, near))
                && self.meets(i.blanket != 0, kinds, ty, &i.bounds, &mut memo)
        })
    }

    /// Whether `caller` may have one of `traits` in scope for a method call. `false` only when
    /// nothing of it can bring the name: no declaration, `use`, glob or item macro.
    fn may_name(
        &self,
        caller: &str,
        from: &str,
        traits: &[String],
        near: &[Rc<RsUses<'_>>],
    ) -> bool {
        let near = |name: &str| near.iter().any(|u| u.contains_key(name));
        caller == from
            || self.globs.contains_key(caller)
            || self.macros.contains(caller)
            || near("*")
            || traits.iter().any(|t| near(t))
            || traits.iter().any(|t| {
                let key = (caller.to_string(), t.clone());
                self.types.contains(&key) || self.named.contains_key(&key)
            })
    }

    /// Whether every trait of `bounds` holds for `ty` (`wrapper`: for a wrapper of `kinds` around
    /// it). A trait out of the corpus may hold for any type.
    fn meets<'a>(
        &'a self,
        wrapper: bool,
        kinds: u8,
        ty: &str,
        bounds: &'a [String],
        memo: &mut HashMap<(bool, &'a str), bool>,
    ) -> bool {
        bounds.iter().all(|b| {
            if !self.type_files.contains_key(b) || !wrapper && ty == b {
                return true;
            }
            if let Some(known) = memo.get(&(wrapper, b.as_str())) {
                return *known;
            }
            // Too long a chain of bounds is not followed.
            if memo.len() >= 64 {
                return true;
            }
            // A cycle of bounds holds for nothing.
            memo.insert((wrapper, b), false);
            let held = !wrapper && self.concrete.contains(&(ty.to_string(), b.clone()))
                || self.of_trait.get(b).into_iter().flatten().any(|at| {
                    let i = &self.trait_impls[*at].1;
                    let on = match wrapper {
                        true => i.kinds & kinds != 0 && i.blanket != 2,
                        false => i.blanket == 1,
                    };
                    on && self.meets(i.blanket != 0, kinds, ty, &i.bounds, memo)
                });
            memo.insert((wrapper, b), held);
            held
        })
    }

    /// Whether `ty` in `file` is for certain a type that the corpus declares, not a `std` one of
    /// its name: the file declares it, or its one `use` of the name leads to a declaration.
    fn corpus_type(&self, file: &str, ty: &str, corpus: &Corpus) -> bool {
        let key = (file.to_string(), ty.to_string());
        if self.types.contains(&key) {
            return !self.aliases.contains(&key);
        }
        let Some([u]) = self.uses.get(&key).map(Vec::as_slice) else {
            return false;
        };
        let at = match u.path.is_empty() {
            true if self.in_corpus(file, &u.root) => &u.root,
            _ => &u.path,
        };
        !u.cfg
            && !at.is_empty()
            && self
                .find_type(file, at, &u.orig, corpus)
                .is_some_and(|f| !f.is_empty() && f.is_disjoint(&self.aliases))
    }

    /// Reads the types and `impl` methods of one file ([`Result::rs_mods`]).
    fn impls(&mut self, r: &Result) {
        let mut of: HashMap<&str, Vec<RsImpl>> = HashMap::default();
        let mut delegating: HashSet<&str> = HashSet::default();
        let mut impls: Vec<(&str, &str)> = Vec::new();
        let labels: LazyCell<HashMap<&str, Vec<&Node>>, _> = LazyCell::new(|| {
            let mut out: HashMap<&str, Vec<&Node>> = HashMap::default();
            for n in &r.nodes {
                out.entry(&n.label).or_default().push(n);
            }
            out
        });
        for m in &r.rs_mods {
            let mut p = m.split('\t');
            match (p.next(), p.next()) {
                (Some(".t"), Some(t)) => {
                    self.types.insert((r.file.clone(), t.to_string()));
                    let files = self.type_files.entry(t.to_string()).or_default();
                    files.insert(r.file.clone());
                }
                (Some(".T"), Some(t)) => {
                    let flags = (p.next() == Some("1"), p.next() == Some("1"));
                    self.top.insert((r.file.clone(), t.to_string()), flags);
                }
                (Some(".u"), Some(name)) => {
                    let u = RsUse {
                        path: p.next().unwrap_or("").to_string(),
                        orig: p.next().unwrap_or("").to_string(),
                        public: p.next() == Some("1"),
                        cfg: p.next() == Some("1"),
                        root: p.next().unwrap_or("").to_string(),
                    };
                    let key = (r.file.clone(), name.to_string());
                    for n in [name, u.orig.as_str()] {
                        let of = (r.file.clone(), n.to_string());
                        self.named.entry(of).or_default().push(name.to_string());
                    }
                    self.uses.entry(key).or_default().push(u);
                }
                (Some(".f"), Some(t)) => {
                    let field = p.next().unwrap_or("").to_string();
                    let key = (r.file.clone(), t.to_string(), field);
                    self.fields.insert(key, p.next().unwrap_or("").to_string());
                }
                // The `.o` of a method follows its `.m`.
                (Some(".o"), Some(label)) => {
                    let key = p.next().unwrap_or("");
                    if let Some(i) = of.get_mut(label).and_then(|v| v.last_mut()) {
                        i.owner = Some(key.to_string());
                    }
                }
                (Some(".r"), Some(label)) => {
                    delegating.insert(label);
                }
                (Some(".y"), Some(name)) => {
                    let of = p.next().unwrap_or("").to_string();
                    if p.next() == Some("1") {
                        self.aliases.insert((r.file.clone(), name.to_string()));
                    }
                    self.renames.push((name.to_string(), of));
                }
                (Some(".D"), Some(tr)) => {
                    let m = p.next().unwrap_or("").to_string();
                    let on = p.next().and_then(|s| s.chars().next()).unwrap_or('n');
                    let traits = self.default_traits.entry(m).or_default();
                    traits.push((tr.to_string(), on));
                }
                (Some(".w"), Some(ty)) => {
                    let list = |s: Option<&str>| {
                        let s = s.unwrap_or("").split_terminator(',');
                        s.map(str::to_string).collect::<Vec<_>>()
                    };
                    let i = RsTraitImpl {
                        ty: ty.to_string(),
                        of: p.next().unwrap_or("").to_string(),
                        std: p.next() == Some("1"),
                        blanket: p.next().and_then(|s| s.parse().ok()).unwrap_or(0),
                        methods: list(p.next()),
                        bounds: list(p.next()),
                        kinds: 0,
                        traits: Vec::new(),
                    };
                    self.trait_impls.push((r.file.clone(), i));
                }
                (Some(".P"), Some(name)) => {
                    self.procs.insert((r.file.clone(), name.to_string()));
                }
                (Some(".C"), None) => {
                    self.inner_cfg.insert(r.file.clone());
                }
                (Some(".d"), Some(tr)) => {
                    let m = p.next().unwrap_or("").to_string();
                    let on = p.next().and_then(|s| s.chars().next()).unwrap_or('n');
                    let label = format!("{tr}.{m}()");
                    let traits = self.defaulting.entry(m.clone()).or_default();
                    traits.insert(tr.to_string());
                    let key = (tr.to_string(), m);
                    for n in labels.get(label.as_str()).into_iter().flatten() {
                        let ids = self.default_ids.entry(key.clone()).or_default();
                        ids.push((n.id.to_string(), r.file.clone()));
                    }
                    self.defaults.insert(key, on);
                }
                (Some(".i"), Some(tr)) => {
                    impls.push((p.next().unwrap_or(""), tr));
                }
                (Some(".c"), Some(m)) => {
                    self.cfg_mods.insert((r.file.clone(), m.to_string()));
                }
                (Some(".x"), None) => {
                    self.macros.insert(r.file.clone());
                }
                (Some(".g"), Some(path)) => {
                    let g = RsUse {
                        path: path.to_string(),
                        orig: String::new(),
                        public: p.next() == Some("1"),
                        cfg: p.next() == Some("1"),
                        root: p.next().unwrap_or("").to_string(),
                    };
                    self.globs.entry(r.file.clone()).or_default().push(g);
                }
                (Some(".G"), Some(mark)) => {
                    let list = m.splitn(3, '\t').nth(2).unwrap_or("").to_string();
                    self.glob_lists.insert(mark.to_string(), list);
                }
                (Some(".m"), Some(label)) => {
                    let _kind = p.next();
                    let on = p.next().and_then(|s| s.chars().next()).unwrap_or('n');
                    let seen = p.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                    of.entry(label).or_default().push(RsImpl {
                        of: p.next().unwrap_or("").to_string(),
                        on,
                        seen,
                        scoped: false,
                        owner: None,
                    });
                }
                // The `.s` of a method follows its `.m`.
                (Some(".s"), Some(label)) => {
                    if let Some(i) = of.get_mut(label).and_then(|v| v.last_mut()) {
                        i.scoped = true;
                    }
                }
                _ => {}
            }
        }
        for (ty, tr) in impls {
            let traits = self.implers.entry(ty.to_string()).or_default();
            let files = traits.entry(tr.to_string()).or_default();
            if files.all.insert(r.file.clone())
                && !self.types.contains(&(r.file.clone(), ty.to_string()))
            {
                files.away.push(r.file.clone());
            }
        }
        for n in &r.nodes {
            let Some(label) = n.label.strip_suffix("()") else {
                continue;
            };
            if let Some(impls) = of.get(label) {
                let ids = self.by_label.entry(label.to_string()).or_default();
                if !contains(ids, &n.id) {
                    ids.push(n.id.to_string());
                }
                if delegating.contains(label) {
                    self.delegates.insert(n.id.to_string());
                }
                self.methods.insert(
                    n.id.to_string(),
                    (r.file.clone(), label.to_string(), impls.clone()),
                );
            }
        }
        for (label, impls) in of {
            let ty = label.split('.').next().unwrap_or("");
            if !self.types.contains(&(r.file.clone(), ty.to_string())) {
                self.foreign
                    .entry((self.of(&r.file), label.to_string()))
                    .or_default()
                    .extend(impls.into_iter().map(|i| (r.file.clone(), i)));
            }
        }
    }

    /// D-410: whether `x.m()` in `caller`, `x` of the type that holds the method `id`, is that
    /// method for certain. `rustc` can pick another one: no `self` to take `x`, the one of an
    /// `impl` in another file, of a namesake written as a path, or, past a private one, any.
    /// Two `impl`s of one file share the node, so which of them it is does not matter.
    fn method_of(
        &self,
        id: &str,
        caller: &str,
        by_mut: bool,
        near: &[Rc<RsUses<'_>>],
        corpus: &Corpus,
    ) -> bool {
        let Some((file, label, all)) = self.methods.get(id) else {
            return true;
        };
        let ty = label.split('.').next().unwrap_or("");
        let own = self.types.contains(&(file.clone(), ty.to_string()));
        let impls: Vec<&RsImpl> = all.iter().filter(|i| !(i.scoped && own)).collect();
        if impls.iter().all(|i| i.on == 'n') {
            return false;
        }
        let inherent: HashSet<char> = impls
            .iter()
            .filter(|i| i.of.is_empty())
            .map(|i| i.on)
            .collect();
        // `rustc` tries `self`, then `&self`, then `&mut self`: a default method of a trait of
        // the type can come before the inherent one, with no `impl` method to show it. A `&mut`
        // receiver is taken by `&mut self` as it is, before both.
        let order = if by_mut { "mvr" } else { "vrm" };
        let rank = |on: char| order.find(on).unwrap_or(3);
        let m = label.split_once('.').map_or("", |(_, m)| m);
        if let Some(last) = inherent.iter().map(|on| rank(*on)).max()
            && self.default_impls(ty, m).iter().any(|(tr, files)| {
                self.defaults
                    .get(&(tr.to_string(), m.to_string()))
                    .is_some_and(|on| rank(*on) < last)
                    && (files.all.get(file).into_iter())
                        .chain(files.away.iter().filter(|f| self.of(f) == self.of(file)))
                        .any(|f| self.trait_seen(caller, f, tr, near, corpus))
            })
        {
            return false;
        }
        // Another file's: an inherent one comes first, a second trait's is as good as this one,
        // and a trait's with another `self` can come before the inherent one here.
        let mut packages = vec![self.of(file), self.of(caller)];
        packages.dedup();
        if packages
            .into_iter()
            .filter_map(|p| self.foreign.get(&(p, label.clone())))
            .flatten()
            .filter(|(f, _)| f != file && !self.namesake(f, file, ty, own, all, corpus))
            .any(|(_, e)| inherent.is_empty() || !e.of.is_empty() && !inherent.contains(&e.on))
        {
            return false;
        }
        // A trait's method away from its type: the caller must have the trait in scope, and
        // one crate root must lead to both.
        if !own && caller != file {
            if inherent.is_empty()
                && !rs_traits(impls.iter().copied())
                    .any(|tr| self.trait_seen(caller, file, tr, near, corpus))
            {
                return false;
            }
            if self.of(caller) == self.of(file)
                && !self
                    .roots(caller, corpus)
                    .is_subset(&self.roots(file, corpus))
            {
                return false;
            }
        }
        impls.iter().any(|i| {
            !i.of.is_empty()
                || i.seen == 1
                // A `Cargo.toml` below `src/` (a template) makes no other crate.
                || i.seen == 3
                    && (self.of(caller) == self.of(file)
                        || file.starts_with(&path::join(&[&self.of(caller), "src/"])))
                || rs_below(caller, file)
                || i.seen == 2 && rs_in_parent(caller, file)
        })
    }

    /// The traits with a default method `m` that an `impl` gives the type name `ty`; none when
    /// each call would try too many.
    fn default_impls(&self, ty: &str, m: &str) -> Vec<(&str, &RsImplFiles)> {
        let both = self.implers.get(ty).zip(self.defaulting.get(m));
        let both = both.filter(|(of, with)| of.len().min(with.len()) <= MAX_TRIED);
        // Whichever are fewer: one type can have thousands of traits, and `m` as well.
        let (few, by_name) = match both {
            Some((of, with)) if of.len() <= with.len() => (Some((of, with)), None),
            _ => (None, both),
        };
        let few = few.into_iter().flat_map(|(of, with)| {
            let of = of.iter().filter(|(tr, _)| with.contains(*tr));
            of.map(|(tr, files)| (tr.as_str(), files))
        });
        let by_name = by_name.into_iter().flat_map(|(of, with)| {
            with.iter()
                .filter_map(|tr| Some((tr.as_str(), of.get(tr)?)))
        });
        let mut all: Vec<_> = few.chain(by_name).take(MAX_NAMESAKES + 1).collect();
        if all.len() > MAX_NAMESAKES {
            all.clear();
        }
        all
    }

    /// Whether `caller` can name the trait that `from`, the file of an `impl`, calls `tr`: the
    /// same declaration, not a namesake. For a trait out of the crate, a `use` that names it or a
    /// glob of this crate, which may re-export it.
    fn in_scope(&self, caller: &str, from: &str, tr: &str, corpus: &Corpus) -> bool {
        let declared = |file: &str, name: &str| {
            let mut out = HashSet::default();
            let mut seen = HashSet::default();
            if self
                .in_file(file, name, None, &mut seen, &mut out, corpus)
                .is_none()
            {
                out.clear();
            }
            out
        };
        let theirs = declared(from, tr);
        let key = (caller.to_string(), tr.to_string());
        let aliases = self.named.get(&key).map_or(&[][..], Vec::as_slice);
        if !theirs.is_empty() {
            return std::iter::once(tr)
                .chain(aliases.iter().map(String::as_str))
                .any(|n| !declared(caller, n).is_disjoint(&theirs));
        }
        // A `use` of this crate that leads to no declaration (`crate::util::v1::Ext`, of an
        // inline `mod`) is not a trait of another crate.
        let inside = self
            .uses
            .get(&(from.to_string(), tr.to_string()))
            .is_some_and(|u| u.iter().any(|u| !u.path.is_empty()));
        !inside
            && declared(caller, tr).is_empty()
            && (!aliases.is_empty()
                || self
                    .globs
                    .get(caller)
                    .is_some_and(|g| g.iter().any(|g| !g.path.is_empty())))
    }

    /// [`RsCrates::in_scope`] by a `use` of a block or an inline `mod` around the call, each as
    /// the path and the name it takes; `*` for a glob.
    fn near_scope(
        &self,
        caller: &str,
        from: &str,
        tr: &str,
        near: &[Rc<RsUses<'_>>],
        corpus: &Corpus,
    ) -> bool {
        let mut theirs = HashSet::default();
        if self
            .in_file(from, tr, None, &mut HashSet::default(), &mut theirs, corpus)
            .is_none()
        {
            theirs.clear();
        }
        let paths = |name: &str| -> Vec<&str> {
            let of = near.iter().filter_map(|u| u.get(name));
            of.flatten().copied().collect()
        };
        if theirs.is_empty() {
            // A trait of another crate, named as such.
            return paths(tr).contains(&"");
        }
        let globs = paths("*").into_iter().map(|path| format!("*{path}"));
        let mut named = globs.chain(paths(tr).into_iter().map(str::to_string));
        named.any(|path| {
            !path.is_empty()
                && path != "*"
                && self
                    .find_type(caller, &path, tr, corpus)
                    .is_some_and(|found| !found.is_disjoint(&theirs))
        })
    }

    /// Whether the `ty` of the `impl` in `f` is for certain another type than the one of the
    /// method: a `use` there names another declaration, or a crate the corpus does not hold.
    fn namesake(
        &self,
        f: &str,
        file: &str,
        ty: &str,
        own: bool,
        impls: &[RsImpl],
        corpus: &Corpus,
    ) -> bool {
        let Some([u]) = self
            .uses
            .get(&(f.to_string(), ty.to_string()))
            .map(Vec::as_slice)
        else {
            return false;
        };
        if u.path.is_empty() {
            return !u.root.is_empty() && !self.in_corpus(f, &u.root);
        }
        let ours = if own {
            Some((file.to_string(), ty.to_string()))
        } else {
            let key = impls.first().and_then(|i| i.owner.as_deref());
            key.and_then(|k| self.declared(file, k, corpus))
        };
        ours.is_some_and(|ours| {
            self.find_type(f, &u.path, &u.orig, corpus)
                .is_some_and(|found| !found.is_empty() && !found.contains(&ours))
        })
    }

    /// Whether the trait that `file`, the file of an `impl`, calls `tr` can be used in `caller`.
    fn trait_seen(
        &self,
        caller: &str,
        file: &str,
        tr: &str,
        near: &[Rc<RsUses<'_>>],
        corpus: &Corpus,
    ) -> bool {
        caller == file
            || self.in_scope(caller, file, tr, corpus)
            || self.near_scope(caller, file, tr, near, corpus)
    }

    /// The directory of the package of the corpus that `from` names `head`, as a slice of one: the
    /// one at the dependency's `path`, else the one of that name. Of several, only the package of
    /// `from` itself: nothing says which other one it is (D-522).
    fn dirs_of(&self, from: &str, head: &str) -> Option<&[String]> {
        let key = (self.of(from), head.to_string());
        if let Some(dir) = self.dep_dirs.get(&key) {
            return Some(std::slice::from_ref(dir));
        }
        let renamed = self.dep_renames.get(&key);
        let dirs = self.names.get(renamed.map_or(head, String::as_str))?;
        if dirs.len() == 1 {
            return Some(dirs);
        }
        dirs.iter()
            .find(|d| renamed.is_none() && **d == key.0)
            .map(std::slice::from_ref)
    }

    /// Whether the first segment of `path`, written in `from`, names a package of the corpus.
    fn in_corpus(&self, from: &str, path: &str) -> bool {
        let head = path.split("::").next().unwrap_or("");
        self.dirs_of(from, head).is_some()
    }

    /// The one method `name` of an `impl` of the type that the key `recv` names, when no file of
    /// the corpus declares it and it is no `std` type: a macro declares it, or it is a type of
    /// another crate that the corpus extends. A trait's needs the trait in scope, and the `impl`
    /// must not take the type name from another crate than the receiver does. Empty otherwise.
    fn undeclared_method(
        &self,
        recv: &str,
        name: &str,
        caller: &str,
        near: &[Rc<RsUses<'_>>],
        corpus: &Corpus,
    ) -> String {
        let recv = recv.trim_start_matches(['\x02', '\x0e', '\x0f', '\x04', '\x07']);
        let (from, ty) = recv.rsplit_once('\x01').unwrap_or(("", recv));
        let head = from.trim_start_matches(['*', ':']);
        let head = self.glob_list(head).trim_start_matches(['*', ':']);
        let (head, rest) = head.split_at(head.find([':', '|']).unwrap_or(head.len()));
        // Globs that start with a crate root of no path below it: no one head.
        let many = rest.starts_with('|');
        if ty.is_empty()
            || rust_builtin(ty)
            || !many && matches!(head, "std" | "core" | "alloc")
            || self.type_files.contains_key(ty)
        {
            return String::new();
        }
        let Some([id]) = self
            .by_label
            .get(&format!("{ty}.{name}"))
            .map(Vec::as_slice)
        else {
            return String::new();
        };
        let Some((file, _, impls)) = self.methods.get(id) else {
            return String::new();
        };
        let uses = self.uses.get(&(file.clone(), ty.to_string()));
        let outside = many
            || !head.is_empty()
                && !matches!(head, "crate" | "self" | "super")
                && !self.in_corpus(caller, head);
        let same =
            if outside {
                // An outside type: the `impl` file takes the name by the same path.
                let from = from.trim_start_matches(':');
                uses.is_some_and(|u| u.iter().all(|u| u.root.trim_start_matches(':') == from))
            } else {
                // A macro declares it, in the file of the `impl`: the receiver must be in that
                // file, or name it by a path. A re-export or a glob can bring another type.
                uses.is_none()
                    && match from {
                        // Bare: no `use` of the caller's file, by name or an outside glob, can
                        // bring another type.
                        "" => {
                            file == caller
                                || !self
                                    .uses
                                    .contains_key(&(caller.to_string(), ty.to_string()))
                                    && !self.globs.get(caller).into_iter().flatten().any(|g| {
                                        g.path.is_empty() && !self.in_corpus(caller, &g.root)
                                    })
                        }
                        p => self
                            .listed(caller, p.trim_start_matches('*'), corpus)
                            .contains(file),
                    }
            };
        if !same
            || self.delegates.contains(id)
            || !impls.iter().any(|i| i.on != 'n' && i.of.is_empty())
                && !rs_traits(impls.iter().filter(|i| i.on != 'n'))
                    .any(|tr| self.trait_seen(caller, file, tr, near, corpus))
        {
            return String::new();
        }
        id.clone()
    }

    /// The one default method `name` that a trait of the corpus type `ty` gives it: the type has
    /// no method of that name of its own, one file declares the type, and the trait can be used.
    fn default_method(
        &self,
        ty: &str,
        name: &str,
        caller: &str,
        near: &[Rc<RsUses<'_>>],
        corpus: &Corpus,
    ) -> String {
        let Some(file) = self.one_file(ty) else {
            return String::new();
        };
        if self.by_label.contains_key(&format!("{ty}.{name}")) {
            return String::new();
        }
        let mut found = HashSet::default();
        let impls = self.default_impls(ty, name);
        if impls.iter().map(|(_, f)| f.all.len()).sum::<usize>() > MAX_TRIED {
            return String::new();
        }
        for (f, tr) in (impls.iter()).flat_map(|(tr, files)| files.all.iter().map(move |f| (f, tr)))
        {
            let key = (tr.to_string(), name.to_string());
            let Some(ids) = self.default_ids.get(&key) else {
                continue;
            };
            let on = self.defaults.get(&key).is_some_and(|on| *on != 'n');
            // The trait the file of the `impl` names: `use std::io::Write` is not the corpus's.
            let mut theirs = HashSet::default();
            let seen = &mut HashSet::default();
            if self
                .in_file(f, tr, None, seen, &mut theirs, corpus)
                .is_none()
            {
                continue;
            }
            if on
                && !self.namesake(f, file, ty, true, &[], corpus)
                && self.trait_seen(caller, f, tr, near, corpus)
            {
                let named: Vec<_> = ids
                    .iter()
                    .filter(|(_, d)| theirs.iter().any(|(t, _)| t == d))
                    .collect();
                match named.as_slice() {
                    [(id, _)] => found.insert(id.clone()),
                    _ => return String::new(),
                };
            }
        }
        match found.len() {
            1 => found.into_iter().next().unwrap_or_default(),
            _ => String::new(),
        }
    }

    /// Of the methods two `impl`s give one type, the inherent one that every trait's gives way
    /// to: the same `self`, so `rustc` takes it first.
    fn inherent_of(&self, ids: &[Text]) -> Option<Text> {
        let impls = |id: &Text| self.methods.get(id.as_str()).map(|(.., v)| v.as_slice());
        let mut inherent = ids
            .iter()
            .filter(|id| impls(id).is_some_and(|v| v.iter().any(|i| i.of.is_empty())));
        let (Some(one), None) = (inherent.next(), inherent.next()) else {
            return None;
        };
        let on: HashSet<char> = impls(one)?.iter().map(|i| i.on).collect();
        ids.iter()
            .all(|id| impls(id).is_some_and(|v| v.iter().all(|i| on.contains(&i.on))))
            .then_some(*one)
    }

    /// The crate roots whose `mod` declarations lead to `file`.
    fn roots(&self, file: &str, corpus: &Corpus) -> HashSet<String> {
        let mut roots = HashSet::default();
        self.climb(file, corpus, |f, ups| {
            if ups.is_none() {
                roots.insert(f.to_string());
            }
            false
        });
        roots
    }

    /// Reads the mounts and bindings of one file ([`Result::rs_mods`]).
    fn mount(&mut self, r: &Result, corpus: &Corpus) {
        let native = native_name(&r.file);
        let base = path::base(&native);
        let dir = native.strip_suffix(base.as_str()).unwrap_or("");
        let root = matches!(base.as_str(), "lib.rs" | "main.rs");
        // Where the children of the file sit.
        let under = if root || base == "mod.rs" {
            dir.to_string()
        } else {
            format!("{}/", native.trim_end_matches(".rs"))
        };
        let child = |m: &str| {
            [format!("{under}{m}.rs"), format!("{under}{m}/mod.rs")]
                .into_iter()
                .filter_map(|f| corpus.native(&f))
        };
        for m in &r.rs_mods {
            if m.starts_with('.') {
                continue;
            }
            if let Some(p) = m.strip_prefix('=') {
                let mut at: Vec<&str> = Vec::new();
                for s in p.split('/') {
                    match s {
                        "" | "." => {}
                        ".." => {
                            at.pop();
                        }
                        s => at.push(s),
                    }
                }
                self.paths.insert(at.join("/"));
            } else if let Some(n) = m.strip_prefix('+') {
                self.rebound.insert((r.file.clone(), n.to_string()));
            } else if let Some(m) = m.strip_prefix('?') {
                self.odd.extend(child(m));
            } else if m.contains('/') {
                self.odd.extend(child(m));
            } else if let Some(m) = m.strip_prefix('~') {
                // From a macro (`quote!` too): a declaration, never a sign of another root.
                // `cfg_if!` among them, so the module can be conditional.
                self.cfg_mods.insert((r.file.clone(), m.to_string()));
                self.decls
                    .entry(r.file.clone())
                    .or_default()
                    .insert(m.to_string());
            } else if let Some(n) = m.strip_prefix('!') {
                self.inline.insert((r.file.clone(), n.to_string()));
            } else {
                self.decls
                    .entry(r.file.clone())
                    .or_default()
                    .insert(m.clone());
                // A `mod x;` with no file below this one but one beside it: this file is a
                // crate root of its own (a `[[bin]]` or `[lib]` path).
                if let Some(beside) = corpus.native(&format!("{dir}{m}.rs"))
                    && (base == "main.rs" && m == "lib"
                        || !root && base != "mod.rs" && child(m).next().is_none())
                {
                    self.odd.insert(beside);
                }
            }
        }
        // `#[cfg]` pairs: a name that is also mounted inline or by `#[path]` says nothing.
        if let Some(d) = self.decls.get_mut(&r.file) {
            for m in r.rs_mods.iter().filter_map(|m| m.strip_prefix('!')) {
                d.remove(m);
            }
        }
    }

    /// Whether a `#[path]` may mount `file`: its place in the tree then says nothing.
    fn path_mounted(&self, file: &str) -> bool {
        holds_path(&self.paths, file)
    }

    /// The files whose `mod` declarations lead to `file`; `None` for a `lib.rs` or `main.rs`, where
    /// they start.
    fn ups(&self, file: &str, corpus: &Corpus) -> Option<Vec<String>> {
        if self.path_mounted(file) || self.odd.contains(file) {
            return Some(Vec::new());
        }
        let base = path::base(&native_name(file));
        if matches!(base.as_str(), "lib.rs" | "main.rs")
            && rs_module_files(file, "crate", corpus)
                .iter()
                .any(|f| f == file)
        {
            return None;
        }
        let name = rs_mod_name(file);
        let mut ups = rs_module_files(file, "super", corpus);
        ups.retain(|p| self.decls.get(p).is_some_and(|d| d.contains(&name)));
        Some(ups)
    }

    /// Calls `f` for `file` and for each file on a way up from it, with the files above that one,
    /// until `f` is true: whether it was. Two files can each lead to two more, so the ways up are
    /// not followed one by one.
    fn climb(
        &self,
        file: &str,
        corpus: &Corpus,
        mut f: impl FnMut(&str, Option<&[String]>) -> bool,
    ) -> bool {
        let mut seen = HashSet::from_iter([file.to_string()]);
        let mut todo = vec![file.to_string()];
        while let Some(at) = todo.pop() {
            let ups = self.ups(&at, corpus);
            if f(&at, ups.as_deref()) {
                return true;
            }
            let new = ups.into_iter().flatten();
            todo.extend(new.filter(|p| seen.insert(p.clone())));
        }
        false
    }

    /// The file whose module `path` (only `crate`, `self`, `super`) names, seen from `from`.
    /// `None` for a `#[path]` file, and unless the `mod` declarations lead to exactly one: a file
    /// that both `lib.rs` and `main.rs` mount has two crate roots.
    fn root_file(&self, from: &str, path: &str, corpus: &Corpus) -> Option<String> {
        if self.path_mounted(from) {
            return None;
        }
        let ups = path.split("::").filter(|s| *s == "super").count();
        let in_crate = path.starts_with("crate");
        if !in_crate && ups == 0 {
            return Some(from.to_string());
        }
        let found = if in_crate {
            self.roots(from, corpus)
        } else {
            let mut level = HashSet::from_iter([from.to_string()]);
            for _ in 0..ups {
                let above = level.iter().filter_map(|f| self.ups(f, corpus)).flatten();
                level = above.collect();
                if level.is_empty() {
                    break;
                }
            }
            level.retain(|f| !self.roots(f, corpus).is_empty());
            level
        };
        let mut found = found.into_iter();
        found.next().filter(|_| found.next().is_none())
    }

    /// #932: the file and the name of what the file-level `use path::name` of `from` binds, for a
    /// `path` of `crate`, `self` and `super`: the one type, also through a `pub use`, else the item
    /// `name` of the file of the module. `None` when that is not certain.
    fn root_item(
        &self,
        from: &str,
        path: &str,
        name: &str,
        corpus: &Corpus,
    ) -> Option<(String, String)> {
        // A `use` of an inline module reads `super` from there, and is not in `uses`.
        let [u] = self
            .uses
            .get(&(from.to_string(), name.to_string()))?
            .as_slice()
        else {
            return None;
        };
        if u.cfg || u.path != path || u.orig != name {
            return None;
        }
        let found = self.find_type(from, path, name, corpus).unwrap_or_default();
        if found.len() == 1 {
            return found.into_iter().next();
        }
        let at = (self.root_file(from, path, corpus)?, name.to_string());
        (!self.rebound.contains(&at)).then_some(at)
    }

    /// The files whose module `path` names, seen from `from` (D-301). The `mod` declarations of
    /// one crate root must lead to `from` and to the file. `None` when `from` has two crate roots
    /// and the path does not name one file under both: then no guess by name either.
    fn module_of(&self, from: &str, path: &str, corpus: &Corpus) -> Option<Vec<String>> {
        self.module_past(from, path, 8, corpus)
    }

    /// [`RsCrates::module_of`], through at most `renames` root renames: a crate that renames
    /// itself would else be followed once for each segment of the path.
    fn module_past(
        &self,
        from: &str,
        path: &str,
        renames: u8,
        corpus: &Corpus,
    ) -> Option<Vec<String>> {
        // `mylib::db`: the library of the one package of that name.
        let (head, rest) = path.split_at(path.find("::").unwrap_or(path.len()));
        if !matches!(head, "crate" | "self" | "super")
            && let Some(dirs) = self.dirs_of(from, head)
            && rs_module_files(from, &format!("self::{head}"), corpus).is_empty()
        {
            let [dir] = dirs else {
                return None;
            };
            // A `[lib] path` of its own: below it too, each module is a plain `mod` of the one
            // before, and sits by the file tree.
            if let Some(lib) = self.libs.get(dir).filter(|l| corpus.contains(l.as_str())) {
                let mut files = vec![lib.clone()];
                let mut at = "crate".to_string();
                for child in rest.split("::").skip(1) {
                    let declares = |f| self.decls.get(f).is_some_and(|d| d.contains(child));
                    if !files.iter().any(declares) {
                        return None;
                    }
                    at = at + "::" + child;
                    files = rs_module_files(lib, &at, corpus);
                    files.retain(|f| !self.path_mounted(f));
                }
                return Some(files);
            }
            let lib = corpus.native(&path::join(&[dir, "src/lib.rs"]))?;
            return self.module_past(&lib, &format!("crate{rest}"), renames, corpus);
        }
        // `pub use my_core as core;` at the crate root: `crate::core::db` is `my_core::db`. Only
        // the roots that mount `from` say so, and all of them.
        if let Some(below) = path.strip_prefix("crate::") {
            let (name, rest) = below.split_at(below.find("::").unwrap_or(below.len()));
            let renamed: Vec<Option<(String, &str)>> = self
                .roots(from, corpus)
                .into_iter()
                .map(|root| {
                    let key = (root, name.to_string());
                    match self.uses.get(&key)?.as_slice() {
                        [u] if !u.cfg
                            && u.path.is_empty()
                            && u.root.is_empty()
                            // A `mod` of the name is what the `use` means, not the package.
                            && !self.inline.contains(&(key.0.clone(), u.orig.clone()))
                            && !self.decls.get(&key.0).is_some_and(|d| d.contains(&u.orig))
                            // Nor is it when another `use` of the root binds the name, or a
                            // glob of the root may bring it.
                            && !self.globs.contains_key(&key.0)
                            && self
                                .uses
                                .get(&(key.0.clone(), u.orig.clone()))
                                .is_none_or(|v| {
                                    v.iter().all(|o| {
                                        o.path.is_empty() && o.root.is_empty() && o.orig == u.orig
                                    })
                                })
                            && self.in_corpus(&key.0, &u.orig) =>
                        {
                            Some((key.0, u.orig.as_str()))
                        }
                        _ => None,
                    }
                })
                .collect();
            if let Some(Some((root, package))) = renamed.first()
                && renamed
                    .iter()
                    .all(|r| r.as_ref().is_some_and(|(_, p)| p == package))
            {
                let path = format!("{package}{rest}");
                return self.module_past(root, &path, renames.checked_sub(1)?, corpus);
            }
            // One root renames the name and another does not: the path has two meanings.
            if renamed.iter().any(Option::is_some) {
                return None;
            }
        }
        // With no `lib.rs` or `main.rs` in the corpus there is no declaration to follow.
        let rootless =
            rs_module_files(from, "crate", corpus).is_empty() && !self.path_mounted(from);
        let mine = self.roots(from, corpus);
        let files: Vec<String> = if rootless {
            rs_module_files(from, path, corpus)
        } else if rs_root_path(path) {
            self.root_file(from, path, corpus).into_iter().collect()
        } else {
            let mut files = rs_module_files(from, path, corpus);
            files.retain(|f| !mine.is_empty() && mine.is_subset(&self.roots(f, corpus)));
            files
        };
        if files.is_empty() && mine.len() > 1 {
            return None;
        }
        Some(files)
    }

    /// The one type that the key `path\x01name` of `from` names: its file and name there.
    fn declared(&self, from: &str, key: &str, corpus: &Corpus) -> Option<(String, String)> {
        let (path, name) = key.split_once('\x01')?;
        let found = self.find_type(from, path, name, corpus)?;
        (found.len() == 1).then(|| found.into_iter().next())?
    }

    /// D-414: each method of an `impl` in another file than its type, as the type's file and name,
    /// the method name and id.
    fn outside_methods(&self, corpus: &Corpus) -> Vec<(String, String, String, String)> {
        let mut out: Vec<_> = self
            .methods
            .iter()
            .filter_map(|(id, (file, label, impls))| {
                let (_, m) = label.split_once('.')?;
                // Every `impl` behind the node is a plain one of that type.
                let key = impls.first()?.owner.as_ref()?;
                if impls.iter().any(|i| i.owner.as_ref() != Some(key))
                    || self.under_cfg(file, corpus)
                    // A `derive` can give the type the same method.
                    || impls.iter().all(|i| !i.of.is_empty()) && RS_DERIVED.contains(&m)
                {
                    return None;
                }
                let (decl, name) = self.declared(file, key, corpus)?;
                Some((decl, name, m.to_string(), id.clone()))
            })
            .collect();
        out.sort();
        out
    }

    /// Whether a `mod` under `cfg` leads to `file`.
    fn under_cfg(&self, file: &str, corpus: &Corpus) -> bool {
        let rooted = |f: &str| !self.roots(f, corpus).is_empty();
        self.climb(file, corpus, |f, ups| {
            let name = rs_mod_name(f);
            self.inner_cfg.contains(f) && rooted(f)
                || (ups.into_iter().flatten())
                    .any(|p| self.cfg_mods.contains(&(p.clone(), name.clone())) && rooted(p))
        })
    }

    /// The type `name` that `from` takes from the module or, after `*`, from the globs `path`: the
    /// files that declare it, each with its name there; none when one of them leaves the answer
    /// open. `None` as [`RsCrates::module_of`].
    fn find_type(&self, from: &str, path: &str, name: &str, corpus: &Corpus) -> Option<RsTypes> {
        let key = [from, path, name].map(str::to_string);
        let known = || self.found.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(found) = known().get(&key) {
            return found.clone();
        }
        let found = self.look_type(from, path, name, corpus);
        known().insert(key, found.clone());
        found
    }

    /// [`RsCrates::find_type`] without its memo.
    fn look_type(&self, from: &str, path: &str, name: &str, corpus: &Corpus) -> Option<RsTypes> {
        let mut out = HashSet::default();
        let mut seen = HashSet::default();
        let (asker, files) = match path.strip_prefix('*') {
            Some(list) => (Some(from), self.listed(from, list, corpus)),
            None => (None, Arc::new(self.module_of(from, path, corpus)?)),
        };
        for f in files.iter() {
            if self
                .in_file(f, name, asker, &mut seen, &mut out, corpus)
                .is_none()
            {
                return Some(HashSet::default());
            }
        }
        Some(out)
    }

    /// The globs that `list` stands for: itself, or the long list it is the mark of.
    fn glob_list<'a>(&'a self, list: &'a str) -> &'a str {
        self.glob_lists.get(list).map_or(list, String::as_str)
    }

    /// The files of the modules that `from` globs by the paths `list`, `|` between them; each file
    /// once. A glob of no file (an enum, an inline module) brings nothing from one.
    fn listed(&self, from: &str, list: &str, corpus: &Corpus) -> RsFiles {
        let key = (from.to_string(), list.to_string());
        let known = || self.listed.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(files) = known().get(&key) {
            return files.clone();
        }
        let paths = self.glob_list(list).split('|');
        let files = paths.filter_map(|p| self.module_of(from, p, corpus));
        let files = Arc::new(once_each(files.flatten()));
        known().insert(key, files.clone());
        files
    }

    /// The [`RsGlobbed`] of `file`.
    fn globbed(&self, file: &str, corpus: &Corpus) -> Arc<RsGlobbed> {
        let known = || self.globbed.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(g) = known().get(file) {
            return g.clone();
        }
        let globs = self.globs.get(file).map_or(&[][..], Vec::as_slice);
        let mut out = RsGlobbed {
            public: globs.iter().any(|g| g.public),
            cfg: globs.iter().any(|g| g.cfg),
            ..RsGlobbed::default()
        };
        if !out.cfg {
            for g in globs {
                let at = match g.path.is_empty() {
                    true if self.in_corpus(file, &g.root) => &g.root,
                    true => continue,
                    false => &g.path,
                };
                let files = self.module_of(file, at, corpus).unwrap_or_default();
                if g.public {
                    out.files[0].extend(files.iter().cloned());
                }
                out.files[1].extend(files);
            }
            out.files = out.files.map(|f| once_each(f.into_iter()));
        }
        let out = Arc::new(out);
        known().insert(file.to_string(), out.clone());
        out
    }

    /// The file of the one type `name` of the corpus.
    fn one_file(&self, name: &str) -> Option<&String> {
        let files = self.type_files.get(name)?;
        files.iter().next().filter(|_| files.len() == 1)
    }

    /// Puts into `out` what `file` gives for `name`: what it declares, what its `use` of the name
    /// names, or what its globs bring. Through a glob (`glob` holds who asks) only what is `pub`,
    /// or seen from the asker, comes. `None` when that is not certain: a choice under `cfg`, a
    /// name from outside the crate, a macro beside the globs, or too long a way.
    fn in_file(
        &self,
        file: &str,
        name: &str,
        glob: Option<&str>,
        seen: &mut HashSet<(String, String)>,
        out: &mut HashSet<(String, String)>,
        corpus: &Corpus,
    ) -> Option<()> {
        let key = (file.to_string(), name.to_string());
        // A cycle ends here.
        if !seen.insert(key.clone()) {
            return Some(());
        }
        if seen.len() > 64 {
            return None;
        }
        let shown =
            |public: bool| public || glob.is_none_or(|from| from == file || rs_below(from, file));
        if let Some(&(public, cfg)) = self.top.get(&key) {
            // A `use` or a `type` of the name, or a glob beside a `cfg`, is another choice.
            if self.rebound.contains(&key) || cfg && self.globbed(file, corpus).public {
                return None;
            }
            if shown(public) {
                out.insert(key);
            }
            return Some(());
        }
        // A `use` of the name comes before every glob, whoever may see it.
        if let Some(uses) = self.uses.get(&key) {
            let [u] = uses.as_slice() else {
                return None;
            };
            if !shown(u.public) {
                return Some(());
            }
            // `pub use other_crate::T`: a crate of the corpus is read.
            let at = match u.path.is_empty() {
                true if self.in_corpus(file, &u.root) => &u.root,
                _ => &u.path,
            };
            if u.cfg || at.is_empty() {
                return None;
            }
            for f in self.module_of(file, at, corpus)? {
                self.in_file(&f, &u.orig, None, seen, out, corpus)?;
            }
            return Some(());
        }
        // A `type` alias, whose target is not read.
        if self.rebound.contains(&key) {
            return None;
        }
        if !self.globs.contains_key(file) {
            return Some(());
        }
        if self.macros.contains(file) {
            return None;
        }
        let globs = self.globbed(file, corpus);
        if globs.cfg {
            return None;
        }
        // The same file by a second glob gives nothing new, as a cycle.
        for f in &globs.files[usize::from(shown(false))] {
            self.in_file(f, name, Some(file), seen, out, corpus)?;
        }
        Some(())
    }

    /// Whether the corpus has a manifest.
    fn known(&self) -> bool {
        !self.dirs.is_empty()
    }

    /// The directory of the manifest nearest above `file`; "" with none.
    fn of(&self, file: &str) -> String {
        let mut d = path::dir(file);
        loop {
            if self.dirs.contains(&d) {
                return d;
            }
            if d == "." || d == "/" || d.is_empty() {
                return String::new();
            }
            d = path::dir(&d);
        }
    }

    /// The manifest directories that a `use` path starting with `root` names in `file`: the
    /// crate of `file` for `crate`, `self`, `super` and a module beside the file, the packages of
    /// that name, or none (a crate outside the corpus).
    fn reach(&self, file: &str, root: &str, corpus: &Corpus) -> Vec<String> {
        if matches!(root, "crate" | "self" | "super")
            || (!root.is_empty()
                && !resolve_rust_path(file, &format!("self::{root}"), corpus).is_empty())
        {
            return vec![self.of(file)];
        }
        self.dirs_of(file, root).unwrap_or_default().to_vec()
    }

    /// Whether the module path `recv` (`crate::b::m`, `b::c`) ends where the definition `id` of
    /// `file` sits: its segments right to left against the inline modules, the file and its
    /// directories; `crate`, `self` and `super` end the match. `strict`: the last segment names
    /// the file or the inline module itself, not a module above it that re-exports.
    fn on_path(&self, id: &str, file: &str, recv: &str, strict: bool) -> bool {
        let file = native_name(file);
        let mut parts: Vec<&str> = file.split('/').collect();
        let base = parts.pop().unwrap_or("");
        let stem = base.strip_suffix(".rs").unwrap_or(base);
        if !matches!(stem, "mod" | "lib" | "main") {
            parts.push(stem);
        }
        if let Some(m) = self.mods.get(id) {
            parts.extend(m.split("::"));
        }
        let mut segs = recv.rsplit("::");
        let Some(last) = segs.next() else {
            return false;
        };
        let at = if strict {
            parts.len().checked_sub(1).filter(|&i| parts[i] == last)
        } else {
            parts.iter().rposition(|p| *p == last)
        };
        let Some(mut at) = at else {
            return false;
        };
        for s in segs {
            if matches!(s, "crate" | "self" | "super") {
                return true;
            }
            if at == 0 || parts[at - 1] != s {
                return false;
            }
            at -= 1;
        }
        true
    }
}

/// graphify-rs-0gc.5: a `use` path whose first segment is a module beside `from` (`use item::Thing`
/// next to `mod item;`) is read as `self::item::Thing`; any other path stays.
fn rs_spec(from: &str, spec: &str, corpus: &Corpus) -> String {
    let root = spec.split("::").next().unwrap_or("");
    if !matches!(root, "crate" | "self" | "super" | "")
        && !resolve_rust_path(from, &format!("self::{root}"), corpus).is_empty()
    {
        return format!("self::{spec}");
    }
    spec.to_string()
}

/// The name of the module that the Rust file `file` is.
fn rs_mod_name(file: &str) -> String {
    match path::base(&native_name(file)).as_str() {
        "mod.rs" => path::base(&path::dir(file)),
        b => b.trim_end_matches(".rs").to_string(),
    }
}

/// The files that can declare the items of the module that a `use` path of `from` names
/// (`crate::a`, `self::b`, `super`): `<mod>.rs` or `<mod>/mod.rs` under the `src/` of `from`, or
/// `lib.rs` and `main.rs` for the crate root. Empty when the path leaves the file tree (an inline
/// module, a path above the root) or `from` is not under a `src/`.
fn rs_module_files(from: &str, path: &str, corpus: &Corpus) -> Vec<String> {
    let from = native_name(from);
    let (mut root, mut rel) = match from.find("/src/") {
        Some(i) => (&from[..i + 5], &from[i + 5..]),
        None => match from.strip_prefix("src/") {
            Some(r) => ("src/", r),
            None => return Vec::new(),
        },
    };
    // D-410: a `lib.rs` in a directory that is no module (`[lib] path = "src/lib/lib.rs"`) is the
    // crate root of the files beside and below it.
    let mut d = rel;
    while let Some((dir, _)) = d.rsplit_once('/') {
        let at = format!("{root}{dir}");
        let has = |tail: &str| corpus.native(&format!("{at}{tail}")).is_some();
        if has("/lib.rs") && !has("/mod.rs") && !has(".rs") {
            (root, rel) = from.split_at(at.len() + 1);
            break;
        }
        d = dir;
    }
    // A file under `src/bin/` is a crate root of its own: `crate::` is not the library.
    if rel.starts_with("bin/") {
        return Vec::new();
    }
    // The module path of the file: `h1.rs` is `h1`, `m/mod.rs` is `m`, `lib.rs` is the root.
    let mut cur: Vec<&str> = rel.trim_end_matches(".rs").split('/').collect();
    if cur.last() == Some(&"mod") || (cur.len() == 1 && matches!(cur[0], "lib" | "main")) {
        cur.pop();
    }
    let mut segs = path.split("::");
    let mut m: Vec<&str> = match segs.next() {
        Some("crate") => Vec::new(),
        Some("self") => cur,
        Some("super") => {
            let mut c = cur;
            if c.pop().is_none() {
                return Vec::new();
            }
            c
        }
        _ => return Vec::new(),
    };
    for s in segs {
        if s == "super" {
            if m.pop().is_none() {
                return Vec::new();
            }
        } else if s != "self" {
            m.push(s);
        }
    }
    let base = format!("{root}{}", m.join("/"));
    let cands = if m.is_empty() {
        vec![format!("{root}lib.rs"), format!("{root}main.rs")]
    } else {
        vec![format!("{base}.rs"), format!("{base}/mod.rs")]
    };
    (cands.iter().filter_map(|f| corpus.native(f))).collect()
}

/// D-242: whether `label`, the type written after `new`, names a package other than `pkg`, that of
/// the corpus class of the name, itself or through the single-type import of its first segment.
fn java_foreign(label: &str, imps: &[Imp], pkg: &str) -> bool {
    let upper = |s: &str| s.starts_with(gostd::unicode::is_upper);
    let written = label.split('<').next().unwrap_or_default();
    let head = written.split('.').next().unwrap_or_default();
    let imp = imps
        .iter()
        .find(|im| im.spec.rsplit('.').next() == Some(head));
    let full = match imp {
        Some(im) => format!("{}{}", im.spec, &written[head.len()..]),
        None => written.to_string(),
    };
    let Some((q, _)) = full.rsplit_once('.') else {
        return false;
    };
    // `q` is the package, an outer class under it, or, not imported, a class written as `Outer`.
    let outer = q.strip_prefix(pkg).and_then(|s| s.strip_prefix('.'));
    !(q == pkg || outer.is_some_and(upper) || imp.is_none() && upper(q))
}

/// D-242: the types of a Java file by what holds them: one pass, as each anonymous class asks.
struct JavaMembers<'a> {
    /// id -> its label.
    label: HashMap<&'a str, &'a str>,
    /// id -> what holds it.
    around: HashMap<&'a str, &'a str>,
    /// The holder and the label of a type that is not anonymous -> its id.
    inner: HashMap<(&'a str, &'a str), &'a str>,
}

impl<'a> JavaMembers<'a> {
    fn new(r: &'a Result) -> Self {
        let anons: HashSet<&str> = (r.type_refs.iter())
            .filter(|t| t.relation == JAVA_ANON_BASE)
            .map(|t| t.from_id.as_str())
            .collect();
        let (mut label, mut around) = (HashMap::default(), HashMap::default());
        let mut inner = HashMap::default();
        for n in &r.nodes {
            label.entry(n.id.as_str()).or_insert(n.label.as_str());
        }
        for e in &r.edges {
            let (from, to) = (e.source.as_str(), e.target.as_str());
            if matches!(e.relation, Relation::CONTAINS | Relation::METHOD) {
                around.entry(to).or_insert(from);
            }
            if e.relation == Relation::CONTAINS
                && !anons.contains(to)
                && let Some(l) = label.get(to)
            {
                inner.entry((from, *l)).or_insert(to);
            }
        }
        JavaMembers {
            label,
            around,
            inner,
        }
    }

    /// The member type that the anonymous class `anon` names: the innermost of that name declared
    /// by a type around it.
    fn base(&self, anon: &str) -> Option<String> {
        let name = base_type_name(self.label.get(anon)?);
        let up = |id: &&str| self.around.get(*id).copied();
        std::iter::successors(up(&anon), up)
            .take(64)
            .find_map(|k| self.inner.get(&(k, name.as_str())))
            .map(|id| id.to_string())
    }
}

/// D-242: the Java anonymous classes.
fn anon_ids<'a>(results: &'a [Cow<'_, Result>]) -> HashSet<&'a str> {
    results
        .iter()
        .flat_map(|r| &r.type_refs)
        .filter(|t| t.relation == JAVA_ANON_BASE)
        .map(|t| t.from_id.as_str())
        .collect()
}

/// What every call binding run reads (the closure `bind` of `resolve.go:675` captures these).
/// The candidates of one name, by position, so that a call looks only at those that can win: a
/// name such as `Get` has thousands (#371).
#[derive(Default)]
struct Namesakes<'a> {
    file: HashMap<&'a str, Vec<u32>>,
    dir: HashMap<String, Vec<u32>>,
    /// [`QualSet::own`].
    own: HashMap<&'a str, Vec<u32>>,
    /// The owner id, "" for a free function.
    owner: HashMap<&'a str, Vec<u32>>,
}

impl<'a> Namesakes<'a> {
    fn new(
        ids: &[Text],
        id_file: &'a HashMap<Text, Text>,
        quals: &'a HashMap<Text, QualSet>,
        owner: &'a HashMap<Text, Text>,
    ) -> Self {
        let mut s = Namesakes::default();
        for (i, id) in (0..).zip(ids) {
            let own = quals.get(id).map_or(&[][..], |q| &q.own);
            for q in own {
                s.own.entry(q).or_default().push(i);
            }
            s.file.entry(text(id_file, id)).or_default().push(i);
            s.owner.entry(text(owner, id)).or_default().push(i);
        }
        for (f, at) in &s.file {
            s.dir.entry(path::dir(f)).or_default().extend(at);
        }
        s
    }

    /// [`keep`] of the candidates `ids` at the positions `at`.
    fn pick(&self, ids: &[Text], at: Option<&Vec<u32>>, pred: impl Fn(&str) -> bool) -> Vec<Text> {
        let ids = at.into_iter().flatten().map(|&i| &ids[i as usize]);
        ids.filter(|id| pred(id)).copied().collect()
    }

    /// The positions, in order, of the candidates that answer to the qualifier `q`: by a label or
    /// an owner, and by the path of one of `files`.
    fn named(&self, q: &str, files: &[&str]) -> Vec<u32> {
        let files = files.iter().filter_map(|f| self.file.get(f));
        in_order(self.own.get(q).into_iter().chain(files))
    }

    /// [`disambiguate`] of the candidates `ids`.
    fn nearest(&self, ids: &[Text], caller_file: &str, imported: &ImportedSet<'_>) -> String {
        match ids {
            [] => return String::new(),
            [id] => return id.to_string(),
            _ => {}
        }
        let files = imported.of(caller_file);
        let at = files.iter().flat_map(|s| s.iter());
        lone(ids, at.filter_map(|f| self.file.get(f.as_str())).flatten())
            .or_else(|| {
                let at = self.dir.get(&path::dir(caller_file)).into_iter().flatten();
                lone(ids, at)
            })
            .unwrap_or_default()
    }
}

/// The names of `index` with so many definitions that a [`Namesakes`] pays.
fn many(index: &HashMap<Text, Vec<Text>>) -> impl Iterator<Item = &str> {
    (index.iter().filter(|(_, ids)| ids.len() >= 8)).map(|(name, _)| name.as_str())
}

/// The first of each of `files`, in order.
fn once_each(files: impl Iterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::default();
    files.filter(|f| seen.insert(f.clone())).collect()
}

/// The positions of `lists`, each once.
fn in_order<'p>(lists: impl Iterator<Item = &'p Vec<u32>>) -> Vec<u32> {
    let mut at: Vec<u32> = lists.flatten().copied().collect();
    at.sort();
    at.dedup();
    at
}

/// The id at the one position in `at`, if it holds just one.
fn lone<'p>(ids: &[Text], mut at: impl Iterator<Item = &'p u32>) -> Option<String> {
    let first = at.next()?;
    at.next()
        .is_none()
        .then(|| ids[*first as usize].to_string())
}

/// The candidates of a Rust call with no receiver or through a module path, by position.
struct RsNamed<'a> {
    /// Those that no trait declares.
    ids: Vec<Text>,
    /// The free functions, each contained by its file node, by file. A type that shares its id
    /// with a function is not one.
    free: HashMap<&'a str, Vec<u32>>,
    /// The free functions by each part of the path of their file and of the inline modules
    /// around them.
    parts: HashMap<&'a str, Vec<u32>>,
}

impl RsNamed<'_> {
    /// The free functions of `files`.
    fn free_in<'f>(&self, files: impl Iterator<Item = &'f str>) -> Vec<Text> {
        self.at(&in_order(files.filter_map(|f| self.free.get(f))))
    }

    fn at(&self, at: &[u32]) -> Vec<Text> {
        at.iter().map(|&i| self.ids[i as usize]).collect()
    }
}

/// D-566: what the exact Kotlin calls of [`Binder::kt_exact`] are looked up in.
struct KtTypes<'a> {
    /// The bases and interfaces of each Java and Kotlin type.
    supers: HashMap<String, Vec<String>>,
    /// The types with a base or interface outside the corpus.
    open: HashSet<String>,
    /// The id of each constant, by its enum and name.
    constants: HashMap<Key2, String>,
    /// Each type and the name of a property or Java field of it.
    props: HashSet<Key2>,
    /// The types that a top-level extension function extends; overloads share one node.
    extensions: HashMap<&'a str, Vec<&'a str>>,
}

impl<'a> KtTypes<'a> {
    fn new(
        results: &'a [Cow<'_, Result>],
        inherit: &[Edge],
        id_file: &HashMap<Text, Text>,
    ) -> Self {
        let mut out = KtTypes {
            supers: HashMap::default(),
            open: HashSet::default(),
            constants: HashMap::default(),
            props: HashSet::default(),
            extensions: HashMap::default(),
        };
        if !results.iter().any(|r| is_kotlin(&r.file)) {
            return out;
        }
        for e in inherit {
            if !matches!(e.relation.as_str(), "inherits" | "implements")
                || !is_jvm(e.source_file.as_str())
            {
                continue;
            }
            let from = e.source.to_string();
            if is_jvm(text(id_file, &e.target)) {
                let bases = out.supers.entry(from).or_default();
                if !contains(bases, &e.target) {
                    bases.push(e.target.to_string());
                }
            } else {
                out.open.insert(from);
            }
        }
        for r in results.iter().filter(|r| is_jvm(&r.file)) {
            let label: HashMap<&str, &str> = (r.nodes.iter())
                .map(|n| (n.id.as_str(), n.label.as_str()))
                .collect();
            for e in r.edges.iter().filter(|e| e.relation == Relation::CASE_OF) {
                if let Some(l) = label.get(e.target.as_str()) {
                    out.constants.insert(k2(&e.source, l), e.target.to_string());
                }
            }
            for s in r.java_ovl.iter().filter_map(|s| s.strip_prefix("e\t")) {
                if let Some((id, t)) = s.split_once('\t') {
                    out.extensions.entry(id).or_default().push(t);
                }
            }
            let kotlin = r.java_ovl.iter().filter_map(|s| s.strip_prefix("v\t"));
            out.props.extend(
                kotlin
                    .filter_map(|s| s.split_once('\t'))
                    .map(|(id, p)| k2(id, p)),
            );
            // An id has no dot, so the key of a method's return type is none here.
            let java = r.java_rets.iter().filter_map(|s| s.split_once(' '));
            out.props.extend(
                java.filter_map(|(k, _)| k.split_once('.'))
                    .map(|(id, p)| k2(id, p)),
            );
        }
        out
    }

    /// Whether `ty` is `base` or has it above it.
    fn is(&self, ty: &str, base: &str) -> bool {
        self.any(ty, |t| t == base)
    }

    /// Whether `ty` has a property or field `name`, its own or a base's.
    fn has_prop(&self, ty: &str, name: &str) -> bool {
        self.any(ty, |t| self.props.contains(&k2(t, name)))
    }

    /// Whether `ok` holds for `ty` or a type above it.
    fn any(&self, ty: &str, ok: impl Fn(&str) -> bool) -> bool {
        let mut all = vec![ty];
        let mut i = 0;
        while i < all.len() {
            if ok(all[i]) {
                return true;
            }
            for b in ids(&self.supers, all[i]) {
                if !all.contains(&b.as_str()) {
                    all.push(b);
                }
            }
            i += 1;
        }
        false
    }
}

/// The shell scripts whose functions a script can call.
type ShReach<'a> = Arc<HashSet<&'a str>>;

struct Binder<'a, 'j> {
    fids: &'a FileIds<'a>,
    /// The [`Namesakes`] of the names of `global_c` and `global` with many definitions.
    namesakes: [HashMap<&'a str, OnceLock<Namesakes<'a>>>; 2],
    /// Each token of the path of a file with a definition, to those files.
    path_files: HashMap<&'a str, Vec<&'a str>>,
    /// D-361, D-1240: (class, base) of each Python, JS/TS or PHP base, and PHP trait, that the
    /// source names.
    named_bases: &'a HashSet<Key2>,
    /// D-242: the Java anonymous classes.
    anon: &'a HashSet<&'a str>,
    /// D-242: see [`java_arities`].
    arities: &'a HashMap<String, Vec<(usize, bool)>>,
    abs_go: &'a HashMap<Text, Text>,
    go_fields: &'a HashMap<String, String>,
    go_types: &'a HashMap<String, GoType<'a>>,
    go_clauses: &'a HashSet<String>,
    go_vars: &'a HashMap<String, String>,
    go_generics: &'a HashMap<Text, Vec<Text>>,
    /// #491: `class\0k\0field` to the field's type; `class\0k` for each class with a typed field.
    ts_fields: &'a HashMap<String, String>,
    go_pkg_of: &'a HashMap<String, String>,
    go_pkgs: &'a HashMap<String, Vec<String>>,
    resolved: &'a HashSet<CallSite>,
    py: Py<'a>,
    global: &'a HashMap<Text, Vec<Text>>,
    local: &'a NamesIn,
    global_c: &'a HashMap<Text, Vec<Text>>,
    local_c: &'a NamesIn,
    id_file: &'a HashMap<Text, Text>,
    /// D-373: function id -> the class it returns.
    returns: &'a HashMap<&'a str, &'a str>,
    nested: &'a HashSet<Text>,
    /// D-394: the Kotlin `inner class`es.
    kt_inner: &'a HashSet<&'a str>,
    /// D-394: the Kotlin `object`s, the functions of the companions, and the `static` methods.
    kt_static: &'a HashSet<&'a str>,
    /// #862: the instance members of the JS/TS classes.
    js_instance: &'a HashSet<&'a str>,
    /// D-394: the Kotlin extension functions that a type declares.
    kt_ext: &'a HashSet<&'a str>,
    /// See `Def::private`.
    private: &'a HashSet<&'a str>,
    /// #926: a shell script to the files it sources.
    sh_sources: &'a HashMap<&'a str, Vec<String>>,
    /// A shell script to the files of which it sources some.
    sh_maybe: &'a HashMap<&'a str, Vec<String>>,
    /// The reverse of `sh_sources` and `sh_maybe`.
    sh_sourcers: OnceLock<HashMap<&'a str, Vec<&'a str>>>,
    /// The files that scripts source, directly or not, and with `true` those that a script that
    /// sources one of them, directly or not, does.
    sh_reach: Mutex<HashMap<(bool, Vec<&'a str>), ShReach<'a>>>,
    /// D-235: the Python methods that only an `if TYPE_CHECKING:` declares.
    stubs: &'a HashSet<Text>,
    /// D-235: the nested members of the Python classes, by name.
    inner: &'a HashMap<Text, Vec<Text>>,
    owner: &'a HashMap<Text, Text>,
    export: &'a HashSet<Text>,
    quals: &'a HashMap<Text, QualSet>,
    methods: &'a NamesIn,
    /// `methods` plus the method nodes of interfaces (no defs): for typed receivers only.
    typed_methods: &'a NamesIn,
    supers: &'a HashMap<String, Vec<String>>,
    /// D-1230: see [`swift_same_name`].
    same_name: &'a HashMap<String, Vec<String>>,
    /// D-1230: see [`related_supers`].
    walk_supers: &'a HashMap<String, Vec<String>>,
    open_super: &'a HashSet<String>,
    /// D-394: the two for the calls of nested Kotlin types.
    kt_supers: &'a HashMap<String, Vec<String>>,
    kt_open: &'a HashSet<String>,
    imp_targets: &'a HashMap<String, Vec<Vec<String>>>,
    go_dots: &'a HashMap<&'a str, BTreeSet<String>>,
    external: &'a HashMap<Key2, bool>,
    cs: &'a CsIndex<'j>,
    jl_base: &'a HashSet<&'a str>,
    cpp: &'a CppTypes<'a>,
    js_alias: &'a HashMap<Key2, String>,
    ws_names: &'a WsNames,
    new_ids: &'a HashMap<Text, Vec<Text>>,
    new_here: &'a NamesIn,
    new_file: &'a HashMap<Text, Text>,
    new_pos: &'a HashMap<Text, usize>,
    refd: &'a HashSet<Key2>,
    /// graphify-rs-0gc.24: (file, simple name) -> the corpus type a Java or Kotlin import names.
    jvm_imp: &'a HashMap<Key2, String>,
    /// #927: see [`php_types`].
    php_types: &'a PhpTypes,
    /// The top-level types of the Java and Kotlin files by `pkg.Type`.
    fqn: &'a HashMap<String, Vec<String>>,
    /// D-394: the types nested in a Java type, by owner and name.
    java_types: &'a NamesIn,
    /// D-128: the Java overload groups, by the id of the first overload.
    jovl: &'a Overloads,
    /// D-564: the parameters of each Kotlin method.
    kt_sigs: &'a HashMap<String, KtSig>,
    kt_types: &'a KtTypes<'a>,
    /// #442: see `Result::no_recursion`.
    no_recursion: &'a HashSet<&'a str>,
    /// Rust, Python and Kotlin `Def`s whose node is not a function: a type that took the id of a
    /// function.
    rs_not_fn: &'a HashSet<String>,
    rs_trait_method: &'a HashSet<String>,
    rs_crates: &'a RsCrates,
    jm: &'a Mutex<JsMods<'j>>,
    /// The ids of every Python `@property` of the corpus.
    py_props: &'a HashSet<&'a str>,
    /// #861: see `Result::py_rebound`.
    py_rebound: &'a HashSet<&'a str>,
    py_fixtures: &'a HashMap<Key2, (&'a str, String)>,
    /// A Python file -> the `name=` fixtures whose def it imports.
    py_passed: Mutex<HashMap<String, Arc<HashSet<&'a str>>>>,
}

impl<'a, 'j> Binder<'a, 'j> {
    /// #926: the files whose functions the shell script `file` can call: those it sources,
    /// those they source in turn, and those of a script that sources `file`. The nearest of the
    /// three that has the function decides.
    fn sh_scopes(&self, file: &str) -> [ShReach<'a>; 3] {
        fn closure<'s>(
            from: Vec<&'s str>,
            next: impl Fn(&str) -> Vec<&'s str>,
        ) -> HashSet<&'s str> {
            let (mut seen, mut todo) = (HashSet::default(), from);
            while let Some(f) = todo.pop() {
                if seen.insert(f) {
                    todo.extend(next(f));
                }
            }
            seen
        }
        let sources = |f: &str| -> Vec<&'a str> {
            let of = self.sh_sources.get(f).into_iter().flatten();
            of.map(String::as_str).collect()
        };
        let by = self.sh_sourcers.get_or_init(|| {
            let mut by: HashMap<&str, Vec<&str>> = HashMap::default();
            for (f, of) in self.sh_sources.iter().chain(self.sh_maybe) {
                for t in of {
                    by.entry(t).or_default().push(f);
                }
            }
            by.values_mut().for_each(|of| of.sort());
            by
        });
        let sourcers = |f: &str| by.get(f).cloned().unwrap_or_default();
        // Many files have the same sources or the same sourcers.
        let mut memo = (self.sh_reach.lock()).unwrap_or_else(PoisonError::into_inner);
        let mut reach = |up: bool, from: Vec<&'a str>| -> ShReach<'a> {
            let set = memo.entry((up, from)).or_insert_with_key(|(up, from)| {
                let from = if *up {
                    closure(from.clone(), sourcers).into_iter().collect()
                } else {
                    from.clone()
                };
                closure(from, sources).into()
            });
            set.clone()
        };
        [
            Arc::new(sources(file).into_iter().collect()),
            reach(false, sources(file)),
            reach(true, sourcers(file)),
        ]
    }

    /// The index of `all`, when that is every definition of `name` and they are many.
    fn namesakes(&self, name: &str, all: &[Text]) -> Option<&Namesakes<'a>> {
        let i = [self.global_c, self.global]
            .iter()
            .position(|index| std::ptr::eq(ids(index, name), all))?;
        let cell = self.namesakes[i].get(name)?;
        Some(cell.get_or_init(|| Namesakes::new(all, self.id_file, self.quals, self.owner)))
    }

    /// The [`RsNamed`] of the candidates `all`.
    fn rs_named(&self, all: &[Text]) -> RsNamed<'a> {
        let mut s = RsNamed {
            ids: keep(all, |id| !self.rs_trait_method.contains(id)),
            free: HashMap::default(),
            parts: HashMap::default(),
        };
        for (i, id) in (0..).zip(&s.ids) {
            let (o, f) = (text(self.owner, id), text(self.id_file, id));
            if !(o.is_empty() || o == self.fids.of(f)) || self.rs_not_fn.contains(id.as_str()) {
                continue;
            }
            s.free.entry(f).or_default().push(i);
            let mods = self.rs_crates.mods.get(id.as_str());
            let mods = mods.into_iter().flat_map(|m| m.split("::"));
            let stem = if has_ext(f, ".rs") { no_ext(f) } else { f };
            for part in stem.split('/').chain(mods) {
                let at = s.parts.entry(part).or_default();
                if at.last() != Some(&i) {
                    at.push(i);
                }
            }
        }
        s
    }

    /// D-361, D-1240: whether every step from the class `cls` to the owner of `tgt` is a lone
    /// base that the source names, or the last one a trait it names. A method of `cls` itself
    /// takes no step: its confidence is #339's.
    fn named_chain(&self, cls: &str, tgt: &str) -> bool {
        let own = text(self.owner, tgt);
        let mut c = cls;
        for _ in 0..16 {
            let bases = ids(self.supers, c);
            // A PHP trait is no base.
            if c != own && self.named_bases.contains(&k2(c, own)) && !bases.iter().any(|b| b == own)
            {
                return true;
            }
            let [base] = bases else {
                return false;
            };
            if c == own || !self.named_bases.contains(&k2(c, base)) {
                return false;
            }
            if base == own {
                return true;
            }
            c = base;
        }
        false
    }

    /// D-242: the class around the class `k`; for an anonymous one, the class of its method.
    fn class_around(&self, k: &str) -> &'a str {
        let owner: &'a HashMap<Text, Text> = self.owner;
        let o = text(owner, k);
        if self.anon.contains(k) {
            text(owner, o)
        } else {
            o
        }
    }

    /// D-242: `k`, or the class that declares the method around it when `k` is anonymous.
    fn named_class<'k>(&self, mut k: &'k str) -> &'k str
    where
        'a: 'k,
    {
        // Bounded so ids that own each other can't hang.
        for _ in 0..64 {
            if !self.anon.contains(k) {
                break;
            }
            k = self.class_around(k);
        }
        k
    }

    /// D-1230 (#995): the method `name` of `caller` (a type, for an initializer), of its class or
    /// of a base of it, else of each class around it and its bases ("" when none is found). Then
    /// every type related to the caller, and whether that set is surely all of them.
    fn lexical<'k>(
        &'k self,
        caller: &'k str,
        name: &str,
        fits: &dyn Fn(&str) -> bool,
    ) -> (String, HashSet<&'k str>, bool) {
        let mut tgt = String::new();
        let mut k = caller;
        // Bounded so ids that own each other can't hang.
        for _ in 0..64 {
            if k.is_empty() || !tgt.is_empty() {
                break;
            }
            let sets = [self.nested, self.stubs];
            let (m, s, o) = (self.methods, self.walk_supers, self.open_super);
            tgt = self_target_where(k, name, false, m, s, o, sets, fits);
            // A base outside the corpus can declare the name: no class around is surely meant.
            if tgt.is_empty() && open_jvm_chain(k, s, o).is_some() {
                break;
            }
            k = self.class_around(k);
        }
        let mut related: HashSet<&'k str> = HashSet::default();
        let mut complete = true;
        let mut todo = vec![caller];
        while let Some(c) = todo.pop() {
            if c.is_empty() || related.contains(c) {
                continue;
            }
            // ponytail: past 256 types the set is not all of them.
            if related.len() == 256 {
                complete = false;
                break;
            }
            related.insert(c);
            // `dir\0Name`: a C++ class that only an out-of-line definition names.
            complete &= !c.contains('\0') && !self.open_super.contains(c);
            let bases = ids(self.walk_supers, c);
            complete &= bases.len() <= 256;
            todo.extend(bases.iter().take(256).map(String::as_str));
            todo.extend(ids(self.same_name, c).iter().map(String::as_str));
            todo.push(self.class_around(c));
        }
        (tgt, related, complete)
    }

    /// D-242: a bare call in an anonymous class names a method of that class, else of its base,
    /// else of the class around its method, and so on outward. A class whose methods of the name
    /// do not take `argc` arguments is passed over. `None` outside one, or when none of them has
    /// the name; `Some("")`, no edge, when none of the methods of the name fits.
    fn anon_call(&self, caller: &str, name: &str, argc: Option<usize>) -> Option<String> {
        if self.anon.is_empty() {
            return None;
        }
        let around = |k: &&str| Some(self.class_around(k)).filter(|o| !o.is_empty());
        let first = Some(text(self.owner, caller)).filter(|o| !o.is_empty());
        // Bounded so ids that own each other can't hang.
        let chain: Vec<&str> = std::iter::successors(first, around).take(64).collect();
        if !chain.iter().any(|k| self.anon.contains(k)) {
            return None;
        }
        let find = |fits: &dyn Fn(&str) -> bool| {
            chain
                .iter()
                .map(|k| {
                    self_target_where(
                        k,
                        name,
                        false,
                        self.methods,
                        self.supers,
                        self.open_super,
                        [self.nested, self.stubs],
                        fits,
                    )
                })
                .find(|t| !t.is_empty())
        };
        find(&|id| self.java_fits(id, argc)).or_else(|| find(&|_| true).map(|_| String::new()))
    }

    /// #931: a bare Java, Kotlin or Scala call names a method of the caller's own type or of a base
    /// of it before any other type's, an override in a subclass included. `None` leaves the call to
    /// its name: no such method takes the arguments, or Kotlin can mean another (in a lambda or an
    /// extension function, the receiver's; `kt_call` decides for a nested type). The caller leaves out
    /// the calls in a local type that can inherit the method.
    fn jvm_own_call(
        &self,
        c: &CallText,
        argc: Option<usize>,
        args: Option<&KtCall>,
        file: &str,
    ) -> Option<String> {
        let kotlin = is_kotlin(file);
        if !c.recv.is_empty()
            || !(is_jvm(file) || has_ext(file, ".scala"))
            || kotlin
                && (args.is_none_or(KtCall::in_lambda)
                    || self.kt_ext.contains(c.caller_id.as_str())
                    || self.nested.contains(c.caller_id.as_str()))
        {
            return None;
        }
        let fits = |id: &str| {
            if kotlin {
                let is_static = |id: &str| self.kt_static.contains(id);
                return !self.rs_not_fn.contains(id)
                    && (is_static(id) || !is_static(&c.caller_id))
                    && self.kt_fits(id, args);
            }
            self.java_fits(id, argc)
        };
        let (supers, open) = if kotlin {
            (self.kt_supers, self.kt_open)
        } else {
            (self.supers, self.open_super)
        };
        let own = text(self.owner, &c.caller_id);
        let sets = [self.nested, self.stubs];
        let id = self_target_where(
            own,
            &c.callee,
            false,
            self.methods,
            supers,
            open,
            sets,
            &fits,
        );
        // An overload of the caller's own Kotlin type is for `kt_own`, which none here passed.
        let overload = kotlin && self.jovl.contains_key(&id) && text(self.owner, &id) == own;
        Some(id).filter(|id| !id.is_empty() && !overload)
    }

    /// Whether the Java method `id`, or an overload of it, takes `argc` arguments. What is not known
    /// fits.
    fn java_fits(&self, id: &str, argc: Option<usize>) -> bool {
        argc.zip(self.arities.get(id)).is_none_or(|(n, group)| {
            (group.iter()).any(|&(k, varargs)| if varargs { n + 1 >= k } else { n == k })
        })
    }

    /// D-564: whether a call with `args` fits the Kotlin method `id` or an overload of it. What is
    /// not known fits.
    fn kt_fits(&self, id: &str, args: Option<&KtCall>) -> bool {
        let fits = |id: &str| {
            args.zip(self.kt_sigs.get(id))
                .is_none_or(|(args, sig)| sig.fits(args))
        };
        let any =
            |g: &Vec<(String, usize, bool)>| (g.iter().take(MAX_TRIED)).any(|(id, _, _)| fits(id));
        fits(id) || self.jovl.get(id).is_some_and(any)
    }

    /// D-566: whether the Java file `r` imports a type `recv` of another package than the type of
    /// that name whose method `tgt` is: `Logger.getLogger()` with `import java.util.logging.Logger`.
    fn java_outside(&self, r: &Result, recv: &str, tgt: &str) -> bool {
        let ty = text(self.owner, tgt);
        if recv.is_empty() || ty.is_empty() || !has_ext(&r.file, ".java") {
            return false;
        }
        let wild = |spec: &str| {
            r.java_ovl
                .iter()
                .any(|s| s.strip_prefix("w ") == Some(spec))
        };
        let specs: Vec<&str> = (r.imps.iter().map(|i| i.spec.as_str()))
            .filter(|s| s.rsplit_once('.').is_some_and(|(_, n)| n == recv) && !wild(s))
            .collect();
        let file = text(self.id_file, ty);
        if specs.is_empty() || file == r.file || !is_jvm(file) {
            return false;
        }
        let package = text(self.go_pkg_of, file);
        let full = format!("{package}.{recv}");
        let full = full.trim_start_matches('.');
        if contains(ids(self.fqn, full), ty) {
            return !specs.contains(&full);
        }
        contains(ids2(self.java_types, text(self.owner, ty), recv), ty)
            && !specs.iter().any(|s| s.starts_with(package))
    }

    /// D-566: the method of the type `k` or the nearest above it, interfaces included; "" for a tie
    /// or an unknown base.
    fn kt_method(&self, k: &str, name: &str, fits: &dyn Fn(&str) -> bool) -> String {
        let KtTypes { supers, open, .. } = self.kt_types;
        let sets = [self.nested, self.stubs];
        self_target_where(k, name, false, self.methods, supers, open, sets, &|id| {
            !self.rs_not_fn.contains(id) && fits(id)
        })
    }

    /// The class around the Kotlin function `caller`, or the type that it is.
    fn kt_class<'k>(&self, caller: &'k str) -> &'k str
    where
        'a: 'k,
    {
        if self.rs_not_fn.contains(caller) {
            caller
        } else {
            text(self.owner, caller)
        }
    }

    /// D-566: a Kotlin call whose receiver is a base in `super<Base>`, an enum constant
    /// (`Status.OK`, `pkg.Status.OK`) or an object that has the method from a base, an interface or
    /// an extension function of the file. `None` leaves the call to the other rules.
    fn kt_exact(&self, r: &Result, c: &CallText, args: Option<&KtCall>) -> Option<String> {
        if !is_kotlin(&r.file) || c.recv.is_empty() {
            return None;
        }
        let types = self.kt_types;
        let sets = [self.nested, self.stubs];
        let declared = |k: &str, n: &str| {
            let (supers, open) = (&types.supers, &types.open);
            self_target(k, n, false, self.typed_methods, supers, open, sets)
        };
        let top = |n: &str| {
            let id = kt_top_type(n, r, self.fqn, self.id_file, declared);
            if !id.is_empty() || (r.imps.iter()).any(|i| i.spec.rsplit('.').next() == Some(n)) {
                return id;
            }
            let wild = r.java_ovl.iter().filter_map(|s| s.strip_prefix("w "));
            let all: Vec<&String> = wild
                .flat_map(|p| ids(self.fqn, &format!("{p}.{n}")))
                .collect();
            unique(&all, |_| true)
        };
        let named = |path: &str| kt_path(path, &c.caller_id, self.owner, declared, top);
        // `pkg.Type.rest`: the first segment written as a type ends the full name.
        let find = |path: &str| -> Option<(String, Option<&String>)> {
            let segs: Vec<&str> = path.split('.').collect();
            let at = segs.iter().position(|s| kt_upper(s))?;
            let mut ty = if at == 0 {
                named(segs[0])
            } else {
                unique(ids(self.fqn, &segs[..=at].join(".")), |_| true)
            };
            for (i, s) in segs.iter().enumerate().skip(at + 1) {
                if i + 1 == segs.len()
                    && let Some(id) = types.constants.get(&k2(&ty, s))
                {
                    return Some((ty, Some(id)));
                }
                ty = declared(&ty, s);
            }
            Some((ty, None)).filter(|(ty, _)| !ty.is_empty())
        };
        if let Some(base) = c.recv.strip_prefix("super<") {
            let base = find(base.strip_suffix('>')?)?.0;
            let bases = ids(&types.supers, self.kt_class(&c.caller_id));
            return contains(bases, &base).then(|| self.kt_method(&base, &c.callee, &|_| true));
        }
        let (ty, constant) = find(&c.recv)?;
        // A property of a type around the caller hides the object, enum or package of its name.
        let head = c.recv.split('.').next().unwrap_or_default();
        if kt_scopes(&c.caller_id, self.owner).any(|k| types.has_prop(k, head)) {
            return Some(String::new());
        }
        let own = constant.map_or("", String::as_str);
        let constant = constant.is_some();
        let object = self.rs_not_fn.contains(&ty) && self.kt_static.contains(ty.as_str());
        if !constant && !object {
            return None;
        }
        let fits = |id: &str| self.kt_fits(id, args) && !(constant && self.kt_static.contains(id));
        // What the constant itself declares or overrides goes first.
        let mut tgt = unique(ids2(self.methods, own, &c.callee), |id| fits(id));
        if tgt.is_empty() {
            tgt = self.kt_method(&ty, &c.callee, &fits);
        }
        // A member goes before an extension.
        if tgt.is_empty() && open_jvm_chain(&ty, &types.supers, &types.open).is_none() {
            tgt = unique(ids2(self.local, &r.file, &c.callee), |id| {
                (types.extensions.get(id)).is_some_and(|on| {
                    on.iter().any(|t| {
                        let base = kt_path(t, "", self.owner, declared, top);
                        !base.is_empty() && types.is(&ty, &base)
                    })
                })
            });
        }
        // A method that the object itself declares is found by its name (D-097).
        (!tgt.is_empty() && (constant || text(self.owner, &tgt) != ty)).then_some(tgt)
    }

    /// D-566: the function that the Kotlin reference `::name` means, see [`Self::kt_named`]; "" when
    /// a property hides it, or when a base outside the corpus can declare the name.
    fn kt_reference(
        &self,
        r: &Result,
        c: &CallText,
        companion: bool,
        imported: &ImportedSet<'_>,
    ) -> String {
        let types = self.kt_types;
        let tgt = self.kt_named(r, c, companion, imported);
        let cls = text(self.owner, &tgt);
        let is_type = |id: &str| self.rs_not_fn.contains(id);
        for k in kt_scopes(&c.caller_id, self.owner).filter(|k| is_type(k)) {
            if !cls.is_empty() && types.is(k, cls) {
                break;
            }
            // As for a bare call, an anonymous object's base is passed over (D-564).
            let o = text(self.owner, k);
            let anon = self.kt_inner.contains(k) && !o.is_empty() && !is_type(o);
            if types.has_prop(k, &c.callee)
                || !anon && open_jvm_chain(k, &types.supers, &types.open).is_some()
            {
                return String::new();
            }
        }
        tgt
    }

    /// The function that `::name` names: a method of the class around it or of its bases, else a
    /// top-level function that is imported, of the file or of the package; or "", also for one of
    /// several overloads. `companion`: it is in a companion object, which sees no instance.
    fn kt_named(
        &self,
        r: &Result,
        c: &CallText,
        companion: bool,
        imported: &ImportedSet<'_>,
    ) -> String {
        let name = c.callee.as_str();
        let seen = std::cell::Cell::new(false);
        let method = |k: &str| {
            self.kt_method(k, name, &|id| {
                let ok = !companion || self.kt_static.contains(id);
                seen.set(seen.get() || ok);
                ok
            })
        };
        let mut tgt = match self.kt_call(r, c, None, imported) {
            Some(id) => return self.kt_one(id),
            None => method(self.kt_class(&c.caller_id)),
        };
        if tgt.is_empty() && !seen.get() {
            let free = |id: &str| {
                text(self.owner, id).is_empty()
                    && !self.rs_not_fn.contains(id)
                    && !self.kt_types.extensions.contains_key(id)
                    && is_kotlin(text(self.id_file, id))
            };
            // The functions of the full name `path`.
            let all = |path: &str| -> Vec<Text> {
                let (package, last) = path.rsplit_once('.').unwrap_or(("", path));
                keep(ids(self.global, last), |id| {
                    free(id) && text(self.go_pkg_of, text(self.id_file, id)) == package
                })
            };
            let here = keep(ids2(self.local, &r.file, name), free);
            // `import a.other as name`, or `import a.name`.
            let named = |i: &&Imp| match &i.binds[..] {
                [] => i.spec.rsplit('.').next() == Some(name),
                aliases => aliases.iter().any(|a| a == name),
            };
            let imps: Vec<&Imp> = r.imps.iter().filter(named).collect();
            tgt = if !imps.is_empty() {
                let mut hits: Vec<Text> = imps.iter().flat_map(|i| all(&i.spec)).collect();
                hits.dedup();
                unique(&hits, |_| true)
            } else if !here.is_empty() {
                unique(&here, |_| true)
            } else {
                unique(&all(&jvm_fqn(r, name)), |_| true)
            };
        }
        self.kt_one(tgt)
    }

    /// The method `id`, or "" when it is one of several overloads.
    fn kt_one(&self, id: String) -> String {
        if self.jovl.get(&id).is_some_and(|g| g.len() > 1) {
            return String::new();
        }
        id
    }

    /// D-394: a Kotlin call that a nested type makes or that names one: a bare name is a member of
    /// the type around the caller, else of the next one out, a base's before that, else what the
    /// file imports by that name; a receiver is a type found the same way. `Some("")`, no edge, when
    /// what Kotlin finds is not known or outside the corpus. `None` leaves the call to its name.
    fn kt_call(
        &self,
        r: &Result,
        c: &CallText,
        args: Option<&KtCall>,
        imported: &ImportedSet<'_>,
    ) -> Option<String> {
        let (caller, recv, name) = (c.caller_id.as_str(), c.recv.as_str(), c.callee.as_str());
        if self.nested.is_empty() || !is_kotlin(&r.file) {
            return None;
        }
        let sets = [self.nested, self.stubs];
        let on = |k: &str, n: &str, sup, fits: &dyn Fn(&str) -> bool| {
            let (supers, open) = (self.kt_supers, self.kt_open);
            self_target_where(k, n, sup, self.methods, supers, open, sets, fits)
        };
        let nested = self.nested.contains(caller);
        let is_type = |id: &str| self.rs_not_fn.contains(id);
        if matches!(recv, "this" | "super") {
            // An initializer's caller is the type itself.
            return (nested && is_type(caller))
                .then(|| on(caller, name, recv == "super", &|_| true));
        }
        let declared = |k: &str, n: &str| {
            let (methods, supers) = (self.typed_methods, self.kt_supers);
            self_target(k, n, false, methods, supers, self.kt_open, sets)
        };
        if recv.is_empty() {
            // Only an `inner class` sees the instance of the type around it, and a companion `fun`
            // none; the rest sees the types, the companion and an `object`.
            let is_static = |id: &str| self.kt_static.contains(id);
            let mut reach = !is_static(caller);
            // D-564: an anonymous object, which a function owns. Its base outside the corpus does
            // not hide the type around it, as in Java (D-242).
            let anon = |k: &str| {
                let o = text(self.owner, k);
                is_type(k) && self.kt_inner.contains(k) && !o.is_empty() && !is_type(o)
            };
            for k in kt_scopes(caller, self.owner) {
                let all = reach || is_static(k);
                let seen = std::cell::Cell::new(false);
                let tgt = on(k, name, false, &|id| {
                    let ok = (all || is_type(id) || is_static(id)) && self.kt_fits(id, args);
                    seen.set(seen.get() || ok);
                    ok
                });
                // Seen and not found: a tie of two bases.
                if !tgt.is_empty() || seen.get() {
                    return (nested || self.nested.contains(tgt.as_str())).then_some(tgt);
                }
                if !anon(k) && open_jvm_chain(k, self.kt_supers, self.kt_open).is_some() {
                    break;
                }
                reach &= if is_type(k) {
                    self.kt_inner.contains(k)
                } else {
                    !is_static(k)
                };
            }
            return kt_import(name, r, self.fqn, false, declared)
                .filter(|id| nested || self.nested.contains(id.as_str()));
        }
        let member = |k: &str, n: &str| on(k, n, false, &|_| true);
        // A type nested in a Java type has no def.
        let or_java = |id: String, k: &str, n: &str| {
            if !id.is_empty() || self.java_types.is_empty() {
                return id;
            }
            let (java, supers) = (self.java_types, self.kt_supers);
            self_target(k, n, false, java, supers, self.kt_open, sets)
        };
        let declared = |k: &str, n: &str| or_java(declared(k, n), k, n);
        let types = |k: &str, n: &str| or_java(member(k, n), k, n);
        let top = |n: &str| kt_top_type(n, r, self.fqn, self.id_file, declared);
        let ty = kt_path(recv, caller, self.owner, types, top);
        let mut tgt = member(&ty, name);
        let q = recv_tail(recv);
        // Only a nested caller's call through a nested Java type is decided here.
        let in_java = || contains(ids2(self.java_types, text(self.owner, &ty), q), &ty);
        let known = self.nested.contains(ty.as_str()) && is_type(&ty) || nested && in_java();
        let by_name = |ok: &dyn Fn(&str) -> bool| {
            let here = keep(ids2(self.local, &r.file, name), ok);
            if let [one] = &here[..] {
                return one.to_string();
            }
            let all = keep(ids(self.global, name), ok);
            disambiguate(&all, &r.file, self.id_file, imported)
        };
        if tgt.is_empty() && known {
            // An extension function (`fun Box.Item.f()`) records no receiver: by the path token.
            tgt = by_name(&|id| {
                (text(self.owner, id).is_empty() || self.kt_ext.contains(id))
                    && !is_type(id)
                    && is_kotlin(text(self.id_file, id))
                    && qual_has(self.quals, id, q)
            });
        }
        // The path of a type, or an imported one, that is not in the corpus.
        let outside = nested
            && ty.is_empty()
            && recv.split('.').all(kt_upper)
            && (recv.contains('.')
                || kt_import(recv, r, self.fqn, true, declared).is_some_and(|id| id.is_empty()));
        // A wildcard import tells no name: a method whose types are all those of the path.
        let root = recv.split('.').next().unwrap_or_default();
        if outside
            && recv.contains('.')
            && kt_path(root, caller, self.owner, types, top).is_empty()
            && kt_import(root, r, self.fqn, true, declared).is_none()
        {
            let own = |id: &str, s| self.quals.get(id).is_some_and(|q| q.has_own(s));
            tgt = by_name(&|id| recv.split('.').all(|s| own(id, s)));
        }
        // `Box.Item()` names a nested type of a top-level one.
        (known || outside || self.nested.contains(tgt.as_str())).then_some(tgt)
    }

    /// D-236: the class of the fixture `name` that `caller`, a test or fixture of `r`, is given,
    /// or "". The nearest wins: the caller's class and its bases, its module, then `conftest.py`
    /// from its directory up. A fixture is not its own parameter.
    fn py_fixture(&self, r: &Result, caller: &str, name: &str) -> String {
        let at =
            |scope: &str| (self.py_fixtures.get(&k2(scope, name))).filter(|(id, _)| *id != caller);
        // The class and its bases, nearest first.
        let bases = |class| {
            let mut all: Vec<&str> = vec![class];
            let mut seen: HashSet<&str> = HashSet::from_iter([class]);
            let mut i = 0;
            while i < all.len() && all.len() < MAX_TRIED {
                for p in ids(self.supers, all[i]).iter().take(MAX_TRIED) {
                    if seen.insert(p) {
                        all.push(p);
                    }
                }
                i += 1;
            }
            all
        };
        let classes: Vec<&str> = bases(text(self.owner, caller));
        let mut hits = (classes.iter()).filter_map(|&c| Some((c, &at(c)?.1)));
        if let Some((near, class)) = hits.next() {
            // Another class is safe only in a base of `near`, which comes first whatever the
            // resolution order is.
            let over = bases(near);
            return if hits.all(|(c, other)| other == class || over.contains(&c)) {
                class.clone()
            } else {
                String::new()
            };
        }
        let mut file = r.file.clone();
        let mut dir = path::dir(&r.file);
        loop {
            if let Some((_, class)) = at(&file) {
                return class.clone();
            }
            // An imported fixture, by name, by star or by the def of its `name=`, is not
            // followed: it hides the farther ones.
            let stars = self.py.star_files(&file);
            if stars
                .iter()
                .any(|f| self.py_fixtures.contains_key(&k2(f, name)))
                || self.py_passed(&file).contains(name)
                || self.py.reexports.contains_key(&k2(&file, name))
            {
                return String::new();
            }
            let conftest = |d: &str| match d {
                "." => "conftest.py".to_string(),
                d => format!("{d}/conftest.py"),
            };
            if file == conftest(&dir) {
                let up = path::dir(&dir);
                if up == dir {
                    return String::new();
                }
                dir = up;
            }
            file = conftest(&dir);
        }
    }

    /// The `name=` fixtures that the Python file `file` imports by their def: read once, as each
    /// test asks.
    fn py_passed(&self, file: &str) -> Arc<HashSet<&'a str>> {
        let read = || {
            let imps = self.py.imps.get(file).into_iter().copied().flatten();
            let mut all = HashSet::default();
            for im in imps.filter(|im| im.from_import && !im.names.is_empty()) {
                let Some(f) = self.py.module(file, &im.spec) else {
                    continue;
                };
                let of = |n| self.py_fixtures.get(&k2(&f, &format!("\t{n}")));
                all.extend((im.names.iter().filter_map(of)).map(|(_, name)| name.as_str()));
            }
            Arc::new(all)
        };
        let mut known = (self.py_passed.lock()).unwrap_or_else(PoisonError::into_inner);
        (known.entry(file.to_string()).or_insert_with(read)).clone()
    }

    /// D-261: the method `callee` of the Go variable `name` that a call in r names: of the type
    /// `typ`, or of the package variable's when that is empty; else "".
    fn go_var_method(
        &self,
        r: &Result,
        name: &str,
        typ: &str,
        callee: &str,
        seen: &mut HashMap<String, String>,
    ) -> String {
        let (mut dir, mut pkg) = (path::dir(&r.file), r.go_pkg.clone());
        let mut typ = if typ.is_empty() {
            text(self.go_vars, &format!("{dir}\0{pkg}\0{name}"))
        } else {
            typ
        };
        // #867: the first result of a function, in terms of the package of that function.
        if let Some(f) = typ.strip_prefix(GO_CALLED) {
            let (pkgs, f) = match f.rsplit_once('.') {
                Some((p, f)) => (
                    ids(self.go_pkgs, p)
                        .iter()
                        .map(|file| (path::dir(file), text(self.go_pkg_of, file).to_string()))
                        .collect(),
                    f,
                ),
                None => (BTreeSet::from([(dir, pkg)]), f),
            };
            let mut found = pkgs.into_iter().filter_map(|(d, p)| {
                let t = text(self.go_vars, &format!("{d}\0{p}\0{f}{GO_CALLED}"));
                (!t.is_empty()).then_some((t, d, p))
            });
            let (Some(hit), None) = (found.next(), found.next()) else {
                return String::new();
            };
            (typ, dir, pkg) = hit;
        }
        self.go_method(typ, GoScope::Dir(dir, pkg), callee, seen)
    }

    /// The package at the import path p.
    fn go_path(&self, p: &str) -> GoScope {
        GoScope::Path(ids(self.go_pkgs, p).iter().map(|f| path::dir(f)).collect())
    }

    /// The type `typ`, bare or after an import path, as code of `scope` writes it: its name and
    /// where it is declared.
    fn go_named<'t>(&self, typ: &'t str, scope: GoScope) -> (&'t str, GoScope) {
        match typ.rsplit_once('.') {
            Some((p, t)) => (t, self.go_path(p)),
            None => (typ, scope),
        }
    }

    /// #867: the keys that the type `typ` of the scope can have in `methods` and `go_types`.
    fn go_keys(&self, typ: &str, scope: &GoScope) -> BTreeSet<String> {
        let dirs = match scope {
            _ if typ.is_empty() => Vec::new(),
            GoScope::None => Vec::new(),
            GoScope::Dir(d, pkg) => {
                let of = |p| self.go_clauses.contains(&format!("{d}\0{p}"));
                let external = pkg.strip_suffix("_test").is_some_and(of);
                vec![if external {
                    format!("{d}\x02")
                } else {
                    d.clone()
                }]
            }
            GoScope::Path(ds) => ds.clone(),
        };
        dirs.iter().map(|d| format!("{d}\0{typ}")).collect()
    }

    /// The method `callee` that a value of the type `typ` of the scope has: the one the type
    /// declares or (#867, upstream #6031) the one that the shallowest embedded types declare, by
    /// Go's selector rule; else "". A field of the name hides it, as does a type of the corpus that
    /// is not known nearer than it. `seen` has the answers so far: many calls name one method.
    fn go_method(
        &self,
        typ: &str,
        scope: GoScope,
        callee: &str,
        seen: &mut HashMap<String, String>,
    ) -> String {
        let key = format!("{callee}\0{typ}\0{}", scope.key());
        (seen.entry(key))
            .or_insert_with(|| self.go_promoted(typ, scope, callee))
            .clone()
    }

    /// See [`Self::go_method`].
    fn go_promoted(&self, typ: &str, scope: GoScope, callee: &str) -> String {
        let (typ, scope) = self.go_named(typ, scope);
        let mut tried = 0;
        let mut level = vec![(typ, scope)];
        let mut seen: HashSet<String> = HashSet::default();
        while !level.is_empty() {
            let (mut hits, mut hidden, mut unknown) = (Vec::<&Text>::new(), false, false);
            let mut next: Vec<(&str, GoScope)> = Vec::new();
            let mut count: HashMap<String, u8> = HashMap::default();
            for (typ, scope) in &level {
                let keys = self.go_keys(typ, scope);
                let own = keys.iter().flat_map(|k| {
                    let late = ids(self.go_generics, callee).iter();
                    let late = late.filter(move |id| text(self.owner, id) == k);
                    ids2(self.methods, k, callee).iter().chain(late)
                });
                let n = hits.len();
                hits.extend(own.filter(|id| scope.has(text(self.id_file, id), self.go_pkg_of)));
                if hits.len() > n {
                    continue;
                }
                let mut known = (keys.iter()).filter_map(|k| Some((k, self.go_types.get(k)?)));
                let (Some((key, ty)), None) = (known.next(), known.next()) else {
                    unknown = true;
                    continue;
                };
                unknown |= ty.twice;
                hidden |= ["", "+"]
                    .iter()
                    .any(|mark| (self.go_fields).contains_key(&format!("{key}\0{mark}{callee}")));
                tried += ty.embeds.len();
                if tried > MAX_TRIED {
                    continue;
                }
                for t in &ty.embeds {
                    let at = GoScope::Dir(path::dir(ty.file), ty.pkg.to_string());
                    let (t, at) = self.go_named(t, at);
                    let k = format!("{t}\0{}", at.key());
                    // Twice at one depth is as ambiguous as any more.
                    let n = count.entry(k.clone()).or_default();
                    if *n < 2 && !seen.contains(&k) {
                        *n += 1;
                        next.push((t, at));
                    }
                }
            }
            if let ([hit], false) = (&hits[..], hidden) {
                return hit.to_string();
            }
            if !hits.is_empty() || hidden || unknown || tried > MAX_TRIED {
                break;
            }
            seen.extend(count.into_keys());
            level = next;
        }
        String::new()
    }

    /// The type key of what the Rust function that `made` names returns, after its [`RS_MADE`],
    /// and the file that writes it; `None` when there is not exactly one such function. Each
    /// method after an [`RS_THEN`] is then followed through its one declared return type (#1019).
    fn rs_made(
        &self,
        from: &str,
        made: &str,
        near: &[Rc<RsUses<'_>>],
        corpus: &Corpus,
    ) -> Option<(&str, &str)> {
        let mut hops = made.split(RS_THEN);
        let (name, of) = hops.next()?.split_once(RS_MADE)?;
        let returned = |id: &str| {
            let ty = self.returns.get(id).filter(|t| !t.is_empty())?;
            Some((*ty, text(self.id_file, id)))
        };
        // The one class that the key `ty`, written in `file`, names.
        let class = |file: &str, ty: &str| {
            let (hint, ty) = ty.split_once('\x01').unwrap_or(("", ty));
            let cls = if hint.is_empty() {
                ids2(self.local, file, ty).to_vec()
            } else {
                let found = self.rs_crates.find_type(file, hint, ty, corpus)?;
                let at = found.iter().filter(|_| found.len() == 1);
                at.flat_map(|(f, name)| ids2(self.local, f, name))
                    .filter(|id| !self.nested.contains(*id))
                    .copied()
                    .collect()
            };
            let [cls] = cls[..] else { return None };
            Some(cls)
        };
        // The one method `name` of that class.
        let method = |file: &str, ty: &str, name: &str| {
            let cls = class(file, ty)?;
            let [id] = ids2(self.typed_methods, &cls, name) else {
                return None;
            };
            Some(*id)
        };
        // What the method `hop` of the type `ty`, written in `file`, returns.
        let step = |file: &str, ty: &str, hop: &str| {
            // A wrapper, a generic or an unknown type has methods of its own: no edge.
            let by_mut = ty.starts_with('\x08');
            let ty = ty.trim_start_matches('\x08');
            if ty.starts_with(['\x02', '\x07']) {
                return None;
            }
            let id = method(file, ty, hop)?;
            let picked = self.rs_crates.method_of(&id, from, by_mut, near, corpus);
            let ret = picked.then(|| returned(&id)).flatten();
            ret.filter(|(ty, _)| !ty.starts_with(RS_GENERIC))
        };
        let (mut ty, mut file) = if name.is_empty() {
            // `self` or a struct literal: the type is written here, and a method follows.
            step(from, of, hops.next()?)?
        } else if let Some(path) = of.strip_prefix(RS_FREE) {
            let files = match path {
                "" => vec![from.to_string()],
                _ => rs_module_files(from, path, corpus),
            };
            let all = files.iter().flat_map(|f| ids2(self.local, f, name));
            let fns: Vec<Text> = all
                .filter(|id| text(self.owner, id).is_empty())
                .copied()
                .collect();
            let [id] = fns[..] else { return None };
            returned(&id)?
        } else {
            returned(&method(from, of, name)?)?
        };
        for hop in hops {
            // A factory that returns its type parameter is followed by no method.
            if ty.starts_with(RS_GENERIC) {
                return None;
            }
            (ty, file) = step(file, ty, hop)?;
        }
        // Alone, it binds to the bound, as a typed receiver of D-301.
        let ty = ty.trim_start_matches(RS_GENERIC);
        Some((ty, file))
    }

    fn jm(&self) -> std::sync::MutexGuard<'_, JsMods<'j>> {
        self.jm.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Go `bind`: the call edges of a run of files, in parts of at most [`IMP_PART`].
    fn bind(&self, results: &[Cow<'_, Result>]) -> Vec<Vec<Edge>> {
        fn add(edges: &mut Vec<Vec<Edge>>, e: Edge) {
            match edges.last() {
                None => edges.push(Vec::new()),
                Some(p) if p.len() == IMP_PART => edges.push(Vec::with_capacity(IMP_PART)),
                Some(_) => {}
            }
            if let Some(p) = edges.last_mut() {
                p.push(e);
            }
        }
        let (owner, id_file) = (self.owner, self.id_file);
        let corpus = self.py.corpus;
        let mut edges: Vec<Vec<Edge>> = Vec::new();
        let imported = ImportedSet::new(self.imp_targets);
        let mut py_mod: HashMap<Key2, String> = HashMap::default();
        let mut kept: HashMap<String, Vec<Text>> = HashMap::default(); // callee\0qualifier
        let mut bare_js: HashMap<String, Vec<Text>> = HashMap::default();
        let mut bare_php: HashMap<String, Vec<Text>> = HashMap::default();
        let mut bare_go: HashMap<String, Vec<Text>> = HashMap::default();
        let mut bare_rs: HashMap<String, RsNamed<'a>> = HashMap::default();
        let mut bare_cpp: HashMap<String, Option<Vec<Text>>> = HashMap::default();
        let mut csm = CsMemo::default();
        let mut go_seen: HashMap<String, String> = HashMap::default();
        // R binds its calls through `source` alone: [`super::r::sourced_calls`].
        for r in results.iter().filter(|r| !r.r_lang) {
            let rf = file_of(&r.file);
            let java = has_ext(&r.file, ".java");
            let named: OnceCell<HashSet<String>> = OnceCell::new();
            let js_bound: OnceCell<HashMap<String, String>> = OnceCell::new();
            // The crate roots that lead to the file; the same for each call in it (#371).
            let rs_roots: OnceCell<HashSet<String>> = OnceCell::new();
            // graphify-rs-0gc.41: `import m from './obj'; m.foo()` with `export default { foo() {} }`.
            let default_objs: OnceCell<HashMap<String, HashMap<String, String>>> = OnceCell::new();
            // graphify-rs-0gc.2: `ns.f()` through `import * as ns` or `const ns = require('./m')`.
            let modules: OnceCell<HashMap<String, String>> = OnceCell::new();
            let ws_modules: OnceCell<HashMap<String, String>> = OnceCell::new();
            let js_bound = || js_bound.get_or_init(|| self.jm().bound(r));
            let js_outside: OnceCell<HashSet<String>> = OnceCell::new();
            let sh_scopes: OnceCell<[ShReach<'_>; 3]> = OnceCell::new();
            // D-1230: see `FileNames`.
            let file_names: OnceCell<FileNames<'_>> = OnceCell::new();
            let sym_imp = |id: &str| {
                named
                    .get_or_init(|| js_bound().values().cloned().collect())
                    .contains(id)
            };
            // By callee: the candidates of the file, their index and, for Rust, those of a bare
            // call and the free functions among them. By the key of `kept`, those a receiver
            // leaves. n calls beside n namesakes would else look at n² of them.
            let mut here_sakes: HashMap<String, Namesakes<'a>> = HashMap::default();
            let mut here_kept: HashMap<String, Vec<Text>> = HashMap::default();
            let mut here_rs: HashMap<String, (RsNamed<'a>, Vec<Text>)> = HashMap::default();
            // The candidates of a name that the Java file imports.
            let mut bare_java: HashMap<String, Option<Vec<Text>>> = HashMap::default();
            // Rust: a module path and its callee to what it can name, apart for a caller whose id two
            // functions share; a list of candidates to the nearest of them.
            let mut rs_paths: HashMap<(bool, Key2), Vec<Text>> = HashMap::default();
            let mut nearest: HashMap<(*const Text, usize), String> = HashMap::default();
            // Rust: what each factory that a receiver names returns ([`Binder::rs_made`]).
            let mut rs_mades: HashMap<String, Option<(&str, &str)>> = HashMap::default();
            let all_modules = || ws_modules.get_or_init(|| self.jm().modules(r, true));
            // #863: the class that `C` or `ns.C` is in a JS/TS file: its own, else the one an
            // import binds. "" is a name an import takes from outside the corpus.
            let js_class = |name: &str| -> Option<String> {
                if let Some((ns, name)) = name.split_once('.') {
                    let file = all_modules().get(ns);
                    return Some(file.map_or(String::new(), |f| self.jm().def(f, name, true)));
                }
                if let [id] = ids2(self.local, &r.file, name) {
                    return Some(id.to_string());
                }
                if let Some(id) = js_bound().get(name) {
                    return Some(id.clone());
                }
                js_outside
                    .get_or_init(|| self.jm().outside(r))
                    .contains(name)
                    .then(String::new)
            };
            let ws_names = self.ws_names.get(&r.file);
            let jargc = if self.jovl.is_empty() && self.arities.is_empty() {
                HashMap::default()
            } else {
                java_argc(r)
            };
            let jvm_local = jvm_local_calls(r);
            let kt_calls = if is_kotlin(&r.file) {
                kt_file_calls(r)
            } else {
                HashMap::default()
            };
            let typed_recv: HashMap<usize, (&str, bool)> = r
                .go_typed
                .iter()
                .filter_map(|t| {
                    let (i, q) = t.split_once(' ')?;
                    let sure = q.strip_suffix(crate::extract::golang::GO_UNSURE);
                    Some((i.parse().ok()?, (sure.unwrap_or(q), sure.is_none())))
                })
                .collect();
            // D-261: after the other edges, so that one the file had keeps its line.
            let mut late: Vec<Edge> = Vec::new();
            // #867: the calls of a Go or Python file with a method value: a call of a method comes before its
            // value (upstream `test_a_direct_call_takes_priority_over_a_method_value`).
            let has_values = matches!(lang_ext(&r.file), ".go" | ".py")
                && r.call_text.iter().any(|t| t.starts_with(INDIRECT_RECV));
            let mut called: HashSet<(Text, Text)> = HashSet::default();
            // The pairs of the calls of a Kotlin file.
            let mut kt_called: HashSet<Key2> = HashSet::default();
            let var_recv: HashMap<usize, &str> = r
                .go_recvs
                .iter()
                .filter_map(|t| {
                    let (i, t) = t.split_once(' ')?;
                    Some((i.parse().ok()?, t))
                })
                .collect();
            let shadowed: HashSet<usize> = r
                .go_shadowed
                .iter()
                .filter_map(|i| i.parse().ok())
                .collect();
            // #916: the `use`s around a Rust call, each scope read once.
            let mut rs_near: HashMap<usize, Rc<RsUses>> = HashMap::default();
            for (i, n) in r.calls.iter().enumerate() {
                let mut c = r.call(n);
                // D-152: a function passed or listed as a value.
                let macro_arg = c.recv.starts_with(RS_MACRO_ARG_RECV);
                if macro_arg {
                    c.recv.drain(..RS_MACRO_ARG_RECV.len());
                }
                let ind = c.recv.starts_with(INDIRECT_RECV);
                if ind {
                    c.recv.drain(..INDIRECT_RECV.len());
                }
                let stored = ind && c.recv.starts_with(GO_STORED_RECV);
                if stored {
                    c.recv.remove(0);
                }
                // D-137: an attribute read of a Python property.
                let prop = c.recv.starts_with(PY_PROP_RECV);
                if prop {
                    c.recv.drain(..PY_PROP_RECV.len());
                }
                // D-235: a local with no type.
                let mut local_recv = c.recv.starts_with(PY_LOCAL_RECV);
                if local_recv {
                    c.recv.drain(..PY_LOCAL_RECV.len());
                }
                // #1020: only an import of a module of the corpus is ordered against the rest.
                let mut ordered = String::new();
                if let Some(rest) = c.recv.strip_prefix(PY_ORDER_RECV)
                    && let Some((val, recv)) = rest.get(1..).and_then(|r| r.split_once('\0'))
                {
                    let module = match val.split_once(':') {
                        Some((s, n)) => format!("{}.{n}", s.strip_suffix('.').unwrap_or(s)),
                        None => val.to_string(),
                    };
                    let inside = !resolve_py_module(&r.file, &module, corpus).is_empty();
                    if rest.starts_with('-') {
                        // `import x as M` names a module wherever `x` is.
                        if inside || !val.contains(':') && val != recv {
                            continue;
                        }
                    } else if inside {
                        ordered = format!("{val}:");
                    }
                    c.recv = recv.to_string();
                }
                // D-236: a parameter a fixture may fill. #861: or a fresh instance.
                let mut fixture = String::new();
                let made = c.recv.starts_with(PY_CTOR_RECV);
                if made || c.recv.starts_with(PY_FIXTURE_RECV) {
                    c.recv.drain(..PY_FIXTURE_RECV.len());
                    local_recv = true;
                    let class = if made {
                        let class = self.py.class_of(r, &c.recv);
                        // Its module may bind the name to something else.
                        if self.py_rebound.contains(class.as_str()) {
                            continue;
                        }
                        class
                    } else {
                        self.py_fixture(r, &c.caller_id, &c.recv)
                    };
                    fixture = self_target(
                        &class,
                        &c.callee,
                        false,
                        self.typed_methods,
                        self.supers,
                        self.open_super,
                        [self.nested, self.stubs],
                    );
                    // D-364: a parameter is no module or class of its name.
                    if fixture.is_empty() {
                        continue;
                    }
                }
                // D-235: a receiver typed by a class nested in the caller's.
                let scoped = c.recv.strip_prefix(PY_NESTED_RECV).map(str::to_string);
                // D-102: a C# member call's receiver code carries its argument count after \u{1}.
                let argc = c
                    .recv
                    .rsplit_once('\u{1}')
                    .and_then(|(_, n)| n.parse().ok());
                if argc.is_some() {
                    c.recv.truncate(c.recv.rfind('\u{1}').unwrap_or(0));
                }
                // #493: a receiver typed by a nested class its owner names (`Left::Builder`).
                let mut cpp_nested = None;
                if let Some(t) = self.cpp.recv(&c.caller_id, &c.recv, &c.callee, c.loc) {
                    cpp_nested = self.cpp.nested_method(&t, &c.callee);
                    c.recv = t;
                }
                if !self.resolved.is_empty()
                    && self
                        .resolved
                        .contains(&(c.caller_id.clone(), c.callee.clone(), c.loc))
                {
                    continue;
                }
                // D-1121: a Zig value of an imported type binds in the imported file only.
                if let Some(rest) = c.recv.strip_prefix(super::zig::ZIG_IMPORTED_RECV) {
                    let (spec, ty) = rest
                        .split_once(super::zig::ZIG_IMPORTED_RECV)
                        .unwrap_or_default();
                    let file = path::join(&[&path::dir(&r.file), spec]);
                    let want = if ty.is_empty() {
                        make_id(&[&file, &c.callee])
                    } else {
                        make_id(&[&file, ty, &c.callee])
                    };
                    // A nested type (`x.A.Writer`, or one that holds the plain id of `x.Writer`)
                    // is not told apart from its namesakes by id: no edge.
                    let found = ids2(self.local, &file, &c.callee);
                    if !ty.contains('.')
                        && !self.private.contains(want.as_str())
                        && let Some(&tgt) = found.iter().find(|id| id.as_str() == want)
                    {
                        add(
                            &mut edges,
                            Edge {
                                source: (&c.caller_id).into(),
                                target: tgt,
                                relation: Relation::CALLS,
                                confidence: Confidence::INFERRED,
                                source_file: rf,
                                source_location: c.loc,
                                context: "call",
                                ..Edge::default()
                            },
                        );
                    }
                    continue;
                }
                // `h.q.Get()` in a method of Handler: the receiver is the type of its field q,
                // else (as before) just the field's name.
                let mut scope = GoScope::None;
                if let Some(rest) = c.recv.strip_prefix(crate::extract::golang::GO_FIELD_RECV) {
                    let (field, orig) = rest
                        .split_once(crate::extract::golang::GO_FIELD_RECV)
                        .unwrap_or((rest, rest));
                    let own = text(owner, &c.caller_id);
                    let ty = self
                        .go_fields
                        .get(&format!("{own}\0{field}"))
                        .filter(|t| !t.is_empty());
                    let recv = match ty {
                        // `importpath.T`: a type declared at that path
                        Some(t) if t.contains('.') => {
                            let (p, t) = t.rsplit_once('.').unwrap_or_default();
                            // The package of the path is found through go.mod, as an import
                            // is; a path of no corpus package (the standard library, a
                            // dependency) holds no type.
                            let mut dirs: Vec<String> = Vec::new();
                            for f in ids(self.go_pkgs, p) {
                                let d = path::dir(f);
                                if !dirs.contains(&d) {
                                    dirs.push(d);
                                }
                            }
                            scope = GoScope::Path(dirs);
                            t.to_string()
                        }
                        // `T`: a type of the package of the struct
                        Some(t) => {
                            scope = GoScope::Dir(
                                own.split('\0')
                                    .next()
                                    .unwrap_or("")
                                    .trim_end_matches('\x02')
                                    .to_string(),
                                // a method is in the package of its struct
                                self.go_pkg_of.get(&r.file).cloned().unwrap_or_default(),
                            );
                            t.clone()
                        }
                        None => orig.to_string(),
                    };
                    c.recv = recv;
                }
                // D-1231: `ruby_const_calls` binds a typed Ruby receiver, by its class only.
                if c.recv.starts_with(RB_NEW_RECV) || c.recv == RB_CLASS_RECV {
                    continue;
                }
                // resolve_java_chains binds these.
                if java && c.recv.starts_with('#') {
                    continue;
                }
                let mut tgt = String::new();
                let mut conf = Confidence::INFERRED;
                // `this.field.m()` with a declared field type: bind to that type's `m` below.
                let mut typed = String::new();
                let returned = c.recv.starts_with(TS_RETURNED_RECV);
                // #925: the modules a variable takes its value from.
                let mut given = None;
                if returned || c.recv.starts_with(JS_GIVEN_RECV) {
                    given = c.recv.split_once(":\0").map(|(_, s)| s.to_string());
                    c.recv.clear();
                }
                // #569: the receiver is a function's own `require`.
                let mut required = None;
                if let Some(rest) = c.recv.strip_prefix(JS_REQUIRE_RECV)
                    && let Some((spec, orig)) = rest.split_once('\0')
                {
                    required = Some(spec.to_string());
                    c.recv = orig.to_string();
                }
                let destructured = c.recv.starts_with(TS_DESTRUCTURED_RECV);
                if let Some(rest) = c
                    .recv
                    .strip_prefix(TS_TYPED_RECV)
                    .or_else(|| c.recv.strip_prefix(TS_DESTRUCTURED_RECV))
                    && let Some((t, orig)) = rest.split_once('\0')
                {
                    typed = t.to_string();
                    c.recv = orig.to_string();
                }
                // #491: `this.field.m()` with a field typed by a base class: the type is judged
                // from the file that declares the field, as upstream.
                let mut typed_file = r.file.as_str();
                if let Some(rest) = c.recv.strip_prefix(TS_BASE_RECV)
                    && let Some((key, orig)) = rest.split_once('\0')
                {
                    if let Some((k, f)) = key.split_at_checked(1)
                        && let Some((t, cls)) = ts_base_field(
                            self.ts_fields,
                            self.supers,
                            text(owner, &c.caller_id),
                            k,
                            f,
                        )
                    {
                        typed = t.to_string();
                        typed_file = text(id_file, cls);
                    }
                    c.recv = orig.to_string();
                }
                // D-373 (#321): `const s = makeSvc(); s.run()`: the receiver is what `makeSvc`
                // returns, when this file declares or imports that function.
                if let Some(rest) = c.recv.strip_prefix(JS_FACTORY_RECV)
                    && let Some((f, orig)) = rest.split_once('\0')
                {
                    let mut fs = keep(ids2(self.local, &r.file, f), |id| {
                        text(owner, id).is_empty()
                    });
                    if let Some((class, m)) = f.split_once('.') {
                        // #863: `const s = Svc.create()`.
                        let class = ws_names
                            .and_then(|m| m.get(class))
                            .map(|(id, _)| id.clone())
                            .or_else(|| js_class(class))
                            .unwrap_or_default();
                        let id = self_target(
                            &class,
                            m,
                            false,
                            self.typed_methods,
                            self.supers,
                            self.open_super,
                            [self.nested, self.stubs],
                        );
                        fs = vec![id.into()];
                    } else if fs.is_empty() {
                        fs = keep(ids(self.global, f), sym_imp);
                    }
                    if let [id] = fs.as_slice()
                        && let Some(&t) = self.returns.get(id.as_str())
                    {
                        typed = t.to_string();
                        typed_file = text(id_file, id);
                    }
                    c.recv = orig.to_string();
                }
                // `module::f()`: the callee is a free function.
                let rs_macro = c.recv == RS_MACRO_RECV;
                let shadowed_name = rs_macro || c.recv == RS_SHADOWED_RECV;
                let local_var = shadowed_name || c.recv == RS_LOCAL_RECV;
                if local_var {
                    c.recv.clear();
                }
                // A bare call of a name that a `use` binds: the files of the module it names.
                let used_path = c.recv.starts_with(RS_USED_RECV);
                let mut used_files: Vec<String> = Vec::new();
                if used_path {
                    used_files = rs_module_files(&r.file, &c.recv[RS_USED_RECV.len()..], corpus);
                    c.recv.clear();
                }
                let module_path = c.recv.starts_with(RS_MODULE_RECV);
                if c.recv.starts_with(RS_MODULE_RECV) {
                    c.recv.drain(..RS_MODULE_RECV.len());
                }
                // Rust `self.field.m()` and `x.m()` carry their type the same way
                // ([`RS_TYPED_RECV`] is the TypeScript prefix), then each `use` around the call.
                let mut rs_typed = !typed.is_empty() && langfamily::of(&r.file) == "rust";
                let near = match typed.find('\x05') {
                    Some(at) if rs_typed => typed.split_off(at),
                    _ => String::new(),
                };
                // The `use`s around the call, as written: what a chain binds to depends on them.
                let near_key = near;
                let near: Vec<Rc<RsUses>> = (near_key.split('\x05'))
                    .filter_map(|n| n.parse::<usize>().ok())
                    .map(|n| {
                        let uses = || Rc::new(rs_uses(r.call_text.get(n).map_or("", |t| t)));
                        rs_near.entry(n).or_insert_with(uses).clone()
                    })
                    .collect();
                // Rust: `Foo::new().m()`: the receiver is what `Foo::new` returns.
                let mut made_here = false;
                if rs_typed && let Some(rest) = typed.strip_prefix(RS_MADE) {
                    let new = || self.rs_made(&r.file, rest, &near, corpus);
                    let key = format!("{rest}{near_key}");
                    let made = *rs_mades.entry(key).or_insert_with(new);
                    rs_typed = made.is_some();
                    let (ty, file) = made.unwrap_or(("", &r.file));
                    typed = ty.to_string();
                    typed_file = file;
                    made_here = rs_typed && file == r.file;
                }
                // Rust: `\x08` marks a receiver written `&mut T`.
                let by_mut = rs_typed && typed.starts_with('\x08');
                if by_mut {
                    typed.remove(0);
                }
                let is_new = c.recv == JS_NEW_RECV;
                if is_new {
                    c.recv.clear();
                }
                // D-240: what only a workspace import binds the callee to; an `import type`
                // binds no value a call can name.
                let ws_call = ws_names
                    .and_then(|m| m.get(&c.callee))
                    .filter(|(_, type_only)| !type_only)
                    .map(|(id, _)| id.as_str());
                let sym_bound = |id: &str| ws_call == Some(id) || sym_imp(id);
                // The package qualifier of a receiver the Go walk typed.
                let go_typed = typed_recv.get(&i).map(|t| t.0);
                let (sup, mut is_self) = match self_recv(&c.recv) {
                    Some(s) => (s, true),
                    None => (false, false),
                };
                // `self::f()` names a free function, never the method `f` of the impl.
                if module_path {
                    is_self = false;
                }
                let lr = lang_recv(&c.recv);
                if !lr.is_empty() && lang_ext(&r.file) != lr {
                    is_self = false;
                }
                // A Python import names the module of the receiver, or the module and name of
                // a bare callee.
                let cm = match ordered.as_str() {
                    "" => r.call_mods.get(i).map_or("", String::as_str),
                    m => m,
                };
                if !cm.is_empty() {
                    let trimmed = cm.strip_suffix(':').unwrap_or(cm);
                    let (spec, name, from) = match trimmed.split_once(':') {
                        Some((s, n)) => (s, n, true),
                        None => (trimmed, "", false),
                    };
                    if c.recv.is_empty() && from {
                        tgt = self.py.symbol(&r.file, spec, name, &mut py_mod);
                    } else if c.recv.is_empty() {
                    } else if !from {
                        tgt = self.py.symbol_at_run(&r.file, spec, &c.callee, &mut py_mod);
                        // D-101 (#5253): `import b [as h]` of a module off the import path (a
                        // `sys.path.insert` directory) binds `h.f()` to the one `f` of the one
                        // `b.py`, as the receiver `b` did by its stem. A stdlib name never does.
                        // ponytail: any unique stem, not only one a sys.path call names.
                        if tgt.is_empty()
                            && !spec.contains('.')
                            && !PY_STDLIB.contains(&spec)
                            && resolve_py_module(&r.file, spec, corpus).is_empty()
                        {
                            tgt = unique(ids(self.global, &c.callee), |id| {
                                let f = text(id_file, id);
                                text(owner, id).is_empty()
                                    && lang_ext(f) == ".py"
                                    && (stem_name(f) == spec
                                        || stem_name(f) == "__init__"
                                            && path::base(&path::dir(f)) == spec)
                            });
                        }
                        // D-364: so does `import a.b` of the one `a/b.py` off the import path (a
                        // `src/` root).
                        if tgt.is_empty()
                            && spec.contains('.')
                            && resolve_py_module(&r.file, spec, corpus).is_empty()
                            && let Some(f) = py_module_off_path(spec, corpus)
                        {
                            let mut at = HashMap::from_iter([(k2(&r.file, spec), f)]);
                            tgt = self.py.symbol_at_run(&r.file, spec, &c.callee, &mut at);
                        }
                    } else if let def = self.py.symbol(&r.file, spec, name, &mut py_mod)
                        && !def.is_empty()
                    {
                        // D-365 (#389): the import binds the receiver to this definition: a
                        // class answers with its own or an inherited member, anything else
                        // with nothing. Never a namesake or a submodule.
                        tgt = self_target(
                            &def,
                            &c.callee,
                            false,
                            self.methods,
                            self.supers,
                            self.open_super,
                            [self.nested, self.stubs],
                        );
                        if ind || tgt.is_empty() {
                            continue;
                        }
                    } else {
                        // The name is the submodule unless the package binds it to anything
                        // but that submodule.
                        let sub = format!("{}.{name}", spec.strip_suffix('.').unwrap_or(spec));
                        let pkg = py_mod.get(&k2(&r.file, spec)).cloned().unwrap_or_default();
                        let a = self.py.reexports.get(&k2(&pkg, name));
                        let a = a.and_then(|a| a.last());
                        if a.is_none_or(|a| {
                            let m = format!(
                                "{}.{}",
                                a.spec.strip_suffix('.').unwrap_or(&a.spec),
                                a.imported
                            );
                            resolve_py_module(&pkg, &m, corpus)
                                == resolve_py_module(&r.file, &sub, corpus)
                        }) {
                            tgt = self.py.symbol_at_run(&r.file, &sub, &c.callee, &mut py_mod);
                        }
                        // D-368: the package holds an object of that name, not the submodule.
                        // By name alone the submodule's function would win again.
                        if !tgt.is_empty() && self.py.objects.contains(&k2(&pkg, name)) {
                            continue;
                        }
                    }
                    // D-364: the receiver is the module at `spec`: a file of its name is another.
                    if tgt.is_empty()
                        && !from
                        && !ind
                        && typed.is_empty()
                        && !c.recv.is_empty()
                        && spec.rsplit('.').next() != Some(&c.recv)
                        && !self.external.contains_key(&k2(&r.file, cm))
                    {
                        continue;
                    }
                    let called = if from { name } else { c.callee.as_str() };
                    if tgt.is_empty()
                        && from == c.recv.is_empty()
                        && typed.is_empty()
                        && self.py.bound_elsewhere(&r.file, spec, called)
                    {
                        continue;
                    }
                    if !tgt.is_empty() {
                        // #679: a typed receiver is inferred, as by name.
                        conf = if ind || !typed.is_empty() {
                            Confidence::INFERRED
                        } else {
                            Confidence::EXTRACTED
                        };
                    } else if ind {
                        // D-152: a table value binds only to what the imported module defines.
                        continue;
                    } else if c.recv.is_empty()
                        && (cm.ends_with(':')
                            || from
                                && !spec.starts_with('.')
                                && resolve_py_module(&r.file, spec, corpus).is_empty())
                    {
                        // An import in the function binds the callee to nothing else. A module
                        // off the import path binds by its stem, as the name alone did. D-101
                        // (#5229): so does a from-import of a module the corpus does not hold,
                        // so an external `from sqlalchemy import text` is no call of a local
                        // `text`.
                        let stem = &spec[spec.rfind('.').map_or(0, |i| i + 1)..];
                        if from && !stem.is_empty() {
                            tgt = unique(ids(self.global, name), |id| {
                                let f = text(id_file, id);
                                // A package's `__init__.py` is the module its directory names.
                                text(owner, id).is_empty()
                                    && !self.py.corpus.cross(&r.file, f)
                                    && (stem_name(f) == stem
                                        || stem_name(f) == "__init__"
                                            && path::base(&path::dir(f)) == stem)
                                    // D-101: a dotted module names its whole path, not its last
                                    // segment (`os.path` is no `util/path.py`).
                                    && (cm.ends_with(':') || py_file_is_module(f, spec))
                            });
                        }
                        if tgt.is_empty() {
                            continue;
                        }
                    }
                }
                // D-365: an import from outside the corpus of a name the module imports from
                // elsewhere (a function's own import) is not that one.
                if tgt.is_empty()
                    && !c.recv.is_empty()
                    && let Some((spec, _)) = cm.strip_suffix(':').unwrap_or(cm).split_once(':')
                    && !spec.starts_with('.')
                    && r.import_aliases
                        .iter()
                        // A typed local's `app.models.K` and `models.K` are one class.
                        .any(|a| {
                            let last = |s: &str| s.rsplit('.').next().map(str::to_string);
                            !a.in_func
                                && a.local == c.recv
                                && a.spec != spec
                                && (typed.is_empty() || last(&a.spec) != last(spec))
                        })
                    && resolve_py_module(&r.file, spec, corpus).is_empty()
                {
                    continue;
                }
                // D-369: a class typed by an import inside a function, from a module no file of
                // the corpus is, is no class of the corpus.
                if tgt.is_empty()
                    && !typed.is_empty()
                    && has_ext(&r.file, ".py")
                    && let Some((spec, _)) = cm.strip_suffix(':').unwrap_or(cm).split_once(':')
                    && !spec.starts_with('.')
                    && resolve_py_module(&r.file, spec, corpus).is_empty()
                    && !(ids(self.global, &typed).iter())
                        .any(|id| py_file_is_module(text(id_file, id), spec))
                {
                    continue;
                }
                // D-240: a receiver that a workspace import names, or types, is that declaration,
                // when the declaration has the member; else it binds as it did.
                if tgt.is_empty() && !c.recv.is_empty() {
                    let ty = if typed.is_empty() { &c.recv } else { &typed };
                    if let Some((id, _)) = self.ws_names.get(typed_file).and_then(|m| m.get(ty))
                        && ids2(self.local, typed_file, ty).is_empty()
                    {
                        tgt = self_target(
                            id,
                            &c.callee,
                            false,
                            self.typed_methods,
                            self.supers,
                            self.open_super,
                            [self.nested, self.stubs],
                        );
                    }
                }
                // D-414: `self.field.m()` in an `impl` away from its type: the field as the file of
                // the type keys it, read from there.
                if let Some(rest) = typed.strip_prefix('\x03')
                    && let Some((owner_key, field)) = rest.split_once('\x03')
                {
                    let at = self.rs_crates.declared(&r.file, owner_key, corpus);
                    let ty = at.and_then(|(file, name)| {
                        let key = (file, name, field.to_string());
                        self.rs_crates.fields.get_key_value(&key)
                    });
                    typed = match ty {
                        Some(((file, ..), ty)) => {
                            typed_file = file;
                            ty.clone()
                        }
                        None => String::new(),
                    };
                    if typed.starts_with('\x02') && RS_POINTER_METHODS.contains(&c.callee.as_str())
                    {
                        continue;
                    }
                }
                // Rust: `\x04` marks a type found behind layers or a type parameter: that or nothing.
                let strict = typed.starts_with('\x04');
                if strict {
                    typed.remove(0);
                    if typed.is_empty() {
                        continue;
                    }
                }
                // Rust: the wrapper kinds of a receiver whose type was looked up.
                let mut behind = 0;
                if tgt.is_empty() && !typed.is_empty() {
                    // Rust: `module\x01Type`, the type the file imports through the path of `module`.
                    // Rust: `\x02` marks a type behind a `std` type that derefs ([`rs_unmark`]).
                    // A method that the corpus implements on such a wrapper is the wrapper's, not
                    // the type's.
                    let (kinds, typed) = rs_unmark(&typed);
                    let (hint, typed) = typed.split_once('\x01').unwrap_or(("", typed));
                    // Only a type the file declares or imports binds; a name that nothing here
                    // brings in (an external package's type) makes no edge.
                    let mut cls: Vec<Text> = ids2(self.local, typed_file, typed).to_vec();
                    // #927: PHP gives the full name ([`php_class`]). A plain one that its
                    // namespace lacks is the last segment, below; `Foo::m()` then binds by name.
                    let php = langfamily::of(&r.file) == "php";
                    let php_static =
                        php && !c.recv.starts_with('$') && self_recv(&c.recv).is_none();
                    let php_cls = if php {
                        php_class(self.php_types, typed, &r.file)
                    } else {
                        Vec::new()
                    };
                    let php_sure = php && (typed.starts_with('\\') || !php_cls.is_empty());
                    let typed = if php { php_last(typed) } else { typed };
                    if php {
                        cls = match php_sure || php_static {
                            true => php_cls,
                            false => ids2(self.local, &r.file, typed).to_vec(),
                        };
                    }
                    // #863: the import of the name says which class it is.
                    let by_import = (cls.is_empty()
                        && typed_file == r.file
                        && langfamily::of(&r.file) == "jsts")
                        .then(|| js_class(typed))
                        .flatten();
                    // Rust: with a path, the file it names picks the class below, also past a
                    // namesake of the caller's file (`use crate::db::Pg as Db; struct Pg;`).
                    if let Some(id) = by_import {
                        cls = vec![id.into()];
                    } else if cls.is_empty() || !hint.is_empty() {
                        // A Rust `use` path picks its files below, whatever the import
                        // graph holds: a root or nested `use` list gives it no edge.
                        cls = match hint {
                            "" => keep(ids(self.global, typed), |id| {
                                typed_file == r.file && sym_imp(id)
                                    || imported.has(typed_file, text(id_file, id))
                            }),
                            _ => Vec::new(),
                        };
                    }
                    // #347, D-234: PHP has no import of a class; its one class of the corpus
                    // by that name, as upstream.
                    // ponytail: the name matches by case, upstream folds it.
                    if cls.is_empty() && php && !php_sure && !php_static {
                        cls = keep(ids(self.global, typed), |id| {
                            langfamily::of(text(id_file, id)) == "php"
                        });
                    }
                    // The file the path names declares it: a re-export hides the real type.
                    if !hint.is_empty() {
                        let Some(found) = self.rs_crates.find_type(typed_file, hint, typed, corpus)
                        else {
                            continue;
                        };
                        cls = found
                            .iter()
                            .filter(|_| found.len() == 1)
                            .flat_map(|(f, name)| ids2(self.local, f, name))
                            .filter(|id| !self.nested.contains(*id))
                            .copied()
                            .collect();
                    }
                    // Exactly one visible type, as upstream: two of one name bind to nothing.
                    // The class or interface that has the method, itself or by inheritance.
                    let hits: Vec<String> = cls
                        .iter()
                        .map(|k| {
                            self_target(
                                k,
                                &c.callee,
                                // `parent::m()` in a PHP closure (#869).
                                sup && php,
                                // D-144: with those of the traits.
                                if php {
                                    self.methods
                                } else {
                                    self.typed_methods
                                },
                                self.supers,
                                self.open_super,
                                [self.nested, self.stubs],
                            )
                        })
                        .filter(|t| !t.is_empty())
                        .collect();
                    // Rust: a wrapper with no type inside binds to nothing, by type or by name.
                    let rust = langfamily::of(&r.file) == "rust";
                    if rust && kinds != 0 && typed.is_empty() {
                        continue;
                    }
                    behind = if rust { kinds } else { 0 };
                    // Rust: two `impl`s give the type the method: neither is picked, by type or
                    // by name.
                    if rust
                        && hits.is_empty()
                        && cls.len() == 1
                        && ids2(self.typed_methods, &cls[0], &c.callee).len() > 1
                    {
                        continue;
                    }
                    if cls.len() == 1 && hits.len() == 1 {
                        let rs = &self.rs_crates;
                        if rust && !rs.method_of(&hits[0], &r.file, by_mut, &near, corpus) {
                            continue;
                        }
                        tgt.clone_from(&hits[0]);
                        // D-1240: `$this`, `self`, `static` and `parent` name the class too.
                        // The class around a closure is in its file, not a namesake.
                        if php_static
                            || php
                                && self_recv(&c.recv).is_some()
                                && text(id_file, &cls[0]) == r.file
                                && (text(owner, &tgt) == cls[0].as_str()
                                    || self.named_chain(&cls[0], &tgt))
                        {
                            conf = Confidence::EXTRACTED;
                        }
                    }
                    // The class is known and has no such method: the name alone is no evidence.
                    if php_sure && cls.len() < 2 && tgt.is_empty() {
                        continue;
                    }
                    if rust && rs_typed && cls.len() == 1 && hits.is_empty() {
                        let rs = &self.rs_crates;
                        tgt = rs.default_method(typed, &c.callee, &r.file, &near, corpus);
                    }
                }
                // Rust: a type that no file declares (a macro may), taken by the name its
                // `impl`s write.
                if rs_typed && tgt.is_empty() {
                    let rs = &self.rs_crates;
                    tgt = rs.undeclared_method(&typed, &c.callee, &r.file, &near, corpus);
                }
                // Rust: a wrapper's own method, which `rustc` takes before the type's.
                if behind != 0 && !tgt.is_empty() {
                    let ty = rs_unmark(&typed).1;
                    let ty = ty.rsplit_once('\x01').map_or(ty, |(_, t)| t);
                    let rs = &self.rs_crates;
                    if rs.wrapper_takes(behind, ty, &c.callee, &tgt, &r.file, &near) {
                        continue;
                    }
                }
                // Rust: a receiver of a written type takes no method by name: a `std` or outside
                // type, a method the type lacks, or a layout that does not bind makes no edge.
                if (destructured || strict || rs_typed) && tgt.is_empty() {
                    continue;
                }
                // As upstream: a struct literal states its type, and a file that has the caller,
                // the factory and the method resolves the call itself.
                if rs_typed
                    && (c.recv == RS_LITERAL_RECV || made_here && text(id_file, &tgt) == r.file)
                {
                    conf = Confidence::EXTRACTED;
                }
                // graphify-rs-0gc.2: a receiver that is a whole module binds to a callable
                // definition the module exports; failing that, only to a non-value of its file.
                let required_file = required.as_deref().and_then(|spec| {
                    self.jm
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .required(r, spec)
                });
                let mod_file: Option<&String> =
                    (langfamily::of(&r.file) == "jsts" && !c.recv.is_empty() && required.is_none())
                        .then(|| {
                            modules
                                .get_or_init(|| {
                                    let mut jm = self
                                        .jm
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    jm.modules(r, false)
                                })
                                .get(&c.recv)
                        })
                        .flatten();
                let mut from_mod = false;
                // D-240: the module of a workspace package binds the members it has; a call of
                // any other binds as it did.
                if tgt.is_empty()
                    && langfamily::of(&r.file) == "jsts"
                    && !c.recv.is_empty()
                    && let Some(file) = required_file.as_ref().or(mod_file).or_else(|| {
                        if required.is_some() {
                            return None;
                        }
                        all_modules().get(&c.recv)
                    })
                {
                    let mut jm = self
                        .jm
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    tgt = jm.callable(file, &c.callee);
                    from_mod = !tgt.is_empty();
                    if from_mod {
                        conf = Confidence::EXTRACTED;
                    }
                }
                // A Python def inside a method closes over the method's self. Such a def is
                // no definition of the corpus.
                let self_def = || py_self_def(r, &c.caller_id, id_file, owner);
                let self_class = || text(owner, self_def());
                let java_argc = jargc.get(&i).copied();
                let lexical = if c.recv.is_empty() {
                    self.anon_call(&c.caller_id, &c.callee, java_argc)
                } else {
                    None
                };
                let kt_ref = ind && is_kotlin(&r.file);
                let exact = self.kt_exact(r, &c, kt_calls.get(&i));
                if exact.is_some() {
                    conf = Confidence::EXTRACTED;
                }
                let lexical = lexical.or(exact).or_else(|| {
                    if kt_ref {
                        let companion = kt_calls.get(&i).is_some_and(|a| a.companion);
                        return Some(self.kt_reference(r, &c, companion, &imported));
                    }
                    self.kt_call(r, &c, kt_calls.get(&i), &imported)
                });
                if !tgt.is_empty() {
                } else if !fixture.is_empty() {
                    tgt = fixture;
                } else if let Some(path) = c.recv.strip_prefix(super::golang::GO_PKG_RECV) {
                    // #932: `ut.Slug()` with `import ut "a/util"`: the function of that package.
                    let files = ids(self.go_pkgs, path);
                    tgt = unique(ids(self.global, &c.callee), |id| {
                        let file = text(id_file, id);
                        text(owner, id).is_empty()
                            && contains(files, file)
                            && imported.has(&r.file, file)
                    });
                    conf = Confidence::EXTRACTED;
                } else if let Some(id) = lexical {
                    tgt = id;
                } else if let Some(args) = kt_calls.get(&i).filter(|_| c.recv.is_empty())
                    && let [id] = ids2(self.methods, text(owner, &c.caller_id), &c.callee)
                    && let Some(group) = self.jovl.get(id.as_str())
                    && let first = group.iter().take(MAX_TRIED)
                    && kt_own(first.filter_map(|o| self.kt_sigs.get(&o.0)), args)
                {
                    // D-564: an overload of the caller's own type, whatever another type declares.
                    tgt = id.to_string();
                } else if !jvm_local.contains(&i)
                    && let Some(id) = self.jvm_own_call(&c, java_argc, kt_calls.get(&i), &r.file)
                {
                    tgt = id;
                } else if let Some(name) = scoped {
                    let cls = self.py.nested_in(self_class(), &name);
                    tgt = self_target(
                        &cls,
                        &c.callee,
                        false,
                        self.methods,
                        self.supers,
                        self.open_super,
                        [self.nested, self.stubs],
                    );
                } else if let Some(id) = cpp_nested.filter(|_| c.recv.contains("::")) {
                    tgt = id.to_string();
                } else if let Some(id) = self
                    .cpp
                    .ns_callee((&c.caller_id, &c.recv, &c.callee, c.loc), &r.file)
                {
                    // #870: `util::helper()`, a function of the namespace `util`.
                    tgt = id.to_string();
                    conf = Confidence::EXTRACTED;
                } else if let Some(m) = (!c.recv.is_empty() && is_jvm(&r.file))
                    .then(|| self.jvm_imp.get(&k2(&r.file, &c.recv)))
                    .flatten()
                    .map(|cls| {
                        self_target(
                            cls,
                            &c.callee,
                            false,
                            self.typed_methods,
                            self.supers,
                            self.open_super,
                            [self.nested, self.stubs],
                        )
                    })
                    .filter(|m| !m.is_empty())
                {
                    // graphify-rs-0gc.24: `Logger.info()` with `import a.b.Logger`.
                    tgt = m;
                    conf = Confidence::EXTRACTED;
                } else if !c.recv.is_empty() && equal_fold(lang_ext(&r.file), ".cs") {
                    (tgt, conf) =
                        self.cs
                            .bind(&mut csm, &r.file, &c.caller_id, &c.callee, &c.recv, argc);
                } else if let Some(id) = (langfamily::of(&r.file) == "jsts" && !c.recv.is_empty())
                    .then(|| {
                        default_objs
                            .get_or_init(|| {
                                let mut jm = self
                                    .jm
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                jm.default_objs(r)
                            })
                            .get(&c.recv)
                            .and_then(|m| m.get(&c.callee))
                    })
                    .flatten()
                {
                    tgt = id.clone();
                    conf = Confidence::EXTRACTED;
                } else if is_self {
                    // #862: an inherited JS/TS member of `this` is static when the caller is.
                    // A static and an instance member of one name share a node, which fits both.
                    let kinds =
                        |id: &str| [self.kt_static, self.js_instance].map(|s| s.contains(id));
                    let from = kinds(&c.caller_id);
                    let fits = |id: &str| {
                        sup || langfamily::of(&r.file) != "jsts"
                            || text(owner, id) == self_class()
                            || !matches!(
                                (from, kinds(id)),
                                ([true, false], [false, true]) | ([false, true], [true, false])
                            )
                    };
                    tgt = self_target_where(
                        self_class(),
                        &c.callee,
                        sup,
                        self.methods,
                        self.supers,
                        self.open_super,
                        [self.nested, self.stubs],
                        &fits,
                    );
                    if !ind && self.named_chain(self_class(), &tgt) {
                        conf = Confidence::EXTRACTED;
                    }
                } else {
                    // D-360 (#427): another language family's definition is no candidate. JS/TS
                    // keeps it, so that it is no unimported guess of one of its own.
                    let corpus = self.py.corpus;
                    let fam = corpus.family(&r.file);
                    let foreign =
                        |id: &str| fam != "jsts" && corpus.cross(&r.file, text(id_file, id));
                    let lkey = k2(&r.file, &c.callee);
                    let mut here: Cow<'_, [Text]> =
                        Cow::Borrowed(ids2(self.local_c, &r.file, &c.callee));
                    let mut all: Cow<'_, [Text]> = Cow::Borrowed(ids(self.global_c, &c.callee));
                    // A Go receiver typed as an interface binds to the interface method.
                    if all.iter().all(|id| foreign(id)) || has_ext(&r.file, ".go") {
                        here = Cow::Borrowed(ids2(self.local, &r.file, &c.callee));
                        all = Cow::Borrowed(ids(self.global, &c.callee));
                    }
                    // D-235: a bare call in a nested member names no method: nothing else holds
                    // back the guess, as its own name is no candidate.
                    if c.recv.is_empty()
                        && !all.is_empty()
                        && has_ext(&r.file, ".py")
                        && self.nested.contains(self_def())
                    {
                        // D-360: a foreign method is no method of this name.
                        here = Cow::Owned(keep(&here, |id| !foreign(id)));
                        all = Cow::Owned(keep(&all, |id| !foreign(id)));
                        let free = |id: &str| text(owner, id).is_empty();
                        // Dropping methods must not make a name unique that they made ambiguous
                        // for an ordinary caller. This is stricter than `disambiguate`, which can
                        // still give an ordinary caller the function of an imported file.
                        if !here.iter().any(|id| free(id)) && !all.iter().all(|id| free(id)) {
                            here = Cow::Borrowed(&[]);
                            all = Cow::Borrowed(&[]);
                        } else {
                            here = Cow::Owned(keep(&here, free));
                            all = Cow::Owned(keep(&all, free));
                        }
                    }
                    // A Rust method is called through a receiver or a type path, never as `name()`
                    // or `module::name()`: a free function of that name wins over the methods that
                    // share it. With no free function the methods stay candidates.
                    // `f()` and `module::f()` can never call a trait method (that needs `T::f` or
                    // `x.f()`).
                    let mut rs_bare = None;
                    if (c.recv.is_empty() || module_path) && fam == "rust" {
                        if !bare_rs.contains_key(&c.callee) {
                            bare_rs.insert(c.callee.clone(), self.rs_named(&all));
                        }
                        rs_bare = bare_rs.get(&c.callee);
                    }
                    if c.recv.is_empty() && fam == "php" {
                        // #927: `f()` and `\f()` name no method.
                        let free = |id: &str| text(owner, id).is_empty();
                        here = Cow::Owned(keep(&here, free));
                        all = Cow::Borrowed(
                            bare_php
                                .entry(c.callee.clone())
                                .or_insert_with(|| keep(&all, free))
                                .as_slice(),
                        );
                    }
                    if c.recv.is_empty() && langfamily::of(&r.file) == "jsts" {
                        // A bare JS/TS call names no class method; a member of an exported
                        // object is a module export.
                        let free =
                            |id: &str| text(owner, id).is_empty() || self.export.contains(id);
                        here = Cow::Owned(keep(&here, free));
                        all = Cow::Borrowed(
                            bare_js
                                .entry(c.callee.clone())
                                .or_insert_with(|| keep(&all, free))
                                .as_slice(),
                        );
                    }
                    if c.recv.is_empty() && has_ext(&r.file, ".py") && !is_new {
                        // graphify-rs-0gc.38 (D-129): a bare call in a method names the free
                        // function of its own file, never one of another file.
                        let free = keep(&here, |id| text(owner, id).is_empty());
                        if !free.is_empty() {
                            all = Cow::Owned(free.clone());
                            here = Cow::Owned(free);
                        }
                    }
                    if c.recv.is_empty() && has_ext(&r.file, ".go") {
                        // A bare Go call names a function of its own package, never a method
                        // (B16) and never a function of another directory. One directory stands
                        // for one package: an external `p_test` package is not told apart. So len,
                        // min, max, append and cap bind to nothing else. A dot import (#380) adds
                        // the exported functions of that package.
                        let dir = path::dir(&r.file);
                        let free = |id: &str| text(owner, id).is_empty();
                        let dots = self
                            .go_dots
                            .get(r.file.as_str())
                            .filter(|_| c.callee.starts_with(gostd::unicode::is_upper));
                        let key = dots.map_or_else(String::new, |d| format!("{d:?}"));
                        here = Cow::Owned(keep(&here, free));
                        all = Cow::Borrowed(
                            bare_go
                                .entry(format!("{}\x00{dir}\x00{key}", c.callee))
                                .or_insert_with(|| {
                                    keep(&all, |id| {
                                        let at = path::dir(text(id_file, id));
                                        free(id)
                                            && (at == dir || dots.is_some_and(|d| d.contains(&at)))
                                    })
                                })
                                .as_slice(),
                        );
                    } else if c.recv.is_empty()
                        && langfamily::of(&r.file) == "native"
                        && self
                            .cpp
                            .fn_kind(&c.caller_id, text(owner, &c.caller_id), &r.file)
                            == FnKind::Free
                    {
                        // A bare C++ call from a free function names no class member (`min(a, b)`
                        // is not `Service::min`): the methods are dropped. A function defined out
                        // of line in a namespace (`net::io::parse`) is a free function. The
                        // narrowed set stands only when every definition is settled and every
                        // candidate in it is visible to the caller; otherwise the call keeps
                        // main's set. A set of methods only narrows to none.
                        let narrow = |ids: &[Text]| -> Option<Vec<Text>> {
                            let mut kept = Vec::new();
                            for id in ids {
                                match self.cpp.fn_kind(id, text(owner, id), text(id_file, id)) {
                                    FnKind::Free => kept.push(*id),
                                    FnKind::Method => {}
                                    FnKind::Unsettled => return None,
                                }
                            }
                            Some(kept)
                        };
                        let seen = |ids: &[Text]| {
                            ids.iter().all(|id| {
                                self.cpp.visible(
                                    id,
                                    text(id_file, id),
                                    &c.callee,
                                    &c.caller_id,
                                    &r.file,
                                )
                            })
                        };
                        if let Some(kept) = narrow(&here)
                            && seen(&kept)
                        {
                            here = Cow::Owned(kept);
                        }
                        if let Some(kept) = bare_cpp
                            .entry(c.callee.clone())
                            .or_insert_with(|| narrow(&all))
                            .as_deref()
                            && seen(kept)
                        {
                            all = Cow::Borrowed(kept);
                        }
                    } else if c.recv.is_empty()
                        && langfamily::of(&r.file) == "native"
                        && let Some(class) = self.cpp.member_class(&c.caller_id, &c.callee)
                        && self
                            .cpp
                            .fn_kind(&c.caller_id, text(owner, &c.caller_id), &r.file)
                            == FnKind::Method
                    {
                        // B12: a bare call in a method (`Next()` in `Box::Run`) names a member
                        // of the method's own class when the class has one of that name: a free
                        // function of that name is not a candidate. A definition is preferred to
                        // a declaration. Otherwise the set stands.
                        let own = |id: &str| self.cpp.class_of(id) == class;
                        let pick = |concrete: &[Text], full: &[Text]| -> Vec<Text> {
                            let m = keep(concrete, own);
                            if m.is_empty() { keep(full, own) } else { m }
                        };
                        let h = pick(&here, ids2(self.local, &r.file, &c.callee));
                        let a = pick(&all, ids(self.global, &c.callee));
                        here = Cow::Owned(h);
                        all = Cow::Owned(a);
                    }
                    if fam == "shell" && here.is_empty() && !all.is_empty() {
                        // #926: any other command is a program or a builtin.
                        let near = (sh_scopes.get_or_init(|| self.sh_scopes(&r.file)).iter())
                            .map(|s| keep(&all, |id| s.contains(text(id_file, id))))
                            .find(|ids| !ids.is_empty())
                            .filter(|ids| ids.len() == 1);
                        all = Cow::Owned(near.unwrap_or_default());
                    }
                    if c.recv.is_empty() && has_ext(&r.file, ".zig") {
                        // A bare Zig call names a free function or a method of its own container.
                        let from = text(owner, &c.caller_id);
                        let free = |id: &str| {
                            let o = text(owner, id);
                            o.is_empty() || o == from
                        };
                        here = Cow::Owned(keep(&here, free));
                        all = Cow::Owned(keep(&all, free));
                    }
                    if c.recv.is_empty() && has_ext(&r.file, ".java") {
                        // #931: a name that `import static ext.Rest.given` binds is a member of a
                        // type of that path, or of a type of this file.
                        let kept = bare_java.entry(c.callee.clone());
                        let kept = kept.or_insert_with(|| {
                            let specs =
                                r.imps.iter().filter_map(|i| i.spec.strip_suffix(&c.callee));
                            let types: Vec<&str> =
                                specs.filter_map(|s| s.strip_suffix('.')).collect();
                            (!types.is_empty()).then(|| {
                                keep(&all, |id| {
                                    let f = text(id_file, id);
                                    let stem = stem_name(f);
                                    f == r.file
                                        || types.iter().any(|t| t.split('.').any(|s| s == stem))
                                })
                            })
                        });
                        if let Some(kept) = kept {
                            all = Cow::Borrowed(kept.as_slice());
                        }
                    }
                    if c.recv.is_empty()
                        && matches!(lang_ext(&r.file), ".java" | ".kt" | ".kts")
                        // D-394: `kt_call` has looked in the types around a nested Kotlin caller.
                        && let Some(chain) =
                            if is_kotlin(&r.file) && self.nested.contains(c.caller_id.as_str()) {
                                Some(HashSet::default())
                            } else {
                                open_jvm_chain(
                                    self.named_class(text(owner, &c.caller_id)),
                                    self.supers,
                                    self.open_super,
                                )
                            }
                    {
                        // graphify-rs-0gc.25 (D-106): a bare call in a class with a base outside
                        // the corpus may name a method of that base: it binds only to a free
                        // function, a member of the class or its in-corpus bases, or a member the
                        // file imports by name.
                        let named = |id: &str| {
                            let f = text(id_file, id);
                            r.imps.iter().any(|im| {
                                im.spec
                                    .strip_suffix(c.callee.as_str())
                                    .and_then(|p| p.strip_suffix('.'))
                                    .is_some_and(|p| {
                                        let last = p.rsplit('.').next().unwrap_or("");
                                        last == stem_name(f) || last == path::base(&path::dir(f))
                                    })
                            })
                        };
                        let ok = |id: &str| {
                            let o = text(owner, id);
                            o.is_empty()
                                || chain.contains(o)
                                || imported.has(&r.file, text(id_file, id))
                                || named(id)
                        };
                        here = Cow::Owned(keep(&here, ok));
                        all = Cow::Owned(match self.namesakes(&c.callee, &all) {
                            Some(s) => {
                                let mut files: Vec<&str> = Vec::new();
                                let set = imported.of(&r.file);
                                files.extend(set.iter().flat_map(|s| s.iter()).map(String::as_str));
                                for im in &r.imps {
                                    if let Some(p) = im.spec.strip_suffix(c.callee.as_str())
                                        && let Some(p) = p.strip_suffix('.')
                                    {
                                        let last = p.rsplit('.').next().unwrap_or("");
                                        files.extend(
                                            self.path_files.get(last).into_iter().flatten(),
                                        );
                                    }
                                }
                                let own = std::iter::once("").chain(chain.iter().copied());
                                let own = own.filter_map(|o| s.owner.get(o));
                                let files = files.iter().filter_map(|f| s.file.get(f));
                                s.pick(&all, Some(&in_order(own.chain(files))), ok)
                            }
                            None => keep(&all, ok),
                        });
                    }
                    if is_new {
                        all = Cow::Borrowed(ids(self.new_ids, &c.callee));
                        here = Cow::Borrowed(ids2(self.new_here, &r.file, &c.callee));
                        if here.len() > 1 {
                            // upstream: last same-label node wins
                            let ns_prefix = format!("{}_", make_id(&[&r.file, "ns"]));
                            let d = keep(&here, |id| !id.starts_with(&ns_prefix));
                            if !d.is_empty() {
                                here = Cow::Owned(d);
                            }
                            // Go `slices.MaxFunc`: the first of the greatest.
                            let pos = |id: &str| self.new_pos.get(id).copied().unwrap_or(0);
                            let mut best = &here[0];
                            for id in &here[1..] {
                                if pos(id) > pos(best) {
                                    best = id;
                                }
                            }
                            let best = *best;
                            here = Cow::Owned(vec![best]);
                        }
                    }
                    if !c.recv.is_empty() && !module_path {
                        // #932: a C++ specialization (`Box<int>`) is named with its arguments.
                        let spec = if fam == "native" && c.recv.ends_with('>') {
                            self.cpp.spec(&c.recv)
                        } else {
                            "".into()
                        };
                        let q = match super::cpp::cpp_split_qual(&spec).1 {
                            // The label of the type, which is what qualifies its members.
                            q if q.contains('<') => short_label(q),
                            _ => recv_tail(&c.recv).into(),
                        };
                        let q = &*q;
                        // An interface method answers to a receiver typed as its interface, not to
                        // a path segment or a variable of that name: `store.Put()` on an untyped
                        // `store` is no `Store.Put`. A qualified type (`p.Store`) names an
                        // interface of the package at the import path `p` stands for, found
                        // through go.mod as imports are (`?`: no such path, no interface).
                        let pkg: &[String] = match go_typed {
                            Some(p) if !p.is_empty() && p != "?" => ids(self.go_pkgs, p),
                            _ => &[],
                        };
                        // A field call (`h.q.Get()`) keeps to the scope of the field's type.
                        let in_scope = |id: &str| scope.has(text(id_file, id), self.go_pkg_of);
                        // A JS/TS receiver binds by what contains the definition, a path token
                        // only through a module the receiver names.
                        let js_caller = langfamily::of(&r.file) == "jsts" && mod_file.is_none();
                        let ok = |id: &str| {
                            (if js_caller {
                                self.quals.get(id).is_some_and(|s| s.has_own(q))
                            } else {
                                qual_has(self.quals, id, q)
                            }) && in_scope(id)
                                // B17: a method of a receiver typed `pkg.T` is one of a type
                                // at the import path (`?`, an unknown qualifier, is left alone)
                                && go_typed.is_none_or(|p| {
                                    p.is_empty()
                                        || p == "?"
                                        || self.go_pkgs.is_empty()
                                        || contains(pkg, text(id_file, id))
                                })
                                && self.abs_go.get(id).is_none_or(|o| {
                                    o == q
                                        // D-253: or a field of a known type, in its scope
                                        && go_typed.map_or(!matches!(scope, GoScope::None), |p| {
                                            // no qualifier: a type of the package of the caller,
                                            // the same directory and `package` clause (`p_test`
                                            // is no `p`)
                                            if p.is_empty() {
                                                let f = text(id_file, id);
                                                let (a, b) = (
                                                    self.go_pkg_of.get(f),
                                                    self.go_pkg_of.get(&r.file),
                                                );
                                                path::dir(f) == path::dir(&r.file)
                                                    && a.is_some()
                                                    && a == b
                                            } else {
                                                contains(pkg, text(id_file, id))
                                            }
                                        })
                                })
                        };
                        // all depends on the callee alone and can run to thousands of ids, so
                        // the filtered list is kept per qualifier and scope.
                        let key = format!(
                            "{}\x00{q}\x00{go_typed:?}\x00{}\x00{js_caller}\x00{fam}",
                            c.callee,
                            scope.key()
                        );
                        here = if q.is_empty() {
                            Cow::Borrowed(&[])
                        } else if here.len() < 8 {
                            Cow::Owned(keep(&here, ok))
                        } else {
                            let near = here_kept.entry(key.clone()).or_insert_with(|| {
                                let s = here_sakes.entry(c.callee.clone()).or_insert_with(|| {
                                    Namesakes::new(&here, id_file, self.quals, owner)
                                });
                                let files = (self.path_files.get(q))
                                    .filter(|_| !js_caller)
                                    .map_or(&[][..], Vec::as_slice);
                                s.pick(&here, Some(&s.named(q, files)), ok)
                            });
                            Cow::Borrowed(near.as_slice())
                        };
                        all = Cow::Borrowed(
                            kept.entry(key)
                                .or_insert_with(|| {
                                    if q.is_empty() {
                                        Vec::new()
                                    } else if let Some(s) = self.namesakes(&c.callee, &all) {
                                        let files = (self.path_files.get(q))
                                            .filter(|_| !js_caller)
                                            .map_or(&[][..], Vec::as_slice);
                                        s.pick(&all, Some(&s.named(q, files)), ok)
                                    } else {
                                        keep(&all, ok)
                                    }
                                })
                                .as_slice(),
                        );
                        // D-253: a field call names the interface method only where no concrete
                        // method answers (`service.Create` beside `Service.Create`, one folded id).
                        if go_typed.is_none()
                            && !self.abs_go.is_empty()
                            && all.iter().any(|id| self.abs_go.contains_key(id.as_str()))
                        {
                            let concrete = |id: &str| !self.abs_go.contains_key(id);
                            if all.iter().any(|id| concrete(id)) {
                                here = Cow::Owned(keep(&here, concrete));
                                all = Cow::Owned(keep(&all, concrete));
                            }
                        }
                        // D-235: nor does a call in one through a name from outside the corpus.
                        // After `kept`, which the other callers of the file read.
                        if !all.is_empty()
                            && !local_recv
                            && has_ext(&r.file, ".py")
                            && self.nested.contains(self_def())
                            && self.py.external(r, &c.recv)
                        {
                            here = Cow::Borrowed(&[]);
                            all = Cow::Borrowed(&[]);
                        }
                    }
                    if let Some(rs) = rs_bare
                        && !module_path
                    {
                        let (near, free) = here_rs.entry(c.callee.clone()).or_insert_with(|| {
                            let near = self.rs_named(&here);
                            let files = near.free.keys().copied();
                            let free = near.free_in(files.filter(|f| rs_visible(&r.file, f)));
                            (near, free)
                        });
                        here = Cow::Borrowed(&near.ids);
                        all = Cow::Borrowed(&rs.ids);
                        if used_path {
                            // A name that a `use` binds narrows to the free functions of the one
                            // file its path names; with none there (a re-export), the old
                            // candidates stay.
                            let n = rs.free_in(used_files.iter().map(String::as_str));
                            if !n.is_empty() {
                                let files = used_files.iter().map(String::as_str);
                                here = Cow::Owned(near.free_in(files));
                                all = Cow::Owned(n);
                            }
                        } else if !local_var {
                            // A free function of the caller's crate.
                            if !free.is_empty() {
                                here = Cow::Borrowed(free);
                            }
                            // The call names the one free function of its own file; with none
                            // there, the old candidates stay.
                            if let Some(own @ [_]) = rs.free.get(r.file.as_str()).map(Vec::as_slice)
                            {
                                all = Cow::Owned(rs.at(own));
                            }
                        }
                    }
                    // D-127: a bare C# call picks among overloads by its argument count.
                    let mut cs_bare = None;
                    // D-1230: C# name lookup read the whole chain, and no type of it has the name.
                    let mut cs_nothing = false;
                    if c.recv.is_empty()
                        && let Some(n) = argc
                        && equal_fold(lang_ext(&r.file), ".cs")
                    {
                        if let Some(k) = self.cs.by_arity(&here, n) {
                            here = Cow::Owned(k);
                        }
                        // The one of the file binds: no need to look at the others.
                        if (here.len() != 1 || is_new)
                            && let Some(k) = self.cs.by_arity(&all, n)
                        {
                            all = Cow::Owned(k);
                        }
                        // D-252, D-392: the methods C# name lookup finds; none is no other's.
                        cs_bare =
                            self.cs
                                .bare(&r.file, &c.caller_id, &c.callee, n, &mut cs_nothing);
                        if let Some((ids, true)) = &cs_bare
                            && ids.len() == 1
                        {
                            here = Cow::Borrowed(&[]);
                            all = Cow::Owned(vec![(&ids[0]).into()]);
                        }
                    }
                    // graphify-rs-0gc.26 (D-125): `crate::util::tool()`, `b::c::deep()`: the free
                    // functions of the caller's crate that sit on the qualifier, right to left up
                    // to `crate`, `self` or `super`; a method never. One survivor binds, EXTRACTED;
                    // none or two make no edge. A qualifier that a `use` brings in from outside the
                    // crate (`use std::fs; fs::read()`) names nothing here.
                    let mut rs_surv = false;
                    if let Some(rs) = rs_bare
                        && module_path
                    {
                        rs_surv = true;
                        // A caller id that an inline and a top-level `fn` share would give the
                        // call to the wrong one.
                        let shared = self.rs_crates.twice.contains(&c.caller_id)
                            && self.rs_crates.mods.contains_key(&c.caller_id);
                        let key = (shared, k2(&c.recv, &c.callee));
                        let surv = rs_paths.entry(key).or_insert_with(|| {
                            let first = c.recv.split("::").next().unwrap_or("");
                            let outside = !matches!(first, "crate" | "self" | "super")
                                && r.imps.iter().any(|im| {
                                    im.names
                                        .iter()
                                        .chain(&im.binds)
                                        .any(|n| n.as_str() == first)
                                        && self
                                            .rs_crates
                                            .reach(
                                                &r.file,
                                                im.spec.split("::").next().unwrap_or(""),
                                                corpus,
                                            )
                                            .is_empty()
                                });
                            let mine = self.rs_crates.of(&r.file);
                            let own = |id: &str| self.rs_crates.of(text(id_file, id)) == mine;
                            let last = c.recv.rsplit("::").next().unwrap_or("");
                            let last = rs.parts.get(last).map_or(&[][..], Vec::as_slice);
                            let on = |strict: bool| {
                                keep(&rs.at(last), |id| {
                                    self.rs_crates
                                        .on_path(id, text(id_file, id), &c.recv, strict)
                                        && own(id)
                                })
                            };
                            // D-300: `crate::f()`, `self::f()`, `super::f()`: a free function at
                            // the top of the one file the path names, or nothing.
                            let at_root = rs_root_path(&c.recv);
                            let mut surv = if at_root {
                                let crates = self.rs_crates;
                                // A name the file also binds by `use` is a `cfg` choice.
                                let file = crates.root_file(&r.file, &c.recv, corpus).filter(|f| {
                                    !shared
                                        && !crates.rebound.contains(&(f.clone(), c.callee.clone()))
                                });
                                keep(&rs.free_in(file.as_deref().into_iter()), |id| {
                                    own(id) && !self.rs_crates.mods.contains_key(id)
                                })
                            } else if outside {
                                Vec::new()
                            } else {
                                on(true)
                            };
                            if surv.is_empty() && !outside && !at_root {
                                surv = on(false);
                            }
                            if surv.len() != 1 {
                                surv.clear();
                            }
                            surv
                        });
                        here = Cow::Owned(keep(surv, |id| text(id_file, id) == r.file));
                        all = Cow::Borrowed(surv);
                    }
                    // D-410: a file that two crate roots mount reads a qualifier or a receiver
                    // name under both: only what both mount answers.
                    if !c.recv.is_empty() && langfamily::of(&r.file) == "rust" {
                        let mine = rs_roots.get_or_init(|| self.rs_crates.roots(&r.file, corpus));
                        if mine.len() > 1 {
                            let package = self.rs_crates.of(&r.file);
                            // Another package's item is the same under either root.
                            let both = |id: &str| {
                                let f = text(id_file, id);
                                let theirs = self.rs_crates.roots(f, corpus);
                                self.rs_crates.of(f) != package
                                    || theirs.is_empty()
                                    || mine.is_subset(&theirs)
                            };
                            here = Cow::Owned(keep(&here, both));
                            all = Cow::Owned(keep(&all, both));
                        }
                    }
                    // Two types in one file can each own a method of the same name; a bare call
                    // then has no unambiguous local target, so fall through to disambiguate.
                    if c.recv.is_empty() && (!is_new || all.len() <= 1) {
                        tgt = ws_call
                            .map(str::to_string)
                            .or_else(|| self.js_alias.get(&lkey).cloned())
                            .unwrap_or_default();
                        // new binds by class name
                        if is_new
                            && !contains(ids2(self.local, text(id_file, &tgt), &c.callee), &tgt)
                        {
                            tgt.clear();
                        }
                    }
                    // D-1230 (#995): a bare call in these languages reaches a method of the
                    // caller's class, of its bases or of the classes around it, or one the file
                    // imports by name; no other method of the file.
                    if tgt.is_empty()
                        && c.recv.is_empty()
                        && !is_new
                        && !jvm_local.contains(&i)
                        && (matches!(
                            lang_ext(&r.file),
                            ".java"
                                | ".scala"
                                | ".cpp"
                                | ".cc"
                                | ".cxx"
                                | ".hpp"
                                | ".h"
                                | ".cu"
                                | ".cuh"
                                | ".swift"
                        ) || cs_nothing)
                    {
                        let (hit, chain, complete) = self
                            .lexical(&c.caller_id, &c.callee, &|id| self.java_fits(id, java_argc));
                        if !cs_nothing {
                            tgt = hit;
                        }
                        let native = langfamily::of(&r.file) == "native";
                        let classes = native.then(|| {
                            (
                                self.cpp.class_of(&c.caller_id),
                                self.cpp.member_class(&c.caller_id, &c.callee),
                            )
                        });
                        let names = file_names.get_or_init(|| file_names_of(r));
                        // C# name lookup has read the whole chain; an instance import
                        // (`import ctx._`) brings in methods of a type no name tells.
                        let complete =
                            cs_nothing || complete && !r.java_ovl.iter().any(|s| s == "i ?");
                        let stranger = |id: &str| {
                            let o = text(owner, id);
                            if !complete
                                || o.is_empty()
                                || !names.fns.contains(id)
                                || chain.contains(o)
                                // An out-of-line C++ definition does not say where its class is.
                                || native && names.outline.contains(id)
                            {
                                return false;
                            }
                            if let Some((mine, member)) = &classes {
                                let class = self.cpp.class_of(id);
                                if self.cpp.fn_kind(id, o, &r.file) != FnKind::Method
                                    || !class.is_empty()
                                        && (class == *mine || member.as_deref() == Some(class))
                                {
                                    return false;
                                }
                            }
                            (names.labels.get(o)).is_none_or(|l| !names.imported.contains(l))
                        };
                        // ponytail: a name with over 256 definitions is nobody's to guess, so
                        // no call scans more.
                        if !tgt.is_empty() {
                        } else if here.len() > 256 {
                            here = Cow::Borrowed(&[]);
                            all = Cow::Borrowed(&[]);
                        } else if here.iter().any(|id| stranger(id)) {
                            let out: HashSet<Text> =
                                here.iter().filter(|id| stranger(id)).copied().collect();
                            here = Cow::Owned(keep(&here, |id| !stranger(id)));
                            all = if all.len() > 256 {
                                Cow::Borrowed(&[])
                            } else {
                                Cow::Owned(
                                    all.iter()
                                        .filter(|id| !out.contains(*id))
                                        .copied()
                                        .collect(),
                                )
                            };
                            // As for Python: dropping methods must not make a name unique that
                            // they made ambiguous, to leave the method of a class elsewhere.
                            let free = |id: &Text| text(owner, id).is_empty();
                            if !here.iter().any(free) && !all.iter().all(free) {
                                here = Cow::Borrowed(&[]);
                                all = Cow::Borrowed(&[]);
                            }
                            // D-054: that must not leave a namespace function the caller
                            // cannot see.
                            let unseen = |id: &Text| {
                                let f = text(id_file, id);
                                self.cpp.fn_kind(id, text(owner, id), f) == FnKind::Free
                                    && !self.cpp.visible(id, f, &c.callee, &c.caller_id, &r.file)
                            };
                            if native && here.iter().chain(all.iter()).any(unseen) {
                                here = Cow::Borrowed(&[]);
                                all = Cow::Borrowed(&[]);
                            }
                        }
                    }
                    if tgt.is_empty() && here.len() == 1 {
                        tgt = here[0].to_string();
                    }
                    if tgt.is_empty() && is_new && all.len() > 1 {
                        // no directory tie-break upstream
                        tgt = unique(&all, |id| ws_call == Some(id));
                        if tgt.is_empty() {
                            tgt = unique(&all, sym_imp);
                        }
                        if tgt.is_empty() {
                            tgt = unique(&all, |id| imported.has(&r.file, text(self.new_file, id)));
                        }
                    } else if tgt.is_empty() && c.recv.is_empty() {
                        let pick = || {
                            let ids = keep(&all, |id| !foreign(id));
                            disambiguate_call(&ids, &r.file, id_file, &imported)
                        };
                        // A shared list is looked at once per file.
                        tgt = match &all {
                            Cow::Borrowed(ids) => nearest
                                .entry((ids.as_ptr(), ids.len()))
                                .or_insert_with(pick)
                                .clone(),
                            Cow::Owned(_) => pick(),
                        };
                    } else if tgt.is_empty() {
                        let n = all.len();
                        all = Cow::Owned(keep(&all, |id| !foreign(id)));
                        // D-366: the import of a Python receiver's class picks among namesakes.
                        let cls = if has_ext(&r.file, ".py")
                            && all.len() > 1
                            && !c.recv.is_empty()
                            && !local_recv
                        {
                            self.py.class_of(r, &c.recv)
                        } else {
                            String::new()
                        };
                        // A JVM receiver names a type: a lone survivor is no evidence of it.
                        tgt = if !cls.is_empty() {
                            self_target(
                                &cls,
                                &c.callee,
                                false,
                                self.methods,
                                self.supers,
                                self.open_super,
                                [self.nested, self.stubs],
                            )
                        } else if fam == "jvm" && !c.recv.is_empty() && all.len() < n {
                            nearby(&all, &r.file, id_file, &imported)
                        } else {
                            disambiguate(&all, &r.file, id_file, &imported)
                        };
                        // D-253: a tie on a typed Go receiver goes to the method that exactly the
                        // named type declares, in exactly its package (`Doc`, not `doc`).
                        if tgt.is_empty()
                            && all.len() > 1
                            && let Some(&(p, true)) = typed_recv.get(&i)
                        {
                            let pkg_of = |f: &str| self.go_pkg_of.get(f);
                            let dir = path::dir(&r.file);
                            tgt = unique(&all, |id| {
                                let f = text(id_file, id);
                                let at_type = if p.is_empty() {
                                    path::dir(f) == dir
                                        && pkg_of(f).is_some()
                                        && pkg_of(f) == pkg_of(&r.file)
                                } else {
                                    // no import reaches a `package main` file beside the package
                                    contains(ids(self.go_pkgs, p), f)
                                        && pkg_of(f).is_some_and(|k| k != "main")
                                };
                                at_type
                                    && text(owner, id)
                                        .rsplit_once('\0')
                                        .is_some_and(|(_, t)| t == c.recv)
                            });
                        }
                        if all.is_empty()
                            && !c.recv.is_empty()
                            && !local_recv
                            && has_ext(&r.file, ".py")
                        {
                            // D-235: a method under a class-body `if` of a top-level class.
                            let own = ids(self.inner, &c.callee);
                            let own = keep(own, |id| !self.rs_not_fn.contains(id));
                            if !own.is_empty() {
                                let cls = self.py.class_of(r, &c.recv);
                                tgt = unique(&own, |id| {
                                    text(owner, id) == cls && !self.nested.contains(cls.as_str())
                                });
                                if self.stubs.contains(tgt.as_str()) {
                                    tgt = self_target(
                                        &cls,
                                        &c.callee,
                                        false,
                                        self.methods,
                                        self.supers,
                                        self.open_super,
                                        [self.nested, self.stubs],
                                    );
                                }
                            }
                        }
                    }
                    if cs_bare.is_some_and(|(ids, _)| !contains(&ids, &tgt))
                        || c.recv.is_empty()
                            && (self.cs.explicit(&tgt)
                                || self.cs.not_own(&c.caller_id, &c.callee, &tgt))
                    {
                        tgt.clear();
                    }
                    if rs_surv && !tgt.is_empty() {
                        conf = Confidence::EXTRACTED;
                    }
                }
                // Through a module, not to a value and not to another file's definition.
                if let Some(file) = mod_file
                    && !from_mod
                    && !tgt.is_empty()
                    && (text(id_file, &tgt) != file.as_str()
                        || self
                            .jm
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .is_value(&tgt))
                {
                    tgt.clear();
                }
                // Never bind a call to a definition in a different language family. A JS file's
                // import of a `.js.liquid` asset binds the name anyway, as upstream (D-483).
                let component_alias = (langfamily::component(&r.file)
                    || text(id_file, &tgt).ends_with(".js.liquid"))
                    && c.recv.is_empty()
                    && (ws_call == Some(tgt.as_str())
                        || self
                            .js_alias
                            .get(&k2(&r.file, &c.callee))
                            .is_some_and(|a| *a == tgt));
                if !tgt.is_empty()
                    && self.py.corpus.cross(&r.file, text(id_file, &tgt))
                    && !component_alias
                {
                    tgt.clear();
                }
                // The import is the evidence: `graph::build` drops an INFERRED call across
                // families.
                if component_alias && text(id_file, &tgt).ends_with(".js.liquid") {
                    conf = Confidence::EXTRACTED;
                }
                // An `#include` of the file of the proc is import evidence, as upstream has it,
                // unless it picked the proc among namesakes.
                if is_dm(&r.file)
                    && !tgt.is_empty()
                    && ids(self.global, &c.callee).len() == 1
                    && imported.has(&r.file, text(id_file, &tgt))
                {
                    conf = Confidence::EXTRACTED;
                }
                // D-224: a bare JS/TS call to a builtin global (`parseInt()`) names the builtin,
                // not another file's definition of that name, unless an import binds it.
                if c.recv.is_empty()
                    && !tgt.is_empty()
                    && langfamily::of(&r.file) == "jsts"
                    && MD_BUILTIN_GLOBALS.contains(&c.callee.as_str())
                    && text(id_file, &tgt) != r.file
                    && !sym_bound(&tgt)
                    && !imported.has(&r.file, text(id_file, &tgt))
                {
                    tgt.clear();
                }
                // #926: a Lua call reaches a `local function` of another file, or a function that has
                // the name of a builtin, only through a `require` of that file, and none that is both.
                if langfamily::of(&r.file) == "lua" && c.recv.is_empty() && !tgt.is_empty() {
                    let file = text(id_file, &tgt);
                    let required = || {
                        let of = self.imp_targets.get(&r.file).into_iter().flatten();
                        of.flatten().any(|f| f == file)
                    };
                    let local = self.private.contains(tgt.as_str());
                    let builtin = LUA_BUILTINS.contains(&c.callee.as_str());
                    if file != r.file && (local || builtin) && (local && builtin || !required()) {
                        tgt.clear();
                    }
                }
                // #925: a variable that holds what a module gives calls a function of its file, or
                // one that the module exports or, as CommonJS can, takes from an import.
                let private = self.private.contains(tgt.as_str());
                let gives = |spec: &str| {
                    if spec.is_empty() {
                        return !private;
                    }
                    let Some(f) = self.jm().file_of(r, spec) else {
                        return false;
                    };
                    let file = text(id_file, &tgt);
                    let imports = || {
                        let of = self.imp_targets.get(&f).into_iter().flatten();
                        of.flatten().any(|t| t == file)
                    };
                    file == f
                        || ["default", &c.callee]
                            .iter()
                            .any(|n| self.jm().def(&f, n, true) == tgt)
                        || !private && imports()
                };
                // A Ruby call can be `returned` too (#928).
                if (returned || private && langfamily::of(&r.file) == "jsts")
                    && c.recv.is_empty()
                    && text(id_file, &tgt) != r.file
                    && !sym_bound(&tgt)
                    && !given.is_some_and(|specs| specs.split('\0').any(gives))
                {
                    tgt.clear();
                }
                // new needs import evidence
                if is_new && !tgt.is_empty() {
                    let nf = text(self.new_file, &tgt);
                    let cross = nf != r.file;
                    if tgt == text(owner, &c.caller_id)
                        || text(owner, &tgt) == c.caller_id
                        || (nf != r.file
                            && !contains(ids2(self.local, text(id_file, &tgt), &c.callee), &tgt))
                        || (cross
                            && ((!sym_bound(&tgt) && !imported.has(&r.file, text(id_file, &tgt)))
                                || self.refd.contains(&k2(&c.caller_id, &tgt))))
                        // A top-level `new` of an imported class draws no call. A target
                        // that only other evidence gave stays.
                        || (c.caller_id == self.fids.of(&r.file)
                            && (sym_imp(&tgt)
                                || (ws_call == Some(tgt.as_str())
                                    && !imported.has(&r.file, text(id_file, &tgt)))))
                    {
                        tgt.clear();
                    }
                }
                // A call on an external module has no definition to bind, so it lands on the
                // module's import node.
                if tgt.is_empty()
                    && !cm.is_empty()
                    && self
                        .external
                        .get(&k2(&r.file, cm))
                        .copied()
                        .unwrap_or(false)
                {
                    add(
                        &mut edges,
                        Edge {
                            source: c.caller_id.into(),
                            target: make_id(&[cm]).into(),
                            relation: Relation::CALLS,
                            confidence: Confidence::EXTRACTED,
                            source_file: rf,
                            source_location: c.loc,
                            ..Edge::default()
                        },
                    );
                    continue;
                }
                if !tgt.is_empty() {
                    tgt = java_pick(self.jovl, &tgt, java_argc);
                }
                // D-564: the arguments pick the Kotlin overload.
                let mut kt_unsure = false;
                if let (Some(args), Some(group)) = (kt_calls.get(&i), self.jovl.get(&tgt)) {
                    let group: Vec<_> = (group.iter().take(MAX_TRIED))
                        .filter_map(|(id, _, _)| Some((id.as_str(), self.kt_sigs.get(id)?)))
                        .collect();
                    let pick = kt_pick(&group, args);
                    kt_unsure = pick.is_none_or(|(_, sure)| !sure);
                    if let Some((id, _)) = pick {
                        tgt = id.to_string();
                    }
                }
                let go_context = if stored { "collection" } else { "argument" };
                if let Some(t) = var_recv.get(&i)
                    // A name alone does not make `x.f` a method value.
                    && (tgt.is_empty() || ind)
                {
                    let target = self.go_var_method(r, &c.recv, t, &c.callee, &mut go_seen);
                    if !target.is_empty() && target != c.caller_id {
                        late.push(Edge {
                            source: c.caller_id.into(),
                            target: target.into(),
                            relation: if ind {
                                Relation::INDIRECT_CALL
                            } else {
                                Relation::CALLS
                            },
                            context: if ind { go_context } else { "" },
                            confidence: conf,
                            source_file: rf,
                            source_location: c.loc,
                            ..Edge::default()
                        });
                    }
                    continue;
                }
                // #349: a method in another half of a nested C# `partial` type.
                if tgt.is_empty() && equal_fold(lang_ext(&r.file), ".cs") {
                    let (target, confidence) =
                        (self.cs).other_half(&r.file, &c.caller_id, &c.callee, &c.recv, argc);
                    if !target.is_empty() && target != c.caller_id {
                        late.push(Edge {
                            source: c.caller_id.into(),
                            target: target.into(),
                            relation: Relation::CALLS,
                            confidence,
                            source_file: rf,
                            source_location: c.loc,
                            confidence_score: if confidence == Confidence::INFERRED {
                                0.85
                            } else {
                                0.0
                            },
                            ..Edge::default()
                        });
                    }
                    continue;
                }
                // D-263: a method with type parameters of its own, of exactly the receiver's type.
                // #867: or one that an embedded type gives it.
                if tgt.is_empty() && !c.recv.is_empty() && has_ext(&r.file, ".go") {
                    let here = || GoScope::Dir(path::dir(&r.file), r.go_pkg.clone());
                    let at = match typed_recv.get(&i) {
                        Some(("", true)) => Some((c.recv.as_str(), here())),
                        Some((p, true)) => Some((c.recv.as_str(), self.go_path(p))),
                        Some(_) => None,
                        None if !matches!(scope, GoScope::None) => Some((c.recv.as_str(), scope)),
                        None if is_self && !shadowed.contains(&i) => {
                            let own = text(owner, &c.caller_id).rsplit_once('\0');
                            own.map(|o| (o.1, here()))
                        }
                        None => None,
                    };
                    tgt = at.map_or_else(String::new, |(t, at)| {
                        self.go_method(t, at, &c.callee, &mut go_seen)
                    });
                }
                if self.java_outside(r, &c.recv, &tgt) {
                    continue;
                }
                // #442: a function that calls itself keeps the edge, where upstream does.
                // An overload that calls its name calls another signature.
                let recursion = tgt == c.caller_id
                    && !kt_unsure
                    && !prop
                    && !ind
                    && {
                        let recv = if c.recv.is_empty() {
                            None
                        } else {
                            // Upstream defers PHP `self::f()` and `static::f()`.
                            let deferred =
                                has_ext(&r.file, ".php") && matches!(&*c.recv, "self" | "static");
                            Some(is_self && !sup && !deferred)
                        };
                        let method = !text(owner, &c.caller_id).is_empty();
                        keeps_recursion(&r.file, recv, method)
                    }
                    && !self.no_recursion.contains(c.caller_id.as_str())
                    && !self
                        .no_recursion
                        .contains(format!("{}\0{}", c.caller_id, c.callee).as_str())
                    && !(has_ext(&r.file, ".cs") && self.cs.overloaded(&tgt))
                    && !(has_ext(&r.file, ".java")
                        && self
                            .jovl
                            .values()
                            .any(|g| g.len() > 1 && g.iter().any(|o| o.0 == tgt)));
                if tgt.is_empty()
                    || (tgt == c.caller_id && !recursion)
                    // A bare `length(xs)` is Base's own generic, not the one method that some
                    // file adds to it for its type: no edge to it from another file, nor from
                    // that method itself.
                    || (self.jl_base.contains(tgt.as_str())
                        && has_ext(&r.file, ".jl")
                        && (tgt == c.caller_id || text(id_file, &tgt) != r.file))
                    || (prop && !self.py_props.contains(tgt.as_str()))
                    // a class used as a value is no function
                    || (ind && self.rs_not_fn.contains(tgt.as_str()))
                    // #929: nor does a bare name as an argument name a method
                    || (ind
                        && c.recv.is_empty()
                        && has_ext(&r.file, ".py")
                        && !text(owner, &tgt).is_empty())
                {
                    continue;
                }
                if rs_macro
                    && !self
                        .rs_crates
                        .procs
                        .contains(&(text(id_file, &tgt).to_string(), c.callee.clone()))
                {
                    continue;
                }
                let relation = if prop {
                    Relation::REFERENCES
                } else if ind {
                    Relation::INDIRECT_CALL
                } else {
                    Relation::CALLS
                };
                // D-423 (#339): a call that the file's own names resolve is EXTRACTED, as
                // upstream: a bare call (in Rust, of no method), or `self.m()` of the caller's
                // own class. A Go receiver call and a macro-argument call stay guesses.
                if relation == Relation::CALLS
                    && !macro_arg
                    && !shadowed_name
                    && (text(id_file, &tgt) == r.file || self.cs.nested_here(&tgt, &r.file))
                {
                    let lexical_call = if c.recv.is_empty() {
                        !has_ext(&r.file, ".rs") || text(owner, &tgt).is_empty()
                    } else {
                        is_self
                            && !has_ext(&r.file, ".go")
                            && !text(owner, &tgt).is_empty()
                            && text(owner, &tgt) == self_class()
                    };
                    if lexical_call {
                        conf = Confidence::EXTRACTED;
                    }
                }
                // D-1240: a call from a method of a PHP anonymous class (see `php_calls`).
                if has_ext(&r.file, ".php")
                    && self_recv(&c.recv).is_some()
                    && self
                        .no_recursion
                        .contains(format!("{}\0{}\0anon", c.caller_id, c.callee).as_str())
                {
                    conf = Confidence::INFERRED;
                }
                let score = if macro_arg
                    || ind && has_ext(&r.file, ".py")
                    || conf == Confidence::INFERRED && equal_fold(lang_ext(&r.file), ".cs")
                {
                    0.85
                } else {
                    0.0
                };
                if kt_ref {
                    late.push(Edge {
                        source: c.caller_id.into(),
                        target: tgt.into(),
                        relation,
                        confidence: conf,
                        confidence_score: 0.85,
                        source_file: rf,
                        source_location: c.loc,
                        context: "function_reference",
                        ..Edge::default()
                    });
                    continue;
                }
                if !kt_calls.is_empty() {
                    kt_called.insert(k2(&c.caller_id, &tgt));
                }
                // D-127: `new X(args)` also calls the constructor of X the arguments fit.
                let ctor = argc
                    .filter(|_| {
                        equal_fold(lang_ext(&r.file), ".cs")
                            && (c.recv == "new" || c.recv.starts_with("new "))
                    })
                    .map(|n| self.cs.ctor(&tgt, n))
                    .filter(|id| !id.is_empty());
                if let Some(id) = ctor {
                    add(
                        &mut edges,
                        Edge {
                            source: (&c.caller_id).into(),
                            target: id.into(),
                            relation: Relation::CALLS,
                            confidence: conf,
                            source_file: rf,
                            source_location: c.loc,
                            confidence_score: score,
                            ..Edge::default()
                        },
                    );
                }
                // upstream writes `macro_argument_call` for a target in the caller's file only
                let macro_arg = macro_arg && text(id_file, &tgt) == r.file;
                // a zig call into another file is `call`; `link_context` gives the others none
                let zig_cross = has_ext(&r.file, ".zig") && text(id_file, &tgt) != r.file;
                let e = Edge {
                    source: c.caller_id.into(),
                    target: tgt.into(),
                    relation,
                    confidence: conf,
                    source_file: rf,
                    source_location: c.loc,
                    context: if prop {
                        "property_read"
                    } else if ind && has_ext(&r.file, ".go") {
                        go_context
                    } else if ind && c.recv.is_empty() {
                        "argument"
                    } else if ind {
                        "collection"
                    } else if macro_arg {
                        "macro_argument_call"
                    } else if zig_cross || super::cobol::is_cobol(&r.file) {
                        "call" // a COBOL `CALL`; a `PERFORM` has none (`link_context`)
                    } else {
                        ""
                    },
                    confidence_score: score,
                    ..Edge::default()
                };
                if has_values && ind {
                    late.push(e);
                    continue;
                }
                if has_values {
                    called.insert((e.source, e.target));
                }
                add(&mut edges, e);
            }
            if has_values {
                let calls = late.iter().filter(|e| e.relation == Relation::CALLS);
                called.extend(calls.map(|e| (e.source, e.target)));
                late.retain(|e| {
                    e.relation == Relation::CALLS || !called.contains(&(e.source, e.target))
                });
            }
            for e in late {
                // D-566: one edge for a pair, the call.
                if e.context == "function_reference" && !kt_called.insert(k2(&e.source, &e.target))
                {
                    continue;
                }
                add(&mut edges, e);
            }
        }
        edges
    }
}

/// The traits that give a method by `impls`, as many as one call tries.
fn rs_traits<'i>(impls: impl Iterator<Item = &'i RsImpl>) -> impl Iterator<Item = &'i str> {
    let mut seen = HashSet::default();
    (impls.map(|i| i.of.as_str()))
        .filter(move |of| !of.is_empty() && seen.insert(*of))
        .take(MAX_NAMESAKES)
}

/// ponytail: D-1390, what the search for one call passes: the types that a Go type embeds, the
/// bases of a class, and the overloads of a Kotlin method. Past it the call has no target, or the
/// one that its name alone gives. A table of the methods of each type if real code needs more.
pub(super) const MAX_TRIED: usize = 256;

/// ponytail: D-1390, the imports of one name in a Python file (the last ones, which bind it) and
/// the traits that give a Rust type one method: each call or reference reads them all. Keep the
/// answer for each name if real code needs more.
const MAX_NAMESAKES: usize = 32;

/// ponytail: D-1390, the methods that the PHP classes of the corpus take from traits: each is an
/// entry per class. Past it a class takes none. Look in the traits for each call if real code
/// needs more.
const MAX_TRAIT_METHODS: usize = 1 << 20;

/// The passes of [`resolve_all`] that may give results new ids.
const MAX_ROUNDS: usize = 16;

/// Go `impPart` (`resolve.go:1048`): how many import edges [`resolve_parts`] puts in one part.
pub(crate) const IMP_PART: usize = 4096;

/// Go `mdExts`: the markdown suffixes a link target may resolve to in the corpus.
const MD_EXTS: [&str; 4] = [".md", ".mdx", ".qmd", ".markdown"];

/// Go `mdCodeSymbol`: the identifier shape a backtick span must have to name a definition. D-158:
/// `\` also separates (no leading one) and one trailing `()` is allowed.
static MD_CODE_SYMBOL: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::must_compile(
        r"^[A-Za-z_][A-Za-z0-9_]*(?:(?:::|\.|\\)[A-Za-z_][A-Za-z0-9_]*)*(?:\(\))?$",
    )
});

/// Upstream `_MD_PATH_MENTION_RE` (#872): `src/mod.py::Widget::render`, a file and a chain of names.
static MD_PATH_MENTION: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::must_compile(
        r"^([A-Za-z0-9_./\-]+\.[A-Za-z0-9]+)::([A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)*)(?:\(\))?$",
    )
});

/// Go `mdCodeSep`: splits a qualified code span into its segments.
static MD_CODE_SEP: LazyLock<Regexp> = LazyLock::new(|| Regexp::must_compile(r"::|\.|\\"));

/// Upstream `_LANGUAGE_BUILTIN_GLOBALS` (`extractors/base.py`): names a bare code span never binds,
/// and a bare JS/TS call binds in another file only through an import (D-224).
pub(crate) const MD_BUILTIN_GLOBALS: &[&str] = &[
    "String",
    "Number",
    "Boolean",
    "Object",
    "Array",
    "Symbol",
    "BigInt",
    "Date",
    "RegExp",
    "Error",
    "TypeError",
    "RangeError",
    "SyntaxError",
    "ReferenceError",
    "EvalError",
    "URIError",
    "Promise",
    "Map",
    "Set",
    "WeakMap",
    "WeakSet",
    "JSON",
    "Math",
    "Reflect",
    "Proxy",
    "Intl",
    "parseInt",
    "parseFloat",
    "isNaN",
    "isFinite",
    "encodeURIComponent",
    "decodeURIComponent",
    "encodeURI",
    "decodeURI",
    "URL",
    "URLSearchParams",
    "FormData",
    "Blob",
    "File",
    "Headers",
    "Request",
    "Response",
    "AbortController",
    "AbortSignal",
    "TextEncoder",
    "TextDecoder",
    "console",
    "str",
    "int",
    "float",
    "bool",
    "list",
    "dict",
    "set",
    "tuple",
    "bytes",
    "len",
    "range",
    "enumerate",
    "zip",
    "map",
    "filter",
    "sum",
    "min",
    "max",
    "print",
    "open",
    "isinstance",
    "type",
    "super",
    "sorted",
    "reversed",
    "any",
    "all",
    "abs",
    "round",
    "next",
    "iter",
    "hash",
    "id",
    "repr",
    "callable",
    "getattr",
    "setattr",
    "hasattr",
    "delattr",
    "vars",
    "dir",
    "Int",
    "Int8",
    "Int16",
    "Int32",
    "Int64",
    "UInt",
    "UInt8",
    "UInt16",
    "UInt32",
    "UInt64",
    "Double",
    "Float",
    "Bool",
    "Character",
    "Sendable",
    "Codable",
    "Decodable",
    "Encodable",
    "Equatable",
    "Hashable",
    "Identifiable",
    "Comparable",
    "CaseIterable",
    "RawRepresentable",
    "CustomStringConvertible",
    "CustomDebugStringConvertible",
    "AnyObject",
    "LocalizedError",
    "Data",
    "UUID",
    "Decimal",
    "Calendar",
    "Locale",
    "TimeZone",
    "Bundle",
    "IndexPath",
    "IndexSet",
    "NotificationCenter",
    "UserDefaults",
    "FileManager",
    "URLSession",
    "URLRequest",
    "URLComponents",
    "JSONDecoder",
    "JSONEncoder",
    "DateFormatter",
    "NumberFormatter",
    "ISO8601DateFormatter",
    "NSObject",
    "NSString",
    "NSError",
    "NSLock",
    "NSAttributedString",
    "DispatchQueue",
    "DispatchGroup",
    "OperationQueue",
    "RunLoop",
    "View",
    "Color",
    "Font",
];

/// #926: the global functions of Lua 5.1 to 5.4 and LuaJIT.
const LUA_BUILTINS: &[&str] = &[
    "assert",
    "collectgarbage",
    "dofile",
    "error",
    "getfenv",
    "getmetatable",
    "ipairs",
    "load",
    "loadfile",
    "loadstring",
    "module",
    "next",
    "pairs",
    "pcall",
    "print",
    "rawequal",
    "rawget",
    "rawlen",
    "rawset",
    "require",
    "select",
    "setfenv",
    "setmetatable",
    "tonumber",
    "tostring",
    "type",
    "unpack",
    "warn",
    "xpcall",
];

/// A name a prose word cannot be: snake_case, camelCase, or (in Go, which exports by case)
/// PascalCase.
fn distinct_identifier(name: &str, file: &str) -> bool {
    let mut cs = name.chars();
    let first = cs.next().unwrap_or('_');
    let lower = |c| gostd::unicode::category("Ll").is_some_and(|t| gostd::unicode::is(t, c));
    name.trim_start_matches('_').contains('_')
        || (lower(first) && cs.any(gostd::unicode::is_upper))
        || (has_ext(file, ".go") && gostd::unicode::is_upper(first))
}

/// Upstream `_match_cited_file`: the corpus file a span such as `web/charts.js` names: the path
/// from the document's directory, else as written, else the one corpus file it is a
/// segment-aligned suffix of. An explicit `./` or `../` path stops after the first step.
fn match_cited_file(
    doc: &str,
    cited: &str,
    corpus: &Corpus,
    by_base: &HashMap<String, Vec<&str>>,
) -> Option<String> {
    let rel = path::clean(&path::join(&[&path::dir(doc), cited]));
    if corpus.contains(&rel) {
        return Some(rel);
    }
    if cited.starts_with("./") || cited.starts_with("../") {
        return None;
    }
    if corpus.contains(cited) {
        return Some(cited.to_string());
    }
    let suffix = format!("/{cited}");
    let mut hits = by_base
        .get(path::base(cited).as_str())?
        .iter()
        .filter(|f| f.ends_with(&suffix));
    let one = hits.next()?;
    hits.next().is_none().then(|| (*one).to_string())
}

/// The code nodes and owners a [`MD_PATH_MENTION`] is looked up in.
#[derive(Default)]
struct PathSymbols<'a> {
    /// (file, name) -> ids, those without a def too: they make a name a tie. A value makes none.
    ids: HashMap<(&'a str, &'a str), HashSet<&'a str>>,
    /// contained id -> the ids containing it
    parents: HashMap<&'a str, HashSet<&'a str>>,
}

impl<'a> PathSymbols<'a> {
    fn new(results: &'a [Cow<'_, Result>], value: &HashSet<Text>) -> Self {
        let mut s = Self::default();
        let mut labels: HashMap<&str, &str> = HashMap::default();
        for r in results {
            labels.extend(r.nodes.iter().map(|n| (n.id.as_str(), n.label.as_str())));
            for e in &r.edges {
                if matches!(e.relation, Relation::CONTAINS | Relation::METHOD) {
                    s.parents.entry(&e.target).or_default().insert(&e.source);
                }
            }
        }
        for r in results {
            // A node upstream has no kind for (a Rust field) is no rival of a definition.
            let rust_only: HashSet<&str> = r.rust_only.iter().map(String::as_str).collect();
            for n in &r.nodes {
                if n.file_type != "code"
                    || value.contains(n.id.as_str())
                    || rust_only.contains(n.id.as_str())
                    || crate::model::is_value(&n.attributes)
                    || path::base(&n.source_file) == n.label
                {
                    continue;
                }
                let label = n.label.trim_end_matches("()");
                // The owner is dropped from a function (`Owner.name()`, not the route
                // `GET /a.xml()`) and from a type its owner contains (`Mod::Type`). A field
                // `Type.name` and a namespace `A.B` keep the whole label, which no name matches.
                let owned = |owner: &str| {
                    let mut up = s.parents.get(n.id.as_str()).into_iter().flatten();
                    up.any(|p| labels.get(p) == Some(&owner))
                };
                let name = match label.rfind(['.', ':']) {
                    Some(at)
                        if (label.len() < n.label.len() && !label.contains(['/', ' ']))
                            || owned(label[..at].trim_end_matches(':')) =>
                    {
                        &label[at + 1..]
                    }
                    _ => label,
                };
                let ids = s.ids.entry((&n.source_file, name)).or_default();
                ids.insert(&n.id);
            }
        }
        s
    }

    fn owners(&self, ids: &HashSet<&'a str>) -> HashSet<&'a str> {
        ids.iter()
            .filter_map(|id| self.parents.get(id))
            .flatten()
            .copied()
            .collect()
    }

    /// Upstream `_resolve_chain`: the one node of `file` that `Outer::name` names, each
    /// written owner being the direct owner, or "". A class wins over its own constructor.
    fn resolve<'c>(&self, file: &'c str, chain: &'c str) -> &'a str {
        let named = |n: &'c str| self.ids.get(&(file, n));
        let mut names = chain.rsplit("::");
        // Each node of the last name, with its owners as many levels up as names are read.
        let last = named(names.next().unwrap_or("")).into_iter().flatten();
        let mut ids: Vec<(&str, HashSet<&str>)> =
            last.map(|id| (*id, HashSet::from_iter([*id]))).collect();
        for wanted in names.map(named) {
            ids.retain_mut(|(_, up)| {
                *up = self.owners(up);
                wanted.is_some_and(|w| !up.is_disjoint(w))
            });
        }
        let all: HashSet<&str> = ids.iter().map(|(id, _)| *id).collect();
        ids.retain(|(id, _)| self.owners(&HashSet::from_iter([*id])).is_disjoint(&all));
        match ids[..] {
            [(id, _)] => id,
            _ => "",
        }
    }
}

/// Whether the section chain of a span names evidence for a bare function or method span: a method needs its
/// owner cited; a function needs a distinct identifier, or its file or a sibling definition of
/// its file cited.
fn md_evidence(
    id: &str,
    defs: &HashMap<&str, &Def>,
    of_name: &HashMap<&str, Vec<&Def>>,
    owner: &HashMap<Text, Text>,
    cited_ids: &[&HashSet<String>],
    cited_files: &[&HashSet<String>],
) -> bool {
    let cited = |id: &str| cited_ids.iter().any(|s| s.contains(id));
    let Some(d) = defs.get(id) else {
        return false;
    };
    let o = text(owner, id);
    if defs.contains_key(o) {
        return cited(o);
    }
    // A Go method, or a method whose class sits in its own file: the owner is "dir\0Type".
    if let Some((dir, ty)) = o.split_once('\0') {
        return of_name.get(ty).is_some_and(|ts| {
            ts.iter().any(|t| {
                t.owner.is_empty()
                    && path::dir(&t.file) == dir.trim_end_matches('\x02')
                    && cited(&t.id)
            })
        });
    }
    distinct_identifier(&d.name, &d.file)
        || cited_files.iter().any(|s| s.contains(d.file.as_str()))
        || cited_ids
            .iter()
            .copied()
            .flatten()
            .any(|c| defs.get(c.as_str()).is_some_and(|s| s.file == d.file))
}

/// Go `resolveMarkdown`: the `references` edges of markdown links and backtick symbols, and the
/// `contains` edges of a directory's index.md to the other markdown files there.
fn resolve_markdown(
    results: &[Cow<'_, Result>],
    files: &[String],
    corpus: &Corpus,
    quals: &HashMap<Text, QualSet>,
    sym_defs: [&HashMap<Text, Vec<Text>>; 2],
    value: &HashSet<Text>,
    owner: &HashMap<Text, Text>,
) -> Vec<Edge> {
    let mut out = Vec::new();
    let mut seen_sym: HashSet<String> = HashSet::default(); // FromID\0defID
    let mut declared: HashMap<usize, Vec<String>> = HashMap::default(); // the predicates of `out[i]`
    let mut linked: HashMap<(Text, Text), usize> = HashMap::default(); // a link's place in `out`
    let any = results.iter().any(|r| !r.md_refs.is_empty());
    let defs: HashMap<&str, &Def> = results
        .iter()
        .filter(|_| any)
        .flat_map(|r| &r.defs)
        .map(|d| (d.id.as_str(), d))
        .collect();
    let funcs: HashSet<&str> = results
        .iter()
        .filter(|_| any)
        .flat_map(|r| &r.nodes)
        .filter(|n| n.label.ends_with("()"))
        .map(|n| n.id.as_str())
        .chain(
            results
                .iter()
                .filter(|_| any)
                .flat_map(|r| &r.defs)
                .filter(|d| d.func)
                .map(|d| d.id.as_str()),
        )
        .collect();
    let is_type = |d: &Def| !value.contains(d.id.as_str()) && !funcs.contains(d.id.as_str());
    // The types and the definitions without an owner, by name.
    let mut of_name: HashMap<&str, Vec<&Def>> = HashMap::default();
    for &d in defs.values().filter(|d| d.owner.is_empty() || is_type(d)) {
        of_name.entry(&d.name).or_default().push(d);
    }
    // D-196: a salted page keeps its own id, so a link lands on the page node, not on the
    // plain-id holder (upstream remaps each edge target by its target file).
    let page_ids: HashMap<&str, &str> = results
        .iter()
        .filter_map(|r| r.nodes.first())
        // #535, #707: a file of a folded path has a salted id too.
        .filter(|n| {
            let f = &*n.source_file;
            is_markdown(f) || *n.id == *salt_id(&make_id(&[f]), f)
        })
        .map(|n| (n.source_file.as_str(), n.id.as_str()))
        .collect();
    let mut by_base: HashMap<String, Vec<&str>> = HashMap::default();
    if any {
        for f in corpus.iter() {
            by_base.entry(path::base(f)).or_default().push(f);
        }
    }
    let symbols = LazyCell::new(|| PathSymbols::new(results, value));
    for r in results.iter().filter(|r| !r.md_refs.is_empty()) {
        // First pass (upstream `cited_targets`): what each section names without needing
        // evidence: the files it links or quotes, and the definitions a qualified span, a
        // class or a type names. A bare function or method binds only given such evidence
        // from its own section or one enclosing it (#567, upstream #4804). A markdown
        // result's edges are its heading tree, in line order.
        let parent: HashMap<&str, &str> = r
            .edges
            .iter()
            .map(|e| (e.target.as_str(), e.source.as_str()))
            .collect();
        let sections: Vec<&str> = r
            .md_refs
            .iter()
            .map(|m| {
                let n = r.edges.partition_point(|e| e.source_location.0 <= m.loc.0);
                n.checked_sub(1)
                    .map_or(m.from_id.as_str(), |i| r.edges[i].target.as_str())
            })
            .collect();
        let mut cited_ids: HashMap<&str, HashSet<String>> = HashMap::default();
        let mut cited_files: HashMap<&str, HashSet<String>> = HashMap::default();
        let mut hits: Vec<(String, String, bool)> = Vec::with_capacity(r.md_refs.len());
        for (m, &sec) in r.md_refs.iter().zip(&sections) {
            // #1015: no edge and no evidence here; [`bind_embeds`] binds it.
            if m.embed {
                hits.push((String::new(), String::new(), false));
                continue;
            }
            let tgt = resolve_md_target(&m.file, &m.target, m.wiki, corpus);
            if !tgt.is_empty() {
                // Upstream: a definition cites nothing; its uses do (#4804).
                if !m.definition {
                    cited_files.entry(sec).or_default().insert(tgt.clone());
                }
                hits.push((tgt, String::new(), false));
                continue;
            }
            // #872: `file::Name` names its file and binds only there, with no more evidence.
            // `com.acme.Widget::render` names no file: a type is capitalised, an extension not.
            let path_span = MD_PATH_MENTION.find_string_submatch(&m.target).map(|c| {
                let cited = c[1].unwrap_or("");
                let file = match_cited_file(&m.file, cited, corpus, &by_base);
                (cited, file, c[2].unwrap_or(""))
            });
            if let Some((_, file, names)) = path_span.filter(|(cited, file, _)| {
                file.is_some() || !path::ext(cited)[1..].starts_with(gostd::unicode::is_upper)
            }) {
                let mut id = "";
                if let Some(f) = file {
                    id = symbols.resolve(&f, names);
                    cited_files.entry(sec).or_default().insert(f);
                }
                if !id.is_empty() {
                    cited_ids.entry(sec).or_default().insert(id.to_string());
                }
                hits.push((tgt, id.to_string(), false));
                continue;
            }
            // Not a markdown link: a span quoting a corpus file is evidence, not an edge. A
            // definition that resolves only here cites nothing either.
            if !m.definition
                && m.target.contains('.')
                && let Some(f) = match_cited_file(&m.file, &m.target, corpus, &by_base)
            {
                cited_files.entry(sec).or_default().insert(f);
            }
            // A backtick symbol naming one code definition.
            let sym = m.target.strip_suffix("()").unwrap_or(&m.target);
            let bare = !sym.contains(['.', ':', '\\']);
            let mut id = unique_code_def(&m.target, sym_defs, quals, value);
            if bare && MD_BUILTIN_GLOBALS.contains(&sym) {
                id.clear();
            }
            // D-092: `Type::member` where `Type` is a corpus type binds only a member owned by it,
            // never a free function or another type's def that merely shares the file.
            if let Some(d) = defs.get(id.as_str()) {
                let segs = MD_CODE_SEP.split(sym, -1);
                // The owner comes from the `owner` map (method id -> container id): `Def.owner`
                // is empty for most extractors. The container is a def (its name) or `dir\0Type`.
                let o = text(owner, &id);
                let owner_name = defs.get(o).map_or_else(
                    || o.split_once('\0').map_or("", |(_, ty)| ty),
                    |t| t.name.as_str(),
                );
                if let [.., q, _] = segs.as_slice()
                    && *q != owner_name
                    && *q != d.owner
                    && of_name
                        .get(q)
                        .is_some_and(|ts| ts.iter().any(|t| is_type(t)))
                {
                    id.clear();
                }
            }
            // D-158: a trailing `()` is explicit evidence (upstream pass 1).
            let gated = bare && !m.target.ends_with("()") && funcs.contains(id.as_str());
            if !id.is_empty() && !gated {
                cited_ids.entry(sec).or_default().insert(id.clone());
            }
            hits.push((tgt, id, gated));
        }
        for ((m, (tgt, id, gated)), &sec) in r.md_refs.iter().zip(hits).zip(&sections) {
            // #934 (upstream #4804): a definition links a document; a source file is linked where
            // the definition is used.
            let document = tgt.is_empty() || is_markdown(&tgt);
            if m.cite_only && document || m.definition && !document {
                continue;
            }
            if !tgt.is_empty() {
                let source: Text = (&m.from_id).into();
                // D-158: a source file's node id keeps its extension.
                let target: Text = page_ids
                    .get(tgt.as_str())
                    .map_or_else(
                        || {
                            make_id(&[if is_markdown(&tgt) {
                                no_ext(&tgt)
                            } else {
                                &tgt
                            }])
                        },
                        |id| (*id).to_string(),
                    )
                    .into();
                // One edge per linked page, at its first link, with each predicate declared for
                // it (#872).
                let at = *linked.entry((source, target)).or_insert(out.len());
                if !m.predicate.is_empty() && is_markdown(&tgt) {
                    declared
                        .entry(at)
                        .or_default()
                        .push(format!("{} {}", m.predicate, m.loc));
                }
                if at < out.len() {
                    continue;
                }
                out.push(Edge {
                    source,
                    target,
                    relation: Relation::REFERENCES,
                    confidence: Confidence::EXTRACTED,
                    source_file: file_of(&m.file),
                    source_location: m.loc,
                    ..Edge::default()
                });
                continue;
            }
            // Upstream `_section_chain`: the section and those enclosing it, each once (a
            // repeated heading title can close a loop).
            let mut chain: Vec<&str> = Vec::new();
            let mut next = gated.then_some(sec);
            while let Some(s) = next.filter(|s| !chain.contains(s)) {
                chain.push(s);
                next = parent.get(s).copied();
            }
            let ids: Vec<&HashSet<String>> =
                chain.iter().filter_map(|s| cited_ids.get(s)).collect();
            let files: Vec<&HashSet<String>> =
                chain.iter().filter_map(|s| cited_files.get(s)).collect();
            if id.is_empty()
                || (gated && !md_evidence(&id, &defs, &of_name, owner, &ids, &files))
                || !seen_sym.insert(format!("{}\x00{id}", m.from_id))
            {
                continue;
            }
            out.push(Edge {
                source: (&m.from_id).into(),
                target: id.into(),
                relation: Relation::REFERENCES,
                confidence: Confidence::EXTRACTED,
                source_file: file_of(&m.file),
                source_location: m.loc,
                ..Edge::default()
            });
        }
    }

    for (at, p) in declared {
        out[at].extra.get_or_insert_default().predicates = p.join(" ").into();
    }

    // dir index.md --contains--> each sibling markdown concept in that directory.
    let page_id = |f: &str| {
        page_ids
            .get(f)
            .map_or_else(|| make_id(&[no_ext(f)]), |id| (*id).to_string())
    };
    for f in files {
        if !is_markdown(f) || equal_fold(&stem_name(f), "index") {
            continue;
        }
        let dir = path::dir(f);
        let Some(idx) = MD_EXTS
            .iter()
            .map(|ext| path::join(&[&dir, &format!("index{ext}")]))
            .find(|cand| corpus.contains(cand))
        else {
            continue;
        };
        out.push(Edge {
            source: page_id(&idx).into(),
            target: page_id(f).into(),
            relation: Relation::CONTAINS,
            confidence: Confidence::EXTRACTED,
            source_file: file_of(&idx),
            ..Edge::default()
        });
    }
    out
}

/// Go `qualSet`: the tokens one definition answers to: the path tokens, shared by every
/// definition of its file, and the labels and owner that are its own.
#[derive(Clone, Default)]
struct QualSet {
    path: Option<Arc<HashSet<String>>>,
    own: Vec<String>,
}

impl QualSet {
    fn has(&self, q: &str) -> bool {
        self.path.as_ref().is_some_and(|p| p.contains(q)) || contains(&self.own, q)
    }

    /// graphify-rs-0gc.2: `has` without the path tokens: a JS/TS receiver named like a file or
    /// a directory (`app.get()` next to `app/routes.js`) says nothing about it.
    fn has_own(&self, q: &str) -> bool {
        contains(&self.own, q)
    }
}

/// Go `quals[id].has(q)`: a missing id answers to nothing.
fn qual_has(quals: &HashMap<Text, QualSet>, id: &str, q: &str) -> bool {
    quals.get(id).is_some_and(|s| s.has(q))
}

/// The segments of a path, each with and without its extension.
fn path_tokens(file: &str) -> impl Iterator<Item = &str> {
    file.split('/').flat_map(|seg| [seg, no_ext(seg)])
}

/// Go `defQualifiers`: each code definition id to the tokens a qualified mention may cite it
/// by: the labels of the nodes containing it and the segments of its source path.
fn def_qualifiers(results: &[Cow<'_, Result>]) -> HashMap<Text, QualSet> {
    let mut label: HashMap<&str, &str> = HashMap::default();
    let mut parent: HashMap<&str, &str> = HashMap::default(); // contained id -> containing id
    for r in results {
        for n in &r.nodes {
            label.insert(&n.id, &n.label);
        }
        for e in &r.edges {
            if matches!(e.relation, Relation::CONTAINS | Relation::METHOD) {
                parent.insert(&e.target, &e.source);
            }
        }
    }
    let mut out = HashMap::default();
    for r in results {
        let mut path_toks: Option<Arc<HashSet<String>>> = None;
        let mut file = "";
        for d in &r.defs {
            if path_toks.is_none() || d.file != file {
                file = &d.file;
                let mut s = HashSet::default();
                s.extend(path_tokens(&d.file).map(str::to_string));
                path_toks = Some(Arc::new(s));
            }
            let mut toks = QualSet {
                path: path_toks.clone(),
                own: Vec::new(),
            };
            // Walk the containment chain, bounded so a cyclic edge can't hang.
            let mut id = parent.get(d.id.as_str()).copied().unwrap_or("");
            let mut n = 0;
            while !id.is_empty() && n < 16 {
                let l = label.get(id).copied().unwrap_or("");
                if !l.is_empty() && !contains(&toks.own, l) {
                    toks.own.push(l.to_string());
                }
                id = parent.get(id).copied().unwrap_or("");
                n += 1;
            }
            if !d.owner.is_empty() && !contains(&toks.own, &d.owner) {
                toks.own.push(d.owner.to_string());
            }
            out.insert(d.id, toks);
        }
    }
    out
}

/// Go `selfRecv`: the receivers that name the caller's own instance or type; `true` marks one
/// that starts the lookup at the parent type.
fn self_recv(recv: &str) -> Option<bool> {
    match recv {
        "self" | "this" | "cls" | "$this" | "@self" | "Self" | "static" => Some(false),
        "super" | "super()" | "parent" | "base" => Some(true),
        _ => None,
    }
}

/// #442: whether a call that binds to its own caller is an edge, in `file`. `self_recv` is
/// `None` for a bare call, else whether the receiver is the object itself (not `super`, not
/// another value: those only fell back to the caller by name). The languages are those whose
/// upstream 0.9.126 extractor keeps such a call; Go, Rust, Zig and the rest drop it.
fn keeps_recursion(file: &str, self_recv: Option<bool>, method: bool) -> bool {
    let family = langfamily::of(file);
    if !matches!(
        family,
        "jsts" | "py" | "jvm" | "native" | "dotnet" | "ruby" | "php" | "lua" | "wowtoc" | "julia"
    ) || matches!(lang_ext(file), ".m" | ".mm")
    {
        return false;
    }
    match self_recv {
        // In these a bare name in a method is not the method: it needs `self.` or `this.`
        // (the Ruby extractor records its own bare sends as `self`).
        None => !(method && matches!(family, "py" | "jsts" | "php" | "ruby")),
        // Upstream defers `this.f()` of Java, C# and C++.
        Some(own) => {
            own && !matches!(lang_ext(file), ".java" | ".cs")
                && (family != "native" || lang_ext(file) == ".swift")
        }
    }
}

/// Go `langRecv`: limits a receiver that is a plain identifier in most languages to the one
/// where it is a keyword.
fn lang_recv(recv: &str) -> &'static str {
    match recv {
        "static" | "parent" => ".php",
        "base" => ".cs",
        _ => "",
    }
}

/// Go `recvTail` (`resolve.go:1198`): the last identifier of a receiver (`a.b` is `b`); a
/// receiver ending in anything else (`f()`, `a[0]`) has none. Go scans bytes and reads an invalid
/// UTF-8 byte as U+FFFD, which is no letter or number; a `&str` has none to read.
pub(crate) fn recv_tail(s: &str) -> &str {
    let mut i = s.len();
    for c in s.chars().rev() {
        if c != '_' && !gostd::unicode::is_letter(c) && !gostd::unicode::is_number(c) {
            break;
        }
        i -= c.len_utf8();
    }
    &s[i..]
}

/// D-165: the `dir\0clause` of every Go file, to tell an external test package from a package
/// that is itself named `p_test`.
fn go_clauses(results: &[Cow<'_, Result>]) -> HashSet<String> {
    results
        .iter()
        .filter(|r| !r.go_pkg.is_empty())
        .map(|r| format!("{}\0{}", path::dir(&r.file), r.go_pkg))
        .collect()
}

/// D-165: the directory that keys the types of a file's Go package. An external test package
/// (`package p_test` in a `_test.go` file, beside files of `package p`) shares the directory of
/// `p` but declares types of its own, so its key carries a `\x02` mark; every other file keys by
/// its directory.
fn go_owner_dir(file: &str, pkg: &str, clauses: &HashSet<String>) -> String {
    let dir = path::dir(file);
    let external = file.ends_with("_test.go")
        && pkg
            .strip_suffix("_test")
            .is_some_and(|p| clauses.contains(&format!("{dir}\0{p}")));
    if external { dir + "\x02" } else { dir }
}

/// The id, the owner and the name of a line of `Result::go_generics`.
fn go_generic(line: &str) -> Option<[&str; 3]> {
    let mut p = line.splitn(3, ' ');
    Some([p.next()?, p.next()?, p.next()?])
}

/// Go `defOwners`: each method to the type that owns it: the node containing it, or for a Go
/// method its receiver type within the package directory.
fn def_owners(results: &[Cow<'_, Result>]) -> HashMap<Text, Text> {
    let mut owner: HashMap<Text, Text> = HashMap::default();
    // path without extension, type name -> top-level types of that name, for the owner names
    // only: foo.cpp finds its class in foo.h.
    let mut sibling: HashMap<Key2, Vec<&super::extract::Def>> = HashMap::default();
    for r in results {
        for d in &r.defs {
            if !d.owner.is_empty() {
                sibling.insert(k2(no_ext(&d.file), &d.owner), Vec::new());
                if is_c_family(&d.file) {
                    let primary = super::cpp::cpp_base_name(&d.owner);
                    sibling.insert(k2(no_ext(&d.file), primary), Vec::new());
                }
            }
        }
    }
    for r in results {
        for d in &r.defs {
            if let Some(v) = sibling.get_mut(&k2(no_ext(&d.file), &d.name))
                && is_plain_or_salted(&d.id, &make_id(&[&d.file, &d.name]))
            {
                v.push(d);
            }
        }
    }
    let pkg_of: HashMap<&str, &str> = results
        .iter()
        .map(|r| (r.file.as_str(), r.go_pkg.as_str()))
        .collect();
    let pkg_of = |f: &str| pkg_of.get(f).copied().unwrap_or("");
    let clauses = go_clauses(results);
    for r in results {
        for e in &r.edges {
            // A C# property's `defines` edge owns it too (#340); no other file's does. D-394: a
            // Kotlin enum owns its constants, whose methods see its members.
            if matches!(e.relation, Relation::CONTAINS | Relation::METHOD)
                || (equal_fold(lang_ext(&r.file), ".cs") && e.relation == rel("defines"))
                || (e.relation == Relation::CASE_OF && is_kotlin(&r.file))
            {
                owner.insert(e.target, e.source);
            }
        }
        for d in &r.defs {
            if !d.owner.is_empty() {
                owner.insert(
                    d.id,
                    format!(
                        "{}\x00{}",
                        go_owner_dir(&d.file, pkg_of(&d.file), &clauses),
                        d.owner
                    )
                    .into(),
                );
                let fam = langfamily::of(&d.file);
                let mut found: Vec<Text> = Vec::new();
                let of = |name: &str| {
                    let all = sibling.get(&k2(no_ext(&d.file), name));
                    all.map_or(&[][..], Vec::as_slice)
                };
                let mut types = of(&d.owner);
                // #932: `void Box<int>::f()` with no specialization `Box<int>` is of `Box`.
                if types.is_empty() && is_c_family(&d.file) {
                    types = of(super::cpp::cpp_base_name(&d.owner));
                }
                for s in types {
                    // a forward declaration repeats the id
                    if s.file != d.file
                        && !fam.is_empty()
                        && fam == langfamily::of(&s.file)
                        && !contains(&found, &s.id)
                    {
                        found.push(s.id);
                    }
                }
                if found.len() == 1 {
                    owner.insert(d.id, found[0]);
                }
            } else if is_plain_or_salted(text(&owner, &d.id), &make_id(&[&d.file])) {
                owner.remove(d.id.as_str());
            }
        }
        for [id, of, _] in r.go_generics.iter().filter_map(|g| go_generic(g)) {
            let dir = go_owner_dir(&r.file, &r.go_pkg, &clauses);
            owner.insert(id.into(), format!("{dir}\x00{of}").into());
        }
    }
    owner
}

/// #927: the PHP types by lower-case full name: the id and the file of each.
type PhpTypes = HashMap<String, Vec<(Text, Text)>>;

fn php_types(results: &[Cow<'_, Result>]) -> PhpTypes {
    let mut out = PhpTypes::default();
    for r in (results.iter()).filter(|r| langfamily::of(&r.file) == "php") {
        // The label of a method is `T.m()`. A function declared above a type of its name gives
        // the node of both its label, `f()`.
        let types: HashSet<(&str, &str)> = (r.nodes.iter())
            .map(|n| (n.id.as_str(), n.label.trim_end_matches("()")))
            .collect();
        let is_type = |d: &&Def| !d.func && types.contains(&(d.id.as_str(), d.name.as_str()));
        for d in r.defs.iter().filter(is_type) {
            let at = out.entry(php_full_name(d)).or_default();
            if !at.contains(&(d.id, d.file)) {
                at.push((d.id, d.file));
            }
        }
    }
    out
}

/// The lower-case full name of a PHP type or function.
fn php_full_name(d: &Def) -> String {
    let full = to_lower(&format!("{}\\{}", d.mods, d.name));
    full.trim_start_matches('\\').to_string()
}

/// #927: `results` without the defs of each PHP type (its methods too) and function that is
/// declared only under a condition (`if (!class_exists('A')) { class A {} }`) while another file
/// declares one of that full name outright: that one is meant. `None` when there is none.
fn php_without_stubs<'a>(results: &[Cow<'a, Result>]) -> Option<Vec<Cow<'a, Result>>> {
    let php = || results.iter().filter(|r| langfamily::of(&r.file) == "php");
    if !php().any(|r| r.defs.iter().any(|d| d.inner)) {
        return None;
    }
    // A method has no namespace: `T.m()` is no type or function `m`.
    let (mut real, mut real_ids) = (HashSet::default(), HashSet::default());
    for r in php() {
        let members: HashSet<Text> = (r.edges.iter())
            .filter(|e| e.relation == Relation::METHOD)
            .map(|e| e.target)
            .collect();
        for d in (r.defs.iter()).filter(|d| !d.inner && !members.contains(&d.id)) {
            real.insert((d.func, php_full_name(d)));
            real_ids.insert(d.id);
        }
    }
    let mut stubs: HashSet<Text> = php()
        .flat_map(|r| &r.defs)
        .filter(|d| d.inner && !real_ids.contains(&d.id))
        .filter(|d| real.contains(&(d.func, php_full_name(d))))
        .map(|d| d.id)
        .collect();
    if stubs.is_empty() {
        return None;
    }
    let methods: Vec<Text> = php()
        .flat_map(|r| &r.edges)
        .filter(|e| e.relation == Relation::METHOD && stubs.contains(&e.source))
        .map(|e| e.target)
        .collect();
    stubs.extend(methods);
    let mut out = results.to_vec();
    for r in &mut out {
        if r.defs.iter().any(|d| stubs.contains(&d.id)) {
            r.to_mut().defs.retain(|d| !stubs.contains(&d.id));
        }
    }
    Some(out)
}

/// #927: the types of the full name `name`, a leading `\\` aside; those of `file` when it has one.
fn php_class(types: &PhpTypes, name: &str, file: &str) -> Vec<Text> {
    let all = types
        .get(&to_lower(name.trim_start_matches('\\')))
        .map_or(&[][..], Vec::as_slice);
    let own = |own: bool| {
        let ids = all.iter().filter(|(_, f)| !own || f == file);
        ids.map(|(id, _)| *id).collect::<Vec<_>>()
    };
    let here = own(true);
    if here.is_empty() { own(false) } else { here }
}

/// The last segment of a PHP name.
fn php_last(name: &str) -> &str {
    name.rsplit('\\').next().unwrap_or(name)
}

/// 0gc.95 (D-144): a PHP type has the methods of the traits it uses (nearest `use` first,
/// through traits that use traits) unless it declares the name itself, so `$this->m()` finds them
/// before the parent's. Two traits on one level that declare a name leave both: a tie.
fn php_trait_methods<'m>(
    methods: &'m NamesIn,
    traits: &'m HashMap<String, Vec<String>>,
) -> Vec<(&'m str, &'m str, Vec<Text>)> {
    let mut add: Vec<(&str, &str, Vec<Text>)> = Vec::new();
    // The classes that take the most come last: they are the ones to go without.
    let mut users: Vec<_> = traits.iter().collect();
    users.sort_by_cached_key(|(cls, used)| {
        let of = used.iter().filter_map(|t| methods.get(t.as_str()));
        (of.map(HashMap::len).sum::<usize>(), *cls)
    });
    for (cls, used) in users {
        if add.len() >= MAX_TRAIT_METHODS {
            break;
        }
        let mut seen: HashSet<&str> = HashSet::from_iter([cls.as_str()]);
        let mut level: Vec<&str> = used.iter().map(String::as_str).collect();
        let names = |t: &str| methods.get(t).into_iter().flatten();
        let mut got: HashSet<&str> = names(cls).map(|(n, _)| n.as_str()).collect();
        // Bounded so a cyclic `use` chain can't hang.
        for _ in 0..16 {
            level.retain(|t| seen.insert(t));
            if level.is_empty() {
                break;
            }
            let mut found: HashMap<&str, Vec<Text>> = HashMap::default();
            for t in &level {
                for (n, ids) in names(t).filter(|(n, _)| !got.contains(n.as_str())) {
                    found.entry(n).or_default().extend_from_slice(ids);
                }
            }
            let mut next: Vec<&str> = Vec::new();
            for (n, v) in found {
                got.insert(n);
                add.push((cls.as_str(), n, v));
            }
            for t in &level {
                next.extend(traits.get(*t).into_iter().flatten().map(String::as_str));
            }
            level = next;
        }
    }
    add
}

/// The path of a Python file without its extension.
fn py_stem(file: &str) -> Option<&str> {
    has_ext(file, ".py").then(|| no_ext(file))
}

/// Whether `file` is the `__init__.py` of a package.
fn is_py_init(file: &str) -> bool {
    py_stem(file).is_some_and(|s| path::base(s) == "__init__")
}

/// Go `noExt`: the path without its extension.
fn no_ext(file: &str) -> &str {
    file.strip_suffix(path::ext(file)).unwrap_or(file)
}

/// #491 (upstream `_resolve_typescript_member_calls` `_field_type`): the type of `field` (`k`:
/// `i` instance, `s` static) in the bases of `cls`, depth first, at most 8 levels, and the class
/// that declares it. As upstream, the walk goes only through bases that type some field.
fn ts_base_field<'m>(
    fields: &'m HashMap<String, String>,
    supers: &'m HashMap<String, Vec<String>>,
    cls: &str,
    k: &str,
    field: &str,
) -> Option<(&'m str, &'m str)> {
    // A base read once at a depth has nothing the second time: many ways can lead to it.
    let mut seen = HashSet::default();
    let bases = |c: &str, depth: u32| {
        ids(supers, c)
            .iter()
            .rev()
            .map(move |b| (b.as_str(), depth))
    };
    let mut todo: Vec<(&str, u32)> = bases(cls, 1).collect();
    while let Some((b, depth)) = todo.pop() {
        if !seen.insert((b, depth)) || !fields.contains_key(&format!("{b}\0{k}")) {
            continue;
        }
        if let Some(t) = fields.get(&format!("{b}\0{k}\0{field}")) {
            return Some((t, b));
        }
        if depth < 8 {
            todo.extend(bases(b, depth + 1));
        }
    }
    None
}

/// Go `selfTarget` (`resolve.go:1269`): binds a self/this call made from a method of type `cls`:
/// the method of that name on `cls`, else on the nearest ancestor reached over resolved
/// inherits edges. A super call starts at the parents. It returns "" on a tie or when the chain
/// passes a base outside the corpus. `methods` is keyed `class + "\0" + name`.
pub(crate) fn self_target(
    cls: &str,
    name: &str,
    super_call: bool,
    methods: &NamesIn,
    supers: &HashMap<String, Vec<String>>,
    open_super: &HashSet<String>,
    sets: [&HashSet<Text>; 2],
) -> String {
    let fits = |_: &str| true;
    self_target_where(
        cls, name, super_call, methods, supers, open_super, sets, &fits,
    )
}

/// [`self_target`] over the methods `fits` holds for.
#[allow(clippy::too_many_arguments)]
fn self_target_where(
    cls: &str,
    name: &str,
    super_call: bool,
    methods: &NamesIn,
    supers: &HashMap<String, Vec<String>>,
    open_super: &HashSet<String>,
    [nested, stubs]: [&HashSet<Text>; 2],
    fits: &dyn Fn(&str) -> bool,
) -> String {
    let mut level: Vec<&str> = vec![cls];
    // Each class once, or a cyclic chain fans out per level.
    let mut seen: HashSet<&str> = HashSet::from_iter([cls]);
    // Bounded so a cyclic inherits chain can't hang.
    let mut depth = 0;
    let mut stub = String::new();
    while !cls.is_empty() && !level.is_empty() && depth < 16 {
        let mut hits: Vec<Text> = Vec::new();
        for c in &level {
            for id in ids2(methods, c, name) {
                if !contains(&hits, id) && fits(id) {
                    hits.push(*id);
                }
            }
        }
        if super_call && depth == 0 {
            hits.clear();
        }
        // D-235: an ordinary member before a nested or conditional one of a sibling base, and any
        // before one under `if TYPE_CHECKING:`, which is taken when nothing else is found.
        if stub.is_empty() {
            stub = unique(&hits, |id| stubs.contains(id));
        }
        hits.retain(|id| !stubs.contains(id));
        if hits.len() > 1 {
            let plain = keep(&hits, |id| !nested.contains(id));
            if plain.len() == 1 {
                hits = plain;
            }
        }
        if hits.len() == 1 {
            return hits[0].to_string();
        }
        if hits.len() > 1 {
            return String::new();
        }
        let mut next: Vec<&str> = Vec::new();
        for c in &level {
            if open_super.contains(*c) {
                return stub;
            }
            for p in ids(supers, c) {
                if seen.len() > MAX_TRIED {
                    return stub;
                }
                if seen.insert(p) {
                    next.push(p);
                }
            }
        }
        level = next;
        depth += 1;
    }
    stub
}

/// D-1230: every link that can bring a method of one type into another, for the bare calls of
/// Java, Scala, C++ and Swift: `supers`, interfaces, self types, the base edges that an extractor
/// wrote itself, and an enum of its constant.
fn related_supers<'s>(
    results: &[Cow<'_, Result>],
    supers: &'s HashMap<String, Vec<String>>,
    inherit: &[Edge],
) -> Cow<'s, HashMap<String, Vec<String>>> {
    let mut out = Cow::Borrowed(supers);
    let walked = |file: &str| {
        matches!(
            lang_ext(file),
            ".java"
                | ".scala"
                | ".swift"
                | ".cpp"
                | ".cc"
                | ".cxx"
                | ".hpp"
                | ".h"
                | ".cu"
                | ".cuh"
        )
    };
    let mut link = |from: &str, to: &str| {
        // A link twice is harmless; looking for it is quadratic on wide bases.
        let v = out.to_mut().entry(from.to_string()).or_default();
        v.push(to.to_string());
    };
    let base = |e: &Edge| {
        matches!(
            e.relation.as_str(),
            "implements" | "mixes_in" | "requires" | "inherits"
        )
    };
    for e in inherit {
        if base(e) && walked(e.source_file.as_str()) {
            link(&e.source, &e.target);
        }
    }
    for r in results.iter().filter(|r| walked(&r.file)) {
        for e in &r.edges {
            if base(e) {
                link(&e.source, &e.target);
            } else if e.relation == Relation::CASE_OF {
                link(&e.target, &e.source);
            }
        }
    }
    out
}

/// D-1230: the other Swift nodes of each type name (a type and its extensions, or two types
/// that share a name). They only keep a call: no target is chosen through them.
fn swift_same_name(results: &[Cow<'_, Result>]) -> HashMap<String, Vec<String>> {
    let mut swift: HashMap<&str, Vec<&str>> = HashMap::default();
    for r in results.iter().filter(|r| has_ext(&r.file, ".swift")) {
        for n in (r.nodes.iter()).filter(|n| !n.label.ends_with("()")) {
            let v = swift.entry(&n.label).or_default();
            // ponytail: 16 nodes of one name.
            if v.len() < 16 && !v.contains(&n.id.as_str()) {
                v.push(&n.id);
            }
        }
    }
    let mut out: HashMap<String, Vec<String>> = HashMap::default();
    for ids in swift.values().filter(|v| v.len() > 1) {
        for a in ids {
            let others = ids.iter().filter(|b| *b != a).map(|b| b.to_string());
            out.entry(a.to_string()).or_default().extend(others);
        }
    }
    out
}

/// D-1230: the functions of a file by id, the labels of its nodes, and the last two segments of
/// each import, where a type that `import static`, `using static` or `import Obj._` names is.
struct FileNames<'r> {
    fns: HashSet<&'r str>,
    labels: HashMap<&'r str, &'r str>,
    imported: HashSet<&'r str>,
    /// The definitions written with a qualifier, out of their class.
    outline: HashSet<&'r str>,
}

fn file_names_of(r: &Result) -> FileNames<'_> {
    let mut names = FileNames {
        fns: HashSet::default(),
        labels: HashMap::default(),
        imported: HashSet::default(),
        outline: (r.defs.iter())
            .filter(|d| !d.owner.is_empty())
            .map(|d| d.id.as_str())
            .collect(),
    };
    for n in &r.nodes {
        names.labels.insert(&n.id, &n.label);
        if n.label.ends_with("()") {
            names.fns.insert(&n.id);
        }
    }
    let tagged =
        (r.java_ovl.iter()).filter_map(|s| s.strip_prefix("w ").or_else(|| s.strip_prefix("i ")));
    for spec in r.imps.iter().map(|i| i.spec.as_str()).chain(tagged) {
        let spec = spec.trim_end_matches(['*', '_', '.']);
        names.imported.extend(spec.rsplit('.').take(2));
    }
    names
}

/// graphify-rs-0gc.25: the class `cls` and every base reached over resolved inherits and
/// implements edges, when one of them has a base outside the corpus; `None` when none has.
fn open_jvm_chain<'a>(
    cls: &'a str,
    supers: &'a HashMap<String, Vec<String>>,
    open_super: &HashSet<String>,
) -> Option<HashSet<&'a str>> {
    if cls.is_empty() {
        return None;
    }
    let mut seen: HashSet<&str> = HashSet::from_iter([cls]);
    let mut level = vec![cls];
    let mut open = false;
    // Bounded so a cyclic inherits chain can't hang.
    for _ in 0..16 {
        let mut next = Vec::new();
        for c in &level {
            open |= open_super.contains(*c);
            for p in ids(supers, c) {
                if seen.len() > MAX_TRIED {
                    return Some(seen);
                }
                if seen.insert(p) {
                    next.push(p.as_str());
                }
            }
        }
        if next.is_empty() {
            break;
        }
        level = next;
    }
    open.then_some(seen)
}

/// Go `keep` (`resolve.go:1309`): the ids `pred` holds for, in order.
pub(crate) fn keep<T: AsRef<str> + Clone>(ids: &[T], pred: impl Fn(&str) -> bool) -> Vec<T> {
    let ids = ids.iter().filter(|id| pred(id.as_ref()));
    ids.cloned().collect()
}

/// Go `uniqueCodeDef`: the one code definition a backtick span names, or "" when the span is
/// no identifier or zero or several definitions match. D-158: a trailing `()` is dropped;
/// `Type::class` and `Type::UPPER` (a constant, no `()`) name no definition; a `\` span that
/// matches nothing retries without its leading qualifiers (a namespace the files do not spell).
/// D-235: the second index is asked only when no definition of the first matches.
fn unique_code_def(
    sym: &str,
    index: [&HashMap<Text, Vec<Text>>; 2],
    quals: &HashMap<Text, QualSet>,
    value: &HashSet<Text>,
) -> String {
    if !MD_CODE_SYMBOL.match_string(sym) {
        return String::new();
    }
    let call = sym.ends_with("()");
    let sym = sym.strip_suffix("()").unwrap_or(sym);
    let segs = MD_CODE_SEP.split(sym, -1);
    let Some((name, prefix)) = segs.split_last() else {
        return String::new();
    };
    let is_const = |n: &str| n == "class" || n.bytes().all(|b| !b.is_ascii_lowercase());
    if !call && sym.contains("::") && is_const(name) {
        return String::new();
    }
    // The first qualifier from which on `id` answers to all. A `\` span may start at any of them,
    // the earliest that a definition answers to.
    let from =
        |id: &str| (prefix.iter().rposition(|q| !qual_has(quals, id, q))).map_or(0, |i| i + 1);
    let last = if sym.contains('\\') { prefix.len() } else { 0 };
    let mut best = ((last + 1, 0), "");
    for (k, index) in index.into_iter().enumerate() {
        for id in ids(index, name).iter().filter(|id| !value.contains(*id)) {
            let at = (from(id), k);
            if at <= best.0 {
                // Several definitions match equally: none is meant.
                best = (at, if at == best.0 { "" } else { id });
            }
        }
    }
    best.1.to_string()
}

/// Go `resolveMDTarget` (`resolve.go:1356`): the corpus file a markdown link target names (an
/// `#anchor` dropped; a leading `/` from the corpus root, else from the linking file's
/// directory; the target as written, then each markdown extension; then the same with the
/// target `%`-unescaped), or "" for an external, in-page or off-corpus target.
pub(crate) fn resolve_md_target(
    from_file: &str,
    target: &str,
    wiki: bool,
    corpus: &Corpus,
) -> String {
    let target = target.find('#').map_or(target, |i| &target[..i]); // drop in-page anchor
    if target.is_empty() || is_external_link(target) {
        return String::new();
    }
    // Raw first so literal %XX note names (and wikilinks) stay verbatim.
    let hit = lookup_md(from_file, target, corpus);
    if !hit.is_empty() {
        return hit;
    }
    if let Ok(u) = gostd::url::path_unescape(target)
        && u != target.as_bytes()
    {
        let hit = lookup_md(from_file, &crate::detect::go_lossy(&u), corpus);
        if !hit.is_empty() {
            return hit;
        }
    }
    if wiki {
        return lookup_vault(target, corpus);
    }
    String::new()
}

/// D-158 (upstream `_match_cited_file_any_form`): the corpus file a wikilink names anywhere in
/// the vault: a path that ends with the target, with or without a markdown extension. Ties go
/// to the shallowest path, then the first in byte order. Upstream's retry without the scan
/// root's own leading folders (#4559) is left out: the corpus does not carry the root name.
fn lookup_vault(target: &str, corpus: &Corpus) -> String {
    let t = path::clean(target.trim_start_matches('/'));
    let sfx = format!("/{t}");
    (corpus.named(&path::base(&t)).iter())
        .filter(|f| {
            let stem = if is_markdown(f) { no_ext(f) } else { f };
            [f.as_str(), stem]
                .iter()
                .any(|c| *c == t || c.ends_with(&sfx))
        })
        .min_by_key(|f| (f.matches('/').count(), *f))
        .map_or_else(String::new, |f| f.to_string())
}

/// Go `lookupMD`.
fn lookup_md(from_file: &str, target: &str, corpus: &Corpus) -> String {
    let base = match target.strip_prefix('/') {
        Some(t) => path::clean(t),
        None => path::clean(&path::join(&[&path::dir(from_file), target])),
    };
    if corpus.contains(&base) {
        return base;
    }
    for ext in MD_EXTS {
        let t = format!("{base}{ext}");
        if corpus.contains(&t) {
            return t;
        }
    }
    String::new()
}

/// #1015 (upstream `add_image_link`, `image_file_nodes`): a `references` edge from a page to
/// each `image` node of a file it embeds. With no such node there is no edge and no stub.
pub(crate) fn bind_embeds(embeds: &[MdRef], nodes: &[Vec<Node>], edges: &mut Vec<Vec<Edge>>) {
    if embeds.is_empty() {
        return;
    }
    let mut images: HashMap<&str, Vec<&str>> = HashMap::default();
    for n in nodes.iter().flatten().filter(|n| n.file_type == "image") {
        images.entry(&n.source_file).or_default().push(&n.id);
    }
    // The page's id in the graph: `m.from_id` is the plain id, which another node holds when
    // `idsalt` salted the page in its own copy of the results.
    let pages: HashMap<&str, &str> = nodes
        .iter()
        .flatten()
        .filter(|n| n.attributes.get(NODE_KIND).is_some_and(|k| k == "page"))
        .map(|n| (n.source_file.as_str(), n.id.as_str()))
        .collect();
    let corpus = Corpus {
        files: images.keys().map(|f| f.to_string()).collect(),
        ..Corpus::default()
    };
    let mut linked: HashSet<(&str, &str)> = edges
        .iter()
        .flatten()
        .map(|e| (e.source.as_str(), e.target.as_str()))
        .collect();
    let mut out = Vec::new();
    for m in embeds {
        let Some(&page) = pages.get(m.file.as_str()) else {
            continue;
        };
        let file = resolve_md_target(&m.file, &m.target, false, &corpus);
        for &id in images.get(file.as_str()).into_iter().flatten() {
            if page != id && linked.insert((page, id)) {
                out.push(Edge {
                    source: page.into(),
                    target: id.into(),
                    relation: Relation::REFERENCES,
                    confidence: Confidence::EXTRACTED,
                    source_file: file_of(&m.file),
                    source_location: m.loc,
                    ..Edge::default()
                });
            }
        }
    }
    edges.push(out);
}

/// Go `isExternalLink`.
fn is_external_link(target: &str) -> bool {
    let lower = to_lower(target);
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")
}

/// Go `isMarkdown`.
pub(super) fn is_markdown(p: &str) -> bool {
    MD_EXTS.iter().any(|ext| equal_fold(lang_ext(p), ext))
}

/// Go `stemName` (and `defStem`): a file's base name without its extension.
fn stem_name(p: &str) -> String {
    no_ext(&path::base(p)).to_string()
}

/// D-235: what a dotted Python name is.
#[derive(Clone, PartialEq)]
enum PyName {
    /// A module of the corpus: its file.
    Module(String),
    /// A definition of the corpus.
    Def(String),
    /// A name an import from outside the corpus binds.
    External,
    /// Any other name: a variable, two definitions, no member of its class.
    Unknown,
}

/// D-235: what a name is that several imports bind: the one thing of the corpus they reach, and
/// nothing when they reach two.
fn agreed(hits: Vec<PyName>) -> PyName {
    let unknown = hits.contains(&PyName::Unknown);
    let mut found = (hits.into_iter()).filter(|n| !matches!(n, PyName::External | PyName::Unknown));
    match found.next() {
        Some(first) if found.all(|n| n == first) => first,
        None if !unknown => PyName::External,
        _ => PyName::Unknown,
    }
}

/// The texts `pySymbol` and `resolveImportGuided` read.
#[derive(Clone, Copy)]
struct Py<'a> {
    corpus: &'a Corpus,
    local: &'a NamesIn,
    owner: &'a HashMap<Text, Text>,
    /// file, name -> the module-level from-imports of the name, in order
    reexports: &'a HashMap<Key2, Vec<&'a ImportAlias>>,
    /// D-366: file, name -> the from-imports of the name in function and class bodies of the
    /// file, each once and at most [`MAX_NAMESAKES`].
    in_body: &'a HashMap<Key2, Vec<&'a ImportAlias>>,
    methods: &'a NamesIn,
    nested: &'a HashSet<Text>,
    /// D-235: the classes, by id.
    classes: &'a HashSet<&'a str>,
    /// D-235: file -> its module-level imports.
    imps: &'a HashMap<&'a str, &'a [Imp]>,
    /// file, name -> the plain imports that bind the name
    plain: &'a HashMap<(&'a str, &'a str), Vec<&'a Imp>>,
    /// D-368: (file, name) of each Python module-level name bound once, to an object.
    objects: &'a HashSet<Key2>,
    /// D-366: see [`Py::root_names`].
    root_names: &'a OnceLock<HashSet<String>>,
    /// D-366: file, name, whether for a type -> what [`Py::follow`] found, and whether that is what it
    /// finds on the way from any other name too: no cycle leads back to the name.
    followed: &'a Followed,
    /// D-366: file, name -> what [`Py::bound_elsewhere`] found.
    elsewhere: &'a Mutex<HashMap<Key2, bool>>,
    /// A file -> the modules of its star imports.
    stars: &'a Mutex<HashMap<String, Arc<Vec<String>>>>,
}

/// A name on the way of [`Py::follow`].
struct PyStep<'a> {
    key: Key2,
    /// See [`Py::own_def`].
    own: Option<String>,
    aliases: &'a [&'a ImportAlias],
    /// The imports marked `lost` that are not followed yet.
    rest: std::vec::IntoIter<&'a ImportAlias>,
    lost: u32,
    /// What those imports bind the name to: two things when they differ.
    hits: Vec<String>,
    /// The first place on the way that `hits` rests on.
    low: usize,
    /// How many names were read before this one.
    ring: usize,
}

/// The place of a name that is not on the way.
const NO_PLACE: usize = usize::MAX;

impl<'a> PyStep<'a> {
    /// D-366: the next import that can bind the name. One that the module leaves bound comes
    /// before a definition of its own, and that before the others.
    fn next(&mut self, types: bool) -> Option<&'a ImportAlias> {
        loop {
            let lost = self.lost;
            if let Some(a) = self.rest.next() {
                return Some(a);
            }
            self.lost = match lost {
                0 if self.hits.is_empty() && self.own.is_none() => PY_FALLBACK,
                PY_FALLBACK if self.hits.len() != 1 && types => PY_TYPE_ONLY,
                _ => return None,
            };
            self.hits.clear();
            self.rest = marked(self.aliases, self.lost);
        }
    }
}

impl Py<'_> {
    /// Go `pySymbol`: the one top-level definition `from spec import name` binds in the Python
    /// file `from`, through the names that module itself imports, or "". `mods` remembers the
    /// file of each module.
    fn symbol(
        &self,
        from: &str,
        spec: &str,
        name: &str,
        mods: &mut HashMap<Key2, String>,
    ) -> String {
        self.follow(from, spec, name, true, mods)
    }

    /// D-366: [`Self::symbol`] for `mod.name`: an import under `if TYPE_CHECKING:` binds nothing.
    fn symbol_at_run(
        &self,
        from: &str,
        spec: &str,
        name: &str,
        mods: &mut HashMap<Key2, String>,
    ) -> String {
        self.follow(from, spec, name, false, mods)
    }

    /// The file of the module `spec` that `from` imports, or "", with the memo `mods`.
    fn py_file(&self, from: &str, spec: &str, mods: &mut HashMap<Key2, String>) -> String {
        let key = k2(from, spec);
        if let Some(f) = mods.get(&key) {
            return f.clone();
        }
        let f = resolve_py_module(from, spec, self.corpus);
        mods.insert(key, f.clone());
        f
    }

    /// Follows the imports in a loop, as a chain of them can be long, and reads each name once.
    fn follow(
        &self,
        from: &str,
        spec: &str,
        name: &str,
        types: bool,
        mods: &mut HashMap<Key2, String>,
    ) -> String {
        let f = self.py_file(from, spec, mods);
        if f.is_empty() {
            return String::new();
        }
        let memo = || (self.followed.lock()).unwrap_or_else(PoisonError::into_inner);
        let mut way: Vec<PyStep<'_>> = Vec::new();
        // Each name on the way, by its place, and each one read that rests on a name on the way:
        // what it is, and the first such place.
        let mut seen: HashMap<Key2, (Option<String>, usize)> = HashMap::default();
        // The names of `seen` that are read, and whether each is nothing in any case.
        let mut ring: Vec<(Key2, bool)> = Vec::new();
        let mut key = k2(&f, name);
        loop {
            let aliases = self.reexports.get(&key).map_or(&[][..], Vec::as_slice);
            let mut found = match seen.get(&key) {
                _ if aliases.is_empty() => Some((self.own_def(&key).unwrap_or_default(), NO_PLACE)),
                // A cycle of re-exports names nothing.
                Some((None, at)) => Some((self.own_def(&key).unwrap_or_default(), *at)),
                Some((Some(id), low)) => Some((id.clone(), *low)),
                None => (memo().get(&(key.clone(), types)))
                    .filter(|(_, anywhere)| *anywhere || way.is_empty())
                    .map(|(id, _)| (id.clone(), NO_PLACE)),
            };
            if found.is_none() {
                seen.insert(key.clone(), (None, way.len()));
                way.push(PyStep {
                    own: self.own_def(&key),
                    key,
                    aliases,
                    rest: marked(aliases, 0),
                    lost: 0,
                    hits: Vec::new(),
                    low: NO_PLACE,
                    ring: ring.len(),
                });
            }
            // Each name that has no more imports to follow is found, and so a hit of the one before.
            key = loop {
                let Some(mut top) = way.pop() else {
                    return found.unwrap_or_default().0;
                };
                if let Some((id, low)) = found.take() {
                    top.low = top.low.min(low);
                    if !id.is_empty() && top.hits.len() < 2 && !top.hits.contains(&id) {
                        top.hits.push(id);
                    }
                }
                if let Some(a) = top.next(types) {
                    let f = self.py_file(&top.key[0], &a.spec, mods);
                    way.push(top);
                    if f.is_empty() {
                        continue;
                    }
                    break k2(&f, &a.imported);
                }
                let at = way.len();
                let nothing = top.own.as_ref().is_none_or(String::is_empty);
                let id = match &top.hits[..] {
                    [] => top.own.unwrap_or_default(),
                    [id] => id.clone(),
                    _ => String::new(),
                };
                let nothing = nothing && id.is_empty();
                if top.low < at {
                    seen.insert(top.key.clone(), (Some(id.clone()), top.low));
                    ring.push((top.key, nothing));
                    found = Some((id, top.low));
                    continue;
                }
                // The names of a cycle are each another thing when the search starts elsewhere,
                // unless all are nothing.
                // ponytail: so a search from each name of a cycle reads all of it again.
                seen.remove(&top.key);
                let all = nothing && ring[top.ring..].iter().all(|(_, nothing)| *nothing);
                for (k, _) in ring.drain(top.ring..) {
                    seen.remove(&k);
                    if all {
                        memo().insert((k, types), (String::new(), true));
                    }
                }
                let anywhere = all || top.low == NO_PLACE;
                memo().insert((top.key, types), (id.clone(), anywhere));
                found = Some((id, NO_PLACE));
            };
        }
    }

    /// The one top-level definition of its own that a file has for a name; empty for two.
    fn own_def(&self, [f, name]: &Key2) -> Option<String> {
        // A method or a nested type of that name is not what the import binds.
        let own = ids2(self.local, f, name).iter();
        let mut own = own.filter(|id| text(self.owner, id).is_empty());
        let id = own.next()?;
        Some(own.next().map_or_else(|| id.to_string(), |_| String::new()))
    }

    /// D-366: whether the module `spec`, which has no one definition for `name`, binds the name
    /// to something else, to one of several, or only in a function: no namesake is meant.
    fn bound_elsewhere(&self, from: &str, spec: &str, name: &str) -> bool {
        let (mut from, mut spec, mut name) = (from.to_string(), spec.to_string(), name.to_string());
        let memo = || (self.elsewhere.lock()).unwrap_or_else(PoisonError::into_inner);
        // What the last name of the way is, each name on it is.
        let mut seen: HashSet<Key2> = HashSet::default();
        let elsewhere = loop {
            let Some(f) = self.module(&from, &spec) else {
                break false;
            };
            let key = k2(&f, &name);
            if let Some(&known) = memo().get(&key) {
                break known;
            }
            let all = self.reexports.get(&key).map_or(&[][..], Vec::as_slice);
            let mut live = all.iter().filter(|a| matches!(a.lost, 0 | PY_FALLBACK));
            let Some(a) = live.next() else {
                break !all.is_empty() || self.in_body.contains_key(&key);
            };
            let sub = format!(
                "{}.{}",
                a.spec.strip_suffix('.').unwrap_or(&a.spec),
                a.imported
            );
            // The name is a module, unless a star import of the package can hide it.
            let star = |p: &String| {
                let mut imps = self.imps.get(p.as_str()).into_iter().copied().flatten();
                imps.any(|im| im.from_import && im.names.is_empty())
            };
            let module = self.module(&f, &sub).is_some()
                && !self.module(&f, &a.spec).is_some_and(|p| star(&p));
            if live.next().is_some() || module || !seen.insert(key) {
                break true;
            }
            (from, spec, name) = (f, a.spec.clone(), a.imported.clone());
        };
        memo().extend(seen.into_iter().map(|k| (k, elsewhere)));
        elsewhere
    }

    /// D-235: the file of the module `spec` that the file `from` imports.
    fn module(&self, from: &str, spec: &str) -> Option<String> {
        Some(resolve_py_module(from, spec, self.corpus)).filter(|f| !f.is_empty())
    }

    /// D-235: what `name` is in the module `file`: a definition of its own, what it imports, a
    /// submodule of the package, or a name a star import brings in. `seen` stops a cycle.
    fn attr(&self, file: &str, name: &str, seen: &mut HashSet<Key2>) -> PyName {
        let key = k2(file, name);
        let own = keep(ids2(self.local, file, name), |id| {
            text(self.owner, id).is_empty()
        });
        let def = match own.as_slice() {
            [] => None,
            [id] => Some(PyName::Def(id.to_string())),
            _ => Some(PyName::Unknown),
        };
        if !seen.insert(key.clone()) {
            return def.unwrap_or(PyName::Unknown);
        }
        if def.is_some() || self.reexports.contains_key(&key) {
            // A definition and an import of one name (`except ImportError: class conn`) must agree.
            let as_ = self
                .reexports
                .get(&key)
                .map_or(&[][..], |a| last_of(a))
                .iter();
            // D-366: a name bound again is not what the import names, but still no namesake of a
            // name from outside the corpus.
            let own = def.is_some();
            let from = as_.map(|a| match self.imported(file, a, seen) {
                PyName::Def(_) | PyName::Module(_) if !own && a.lost == PY_REBOUND => {
                    PyName::Unknown
                }
                n => n,
            });
            let plain = self.plain(file, &[name]).into_iter().map(|(n, _)| n);
            return agreed(def.into_iter().chain(from).chain(plain).collect());
        }
        if is_py_init(file)
            && let Some(f) = self.module(file, &format!(".{name}"))
        {
            return PyName::Module(f);
        }
        // ponytail: `__all__` is not read.
        let stars = if name.starts_with('_') {
            Arc::default()
        } else {
            self.star_files(file)
        };
        let hits: Vec<PyName> = (stars.iter())
            .map(|f| self.attr(f, name, seen))
            .filter(|n| *n != PyName::Unknown)
            .collect();
        if hits.is_empty() {
            return PyName::Unknown;
        }
        agreed(hits)
    }

    /// The modules that the star imports of `file` are of, read once. One can come twice: a name
    /// that a module both defines and imports is only its definition at the second look. No later
    /// one differs.
    fn star_files(&self, file: &str) -> Arc<Vec<String>> {
        let read = || {
            let imps = self.imps.get(file).into_iter().copied().flatten();
            let mut times: HashMap<String, u8> = HashMap::default();
            let mut files = Vec::new();
            for im in imps.filter(|im| im.from_import && im.names.is_empty()) {
                if let Some(f) = self.module(file, &im.spec) {
                    let n = times.entry(f.clone()).or_default();
                    if *n < 2 {
                        *n += 1;
                        files.push(f);
                    }
                }
            }
            Arc::new(files)
        };
        let mut all = self.stars.lock().unwrap_or_else(PoisonError::into_inner);
        (all.entry(file.to_string()).or_insert_with(read)).clone()
    }

    /// D-235: what the from-import `a` of the file `from` binds.
    fn imported(&self, from: &str, a: &ImportAlias, seen: &mut HashSet<Key2>) -> PyName {
        let file = self.module(from, &a.spec);
        match file.as_ref().map(|f| self.attr(f, &a.imported, seen)) {
            Some(PyName::Unknown) | None => {
                let stem = a.spec.strip_suffix('.').unwrap_or(&a.spec);
                match self.module(from, &format!("{stem}.{}", a.imported)) {
                    Some(f) => PyName::Module(f),
                    None if file.is_none() => PyName::External,
                    None => PyName::Unknown,
                }
            }
            Some(hit) => hit,
        }
    }

    /// D-235: what the plain imports of the file `from` that bind `segs[0]` make of `segs`: each a
    /// module, and how many of the names it takes. `import a.b` and `import a.c` are one `a`.
    fn plain(&self, from: &str, segs: &[&str]) -> Vec<(PyName, usize)> {
        let imps = self.plain.get(&(from, segs[0])).into_iter().flatten();
        let mut root = false;
        imps.rev()
            .filter(|im| !im.binds.is_empty() || !std::mem::replace(&mut root, true))
            .take(MAX_NAMESAKES)
            // `import a.b` names a, `import a.b as m` names a.b.
            .map(|im| {
                if im.binds.is_empty() {
                    segs[0]
                } else {
                    &im.spec
                }
            })
            .map(|base| {
                // The longest prefix that is a module: a namespace package has no file.
                let hit = (1..=segs.len()).rev().find_map(|k| {
                    let f = self.module(from, &[&[base], &segs[1..k]].concat().join("."))?;
                    Some((PyName::Module(f), k))
                });
                hit.unwrap_or((PyName::External, 1))
            })
            .collect()
    }

    /// D-235: what the imports of `name` in the functions and class bodies of `r` bind, when they
    /// agree; `None` with no such import.
    /// ponytail: which body holds an import is not recorded, so two that differ name nothing.
    fn body_import(&self, r: &Result, name: &str) -> Option<PyName> {
        let all = self.in_body.get(&k2(&r.file, name))?;
        let mut found = (all.iter()).map(|a| self.imported(&r.file, a, &mut HashSet::default()));
        let first = found.next()?;
        Some(if found.all(|n| n == first) {
            first
        } else {
            PyName::Unknown
        })
    }

    /// D-235: the class `name` nested in the class `cls`, or "".
    fn nested_in(&self, cls: &str, name: &str) -> String {
        unique(ids2(self.methods, cls, name), |id| {
            self.nested.contains(id) && self.classes.contains(id)
        })
    }

    /// D-235: what `cur.name` is.
    fn member(&self, cur: &PyName, name: &str) -> PyName {
        match cur {
            PyName::Module(f) => self.attr(f, name, &mut HashSet::default()),
            PyName::Def(c) => Some(self.nested_in(c, name))
                .filter(|id| !id.is_empty())
                .map_or(PyName::Unknown, PyName::Def),
            cur => cur.clone(),
        }
    }

    /// D-235: what the dotted name `segs` is at the module level of `r`. `first` is what its first
    /// name is when a scope inside the module binds it.
    fn path(&self, r: &Result, segs: &[&str], first: Option<PyName>) -> PyName {
        let name = segs[0];
        let mut rest = 1;
        let mut cur = first.unwrap_or_else(|| self.attr(&r.file, name, &mut HashSet::default()));
        let own = ids2(self.local, &r.file, name)
            .iter()
            .any(|id| text(self.owner, id).is_empty());
        if cur == PyName::Unknown && !own && !self.reexports.contains_key(&k2(&r.file, name)) {
            let plain = self.plain(&r.file, segs);
            if !plain.is_empty() {
                rest = plain.iter().map(|(_, k)| *k).max().unwrap_or(1);
                cur = agreed(plain.into_iter().map(|(n, _)| n).collect());
            }
        }
        for s in &segs[rest..] {
            cur = self.member(&cur, s);
        }
        cur
    }

    /// D-235: what the type reference `t` of a Python file names by scope and by path; `None`: the
    /// binding by name decides. `new`: `t` belongs to a nested member, which had no reference before
    /// D-235, so a path that finds nothing gives `Some("")`, no definition of the corpus.
    /// ponytail: a nested class that `Outer` inherits is not looked up in its bases.
    fn type_path(&self, r: &Result, t: &TypeRef, new: bool) -> Option<String> {
        let segs: Vec<&str> = (t.qual.split('.').filter(|s| !s.is_empty()))
            .chain([t.name.as_str()])
            .collect();
        let around = Some(self.nested_in(text(self.owner, &t.from_id), segs[0]))
            .filter(|id| t.scoped && !id.is_empty())
            .map(PyName::Def)
            .or_else(|| t.scoped.then(|| self.body_import(r, segs[0])).flatten());
        let bare = segs.len() == 1 && around.is_none();
        if bare && !new {
            return None;
        }
        match self.path(r, &segs, around) {
            PyName::Def(id) if new && t.deco || self.classes.contains(id.as_str()) => Some(id),
            // The binding by name knows a bare name that no import from outside binds.
            hit if new && (!bare || hit == PyName::External) => Some(String::new()),
            _ => None,
        }
    }

    /// D-366: the file of the module `rel` (`a/b`, "" for the package itself) at the scan root.
    fn at_root(&self, rel: &str) -> Option<String> {
        self.corpus.py_file(rel)
    }

    /// D-366: the dotted names that the corpus imports the scan root itself by (`myapp`, where the
    /// scan is of the directory `myapp`). The path of the scan does not reach the resolver, so the
    /// imports decide: most modules imported under the name are files at the scan root, two of
    /// them for a name of several parts.
    fn root_names(&self) -> &HashSet<String> {
        self.root_names.get_or_init(|| {
            let specs: HashSet<&str> = (self.imps.values().copied().flatten())
                .map(|im| im.spec.as_str())
                .filter(|m| !PY_STDLIB.contains(&m.split('.').next().unwrap_or("")))
                .collect();
            let mut seen: HashMap<&str, (usize, usize)> = HashMap::default();
            for m in specs {
                // ponytail: a scan root more than four packages deep is not found.
                for (i, _) in m.match_indices('.').take(4).filter(|(i, _)| *i > 0) {
                    let hit = self.at_root(&m[i + 1..].replace('.', "/")).is_some();
                    let (hits, misses) = seen.entry(&m[..i]).or_default();
                    *(if hit { hits } else { misses }) += 1;
                }
            }
            (seen.into_iter())
                .filter(|(name, (hits, misses))| {
                    hits > misses && *hits >= if name.contains('.') { 2 } else { 1 }
                })
                .map(|(name, _)| name.to_string())
                .collect()
        })
    }

    /// D-366: whether the module `m` is a file of the package that the scan root is, and that file
    /// binds `name`.
    fn in_root_package(&self, m: &str, name: &str) -> bool {
        let ends = m.match_indices('.').map(|(i, _)| i).chain([m.len()]);
        ends.take(5).any(|i| {
            self.root_names().contains(&m[..i])
                && (self.at_root(&m.get(i + 1..).unwrap_or("").replace('.', "/"))).is_some_and(
                    |f| {
                        let imps = self.imps.get(f.as_str()).copied().unwrap_or_default();
                        !ids2(self.local, &f, name).is_empty()
                            || self.reexports.contains_key(&k2(&f, name))
                            // `import *`
                            || imps.iter().any(|im| im.from_import && im.names.is_empty())
                    },
                )
        })
    }

    /// D-366 (upstream #6176): whether the imports of `r` that bind the first name of the type
    /// reference `t` all name modules that no file of the corpus is, under any root. `alias` has
    /// the module-level from-imports of `r` by name.
    fn outside(&self, r: &Result, t: &TypeRef, alias: &HashMap<&str, Vec<&ImportAlias>>) -> bool {
        let (first, rest) = t.qual.split_once('.').unwrap_or((&t.qual, ""));
        let first = if first.is_empty() {
            t.name.as_str()
        } else {
            first
        };
        // The module of each import, the name it takes of it, and the dotted path that `qual` is
        // by it.
        let from = if t.scoped {
            self.in_body.get(&k2(&r.file, first))
        } else {
            alias.get(first)
        };
        let from = last_of(from.map_or(&[][..], Vec::as_slice))
            .iter()
            .map(|a| {
                let path = format!("{}.{}.{rest}", a.spec, a.imported);
                (a.spec.clone(), a.imported.as_str(), path)
            });
        let plain = self.plain.get(&(&*r.file, first)).filter(|_| !t.scoped);
        let plain = (plain.into_iter().flatten().take(MAX_TRIED)).map(|im| {
            // `import a.b` binds a, `import a.b as m` binds a.b.
            let path = match im.binds.is_empty() {
                true => t.qual.to_string(),
                false => format!("{}.{rest}", im.spec),
            };
            (im.spec.clone(), &*t.name, path)
        });
        let in_corpus = |m: &str| {
            let rel = m.replace('.', "/");
            self.corpus.py_modules().contains_key(&rel)
                || (self.corpus.py_named(&path::base(&rel))).any(|f| py_file_is_module(f, m))
        };
        let mut mods = from.chain(plain).peekable();
        mods.peek().is_some()
            && mods.all(|(module, name, path)| {
                !module.starts_with('.')
                    && [
                        (module.as_str(), name),
                        (path.trim_end_matches('.'), &t.name),
                    ]
                    .iter()
                    .all(|(m, name)| {
                        m.is_empty()
                            || self.module(&r.file, m).is_none()
                                && !in_corpus(m)
                                && !self.in_root_package(m, name)
                    })
            })
    }

    /// D-235: whether the receiver `recv` of `r` is a name from outside the corpus, unless a
    /// function of `r` imports another of that name.
    fn external(&self, r: &Result, recv: &str) -> bool {
        let segs: Vec<&str> = recv.split('.').collect();
        self.path(r, &segs, None) == PyName::External
            && (self.body_import(r, segs[0])).is_none_or(|n| n == PyName::External)
    }

    /// D-235: the class a receiver of `r` names, or "". An import in a function that differs from
    /// the module's makes it none.
    fn class_of(&self, r: &Result, recv: &str) -> String {
        let segs: Vec<&str> = recv.split('.').collect();
        let mut hit = self.path(r, &segs, None);
        if let Some(n) = self.body_import(r, segs[0]) {
            let inner = self.path(r, &segs, Some(n));
            if matches!(hit, PyName::Def(_)) && inner != hit {
                return String::new();
            }
            hit = inner;
        }
        match hit {
            PyName::Def(id) if self.classes.contains(id.as_str()) => id,
            _ => String::new(),
        }
    }
}

/// The last imports of `all` that are marked `lost`, as [`last_of`].
fn marked<'a>(all: &[&'a ImportAlias], lost: u32) -> std::vec::IntoIter<&'a ImportAlias> {
    let of: Vec<_> = (all.iter().copied()).filter(|a| a.lost == lost).collect();
    last_of(&of).to_vec().into_iter()
}

/// The last [`MAX_NAMESAKES`] imports of a name: the last one binds it.
fn last_of<T>(all: &[T]) -> &[T] {
    &all[all.len().saturating_sub(MAX_NAMESAKES)..]
}

/// The definition of the corpus that a call of `caller` in `r` is made in: a Python def inside a
/// method is none, so its method.
fn py_self_def<'a>(
    r: &Result,
    mut caller: &'a str,
    id_file: &HashMap<Text, Text>,
    owner: &'a HashMap<Text, Text>,
) -> &'a str {
    let mut k = 0;
    while lang_ext(&r.file) == ".py"
        && !caller.is_empty()
        && text(id_file, caller).is_empty()
        && k < 16
    {
        caller = text(owner, caller);
        k += 1;
    }
    caller
}

/// Go `resolveImportGuided`: EXTRACTED calls edges for Python calls backed by explicit
/// `from M import N [as L]` evidence, and the call sites it bound.
fn resolve_import_guided(
    results: &[Cow<'_, Result>],
    id_file: &HashMap<Text, Text>,
    py: Py<'_>,
) -> (Vec<Edge>, HashSet<CallSite>) {
    let mut py_mod: HashMap<Key2, String> = HashMap::default();
    // (module_stem, symbol) -> def ids, only for a stem some import names.
    let mut want: HashSet<&str> = HashSet::default();
    for r in results {
        for a in &r.import_aliases {
            if !a.in_func {
                want.insert(&a.module_stem);
            }
        }
    }
    let mut index: HashMap<String, Vec<String>> = HashMap::default();
    if !want.is_empty() {
        for r in results {
            for d in &r.defs {
                // D-235: a from-import names no member of a class.
                if d.nested && has_ext(&d.file, ".py") {
                    continue;
                }
                let stem = stem_name(&d.file);
                if stem.is_empty() || !want.contains(stem.as_str()) {
                    continue;
                }
                index
                    .entry(format!("{stem}\x00{}", d.name))
                    .or_default()
                    .push(d.id.to_string());
            }
        }
    }

    let mut out = Vec::new();
    let mut resolved: HashSet<CallSite> = HashSet::default();
    for r in results {
        if r.import_aliases.is_empty() {
            continue;
        }
        let mut aliases: HashMap<&str, &ImportAlias> = HashMap::default();
        for a in &r.import_aliases {
            if !a.in_func {
                aliases.insert(&a.local, a); // last write wins, mirroring upstream alias dict
            }
        }
        let rf = file_of(&r.file);
        for (i, n) in r.calls.iter().enumerate() {
            let c = r.call(n);
            if !c.recv.is_empty() {
                continue;
            }
            let Some(&a) = aliases.get(c.callee.as_str()) else {
                continue;
            };
            // D-235: in a nested member a name from outside the corpus binds nothing, neither
            // by its module stem here nor by the alias index later.
            if py
                .nested
                .contains(py_self_def(r, &c.caller_id, id_file, py.owner))
                && py.external(r, &c.callee)
            {
                resolved.insert((c.caller_id.clone(), c.callee.clone(), c.loc));
                continue;
            }
            // The call walk binds the callee to an import inside the function, or to this one by
            // the path of its module: both go before the stem.
            let cm = r.call_mods.get(i).map_or("", String::as_str);
            if !cm.is_empty()
                && (cm != format!("{}:{}", a.spec, a.imported)
                    || !py
                        .symbol(&r.file, &a.spec, &a.imported, &mut py_mod)
                        .is_empty())
            {
                continue;
            }
            let found = ids(&index, &format!("{}\x00{}", a.module_stem, a.imported));
            if found.len() != 1 || found[0] == c.caller_id {
                continue;
            }
            // Import evidence still must not bind a call across language families.
            if py.corpus.cross(&r.file, text(id_file, &found[0])) {
                continue;
            }
            // D-101: a dotted module names its whole path, not its last segment.
            if a.spec.contains('.')
                && !a.spec.starts_with('.')
                && !py_file_is_module(text(id_file, &found[0]), &a.spec)
            {
                continue;
            }
            resolved.insert((c.caller_id.clone(), c.callee.clone(), c.loc));
            out.push(Edge {
                source: c.caller_id.into(),
                target: (&found[0]).into(),
                relation: Relation::CALLS,
                confidence: Confidence::EXTRACTED,
                confidence_score: 1.0,
                source_file: rf,
                source_location: c.loc,
                ..Edge::default()
            });
        }
    }
    (out, resolved)
}

/// `file` is the module `spec` names, by the whole dotted path: `a/b/c.py` or `a/b/c/__init__.py`
/// for `a.b.c`, under any root.
fn py_file_is_module(file: &str, spec: &str) -> bool {
    let m = py_stem(file).unwrap_or(file);
    let m = m.strip_suffix("/__init__").unwrap_or(m);
    let sp = spec.replace('.', "/");
    m == sp || m.ends_with(&format!("/{sp}"))
}

/// D-364: the one file that is the dotted module `spec` below a directory that is no package. The
/// packages and `src/` roots of [`Corpus::py_modules`] win over a loose directory.
fn py_module_off_path(spec: &str, corpus: &Corpus) -> Option<String> {
    let rel = spec.replace('.', "/");
    if PY_STDLIB.contains(&rel.split('/').next().unwrap_or("")) {
        return None;
    }
    if let Some(fs) = corpus.py_modules().get(&rel) {
        return match fs.as_slice() {
            [(f, _)] => Some(f.clone()),
            _ => None,
        };
    }
    let mut fs = corpus.py_named(&path::base(&rel)).filter(|f| {
        py_file_is_module(f, spec) && !corpus.is_py_package(&f[..no_ext(f).len() - rel.len()])
    });
    let f = fs.next()?;
    fs.next().is_none().then(|| f.clone())
}

/// Go `isLocalSource`: a Terraform module source that is a local path.
fn is_local_source(s: &str) -> bool {
    s == "." || s == ".." || s.starts_with("./") || s.starts_with("../") || s.starts_with('/')
}

/// The id of the stub the resolver makes for `t` when nothing of the corpus is its type.
pub(crate) fn stub_id(t: &TypeRef) -> String {
    if !t.qual.is_empty() && has_ext(&t.file, ".go") {
        make_id(&[&t.file, &format!("{}.{}", t.qual, t.name)])
    } else if t.qual == "std" && is_c_family(&t.file) {
        make_id(&["std", &t.name])
    } else if t.relation == "references" && !t.qual.is_empty() && is_c_family(&t.file) {
        // D-1141: one stub per written path (`a::b::X`, `a_b::X`).
        salt_id(
            &make_id(&[&t.file, &t.name]),
            &format!("{}::{}", t.qual, t.name),
        )
    } else if t.bare {
        make_id(&[&t.name])
    } else {
        make_id(&[&t.file, &t.name])
    }
}

/// Go `typeDefs` (`resolve.go:1570`): the ids that are `make_id(file of id, name)`, i.e. a type
/// `name` defined at the top of its file, in order. An id with no file is `make_id("", name)`.
/// A salted id (`<plain>_<12 hex>`, D-040 and D-041) counts as its plain id.
pub(crate) fn type_defs(ids: &[Text], name: &str, id_file: &HashMap<Text, Text>) -> Vec<Text> {
    keep(ids, |id| {
        let file = text(id_file, id);
        is_plain_or_salted(id, &make_id(&[file, name]))
    })
}

/// `id` is `plain` or its salted form `<plain>_<12 hex>`.
fn is_plain_or_salted(id: &str, plain: &str) -> bool {
    id.strip_prefix(plain).is_some_and(|rest| {
        rest.is_empty()
            || rest.strip_prefix('_').is_some_and(|h| {
                h.len() == 12 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            })
    })
}

/// Go `disambiguate`: one candidate wins outright; among several, a unique one in a file the
/// caller imports, then a unique one in the caller's directory; else "".
fn disambiguate(
    ids: &[Text],
    caller_file: &str,
    id_file: &HashMap<Text, Text>,
    imported: &ImportedSet<'_>,
) -> String {
    match ids.len() {
        0 => return String::new(),
        1 => return ids[0].to_string(),
        _ => {}
    }
    nearby(ids, caller_file, id_file, imported)
}

/// [`disambiguate`] for a bare call (#943): the one candidate in a file the caller imports, else
/// [`nearest_by_path`].
// ponytail: looks at each candidate, once per file and name; index by directory if a corpus of
// thousands of namesakes makes it slow.
fn disambiguate_call(
    ids: &[Text],
    caller_file: &str,
    id_file: &HashMap<Text, Text>,
    imported: &ImportedSet<'_>,
) -> String {
    if ids.len() < 2 {
        return disambiguate(ids, caller_file, id_file, imported);
    }
    let id = unique(ids, |id| imported.has(caller_file, text(id_file, id)));
    if !id.is_empty() {
        return id;
    }
    let filed: Vec<(&str, &str)> = (ids.iter())
        .map(|id| (id.as_str(), text(id_file, id)))
        .collect();
    nearest_by_path(caller_file, &filed).map_or_else(String::new, str::to_string)
}

/// Upstream `paths.disambiguate_ambiguous_candidates`: of several `(id, file)`, those on the
/// caller's side of the test rule, then the nearest by path.
pub(super) fn nearest_by_path<'a>(from: &str, ids: &[(&'a str, &str)]) -> Option<&'a str> {
    let test = is_test_path(from);
    let mut left: Vec<(&str, &str)> = ids
        .iter()
        .copied()
        .filter(|(_, f)| is_test_path(f) == test)
        .collect();
    if test {
        let here: Vec<_> = left.iter().filter(|(_, f)| *f == from).collect();
        if let [one] = here.as_slice() {
            return Some(one.0);
        }
        if left.is_empty() {
            left = ids.to_vec();
        }
    }
    let dirs = |f: &str| -> Vec<String> {
        let dir = f.rsplit_once('/').map_or("", |(d, _)| d);
        dir.split('/')
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect()
    };
    let at = dirs(from);
    // Same file, same directory, then the longest common prefix.
    let score = |f: &str| {
        let d = dirs(f);
        let common = at.iter().zip(&d).take_while(|(a, b)| a == b).count();
        (f == from, d == at, common)
    };
    if left.len() == 1 {
        return Some(left[0].0);
    }
    let best = left.iter().map(|(_, f)| score(f)).max()?;
    let mut top = left.iter().filter(|(_, f)| score(f) == best);
    match (top.next(), top.next()) {
        (Some(one), None) if best != (false, false, 0) => Some(one.0),
        _ => None,
    }
}

/// The one candidate in a file the caller imports, else the one in its directory.
fn nearby(
    ids: &[Text],
    caller_file: &str,
    id_file: &HashMap<Text, Text>,
    imported: &ImportedSet<'_>,
) -> String {
    let id = unique(ids, |id| imported.has(caller_file, text(id_file, id)));
    if !id.is_empty() {
        return id;
    }
    let dir = path::dir(caller_file);
    unique(ids, |id| path::dir(text(id_file, id)) == dir)
}

/// A C# type's namespace and arity ("" when not generic).
type CsKind<'a> = (&'a str, &'a str);

/// The [`CsKind`] of each top-level C# type id, `None` when its declarations differ.
type CsKinds<'a> = HashMap<&'a str, Option<CsKind<'a>>>;

/// The id, arity and file of a top-level C# type.
type CsDecl<'a> = (&'a str, &'a str, &'a str);

/// #871: the top-level C# types of one full name.
#[derive(Default)]
struct CsNamed<'a> {
    decls: Vec<CsDecl<'a>>,
    /// each directory that holds one, and each above it ("" for all) -> the first by file of those
    /// in or below it, `None` when they lie in several. Empty when they differ in arity.
    near: OnceLock<HashMap<&'a str, Option<CsDecl<'a>>>>,
}

impl<'a> CsNamed<'a> {
    /// The one nearest to `file`, as in `cs_first_decl` (D-393), without a scan of them all.
    fn nearest(&self, file: &str) -> Option<CsDecl<'a>> {
        fn dir(file: &str) -> &str {
            file.rsplit_once('/').map_or(".", |(d, _)| d)
        }
        fn dirs(file: &str) -> impl Iterator<Item = &str> {
            std::iter::successors(Some(dir(file)), |d| {
                (!d.is_empty()).then(|| d.rfind('/').map_or("", |i| &d[..i]))
            })
        }
        let near = self.near.get_or_init(|| {
            let mut near: HashMap<&str, Option<CsDecl>> = HashMap::default();
            if self.decls.iter().any(|d| d.1 != self.decls[0].1) {
                return near;
            }
            for d in &self.decls {
                for up in dirs(d.2) {
                    let first = near.entry(up).or_insert(Some(*d));
                    *first = first
                        .filter(|f| dir(f.2) == dir(d.2))
                        .map(|f| if d.2 < f.2 { *d } else { f });
                }
            }
            near
        });
        dirs(file).find_map(|d| near.get(d).copied())?
    }
}

/// What the C# files of the corpus declare.
struct CsDecls<'a> {
    kinds: CsKinds<'a>,
    /// the names of the nested types, and how many there are of each
    nested: HashMap<&'a str, usize>,
    /// #930: type id, name -> the id and arity of each type of that name nested in it
    inner: HashMap<(&'a str, &'a str), Vec<(&'a str, &'a str)>>,
    /// #674: the files whose namespaces, types or aliases may not be those built (`E`)
    unsure: HashSet<&'a str>,
    /// #871: namespace, name -> the top-level types of the `.cs` files
    types: HashMap<(&'a str, &'a str), CsNamed<'a>>,
    /// #871: each namespace and each parent of one -> its node; a mere parent has none
    spaces: HashMap<&'a str, Option<&'a str>>,
}

impl<'a> CsDecls<'a> {
    /// #871: the first hit of `path`, read in the namespace `ns`, as a name relative to it, to
    /// each namespace around it, then in full. `global::` is in full only.
    fn seen_from<T>(path: &str, ns: &str, hit: impl Fn(&str) -> Option<T>) -> Option<T> {
        let mut ns = ns;
        let path = path
            .strip_prefix("global::")
            .inspect(|_| ns = "")
            .unwrap_or(path);
        while !ns.is_empty() {
            if let Some(id) = hit(&format!("{ns}.{path}")) {
                return Some(id);
            }
            ns = ns.rfind('.').map_or("", |i| &ns[..i]);
        }
        hit(path)
    }

    /// #871: the id and arity of the type `path` that `file` names in the namespace `ns`: of
    /// several declarations the nearest (D-393). `None` when they differ in arity: an alias does
    /// not keep the one written.
    fn type_at(&self, path: &str, ns: &str, file: &str) -> Option<(&'a str, &'a str)> {
        Self::seen_from(path, ns, |full| {
            let of = self
                .types
                .get(&full.rsplit_once('.').unwrap_or(("", full)))?;
            Some(of.nearest(file).map(|(id, arity, _)| (id, arity)))
        })?
    }

    /// #930: the type `name` of the arity `args` in the namespace `ns`, nearest to `file` (D-393):
    /// `Some(None)` when several are.
    fn top(&self, ns: &str, name: &str, args: &str, file: &str) -> Option<Option<CsDecl<'a>>> {
        let of = self.types.get(&(ns, name))?;
        if let Some(d) = of.nearest(file) {
            return (d.1 == args).then_some(Some(d));
        }
        if of.decls.len() > CS_RIVALS {
            return Some(None);
        }
        let mut hits = of.decls.iter().filter(|d| d.1 == args);
        let one = hits.next()?;
        Some(hits.next().is_none().then_some(*one))
    }

    /// #871: the node that a `using` directive of `file` names, `up` being its `Imp::up`: a
    /// namespace, or the type of an alias. As upstream, not a `using static`, nor an alias of a
    /// namespace or of a nested type.
    fn using(&self, up: &str, file: &str) -> Option<String> {
        let (path, at) = up.rsplit_once('\t')?;
        if let Some(ns) = at.strip_prefix('+') {
            let hit = Self::seen_from(&cs_plain(path), ns, |p| self.spaces.get(p).copied())?;
            return hit.map(str::to_string);
        }
        let path = cs_plain(super::csharp::cs_strip_args(path));
        let hit = self.type_at(&path, at.strip_prefix('=')?, file)?;
        Some(hit.0.to_string())
    }
}

fn cs_decls_of<'a>(results: &'a [Cow<'_, Result>]) -> CsDecls<'a> {
    let mut types: HashMap<_, CsNamed> = HashMap::default();
    let mut spaces: HashMap<&str, Option<&str>> = HashMap::default();
    for r in results.iter().filter(|r| has_ext(&r.file, ".cs")) {
        let names: HashMap<&str, &str> = (r.defs.iter())
            .map(|d| (d.id.as_str(), d.name.as_str()))
            .collect();
        for e in &r.cs_types {
            let mut f = e.split(' ');
            let (Some(id), Some(ns)) = (f.next(), f.next()) else {
                continue;
            };
            let Some(name) = names.get(id) else {
                continue;
            };
            let arity = f.find_map(|f| f.strip_prefix(['`', '<'])).unwrap_or("");
            let at = &mut types.entry((ns, *name)).or_default().decls;
            // Two types of one file with one id are one node.
            if at.last().is_none_or(|l| l.0 != id) {
                at.push((id, arity, r.file.as_str()));
            }
        }
        for n in r
            .nodes
            .iter()
            .filter(|n| n.id.starts_with("csharp_namespace_"))
        {
            let mut ns = n.label.as_str();
            spaces.entry(ns).or_default().get_or_insert(&n.id);
            while let Some(i) = ns.rfind('.').filter(|_| n.label.len() <= CS_PATH) {
                ns = &ns[..i];
                spaces.entry(ns).or_default();
            }
        }
    }
    let mut kinds = HashMap::default();
    for e in results.iter().flat_map(|r| &r.cs_types) {
        let mut f = e.split(' ');
        let (Some(id), Some(ns)) = (f.next(), f.next()) else {
            continue;
        };
        let kind = (ns, f.find_map(|f| f.strip_prefix(['`', '<'])).unwrap_or(""));
        let at = kinds.entry(id).or_insert(Some(kind));
        if *at != Some(kind) {
            *at = None;
        }
    }
    let (mut nested, mut inner) = (HashMap::default(), HashMap::<_, Vec<_>>::default());
    // The entry of its arity comes next.
    let mut last = None;
    for e in results.iter().flat_map(|r| &r.cs_nested) {
        match e.splitn(4, ' ').collect::<Vec<_>>()[..] {
            ["T", of, name, _] => {
                *nested.entry(name).or_default() += 1;
                last = Some((of, name));
            }
            ["A" | "N", id, _, path] => {
                if let Some(at) = last.take() {
                    let arity = path.rsplit_once('`').map_or("", |(_, n)| n);
                    let arity = if arity == "0" { "" } else { arity };
                    inner.entry(at).or_default().push((id, arity));
                }
            }
            _ => {}
        }
    }
    let unsure = (results.iter())
        .filter(|r| r.cs_nested.iter().any(|e| e == "E"))
        .map(|r| r.file.as_str())
        .collect();
    CsDecls {
        kinds,
        nested,
        inner,
        unsure,
        types,
        spaces,
    }
}

/// What the types of one C# file see (D-393), read from its result once.
struct CsScopes<'a> {
    /// type id -> the scope of each of its declarations
    types: HashMap<&'a str, Vec<CsScope<'a>>>,
    /// member or nested type id -> the type that holds it
    up: HashMap<&'a str, &'a str>,
    /// #930: the types with a base that can have nested types
    based: HashSet<&'a str>,
    /// #930: the nested types
    nested: HashSet<&'a str>,
}

/// The namespace of a C# type declaration, its `using`s and the names of its aliases.
#[derive(Default, PartialEq)]
struct CsScope<'a> {
    ns: &'a str,
    usings: Rc<HashSet<&'a str>>,
    aliases: Rc<HashSet<&'a str>>,
    /// #674: each `+using` and `&alias=type`, with the length of the name of the namespace whose
    /// declaration it is in (0 for the file): the longer, the nearer
    uses: Vec<(usize, &'a str)>,
    /// #674: whether the namespace or the `using`s are past the caps of [`cs_names_other`]
    long: bool,
}

impl<'a> CsScopes<'a> {
    fn new(r: &'a Result) -> Self {
        let mut types: HashMap<&str, Vec<CsScope>> = HashMap::default();
        // The `using`s in front of a type -> its sets: the types of a file share them.
        let mut sets: HashMap<Vec<&str>, [Rc<HashSet<&str>>; 2]> = HashMap::default();
        for e in &r.cs_types {
            let mut f = e.split(' ');
            let id = f.next().unwrap_or("");
            let mut s = CsScope {
                ns: f.next().unwrap_or(""),
                ..CsScope::default()
            };
            let mut at = 0;
            let mut used = Vec::new();
            for c in f {
                if let Some(ns) = c.strip_prefix('|') {
                    at = ns.parse().unwrap_or(0);
                } else if c.starts_with(['+', '&'])
                    && s.uses.len() <= CS_USES
                    && !s.uses.contains(&(at, c))
                {
                    s.uses.push((at, c));
                }
                if c.starts_with(['+', '&']) {
                    used.push(c);
                }
            }
            [s.usings, s.aliases] = (sets.entry(used))
                .or_insert_with_key(|used| {
                    let usings = used.iter().filter_map(|c| c.strip_prefix('+'));
                    let aliases = used
                        .iter()
                        .filter_map(|c| c.strip_prefix('&')?.split_once('='));
                    [usings.collect(), aliases.map(|a| a.0).collect()].map(Rc::new)
                })
                .clone();
            let bytes: usize = s.uses.iter().map(|(_, u)| u.len()).sum();
            s.long = s.uses.len() > CS_USES || bytes > CS_BYTES || s.ns.len() > CS_PATH;
            let at = types.entry(id).or_default();
            if !at.contains(&s) {
                at.push(s);
            }
        }
        let mut up = HashMap::default();
        for e in &r.edges {
            if matches!(e.relation.as_str(), "method" | "defines" | "contains") {
                up.entry(e.target.as_str()).or_insert(e.source.as_str());
            }
        }
        let bases = r.type_refs.iter().filter(|t| t.relation == "inherits");
        let based = bases.map(|t| t.from_id.as_str()).collect();
        let nested = (r.cs_nested.iter())
            .filter_map(|e| e.strip_prefix("T ")?.split(' ').nth(2))
            .collect();
        CsScopes {
            types,
            up,
            based,
            nested,
        }
    }

    /// The scopes of the top-level type that is or holds `id`; empty for none. The climb stops
    /// after 64 types.
    fn of(&self, id: &str) -> &[CsScope<'a>] {
        std::iter::successors(Some(id), |at| self.up.get(at).copied())
            .take(64)
            .find_map(|at| self.types.get(at))
            .map_or(&[], Vec::as_slice)
    }
}

/// D-393: the declaration the reference `t` names, when the candidates are all of one namespace,
/// which it sees or writes, and of its arity: the one with the most directories in common with
/// `t`, then the first by file, as upstream `_build_csharp_type_def_index`. Else "", also when
/// the nearest ones lie in several directories. `scopes` are those of its file.
fn cs_first_decl(
    ids: &[Text],
    t: &TypeRef,
    scopes: &CsScopes<'_>,
    decls: &CsDecls<'_>,
    id_file: &HashMap<Text, Text>,
) -> String {
    let kind = |id: &Text| decls.kinds.get(id.as_str()).copied().flatten();
    let Some(of) = kind(&ids[0]) else {
        return String::new();
    };
    // ponytail: a nested type of the name anywhere may be the one meant (of an enclosing type or
    // of a base); walk those types if the lost edges matter.
    if decls.nested.contains_key(t.name.as_str())
        || ids.iter().any(|id| kind(id) != Some(of))
        || !cs_sees(t, scopes, of)
    {
        return String::new();
    }
    let dir = path::dir(&t.file);
    let dir_of = |id: &Text| path::dir(text(id_file, id));
    let shared = |id: &Text| {
        let d = dir_of(id);
        let same = dir.split('/').zip(d.split('/')).take_while(|(a, b)| a == b);
        same.count()
    };
    let best = ids
        .iter()
        .min_by_key(|id| (std::cmp::Reverse(shared(id)), text(id_file, id)));
    // Copies in several projects, none nearer to the referrer: as likely a type of a package.
    // ponytail: a lone nearest one can be of another project (`src/a` from `src/c`, beside
    // `lib/b`); read the `.csproj` files if those edges are wrong too often.
    let rival = |b: &Text, id: &Text| shared(id) == shared(b) && dir_of(id) != dir_of(b);
    best.filter(|b| !ids.iter().any(|id| rival(b, id)))
        .map(Text::to_string)
        .unwrap_or_default()
}

/// #930: what [`cs_nested_type`] finds.
enum CsNested<'a> {
    Is(&'a str),
    /// It may name a nested type of a base.
    Unsure,
    No,
}

/// #930: the nested type that `t` names, a base, or a type argument of one, that a type declares:
/// as C#, one nested in the nearest type around it, or the path `N.Outer.Inner`.
// ponytail: one that a type around it inherits is `Unsure`; walk the bases if the lost edges matter.
fn cs_nested_type<'a>(t: &TypeRef, scopes: &CsScopes<'_>, decls: &CsDecls<'a>) -> CsNested<'a> {
    let from = t.from_id.as_str();
    let (qual, args) = t.qual.rsplit_once('`').unwrap_or((&t.qual, ""));
    let base = matches!(t.relation.as_str(), "inherits" | "implements");
    if !(base || scopes.nested.contains(from))
        || !decls.nested.contains_key(t.name.as_str())
        || qual.contains([':', '<'])
    {
        return CsNested::No;
    }
    // Each prefix of the path is read.
    if qual.len() > CS_PATH {
        return CsNested::Unsure;
    }
    let mut path: Vec<&str> = qual.split('.').filter(|q| !q.is_empty()).collect();
    path.push(&t.name);
    // The type that `path[i..]` names in the type `at`.
    let walk = |at: &str, i: usize| {
        let mut hit: Option<&'a str> = None;
        for (i, name) in path.iter().enumerate().skip(i) {
            let args = if i + 1 == path.len() { args } else { "" };
            let of = decls.inner.get(&(hit.unwrap_or(at), *name))?;
            hit = Some(of.iter().find(|h| h.1 == args)?.0);
        }
        hit
    };
    let rivals = decls.nested.get(path[0]).copied().unwrap_or(0);
    let up = |at: &&str| scopes.up.get(*at).copied();
    let mut inherits = false;
    for at in std::iter::successors(up(&from), up).take(64) {
        if let Some(id) = walk(at, 0) {
            return match inherits && rivals > 1 {
                true => CsNested::Unsure,
                false => CsNested::Is(id),
            };
        }
        inherits |= scopes.based.contains(at);
    }
    if inherits && rivals > 0 {
        return CsNested::Unsure;
    }
    // The first type of the path holds the rest.
    let top = (1..path.len()).find_map(|i| {
        let (id, ..) = cs_seen_path(&path[..i].join("."), "", t, scopes, decls)?;
        Some((id, i))
    });
    top.and_then(|(id, i)| walk(id, i))
        .map_or(CsNested::No, CsNested::Is)
}

/// #930, #921: the top-level type that `t` names, as C# finds it: see [`cs_seen_path`].
fn cs_seen_type<'a>(t: &TypeRef, scopes: &CsScopes<'_>, decls: &CsDecls<'a>) -> Option<CsDecl<'a>> {
    let (qual, args) = t.qual.rsplit_once('`').unwrap_or((&t.qual, ""));
    // `[Route]` is `RouteAttribute` too, and never a type that is no attribute.
    if t.context == "attribute" && !t.name.ends_with("Attribute") {
        return None;
    }
    let path = match qual {
        "" => t.name.to_string(),
        q => format!("{q}.{}", t.name),
    };
    cs_seen_path(&path, args, t, scopes, decls)
}

/// #930: the C# member that implements an interface member explicitly -> the id of that interface:
/// the base of its type written the same, else the one that C# finds for the name. "" for one that
/// is no base of the type, [`UNSURE`] when in doubt.
fn cs_explicit<'a>(
    results: &'a [Cow<'_, Result>],
    bases: &HashMap<[Text; 3], Text>,
    decls: &OnceLock<CsDecls<'a>>,
    global: &HashMap<Text, Vec<Text>>,
    id_file: &HashMap<Text, Text>,
) -> HashMap<&'a str, Text> {
    let arity = |qual: &str| qual.rsplit_once('`').map(|(_, n)| Text::from(n));
    // The bases of a type by id, and by name and arity.
    let sets: OnceCell<(HashSet<_>, HashSet<_>)> = OnceCell::new();
    let mut out = HashMap::default();
    for r in results {
        let mut scopes = None;
        for e in &r.cs_nested {
            let ["X", id, name, qual] = e.splitn(4, ' ').collect::<Vec<_>>()[..] else {
                continue;
            };
            let scopes = scopes.get_or_insert_with(|| CsScopes::new(r));
            let owner: Text = scopes.up.get(id).copied().unwrap_or("").into();
            let written = [owner, qual.into(), name.into()];
            if let Some(iface) = bases.get(&written) {
                out.insert(id, *iface);
                continue;
            }
            let t = TypeRef {
                from_id: owner,
                name: name.into(),
                file: r.file.as_str().into(),
                qual: qual.into(),
                ..TypeRef::default()
            };
            let decls = decls.get_or_init(|| cs_decls_of(results));
            let (by_id, by_name) = sets.get_or_init(|| {
                let by_name = bases.keys().map(|[of, q, name]| (*of, *name, arity(q)));
                (
                    bases.iter().map(|(k, id)| (k[0], *id)).collect(),
                    by_name.collect(),
                )
            });
            let seen = cs_seen_type(&t, scopes, decls)
                .map(|d| d.0)
                .or_else(|| cs_alias_type(&t, ids(global, name), scopes, decls, id_file));
            let head = qual.split(['.', ':', '`']).next().filter(|h| !h.is_empty());
            let head = head.unwrap_or(name);
            let iface = match seen.map(Text::from) {
                Some(iface) if by_id.contains(&(owner, iface)) => iface,
                _ if by_name.contains(&(owner, t.name, arity(qual))) => UNSURE.into(),
                None if scopes.of(&owner).iter().any(|s| s.aliases.contains(head)) => UNSURE.into(),
                _ => Text::default(),
            };
            out.insert(id, iface);
        }
    }
    out
}

/// #930, #921: the top-level type that the name `path` with `args` type arguments is in the scope
/// of `t`. One name: that of the nearest namespace around `t`, or of the one `using` beside it that
/// brings the name in. A path: relative to those namespaces, then in full. `None` when in doubt: a
/// `using` alias (see [`cs_alias_type`]) or a nested type has the first name.
fn cs_seen_path<'a>(
    path: &str,
    args: &str,
    t: &TypeRef,
    scopes: &CsScopes<'_>,
    decls: &CsDecls<'a>,
) -> Option<CsDecl<'a>> {
    let own = scopes.of(&t.from_id);
    let path = cs_plain(path);
    let full = path.strip_prefix("global::");
    let head = path.split('.').next()?;
    if path.len() > CS_PATH
        || full.unwrap_or(&path).contains([':', '<', '/'])
        || full.is_none() && decls.nested.contains_key(head)
        || decls.unsure.contains(t.file.as_str())
        || own.iter().any(|s| s.long || s.aliases.contains(head))
    {
        return None;
    }
    let mut hits = own.iter().map(|s| {
        if path.contains(['.', ':']) {
            return CsDecls::seen_from(&path, s.ns, |full| {
                let (ns, name) = full.rsplit_once('.').unwrap_or(("", full));
                decls.top(ns, name, args, &t.file)
            })?;
        }
        let mut ns = s.ns;
        loop {
            if let Some(hit) = decls.top(ns, &path, args, &t.file) {
                return hit;
            }
            let at = cs_plain(ns).len();
            let used = s.uses.iter().filter(|(lv, _)| *lv == at);
            let mut found: Vec<Option<CsDecl>> = Vec::new();
            for u in used.filter_map(|(_, u)| u.strip_prefix('+')) {
                let of = CsDecls::seen_from(&cs_plain(u), ns, |p| {
                    let known = decls.spaces.contains_key(p);
                    known.then(|| decls.top(p, &path, args, &t.file))
                });
                found.extend(of.flatten().filter(|hit| !found.contains(hit)));
            }
            match found[..] {
                [] if !ns.is_empty() => ns = ns.rfind('.').map_or("", |i| &ns[..i]),
                [hit] => return hit,
                _ => return None,
            }
        }
    });
    let one = hits.next()??;
    let sure = !decls.unsure.contains(one.2) && hits.all(|h| h == Some(one));
    sure.then_some(one)
}

/// D-392: whether the base `t` of a type names the type `tgt`: `t` sees it, and sees no other
/// kind of type among `ids`, the ones of that name. `scopes` are those of the file of `t`.
fn cs_sure_base(
    tgt: &str,
    ids: &[Text],
    t: &TypeRef,
    scopes: &CsScopes<'_>,
    kinds: &CsKinds<'_>,
) -> bool {
    let Some(&Some(of)) = kinds.get(tgt) else {
        return false;
    };
    cs_sees(t, scopes, of)
        && ids.iter().all(|id| match kinds.get(id.as_str()) {
            Some(&Some(k)) => k == of || !cs_sees(t, scopes, k),
            Some(None) => false,
            None => true,
        })
}

/// D-393: whether the reference `t`, made in the `scopes` of its file, can name a type of that
/// namespace and arity: it sees the namespace or writes it in full.
// ponytail: a `using` of the file and one inside its namespace count the same, and a
// `global using` counts for its own file only; record both if the lost edges matter.
fn cs_sees(t: &TypeRef, scopes: &CsScopes<'_>, (ns, arity): CsKind<'_>) -> bool {
    let qual = t.qual.trim_start_matches('?');
    let (qual, args) = qual.rsplit_once('`').unwrap_or((qual, ""));
    if arity != args {
        return false;
    }
    let own = scopes.of(&t.from_id);
    let qual = qual.strip_prefix("global::").unwrap_or(qual);
    let qual = if qual.ends_with("::") { "" } else { qual };
    // A `using` alias of the first name written decides alone.
    let head = qual.split('.').next().filter(|h| !h.is_empty());
    let sees = |s: &CsScope| {
        let inner = s.ns.strip_prefix(ns);
        let open = if qual.is_empty() {
            ns.is_empty()
                || inner.is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
                || s.usings.contains(ns)
        } else {
            qual == ns
        };
        open && !s.aliases.contains(head.unwrap_or(&t.name))
    };
    !own.is_empty() && own.iter().all(sees)
}

/// #674: whether the reference `t`, bound to the type `tgt` by its name alone, names another type
/// as it is written: another arity, a `using` alias of something else, or a qualifier that no
/// reading makes the namespace of `tgt`. Whether `t` sees that namespace is not asked: the `using`
/// can be in another file or in the project, and so can an alias. `false` when in doubt.
fn cs_names_other(
    tgt: &str,
    t: &TypeRef,
    scopes: &CsScopes<'_>,
    decls: &CsDecls<'_>,
    id_file: &HashMap<Text, Text>,
) -> bool {
    let own = scopes.of(&t.from_id);
    let Some(&Some((ns, arity))) = decls.kinds.get(tgt) else {
        return false;
    };
    if own.is_empty()
        || decls.unsure.contains(t.file.as_str())
        || decls.unsure.contains(text(id_file, tgt))
    {
        return false;
    }
    let name = t.name.as_str();
    let (qual, args) = t.qual.rsplit_once('`').unwrap_or((&t.qual, ""));
    // An alias stands for a type with its arguments, and takes none.
    if t.qual.is_empty() {
        if !own.iter().any(|s| s.aliases.contains(name)) {
            return false;
        }
    } else if arity != args || qual.is_empty() {
        return arity != args;
    }
    // Past the caps the name is in doubt, and the reference binds as if it were not read.
    if ns.len() > CS_PATH || own.iter().any(|s| s.long) {
        return false;
    }
    let path = match qual {
        "" => cs_plain(name),
        q if q.ends_with("::") => cs_plain(&format!("{q}{name}")),
        q => cs_plain(&format!("{q}.{name}")),
    };
    let full = cs_plain(&format!("{ns}.{name}"));
    let full = full.trim_start_matches('.');
    let mut steps = CS_STEPS;
    let mut scopes = own.iter();
    !scopes.any(|s| s.can_name(&path, full, usize::MAX, &mut steps))
}

/// #871: the type that `t` names through a `using` alias that it sees: `F`, `M.Foo` or `M::Foo`
/// for `using F = App.Foo` or `using M = App`, as upstream `_resolve_alias` and
/// `resolve_qualified`. `None` when in doubt: a type of the name that is written, one of `ids`,
/// may be nearer than the alias (see `CsScope::can_name`), as may a nested one. Past
/// [`CS_RIVALS`] such types it is in doubt too.
fn cs_alias_type<'a>(
    t: &TypeRef,
    ids: &[Text],
    scopes: &CsScopes<'_>,
    decls: &CsDecls<'a>,
    id_file: &HashMap<Text, Text>,
) -> Option<&'a str> {
    let own = scopes.of(&t.from_id);
    let (qual, args) = t.qual.rsplit_once('`').unwrap_or((&t.qual, ""));
    let head = qual.split(['.', ':']).next().filter(|h| !h.is_empty());
    let head = head.unwrap_or(&t.name);
    if ids.len() > CS_RIVALS
        || !own.iter().any(|s| s.aliases.contains(head))
        || own.iter().any(|s| s.long)
        || qual.is_empty() && !args.is_empty()
        || decls.unsure.contains(t.file.as_str())
        // ponytail: any of the corpus, as in `cs_first_decl`.
        || decls.nested.contains_key(head)
    {
        return None;
    }
    let path = match qual {
        "" => cs_plain(&t.name),
        q => cs_plain(&format!("{}.{}", q.trim_end_matches("::"), t.name)),
    };
    let mut hits = own.iter().map(|s| {
        let (path, ns) = s.unalias(&path.replacen("::", ".", 1))?;
        let (id, arity) = decls.type_at(&path, &ns, &t.file)?;
        (qual.is_empty() || arity == args).then_some(id)
    });
    let one = hits.next()??;
    let mut rivals = ids.iter().filter(|id| *id != one);
    let alone = rivals.all(|id| cs_names_other(id, t, scopes, decls, id_file));
    (alone && hits.all(|h| h == Some(one))).then_some(one)
}

/// #871: the types of one name that are read at most for a reference through an alias.
const CS_RIVALS: usize = 64;

/// #674: the `using`s of a type, and the names tried for one reference, that are read at most:
/// each name is looked for among all the `using`s.
const CS_USES: usize = 64;
const CS_STEPS: u32 = 256;
/// Each step reads them all, and the name, which grows by an alias target at each step: the bytes
/// of the `using`s and of a name that are read at most.
const CS_BYTES: usize = 4096;
pub(super) const CS_PATH: usize = 256;

/// A C# dotted name without its white space and the `@` of a verbatim identifier.
pub(super) fn cs_plain(s: &str) -> String {
    s.replace(|c: char| c == '@' || gostd::unicode::is_space(c), "")
}

impl CsScope<'_> {
    /// #871: `path` with the nearest alias of its first name replaced by its target, then an
    /// alias of an outer namespace in that target, and the namespace the last one is in. `None`
    /// without an alias, or with two of one namespace.
    fn unalias(&self, path: &str) -> Option<(String, String)> {
        let own = cs_plain(self.ns);
        let (mut path, mut below) = (path.to_string(), usize::MAX);
        loop {
            let head = path.split('.').next().unwrap_or("");
            let mut near: Option<(usize, String)> = None;
            for (at, u) in self.uses.iter().filter(|(at, _)| *at < below) {
                if let Some((a, to)) = u.strip_prefix('&').and_then(|u| u.split_once('='))
                    && cs_plain(a) == head
                    && near.as_ref().is_none_or(|n| n.0 <= *at)
                {
                    if near.is_some_and(|n| n.0 == *at) {
                        return None;
                    }
                    near = Some((*at, cs_plain(to)));
                }
            }
            let Some((at, to)) = near else {
                return (below != usize::MAX).then_some((path, own.get(..below)?.to_string()));
            };
            path = format!("{to}{}", &path[head.len()..]);
            below = at;
        }
    }

    /// #674: whether the type name `path` written here can be the type `full`. It reads the
    /// aliases of the namespaces shorter than `below`: one does not see those beside it. It can,
    /// when `steps` run out.
    fn can_name(&self, path: &str, full: &str, below: usize, steps: &mut u32) -> bool {
        let Some(left) = steps.checked_sub(1) else {
            return true;
        };
        *steps = left;
        // An array, a pointer, a tuple, a comment or an escape is not read.
        if path.len() > CS_PATH || path.contains(['[', '?', '*', '(', '/', '\\']) {
            return true;
        }
        if let Some(p) = path.strip_prefix("global::") {
            return p == full;
        }
        let bare = path.split_once("::").map_or(path, |(_, p)| p);
        let path = path.replacen("::", ".", 1);
        let head = path.split('.').next().unwrap_or("");
        let tail = &path[head.len()..];
        let own = cs_plain(self.ns);
        // The nearest alias decides alone.
        let alias = (self.uses.iter())
            .filter(|(at, _)| *at < below)
            .filter_map(|(at, u)| {
                let (a, to) = u.strip_prefix('&')?.split_once('=')?;
                (cs_plain(a) == head).then_some((*at, to))
            })
            .max_by_key(|(at, _)| *at)
            .map(|(at, to)| (at, cs_plain(to)));
        let Some((at, to)) = alias else {
            // Relative to any namespace: which of them has the first name is not known.
            let rest = full.strip_suffix(bare);
            if rest.is_some_and(|r| r.is_empty() || r.ends_with('.')) {
                return true;
            }
            // Or the first name is an alias of the project that no file read here declares (a
            // `global using`, a `<Using Alias="..">` of a `.props` file). A `using` of the file
            // does not see it, it has no type arguments, and it is no namespace known to be there.
            let around = own.get(..below).unwrap_or(&own).split('.');
            let known = (around.chain(full.split('.').take(1))).chain(["System", "Microsoft"]);
            return below > 0
                && full.ends_with(tail)
                && !head.contains('<')
                && !known.into_iter().any(|k| k == head);
        };
        // C# looks first in the namespaces inside the one of the alias,
        let ns = full.strip_suffix(&path).and_then(|p| p.strip_suffix('.'));
        ns.is_some_and(|ns| {
            let around = own.strip_prefix(ns);
            ns.len() > at && around.is_some_and(|r| r.is_empty() || r.starts_with('.'))
        })
        // then, for a lone name, at what their `using`s bring in.
        || tail.is_empty()
            && self.uses.iter().any(|(lv, u)| {
                let u = u.strip_prefix('+').filter(|_| *lv > at).map(cs_plain);
                u.is_some_and(|u| self.can_name(&format!("{u}.{path}"), full, *lv, steps))
            })
        || self.can_name(&format!("{to}{tail}"), full, at, steps)
    }
}

/// Go `importedSet`: the set of corpus files a file imports, from the target lists of its
/// imports. It holds one set at a time: calls come file by file.
struct ImportedSet<'a> {
    targets: &'a HashMap<String, Vec<Vec<String>>>,
    memo: RefCell<Option<(String, HashSet<String>)>>,
}

impl<'a> ImportedSet<'a> {
    fn new(targets: &'a HashMap<String, Vec<Vec<String>>>) -> Self {
        ImportedSet {
            targets,
            memo: RefCell::new(None),
        }
    }

    /// Go `s.of(file)[t]`.
    fn has(&self, file: &str, t: &str) -> bool {
        self.of(file).is_some_and(|s| s.contains(t))
    }

    /// Go `s.of(file)`.
    fn of(&self, file: &str) -> Option<Ref<'_, HashSet<String>>> {
        // A Lua `require` brings no name into scope, and upstream takes call evidence from
        // `imports_from` only (`extract.py:14431`).
        if matches!(lang_ext(file), ".lua" | ".luau" | ".toc") {
            return None;
        }
        if (self.memo.borrow().as_ref()).is_none_or(|(f, _)| f != file) {
            let mut set = HashSet::default();
            for ts in self.targets.get(file).map_or(&[][..], Vec::as_slice) {
                set.extend(ts.iter().cloned());
            }
            *self.memo.borrow_mut() = Some((file.to_string(), set));
        }
        Ref::filter_map(self.memo.borrow(), |m| m.as_ref().map(|(_, s)| s)).ok()
    }
}

/// Go `cSource`: the extensions of C and C++ source files.
fn is_c_source(ext: &str) -> bool {
    matches!(
        ext,
        ".c" | ".cc" | ".cpp" | ".cxx" | ".c++" | ".m" | ".mm" | ".cu" | ".metal" | ".ino"
    )
}

/// Go `cHeader`: the extensions of C and C++ headers.
fn is_c_header(ext: &str) -> bool {
    matches!(
        ext,
        ".h" | ".hh" | ".hpp" | ".hxx" | ".inl" | ".ipp" | ".tcc" | ".cuh"
    )
}

/// A C or C++ source or header.
pub(crate) fn is_c_family(file: &str) -> bool {
    let ext = to_lower(lang_ext(file));
    is_c_source(&ext) || is_c_header(&ext)
}

/// Go `contains` (`resolve.go:1643`): whether `ids` holds `id`.
pub(crate) fn contains(ids: &[impl AsRef<str>], id: &str) -> bool {
    ids.iter().any(|x| x.as_ref() == id)
}

/// Go `unique`: the only id matching `pred`, or "" if zero or more than one do.
pub(crate) fn unique(ids: &[impl AsRef<str>], pred: impl Fn(&str) -> bool) -> String {
    let mut found = "";
    for id in ids.iter().map(AsRef::as_ref) {
        if pred(id) {
            if !found.is_empty() {
                return String::new();
            }
            found = id;
        }
    }
    found.to_string()
}

/// Go `goModDir` (`resolve.go:1667`): the directory of the nearest go.mod above file `f`, or "".
pub(crate) fn go_mod_dir(go_mods: &BTreeMap<String, String>, f: &str) -> String {
    let mut dir = path::dir(f);
    loop {
        if go_mods.contains_key(&dir) {
            return dir;
        }
        if dir == "." || dir == "/" {
            return String::new();
        }
        dir = path::dir(&dir);
    }
}

/// The files of the corpus by the module names a PowerShell import can give them.
struct PsFiles<'a> {
    /// The id of the path without its extension -> the files.
    paths: HashMap<String, Vec<&'a str>>,
    /// Upstream `_alias_index` (`build.py`): the file name alone, or behind its directory.
    names: HashMap<String, Vec<&'a str>>,
}

impl<'a> PsFiles<'a> {
    fn new(results: &'a [Cow<'_, Result>]) -> Self {
        let (mut paths, mut names) = (HashMap::default(), HashMap::default());
        for n in results.iter().flat_map(|r| &r.nodes) {
            let f = n.source_file.as_str();
            if f.is_empty() || n.label != path::base(f) {
                continue;
            }
            let id = make_id(&[no_ext(f)]);
            let stem = stem_name(f);
            let mut old = vec![
                make_id(&[&stem]),
                make_id(&[&path::base(&path::dir(f)), &stem]),
            ];
            old.dedup();
            for k in old.into_iter().filter(|k| *k != id) {
                names.entry(k).or_insert_with(Vec::new).push(f);
            }
            paths.entry(id).or_insert_with(Vec::new).push(f);
        }
        PsFiles { paths, names }
    }

    /// The one PowerShell file that `module` names, and whether by its path from the root: only
    /// then is the import evidence for a call, as upstream.
    fn module(&self, module: &str) -> Option<(&'a str, bool)> {
        let k = make_id(&[module]);
        let by_path = self.paths.get(&k);
        match by_path.or_else(|| self.names.get(&k))?.as_slice() {
            [f] if langfamily::of(f) == "powershell" => Some((f, by_path.is_some())),
            _ => None,
        }
    }
}

/// Go `importTargets` (`resolve.go:1686`): the corpus files `im` imports, in order, without the
/// importing file and without repeats. Go passes nil maps where a caller has no Go data; pass
/// empty ones (`&Default::default()`). `go_targets` is Go's `goTargets`, a cache the call fills
/// (`resolve.go:1707`), so it is `&mut`.
pub(crate) fn import_targets(
    im: &Imp,
    corpus: &Corpus,
    go_pkgs: &HashMap<String, Vec<String>>,
    go_mods: &BTreeMap<String, String>,
    go_targets: &mut HashMap<[String; 2], Vec<String>>,
) -> Vec<String> {
    let from = im.file.as_str();
    let mut out: Vec<String> = Vec::new();
    let add = |out: &mut Vec<String>, t: String| {
        if !t.is_empty() && t != from && !contains(out, &t) {
            out.push(t);
        }
    };
    match corpus.ext_of(from) {
        ".py" => {
            add(&mut out, resolve_py_module(from, &im.spec, corpus));
            let spec = im.spec.strip_suffix('.').unwrap_or(&im.spec);
            for name in &im.names {
                add(
                    &mut out,
                    resolve_py_module(from, &format!("{spec}.{name}"), corpus),
                );
            }
        }
        ".rs" => {
            let spec = rs_spec(from, &im.spec, corpus);
            if im.names.is_empty() {
                add(&mut out, resolve_rust_path(from, &spec, corpus));
            }
            for name in &im.names {
                add(
                    &mut out,
                    resolve_rust_path(from, &format!("{spec}::{name}"), corpus),
                );
            }
        }
        ".go" => {
            let own = go_mod_dir(go_mods, from);
            let pkg = go_targets
                .entry([im.spec.clone(), own.clone()])
                .or_insert_with(|| {
                    let mut all = ids(go_pkgs, &im.spec).to_vec();
                    // Two checkouts of one module: bind inside the importer's own.
                    let mine = keep(&all, |f| go_mod_dir(go_mods, f) == own);
                    if !mine.is_empty() {
                        all = mine;
                    }
                    let mut pkg: Vec<String> = Vec::new();
                    for f in all {
                        if !f.is_empty() && !contains(&pkg, &f) {
                            pkg.push(f);
                        }
                    }
                    pkg
                });
            if !contains(pkg, from) {
                return pkg.clone();
            }
            for f in pkg.iter() {
                add(&mut out, f.clone());
            }
        }
        // D-107: an absolute bash `source /x.sh` stays external; joining it onto the script's
        // directory would bind an in-root file of the same relative path.
        ".sh" | ".bash" if im.spec.starts_with('/') => {}
        // D-204: a Swift `import` names a module, never a file.
        ".swift" => {}
        // R `source()`: the path from the file's directory.
        _ if super::r::is_source(im) => {
            let file = path::join(&[&path::dir(from), &im.spec]);
            if !im.spec.starts_with('/') && corpus.contains(&file) {
                add(&mut out, file);
            }
        }
        // A module name, never a path: `PsFiles` finds its file.
        _ if langfamily::of(from) == "powershell" => {}
        // D-238: a shell `source` (`from_import`) of a bare name (`up` is the name) or of a `$VAR`
        // path (`up` is empty) names the file beside the script, when there is one.
        ".sh" | ".bash" | ""
            if im.from_import
                && im
                    .up
                    .first()
                    .is_some_and(|u| *u == im.spec || im.spec.contains('$')) =>
        {
            add(&mut out, resolve_beside_script(from, &im.spec, corpus));
        }
        // #932: `@import("x.zig")` is the file beside this one; `@import("std")` is a module.
        ".zig" => {
            let file = path::join(&[&path::dir(from), &im.spec]);
            if corpus.contains(&file) {
                add(&mut out, file);
            }
        }
        // An `#include` is a path from the directory of the file.
        _ if is_dm(from) => {
            let file = path::join(&[&path::dir(from), &im.spec]);
            if corpus.contains(&file) {
                add(&mut out, file);
            }
        }
        ".lua" | ".luau" | ".toc" => {
            // The name upstream reads; empty for a `require` it does not see.
            let module = im.up.first().unwrap_or(&im.spec);
            add(&mut out, resolve_lua_module(from, module, corpus));
        }
        _ => {
            let mut spec = im.spec.clone();
            if im.rel && !spec.starts_with('.') && !spec.starts_with('/') {
                spec = format!("./{spec}");
            }
            // D-099: `./m.js?v=1` / `./m.js#x` name `m.js`; a C `#include "C#/api.h"` keeps its `#`.
            spec.truncate(js_spec_path(&im.file, &spec).len());
            if lang_ext(from) == ".rb" && path::ext(&spec) != ".rb" {
                spec.push_str(".rb");
            }
            let t = match rel_base(&im.file, &spec) {
                // #392, #454: a bare JS/TS specifier can be an alias of a corpus file.
                _ if js_imports(&im.file) && !spec.starts_with(['.', '/']) => {
                    corpus.workspaces.alias(&im.file, &spec, corpus)
                }
                Some(base) => (lang_ext(from) == ".rb")
                    .then_some(&base)
                    .and_then(|b| corpus.native(b))
                    .unwrap_or_else(|| resolve_js_path(&base, &im.file, corpus)),
                None => String::new(),
            };
            if !t.is_empty() {
                return vec![t];
            }
        }
    }
    out
}

/// Upstream `_resolve_lua_import_target` (`resolution.py:1035-1072`): the file of
/// `require("a.b")`, `a/b.lua` or `a/b/init.lua` (or `.luau`) under the directory of `from` or
/// one of its five parents; "" when there is none.
fn resolve_lua_module(from: &str, module: &str, corpus: &Corpus) -> String {
    if module.is_empty() {
        return String::new();
    }
    let rel = module.replace('.', "/");
    // `../b` becomes `///b`, an absolute path to upstream, which finds nothing there.
    if rel.starts_with('/') {
        return String::new();
    }
    let mut dir = path::dir(from);
    for _ in 0..6 {
        for tail in [".lua", ".luau", "/init.lua", "/init.luau"] {
            if let Some(file) = corpus.native(&path::join(&[&dir, &format!("{rel}{tail}")])) {
                return file;
            }
        }
        if dir == "." {
            break;
        }
        dir = path::dir(&dir);
    }
    String::new()
}

/// [`resolve_module_path`] for an import of `from`: in JS/TS, a missing `.js` or `.jsx` file
/// first names its TypeScript source.
pub(super) fn resolve_js_path(base: &str, from: &str, corpus: &Corpus) -> String {
    // TypeScript names the output file: `./x.js` is x.ts on disk.
    if js_imports(from) && !corpus.contains(base) {
        let tos: &[&str] = match path::ext(base) {
            ".js" => &[".ts", ".tsx"],
            ".jsx" => &[".tsx"],
            _ => &[],
        };
        for to in tos {
            let t = format!("{}{to}", no_ext(base));
            if corpus.contains(&t) {
                return t;
            }
        }
    }
    resolve_module_path(base, corpus)
}

/// D-240: the file of a workspace package that a JS/TS import names by the package's name, or
/// "". Not part of [`import_targets`]: it is no tie-break for any name, so only the import edges
/// and the names the statement itself takes read it.
pub(crate) fn workspace_target(im: &Imp, corpus: &Corpus) -> String {
    if !js_imports(&im.file) {
        return String::new();
    }
    let spec = js_spec_path(&im.file, &im.spec);
    let t = corpus.workspaces.resolve(&im.file, spec, corpus);
    if t == im.file { String::new() } else { t }
}

/// Whether `name` is `pat`, where a `*` or `$` stands for any text. As in a shell, neither gives a
/// hidden file.
fn glob(pat: &str, name: &str) -> bool {
    let (first, last) = match (pat.split_once(['*', '$']), pat.rsplit_once(['*', '$'])) {
        (Some((a, _)), Some((_, z))) => (a, z),
        _ => return pat == name,
    };
    if first.is_empty() && name.starts_with('.') {
        return false;
    }
    let Some(mut rest) = name.strip_prefix(first).and_then(|r| r.strip_suffix(last)) else {
        return false;
    };
    let mid = pat
        .get(first.len() + 1..pat.len() - last.len() - 1)
        .unwrap_or("");
    mid.split(['*', '$']).all(|p| match rest.split_once(p) {
        Some((_, r)) => {
            rest = r;
            true
        }
        None => p.is_empty(),
    })
}

/// The directories whose angle includes are the system's.
pub(crate) const SYSTEM_DIRS: [&str; 7] = [
    "sys/",
    "linux/",
    "asm/",
    "asm-generic/",
    "net/",
    "netinet/",
    "arpa/",
];

/// D-238, upstream `_resolve_c_include_edges`: for a quoted or `<dir/x.h>` include of a C/C++
/// file, the header whose path ends in the spec, exact case before any case; of several, the one
/// sharing the most leading directories with the includer, and "" on a tie. A spec with a `/`
/// that is a header's whole path names that one. An angle include under a system directory
/// names none.
fn resolve_c_header(im: &Imp, corpus: &Corpus) -> String {
    let ext = to_lower(lang_ext(&im.file));
    if !(is_c_source(&ext) || is_c_header(&ext))
        || !(im.rel || im.spec.contains('/'))
        || (!im.rel && SYSTEM_DIRS.iter().any(|d| im.spec.starts_with(d)))
    {
        return String::new();
    }
    let spec = im.spec.replace('\\', "/");
    if spec.starts_with("./") || spec.starts_with("../") || spec.starts_with('/') {
        return String::new();
    }
    let Some(named) = corpus.headers().get(&to_lower(&path::base(&spec))) else {
        return String::new();
    };
    let ends = |f: &str, s: &str| {
        f.strip_suffix(s)
            .is_some_and(|d| d.is_empty() || d.ends_with('/'))
    };
    // A header at the scan root keeps the target main gave it, bare name or not.
    if named.contains(&spec) {
        return spec;
    }
    let mut hits: Vec<&String> = named.iter().filter(|f| ends(f, &spec)).collect();
    if hits.is_empty() {
        let low = to_lower(&spec);
        hits = named.iter().filter(|f| ends(&to_lower(f), &low)).collect();
    }
    let dir = path::dir(&im.file);
    let shared = |f: &str| {
        let d = path::dir(f);
        dir.split('/')
            .zip(d.split('/'))
            .take_while(|(a, b)| a == b)
            .count()
    };
    let best = hits.iter().map(|f| shared(f)).max();
    hits.retain(|f| Some(shared(f)) == best);
    match hits[..] {
        [f] => f.clone(),
        _ => String::new(),
    }
}

/// D-238, upstream `bash.py:714-790`: the corpus file at `spec`, leading `$VAR` / `${VAR}`
/// expansions dropped, under the script's directory; "" when the rest still expands or, after an
/// expansion, climbs with `..`.
fn resolve_beside_script(from: &str, spec: &str, corpus: &Corpus) -> String {
    let mut tail = spec;
    while let Some(r) = tail.strip_prefix('$') {
        let name = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let after = match r.strip_prefix('{') {
            Some(braced) => braced.split_once('}').map(|x| x.1),
            None if r.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') => {
                Some(r.trim_start_matches(name))
            }
            None => None,
        };
        let Some(after) = after else { break };
        tail = after.trim_start_matches('/');
    }
    if tail.contains('$') || (tail != spec && tail.split('/').any(|s| s == "..")) {
        return String::new();
    }
    let t = path::join(&[&path::dir(from), tail]);
    if corpus.contains(&t) {
        t
    } else {
        String::new()
    }
}

/// D-394: the id `from` and the types around it, inside out.
fn kt_scopes<'a>(from: &'a str, owner: &'a HashMap<Text, Text>) -> impl Iterator<Item = &'a str> {
    // Bounded so ids that own each other can't hang.
    std::iter::successors(Some(from), |k| {
        Some(text(owner, k)).filter(|o| !o.is_empty())
    })
    .take(64)
}

/// D-394: the type that the Kotlin `path` (`Obj`, `Box.Obj`) names at `from`, or "": its first name
/// is a member (`on`) of a type around `from`, else a top-level type (`top`).
fn kt_path(
    path: &str,
    from: &str,
    owner: &HashMap<Text, Text>,
    on: impl Fn(&str, &str) -> String,
    top: impl Fn(&str) -> String,
) -> String {
    let mut segs = path.split('.');
    let root = segs.next().unwrap_or_default();
    let mut ty = kt_scopes(from, owner)
        .map(|k| on(k, root))
        .find(|t| !t.is_empty())
        .unwrap_or_else(|| top(root));
    for s in segs {
        ty = on(&ty, s);
    }
    ty
}

/// D-394: the top-level type `name` that the Kotlin file `r` sees: its own, else the one it imports
/// (see [`kt_import`]), else the one of its package; or "".
fn kt_top_type(
    name: &str,
    r: &Result,
    fqn: &HashMap<String, Vec<String>>,
    id_file: &HashMap<Text, Text>,
    on: impl Fn(&str, &str) -> String,
) -> String {
    let all = ids(fqn, &jvm_fqn(r, name));
    let own = unique(all, |id| text(id_file, id) == r.file);
    if !own.is_empty() {
        return own;
    }
    if (r.imps.iter()).any(|im| im.spec.rsplit('.').next() == Some(name)) {
        return kt_import(name, r, fqn, true, on).unwrap_or_default();
    }
    unique(all, |_| true)
}

/// D-394: the type of the full name `path` (`pkg.Box.Item`): the longest prefix that is a top-level
/// type of the corpus (`named`; `Some("")` for a tie), then its members (`on`); or "".
fn jvm_type(
    path: &str,
    named: impl Fn(&str) -> Option<String>,
    on: impl Fn(&str, &str) -> String,
) -> String {
    let ends = path.rmatch_indices('.').map(|(i, _)| i);
    std::iter::once(path.len())
        .chain(ends)
        .find_map(|at| Some((at, named(&path[..at])?)))
        .map_or_else(String::new, |(at, id)| {
            (path[at..].split('.').skip(1)).fold(id, |t, s| on(&t, s))
        })
}

/// D-394: what the import of `name` in the Kotlin file `r` names: a top-level type, or a member
/// (`on`) of one at any depth. "" when that is outside the corpus. `None`: no such import, one of
/// several types of one full name, or, unless `ty` says that `name` is a type, one that can be a
/// top-level function.
fn kt_import(
    name: &str,
    r: &Result,
    fqn: &HashMap<String, Vec<String>>,
    ty: bool,
    on: impl Fn(&str, &str) -> String,
) -> Option<String> {
    let mut hit = None;
    for im in &r.imps {
        let (package, last) = im.spec.rsplit_once('.').unwrap_or(("", &im.spec));
        if last != name {
            continue;
        }
        // The longest prefix that is a top-level type of the corpus.
        let ends = im.spec.rmatch_indices('.').map(|(i, _)| i);
        let top = std::iter::once(im.spec.len())
            .chain(ends)
            .map(|at| (at, ids(fqn, &im.spec[..at])))
            .find(|(_, all)| !all.is_empty());
        match top {
            Some((at, [id])) => {
                let tgt = (im.spec[at..].split('.'))
                    .filter(|s| !matches!(*s, "" | "Companion"))
                    .fold(id.clone(), |t, s| on(&t, s));
                if !tgt.is_empty() {
                    return Some(tgt);
                }
            }
            Some(_) => return None,
            None if ty || package.rsplit('.').next().is_some_and(kt_upper) => {}
            None => continue,
        }
        hit = Some(String::new());
    }
    hit
}

/// `pkg.Name` in the package of `r`.
fn jvm_fqn(r: &Result, name: &str) -> String {
    if r.go_pkg.is_empty() {
        name.to_string()
    } else {
        format!("{}.{name}", r.go_pkg)
    }
}

/// The `package` clauses of each Scala file that has one.
fn scala_packages_of<'a>(results: &'a [Cow<'_, Result>]) -> HashMap<&'a str, Vec<&'a str>> {
    let scala = |r: &&Cow<'_, Result>| matches!(lang_ext(&r.file), ".scala" | ".sc");
    (results.iter().filter(scala))
        .map(|r| {
            let tags = r.java_ovl.iter().filter_map(|s| s.strip_prefix("p "));
            (r.file.as_str(), tags.collect())
        })
        .filter(|(_, tags): &(_, Vec<_>)| !tags.is_empty())
        .collect()
}

/// A Java or Kotlin file (graphify-rs-0gc.24).
fn is_jvm(file: &str) -> bool {
    matches!(lang_ext(file), ".java" | ".kt" | ".kts")
}

/// A JS/TS relative specifier without its `?query` / `#fragment` (upstream cuts only when it
/// starts with '.'; an alias like '@/x.js?v=1' is left whole).
fn js_spec_path<'a>(file: &str, spec: &'a str) -> &'a str {
    match spec.find(['?', '#']) {
        Some(i) if spec.starts_with('.') && js_imports(file) => &spec[..i],
        _ => spec,
    }
}

/// Go `jsSelfFallback`: a './x.js' that fell back to the importing file itself, which upstream
/// drops.
fn js_self_fallback(im: &Imp, targets: &[String]) -> bool {
    let ext = path::ext(js_spec_path(&im.file, &im.spec));
    targets.len() == 1
        && targets[0] == im.file
        && (ext == ".js" || ext == ".jsx")
        && lang_ext(&im.file) != ext
}

/// Go `resolveRustPath`: the corpus file of the deepest module a `crate::`, `self::` or
/// `super::` path names; any other path is external ("").
fn resolve_rust_path(from: &str, spec: &str, corpus: &Corpus) -> String {
    let mut segs: Vec<&str> = spec
        .strip_suffix("::*")
        .unwrap_or(spec)
        .split("::")
        .collect();
    let dir = path::dir(from);
    // Children of mod.rs, lib.rs and main.rs sit beside it; any other file keeps them in a
    // directory named after itself.
    let b = path::base(&native_name(from));
    let mut own = if b != "mod.rs" && b != "lib.rs" && b != "main.rs" {
        path::join(&[&dir, b.strip_suffix(".rs").unwrap_or(&b)])
    } else {
        dir.clone()
    };
    let bases: Vec<String> = match segs[0] {
        "crate" => {
            let mut root = dir.clone();
            loop {
                let has = |f: &str| corpus.native(&path::join(&[&root, f])).is_some();
                if has("lib.rs") || has("main.rs") {
                    break;
                }
                if root == "." || root == "/" {
                    return String::new();
                }
                root = path::dir(&root);
            }
            segs.remove(0);
            vec![root]
        }
        // A crate root that is not lib.rs/main.rs (src/bin/x.rs) also keeps its children
        // beside it.
        "self" => {
            segs.remove(0);
            vec![own, dir]
        }
        "super" => {
            while segs.first() == Some(&"super") {
                own = path::dir(&own);
                segs.remove(0);
            }
            vec![own]
        }
        _ => return String::new(),
    };
    for base in &bases {
        for n in (1..=segs.len()).rev() {
            let p = path::join(&[base, &path::join(&segs[..n])]);
            let mut files = [format!("{p}.rs"), format!("{p}/mod.rs")].into_iter();
            if let Some(file) = files.find_map(|f| corpus.native(&f)) {
                return file;
            }
        }
    }
    String::new()
}

/// Go `resolvePyModule`: a dotted Python module to a corpus file. Leading dots walk up from the
/// importer's directory. An absolute module is probed from the corpus root and from each
/// ancestor directory that is not itself a package, and binds only when exactly one holds it.
fn resolve_py_module(from: &str, module: &str, corpus: &Corpus) -> String {
    let rel = module.trim_start_matches('.');
    let dots = module.len() - rel.len();
    let rel = rel.replace('.', "/");
    let probe = |dir: &str| -> String {
        // Python loads the package `m/` before the module `m.py`.
        let hit = corpus.py_file(&path::join(&[dir, &rel]));
        hit.filter(|f| !rel.is_empty() || is_py_init(f))
            .unwrap_or_default()
    };
    let mut dir = path::dir(from);
    if dots > 0 {
        return probe(&path::join(&[&dir, &"../".repeat(dots - 1)]));
    }
    let root = probe(".");
    // D-362: the module at the scan root wins over a nested namesake, as upstream; a loose file
    // of a stdlib name does not.
    if !root.is_empty()
        && root != from
        && (is_py_init(&root) || !PY_STDLIB.contains(&rel.split('/').next().unwrap_or("")))
    {
        return root;
    }
    // The importer alone holds the name.
    let mut own = false;
    let mut found = String::new();
    if root == from && !is_py_init(from) {
        own = true;
    } else {
        found = root;
    }
    // Go loops until "."; an absolute path would loop forever at "/" there.
    while dir != "." && dir != "/" {
        // A package's siblings are not importable by bare name.
        if !corpus.is_py_package(&format!("{dir}/")) {
            let hit = probe(&dir);
            if !hit.is_empty() {
                // D-362: a module is no second holder of its own name. A package's
                // `__init__.py` is: the name it imports can be its own.
                if hit == from && !is_py_init(from) {
                    own = true;
                } else if found.is_empty() {
                    found = hit;
                } else {
                    return String::new();
                }
            }
        }
        dir = path::dir(&dir);
    }
    if found.is_empty() && own {
        return from.to_string();
    }
    if found.is_empty() {
        return resolve_py_packaged(&rel, corpus);
    }
    found
}

/// Python names that a bare `import` means before any project file (upstream
/// `_PYTHON_STDLIB_MODULE_NAMES`).
const PY_STDLIB: &[&str] = &[
    "abc",
    "aifc",
    "annotationlib",
    "antigravity",
    "argparse",
    "array",
    "ast",
    "asynchat",
    "asyncio",
    "asyncore",
    "atexit",
    "audioop",
    "base64",
    "bdb",
    "binascii",
    "bisect",
    "builtins",
    "bz2",
    "cProfile",
    "calendar",
    "cgi",
    "cgitb",
    "chunk",
    "cmath",
    "cmd",
    "code",
    "codecs",
    "codeop",
    "collections",
    "colorsys",
    "compileall",
    "compression",
    "concurrent",
    "configparser",
    "contextlib",
    "contextvars",
    "copy",
    "copyreg",
    "crypt",
    "csv",
    "ctypes",
    "curses",
    "dataclasses",
    "datetime",
    "dbm",
    "decimal",
    "difflib",
    "dis",
    "doctest",
    "email",
    "encodings",
    "ensurepip",
    "enum",
    "errno",
    "faulthandler",
    "fcntl",
    "filecmp",
    "fileinput",
    "fnmatch",
    "fractions",
    "ftplib",
    "functools",
    "gc",
    "genericpath",
    "getopt",
    "getpass",
    "gettext",
    "glob",
    "graphlib",
    "grp",
    "gzip",
    "hashlib",
    "heapq",
    "hmac",
    "html",
    "http",
    "idlelib",
    "imaplib",
    "imghdr",
    "imp",
    "importlib",
    "inspect",
    "io",
    "ipaddress",
    "itertools",
    "json",
    "keyword",
    "lib2to3",
    "linecache",
    "locale",
    "logging",
    "lzma",
    "mailbox",
    "mailcap",
    "marshal",
    "math",
    "mimetypes",
    "mmap",
    "modulefinder",
    "msilib",
    "msvcrt",
    "multiprocessing",
    "netrc",
    "nis",
    "nntplib",
    "nt",
    "ntpath",
    "nturl2path",
    "numbers",
    "opcode",
    "operator",
    "optparse",
    "os",
    "ossaudiodev",
    "pathlib",
    "pdb",
    "pickle",
    "pickletools",
    "pipes",
    "pkgutil",
    "platform",
    "plistlib",
    "poplib",
    "posix",
    "posixpath",
    "pprint",
    "profile",
    "pstats",
    "pty",
    "pwd",
    "py_compile",
    "pyclbr",
    "pydoc",
    "pydoc_data",
    "pyexpat",
    "queue",
    "quopri",
    "random",
    "re",
    "readline",
    "reprlib",
    "resource",
    "rlcompleter",
    "runpy",
    "sched",
    "secrets",
    "select",
    "selectors",
    "shelve",
    "shlex",
    "shutil",
    "signal",
    "site",
    "smtpd",
    "smtplib",
    "sndhdr",
    "socket",
    "socketserver",
    "spwd",
    "sqlite3",
    "sre_compile",
    "sre_constants",
    "sre_parse",
    "ssl",
    "stat",
    "statistics",
    "string",
    "stringprep",
    "struct",
    "subprocess",
    "sunau",
    "symtable",
    "sys",
    "sysconfig",
    "syslog",
    "tabnanny",
    "tarfile",
    "telnetlib",
    "tempfile",
    "termios",
    "textwrap",
    "this",
    "threading",
    "time",
    "timeit",
    "tkinter",
    "token",
    "tokenize",
    "tomllib",
    "trace",
    "traceback",
    "tracemalloc",
    "tty",
    "turtle",
    "turtledemo",
    "types",
    "typing",
    "unicodedata",
    "unittest",
    "urllib",
    "uu",
    "uuid",
    "venv",
    "warnings",
    "wave",
    "weakref",
    "webbrowser",
    "winreg",
    "winsound",
    "wsgiref",
    "xdrlib",
    "xml",
    "xmlrpc",
    "zipapp",
    "zipfile",
    "zipimport",
    "zlib",
    "zoneinfo",
];

/// The one file that is the module `rel` (`a/b`) by its `__init__.py` chain, wherever the package
/// lies (upstream `_repoint_python_package_imports`, #905), or as a PEP 420 namespace module under
/// a `src/` root (upstream eaa4aba, #4929): `<...>/src/a/b.py` with `src` the nearest `src`
/// directory and no `__init__.py` beside the file.
fn resolve_py_packaged(rel: &str, corpus: &Corpus) -> String {
    if PY_STDLIB.contains(&rel.split('/').next().unwrap_or("")) {
        return String::new();
    }
    match corpus.py_modules().get(rel).map(Vec::as_slice) {
        Some([(f, false)]) => f.clone(),
        // A loose `src/helpers.py` is no package. A `src` inside the module path means the nearest
        // `src` is not the one before it.
        Some([(f, true)]) if rel.contains('/') && !rel.split('/').any(|p| p == "src") => f.clone(),
        _ => String::new(),
    }
}

/// Go `relBase`: the corpus path a relative specifier names, before any probing; `None` for a
/// bare specifier (an external package).
fn rel_base(from_file: &str, spec: &str) -> Option<String> {
    // The `@/` project-root convention, for a language other than JS/TS (see `Workspaces::alias`).
    if let Some(s) = spec.strip_prefix("@/") {
        return Some(path::clean(s));
    }
    if !spec.starts_with('.') && !spec.starts_with('/') {
        return None;
    }
    Some(path::clean(&path::join(&[&path::dir(from_file), spec])))
}

/// Go `resolveModulePath` (`resolve.go:1877`): the corpus file a JS/TS module path names (the
/// path itself, then the implementation extensions, then a directory index, then a `.d.ts`
/// declaration), or "" when nothing matches.
pub(crate) fn resolve_module_path(base: &str, corpus: &Corpus) -> String {
    if corpus.contains(base) {
        return base.to_string();
    }
    // D-133: `.d.ts` (the last extension) is tried after the implementations and the directory
    // indexes, so `./api` keeps `api/index.ts` over a sibling `api.d.ts` (upstream #5472).
    // The extensions `.graphifyrc` declares as JS or TS come after the native ones, and a native
    // one declared as another language names no module (upstream `_resolve_js_import_path`).
    let more = declared(&JS_RESOLVE_EXTS);
    let probe = |stem: &str, native: &[&str]| {
        (native.iter().copied())
            .chain(more.iter().map(String::as_str))
            .map(|ext| format!("{stem}{ext}"))
            .find(|t| corpus.contains(t) && JS_RESOLVE_EXTS.contains(&lang_ext(t)))
    };
    if let Some(t) =
        probe(base, &JS_RESOLVE_EXTS).or_else(|| probe(&format!("{base}/index"), &JS_INDEX_EXTS))
    {
        return t;
    }
    for t in [format!("{base}.d.ts"), format!("{base}/index.d.ts")] {
        if corpus.contains(&t) {
            return t;
        }
    }
    String::new()
}
