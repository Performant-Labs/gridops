# Handoff-T-green: Phase 6 - The Tart agent is installed as a background process (#483, points 1 and 4)

**Date:** 2027-01-01
**Branch:** issue-0483-agent-process-type
**Issue:** #483
**Handoff-F reviewed:** `docs/handoffs/0483-agent-process-type/handoff-F.md`
**Handoff-T-red:** `docs/handoffs/0483-agent-process-type/handoff-T-red.md`

## Verdict

PASS. All the authored tests pass and there is no blocking Tier 2 issue. One timing test outside this change failed once in the full reconciler run and passed three times alone.

## GREEN confirmation

| Command | Result |
|---|---|
| `cargo test --locked -p gridops-manager` | 120 passed, 0 failed |
| `cargo test --locked -p gridops-reconciler` | 660 passed, 1 failed, 4 ignored |
| outage tests inside that run (`tart_outage_tests`) | 25 passed |
| `sh scripts/test-install-tart-agent.sh` | all passed (44 `ok` lines), including both new checks |
| `sh scripts/test-install.sh` | all passed (31 `ok` lines), including the new check |

All six new Rust tests and all three new shell checks pass.

**The one failure** was `idle_eviction_tests::a_github_that_does_not_answer_holds_a_pass_for_ten_seconds_at_most`. It bounds how long a pass waits on a GitHub that does not answer, by the clock. This change does not touch that test file or that path. Run alone it passed three times out of three. F saw a different timing test fail once (`fast_refill_tests::a_burst_of_twelve_endings_...`). That one passed in my full run and in all three runs alone. I take both for time limits missed under load. Neither was run on the code before this change.

**The tests pin behavior.** At Phase 4 each new test failed on the code without the feature, on the missing field, the capacity sentence or the `Background` value. F changed no test file (`git diff c6c8e7f0 e951de10` names none). I did not mutate production code again.

## Tier 1 results

| Check | Expected | Actual | Result |
|---|---|---|---|
| `cargo clippy -p <crate> --all-targets --locked` with CI's flags, both crates | clean | clean | PASS |
| `cargo fmt --all -- --check` | clean | clean | PASS |
| Both crates' tests | pass | as above | PASS |
| Both launchd templates parse (`plistlib`) | `Standard`, `Interactive` | `Standard`, `Interactive` | PASS |
| API smoke | the manager answers `503 tart_agent_unavailable` with the right body | covered by the integration tests, which call the real router over a local socket | PASS |

No server was started by hand: the manager needs a container host and an agent, and the integration tests already serve the real router. No UI surface, so no Playwright run. No full workspace suite, by the brief.

## Tier 2 results

| Check | Method | Result |
|---|---|---|
| Coverage | each criterion mapped below | PASS; documents are checked by reading only |
| Test quality | read the added tests: each names a behavior, and cases that already held sit inside a failing test | PASS, nothing to delete or merge |
| Type safety | clippy on all targets; the reconciler takes the limit only with `as_u64` | PASS |
| Error handling | a timed-out read, one stalled mid-answer, a refused connection, a start with no limit, invalid values of the field | PASS |
| The new manager variant | searched every `ManagerError` match: `provider_error` is the only one that reads this code, and it handles the variant first | PASS |
| API contract | the field is optional; status, code and `error` text are unchanged | PASS |
| Security | only a whole number is taken from the manager, so no agent address reaches a served text | PASS |
| Migration | none | N/A |
| Kept away from | no file of #505, `TART_AGENT_READ_TIMEOUT` and the waiting rule unchanged | PASS |

**Cross-check of F.** Manager, outage tests, shell tests, clippy and format agree with F. The reconciler count is the same (660 passed, 1 failed), but a different timing test failed.

## Acceptance criteria status

| Criterion | Status | Backed by |
|---|---|---|
| The Tart template no longer uses `Background` | PASS | `a new install does not run the agent as a background process` |
| A new installation does not run the agent as a background process | PASS | the same check |
| Running the installer again ends `Background` and keeps the settings | PASS | `a re-run ends an older install's background process type and keeps its settings` |
| The host agent template is decided, with the reason written down | PASS | `the launchd template runs the macOS agent unthrottled, as the installer does`; reason in `decisions.md` and `docs/fleet-agent.md` |
| Existing installations: how to see and change the value | PASS (read, not run) | `docs/macos-runners.md`, `docs/fleet-agent.md`, CHANGELOG |
| A slow agent gives an event that names the missing answer and the limit, not capacity | PASS | the two new manager tests and the four new reconciler tests |
| The sleeping-Mac tests pass, unchanged in what they check | PASS | only additions in both `tart_outage_tests.rs`; 25 reconciler and all manager tests pass |

## Blocking issues

None.

## Advisory notes

- **Not built, by the brief:** point 2 (a cheaper slot check) and point 3 (a longer answer time).
- **Not proven, needs a real Mac:** that `Standard` makes the health check quick; that launchd applies the changed value after the documented restart; that `ps` shows other users' `tart run` processes. The documented `plutil` and `launchctl` steps were not run.
- The pool page still says "Waiting for host capacity" beside the new reason (A's finding 7). Name it in the report.
- `git diff --check` flags one trailing space in `evidence.md`, inside a quoted excerpt. Harmless.
- `evidence.md`: I added four entries for unchanged facts the tests rely on.

## Build environment note (not part of this change)

The shared `sccache` server on the machine pointed at another run's removed temp folder (`as-tmp-0220-...`), so every compile that missed the cache failed with `Failed to create temp dir`. It was not mine, so I left it running. My builds used a server of their own on another port (`SCCACHE_SERVER_PORT=14483`), with the run's compiler wrapper, target directory and cache size unchanged. That server outlived the process guard, which is likely how the stale one came to be. I stopped my own with `sccache --stop-server` and found none of mine left. The stale one will keep failing other builds until it exits or the operator stops it.
