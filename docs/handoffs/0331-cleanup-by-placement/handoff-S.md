# Handoff-S: Phase 8 - Clean an uncertain placement whose start was never confirmed, by placement (#331)

**Date:** 2026-12-11
**Branch:** fix/331-cleanup-by-placement (HEAD cc8fbbd; code base 467e5f6, #328 merged)
**Issue:** #331
**Handoff-T reviewed:** docs/handoffs/0331-cleanup-by-placement/handoff-T-green.md (and handoff-T-red.md)
**Handoff-A reviewed:** docs/handoffs/0331-cleanup-by-placement/handoff-A.md (up-front plan, PASS) and handoff-A-dup.md (anti-duplication, PASS)
**Handoff-F reviewed:** docs/handoffs/0331-cleanup-by-placement/handoff-F.md
**Operator-facing report:** none. This is a non-visual audit (see the Visual-diff-tool precondition).

## A precondition
Confirmed: handoff-A.md is PASS (Phase 3), and handoff-A-dup.md is PASS (Phase 7). Neither reports BLOCK.

## T precondition
Confirmed: handoff-T-green.md lists "Blocking issues: None". All Tier 1 and Tier 2 checks are PASS.

## Visual-diff-tool precondition (visual / web projects only)
N/A, not CANNOT-AUDIT. The change has no visual surface to diff:
- It is a Rust fleet-protocol, server, reconciler and agent change.
- Its only frontend edit is one string literal, the `uncertain_placements` entry of the `waitingReason` map (`src/features/fleet/fleet-profile-section.tsx:98`). No layout, CSS, DOM or component changes, and the brief has no wireframe or reference preview ("user-facing text only").
- No other file asserts the old string (grep over `.rs`, `.ts`, `.tsx`, `.md` outside `docs/handoffs`).
- I extracted line 98 and evaluated it as an object-literal entry: it parses (key `uncertain_placements`, 299 characters).

No Playwright capture, ImageMagick diff or HTML report was produced, because there is no rendered delta to compare. The worktree has no `node_modules`, so no frontend build or lint was run (T flagged the same). The Preview / Spec sanity check found no defect in the source of truth (see Spec compliance).

## Visual diff results (visual / web projects only)
N/A. See above.

## What I re-ran (build env and process guard, on HEAD cc8fbbd; tree clean before and after)

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | Finished, no warnings |
| `cargo test -p gridops-core --test fleet_agent_commands --test fleet_agent_outcomes --test fleet_schema` | 10/0, 9/0, 17/0 |
| `cargo test -p gridops-core --lib -- a_cleanup_by_placement each_session_records` | 2/0 |
| `cargo test -p gridops-host-agent --test dispatch` | 13/0 (the stand-in Docker test re-runs itself and passes) |
| `cargo test -p gridops-reconciler uncertain` | 4/0 |
| `cargo test -p gridops-api --test fleet_http uncertain` | 9/0, including `an_unconfirmed_start_is_cleaned_by_placement_and_the_machine_works_again` and `a_cleanup_by_placement_the_runtime_cannot_answer_settles_nothing` |

I did not repeat the full workspace run. T's full run (every `test result` line ok) and F's, taken with the targeted re-run above, cover AC8.

## Spec compliance

Design points (brief section "Design"):

| Requirement | Compliant | Evidence |
|---|---|---|
| 1. Cleanup addressed by placement | YES | New field-less `AgentOperation::CleanupPlacement` (wire `{"kind":"cleanup_placement"}`), `database_kind()` is `"cleanup"` (`protocol/agent.rs`). `Cleanup { expected_resource }` is unchanged. One database kind, so no `host_commands.kind` CHECK rebuild and `apply_to_placement`'s `"cleanup"` arm still settles. |
| 2. Agent resolution: bound identity | YES | `Dispatcher::cleanup_by_placement` (`dispatch.rs`) uses the journal's bound runner, with no lookup, and hands the helper the unchanged `Cleanup`. Test #7. |
| 2. Environment journaled, no identity | YES | It calls `RuntimeHelper::interrupted_start`: `Runner` is bound with `bind_local_identity` and cleaned, `Nothing` answers `Cleaned` with no object, `Unknown` answers `Uncertain{LocalStateUnknown}`. Tests #7, #8, #10. |
| 2. No environment journaled = absence | YES | `owned == None` answers `Cleaned` with no object, with no helper call and no lookup. Test #8 (second half). |
| 2. Re-run the lookup, never trust a journaled `unknown` | YES | The lookup runs on every cleanup and reads only the `environments` row and the live runtime, never the start command's journaled result. `rebooted` comes from the boot of the newest `start_runner` for that environment (`Journal::rebooted_since_start`). Test #9. T's mutation (`rebooted` forced to false) turns it red. |
| 3. `Cleaned` only after the object is gone or proven never to exist | YES | The helper's `Cleaned` must name the object it was asked to clean, or the dispatcher reports unknown. Unknown or failed lookup gives `Uncertain`. A helper `Failed` is passed on. No identity is fabricated: `Cleaned.local_identity` and both claims' `resource` are `Option`, skipped when absent. Tests #2, #10, #13. |
| 3. No-release-without-proof; settlement through `apply_to_placement` -> `release` | YES | No new release path. `evidence_matches` for `CleanupPlacement` accepts only all-same-object or all-absent, and the result's scope binds either to the placement and generation. `Cleanup` still requires `Some(expected)` in all three places, so a confirmed start's cleanup is as strict as before. |
| 4. Gated on the agent's handshake | YES | `HandshakeRequest.cleans_by_placement` copies `results_flushed` (same serde attributes, omitted when false). Migration `0057` adds `fleet_hosts.cleans_by_placement INTEGER NOT NULL DEFAULT 0`. Every new session writes it in the `fleet_hosts` UPDATE, true or false, so a downgraded agent loses it. `issue_command` reads it in its IMMEDIATE transaction and refuses with `IssueRefusal::CleanupByPlacementUnsupported` (counted and logged by `refuse`). Tests #3, #4. |
| 5. `finish` issues it via `issue_command` | YES | An uncertain placement with `RunnerStarted` evidence gets `Cleanup { expected_resource }`, unchanged. Otherwise, if `host_cleans_by_placement`, it gets `CleanupPlacement`. Otherwise nothing is issued, logged or counted. The stale-epoch exemption in `issue_command` covers the new variant. Tests #3, #5, #6. |
| 6. Docker, native, tart | YES | Docker and native answer through `interrupted_start`. Tart (and the privileged helper socket) answer unknown through existing routing, so the placement stays uncertain and visible. A finding 5 scopes this, and the docs say so. |

Acceptance criteria:

| AC | Compliant | Test (all green on re-run) |
|---|---|---|
| 1. Container exists: delivered, removed, `Cleaned`, settled, host works again | YES | #7 (agent), #12 (e2e: real agent, FakeDocker runs one cleanup, `cleaned`, absence proven, allocations released, `machine_ready`, a new runner prepared) |
| 2. Container already gone: `Cleaned`, settled | YES | #2 (protocol), #5 (server settlement), #8 (agent) and #11 (real Docker runtime with a stand-in `docker`) |
| 3. No environment journaled: `Cleaned`, settled | YES | #8 (second half), #5 |
| 4. Journaled `unknown`: lookup runs again | YES | #9, and #12 (`lookups == 2`) |
| 5. Lookup fails or doesn't answer: no `Cleaned`, nothing released, stays uncertain and visible | YES | #10, #13 (`assert_unsettled`, and `uncertain:<host>` in `/health`) |
| 6. Older agent never receives the form; heartbeat keeps working | YES | #3 (`issue_command` refuses, inserts nothing, counts 1), #4 (new session resets the column; older wire form has no key; inventory and heartbeat accepted), #5 (`finish` silent: no command, no WARN, no count) |
| 7. Docs | YES | `docs/fleet-agent.md` ("Uncertain placements": the three resolution cases, the data-directory precondition, unknown means nothing released, Tart and helper-socket limits, "Older agents" with the server-first rule, and the refusal paragraph naming the new reason) and `docs/fleet-automation.md`. All seven places named in A finding 6 are updated: the two docs, `health_live.rs` (detail and comment), `fleet-profile-section.tsx`, `finish`'s doc, `IssueRefusal::StaleEpoch`'s doc and dispatch's module doc. |
| 8. fmt, clippy, workspace tests | YES | Re-run above; T's and F's full-workspace runs are green |

Operator rulings (fixed, not reopened):
1. Capability-gated: YES (above).
2. `Cleaned` only after the object is gone or never existed, through the existing path: YES.
3. No environment journaled counts as absence: YES, as ruled.
4. The lookup runs again each time: YES.
5. No token or key written: the diff has no new token, secret or key (grep over the non-handoff diff found none), and none is written to a job-readable file.

Out of scope respected: no release without the agent's proof, and a confirmed start's cleanup is unchanged. `Cleanup { expected_resource }`, its wire form and its handlers are untouched (the one edit is `cleaned(Some(..))` at two call sites). Test #6 guards the branch order in `finish`.

Preview / spec sanity check: the brief and the A rulings introduce no convention violation. The additive column, the omitted-when-false handshake field and the `InspectHost`/`Inspect` precedent follow the repository's own conventions. One residual risk the operator already accepted is in the advisory notes. No ADVISORY-HOLD.

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | PASS | New variant and handshake field follow the `Inspect`/`InspectHost` and `results_flushed` precedents. The wire form is pinned by test #1, and every existing `Cleaned` serializes byte-identically (test #2). |
| Error handling | PASS | Unknown lookup gives `Uncertain{LocalStateUnknown}`. A helper `Failed` is passed through. A helper `Cleaned` naming another object becomes unknown. An older agent gets a counted, logged refusal at `issue_command` and silence at `finish`. An interrupted `CleanupPlacement` falls into `remains`'s default arm (unknown), and the next minute's command looks again. |
| UI/UX match to spec | PASS | Copy only: the pool-queue waiting reason now says a start that was never confirmed is cleaned by the agent only if it is recent enough, otherwise by repair. Consistent with the docs and the health detail. |
| Accessibility | N/A | No markup or interaction change. |
| Architecture gate | PASS | A: plan PASS (Phase 3), anti-duplication PASS (Phase 7). A-dup's two warns are recorded under the advisory notes. |
| Code organization | PASS | One lookup per runtime (`interrupted_start`), one evidence constructor (`docker::cleaned`, now `Option`), and resolution in the dispatcher. No dead code, commented-out code, TODO, `dbg!` or `println!` in the non-test diff. Nothing conflicts with A's verdicts. |
| Security | PASS | The capability gate is inside the transaction, so an agent replaced between the reconciler's pre-check and the seal can't race it. Release requires the agent's `Cleaned`, bound by scope to the placement and generation. No secret handling touched. |
| Performance | PASS | Docker's lookup for this form is bounded: 3 attempts, 5 s per call, 3 s apart (about 24 s worst case, inside the 55 s cleanup deadline), so the one-command-at-a-time agent is not held. Start recovery keeps 20 attempts at its old limit. One extra boolean in an existing SELECT and one extra pre-check query per uncertain placement per pass. |
| Visual regression | N/A | See the Visual-diff-tool precondition. |
| Naming consistency | PASS | `cleans_by_placement`, `CleanupPlacement`, `host_cleans_by_placement`, `CleanupByPlacementUnsupported`, `rebooted_since_start`: consistent with neighbours. Migration `0057_` follows `0056_`. |
| Test quality (`testing/test-quality.md` §7) | PASS | See below. |

### Test-quality audit (§7), 13 authored tests plus the schema column lists

Per test: each names one behaviour and sits at the cheapest sufficient tier. #1 and #2 are serde and `evidence_matches` at unit tier. #3 and #4 are `issue_command` and handshake at service tier over the real schema. #5 and #6 are `finish` at reconciler tier. #7 to #10 are the dispatcher with a recording helper. #11 uses the real Docker runtime with a stand-in `docker`, the only place the wait is observable. #12 and #13 are API binary plus real agent, the only place the supervisor's handshake flag and `/health` visibility can be seen.

- **Fails in isolation, for the right reason.** T's Phase 4 stub copy showed each failing on its behavioural assertion. The stale-epoch exemption mutation fails #3 with `Refused(StaleEpoch)`. T's Phase 7 mutation (`rebooted` forced to false) fails #9 only, with `[true, false]` vs `[true, true]`. I read all assertions: none is tautological or unreachable.
- **Behavioural, not structural.** They assert wire forms, stored rows, evidence, state and counters, and `/health` text. The recording fakes assert calls only where the call is the behaviour (the helper receives `Cleanup{found}`, and a bound runner needs no lookup).
- **Non-duplicative.** AC2 is proved once per layer (#2 protocol, #5 server settlement, #8 agent), not three times at one tier. #12's `lookups == 2` partly echoes #9; I leave it because #12 also proves the supervisor flag, delivery and `machine_ready`, and `lookups == 2` is the cheap proof the e2e setup did what it claims.
- **Proportionate.** 13 tests across protocol, gate, handshake, `finish`, dispatcher, Docker wait and e2e, for a feature that adds a protocol variant, a capability, an agent resolution with four outcomes and a changed `finish`. No delete-or-merge findings.
- **Smells.** None of: assertion-free, tautological, unreachable outcome, mock-shaped (the fakes implement the existing `RuntimeHelper` seam; T added no new trait method), snapshot-everything or coverage padding. #6 is a deliberate guard. It goes red if `finish` tries `CleanupPlacement` before the `RunnerStarted` branch, so it can fail for the right reason, though on the pre-change tree it fails only on the missing column.

## Scope check
F delivered exactly the brief's Design 1 to 6 and ACs 1 to 8, plus A's findings 5 to 7 (the Tart and helper-socket limits documented with no code change, the seven user-facing places, the schema column lists). No over-delivery: no new release path, no change to `gridops-tart-agent`, no socket-protocol extension, and `Cleanup`, `HelperRequest` and the docker and native cleanup handlers are untouched apart from the `Some(..)` wrap. No under-delivery.

For O's PR body (A finding 7, and the brief's "keep #328's tables true"): the PR must carry #328's tables:
- Release callers unchanged: settlement is `apply_to_placement`'s cleanup arm.
- `finish` issues `CleanupPlacement` (may resolve, stale epoch allowed, capability-gated).
- One new `IssueRefusal`: `CleanupByPlacementUnsupported`.
- No new reader of `authority_expires_at`.

The PR body needs `Closes #331`.

## Verdict

PASS: all acceptance criteria are met, the implementation is spec-compliant, and quality is acceptable. Ready for O to commit.

## Advisory notes
Non-blocking.

1. **Residual risk behind operator ruling 3, for the operator's awareness.** "No environment journaled = absence" is only as good as the agent's journal. An agent enrolled with a new state directory has an empty journal, so it answers `Cleaned` (absence) for any unconfirmed-start placement, even where a `gridops-<environment>` container from the old journal still runs. This is an accepted ruling, and `docs/fleet-agent.md` states the data-directory precondition. I recommend the docs also say the consequence plainly: the placement is released and a runner may still be running on the machine. A new state directory is rare and operator-driven. The wording at `docs/fleet-agent.md` (the "no environment was journaled" bullet) is the place for it.
2. **Placeholder version in the docs.** `docs/fleet-agent.md` says the needed agent is "built with #331 (the first release after v0.2.0)". Replace it with the real version at release (T and F noted this).
3. **Frontend not built or linted.** The change is one string literal, which I syntax-checked. A CI frontend run will cover it.
4. **`registry/unconfirmed.rs` module doc.** Its line "on the administrator's word instead of the agent's journal" is still true for an older agent but now reads as the only path. It was not in A's list of seven places. Optional touch-up.
5. **A-dup's two warns, still non-blocking.** `rebooted_since_start` repeats `rebooted_since`'s final boot comparison, and Docker's `interrupted_start` picks its retry budget from the operation. Revisit if a third caller appears.
6. **Test #11 takes about 9 s** (three 3 s sleeps with the stand-in Docker unreachable). It pins "answers soon" at the only tier where that is observable, so I kept it. If suite time matters, the stand-in could answer `gone` only.
7. **Load flakes.** F saw two (`classifying_inside_a_gitlab_write_transaction...`, `cleanup_removes_the_work_folder...`). Neither recurred in T's full run or in my targeted runs.
