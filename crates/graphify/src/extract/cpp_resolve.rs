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

use crate::fasthash::{HashMap, HashSet};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use gostd::path;

use super::cpp::{cpp_base_name, cpp_fold_spaces, cpp_split_qual, cpp_words};
use super::extract::Result;
use super::resolve::{MAX_TRIED, SYSTEM_DIRS, is_c_family};
use crate::model::{Edge, Loc, Node, Relation};

/// A parameter or local: its type (empty when unknown), where it is declared (0 for a
/// parameter) and the lines it is visible in.
struct Local<'a> {
    ty: Cow<'a, str>,
    decl: u32,
    from: u32,
    to: u32,
}

/// The `(scope, name as written, kind)` of a `using`.
type Using<'a> = (Cow<'a, str>, &'a str, &'a str);

/// The `using`s of a file, resolved once: each namespace one names, to the scopes that hold such a
/// `using` (as in [`CppTypes::usings`]) with the one name it brings in, `None` for all.
type UsingIn<'a> = HashMap<String, HashSet<(String, Option<&'a str>)>>;

/// The longest qualifier a reference copies or follows.
pub(crate) const CPP_QUALIFIER_MAX: usize = 256;

/// (the end of a qualified name, a file, or "" for any) -> the one value, `None` for two.
type OneOf<'a> = HashMap<(String, &'a str), Option<&'a str>>;

/// [`CppTypes::qual_index`].
#[derive(Default)]
pub(crate) struct QualIndex<'a> {
    types: OneOf<'a>,
    usings: OneOf<'a>,
    /// The end of a full path -> the one class or alias it names, `None` for two.
    owners: HashMap<String, Option<&'a str>>,
}

fn one<'a>(m: &mut OneOf<'a>, key: (String, &'a str), v: &'a str) {
    let old = m.entry(key).or_insert(Some(v));
    if *old != Some(v) {
        *old = None;
    }
}

/// The ends of the path `segs` that have a qualifier, the 16 shortest.
fn suffixes<'s>(segs: &'s [&str]) -> impl Iterator<Item = String> + 's {
    (2..=segs.len().min(17)).map(|n| segs[segs.len() - n..].join("::"))
}

/// The words of a type with each name without its qualifier: `Box<K>` and `Box<n::K>` are one type
/// when the corpus has one `K`.
fn bare_words(t: &str) -> String {
    let last = |w: &'_ str| w.rsplit("::").next().unwrap_or(w).to_string();
    cpp_words(t).map(last).collect::<Vec<_>>().join("\0")
}

/// The scopes of `q`: a `::` inside template arguments splits nothing.
fn scopes(q: &str) -> Vec<&str> {
    let (mut out, mut depth, mut from) = (Vec::new(), 0usize, 0);
    for (i, c) in q.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            ':' if depth == 0 && i >= from && q[i..].starts_with("::") => {
                out.push(&q[from..i]);
                from = i + 2;
            }
            _ => {}
        }
    }
    out.push(&q[from..]);
    out
}

#[derive(Default)]
pub(crate) struct CppTypes<'a> {
    /// D-1141: the qualified names of a type node.
    qualified: HashMap<&'a str, Vec<&'a str>>,
    /// D-1143: the bases of a class and the targets of a type alias, by full path.
    derives: HashMap<&'a str, Vec<&'a str>>,
    /// (class, field) to a type; "" once two types were declared. A smart pointer is `~T`.
    fields: HashMap<(&'a str, &'a str), Cow<'a, str>>,
    /// (function id, name) to its parameter or local; `None` when there are two or more.
    locals: HashMap<(&'a str, &'a str), Option<Local<'a>>>,
    /// D-171: alias (`using A = T;`, `typedef T A;`) to its target type; "" once two targets
    /// were declared or the target is not one type.
    alias: HashMap<&'a str, Cow<'a, str>>,
    /// Class name to the names of its base classes.
    bases: HashMap<&'a str, Vec<Cow<'a, str>>>,
    /// The names of all fields, of any class, and of all namespace-scope variables.
    field_names: HashSet<&'a str>,
    globals: HashSet<&'a str>,
    /// Function id to the class of the method.
    class_of: HashMap<&'a str, &'a str>,
    /// Class name to where it is defined.
    classes: HashMap<&'a str, HashSet<&'a str>>,
    /// #932: a class template and the `bare_words` of a specialization (`Box<int>`) to those that
    /// have them, and a class template to the partial ones with their parameters as `\x01`.
    specs: HashMap<(&'a str, String), HashSet<&'a str>>,
    partial: HashMap<&'a str, HashSet<&'a str>>,
    /// (function id, line, receiver) of the calls made with `.`.
    dots: HashSet<(&'a str, u32, &'a str)>,
    /// The calls made with `::` (`util::helper()`), as `dots`.
    scoped: HashSet<(&'a str, u32, &'a str)>,
    /// Calls in a local class's member function: `(caller, line, receiver)`, never typed.
    untyped: HashSet<(&'a str, u32, &'a str)>,
    /// Function id to the full path of the namespace it lies in (`proj::detail`; an anonymous
    /// namespace is `@anon:file`): its blocks, then the qualifier of an out-of-line definition.
    paths: HashMap<&'a str, Cow<'a, str>>,
    /// The full paths of the namespaces declared in the corpus, each prefix included, to the files
    /// that declare them.
    declared: HashMap<String, Files>,
    /// The full paths of the inline namespaces.
    inline: HashSet<Cow<'a, str>>,
    /// `name` to the files that declare a namespace with it among its path.
    ns_decl: HashMap<String, Files>,
    /// Names known to be namespaces: declared, named by a `using` or an alias.
    namespaces: HashSet<String>,
    /// A file to the `(scope, name as written, kind)` of each `using` in it: scope "" is the file
    /// level, a path is the block of that namespace, `f:id` the body of a function; kind `d` is
    /// `using namespace N;`, `f` is `using N::f;`.
    usings: HashMap<&'a str, Vec<Using<'a>>>,
    /// `usings`, resolved (see `resolve_usings`).
    using_in: HashMap<&'a str, UsingIn<'a>>,
    /// Alias to the target as written, of `namespace alias = a::b;`.
    aliases: HashMap<&'a str, &'a str>,
    /// `name` to the paths of the functions declared `static` at namespace scope, each with the
    /// files that declare it.
    statics: HashMap<&'a str, HashMap<Cow<'a, str>, Files>>,
    closure: Closure,
    /// `closure` with the includes from the root of the corpus, for `ns_callee`.
    root_closure: Closure,
    /// The files with an include of any form.
    includes: HashSet<&'a str>,
    /// The functions of a namespace by its path, without the anonymous ones in it, and their name.
    ns_fns: HashMap<(String, String), Vec<NsFn>>,
    /// `(class, member)` for each member node a class has: inline, declared or out of line.
    members: HashSet<(&'a str, &'a str)>,
    /// Out-of-line definitions that fold into their in-class declaration, as `(definition id,
    /// declaration id, definition file)`: see `prove_folds`.
    folds: Vec<(&'a str, &'a str, &'a str)>,
    /// D-150: the forward declaration id to the definition id of each class forward declaration the
    /// definition's file reaches through unconditional quoted includes: see `prove_forwards`.
    forwards: HashMap<&'a str, &'a str>,
    /// #493: each nested class's owner path (`Left::Builder`) to its node ids.
    nested: HashMap<String, Vec<&'a str>>,
    /// #493: `(class id, method name)` to the method nodes of a nested class.
    nested_methods: HashMap<(&'a str, &'a str), Vec<&'a str>>,
    /// D-254: a typedef name to the `(file, tag)` of each typedef of it, the tag "" when it is
    /// not a name for a tagged struct, union or enum.
    c_typedefs: HashMap<&'a str, Vec<(&'a str, &'a str)>>,
    /// D-254: `(file, tag)` of each body only an ERROR of the parse shows.
    broken_bodies: HashSet<(&'a str, &'a str)>,
}

/// D-254: what the C and C++ files include when an angle include and a path from the root count
/// too. Built only for a typedef `CppTypes::closure` does not settle.
pub(crate) struct CIncludes<'a> {
    /// A file to the files its includes may name, and whether the include can name no other.
    direct: HashMap<&'a str, Vec<(&'a str, bool)>>,
    memo: HashMap<String, Reach<'a>>,
    /// The entries of `memo`.
    held: usize,
}

/// The files a file may reach, and whether it does so through sure includes alone.
type Reach<'a> = Arc<HashMap<&'a str, bool>>;

/// Headers of ISO C, POSIX, the usual C libraries and the Windows SDK: `<x.h>` is theirs, not a
/// corpus file of that name.
const LIBC_HEADERS: &str = " aio.h alloca.h assert.h byteswap.h complex.h conio.h cpio.h ctype.h \
    devctl.h direct.h dirent.h dlfcn.h elf.h endian.h err.h errno.h error.h execinfo.h fcntl.h \
    features.h fenv.h float.h fmtmsg.h fnmatch.h fts.h ftw.h getopt.h glob.h grp.h iconv.h \
    ifaddrs.h intrin.h inttypes.h io.h iso646.h langinfo.h libgen.h libintl.h limits.h link.h \
    locale.h malloc.h math.h memory.h monetary.h mqueue.h ndbm.h netdb.h nl_types.h paths.h \
    poll.h process.h pthread.h pwd.h regex.h resolv.h sched.h search.h semaphore.h setjmp.h \
    share.h signal.h spawn.h stdalign.h stdarg.h stdatomic.h stdbit.h stdbool.h stdckdint.h \
    stddef.h stdint.h stdio.h stdlib.h stdnoreturn.h string.h strings.h stropts.h syscall.h \
    sysexits.h syslog.h tar.h termio.h termios.h tgmath.h threads.h time.h trace.h uchar.h \
    ucontext.h ulimit.h unistd.h utime.h utmp.h utmpx.h values.h varargs.h wchar.h wctype.h \
    windows.h winsock.h winsock2.h wordexp.h ws2tcpip.h ";

impl<'a> CIncludes<'a> {
    pub(crate) fn new(results: &'a [Cow<'_, Result>]) -> CIncludes<'a> {
        let base = |f: &'a str| f.rsplit('/').next().unwrap_or(f);
        let mut named: HashMap<&str, Vec<&str>> = HashMap::default();
        for r in results {
            named.entry(base(&r.file)).or_default().push(&r.file);
        }
        let mut direct: HashMap<&str, Vec<(&str, bool)>> = HashMap::default();
        for r in results.iter().filter(|r| is_c_family(&r.file)) {
            let dir = path::dir(&r.file);
            for i in &r.imps {
                let of_name = named.get(base(&i.spec)).map_or(&[][..], Vec::as_slice);
                let out = direct.entry(&r.file).or_default();
                if i.rel {
                    let beside = path::join(&[&dir, &i.spec]);
                    if let Some(f) = of_name.iter().find(|f| **f == beside) {
                        out.push((f, true));
                        continue;
                    }
                }
                let spec = if i.rel {
                    i.spec.trim_start_matches("../")
                } else {
                    &i.spec
                };
                // A path that climbs is no path from the root.
                let hits = of_name.iter().filter(|f| {
                    f.strip_suffix(spec)
                        .is_some_and(|d| d.ends_with('/') || (d.is_empty() && spec == i.spec))
                });
                let hits: Vec<&str> = hits.copied().collect();
                let sure = hits.len() == 1
                    && (i.rel
                        || !(SYSTEM_DIRS.iter().any(|d| spec.starts_with(d))
                            || LIBC_HEADERS.split(' ').any(|h| h == spec)));
                out.extend(hits.into_iter().map(|f| (f, sure)));
            }
        }
        CIncludes {
            direct,
            memo: HashMap::default(),
            held: 0,
        }
    }

    fn from(&mut self, file: &str) -> Reach<'a> {
        if let Some(r) = self.memo.get(file) {
            return r.clone();
        }
        let mut out: HashMap<&'a str, bool> = HashMap::default();
        for sure in [true, false] {
            let mut todo: Vec<&str> = vec![file];
            todo.extend(out.keys());
            while let Some(f) = todo.pop() {
                for &(to, s) in self.direct.get(f).into_iter().flatten() {
                    if (s || !sure) && !out.contains_key(to) {
                        out.insert(to, sure);
                        todo.push(to);
                    }
                }
            }
        }
        // ponytail: the memo is dropped whole when full; an LRU if a huge tree gets slow.
        if self.held > 4_000_000 {
            self.memo.clear();
            self.held = 0;
        }
        self.held += out.len();
        let out = Arc::new(out);
        self.memo.insert(file.to_string(), out.clone());
        out
    }

    /// Whether `from` may reach `to`, and if so whether it surely does.
    pub(crate) fn reaches(&mut self, from: &str, to: &str) -> Option<bool> {
        if from == to {
            return Some(true);
        }
        self.from(from).get(to).copied()
    }
}

/// `(file, id, class path, name, sig)` of a method declaration (a `Y` fact), or of a class (see
/// `new`).
type Fact<'a> = (&'a str, &'a str, &'a str, &'a str, &'a str);

/// An out-of-line definition of a member of a class another file declares (a `Y` fact).
struct MemberDef<'a> {
    file: &'a str,
    id: &'a str,
    /// The namespace blocks it is written in, and its qualifier.
    ns: &'a str,
    qual: &'a str,
    name: &'a str,
    sig: &'a str,
}

/// What a C++ definition is for a bare call.
#[derive(PartialEq, Eq)]
pub(crate) enum FnKind {
    Free,
    Method,
    Unsettled,
}

/// Whether a part of a signature is a macro name (`CV_WRAP`, `CV_EXPORTS`).
fn has_macro_type(sig: &str) -> bool {
    sig.split('\u{1f}').any(|p| {
        p.contains('_')
            && p.bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
    })
}

/// An anonymous namespace (`@anon`) in a path is that of `file`.
fn anon<'a>(path: &'a str, file: &str) -> Cow<'a, str> {
    if !path.contains("@anon") {
        return path.into();
    }
    path.replace("@anon", &format!("@anon:{file}")).into()
}

/// A function of a namespace.
struct NsFn {
    id: String,
    file: String,
    /// Only its own file sees it (`static`, an anonymous namespace).
    own: bool,
}

/// The function of a `using` scope `f:id`, which is not a path in a namespace `f` (`f::app`).
fn fn_scope(scope: &str) -> Option<&str> {
    scope.strip_prefix("f:").filter(|id| !id.starts_with(':'))
}

/// The names of the namespace path `path`, without the anonymous namespace of `file`.
fn ns_comps(path: &str, file: &str) -> Vec<String> {
    let own_anon = format!("@anon:{file}");
    path.split("::")
        .filter(|c| !c.is_empty() && *c != own_anon)
        .map(str::to_string)
        .collect()
}

/// The scopes whose `using`s the function `caller` of the namespace `pk` sees.
fn using_scopes(caller: &str, pk: &[String]) -> Vec<String> {
    let blocks = (0..=pk.len()).map(|k| pk[..k].join("::"));
    blocks.chain([format!("f:{caller}")]).collect()
}

/// A file to itself and the files its `#include "..."` lines name, however far.
#[derive(Default)]
struct Closure {
    number: HashMap<String, u32>,
    /// The numbers of the files each file names itself, by its number.
    direct: Vec<Vec<u32>>,
    /// The sorted numbers of the files each file reaches: made when asked, as a corpus of many
    /// headers has long ones and few are.
    reach: Vec<OnceLock<Vec<u32>>>,
}

/// Files by their number in a [`Closure`].
type Files = HashSet<u32>;

impl Closure {
    fn reach(&self, from: u32) -> &[u32] {
        self.reach[from as usize].get_or_init(|| {
            let mut seen = vec![false; self.direct.len()];
            seen[from as usize] = true;
            let mut all = vec![from];
            let mut i = 0;
            while i < all.len() {
                for &n in &self.direct[all[i] as usize] {
                    if !std::mem::replace(&mut seen[n as usize], true) {
                        all.push(n);
                    }
                }
                i += 1;
            }
            all.sort();
            all.shrink_to_fit();
            all
        })
    }

    /// Whether `from` is one of `to` or includes one.
    fn has_any(&self, from: &str, to: &Files) -> bool {
        let Some(reach) = self.number.get(from).map(|&n| self.reach(n)) else {
            return false;
        };
        if to.len() < reach.len() {
            to.iter().any(|n| reach.binary_search(n).is_ok())
        } else {
            reach.iter().any(|n| to.contains(n))
        }
    }

    /// Whether `from` is `to` or includes it.
    fn has(&self, from: &str, to: &str) -> bool {
        let (Some(&from), Some(to)) = (self.number.get(from), self.number.get(to)) else {
            return false;
        };
        self.reach(from).binary_search(to).is_ok()
    }

    /// Whether `a` and `b` both are or include one file of `files`.
    fn share(&self, a: &str, b: &str, files: &Files) -> bool {
        let (Some(&a), Some(&b)) = (self.number.get(a), self.number.get(b)) else {
            return false;
        };
        let (a, b) = (self.reach(a), self.reach(b));
        let (few, many) = if a.len() < b.len() { (a, b) } else { (b, a) };
        few.iter()
            .any(|n| files.contains(n) && many.binary_search(n).is_ok())
    }
}

/// An include in `skip` (`(file, spec)`) is not followed. With `root`, one that names a file from
/// the root of the corpus (`"table/block.h"`) is.
// ponytail: only the folds and `ns_callee` pass `root`: for `visible` and `fn_kind` it could move a call edge.
fn include_closure(
    results: &[Cow<'_, Result>],
    skip: &HashSet<(&str, &str)>,
    root: bool,
) -> Closure {
    let base = |f: &str| f.rsplit('/').next().unwrap_or_default().to_string();
    let mut number: HashMap<String, u32> = HashMap::default();
    let mut named: HashMap<String, Vec<(&str, u32)>> = HashMap::default();
    for (i, r) in (0..).zip(results) {
        number.insert(r.file.clone(), i);
        named.entry(base(&r.file)).or_default().push((&r.file, i));
    }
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
    let mut direct: Vec<Vec<u32>> = vec![Vec::new(); results.len()];
    for r in results {
        let dir = r.file.rsplit_once('/').map_or("", |(d, _)| d);
        let out = &mut direct[number[&r.file] as usize];
        for i in r
            .imps
            .iter()
            .filter(|i| i.rel && !skip.contains(&(r.file.as_str(), i.spec.as_str())))
        {
            if let Some(&n) = number.get(&norm(dir, &i.spec)) {
                out.push(n);
                continue;
            }
            let tail = format!("/{}", i.spec.trim_start_matches("../"));
            let of_name = named.get(&base(&i.spec)).into_iter().flatten();
            out.extend(
                of_name
                    .filter(|(f, _)| f.ends_with(&tail) || (root && *f == i.spec))
                    .map(|&(_, n)| n),
            );
        }
    }
    Closure {
        number,
        reach: direct.iter().map(|_| OnceLock::new()).collect(),
        direct,
    }
}

/// D-150 (upstream dd8a314, #5117): a forward declaration `class N;` of a namespace path folds
/// into the one definition of that path and name when the definition's file includes the
/// forward's file (quoted includes, none under a preprocessor conditional). No node folds when
/// the definition is not alone in the corpus: the declaration then stays a node of its own.
fn prove_forwards<'a>(
    closure: &Closure,
    fwds: &[Fact<'a>],
    heads: &[Fact<'a>],
) -> HashMap<&'a str, &'a str> {
    // A class id ignores the namespace: an id seen under two paths is not one class.
    let mut paths: HashMap<&str, &str> = HashMap::default();
    let mut mixed: HashSet<&str> = HashSet::default();
    for &(_, id, path, ..) in fwds.iter().chain(heads) {
        if *paths.entry(id).or_insert(path) != path {
            mixed.insert(id);
        }
    }
    let mut defs: HashMap<(&str, &str), Vec<(&str, &str)>> = HashMap::default();
    for &(file, id, path, name, _) in heads {
        defs.entry((path, name)).or_default().push((file, id));
    }
    let mut out = HashMap::default();
    for &(file, id, path, name, _) in fwds {
        let Some(&[(dfile, did)]) = defs.get(&(path, name)).map(Vec::as_slice) else {
            continue;
        };
        if mixed.contains(id) || mixed.contains(did) {
            continue;
        }
        if dfile != file && (closure.has(dfile, file) || closure.has(file, dfile)) {
            out.insert(id, did);
        }
    }
    out
}

/// The line number part of a `Loc`, as `cpp.rs` writes it.
fn line_of(loc: Loc) -> u32 {
    loc.0 & ((1 << 29) - 1)
}

impl<'a> CppTypes<'a> {
    pub(crate) fn new(results: &'a [Cow<'_, Result>]) -> CppTypes<'a> {
        let mut x = CppTypes::default();
        let (mut decls, mut defs): (Vec<Fact>, Vec<MemberDef>) = (Vec::new(), Vec::new());
        // D-260: `(file, full path)` of each class definition (`K`).
        let mut bodies: Vec<(&str, &str)> = Vec::new();
        // D-150: `(file, ns path, name, id)` of a plain class forward declaration (`W`) and of
        // a class definition (`H`), and the `(file, spec)` includes under a conditional (`Z`).
        let (mut fwds, mut heads): (Vec<Fact>, Vec<Fact>) = (Vec::new(), Vec::new());
        let mut cond: HashSet<(&str, &str)> = HashSet::default();
        x.closure = include_closure(results, &HashSet::default(), false);
        for e in results.iter().flat_map(|r| &r.cpp_types) {
            if let Some((class, at)) = e.strip_prefix("C\t").and_then(|c| c.split_once('\t')) {
                x.classes.entry(class).or_default().insert(at);
                if class.contains('<') {
                    let of = (cpp_base_name(class), bare_words(class));
                    x.specs.entry(of).or_default().insert(class);
                }
            } else if let Some(glob) = e.strip_prefix("E\t") {
                let of = x.partial.entry(cpp_base_name(glob));
                of.or_default().insert(glob);
            }
        }
        let mut p: Vec<&str> = Vec::new();
        // `n` is the file's number in `closure`.
        for (file, n, e) in results.iter().flat_map(|r| {
            let (file, n) = (r.file.as_str(), x.closure.number[r.file.as_str()]);
            r.cpp_types.iter().map(move |e| (file, n, e))
        }) {
            p.clear();
            p.extend(e.split('\t'));
            match p[..] {
                ["F", class, name, typ] => {
                    let typ = x.spec(typ);
                    let k = (class, name);
                    let t = match x.fields.get(&k) {
                        Some(old) if *old != typ => "".into(),
                        _ => typ,
                    };
                    x.field_names.insert(name);
                    x.fields.insert(k, t);
                }
                ["V", id, name, ty, decl, from, to] => {
                    let (Ok(decl), Ok(from), Ok(to)) = (decl.parse(), from.parse(), to.parse())
                    else {
                        continue;
                    };
                    let ty = x.spec(ty);
                    x.locals
                        .entry((id, name))
                        .and_modify(|l| *l = None)
                        .or_insert(Some(Local { ty, decl, from, to }));
                }
                ["N", name, target] => {
                    let target = x.spec(target);
                    let t = match x.alias.get(name) {
                        Some(old) if *old != target => "".into(),
                        _ => target,
                    };
                    x.alias.insert(name, t);
                }
                ["K", name, tag] => {
                    x.c_typedefs.entry(name).or_default().push((file, tag));
                }
                ["QB", path, target] => {
                    x.derives.entry(path).or_default().push(target);
                }
                ["QN", id, path] => {
                    x.qualified.entry(id).or_default().push(path);
                }
                ["J", tag] => {
                    x.broken_bodies.insert((file, tag));
                }
                ["B", class, base] => {
                    let base = x.spec(base);
                    let of = x.bases.entry(class).or_default();
                    // D-1390: a class with more has unknown members, as below a base that is not
                    // in the corpus.
                    if of.len() <= MAX_TRIED {
                        of.push(if of.len() < MAX_TRIED {
                            base
                        } else {
                            "".into()
                        });
                    }
                }
                ["G", name] => {
                    x.globals.insert(name);
                }
                ["M", id, class] => {
                    let c = match x.class_of.get(id) {
                        Some(&old) if old != class => "",
                        _ => class,
                    };
                    x.class_of.insert(id, c);
                }
                ["D", id, line, recv] => {
                    if let Ok(line) = line.parse() {
                        x.dots.insert((id, line, recv));
                    }
                }
                ["Q", id, line, recv] => {
                    if let Ok(line) = line.parse() {
                        x.scoped.insert((id, line, recv));
                    }
                }
                ["P", id, path] => {
                    x.paths.insert(id, anon(path, file));
                }
                ["S", path] => {
                    let full = anon(path, file);
                    let mut pre = String::new();
                    for part in full.split("::") {
                        if !pre.is_empty() {
                            pre.push_str("::");
                        }
                        pre.push_str(part);
                        x.declared.entry(pre.clone()).or_default().insert(n);
                        x.namespaces.insert(part.to_string());
                        x.ns_decl.entry(part.to_string()).or_default().insert(n);
                    }
                }
                ["T", path, name] => {
                    let of = x.statics.entry(name).or_default();
                    of.entry(anon(path, file)).or_default().insert(n);
                }
                ["I", path] => {
                    x.inline.insert(anon(path, file));
                }
                ["U", name, scope, kind] => {
                    for seg in name.split("::").filter(|s| !s.is_empty()) {
                        x.namespaces.insert(seg.to_string());
                    }
                    let scope = if fn_scope(scope).is_some() {
                        scope.into()
                    } else {
                        anon(scope, file)
                    };
                    x.usings.entry(file).or_default().push((scope, name, kind));
                }
                ["A", alias, target] => {
                    x.namespaces.insert(alias.to_string());
                    x.aliases.entry(alias).or_insert(target);
                }
                ["Y", "d", id, class, name, sig] => decls.push((file, id, class, name, sig)),
                ["Y", "f", id, ns, qual, name, sig] => defs.push(MemberDef {
                    file,
                    id,
                    ns,
                    qual,
                    name,
                    sig,
                }),
                ["K", path] => bodies.push((file, path)),
                ["W", path, name, id] => fwds.push((file, id, path, name, "")),
                ["H", path, name, id] => heads.push((file, id, path, name, "")),
                ["Z", spec] => {
                    cond.insert((file, spec));
                }
                ["X", id, line, recv] => {
                    if let Ok(line) = line.parse() {
                        x.untyped.insert((id, line, recv));
                    }
                }
                _ => {}
            }
        }
        // #932: a member written `Box<int>::f` is of the primary when no `Box<int>` is defined.
        for c in x.class_of.values_mut() {
            if c.contains('<') && !x.classes.contains_key(*c) {
                *c = cpp_base_name(c);
            }
        }
        for d in &mut defs {
            if d.qual.contains('<') && !x.classes.contains_key(cpp_split_qual(d.qual).1) {
                d.qual = cpp_base_name(d.qual);
            }
        }
        if !x.class_of.is_empty() {
            for n in results.iter().flat_map(|r| &r.nodes) {
                if let Some(&c) = x.class_of.get(n.id.as_str())
                    && let Some(m) = n
                        .label
                        .strip_prefix(c)
                        .and_then(|l| l.strip_prefix('.'))
                        .and_then(|l| l.strip_suffix("()"))
                    && !c.is_empty()
                {
                    x.members.insert((c, m));
                }
            }
        }
        x.resolve_usings();
        x.nested_types(results);
        if !defs.is_empty() || !x.scoped.is_empty() {
            x.root_closure = include_closure(results, &HashSet::default(), true);
            x.folds = x.prove_folds(&decls, &defs, &bodies, &x.root_closure);
        }
        if !x.scoped.is_empty() {
            let has = results.iter().filter(|r| !r.imps.is_empty());
            x.includes = has.map(|r| r.file.as_str()).collect();
        }
        if !fwds.is_empty() {
            x.forwards = prove_forwards(&include_closure(results, &cond, false), &fwds, &heads);
        }
        x
    }

    /// #493: the owner paths of the nested classes (a class a class contains) and their methods.
    fn nested_types(&mut self, results: &'a [Cow<'_, Result>]) {
        let mut parent: HashMap<&str, &str> = HashMap::default();
        let mut label: HashMap<&str, &str> = HashMap::default();
        let mut methods: Vec<(&str, &str)> = Vec::new();
        for r in results.iter().filter(|r| !r.cpp_types.is_empty()) {
            let file_node = r.nodes.first().map_or("", |n| n.id.as_str());
            for n in &r.nodes {
                label.insert(&n.id, &n.label);
            }
            for e in &r.edges {
                if e.relation == Relation::CONTAINS && e.source != file_node {
                    parent.insert(&e.target, &e.source);
                } else if e.relation == Relation::METHOD {
                    methods.push((&e.source, &e.target));
                }
            }
        }
        for (class, m) in methods {
            if !parent.contains_key(class) {
                continue;
            }
            let lab = label.get(class).copied().unwrap_or("");
            let Some(name) = label
                .get(m)
                .and_then(|l| l.strip_prefix(lab))
                .and_then(|l| l.strip_prefix('.'))
                .and_then(|l| l.strip_suffix("()"))
            else {
                continue;
            };
            self.nested_methods
                .entry((class, name))
                .or_default()
                .push(m);
            let mut path = vec![lab];
            let mut cur = class;
            while let Some(p) = parent.get(cur).filter(|_| path.len() < 64) {
                path.push(label.get(p).copied().unwrap_or(""));
                cur = p;
            }
            path.reverse();
            let ids = self.nested.entry(path.join("::")).or_default();
            if !ids.contains(&class) {
                ids.push(class);
            }
        }
    }

    /// #493: the one method `name` of the nested class a qualified receiver type names
    /// (`Left::Builder`, or `ns::Left::Builder` with a namespace no node stands for).
    pub(crate) fn nested_method<'s>(&'s self, ty: &str, name: &'s str) -> Option<&'s str> {
        // `ty` and what follows each `::` of it.
        let tails = std::iter::once(ty).chain(ty.match_indices("::").map(|(i, _)| &ty[i + 2..]));
        let mut classes = tails.filter_map(|p| self.nested.get(p)).flatten();
        let class = classes.next()?;
        if classes.next().is_some() {
            return None;
        }
        match &self.nested_methods.get(&(*class, name))?[..] {
            [one] => Some(one),
            _ => None,
        }
    }

    /// #932: the type `ty` with its template arguments when they name a specialization of the corpus,
    /// else without them. "" when that is not certain: two spellings of an argument that can be two
    /// types, or a partial specialization that can take the arguments.
    pub(crate) fn spec<'t>(&self, ty: &'t str) -> Cow<'t, str> {
        if !ty.ends_with('>') {
            return ty.into();
        }
        let (smart, rest) = match ty.strip_prefix('~') {
            Some(rest) => ("~", rest),
            None => ("", ty),
        };
        let (qual, name) = cpp_split_qual(rest);
        let name = cpp_fold_spaces(name);
        let base = cpp_base_name(&name);
        if self.classes.contains_key(&*name) {
            return format!("{smart}{qual}{name}").into();
        }
        let near = self.specs.get(&(base, bare_words(&name)));
        let near: Vec<&str> = near.into_iter().flatten().copied().collect();
        let last = |w: &str| w.rsplit("::").next().unwrap_or(w).to_string();
        if let [one] = near[..]
            && cpp_words(one).zip(cpp_words(&name)).all(|(a, b)| {
                let tail = |a: &str, b: &str| a.strip_suffix(b).is_some_and(|q| q.ends_with("::"));
                a == b
                    || (tail(a, b) || tail(b, a))
                        && self.classes.get(&*last(a)).is_none_or(|d| d.len() < 2)
            })
        {
            return format!("{smart}{qual}{one}").into();
        }
        let takes = |glob: &&str| {
            let mut parts = glob.split('\x01');
            let mut rest = name.strip_prefix(parts.next().unwrap_or_default());
            let end = parts.next_back().unwrap_or_default();
            if !name.ends_with(end) {
                return false;
            }
            for p in parts {
                rest = rest.and_then(|r| r.split_once(p)).map(|r| r.1);
            }
            rest.is_some_and(|r| r.ends_with(end))
        };
        if !near.is_empty() || self.partial.get(base).is_some_and(|p| p.iter().any(takes)) {
            return "".into();
        }
        format!("{smart}{qual}{base}").into()
    }

    /// The specialization of the corpus, defined once, that a base written `base` names.
    pub(crate) fn base_spec(&self, base: &str) -> Option<String> {
        let spec = self.spec(base);
        let spec = cpp_split_qual(&spec).1;
        (spec.contains('<') && self.classes.get(spec).is_some_and(|d| d.len() == 1))
            .then(|| spec.to_string())
    }

    /// #493: a qualified type is its last segment, unless two classes share that name.
    fn unqualified<'t>(&self, t: &'t str) -> &'t str {
        match Some(cpp_split_qual(t)).filter(|(q, _)| !q.is_empty()) {
            Some((_, last)) if !self.classes.get(last).is_some_and(|d| d.len() > 1) => last,
            _ => t,
        }
    }

    /// The full path `path` of a class in `file`, without the inline namespaces it names.
    fn class_path(&self, path: &str, file: &str) -> String {
        let full = anon(path, file);
        let (mut pre, mut out) = (String::new(), Vec::new());
        for seg in full.split("::") {
            if !pre.is_empty() {
                pre.push_str("::");
            }
            pre.push_str(seg);
            if !self.inline.contains(pre.as_str()) {
                out.push(seg);
            }
        }
        out.join("::")
    }

    /// B12, D-260: the out-of-line definitions that are the definitions of the declarations of
    /// one member. A definition names its class by the namespace blocks around it and its
    /// qualifier, or at file level by a `using namespace` of its file. The member folds when the
    /// corpus defines that class once, its declarations lie in one file and its definitions in
    /// another, which includes that header or is included by it, and the two sides have the same
    /// signatures
    /// (return type, parameter types, cv/ref, `noexcept`): each overload declared without a body
    /// is defined once, and no other (#840).
    fn prove_folds(
        &self,
        decls: &[Fact<'a>],
        defs: &[MemberDef<'a>],
        bodies: &[(&'a str, &'a str)],
        closure: &Closure,
    ) -> Vec<(&'a str, &'a str, &'a str)> {
        // (class path, member) to the `(file, id, sig)` of its declarations or definitions.
        type Members<'a> = BTreeMap<(String, &'a str), Vec<(&'a str, &'a str, &'a str)>>;
        let mut classes: HashMap<String, usize> = HashMap::default();
        for (file, path) in bodies {
            *classes.entry(self.class_path(path, file)).or_default() += 1;
        }
        let mut declared: Members = BTreeMap::new();
        for &(file, id, path, name, sig) in decls {
            declared
                .entry((self.class_path(path, file), name))
                .or_default()
                .push((file, id, sig));
        }
        // File to the namespaces its file-level `using namespace` lines name.
        let mut using: HashMap<&str, Vec<&str>> = HashMap::default();
        for (&file, usings) in &self.usings {
            for &(ref scope, ns, kind) in usings {
                if scope.is_empty() && kind == "d" {
                    using.entry(file).or_default().push(ns);
                }
            }
        }
        let defines: HashSet<(&str, String)> = bodies
            .iter()
            .map(|&(file, path)| (file, self.class_path(path, file)))
            .collect();
        let mut defined: Members = BTreeMap::new();
        for d in defs {
            let mut paths = vec![d.qual.to_string()];
            if d.ns.is_empty() {
                let using = using.get(d.file).into_iter().flatten();
                paths.extend(using.map(|ns| format!("{ns}::{}", d.qual)));
            } else {
                paths[0] = format!("{}::{}", d.ns, d.qual);
            }
            for p in &mut paths {
                *p = self.class_path(p, d.file);
            }
            let own = paths[0].clone();
            paths.sort();
            paths.dedup();
            paths.retain(|p| classes.contains_key(p));
            let path = match &paths[..] {
                [one] => one.clone(),
                _ => own,
            };
            // A body in the file that defines the class is that file's own node.
            if defines.contains(&(d.file, path.clone())) {
                continue;
            }
            defined
                .entry((path, d.name))
                .or_default()
                .push((d.file, d.id, d.sig));
        }
        // An id ignores the namespace: one that two members share stands for neither.
        let mut uses: HashMap<&str, usize> = HashMap::default();
        for group in declared.values().chain(defined.values()) {
            let ids: HashSet<&str> = group.iter().map(|m| m.1).collect();
            for id in ids {
                *uses.entry(id).or_default() += 1;
            }
        }
        let mut out = Vec::new();
        for (key, group) in &defined {
            let Some(decl) = declared.get(key) else {
                continue;
            };
            let (dfile, did, _) = decl[0];
            let (file, id, _) = group[0];
            if did.is_empty()
                || uses[did] != 1
                || uses[id] != 1
                || classes.get(&key.0) != Some(&1)
                || decl.iter().any(|m| m.0 != dfile || m.1 != did)
                // One definition file: the node records one (`definition_file`).
                || group.iter().any(|m| m.0 != file || m.1 != id)
                || file == dfile
                // It sees the header, or the header sees it (`x.inl.hpp`).
                || !(closure.has(file, dfile) || closure.has(dfile, file))
            {
                continue;
            }
            // An export macro before a member (`CV_WRAP String name();`) is read as its return
            // type, and the written one is lost. C++ does not overload on the return type, so
            // the group is then compared from the parameter list on.
            let macro_type = decl.iter().chain(group).any(|m| has_macro_type(m.2));
            // The signatures, all known and all different.
            let sigs = |g: &[(&str, &str, &str)]| {
                let part = |s: &str| match s.find("\u{1f}(").filter(|_| macro_type) {
                    Some(i) => s[i..].to_string(),
                    None => s.to_string(),
                };
                let mut sigs: Vec<String> = g.iter().map(|m| part(m.2)).collect();
                sigs.sort();
                sigs.dedup();
                (sigs.len() == g.len() && g.iter().all(|m| !m.2.is_empty())).then_some(sigs)
            };
            if sigs(group).is_some_and(|s| Some(s) == sigs(decl)) {
                out.push((id, did, file));
            }
        }
        out
    }

    /// B12: each folded definition becomes its declaration. The definition's node goes, and its
    /// `method` edge, which the declaration has; its other edges (its file's `contains`, its
    /// calls, its signature, the calls to it) move to the declaration's node, which records where
    /// the definition is.
    pub(crate) fn fold_members(&self, nodes: &mut [Vec<Node>], edges: &mut [Vec<Edge>]) {
        if self.folds.is_empty() {
            return;
        }
        // Definition id to (declaration id, definition file).
        let to: HashMap<&str, (&str, &str)> =
            self.folds.iter().map(|&(d, x, f)| (d, (x, f))).collect();
        let mut at: HashMap<&str, (&str, String)> = HashMap::default();
        for part in nodes.iter_mut() {
            part.retain(|n| {
                let Some(&(x, file)) = to.get(n.id.as_str()) else {
                    return true;
                };
                // Of several definition files the node records the first.
                at.entry(x).or_insert((file, n.source_location.to_string()));
                false
            });
        }
        for n in nodes.iter_mut().flatten() {
            if let Some((file, loc)) = at.get(n.id.as_str()) {
                n.attributes.insert("definition_file", *file);
                n.attributes.insert("definition_location", loc);
            }
        }
        for part in edges.iter_mut() {
            part.retain(|e| {
                !(e.relation == Relation::METHOD && to.contains_key(e.target.as_str()))
            });
            for e in part.iter_mut() {
                if let Some(&(x, _)) = to.get(e.source.as_str()) {
                    e.source = x.into();
                }
                if let Some(&(x, _)) = to.get(e.target.as_str()) {
                    e.target = x.into();
                }
            }
        }
    }

    /// D-150: each proven forward declaration becomes its definition. The forward's node and
    /// its `contains` edge go; the edges that named it name the definition.
    pub(crate) fn fold_forwards(&self, nodes: &mut [Vec<Node>], edges: &mut [Vec<Edge>]) {
        if self.forwards.is_empty() {
            return;
        }
        let to = &self.forwards;
        for part in nodes.iter_mut() {
            part.retain(|n| !to.contains_key(n.id.as_str()));
        }
        for part in edges.iter_mut() {
            part.retain(|e| {
                !(matches!(e.relation, Relation::CONTAINS | Relation::METHOD)
                    && to.contains_key(e.target.as_str()))
            });
            for e in part.iter_mut() {
                if let Some(&d) = to.get(e.source.as_str()) {
                    e.source = d.into();
                }
                if let Some(&d) = to.get(e.target.as_str()) {
                    e.target = d.into();
                }
            }
        }
    }

    /// D-1141: the index [`Self::qualified_target`] looks in, of the type nodes `types`
    /// (id, file). A written `A::T` names a node whose qualified name ends with `A::T`, with or
    /// without its inline namespaces; an anonymous namespace is transparent in its own file only.
    pub(crate) fn qual_index(
        &self,
        types: impl Iterator<Item = (&'a str, &'a str)>,
    ) -> QualIndex<'a> {
        let mut x = QualIndex::default();
        for (id, file) in types {
            for &path in self.qualified.get(id).into_iter().flatten() {
                let full = anon(path, file);
                let mut forms = vec![full.to_string()];
                if !self.inline.is_empty() && path.len() <= CPP_QUALIFIER_MAX {
                    forms.push(self.class_path(path, file));
                }
                for form in forms {
                    let segs: Vec<&str> = form.split("::").collect();
                    let own: Vec<&str> = segs
                        .iter()
                        .copied()
                        .filter(|s| !s.starts_with("@anon"))
                        .collect();
                    for suffix in suffixes(&own) {
                        one(&mut x.types, (suffix, file), id);
                    }
                    if own.len() == segs.len() {
                        for suffix in suffixes(&segs) {
                            one(&mut x.types, (suffix, ""), id);
                        }
                    }
                }
            }
        }
        let paths = self.qualified.values().flatten();
        for &path in paths.chain(self.derives.keys()) {
            let segs: Vec<&str> = path
                .split("::")
                .filter(|s| !s.starts_with("@anon"))
                .collect();
            for n in 1..=segs.len().min(16) {
                let old = x
                    .owners
                    .entry(segs[segs.len() - n..].join("::"))
                    .or_insert(Some(path));
                if *old != Some(path) {
                    *old = None;
                }
            }
        }
        // `using impl::Sock;` in `api`: `api::Sock` is `impl::Sock`.
        for (scope, name, kind) in self.usings.values().flatten() {
            if *kind != "f" || scope.is_empty() || fn_scope(scope).is_some() {
                continue;
            }
            let last = name.rsplit("::").next().unwrap_or(name);
            let path = format!("{scope}::{last}");
            for suffix in suffixes(&path.split("::").collect::<Vec<_>>()) {
                one(&mut x.usings, (suffix, ""), name.trim_start_matches(':'));
            }
        }
        x
    }

    /// D-1141: the node that `qual::name`, written in `file`, names: the file's own one first,
    /// `None` for more than one. When no qualified name ends with it, it is looked for behind a
    /// specialization ([`Self::spec`]), a `using` declaration, and the type alias or the bases
    /// of the one class `qual` names (`Derived::Iter` is `Base::Iter`); all of those must agree
    /// on one node.
    pub(crate) fn qualified_target(
        &self,
        x: &QualIndex<'a>,
        qual: &str,
        name: &str,
        file: &'a str,
    ) -> Option<&'a str> {
        // ponytail: a bounded search; a chain longer than this keeps its stub.
        const STEPS: usize = 16;
        let mut tries = vec![qual.to_string()];
        let (mut at, mut found) = (0, None);
        while at < tries.len() {
            let q = tries[at].clone();
            at += 1;
            let mut key = (format!("{q}::{name}"), file);
            let mut hit = x.types.get(&key);
            if hit.is_none() {
                key.1 = "";
                hit = x.types.get(&key);
            }
            if let Some(&hit) = hit {
                // Two nodes of the name, or a second one through another path.
                let hit = hit?;
                if found.is_some_and(|f| f != hit) {
                    return None;
                }
                found = Some(hit);
                continue;
            }
            let mut next: Vec<String> = Vec::new();
            // A specialization or a partial one that can own the arguments ends the search.
            let segs = scopes(&q);
            let spec: Vec<Cow<'_, str>> = segs.iter().map(|s| self.spec(s)).collect();
            if spec.iter().any(|s| s.is_empty()) {
                return None;
            }
            next.push(spec.join("::"));
            if let Some(&Some(to)) = x.usings.get(&key)
                && let Some((to, last)) = to.rsplit_once("::")
                && last == name
            {
                next.push(to.to_string());
            }
            if let Some(&Some(to)) = x.usings.get(&(q.clone(), "")) {
                next.push(to.to_string());
            }
            if let Some(&owner) = x.owners.get(&q) {
                for &to in self.derives.get(owner?).into_iter().flatten() {
                    // A base outside the corpus, or two of its name, can declare `name`.
                    let bare = to.split('<').next().unwrap_or(to);
                    if to.len() > CPP_QUALIFIER_MAX || !matches!(x.owners.get(bare), Some(Some(_)))
                    {
                        return None;
                    }
                    next.push(to.to_string());
                }
            }
            for n in next {
                if n.len() <= CPP_QUALIFIER_MAX && !tries.contains(&n) {
                    if tries.len() == STEPS {
                        return None;
                    }
                    tries.push(n);
                }
            }
        }
        found
    }

    /// Whether `id` is a class forward declaration that folds into its definition.
    pub(crate) fn is_folded_forward(&self, id: &str) -> bool {
        self.forwards.contains_key(id)
    }

    /// Whether `from` is `to` or includes it, however far.
    pub(crate) fn reaches(&self, from: &str, to: &str) -> Option<bool> {
        self.closure.has(from, to).then_some(true)
    }

    /// Whether `name` is a typedef of a tagged struct, union or enum anywhere.
    pub(crate) fn is_c_typedef(&self, name: &str) -> bool {
        let defs = self.c_typedefs.get(name);
        defs.is_some_and(|d| d.iter().any(|(_, tag)| !tag.is_empty()))
    }

    /// Whether the C++ file `file` (an `extern "C"` header too) has a body for the type `name`.
    pub(crate) fn has_body(&self, file: &str, name: &str) -> bool {
        self.classes.get(name).is_some_and(|at| {
            at.iter()
                .any(|a| a.rsplit_once(':').is_some_and(|(f, _)| f == file))
        }) || self.broken_bodies.contains(&(file, name))
    }

    /// D-254: the struct, union or enum the typedef `name` names in the plain C file `file`, ""
    /// when that is not one node. Only a typedef the file includes counts, and all of those must
    /// name one tag (a header per platform may not). `bodies` gives the
    /// `(id, file)` of each definition of a tag: one the file includes is meant, else one
    /// whose own file includes the typedef (an opaque type). `reaches` gives whether a file may
    /// include another and is sure to: what it may include can only speak against the answer.
    pub(crate) fn c_typedef(
        &self,
        file: &str,
        name: &str,
        bodies: impl Fn(&str) -> Vec<(String, String)>,
        mut reaches: impl FnMut(&str, &str) -> Option<bool>,
    ) -> String {
        let (mut seen, mut opaque) = (Vec::new(), Vec::new());
        let defs = self.c_typedefs.get(name).into_iter().flatten();
        let defs: Vec<_> = defs
            .filter_map(|&(at, tag)| Some((at, tag, reaches(file, at)?)))
            .collect();
        let Some(&(_, tag, _)) = defs.first() else {
            return String::new();
        };
        if tag.is_empty() || defs.iter().any(|&(_, t, _)| t != tag) || !defs.iter().any(|d| d.2) {
            return String::new();
        }
        for (id, def) in bodies(tag) {
            if let Some(sure) = reaches(file, &def) {
                seen.push((id, sure));
            } else if let Some(sure) = defs.iter().filter_map(|(at, ..)| reaches(&def, at)).max() {
                opaque.push((id, sure));
            }
        }
        let mut hits = if seen.is_empty() { opaque } else { seen };
        hits.sort();
        hits.dedup();
        match &mut hits[..] {
            [(one, true)] => std::mem::take(one),
            _ => String::new(),
        }
    }

    /// The class of the C++ method `id` ("" when it has none, or two).
    pub(crate) fn class_of(&self, id: &str) -> &'a str {
        self.class_of.get(id).copied().unwrap_or("")
    }

    /// The class whose member `name` a bare call in `caller` means: that of `caller`, or the base
    /// it inherits the member from (#932, #995).
    pub(crate) fn member_class(&self, caller: &str, name: &str) -> Option<String> {
        let class = self.class_of(caller);
        if class.is_empty() {
            return None;
        }
        if self.members.contains(&(class, name)) {
            return Some(class.to_string());
        }
        self.declaring(class, name).filter(|c| c != class)
    }

    /// Whether the class `name` is defined in `file` or one it includes.
    fn class_in(&self, name: &str, file: &str) -> bool {
        self.classes.get(name).is_some_and(|at| {
            at.iter().any(|a| {
                a.rsplit_once(':')
                    .is_some_and(|(f, _)| self.closure.has(file, f))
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
        let q = self.class_of.get(id).copied().unwrap_or(outer);
        let cls = self.class_in(q, file);
        let ns = (self.ns_decl.get(q)).is_some_and(|fs| self.closure.has_any(file, fs));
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
        let comps = |p: &str| ns_comps(p, file);
        let pc = comps(&self.fn_path(cand, cand_file, callee));
        if pc.is_empty() {
            return true;
        }
        let pk = comps(self.paths.get(caller).map_or("", |p| &**p));
        if pc.len() <= pk.len() && pk[..pc.len()] == pc[..] {
            return true;
        }
        let Some(named) = self.using_in.get(file) else {
            return false;
        };
        let mut c = pc;
        loop {
            let path = c.join("::");
            if let Some(at) = named.get(&path) {
                let scopes = using_scopes(caller, &pk);
                let mut keys = scopes
                    .into_iter()
                    .flat_map(|s| [(s.clone(), None), (s, Some(callee))]);
                if keys.any(|k| at.contains(&k)) {
                    return true;
                }
            }
            if !self.inline.contains(path.as_str()) {
                return false;
            }
            c.pop();
        }
    }

    /// Fills `using_in`.
    fn resolve_usings(&mut self) {
        let mut out: HashMap<&str, UsingIn> = HashMap::default();
        for (&file, usings) in &self.usings {
            let of = out.entry(file).or_default();
            for &(ref scope, written, kind) in usings {
                let (at, base) = match fn_scope(scope) {
                    Some(id) => {
                        let pk = self.paths.get(id).map_or("", |p| &**p);
                        (scope.to_string(), ns_comps(pk, file))
                    }
                    None => {
                        let sc = ns_comps(scope, file);
                        (sc.join("::"), sc)
                    }
                };
                if let Some(ns) = self.using_ns(written, kind, &base) {
                    let name = written.rsplit("::").next().filter(|_| kind == "f");
                    of.entry(ns.join("::")).or_default().insert((at, name));
                }
            }
        }
        self.using_in = out;
    }

    /// The namespace path of the function `cand`, named `callee`, in `cand_file`.
    fn fn_path(&self, cand: &str, cand_file: &str, callee: &str) -> String {
        // A function declared `static` and defined later without it keeps internal linkage, when
        // the declaration is in the definition's file or a file it includes.
        let mut raw = (self.paths.get(cand)).map_or_else(String::new, |p| p.to_string());
        if (self.statics.get(callee))
            .and_then(|paths| paths.get(raw.as_str()))
            .is_some_and(|fs| self.closure.has_any(cand_file, fs))
        {
            if !raw.is_empty() {
                raw.push_str("::");
            }
            raw.push_str(&format!("@anon:{cand_file}"));
        }
        raw
    }

    /// The one namespace a `using` in the namespace `base` names (for `using N::f;` it is `N`);
    /// `None` when it is not one namespace.
    fn using_ns(&self, written: &str, kind: &str, base: &[String]) -> Option<Vec<String>> {
        let mut w: Vec<String> = written.split("::").map(str::to_string).collect();
        let absolute = w.first().is_some_and(String::is_empty);
        w.retain(|c| !c.is_empty());
        if kind == "f" {
            w.pop();
        }
        if let Some(t) = w.first().and_then(|a| self.aliases.get(a.as_str())) {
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
            if (t.is_empty() && kind == "f") || self.declared.contains_key(&t.join("::")) {
                hits.push(t);
            }
            if absolute {
                break;
            }
        }
        if absolute {
            hits.retain(|t| t.len() == w.len());
        }
        (hits.len() == 1).then(|| hits.remove(0))
    }

    /// Indexes the functions `defs` (name, id, owner, file) for [`CppTypes::ns_callee`].
    pub(crate) fn index_ns_fns<'d>(
        &mut self,
        defs: impl Iterator<Item = (&'d str, &'d str, &'d str, &'d str)>,
    ) {
        if self.scoped.is_empty() {
            return;
        }
        let mut out: HashMap<(String, String), Vec<NsFn>> = HashMap::default();
        for (name, id, owner, file) in defs {
            if self.paths.contains_key(id) && self.fn_kind(id, owner, file) == FnKind::Free {
                let full = self.fn_path(id, file, name);
                let path: Vec<&str> = (full.split("::"))
                    .filter(|c| !c.starts_with("@anon:"))
                    .collect();
                let own = path.len() != full.split("::").count();
                let f = NsFn {
                    id: id.to_string(),
                    file: file.to_string(),
                    own,
                };
                out.entry((path.join("::"), name.to_string()))
                    .or_default()
                    .push(f);
            }
        }
        self.ns_fns = out;
    }

    /// #870: the one function that a call `recv::callee()` in `file` names, `recv` a namespace: the
    /// nearest one of that name from the caller's own outwards, or one inside a namespace of a
    /// `using`. The file or one it includes must declare it, and so must the function's file; a
    /// file that includes nothing takes any namespace of the corpus. An alias, or a name that is
    /// also a class, names nothing here.
    pub(crate) fn ns_callee(
        &self,
        (caller, recv, callee, loc): (&str, &str, &str, Loc),
        file: &str,
    ) -> Option<&str> {
        if !self.scoped.contains(&(caller, line_of(loc), recv)) {
            return None;
        }
        let name = recv.trim_start_matches("::");
        let (first, last) = (name.split("::").next()?, name.rsplit("::").next()?);
        if self.aliases.contains_key(first)
            || self.alias.contains_key(first)
            || self.alias.contains_key(last)
            || self.is_class(last)
        {
            return None;
        }
        let bare = !self.includes.contains(file);
        let seen = |p: &String| {
            let at = self.declared.get(p);
            at.is_some_and(|fs| bare || self.root_closure.has_any(file, fs))
        };
        let pk = ns_comps(self.paths.get(caller).map_or("", |p| &**p), file);
        let under = |ns: &[String]| match ns.join("::") {
            p if p.is_empty() => name.to_string(),
            p => format!("{p}::{name}"),
        };
        let mut paths: Vec<String> = Vec::new();
        if name == recv {
            paths.extend((0..=pk.len()).rev().map(|k| under(&pk[..k])).find(seen));
            let scopes = using_scopes(caller, &pk);
            for (ns, at) in self.using_in.get(file).into_iter().flatten() {
                let path = match &**ns {
                    "" => name.to_string(),
                    ns => format!("{ns}::{name}"),
                };
                if seen(&path) && scopes.iter().any(|s| at.contains(&(s.clone(), None))) {
                    paths.push(path);
                }
            }
        } else {
            paths.extend(Some(name.to_string()).filter(seen));
        }
        paths.sort();
        paths.dedup();
        let [path] = <[String; 1]>::try_from(paths).ok()?;
        let declared = &self.declared[&path];
        let mut hits = self
            .ns_fns
            .get(&(path, callee.to_string()))?
            .iter()
            .filter(|f| !f.own || f.file == file)
            .filter(|f| {
                bare || self.root_closure.has(file, &f.file)
                    || self.root_closure.share(file, &f.file, declared)
            });
        let one = hits.next()?;
        hits.all(|f| f.id == one.id).then_some(one.id.as_str())
    }

    /// Whether `name` is a class, struct, union or enum some file defines (not a namespace).
    pub(crate) fn is_class(&self, name: &str) -> bool {
        self.classes.contains_key(name)
    }

    /// The type of a field of `class`, unless the class is defined more than once. D-174: a field
    /// the class does not declare is the one a base, however far up, declares; "" when two paths
    /// reach one, a base is not defined in the corpus, or a method of that name lies in between.
    /// Without `inherit` only the class's own field counts.
    fn field<'s>(&'s self, class: &'s str, name: &'s str, inherit: bool) -> &'s str {
        let own = |c: &'s str| self.fields.get(&(c, name)).map(|t| &**t);
        let once = |c: &str| !self.classes.get(c).is_some_and(|d| d.len() > 1);
        if !once(class) {
            return "";
        }
        if let Some(t) = own(class) {
            return t;
        }
        if !inherit {
            return "";
        }
        let t = self.in_bases(class, |c| {
            if !once(c) {
                return None;
            }
            let t = own(c);
            (t.is_some() || !self.members.contains(&(c, name))).then_some(t)
        });
        t.unwrap_or("")
    }

    /// Whether the fields of `class` are all known: it and every base, however far up, are
    /// defined in the corpus. A base that is not (`ExtBase`, a template parameter) may have a
    /// field of any name.
    fn fields_known(&self, class: &str) -> bool {
        let mut seen: HashSet<&str> = HashSet::default();
        let mut todo = vec![class];
        while let Some(c) = todo.pop() {
            if !seen.insert(c) {
                continue;
            }
            if !self.classes.contains_key(c) || seen.len() > MAX_TRIED + 1 {
                return false;
            }
            todo.extend(self.bases.get(c).into_iter().flatten().map(|b| &**b));
        }
        true
    }

    /// The type of the one parameter or local `name` of `caller` visible at `line`: `None` when
    /// there is none, `Some(None)` when it cannot be told (two declarations, another reading of
    /// the name, a call outside the block that declares it or not below the declaration, or an
    /// unknown type).
    fn local<'s>(
        &'s self,
        caller: &'s str,
        name: &'s str,
        line: u32,
        fields_known: bool,
    ) -> Option<Option<&'s str>> {
        let Some(l) = self.locals.get(&(caller, name))? else {
            return Some(None);
        };
        // A parameter (declared on 0) is in scope on the whole function; any other local only
        // inside its block and below its declaration.
        // A block on one line (`void f() { Base b; b.draw(); }`) holds the declaration and the
        // call on that line.
        let in_scope = l.decl == 0
            || (l.decl < line && l.from < line && line < l.to)
            || (l.from == l.to && l.decl == line && line == l.from);
        if !in_scope
            || !fields_known
            || self.field_names.contains(name)
            || self.globals.contains(name)
        {
            return Some(None);
        }
        Some((!l.ty.is_empty()).then_some(&*l.ty))
    }

    /// D-171: `t` with its aliases followed (`~T` through a smart pointer); "" when an alias is
    /// ambiguous, cyclic, too deep, or a smart pointer to a smart pointer.
    fn expand(&self, t: &str) -> String {
        let mut smart = t.starts_with('~');
        let mut n = self.unqualified(t.strip_prefix('~').unwrap_or(t));
        for _ in 0..64 {
            if self.classes.contains_key(n) {
                break;
            }
            let Some(a) = self.alias.get(n) else { break };
            let inner = a.strip_prefix('~');
            if a.is_empty() || (smart && inner.is_some()) {
                return String::new();
            }
            smart |= inner.is_some();
            n = self.unqualified(inner.unwrap_or(a));
        }
        // Still an alias: a cycle, or a chain too deep.
        if self.alias.contains_key(n) && !self.classes.contains_key(n) {
            return String::new();
        }
        format!("{}{n}", if smart { "~" } else { "" })
    }

    /// D-171: the corpus class a base written `b` names: `b` itself, else its last `::` segment
    /// (`app::Base` is `Base`).
    fn base_class<'t>(&self, b: &'t str) -> &'t str {
        match Some(cpp_split_qual(b)).filter(|(q, _)| !q.is_empty()) {
            Some((_, last)) if !self.classes.contains_key(b) => last,
            _ => b,
        }
    }

    /// D-171: the class that declares the method `name` called on a `class`: itself, else the one
    /// base, however far up, that does. `None` when no base does, two paths reach one, a base
    /// is not defined in the corpus, or a data member of that name hides it.
    fn declaring(&self, class: &str, name: &str) -> Option<String> {
        if !self.classes.contains_key(class) || self.members.contains(&(class, name)) {
            return Some(class.to_string());
        }
        self.in_bases(class, |c| {
            if self.members.contains(&(c, name)) {
                return Some(Some(c.to_string()));
            }
            (!self.fields.contains_key(&(c, name))).then_some(None)
        })
    }

    /// The one answer of `of` for the bases of `class`, however far up: `Some(Some(_))` is an
    /// answer, and `Some(None)` goes on to the bases of the class. `None` when two paths reach an
    /// answer, a base is not defined in the corpus, or `of` gives `None`. A level of bases at a
    /// time: a walk per path takes 2^n steps in a ladder of diamonds.
    fn in_bases<'s, T>(
        &'s self,
        class: &'s str,
        of: impl Fn(&'s str) -> Option<Option<T>>,
    ) -> Option<T> {
        let mut found = None;
        let mut steps = 0;
        // Each class of the level, and whether more than one path reaches it.
        let mut level = vec![(class, false)];
        for _ in 0..=64 {
            let mut next = Vec::new();
            for (c, many) in level {
                // D-1390: as below a base that is not in the corpus.
                if steps > MAX_TRIED || !self.classes.contains_key(c) {
                    return None;
                }
                steps += 1;
                match of(c)? {
                    Some(_) if many || found.is_some() => return None,
                    Some(t) => found = Some(t),
                    None => next.extend(
                        (self.bases.get(c).into_iter().flatten())
                            .map(|b| (self.base_class(b), many)),
                    ),
                }
            }
            if next.is_empty() {
                return found;
            }
            next.sort();
            next.dedup_by(|b, a| {
                let same = a.0 == b.0;
                a.1 |= same;
                same
            });
            level = next;
        }
        None
    }

    /// The class named by the receiver `recv` of a call of `callee` in `caller` on `loc`: `x`,
    /// `this->f`, `a.b->c`. `None` when the receiver is not such a chain or a step has no unique
    /// type.
    pub(crate) fn recv(&self, caller: &str, recv: &str, callee: &str, loc: Loc) -> Option<String> {
        if (self.fields.is_empty() && self.locals.is_empty()) || recv == "this" {
            return None;
        }
        let line = line_of(loc);
        if self.untyped.contains(&(caller, line, recv)) {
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
        let class = self.class_of(caller);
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
                None => self.field(class, first, class_known).to_string(),
            }
        };
        t = self.expand(&t);
        let mut op = parts[0].1;
        // `this->f` in a method whose bases are not all known (#209 review): own fields only.
        let mut inherit = first != "this" || class_known;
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
            t = self.expand(self.field(&t, f, inherit));
            inherit = true;
            op = next;
        }
        // The last operator is the call's own, which `recv` does not hold.
        if let Some(inner) = t.strip_prefix('~') {
            if self.dots.contains(&(caller, line, recv)) {
                return None;
            }
            t = inner.to_string();
        }
        if t.is_empty() {
            return None;
        }
        // No unique declaring class: keep the class so the binder finds no candidate.
        Some(self.declaring(&t, callee).unwrap_or(t))
    }
}
