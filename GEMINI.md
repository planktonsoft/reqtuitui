# Antigravity Workspace Rules

This project shares its core engineering principles, stack checks, and coding standards with `CLAUDE.md` and `CODING_STANDARDS.md`:

@[CLAUDE.md](./CLAUDE.md)

@[CODING_STANDARDS.md](./CODING_STANDARDS.md)

## Antigravity-Specific Skills

- **Do not assume `mattpocock/skills` are installed for Antigravity.** Those skills and `docs/agents/triage-labels.md` are configured for Claude Code.
- **Antigravity uses `pstack`** (loaded from `.agents/skills/` for this repo or `~/.gemini/config/skills/` globally).
- When interacting with GitHub issues, domain documentation, or cross-agent reviews, follow `docs/agents/issue-tracker.md`, `docs/agents/domain.md`, and `docs/agents/mutual-review.md`.
