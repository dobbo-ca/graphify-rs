//! Port of graphify-go `skills`: the agent-host skill files `graphify install` writes.

/// The skill that teaches an agent to query the graph instead of grepping
/// (graphify-go `skills/graphify/SKILL.md`, a Go `//go:embed`). Installed by `graphify install` for
/// every platform (D-495).
pub const GRAPHIFY: &str = include_str!("graphify/SKILL.md");

/// Each SKILL.md text installed before [`GRAPHIFY`] (v0.1.0 to v0.6.0, then `main` up to #1060): still ours, so
/// install replaces it with no backup and uninstall removes it (D-1111). Add the outgoing text
/// here (in `released/`) when a released one changes; the same for the constants below.
pub const OLD_GRAPHIFY: &[&str] = &[
    include_str!("released/SKILL.md"),
    include_str!("released/SKILL-pre-1060.md"),
];

/// The `## graphify` sections of v0.4.0 to v0.6.0.
pub const OLD_SECTIONS: &[&str] = &[include_str!("released/section.md")];

/// The platform rules files of v0.5.0 and v0.6.0 that changed since.
pub const OLD_ANTIGRAVITY_RULES: &[&str] = &[include_str!("released/antigravity-rules.md")];
pub const OLD_CURSOR: &[&str] = &[include_str!("released/cursor.mdc")];
pub const OLD_KIRO: &[&str] = &[include_str!("released/kiro-steering.md")];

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
