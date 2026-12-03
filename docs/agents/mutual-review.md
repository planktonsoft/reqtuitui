# Mutual Review Protocol (Claude Code ↔ Antigravity)

How **Claude Code** (`mattpocock/skills`) and **Antigravity / Gemini** (`pstack` / `scrutinize`) review each other's work and audit this codebase without anchoring bias or infinite review loops.

## Ground Truth (Shared Referee)

Before reviewing judgment calls, mechanical checks must pass:
- `make fmt` (`cargo fmt --all -- --check`)
- `make lint` (`cargo clippy --all-targets --all-features -- -D warnings`)
- `make test` (`cargo test`)
- `make crap` (`cargo crap` at threshold 8 over `cargo llvm-cov`)

All judgment calls are evaluated against `CLAUDE.md` (Unix philosophy, functional first) and `CODING_STANDARDS.md`.

## Finding Format

Every finding — whether in a PR comment or an audit file — MUST use this format:

```markdown
- **[BLOCKER | NIT]** `path/to/file.rs:LINE` — <short title>
  - **Rule / Defect:** <CODING_STANDARDS.md rule broken, bug, or architectural flaw>
  - **Evidence:** <what the actual code path does>
  - **Fix:** <concrete, minimal change>
```

- **BLOCKER**: Correctness bug, data loss/backwards-compat break, silent error swallowing, panics in runtime paths, or clear violation of `CODING_STANDARDS.md`. Must be resolved or refuted with code evidence before merge.
- **NIT**: Readability, minor simplification, or optional cleanup. Does not block merge.

## Workflow A: Feature / PR Mutual Review

1. **Author** implements on a branch and runs `make fmt && make lint && make test && make crap`.
2. **Handoff** via a draft PR (`gh pr create`) or branch diff (`git diff main...HEAD`).
3. **Reviewer** (the *other* AI, in a fresh context) inspects the diff **and** traces the surrounding code paths, reporting findings in the format above.
4. **Resolve (max 2 rounds)**:
   - Author fixes all `BLOCKER`s or pushes back with concrete code evidence.
   - Only `BLOCKER`s trigger round 2.
   - Any disagreement remaining after round 2 is escalated to the human maintainer as tie-breaker.

## Workflow B: Blind Full-Project Audit

To audit the existing codebase without anchoring bias:

1. **Blind Pass (independent):**
   - **Claude Code** writes its audit to `docs/reviews/claude-audit.md` without reading `gemini-audit.md`.
   - **Antigravity** writes its audit to `docs/reviews/gemini-audit.md` without reading `claude-audit.md`.
2. **Cross-Examination:**
   - Each AI reads the other's report and classifies every item as:
     - **Confirmed** — agrees with the finding and severity (highest priority).
     - **Challenged** — false positive or over-engineered (must cite exact file/line evidence).
     - **Unique catch** — missed in its own pass, verified on inspection.
3. **Action:**
   - Convert confirmed findings into GitHub issues following `docs/agents/issue-tracker.md`, then alternate which AI implements vs. reviews each fix.
