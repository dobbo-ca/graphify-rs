---
name: graphify
description: Use when exploring or understanding a codebase's structure — finding where a function/type is defined, what calls or imports something, tracing a dependency chain, or locating a subsystem's core abstractions. Query the prebuilt knowledge graph (graphify-out/graph.json) with the graphify CLI instead of grepping the source tree. Triggers on questions like "where is X defined", "what calls X", "what does X depend on", "how does this project fit together".
---

# graphify — query the code graph, don't grep

This project ships a prebuilt knowledge graph at `graphify-out/graph.json`,
regenerated on every merge to `main`. It maps files, functions, types, and
methods (nodes) and their `contains` / `calls` / `imports` relationships
(edges). Querying it is faster and far cheaper than grepping.

## Precise lookups

For a precise structural lookup, run a terse command. Each prints `file:line`:

- `graphify def NAME`: where `NAME` is defined
- `graphify callers NAME` / `graphify callees NAME`: call sites into and out of
  `NAME` (add `--depth 3` to `callers` for callers of callers)
- `graphify chain FROM TO`: the call chain from one symbol to another
- `graphify importers FILE`: what imports a file or module
- `graphify tests NAME`: the tests that reach `NAME`
- `graphify outline FILE`: a file's symbols with line numbers

`callers` already cross-checks with rg, so do not grep again to confirm. Exit 3
means the name is ambiguous: give `FILE:NAME`. Exit 4 means no match.

## Broader questions

- **Search by name** → `graphify query <pattern>` (regex, case-insensitive)
- **Understand one symbol** → `graphify explain <node>` — shows its source
  location plus every neighbour: what it `calls`, what `calls` it, what file
  `contains` it, what it `imports`.
- **Trace a dependency chain** → `graphify path <from> <to>` — shortest path
  between two nodes.
- **Scope a change** → `graphify affected [file...]` — the symbols defined in
  those files plus everything that transitively depends on them (callers,
  importers). With no arguments it uses your uncommitted changes, answering
  "what does my current edit touch?".

## Workflow

1. Start at the graph, not the filesystem. To answer "how does auth work?",
   run `graphify query auth`, then `graphify explain` the most relevant hit.
2. Follow edges with `explain` until you've found the right
   `source_file:line`.
3. Only then open the file — the graph has already told you which lines matter.
4. Read `graphify-out/GRAPH_REPORT.md` for the project's "god nodes" (core
   abstractions), surprising cross-file connections, and import cycles.

## Pictures and exports

`graphify build`, `update`, `watch` and `cluster-only` write
`graphify-out/graph.html`, an interactive view; `--no-viz` turns it off.

| Command | Output in `graphify-out/` |
|---|---|
| `graphify export html` | `graph.html` (communities only above `--node-limit`, 5000) |
| `graphify export callflow-html` | `<project>-callflow.html`, Mermaid call flows |
| `graphify export obsidian [--dir PATH]` | `obsidian/`, one note per node |
| `graphify export wiki` | `wiki/`, start at `index.md` |
| `graphify export svg` | `graph.svg` |
| `graphify export graphml` | `graph.graphml` (Gephi, yEd) |
| `graphify export neo4j` / `falkordb` | `cypher.txt`; `--push URI` loads a database |
| `graphify tree` | `GRAPH_TREE.html`, a collapsible tree |

For `/graphify <path> [flags]`, run `graphify build <path>`, then one export per
flag: `--wiki`, `--svg`, `--obsidian`, `--graphml`, `--neo4j` and `--falkordb`
are `graphify export <format> <path>`. `--obsidian-dir DIR` is `--dir DIR`;
`--neo4j-push URI` and `--falkordb-push URI` are `--push URI`. `--no-viz` goes
on `build`.

## Terraform: cloudposse null-label modules

Module blocks sourced from cloudposse null-label are tagged `[null-label]` in
their graph label. Each carries a `computed_name` (e.g. `eg-prod-app`) folded
into the searchable label, so `graphify query <deployed-name>` finds the node.
Names that can't be fully resolved from local literals appear with `{segment}`
placeholders and a `(partial)` suffix — never fabricated.

## If the graph is missing or stale

`graph.json` records the commit it was built from (`built_at_commit`). If it is
absent or behind `git rev-parse HEAD`, rebuild it:

```bash
graphify build .     # full rebuild
graphify update .    # incremental — re-parses only changed files
```

`graphify outline FILE` shows whether a file is in the graph. If it is not, read
the source directly.
