# Handoff-A: Phase 3 - Break the uncertain-placement authority deadlock  (up-front plan review)

**Date:** 2026-12-11
**Branch:** fix/316-authority-deadlock (code base eede8ba; #310 / PR #314 is merged in it)
**Brief reviewed:** docs/handoffs/0316-authority-deadlock/brief.md   **Reuse map:** none (no `survey.md`). The brief's "Notes for the implementor" serve as the map   **Wireframe:** N/A (no new screen; the fleet-health change extends an existing concern)
**Verdict:** BLOCK

## Summary

BLOCK. Design item 1 has two halves, and neither can be built as the brief writes it.

- **"Resolve from inventory" has nothing to resolve from.** The inventory protocol carries no per-placement runtime object. Every placement is "missing" from every inventory, so a literal build would write false absence proofs and release capacity under containers that may still be running.
- **"Allow resolving commands without full authority" names one gate of four.** The brief names only `placement::issue_command`. The same authority also gates the API's `poll_commands`, the agent's poll loop and the agent's envelope validation. A fix to `issue_command` alone issues a cleanup that is never delivered, and the deadlock stays in production. A core test that fakes the agent's result would still pass.

The brief has to choose how resolution and the narrowed authority are represented before T writes RED tests. Each choice decides which layers change: core only, or the wire protocol and the host agent too. It also decides whether design item 6 ("clears after deploy, with no manual step") can hold without upgrading the agent on Io.

Design items 2, 3 and 5 extend the right existing objects. The warn findings below are rulings on how they do it. They stop a fourth eligibility definition, a parallel health concern and an import cycle.

### BLOCK findings

- [correctness] Design 1, "Resolve from inventory" (and AC1, AC3, AC6, and item 4's remedy): the host's inventory has no placement resource to look for. `InventoryReport` (`crates/gridops-core/src/fleet/protocol/inventory.rs:247`) is domains, backends, interactive sessions and samples. The agent sends one root domain, its backends' capabilities, no interactive sessions and one root sample (`crates/gridops-host-agent/src/supervisor.rs:320-331`). The handshake carries no list of owned resources either. So "the current-session inventory lacks the placement's resource" is true of every placement on every host. Built as written, the change would set `local_absence_proven_at` and release allocations for placements whose runner may still be running. `release()` documents that column as "nothing of this placement can exist on the host" (`registry/commands.rs:495-524`). The brief must either name the protocol and agent extension that adds per-placement evidence, or drop this half and rely on the agent's existing cleanup proof (see Notes for O, 1).
- [completeness] Design 1, "Allow resolving commands without full authority", whose notes name only `placement.rs:415`: the same authority gates delivery in three more places, and the brief names none of them.
  - `RegistryService::poll_commands` returns nothing unless `agent_session_id=? AND authority_expires_at>?` (`registry/commands.rs:119-132`).
  - The agent's `Supervisor::commands` does not poll at all while `work_authority_expires_at` is absent (`gridops-host-agent/src/supervisor.rs:432-454`).
  - `AgentCommandEnvelope::validate_against` refuses any command when `now >= session.authority_expires_at` (`protocol/agent.rs:459`).
  - A cleanup that only `issue_command` lets through stays `pending`, and `cancel_undeliverable` cancels it at its deadline.
  - The brief must choose how the narrowed authority is represented and name every layer it touches (see Notes for O, 2). Either choice also changes what `authority_expires_at` means to the scaler's and admission's eligibility checks, which design item 2 reads.

## Findings

| # | Severity | Plan element | Drift dimension | Finding | Suggested fix |
|---|---|---|---|---|---|
| 1 | block | Design 1 "Resolve from inventory"; AC1, AC3, AC6; item 4's remedy | layering / contract | No per-placement runtime object exists in the inventory protocol or the handshake (see BLOCK findings). Built as written, the change gives false absence proofs and releases capacity under live containers. The only absence proof in the codebase today comes from the agent: `SuccessEvidence::Cleaned { local_absence: LocalAbsenceClaim }` from a cleanup, applied by `apply_to_placement` (`commands.rs:361-367`). | Amend the brief: Notes for O, option 1a or 1b. |
| 2 | block | Design 1 "Allow resolving commands without full authority"; AC2 | layering / cross-cutting (authority) | `authority_expires_at` gates issue (`placement.rs:428`), delivery (`commands.rs:119-132`), the agent's poll (`supervisor.rs:432-454`) and the agent's validation (`agent.rs:459`). The brief names only the first. `HeartbeatResponse` is `deny_unknown_fields` (`inventory.rs:552`) and the agent parses it with that type (`client.rs:12,120`). Adding a field the server sends breaks the heartbeat of every older agent that receives it. | Amend the brief: Notes for O, option 2A or 2B. AC2's test must cover delivery through `poll_commands`, not only the insert. |
| 3 | warn (ruling) | Design 2 eligibility: "the same eligibility admission uses, e.g. `blockedHosts` covering every host of the pool" | pattern consistency / dependency direction | The codebase has four eligibility definitions and none dominates. Admission's `candidates` (`admission.rs:586`) plus `host_selector_matches` (`:850`) is in Rust and works per intent. The scaler's `authorized_backends!` (`targets.rs:1269`) and `pool_blocked_hosts` (`targets.rs:1234`) both **ignore profile host/tag selectors**. `profile_selector_predicate` (`registry/queries.rs:1066`) is a SQL twin of the selector rule. Under a pin-blind rule, a pool pinned to one machine (linux-io is most likely pinned this way) looks eligible whenever another machine has the target grant, and the fall-through never fires in the incident's case. The pool's built-in-host path (the first branch of `pool_platforms!`) has no fleet authority and must count as eligible. `fleet::targets` already imports `crate::autoscaling` (`targets.rs:12,1587`), and `autoscaling.rs` imports nothing from `fleet`. A call from autoscaling into fleet would make a module cycle. | Ruling: one SQL fragment owned by `fleet::targets`, built from `authorized_backends!` plus the selector rule (one definition, shared with `profile_selector_predicate` rather than copied). Export it with `#[macro_export]` as `pool_choice_tier!` and `fleet_machine_now!` are. `autoscaling.rs` splices it into the candidate SQL as an `eligible` column. Do not copy admission's `candidates` SQL into autoscaling, and do not call fleet functions from it. |
| 4 | warn (ruling) | Design 2 "In `assign_queued_jobs` (GitHub) and its GitLab twin" | naming / abstraction | There is one `assign_queued_jobs` (`autoscaling.rs:895`) for both platforms, keyed by `QueuedJobKey`. The twins are `github_job_candidates` (`:707`) and `gitlab_job_candidates` (`:785`), which share `pool_room!()`. Both the scaler (`queued_job_owners`, `:362`) and the display (`waiting_owners`, `:565`) read this rule, and the doc comment at `:333-337` requires that they agree. | Add eligibility once, to `QueuedJobCandidate` (both candidate queries select it). Have `assign_queued_jobs` treat an ineligible pool as having no room, so both views change together. Keep the `pool_choice_tier!` order untouched. Do not add a second, GitLab-only assignment function. |
| 5 | warn | Design 3 "count it, following the reconciler's conventions"; AC5 "increments the counter (asserted)" | cross-cutting | Neither the reconciler nor core has a counter or metrics facility (no `metrics::`/`counter!`/prometheus). Counting in this codebase is DB state, e.g. `runner_pools.provision_failure_count` (`reconciler/main.rs:3970-3974`), or event rows written by `audit_and_event`. | The brief names the sink: a DB-persisted count that fleet health can read. Do not add a metrics crate or process-global registry. |
| 6 | warn (ruling) | Design 3 "Surface a host that stays not-ready ... in fleet health, with the placement IDs" | duplication | A live `uncertain:<host>` concern already exists (`gridops-api/src/fleet/health_live.rs:297-324`). So does a per-host list of uncertain placements (`RegistryService::unconfirmed_placements`, `registry/unconfirmed.rs:72`), plus `pool_blocked_hosts` for the pool queue's `blockedHosts`. | Extend the `uncertain:<host>` concern (detail: the placement IDs and the withheld authority) from the existing reads. Do not add a parallel concern key or a new read of the same rows. |
| 7 | warn (ruling) | Design 3 "When `issue_command` returns `None`, log ... the reason" | contract shape | `Ok(None)` currently means both "refused" and "idempotency key already used" (`placement.rs:412-414,478,498`). The cleanup key is per minute (`fleet.rs:665,726`), so a duplicate comes up on most passes and is benign. | Change the return type in place (e.g. an enum: issued, duplicate, refused with a reason). Log and count only refusals. Update all four callers (`fleet.rs:582,659,672,720`); `start_with_material` uses `.is_some()`. |
| 8 | warn (ruling) | Design 1 settlement ("settle the placement (cleaned) and release its allocation") | reuse | Settlement already exists in the registry layer: `commands::release` / `erase_bootstrap` / `keep_uncertain_while_unsettled`, used by `settle_unreceived` (`commands.rs:568`) and `repair_unconfirmed` (`unconfirmed.rs:138`). `placement::abandon_unstarted` already repeats the release SQL a second time. | Any automatic settlement runs in the registry transaction (inventory or heartbeat) and calls those helpers. Do not add a third copy of the release SQL. |
| 9 | warn | Design 5 sweep (baseline for F's list) | completeness | `issue_command` callers: start (`fleet.rs:582`), cleanup in `follow` (`:659`), inspect in `follow` (`:672`), cleanup in `finish` (`:720`). `host_has_authority`: `register_and_start` (`:420`). No `stop` is issued anywhere. Prepare is built by admission (`build_prepare_envelope`, `admission.rs:1228`), not by `issue_command`. `expire_registering` (`fleet.rs:359`) already abandons a `registering` placement on a host without authority. Authority-gated eligibility checks: admission `candidates` (`admission.rs:659`) and `diagnose` (`admission.rs:323-331`); `authorized_backends!` (via `machine_ready`, `machine_available`, `Room::load`); `poll_commands`. The webhook's `scale_for_queued_job` (`gridops-api/src/webhooks.rs:855`) is a third tier-ordered pool picker that returns at the first compatible pool. | Use this as the sweep's starting list. Per #310's A ruling 2, the webhook gets no ownership rule of its own: record its verdict (the reconciler's owned-job scale-up covers the fall-through) or route it through the ownership rule. |
| 10 | warn | Design 4 stale epoch | evidence | `recover_host` / re-enroll bump `fleet_hosts.epoch` (`registry/mod.rs:589`) without settling the host's placements. `reconciled()` counts `uncertain` placements of any epoch (`inventory.rs:1088-1089`), while `issue_command` and `host_has_authority` require `p.host_epoch=h.epoch`. So the stale-epoch stranding is plausibly real. | F confirms it with a test. Its remedy follows whichever option resolves finding 1. A placement of an old epoch can never receive a command in either option, so its resolution cannot rely on one. |

## Notes for O

The brief needs these amendments before A re-reviews. Under the Workflow script, they go in the brief for a **fresh** run, not `resumeFromRunId`.

**1. Finding 1 (resolve from inventory): pick one.**

- **1a. Keep inventory resolution.** Add to the Design and the Notes:
  - A new collection on `InventoryReport` / `RawInventoryReport`: the placements or local resources the agent owns. Both types are `deny_unknown_fields`, so the server ships first.
  - The collection is included in `canonical_inventory_bytes`.
  - The host agent fills it from its journal's environments and `local_identity` (`gridops-host-agent/src/journal.rs`) for docker, native and tart.
  - An inventory **without** the collection (from an older agent) is "no evidence" (AC3: wait). It never counts as absence.
  - Design item 6 then needs the Io agent upgraded, or the brief states that item 6 relies on 1b alone.
- **1b. Drop inventory resolution.** Resolve through the agent's own cleanup proof, which already exists:
  - `Cleaned { local_absence }` → `release` and `cleaned` (`commands.rs:361-367`).
  - The docker helper answers `cleaned` for a container that is already gone (`gridops-host-agent/src/docker.rs:1308`).
  - The agent journal never deletes environments, so dispatch still owns the identity.
  - Rewrite AC1 and AC3 around that path.
  - State the rule for an uncertain placement that has no `RunnerStarted` evidence, which `finish` cannot clean (`fleet.rs:716-718`).

**2. Finding 2 (resolving authority): pick a representation and name its layers.**

- **2A. A narrower "resolving" grant, carried end to end.** It touches:
  - `issue_command`: only cleanup or inspect, for an `uncertain` placement, with the same session, epoch, enrollment and integrity checks.
  - `poll_commands`: delivers only those kinds without full authority. This needs a kind filter beside `NEXT_DELIVERY`.
  - A `HeartbeatResponse` field (or equivalent) so the agent polls. State the compatibility rule for older agents, which reject unknown fields. For example, send the field only to agents whose handshake `agent_version` or protocol range supports it.
  - The agent's `Supervisor::commands` and `validate_against`.

  This is an agent change, so design item 6 needs the agent upgraded on Io.
- **2B. One grant.** Authority returns for a current session with a complete inventory even while placements are uncertain, and "no new work until ready" becomes an explicit predicate in:
  - admission's `candidates` and `diagnose`;
  - `authorized_backends!`;
  - `host_has_authority` / the start issue.

  This is server-only: the protocol, poll and agent do not change, and item 6 holds after a server deploy. The sweep must then cover every reader of `authority_expires_at` as "may take new work". Under 2B, finding 3's eligibility fragment must include the new predicate.

Either way, AC2's test must prove the cleanup is **delivered** (through `poll_commands`), not only inserted.

**3. Fold warns 3 to 8 into the brief as rulings,** as on #310. If the operator wants a different seam for any of them, say so in the brief.

## Patterns referenced

- `crates/gridops-core/src/fleet/registry/commands.rs`: `poll_commands`, `apply_to_placement`, `release`, `settle_unreceived`, `cancel_undeliverable` (authority, delivery and settlement).
- `crates/gridops-core/src/fleet/registry/inventory.rs`: `submit_inventory` resets the session to `reconciling` (`:208-219`), `heartbeat`, `reconciled`, `work_authority`; and `crates/gridops-core/src/fleet/protocol/inventory.rs` (the report and response contracts, `deny_unknown_fields`).
- `crates/gridops-core/src/fleet/placement.rs` (`issue_command`, `host_has_authority`) and `crates/gridops-reconciler/src/fleet.rs` (`tick`, `follow`, `finish`, `expire_registering`).
- `crates/gridops-core/src/autoscaling.rs` (`pool_room!`, `pool_choice_tier!`, `queued_job_candidates`, `assign_queued_jobs`, `waiting_owners`) and `crates/gridops-core/src/fleet/targets.rs` (`authorized_backends!`, `machine_available`, `pool_blocked_hosts`).
- `crates/gridops-host-agent/src/supervisor.rs` (poll gating), `crates/gridops-core/src/fleet/protocol/agent.rs` (`validate_against`), and `crates/gridops-api/src/fleet/health_live.rs` (the `uncertain:<host>` concern).
