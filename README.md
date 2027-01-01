# graphify-rs

A pure-Rust port of [graphify-go](https://github.com/dobbo-ca/graphify-go) v0.12.0 (35fcd9e): a code knowledge graph builder. graphify-go is frozen at that commit and is the byte-parity oracle; after parity (tag `go-parity-v0.12.0`) this repo takes the upstream [graphify](https://github.com/Graphify-Labs/graphify) 0.9.107 fixes as recorded divergences (`parity/DIVERGENCES.md`).

Status: P2 done (output parity with graphify-go v0.12.0, tag `go-parity-v0.12.0`); next P3 (upstream backlog), then P4 (speed).

## Install

```sh
brew install dobbo-ca/taps/graphify-rs
```

This conflicts with `graphify-go`: both install a `graphify` binary. Or download `graphify-rs-<version>-<os>-<arch>.tar.gz` (os `darwin` or `linux`, arch `arm64` or `amd64`) from the [releases](https://github.com/dobbo-ca/graphify-rs/releases), check it against the `.sha256` file, and put `graphify` on your PATH. A release is a pushed `vX.Y.Z` tag (`.github/workflows/release.yml`).

## Choosing files

`graphify build --exclude <pattern>` (repeatable, `.gitignore` syntax) leaves files out, and `--no-gitignore` does not read git's ignore files. Both are kept in `graphify-out/.graphify_build.json` for `update`, `watch` and the hooks: a new `--exclude` list replaces the old one, and deleting the file resets both. `.graphifyignore` always applies. `--out <dir>` writes `<dir>/graphify-out`; to update that graph, run the same `build` again or set `GRAPHIFY_OUT`.

`build --semantic` sends up to 4 notes to the backend at once (`--max-concurrency N` changes that) and saves each answer as it arrives, so a stopped run does not pay for it again.

`build --semantic --backend bedrock --google-workspace` (or `GRAPHIFY_GOOGLE_WORKSPACE=1`) also reads Google Drive's `.gdoc`, `.gsheet` and `.gslides` shortcuts. It exports each one with the [`gws` CLI](https://github.com/googleworkspace/cli), which you install and sign in to (`gws auth login -s drive`); `GRAPHIFY_GOOGLE_WORKSPACE_TIMEOUT` sets the seconds per file (120).

A line such as `language.inc=php` in the project's `.graphifyrc` reads `.inc` files as PHP. The value is a language or an extension (`.php`).

## Pictures and exports

`build`, `update`, `watch` and `cluster-only` write `graphify-out/graph.html`, an interactive view of the graph. They never replace a file graphify did not make; `--no-viz` writes none and removes graphify's. `graphify export <format>` writes the rest into `graphify-out/`:

| Format | Output |
|---|---|
| `html` | `graph.html` again (above 5000 nodes it shows communities; a higher `--node-limit` draws the nodes on a Canvas page) |
| `callflow-html` | `<project>-callflow.html`, Mermaid call-flow diagrams |
| `obsidian` | `obsidian/`, one note per node (`--dir` for your own vault) |
| `wiki` | `wiki/`, Markdown articles from `index.md` |
| `svg`, `graphml` | `graph.svg`, `graph.graphml` (Gephi, yEd) |
| `neo4j`, `falkordb` | `cypher.txt`; `--push <uri>` loads a database instead |

`graphify tree` writes `GRAPH_TREE.html`, a collapsible tree by folder and file. With the installed skill, `/graphify . --wiki` (also `--svg`, `--obsidian`, `--graphml`, `--neo4j`, `--falkordb`) asks the agent to build, then run that export; `--no-viz` builds without `graph.html`.

## Precise lookups

For one symbol or file, these print `file:line` answers, far shorter than a `query`:

| Command | Answer |
|---|---|
| `graphify def NAME` | where `NAME` is defined |
| `graphify callers NAME [--depth N]` | call sites of `NAME`, cross-checked with `rg` |
| `graphify callees NAME` | what `NAME` calls |
| `graphify chain FROM TO` | the call chain from one symbol to another |
| `graphify importers FILE` | what imports a file or module |
| `graphify tests NAME` | the tests that reach `NAME` |
| `graphify outline FILE` | a file's symbols in line order |

Exit code 3 means the name is ambiguous (give `FILE:NAME`); 4 means no match.

## Git hooks

`graphify hook install` adds post-commit, post-merge, post-checkout and post-rewrite hooks that update the graph in the background after `graphify build` made one (log: `~/.cache/graphify-rebuild.log`). A hook you already have keeps its commands. The update runs under `nice -n 10` and stops after `GRAPHIFY_REBUILD_TIMEOUT` seconds (600; 0 for no limit). `GRAPHIFY_SKIP_HOOK=1` skips one git command; `graphify hook uninstall` removes graphify's part.

## Other revisions

`--ref <rev>` answers a query from the graph of another git revision, without a checkout.

With a git older than 2.45 (Apple git 2.39 too), `--ref` refuses a partial clone, and the ignore rules do not read the git index: a tracked file that `.gitignore` matches is left out of the graph.

## History

`graphify update --history` also adds the new graph to `graphify-out/history.json`, which keeps every earlier version. `graphify history` queries it: the graph as of a time or a commit, the versions and neighbours of a symbol, and the source lines behind a fact. `history export-sqlite <db>` writes the versions to a SQLite database.

## Query log

Off by default. `GRAPHIFY_QUERY_LOG=<path>` (or `GRAPHIFY_QUERY_LOG_ENABLE=1`, for `~/.cache/graphify-queries.log`) appends one JSON line per `ask`, `path`, `explain`, `section` and MCP `query_graph` call, with the question and the graph path in plain text. `GRAPHIFY_QUERY_LOG_RESPONSES=1` adds the full answer; `GRAPHIFY_QUERY_LOG_DISABLE=1` turns it off.

## Claude Code search hook

Run `graphify claude install` inside a project to add the hook to its `.claude/settings.json` and a `## graphify` section to its `CLAUDE.md` (or the `AGENTS.md` Claude Code reads); `graphify claude uninstall` takes both out. Nothing outside the project is edited: a file that a link leads out of the project, or into `$CLAUDE_CONFIG_DIR` or `~/.claude`, is refused and nothing changes.

For other agents, `graphify <agent> install` (codex, opencode, gemini, cursor, kiro and others; `graphify --help` lists them) writes the project's rules file, hook or plugin and, for some, a skill in your home directory; `uninstall` takes them out.

`graphify hook-guard search` points an agent's code search (Grep, or `grep`/`rg`/`find` in Bash) at the graph. It never changes your code or settings, never blocks, and speaks at most 5 times per agent (`GRAPHIFY_HOOK_NUDGE_CAP`; no cap if the counter directory is a symlink). To add only the hook by hand, put this entry in `hooks.PreToolUse` in your `.claude/settings.json`; add `graphify-out/cache/` to `.gitignore` if you commit `graphify-out`.

```json
{"matcher":"Bash|Grep","hooks":[{"type":"command","command":"graphify hook-guard search","timeout":10}]}
```

## Crates

| Crate | Contents |
|---|---|
| `gostd` | Go-exact pieces of the Go standard library, x/text and x/exp |
| `bedrock` | Bedrock (mantle) Anthropic Messages client |
| `graphify` | The pipeline and the `graphify` binary |

## No C

No `cc`, `bindgen`, `-sys` crate or FFI to C. `deny.toml` bans `cc`, `cmake`, `bindgen`, `ring`, `aws-lc-*`, `openssl-sys`, `security-framework-sys` and `core-foundation-sys`; the `test` CI job runs `cargo deny check`. `unsafe` is allowed only in SIMD and hot kernels, each with a scalar oracle and a `<CRATE>_SIMD=scalar` override.

## Third-party crates

| Crate | Reason |
|---|---|
| [arborist-rs](https://github.com/dobbo-ca/arborist-rs) | Own port; git dependency pinned by rev (from P2) |
| `rustls`, `rustls-graviola` | TLS for the Bedrock client and `export neo4j --push` with no C (from P1') |
| `webpki-roots` | TLS root store for the Bedrock client and `export neo4j --push` (from P1'); root certificates under CDLA-Permissive-2.0 (deny.toml exception) |

## Design choices

| Choice | Reason |
|---|---|
| Library crates have limits, cancel, `max_alloc` and `max_threads`; the CLI has no allocation cap | The CLI reproduces graphify-go, which has neither. |
| `fuzz/` is a separate cargo workspace with its own `Cargo.lock`, outside the root lock and `cargo deny`; it uses `libfuzzer-sys` (as arborist-rs and deflate-rs) | Only `fuzz/` may depend on `libfuzzer-sys`, which builds C++ (the root workspace has no C). |

## Building

CI builds everything: see `ci/Dockerfile` and `.github/workflows/ci.yml` (BuildKit on GitHub-hosted runners). A PR needs the `ci` status: post `/ci` on the PR (write access).

## Issue tracking

Work is tracked in GitHub issues: `gh issue list`, `gh issue view <n>`, `gh issue create`. Put `Fixes #<n>` in the PR body so the merge closes the issue. Every issue gets exactly one priority:: label (high/medium/low/none). Epics list their work as sub-issues.

## Licence

MIT. See `LICENSE` (graphify-go's licence, kept).
