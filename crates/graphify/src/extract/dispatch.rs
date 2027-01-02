//! Port of `dispatch.go`: C# interface dispatch (`dispatches_to` edges).
//!
//! [`resolve_c_sharp_dispatch`] is shared API (graphify-rs-ihc.18): its signature is proposed
//! here, Go-shaped; the resolve owner may change it.

use crate::fasthash::{HashMap, HashSet};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use gostd::path;

use super::extract::Result;
use super::kotlin_calls::{KtSig, kt_overrides};
use super::resolve::contains;
use crate::model::{Confidence, Edge, Node, Relation, Text, file_of, is_value, loc_of, rel};

/// Go `resolveCSharpDispatch` (`dispatch.go:27`): links a C# interface's method to the
/// implementing method when the interface has exactly one implementer owning exactly one
/// same-named method.
///
/// A call through a constructor-injected dependency (`_report.Build()` where `_report` is an
/// `IReport`) resolves to the interface's method node, because that is what the call site names.
/// Nothing joins it to `Report.Build()`, so a directed walk stops at the interface. One
/// `dispatches_to` edge per method reconnects every call that reaches it.
///
/// Single-owner only: walking `implements` to the one type that can serve the call mirrors the
/// runtime, guessing among several implementers would not. Purely additive: the call edge to the
/// interface method stays. Confidence is INFERRED. It only reads nodes and edges and returns the
/// edges it adds.
///
/// Go ranges over two maps (`dispatch.go:76`, `:89`), so its edge order is random; `build_parts`
/// sorts the edges later. Here the maps are `BTreeMap`s: the order is by interface id, then by
/// method name.
///
/// Shared with resolve.rs (graphify-rs-ihc.18): signature proposed here; the resolve owner may change it.
///
/// #930: a nested type implements an interface only when no other type does, as in D-394. An
/// explicit member (`int IFoo.M()`) implements that of `IFoo` alone, before a public `M()`:
/// `explicit` gives the interface of each.
pub(crate) fn resolve_c_sharp_dispatch(
    results: &[Cow<'_, Result>],
    nodes: &[Vec<Node>],
    edges: &[Vec<Edge>],
    explicit: &HashMap<&str, Text>,
) -> Vec<Edge> {
    let nested = (results.iter().flat_map(|r| &r.cs_nested))
        .filter_map(|e| Some(e.strip_prefix("T ")?.split(' ').nth(2)?.into()))
        .collect();
    let of = Members::Explicit(explicit);
    resolve_dispatch(nodes, edges, &[".cs"], &HashSet::default(), &nested, of)
}

/// [`Members::Explicit`]: the interface is not known.
pub(crate) const UNSURE: &str = "?";

/// How the members of an interface pair with those of the type that implements it.
#[derive(Clone, Copy)]
enum Members<'a> {
    /// one with one, by name
    One,
    /// the same, but each C# one in the map is of the interface with that id alone; "" is one that
    /// the type does not list
    Explicit(&'a HashMap<&'a str, Text>),
    Kotlin(&'a HashMap<String, KtSig>),
}

/// graphify-rs-0gc.91 (D-105): the same pass for Java (`.java`) and Kotlin (`.kt`, `.kts`),
/// each language on its own: an `implements` edge is resolved by name, so a Java type and a
/// Kotlin namesake are a collision.
/// `later` holds the ids of the later Java overloads (D-128), which are no candidates; `sigs` pairs
/// the Kotlin ones (D-564). D-394: the
/// Kotlin types in `nested` implement an interface only when no other type does.
pub(crate) fn resolve_jvm_dispatch(
    nodes: &[Vec<Node>],
    edges: &[Vec<Edge>],
    later: &HashSet<String>,
    nested: &HashSet<Text>,
    sigs: &HashMap<String, KtSig>,
) -> Vec<Edge> {
    let mut made = resolve_dispatch(nodes, edges, &[".java"], later, nested, Members::One);
    made.extend(resolve_dispatch(
        nodes,
        edges,
        &[".kt", ".kts"],
        &HashSet::default(),
        nested,
        Members::Kotlin(sigs),
    ));
    made
}

/// D-204: the same pass for Swift protocols (upstream `swift_dispatch.py`), both ends in a
/// `.swift` file.
pub(crate) fn resolve_swift_dispatch(nodes: &[Vec<Node>], edges: &[Vec<Edge>]) -> Vec<Edge> {
    let none = HashSet::default();
    resolve_dispatch(
        nodes,
        edges,
        &[".swift"],
        &none,
        &HashSet::default(),
        Members::One,
    )
}

fn resolve_dispatch(
    nodes: &[Vec<Node>],
    edges: &[Vec<Edge>],
    sfx: &[&str],
    later: &HashSet<String>,
    nested: &HashSet<Text>,
    of: Members<'_>,
) -> Vec<Edge> {
    let in_lang = |n: Option<&Node>| is_lang_node(n, sfx);
    // Both ends of every edge made here are nodes of one language.
    if !nodes.iter().flatten().any(|n| in_lang(Some(n))) {
        return Vec::new();
    }
    // No interface with an implementer: nothing to join.
    // interface id -> implementer ids
    let mut implementers: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for e in edges.iter().flatten() {
        if e.relation == Relation::IMPLEMENTS {
            implementers.entry(&e.target).or_default().insert(&e.source);
        }
    }
    if implementers.is_empty() {
        return Vec::new();
    }
    // The only owners whose methods are read.
    let joined: HashSet<&str> = implementers
        .iter()
        .flat_map(|(i, impls)| impls.iter().copied().chain([*i]))
        .collect();
    // The last node of an id, kept only when it is a C# one: every use below asks for that.
    let mut node: HashMap<&str, &Node> = HashMap::default();
    for n in nodes.iter().flatten() {
        // D-390, D-391: a field named like a method is no candidate.
        if is_value(&n.attributes) {
            continue;
        }
        if in_lang(Some(n)) {
            node.insert(&n.id, n);
        } else if !node.is_empty() {
            node.remove(n.id.as_str());
        }
    }

    // owner id -> bare name (of an explicit C# one: interface id, NUL, name) -> method ids
    let mut methods: BTreeMap<&str, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    let defines = rel("defines");
    for e in edges.iter().flatten() {
        // `defines`: a C# property (#340).
        if (e.relation == Relation::CONTAINS
            || e.relation == Relation::METHOD
            || e.relation == defines)
            && joined.contains(e.source.as_str())
            && !later.contains(e.target.as_str())
        {
            let Some(m) = node.get(e.target.as_str()) else {
                continue;
            };
            let name = bare_method_name(&m.label);
            if name.is_empty() {
                continue;
            }
            let iface = match of {
                Members::Explicit(x) => x.get(e.target.as_str()).map(|id| id.as_str()),
                _ => None,
            };
            let key = match iface {
                Some("") => continue,
                Some(id) => format!("{id}\0{name}"),
                None => name.to_string(),
            };
            let ids = methods
                .entry(&e.source)
                .or_default()
                .entry(key)
                .or_default();
            // One of the unknown is enough.
            if ids.is_empty() || iface != Some(UNSURE) && !contains(ids, &e.target) {
                ids.push(e.target.to_string());
            }
        }
    }

    let mut made = Vec::new();
    for (iface_id, impls) in &mut implementers {
        if impls.iter().any(|id| !nested.contains(*id)) {
            impls.retain(|id| !nested.contains(*id));
        }
        if impls.len() != 1 {
            continue;
        }
        let Some(&impl_id) = impls.first() else {
            continue;
        };
        // Both ends must be C# declarations: `implements` is resolved by name, so a
        // cross-language pair is a name collision, not an implementation.
        if !in_lang(node.get(iface_id).copied()) || !in_lang(node.get(impl_id).copied()) {
            continue;
        }
        let Some(declared_by_name) = methods.get(iface_id) else {
            continue;
        };
        for (name, declared) in declared_by_name {
            let own = |name: &str| methods.get(impl_id).and_then(|m| m.get(name));
            let mut candidates = own(name);
            if let Members::Explicit(_) = of {
                // An interface can implement a member of its base explicitly too.
                let (iface, name) = name.split_once('\0').unwrap_or((iface_id, name));
                candidates = own(&format!("{iface}\0{name}")).or_else(|| {
                    let unsure = iface == UNSURE || own(&format!("{UNSURE}\0{name}")).is_some();
                    own(name).filter(|_| !unsure)
                });
            }
            let candidates = candidates.map_or(&[][..], Vec::as_slice);
            let pairs = match (&declared[..], candidates, of) {
                (_, _, Members::Kotlin(sigs)) => kt_overrides(declared, candidates, sigs),
                ([d], [c], _) => vec![(d, c)],
                _ => Vec::new(),
            };
            for (d, c) in pairs.into_iter().filter(|(d, c)| d != c) {
                let imp = node[c.as_str()];
                made.push(Edge {
                    source: d.into(),
                    target: c.into(),
                    relation: Relation::DISPATCHES_TO,
                    confidence: Confidence::INFERRED,
                    source_file: file_of(&imp.source_file),
                    source_location: loc_of(&imp.source_location),
                    ..Edge::default()
                });
            }
        }
    }
    made
}

/// Go `isCSharpNode`, for any suffixes.
fn is_lang_node(n: Option<&Node>, sfx: &[&str]) -> bool {
    n.is_some_and(|n| sfx.iter().any(|s| n.source_file.ends_with(s)))
}

/// Go `bareMethodName`: a method node's own name: `Report.Build()` -> `Build`. Case is kept: C#
/// is case sensitive. The name is cut at the first parenthesis rather than by stripping a
/// trailing `()`, so a label that ever carried a signature still matches.
fn bare_method_name(label: &str) -> &str {
    let label = label.find('(').map_or(label, |i| &label[..i]);
    label.rfind('.').map_or(label, |i| &label[i + 1..])
}

/// Past this many implementers a Go interface is skipped, not truncated (upstream
/// `_MAX_IMPLICIT_IMPLEMENTERS`).
const GO_MAX_IMPLEMENTERS: usize = 10;

/// D-136 (graphify-rs-0gc.37, upstream `go_dispatch.py`): a Go type implements an interface by
/// owning a method of every name the interface requires, embedded interfaces included. Each
/// interface method then gets a `dispatches_to` edge to the same-named method of every such
/// type, INFERRED at 0.85, 0.75 or 0.65 for one, two or more implementers.
///
/// Types are `(directory, name)`. An interface with no methods, a type set, or an embedded
/// type that is no interface of its directory is skipped (its method set is unknown), as is
/// one with more than ten implementers. An unexported required name restricts the
/// implementers to the interface's directory. A type with two methods of one name is skipped
/// for that method. `nodes` gives each implementer's file and line.
pub(crate) fn resolve_go_dispatch(results: &[Cow<'_, Result>], nodes: &[Vec<Node>]) -> Vec<Edge> {
    type Key = (String, String);
    struct Iface {
        skip: bool,
        embeds: Vec<String>,
    }
    let mut ifaces: BTreeMap<Key, Iface> = BTreeMap::new();
    // owner -> method name -> ids; an interface's own methods are the abstract ones.
    let mut own: BTreeMap<Key, BTreeMap<&str, Vec<&str>>> = BTreeMap::new();
    let mut types: BTreeMap<Key, BTreeMap<&str, Vec<&str>>> = BTreeMap::new();
    for r in results
        .iter()
        .filter(|r| crate::langfamily::has_ext(&r.file, ".go"))
    {
        let dir = path::dir(&r.file);
        for line in &r.go_ifaces {
            let (name, rest) = line.split_once(' ').unwrap_or((line, ""));
            let i = ifaces
                .entry((dir.clone(), name.to_string()))
                .or_insert(Iface {
                    skip: false,
                    embeds: Vec::new(),
                });
            match rest.strip_prefix('+') {
                Some(e) => i.embeds.push(e.to_string()),
                None => i.skip |= rest == "!",
            }
        }
        for d in r.defs.iter().filter(|d| !d.owner.is_empty()) {
            let m = if d.is_abstract { &mut own } else { &mut types };
            m.entry((dir.clone(), d.owner.to_string()))
                .or_default()
                .entry(&d.name)
                .or_default()
                .push(&d.id);
        }
    }
    // Each interface by its place in `ifaces`, with those it embeds. One is known when all it
    // embeds are: they are counted down from the ones that embed nothing, so a cycle never is.
    let at: HashMap<&Key, usize> = ifaces.keys().zip(0..).collect();
    let mut embeds: Vec<Vec<usize>> = vec![Vec::new(); at.len()];
    let mut users = embeds.clone();
    let mut waits = vec![0; at.len()];
    let mut ready = Vec::new();
    for (i, (k, iface)) in ifaces.iter().enumerate() {
        waits[i] = iface.embeds.len() + usize::from(iface.skip);
        for e in &iface.embeds {
            if let Some(&e) = at.get(&(k.0.clone(), e.clone())) {
                embeds[i].push(e);
                users[e].push(i);
            }
        }
        if waits[i] == 0 {
            ready.push(i);
        }
    }
    let mut known = vec![false; at.len()];
    while let Some(i) = ready.pop() {
        known[i] = true;
        for &u in &users[i] {
            waits[u] -= 1;
            if waits[u] == 0 {
                ready.push(u);
            }
        }
    }
    let named: Vec<Vec<&str>> = (ifaces.keys())
        .map(|k| {
            own.get(k)
                .map_or_else(Vec::new, |m| m.keys().copied().collect())
        })
        .collect();
    // The last interface that read each one.
    let mut read_by = vec![usize::MAX; at.len()];
    // The names the interface `i` requires; `None` when they are not all known, or more than any
    // type has.
    let most = types.values().map(BTreeMap::len).max().unwrap_or_default();
    let mut required = |i: usize| -> Option<BTreeSet<&str>> {
        let mut names = BTreeSet::new();
        let mut todo = if known[i] { vec![i] } else { Vec::new() };
        while let Some(e) = todo.pop() {
            if std::mem::replace(&mut read_by[e], i) != i {
                names.extend(named[e].iter().copied());
                todo.extend(&embeds[e]);
            }
            if names.len() > most {
                return None;
            }
        }
        Some(names)
    };

    // The types that own a method of each name, in the order of `types`.
    let mut owners: HashMap<&str, Vec<&Key>> = HashMap::default();
    for (t, ms) in types.iter().filter(|(t, _)| !ifaces.contains_key(*t)) {
        for name in ms.keys() {
            owners.entry(name).or_default().push(t);
        }
    }

    let mut found: Vec<(&str, &str, f64)> = Vec::new();
    for (k, methods) in &own {
        let Some(needed) = (at.get(k).and_then(|&i| required(i))).filter(|n| !n.is_empty()) else {
            continue;
        };
        let local = needed
            .iter()
            .any(|n| !n.starts_with(gostd::unicode::is_upper));
        // An implementer owns the rarest required name too.
        let rarest = (needed.iter())
            .map(|n| owners.get(n).map_or(&[][..], Vec::as_slice))
            .min_by_key(|ts| ts.len())
            .unwrap_or_default();
        let impls: Vec<&Key> = rarest
            .iter()
            .copied()
            .filter(|t| (!local || t.0 == k.0) && needed.iter().all(|n| types[*t].contains_key(n)))
            .take(GO_MAX_IMPLEMENTERS + 1)
            .collect();
        if impls.is_empty() || impls.len() > GO_MAX_IMPLEMENTERS {
            continue;
        }
        let score = match impls.len() {
            1 => 0.85,
            2 => 0.75,
            _ => 0.65,
        };
        for t in impls {
            for (name, declared) in methods {
                if let ([src], Some([dst])) =
                    (declared.as_slice(), types[t].get(name).map(Vec::as_slice))
                    && src != dst
                {
                    found.push((src, dst, score));
                }
            }
        }
    }
    let wanted: HashSet<&str> = found.iter().map(|f| f.1).collect();
    let node: HashMap<&str, &Node> = nodes
        .iter()
        .flatten()
        .filter(|n| wanted.contains(n.id.as_str()))
        .map(|n| (n.id.as_str(), n))
        .collect();
    let mut seen: HashSet<(&str, &str)> = HashSet::default();
    let mut made = Vec::new();
    for (src, dst, score) in found {
        let Some(imp) = node.get(dst) else { continue };
        if !seen.insert((src, dst)) {
            continue;
        }
        made.push(Edge {
            source: src.into(),
            target: dst.into(),
            relation: Relation::DISPATCHES_TO,
            confidence: Confidence::INFERRED,
            confidence_score: score,
            source_file: file_of(&imp.source_file),
            source_location: loc_of(&imp.source_location),
            ..Edge::default()
        });
    }
    made
}
