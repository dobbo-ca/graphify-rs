//! Port of graphify-go `skills`: the agent-host skill files `graphify install` writes.

/// The skill that teaches an agent to query the graph instead of grepping
/// (graphify-go `skills/graphify/SKILL.md`, a Go `//go:embed`). Installed by `graphify install` for
/// every platform (D-495).
pub const GRAPHIFY: &str = include_str!("graphify/SKILL.md");

/// The frontmatter keys upstream's `skill-devin.md` adds for the Devin host.
pub const DEVIN_FRONTMATTER: &str = "argument-hint: \"[path|query|subcommand]\"
model: sonnet
allowed-tools:
  - read
  - grep
  - glob
  - exec
triggers:
  - user
  - model
";

#[cfg(test)]
mod tests;
