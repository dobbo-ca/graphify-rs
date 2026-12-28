//! D-201: upstream 0.9.126 `_resolve_java_type_references` (`extractors/resolution.py:5395`): a Java
//! file that names a type by an explicit `import p.q.T`, which no corpus definition bears, takes the
//! edges that reach the stub `T` to a sourceless stub labelled `p.q.T`.

use crate::fasthash::{HashMap, HashSet};
use std::borrow::Cow;
use std::collections::BTreeMap;

use super::extract::Result;
use crate::idutil::make_id;
use crate::model::{Edge, File, Node, Relation, file_of, rel};

/// Retargets the edges of the Java files to the FQN stubs, and drops the stubs it left unreferenced.
/// An `imports` edge goes where a stub of the simple name exists in some Java file's references
/// (upstream's stubs share one id per name; here each file has its own).
pub(super) fn rewire(
    results: &[Cow<'_, Result>],
    nodes: &mut Vec<Vec<Node>>,
    edges: &mut [Vec<Edge>],
) {
    // Per Java file: simple name -> FQN of its explicit imports.
    // and make_id(simple name) -> simple name, for the `imports` edges.
    type Names = HashMap<String, String>;
    let mut imports: HashMap<File, (Names, Names)> = HashMap::default();
    for r in results
        .iter()
        .filter(|r| crate::langfamily::has_ext(&r.file, ".java"))
    {
        let (mut m, mut ids) = (HashMap::default(), HashMap::default());
        for im in &r.imps {
            let (spec, wild) = (&im.spec, format!("w {}", im.spec));
            if !spec.contains('.') || r.java_ovl.contains(&wild) {
                continue;
            }
            let simple = spec.rsplit('.').next().unwrap_or_default();
            if simple.chars().next().is_some_and(gostd::unicode::is_upper) {
                m.insert(simple.to_string(), spec.clone());
                ids.insert(make_id(&[simple]), simple.to_string());
            }
        }
        if !m.is_empty() {
            imports.insert(file_of(&r.file), (m, ids));
        }
    }
    if imports.is_empty() {
        return;
    }
    let stub: HashMap<&str, &str> = nodes
        .iter()
        .flatten()
        .filter(|n| {
            n.source_file.is_empty() && n.label.chars().next().is_some_and(gostd::unicode::is_upper)
        })
        .map(|n| (n.id.as_str(), n.label.as_str()))
        .collect();
    let supertype =
        |r: Relation| r == Relation::INHERITS || r == Relation::IMPLEMENTS || r == rel("extends");
    let repoint = |r: Relation| supertype(r) || r == Relation::IMPORTS || r == Relation::REFERENCES;
    // The simple names that a Java file's reference reaches as a stub.
    let named: HashSet<&str> = edges
        .iter()
        .flatten()
        .filter(|e| {
            (supertype(e.relation) || e.relation == Relation::REFERENCES)
                && imports.contains_key(&e.source_file)
        })
        .filter_map(|e| stub.get(e.target.as_str()).copied())
        .collect();
    let mut made: BTreeMap<String, String> = BTreeMap::new();
    let mut from: HashSet<String> = HashSet::default();
    for e in edges.iter_mut().flatten() {
        let Some((m, ids)) = imports.get(&e.source_file) else {
            continue;
        };
        if !repoint(e.relation) {
            continue;
        }
        let fqn = if e.relation == Relation::IMPORTS {
            // Its target is the id of the last segment of an import, a concept the stub shares.
            ids.get(e.target.as_str())
                .filter(|s| named.contains(s.as_str()))
                .and_then(|s| m.get(s))
        } else {
            stub.get(e.target.as_str()).and_then(|l| m.get(*l))
        };
        let Some(fqn) = fqn else { continue };
        let id = made.entry(fqn.clone()).or_insert_with(|| make_id(&[fqn]));
        from.insert(e.target.to_string());
        e.target = (&*id).into();
    }
    if made.is_empty() {
        return;
    }
    let live: HashSet<&str> = edges
        .iter()
        .flatten()
        .flat_map(|e| [e.source.as_str(), e.target.as_str()])
        .collect();
    let dead: HashSet<String> = from
        .into_iter()
        .filter(|id| !live.contains(id.as_str()))
        .collect();
    let fresh: Vec<Node> = made
        .iter()
        .map(|(fqn, id)| Node {
            id: id.into(),
            label: fqn.into(),
            file_type: "code".into(),
            ..Node::default()
        })
        .collect();
    for part in nodes.iter_mut() {
        part.retain(|n| !dead.contains(n.id.as_str()));
    }
    nodes.push(fresh);
}
