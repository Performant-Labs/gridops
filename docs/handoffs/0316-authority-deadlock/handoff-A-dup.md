# Handoff-A-dup: Phase 7 - Break the uncertain-placement authority deadlock  (anti-duplication gate)

**Date:** 2026-12-11
**Branch:** fix/316-authority-deadlock
**Diff base:** f260d68 (t-red; production changes are F's, 69e96d7)   **Diff head:** ee240ca
**Reuse map:** none (no `survey.md`); the brief's Design and handoff-A rulings 11 to 17 serve as the map
**Verdict:** PASS

## Summary

PASS. F extended the objects the brief and handoff-A named and built no parallel path. Rulings 11, 12, 13 and 14 each hold in the diff. The new objects (four exported SQL macros, `IssuedCommand`/`IssueRefusal`, migration 0055, `github_platform_runs_job!`) are each called for by a ruling or by design 3, or are an extraction of existing SQL.

- **Ruling 11:** the `unconfirmed_placements` SELECT moved into `unconfirmed::host_unconfirmed(conn, host_id)`, which takes no principal. `unconfirmed_placements` calls it after its admin gate. `host_live_reads` calls it per host and carries the ids on `HostLiveRead.uncertain_placements`. The SQL exists once, and the `uncertain:<host>` concern in `health_live.rs` is extended in place (no new concern key, no new read).
- **Ruling 12:** eligibility is per (job, pool, platform).
  - `fleet_authorized_backends!($profile)` keeps the old body and correlates on a profile literal. The local `authorized_backends!()` is `fleet_authorized_backends!("?")`, so `machine_ready`, `machine_available` and `Room::load` keep their binds.
  - `pool_platforms!` gets an `eligible` column, 1 on the built-in-host branch.
  - The GitHub candidate's `eligible` means some platform that runs the job is eligible. The label rule is extracted into `github_platform_runs_job!` and shared by the JOIN and the `eligible` column, so it isn't copied.
- **Ruling 13:** `fleet_host_takes_new_work!` is defined once in `fleet::targets` (`#[macro_export]`, binds nothing). It is used by `candidates`, `diagnose` (a new `settled` step after `online`), `fleet_authorized_backends!`, `host_has_authority` and `issue_command`. The uncertain clause is gone from `reconciled()`, so it exists once. `pool_blocked_hosts` still reads `state='uncertain'` directly. That is pre-existing and untouched.
- **Ruling 14:** the predicate is also evaluated inside `issue_command`'s `BEGIN IMMEDIATE` transaction, for `StartRunner` and `PrepareEnvironment`. `host_has_authority` keeps it as the cheap pre-check.
- **Selector rule:** `profile_selector_predicate()` in `registry/queries.rs` now returns `fleet_profile_selects_host!("p","b")`, so the SQL selector rule is shared, not copied.
- **Queue assignment:** eligibility is added once, to `QueuedJobCandidate`, which both `github_job_candidates` and `gitlab_job_candidates` select. `assign_queued_jobs` treats an ineligible pool as having no room, so `queued_job_owners` and `waiting_owners` change together. The `pool_choice_tier!` order is untouched. There is no GitLab-only assignment function, and `autoscaling` calls no `fleet` function (it splices the exported macros, as it does `pool_choice_tier!`).
- **Settlement (design 5):** no new release SQL. Settlement stays `apply_to_placement` then `release`, unchanged.
- **Design 3:** `issue_command` returns an enum in place of `Option`. The refusal count is DB state (`fleet_hosts.refused_command_count`, migration 0055), written in the refusing `BEGIN IMMEDIATE` transaction, as ruling 16 suggested. No metrics crate, no process-global registry.

## Findings

| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-core/src/fleet/admission.rs:870-905` | `host_selector_matches` (admission's Rust selector rule) stays a third expression of the profile pin and tag rule next to the SQL macro. The brief asked only to share the macro with `profile_selector_predicate`, and handoff-A finding 3 recorded admission's Rust rule as pre-existing. Not a parallel path built by this change. | Follow-up: have admission's `candidates` splice `fleet_profile_selects_host!` and drop the Rust twin. No action needed now. |
| 2 | warn | `crates/gridops-core/src/fleet/registry/commands.rs:70-74` | `UNDELIVERABLE` now also accepts a command whose sealed envelope epoch is current (design 6). This extends the existing sweep in place rather than adding a path, and F flagged it for review. It is a server-side delivery rule, not a poll-filter or agent change. | Accepted. `UNRECEIVED` stays on the row epoch, as F documents. |
| 3 | warn | `crates/gridops-core/src/autoscaling.rs:~768` | The candidate SQL embeds `pool_platforms!` twice (room-eligibility `EXISTS` plus the compatibility JOIN), with the binds repeated. That is the existing macro reused, not a copy. | None. |

## Notes for F

None required. Two minor items for the PR body: the sweep tables in handoff-F, and the stale-epoch inspect refusal that is now logged each pass (visibility, not new stranding).
