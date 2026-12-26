# Regression checks for the ten findings in #533

The Windows workspace tests exercise the production dispatch, storage, worker
and timer boundaries. Run them through the repository test wrapper. Each test
name below is a search key for the relevant contract.

```powershell
$env:CARGO_HTTP_CHECK_REVOKE = 'false'
./ci/run-test-quiet.ps1 -Name 'workspace' -Command {
    cargo test --locked --workspace --features 'sakura-engine/dev-fixtures,sakura-ime-eval/engine-fixture,sakura-conversion-eval/learning-replay,sakura-conversion-eval/accuracy-gate'
}
./ci/check-process-clean.ps1 -RepositoryRoot (Get-Location).Path
```

## Input and persistence

| Finding | Verify | Expect |
| --- | --- | --- |
| P1-1 | `dictionary_reload_preserves_displayed_rows_for_every_commit_method` and `dictionary_deletion_preserves_all_segments_until_commit_or_cancel` | Enter, host commit, click, number and navigation preserve the displayed selection under both presets. Each active conversion shares an immutable dictionary snapshot. The old generation can be released after commit or cancellation. |
| P1-2 | `sakura-settings/tests/concurrent_writes.rs` under `crates/` | Two successful CLI additions both survive. Merge and independent edits serialize. A stale selected row fails. A held lock times out explicitly and a later write succeeds. |
| P1-3 | `stale_global_and_profile_edits_cannot_overwrite_cli_and_reload_allows_resave` and `startup_does_not_replace_a_configuration_with_an_active_writer` | Save compares the exact loaded source under the writer lock. Reload allows resaving. Startup defers a contested upgrade without losing the readable snapshot. |
| P2-1 | Both `recovers_when_a_transient_lock_is_released` tests and `only_stable_content_is_settled_and_stop_interrupts_backoff` | Releasing a Windows sharing violation suffices for publication without another edit. A stable parse error settles once. A stop interrupts the backoff. |

The persistent `.writer.lock` sibling gives cooperating processes a stable
file to lock across an atomic rename. Closing the handle releases ownership.
An explicit replace import still replaces the complete dictionary. A separate
editor that ignores the lock can race a write after the final check.

## AI text and Pad

| Finding | Verify | Expect |
| --- | --- | --- |
| P1-4 | `credential_binding_rejects_other_provider_endpoint_and_auth`, `different_destination_never_receives_the_previous_key_on_blank_or_failed_save` and `authenticated_request_does_not_follow_redirect_to_another_endpoint` | The provider, endpoint and authentication mode must match the saved record. An unbound legacy key requires re-entry. A failed key write stops publication of the new destination. Authenticated requests cannot follow a redirect. |
| P2-2 | Worker `retry_after_` tests and engine `provider_retry_window_` tests | Delta seconds and HTTP dates set a lower bound. A long 429 or 503 ends with one attempt. The engine retains the remaining wait across operations for the same destination. Restarting the engine clears this in-memory state. |
| P2-4 | Renderer `pad_task_` tests | A message-only HWND timer collects a result after the injected notification failure. Disconnection and timeout terminate the pending state. A stale or expired result cannot change the UI. |

WinHTTP accepted a signed number as a date in the Windows regression test.
Check the input form before calling the date converter. The tests use
loopback HTTP and synthetic credentials. They require no production API key.

## Desktop coverage and diagnostics

For P2-3, run the inventory check on a Windows builder and use the absolute
path of its release worker for the headless group.

```powershell
$env:CARGO_HTTP_CHECK_REVOKE = 'false'
./ci/desktop-test-inventory.ps1 -Action Check
cargo build --locked --release -p sakura-pad-worker --bin sakura_pad_session
$env:SAKURA_PAD_SESSION_TEST_EXE = (Resolve-Path 'target/x86_64-pc-windows-msvc/release/sakura_pad_session.exe').Path
./ci/desktop-test-inventory.ps1 -Action Headless
./ci/check-process-clean.ps1 -RepositoryRoot (Get-Location).Path
```

Each listed ignored test must have one classification. An unknown, missing or
duplicate name fails the gate. Each selected worker test must report exactly
one pass. Scheduled desktop runs select the desktop groups. Hardware and manual
cases keep explicit prerequisites in `.github/desktop-test-inventory.json`.

For P3, compare the four model names and the Sol/Astra effort limits in
`README.md` and `docs/guide-ja.md` with the preference choices. Run
`hello_with_v24_version_is_accepted` to compare the engine banner to the
package version independently of the protocol number.

Before release, use a physical TSF host and both presets to repeat a dictionary
replacement while a non-first candidate is selected. Verify the inserted text
and the next conversion. Exercise Pad with an interactive desktop and the
required hardware before claiming hardware coverage.
