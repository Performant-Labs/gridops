# Handoff-F: Phase 5 - The Tart agent is installed as a background process (#483, points 1 and 4)

**Date:** 2027-01-01
**Branch:** issue-0483-agent-process-type
**Issue:** #483

Points 1 and 4 are built, and T's tests pass. One unrelated test failed once in the full reconciler run and passed three times alone (see the self-check). Nothing ran on a Mac.

## What was done

- `deploy/launchd/dev.gridops.tart-agent.plist`: `ProcessType` is `Standard`.
- `deploy/launchd/dev.gridops.host-agent.plist`: `ProcessType` is `Interactive`.
- `crates/gridops-manager/src/main.rs`: a read that the agent did not answer in time adds `timeLimitSeconds` to the `503 tart_agent_unavailable` and to `providerErrors.tart`.
- `crates/gridops-reconciler/src/main.rs`: that number goes into the reason, and the "Runner provisioning waiting" event gives the reason instead of the capacity sentence when the agent could not be asked.
- `docs/macos-runners.md`: how to see and change the value of an installed Tart agent, a troubleshooting entry, and the new field and event texts.
- `docs/fleet-agent.md`: the same steps for a host agent plist copied by hand.
- `CHANGELOG.md`: one entry under Upgrading, two under Fixed.

`scripts/install-tart-agent.sh` needed no change: it writes the plist from the template, also on a re-run. `docs/fleet-automation.md` needed none either: its `kickstart -k` follows a new enrollment, not a changed plist.

## Design decisions

- **A separate error variant, `TartAgentTimedOut { limit }`.** An optional field on `Upstream` would have changed about ten places that build it. Calls without their own limit still give `Upstream`, as T's tests need.
- **The number is the only thing taken from the manager.** The reconciler builds the sentence itself, so no agent address can reach a text the API serves.
- **`ProviderError` keeps the field as raw JSON.** With a number type, one odd value would make the whole runner list fail to parse, and the pass with it.
- **The event's sentence depends on the error code in the reason**, `[tart_agent_unavailable]` or `[provider_unavailable]`. Every other code keeps the capacity sentence.
- **The documents give two ways to change the value:** the installer again, or `plutil` with `bootout` and `bootstrap`. Both are to be done while no job runs.

## Reuse / extend-vs-new

Extended what the brief and A name: `tart_agent_unavailable`, `provider_error`, `manager_failure`, `ManagerView::unavailable_reason`, `pool_wait` and `tell_pool_waits`. The prefix stripping in `pool_wait` is now a small function that the event uses too. There is no new module and no second channel.

## Architecture notes for A

- The manager's answer has one new optional field, `timeLimitSeconds`. Status, code, `error` text and `kind` are unchanged, so any mix of versions works.
- No schema change, no new dependency, no file of #505 touched. `TART_AGENT_READ_TIMEOUT` and the waiting rule are unchanged.
- The "Runner provider unavailable" event uses the same reason, so it names the limit too when the runner list timed out.

## Deviations from spec / wireframe

None.

## Tier 1 self-check (incl. tests now GREEN)

```text
cargo test --locked -p gridops-manager                   120 passed; 0 failed
cargo test --locked -p gridops-reconciler tart_outage     25 passed; 0 failed
cargo test --locked -p gridops-reconciler                660 passed; 1 failed; 4 ignored
cargo clippy (both crates, all targets, CI's flags)      clean
cargo fmt --all --check                                  clean
sh scripts/test-install-tart-agent.sh                    all passed
sh scripts/test-install.sh                               all passed
```

The one failure was `fast_refill_tests::a_burst_of_twelve_endings_is_refilled_sooner_for_a_bounded_number_of_commands`, with `deadline has elapsed`. The machine's 1-minute load was about 30 shortly before that run. Run alone afterwards, at a load of about 19, it passed three times out of three. I take it for a time limit missed under load, but did not run it on the code before this change.

## Evidence appendix

`docs/handoffs/0483-agent-process-type/evidence.md`

## Tests that look wrong (for T)

None.

## Known issues

- **Not built, by the brief:** point 2 (a cheaper slot check) and point 3 (a longer answer time).
- **Not proven, needs a real Mac:**
  - that `Standard` makes the health check quick;
  - that launchd applies the changed value after the documented restart;
  - that `ps` shows other users' `tart run` processes.
- **The documented commands did not run on a Mac.** The `plutil` and `launchctl` steps, the `state = running` line, and the statement that `kickstart -k` does not read a changed plist are from general knowledge.
- **The pool page still says "Waiting for host capacity"** and "at its safe limit" next to the new reason (A's finding 7), and the API still adds the Docker host's capacity to this event. Neither is in this story.
- **A sleeping Mac can give the time limit too**, because its connection also runs out of time after 5 seconds. The sentence is still true.

## Files changed

- `CHANGELOG.md`
- `crates/gridops-manager/src/main.rs`
- `crates/gridops-reconciler/src/main.rs`
- `deploy/launchd/dev.gridops.host-agent.plist`
- `deploy/launchd/dev.gridops.tart-agent.plist`
- `docs/fleet-agent.md`
- `docs/macos-runners.md`
