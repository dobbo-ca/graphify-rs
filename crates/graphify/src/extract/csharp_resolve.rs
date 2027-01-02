//! Port of `csharp_resolve.go`: binds the receiver codes `csharp.rs` writes.
//!
//! The functions `resolve.rs` calls ([`new_cs_index`], [`CsIndex::bind`], [`CsMemo`]) are
//! shared API (graphify-rs-ihc.18). Their signatures are proposed here, Go-shaped; the resolve
//! owner may change them.
//!
//! Go's maps become `HashMap`/`HashSet` here: no iteration of one reaches the output (the one
//! range, over `byName` at `csharp_resolve.go:208`, fills a first-wins map whose keys differ per
//! name). Go's `*csTwin` pointers are indices into [`CsIndex`]'s twin store.

use crate::fasthash::{HashMap, HashSet};
use std::borrow::Cow;
use std::sync::{Arc, LazyLock, OnceLock};

use gostd::path;
use gostd::regexp::Regexp;
use gostd::strings::{equal_fold, to_lower, trim_space};
use gostd::unicode::{is_letter, is_number};

use super::extract::Result;
use super::resolve::{NamesIn, contains, ids2, keep, text, unique};
use crate::model::{Confidence, Relation, Text};

/// Go `csTwin`: one of the generic twins upstream keeps apart, its own methods and base names,
/// kept for the one a type name stands for.
struct CsTwin {
    kept: bool,
    methods: Vec<String>,
    bases: Vec<String>,
}

/// D-1370: the bases of a type, however far up, that one call reads: past them it binds nothing.
const CS_BASES: usize = 256;

/// A twin: an index into `CsIndex::twin_store` (Go `*csTwin`).
type Twin = Option<usize>;

/// The `using`s in front of a C# type. The types of one namespace of a file share them.
#[derive(Default)]
struct CsUsings {
    /// the namespaces they bring in
    spaces: HashSet<Text>,
    /// alias -> the names it stands for
    alias: HashMap<Text, Vec<String>>,
}

/// Go `csIndex`: binds the receiver codes `csCalls` writes: a C# member call on its receiver's
/// type, a `new X()` on type X. It is read by every bind run, so nothing in it changes once made
/// (`foreign` is filled on first use, once).
///
/// Shared with resolve.rs (graphify-rs-ihc.18): signature proposed here; the resolve owner may change it.
pub(crate) struct CsIndex<'a> {
    /// top-level type id -> namespace
    ns: HashMap<String, String>,
    /// D-142: every namespace some type is declared in, and each of its parents
    namespaces: HashSet<String>,
    /// type name -> type ids, by file, once per upstream node
    by_name: HashMap<String, Vec<String>>,
    /// name\0namespace -> the ids of by_name, by path segment
    by_ns: HashMap<String, Vec<String>>,
    /// #1000: name\0namespace of several declarations -> how many are in a file, in a directory
    /// and below one, so that `nearest` scans none of them
    near: HashMap<String, CsNear>,
    /// cs_key of type name -> type ids
    by_key: HashMap<String, Vec<String>>,
    /// type id\0cs_key of method name -> method ids
    mkey: HashMap<String, Vec<String>>,
    /// type id\0field -> type id\0field type, as self_target reads
    fields: HashMap<String, Vec<String>>,
    /// D-233: type id\0field\0field type -> the files that declare it. Empty without a project file.
    field_files: HashMap<String, Vec<&'a str>>,
    /// type id -> its usings, for each part
    usings: HashMap<String, Vec<Arc<CsUsings>>>,
    /// type name -> the namespaces by_ns has it in
    spaces: HashMap<String, HashSet<Text>>,
    /// file\0name a using of the file aliases
    aliased: HashSet<String>,
    /// file\0alias a using of the file declares, and file
    alias_in: HashSet<String>,
    /// type id\0name of a type nested in it
    nested: HashSet<String>,
    /// #493: type id\0name -> the id of the type of that name nested in it
    nested_id: HashMap<String, String>,
    /// #493: the ids of the nested types
    nested_ids: HashSet<String>,
    /// #930: the method of a nested type -> its file
    nested_method: HashMap<&'a str, &'a str>,
    /// the names of top-level types declared with more than one arity (`R` and `R<T>`)
    mixed: HashSet<String>,
    /// name -> files with a nested type of it
    nested_in: HashMap<String, Vec<String>>,
    /// generic type ids an in-file stub hides
    shadow: HashSet<String>,
    /// file, a name its type refs make a stub of
    stubs: HashSet<[String; 2]>,
    /// method -> its type
    owner: &'a HashMap<Text, Text>,
    local: &'a NamesIn,
    id_file: &'a HashMap<Text, Text>,
    methods: &'a NamesIn,
    supers: &'a HashMap<String, Vec<String>>,
    open_super: &'a HashSet<String>,
    /// upstream's C# resolvers need a .cs file
    on: bool,
    /// type id -> its same-file generic twins
    twins: HashMap<String, Vec<usize>>,
    twin_store: Vec<CsTwin>,
    /// types of .CS files, upstream's index skips them
    upper: HashMap<String, bool>,
    /// method id -> its name
    mname: HashMap<String, String>,
    /// D-102: type id\0cs_key of method name -> the extension methods of that type
    /// (method id, fewest and most arguments `x.M(rest)` takes; `usize::MAX` for `params`)
    ext: HashMap<String, Vec<(String, usize, usize)>>,
    /// #998: cs_key of method name -> every extension method of that name
    by_ext: HashMap<String, HashMap<String, Vec<Ext>>>,
    /// #998: of those, the `this T` and `this object` ones
    any_ext: HashMap<String, Vec<Ext>>,
    /// #998: cs_key of every method name that is not only an extension
    regular: HashSet<String>,
    /// D-127: method id -> (fewest, most) arguments it takes; `usize::MAX` for `params`
    sig: HashMap<String, (usize, usize)>,
    /// D-392: method id -> its visibility to a bare call: 0, 1 from its own type and the ones in it
    /// (private), 2 none (an explicit interface member)
    hidden: HashMap<String, u8>,
    /// D-392: type id\0name -> `!` for an event, `-` for a private one, else the declared type of
    /// a field or property of a nested type
    values: HashMap<String, String>,
    /// D-392: the ids of the delegates
    delegates: HashSet<String>,
    /// D-392: the types with a base, a primary constructor or halves that are not read
    unseen: HashSet<String>,
    /// D-392: the types with an `inherits` edge that only the name of the base makes
    unsure: &'a HashSet<String>,
    /// D-392: the ids of the top-level interfaces
    interfaces: HashSet<String>,
    /// D-392: the ids two types of one file share (two namespaces, `Inner` and `Inner<T>`)
    shared: HashSet<String>,
    /// D-392: cs_key of every member name some type declares
    members: HashSet<String>,
    /// D-392: the types with 64 or more types around them
    deep: HashSet<String>,
    /// #364: type id\0method name -> (type parameters, return type, file) of each declaration
    returns: HashMap<String, Vec<(usize, String, &'a str)>>,
    /// D-127: type id -> its instance constructors, as (id, fewest, most)
    ctors: HashMap<String, Vec<(String, usize, usize)>>,
    /// cs_key -> other languages' types upstream counts (Go `sync.OnceValue`)
    foreign: OnceLock<HashMap<String, usize>>,
    /// #349: each half of a nested `partial` type -> the half its node becomes
    halves: &'a HashMap<String, String>,
    /// #349: that half\0cs_key of method name -> (method id, file, fewest, most arguments) of all
    /// the halves
    half_methods: HashMap<String, Vec<(String, &'a str, usize, usize)>>,
    /// #349: the nested types whose path is also one with other arities (`O.Cfg`, `O.Cfg<T>` and
    /// `O<T>.Cfg`): a receiver names each of them
    generic_twins: HashSet<&'a str>,
    /// D-233: the directories of the project files
    projects: HashSet<&'a str>,
    /// D-233: nested type id -> its project, and its namespace and path with arities; `None` when
    /// two types share the id. Empty without a project file.
    places: HashMap<&'a str, Option<(&'a str, &'a str)>>,
    /// D-233: that project and path -> the last type of it, as in `nested_id`
    in_project: HashMap<(&'a str, &'a str), &'a str>,
    results: &'a [Cow<'a, Result>],
    /// test files, by upstream's rule
    test: HashMap<String, bool>,
}

/// #998: an extension method: its id, the name of its `this` type (`*` for a type parameter) and
/// the fewest and most arguments `x.M(rest)` takes.
#[derive(Clone)]
struct Ext {
    id: String,
    this: String,
    low: usize,
    max: usize,
}

/// Upstream `_CSHARP_BCL_MEMBER_NAMES`: names a BCL type can own, never bound on a receiver whose
/// members are not known.
const CS_BCL_MEMBERS: &str = " Add Any Cast Clear Compare CompareTo Concat Contains CopyTo Count \
    Dispose Equals First ForEach Format GetEnumerator GetHashCode GetType GetValue IndexOf Insert \
    Join Keys Last Length Parse Remove Replace Select Split Substring ToArray ToDictionary ToLower \
    ToList ToString ToUpper Trim TryParse Values Where ";

const CS_KEYWORDS: [&str; 17] = [
    "bool", "byte", "sbyte", "char", "decimal", "double", "float", "int", "uint", "nint", "nuint",
    "long", "ulong", "short", "ushort", "object", "string",
];

/// The keyword of a built-in type (`System.Boolean` is `bool`), else the name.
fn cs_keyword(name: &str) -> &str {
    let name = name.strip_prefix("global::").unwrap_or(name);
    match name.strip_prefix("System.").unwrap_or(name) {
        "Boolean" => "bool",
        "Byte" => "byte",
        "SByte" => "sbyte",
        "Char" => "char",
        "Decimal" => "decimal",
        "Double" => "double",
        "Single" => "float",
        "Int32" => "int",
        "UInt32" => "uint",
        "IntPtr" => "nint",
        "UIntPtr" => "nuint",
        "Int64" => "long",
        "UInt64" => "ulong",
        "Int16" => "short",
        "UInt16" => "ushort",
        "Object" => "object",
        "String" => "string",
        n => n,
    }
}

/// `this T`, `this object` and `this dynamic` apply to every receiver.
fn cs_any(this: &str) -> bool {
    matches!(this, "*" | "object" | "Object" | "dynamic")
}

/// `m[k]` of a Go `map[string][]string`: nil (empty) when absent.
fn list<'m, T>(m: &'m HashMap<String, Vec<T>>, k: &str) -> &'m [T] {
    m.get(k).map_or(&[], Vec::as_slice)
}

/// Go `newCSIndex` (`csharp_resolve.go:55`). Go passes the shared maps by reference; so does
/// this.
///
/// Shared with resolve.rs (graphify-rs-ihc.18): signature proposed here; the resolve owner may change it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn new_cs_index<'a>(
    results: &'a [Cow<'a, Result>],
    owner: &'a HashMap<Text, Text>,
    local: &'a NamesIn,
    id_file: &'a HashMap<Text, Text>,
    methods: &'a NamesIn,
    supers: &'a HashMap<String, Vec<String>>,
    open_super: &'a HashSet<String>,
    unsure: &'a HashSet<String>,
    halves: &'a HashMap<String, String>,
    files: &'a [String],
) -> CsIndex<'a> {
    let mut x = CsIndex {
        ns: HashMap::default(),
        namespaces: HashSet::default(),
        by_name: HashMap::default(),
        by_ns: HashMap::default(),
        near: HashMap::default(),
        by_key: HashMap::default(),
        mkey: HashMap::default(),
        fields: HashMap::default(),
        field_files: HashMap::default(),
        usings: HashMap::default(),
        spaces: HashMap::default(),
        aliased: HashSet::default(),
        alias_in: HashSet::default(),
        nested: HashSet::default(),
        nested_id: HashMap::default(),
        nested_ids: HashSet::default(),
        nested_method: HashMap::default(),
        nested_in: HashMap::default(),
        mixed: HashSet::default(),
        shadow: HashSet::default(),
        stubs: HashSet::default(),
        owner,
        local,
        id_file,
        methods,
        supers,
        open_super,
        on: false,
        twins: HashMap::default(),
        twin_store: Vec::new(),
        upper: HashMap::default(),
        mname: HashMap::default(),
        ext: HashMap::default(),
        by_ext: HashMap::default(),
        any_ext: HashMap::default(),
        regular: HashSet::default(),
        sig: HashMap::default(),
        hidden: HashMap::default(),
        values: HashMap::default(),
        delegates: HashSet::default(),
        unseen: HashSet::default(),
        unsure,
        interfaces: HashSet::default(),
        shared: HashSet::default(),
        members: HashSet::default(),
        deep: HashSet::default(),
        ctors: HashMap::default(),
        returns: HashMap::default(),
        foreign: OnceLock::new(),
        halves,
        half_methods: HashMap::default(),
        generic_twins: HashSet::default(),
        projects: super::idsalt::cs_projects(files),
        places: HashMap::default(),
        in_project: HashMap::default(),
        results,
        test: HashMap::default(),
    };
    // D-102: (class id, method id, extended type name), resolved once by_ns is built.
    let mut exts: Vec<(String, String, String, usize, usize)> = Vec::new();
    // One upstream node per namespace, arity.
    let mut decls: HashMap<String, usize> = HashMap::default();
    let mut seen: HashSet<String> = HashSet::default();
    let mut arities: HashMap<String, String> = HashMap::default();
    // #349: namespace and path of a nested type, without arities -> (its id, its path) of each.
    let mut paths: HashMap<String, Vec<(&str, &str)>> = HashMap::default();
    for r in results {
        let ext = crate::langfamily::lang_ext(&r.file);
        x.on = x.on || ext == ".cs";
        if !equal_fold(ext, ".cs") {
            continue;
        }
        // Upstream skips .CS in index, usings, bases.
        let upper = ext != ".cs";
        x.test.insert(r.file.clone(), cs_test_path(&r.file));
        let mut sets: HashMap<Vec<&str>, Arc<CsUsings>> = HashMap::default();
        for e in &r.cs_types {
            let parts: Vec<&str> = e.split(' ').collect();
            let id = parts[0];
            // Go indexes parts[1]; every entry holds "id ns".
            let ns = parts.get(1).copied().unwrap_or("");
            if (x.ns.insert(id.to_string(), ns.to_string())).is_some_and(|old| old != ns) {
                x.shared.insert(id.to_string());
            }
            let mut n = ns;
            // The ones around a known one are known.
            while !n.is_empty() && !x.namespaces.contains(n) {
                x.namespaces.insert(n.to_string());
                n = n.rfind('.').map_or("", |i| &n[..i]);
            }
            x.upper.insert(id.to_string(), upper);
            let mut arity = "";
            let mut tw: Twin = None;
            let mut used: Vec<&str> = Vec::new();
            for &f in parts.iter().skip(2) {
                let Some(&c) = f.as_bytes().first() else {
                    continue;
                };
                // Go's f[1:]; read only after an ASCII first byte (a field may start with any rune).
                let rest = f.get(1..).unwrap_or("");
                match c {
                    b'+' | b'&' => {
                        if !upper {
                            used.push(f);
                        }
                        continue;
                    }
                    b'^' => {
                        x.nested.insert(format!("{id}\0{rest}"));
                        let files = x.nested_in.entry(rest.to_string()).or_default();
                        if !contains(files, &r.file) {
                            // One upstream node per file.
                            files.push(r.file.clone());
                        }
                        continue;
                    }
                    b'`' => {
                        arity = f;
                        continue;
                    }
                    // For `resolve.rs` only: the arity of a delegate (D-393), and the namespace
                    // the next `using`s are in (#674).
                    b'<' | b'|' => continue,
                    b'@' => {
                        if !upper
                            && let Some((m, t)) = rest.split_once('/')
                            && let [max, low, t] = t.rsplitn(3, '/').collect::<Vec<_>>()[..]
                        {
                            let max = max.parse().unwrap_or(usize::MAX);
                            let low = low.parse().unwrap_or(0);
                            exts.push((id.to_string(), m.to_string(), t.to_string(), low, max));
                        }
                        continue;
                    }
                    b'#' | b'$' => {
                        // D-127: `#id/fewest/most` a method, `$id/...` a constructor. D-392: then
                        // `/p` for a private method, `/x` for an explicit interface one.
                        let mut p = rest.splitn(4, '/');
                        if let (false, Some(m), Some(low), Some(max)) =
                            (upper, p.next(), p.next(), p.next())
                        {
                            let shape =
                                (low.parse().unwrap_or(0), max.parse().unwrap_or(usize::MAX));
                            if c == b'#' {
                                let who = p.next().map_or(0, |w| if w == "p" { 1 } else { 2 });
                                let at = x.hidden.entry(m.to_string()).or_insert(who);
                                *at = who.min(*at);
                                x.sig.insert(m.to_string(), shape);
                            } else {
                                x.ctors.entry(id.to_string()).or_default().push((
                                    m.to_string(),
                                    shape.0,
                                    shape.1,
                                ));
                            }
                        }
                        continue;
                    }
                    b'~' => {
                        x.shadow.insert(id.to_string());
                        continue;
                    }
                    b'*' => {
                        x.twin_store.push(CsTwin {
                            kept: f == "*!",
                            methods: Vec::new(),
                            bases: Vec::new(),
                        });
                        let i = x.twin_store.len() - 1;
                        tw = Some(i);
                        x.twins.entry(id.to_string()).or_default().push(i);
                        continue;
                    }
                    b'.' => {
                        // csTwins writes `*` before any `.`; Go would panic on a nil twin.
                        if let Some(i) = tw {
                            x.twin_store[i].methods.push(cs_key(rest));
                        }
                        continue;
                    }
                    b':' => {
                        if let Some(i) = tw {
                            x.twin_store[i].bases.push(rest.to_string());
                        }
                        continue;
                    }
                    _ => {}
                }
                let (mut name, typ) = f.split_once('=').unwrap_or((f, ""));
                let mut val = format!("{id}\0{typ}");
                if let Some(base) = name.strip_suffix("[]") {
                    // Upstream skips list fields here.
                    name = base;
                    val = format!("{id}\0[]");
                }
                if !x.projects.is_empty() {
                    let at = format!("{id}\0{name}\0{typ}");
                    x.field_files.entry(at).or_default().push(&r.file);
                }
                let vals = x.fields.entry(format!("{id}\0{name}")).or_default();
                if !contains(vals, &val) {
                    vals.push(val);
                }
            }
            arities
                .entry(id.to_string())
                .or_insert_with(|| arity.to_string());
            if !used.is_empty() {
                let of = (sets.entry(used)).or_insert_with_key(|used| {
                    let mut of = CsUsings::default();
                    for f in used {
                        let Some(rest) = f.strip_prefix('&') else {
                            of.spaces.insert(f[1..].into());
                            continue;
                        };
                        let (a, t) = rest.split_once('=').unwrap_or((rest, ""));
                        of.alias.entry(a.into()).or_default().push(t.to_string());
                        x.aliased.insert(format!("{}\0{t}", r.file));
                        x.alias_in.insert(format!("{}\0{a}", r.file));
                        x.alias_in.insert(r.file.clone());
                    }
                    Arc::new(of)
                });
                x.usings.entry(id.to_string()).or_default().push(of.clone());
            }
            if seen.insert(format!("{id} {ns}{arity}")) {
                *decls.entry(id.to_string()).or_default() += 1;
            }
        }
        if !x.projects.is_empty() {
            let project = super::idsalt::cs_project(&r.file, &x.projects);
            for e in &r.cs_nested {
                if let ["N" | "A", id, path] = e.splitn(3, ' ').collect::<Vec<_>>()[..] {
                    let place = Some((project, path));
                    let at = x.places.entry(id).or_insert(place);
                    if *at != place {
                        *at = None;
                    }
                    x.in_project.insert((project, path), id);
                }
            }
        }
        // Nested type id -> how many types are around it; an outer type comes first.
        let mut depth: HashMap<&str, usize> = HashMap::default();
        // #493: nested types and their methods, for a path that walks into them.
        for e in &r.cs_nested {
            match e.splitn(4, ' ').collect::<Vec<_>>()[..] {
                ["T", o, n, id] => {
                    x.nested_id.insert(format!("{o}\0{n}"), id.to_string());
                    if !x.nested_ids.insert(id.to_string()) {
                        x.shared.insert(id.to_string());
                    }
                    let around = depth.get(o).copied().unwrap_or(0) + 1;
                    depth.insert(id, around);
                    if around >= 64 {
                        x.deep.insert(id.to_string());
                    }
                }
                ["D", id] => {
                    x.delegates.insert(id.to_string());
                }
                ["I", id] => {
                    x.interfaces.insert(id.to_string());
                }
                ["O", id] => {
                    x.unseen.insert(id.to_string());
                }
                ["H", t, n, typ] => {
                    x.values.insert(format!("{t}\0{n}"), typ.to_string());
                }
                ["R", t, n, rest] => {
                    let (k, ret) = rest.split_once(' ').unwrap_or((rest, ""));
                    x.returns.entry(format!("{t}\0{n}")).or_default().push((
                        k.parse().unwrap_or(0),
                        ret.to_string(),
                        &r.file,
                    ));
                }
                ["M", t, n, id] => {
                    x.nested_method.insert(id, &r.file);
                    let ids = x.mkey.entry(format!("{t}\0{}", cs_key(n))).or_default();
                    if !contains(ids, id) {
                        ids.push(id.to_string());
                    }
                }
                ["N" | "A", id, ns, path] if !halves.is_empty() => {
                    let names = path.split('.').map(|s| s.split('`').next().unwrap_or(s));
                    let key = format!("{ns} {}", names.collect::<Vec<_>>().join("."));
                    paths.entry(key).or_default().push((id, path));
                }
                ["S", t, n, rest] => {
                    let shape = rest.split(' ').collect::<Vec<_>>();
                    if let (Some(canon), [id, low, max]) = (halves.get(t), &shape[..]) {
                        let key = format!("{canon}\0{}", cs_key(n));
                        x.half_methods.entry(key).or_default().push((
                            id.to_string(),
                            &r.file,
                            low.parse().unwrap_or(0),
                            max.parse().unwrap_or(usize::MAX),
                        ));
                    }
                }
                _ => {}
            }
        }
        for d in &r.defs {
            let o = text(owner, &d.id);
            if !o.is_empty() {
                let key = cs_key(&d.name);
                x.mname.insert(d.id.to_string(), key.clone());
                // #930: only a receiver of the interface type reaches such a method.
                if x.explicit(&d.id) {
                    continue;
                }
                let ids = x.mkey.entry(format!("{o}\0{key}")).or_default();
                if !contains(ids, &d.id) {
                    ids.push(d.id.to_string());
                }
            }
            let n = decls.get(d.id.as_str()).copied().unwrap_or(0);
            if n > 0 && !contains(list(&x.by_name, &d.name), &d.id) {
                let key = cs_key(&d.name);
                for _ in 0..n {
                    x.by_name
                        .entry(d.name.to_string())
                        .or_default()
                        .push(d.id.to_string());
                    x.by_key
                        .entry(key.clone())
                        .or_default()
                        .push(d.id.to_string());
                }
            }
        }
        for t in &r.type_refs {
            // #930: a base of a nested type does not hide what `new X()` elsewhere names.
            if !t.arg && !x.nested_ids.contains(t.from_id.as_str()) {
                x.stubs.insert([r.file.clone(), t.name.to_string()]);
            }
        }
    }
    x.members = (x.mkey.keys().chain(x.fields.keys()).chain(x.values.keys()))
        .filter_map(|k| Some(k.split_once('\0')?.1.to_string()))
        .collect();
    for of in paths.values() {
        if of.iter().any(|t| t.1 != of[0].1) {
            x.generic_twins.extend(of.iter().map(|t| t.0));
        }
    }
    for (name, ids) in &mut x.by_name {
        // Go `slices.SortStableFunc` by file.
        ids.sort_by_key(|a| text(id_file, a));
        if ids.iter().any(|i| arities.get(i) != arities.get(&ids[0])) {
            x.mixed.insert(name.clone());
        }
        for id in ids.iter() {
            let k = format!("{name}\0{}", text(&x.ns, id));
            if !x.upper.get(id).copied().unwrap_or(false) {
                let ns = Text::from(text(&x.ns, id));
                x.spaces.entry(name.clone()).or_default().insert(ns);
                x.by_ns.entry(k).or_default().push(id.clone());
            }
        }
    }
    // Upstream `_definition_sort_key`: by path segment, so `app/` is before `app-feature/`.
    for (key, ids) in &mut x.by_ns {
        ids.sort_by_cached_key(|id| {
            let file = text(id_file, id).split('/').collect::<Vec<_>>();
            (file, id.clone())
        });
        ids.dedup();
        if ids.len() < 2 {
            continue;
        }
        let near = x.near.entry(key.clone()).or_default();
        for id in ids.iter() {
            let file = text(id_file, id);
            near.file.entry(file.to_string()).or_default().add(id);
            let mut dir = file.rsplit_once('/').map_or("", |d| d.0);
            near.dir.entry(dir.to_string()).or_default().add(id);
            while !dir.is_empty() {
                near.under.entry(dir.to_string()).or_default().add(id);
                dir = dir.rsplit_once('/').map_or("", |d| d.0);
            }
        }
    }
    let extensions: HashSet<&str> = exts.iter().map(|e| e.1.as_str()).collect();
    x.regular = (x.mname.iter())
        .filter(|(id, _)| !extensions.contains(id.as_str()))
        .map(|(_, key)| key.clone())
        .chain(x.mkey.iter().filter_map(|(k, ids)| {
            let plain = ids.iter().any(|id| !extensions.contains(id.as_str()));
            let key = k.split_once('\0')?.1;
            plain.then(|| key.to_string())
        }))
        .collect();
    for (class, m, name, low, max) in exts {
        let Some(key) = x.mname.get(&m).cloned() else {
            continue;
        };
        let t = match name.as_str() {
            "*" => String::new(),
            _ => x.resolve(
                name.trim_end_matches("[]"),
                &class,
                true,
                text(id_file, &class),
            ),
        };
        if !t.is_empty() && t != "^" {
            let key = format!("{t}\0{key}");
            x.ext.entry(key).or_default().push((m.clone(), low, max));
        }
        let ext = Ext {
            id: m,
            this: name,
            low,
            max,
        };
        if cs_any(&ext.this) {
            x.any_ext.entry(key.clone()).or_default().push(ext.clone());
        }
        let ns = text(&x.ns, &class).to_string();
        let levels = x.by_ext.entry(key).or_default();
        levels.entry(ns).or_default().push(ext);
    }
    x
}

/// Go `csMemo`: caches the `new X()` work of one bind run.
///
/// Shared with resolve.rs (graphify-rs-ihc.18): signature proposed here; the resolve owner may change it.
#[derive(Default)]
pub(crate) struct CsMemo {
    /// file, name, qualifier -> its pick
    picks: HashMap<[String; 3], CsPick>,
    /// name -> its candidates, indexed
    cands: HashMap<String, CsCands>,
    /// #998: callee, receiver type, caller's type, argument count -> its extension
    exts: HashMap<(String, Option<String>, String, Option<usize>), String>,
}

/// #1000: the declarations of one `name\0namespace`, counted by where they are.
#[derive(Default)]
struct CsNear {
    file: HashMap<String, CsHit>,
    dir: HashMap<String, CsHit>,
    under: HashMap<String, CsHit>,
}

/// Go `csPick`: a cached choice among the types of one name.
#[derive(Clone, Default)]
struct CsPick {
    tgt: String,
    done: bool,
}

impl CsIndex<'_> {
    /// Go `foreign()`: upstream's unique-name fallback counts every language's types. Built on
    /// first use: it walks every non-C# file. Go scans the files on GOMAXPROCS goroutines and
    /// merges in file order; the result is the same one file at a time.
    fn foreign(&self) -> &HashMap<String, usize> {
        self.foreign.get_or_init(|| {
            let mut foreign: HashMap<String, usize> = HashMap::default();
            if !self.on {
                return foreign;
            }
            // ponytail: one thread; fan out over `workers` if this scan shows in profiles.
            let mut counted: HashSet<&str> = HashSet::default();
            // A Rust const is not a type; a nested Python or Kotlin class (D-235, D-394) is no
            // rival of a C# one.
            let consts: HashSet<&str> = self
                .results
                .iter()
                .flat_map(|r| &r.defs)
                .filter(|d| d.value && d.name.is_empty() || d.no_rival())
                .map(|d| d.id.as_str())
                .collect();
            for r in self.results {
                if equal_fold(crate::langfamily::lang_ext(&r.file), ".cs") {
                    continue;
                }
                let mut contained: Option<HashSet<&str>> = None;
                for nd in &r.nodes {
                    let l = trim_space(&nd.label);
                    if nd.source_file.is_empty()
                        || nd.file_type != "code"
                        || l.is_empty()
                        || l.ends_with(')')
                        || l.contains('.')
                        || consts.contains(nd.id.as_str())
                    {
                        continue;
                    }
                    let contained = contained.get_or_insert_with(|| {
                        r.edges
                            .iter()
                            .filter(|e| e.relation == Relation::CONTAINS)
                            .map(|e| e.target.as_str())
                            .collect()
                    });
                    if contained.contains(nd.id.as_str()) && counted.insert(nd.id.as_str()) {
                        *foreign.entry(cs_key(l)).or_default() += 1;
                    }
                }
            }
            foreign
        })
    }

    /// Go `resolve`: binds a type name seen from type `from` the way upstream's namespace
    /// resolver does: an alias of the name in from's file decides alone, by the ones in from's
    /// scope, else from's namespace, the global one and its usings (one hit, or none when
    /// several), then the parent namespaces, then a name unique in the corpus: "^" when that is a
    /// nested type, which has no node.
    // ponytail: no `using static`; aliases are seen only through types.
    /// #489: the type `name` declared in namespace `ns`.
    pub(crate) fn type_in(&self, ns: &str, name: &str, file: &str) -> Option<&str> {
        self.nearest(&format!("{name}\0{ns}"), file)
    }

    /// #1000: of the declarations `name\0namespace`, the one nearest to `file`, as upstream
    /// `_pick_nearest_candidate`: the same file, the same directory, then the most leading
    /// directories in common, when one only has it; else the first by path.
    fn nearest(&self, key: &str, file: &str) -> Option<&str> {
        let ids = self.by_ns.get(key)?;
        if let [one] = ids.as_slice() {
            return Some(one);
        }
        let near = self.near.get(key)?;
        let dir = file.rsplit_once('/').map_or("", |d| d.0);
        let mut hit = near.file.get(file).or_else(|| near.dir.get(dir));
        let mut up = dir;
        while hit.is_none() && !up.is_empty() {
            hit = near.under.get(up);
            up = up.rsplit_once('/').map_or("", |d| d.0);
        }
        match hit {
            Some(h) if h.n == 1 => Some(&h.id),
            _ => ids.first().map(String::as_str),
        }
    }

    /// The type `name` nested in the type `of`, as the file `file` sees it: of the types of one
    /// path in several projects, the one of its own (D-233).
    fn nested_type(&self, of: &str, name: &str, file: &str) -> Option<&str> {
        let id = self.nested_id.get(&format!("{of}\0{name}"))?;
        let Some(&Some((project, path))) = self.places.get(id.as_str()) else {
            return Some(id);
        };
        let here = super::idsalt::cs_project(file, &self.projects);
        if here == project {
            return Some(id);
        }
        Some(self.in_project.get(&(here, path)).copied().unwrap_or(id))
    }

    /// #493: a declared type read from `from`: a type nested in `from` comes before any other
    /// of that name (C# name lookup), else as `resolve`.
    fn resolve_type(&self, name: &str, from: &str, file: &str) -> String {
        match self.nested_type(from, name, file) {
            Some(id) => id.to_string(),
            None => self.resolve(name, from, true, file),
        }
    }

    /// The declared type of the field or property `name` that `lookup` gave `hit` for, read in the
    /// project that declares it: that of `file` if it does, as the halves of a top-level type of
    /// several projects are one (D-233).
    fn field_type(&self, hit: &str, name: &str, file: &str) -> String {
        let (o, typ) = hit.split_once('\0').unwrap_or((hit, ""));
        let project = |f| super::idsalt::cs_project(f, &self.projects);
        let files = self.field_files.get(&format!("{o}\0{name}\0{typ}"));
        let at = files.map_or(file, |fs| {
            let own = fs.iter().find(|f| project(f) == project(file));
            // A file in no project does not say whose types it reads: the caller's does.
            let other = || Some(&fs[0]).filter(|f| !project(f).is_empty());
            own.or_else(other).map_or(file, |f| f)
        });
        self.resolve_type(typ, o, at)
    }

    /// Whether a `using` of the type `id` brings in the namespace `ns`, not the global one.
    fn uses(&self, id: &str, ns: &str) -> bool {
        !ns.is_empty() && list(&self.usings, id).iter().any(|u| u.spaces.contains(ns))
    }

    /// The names that the `using`s of the type `id` alias as `name`.
    fn alias(&self, id: &str, name: &str) -> Vec<&str> {
        let parts = list(&self.usings, id).iter();
        let of = parts.filter_map(|u| u.alias.get(name)).flatten();
        of.map(String::as_str).collect()
    }

    fn resolve(&self, name: &str, from: &str, unique: bool, file: &str) -> String {
        let in_ns = |name: &str, ns: &str| {
            let id = self.nearest(&format!("{name}\0{ns}"), file);
            id.unwrap_or_default().to_string()
        };
        let ns = text(&self.ns, from);
        let mut keys: Vec<(String, String)> = Vec::new();
        let aliases = self.alias(from, name);
        let aliased = self
            .alias_in
            .contains(&format!("{}\0{name}", text(self.id_file, from)));
        for a in aliases {
            let Some(i) = a.rfind('.') else {
                // Upstream never resolves a dotless alias.
                continue;
            };
            keys.push((a[i + 1..].to_string(), a[..i].to_string()));
        }
        if !aliased {
            keys.push((name.to_string(), ns.to_string()));
            keys.push((name.to_string(), String::new()));
            // Of the `using`s, only those of a namespace that has the name.
            let of = self.spaces.get(name);
            let sets = list(&self.usings, from).iter().zip(of.into_iter().cycle());
            for s in sets.flat_map(|(u, of)| u.spaces.intersection(of)) {
                keys.push((name.to_string(), s.to_string()));
            }
        }
        let mut hit = String::new();
        for (k0, k1) in &keys {
            let id = in_ns(k0, k1);
            if !id.is_empty() && id != hit {
                if !hit.is_empty() {
                    return String::new();
                }
                hit = id;
            }
        }
        if !hit.is_empty() || aliased {
            return hit;
        }
        let mut n = ns;
        while let Some(i) = n.rfind('.') {
            n = &n[..i];
            let id = in_ns(name, n);
            if !id.is_empty() {
                return id;
            }
        }
        let name = cs_key(name);
        let ids = list(&self.by_key, &name);
        if !unique
            || ids.len()
                + list(&self.nested_in, &name).len()
                + self.foreign().get(&name).copied().unwrap_or(0)
                != 1
        {
            return String::new();
        }
        if ids.is_empty() {
            return "^".to_string();
        }
        ids[0].clone()
    }

    /// The type around `caller`: its own type for the initializers of one (#870).
    fn enc<'s>(&'s self, caller: &'s str) -> &'s str {
        if self.ns.contains_key(caller) || self.nested_ids.contains(caller) {
            caller
        } else {
            text(self.owner, caller)
        }
    }

    /// #870: whether `tgt` cannot be what the bare call `name` in an initializer of the type
    /// `caller` names: the type has its own, in a half that `bare` does not trust.
    pub(crate) fn not_own(&self, caller: &str, name: &str, tgt: &str) -> bool {
        let own = list(&self.mkey, &format!("{caller}\0{}", cs_key(name)));
        !own.is_empty() && !contains(own, tgt) && self.enc(caller) == caller
    }

    /// Go `bind` (`csharp_resolve.go:309`): the target of a C# call with a receiver code made in
    /// `file`, and its confidence.
    ///
    /// Shared with resolve.rs (graphify-rs-ihc.18): signature proposed here; the resolve owner may change it.
    pub(crate) fn bind(
        &self,
        m: &mut CsMemo,
        file: &str,
        caller: &str,
        callee: &str,
        recv: &str,
        argc: Option<usize>,
    ) -> (String, Confidence) {
        let enc = self.enc(caller);
        if recv == "new" || recv.starts_with("new ") {
            let prefix = recv.strip_prefix("new").unwrap_or(recv);
            let prefix = prefix.strip_prefix(' ').unwrap_or(prefix);
            let (t, conf) = self.bind_new(m, file, callee, prefix, enc);
            // #1036: a `new` does not say its arity: inside `R`, it can make the `R<T>`.
            if t == enc && self.mixed.contains(callee) {
                return (String::new(), conf);
            }
            return (t, conf);
        } else if let Some(which) = recv.strip_prefix("ctor ") {
            // D-127: `: this(args)` of a constructor, `: base(args)` when there is one base.
            let t = if which == "this" {
                enc.to_string()
            } else {
                match self.bases(enc, self.twin_of(enc, caller)) {
                    Some(bs) if bs.len() == 1 => bs[0].clone(),
                    _ => String::new(),
                }
            };
            return (self.ctor(&t, argc.unwrap_or(0)), Confidence::EXTRACTED);
        }
        let (t, conf, tw, untyped) = self.recv_type(file, caller, recv);
        let key = cs_key(callee);
        if t.is_empty() || t == "^" {
            let ext = match self.unknown(recv, enc) {
                Some(name) if t.is_empty() => {
                    let at = (
                        callee.to_string(),
                        name.map(str::to_string),
                        enc.to_string(),
                        argc,
                    );
                    let hit = m.exts.entry(at);
                    hit.or_insert_with(|| self.guarded(callee, name, enc, argc))
                        .clone()
                }
                _ => String::new(),
            };
            return (ext, Confidence::INFERRED);
        }
        let hit = self.lookup(&t, tw, &key, &self.mkey, argc);
        if hit.is_empty() && !untyped {
            let ext = self.extension(&t, &key, enc, argc);
            if !ext.is_empty() {
                return (ext, Confidence::INFERRED);
            }
        }
        (hit, conf)
    }

    /// The type the receiver code `recv` of a member call in the method `caller` of `file` names, "" or "^"
    /// for none, the confidence of a call through it, its twin, and whether the receiver is only a
    /// name in source.
    fn recv_type(&self, file: &str, caller: &str, recv: &str) -> (String, Confidence, Twin, bool) {
        let enc = self.enc(caller);
        let mut t = String::new();
        let mut conf = Confidence::INFERRED;
        let mut tw: Twin = None;
        // D-102: a `!Name` receiver with no declared type names a type in source, never a value.
        let mut untyped = false;
        if !self.on {
            // Only member calls need a .cs file.
        } else if recv == "this" {
            t = enc.to_string();
            conf = Confidence::EXTRACTED;
            tw = self.twin_of(enc, caller);
        } else if recv == "base" {
            if let Some(bs) = self.bases(enc, self.twin_of(enc, caller))
                && bs.len() == 1
            {
                t = bs[0].clone();
                conf = Confidence::EXTRACTED;
            }
        } else if let Some(r) = recv.strip_prefix('!') {
            let (u, typ) = r.split_once(' ').unwrap_or(("", r));
            untyped = u.is_empty();
            t = match u.strip_prefix("@^") {
                Some(p) => self.qualified(p, enc, file),
                None => self.resolve_type(u, enc, file),
            };
            if t.is_empty() {
                t = self.resolve_type(typ, enc, file);
            }
            if t.is_empty() || t == "^" {
                // #493: a type nested in the caller's own type.
                t = self.nested_type(enc, typ, file).map_or(t, str::to_string);
            }
            conf = Confidence::EXTRACTED;
        } else if let Some(p) = recv.strip_prefix('@') {
            // D-142: a type path, or a static member chain of one.
            (t, conf) = self.path(p, enc, file);
        } else if let Some(r) = recv.strip_prefix('?') {
            let (u, f, chain) = match r.split_once(' ') {
                Some((u, f)) => (u, f, true),
                None => (r, "", false),
            };
            if let Some(p) = u.strip_prefix("@^") {
                t = self.qualified(p, enc, file);
            } else if let Some(p) = u.strip_prefix('@') {
                // D-142: a local typed by a path; #493: its declared type is inferred, as
                // upstream.
                t = self.path(p, enc, file).0;
            } else if let Some(c) = u.strip_prefix('%') {
                t = self.call_return(c, enc, file);
            } else {
                t = self.resolve_type(u, enc, file);
                if t.is_empty() || t == "^" {
                    // #493: a type nested in the caller's own type.
                    t = self.nested_type(enc, u, file).map_or(t, str::to_string);
                }
            }
            if !t.is_empty() && t != "^" && chain {
                let hit = self.lookup(&t, None, f, &self.fields, None);
                t = self.field_type(&hit, f, file);
            }
        }
        (t, conf, tw, untyped)
    }

    /// #493, #921: the type of the declared qualified name `p` (`A.B|B`): by its path, else by its
    /// last name alone.
    fn qualified(&self, p: &str, enc: &str, file: &str) -> String {
        let (p, last) = p.split_once('|').unwrap_or((p, ""));
        let t = self.path(p, enc, file).0;
        if !t.is_empty() || last.is_empty() {
            return t;
        }
        self.resolve(last, enc, true, file)
    }

    /// #349: the target of a C# call that nothing else bound: the one method `callee` that the
    /// arguments fit of the other halves of the nested `partial` type it is made on, in its own
    /// directory: another one can be another assembly's (D-252). A receiver but `this` takes none
    /// when its type has a generic twin, as it may name that one.
    pub(crate) fn other_half(
        &self,
        file: &str,
        caller: &str,
        callee: &str,
        recv: &str,
        argc: Option<usize>,
    ) -> (String, Confidence) {
        let none = (String::new(), Confidence::INFERRED);
        if self.halves.is_empty() || ["new", "ctor"].contains(&recv.split(' ').next().unwrap_or(""))
        {
            return none;
        }
        let (t, conf) = if recv.is_empty() {
            (self.enc(caller).to_string(), Confidence::INFERRED)
        } else {
            let (t, conf, ..) = self.recv_type(file, caller, recv);
            if recv != "this" && self.generic_twins.contains(t.as_str()) {
                return none;
            }
            (t, conf)
        };
        let Some(canon) = self.halves.get(&t) else {
            return none;
        };
        let near = |f: &str| path::dir(f) == path::dir(file);
        let mut hits: Vec<&String> = (self.half_methods)
            .get(&format!("{canon}\0{}", cs_key(callee)))
            .into_iter()
            .flatten()
            .filter(|(_, f, low, max)| near(f) && argc.is_none_or(|n| *low <= n && n <= *max))
            .map(|(id, ..)| id)
            .collect();
        hits.sort();
        hits.dedup();
        match hits[..] {
            [id] => (id.clone(), conf),
            _ => none,
        }
    }

    /// #364: the type `var v = recv.M<A>()` gives `v` in type `enc`: the declared return type of
    /// M, when M has one declaration (of as many type parameters as the call gives); its own type
    /// parameter takes the call's type argument. Upstream `_call_return_type_nid`.
    fn call_return(&self, c: &str, enc: &str, file: &str) -> String {
        let mut p = c.splitn(3, '|');
        let (Some(recv), Some(m), Some(args)) = (p.next(), p.next(), p.next()) else {
            return String::new();
        };
        let args: Vec<&str> = if args.is_empty() {
            Vec::new()
        } else {
            args.split(',').collect()
        };
        let owner = if recv.is_empty() || recv == "this" {
            enc.to_string()
        } else {
            self.type_named(recv, enc, file)
        };
        if owner.is_empty() {
            return String::new();
        }
        let mid = self.lookup(&owner, None, &cs_key(m), &self.mkey, None);
        let decl = text(self.owner, &mid);
        let decls: Vec<&(usize, String, &str)> = self
            .returns
            .get(&format!("{decl}\0{m}"))
            .into_iter()
            .flatten()
            .filter(|d| args.is_empty() || d.0 == args.len())
            .collect();
        let [(_, ret, declared)] = decls[..] else {
            return String::new();
        };
        match ret.strip_prefix('#') {
            Some(i) => match i.parse::<usize>().ok().and_then(|i| args.get(i)) {
                Some(a) if !a.is_empty() => self.type_named(a, enc, file),
                _ => String::new(),
            },
            None if ret.is_empty() => String::new(),
            // D-233: the type is one of the project of M, not of the caller's. A file in no
            // project does not say which: the caller's does.
            None => {
                let none = super::idsalt::cs_project(declared, &self.projects).is_empty();
                self.type_named(ret, decl, if none { file } else { declared })
            }
        }
    }

    /// #364: the type `name` (`T` or `N.T`) names, seen from type `from`; "" for none.
    fn type_named(&self, name: &str, from: &str, file: &str) -> String {
        let t = if name.contains('.') {
            self.path(name, from, file).0
        } else {
            self.resolve_type(name, from, file)
        };
        if t == "^" { String::new() } else { t }
    }

    /// D-142: whether `enc` or a base of it in the corpus has a field or property `name` (a value)
    /// or a nested type of that name (which comes before any namespace).
    fn member_named(&self, enc: &str, name: &str, value: bool) -> bool {
        let mut seen: HashSet<&str> = HashSet::default();
        let mut q = vec![enc];
        while let Some(id) = q.pop() {
            if !seen.insert(id) {
                continue;
            }
            // The rest can have one.
            if seen.len() > CS_BASES {
                return true;
            }
            if self.nested.contains(&format!("{id}\0{name}"))
                || value && !list(&self.fields, &format!("{id}\0{name}")).is_empty()
            {
                return true;
            }
            q.extend(list(self.supers, id).iter().map(String::as_str));
        }
        false
    }

    /// D-142: the type the dotted path `p` seen from type `enc` ends on, with the confidence of the
    /// read: EXTRACTED for a type named in source, INFERRED through a static member's declared
    /// type. The head is read as a type in scope or a namespace looked up outwards from `enc`'s
    /// (the innermost that declares it binds), never both, and never when `enc` has a value or
    /// nested type of that name. An alias head stands for its target. Nothing is guessed: no
    /// match, an ambiguous one or a nested type gives "".
    // ponytail: no `using static`; an inherited member of an out-of-corpus base is not seen.
    fn path(&self, p: &str, enc: &str, file: &str) -> (String, Confidence) {
        let none = (String::new(), Confidence::INFERRED);
        let join = |a: &str, b: &str| {
            if a.is_empty() {
                b.to_string()
            } else {
                format!("{a}.{b}")
            }
        };
        let mut segs: Vec<&str> = p.split('.').collect();
        let head = segs[0];
        // #493: a path from a type nested in `enc` (`Inner.M()` in `Outer`) names only nested types.
        if let Some(id) = self.nested_type(enc, head, file) {
            let mut t = id;
            for s in &segs[1..] {
                let Some(id) = self.nested_type(t, s, file) else {
                    return none;
                };
                t = id;
            }
            return (t.to_string(), Confidence::EXTRACTED);
        }
        if self.member_named(enc, head, true) {
            return none;
        }
        let aliased: String;
        let aliases = self.alias(enc, head);
        let mut roots: Vec<String> = Vec::new();
        let mut t = String::new();
        if !aliases.is_empty() {
            let [a] = aliases[..] else { return none };
            aliased = format!("{a}.{}", segs[1..].join("."));
            segs = aliased.split('.').collect();
            roots.push(String::new());
        } else {
            t = self.resolve(head, enc, false, file);
            let mut ns = text(&self.ns, enc);
            loop {
                roots.push(ns.to_string());
                if ns.is_empty() {
                    break;
                }
                ns = ns.rfind('.').map_or("", |i| &ns[..i]);
            }
            // A type the caller cannot see only stands in when no namespace answers the head.
            if t.is_empty()
                && !roots
                    .iter()
                    .any(|r| self.namespaces.contains(&join(r, head)))
            {
                t = self.resolve(head, enc, true, file);
            }
            if t == "^" {
                return none;
            }
        }
        let mut i = 1;
        if t.is_empty() {
            // The innermost namespace that declares the head binds.
            let Some(mut cur) = roots
                .iter()
                .map(|r| join(r, segs[0]))
                .find(|n| self.namespaces.contains(n))
            else {
                return none;
            };
            loop {
                let Some(s) = segs.get(i) else { return none };
                let ty = self
                    .nearest(&format!("{s}\0{cur}"), file)
                    .unwrap_or_default();
                let ty = ty.to_string();
                let sub = join(&cur, s);
                let deeper = self.namespaces.contains(&sub);
                i += 1;
                match (ty.is_empty(), deeper) {
                    (false, false) => {
                        t = ty;
                        break;
                    }
                    (true, true) => cur = sub,
                    _ => return none,
                }
            }
        } else if roots
            .iter()
            .any(|r| self.namespaces.contains(&join(r, head)))
        {
            // Both a type and a namespace answer to the head.
            return none;
        }
        let mut conf = Confidence::EXTRACTED;
        for s in &segs[i..] {
            // #493: a type nested in `t` itself is the next step, named in source.
            if let Some(id) = self.nested_type(&t, s, file) {
                t = id.to_string();
                continue;
            }
            if self.member_named(&t, s, false) {
                return none;
            }
            let hit = self.lookup(&t, None, s, &self.fields, None);
            t = self.field_type(&hit, s, file);
            if t.is_empty() || t == "^" {
                return none;
            }
            conf = Confidence::INFERRED;
        }
        (t, conf)
    }

    /// #998: whether the members of the receiver code `recv`, of no type of the corpus, cannot be
    /// known, and its type name when it has one: a chain, a type outside the corpus, or a static
    /// member chain of a type. `None` for a type name and for a chain of a value.
    fn unknown<'r>(&self, recv: &'r str, enc: &str) -> Option<Option<&'r str>> {
        let outside = |name: &'r str| {
            let name = name
                .strip_prefix("@^")
                .map_or(name, |p| p.split_once('|').map_or(p, |x| x.1));
            let key = cs_key(name);
            let here = !list(&self.by_key, &key).is_empty()
                || !list(&self.nested_in, &key).is_empty()
                || !self.alias(enc, name).is_empty();
            (!name.is_empty() && !here).then_some(Some(name))
        };
        if let Some(name) = recv.strip_prefix('*') {
            return Some(Some(name).filter(|n| !n.is_empty()));
        }
        if let Some(r) = recv.strip_prefix('!') {
            // A declared type only: a bare name is a type in source.
            return outside(r.split_once(' ')?.0);
        }
        if let Some(path) = recv.strip_prefix('@') {
            let head = cut_at(path, '.');
            let value = !head.chars().next().is_some_and(gostd::unicode::is_upper)
                || self.member_named(enc, head, true);
            // D-1151: `System.IO.Path.Combine(..)` is a static call of the BCL.
            let bcl = matches!(head, "System" | "Microsoft");
            return (!path.starts_with('^') && !value && !bcl).then_some(None);
        }
        let name = recv.strip_prefix('?')?;
        if name.contains(' ') {
            return None;
        }
        match name.chars().next()? {
            '%' => Some(None),
            '@' if !name.starts_with("@^") => None,
            _ => outside(name.trim_start_matches('*')),
        }
    }

    /// #998: the one extension method `callee` for a receiver whose members are not known
    /// (upstream `_resolve_csharp_extension_calls`): no BCL member and no other method has the
    /// name, the nearest visible namespace that declares it decides, the `this` type is `name`
    /// (else `this T` or `this object`; any without a name), and one declaration fits.
    fn guarded(&self, callee: &str, name: Option<&str>, enc: &str, argc: Option<usize>) -> String {
        let key = cs_key(callee);
        if CS_BCL_MEMBERS.contains(&format!(" {callee} ")) || self.regular.contains(&key) {
            return String::new();
        }
        let Some(levels) = self.by_ext.get(&key) else {
            return String::new();
        };
        let mut ns = text(&self.ns, enc);
        let mut level: Vec<&Ext> = Vec::new();
        loop {
            level.extend(levels.get(ns).into_iter().flatten());
            if ns.is_empty() {
                for (_, of) in levels.iter().filter(|(u, _)| self.uses(enc, u)) {
                    level.extend(of);
                }
            }
            if !level.is_empty() || ns.is_empty() {
                break;
            }
            ns = ns.rfind('.').map_or("", |i| &ns[..i]);
        }
        let of = |f: &dyn Fn(&Ext) -> bool| level.iter().copied().filter(|e| f(e)).collect();
        let applicable: Vec<&Ext> = match name {
            None => level.clone(),
            Some(name) => {
                // An array receiver is typed by its element; a keyword one is no array.
                let keyword = cs_keyword(name);
                let exact: Vec<&Ext> = of(&|e| {
                    cs_keyword(&e.this) == keyword
                        || !CS_KEYWORDS.contains(&keyword)
                            && e.this.strip_suffix("[]") == Some(name)
                });
                if exact.is_empty() {
                    of(&|e| cs_any(&e.this))
                } else {
                    exact
                }
            }
        };
        one_fit(&applicable, argc)
    }

    /// D-102: the one extension method `key` of type `t` or a base of it that a caller in type
    /// `enc` sees. An instance method of the type or a base, an open base or two candidates give
    /// none.
    fn extension(&self, t: &str, key: &str, enc: &str, argc: Option<usize>) -> String {
        let cur = text(&self.ns, enc);
        let seen_from = |m: &str| {
            let ns = text(&self.ns, text(self.owner, m));
            ns.is_empty()
                || cur == ns
                || cur.strip_prefix(ns).is_some_and(|r| r.starts_with('.'))
                || self.uses(enc, ns)
        };
        let mut found: Vec<&String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::default();
        let mut q = vec![t.to_string()];
        while let Some(id) = q.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let at = format!("{id}\0{key}");
            if !list(&self.mkey, &at).is_empty() || seen.len() > CS_BASES {
                return String::new();
            }
            let Some(bs) = self.bases(&id, None) else {
                return String::new();
            };
            q.extend(bs);
            for (m, low, max) in self.ext.get(&at).into_iter().flatten() {
                // Upstream's `low <= argc <= arity - 1` (or `params`) filter.
                let fits = argc.is_none_or(|n| *low <= n && n <= *max);
                if fits && seen_from(m) && !found.contains(&m) {
                    found.push(m);
                }
            }
        }
        match found[..] {
            [m] => m.clone(),
            // #998: else the one `this T` or `this object` of the name.
            [] => {
                let any: Vec<&Ext> = (self.any_ext.get(key).into_iter().flatten())
                    .filter(|e| seen_from(&e.id))
                    .collect();
                one_fit(&any, argc)
            }
            _ => String::new(),
        }
    }

    /// Go `lookup`: upstream's search for `key` on type `t` and its bases: a branch stops where
    /// it is declared, one distinct hit wins, and an open base the walk reaches spoils it. A
    /// twinned type is its twin `d`, else the kept one.
    fn lookup(
        &self,
        t: &str,
        d: Twin,
        key: &str,
        table: &HashMap<String, Vec<String>>,
        argc: Option<usize>,
    ) -> String {
        let mut hits: Vec<String> = Vec::new();
        let mut seen: HashSet<(String, Twin)> = HashSet::default();
        let mut q: Vec<(String, Twin)> = vec![(t.to_string(), d)];
        while let Some((id, mut d)) = q.pop() {
            if seen.len() > CS_BASES {
                return String::new();
            }
            if d.is_none() {
                d = self.twin_of(&id, "");
            }
            if !seen.insert((id.clone(), d)) {
                continue;
            }
            let ids = list(table, &format!("{id}\0{key}"));
            if !ids.is_empty() && d.is_none_or(|i| contains(&self.twin_store[i].methods, key)) {
                // D-127: of several overloads, the ones the argument count fits.
                let fit = argc.and_then(|n| self.by_arity(ids, n));
                for h in fit.as_deref().unwrap_or(ids) {
                    if !contains(&hits, h) {
                        hits.push(h.clone());
                    }
                }
                continue;
            }
            let Some(bs) = self.bases(&id, d) else {
                return String::new();
            };
            for b in bs {
                q.push((b, None));
            }
        }
        if hits.len() != 1 {
            return String::new();
        }
        hits.swap_remove(0)
    }

    /// D-127: whether a call with `argc` arguments fits the signature of method `id`; a method
    /// with no recorded signature fits any.
    fn fits(&self, id: &str, argc: usize) -> bool {
        self.sig
            .get(id)
            .is_none_or(|&(low, max)| low <= argc && argc <= max)
    }

    /// D-392: the methods a bare call `name(..)` with `argc` arguments in the method `caller` of
    /// `file` can name, by C# simple name lookup: those that fit of the caller's type, else of its
    /// bases, else of each enclosing type and its bases. The first type (with its bases) that
    /// declares the name decides: `(ids, fit)`, where one id that fits is the target, and any
    /// other set is the only candidates (none when a delegate has the name; those that do not fit
    /// as the count may be misread, `[Optional]`). `None`: undecided, for no type declares it or
    /// one of them is not fully known. In a type with 64 or more types around it, or past 64 bases
    /// of one, it is undecided too: the ids grow with the depth, so a climb per call of a deeper
    /// (generated) nesting takes minutes.
    pub(crate) fn bare(
        &self,
        file: &str,
        caller: &str,
        name: &str,
        argc: usize,
        nothing: &mut bool,
    ) -> Option<(Vec<String>, bool)> {
        let (key, dir) = (cs_key(name), path::dir(file));
        let mut enc = self.enc(caller);
        if !self.members.contains(&key) || self.deep.contains(enc) {
            return None;
        }
        let mut around: HashSet<&str> = HashSet::default();
        while around.len() < 64
            && around.insert(enc)
            && (self.ns.contains_key(enc) || self.nested_ids.contains(enc))
        {
            let mut hits: Vec<String> = Vec::new();
            let mut unfit: Vec<String> = Vec::new();
            let mut declared = false;
            let mut seen: HashSet<String> = HashSet::default();
            let mut q = vec![enc.to_string()];
            while let Some(t) = q.pop() {
                if !seen.insert(t.clone()) {
                    continue;
                }
                if seen.len() > 64 {
                    return None;
                }
                let own = t == enc;
                let at = format!("{t}\0{key}");
                let twin = self.twins.contains_key(&t);
                let tw = self.twin_of(&t, caller);
                if twin && !own
                    || self.shared.contains(&t)
                    || self.upper.get(&t).copied().unwrap_or(false)
                {
                    return None;
                }
                let ids = keep(list(&self.mkey, &at), |id| {
                    self.hidden.get(id).copied().unwrap_or(0) <= u8::from(own)
                        // A twin of the file is known by its own methods.
                        && (text(self.id_file, id) != file
                            || tw.is_none_or(|i| contains(&self.twin_store[i].methods, &key)))
                });
                // #349: a half in another directory can be another assembly's.
                let near = keep(&ids, |id| {
                    let f = text(self.id_file, id);
                    !own || f.is_empty() || path::dir(f) == dir
                });
                let fit = keep(&near, |id| self.fits(id, argc));
                if !fit.is_empty() {
                    // A nested type's method has no signature, so a base's may be the one.
                    if self.unseen.contains(&t) && fit.iter().any(|id| !self.sig.contains_key(id)) {
                        return None;
                    }
                    hits.extend(
                        fit.into_iter()
                            .filter(|id| !contains(&hits, id))
                            .collect::<Vec<_>>(),
                    );
                    continue;
                }
                if twin || near.len() < ids.len() || self.unseen.contains(&t) {
                    return None;
                }
                unfit.extend(ids.iter().cloned());
                if ids.is_empty()
                    && let Some(delegate) = self.value(&t, &at, own, file)
                {
                    if !delegate {
                        return None;
                    }
                    declared = true;
                    continue;
                }
                if self.unsure.contains(&t) {
                    return None;
                }
                // Only an interface inherits the members of one.
                let bases = self.bases(&t, None)?;
                q.extend(keep(&bases, |b| {
                    self.interfaces.contains(&t) || !self.interfaces.contains(b)
                }));
            }
            if !hits.is_empty() {
                return Some((hits, true));
            }
            if declared || !unfit.is_empty() {
                return Some((unfit, false));
            }
            enc = text(self.owner, enc);
        }
        // Every type around the call was read; one past the bound was not.
        *nothing = around.len() < 64;
        None
    }

    /// #930: whether `id` is a method of a nested type of `file`.
    pub(crate) fn nested_here(&self, id: &str, file: &str) -> bool {
        self.nested_method.get(id) == Some(&file)
    }

    /// D-392: whether the method `id` only implements an interface member explicitly.
    pub(crate) fn explicit(&self, id: &str) -> bool {
        self.hidden.get(id) == Some(&2)
    }

    /// D-392: whether the event, field or property `at` (type id\0name) of type `t` is surely a
    /// delegate; `None` without one that `own` (its type is around the call) can see. The call is in
    /// `file`.
    fn value(&self, t: &str, at: &str, own: bool, file: &str) -> Option<bool> {
        match self.values.get(at).map(String::as_str) {
            Some("!") => return Some(true),
            Some("-") => return own.then_some(true),
            Some(typ) => return Some(own && self.is_delegate(typ, t, file)),
            None => {}
        }
        let vals = list(&self.fields, at);
        let typ = |v: &String| v.split_once('\0').map_or("", |x| x.1).to_string();
        // A base's can be private.
        (!vals.is_empty()).then(|| own && vals.iter().all(|v| self.is_delegate(&typ(v), t, file)))
    }

    /// D-392: whether `typ`, read in type `t` of `file`, is a delegate of the corpus or one of
    /// .NET's.
    fn is_delegate(&self, typ: &str, t: &str, file: &str) -> bool {
        let mut at = t;
        // 64, as in `bare`.
        for _ in 0..64 {
            if self.ns.contains_key(at) || at.is_empty() {
                break;
            }
            if let Some(id) = self.nested_id.get(&format!("{at}\0{typ}")) {
                return self.delegates.contains(id);
            }
            at = text(self.owner, at);
        }
        let id = self.resolve_type(typ, at, file);
        if !id.is_empty() {
            return self.delegates.contains(&id);
        }
        matches!(
            typ,
            "Action" | "Func" | "Predicate" | "Comparison" | "Converter" | "EventHandler"
        )
    }

    /// D-127: of the overloads among `ids`, the ones a call with `argc` arguments fits; `None`
    /// when there is nothing to pick from (fewer than two, none with a signature). Several that
    /// fit in one type are no pick: empty.
    pub(crate) fn by_arity<T: AsRef<str> + Clone>(&self, ids: &[T], argc: usize) -> Option<Vec<T>> {
        if ids.len() < 2 || !ids.iter().any(|id| self.sig.contains_key(id.as_ref())) {
            return None;
        }
        let kept = keep(ids, |id| self.fits(id, argc));
        let one_type = kept
            .windows(2)
            .all(|w| text(self.owner, w[0].as_ref()) == text(self.owner, w[1].as_ref()));
        Some(if one_type && kept.len() > 1 {
            Vec::new()
        } else {
            kept
        })
    }

    /// #442: whether `id` is one of several methods of one name in a type.
    pub(crate) fn overloaded(&self, id: &str) -> bool {
        // ponytail: a scan of the member table, only for a call that binds to its own caller.
        self.mkey
            .values()
            .any(|v| v.len() > 1 && v.iter().any(|x| x == id))
    }

    /// D-127: the one instance constructor of type `t` that `argc` arguments fit, or "".
    pub(crate) fn ctor(&self, t: &str, argc: usize) -> String {
        let mut fit = self
            .ctors
            .get(t)
            .into_iter()
            .flatten()
            .filter(|(_, low, max)| *low <= argc && argc <= *max);
        match (fit.next(), fit.next()) {
            (Some((id, ..)), None) => id.clone(),
            _ => String::new(),
        }
    }

    /// Go `twinOf`: the twin of type `t` that declares method `caller`, else the kept one, `None`
    /// for a type with no twins.
    fn twin_of(&self, t: &str, caller: &str) -> Twin {
        let mut kept: Twin = None;
        let mut own: Twin = None;
        let name = text(&self.mname, caller);
        for &i in self.twins.get(t).map_or(&[][..], Vec::as_slice) {
            let tw = &self.twin_store[i];
            if tw.kept {
                kept = Some(i);
            }
            if own.is_none() && contains(&tw.methods, name) {
                own = Some(i);
            }
        }
        if own.is_none() || kept.is_some_and(|k| contains(&self.twin_store[k].methods, name)) {
            return kept;
        }
        own
    }

    /// Go `bases`: the base ids of type `t`, as its twin `d` when it has twins; `None` (Go's
    /// `ok` false) when one is outside the corpus.
    fn bases(&self, t: &str, d: Twin) -> Option<Vec<String>> {
        let d = d.or_else(|| self.twin_of(t, ""));
        if self.upper.get(t).copied().unwrap_or(false) {
            return Some(Vec::new());
        }
        let supers = list(self.supers, t);
        let Some(d) = d else {
            return (!self.open_super.contains(t)).then(|| supers.to_vec());
        };
        let mut ids = Vec::new();
        for b in &self.twin_store[d].bases {
            let named = list(&self.by_name, b);
            if contains(named, t) {
                // A twin's base binds the kept twin.
                ids.push(t.to_string());
                continue;
            }
            let i = supers.iter().position(|s| contains(named, s))?;
            ids.push(supers[i].clone());
        }
        Some(ids)
    }

    /// Go `bindNew`: binds `new X()`, qualified by `prefix`, to the type X.
    fn bind_new(
        &self,
        m: &mut CsMemo,
        file: &str,
        name: &str,
        prefix: &str,
        enc: &str,
    ) -> (String, Confidence) {
        // #493: a nested type: by its owner path, or bare from where C# sees it unqualified (the
        // caller's type or a base of it; upstream also binds it from any other type).
        let nested = if prefix.is_empty() {
            let mut hits: Vec<&str> = std::iter::once(enc)
                .chain(list(self.supers, enc).iter().map(String::as_str))
                .filter_map(|t| self.nested_type(t, name, file))
                .collect();
            hits.dedup();
            match hits[..] {
                [one] => one.to_string(),
                _ => String::new(),
            }
        } else {
            let t = self.path(&format!("{prefix}.{name}"), enc, file).0;
            if self.nested_ids.contains(&t) {
                t
            } else {
                String::new()
            }
        };
        if !nested.is_empty() {
            return (nested, Confidence::EXTRACTED);
        }
        // A name nested in a type of the file binds nothing else (Go `csNested`).
        if prefix.is_empty() && contains(list(&self.nested_in, name), file) {
            return (String::new(), Confidence::EXTRACTED);
        }
        let global = prefix.strip_prefix("global::");
        let prefix = global.unwrap_or(prefix);
        let own = ids2(self.local, file, name);
        let mut types = keep(own, |id| self.ns.contains_key(id));
        // #1008: the namespace the name is written with, or the one around the caller, picks the
        // type, as upstream 0.9.138.
        if !prefix.is_empty() && !types.is_empty() {
            let t = match global {
                // In full: the nearest declaration of exactly that namespace.
                Some(_) => self
                    .type_in(prefix, name, file)
                    .unwrap_or_default()
                    .to_string(),
                None => self.path(&format!("{prefix}.{name}"), enc, file).0,
            };
            if self.ns.contains_key(&t) {
                return (t, Confidence::EXTRACTED);
            }
        } else if prefix.is_empty() {
            let mut ns = text(&self.ns, enc);
            loop {
                let at = keep(&types, |id| text(&self.ns, id) == ns);
                if !at.is_empty() {
                    types = at;
                    break;
                }
                if ns.is_empty() {
                    // Two that only a `using` can tell apart.
                    if types.len() > 1 {
                        types = keep(&types, |id| self.uses(enc, text(&self.ns, id)));
                        if types.len() > 1 {
                            types.clear();
                        }
                    }
                    break;
                }
                ns = ns.rfind('.').map_or("", |i| &ns[..i]);
            }
        }
        let lexical = self.own_method(enc, name, file);
        let shadow = !types.is_empty() && self.shadow.contains(types[0].as_str());
        // Methods or a stub defer upstream.
        if prefix.is_empty()
            && !types.is_empty()
            && text(self.owner, &own[own.len() - 1]).is_empty()
            && !lexical
            && !shadow
        {
            return (types[0].to_string(), Confidence::EXTRACTED);
        }
        let cands = list(&self.by_name, name);
        let in_ns = |id: &str| text(&self.ns, id) == prefix;
        let last = prefix.rfind('.').map_or(prefix, |i| &prefix[i + 1..]);
        if !prefix.is_empty()
            && list(&self.by_name, last)
                .iter()
                .any(|id| self.nested.contains(&format!("{id}\0{name}")))
        {
            // Nested: no node; namespace pass binds.
            return (unique(cands, in_ns), Confidence::EXTRACTED);
        }
        if !prefix.is_empty() && !types.is_empty() {
            // The file has the name, but not in the namespace written.
            return (unique(cands, in_ns), Confidence::EXTRACTED);
        }
        // Upstream's import evidence: a file alias.
        let evidence = |id: &str| {
            self.aliased
                .contains(&format!("{file}\0{}.{name}", text(&self.ns, id)))
        };
        let via = prefix.is_empty()
            && !lexical
            && (types.is_empty() || shadow)
            && self.stubs.contains(&[file.to_string(), name.to_string()]);
        let mut tgt = String::new();
        if via {
            // Stub of X: scope or evidence.
            tgt = self.resolve(name, enc, false, file);
            if !contains(cands, &tgt) {
                tgt = String::new();
            }
        }
        let scoped = !tgt.is_empty();
        if !scoped {
            let k = [file.to_string(), name.to_string(), prefix.to_string()];
            let p = match m.picks.get(&k) {
                Some(p) => p.clone(),
                None => {
                    let mut p = CsPick::default();
                    let ev = if self.alias_in.contains(file) {
                        keep(cands, evidence)
                    } else {
                        Vec::new()
                    };
                    let all = m
                        .cands
                        .entry(name.to_string())
                        .or_insert_with(|| self.cands_of(name));
                    if all.all.n == 1 {
                        p.tgt = all.all.id.clone();
                    } else if ev.len() == 1 {
                        p.tgt = ev[0].clone();
                    } else if prefix.is_empty() {
                        p.tgt = all.tie_break(file, self.test.get(file).copied().unwrap_or(false));
                    } else {
                        p.tgt = unique(cands, in_ns);
                        p.done = !p.tgt.is_empty();
                    }
                    m.picks.insert(k, p.clone());
                    p
                }
            };
            tgt = p.tgt;
            if p.done {
                return (tgt, Confidence::EXTRACTED);
            }
        }
        if tgt.starts_with('\0') {
            return (String::new(), Confidence::INFERRED);
        }
        let mut conf = Confidence::INFERRED;
        if !tgt.is_empty() && evidence(&tgt) {
            conf = Confidence::EXTRACTED;
        }
        if via && !scoped && conf != Confidence::EXTRACTED {
            // Unscoped stub. D-142: a references edge no longer stands for the call.
            return (String::new(), Confidence::INFERRED);
        }
        (tgt, conf)
    }

    /// Go `ownMethod`: whether the type `enc` or a base of it in `file` declares a method `name`,
    /// as upstream's lexical lookup finds first.
    fn own_method(&self, enc: &str, name: &str, file: &str) -> bool {
        let mut seen: HashSet<String> = HashSet::default();
        let mut q: Vec<String> = vec![enc.to_string()];
        let mut i = 0;
        while i < q.len() {
            let h = q[i].clone();
            i += 1;
            if seen.contains(&h) || text(self.id_file, &h) != file {
                continue;
            }
            seen.insert(h.clone());
            if !ids2(self.methods, &h, name).is_empty() {
                return true;
            }
            q.extend(list(self.supers, &h).iter().cloned());
        }
        false
    }

    /// Go `fileOf`: the file of a candidate, nested ones "\0file".
    fn file_of(&self, id: &str) -> String {
        match id.strip_prefix('\0') {
            Some(f) => f.to_string(),
            None => text(self.id_file, id).to_string(),
        }
    }

    /// Go `candsOf`.
    fn cands_of(&self, name: &str) -> CsCands {
        let mut c = CsCands::default();
        let mut ids: Vec<String> = list(&self.by_name, name).to_vec();
        // Nested types count, with no node.
        for f in list(&self.nested_in, name) {
            ids.push(format!("\0{f}"));
        }
        for id in &ids {
            c.all.add(id);
            let f = self.file_of(id);
            let g = if self.test.get(&f).copied().unwrap_or(false) {
                &mut c.tests
            } else {
                &mut c.rest
            };
            g.hit.add(id);
            g.file.entry(f.clone()).or_default().add(id);
            g.dir.entry(path::dir(&f)).or_default().add(id);
            let mut d = path::dir(&f);
            while d != "." && d != "/" {
                g.under.entry(d.clone()).or_default().add(id);
                d = path::dir(&d);
            }
        }
        c
    }
}

/// The one of `exts` that takes `argc` arguments, or "".
fn one_fit(exts: &[&Ext], argc: Option<usize>) -> String {
    let mut fit = exts
        .iter()
        .filter(|e| argc.is_none_or(|n| e.low <= n && n <= e.max));
    match (fit.next(), fit.next()) {
        (Some(e), None) => e.id.clone(),
        _ => String::new(),
    }
}

/// `s` up to the first `c`, all of `s` without one.
fn cut_at(s: &str, c: char) -> &str {
    s.split_once(c).map_or(s, |x| x.0)
}

/// Go `csTestDirs`.
fn cs_test_dir(s: &str) -> bool {
    matches!(s, "tests" | "test" | "spec" | "specs" | "__tests__")
}

/// Go `csTestName`.
static CS_TEST_NAME: LazyLock<Regexp> = LazyLock::new(|| {
    Regexp::must_compile(r"(?i)^test_|_test\..|\.test\..|\.spec\..|_spec\..|\.tests\.ps1$")
});

/// Go `csTestCase`.
static CS_TEST_CASE: LazyLock<Regexp> =
    LazyLock::new(|| Regexp::must_compile(r"Tests?\.java$|Tests\.cs$"));

/// Go `csTestPath`: upstream's `_is_test_path`.
fn cs_test_path(p: &str) -> bool {
    let segs: Vec<&str> = p.split('/').collect();
    if segs.iter().any(|s| cs_test_dir(&to_lower(s))) {
        return true;
    }
    let name = segs[segs.len() - 1];
    CS_TEST_NAME.match_string(name) || CS_TEST_CASE.match_string(name)
}

/// Go `csKey` (`csharp_resolve.go:279`): upstream's bare-name key, no non-word runes.
pub(crate) fn cs_key(s: &str) -> String {
    if s.bytes()
        .all(|c| c == b'_' || c.is_ascii_digit() || c.is_ascii_alphabetic())
    {
        return s.to_string();
    }
    gostd::strings::map(s, |r| {
        (r == '_' || is_letter(r) || is_number(r)).then_some(r)
    })
}

/// Go `csCands`: the candidates of one name, nested ones "\0file", split by upstream's test rule
/// and indexed by file, dir and ancestor dir. Go embeds a `csGroup` whose maps stay nil; only
/// its count is read, here `all`.
#[derive(Default)]
struct CsCands {
    all: CsHit,
    tests: CsGroup,
    rest: CsGroup,
}

/// Go `csGroup`: counts candidates, and keeps one, overall and per key.
#[derive(Default)]
struct CsGroup {
    hit: CsHit,
    file: HashMap<String, CsHit>,
    dir: HashMap<String, CsHit>,
    under: HashMap<String, CsHit>,
}

/// Go `csHit`.
#[derive(Clone, Default)]
struct CsHit {
    n: usize,
    id: String,
}

impl CsHit {
    fn add(&mut self, id: &str) {
        self.n += 1;
        if self.n == 1 {
            self.id = id.to_string();
        }
    }

    /// Go `only`: the one candidate counted, else "".
    fn only(&self) -> String {
        if self.n == 1 {
            return self.id.clone();
        }
        String::new()
    }
}

/// `m[k]` of a Go `map[string]csHit`: the zero hit when absent.
fn hit<'m>(m: &'m HashMap<String, CsHit>, k: &str) -> Option<&'m CsHit> {
    m.get(k).filter(|h| h.n > 0)
}

impl CsCands {
    /// Go `tieBreak`: upstream's pick among several candidates for a caller in `file`: test ones
    /// by the caller's kind, then the same file, the same dir, the longest shared dir.
    fn tie_break(&self, file: &str, test: bool) -> String {
        let mut g = &self.rest;
        if test && self.tests.hit.n > 0 {
            let id = self
                .tests
                .file
                .get(file)
                .map(CsHit::only)
                .unwrap_or_default();
            if !id.is_empty() {
                return id;
            }
            g = &self.tests;
        }
        if g.hit.n == 1 {
            return g.hit.id.clone();
        }
        if let Some(h) = hit(&g.file, file) {
            return h.only();
        }
        let dir = path::dir(file);
        if let Some(h) = hit(&g.dir, &dir) {
            return h.only();
        }
        let mut d = dir;
        while d != "." && d != "/" {
            if let Some(h) = hit(&g.under, &d) {
                return h.only();
            }
            d = path::dir(&d);
        }
        String::new()
    }
}
