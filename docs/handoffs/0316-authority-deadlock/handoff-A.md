# Handoff-A: Phase 3 - Break the uncertain-placement authority deadlock  (up-front plan review, round 2)

**Date:** 2026-12-11
**Branch:** fix/316-authority-deadlock (brief amended at bc88757; code base eede8ba)
**Brief reviewed:** docs/handoffs/0316-authority-deadlock/brief.md   **Reuse map:** none (no `survey.md`). The brief's Design and "Notes for the implementor" serve as the map   **Wireframe:** N/A (no new screen; fleet health extends an existing concern)
**Verdict:** PASS

## Summary

PASS. The amended brief resolves both round-1 BLOCKs.

- **1b** settles an uncertain placement only on the agent's `Cleaned { local_absence }` answer, through the existing `apply_to_placement` → `release` path (`registry/commands.rs:361-367`). It no longer infers absence from an inventory that has no per-placement data.
- **2B** brings back the single grant. With it, `issue_command` (`placement.rs:428`), `poll_commands` (`commands.rs:119-132`), the agent's poll loop (`supervisor.rs:432-454`) and `validate_against` (`agent.rs:459`) all let a cleanup through unchanged. AC1 requires delivery through `poll_commands`. Every new-work path is in the gate list:
  - all `host_commands` inserts are admission's prepare (`admission.rs:1172`) or `issue_command` (`placement.rs:474`);
  - retries re-enter admission (`retry.rs`).

The round-1 rulings (findings 3 to 8) are folded in as written.

The findings below are warn-level rulings on seams the brief leaves open or names imprecisely. One of them (11) corrects round 1's finding 6, which named an admin-gated read for a collector that has no principal.

### Resolved findings

- **[R-1]** **[B-1]** "Design 1, "Resolve from inventory" (and AC1, AC3, AC6, and item 4's remedy): the host's inventory has no placement resource to look for." — The brief takes option 1b. The only proof is the agent's `Cleaned { local_absence }` answer to a delivered cleanup, applied by `apply_to_placement` → `release`, and nothing is inferred from the inventory, from elapsed time or from "no command outstanding" (Design 1, AC1, AC2). Inventory resolution is out of scope. The brief also states a rule for a placement with no `RunnerStarted` evidence.
- **[R-2]** **[B-2]** "Design 1, "Allow resolving commands without full authority", whose notes name only `placement.rs:415`: the same authority gates delivery in three more places, and the brief names none of them." — The brief takes option 2B: one grant, server-only, so `issue_command`, `poll_commands`, the agent's poll and `validate_against` pass unchanged. "No new work" is one predicate applied at admission (`candidates`, `diagnose`), `authorized_backends!`, `host_has_authority` with the start issue, and the queue-eligibility fragment. Every reader of `authority_expires_at` is swept (AC8). AC1 requires delivery through `poll_commands`.

(The driver reported the earlier findings as "none could be read". B-1 and B-2 are the two items of round 1's `### BLOCK findings`, in order, preserved below.)

## Findings

Numbered from 11 so that the brief's references to round 1's findings 3 to 9 stay valid.

| # | Severity | Plan element | Drift dimension | Finding | Suggested fix |
|---|---|---|---|---|---|
| 11 | warn (ruling) | Design 3, bullet 3: "Build it from the existing reads (`RegistryService::unconfirmed_placements`, `pool_blocked_hosts`)" | layering / cross-cutting (auth) | `collect_live` (`gridops-api/src/fleet/health_live.rs:59-62`) takes only a pool and `now`. Its module contract (`:6-24`) reads everything a principal would gate through #197's principal-free fleet-wide reads, chiefly `host_live_reads` (`registry/queries.rs:2409-2474`), which reads as a system admin without a principal. `unconfirmed_placements` (`registry/unconfirmed.rs:72-81`) requires a user principal and runs `ensure_system_admin`, so the collector cannot call it without inventing a principal. `pool_blocked_hosts` (`targets.rs:1234`) works per pool and returns counts, not placement IDs. This corrects round 1's finding 6. | Move the SELECT of `unconfirmed_placements` (the part after its admin gate) into a principal-free helper in `unconfirmed.rs` that takes `(tx, host_id)`. `unconfirmed_placements` calls it after its gate. `host_live_reads` calls it per host inside its read transaction and carries the IDs on `HostLiveRead`, next to `counts.uncertain_placement_count`. That keeps one SQL, needs no invented principal and adds no new read of the same rows. The concern's detail may point to the existing administrator repair (`repair_unconfirmed`, `unconfirmed.rs:138`), which already covers the "stays uncertain" outcomes of designs 1 and 6. |
| 12 | warn (ruling) | Design 4: the fragment is spliced "into the candidate SQL as an `eligible` column" | contract shape / abstraction | The brief does not say whether eligibility is per pool or per platform. A pool can run several platforms (`targets::choose_platform`, `targets.rs:1655`; `pool_platforms!` emits one row per platform, `autoscaling.rs:59`), and `authorized_backends!` is per profile (`p.id=?`, `targets.rs:1269`). With a pool-level flag, a Linux+macOS pool whose only eligible machine is the macOS one would keep a Linux job it cannot place. That is the amplifier again, in a narrower form. | Make eligibility per (job, pool), over the platforms that match the job: <ul><li>Refactor `authorized_backends!` so its core correlates on an outer profile alias instead of binding `p.id`. Its current callers (`machine_ready`, `machine_available`, `Room::load`) keep their binds.</li><li>Add an `eligible` column to `pool_platforms!`, set to 1 on the built-in-host branch. `pool_platform_labels` ignores the column.</li><li>The candidate SQL's `eligible` means "some platform that matches the job is eligible".</li><li>Document the exported macro's binds (heartbeat cutoff, now), as the neighbouring macros do.</li></ul> |
| 13 | warn (ruling) | Design 2: "one explicit predicate, defined once" | naming / file structure | The brief names neither the predicate's owner nor its form. Every site is static SQL (`admission.rs:331,659`, `targets.rs:1269`, `placement.rs:297,428`, and design 4's fragment), so it has to be a SQL macro usable in `concat!`. `fleet/mod.rs` declares `admission`, `placement` and `registry` before `targets`, so a `macro_rules!` in `targets` that is not exported cannot reach them. Design 4's exported fragment includes the predicate, so it must also resolve as `$crate::…!`. `reconciled()` (`inventory.rs:1083-1097`) already contains the same `state='uncertain'` clause. | Define the predicate as a `#[macro_export]` macro next to design 4's fragment in `fleet::targets`. It correlates on a host alias and binds nothing, the same way `crate::fleet_machine_now!` is used from `registry/queries.rs:2439`. `reconciled()` either drops its uncertain clause or uses the macro; there is no second copy. `diagnose` gets its own step after `online` for this predicate, following its existing step-per-requirement pattern (`admission.rs:318-345`), so an operator reads "held by uncertain placements" rather than "no machine online". |
| 14 | warn (ruling) | Design 2: "the start issue (`register_and_start`, `fleet.rs:420`; start at `:582`)" | cross-cutting (transactions) | `host_has_authority` is a pre-check that runs outside any transaction. `issue_command` is the `BEGIN IMMEDIATE` transaction that does the insert (`placement.rs:415-500`). A predicate applied only at the call site can race a placement becoming uncertain between the check and the insert. | Apply the predicate inside `issue_command`'s own SELECT for new-work kinds (`StartRunner`), refusing with a "new work withheld" reason through design 3's enum. Also keep it in `host_has_authority`: it is the cheap pre-check that stops `register_and_start` before it mints an upstream registration. |
| 15 | warn | Design 2 sweep: `poll_commands` (`registry/commands.rs:119-132`) and the readers missing from finding 9 | completeness | `poll_commands` delivers every open command of the session (`NEXT_DELIVERY`, `commands.rs:47-53`). Since the brief rules out a poll change, its verdict can only be "may resolve". A start or prepare issued before a placement became uncertain mid-session (`follow`, `fleet.rs:617`; `cancel_undeliverable`, `commands.rs:792`) is therefore still delivered within its deadline. Today the same window lasts until the next inventory refresh (`INVENTORY_REFRESH` = 30 s, `supervisor.rs:50`, which resets the session to `reconciling`), so this keeps parity rather than opening a new hole. Two readers are missing from finding 9: `authorize_output` (`registry/output.rs:300`, runner output upload) and handshake liveness (`registry/handshake.rs:172-188`). Both are "may resolve". | Record `poll_commands`'s verdict and this window in the PR's sweep. AC3's "any path" means the issue paths it lists. Add no kind filter to the poll. |
| 16 | warn | Design 3: "The count is DB state that fleet health can read" | schema placement | The brief names no table or column, and the count needs a migration (the next number is `0055_`; #318 may also add one, and a rebase renumbers). `finish` re-issues the cleanup on every pass (`fleet.rs:720`). A host with no authority at all (offline, or an epoch mismatch) is therefore refused on every pass: the count grows by one per pass and the warning repeats each pass. | Put the count on the entity the concern is about (`fleet_hosts`, read through `host_live_reads`) or on the placement, and say which in the PR. Write it inside `issue_command`'s existing `BEGIN IMMEDIATE` transaction, not in a second one. A warning per pass matches the reconciler's existing per-pass `tracing::warn!` (`fleet.rs:280-316`), so no rate limiter is needed. |
| 17 | warn | Design 2B: "Work authority returns for a current session with a complete inventory" | contract | Two builds satisfy this sentence. One drops the uncertain clause from `reconciled()`, so the session becomes `ready`. The other keeps the clause and changes the grant in `work_authority`, so the session stays `reconciling` while it holds authority. Agents have never seen that combination. Both are safe: the agent reads only `work_authority_expires_at` (`supervisor.rs:362-374`) and ignores `HeartbeatResponse.state`, and no API or UI reads the session state. | F picks one and says which in the handoff. Either way the uncertain clause exists once (finding 13). Update the comments that state the old rule: `inventory.rs:324-325`, and `unconfirmed.rs:4-5` ("Until it settles the host gets no work authority"). |

## Notes for O

PASS, so the brief needs no amendment. Rulings 11 to 17 are for T and F; they leave the ACs unchanged:

- **T:** AC6's health assertion goes through `collect_live`'s output. That is the same under ruling 11.
- **F:** read rulings 11 to 17 together with round 1's findings 3 to 10, which are preserved below.
- **Phase 7:** A-dup checks these rulings.
  - Ruling 11: no invented principal, and the unconfirmed-placement SQL exists once.
  - Ruling 12: eligibility is per platform.
  - Ruling 13: the predicate is defined once.
  - Ruling 14: the predicate is inside `issue_command`.

## Patterns referenced

- `crates/gridops-api/src/fleet/health_live.rs` (`collect_live`, the module's principal-free read contract, the `uncertain:<host>` concern) and `crates/gridops-core/src/fleet/registry/queries.rs` (`host_live_reads`, `profile_selector_predicate`, the `crate::fleet_machine_now!` splice).
- `crates/gridops-core/src/fleet/registry/unconfirmed.rs` (`unconfirmed_placements`, which is admin-gated; `repair_unconfirmed`).
- `crates/gridops-core/src/fleet/targets.rs` (`authorized_backends!`, `pool_blocked_hosts`, `choose_platform`) and `crates/gridops-core/src/autoscaling.rs` (`pool_platforms!`, `pool_choice_tier!`, `QueuedJobCandidate`, `assign_queued_jobs`).
- `crates/gridops-core/src/fleet/registry/inventory.rs` (`reconciled`, `work_authority`, the heartbeat transition), `crates/gridops-core/src/fleet/registry/commands.rs` (`poll_commands`, `NEXT_DELIVERY`, `apply_to_placement`, `release`) and `crates/gridops-core/src/fleet/placement.rs` (`issue_command`, `host_has_authority`).
- `crates/gridops-host-agent/src/supervisor.rs` (poll gating on `work_authority_expires_at` only), `crates/gridops-host-agent/src/docker.rs:1308` (`cleaned` for a missing container) and `crates/gridops-reconciler/src/fleet.rs` (`tick`, `follow`, `finish`, `register_and_start`).

---

# Round 1 review (preserved; the brief cites its findings 3 to 10 by number)

## Handoff-A: Phase 3 - Break the uncertain-placement authority deadlock  (up-front plan review)

**Date:** 2026-12-11
**Branch:** fix/316-authority-deadlock (code base eede8ba; #310 / PR #314 is merged in it)
**Brief reviewed:** docs/handoffs/0316-authority-deadlock/brief.md   **Reuse map:** none (no `survey.md`). The brief's "Notes for the implementor" serve as the map   **Wireframe:** N/A (no new screen; the fleet-health change extends an existing concern)
**Round-1 verdict (superseded by round 2 above):** BLOCK

### Summary

BLOCK. Design item 1 has two halves, and neither can be built as the brief writes it.

- **"Resolve from inventory" has nothing to resolve from.** The inventory protocol carries no per-placement runtime object. Every placement is "missing" from every inventory, so a literal build would write false absence proofs and release capacity under containers that may still be running.
- **"Allow resolving commands without full authority" names one gate of four.** The brief names only `placement::issue_command`. The same authority also gates the API's `poll_commands`, the agent's poll loop and the agent's envelope validation. A fix to `issue_command` alone issues a cleanup that is never delivered, and the deadlock stays in production. A core test that fakes the agent's result would still pass.

The brief has to choose how resolution and the narrowed authority are represented before T writes RED tests. Each choice decides which layers change: core only, or the wire protocol and the host agent too. It also decides whether design item 6 ("clears after deploy, with no manual step") can hold without upgrading the agent on the lossy host.

Design items 2, 3 and 5 extend the right existing objects. The warn findings below are rulings on how they do it. They stop a fourth eligibility definition, a parallel health concern and an import cycle.

#### BLOCK findings

- [correctness] Design 1, "Resolve from inventory" (and AC1, AC3, AC6, and item 4's remedy): the host's inventory has no placement resource to look for. `InventoryReport` (`crates/gridops-core/src/fleet/protocol/inventory.rs:247`) is domains, backends, interactive sessions and samples. The agent sends one root domain, its backends' capabilities, no interactive sessions and one root sample (`crates/gridops-host-agent/src/supervisor.rs:320-331`). The handshake carries no list of owned resources either. So "the current-session inventory lacks the placement's resource" is true of every placement on every host. Built as written, the change would set `local_absence_proven_at` and release allocations for placements whose runner may still be running. `release()` documents that column as "nothing of this placement can exist on the host" (`registry/commands.rs:495-524`). The brief must either name the protocol and agent extension that adds per-placement evidence, or drop this half and rely on the agent's existing cleanup proof (see Notes for O, 1).
- [completeness] Design 1, "Allow resolving commands without full authority", whose notes name only `placement.rs:415`: the same authority gates delivery in three more places, and the brief names none of them.
  - `RegistryService::poll_commands` returns nothing unless `agent_session_id=? AND authority_expires_at>?` (`registry/commands.rs:119-132`).
  - The agent's `Supervisor::commands` does not poll at all while `work_authority_expires_at` is absent (`gridops-host-agent/src/supervisor.rs:432-454`).
  - `AgentCommandEnvelope::validate_against` refuses any command when `now >= session.authority_expires_at` (`protocol/agent.rs:459`).
  - A cleanup that only `issue_command` lets through stays `pending`, and `cancel_undeliverable` cancels it at its deadline.
  - The brief must choose how the narrowed authority is represented and name every layer it touches (see Notes for O, 2). Either choice also changes what `authority_expires_at` means to the scaler's and admission's eligibility checks, which design item 2 reads.

### Findings

| # | Severity | Plan element | Drift dimension | Finding | Suggested fix |
|---|---|---|---|---|---|
| 1 | block | Design 1 "Resolve from inventory"; AC1, AC3, AC6; item 4's remedy | layering / contract | No per-placement runtime object exists in the inventory protocol or the handshake (see BLOCK findings). Built as written, the change gives false absence proofs and releases capacity under live containers. The only absence proof in the codebase today comes from the agent: `SuccessEvidence::Cleaned { local_absence: LocalAbsenceClaim }` from a cleanup, applied by `apply_to_placement` (`commands.rs:361-367`). | Amend the brief: Notes for O, option 1a or 1b. |
| 2 | block | Design 1 "Allow resolving commands without full authority"; AC2 | layering / cross-cutting (authority) | `authority_expires_at` gates issue (`placement.rs:428`), delivery (`commands.rs:119-132`), the agent's poll (`supervisor.rs:432-454`) and the agent's validation (`agent.rs:459`). The brief names only the first. `HeartbeatResponse` is `deny_unknown_fields` (`inventory.rs:552`) and the agent parses it with that type (`client.rs:12,120`). Adding a field the server sends breaks the heartbeat of every older agent that receives it. | Amend the brief: Notes for O, option 2A or 2B. AC2's test must cover delivery through `poll_commands`, not only the insert. |
| 3 | warn (ruling) | Design 2 eligibility: "the same eligibility admission uses, e.g. `blockedHosts` covering every host of the pool" | pattern consistency / dependency direction | The codebase has four eligibility definitions and none dominates. Admission's `candidates` (`admission.rs:586`) plus `host_selector_matches` (`:850`) is in Rust and works per intent. The scaler's `authorized_backends!` (`targets.rs:1269`) and `pool_blocked_hosts` (`targets.rs:1234`) both **ignore profile host/tag selectors**. `profile_selector_predicate` (`registry/queries.rs:1066`) is a SQL twin of the selector rule. Under a pin-blind rule, a pool pinned to one machine (linux-host-i is most likely pinned this way) looks eligible whenever another machine has the target grant, and the fall-through never fires in the incident's case. The pool's built-in-host path (the first branch of `pool_platforms!`) has no fleet authority and must count as eligible. `fleet::targets` already imports `crate::autoscaling` (`targets.rs:12,1587`), and `autoscaling.rs` imports nothing from `fleet`. A call from autoscaling into fleet would make a module cycle. | Ruling: one SQL fragment owned by `fleet::targets`, built from `authorized_backends!` plus the selector rule (one definition, shared with `profile_selector_predicate` rather than copied). Export it with `#[macro_export]` as `pool_choice_tier!` and `fleet_machine_now!` are. `autoscaling.rs` splices it into the candidate SQL as an `eligible` column. Do not copy admission's `candidates` SQL into autoscaling, and do not call fleet functions from it. |
| 4 | warn (ruling) | Design 2 "In `assign_queued_jobs` (GitHub) and its GitLab twin" | naming / abstraction | There is one `assign_queued_jobs` (`autoscaling.rs:895`) for both platforms, keyed by `QueuedJobKey`. The twins are `github_job_candidates` (`:707`) and `gitlab_job_candidates` (`:785`), which share `pool_room!()`. Both the scaler (`queued_job_owners`, `:362`) and the display (`waiting_owners`, `:565`) read this rule, and the doc comment at `:333-337` requires that they agree. | Add eligibility once, to `QueuedJobCandidate` (both candidate queries select it). Have `assign_queued_jobs` treat an ineligible pool as having no room, so both views change together. Keep the `pool_choice_tier!` order untouched. Do not add a second, GitLab-only assignment function. |
| 5 | warn | Design 3 "count it, following the reconciler's conventions"; AC5 "increments the counter (asserted)" | cross-cutting | Neither the reconciler nor core has a counter or metrics facility (no `metrics::`/`counter!`/prometheus). Counting in this codebase is DB state, e.g. `runner_pools.provision_failure_count` (`reconciler/main.rs:3970-3974`), or event rows written by `audit_and_event`. | The brief names the sink: a DB-persisted count that fleet health can read. Do not add a metrics crate or process-global registry. |
| 6 | warn (ruling) | Design 3 "Surface a host that stays not-ready ... in fleet health, with the placement IDs" | duplication | A live `uncertain:<host>` concern already exists (`gridops-api/src/fleet/health_live.rs:297-324`). So does a per-host list of uncertain placements (`RegistryService::unconfirmed_placements`, `registry/unconfirmed.rs:72`), plus `pool_blocked_hosts` for the pool queue's `blockedHosts`. | Extend the `uncertain:<host>` concern (detail: the placement IDs and the withheld authority) from the existing reads. Do not add a parallel concern key or a new read of the same rows. |
| 7 | warn (ruling) | Design 3 "When `issue_command` returns `None`, log ... the reason" | contract shape | `Ok(None)` currently means both "refused" and "idempotency key already used" (`placement.rs:412-414,478,498`). The cleanup key is per minute (`fleet.rs:665,726`), so a duplicate comes up on most passes and is benign. | Change the return type in place (e.g. an enum: issued, duplicate, refused with a reason). Log and count only refusals. Update all four callers (`fleet.rs:582,659,672,720`); `start_with_material` uses `.is_some()`. |
| 8 | warn (ruling) | Design 1 settlement ("settle the placement (cleaned) and release its allocation") | reuse | Settlement already exists in the registry layer: `commands::release` / `erase_bootstrap` / `keep_uncertain_while_unsettled`, used by `settle_unreceived` (`commands.rs:568`) and `repair_unconfirmed` (`unconfirmed.rs:138`). `placement::abandon_unstarted` already repeats the release SQL a second time. | Any automatic settlement runs in the registry transaction (inventory or heartbeat) and calls those helpers. Do not add a third copy of the release SQL. |
| 9 | warn | Design 5 sweep (baseline for F's list) | completeness | `issue_command` callers: start (`fleet.rs:582`), cleanup in `follow` (`:659`), inspect in `follow` (`:672`), cleanup in `finish` (`:720`). `host_has_authority`: `register_and_start` (`:420`). No `stop` is issued anywhere. Prepare is built by admission (`build_prepare_envelope`, `admission.rs:1228`), not by `issue_command`. `expire_registering` (`fleet.rs:359`) already abandons a `registering` placement on a host without authority. Authority-gated eligibility checks: admission `candidates` (`admission.rs:659`) and `diagnose` (`admission.rs:323-331`); `authorized_backends!` (via `machine_ready`, `machine_available`, `Room::load`); `poll_commands`. The webhook's `scale_for_queued_job` (`gridops-api/src/webhooks.rs:855`) is a third tier-ordered pool picker that returns at the first compatible pool. | Use this as the sweep's starting list. Per #310's A ruling 2, the webhook gets no ownership rule of its own: record its verdict (the reconciler's owned-job scale-up covers the fall-through) or route it through the ownership rule. |
| 10 | warn | Design 4 stale epoch | evidence | `recover_host` / re-enroll bump `fleet_hosts.epoch` (`registry/mod.rs:589`) without settling the host's placements. `reconciled()` counts `uncertain` placements of any epoch (`inventory.rs:1088-1089`), while `issue_command` and `host_has_authority` require `p.host_epoch=h.epoch`. So the stale-epoch stranding is plausibly real. | F confirms it with a test. Its remedy follows whichever option resolves finding 1. A placement of an old epoch can never receive a command in either option, so its resolution cannot rely on one. |

### Notes for O

The brief needs these amendments before A re-reviews. Under the Workflow script, they go in the brief for a **fresh** run, not `resumeFromRunId`.

**1. Finding 1 (resolve from inventory): pick one.**

- **1a. Keep inventory resolution.** Add to the Design and the Notes:
  - A new collection on `InventoryReport` / `RawInventoryReport`: the placements or local resources the agent owns. Both types are `deny_unknown_fields`, so the server ships first.
  - The collection is included in `canonical_inventory_bytes`.
  - The host agent fills it from its journal's environments and `local_identity` (`gridops-host-agent/src/journal.rs`) for docker, native and tart.
  - An inventory **without** the collection (from an older agent) is "no evidence" (AC3: wait). It never counts as absence.
  - Design item 6 then needs the lossy-host agent upgraded, or the brief states that item 6 relies on 1b alone.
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

  This is an agent change, so design item 6 needs the agent upgraded on the lossy host.
- **2B. One grant.** Authority returns for a current session with a complete inventory even while placements are uncertain, and "no new work until ready" becomes an explicit predicate in:
  - admission's `candidates` and `diagnose`;
  - `authorized_backends!`;
  - `host_has_authority` / the start issue.

  This is server-only: the protocol, poll and agent do not change, and item 6 holds after a server deploy. The sweep must then cover every reader of `authority_expires_at` as "may take new work". Under 2B, finding 3's eligibility fragment must include the new predicate.

Either way, AC2's test must prove the cleanup is **delivered** (through `poll_commands`), not only inserted.

**3. Fold warns 3 to 8 into the brief as rulings,** as on #310. If the operator wants a different seam for any of them, say so in the brief.

### Patterns referenced

- `crates/gridops-core/src/fleet/registry/commands.rs`: `poll_commands`, `apply_to_placement`, `release`, `settle_unreceived`, `cancel_undeliverable` (authority, delivery and settlement).
- `crates/gridops-core/src/fleet/registry/inventory.rs`: `submit_inventory` resets the session to `reconciling` (`:208-219`), `heartbeat`, `reconciled`, `work_authority`; and `crates/gridops-core/src/fleet/protocol/inventory.rs` (the report and response contracts, `deny_unknown_fields`).
- `crates/gridops-core/src/fleet/placement.rs` (`issue_command`, `host_has_authority`) and `crates/gridops-reconciler/src/fleet.rs` (`tick`, `follow`, `finish`, `expire_registering`).
- `crates/gridops-core/src/autoscaling.rs` (`pool_room!`, `pool_choice_tier!`, `queued_job_candidates`, `assign_queued_jobs`, `waiting_owners`) and `crates/gridops-core/src/fleet/targets.rs` (`authorized_backends!`, `machine_available`, `pool_blocked_hosts`).
- `crates/gridops-host-agent/src/supervisor.rs` (poll gating), `crates/gridops-core/src/fleet/protocol/agent.rs` (`validate_against`), and `crates/gridops-api/src/fleet/health_live.rs` (the `uncertain:<host>` concern).
