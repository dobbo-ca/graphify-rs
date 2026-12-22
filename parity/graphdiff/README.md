# graphdiff

Compares two `graph.json` files and fails on any difference that `allow.toml` does not allow.

```
graphdiff <allow.toml> <corpus> <go graph.json> <rs graph.json> [<corpus> <go> <rs>]...
graphdiff --upstream <corpus> <upstream graph.json> <rs graph.json> [<corpus> <up> <rs>]...
```

Exit 0: all differences allowed and all rules used. 1: a difference is not allowed, or a rule is unused.
2: bad arguments, unreadable file, or a bad allowlist. Run by CI only (`parity/README.md`).

## What is compared

- Nodes by `id`: `label`, `file_type`, `source_file`, `source_location`.
- Edges (`links`) by (`source`, `target`, `relation`): `confidence`, `source_file`. Edges that share a key
  are paired after the identical ones are dropped. Direction counts: `a -> b` is not `b -> a`.
- Not compared: communities, cohesion, the report, hyperedges, `graph` attributes.

A difference is one of:

| op | meaning |
|---|---|
| `add` | only in Rust |
| `remove` | only in Go |
| `change` | same node id (or edge key) on both sides, a compared field differs |

## allow.toml

Only `[[rule]]` tables. An unknown key, a missing field or a bad value is an error (exit 2).

### Match rule

| key | | meaning |
|---|---|---|
| `id` | required | the D-id (`"D-012"`), shown in reports |
| `op` | required | `add`, `remove` or `change` |
| `kind` | required | `node` or `edge` |
| `relation` | optional | edges only: exact relation |
| `source_file` | optional | glob on the difference's `source_file` (a `change` matches if either side matches). `*` matches any run of characters, `/` included; `?` one character |
| `node_id` | optional | glob on the node id; for an edge, on either endpoint |
| `label` | optional | nodes only: glob on the node label (a `change` matches if either side matches) |
| `corpus` | optional | corpus name; without it the rule applies to every corpus |

A difference matches a rule when every key the rule has matches it.

```toml
# D-012: Rust adds an `imports` edge for every Python relative import.
[[rule]]
id = "D-012"
op = "add"
kind = "edge"
relation = "imports"
source_file = "tests/fixtures/*.py"
corpus = "upstream"
```

### Rename rule

For a changed node id. `rename_from` is a regular expression (Go RE2, matched against the whole id);
`rename_to` is the Rust id, a template with `$1`, `${name}`. It is applied to the Go side before the
comparison: to every node id and to both ends of every edge. One rule therefore covers the renamed node,
every edge that touches it, and nothing else; if Rust's id differs from the template's result, the
difference is reported. A rename rule takes only `id`, `corpus`, `rename_from`, `rename_to`.

```toml
# D-013: nested types get owner-qualified ids.
[[rule]]
id = "D-013"
rename_from = '(.*)_builder'
rename_to = '${1}_left_builder'
corpus = "ggo-testdata"
```

Fields of a renamed node still compare: a label change on top needs its own `change` rule.

### No stale allowances

A rule must be used at least once, on the corpora given in the run: a match rule by a difference it allows,
a rename rule by an id it renamed. A rule with a `corpus` that is not in the run is ignored. A rule that
matches nothing fails the run with `unused rule <id>`. Delete the rule when the divergence is gone.
When several rules match one difference, each counts as used.

## Report

```
<corpus>: go N nodes M edges, rs N nodes M edges: X differences, Y allowed, Z not allowed
  add (rust only) node "<id>": <label>
  remove (go only) edge "<source> -> <target>" [<relation>]: confidence "..." source_file "..."
  change node "<id>": label "a" -> "b"
unused rule D-012 (matches nothing on upstream): remove it
graphdiff: FAILED
```

At most 200 differences are listed per corpus.

## --upstream

A summary, never a failure. Graphs are matched by (`label`, `source_file`) because node ids differ from
upstream by design. An edge is its relation and the (label, source_file) of both ends. Prints per corpus
the totals, nodes only on one side, and per relation the edges `only in upstream / only in rs`.
