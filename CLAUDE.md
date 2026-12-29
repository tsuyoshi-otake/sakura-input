# Sakura Input

- Preserve others' edits and untracked files. Never reset, clean, stash or overwrite them.
- Use `rg` for discovery and `gh` for GitHub operations. Do not use GitHub connectors.
- Never create a public repository or hard-code credentials. Put temporary files under `~/tmp/`.
- Follow [.claude/memory/rules.md](.claude/memory/rules.md) and its matching topics.
  Read only the [owner decisions](docs/decisions/README.md) relevant to the change.
- Preserve ordinary Japanese conversion, technical spelling, case and ASCII boundaries.
  Keep dependencies acyclic, hot paths bounded and state transitions terminal.
- Run [ordinary Cargo tests](docs/decisions/test-output.md) via `ci/run-test-quiet.ps1`.
  Preserve the exit status, confirm runners exited and report verification and residual risk.
  Check `git diff --ignore-cr-at-eol` before committing generated `verification/` changes.

| Issue 型 | Start here |
| --- | --- |
| Conversion, wire types | `crates/sakura-core`, `crates/sakura-proto` |
| Keys, ranking, history | `crates/sakura-engine`, `crates/sakura-store` |
| TSF, COM, edit sessions | `crates/sakura-tsf` |
| Candidates, Pad, settings, updates | `crates/sakura-renderer`, `crates/sakura-settings` |
| Dictionary and tools | `crates/dictc-core`, `crates/dictc`, `data/`, `tools/` |
| Contracts and CI | `docs/contracts/`, `verification/`, `ci/`, `.github/workflows/` |

Check current code and tests before assuming an [architecture target](docs/architecture/README.md) exists.
For multiple PRs follow the [integration procedure](docs/decisions/merging-prs.md).
Tag releases only after the commit reaches `main`.

Before resuming the unresolved [VS Code investigation](docs/history/issues/vscode-crash-investigation-20260802.md),
preserve Electron's `GetSelection` path and check current code, logs or dumps.
