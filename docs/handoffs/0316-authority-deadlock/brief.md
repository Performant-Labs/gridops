# [#316](https://github.com/Performant-Labs/gridops/issues/316) An uncertain placement deadlocks its host

- Title (Conventional Commit): fix(fleet): break the uncertain-placement authority deadlock, and pass queued jobs on from pools with no eligible host
- Closes (PR body): #316
- Rigor: in-session

The issue body follows; it is the spec. Its Design and Acceptance criteria were rewritten after the first run's plan review (handoff-A, BLOCK), with the operator's choices (1b + 2B) and the review's rulings.

## Problem

One unconfirmed (`uncertain`) placement withdraws its host's work authority, and the withdrawn authority then blocks the command that would resolve it. It is a deadlock. Combined with queue assignment, it stalled all `self-hosted-linux` CI for about 80 minutes on 2026-12-10.

**What happened on the lossy host (2026-12-10, times MST):**
- Placement `5dfb0b3f`'s `cleanup` was issued at 11:12:09 AM. The agent restarted (a planned swap) at 11:12:13, and the command ended `uncertain`. The placement became `uncertain`. Its container is gone (the runner exited at 11:11:43).
- The lossy host's epoch did **not** change: the host and the placement are both at epoch 3. (An earlier reading blamed a stale epoch; that was wrong.)
- From then on, the lossy host placed nothing. linux-host-i had 0 busy runners, so it claimed every queued job, and `linux` never scaled.
- The operator set linux-host-i to max 0 at 12:33 PM so jobs could flow to `linux`.

**The loop:**
1. `registry/inventory.rs` `reconciled()` is false while any placement on the host is `uncertain`. So the heartbeat (around `inventory.rs:326`) never moves the session from `reconciling` to `ready`.
2. `work_authority(…, ready=false)` sets `fleet_hosts.authority_expires_at = NULL`.
3. With no authority:
   - `fleet/admission.rs` excludes the host from new placements (`no_eligible_host`);
   - `placement::issue_command` (`placement.rs`, the `h.authority_expires_at>?` condition) returns `Ok(None)` for the reconciler's per-pass `Cleanup` re-issue for the uncertain placement (`gridops-reconciler/src/fleet.rs` `finish`), silently.
4. Nothing else resolves the placement (`local_absence_proven_at` stays NULL), so the host never regains authority.

**The amplifier:** `autoscaling.rs` `assign_queued_jobs` gives each queued job to the first compatible pool with room (`maxCount` minus busy). A pool whose every host is ineligible still looks roomy: 0 busy. So it owns every queued job, never starts a runner, and overlapping pools never scale for them. One unconfirmed placement stalls every job those pools could run.

## Design

1. **Settle an uncertain placement only on proof from the host (1b).**
   - The only proof is the agent's answer to a cleanup command that was actually delivered: `SuccessEvidence::Cleaned { local_absence }`, applied through the existing `apply_to_placement` → `release` path (`registry/commands.rs:361-367`). The docker helper already answers `cleaned` for a container that is gone (`gridops-host-agent/src/docker.rs:1308`).
   - **No release without that proof.** Nothing is inferred from the inventory (it carries no per-placement resources), from elapsed time, or from "no command outstanding". If a cleanup cannot be issued, delivered or answered, the placement stays `uncertain` and visible (design 3) until it can.
   - An uncertain placement with no `RunnerStarted` evidence, which `finish` cannot clean today (`fleet.rs:716-718`): F determines whether a cleanup can address it by the placement's local identity, which the agent's journal keeps (it never deletes environments). If it can, issue that cleanup. If it can't, it stays uncertain and visible, and the PR says why.
2. **One grant; new work gated separately (2B).**
   - Work authority (`authority_expires_at`) returns for a current session with a complete inventory, even while placements on the host are uncertain. So cleanup and inspect are issued, delivered by `poll_commands`, polled by the agent and accepted by its envelope validation with **no protocol, poll or agent change**.
   - "No new work while any placement on the host is uncertain" becomes one explicit predicate, defined once. It is applied wherever authority today means "may take new work":
     - admission's `candidates` and `diagnose` (`admission.rs`);
     - `authorized_backends!` (through `machine_ready`, `machine_available`, `Room::load`);
     - `host_has_authority` and the start issue (`register_and_start`, `fleet.rs:420`; start at `:582`);
     - the eligibility fragment of design 4.
   - **Sweep every reader of `authority_expires_at`** (handoff-A finding 9 is the starting list) and record each one's verdict in the PR: "may resolve" (keeps authority alone) or "may take new work" (adds the predicate).
   - New-work eligibility comes back the moment the last uncertain placement on the host settles, with no extra wait.
3. **Visible, not silent.**
   - `issue_command` returns an enum in place of `Option`: issued, duplicate (idempotency key already used, which is benign) or refused with a reason. All four callers are updated (`fleet.rs:582, 659, 672, 720`); `start_with_material` uses `.is_some()` today.
   - Only refusals are logged (a warning naming the placement, the command kind and the reason) and counted. The count is DB state that fleet health can read, as `runner_pools.provision_failure_count` is. No metrics crate and no process-global registry.
   - Extend the existing `uncertain:<host>` concern (`gridops-api/src/fleet/health_live.rs:297-324`): its detail names the placement IDs and says that new work is withheld. Build it from the existing reads (`RegistryService::unconfirmed_placements`, `pool_blocked_hosts`). Add no parallel concern key and no new read of the same rows.
4. **Queue assignment skips pools with no eligible host.**
   - One eligibility SQL fragment, owned by `fleet::targets`, built from `authorized_backends!` plus the profile selector rule. Share it with `profile_selector_predicate`; don't copy it. It includes design 2's new-work predicate. A pool's built-in-host path (the first branch of `pool_platforms!`) counts as eligible.
   - Export it with `#[macro_export]`, as `pool_choice_tier!` and `fleet_machine_now!` are. `autoscaling.rs` splices it into the candidate SQL as an `eligible` column. Don't copy admission's `candidates` SQL into autoscaling, and don't call `fleet` functions from `autoscaling` (that would be a module cycle).
   - Add eligibility once, to `QueuedJobCandidate`, which both `github_job_candidates` and `gitlab_job_candidates` select. `assign_queued_jobs` treats an ineligible pool as having no room, so `queued_job_owners` and `waiting_owners` change together. Keep the `pool_choice_tier!` order untouched. Add no GitLab-only assignment function.
   - The webhook's `scale_for_queued_job` (`gridops-api/src/webhooks.rs:855`) gets no ownership rule of its own (#310's ruling 2): record its verdict in the PR (the reconciler's owned-job scale-up covers the fall-through), or route it through the ownership rule.
5. **Settlement reuses the registry helpers.** Any settlement runs in the registry transaction and calls `commands::release` / `erase_bootstrap` / `keep_uncertain_while_unsettled`, as `settle_unreceived` and `repair_unconfirmed` do. Add no third copy of the release SQL.
6. **Stale epoch.** `recover_host` and re-enrollment bump `fleet_hosts.epoch` without settling the host's placements (`registry/mod.rs:589`). `reconciled()` counts uncertain placements of any epoch, while `issue_command` requires `p.host_epoch=h.epoch`. F confirms with a test whether such a placement is stranded.
   - If it is, a cleanup for it must be deliverable, with the same rule as design 1: release only on the `Cleaned` proof.
   - If no delivered command can address an old-epoch placement, **stop and report it** in the handoff for O. Don't add a release without proof, and don't leave the host's new work blocked forever without saying so.
7. Placements stranded before the fix (`5dfb0b3f` on the lossy host) clear after a server deploy, with no manual step and no agent upgrade: their cleanup is now issued and delivered, and the agent's `cleaned` answer settles them.

## Acceptance criteria

Each test must fail without the change.
1. **Deadlock broken:** a host with one `uncertain` placement and a current session with a complete inventory gets work authority. A `cleanup` for the placement is issued **and delivered through `poll_commands`**, not only inserted. The agent's `Cleaned { local_absence }` answer settles it (`local_absence_proven_at` set, out of the finish queue, allocation released), and the host is eligible for new work again.
2. **No release without proof:** with the cleanup undelivered, unanswered or failed, and with any wait elapsed, nothing is released or settled. The placement stays `uncertain` and `uncertain:<host>` names it.
3. **New-work gate (2B):** a host that holds authority only because of 2B (uncertain placements, complete inventory) gets no `prepare_environment` and no `start_runner` from any path: admission, autoscaling and the scaler's room, the start issue, and a retry. One test per path.
4. **Eligibility returns:** the moment the last uncertain placement on the host settles, admission and queue assignment treat the host as eligible again, with no extra wait.
5. **Queue fall-through:** two compatible pools, the first (older, or Choose first) with every host ineligible, including a host pinned by a profile selector. A queued job is owned by the second pool, which scales up. Once a host of the first pool is eligible again, new jobs go to it. Cover both GitHub and GitLab, and both `queued_job_owners` and `waiting_owners`.
6. **Visible:** a refused `issue_command` logs the warning and increments the persisted count (both asserted); a duplicate does neither. Fleet health's `uncertain:<host>` names the placements and says that new work is withheld.
7. **Stale epoch:** a test, or the stop-and-report of design 6.
8. **Sweep:** the PR lists every `issue_command` caller and every reader of `authority_expires_at`, each with its verdict. Each stranding one has a test.
9. **Docs:** the fleet docs explain uncertain placements, that they are settled only on the host's cleanup proof, that new work is withheld meanwhile, and that a pool with no eligible host passes its jobs on.
10. **Checks:** `cargo fmt`, `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl`, the workspace tests, `npm run lint` and `npm test` pass.

## Out of scope

- Inventory-based resolution, and any protocol, agent-poll or envelope change (1a and 2A were declined).
- A manual placement force-clean API.
- Changing when the agent bumps its epoch.
- #318's start-command delivery order (`NEXT_DELIVERY`, poll limit). #318 runs in parallel; whichever PR merges second rebases onto the other and re-runs its tests.

## Notes for the implementor

- handoff-A of the first run (`docs/handoffs/0316-authority-deadlock/handoff-A.md`) has the file and line map for every finding. Its findings 3 to 8 are rulings folded into the design above.
- `issue_command`: `crates/gridops-core/src/fleet/placement.rs` (authority condition `h.authority_expires_at>?`). `reconciled()`, `work_authority()` and the heartbeat: `crates/gridops-core/src/fleet/registry/inventory.rs`. Delivery: `registry/commands.rs` `poll_commands`. Reconciler: `crates/gridops-reconciler/src/fleet.rs` (`tick`, `follow`, `finish`, `expire_registering`).
- The workspace lints forbid unwrap, expect, panic and unsafe; clippy pedantic is on. CI runs clippy 1.98.1 with `-A clippy::unused_async_trait_impl`.
