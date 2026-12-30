//! Port of `rust.go`: functions, types (struct/enum/union/trait/type alias), inherent/trait impl
//! methods, `use` imports, and call edges out of a .rs file. Items nested in `mod` blocks are
//! descended into so module-organised crates still surface their definitions.
//!
//! Go keeps `rsLocal` and `rsTParams` on its builder; here they sit beside a [`Builder`].

use crate::fasthash::{HashMap, HashSet};
use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::OnceLock;

use arborist::Node;
use gostd::strings::trim_space;

use super::builder::{
    Builder, Climber, bind_type, climb, go_text, line, node_text, parse_root, recv_text, walk,
    walk_kinds,
};
use super::extract::{Def, Result};
use crate::idutil::make_id;
use crate::model::{Confidence, Edge, Loc, Relation, rel};

/// Prefix of the receiver of a call `module::f()`, whose path ends in a module, not a type: the
/// callee is a free function, never a method. The resolver strips it.
pub(crate) const RS_MODULE_RECV: &str = "\x00mod:";
/// The receiver of a bare call of a name that a file-level `use` binds: `\x00use:` and the
/// module path of the `use`. The resolver narrows by it, and keeps the old candidates when the
/// path names no file that declares the callee (a re-export, a `#[path]` module).
pub(crate) const RS_USED_RECV: &str = "\x00use:";

/// The receiver of a bare call whose callee name a `use` in scope binds: it may name no free
/// function of the crate. The resolver strips it and skips the free-function preference.
pub(crate) const RS_LOCAL_RECV: &str = "\x00var:";
/// As [`RS_LOCAL_RECV`], for a name that a parameter or a pattern of the
/// caller binds (`let next = || ..; next()`): an edge to a function of that name is a guess.
pub(crate) const RS_SHADOWED_RECV: &str = "\x00shadow:";
/// As [`RS_SHADOWED_RECV`], for the name of a macro: it names a `#[proc_macro]` function or no
/// function (#750).
pub(crate) const RS_MACRO_RECV: &str = "\x00macro:";
/// D-423: the prefix on the receiver of a call read from the tokens of a macro's arguments. The
/// resolver strips it: the call is read as written, but it stays a guess.
pub(crate) const RS_MACRO_ARG_RECV: &str = "\x00macro-arg:";

/// Prefix of a call receiver `self.field` whose declared type is known: `\0ty:` + the type name +
/// `\0` + the receiver text. The resolver strips it and falls back to the text.
pub(crate) const RS_TYPED_RECV: &str = "\x00ty:";

/// The receiver text of a call on a struct literal (`Foo {}.m()`), after its [`RS_TYPED_RECV`].
pub(crate) const RS_LITERAL_RECV: &str = "\x00lit";
/// In place of the type of a [`RS_TYPED_RECV`] receiver that a call makes (`Foo::new().m()`): this,
/// the name of the function, this again, then the key of its type. A free function has
/// [`RS_FREE`] and the path of its module there, no path for one of the own file.
pub(crate) const RS_MADE: char = '\x0b';
/// See [`RS_MADE`].
pub(crate) const RS_FREE: char = '\x0c';
/// Before each method that a chain calls on what [`RS_MADE`] makes (`Foo::new().build().m()`). With
/// an empty function name the chain starts at a value of the type itself (`self`, `Foo {}`).
pub(crate) const RS_THEN: char = '\x10';

/// Before the key of a `->` type that is a type parameter: it names the bound, and the caller may
/// put another type there, so no method of a chain follows it.
pub(crate) const RS_GENERIC: char = '\x11';

/// Whether the value `v` is written `&mut`, also in parentheses.
fn rs_by_mut(mut v: Node<'_>) -> bool {
    loop {
        let inner = match v.kind() {
            "parenthesized_expression" => v.named_child(0),
            "reference_expression" => {
                if (0..v.child_count())
                    .filter_map(|i| v.child(i))
                    .any(|c| c.kind() == "mutable_specifier")
                {
                    return true;
                }
                v.child_by_field_name("value")
            }
            _ => None,
        };
        let Some(x) = inner else { return false };
        v = x;
    }
}

/// How the method `f` takes `self`: `Some(true)` for `&mut self`, `Some(false)` for `self` and
/// `&self`, `None` for a written type (`self: Arc<Self>`) or no `self`.
fn rs_self_by_mut(f: Node<'_>) -> Option<bool> {
    let ps = f.child_by_field_name("parameters")?;
    let p = (0..ps.named_child_count())
        .filter_map(|i| ps.named_child(i))
        .find(|p| p.kind() == "self_parameter")?;
    let has = |kind| {
        (0..p.child_count())
            .filter_map(|i| p.child(i))
            .any(|c| c.kind() == kind)
    };
    Some(has("&") && has("mutable_specifier"))
}

/// Go `rustCallKinds`, named by [`register_kinds`].
static CALL_KINDS: OnceLock<u32> = OnceLock::new();

/// Names this language's kinds in Go's init order and stores its masks (see `kinds`).
pub(super) fn register_kinds() {
    CALL_KINDS.get_or_init(|| {
        arborist_grammars::rust::language().kind_mask(&["call_expression", "macro_invocation"])
    });
}

/// Go `extractRust`: `None` when the parse budget stops the parse (see `builder`).
pub(crate) fn extract_rust(rel: &str, src: &[u8]) -> Option<Result> {
    parse_root(src, arborist_grammars::rust::language(), |root| {
        let mut ex = Ex {
            b: Builder::new(rel),
            src,
            local: HashSet::default(),
            stub_ids: HashSet::default(),
            tparams: HashSet::default(),
            used: HashMap::default(),
            roots: HashMap::default(),
            mods: Vec::new(),
            field_types: HashMap::default(),
            no_cfg_items: HashSet::default(),
            type_decls: HashMap::default(),
            top_decls: HashSet::default(),
            impl_scope: None,
            layered: HashMap::default(),
            near_uses: HashMap::default(),
            uses_in: RefCell::default(),
            block_names: RefCell::default(),
            bound_in: RefCell::default(),
            generic_fields: HashMap::default(),
            declared: HashMap::default(),
            impl_args: Vec::new(),
            impl_owner: None,
            scopes: HashMap::default(),
            mod_depth: 0,
        };
        let mut mods_at = HashMap::default();
        walk(Some(root), |cv| {
            // A `use` of a module or a function body binds in that scope only: ignored here.
            if cv.kind() == "use_declaration"
                && cv.parent().is_some_and(|p| p.kind() == "source_file")
            {
                let arg = cv.child_by_field_name("argument");
                let mut names = HashSet::default();
                use_names(arg, src, &mut names);
                let mut rooted = HashMap::default();
                if let Some(a) = arg {
                    crate_imports(a, None, src, &mut rooted);
                }
                let mut pairs = Vec::new();
                if let Some(a) = arg {
                    use_roots(a, None, src, &mut pairs);
                }
                for (name, root) in pairs {
                    match ex.roots.get(&name) {
                        Some(old) if *old != root => {
                            ex.roots.insert(name, String::new());
                        }
                        _ => {
                            ex.roots.insert(name, root);
                        }
                    }
                }
                // The order of the facts in the cache file must not change between runs.
                let mut names: Vec<String> = names.into_iter().collect();
                names.sort();
                for name in names {
                    ex.b.res.rs_mods.push(format!("+{name}"));
                    let mut path = rooted.get(&name).cloned().unwrap_or_default();
                    if matches!(path.as_str(), "crate" | "self" | "super") {
                        path.clear();
                    }
                    match ex.used.get(&name) {
                        Some(old) if *old != path => ex.used.insert(name, String::new()),
                        _ => ex.used.insert(name, path),
                    };
                }
            }
            match cv.kind() {
                "mod_item" => rust_mod_decl(cv, src, &mut mods_at, &mut ex.b.res.rs_mods),
                "token_tree" => rust_macro_mods(cv, src, &mut ex.b.res.rs_mods),
                "type_item" if cv.parent().is_some_and(|p| p.kind() == "source_file") => {
                    let name = field_text(cv, "name", src);
                    ex.b.res.rs_mods.push(format!("+{name}"));
                }
                _ => {}
            }
            rs_alias_facts(cv, src, &mut ex.b.res.rs_mods);
            if matches!(cv.kind(), "struct_item" | "enum_item" | "trait_item") {
                ex.local.insert(field_text(cv, "name", src).into_owned());
            }
            // The id a reference to this type name stubs to.
            if cv.kind() == "type_identifier" {
                ex.stub_ids.insert(make_id(&[rel, &node_text(cv, src)]));
            }
            true
        });
        let mut associated = HashMap::default();
        count_type_decls(root, src, &mut ex.type_decls, &mut associated);
        for (name, n) in associated {
            ex.type_decls.entry(name).or_insert(n);
        }
        ex.top_decls = (0..root.child_count())
            .filter_map(|i| root.child(i))
            .filter(|c| {
                matches!(
                    c.kind(),
                    "struct_item" | "enum_item" | "union_item" | "trait_item"
                )
            })
            .map(|c| field_text(c, "name", src).into_owned())
            .collect();
        // D-410.
        let mut types: Vec<&String> = ex.type_decls.keys().collect();
        types.sort();
        ex.b.res
            .rs_mods
            .extend(types.iter().map(|t| format!(".t\t{t}")));
        rs_top_facts(root, src, &mut ex.b.res.rs_mods);
        ex.no_cfg_items = rs_no_cfg_items(root, src);
        ex.rust_field_pass(root);
        ex.field_facts(root.start_byte());
        ex.rust_items(root);
        // After the functions and types, so a new node's id steps aside for theirs.
        // Consts, then variants, then fields: a new kind never renames a node of an older kind.
        for pass in 0..3 {
            ex.rust_late(root, pass);
        }
        // Last: a trait method steps aside for the id of any other node.
        ex.rust_trait_methods(root);
        // An impl of a type declared elsewhere has no node to start from.
        let b = &mut ex.b;
        b.res
            .type_refs
            .retain(|r| b.seen.contains(r.from_id.as_str()));
        // D-197: upstream keeps one edge per pair, `inherits` over `implements`
        // (`trait Foo: C {}` with `impl Foo for C {}` is `Foo inherits C` only).
        let labels: HashMap<&str, &str> = b
            .res
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n.label.as_str()))
            .collect();
        let label = |id: &str| labels.get(id).map(|l| l.to_string());
        let inherits: HashSet<(String, String)> = b
            .res
            .type_refs
            .iter()
            .filter(|r| r.relation == "inherits")
            .filter_map(|r| Some((label(&r.from_id)?, r.name.to_string())))
            .collect();
        let drop: Vec<bool> = b
            .res
            .type_refs
            .iter()
            .map(|r| {
                r.relation == "implements"
                    && label(&r.from_id)
                        .is_some_and(|l| inherits.contains(&(r.name.to_string(), l)))
            })
            .collect();
        let mut i = 0;
        b.res.type_refs.retain(|_| {
            i += 1;
            !drop[i - 1]
        });
        ex.b.res
    })
}

/// Go `rustBuiltin`: the prelude and std names that name no type of the corpus.
pub(crate) fn rust_builtin(n: &str) -> bool {
    matches!(
        n,
        "String"
            | "str"
            | "Option"
            | "Result"
            | "Vec"
            | "VecDeque"
            | "Box"
            | "Rc"
            | "Arc"
            | "Weak"
            | "RefCell"
            | "Cell"
            | "Cow"
            | "Pin"
            | "HashMap"
            | "HashSet"
            | "BTreeMap"
            | "BTreeSet"
            | "BinaryHeap"
            | "Path"
            | "PathBuf"
            | "OsStr"
            | "OsString"
            | "CStr"
            | "CString"
            | "Duration"
            | "Instant"
            | "SystemTime"
            | "Ordering"
            | "Range"
            | "RangeInclusive"
            | "RangeFrom"
            | "RangeTo"
            | "RangeFull"
            | "PhantomData"
            | "ManuallyDrop"
            | "NonZeroU8"
            | "NonZeroU16"
            | "NonZeroU32"
            | "NonZeroU64"
            | "NonZeroUsize"
            | "Some"
            | "None"
            | "Ok"
            | "Err"
            | "Self"
            | "Default"
            | "Clone"
            | "Copy"
            | "Debug"
            | "Display"
            | "Error"
            | "From"
            | "Into"
            | "TryFrom"
            | "TryInto"
            | "AsRef"
            | "AsMut"
            | "Iterator"
            | "IntoIterator"
            | "Extend"
            | "PartialEq"
            | "Eq"
            | "PartialOrd"
            | "Ord"
            | "Hash"
            | "Send"
            | "Sync"
            | "Sized"
            | "Drop"
            | "Deref"
            | "DerefMut"
            | "Future"
            | "Fn"
            | "FnMut"
            | "FnOnce"
    )
}

/// Go `fieldText`: the text of field `field` of `n`, `""` when absent.
fn field_text<'s>(n: Node<'_>, field: &str, src: &'s [u8]) -> Cow<'s, str> {
    match n.child_by_field_name(field) {
        Some(c) => node_text(c, src),
        None => Cow::Borrowed(""),
    }
}

/// Go `rustTParams`: `outer` plus the type parameter names of the type_parameters node `n`.
fn rust_t_params(n: Option<Node<'_>>, outer: &HashSet<String>, src: &[u8]) -> HashSet<String> {
    let mut out = outer.clone();
    let Some(n) = n else { return out };
    for i in 0..n.named_child_count() {
        let Some(p) = n.named_child(i) else { continue };
        if !matches!(
            p.kind(),
            "type_parameter" | "constrained_type_parameter" | "optional_type_parameter"
        ) {
            continue;
        }
        if let Some(name) = p.child_by_field_name("name") {
            out.insert(node_text(name, src).into_owned());
        } else if let Some(left) = p.child_by_field_name("left") {
            out.insert(node_text(left, src).into_owned());
        }
    }
    out
}

/// Go `rustTypeName`: a bare type name for impl targets, ignoring generic arguments and
/// references (e.g. "Server" for `impl<T> Server<T>`).
fn rust_type_name(n: Option<Node<'_>>, src: &[u8]) -> String {
    let Some(mut n) = n else {
        return String::new();
    };
    loop {
        let next = match n.kind() {
            "type_identifier" | "identifier" => return node_text(n, src).into_owned(),
            "generic_type" | "reference_type" => n.child_by_field_name("type"),
            "scoped_type_identifier" => n.child_by_field_name("name"),
            _ => break,
        };
        match next {
            Some(c) => n = c,
            None => return String::new(),
        }
    }
    // Fall back to the first type/identifier descendant.
    let mut name = String::new();
    walk(Some(n), |c| {
        if !name.is_empty() {
            return false;
        }
        if c.kind() == "type_identifier" {
            name = node_text(c, src).into_owned();
            return false;
        }
        true
    });
    name
}

/// A `use` path is copied into each leaf of its `{..}` list and into each fact that names what it
/// binds. Comments and space are not part of it. Past 256 bytes the middle is a `?` and a digest of
/// the whole path, which names no module and keeps two paths apart: the copies then stay linear in
/// the source.
fn rs_head(head: String) -> String {
    if head.len() <= 256 {
        return head;
    }
    let code = rs_uncomment(&head).unwrap_or_default();
    let segments: Vec<&str> = code.split("::").map(trim_space).collect();
    let path = segments.join("::");
    if path.len() <= 256 {
        return path;
    }
    let mut digest = DefaultHasher::new();
    path.hash(&mut digest);
    let digest = format!("?{:x}", digest.finish());
    let short = |s: &&str| s.len() <= 64;
    [
        segments.first().copied().filter(short),
        Some(digest.as_str()),
        segments.last().copied().filter(short),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("::")
}

/// The names a `use` argument imports from this crate (its path starts at `crate`, `self` or
/// `super`), each with the module path it is imported from (`crate::a` for `use crate::a::Foo`):
/// the file of that module must declare the type, or a re-export hides a namesake. An alias
/// (`as`) and a glob import no name. `prefix` is the path so far when the argument sits in a `{..}` list of a rooted path.
fn crate_imports(
    n: Node<'_>,
    prefix: Option<&str>,
    src: &[u8],
    out: &mut crate::fasthash::HashMap<String, String>,
) {
    let joined = |p: Node<'_>| match prefix {
        Some(pre) => format!("{pre}::{}", node_text(p, src)),
        None => node_text(p, src).into_owned(),
    };
    let rooted = |path: &str| {
        prefix.is_some() || matches!(path.split("::").next(), Some("crate" | "self" | "super"))
    };
    let hint = |path: &str| rs_head(path.to_string());
    match n.kind() {
        "identifier" => {
            if let Some(pre) = prefix {
                out.insert(node_text(n, src).into_owned(), hint(pre));
            }
        }
        "scoped_identifier" => {
            let Some(path) = n.child_by_field_name("path") else {
                return;
            };
            let path = joined(path);
            if rooted(&path)
                && let Some(name) = n.child_by_field_name("name")
            {
                out.insert(node_text(name, src).into_owned(), hint(&path));
            }
        }
        "scoped_use_list" => {
            let Some(path) = n.child_by_field_name("path") else {
                return;
            };
            let path = rs_head(joined(path));
            if rooted(&path)
                && let Some(list) = n.child_by_field_name("list")
            {
                crate_imports(list, Some(&path), src, out);
            }
        }
        "use_list" => {
            for i in 0..n.named_child_count() {
                if let Some(c) = n.named_child(i) {
                    crate_imports(c, prefix, src, out);
                }
            }
        }
        _ => {}
    }
}

/// Each name the `use` tree `n` binds, with the path of its module and its name there; `*` for a
/// glob, with the path it globs. `prefix` is the path of the lists around `n`.
fn use_leaves(n: Node<'_>, prefix: &str, src: &[u8], out: &mut Vec<(String, String, String)>) {
    let joined = |p: &str| match prefix {
        "" => p.to_string(),
        pre => format!("{pre}::{p}"),
    };
    let mut leaf = |bound: &str, path: &str| {
        out.push((
            bound.to_string(),
            rs_head(path.to_string()),
            bound.to_string(),
        ));
    };
    match n.kind() {
        // `use a::b::{self}` binds `b`.
        "self" if !prefix.is_empty() => {
            if let Some((path, name)) = prefix.rsplit_once("::") {
                leaf(name, path);
            }
        }
        "identifier" => leaf(&node_text(n, src), prefix),
        "scoped_identifier" => {
            if let (Some(p), Some(name)) =
                (n.child_by_field_name("path"), n.child_by_field_name("name"))
            {
                leaf(&node_text(name, src), &joined(&node_text(p, src)));
            }
        }
        "use_as_clause" => {
            let mut inner = Vec::new();
            if let Some(p) = n.child_by_field_name("path") {
                use_leaves(p, prefix, src, &mut inner);
            }
            if let (Some((_, path, orig)), Some(a)) = (inner.pop(), n.child_by_field_name("alias"))
            {
                out.push((node_text(a, src).into_owned(), path, orig));
            }
        }
        "use_wildcard" => {
            let text = node_text(n, src);
            let path = text.trim_end_matches('*').trim_end_matches("::");
            let path = if path.is_empty() {
                prefix.to_string()
            } else {
                joined(path)
            };
            out.push(("*".to_string(), rs_head(path), String::new()));
        }
        "scoped_use_list" => {
            let pre = n
                .child_by_field_name("path")
                .map_or_else(|| prefix.to_string(), |p| joined(&node_text(p, src)));
            if let Some(list) = n.child_by_field_name("list") {
                use_leaves(list, &rs_head(pre), src, out);
            }
        }
        "use_list" => {
            for i in 0..n.named_child_count() {
                if let Some(c) = n.named_child(i) {
                    use_leaves(c, prefix, src, out);
                }
            }
        }
        _ => {}
    }
}

/// `path` as one from `crate`, `self` or `super`: `x::a` beside `mod x;` is `self::x::a`. `None`
/// for a path out of this crate.
fn rs_rooted(path: &str, mods: &HashSet<String>) -> Option<String> {
    let first = path.split("::").next().unwrap_or("");
    match first {
        "crate" | "self" | "super" => Some(path.to_string()),
        m if mods.contains(m) => Some(format!("self::{path}")),
        _ => None,
    }
}

/// Each name that a `use` of the scope `n` binds, with its path in this crate: `db` to `crate::db`
/// for `use crate::db;`. Empty for a path out of this crate, a `use` under `cfg`, or two paths.
fn rs_use_heads(n: Node<'_>, src: &[u8], mods: &HashSet<String>) -> HashMap<String, String> {
    let mut out: HashMap<String, String> = HashMap::default();
    let mut cfg = false;
    for c in (0..n.child_count()).filter_map(|i| n.child(i)) {
        match c.kind() {
            "attribute_item" => cfg |= rs_names_cfg(c, src),
            "line_comment" | "block_comment" => {}
            "use_declaration" => {
                let chosen = std::mem::take(&mut cfg);
                let mut leaves = Vec::new();
                if let Some(a) = c.child_by_field_name("argument") {
                    use_leaves(a, "", src, &mut leaves);
                }
                for (name, path, orig) in leaves {
                    // A child `mod` of the name is what a path means.
                    if name == "*" || mods.contains(&name) {
                        continue;
                    }
                    // Each `use` through the name takes a copy: a path past 256 bytes is not
                    // followed, so that the facts stay linear in the source.
                    let full = rs_rooted(&path, mods)
                        .filter(|p| !chosen && p.len() + orig.len() <= 256)
                        .map(|p| format!("{p}::{orig}"))
                        .unwrap_or_default();
                    let at = out.entry(name).or_insert_with(|| full.clone());
                    if *at != full {
                        at.clear();
                    }
                }
            }
            _ => cfg = false,
        }
    }
    out
}

/// The `use` path `path` with its first segment read through `heads` ([`rs_use_heads`]): `db::sub`
/// beside `use crate::db;` is `crate::db::sub`, not a crate out of the corpus.
fn rs_through(path: String, heads: &HashMap<String, String>) -> String {
    let (head, rest) = path.split_at(path.find("::").unwrap_or(path.len()));
    match heads.get(head).filter(|p| !p.is_empty()) {
        Some(p) => format!("{p}{rest}"),
        None => path,
    }
}

/// Whether the `use` or type path `path` starts in `std`.
fn rs_std_path(path: &str) -> bool {
    let head = path.trim_start_matches(':').split("::").next();
    matches!(head, Some("std" | "core" | "alloc"))
}

/// A rooted path written under `depth` inline `mod`s as one from the module of the file: `super`
/// climbs out of the inline modules first. `None` when it names an inline module.
fn rs_from_file(path: &str, depth: usize) -> Option<String> {
    let mut segs = path.split("::").peekable();
    let first = *segs.peek().unwrap_or(&"");
    if depth == 0 || !matches!(first, "self" | "super") {
        return Some(path.to_string());
    }
    let mut ups = 0_usize;
    while segs.peek() == Some(&"super") {
        segs.next();
        ups += 1;
    }
    let mut out = match ups.checked_sub(depth)? {
        0 => vec!["self"],
        n => vec!["super"; n],
    };
    out.extend(segs);
    Some(out.join("::"))
}

/// The names of the `mod` items of the scope `n`.
fn rs_child_mods(n: Node<'_>, src: &[u8]) -> HashSet<String> {
    (0..n.child_count())
        .filter_map(|i| n.child(i))
        .filter(|c| c.kind() == "mod_item")
        .map(|c| field_text(c, "name", src).into_owned())
        .collect()
}

/// Whether the attribute `a` can remove its item: `cfg(..)`, or a `cfg_attr` that adds one. Any
/// other `cfg_attr` (`derive`, `doc(cfg(..))`) keeps it.
fn rs_names_cfg(a: Node<'_>, src: &[u8]) -> bool {
    // `# [cfg (..)]` and a comment inside are the same attribute.
    let mut text = String::new();
    let written = node_text(a, src);
    let mut rest = &*written;
    while let Some((head, tail)) = rest.split_once("/*") {
        text.push_str(head);
        rest = tail.split_once("*/").map_or("", |(_, r)| r);
    }
    text.push_str(rest);
    text.retain(|c| !gostd::unicode::is_space(c));
    let body = text.trim_start_matches(['#', '!', '[']);
    body.starts_with("cfg(") || body.starts_with("cfg_attr(") && body.contains(",cfg(")
}

/// The `.y` facts of [`Result::rs_mods`] of the node `n`: each other name that a `type` alias or a
/// `use .. as` of any scope gives a type, and what it stands for (`1`: a `type` declares it).
fn rs_alias_facts(n: Node<'_>, src: &[u8], out: &mut Vec<String>) {
    match n.kind() {
        // An associated type names nothing outside its `impl`.
        "type_item"
            if !n
                .parent()
                .and_then(|p| p.parent())
                .is_some_and(|p| matches!(p.kind(), "impl_item" | "trait_item")) =>
        {
            let name = field_text(n, "name", src);
            let of = rust_type_name(n.child_by_field_name("type"), src);
            out.push(format!(".y\t{name}\t{of}\t1"));
        }
        "use_declaration" => {
            let mut leaves = Vec::new();
            if let Some(a) = n.child_by_field_name("argument") {
                use_leaves(a, "", src, &mut leaves);
            }
            for (name, _, orig) in leaves {
                if name != orig && !matches!(name.as_str(), "_" | "*") {
                    out.push(format!(".y\t{name}\t{orig}\t0"));
                }
            }
        }
        _ => {}
    }
}

/// The `.T`, `.u` and `.g` facts of [`Result::rs_mods`] of the file `root`.
fn rs_top_facts(root: Node<'_>, src: &[u8], out: &mut Vec<String>) {
    let mods = rs_child_mods(root, src);
    let heads = rs_use_heads(root, src, &mods);
    let mut cfg = false;
    let mut proc = false;
    for c in (0..root.child_count()).filter_map(|i| root.child(i)) {
        match c.kind() {
            "attribute_item" => {
                cfg |= rs_names_cfg(c, src);
                // Any spelling: spaces, a comment, `cfg_attr(.., proc_macro)`.
                walk(Some(c), |t| {
                    proc |= node_text(t, src).trim_start_matches("r#") == "proc_macro";
                    true
                });
            }
            // `#![cfg(..)]`: the whole module, and every module below it.
            "inner_attribute_item" if rs_names_cfg(c, src) => out.push(".C".to_string()),
            "line_comment" | "block_comment" => {}
            // `def!(Pg);` and `include!` can declare or `use` any name.
            "macro_invocation" => {
                cfg = false;
                out.push(".x".to_string());
            }
            "expression_statement"
                if c.named_child(0)
                    .is_some_and(|m| m.kind() == "macro_invocation") =>
            {
                cfg = false;
                out.push(".x".to_string());
            }
            kind => {
                // `.P`: a function-like procedural macro, only at the crate root.
                if std::mem::take(&mut proc) && kind == "function_item" {
                    out.push(format!(".P\t{}", field_text(c, "name", src)));
                }
                let cfg = u8::from(std::mem::take(&mut cfg));
                let public = u8::from((0..c.child_count()).filter_map(|i| c.child(i)).any(|v| {
                    v.kind() == "visibility_modifier"
                        && matches!(&*node_text(v, src), "pub" | "pub(crate)")
                }));
                match kind {
                    "struct_item" | "enum_item" | "union_item" | "trait_item" => {
                        let name = field_text(c, "name", src);
                        out.push(format!(".T\t{name}\t{public}\t{cfg}"));
                        // `.d`: a default method, and how it takes `self`.
                        let mut items = Vec::new();
                        if kind == "trait_item"
                            && let Some(body) = c.child_by_field_name("body")
                        {
                            body.children(&mut items);
                        }
                        for m in items.into_iter().filter(|m| m.kind() == "function_item") {
                            let on = rust_self_kind(m, src);
                            let m = field_text(m, "name", src);
                            out.push(format!(".d\t{name}\t{m}\t{on}"));
                        }
                    }
                    "impl_item" => {
                        // `.i`: `impl Tr for T`.
                        if let Some(t) = c.child_by_field_name("trait") {
                            let t = rust_type_name(Some(t), src);
                            let ty = rust_type_name(c.child_by_field_name("type"), src);
                            out.push(format!(".i\t{t}\t{ty}"));
                        }
                    }
                    "mod_item" => {
                        let name = field_text(c, "name", src);
                        if cfg == 1 {
                            out.push(format!(".c\t{name}"));
                        }
                    }
                    "use_declaration" => {
                        let mut leaves = Vec::new();
                        if let Some(a) = c.child_by_field_name("argument") {
                            use_leaves(a, "", src, &mut leaves);
                        }
                        for (mut name, path, orig) in leaves {
                            let path = rs_through(path, &heads);
                            let written = path.clone();
                            // Two `as _` of one file are two traits, not one name.
                            if name == "_" {
                                name = format!("_{orig}");
                            }
                            let path = rs_rooted(&path, &mods).unwrap_or_default();
                            let head = if path.is_empty() { &*written } else { "" };
                            out.push(match name.as_str() {
                                "*" => format!(".g\t{path}\t{public}\t{cfg}\t{head}"),
                                _ => {
                                    format!(".u\t{name}\t{path}\t{orig}\t{public}\t{cfg}\t{head}")
                                }
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Puts into `out` each name a `use` tree may bind: its identifiers and aliases. True when it holds
/// a glob, which may bind any name (but `self::*` and `super::*`, which reach the module that holds
/// the call). `prefix` is the path of the enclosing `{..}` list. When unsure a name counts.
fn use_tree_names(
    n: Node<'_>,
    prefix: &str,
    depth: usize,
    src: &[u8],
    out: &mut HashSet<String>,
) -> bool {
    let join = |p: &str, t: &str| {
        if p.is_empty() {
            t.to_string()
        } else {
            format!("{p}::{t}")
        }
    };
    match n.kind() {
        "identifier" => {
            out.insert(node_text(n, src).into_owned());
            false
        }
        "use_wildcard" => {
            let full = join(prefix, &node_text(n, src));
            let path = full.strip_suffix("*").unwrap_or(&full);
            let segs: Vec<&str> = path.split("::").filter(|s| !s.is_empty()).collect();
            // `self::*` and `super::*` land on the file module when the `super`s climb out of
            // exactly the inline modules around the `use`.
            let ups = segs.iter().filter(|s| **s == "super").count();
            !(segs.iter().all(|s| matches!(*s, "self" | "super")) && ups == depth)
        }
        kind => {
            let pre = (kind == "scoped_use_list")
                .then(|| n.child_by_field_name("path"))
                .flatten()
                .map(|p| rs_head(join(prefix, &node_text(p, src))));
            let prefix = pre.as_deref().unwrap_or(prefix);
            let mut glob = false;
            for c in (0..n.child_count()).filter_map(|i| n.child(i)) {
                glob |= use_tree_names(c, prefix, depth, src, out);
            }
            glob
        }
    }
}

/// How many inline `mod` bodies enclose `n`.
fn mod_depth(n: Node<'_>) -> usize {
    mods_in(&climb(n))
}

/// How many of the nodes `ups` are a `mod`.
fn mods_in(ups: &[Node<'_>]) -> usize {
    ups.iter().filter(|p| p.kind() == "mod_item").count()
}

/// Whether a `use` of a function body, a block or an inline `mod` of `ups`, the [`climb`] of a
/// node, may bind `name`, by name, alias or glob. Where the name comes from is then not known
/// here, so the call keeps the candidates of main. Each scope is read once, into `seen`.
fn use_in_scope(ups: &[Node<'_>], name: &str, src: &[u8], seen: &UsesIn) -> bool {
    let mut seen = seen.borrow_mut();
    ups.iter().enumerate().any(|(at, a)| {
        if !matches!(a.kind(), "block" | "declaration_list") {
            return false;
        }
        let (glob, names) = seen.entry(a.start_byte()).or_insert_with(|| {
            let (mut glob, mut names) = (false, HashSet::default());
            let depth = mods_in(&ups[at..]);
            let mut items = Vec::new();
            a.children(&mut items);
            for s in items.iter().filter(|s| s.kind() == "use_declaration") {
                glob |= use_tree_names(*s, "", depth, src, &mut names);
            }
            (glob, names)
        });
        *glob || names.contains(name)
    })
}

/// The start of a block or an inline `mod` body to whether a `use` of it is a glob, and the names
/// its `use`s may bind.
type UsesIn = RefCell<HashMap<u32, (bool, HashSet<String>)>>;

/// `\x05n` for each block or inline `mod` with a `use` of `ups`, the [`climb`] of a node: the text
/// `n` of the file is `path\x06name` for each name, `*` for a glob, that a `use` there binds, with
/// `\x05` between them; `path` is empty for one out of the crate. The number, not the names: each
/// call of the scope has it (#916).
fn rs_near_uses(
    b: &mut Builder,
    ups: &[Node<'_>],
    src: &[u8],
    seen: &mut HashMap<u32, String>,
) -> String {
    let mut out = String::new();
    for (at, a) in ups.iter().enumerate() {
        if a.kind() == "declaration_list" || a.kind() == "block" {
            // Each scope is read once: a large one holds many calls.
            if let Some(known) = seen.get(&a.start_byte()) {
                out.push_str(known);
                continue;
            }
            let mut names = Vec::new();
            let mods = rs_child_mods(*a, src);
            let depth = mods_in(&ups[at + 1..]);
            let mut items = Vec::new();
            a.children(&mut items);
            for c in items.into_iter().filter(|c| c.kind() == "use_declaration") {
                let mut leaves = Vec::new();
                if let Some(arg) = c.child_by_field_name("argument") {
                    use_leaves(arg, "", src, &mut leaves);
                }
                for (name, path, orig) in leaves {
                    let path = rs_rooted(&path, &mods)
                        .and_then(|p| rs_from_file(&p, depth))
                        .unwrap_or_default();
                    let orig = if name == "*" { "*" } else { &orig };
                    names.push(format!("{path}\x06{orig}"));
                }
            }
            let mark = match names.is_empty() {
                true => String::new(),
                false => format!("\x05{}", b.text(&names.join("\x05"))),
            };
            out.push_str(&mark);
            seen.insert(a.start_byte(), mark);
        }
    }
    out
}

/// Whether a block of `ups` may give a name of the type `t` another meaning than the file does: a
/// `use` there binds it (`use crate::fake as db;` for `db::Pg`), or a statement macro is given it
/// (`mk! { struct Row; }`). Each block is read once, into `seen`.
fn rs_block_hides(
    ups: &[Node<'_>],
    t: Node<'_>,
    src: &[u8],
    seen: &RefCell<HashMap<u32, HashSet<String>>>,
) -> bool {
    let mut names = HashSet::default();
    walk(Some(t), |x| {
        if matches!(x.kind(), "identifier" | "type_identifier") {
            names.insert(node_text(x, src).into_owned());
        }
        true
    });
    let mut seen = seen.borrow_mut();
    ups.iter().filter(|a| a.kind() == "block").any(|a| {
        let hidden = seen
            .entry(a.start_byte())
            .or_insert_with(|| rs_block_names(*a, src));
        names.iter().any(|n| hidden.contains(n))
    })
}

/// The names for [`rs_block_hides`] of the block `a`.
fn rs_block_names(a: Node<'_>, src: &[u8]) -> HashSet<String> {
    let mut out = HashSet::default();
    let mut items = Vec::new();
    a.children(&mut items);
    for s in items {
        if s.kind() == "use_declaration" {
            let mut leaves = Vec::new();
            if let Some(arg) = s.child_by_field_name("argument") {
                use_leaves(arg, "", src, &mut leaves);
            }
            out.extend(leaves.into_iter().map(|(name, ..)| name));
            continue;
        }
        let m = match s.kind() {
            "expression_statement" => s.named_child(0),
            _ => Some(s),
        };
        let Some(m) = m.filter(|m| m.kind() == "macro_invocation") else {
            continue;
        };
        let name = field_text(m, "macro", src);
        let name = name.rsplit("::").next().unwrap_or("");
        if macro_args_are_exprs(name) || macro_binds_nothing(name) {
            continue;
        }
        walk(Some(m), |x| {
            if x.kind() == "token_tree" {
                let mut tokens = Vec::new();
                x.children(&mut tokens);
                let names = tokens.iter().filter(|x| x.kind() == "identifier");
                out.extend(names.map(|x| node_text(*x, src).into_owned()));
            }
            true
        });
    }
    out
}

/// Whether the function `f` is an `async fn`.
fn rs_is_async(f: Node<'_>) -> bool {
    (0..f.child_count())
        .filter_map(|i| f.child(i))
        .filter(|c| c.kind() == "function_modifiers")
        .any(|m| (0..m.child_count()).any(|i| m.child(i).is_some_and(|c| c.kind() == "async")))
}

/// Whether every segment of the path is `crate`, `self` or `super`.
pub(crate) fn rs_root_path(path: &str) -> bool {
    path.split("::")
        .all(|s| matches!(s, "crate" | "self" | "super"))
}

/// What [`rust_mod_decl`] knows of a `mod` from the scope that holds it.
struct ModAt {
    /// The scope is the file.
    top: bool,
    /// The `mod`s around it, outermost first; one cell for the scope. Only a `mod x;` fills it: a
    /// climb for each scope is cubic in the depth of nested `mod`s (#889).
    above: Rc<OnceCell<Vec<String>>>,
    /// The `path = ".."` of the attributes right above it, `cfg_attr` ones included.
    paths: Vec<String>,
}

/// Reads the [`ModAt`] of each `mod` of the scope `parent`, by its start.
fn rust_mods_at(parent: Node<'_>, src: &[u8], out: &mut HashMap<u32, ModAt>) {
    let above = Rc::new(OnceCell::new());
    let top = parent.kind() == "source_file";
    let mut paths = Vec::new();
    let mut items = Vec::new();
    parent.children(&mut items);
    for s in items {
        match s.kind() {
            "attribute_item" => {
                for after in node_text(s, src).split("path").skip(1) {
                    let lit = after
                        .trim_start_matches(gostd::unicode::is_space)
                        .strip_prefix('=')
                        .map(|l| l.trim_start_matches(gostd::unicode::is_space));
                    if let Some(p) = lit
                        .and_then(|l| l.trim_start_matches(['r', '#']).strip_prefix('"'))
                        .and_then(|l| l.split('"').next())
                    {
                        paths.push(format!("={p}"));
                    }
                }
            }
            "line_comment" | "block_comment" => {}
            "mod_item" => {
                let at = ModAt {
                    top,
                    above: above.clone(),
                    paths: std::mem::take(&mut paths),
                };
                out.insert(s.start_byte(), at);
            }
            _ => paths.clear(),
        }
    }
}

/// The names of the `mod`s around `n`, outermost first.
fn rust_mods_above(n: Node<'_>, src: &[u8]) -> Vec<String> {
    let mut above: Vec<String> = climb(n)
        .into_iter()
        .filter(|p| p.kind() == "mod_item")
        .map(|p| field_text(p, "name", src).into_owned())
        .collect();
    above.reverse();
    above
}

/// Records what the `mod` item `n` mounts, as [`Result::rs_mods`]. `seen` keeps what a scope says
/// of its `mod`s: each scope is read once.
fn rust_mod_decl(n: Node<'_>, src: &[u8], seen: &mut HashMap<u32, ModAt>, out: &mut Vec<String>) {
    let at = n.start_byte();
    if !seen.contains_key(&at)
        && let Some(parent) = n.parent()
    {
        rust_mods_at(parent, src, seen);
    }
    let Some(ModAt {
        top,
        above,
        mut paths,
    }) = seen.remove(&at)
    else {
        return;
    };
    let name = field_text(n, "name", src);
    let name = name.strip_prefix("r#").unwrap_or(&name);
    let body = n.child_by_field_name("body").is_some();
    if top && (body || !paths.is_empty()) {
        out.push(format!("!{name}"));
    } else if top {
        out.push(name.to_string());
    } else if !body {
        let above = above.get_or_init(|| rust_mods_above(n, src));
        out.push(match above.is_empty() {
            true => format!("?{name}"),
            false => format!("{}/{name}", above.join("/")),
        });
    }
    out.append(&mut paths);
}

/// What the tokens of a macro (`cfg_if!`) may mount, as [`Result::rs_mods`]: `mod x;` counts as
/// a declaration, `mod x {` as an inline module, and a `#[path]` or `cfg_attr` path as a mount.
/// The `path = ".."` of any other attribute (`#[utoipa::path(..)]`) mounts nothing.
fn rust_macro_mods(t: Node<'_>, src: &[u8], out: &mut Vec<String>) {
    let text = |i: u32| t.child(i).map(|c| node_text(c, src));
    // Whether a `#[path]` or `cfg_attr` path sits above the next `mod`.
    let mut pathed = false;
    for i in 1..t.child_count() {
        if let Some(a) = text(i).filter(|a| a.starts_with('[')) {
            pathed |= a.contains("path");
        }
        if text(i - 1).as_deref() == Some("mod")
            && let Some(name) = t.child(i).filter(|c| c.kind() == "identifier")
        {
            let name = node_text(name, src);
            match text(i + 1).as_deref() {
                Some(";") if !pathed => out.push(format!("~{name}")),
                _ => out.push(format!("!{name}")),
            }
            pathed = false;
        }
        if text(i - 1).as_deref() == Some("cfg_attr")
            && let Some(args) = t.child(i).filter(|c| c.kind() == "token_tree")
        {
            rust_path_tokens(args, src, out);
        }
    }
    if text(0).as_deref() == Some("[") && text(1).as_deref() == Some("path") {
        rust_path_tokens(t, src, out);
    }
}

/// Each `path = ".."` directly in the token tree `t`.
fn rust_path_tokens(t: Node<'_>, src: &[u8], out: &mut Vec<String>) {
    for i in 1..t.child_count() {
        if let (Some(kw), Some(eq), Some(lit)) = (t.child(i - 1), t.child(i), t.child(i + 1))
            && node_text(kw, src) == "path"
            && eq.kind() == "="
            && lit.kind() == "string_literal"
        {
            out.push(format!("={}", node_text(lit, src).trim_matches('"')));
        }
    }
}

/// A call path of only `crate`, `self` and `super`, written under `depth` inline `mod`s, as the
/// path seen from the module of the file; `None` when it names an inline module.
fn file_root(path: &str, depth: usize) -> Option<String> {
    if path.starts_with("crate") {
        return Some("crate".to_string());
    }
    let ups = path.split("::").filter(|s| *s == "super").count();
    Some(match ups.checked_sub(depth)? {
        0 => "self".to_string(),
        n => vec!["super"; n].join("::"),
    })
}

/// Each name that the `use` argument `n` binds, with the first segment of the path it comes by
/// (`Value` and `serde_json` for `use serde_json::Value`). `root` is that segment when an
/// enclosing `{..}` list has one.
fn use_roots(n: Node<'_>, root: Option<&str>, src: &[u8], out: &mut Vec<(String, String)>) {
    let first = |p: Node<'_>| {
        node_text(p, src)
            .split("::")
            .next()
            .unwrap_or("")
            .to_string()
    };
    let first = |p: Node<'_>| rs_head(first(p));
    let root_of = |n: Node<'_>| {
        root.map(str::to_string)
            .or_else(|| n.child_by_field_name("path").map(first))
    };
    match n.kind() {
        "identifier" => {
            if let Some(r) = root {
                out.push((node_text(n, src).into_owned(), r.to_string()));
            }
        }
        "scoped_identifier" => {
            if let (Some(name), Some(r)) = (n.child_by_field_name("name"), root_of(n)) {
                out.push((node_text(name, src).into_owned(), r));
            }
        }
        "use_as_clause" => {
            if let (Some(alias), Some(r)) = (n.child_by_field_name("alias"), root_of(n)) {
                out.push((node_text(alias, src).into_owned(), r));
            }
        }
        "scoped_use_list" => {
            if let (Some(list), Some(r)) = (n.child_by_field_name("list"), root_of(n)) {
                use_roots(list, Some(&r), src, out);
            }
        }
        "use_list" => {
            for i in 0..n.named_child_count() {
                if let Some(c) = n.named_child(i) {
                    use_roots(c, root, src, out);
                }
            }
        }
        _ => {}
    }
}

/// The names that the `use` argument `n` binds: the last segment of a path, the alias of
/// `as`, and each item of a `{..}` list. A glob binds none that the file can name.
fn use_names(n: Option<Node<'_>>, src: &[u8], out: &mut HashSet<String>) {
    let Some(n) = n else { return };
    match n.kind() {
        "identifier" => {
            out.insert(node_text(n, src).into_owned());
        }
        "scoped_identifier" => use_names(n.child_by_field_name("name"), src, out),
        "use_as_clause" => use_names(n.child_by_field_name("alias"), src, out),
        "scoped_use_list" => use_names(n.child_by_field_name("list"), src, out),
        "use_list" => {
            for i in 0..n.named_child_count() {
                use_names(n.named_child(i), src, out);
            }
        }
        _ => {}
    }
}

/// Adds to `out` each name that an identifier under `n` can bind: not a field (`q.p`), and not the
/// head of `p.m()`, `p(..)` or `p::X`, which only reads it.
fn rust_names(n: Node<'_>, src: &[u8], out: &mut HashSet<String>) {
    if n.kind() == "identifier" {
        out.insert(node_text(n, src).into_owned());
    }
    let mut kids = Vec::new();
    n.children(&mut kids);
    for (i, c) in kids.iter().enumerate() {
        if c.kind() != "identifier" {
            rust_names(*c, src, out);
            continue;
        }
        let read = i > 0 && kids[i - 1].kind() == "."
            || kids.get(i + 1).is_some_and(|x| {
                matches!(x.kind(), "." | "::")
                    || x.kind() == "token_tree" && src.get(x.start_byte() as usize) == Some(&b'(')
            });
        if !read {
            out.insert(node_text(*c, src).trim_start_matches("r#").to_string());
        }
    }
}

/// Macros that take expressions or a pattern of their own and bind nothing for the caller.
fn macro_binds_nothing(name: &str) -> bool {
    name.ends_with("_span")
        || matches!(
            name,
            "matches" | "bail" | "ensure" | "anyhow" | "eyre" | "json"
        )
}

/// Whether the pattern `n` binds `name`. A path (`parse::K`), a type and the type of a
/// `Some(x)` or `S { .. }` pattern name no binding.
fn rust_pat_binds(n: Option<Node<'_>>, name: &str, src: &[u8]) -> bool {
    rust_pat_any(n, src, &mut |b| b == name)
}

/// Whether `f` holds for a name that the pattern `n` binds; it is not asked after the first.
/// The stack is a `Vec`: a deep pattern must not overflow the one of the thread (#889).
fn rust_pat_any(n: Option<Node<'_>>, src: &[u8], f: &mut dyn FnMut(&str) -> bool) -> bool {
    let mut todo: Vec<Node<'_>> = n.into_iter().collect();
    while let Some(n) = todo.pop() {
        match n.kind() {
            "identifier" | "shorthand_field_identifier" => {
                if f(node_text(n, src).trim_start_matches("r#")) {
                    return true;
                }
            }
            "scoped_identifier"
            | "scoped_type_identifier"
            | "generic_type"
            | "type_identifier"
            | "primitive_type"
            | "attribute_item"
            | "lifetime"
            | "self_parameter" => {}
            _ => {
                // The type of a `Some(x)` pattern and the guard of a `match` arm bind nothing.
                let skip = [
                    n.child_by_field_name("type"),
                    n.child_by_field_name("condition"),
                ];
                todo.extend(
                    (0..n.child_count())
                        .rev()
                        .filter_map(|i| n.child(i))
                        .filter(|c| !skip.iter().flatten().any(|t| same(*t, *c))),
                );
            }
        }
    }
    false
}

/// Whether a parameter list binds `name`: the pattern of each parameter, never its type.
fn rust_params_bind(ps: Option<Node<'_>>, name: &str, src: &[u8]) -> bool {
    let Some(ps) = ps else { return false };
    (0..ps.child_count())
        .filter_map(|i| ps.child(i))
        .any(|p| match p.kind() {
            "parameter" => rust_pat_binds(p.child_by_field_name("pattern"), name, src),
            _ => rust_pat_binds(Some(p), name, src),
        })
}

/// Whether the call `c` sits in the scope of a binding of `name`: a parameter of the function or
/// of an enclosing closure, an earlier `let` of an enclosing block, or the pattern of an
/// enclosing `match` arm, `for` loop, `if let` or `while let`; and a nested `fn` of an enclosing block.
fn same(a: Node<'_>, b: Node<'_>) -> bool {
    a.start_byte() == b.start_byte() && a.end_byte() == b.end_byte() && a.kind() == b.kind()
}

fn rust_bound(
    c: Node<'_>,
    ups: &[Node<'_>],
    name: &str,
    src: &[u8],
    seen: &mut HashMap<u32, HashMap<String, u32>>,
) -> bool {
    let mut prev = c;
    for &a in ups {
        let hit = match a.kind() {
            "function_item" => {
                return rust_params_bind(a.child_by_field_name("parameters"), name, src);
            }
            "closure_expression" => {
                rust_params_bind(a.child_by_field_name("parameters"), name, src)
            }
            // An item of the block (a nested `fn`) is visible in the whole block.
            // Each block is read once, into `seen`.
            "block" => seen
                .entry(a.start_byte())
                .or_insert_with(|| rust_block_binds(a, src))
                .get(name)
                .is_some_and(|from| *from <= prev.start_byte()),
            "match_arm" | "for_expression" => {
                let field = if a.kind() == "match_arm" {
                    "value"
                } else {
                    "body"
                };
                let body = a.child_by_field_name(field);
                body.is_some_and(|b| same(b, prev))
                    && rust_pat_binds(a.child_by_field_name("pattern"), name, src)
            }
            "if_expression" | "while_expression" => {
                let body = a
                    .child_by_field_name("consequence")
                    .or(a.child_by_field_name("body"));
                body.is_some_and(|b| same(b, prev)) && {
                    let mut found = false;
                    walk(a.child_by_field_name("condition"), |n| {
                        if n.kind() == "let_condition"
                            && rust_pat_binds(n.child_by_field_name("pattern"), name, src)
                        {
                            found = true;
                        }
                        !found
                    });
                    found
                }
            }
            _ => false,
        };
        if hit {
            return true;
        }
        prev = a;
    }
    false
}

/// Each name that a `let`, a constant, a nested `fn` or one of an `extern` block of the block `a` binds, to the byte it is bound from.
fn rust_block_binds(a: Node<'_>, src: &[u8]) -> HashMap<String, u32> {
    let mut out = HashMap::default();
    let mut items = Vec::new();
    a.children(&mut items);
    for s in items {
        match s.kind() {
            "function_item" | "const_item" | "static_item" => {
                out.insert(field_text(s, "name", src).into_owned(), 0);
            }
            "foreign_mod_item" => {
                if let Some(b) = s.child_by_field_name("body") {
                    let items = (0..b.named_child_count()).filter_map(|i| b.named_child(i));
                    out.extend(items.map(|x| (field_text(x, "name", src).into_owned(), 0)));
                }
            }
            "let_declaration" => {
                rust_pat_any(s.child_by_field_name("pattern"), src, &mut |b| {
                    out.entry(b.to_string()).or_insert(s.end_byte());
                    false
                });
            }
            _ => {}
        }
    }
    out
}

/// The scope of an item of a file or an inline `mod`: the start of the file or of the `mod` body.
/// None for an item of any other block.
fn field_scope(n: Node<'_>) -> Option<u32> {
    let p = n.parent()?;
    match p.kind() {
        "source_file" => Some(p.start_byte()),
        "declaration_list" if p.parent()?.kind() == "mod_item" => Some(p.start_byte()),
        _ => None,
    }
}

/// Counts the declarations of each type name under `n`: struct, enum, union, trait and `type`.
/// An associated `type` of an `impl` or a `trait` goes to `associated`: it counts only for a name
/// that the file declares no other way.
fn count_type_decls(
    n: Node<'_>,
    src: &[u8],
    out: &mut HashMap<String, usize>,
    associated: &mut HashMap<String, usize>,
) {
    if matches!(
        n.kind(),
        "struct_item" | "enum_item" | "union_item" | "trait_item" | "type_item"
    ) {
        let in_item = || {
            n.parent()
                .and_then(|p| p.parent())
                .is_some_and(|p| matches!(p.kind(), "impl_item" | "trait_item"))
        };
        let at = if n.kind() == "type_item" && in_item() {
            &mut *associated
        } else {
            &mut *out
        };
        *at.entry(field_text(n, "name", src).into_owned())
            .or_default() += 1;
    }
    for i in 0..n.child_count() {
        if let Some(c) = n.child(i) {
            count_type_decls(c, src, out, associated);
        }
    }
}

/// Bounds that bring no method a call on the parameter could mean instead of the corpus trait's.
const RS_PLAIN_BOUNDS: [&str; 28] = [
    "Send",
    "Sync",
    "Sized",
    "Unpin",
    "Copy",
    "Clone",
    "Debug",
    "Display",
    "Default",
    "Eq",
    "PartialEq",
    "PartialOrd",
    "Hash",
    "Any",
    "Drop",
    "UnwindSafe",
    "RefUnwindSafe",
    "From",
    "TryFrom",
    "AsRef",
    "AsMut",
    "Borrow",
    "Fn",
    "FnMut",
    "FnOnce",
    "Serialize",
    "Deserialize",
    "DeserializeOwned",
];

/// Whether the bound `b` is one of [`RS_PLAIN_BOUNDS`]: bare, or under `std`, `core`, `alloc`
/// or `serde`. `traits::Debug` is another trait.
fn rs_plain_bound(b: Node<'_>, src: &[u8]) -> bool {
    // `Fn(u8)` and `AsRef<str>` are named by their base.
    let text = node_text(b, src);
    let mut written = &*text;
    // `for<'a> Fn(&'a str)`
    if let Some(bound) = written.strip_prefix("for<") {
        written = bound
            .split_once('>')
            .map_or("", |(_, t)| t.trim_ascii_start());
    }
    let base = written.split(['<', '(', ' ']).next().unwrap_or("");
    let (path, last) = base.rsplit_once("::").unwrap_or(("", base));
    let root = path
        .trim_start_matches(':')
        .split("::")
        .next()
        .unwrap_or("");
    matches!(root, "" | "std" | "core" | "alloc" | "serde") && RS_PLAIN_BOUNDS.contains(&last)
}

/// The type a struct field is declared with, as far as a call through the field reaches it: a
/// type of the corpus, through `&`, `Box`, `Rc` and `Arc` (they deref to it) and `dyn Trait`.
/// `local` holds the names that are known to name a type of the corpus: the types the file
/// declares and the names it imports with `use crate::`, `use self::` or `use super::`.
/// `None` for what a call through the field does not reach: a type parameter of the struct, a
/// name that is neither (a prelude, `std` or external crate type: it can share its name with a
/// type of the corpus), `impl Trait`, a scoped path (it can name a namesake of the type the file
/// declares), a tuple, an array, a function type.
fn field_type_name(
    t: Node<'_>,
    tparams: &HashSet<String>,
    local: &dyn Names,
    src: &[u8],
) -> Option<String> {
    let user = |n: &str| !tparams.contains(n) && local.has(n);
    match t.kind() {
        "type_identifier" => {
            let n = node_text(t, src);
            user(&n).then(|| n.into_owned())
        }
        "reference_type" => field_type_name(t.child_by_field_name("type")?, tparams, local, src),
        "scoped_type_identifier" => {
            let path = field_text(t, "path", src);
            let name = field_text(t, "name", src);
            let head = path.split("::").next().unwrap_or("");
            let other = rs_std_path(&path)
                || head == "serde" && RS_PLAIN_BOUNDS.contains(&&*name)
                // `T::Item`, `Self::Output` and `Vec<u8>::Item` name no module.
                || head == "Self"
                || tparams.contains(head)
                || path.contains('<');
            (!other).then(|| format!("{path}\x01{name}"))
        }
        "generic_type" => {
            let base = t.child_by_field_name("type")?;
            // `Box` or `std::sync::Arc`: a pointer that derefs to its argument.
            let wrapper = match base.kind() {
                "type_identifier" => node_text(base, src),
                "scoped_type_identifier"
                    if matches!(
                        node_text(base.child_by_field_name("path")?, src)
                            .split("::")
                            .next(),
                        Some("std" | "alloc" | "core")
                    ) || node_text(base.child_by_field_name("path")?, src) == "parking_lot"
                        && rs_lot_guard(&field_text(base, "name", src)) =>
                {
                    field_text(base, "name", src)
                }
                _ => Cow::Borrowed(""),
            };
            if RS_DEREF_TYPES.contains(&&*wrapper) && !local.has(&wrapper) {
                let args = t.child_by_field_name("type_arguments")?;
                let first = (0..args.named_child_count())
                    .filter_map(|i| args.named_child(i))
                    .find(|a| a.kind() != "lifetime")?;
                field_type_name(first, tparams, local, src)
            } else {
                field_type_name(base, tparams, local, src)
            }
        }
        "dynamic_type" | "abstract_type" => {
            field_type_name(t.child_by_field_name("trait")?, tparams, local, src)
        }
        "bounded_type" => {
            // `dyn A + Send`: the one trait, beside markers only.
            let mut found = None;
            let mut parts = vec![t];
            while let Some(p) = parts.pop() {
                match p.kind() {
                    "bounded_type" => {
                        for i in 0..p.named_child_count() {
                            parts.push(p.named_child(i)?);
                        }
                    }
                    "lifetime" | "removed_trait_bound" | "line_comment" | "block_comment" => {}
                    _ => match field_type_name(p, tparams, local, src) {
                        Some(n) => {
                            if found.is_some() {
                                return None;
                            }
                            found = Some(n);
                        }
                        None if rs_plain_bound(p, src) => {}
                        None => return None,
                    },
                }
            }
            found
        }
        _ => None,
    }
}

/// The expression `v` without the parentheses and the `&` around it.
fn rs_bare_value(mut v: Node<'_>) -> Node<'_> {
    loop {
        let inner = match v.kind() {
            "parenthesized_expression" => v.named_child(0),
            "reference_expression" => v.child_by_field_name("value"),
            _ => None,
        };
        let Some(x) = inner else { return v };
        v = x;
    }
}

/// The type of the receiver of the callee `f` (`x.m`) when `x` is a typed name of `func` itself,
/// a struct literal or a call there.
fn local_type<'l>(
    locals: &'l HashMap<String, String>,
    f: Node<'_>,
    ups: &[Node<'_>],
    func: Option<Node<'_>>,
    src: &[u8],
) -> Option<&'l String> {
    let x = f.child_by_field_name("value")?;
    let t = match x.kind() {
        "identifier" => locals.get(&*node_text(x, src)).filter(|t| !t.is_empty())?,
        _ => locals.get(&format!("@{}", x.end_byte()))?,
    };
    let of = ups.iter().find(|n| n.kind() == "function_item");
    (of == func.as_ref()).then_some(t)
}

/// Whether the type path `path`, written under `depth` inline `mod`s of `file`, names a type of
/// that file: `self::T`, `super::T` out of exactly those mods, `crate::<the module of file>::T`.
fn rs_own_path(path: &str, file: &str, depth: usize) -> bool {
    let Some((head, _)) = path.rsplit_once("::") else {
        return true;
    };
    if head == "self" || head == vec!["super"; depth.max(1)].join("::") && depth > 0 {
        return true;
    }
    let file = crate::langfamily::native_name(file);
    let rel = file.rsplit_once("src/").map_or(&*file, |(_, r)| r);
    let module = rel
        .trim_end_matches(".rs")
        .trim_end_matches("/mod")
        .replace('/', "::");
    head == format!("crate::{module}") || head == "crate" && matches!(&*module, "lib" | "main")
}

/// The start bytes of the items of the file `root` under no `cfg`: none from an attribute right
/// above them, none from an inner one of the file.
fn rs_no_cfg_items(root: Node<'_>, src: &[u8]) -> HashSet<u32> {
    let mut items = Vec::new();
    root.children(&mut items);
    let mut out = HashSet::default();
    let mut cfg = false;
    for c in items {
        match c.kind() {
            "attribute_item" => cfg |= rs_names_cfg(c, src),
            "inner_attribute_item" if rs_names_cfg(c, src) => return HashSet::default(),
            "line_comment" | "block_comment" => {}
            _ => {
                if !std::mem::take(&mut cfg) {
                    out.insert(c.start_byte());
                }
            }
        }
    }
    out
}

/// Whether the child of a type parameter or argument list is one of them.
fn rs_argument(n: Node<'_>) -> bool {
    !matches!(
        n.kind(),
        "lifetime" | "line_comment" | "block_comment" | "attribute_item"
    )
}

/// Methods that the guard of a lock answers itself.
const RS_GUARD_METHODS: [&str; 9] = [
    "to_string",
    "into",
    "try_into",
    "borrow",
    "borrow_mut",
    "deref",
    "deref_mut",
    "type_id",
    "downgrade",
];

/// The `std` types that deref to their argument: a method call goes through them.
pub(crate) const RS_DEREF_TYPES: [&str; 10] = [
    "Arc",
    "Rc",
    "Box",
    "MutexGuard",
    "RwLockReadGuard",
    "RwLockWriteGuard",
    "Ref",
    "RefMut",
    "Cow",
    "LazyLock",
];

/// Whether `name` is a lock guard that `parking_lot` shares with `std`.
fn rs_lot_guard(name: &str) -> bool {
    matches!(name, "MutexGuard" | "RwLockReadGuard" | "RwLockWriteGuard")
}

/// What is behind the `&` or the pointer of [`RS_DEREF_TYPES`] that `t` is.
fn rs_behind<'t>(t: Node<'t>, src: &[u8]) -> Option<Node<'t>> {
    match t.kind() {
        "reference_type" => t.child_by_field_name("type"),
        "generic_type" if rs_wrapped(t, src) => {
            let args = t.child_by_field_name("type_arguments")?;
            (0..args.named_child_count())
                .filter_map(|i| args.named_child(i))
                .find(|a| a.kind() != "lifetime")
        }
        _ => None,
    }
}

/// Whether the calls, `await`s and `?`s of `ops`, from the field on, take off exactly the layers:
/// `m`/`M` a `std` `Mutex`/`RwLock`, `p`/`P` a `parking_lot` one, `t`/`T` a `tokio` one, `o` an
/// `Option`.
fn rs_opens(layers: &str, ops: &[String]) -> bool {
    let mut ops = ops.iter().map(String::as_str).peekable();
    let taken = |op: Option<&str>| matches!(op, Some("unwrap" | "expect" | "unwrap_or_else" | "?"));
    for layer in layers.chars() {
        let ok = match layer {
            'm' | 'p' | 't' => ops.next() == Some("lock"),
            'M' | 'P' | 'T' => matches!(ops.next(), Some("read" | "write")),
            _ => {
                ops.next_if(|op| matches!(*op, "as_ref" | "as_mut" | "take"));
                taken(ops.next())
            }
        };
        let ok = ok
            && match layer {
                'm' | 'M' => taken(ops.next()),
                't' | 'T' => ops.next() == Some("await"),
                _ => true,
            };
        if !ok {
            return false;
        }
    }
    ops.next().is_none()
}

/// Each type parameter that the items declare to its bounds, `<R: Repo>` and `where R: Repo`. A
/// `where` clause of any other type (`where Pg: Other`) renames nothing.
fn rs_bounds<'t>(items: &[Option<Node<'t>>], src: &[u8]) -> HashMap<String, Vec<Node<'t>>> {
    let mut bounds: HashMap<String, Vec<Node<'t>>> = HashMap::default();
    for kind in ["type_parameters", "where_clause"] {
        for g in items.iter().flatten() {
            for l in (0..g.named_child_count()).filter_map(|i| g.named_child(i)) {
                if l.kind() != kind {
                    continue;
                }
                for p in (0..l.named_child_count()).filter_map(|i| l.named_child(i)) {
                    let Some(name) = p
                        .child_by_field_name("name")
                        .or(p.child_by_field_name("left"))
                    else {
                        continue;
                    };
                    let name = node_text(name, src).into_owned();
                    if kind == "type_parameters" {
                        bounds.entry(name.clone()).or_default();
                    }
                    if let Some(b) = bounds.get_mut(&name)
                        && let Some(bs) = p.child_by_field_name("bounds")
                    {
                        b.extend((0..bs.named_child_count()).filter_map(|i| bs.named_child(i)));
                    }
                }
            }
        }
    }
    bounds
}

/// The `self` of the method `m`: `n` for none, `r` for `&self`, `m` for `&mut self`, `v` by value.
fn rust_self_kind(m: Node<'_>, src: &[u8]) -> char {
    let Some(ps) = m.child_by_field_name("parameters") else {
        return 'n';
    };
    for p in (0..ps.named_child_count()).filter_map(|i| ps.named_child(i)) {
        let ty = match p.kind() {
            "self_parameter" => node_text(p, src),
            "parameter"
                if p.child_by_field_name("pattern")
                    .is_some_and(|x| node_text(x, src) == "self") =>
            {
                match p.child_by_field_name("type") {
                    Some(t) => node_text(t, src),
                    None => continue,
                }
            }
            _ => continue,
        };
        return match ty.strip_prefix('&') {
            // `&'a mut self`: the lifetime sits before `mut`.
            Some(r) if r.split([' ', '\t', '\n']).any(|w| w == "mut") => 'm',
            Some(_) => 'r',
            None => 'v',
        };
    }
    'n'
}

/// Names that `Arc`, `Rc` and `Box`, or a trait they implement, answer themselves: a call of one
/// through a typed receiver may not reach the type inside.
pub(crate) const RS_POINTER_METHODS: [&str; 19] = [
    "to_string",
    "clone",
    "clone_from",
    "clone_into",
    "as_ref",
    "as_mut",
    "borrow",
    "borrow_mut",
    "deref",
    "deref_mut",
    "downcast",
    "eq",
    "cmp",
    "partial_cmp",
    "hash",
    "into",
    "to_owned",
    "into_owned",
    "to_mut",
];

/// Whether a receiver of the type `t` is an `Arc`, `Rc` or `Box`, or a reference to one. One in
/// a type argument (`Pool<Arc<T>>`) is not.
fn rs_wrapped(mut t: Node<'_>, src: &[u8]) -> bool {
    while t.kind() == "reference_type" {
        let Some(inner) = t.child_by_field_name("type") else {
            return false;
        };
        t = inner;
    }
    t.kind() == "generic_type"
        && field_text(t, "type", src)
            .rsplit("::")
            .next()
            .is_some_and(|n| RS_DEREF_TYPES.contains(&n))
}

/// A pointer (`Arc`, `Rc`, `Box`) is among the wrappers of a receiver.
pub(crate) const RS_POINTER: u8 = 1;
/// Another type of [`RS_DEREF_TYPES`] is among them.
pub(crate) const RS_OTHER_DEREF: u8 = 2;

/// The kinds of the wrappers that a receiver of the type `t` derefs through.
fn rs_wrappers(mut t: Node<'_>, src: &[u8]) -> u8 {
    let mut kinds = 0;
    loop {
        if t.kind() == "generic_type" && rs_wrapped(t, src) {
            let name = field_text(t, "type", src);
            kinds |= match name.rsplit("::").next() {
                Some("Arc" | "Rc" | "Box") => RS_POINTER,
                _ => RS_OTHER_DEREF,
            };
        }
        let Some(inner) = rs_behind(t, src) else {
            return kinds;
        };
        t = inner;
    }
}

/// The wrapper kinds of the receiver key `key`, and the key without their mark: `\x02` for a
/// pointer, `\x02\x0e` for another wrapper, `\x02\x0f` for both.
pub(crate) fn rs_unmark(key: &str) -> (u8, &str) {
    let Some(rest) = key.strip_prefix('\x02') else {
        return (0, key);
    };
    if let Some(rest) = rest.strip_prefix('\x0e') {
        (RS_OTHER_DEREF, rest)
    } else if let Some(rest) = rest.strip_prefix('\x0f') {
        (RS_POINTER | RS_OTHER_DEREF, rest)
    } else {
        (RS_POINTER, rest)
    }
}

/// `key` with the wrapper kinds `kinds` added to its mark. A key that names no type stays.
fn rs_mark(kinds: u8, key: &str) -> String {
    let (old, bare) = rs_unmark(key);
    let mark = match kinds | old {
        _ if bare.is_empty() => return key.to_string(),
        0 => "",
        RS_POINTER => "\x02",
        RS_OTHER_DEREF => "\x02\x0e",
        _ => "\x02\x0f",
    };
    format!("{mark}{bare}")
}

/// Whether the method `m` of an `impl Tr for ty` calls `name` of `self` again: `self.name()`,
/// `ty::name(self)`. Unless it is a recursion, `ty` then has a method of that name of its own,
/// which `rustc` takes before the trait's.
fn rs_delegates(m: Node<'_>, ty: &str, name: &str, src: &[u8]) -> bool {
    let is_self = |x: Node<'_>| {
        node_text(x, src)
            .trim_start_matches(['(', '&', '*'])
            .trim_end_matches(')')
            == "self"
    };
    let mut hit = false;
    walk(m.child_by_field_name("body"), |c| {
        if c.kind() == "call_expression"
            && let Some(f) = c.child_by_field_name("function")
        {
            hit |= match f.kind() {
                "field_expression" => {
                    field_text(f, "field", src) == name
                        && f.child_by_field_name("value").is_some_and(is_self)
                }
                "scoped_identifier" => {
                    let path = field_text(f, "path", src);
                    let last = path.split('<').next().unwrap_or("").rsplit("::").next();
                    field_text(f, "name", src) == name
                        && (last == Some(ty) || path == "Self")
                        && c.child_by_field_name("arguments")
                            .and_then(|a| a.named_child(0))
                            .is_some_and(is_self)
                }
                _ => false,
            };
        }
        !hit
    });
    hit
}

/// Whether a node with the [`climb`] `ups` sits inside an `impl` or a trait declared within
/// `body`: there `self` is another type than the one of the method that holds `body`.
fn nested_impl(ups: &[Node<'_>], body: Node<'_>) -> bool {
    (ups.iter().take_while(|x| **x != body)).any(|x| matches!(x.kind(), "impl_item" | "trait_item"))
}

/// What a file or an inline `mod` can name, for the types of fields, parameters and `let`s.
#[derive(Default)]
struct Scope {
    /// An imported name to the module path it comes from (`crate::a`), with `\x01` and its name
    /// there when an `as` renames it.
    imports: HashMap<String, String>,
    /// The types it declares.
    decls: HashSet<String>,
    /// The paths it globs from this crate, `|` between them; empty when one of them is not certain.
    /// A long list is a mark, `?*` and a digest, of its `.G` fact.
    globs: String,
    /// One of them is `self` or starts at `crate`.
    file_globs: bool,
    /// The names that any `use` of it binds.
    bound: HashSet<String>,
    /// Its child `mod`s.
    mods: HashSet<String>,
}

/// A set of type names.
trait Names {
    fn has(&self, name: &str) -> bool;
}

impl Names for HashSet<String> {
    fn has(&self, name: &str) -> bool {
        self.contains(name)
    }
}

/// The type names that code in `scope` can write: what the scope declares or imports, and `more`.
/// A view, not a copy: n functions beside n types would else copy n² names (#851).
#[derive(Clone)]
struct Known<'s> {
    scope: &'s Scope,
    more: HashSet<String>,
}

impl<'s> Known<'s> {
    fn new(scope: &'s Scope) -> Self {
        Known {
            scope,
            more: HashSet::default(),
        }
    }
}

impl Names for Known<'_> {
    fn has(&self, name: &str) -> bool {
        self.more.contains(name)
            || self.scope.decls.contains(name)
            || self.scope.imports.contains_key(name)
    }
}

/// Go `builder` plus the fields `rust.go` adds to it.
struct Ex<'a> {
    b: Builder,
    src: &'a [u8],
    /// Go `rsLocal`: the struct, enum and trait names of the file.
    local: HashSet<String>,
    /// The ids the type names of the file stub to (`make_id(file, name)`).
    stub_ids: HashSet<String>,
    /// Go `rsTParams`: the type parameters in scope.
    tparams: HashSet<String>,
    /// The names that a `use` of the file binds, whatever the module that holds it, each with
    /// the module path of a `crate::`, `self::` or `super::` import; empty for any other import,
    /// and for two imports of the name. Only a `use` at the top of the file counts.
    used: HashMap<String, String>,
    /// The names that a `use` at the top of the file binds, each with the first segment of its
    /// path (`serde_json` for `use serde_json::Value`); empty for two imports of the name.
    roots: HashMap<String, String>,
    /// The inline `mod`s that enclose the item being walked.
    mods: Vec<String>,
    /// `Struct\0field` to the name of the type the field is declared with, for `self.field.m()`
    /// calls. A struct declared twice with different types for a field clears it.
    field_types: HashMap<String, String>,
    /// The items of the file under no `cfg` ([`rs_no_cfg_items`]).
    no_cfg_items: HashSet<u32>,
    /// How often the file declares each type name, in any scope and as any kind.
    type_decls: HashMap<String, usize>,
    /// The types the file declares at its top.
    top_decls: HashSet<String>,
    /// The scope of the impl being walked, when its self type may be typed by the field table.
    impl_scope: Option<u32>,
    /// `scope\0Struct\0field` of a field behind locks or an `Option` to those layers (see
    /// [`rs_opens`]) and the key of the type inside.
    layered: HashMap<String, (String, String)>,
    /// A scope's first byte to its [`rs_near_uses`] entries.
    near_uses: HashMap<u32, String>,
    /// See [`use_in_scope`].
    uses_in: UsesIn,
    /// See [`rs_block_hides`].
    block_names: RefCell<HashMap<u32, HashSet<String>>>,
    /// A block's first byte to its [`rust_block_binds`].
    bound_in: RefCell<HashMap<u32, HashMap<String, u32>>>,
    /// `scope\0Struct\0field` of a field of a type parameter to the place of the parameter, and
    /// whether an `Arc`, `Rc` or `Box` holds it.
    generic_fields: HashMap<String, (usize, u8, String)>,
    /// What each field of the table was declared as: one declared twice differently (`cfg`)
    /// has no type.
    declared: HashMap<String, String>,
    /// The type each type argument of the impl being walked stands for; empty when not certain.
    impl_args: Vec<String>,
    /// The key of the self type of the impl being walked, when another file declares it.
    impl_owner: Option<String>,
    /// Each file or inline `mod` scope to the names it imports from this crate and the types it
    /// declares.
    scopes: HashMap<u32, Scope>,
    /// How many inline `mod` bodies enclose the item being walked.
    mod_depth: u32,
}

impl Ex<'_> {
    /// Go `rustTypeRefs`: a reference from `id` to the types `t` names and to its generic
    /// arguments. `rel` applies to the outermost name only: a supertrait is inherited, what it
    /// takes as arguments is referenced. A primitive, a prelude name and a type parameter
    /// name no type.
    fn rust_type_refs(&mut self, id: &str, t: Option<Node<'_>>, rel: &str) {
        let Some(t) = t else { return };
        let src = self.src;
        match t.kind() {
            "primitive_type" => {}
            "type_identifier" => self.rust_ref(id, &node_text(t, src), rel, line(t), true),
            // D-201: the last segment of any path names a type, `Self::Output`, `T::Item`,
            // `<T as Tr>::X` and `::c_char` included (upstream `_rust_collect_type_refs`).
            "scoped_type_identifier" => {
                let text = node_text(t, src);
                let last = text.rsplit("::").next().unwrap_or_default();
                self.rust_ref(id, last, rel, line(t), false);
            }
            // `for<'a> Tr<&'a X>`: the bound is the trait, so the outer relation stays.
            "higher_ranked_trait_bound" => {
                self.rust_type_refs(id, t.child_by_field_name("type"), rel)
            }
            "generic_type" => {
                self.rust_type_refs(id, t.child_by_field_name("type"), rel);
                self.rust_type_refs(id, t.child_by_field_name("type_arguments"), "references");
            }
            "ordered_field_declaration_list" => {
                // A tuple field is a type, a path, a reference, a tuple or an array.
                for i in 0..t.named_child_count() {
                    let Some(c) = t.named_child(i) else { continue };
                    if matches!(
                        c.kind(),
                        "type_identifier"
                            | "generic_type"
                            | "scoped_type_identifier"
                            | "reference_type"
                            | "tuple_type"
                            | "array_type"
                    ) {
                        self.rust_type_refs(id, Some(c), "references");
                    }
                }
            }
            // `Item = X` names the associated type, not a type.
            "type_binding" => self.rust_type_refs(id, t.child_by_field_name("type"), "references"),
            _ => {
                for i in 0..t.named_child_count() {
                    self.rust_type_refs(id, t.named_child(i), "references");
                }
            }
        }
    }

    /// `plain`: the name is written bare, so a `use` of the file may bring it in.
    fn rust_ref(&mut self, id: &str, name: &str, rel: &str, loc: Loc, plain: bool) {
        // A type parameter is a bare name: `tree::Node` is a real type even beside `<Node>`.
        if !(plain && self.tparams.contains(name))
            && (!rust_builtin(name) || self.local.contains(name))
        {
            let n = self.b.res.type_refs.len();
            self.b.ref_(id, name, rel, false, loc);
            // graphify-rs-0gc.5: the resolver binds it by the crate the path of the `use` starts
            // in. A `use` of the file does not reach into an inline module.
            if plain
                && self.mod_depth == 0
                && let Some(root) = self.roots.get(name).filter(|r| !r.is_empty()).cloned()
                && let Some(t) = self.b.res.type_refs.get_mut(n)
            {
                t.qual = root.into();
            }
        }
    }

    /// Go `rustSignature`: the types the parameters and result of `fn_node` name.
    fn rust_signature(&mut self, id: &str, fn_node: Node<'_>) {
        let new = rust_t_params(
            fn_node.child_by_field_name("type_parameters"),
            &self.tparams,
            self.src,
        );
        let outer = std::mem::replace(&mut self.tparams, new);
        if let Some(ps) = fn_node.child_by_field_name("parameters") {
            for i in 0..ps.named_child_count() {
                if let Some(p) = ps.named_child(i)
                    && p.kind() == "parameter"
                {
                    self.rust_type_refs(id, p.child_by_field_name("type"), "references");
                }
            }
        }
        self.rust_type_refs(id, fn_node.child_by_field_name("return_type"), "references");
        self.tparams = outer;
    }

    /// Go `rustItems`: each item directly under `n` (a source_file or a mod's declaration_list),
    /// recursing into nested modules.
    fn rust_items(&mut self, n: Node<'_>) {
        for i in 0..n.child_count() {
            let Some(c) = n.child(i) else { continue };
            match c.kind() {
                "function_item" | "function_signature_item" => self.rust_func(c),
                // D-197: upstream's walk descends into an ERROR node and an `extern` block.
                "ERROR" => self.rust_items(c),
                "foreign_mod_item" => {
                    if let Some(body) = c.child_by_field_name("body") {
                        self.rust_items(body);
                    }
                }
                "struct_item" | "enum_item" | "union_item" | "trait_item" | "type_item" => {
                    self.rust_type(c)
                }
                "impl_item" => self.rust_impl(c),
                "use_declaration" => self.rust_use(c),
                "mod_item" => {
                    if let Some(body) = c.child_by_field_name("body") {
                        self.mod_depth += 1;
                        self.mods.push(field_text(c, "name", self.src).into_owned());
                        self.rust_items(body);
                        self.mods.pop();
                        self.mod_depth -= 1;
                    } else {
                        let name = field_text(c, "name", self.src);
                        if !name.is_empty() {
                            // `mod x;` loads x.rs, so the file depends on it.
                            self.b.imp(&format!("self::{name}"), line(c));
                            // D-181: upstream makes no import edge for `mod x;`.
                            if let Some(imp) = self.b.res.imps.last_mut() {
                                imp.up = vec![String::new()];
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// A second walk of the items for the nodes that must not take the id of a function or a
    /// type: `const` and `static` items, and the associated consts of an impl or a trait.
    fn rust_late(&mut self, n: Node<'_>, pass: u8) {
        for i in 0..n.child_count() {
            let Some(c) = n.child(i) else { continue };
            match c.kind() {
                "const_item" | "static_item" if pass == 0 => self.rust_const(c, None),
                // `extern "C" { static ERRNO: i32; }`
                "foreign_mod_item" => {
                    if let Some(body) = c.child_by_field_name("body") {
                        self.rust_late(body, pass);
                    }
                }
                "impl_item" | "trait_item" if pass == 0 => self.rust_late_members(c),
                "enum_item" if pass == 1 => self.rust_variants(c),
                "struct_item" | "union_item" if pass == 2 => self.rust_fields(c),
                "mod_item" => {
                    if let Some(body) = c.child_by_field_name("body") {
                        self.rust_late(body, pass);
                    }
                }
                _ => {}
            }
        }
    }

    /// Upstream `enum_variant`: a node per variant and a `case_of` edge from the enum.
    fn rust_variants(&mut self, n: Node<'_>) {
        let name = field_text(n, "name", self.src);
        let Some(body) = n.child_by_field_name("body") else {
            return;
        };
        if name.is_empty() {
            return;
        }
        let enum_id = self.b.id(&[&name]);
        for i in 0..body.named_child_count() {
            let Some(v) = body.named_child(i) else {
                continue;
            };
            if v.kind() != "enum_variant" {
                continue;
            }
            let vname = field_text(v, "name", self.src);
            if vname.is_empty() {
                continue;
            }
            let id = self.b.plain_id(&[&name, &vname]);
            // A method of the enum that folds to the same id (`Idle`, `idle()`) keeps it.
            let id = self.free_id(id, "case");
            self.b.add_node(&id, &vname, line(v));
            self.b.res.edges.push(Edge {
                source: (&enum_id).into(),
                target: id.into(),
                relation: Relation::CASE_OF,
                confidence: Confidence::EXTRACTED,
                source_file: self.b.src,
                source_location: line(v),
                ..Edge::default()
            });
        }
    }

    /// A node and a `defines` edge from the type for each named field of a struct or union, as
    /// the C++ data members. A tuple field has no name and makes no node.
    fn rust_fields(&mut self, n: Node<'_>) {
        let name = field_text(n, "name", self.src);
        let Some(body) = n.child_by_field_name("body") else {
            return;
        };
        if name.is_empty() || body.kind() != "field_declaration_list" {
            return;
        }
        let type_id = self.b.id(&[&name]);
        // A function of the same folded name can hold the id of the struct: the struct has no
        // node, and a `defines` edge from the function would be wrong.
        if !self
            .b
            .res
            .nodes
            .iter()
            .any(|n| n.id == type_id && *n.label == *name)
        {
            return;
        }
        for i in 0..body.named_child_count() {
            let Some(f) = body.named_child(i) else {
                continue;
            };
            if f.kind() != "field_declaration" {
                continue;
            }
            let fname = field_text(f, "name", self.src);
            // A raw identifier `r#type` names the field `type`.
            let fname = fname.strip_prefix("r#").unwrap_or(&fname);
            if fname.is_empty() {
                continue;
            }
            let id = self.b.plain_id(&[&name, fname]);
            // A method of the type that folds to the same id (`name`, `name()`) keeps it.
            let id = self.free_id(id, "field");
            self.b.add_node(&id, fname, line(f));
            self.b.res.rust_only.push(id.clone());
            self.b.res.edges.push(Edge {
                source: (&type_id).into(),
                target: id.into(),
                relation: rel("defines"),
                confidence: Confidence::EXTRACTED,
                source_file: self.b.src,
                source_location: line(f),
                ..Edge::default()
            });
        }
    }

    /// The associated consts of an `impl` block or a trait body.
    fn rust_late_members(&mut self, n: Node<'_>) {
        let name = if n.kind() == "trait_item" {
            field_text(n, "name", self.src).into_owned()
        } else {
            rust_type_name(n.child_by_field_name("type"), self.src)
        };
        let Some(body) = n.child_by_field_name("body") else {
            return;
        };
        if name.is_empty() {
            return;
        }
        let new = rust_t_params(
            n.child_by_field_name("type_parameters"),
            &self.tparams,
            self.src,
        );
        let outer = std::mem::replace(&mut self.tparams, new);
        for i in 0..body.child_count() {
            if let Some(m) = body.child(i)
                && m.kind() == "const_item"
            {
                self.rust_const(m, Some(&name));
            }
        }
        self.tparams = outer;
    }

    /// `id`, or `id` with `salt` (then a number) when a node holds it or a type reference of the
    /// file will stub to it (`static REGEX: Lazy<Regex>` must not take the stub id of `Regex`).
    /// A non-callable member never takes the id of a function, type or stub, and is never dropped.
    fn free_id(&self, id: String, salt: &str) -> String {
        let taken = |i: &str| self.b.seen.contains(i) || self.stub_ids.contains(i);
        if !taken(&id) {
            return id;
        }
        let mut n = 1;
        loop {
            let cand = if n == 1 {
                make_id(&[&id, salt])
            } else {
                make_id(&[&id, salt, &n.to_string()])
            };
            if !taken(&cand) {
                return cand;
            }
            n += 1;
        }
    }

    /// Upstream `static_item` / `const_item`: a node the file (or the owner type) contains, and
    /// a reference to the types of its declared type. No `Def`: a const is no call target.
    fn rust_const(&mut self, n: Node<'_>, owner: Option<&str>) {
        let name = field_text(n, "name", self.src);
        if name.is_empty() || name == "_" {
            return;
        }
        let (id, label, from) = match owner {
            None => (
                self.b.id(&[&name]),
                name.to_string(),
                self.b.file_id.clone(),
            ),
            Some(o) => (
                self.b.id(&[o, &name]),
                format!("{o}.{name}"),
                self.b.id(&[o]),
            ),
        };
        let id = self.free_id(id, "const");
        self.b.add_node(&id, &label, line(n));
        match owner {
            None => self.b.contains(&id, line(n)),
            Some(_) => self.b.res.edges.push(Edge {
                source: from.into(),
                target: (&id).into(),
                relation: Relation::CONTAINS,
                confidence: Confidence::EXTRACTED,
                source_file: self.b.src,
                source_location: line(n),
                ..Edge::default()
            }),
        }
        // An empty name: no call binds to it. `value` marks the node for the Java and C# type counts.
        self.b.res.defs.push(Def {
            id: (&id).into(),
            file: (&self.b.file).into(),
            value: true,
            ..Def::default()
        });
        self.rust_type_refs(&id, n.child_by_field_name("type"), "references");
    }

    /// Records the field types of the structs directly under `n` (a source_file or a mod's
    /// declaration_list), then of the nested modules. A `use crate::` counts for the structs of
    /// its own scope only.
    fn rust_field_pass(&mut self, n: Node<'_>) {
        let mut imports = HashMap::default();
        let mut bound = HashSet::default();
        let mut twice = Vec::new();
        let (mut cfg, mut glob, mut chosen) = (false, false, Vec::new());
        let mods = rs_child_mods(n, self.src);
        let heads = rs_use_heads(n, self.src, &mods);
        // An item-level macro can declare what a glob would otherwise bring.
        let (mut globs, mut unsure) = (Vec::new(), false);
        for i in 0..n.child_count() {
            if let Some(c) = n.child(i) {
                match c.kind() {
                    "attribute_item" => cfg |= rs_names_cfg(c, self.src),
                    "line_comment" | "block_comment" => {}
                    "macro_invocation" => unsure = true,
                    "expression_statement" => {
                        unsure |= c
                            .named_child(0)
                            .is_some_and(|m| m.kind() == "macro_invocation");
                    }
                    "use_declaration" => {
                        glob |= node_text(c, self.src).contains('*');
                        unsure |= cfg && node_text(c, self.src).contains('*');
                        if std::mem::take(&mut cfg) {
                            let mut names = HashSet::default();
                            use_names(c.child_by_field_name("argument"), self.src, &mut names);
                            chosen.extend(names);
                        }
                    }
                    _ => cfg = false,
                }
            }
            if let Some(c) = n.child(i)
                && c.kind() == "use_declaration"
                && let Some(arg) = c.child_by_field_name("argument")
            {
                let mut leaves = Vec::new();
                use_leaves(arg, "", self.src, &mut leaves);
                for (name, path, orig) in leaves {
                    let path = rs_through(path, &heads);
                    let path = match rs_rooted(&path, &mods) {
                        // Under an inline `mod`, `self` and `super` start at that module.
                        Some(p) => match rs_from_file(&p, self.mod_depth as usize) {
                            Some(p) => p,
                            None => continue,
                        },
                        // A crate of the corpus by its name, or one outside it. A std name
                        // keeps what the extractor knows of it (`Arc`, `Debug`).
                        // A `parking_lot` guard derefs as the `std` one and has no method.
                        None if rs_std_path(&path)
                            || path == "parking_lot" && name == orig && rs_lot_guard(&orig)
                            || name == orig
                                && (rust_builtin(&name)
                                    || RS_PLAIN_BOUNDS.contains(&name.as_str())) =>
                        {
                            continue;
                        }
                        None => path,
                    };
                    if name == "*" {
                        globs.push(path);
                    } else if name == orig {
                        imports.insert(name, path);
                    } else if name != "_" {
                        imports.insert(name, format!("{path}\x01{orig}"));
                    }
                }
                let mut names = HashSet::default();
                use_names(Some(arg), self.src, &mut names);
                twice.extend(names.into_iter().filter_map(|name| bound.replace(name)));
            }
        }

        // The types this scope declares: a declaration of another scope never counts.
        let mut decls: HashSet<String> = HashSet::default();
        for i in 0..n.child_count() {
            if let Some(c) = n.child(i)
                && matches!(
                    c.kind(),
                    "struct_item" | "enum_item" | "union_item" | "trait_item"
                )
            {
                decls.insert(field_text(c, "name", self.src).into_owned());
            }
        }
        // Under `cfg`s a name can have two sources: two imports, an import and a declaration,
        // or a chosen import and a glob. Which type it names is then not known.
        twice.extend(bound.intersection(&decls).cloned());
        if glob {
            twice.extend(chosen);
        }
        for name in &twice {
            imports.remove(name);
            decls.remove(name);
        }
        for i in 0..n.child_count() {
            let Some(c) = n.child(i) else { continue };
            if c.kind() == "mod_item"
                && let Some(body) = c.child_by_field_name("body")
            {
                self.mod_depth += 1;
                self.rust_field_pass(body);
                self.mod_depth -= 1;
            }
        }
        let file_globs = !unsure && globs.iter().any(|g| g == "self" || g.starts_with("crate"));
        let mut globs = if unsure {
            String::new()
        } else {
            globs.join("|")
        };
        // Each name that a glob may bring takes a copy: a long list is one `.G` fact and its mark.
        if globs.len() > 256 {
            let mut digest = DefaultHasher::new();
            globs.hash(&mut digest);
            let mark = format!("?*{:x}", digest.finish());
            self.b.res.rs_mods.push(format!(".G\t{mark}\t{globs}"));
            globs = mark;
        }
        let scope = Scope {
            imports,
            decls,
            globs,
            file_globs,
            bound,
            mods,
        };
        for i in 0..n.child_count() {
            if let Some(c) = n.child(i)
                && c.kind() == "struct_item"
            {
                self.rust_field_types(c, &scope, n.start_byte());
            }
        }
        self.scopes.insert(n.start_byte(), scope);
    }

    /// The `.f` facts of the file: the fields of the structs at its top, for an `impl` elsewhere.
    fn field_facts(&mut self, top: u32) {
        let mut out: Vec<String> = self
            .field_types
            .iter()
            .filter(|(_, ty)| !ty.is_empty())
            .filter_map(|(k, ty)| {
                let (scope, rest) = k.split_once('\0')?;
                let (name, field) = rest.split_once('\0')?;
                (scope == top.to_string() && self.type_decls.get(name) == Some(&1))
                    .then(|| format!(".f\t{name}\t{field}\t{ty}"))
            })
            .collect();
        out.sort();
        self.b.res.rs_mods.append(&mut out);
    }

    /// The locks and `Option`s around the type `t`, outermost first (see [`rs_opens`]), and the
    /// type inside. A lock counts only when a path or one `use` says whose it is.
    fn layers<'t>(&self, mut t: Node<'t>, scope: &Scope) -> (String, Node<'t>) {
        let mut out = String::new();
        loop {
            // Past a pointer to the next layer only: the one inside the last layer stays.
            let mut u = t;
            while let Some(x) = rs_behind(u, self.src) {
                u = x;
            }
            if u.kind() != "generic_type" {
                break;
            }
            let Some(base) = u.child_by_field_name("type") else {
                break;
            };
            let written = node_text(base, self.src);
            let (path, name) = written.rsplit_once("::").unwrap_or(("", &written));
            if scope.decls.contains(name) || self.type_decls.contains_key(name) {
                break;
            }
            let from = match path.split("::").next() {
                Some("") | None => self.roots.get(name).map_or("", String::as_str),
                Some(root) => root,
            };
            let layer = match (name, from) {
                ("Mutex", "std") => 'm',
                ("Mutex", "parking_lot") => 'p',
                ("Mutex", "tokio") => 't',
                ("RwLock", "std") => 'M',
                ("RwLock", "parking_lot") => 'P',
                ("RwLock", "tokio") => 'T',
                ("Option", "" | "std" | "core") if !scope.bound.contains(name) => 'o',
                _ => break,
            };
            let Some(arg) = u.child_by_field_name("type_arguments").and_then(|a| {
                (0..a.named_child_count())
                    .filter_map(|i| a.named_child(i))
                    .find(|a| rs_argument(*a))
            }) else {
                break;
            };
            out.push(layer);
            t = arg;
        }
        (out, t)
    }

    /// The type of `self.f.lock().unwrap()` and the like, the value of the callee `f`: the chain
    /// takes off each layer of the field's type, and no more.
    fn layered_type(&self, owner: Option<&str>, f: Node<'_>) -> Option<String> {
        let mut x = f.child_by_field_name("value")?;
        let mut ops = Vec::new();
        loop {
            match x.kind() {
                "call_expression" => {
                    let callee = x.child_by_field_name("function")?;
                    if callee.kind() != "field_expression" {
                        return None;
                    }
                    ops.push(field_text(callee, "field", self.src).into_owned());
                    x = callee.child_by_field_name("value")?;
                }
                "await_expression" => {
                    ops.push("await".to_string());
                    x = x.named_child(0)?;
                }
                "try_expression" => {
                    ops.push("?".to_string());
                    x = x.named_child(0)?;
                }
                _ => break,
            }
        }
        if ops.is_empty()
            || x.kind() != "field_expression"
            || node_text(x.child_by_field_name("value")?, self.src) != "self"
        {
            return None;
        }
        let fname = node_text(x.child_by_field_name("field")?, self.src);
        let at = format!("{}\0{}\0{fname}", self.impl_scope?, owner?);
        let (layers, inner) = self.layered.get(&at)?;
        ops.reverse();
        // `\x04`: the type inside or nothing.
        let guard = !layers.ends_with('o');
        let method = field_text(f, "field", self.src);
        let inner = match guard && RS_GUARD_METHODS.contains(&&*method) {
            true => "",
            false => inner,
        };
        // The guard is the receiver, so a trait's method on it comes first, as on a pointer. A
        // `clone` and the like the guard passes on.
        let held = guard && !RS_POINTER_METHODS.contains(&&*method);
        let held = if held { RS_OTHER_DEREF } else { 0 };
        rs_opens(layers, &ops).then(|| format!("\x04{}", rs_mark(held, inner)))
    }

    /// The type that the one bound of `bounds` naming a trait of the corpus gives, as a key;
    /// empty when there is none, or a bound beside it may have the method too.
    fn bound_key(
        &self,
        bounds: &[Node<'_>],
        scope: &Scope,
        corpus: &Known<'_>,
        depth: usize,
    ) -> String {
        let none = HashSet::default();
        let mut hits = Vec::new();
        for b in bounds {
            if matches!(
                b.kind(),
                "lifetime" | "removed_trait_bound" | "line_comment" | "block_comment"
            ) {
                continue;
            }
            match field_type_name(*b, &none, corpus, self.src) {
                Some(t) => hits.push(t),
                None if rs_plain_bound(*b, self.src) => {}
                None => return String::new(),
            }
        }
        hits.dedup();
        match hits.as_slice() {
            [t] => self.type_key(t.clone(), scope, depth),
            _ => String::new(),
        }
    }

    /// The key that a `where` of the method around `f` gives the `i`th type argument of the
    /// `impl` (`fn go(&self) where R: Repo`); empty with none.
    fn method_bound(&self, f: Node<'_>, i: usize) -> String {
        let mut up = f.parent();
        while let Some(n) = up.filter(|n| n.kind() != "function_item") {
            up = n.parent();
        }
        let Some((func, item)) = up.and_then(|n| Some((n, n.parent()?.parent()?))) else {
            return String::new();
        };
        let Some(scope) = field_scope(item).and_then(|s| self.scopes.get(&s)) else {
            return String::new();
        };
        let arg = item
            .child_by_field_name("type")
            .and_then(|t| t.child_by_field_name("type_arguments"))
            .and_then(|a| {
                (0..a.named_child_count())
                    .filter_map(|i| a.named_child(i))
                    .filter(|a| rs_argument(*a))
                    .nth(i)
            });
        let bounds = rs_bounds(&[Some(item), Some(func)], self.src);
        let Some(bs) = arg.and_then(|a| bounds.get(&*node_text(a, self.src))) else {
            return String::new();
        };
        let mut corpus = Known::new(scope);
        for b in bs {
            self.glob_known(*b, scope, &mut corpus.more);
        }
        self.bound_key(bs, scope, &corpus, mod_depth(f))
    }

    /// The type each type argument of the self type of the impl `n` stands for: a type of the
    /// corpus, or for a type parameter of the impl its one bound.
    fn type_args(&self, n: Node<'_>) -> Vec<String> {
        let Some(scope) = field_scope(n).and_then(|s| self.scopes.get(&s)) else {
            return Vec::new();
        };
        let bounds = rs_bounds(&[Some(n)], self.src);
        let none = HashSet::default();
        let mut corpus = Known::new(scope);
        for b in bounds.values().flatten() {
            self.glob_known(*b, scope, &mut corpus.more);
        }
        let Some(args) = n
            .child_by_field_name("type")
            .and_then(|t| t.child_by_field_name("type_arguments"))
        else {
            return Vec::new();
        };
        (0..args.named_child_count())
            .filter_map(|i| args.named_child(i))
            .filter(|a| rs_argument(*a))
            .map(|a| {
                let written = node_text(a, self.src);
                // A parameter comes first: it can share its name with an imported type.
                if let Some(b) = bounds.get(&*written) {
                    return self.bound_key(b, scope, &corpus, mod_depth(n));
                }
                let mut known = corpus.clone();
                self.glob_known(a, scope, &mut known.more);
                let key = field_type_name(a, &none, &known, self.src)
                    .map(|t| self.type_key(t, scope, mod_depth(n)))
                    .unwrap_or_default();
                rs_mark(rs_wrappers(a, self.src), &key)
            })
            .collect()
    }

    /// Whether only a glob of the scope can say what `ty` is.
    fn by_glob(&self, ty: &str, scope: &Scope) -> bool {
        !scope.globs.is_empty()
            && !scope.decls.contains(ty)
            && !scope.bound.contains(ty)
            // `use super::*` in a test `mod` brings what the file declares.
            && (!self.type_decls.contains_key(ty)
                || self.top_decls.contains(ty)
                    && self.type_decls.get(ty) == Some(&1)
                    && scope.file_globs)
            && !rust_builtin(ty)
    }

    /// Adds to `known` the type names under `t` that a glob of the scope may bring.
    fn glob_known(&self, t: Node<'_>, scope: &Scope, known: &mut HashSet<String>) {
        if t.kind() == "type_identifier" {
            let name = node_text(t, self.src);
            // `R: Repo + Unpin`: beside the trait, a std marker is not a second one.
            let marker = t.parent().is_some_and(|p| {
                matches!(p.kind(), "trait_bounds" | "bounded_type") && p.named_child_count() > 1
            }) && RS_PLAIN_BOUNDS.contains(&&*name);
            if !marker && self.by_glob(&name, scope) {
                known.insert(name.into_owned());
            }
        }
        for i in 0..t.named_child_count() {
            if let Some(c) = t.named_child(i) {
                self.glob_known(c, scope, known);
            }
        }
    }

    /// The table entry of the type `ty` named in a scope: `crate::a\x01Type` for an imported one,
    /// `*crate::a|self::b\x01Type` for one that a glob brings, empty when the name is not certain.
    fn type_key(&self, ty: String, scope: &Scope, depth: usize) -> String {
        let (imports, decls) = (&scope.imports, &scope.decls);
        // Two declarations of one name share one node id, so the scope is lost: no binding.
        if self.type_decls.get(&ty).is_some_and(|&c| c > 1) {
            return String::new();
        }
        // `errs::Repo`, `crate::db::Pg`: the type is written with its path.
        if let Some((path, name)) = ty.split_once('\x01') {
            let (head, rest) = path.split_at(path.find("::").unwrap_or(path.len()));
            let path = match imports.get(head) {
                // `use crate::db;` then `db::Pg`.
                Some(h) => {
                    let (at, orig) = h.split_once('\x01').unwrap_or((h, head));
                    Some(format!("{at}::{orig}{rest}"))
                }
                None => match rs_rooted(path, &scope.mods) {
                    Some(p) => rs_from_file(&p, depth),
                    None => Some(path.to_string()),
                },
            };
            return path.map_or_else(String::new, |p| format!("{p}\x01{name}"));
        }
        match imports.get(&ty).filter(|_| !decls.contains(&ty)) {
            // The file also declares the alias: which one is meant is not known.
            Some(h) if h.contains('\x01') && self.type_decls.contains_key(&ty) => String::new(),
            Some(h) if h.contains('\x01') => h.clone(),
            Some(h) => format!("{h}\x01{ty}"),
            None if self.by_glob(&ty, scope) => format!("*{}\x01{ty}", scope.globs),
            None => ty,
        }
    }

    /// The parameters and annotated `let`s of the function `f` to their type, as `field_types`.
    /// A name with a second binding of another or an unknown type is cleared.
    ///
    /// `@` and the end byte of a receiver holds the type of a struct literal there, or what a
    /// call there makes ([`RS_MADE`]); `->` the type that `f` returns.
    fn local_types<'t>(&self, f: Node<'t>) -> HashMap<String, String> {
        let src = self.src;
        let mut out = HashMap::default();
        let item = f
            .parent()
            .and_then(|p| p.parent())
            .filter(|p| matches!(p.kind(), "impl_item" | "trait_item"));
        let Some(scope) = field_scope(item.unwrap_or(f)).and_then(|s| self.scopes.get(&s)) else {
            return out;
        };
        let decls = &scope.decls;
        let bounds = rs_bounds(&[item, Some(f)], src);
        let none = HashSet::default();
        let mut corpus = Known::new(scope);
        for b in bounds.values().flatten() {
            self.glob_known(*b, scope, &mut corpus.more);
        }
        let mut known = corpus.clone();
        known.more.extend(bounds.keys().cloned());
        let own_type = item
            .filter(|i| i.kind() == "impl_item")
            .and_then(|i| i.child_by_field_name("type"));
        let type_of = |t: Node<'_>| -> String {
            let written = t;
            let mut known = known.clone();
            self.glob_known(t, scope, &mut known.more);
            let Some(ty) = field_type_name(t, &none, &known, src) else {
                let params = bounds.keys().cloned().collect();
                return self.undeclared(t, scope, &params).unwrap_or_default();
            };
            if let Some(bs) = bounds.get(&ty) {
                let key = self.bound_key(bs, scope, &corpus, mod_depth(f));
                // `\x02`: a generic receiver with no certain trait binds to nothing by name.
                return match key.is_empty() {
                    true => "\x02".to_string(),
                    false => rs_mark(rs_wrappers(written, src), &key),
                };
            }
            // `T::Item` of a type parameter names no module.
            if ty.contains('\x01')
                && bounds.contains_key(ty.split([':', '\x01']).next().unwrap_or(""))
            {
                return "\x02".to_string();
            }
            let key = self.type_key(ty, scope, mod_depth(f));
            rs_mark(rs_wrappers(written, src), &key)
        };
        let outer = climb(f);
        // Whether the body, at a node with the climb `ups`, may bind the name of the type `t` itself, or it is a type
        // parameter that shares its name with a type. `bare` is the name in its key `ty`.
        let hides = |ups: &[Node<'t>], t: Node<'_>, ty: &str, written: &str| {
            let bare = ty
                .rsplit(['\x01', '\x02', '\x0e', '\x0f'])
                .next()
                .unwrap_or("");
            rs_block_hides(ups, t, src, &self.block_names)
                || use_in_scope(ups, bare, src, &self.uses_in)
                || use_in_scope(ups, written, src, &self.uses_in)
                || bounds.contains_key(written) && self.type_decls.contains_key(written)
                || !decls.contains(bare)
                    && !rs_unmark(ty).1.starts_with('*')
                    && self.type_decls.contains_key(bare)
        };
        // The key of the type written `t`, in the body at the climb `at` or in the signature.
        let key_at = |mut t: Node<'t>, at: Option<&[Node<'t>]>| -> String {
            // `&mut T`, not `&mut &T`: `&mut self` takes it as it is.
            let by_mut = t
                .child_by_field_name("type")
                .is_some_and(|x| x.kind() != "reference_type")
                && (0..t.child_count())
                    .filter_map(|i| t.child(i))
                    .any(|c| c.kind() == "mutable_specifier");
            // `other: &Self` is the type of the `impl`.
            let mut inner = t;
            while inner.kind() == "reference_type"
                && let Some(x) = inner.child_by_field_name("type")
            {
                inner = x;
            }
            if let Some(own) = own_type
                && node_text(inner, src) == "Self"
            {
                t = own;
            }
            let mut ty = type_of(t);
            if at.is_some_and(|ups| hides(ups, t, &ty, &rust_type_name(Some(t), src))) {
                ty.clear();
            }
            // `\x08`: written `&mut`.
            if by_mut && !ty.is_empty() && !ty.starts_with(['\x02', '\x07']) {
                ty.insert(0, '\x08');
            }
            ty
        };
        // What the call of `callee`, at the climb `ups`, makes, as [`RS_MADE`]: `Foo::new`, `crate::a::Foo::new`,
        // `Self::new` or a free `make_foo`.
        let made_by = |callee: Node<'t>, ups: &[Node<'t>]| -> Option<String> {
            let name = node_text(callee, src);
            if callee.kind() == "identifier" {
                let bound_in = &mut self.bound_in.borrow_mut();
                if mods_in(ups) > 0
                    || use_in_scope(ups, &name, src, &self.uses_in)
                    || rust_bound(ups[0], &ups[1..], &name, src, bound_in)
                {
                    return None;
                }
                let at = scope.imports.get(&*name).map_or("", String::as_str);
                let (path, name) = at.split_once('\x01').unwrap_or((at, &name));
                return Some(format!("{RS_MADE}{name}{RS_MADE}{RS_FREE}{path}"));
            }
            if callee.kind() != "scoped_identifier" {
                return None;
            }
            let name = field_text(callee, "name", src);
            let t = callee.child_by_field_name("path")?;
            let written = node_text(t, src);
            let key = if written == "Self" {
                type_of(own_type?)
            } else if let Some((path, ty)) = written.rsplit_once("::") {
                let head = path.split("::").next().unwrap_or("");
                if rs_std_path(path)
                    || head == "Self"
                    || bounds.contains_key(head)
                    || written.contains(['<', ' ', '\n'])
                    || hides(ups, t, ty, ty)
                {
                    return None;
                }
                self.type_key(format!("{path}\x01{ty}"), scope, mod_depth(f))
            } else {
                if bounds.contains_key(&*written)
                    || !known.has(&written) && !self.by_glob(&written, scope)
                {
                    return None;
                }
                let key = self.type_key(written.to_string(), scope, mod_depth(f));
                if hides(ups, t, &key, &written) {
                    return None;
                }
                key
            };
            // A wrapper has its own functions.
            (!key.is_empty() && !key.starts_with(['\x02', '\x07']))
                .then(|| format!("{RS_MADE}{name}{RS_MADE}{key}"))
        };
        let mut rest = Vec::new();
        let mut hidden = HashSet::default();
        let mut made = Vec::new();
        // The node in work and those around it, down from `f`.
        let mut path: Vec<Node<'t>> = Vec::new();
        walk(Some(f), |n| {
            while path.pop_if(|p| p.end_byte() <= n.start_byte()).is_some() {}
            path.push(n);
            let ups = || -> Vec<Node<'t>> { path.iter().rev().chain(&outer).copied().collect() };
            match n.kind() {
                "function_item" => return n == f,
                "field_expression" => {
                    if let Some(value) = n.child_by_field_name("value") {
                        let x = rs_bare_value(value);
                        // #1019: `a().b().m()`: the methods between `m` and what starts the chain.
                        let (mut start, mut hops) = (x, Vec::new());
                        // `(&mut x).f()` takes `&mut self` first, which the hop does not know.
                        let mut by_mut = false;
                        // Upstream follows 16. A longer chain stops at a method, and binds nothing.
                        while hops.len() < 16
                            && start.kind() == "call_expression"
                            && let Some(f) = start.child_by_field_name("function")
                            && f.kind() == "field_expression"
                            && let Some(of) = f.child_by_field_name("value")
                        {
                            hops.push(field_text(f, "field", src));
                            by_mut |= rs_by_mut(of);
                            start = rs_bare_value(of);
                        }
                        let chain = || -> Option<String> {
                            let of = |key: String| {
                                (!key.is_empty()).then(|| format!("{RS_MADE}{RS_MADE}{key}"))
                            };
                            if by_mut {
                                return None;
                            }
                            let mut ty = match start.kind() {
                                "self" => own_type
                                    // In `impl Tr for &S`, `rustc` picks for a `&&S`.
                                    .filter(|t| t.kind() != "reference_type")
                                    .filter(|t| !bounds.contains_key(&*node_text(*t, src)))
                                    .zip(rs_self_by_mut(f))
                                    .and_then(|(t, by_mut)| {
                                        let mark = if by_mut { "\x08" } else { "" };
                                        let key = type_of(t);
                                        of(key.clone())
                                            .filter(|_| !key.starts_with(['\x02', '\x07']))
                                            .map(|_| format!("{RS_MADE}{RS_MADE}{mark}{key}"))
                                    }),
                                "struct_expression" => (start.child_by_field_name("name"))
                                    .and_then(|t| of(key_at(t, Some(&ups())))),
                                "call_expression" => (start.child_by_field_name("function"))
                                    .and_then(|callee| made_by(callee, &ups())),
                                _ => None,
                            }?;
                            for hop in hops.iter().rev() {
                                ty.push(RS_THEN);
                                ty.push_str(hop);
                            }
                            Some(ty)
                        };
                        let ty = match x.kind() {
                            _ if !hops.is_empty() => chain(),
                            "struct_expression" => x.child_by_field_name("name").map(|t| {
                                let ty = key_at(t, Some(&ups()));
                                match ty.is_empty() {
                                    true => "\x02".to_string(),
                                    false => ty,
                                }
                            }),
                            "call_expression" => (x.child_by_field_name("function"))
                                .and_then(|callee| made_by(callee, &ups())),
                            _ => None,
                        };
                        made.extend(ty.map(|ty| (format!("@{}", value.end_byte()), ty)));
                    }
                }
                "parameter" | "let_declaration" => {
                    let pat = n.child_by_field_name("pattern");
                    match (
                        pat.filter(|p| p.kind() == "identifier"),
                        n.child_by_field_name("type"),
                    ) {
                        // `let x: _` writes no type.
                        (Some(p), Some(t)) if node_text(t, src) != "_" => {
                            let at = (n.kind() == "let_declaration").then(ups);
                            let ty = key_at(t, at.as_deref());
                            // `\x02`: a written type that does not bind, or two of them.
                            let p = node_text(p, src);
                            let at = out
                                .entry(p.trim_start_matches("r#").to_string())
                                .or_insert_with(|| ty.clone());
                            if at.trim_start_matches('\x08') != ty.trim_start_matches('\x08')
                                || ty.is_empty()
                            {
                                *at = "\x02".to_string();
                            } else if *at != ty {
                                *at = at.trim_start_matches('\x08').to_string();
                            }
                        }
                        _ => rest.extend(pat),
                    }
                }
                "let_condition" | "match_arm" | "for_expression" => {
                    rest.extend(n.child_by_field_name("pattern"));
                }
                "closure_parameters" => rest.push(n),
                // A block `const p` or `static p` is what `p` names there.
                "const_item" | "static_item" => {
                    if let Some(name) = n.child_by_field_name("name") {
                        rust_names(name, src, &mut hidden);
                    }
                }
                // A macro that is given `p` can bind it anew (`bind!(p, q)`).
                "macro_invocation" => {
                    let name = field_text(n, "macro", src);
                    let name = name.rsplit("::").next().unwrap_or("");
                    if !macro_args_are_exprs(name) && !macro_binds_nothing(name) {
                        rust_names(n, src, &mut hidden);
                    }
                }
                _ => {}
            }
            true
        });
        let mut again = HashSet::default();
        for p in rest {
            rust_pat_any(Some(p), src, &mut |b| {
                again.insert(b.to_string());
                false
            });
        }
        for (name, ty) in &mut out {
            if again.contains(name) {
                ty.clear();
            }
            // What the name is then is not known: no edge, by type or by name.
            if hidden.contains(name) {
                *ty = "\x02".to_string();
            }
        }
        out.extend(made);
        if let Some(t) = f.child_by_field_name("return_type") {
            let ty = key_at(t, None);
            // A free function of an inline `mod` is not told from one of the file.
            if !matches!(&*ty, "" | "\x02")
                && !ty.starts_with('\x07')
                && (item.is_some() || mod_depth(f) == 0)
                // The call of an `async fn` makes a future.
                && !rs_is_async(f)
            {
                // `-> R`, `-> &R`: a type parameter.
                let mut inner = t;
                while inner.kind() == "reference_type"
                    && let Some(x) = inner.child_by_field_name("type")
                {
                    inner = x;
                }
                let mark = match bounds.contains_key(&*node_text(inner, src)) {
                    true => RS_GENERIC.to_string(),
                    false => String::new(),
                };
                out.insert("->".to_string(), format!("{mark}{ty}"));
            }
        }
        out
    }

    /// `\x07Name` for a type written bare that no declaration, `use` or parameter of the file
    /// explains: a macro may declare it, and the resolver then reads its `impl`s by name.
    fn undeclared(
        &self,
        mut t: Node<'_>,
        scope: &Scope,
        params: &HashSet<String>,
    ) -> Option<String> {
        while t.kind() == "reference_type" {
            t = t.child_by_field_name("type")?;
        }
        if t.kind() != "type_identifier" {
            return None;
        }
        let name = node_text(t, self.src);
        let known = rust_builtin(&name)
            || params.contains(&*name)
            || scope.decls.contains(&*name)
            || scope.bound.contains(&*name)
            || self.type_decls.contains_key(&*name);
        (!known).then(|| format!("\x07{name}"))
    }

    /// Records the declared type of each named field of the struct `n` (see [`field_type_name`]).
    fn rust_field_types(&mut self, n: Node<'_>, names: &Scope, scope: u32) {
        let name = field_text(n, "name", self.src);
        let Some(body) = n.child_by_field_name("body") else {
            return;
        };
        if name.is_empty() || body.kind() != "field_declaration_list" {
            return;
        }
        let own = rust_t_params(
            n.child_by_field_name("type_parameters"),
            &HashSet::default(),
            self.src,
        );
        let mut known = Known::new(names);
        self.glob_known(body, names, &mut known.more);
        let defaults: Vec<Option<Node<'_>>> = n
            .child_by_field_name("type_parameters")
            .into_iter()
            .flat_map(|l| (0..l.named_child_count()).filter_map(move |i| l.named_child(i)))
            .filter(|p| rs_argument(*p) && p.kind() != "lifetime_parameter")
            .map(|p| p.child_by_field_name("default_type"))
            .collect();
        // The type parameters in the order a use of the struct gives its arguments.
        let params: Vec<String> = n
            .child_by_field_name("type_parameters")
            .into_iter()
            .flat_map(|l| (0..l.named_child_count()).filter_map(move |i| l.named_child(i)))
            .filter(|p| rs_argument(*p) && p.kind() != "lifetime_parameter")
            .map(|p| {
                let name = p.child_by_field_name("name").unwrap_or(p);
                node_text(name, self.src).into_owned()
            })
            .collect();
        for i in 0..body.named_child_count() {
            let Some(f) = body.named_child(i) else {
                continue;
            };
            let fname = field_text(f, "name", self.src);
            if f.kind() != "field_declaration" || fname.is_empty() {
                continue;
            }
            let ty = f
                .child_by_field_name("type")
                .and_then(|t| field_type_name(t, &own, &known, self.src))
                .unwrap_or_default();
            let mut ty = self.type_key(ty, names, self.mod_depth as usize);
            if let Some(t) = f.child_by_field_name("type") {
                ty = rs_mark(rs_wrappers(t, self.src), &ty);
            }
            if ty.is_empty()
                && let Some(t) = f.child_by_field_name("type")
                && let Some(u) = self.undeclared(t, names, &own)
            {
                ty = u;
            }
            let at = format!("{scope}\0{name}\0{fname}");
            let written = f
                .child_by_field_name("type")
                .map(|t| node_text(t, self.src).into_owned())
                .unwrap_or_default();
            let clash = self
                .declared
                .insert(at.clone(), written.clone())
                .is_some_and(|old| old != written);
            if let Some(t) = f.child_by_field_name("type") {
                let (layers, inner) = self.layers(t, names);
                if !layers.is_empty() {
                    let inner = field_type_name(inner, &own, &known, self.src)
                        .map(|ty| {
                            let key = self.type_key(ty, names, self.mod_depth as usize);
                            rs_mark(rs_wrappers(inner, self.src), &key)
                        })
                        .unwrap_or_default();
                    self.layered.insert(at.clone(), (layers, inner));
                }
                let mut base = t;
                while let Some(x) = rs_behind(base, self.src) {
                    base = x;
                }
                let base = node_text(base, self.src);
                if let Some(i) = params.iter().position(|p| *p == base) {
                    let wrapped = rs_wrappers(t, self.src);
                    // `<R = Pg>`: what an `impl S` without arguments means.
                    let default = defaults
                        .get(i)
                        .copied()
                        .flatten()
                        .and_then(|d| {
                            let ty = field_type_name(d, &own, &known, self.src)?;
                            let key = self.type_key(ty, names, self.mod_depth as usize);
                            Some(rs_mark(rs_wrappers(d, self.src), &key))
                        })
                        .unwrap_or_default();
                    self.generic_fields
                        .insert(at.clone(), (i, wrapped, default));
                }
            }
            if clash {
                self.layered.remove(&at);
                self.generic_fields.remove(&at);
                self.field_types.insert(at, String::new());
            } else {
                bind_type(&mut self.field_types, &at, &ty);
            }
        }
    }

    fn rust_func(&mut self, n: Node<'_>) {
        let name = field_text(n, "name", self.src);
        if name.is_empty() {
            return;
        }
        let id = self.b.id(&[&name]);
        self.b.def(&id, &name, &format!("{name}()"), line(n));
        if !self.mods.is_empty()
            && let Some(d) = self.b.res.defs.last_mut()
        {
            d.mods = self.mods.join("::").into();
        }
        self.rust_signature(&id, n);
        self.rust_calls(n.child_by_field_name("body"), &id, None);
    }

    fn rust_type(&mut self, n: Node<'_>) {
        let name = field_text(n, "name", self.src);
        if name.is_empty() {
            return;
        }
        let id = self.b.id(&[&name]);
        self.b.def(&id, &name, &name, line(n));
        if self.mod_depth > 0
            && let Some(d) = self.b.res.defs.last_mut()
        {
            d.nested = true;
        }
        let new = rust_t_params(
            n.child_by_field_name("type_parameters"),
            &self.tparams,
            self.src,
        );
        let outer = std::mem::replace(&mut self.tparams, new);
        if n.kind() != "trait_item" {
            self.rust_type_refs(&id, n.child_by_field_name("body"), "references");
        } else {
            if let Some(bounds) = n.child_by_field_name("bounds") {
                for i in 0..bounds.named_child_count() {
                    self.rust_type_refs(&id, bounds.named_child(i), "inherits");
                }
            }
        }
        self.tparams = outer;
    }

    /// The methods of each trait under `n` (a source_file or a mod's declaration_list), in a
    /// second walk: a trait method never takes the id of a function or an impl method.
    fn rust_trait_methods(&mut self, n: Node<'_>) {
        for i in 0..n.child_count() {
            let Some(c) = n.child(i) else { continue };
            match c.kind() {
                "trait_item" => {
                    let name = field_text(c, "name", self.src);
                    let Some(body) = c.child_by_field_name("body") else {
                        continue;
                    };
                    if name.is_empty() {
                        continue;
                    }
                    let id = self.b.id(&[&name]);
                    let new = rust_t_params(
                        c.child_by_field_name("type_parameters"),
                        &self.tparams,
                        self.src,
                    );
                    let outer = std::mem::replace(&mut self.tparams, new);
                    for j in 0..body.child_count() {
                        if let Some(m) = body.child(j)
                            && matches!(m.kind(), "function_item" | "function_signature_item")
                        {
                            self.rust_method(&name, &id, m, true);
                            // `.D`: a default that a method call can reach, at any depth.
                            let on = rust_self_kind(m, self.src);
                            if m.kind() == "function_item" && on != 'n' {
                                let m = field_text(m, "name", self.src);
                                self.b.res.rs_mods.push(format!(".D\t{name}\t{m}\t{on}"));
                            }
                        }
                    }
                    self.tparams = outer;
                }
                "mod_item" => {
                    if let Some(body) = c.child_by_field_name("body") {
                        self.rust_trait_methods(body);
                    }
                }
                _ => {}
            }
        }
    }

    /// Go `rustImpl`: the methods of an `impl Type { ... }` (or `impl Trait for Type`) block,
    /// scoped under the implemented type's name.
    fn rust_impl(&mut self, n: Node<'_>) {
        let type_name = rust_type_name(n.child_by_field_name("type"), self.src);
        if type_name.is_empty() {
            return;
        }
        // D-197: upstream names the impl's node by the type as written (`Stack<T>`, `&Ref`), so
        // an impl of a type nothing declares, or of a generic one, still has its own node.
        if let Some(t) = n.child_by_field_name("type") {
            let text = trim_space(&node_text(t, self.src)).to_string();
            // Spelled differently, the text takes the plain id: it must not claim it from the
            // struct (`Ex<'_>` and `&Foo` fold to the id of `Ex` and `Foo`).
            let id = if text == type_name {
                self.b.id(&[&type_name])
            } else {
                self.b.plain_id(&[&text])
            };
            let is_declared_alias =
                id == self.b.plain_id(&[&type_name]) && self.type_decls.contains_key(&type_name);
            if !is_declared_alias {
                self.b.add_node(&id, &text, line(n));
            }
        }
        let new = rust_t_params(
            n.child_by_field_name("type_parameters"),
            &self.tparams,
            self.src,
        );
        let outer = std::mem::replace(&mut self.tparams, new);
        // The field table types an impl only for a struct of the same scope that the impl names
        // by a bare name the file declares once: not a path, an import, an alias or a macro.
        let bare = n.child_by_field_name("type").is_some_and(|t| {
            t.kind() == "type_identifier"
                || (t.kind() == "generic_type"
                    && t.child_by_field_name("type")
                        .is_some_and(|b| b.kind() == "type_identifier"))
        });
        // `new` holds the type parameters of this impl and of the items around it.
        self.impl_scope = (bare
            && !self.tparams.contains(&type_name)
            && self.type_decls.get(&type_name) == Some(&1))
        .then(|| field_scope(n))
        .flatten();
        // D-414: a type that a `use` or a glob brings from another file.
        self.impl_owner = (bare
            && !self.tparams.contains(&type_name)
            && !self.type_decls.contains_key(&type_name))
        .then(|| field_scope(n))
        .flatten()
        .and_then(|s| self.scopes.get(&s))
        .map(|s| self.type_key(type_name.clone(), s, mod_depth(n)))
        .filter(|k| k.contains('\x01'));
        self.impl_args = self.type_args(n);
        self.rust_impl_body(n, &type_name);
        self.impl_args.clear();
        self.impl_scope = None;
        self.impl_owner = None;
        self.tparams = outer;
    }

    fn rust_impl_body(&mut self, n: Node<'_>, type_name: &str) {
        let type_id = self.b.id(&[type_name]);
        self.rust_type_refs(&type_id, n.child_by_field_name("trait"), "implements");
        let Some(body) = n.child_by_field_name("body") else {
            return;
        };
        let trait_ = n
            .child_by_field_name("trait")
            .map(|t| rust_type_name(Some(t), self.src));
        let written = n
            .child_by_field_name("type")
            .map(|t| node_text(t, self.src));
        let written = written.as_deref().unwrap_or("");
        let path = written.split('<').next().unwrap_or("");
        let scoped = path.contains("::") && !rs_own_path(path, &self.b.file, mod_depth(n));
        // No concrete type argument (`impl Conn<Open>`) and no `cfg`.
        let plain = self.no_cfg_items.contains(&n.start_byte())
            && n.child_by_field_name("type")
                .and_then(|t| t.child_by_field_name("type_arguments"))
                .is_none_or(|a| {
                    (0..a.named_child_count())
                        .filter_map(|i| a.named_child(i))
                        .all(|a| {
                            a.kind() == "lifetime"
                                || self.tparams.contains(&*node_text(a, self.src))
                        })
                });
        // The methods the `impl` writes, for `.w`.
        let mut written_methods = Vec::new();
        // A `cfg` above a method, or an inner one of the body.
        let (mut cfg, mut cfg_body) = (false, false);
        for i in 0..body.child_count() {
            let Some(m) = body.child(i) else { continue };
            match m.kind() {
                "attribute_item" => cfg |= rs_names_cfg(m, self.src),
                "inner_attribute_item" => cfg_body |= rs_names_cfg(m, self.src),
                "function_item" | "line_comment" | "block_comment" => {}
                // Another item took the attribute.
                _ => cfg = false,
            }
            if m.kind() == "function_item" {
                let cfg = std::mem::take(&mut cfg) || cfg_body;
                self.rust_method(type_name, &type_id, m, false);
                let name = field_text(m, "name", self.src);
                let kind = if trait_.is_some() { 't' } else { 'i' };
                let on = rust_self_kind(m, self.src);
                written_methods.push((name.to_string(), on));
                let seen_by = (0..m.child_count())
                    .filter_map(|i| m.child(i))
                    .find(|c| c.kind() == "visibility_modifier")
                    .map(|c| {
                        let mut v = node_text(c, self.src).into_owned();
                        v.retain(|c| !gostd::unicode::is_space(c));
                        v
                    });
                // 1: the crate and beyond; 2: the parent module; 0: the module of the file.
                let public = match seen_by.as_deref() {
                    Some("pub") => 1,
                    Some("pub(crate)" | "pub(incrate)") => 3,
                    Some("pub(self)" | "pub(inself)") => 0,
                    // `super` in an inline `mod` does not leave the file. A path names an
                    // ancestor module: the parent at least.
                    Some(v)
                        if mod_depth(n) == 0 && (v == "pub(super)" || v.starts_with("pub(in")) =>
                    {
                        2
                    }
                    _ => 0,
                };
                let of = trait_.as_deref().unwrap_or("");
                // D-414: only a plain `impl` of the type, at the top and under no `cfg`, gives
                // the type of another file its methods.
                let owner = self
                    .impl_owner
                    .as_ref()
                    .filter(|_| plain && !cfg && mod_depth(n) == 0)
                    .cloned();
                let mods = &mut self.b.res.rs_mods;
                mods.push(format!(
                    ".m\t{type_name}.{name}\t{kind}\t{on}\t{public}\t{of}"
                ));
                if let Some(k) = owner {
                    mods.push(format!(".o\t{type_name}.{name}\t{k}"));
                }
                if scoped {
                    mods.push(format!(".s\t{type_name}.{name}"));
                }
                if trait_.is_some() && rs_delegates(m, type_name, &name, self.src) {
                    mods.push(format!(".r\t{type_name}.{name}"));
                }
            }
        }
        // `.w`: a trait's `impl` as the wrapper check reads it: whether the type is written from
        // `std`, whether it is a type parameter (`1`, `impl<T> Tr for T`) or a reference to one
        // (`2`, `for &T`), its methods, and the bounds of the parameter behind the wrappers.
        if let (Some(tr), Some(t)) = (&trait_, n.child_by_field_name("type")) {
            let mut inner = t;
            while inner.kind() == "reference_type"
                && let Some(x) = inner.child_by_field_name("type")
            {
                inner = x;
            }
            let std = u8::from(rs_std_path(&node_text(inner, self.src)));
            let param = |x: Node<'_>| {
                x.kind() == "type_identifier" && self.tparams.contains(&*node_text(x, self.src))
            };
            let blanket = match (param(t), param(inner)) {
                (true, _) => 1,
                (_, true) => 2,
                _ => 0,
            };
            // A reference gives a wrapper only what takes `self` by value.
            let methods: Vec<&str> = written_methods
                .iter()
                .filter(|(_, on)| blanket != 2 || *on == 'v')
                .map(|(m, _)| m.as_str())
                .collect();
            let methods = methods.join(",");
            let mut arg = inner;
            while let Some(x) = rs_behind(arg, self.src) {
                arg = x;
            }
            let bounds: Vec<String> = rs_bounds(&[Some(n)], self.src)
                .get(&*node_text(arg, self.src))
                .into_iter()
                .flatten()
                .filter(|b| {
                    !matches!(
                        b.kind(),
                        "lifetime" | "removed_trait_bound" | "line_comment" | "block_comment"
                    ) && !rs_std_path(&node_text(**b, self.src))
                })
                .map(|b| rust_type_name(Some(*b), self.src))
                .collect();
            let bounds = bounds.join(",");
            self.b.res.rs_mods.push(format!(
                ".w\t{type_name}\t{tr}\t{std}\t{blanket}\t{methods}\t{bounds}"
            ));
        }
    }

    /// A method of `type_name`: a node the type contains, a `Def` for `x.method()` call sites,
    /// the types of its signature and the calls of its body. A trait signature (upstream
    /// `function_signature_item`) has no body. It is a plain `Def`, not an abstract one: abstract
    /// would hide it from `Store::method(x)`, the one call that names the trait.
    fn rust_method(&mut self, type_name: &str, type_id: &str, m: Node<'_>, step_aside: bool) {
        let mname = field_text(m, "name", self.src);
        if mname.is_empty() {
            return;
        }
        let mut mid = self.b.id(&[type_name, &mname]);
        if step_aside {
            // `trait Shape { fn area }` and `mod a { impl Shape { fn area } }` fold to one id.
            let base = mid.clone();
            let mut n = 1;
            while self.b.seen.contains(&mid) {
                mid = if n == 1 {
                    make_id(&[&base, "decl"])
                } else {
                    make_id(&[&base, "decl", &n.to_string()])
                };
                n += 1;
            }
        }
        self.b
            .add_node(&mid, &format!("{type_name}.{mname}()"), line(m));
        self.b.res.edges.push(Edge {
            source: type_id.into(),
            target: (&mid).into(),
            relation: Relation::METHOD,
            confidence: Confidence::EXTRACTED,
            source_file: self.b.src,
            source_location: line(m),
            ..Edge::default()
        });
        // Register under the bare method name so `x.method()` call sites resolve.
        self.b.res.defs.push(Def {
            id: (&mid).into(),
            name: mname.into_owned().into(),
            file: (&self.b.file).into(),
            trait_method: step_aside,
            ..Def::default()
        });
        self.rust_signature(&mid, m);
        self.rust_calls(m.child_by_field_name("body"), &mid, Some(type_name));
    }

    /// The declared type of the field `f` names when `f` is `self.field`: `f` is the callee of
    /// `self.field.m()`, so its `value` is the `self.field` expression.
    fn self_field_type(&self, owner: Option<&str>, f: Node<'_>) -> Option<String> {
        let o = f.child_by_field_name("value")?;
        if o.kind() != "field_expression"
            || node_text(o.child_by_field_name("value")?, self.src) != "self"
        {
            return None;
        }
        let fname = node_text(o.child_by_field_name("field")?, self.src);
        // `\x03`: the resolver reads the field from the file that declares the type.
        if let Some(k) = &self.impl_owner {
            return Some(format!("\x03{k}\x03{fname}"));
        }
        let at = format!("{}\0{}\0{fname}", self.impl_scope?, owner?);
        // A field of a type parameter is what this impl says of it, or nothing.
        if let Some((i, wrapped, default)) = self.generic_fields.get(&at) {
            let (i, wrapped) = (*i, *wrapped);
            let mut key = match self.impl_args.get(i) {
                Some(k) => k.clone(),
                None if self.impl_args.is_empty() => default.clone(),
                None => String::new(),
            };
            if key.is_empty() {
                key = self.method_bound(f, i);
            }
            return Some(format!("\x04{}", rs_mark(wrapped, &key)));
        }
        let ty = self.field_types.get(&at).filter(|t| !t.is_empty()).cloned();
        // A declared field of a type that does not bind (`HashMap`, a clash): no edge.
        ty.or_else(|| self.declared.contains_key(&at).then(|| "\x02".to_string()))
    }

    /// Go `rustUse`: the module path of a `use` declaration as an import. Grouped
    /// (`use a::{b, c}`) and aliased uses record the leading path; the names bound under it are
    /// kept too, since `use crate::a` names a module.
    fn rust_use(&mut self, n: Node<'_>) {
        let before = self.b.res.imps.len();
        self.rust_use_imp(n);
        // D-181: the modules upstream makes an `imports_from` edge to.
        if self.b.res.imps.len() > before
            && let Some(arg) = n.child_by_field_name("argument")
            && let Some(imp) = self.b.res.imps.last_mut()
        {
            imp.up = rust_use_modules(arg, self.src);
        }
    }

    fn rust_use_imp(&mut self, n: Node<'_>) {
        let src = self.src;
        let Some(arg) = n.child_by_field_name("argument") else {
            return;
        };
        let Some(p) = arg.child_by_field_name("path") else {
            self.b.imp(&node_text(arg, src), line(n));
            return;
        };
        let mut spec = node_text(p, src).into_owned();
        // Each name of a group is resolved through the spec.
        if arg.kind() == "scoped_use_list" {
            spec = rs_head(spec);
        }
        self.b.imp(&spec, line(n));
        // Go indexes `Imps[len-1]`, the previous one if `imp` took an empty spec.
        let Some(imp) = self.b.res.imps.last_mut() else {
            return;
        };
        // A bare `pub use` re-exports its names (upstream `_rust_pub_use`).
        imp.export = (0..n.child_count())
            .filter_map(|i| n.child(i))
            .any(|c| c.kind() == "visibility_modifier" && node_text(c, src) == "pub");
        match arg.kind() {
            "scoped_identifier" => imp.names = vec![field_text(arg, "name", src).into_owned()],
            "use_as_clause" => {
                if let Some(a) = arg.child_by_field_name("alias") {
                    imp.binds.push(node_text(a, src).into_owned());
                }
            }
            "scoped_use_list" => {
                if let Some(list) = arg.child_by_field_name("list") {
                    for i in 0..list.child_count() {
                        let Some(c) = list.child(i) else { continue };
                        match c.kind() {
                            "identifier" | "scoped_identifier" => {
                                imp.names.push(node_text(c, src).into_owned());
                            }
                            // `use a::b::{self}` binds `b`; `use a::{b as c}` binds `c`.
                            "self" => {
                                if let Some(p) = arg.child_by_field_name("path") {
                                    let p = node_text(p, src);
                                    imp.binds
                                        .push(p.rsplit("::").next().unwrap_or("").to_string());
                                }
                            }
                            "use_as_clause" => {
                                if let Some(a) = c.child_by_field_name("alias") {
                                    imp.binds.push(node_text(a, src).into_owned());
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// A bare call `name(..)` whose callee identifier is `f`. `c` is the call node, or the macro
    /// that holds the call, and `ups` its [`climb`].
    fn bare_call(&mut self, f: Node<'_>, c: Node<'_>, ups: &[Node<'_>], caller_id: &str) {
        let src = self.src;
        let name = node_text(f, src);
        // A local names no free function. A name that a `use` binds
        // is the item of the module that the path names, or no item.
        // A `use` of the file does not reach into an inline module.
        let imp = self.used.get(&*name).filter(|_| mods_in(ups) == 0);
        if rust_bound(c, ups, &name, src, self.bound_in.get_mut()) {
            self.b
                .call_recv(caller_id, &name, RS_SHADOWED_RECV, line(f));
        } else if use_in_scope(ups, &name, src, &self.uses_in) || imp.is_some_and(String::is_empty)
        {
            self.b.call_recv(caller_id, &name, RS_LOCAL_RECV, line(f));
        } else if let Some(path) = imp {
            let recv = format!("{RS_USED_RECV}{path}");
            self.b.call_recv(caller_id, &name, &recv, line(f));
        } else {
            self.b.call(caller_id, &name, line(f));
        }
    }

    /// B44: a call `name(..)` among the tokens of an expression macro's arguments is a bare call.
    /// A name after `.`, `::` or `#`, before `!`, or starting uppercase is no call.
    /// `c` is the macro, and `ups` its [`climb`].
    fn token_tree_calls(&mut self, t: Node<'_>, c: Node<'_>, ups: &[Node<'_>], caller_id: &str) {
        for i in 0..t.child_count() {
            let Some(n) = t.child(i) else { continue };
            if n.kind() == "token_tree" {
                self.token_tree_calls(n, c, ups, caller_id);
            } else if n.kind() == "identifier"
                && t.child(i + 1).is_some_and(|x| {
                    x.kind() == "token_tree" && self.src.get(x.start_byte() as usize) == Some(&b'(')
                })
                && !(i > 0
                    && t.child(i - 1)
                        .is_some_and(|p| matches!(p.kind(), "." | "::" | "#")))
                && !node_text(n, self.src).starts_with(gostd::unicode::is_upper)
                && !RUST_TRAIT_METHOD_BLOCKLIST
                    .contains(&gostd::strings::to_lower(&node_text(n, self.src)).as_str())
            {
                self.bare_call(n, c, ups, caller_id);
            }
        }
    }

    /// Go `rustCalls`: walks a function body and records each call site. Direct calls (`f()`),
    /// path calls (`mod::f()`), and method calls (`x.f()`) all record the trailing name; macro
    /// invocations (`f!()`) record the macro name.
    ///
    /// `owner` is the type of the enclosing impl. A call `self.field.m()` there takes the type
    /// the struct declares for `field` as its receiver, so it binds to that type's `m`.
    fn rust_calls(&mut self, body: Option<Node<'_>>, caller_id: &str, owner: Option<&str>) {
        let src = self.src;
        let mask = *CALL_KINDS
            .get()
            .expect("kinds::register_kinds not called before extract_rust");
        // B44: macro-argument calls come after every parsed call, so a parsed call wins the dedupe.
        let mut deferred = Vec::new();
        let Some(body) = body else { return };
        let outer = climb(body);
        let func = outer.first().copied();
        let mut climber = Climber::new(body, outer);
        let mut locals = func.map(|f| self.local_types(f)).unwrap_or_default();
        if let Some(ty) = locals.remove("->")
            && let Some(d) = self.b.res.defs.last_mut().filter(|d| &*d.id == caller_id)
        {
            d.returns = ty.into();
        }
        let parsed = self.b.res.calls.len();
        walk_kinds(Some(body), mask, |c| {
            let ups = climber.climb(c);
            match c.kind() {
                "call_expression" => {
                    let Some(f) = c.child_by_field_name("function") else {
                        return true;
                    };
                    match f.kind() {
                        "identifier" => self.bare_call(f, c, &ups, caller_id),
                        "scoped_identifier" => {
                            if let Some(name) = f.child_by_field_name("name") {
                                let mut recv = recv_text(Some(f), Some(name), src);
                                if rs_root_path(&recv) {
                                    let Some(root) = file_root(&recv, mods_in(&ups)) else {
                                        return true;
                                    };
                                    recv = root;
                                }
                                // `task::f()`, `crate::task::f()`, `crate::f()`: the path ends
                                // in a module.
                                if recv.rsplit("::").next().is_some_and(|l| {
                                    l.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
                                }) {
                                    recv = format!("{RS_MODULE_RECV}{recv}");
                                }
                                self.b
                                    .call_recv(caller_id, &node_text(name, src), &recv, line(c));
                            }
                        }
                        "field_expression" => {
                            if let Some(fld) = f.child_by_field_name("field") {
                                let mut recv = recv_text(Some(f), Some(fld), src);
                                if !nested_impl(&ups, body)
                                    && let Some(t) = self
                                        .self_field_type(owner, f)
                                        .or_else(|| self.layered_type(owner, f))
                                        .or_else(|| {
                                            local_type(&locals, f, &ups, func, src).cloned()
                                        })
                                {
                                    // `\x02`: the pointer answers these itself, so a bare `\x02`
                                    // tells the resolver that the call binds to nothing.
                                    let t = if t.trim_start_matches('\x04').starts_with('\x02')
                                        && RS_POINTER_METHODS.contains(&&*node_text(fld, src))
                                    {
                                        "\x02"
                                    } else {
                                        &t
                                    };
                                    let near = match t {
                                        "\x02" => String::new(),
                                        _ => rs_near_uses(
                                            &mut self.b,
                                            &ups,
                                            src,
                                            &mut self.near_uses,
                                        ),
                                    };
                                    if (f.child_by_field_name("value")).is_some_and(|v| {
                                        rs_bare_value(v).kind() == "struct_expression"
                                    }) {
                                        recv = RS_LITERAL_RECV.to_string();
                                    }
                                    recv = format!("{RS_TYPED_RECV}{t}{near}\0{recv}");
                                }
                                self.b
                                    .call_recv(caller_id, &node_text(fld, src), &recv, line(c));
                            }
                        }
                        _ => {}
                    }
                }
                "macro_invocation" => {
                    let Some(mut m) = c.child_by_field_name("macro") else {
                        return true;
                    };
                    if m.kind() == "scoped_identifier" {
                        match m.child_by_field_name("name") {
                            Some(x) => m = x,
                            None => return true,
                        }
                    }
                    let name = node_text(m, src);
                    self.b.call_recv(caller_id, &name, RS_MACRO_RECV, line(c));
                    if macro_args_are_exprs(&name) {
                        let at = self.b.res.calls.len();
                        for i in 0..c.child_count() {
                            if let Some(t) = c.child(i).filter(|t| t.kind() == "token_tree") {
                                self.token_tree_calls(t, c, &ups, caller_id);
                            }
                        }
                        deferred.extend(self.b.res.calls.drain(at..));
                    }
                }
                _ => {}
            }
            true
        });
        // D-423: a parsed call of the same name is the one edge, with its own confidence
        let calls = &self.b.res.calls[parsed..];
        deferred.retain(|d| {
            !calls
                .iter()
                .any(|c| (c.caller_id, c.callee, c.recv) == (d.caller_id, d.callee, d.recv))
        });
        for c in &mut deferred {
            let recv = &self.b.res.call_text[c.recv as usize];
            let marked = format!("{RS_MACRO_ARG_RECV}{recv}");
            c.recv = self.b.text(&marked);
        }
        self.b.res.calls.extend(deferred);
    }
}

/// Upstream `_RUST_TRAIT_METHOD_BLOCKLIST`: a macro-argument callee with one of these names is dropped.
const RUST_TRAIT_METHOD_BLOCKLIST: [&str; 40] = [
    "new",
    "default",
    "parse",
    "from_str",
    "now",
    "clone",
    "into",
    "from",
    "to_string",
    "to_owned",
    "len",
    "is_empty",
    "iter",
    "next",
    "build",
    "start",
    "run",
    "init",
    "app",
    "get",
    "set",
    "push",
    "pop",
    "insert",
    "remove",
    "contains",
    "collect",
    "map",
    "filter",
    "unwrap",
    "expect",
    "ok",
    "err",
    "some",
    "none",
    "send",
    "recv",
    "lock",
    "read",
    "write",
];

/// B44: macros whose arguments are expressions (the allowlist), not a DSL.
fn macro_args_are_exprs(name: &str) -> bool {
    name.starts_with("debug_assert")
        || matches!(
            name,
            "assert"
                | "assert_eq"
                | "assert_ne"
                | "dbg"
                | "eprint"
                | "eprintln"
                | "format"
                | "format_args"
                | "panic"
                | "print"
                | "println"
                | "todo"
                | "unimplemented"
                | "unreachable"
                | "vec"
                | "write"
                | "writeln"
                | "error"
                | "warn"
                | "info"
                | "debug"
                | "trace"
        )
}

#[cfg(test)]
#[path = "tests/rust.rs"]
mod rust_tests;

/// D-181 (upstream `extractors/rust.py:219-266, 1008-1035` at 0.9.126): the module names a `use`
/// makes an `imports_from` edge to: the last path segment of its argument (with an `as` alias
/// kept), or for a group that of each of its bindings.
fn rust_use_modules(arg: Node<'_>, src: &[u8]) -> Vec<String> {
    let grouped = matches!(arg.kind(), "use_list" | "scoped_use_list");
    let raw = node_text(arg, src);
    let first = if grouped {
        raw.to_string()
    } else {
        rust_use_path_written(&raw).unwrap_or_else(|| raw.to_string())
    };
    let mut out = Vec::new();
    // A group's own edge is dropped by upstream (`extract.py:15041`); its bindings stay.
    let m = rust_use_module(&first);
    if !grouped && !m.is_empty() {
        out.push(m);
    }
    if grouped {
        let mut bindings = Vec::new();
        rust_use_bindings(arg, src, "", "", &mut bindings);
        for (b, at) in bindings {
            let w = rust_use_path_written(&b).unwrap_or(b);
            let m = rust_use_module(&w);
            if !m.is_empty() {
                // The binding's own line rides after a tab (`rust.py:_rust_use_bindings`).
                out.push(format!("{m}\t{at}"));
            }
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// Upstream `_rust_use_module`.
fn rust_use_module(argument: &str) -> String {
    let clean = argument.split('{').next().unwrap_or_default();
    let clean = clean
        .trim_end_matches(':')
        .trim_end_matches('*')
        .trim_end_matches(':');
    trim_space(clean.rsplit("::").next().unwrap_or_default()).to_string()
}

/// `written` with each comment as a space.
fn rs_uncomment(written: &str) -> Option<String> {
    let mut clean = String::new();
    let mut rest = written;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix("/*")
            && let Some(end) = r.find("*/")
        {
            clean.push(' ');
            rest = &r[end + 2..];
        } else if rest.starts_with("//") {
            clean.push(' ');
            rest = rest.find('\n').map_or("", |i| &rest[i..]);
        } else {
            let ch = rest.chars().next()?;
            clean.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    Some(clean)
}

/// Upstream `_rust_use_path_info(...)["written"]`: the text without comments, trimmed; `None`
/// when it holds no path segment.
fn rust_use_path_written(written: &str) -> Option<String> {
    let clean = rs_uncomment(written)?;
    let clean = trim_space(&clean);
    let path = trim_space(clean.split(" as ").next().unwrap_or_default());
    let mut segments: Vec<&str> = path
        .trim_start_matches(':')
        .split("::")
        .map(trim_space)
        .filter(|p| !p.is_empty())
        .collect();
    if segments.last() == Some(&"*") {
        segments.pop();
    }
    if path.is_empty() || segments.is_empty() {
        return None;
    }
    Some(clean.to_string())
}

/// Upstream `_rust_use_bindings`: each binding of a `use` tree as the argument of the plain `use`
/// that binds the same name; paths keep their text as written.
fn rust_use_bindings(
    n: Node<'_>,
    src: &[u8],
    prefix: &str,
    self_path: &str,
    out: &mut Vec<(String, u32)>,
) {
    let kind = n.kind();
    let at = line(n).0;
    if kind == "use_list" {
        for i in 0..n.named_child_count() {
            if let Some(c) = n.named_child(i) {
                rust_use_bindings(c, src, prefix, self_path, out);
            }
        }
        return;
    }
    if kind == "scoped_use_list" {
        let (path, group) = (n.child_by_field_name("path"), n.child_by_field_name("list"));
        if let Some(group) = group {
            let between = &src[n.start_byte() as usize..group.start_byte() as usize];
            let mut lead = format!("{prefix}{}", go_text(between));
            // Long by comments or space is not a long path: only the path is cut.
            if lead.len() > 256 {
                let code = rs_uncomment(&lead).unwrap_or_default();
                let segments: Vec<&str> = code
                    .split("::")
                    .map(trim_space)
                    .filter(|s| !s.is_empty())
                    .collect();
                lead = match segments.join("::") {
                    path if path.is_empty() => path,
                    path => rs_head(path) + "::",
                };
            }
            let owner = path.map_or_else(String::new, |p| {
                rs_head(format!("{prefix}{}", node_text(p, src)))
            });
            rust_use_bindings(group, src, &lead, &owner, out);
        }
        return;
    }
    let (mut node, mut alias) = (Some(n), String::new());
    if kind == "use_as_clause" {
        node = n.child_by_field_name("path");
        if let Some(p) = node {
            alias = go_text(&src[p.end_byte() as usize..n.end_byte() as usize]).into_owned();
        }
    }
    let Some(node) = node else { return };
    if node.kind() == "self" && !self_path.is_empty() {
        out.push((format!("{self_path}{alias}"), at));
    } else if matches!(
        node.kind(),
        "use_wildcard" | "identifier" | "scoped_identifier" | "crate" | "self" | "super"
    ) {
        out.push((format!("{prefix}{}{alias}", node_text(node, src)), at));
    }
}
