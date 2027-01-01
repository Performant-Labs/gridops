# Handoff-A: Phase 3 - The Tart agent is installed as a background process (#483, points 1 and 4)  (up-front plan review)

**Date:** 2027-01-01
**Branch:** issue-0483-agent-process-type
**Brief reviewed:** `docs/handoffs/0483-agent-process-type/brief.md`   **Reuse map:** none in the run directory; the brief names the objects to extend   **Wireframe:** N/A (no UI surface)
**Verdict:** PASS

## Summary

The plan extends the right objects: the launchd templates, the existing installer and its test, and the manager-error path that already ends in the "Runner provisioning waiting" event. No new module is needed.
One thing in that path is a trap: the reconciler throws away the manager's words for exactly this error, on purpose. So the time limit cannot travel as text. Finding 1 settles the contract; T and F should treat it as part of the plan.
There is no blocking finding.

## Findings

| # | Severity | Plan element | Drift dimension | Finding | Suggested fix |
|---|---|---|---|---|---|
| 1 | warn | "carry its reason through by the existing way" | pattern consistency, contract | `manager_failure` (`crates/gridops-reconciler/src/main.rs`) replaces the manager's message for `tart_agent_unavailable` with a fixed text, because an older manager names the agent's URL there. Changing only the manager's text has no effect. Passing it on would break the no-address rule of #122. | Add an optional whole number to the same error body. See "The contract". |
| 2 | warn | error code | contract | A new code such as `tart_agent_timed_out` would break the sleeping-Mac test that pins `tart_agent_unavailable` for a hung admission. It would also miss `deferred_manager_error`, the `agent_failed_the_start` check, the API's fixed message, and older reconcilers. | Keep the code, the 503 status and the `error` text as they are. |
| 3 | warn | event text | pattern consistency | `tell_pool_waits` writes the capacity sentence for every deferral. A host-first pool whose runner list timed out is deferred with `[provider_unavailable]` and gets the same wrong sentence. | Choose the sentence there, by the code in the reason, for both codes. See "The event". |
| 4 | warn | existing installations | correctness of the documents | "Existing installations keep the old value" holds only until the installer is run again: it writes the whole plist from the template and keeps only the settings in its `settings` list. | Do not add `ProcessType` to `settings`, which would keep `Background`. Document the re-run as the first way. Test a re-run over a plist that says `Background`. |
| 5 | warn | restart steps | correctness of the documents | `launchctl kickstart -k` alone restarts the job as launchd already loaded it, so an edited plist is not read. `docs/fleet-automation.md` uses it for another purpose and is easy to copy. | Document `bootout`, then `bootstrap`, as both installers do. |
| 6 | warn | `dev.gridops.host-agent.plist` | pattern consistency | `scripts/install.sh` installs the same label as `Interactive`; commit `e16ca0e1` says why: native builds must not be throttled. The template contradicts it. | Use `Interactive` in this template. |
| 7 | warn | pool page | scope | For any wait that is not a VM slot, `src/features/runner-pools/waiting-notice.ts` says "Waiting for host capacity" and "at its safe limit". It will say so next to the new reason. The API also adds the Docker host's `capacitySnapshot` to this event. | Out of scope here. Name both in the report as not built. |

## The contract (findings 1 and 2)

**Manager**
- `tart_agent_unavailable` also takes the call's `limit`. Both callers, `tart_agent_response` and `tart_agent_call`, already have it.
- When `error.is_timeout()` and the call had a limit, the 503 body gets `timeLimitSeconds` beside `code` and `error`. The value comes from the limit itself, never a second literal 5.
- A refused or cut-off connection, and a call without its own limit (a start, a removal, a log read), sends no such field.
- `ManagerError::Upstream` is built in about ten places. A separate variant, or an optional field, are both fine. `provider_error` must still give `unreachable` for a timeout.

**Reconciler**
- `manager_failure` builds its own fixed sentence from the number, for example `Tart agent is unavailable: it did not answer within 5 seconds.` A missing or invalid field gives today's text.
- The manager's words still go to the log only. A number cannot carry an address, so the rule of #122 holds.
- The result stays in the existing string, `... [tart_agent_unavailable]: <sentence>`. `pool_wait` and the event's `metadata.reason` then carry it without change.

**Versions**
- An old manager sends no field and an old reconciler or API ignores it, so any mix stays safe.
- The API's own copy of the message needs no change, and no file of #505 is touched.

## The event (finding 3)

- Keep the event name `Runner provisioning waiting`; the API and several tests look for it.
- For `[tart_agent_unavailable]` and `[provider_unavailable]`, the message is the reason without its prefix, plus a short clause that GridOps asks again. All other codes keep the capacity sentence.
- `pool_wait` already strips the prefix. Share that step instead of writing it twice.
- For a timed-out runner list, carry the same `timeLimitSeconds` in `providerErrors.tart`, and let `ManagerView::unavailable_reason` use it. Leave `kind` as `unreachable`: `record_provider_changes` compares it. If F leaves this part out, the report must say so.
- The event is written only on the pass where the wait begins. A pool already waiting for a slot gets the new reason but no new event. That is the existing rule; do not change it.

## The launchd values

- **Tart agent: `Standard`.** It is the only value with evidence from a real Mac. As I recall Apple's `launchd.plist` manual, `Standard` is the same as leaving the key out and still has light limits, while `Interactive` has none. That manual is not on this machine, so this is not checked. If `Standard` proves too slow, `Interactive` is the next value to try.
- **Host agent: `Interactive`**, to match `scripts/install.sh`.

## Where tests and documents go

- **Manager:** extend `tart_outage_tests.rs`. A hung admission gives the field; a refused connection does not.
- **Reconciler:** extend `tart_outage_tests.rs` and the stand-in manager in `start_tests.rs`. The stand-in needs a case where the list answers and the admission times out, which is the case in the issue. Its present `tart_down` also takes the list away, so the pool is skipped before any admission.
- **Installer:** add the new-install and the re-run check to `scripts/test-install-tart-agent.sh`. CI runs it only in the Tart installer workflow, whose path filter already covers the files.
- **Host agent template:** `scripts/test-install.sh` runs on Linux in `ci.yml`. It is the place for a check that the template and `install.sh` agree.
- **Documents:** the section "When the Mac sleeps or its agent is down" in `docs/macos-runners.md` states the exact texts and fields, so it changes with the contract. "Running the installer again" says that every setting is kept; say there that `ProcessType` is not. `docs/fleet-agent.md` needs the steps for a copied host agent plist. `docs/fleet-automation.md` needs a change only if its text is wrong after this.
- **Steps for a person:** say to do the restart while no macOS job runs. What a restart does to a running VM was not checked.

## Notes for O

None needed for a PASS. Findings 1 to 6 are for T and F. Finding 7 is for the report.

## Patterns referenced

- `crates/gridops-manager/src/main.rs`: `tart_agent_unavailable`, `tart_agent_call`, `provider_error`
- `crates/gridops-reconciler/src/main.rs`: `manager_failure`, `deferred_manager_error`, `pool_wait`, `tell_pool_waits`, `ManagerView::unavailable_reason`
- `crates/gridops-manager/src/tart_outage_tests.rs` and `crates/gridops-reconciler/src/tart_outage_tests.rs`
- `scripts/install-tart-agent.sh`, `scripts/install.sh` and their tests
- `docs/macos-runners.md`, "When the Mac sleeps or its agent is down"
