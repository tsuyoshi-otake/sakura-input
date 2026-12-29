# Merging several PRs

The owner requested one integrated PR when possible (2026-09-15). Strict
up-to-date checks on `main` make the next PR stale after each individual merge.

1. Start an integration branch at `origin/main` in a clean checkout. Use a
   separate worktree only at the user's explicit request. Preserve concurrent edits.
2. Merge the PR heads in order. Keep both sides of `.claude/memory/journal.md`.
   Stop for manual resolution of other conflicts and check for conflict markers.
3. Run the gates below on the integrated tree.
4. Push the branch and open one PR. Direct pushes to `main` are blocked.
5. After the merge, confirm which PR heads are contained in `main` before
   deleting their merged branches. Push a release tag only once its commit
   is on `main`. A tag push starts the release workflow even off `main`.

## Local gates

- Use the feature set in [release.yml](../../.github/workflows/release.yml)
  for Clippy (`-D warnings`) and [wrapped workspace tests](test-output.md).
  Check formatting with `cargo fmt --all -- --check`.
- Run `ci/check-dependency-rules.ps1`, `ci/check-facade.ps1` and
  `ci/dep-policy.ps1`, including its `-SelfTest`.
- Run `scripts/measure-irv.ps1 -Compare verification/irv/baseline.json -DocsBudgetMode Fail`.
- Build the release and run `ci/check-dll-size.ps1` and `ci/check-process-clean.ps1`.
