# Handoff-T-red: Phase 4 - The Tart agent is installed as a background process (#483, points 1 and 4)

**Date:** 2027-01-01
**Branch:** issue-0483-agent-process-type
**Brief / wireframe reviewed:** `docs/handoffs/0483-agent-process-type/brief.md`, `handoff-A.md` in the same directory. No wireframe: the story has no UI surface.

## A precondition

Confirmed: A returned PASS on the plan. The tests pin A's contract (`timeLimitSeconds`) and A's choice of launchd values.

## Tests authored

Six Rust tests and three shell checks. No existing test was changed in what it checks.

### Manager, `crates/gridops-manager/src/tart_outage_tests.rs`

Integration, through the real router with a stand-in agent, on the paused test clock: the field has to survive the admission path.

1. `only_a_read_the_agent_did_not_answer_in_time_names_its_time_limit`
   - The `503 tart_agent_unavailable` of an admission holds `timeLimitSeconds`, equal to `TART_AGENT_READ_TIMEOUT`. This holds for an agent that never answers and for one that stops mid-answer, so both callers of `tart_agent_unavailable` are covered.
   - A refused connection has no such field. Neither has a start whose connection attempt timed out, because a start has no limit of its own.
2. `the_partial_list_names_the_time_limit_of_a_list_the_agent_did_not_answer`
   - `providerErrors.tart.timeLimitSeconds` is there for a list that timed out, and absent for a refused connection. `kind` stays `unreachable`, which existing tests check.

### Reconciler, `crates/gridops-reconciler/src/tart_outage_tests.rs`

Tests 3, 4 and 6 are integration tests: a whole pass with the stand-in manager and the real database. Test 5 is a unit test. The manager's limit is 7 seconds in all of them, so a 5 written into the reconciler fails.

3. `a_start_the_agent_was_too_slow_to_admit_waits_for_an_answer_not_for_capacity`
   - This is the case in the issue: the agent answers the list, and the admission times out.
   - The event "Runner provisioning waiting" says `did not answer within 7 seconds` and does not mention capacity.
   - `metadata.reason` keeps `[tart_agent_unavailable]` and names the limit. The pool's reason names it too. The agent's address is in no text the API serves.
   - The Docker host is full in the same pass, and its event still speaks of capacity.
4. `a_start_refused_without_a_time_limit_waits_for_the_agent_not_for_capacity`
   - A refused connection, or an older manager: the event gives today's fixed text for the unavailable agent, names no limit and does not mention capacity.
5. `a_time_limit_is_named_only_when_the_manager_gives_a_whole_number`
   - `manager_failure` names a whole number. For `null`, a text with an address, a negative number or a fraction it gives `TART_AGENT_UNAVAILABLE_REASON`.
6. `a_pool_kept_waiting_by_a_list_the_agent_did_not_answer_does_not_blame_capacity`
   - A host-first pool with no machine ready (`[provider_unavailable]`): its event names the limit, or says `its agent cannot be reached` when the manager gives none. It does not mention capacity. A pool the pass skips shows the same reason.

The stand-in manager in `start_tests.rs` has one new setting, `tart_admission_error`: the body of a `503` for Tart admissions while the list still answers.

### Shell checks

7. `scripts/test-install-tart-agent.sh`: a new install writes `ProcessType` `Standard`.
8. `scripts/test-install-tart-agent.sh`: a re-run over an install that says `Background` writes `Standard` and keeps the runner cap.
9. `scripts/test-install.sh`: `dev.gridops.host-agent.plist` has `Interactive`, as `scripts/install.sh` does.

## RED confirmation

### Manager

`cargo test --locked -p gridops-manager tart_outage`: 13 passed, 2 failed. Each fails on the missing field:

```text
1. an agent that never answers: {"code":"tart_agent_unavailable","error":"Tart agent is unavailable: it could not be reached or stopped answering."}
     left: Null
    right: Number(5)
2. {"providerErrors":{"tart":{"kind":"unreachable","message":"Tart agent is unavailable: it could not be reached or stopped answering."}}, ...}
     left: Null
    right: Number(5)
```

### Reconciler

`cargo test --locked -p gridops-reconciler tart_outage`: 21 passed, 4 failed. Tests 3, 4 and 6 fail on the false sentence from the issue:

```text
3. the event does not say the agent missed its limit: The runner host has no safe capacity available; GridOps will retry without exceeding host limits.
4. the event does not say the agent is unavailable: The runner host has no safe capacity available; GridOps will retry without exceeding host limits.
5. runner manager request failed (503 Service Unavailable) [tart_agent_unavailable]: Tart agent is unavailable: it could not be reached or stopped answering.
6. the event does not say "did not answer within 7 seconds": The runner host has no safe capacity available; GridOps will retry without exceeding host limits.
```

### Shell

```text
sh scripts/test-install-tart-agent.sh
FAIL a new install does not run the agent as a background process
FAIL a re-run ends an older install's background process type and keeps its settings
2 failed

sh scripts/test-install.sh
FAIL the launchd template runs the macOS agent unthrottled, as the installer does
1 failed
```

All other checks in both scripts pass.

### Are the later assertions sound?

A failing test stops at its first failed assertion. To reach the rest, the Rust tests were run once with only the not yet built expectations relaxed. All 15 manager and 25 reconciler tests then passed, so the setups and the remaining assertions hold on today's code. The files were then restored and compared byte for byte.

### Type check and lint

`cargo clippy --all-targets` with CI's flags is clean for both crates, and `cargo fmt --check` is clean. No type errors are left for F.

## Notes for F

- The phrase the tests look for is `did not answer within <n> seconds`. It works in both sentences: `Tart agent is unavailable: it did not answer within 7 seconds.` and `macOS (Tart) provider unavailable: its agent did not answer within 7 seconds.`
- The tests use `manager_failure(status, text)` and `TART_AGENT_UNAVAILABLE_REASON`. Keep both names.
- An existing test matches `ManagerError::Upstream { code, .. }` for calls without their own limit. Those calls must keep that variant.
- The clause that GridOps asks again (handoff-A) is not tested.
- Still to write, with no automated test: the documents and the CHANGELOG entry. S should read the steps for an existing installation against the brief.

## Not proven here

Nothing ran on a Mac. That `Standard` makes the health check quick, and that launchd applies the changed key after the documented restart, stays unproven.

## Ready for F

T-red complete, RED is valid. F may implement against the authored tests.
