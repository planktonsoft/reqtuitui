# Working an issue

The steps for taking one issue from its text to a pull request. Each step ends on the condition that says it is done.

1. **Read the issue** and its comments (`docs/agents/issue-tracker.md`). Done when you can state what it asks in one sentence.
2. **Ask the design questions** the issue leaves open (keys, defaults, scope), each with a recommended answer, before writing code. Done when every choice that changes behaviour has the user's answer.
3. **Branch** from the latest `origin/main` in its own git worktree, one branch per issue. If the work builds on an unmerged branch, branch from that one and say so in the PR.
4. **Build it** following `CODING_STANDARDS.md`: pure core first with its tests and property tests, then the shell. Update the README and add a line under `## [Unreleased]` in `CHANGELOG.md`.
5. **Run the gates**: `make pre-commit` and `cargo test`. Done when all pass.
6. **Run mutation testing on the diff**: `git diff origin/main > /tmp/pr.diff`, then `cargo mutants --in-diff /tmp/pr.diff -j 1`. Done when every missed mutant is caught by a new test, or is equivalent and the code rewritten so the mutant no longer exists.
7. **Run the real app** in tmux, from a scratch folder outside the repo: it writes `http/` and `.reqtuitui_db/` in the folder it starts in. Done when you have seen the change work on screen.
8. **Commit** with explicit paths, then push the branch.
9. **Ask before opening the PR**, then ask whether to watch it. The body follows the `pr` skill (Summary, Evidence, Merge Danger).

## Traps

- **One cargo command at a time.** Builds sharing a target folder block on its lock, and mutation runs alongside other builds slow the tests until mutants time out.
- **Worktrees fill the disk.** Give every worktree the same `CARGO_TARGET_DIR`, and delete target folders you no longer use.
- **A branch merged after a release** puts its changelog line under the release's heading. `make changelog` fails on it; move the line back under `## [Unreleased]`.
