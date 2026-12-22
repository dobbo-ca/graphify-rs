# graphify-rs

A pure-Rust port of [graphify-go](https://github.com/dobbo-ca/graphify-go) v0.12.0 (35fcd9e): a code knowledge graph builder. graphify-go is frozen at that commit and is the byte-parity oracle; after parity (tag `go-parity-v0.12.0`) this repo takes the upstream [graphify](https://github.com/Graphify-Labs/graphify) 0.9.107 fixes as recorded divergences (`parity/DIVERGENCES.md`).

Status: P2 done (output parity with graphify-go v0.12.0, tag `go-parity-v0.12.0`); next P3 (upstream backlog), then P4 (speed). Design: `docs/superpowers/specs/2026-11-12-graphify-rs-design.md`.

## Install

```sh
brew install dobbo-ca/taps/graphify-rs
```

This conflicts with `graphify-go`: both install a `graphify` binary. Or download `graphify-rs-<version>-<os>-<arch>.tar.gz` (os `darwin` or `linux`, arch `arm64` or `amd64`) from the [releases](https://github.com/dobbo-ca/graphify-rs/releases), check it against the `.sha256` file, and put `graphify` on your PATH. A release is a pushed `vX.Y.Z` tag (`.github/workflows/release.yml`).

## Claude Code search hook

Run `graphify claude install` inside a project to add the hook to its `.claude/settings.json` and a `## graphify` section to its `CLAUDE.md` (or the `AGENTS.md` Claude Code reads); `graphify claude uninstall` takes both out. Nothing outside the project is edited: a file that a link leads out of the project, or into `$CLAUDE_CONFIG_DIR` or `~/.claude`, is refused and nothing changes.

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
| `rustls`, `rustls-graviola` | TLS for the Bedrock client with no C (from P1') |
| `webpki-roots` | TLS root store for the Bedrock client (from P1'); root certificates under CDLA-Permissive-2.0 (deny.toml exception) |

## Differences from the dobbo-ca/rust-ports conventions

| Rule | Here | Reason |
|---|---|---|
| Repos private | Public | Owner decision, 2026-11-12. |
| Tracked in the rust-ports checklist | Tracked in this repo's GitHub issues | Owner decision: rust-ports is for image libraries only. |
| CI on ARC only | GitHub-hosted runners: Linux (BuildKit), plus macOS for darwin test and release jobs (from P2) | Owner decision, 2026-11-24; darwin binaries ship. |
| Limits / cancel / max_alloc / max_threads | Library crates: yes. CLI: no allocation cap | The CLI reproduces graphify-go, which has neither. |
| Fuzz targets in the library workspace | `fuzz/` is a separate cargo workspace with its own `Cargo.lock`, outside the root lock and `cargo deny`; it uses `libfuzzer-sys` (as arborist-rs and deflate-rs) | Only `fuzz/` may depend on `libfuzzer-sys`, which builds C++ (the root workspace has no C). |

## Building

CI builds everything: see `ci/Dockerfile` and `.github/workflows/ci.yml` (BuildKit on GitHub-hosted runners). A PR needs the `test` job; `arm64` runs on main.

## Issue tracking

Work is tracked in GitHub issues: `gh issue list`, `gh issue view <n>`, `gh issue create`. Put `Fixes #<n>` in the PR body so the merge closes the issue. Every issue gets exactly one priority:: label (high/medium/low/none). Epics list their work as sub-issues.

## Licence

MIT. See `LICENSE` (graphify-go's licence, kept).
