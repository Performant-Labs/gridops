# [#316](https://github.com/Performant-Labs/gridops/issues/316) An uncertain placement deadlocks its host

- Title (Conventional Commit): fix(fleet): break the uncertain-placement authority deadlock, and pass queued jobs on from pools with no eligible host
- Closes (PR body): #316
- Rigor: in-session

The issue body follows, verbatim; it is the spec.

## Problem

One unconfirmed (`uncertain`) placement withdraws its host's work authority, and the withdrawn authority then blocks the command that would resolve it. It is a deadlock. Combined with queue assignment, it stalled all `self-hosted-linux` CI for about 80 minutes on 2026-12-10.

**What happened on Io (2026-12-10, times MST):**
- Placement `5dfb0b3f`'s `cleanup` was issued at 11:12:09 AM. The agent restarted (a planned swap) at 11:12:13, and the command ended `uncertain`. The placement became `uncertain`. Its container is gone (the runner exited at 11:11:43).
- Io's epoch did **not** change: the host and the placement are both at epoch 3. (An earlier reading blamed a stale epoch; that was wrong.)
- From then on, Io placed nothing. linux-io had 0 busy runners, so it claimed every queued job, and `linux` never scaled.
- The operator set linux-io to max 0 at 12:33 PM so jobs could flow to `linux`.

**The loop:**
1. `registry/inventory.rs` `reconciled()` is false while any placement on the host is `uncertain`. So the heartbeat (around `inventory.rs:326`) never moves the session from `reconciling` to `ready`.
2. `work_authority(…, ready=false)` sets `fleet_hosts.authority_expires_at = NULL`.
3. With no authority:
   - `fleet/admission.rs` excludes the host from new placements (`no_eligible_host`);
   - `placement::issue_command` (`placement.rs`, the `h.authority_expires_at>?` condition) returns `Ok(None)` for the reconciler's per-pass `Cleanup` re-issue for the uncertain placement (`gridops-reconciler/src/fleet.rs` `finish`), silently.
4. Nothing else resolves the placement (`local_absence_proven_at` stays NULL), so the host never regains authority.

**The amplifier:** `autoscaling.rs` `assign_queued_jobs` gives each queued job to the first compatible pool with room (`maxCount` minus busy). A pool whose every host is ineligible still looks roomy: 0 busy. So it owns every queued job, never starts a runner, and overlapping pools never scale for them. One unconfirmed placement stalls every job those pools could run.

## Design

1. **An uncertain placement must not withhold the authority needed to resolve it.** Do both:
   - **Resolve from inventory:**
     - The host's current-session inventory lacks the placement's resource: set `local_absence_proven_at`, settle the placement (cleaned) and release its allocation.
     - The inventory lists it: keep it uncertain and issue the cleanup or inspect.
     - No current-session inventory yet: wait; no guessing, no release.
   - **Allow resolving commands without full authority:** `cleanup` and `inspect` for an `uncertain` placement may be issued while the host's session is current but not `ready` (authority withheld only because of uncertain placements). Bound this exactly: the same session, host enrollment and integrity still required, and only these command kinds for uncertain placements. No new work is placed until the host is `ready`.
   Once no placement is uncertain, `reconciled()` is true and authority returns on the next heartbeat.
2. **Queue assignment skips pools with no eligible host.** In `assign_queued_jobs` (GitHub) and its GitLab twin, a pool is not "with room" when none of its hosts can take a new placement (the same eligibility admission uses, e.g. `blockedHosts` covering every host of the pool). Its jobs fall through to the next compatible pool in the #310 order. A pool regains its place once a host is eligible.
3. **Visible, not silent.** When `issue_command` returns `None`, log a warning naming the placement, the command kind and the reason (no authority, epoch mismatch, no session), and count it, following the reconciler's conventions. Surface a host that stays not-`ready` because of uncertain placements in fleet health, with the placement IDs.
4. **Stale epoch: keep only if real.** Determine whether an epoch change can strand a placement the same way: the `p.host_epoch=h.epoch` condition, after a real epoch bump. If it can, apply item 1's inventory resolution to it, with a test. If it can't (for example, the inventory path already settles old-epoch placements), record why and add nothing.
5. **Sweep the class.** List every `issue_command` caller (prepare, start, stop, inspect, cleanup, any other) and every eligibility check that a withheld authority makes refuse. For each, decide whether it can strand a placement or a queued job. Each one that can is fixed and tested; each one that can't gets its reason in the PR.
6. Placements stranded before the fix (`5dfb0b3f` on Io) clear on the first passes after deploy, with no manual step.

## Acceptance criteria

Each test must fail without the change.
1. **Deadlock broken, absent:** a host with one `uncertain` placement, whose current-session inventory lacks it. Within one heartbeat and reconciler pass, the placement is settled (`local_absence_proven_at` set, out of the finish queue, allocation released) and the host returns to `ready` with authority.
2. **Deadlock broken, present:** the same with the resource still in the inventory. A `cleanup` is issued while the host is not `ready`, and its success settles the placement and restores authority. No other command kind is issued, and nothing new is placed meanwhile.
3. **No inventory yet:** nothing is released or settled.
4. **Queue fall-through:** two compatible pools, the first (older, or Choose first) with every host ineligible. A queued job is owned by the second pool, which scales up. Once a host of the first pool is eligible again, new jobs go to it. Cover both GitHub and GitLab.
5. **Visible:** a refused `issue_command` logs the warning and increments the counter (asserted). Fleet health shows the host blocked by named uncertain placements.
6. **Stale epoch:** a test if item 4 of the design finds it real, or the recorded reason if not.
7. **Sweep:** the PR lists every caller and check with its verdict; each stranding one has a test.
8. **Docs:** the fleet docs explain uncertain placements, how they are resolved, and that a pool with no eligible host passes its jobs on.
9. **Checks:** `cargo fmt`, `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl`, the workspace tests, `npm run lint` and `npm test` pass.

## Out of scope

- A manual placement force-clean API.
- Changing when the agent bumps its epoch.

## Notes for the implementor

- `issue_command`: `crates/gridops-core/src/fleet/placement.rs:415` (authority condition `h.authority_expires_at>?`). `reconciled()` and `work_authority()`: `crates/gridops-core/src/fleet/registry/inventory.rs` around lines 1083 and 1112; heartbeat around 326. Admission eligibility: `crates/gridops-core/src/fleet/admission.rs` around 592. Queue assignment: `crates/gridops-core/src/autoscaling.rs` `assign_queued_jobs` (after #310 it orders by the choose tier). Reconciler finish path: `crates/gridops-reconciler/src/fleet.rs` (`finish`, around line 691). Capacity states: `crates/gridops-core/src/fleet/registry/queries.rs` (`UNRELEASED_ALLOCATION_STATES`). Existing absence mechanism: `workload_placements.local_absence_proven_at`, `fleet/registry/unconfirmed.rs`.
- #310 (choose-first/last pools, gridops#314) touches `autoscaling.rs` ownership ordering; start from master after it merges, and keep its tier order intact in the fall-through.
- The workspace lints forbid unwrap/expect/panic and unsafe; clippy pedantic is on. CI runs clippy 1.98.1 with `-A clippy::unused_async_trait_impl`.
