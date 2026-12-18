# [Fleet: let an operator lift a machine's start gate early](https://github.com/Performant-Labs/gridops/issues/397)

## Problem

After 3 start failures in 15 minutes, a machine stops accepting new runners (`start_health::start_gate`). Today an operator has no way to lift that early. The gate clears only when:

- the third most recent failure is more than 15 minutes old, or
- a start succeeds, which can't happen while the machine gets no new runners.

So even after the operator fixes the cause, such as a full disk, a stopped Docker or a network problem, the machine sits idle until the window ends while jobs queue.

## Proposal

Add an operator action that lifts the gate now.

- **API:** `POST /api/v1/fleet/hosts/{host_id}/start-gate/lift`, with the `fleet:operate` scope like the other machine actions. It records a `start_gate_lifted` fleet event with who lifted it and when, and returns the machine's new read. If the machine has no gate, it changes nothing and says so.
- **Rule:** `start_gate` treats the latest lift like a successful start. Only failures after it count, so the gate lifts at once. If the cause isn't fixed, three new failures set the machine aside again, so the protection stays.
- **UI:** an operator sees a "Start accepting runners now" button on the machine page and in the machine list, next to the "Not accepting new runners" message. A confirmation states the failure count and the time the gate would otherwise lift. The machine's events list shows the lift.
- **Audit:** the lift goes in the audit log like the other machine actions.
- **Everything that reads the gate agrees:** the Overview alert, the fleet health `start-gate:<host>` warning, release pre-flight's `start-gate` check and admission all use `start_gate`, so they need no separate rule. The host read, the Overview alert, admission and pre-flight see the lift at once. The fleet health warning clears when health is next computed: its answer is cached for up to 30 s (`CACHE_TTL_MILLIS`), as after any other machine action. Tests check each one.

## Tests

- `evaluate`: a lift after the failures clears the gate, and three failures after the lift set it again.
- HTTP: the lift needs `fleet:operate`, a user with read access only gets 403, it records the event and audit entry, a machine with no gate is left unchanged, and the host read and Overview alert clear at once, and the health warning is gone on the next computation (fresh cache, or the health clock advanced past the 30 s cache).
- UI: the button shows only to operators and only while the gate is set, and the confirmation shows the failures and the gate's end time.



## Implementation notes (from the architecture review, 2026-12-17)

- **Health cache:** option (a), chosen by the operator on 2026-12-18. No new hook from the lift into the health cache.
- **Event:** store it through `audit_and_event` as `fleet.host.start_gate_lifted` (target `host`), with the constant in `start_health.rs`. On the wire, the events read shows it as `start_gate_lifted` (`HostEventKindV1::StartGateLifted`).
- **Rule:** the lift is a reset like the latest successful start: only failures after max(latest success, latest lift) count, read inside `start_gate`, so every reader gets it.
- **Response:** `200 {"status": "lifted" | "not_gated", "item": <HostReadV1>}`. No body, no `expectedRevision`, no Idempotency-Key, and no `fleet_hosts.revision` bump.
- **UI:** move `useFleetAction` unchanged into `src/features/fleet/` and build one shared lift component that both the machine page and the list render. Show it on the existing rule (`projection === "host"` and a start gate set).
- **Also update:** the route in `router()` and `TOKEN_SCOPED_ROUTES`, both tables in `docs/fleet-api.md`, the OpenAPI path and `HostEventKind` enum, the docs that list how the gate clears, `startGateLabel`, `hostEventReadV1Schema` and `eventLabel`. Either mirror the lift in `scripts/fleet-health-oracle.py` or list it there as a simplification.


## Comments from the issue thread

### Comment 1, 2026-12-17T23:06:52Z

**Started** 16:06 MST. On Callisto, Aftersight claude-pipeline (Callisto's server, project `gridops`), rigor in-session, uiSurface true.
Worktree `.claude/worktrees/397-start-gate-lift`, branch `issue-397-start-gate-lift` from master `5438139`. Machine GREEN.
Note: the project doesn't set `mergeMode`, so it defaults to `auto`. Mergify merges this repo, so the pipeline's merge rule should stop at `awaiting-merge`. Nobody merges without the operator's OK.

### Comment 2, 2026-12-17T23:08:39Z

**Pipeline stopped** 16:08 MST: `preflight-failed`. Nothing was built or pushed, and no PR was opened.

The failing row (every other row passed):
> **Orphaned worktrees**: fail. `orphan worktree(s): 0362-io-pressure on ab/352-single-review (issue 362 closed); not the pipeline's, not checked: docs-311-tags (on docs/311-tags-row-v6-v7), build-master (detached)`

The runbook says this one is the operator's: an agent must not delete a leftover worktree. To unblock, the operator removes or keeps `.claude/worktrees/0362-io-pressure` in the main checkout, then the story can be launched again with the same arguments.
Per the rules this run is over. I've left the worktree `.claude/worktrees/397-start-gate-lift` (clean, still at `5438139`) for a relaunch.

### Comment 3, 2026-12-17T23:34:21Z

**Started on Jupiter** 16:34 MST. Aftersight claude-pipeline against Jupiter's server (project `gridops`), rigor in-session, uiSurface true, closing `Closes #397`.
Worktree `.claude/worktrees/397-start-gate-lift`, branch `issue-397-start-gate-lift` from master `5438139`.
Machine is YELLOW (clearing), so I'll launch the run once it's GREEN.

### Comment 4, 2026-12-17T23:45:30Z

**Run launched** 16:45 MST (deterministic mode). Machine GREEN.

### Comment 5, 2026-12-17T23:58:17Z

**Pipeline stopped** 16:57 MST: `needs-amendment` (`brief-unchanged-since-blocked-review`) at gate `arch`. Per my orders this run is over. Nothing was pushed and no PR was opened.

The worktree `.claude/worktrees/397-start-gate-lift` on Jupiter keeps 3 local commits: the brief (copied from this issue), D's wireframe and handoff, and A's BLOCK handoff (`docs/handoffs/397/handoff-A.md`). The design gate didn't stop for sign-off; A's block stopped the run first. Wireframe (local commit only): `docs/handoffs/397/wireframe.html`.

Next step is the operator's: amend the brief (choose (a) or (b) below), then start a fresh run.

Exact text from the pipeline:

[A] Phase 3 plan review for #397 (lift a machine's start gate early): BLOCK on one point. Handoff: docs/handoffs/397/handoff-A.md. Journal entry added to docs/handoffs/397/decisions.md.

### BLOCK findings
- [correctness] The brief says every reader of the gate sees the lift "without separate changes" and asks for an HTTP test that the fleet health warning clears "at once". The `start-gate:<host>` concern is computed live from `start_gate` (crates/gridops-api/src/fleet/health_live.rs:312-322). But `GET /api/v1/fleet/health` caches its whole answer, live concerns included, for 30 s per window (`CACHE_TTL_MILLIS`, crates/gridops-api/src/fleet/health.rs:7, :63, #240), and no write clears that cache. A test that sees the warning, lifts, and reads health again within 30 s fails. That pushes F to add a hook from a fleet write into the health cache, which no other machine action has. Amend the brief to choose one:
  - (a) Recommended, no new seam: the health warning clears when health is next computed, within 30 s. The test reads health on a fresh cache, or advances the health clock (`AppState::with_fleet_health_clock`) past the 30 s cache.
  - (b) The lift also clears the cached health answers through a new `FleetHealthState` method, named in the brief with its test.

  Then start a fresh run.

### Warnings (binding guidance for T and F; they do not block)
2. Event naming: store the event through `audit_and_event` (registry/mod.rs:2253) as `fleet.host.start_gate_lifted`, like `fleet.host.lifecycle_changed`. Put the constant in start_health.rs. Treat `start_gate_lifted` as the wire kind: add `HostEventKindV1::StartGateLifted` and an exact match in `event_kind()` (queries.rs:1854). Do not write the audit row and the event separately.
3. UI reuse: `useFleetAction` is private to fleet.machines.$hostId.tsx:121. Moving it into src/features/fleet/ is approved as a planned refactor. Build one shared lift component (button, confirmation, outcome toasts) used by both routes, with text helpers next to `startGateLabel` in placement-failures.ts. Do not copy any of this into fleet.index.tsx.
4. Response shape: one `RegistryService` method checks for a gate and records the lift in its own transaction, using `ensure_system_admin`, `start_gate(&mut tx)` and `audit_and_event`. The handler then calls `get_host` and returns `{status: "lifted"|"not_gated", item: HostReadV1}`, status-tagged like `IssueResponse`/`RecoveryResponse`. Use no body, no `expectedRevision` and no Idempotency-Key, and do not bump the host revision. The zod schema reuses `hostReadV1Schema`.
5. Who sees the button: users with a `host_user_grants` read/operator row also get the full `host` projection (queries.rs:939-946); only tests create such grants today. Keep the existing `projection === "host"` rule that every machine action uses, and add no per-feature capability flag.
6. The Python health oracle (scripts/fleet-health-oracle.py:1221) has its own copy of the gate rule. Mirror the lift there, or list it under the oracle's simplifications and keep lifts out of the end-to-end seed data.
7. Docs and contract text that list the gate's only ways out need updating: OpenAPI `StartGate`, docs/fleet-api.md:776-790, fleet-agent.md:1712, fleet-automation.md:322, and `startGateLabel`. Register the route in `router()` and `TOKEN_SCOPED_ROUTES` (`fleet:operate`), in both fleet-api.md tables, and in the OpenAPI path and `HostEventKind` enum.

### What the review confirmed
The rule change belongs inside `start_health::start_gate`: treat the latest lift like a successful start, read with `MAX(created_at)` on `fleet_events_host_kind_time_idx`, and keep `evaluate` pure. The host read, the Overview alert, admission and the release pre-flight all call `start_gate`, so they need no separate change. The closest analogous feature is `set_host_lifecycle` (registry/mod.rs:886) and its `lifecycle` handler (enrollment.rs:353).

**Recovery:** Amend the brief (and Reuse map) to resolve the findings above, then start a FRESH run; do not use resumeFromRunId -- a resume replays the cached reviewer verdict. To proceed past this gate anyway, re-invoke with args.briefGateOverride = { operator, reason, gate: 'review-loop' }, which is journaled.


### Comment 6, 2026-12-18T21:00:51Z

**Not launched**, 14:00 MST. Second run on Jupiter (Jupiter's server, project `gridops`, in-session, uiSurface). Host, server and token env checked, machine GREEN. Worktree reset to origin/master `e45d76a` as ordered (run 1's 3 commits are saved in `~/.gridops-397-run1/`).

**Why I stopped:** run 1's row on Jupiter's server is still **open**, so the pipeline would resume it, not start fresh:

`aftersight run-state --worktree …/397-start-gate-lift`
> run 01a28666-f055-7ac3-9f05-08ede2e0ab30: phase A_ARCH, revision 11 (stopReason `needs-amendment`, stopGate `arch`, ended: none)

The runbook says a call with the same arguments picks up at the stored phase: here that's the arch review. It skips Brief and D, and the brief it wrote is gone from the reset worktree. Ending a row is the operator's step, not mine.

**To unblock (operator):**
`aftersight story abandon-run 306 --reason "fresh run after #397 amendment"` (story 306 = #397; needs `config:revise`). Then relaunch me with the same order.

**Also note:** run 1's design gate was approved by `pipeline:unattended-d-gate` (Dec 17 16:50 MST), not by a person. So a fresh run may not stop for wireframe sign-off as you expect.


### Comment 7, 2026-12-18T21:06:47Z

**Run launching** 14:08 MST, fresh. Run 1 (`01a28666…`) shows ended: abandoned (14:06 MST), and the pipeline starts a new run when no row is open. Jupiter's server, project `gridops`, in-session, uiSurface true, `Closes #397`, deterministic mode. Worktree clean at origin/master `e45d76a`. Machine GREEN.


## Source material read

- docs/fleet-api.md
- scripts/fleet-health-oracle.py
- crates/gridops-core/src/fleet/start_health.rs
- src/features/fleet/
- src/features/fleet/placement-failures.ts
- src/routes/_app/fleet.machines.$hostId.tsx
- src/routes/_app/fleet.index.tsx
- crates/gridops-api/src/fleet/health_live.rs
- crates/gridops-api/src/fleet/health.rs
- crates/gridops-core/src/fleet/registry/mod.rs
- crates/gridops-core/src/fleet/registry/queries.rs
- crates/gridops-api/src/fleet/enrollment.rs
- docs/fleet-agent.md
- docs/fleet-automation.md
- docs/handoffs/397/handoff-A.md (not found)
- docs/handoffs/397/wireframe.html (not found)
- docs/handoffs/397/decisions.md (not found)
- .claude/worktrees/0362-io-pressure (not found)
