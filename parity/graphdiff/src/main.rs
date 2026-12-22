//! graphdiff: node and edge sets of two graph.json files against an allowlist (README.md).
//! usage: graphdiff <allow.toml> <corpus> <go graph.json> <rs graph.json> [<corpus> <go> <rs>]...
//!        graphdiff --upstream [--baseline <file>] <corpus> <upstream graph.json> <rs graph.json> [<corpus> <up> <rs>]...
//! Exit 0: every difference is allowed and every rule was used. 1: not. 2: bad input.

use gostd::json::{self, Value};
use gostd::regexp::Regexp;
use gostd::toml;
use std::collections::{BTreeMap, BTreeSet};
use std::process::ExitCode;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Node {
    id: String,
    label: String,
    file_type: String,
    source_file: String,
    source_location: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Edge {
    source: String,
    target: String,
    relation: String,
    confidence: String,
    source_file: String,
}

#[derive(Clone, Debug, Default)]
struct Graph {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Add,
    Remove,
    Change,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Node,
    Edge,
}

/// One difference. `add` means only in Rust, `remove` only in Go.
#[derive(Debug)]
struct Diff {
    op: Op,
    kind: Kind,
    key: String,
    relation: String,
    files: Vec<String>,
    /// The node id, or both edge endpoints.
    ids: Vec<String>,
    /// Node labels (both sides for a change); empty for edges.
    labels: Vec<String>,
    detail: String,
}

struct Rule {
    id: String,
    corpus: Option<String>,
    /// Match rule: op and kind set. Rename rule: rename set instead.
    op: Option<Op>,
    kind: Option<Kind>,
    relation: Option<String>,
    source_file: Option<String>,
    node_id: Option<String>,
    label: Option<String>,
    /// Go id (whole-id regex) and the Rust id template (`$1`, `${name}`).
    rename: Option<(Regexp, String)>,
}

impl Rule {
    fn applies(&self, corpus: &str) -> bool {
        self.corpus.as_deref().is_none_or(|c| c == corpus)
    }

    fn matches(&self, d: &Diff, corpus: &str) -> bool {
        self.applies(corpus)
            && self.op == Some(d.op)
            && self.kind == Some(d.kind)
            && self.relation.as_ref().is_none_or(|r| *r == d.relation)
            && self
                .source_file
                .as_ref()
                .is_none_or(|g| d.files.iter().any(|f| glob(g, f)))
            && any_glob(&self.node_id, &d.ids)
            && any_glob(&self.label, &d.labels)
    }
}

fn any_glob(pat: &Option<String>, of: &[String]) -> bool {
    pat.as_ref().is_none_or(|g| of.iter().any(|s| glob(g, s)))
}

/// `*` matches any run of characters (`/` included), `?` one character.
fn glob(pat: &str, s: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let s: Vec<char> = s.chars().collect();
    let (mut i, mut j, mut star, mut mark) = (0, 0, None, 0);
    while j < s.len() {
        if i < p.len() && (p[i] == '?' || p[i] == s[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some(i);
            mark = j;
            i += 1;
        } else if let Some(st) = star {
            i = st + 1;
            mark += 1;
            j = mark;
        } else {
            return false;
        }
    }
    while i < p.len() && p[i] == '*' {
        i += 1;
    }
    i == p.len()
}

const RULE_KEYS: [&str; 10] = [
    "id",
    "corpus",
    "op",
    "kind",
    "relation",
    "source_file",
    "node_id",
    "label",
    "rename_from",
    "rename_to",
];

fn parse_rules(src: &[u8]) -> Result<Vec<Rule>, String> {
    let top = toml::decode(src).map_err(|e| e.to_string())?;
    let mut tables = Vec::new();
    for (k, v) in &top {
        match (k.as_str(), v) {
            ("rule", toml::Value::ArrayOfTables(ts)) => tables = ts.iter().collect(),
            _ => {
                return Err(format!(
                    "unexpected top-level key {k:?}: only [[rule]] is allowed"
                ));
            }
        }
    }
    tables
        .iter()
        .enumerate()
        .map(|(n, t)| parse_rule(n + 1, t))
        .collect()
}

fn parse_rule(n: usize, t: &toml::Table) -> Result<Rule, String> {
    let at = |m: String| format!("rule {n}: {m}");
    for k in t.keys() {
        if !RULE_KEYS.contains(&k.as_str()) {
            return Err(at(format!("unknown key {k:?}")));
        }
    }
    let get = |k: &str| -> Result<Option<String>, String> {
        match t.get(k) {
            None => Ok(None),
            Some(toml::Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(at(format!("{k} must be a string"))),
        }
    };
    let id = get("id")?.ok_or_else(|| at("id (a D-id) is required".into()))?;
    let op = match get("op")?.as_deref() {
        None => None,
        Some("add") => Some(Op::Add),
        Some("remove") => Some(Op::Remove),
        Some("change") => Some(Op::Change),
        Some(o) => return Err(at(format!("op {o:?} is not add, remove or change"))),
    };
    let kind = match get("kind")?.as_deref() {
        None => None,
        Some("node") => Some(Kind::Node),
        Some("edge") => Some(Kind::Edge),
        Some(k) => return Err(at(format!("kind {k:?} is not node or edge"))),
    };
    let relation = get("relation")?;
    let rename = match (get("rename_from")?, get("rename_to")?) {
        (None, None) => None,
        (Some(from), Some(to)) => {
            let re = Regexp::compile(&format!("^(?:{from})$"))
                .map_err(|e| at(format!("rename_from: {e}")))?;
            Some((re, to))
        }
        _ => return Err(at("rename_from and rename_to go together".into())),
    };
    if rename.is_some() {
        if op.is_some()
            || kind.is_some()
            || relation.is_some()
            || ["source_file", "node_id", "label"]
                .iter()
                .any(|k| t.contains_key(*k))
        {
            return Err(at(
                "a rename rule takes only id, corpus, rename_from, rename_to".into(),
            ));
        }
    } else if op.is_none() || kind.is_none() {
        return Err(at(
            "op and kind are required (or rename_from and rename_to)".into(),
        ));
    }
    if relation.is_some() && kind == Some(Kind::Node) {
        return Err(at("relation applies to edges only".into()));
    }
    if t.contains_key("label") && kind == Some(Kind::Edge) {
        return Err(at("label applies to nodes only".into()));
    }
    Ok(Rule {
        id,
        corpus: get("corpus")?,
        op,
        kind,
        relation,
        source_file: get("source_file")?,
        node_id: get("node_id")?,
        label: get("label")?,
        rename,
    })
}

fn field(o: &BTreeMap<String, Value>, k: &str) -> String {
    match o.get(k) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(v) => String::from_utf8_lossy(&json::marshal(v).unwrap_or_default()).into_owned(),
    }
}

fn parse_graph(data: &[u8]) -> Result<Graph, String> {
    let root: Value = json::unmarshal(data).map_err(|e| e.to_string())?;
    let Value::Object(root) = &root else {
        return Err("not a JSON object".into());
    };
    let items = |k: &str| -> Result<Vec<_>, String> {
        match root.get(k) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(a)) => a
                .iter()
                .map(|v| match v {
                    Value::Object(o) => Ok(o),
                    _ => Err(format!("{k}: element is not an object")),
                })
                .collect(),
            Some(_) => Err(format!("{k} is not an array")),
        }
    };
    let nodes = items("nodes")?
        .into_iter()
        .map(|o| Node {
            id: field(o, "id"),
            label: field(o, "label"),
            file_type: field(o, "file_type"),
            source_file: field(o, "source_file"),
            source_location: field(o, "source_location"),
        })
        .collect();
    let edges = items("links")?
        .into_iter()
        .map(|o| Edge {
            source: field(o, "source"),
            target: field(o, "target"),
            relation: field(o, "relation"),
            confidence: field(o, "confidence"),
            source_file: field(o, "source_file"),
        })
        .collect();
    Ok(Graph { nodes, edges })
}

/// Applies the rename rules of `corpus` to the Go graph's node ids and edge endpoints.
fn rename(g: &mut Graph, rules: &[Rule], corpus: &str, hits: &mut [usize]) {
    let mut map = |id: &mut String| {
        for (i, r) in rules.iter().enumerate() {
            if let Some((re, to)) = &r.rename
                && r.applies(corpus)
                && re.match_string(id)
            {
                hits[i] += 1;
                *id = re.replace_all_string(id, to);
                return;
            }
        }
    };
    for n in &mut g.nodes {
        map(&mut n.id);
    }
    for e in &mut g.edges {
        map(&mut e.source);
        map(&mut e.target);
    }
}

fn quote(s: &str) -> String {
    format!("{s:?}")
}

fn diff_nodes(go: &Graph, rs: &Graph, out: &mut Vec<Diff>) {
    fn by_id(g: &Graph) -> BTreeMap<&str, &Node> {
        g.nodes.iter().map(|n| (n.id.as_str(), n)).collect()
    }
    let (a, b) = (by_id(go), by_id(rs));
    let ids: BTreeSet<_> = a.keys().chain(b.keys()).copied().collect();
    let mk = |op, key: &str, files: Vec<String>, labels: Vec<String>, detail: String| Diff {
        op,
        kind: Kind::Node,
        key: key.to_string(),
        relation: String::new(),
        files,
        ids: vec![key.to_string()],
        labels,
        detail,
    };
    for id in ids {
        match (a.get(id), b.get(id)) {
            (Some(x), None) => out.push(mk(
                Op::Remove,
                id,
                vec![x.source_file.clone()],
                vec![x.label.clone()],
                x.label.clone(),
            )),
            (None, Some(y)) => out.push(mk(
                Op::Add,
                id,
                vec![y.source_file.clone()],
                vec![y.label.clone()],
                y.label.clone(),
            )),
            (Some(x), Some(y)) if x != y => {
                let mut d = Vec::new();
                for (name, p, q) in [
                    ("label", &x.label, &y.label),
                    ("file_type", &x.file_type, &y.file_type),
                    ("source_file", &x.source_file, &y.source_file),
                    ("source_location", &x.source_location, &y.source_location),
                ] {
                    if p != q {
                        d.push(format!("{name} {} -> {}", quote(p), quote(q)));
                    }
                }
                out.push(mk(
                    Op::Change,
                    id,
                    vec![x.source_file.clone(), y.source_file.clone()],
                    vec![x.label.clone(), y.label.clone()],
                    d.join(", "),
                ));
            }
            _ => {}
        }
    }
}

fn diff_edges(go: &Graph, rs: &Graph, out: &mut Vec<Diff>) {
    type Key = (String, String, String);
    type Rest = Vec<(String, String)>; // (confidence, source_file)
    let group = |g: &Graph| {
        let mut m: BTreeMap<Key, Rest> = BTreeMap::new();
        for e in &g.edges {
            let k = (e.source.clone(), e.target.clone(), e.relation.clone());
            m.entry(k)
                .or_default()
                .push((e.confidence.clone(), e.source_file.clone()));
        }
        m.values_mut().for_each(|v| v.sort());
        m
    };
    let (a, b) = (group(go), group(rs));
    let keys: BTreeSet<_> = a.keys().chain(b.keys()).collect();
    for k in keys {
        // drop the pairs both sides have, then pair the rest as changes
        let (mut xs, mut ys) = (
            a.get(k).cloned().unwrap_or_default(),
            b.get(k).cloned().unwrap_or_default(),
        );
        xs.retain(|x| match ys.iter().position(|y| y == x) {
            Some(p) => {
                ys.remove(p);
                false
            }
            None => true,
        });
        let mk = |op, files: Vec<String>, detail: String| Diff {
            op,
            kind: Kind::Edge,
            key: format!("{} -> {}", k.0, k.1),
            relation: k.2.clone(),
            files,
            ids: vec![k.0.clone(), k.1.clone()],
            labels: Vec::new(),
            detail,
        };
        let shown =
            |(c, f): &(String, String)| format!("confidence {} source_file {}", quote(c), quote(f));
        for i in 0..xs.len().max(ys.len()) {
            out.push(match (xs.get(i), ys.get(i)) {
                (Some(x), Some(y)) => mk(
                    Op::Change,
                    vec![x.1.clone(), y.1.clone()],
                    format!("{} -> {}", shown(x), shown(y)),
                ),
                (Some(x), None) => mk(Op::Remove, vec![x.1.clone()], shown(x)),
                (None, Some(y)) => mk(Op::Add, vec![y.1.clone()], shown(y)),
                (None, None) => unreachable!(),
            });
        }
    }
}

/// Differences between Go's graph (renamed by the rename rules) and Rust's that no rule allows.
/// `hits[i]` counts the uses of `rules[i]`.
fn compare(
    rules: &[Rule],
    corpus: &str,
    mut go: Graph,
    rs: &Graph,
    hits: &mut [usize],
) -> (usize, Vec<Diff>) {
    rename(&mut go, rules, corpus, hits);
    let mut all = Vec::new();
    diff_nodes(&go, rs, &mut all);
    diff_edges(&go, rs, &mut all);
    let total = all.len();
    all.retain(|d| {
        let mut allowed = false;
        for (i, r) in rules.iter().enumerate() {
            if r.matches(d, corpus) {
                hits[i] += 1;
                allowed = true;
            }
        }
        !allowed
    });
    (total, all)
}

/// Rules that applied to one of the compared `corpora` and were never used.
fn unused<'a>(rules: &'a [Rule], corpora: &[&str], hits: &[usize]) -> Vec<&'a Rule> {
    let seen = |r: &Rule| r.corpus.as_deref().is_none_or(|c| corpora.contains(&c));
    rules
        .iter()
        .zip(hits)
        .filter(|(r, h)| **h == 0 && seen(r))
        .map(|(r, _)| r)
        .collect()
}

fn describe(d: &Diff) -> String {
    let op = match d.op {
        Op::Add => "add (rust only)",
        Op::Remove => "remove (go only)",
        Op::Change => "change",
    };
    let (kind, rel) = match d.kind {
        Kind::Node => ("node", String::new()),
        Kind::Edge => ("edge", format!(" [{}]", d.relation)),
    };
    format!("{op} {kind} {}{rel}: {}", quote(&d.key), d.detail)
}

/// Counts of the items of `it`.
fn count<K: Ord>(it: impl Iterator<Item = K>) -> BTreeMap<K, usize> {
    let mut m = BTreeMap::new();
    for k in it {
        *m.entry(k).or_insert(0) += 1;
    }
    m
}

fn total<K>(m: &BTreeMap<K, usize>) -> usize {
    m.values().sum()
}

fn sum<K>(v: Vec<(K, usize)>) -> usize {
    v.iter().map(|(_, n)| n).sum()
}

/// How many items `a` has that `b` lacks, per key (multiset difference).
fn only<K: Ord + Clone>(a: &BTreeMap<K, usize>, b: &BTreeMap<K, usize>) -> Vec<(K, usize)> {
    let diff = |(k, n): (&K, &usize)| {
        let d = n.saturating_sub(*b.get(k).unwrap_or(&0));
        (d > 0).then(|| (k.clone(), d))
    };
    a.iter().filter_map(diff).collect()
}

/// Indices of the nodes of `g` with no exact (label, source_file) match in `other`, in node order.
fn unmatched(g: &Graph, other: &Graph) -> Vec<usize> {
    let mut budget = count(other.nodes.iter().map(|n| (&n.label, &n.source_file)));
    let mut out = Vec::new();
    for (i, n) in g.nodes.iter().enumerate() {
        match budget.get_mut(&(&n.label, &n.source_file)) {
            Some(b) if *b > 0 => *b -= 1,
            _ => out.push(i),
        }
    }
    out
}

/// Pairs each upstream node lacking an exact match with an unmatched Rust node at the same
/// (source_file, source_location, file_type), candidates in (label, id) order, and gives the Rust
/// node the upstream label. Returns the relabelled Rust graph and the pair count.
fn pair_relabelled(up: &Graph, rs: &Graph) -> (Graph, usize) {
    let key = |g: &Graph, i: usize| {
        let n: &Node = &g.nodes[i];
        (n.label.clone(), n.id.clone())
    };
    let mut ui = unmatched(up, rs);
    let mut ri = unmatched(rs, up);
    ui.sort_by_key(|&i| key(up, i));
    ri.sort_by_key(|&i| key(rs, i));
    let mut out = rs.clone();
    let mut paired = 0;
    for u in ui {
        let un = &up.nodes[u];
        if un.source_location.is_empty() {
            continue;
        }
        let same = |r: &usize| {
            let n = &rs.nodes[*r];
            (&n.source_file, &n.source_location, &n.file_type)
                == (&un.source_file, &un.source_location, &un.file_type)
        };
        if let Some(p) = ri.iter().position(same) {
            out.nodes[ri.remove(p)].label = un.label.clone();
            paired += 1;
        }
    }
    (out, paired)
}

/// Upstream against Rust by (label, source_file): ids differ by design. An edge is its relation and
/// the (label, source_file) of its ends. Counts per relation of what only one side has. Nodes that
/// differ only by label are paired first and counted as `labels differ`.
fn upstream_summary(corpus: &str, up: &Graph, rs: &Graph) -> String {
    let (rs, differ) = pair_relabelled(up, rs);
    let rs = &rs;
    let ident = |g: &Graph| {
        let ids: BTreeMap<_, _> = g
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), (n.label.clone(), n.source_file.clone())))
            .collect();
        let end = |id: &str| {
            ids.get(id)
                .cloned()
                .unwrap_or_else(|| (id.to_string(), String::new()))
        };
        let edges = count(
            g.edges
                .iter()
                .map(|e| (e.relation.clone(), end(&e.source), end(&e.target))),
        );
        (count(ids.values().cloned()), edges)
    };
    let ((un, ue), (rn, re)) = (ident(up), ident(rs));
    let mut out = format!(
        "== {corpus}: upstream {} nodes {} edges, rs {} nodes {} edges\nnodes only in upstream: {}, only in rs: {}\nlabels differ: {differ}\nedges per relation (only in upstream / only in rs):\n",
        total(&un),
        total(&ue),
        total(&rn),
        total(&re),
        sum(only(&un, &rn)),
        sum(only(&rn, &un))
    );
    let mut rel: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for ((r, ..), n) in only(&ue, &re) {
        rel.entry(r).or_default().0 += n;
    }
    for ((r, ..), n) in only(&re, &ue) {
        rel.entry(r).or_default().1 += n;
    }
    for (r, (u, s)) in rel {
        out += &format!("  {r}: {u} / {s}\n");
    }
    out
}

/// Per corpus: nodes only in upstream, nodes only in rs, per relation (only in upstream, only in rs),
/// and the `labels differ` count (None when the text has no such line).
type Stats = (
    usize,
    usize,
    BTreeMap<String, (usize, usize)>,
    Option<usize>,
);

/// Reads the text `upstream_summary` prints. A corpus upstream produced no graph for has no entry.
fn parse_summary(text: &str) -> BTreeMap<String, Stats> {
    let mut m: BTreeMap<String, Stats> = BTreeMap::new();
    let mut cur: Option<String> = None;
    let pair = |s: &str, sep: &str| {
        let (a, b) = s.split_once(sep)?;
        Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("== ") {
            cur = rest
                .split_once(": upstream ")
                .filter(|(_, r)| !r.starts_with("produced no graph"))
                .map(|(c, _)| c.to_string());
            if let Some(c) = &cur {
                m.entry(c.clone()).or_default();
            }
        } else if let (Some(c), Some(r)) = (&cur, line.strip_prefix("nodes only in upstream: "))
            && let Some((u, s)) = pair(r, ", only in rs: ")
        {
            let e = m.entry(c.clone()).or_default();
            (e.0, e.1) = (u, s);
        } else if let (Some(c), Some(r)) = (&cur, line.strip_prefix("labels differ: "))
            && let Ok(k) = r.trim().parse()
        {
            m.entry(c.clone()).or_default().3 = Some(k);
        } else if let (Some(c), Some(r)) = (&cur, line.strip_prefix("  "))
            && let Some((rel, n)) = r.rsplit_once(": ")
            && let Some(p) = pair(n, " / ")
        {
            m.entry(c.clone()).or_default().2.insert(rel.to_string(), p);
        }
    }
    m
}

/// What grew against the baseline, one `<corpus> <what>: <baseline> -> <now>` line each, and whether
/// any number shrank. A relation or corpus the baseline lacks counts as 0 / missing.
fn baseline_growth(
    base: &BTreeMap<String, Stats>,
    now: &BTreeMap<String, Stats>,
) -> (Vec<String>, bool) {
    let (mut grew, mut shrank) = (Vec::new(), false);
    for (c, (nu, nr, rels, nl)) in now {
        let Some((bu, br, brels, bl)) = base.get(c) else {
            grew.push(format!("{c} missing from the baseline"));
            continue;
        };
        let mut chk = |what: String, b: usize, n: usize| {
            if n > b {
                grew.push(format!("{c} {what}: {b} -> {n}"));
            }
            shrank |= n < b;
        };
        chk("nodes only in upstream".into(), *bu, *nu);
        chk("nodes only in rs".into(), *br, *nr);
        // an old baseline without the line does not gate it
        if let Some(b) = bl {
            chk("labels differ".into(), *b, nl.unwrap_or(0));
        }
        let keys: BTreeSet<_> = rels.keys().chain(brels.keys()).collect();
        for r in keys {
            let (b, n) = (
                brels.get(r).copied().unwrap_or_default(),
                rels.get(r).copied().unwrap_or_default(),
            );
            chk(format!("{r} only in upstream"), b.0, n.0);
            chk(format!("{r} only in rs"), b.1, n.1);
        }
    }
    (grew, shrank)
}

/// `--upstream [--baseline <file>] <corpus> <upstream graph.json> <rs graph.json> [...]`: prints the summaries.
/// Without a baseline it never fails on a difference; with one it fails when a number grew.
fn run_upstream(args: &[String]) -> Result<bool, String> {
    let (baseline, args) = match args {
        [f, p, rest @ ..] if f == "--baseline" => (Some(p), rest),
        _ => (None, args),
    };
    if args.is_empty() || !args.len().is_multiple_of(3) {
        return Err("usage: graphdiff --upstream [--baseline <file>] <corpus> <upstream graph.json> <rs graph.json> [<corpus> <up> <rs>]...".into());
    }
    let mut text = String::new();
    for c in args.chunks(3) {
        let load = |p: &str| {
            parse_graph(&std::fs::read(p).map_err(|e| format!("{p}: {e}"))?)
                .map_err(|e| format!("{p}: {e}"))
        };
        text += &upstream_summary(&c[0], &load(&c[1])?, &load(&c[2])?);
    }
    print!("{text}");
    let Some(p) = baseline else { return Ok(true) };
    let base = std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}"))?;
    let (grew, shrank) = baseline_growth(&parse_summary(&base), &parse_summary(&text));
    for l in &grew {
        eprintln!("{l}");
    }
    if shrank && grew.is_empty() {
        eprintln!("numbers shrank against {p}: lower the baseline (copy summary.txt over it)");
    }
    Ok(grew.is_empty())
}

const SHOWN: usize = 200;

fn run(args: &[String]) -> Result<bool, String> {
    if args.first().is_some_and(|a| a == "--upstream") {
        return run_upstream(&args[1..]);
    }
    if args.len() < 4 || !(args.len() - 1).is_multiple_of(3) {
        return Err("usage: graphdiff <allow.toml> <corpus> <go graph.json> <rs graph.json> [<corpus> <go> <rs>]...".into());
    }
    let read = |p: &str| std::fs::read(p).map_err(|e| format!("{p}: {e}"));
    let rules = parse_rules(&read(&args[0])?).map_err(|e| format!("{}: {e}", args[0]))?;
    let mut hits = vec![0; rules.len()];
    let mut ok = true;
    let mut names = Vec::new();
    for c in args[1..].chunks(3) {
        let load = |p: &str| parse_graph(&read(p)?).map_err(|e| format!("{p}: {e}"));
        let (go, rs) = (load(&c[1])?, load(&c[2])?);
        let counts = (
            go.nodes.len(),
            go.edges.len(),
            rs.nodes.len(),
            rs.edges.len(),
        );
        let (total, bad) = compare(&rules, &c[0], go, &rs, &mut hits);
        println!(
            "{}: go {} nodes {} edges, rs {} nodes {} edges: {} differences, {} allowed, {} not allowed",
            c[0],
            counts.0,
            counts.1,
            counts.2,
            counts.3,
            total,
            total - bad.len(),
            bad.len()
        );
        for d in bad.iter().take(SHOWN) {
            println!("  {}", describe(d));
        }
        if bad.len() > SHOWN {
            println!("  ... and {} more", bad.len() - SHOWN);
        }
        ok &= bad.is_empty();
        names.push(c[0].as_str());
    }
    for r in unused(&rules, &names, &hits) {
        println!(
            "unused rule {} (matches nothing on {}): remove it",
            r.id,
            r.corpus.as_deref().unwrap_or("any corpus")
        );
        ok = false;
    }
    println!("graphdiff: {}", if ok { "ok" } else { "FAILED" });
    Ok(ok)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("graphdiff: {e}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The committed allowlist must parse: CI skips the parity jobs on PRs, so nothing else loads
    /// it before a merge.
    #[test]
    fn committed_allowlist_parses() {
        let rules = parse_rules(include_bytes!("../allow.toml")).unwrap();
        assert!(!rules.is_empty());
    }

    /// Every allowlist rule must cite a row of the divergence register: a rebase that drops a
    /// row while keeping its rules would allow differences that nothing documents.
    #[test]
    fn committed_allowlist_ids_are_registered() {
        let register = include_str!("../../DIVERGENCES.md");
        for r in parse_rules(include_bytes!("../allow.toml")).unwrap() {
            let row = format!("\n| {} |", r.id);
            assert!(
                register.contains(&row),
                "allow.toml rule {} has no row in DIVERGENCES.md",
                r.id
            );
        }
    }

    fn node(id: &str, label: &str, file: &str) -> Node {
        Node {
            id: id.into(),
            label: label.into(),
            file_type: "code".into(),
            source_file: file.into(),
            source_location: "L1".into(),
        }
    }

    fn edge(s: &str, t: &str, rel: &str, file: &str) -> Edge {
        Edge {
            source: s.into(),
            target: t.into(),
            relation: rel.into(),
            confidence: "EXTRACTED".into(),
            source_file: file.into(),
        }
    }

    fn graph(nodes: Vec<Node>, edges: Vec<Edge>) -> Graph {
        Graph { nodes, edges }
    }

    fn rules(src: &str) -> Vec<Rule> {
        parse_rules(src.as_bytes()).unwrap()
    }

    /// (not allowed count, unused rule ids)
    fn check(src: &str, go: Graph, rs: Graph) -> (usize, Vec<String>) {
        let rules = rules(src);
        let mut hits = vec![0; rules.len()];
        let (_, bad) = compare(&rules, "c", go, &rs, &mut hits);
        (
            bad.len(),
            unused(&rules, &["c"], &hits)
                .iter()
                .map(|r| r.id.clone())
                .collect(),
        )
    }

    #[test]
    fn equal_graphs_and_empty_allowlist_pass() {
        let g = graph(
            vec![node("a", "A", "x.go")],
            vec![edge("a", "a", "calls", "x.go")],
        );
        assert_eq!(check("", g.clone(), g), (0, vec![]));
    }

    #[test]
    fn unmatched_difference_fails() {
        let go = graph(vec![node("a", "A", "x.go")], vec![]);
        let rs = graph(vec![node("a", "A", "x.go"), node("b", "B", "x.go")], vec![]);
        assert_eq!(check("", go, rs).0, 1);
    }

    #[test]
    fn rule_matches_op_kind_relation_and_glob() {
        let go = graph(vec![node("a", "A", "src/x.py")], vec![]);
        let rs = graph(
            vec![node("a", "A", "src/x.py")],
            vec![
                edge("a", "a", "imports", "src/x.py"),
                edge("a", "a", "calls", "other/y.py"),
            ],
        );
        let allow = r#"
[[rule]]
id = "D-100"
op = "add"
kind = "edge"
relation = "imports"
source_file = "src/*.py"
"#;
        // the calls edge is in another file with another relation: still not allowed
        assert_eq!(check(allow, go.clone(), rs.clone()), (1, vec![]));
        // a rule for the wrong op matches nothing: both edges fail and the rule is unused
        let wrong = allow.replace("\"add\"", "\"remove\"");
        assert_eq!(check(&wrong, go, rs), (2, vec!["D-100".into()]));
    }

    #[test]
    fn rule_matches_node_id_and_label_globs() {
        let go = graph(vec![node("a", "A", "x.py")], vec![]);
        let rs = graph(
            vec![
                node("a", "A", "x.py"),
                node("x_red", "RED", "x.py"),
                node("x_blue", "BLUE", "x.py"),
            ],
            vec![
                edge("a", "x_red", "uses", "x.py"),
                edge("a", "x_blue", "uses", "x.py"),
            ],
        );
        // node_id names the node, or either end of an edge: the blue node and edge still fail
        let by_id = "[[rule]]\nid = \"D-1\"\nop = \"add\"\nkind = \"node\"\nnode_id = \"*_red\"\n\
                     [[rule]]\nid = \"D-2\"\nop = \"add\"\nkind = \"edge\"\nnode_id = \"*_red\"\n";
        assert_eq!(check(by_id, go.clone(), rs.clone()), (2, vec![]));
        let by_label = "[[rule]]\nid = \"D-3\"\nop = \"add\"\nkind = \"node\"\nlabel = \"B*\"\n";
        assert_eq!(check(by_label, go, rs), (3, vec![]));
        // a label rule on edges is refused, as relation on nodes is
        let bad = "[[rule]]\nid = \"D\"\nop = \"add\"\nkind = \"edge\"\nlabel = \"x\"\n";
        assert!(parse_rules(bad.as_bytes()).is_err());
    }

    #[test]
    fn change_rule_matches_field_difference() {
        let go = graph(vec![node("a", "A", "x.go")], vec![]);
        let rs = graph(vec![node("a", "A2", "x.go")], vec![]);
        let allow = "[[rule]]\nid = \"D-101\"\nop = \"change\"\nkind = \"node\"\n";
        assert_eq!(check(allow, go, rs), (0, vec![]));
    }

    #[test]
    fn rename_rule_covers_node_and_incident_edges() {
        let go = graph(
            vec![node("pkg_old_f", "f()", "x.go"), node("g", "g()", "x.go")],
            vec![
                edge("pkg_old_f", "g", "calls", "x.go"),
                edge("g", "pkg_old_f", "calls", "x.go"),
            ],
        );
        let rs = graph(
            vec![node("pkg_new_f", "f()", "x.go"), node("g", "g()", "x.go")],
            vec![
                edge("pkg_new_f", "g", "calls", "x.go"),
                edge("g", "pkg_new_f", "calls", "x.go"),
            ],
        );
        let allow =
            "[[rule]]\nid = \"D-102\"\nrename_from = 'pkg_old_(.*)'\nrename_to = 'pkg_new_$1'\n";
        assert_eq!(check(allow, go, rs), (0, vec![]));
    }

    #[test]
    fn rename_is_anchored_and_per_corpus() {
        let go = graph(vec![node("xpkg_old_f", "f", "x.go")], vec![]);
        let rs = graph(vec![node("xpkg_new_f", "f", "x.go")], vec![]);
        let allow =
            "[[rule]]\nid = \"D-102\"\nrename_from = 'pkg_old_(.*)'\nrename_to = 'pkg_new_$1'\n";
        assert_eq!(
            check(allow, go.clone(), rs.clone()),
            (2, vec!["D-102".into()])
        );
        // a rule for another corpus neither applies nor counts as unused
        let other = format!("{allow}corpus = \"zzz\"\n");
        assert_eq!(check(&other, go, rs), (2, vec![]));
    }

    #[test]
    fn unused_rule_fails() {
        let g = graph(vec![node("a", "A", "x.go")], vec![]);
        let allow = "[[rule]]\nid = \"D-103\"\nop = \"add\"\nkind = \"node\"\n";
        assert_eq!(check(allow, g.clone(), g), (0, vec!["D-103".into()]));
    }

    #[test]
    fn duplicate_edges_pair_up() {
        let go = graph(
            vec![],
            vec![edge("a", "b", "calls", "x"), edge("a", "b", "calls", "x")],
        );
        let rs = graph(vec![], vec![edge("a", "b", "calls", "x")]);
        let (_, bad) = compare(&[], "c", go, &rs, &mut []);
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].op, Op::Remove);
    }

    #[test]
    fn bad_rules_are_rejected() {
        for src in [
            "[[rule]]\nop = \"add\"\nkind = \"node\"\n",
            "[[rule]]\nid = \"D\"\nop = \"zap\"\nkind = \"node\"\n",
            "[[rule]]\nid = \"D\"\nop = \"add\"\n",
            "[[rule]]\nid = \"D\"\nop = \"add\"\nkind = \"node\"\ntypo = \"x\"\n",
            "[[rule]]\nid = \"D\"\nrename_from = 'a'\n",
            "[[rule]]\nid = \"D\"\nop = \"add\"\nkind = \"node\"\nrelation = \"calls\"\n",
        ] {
            assert!(parse_rules(src.as_bytes()).is_err(), "{src}");
        }
    }

    #[test]
    fn glob_cases() {
        assert!(glob("a/*.py", "a/b/c.py"));
        assert!(glob("a/?.py", "a/b.py"));
        assert!(!glob("a/?.py", "a/bb.py"));
        assert!(glob("*", ""));
        assert!(!glob("a*b", "acd"));
    }

    #[test]
    fn parses_graph_json() {
        let g = parse_graph(
            br#"{"nodes":[{"id":"a","label":"A","file_type":"code","source_file":"x","source_location":"L3"}],
                 "links":[{"source":"a","target":"a","relation":"calls","confidence":"INFERRED","source_file":"x"}]}"#,
        )
        .unwrap();
        assert_eq!(
            g.nodes[0],
            Node {
                id: "a".into(),
                label: "A".into(),
                file_type: "code".into(),
                source_file: "x".into(),
                source_location: "L3".into()
            }
        );
        assert_eq!(g.edges[0].confidence, "INFERRED");
        assert!(parse_graph(b"[]").is_err());
    }

    #[test]
    fn upstream_summary_matches_by_label_and_file() {
        // ids differ; the calls edge matches by ends, the imports edge only upstream has does not
        let up = graph(
            vec![node("U1", "A", "x"), node("U2", "B", "x")],
            vec![
                edge("U1", "U2", "calls", "x"),
                edge("U1", "U2", "imports", "x"),
            ],
        );
        let rs = graph(
            vec![
                node("r1", "A", "x"),
                node("r2", "B", "x"),
                node("r3", "C", "y"),
            ],
            vec![edge("r1", "r2", "calls", "x")],
        );
        let s = upstream_summary("c", &up, &rs);
        assert!(
            s.contains("nodes only in upstream: 0, only in rs: 1"),
            "{s}"
        );
        assert!(s.contains("  imports: 1 / 0\n"), "{s}");
        assert!(!s.contains("calls"), "{s}");
    }

    fn stats(text: &str) -> BTreeMap<String, Stats> {
        parse_summary(text)
    }

    const BASE: &str = "== c: upstream 5 nodes 4 edges, rs 5 nodes 4 edges\nnodes only in upstream: 2, only in rs: 1\nedges per relation (only in upstream / only in rs):\n  calls: 3 / 1\n== d: upstream produced no graph (see the build log)\n";

    fn growth(now: &str) -> (Vec<String>, bool) {
        baseline_growth(&stats(BASE), &stats(now))
    }

    fn at(mut n: Node, loc: &str) -> Node {
        n.source_location = loc.into();
        n
    }

    #[test]
    fn relabelled_node_pairs_and_keeps_its_edge() {
        let up = graph(
            vec![node("U1", "A", "x"), at(node("U2", ".Write()", "x"), "L5")],
            vec![edge("U1", "U2", "calls", "x")],
        );
        let rs = graph(
            vec![
                node("r1", "A", "x"),
                at(node("r2", "failWriter.Write()", "x"), "L5"),
            ],
            vec![edge("r1", "r2", "calls", "x")],
        );
        let s = upstream_summary("c", &up, &rs);
        assert!(
            s.contains("nodes only in upstream: 0, only in rs: 0\nlabels differ: 1\n"),
            "{s}"
        );
        assert!(!s.contains("calls"), "{s}");
    }

    #[test]
    fn same_position_candidates_pair_by_label_then_id() {
        let up = graph(
            vec![at(node("U", "W", "x"), "L5")],
            vec![edge("U", "U", "calls", "x")],
        );
        let rs = graph(
            vec![
                at(node("r1", "b.W", "x"), "L5"),
                at(node("r2", "a.W", "x"), "L5"),
            ],
            vec![edge("r2", "r2", "calls", "x")],
        );
        // a.W sorts first, so it takes the upstream identity and its edge matches
        let s = upstream_summary("c", &up, &rs);
        assert!(
            s.contains("nodes only in upstream: 0, only in rs: 1\nlabels differ: 1\n"),
            "{s}"
        );
        assert!(!s.contains("calls"), "{s}");
    }

    #[test]
    fn labels_differ_is_gated_only_when_the_baseline_has_it() {
        let with = BASE.replace("only in rs: 1\n", "only in rs: 1\nlabels differ: 2\n");
        assert_eq!(
            baseline_growth(&stats(&with), &stats(&with)),
            (vec![], false)
        );
        let more = with.replace("differ: 2", "differ: 3");
        assert_eq!(
            baseline_growth(&stats(&with), &stats(&more)).0,
            ["c labels differ: 2 -> 3"]
        );
        assert_eq!(growth(&more), (vec![], false));
    }

    #[test]
    fn baseline_grows_fails() {
        let (g, _) = growth(
            &BASE
                .replace("calls: 3 / 1", "calls: 3 / 2")
                .replace("upstream: 2", "upstream: 3"),
        );
        assert_eq!(
            g,
            [
                "c nodes only in upstream: 2 -> 3",
                "c calls only in rs: 1 -> 2"
            ]
        );
    }

    #[test]
    fn baseline_equal_passes_and_shrink_passes() {
        assert_eq!(growth(BASE), (vec![], false));
        assert_eq!(
            growth(&BASE.replace("calls: 3 / 1", "calls: 2 / 1")),
            (vec![], true)
        );
    }

    #[test]
    fn baseline_new_relation_and_missing_corpus_fail() {
        let (g, _) =
            growth(&BASE.replace("  calls: 3 / 1\n", "  calls: 3 / 1\n  imports: 1 / 0\n"));
        assert_eq!(g, ["c imports only in upstream: 0 -> 1"]);
        let (g, _) = growth(&format!(
            "{BASE}== e: upstream 1 nodes 0 edges, rs 1 nodes 0 edges\nnodes only in upstream: 0, only in rs: 0\n"
        ));
        assert_eq!(g, ["e missing from the baseline"]);
    }
}
