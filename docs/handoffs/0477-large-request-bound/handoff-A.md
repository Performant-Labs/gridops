# Handoff-A: Phase 3 - a job that needs the room of several runners is placed within a bound (#477)  (up-front plan review, round 2)

**Date:** 2027-01-01
**Branch:** issue-0477-large-request-bound
**Brief reviewed:** docs/handoffs/0477-large-request-bound/brief.md (as amended after round 1)   **Reuse map:** none as a file; the brief's "The change, by file" section was used   **Wireframe:** N/A
**Verdict:** PASS

## Summary

The amended rule resolves B-1 to B-8 and takes in W-1 to W-12. The place is right: the rule extends `run_slice` and `evaluate` beside #461, in a child module of `admission`, with one small table. Nothing runs parallel to an existing path.
No finding blocks. Seven warnings remain. W-13 matters most: rule 6 does not say in words that only a machine which could take the request may be held. The rest of the brief shows that this is meant, so the next stages must build and test it that way.

## Findings

### Resolved findings

- **[R-1]** **[B-1]** "The hold is lost every 10 minutes." — rules 2, 3 and 6 store `held_host_id` in the wait row and keep the machine shut for `HOLD_GRACE_MILLIS` (5 minutes after `seen_at`) without an intent; test 13. An expired request neither counts as a provisioning failure nor pauses the pool (checked in the reconciler), so 5 minutes is plausible for the pool to ask again.
- **[R-2]** **[B-2]** "A machine that fits but is still preparing a runner gives the reason `machines_busy_preparing`, which is not a refusal for room, so nothing is held and the gathered room is given away." — rules 5 and 6: such a machine has shortfall 0 and is held, and only a real admission ends the wait; test 14.
- **[R-3]** **[B-3]** "The start of the wait cannot be read from the stored reason in a write pass." — rule 2 uses the `domains_fit` refusal of a compatible candidate as the signal, and a probe that finds no row asks for a write once; tests 6, 10 and 15.
- **[R-4]** **[B-4]** "The oldest due platform blocks all others for ever if no machine can hold its request (budget lowered, machine offline, pool full), because it is asked again every 10 minutes and its row never goes quiet." — rule 4: the first due platform that yields a machine gets the hold, the others are passed over; test 4. For the full pool see W-13.
- **[R-5]** **[B-5]** "Eligibility by total capacity counts room held by persistent runners, which never comes back." — rule 6 takes the allocations of persistent placements off the total; `mode` is in the placement's snapshot (checked in `insert_admission`); test 7.
- **[R-6]** **[B-6]** "Trying the platform's oldest queued intent ignores the order inside a pool (#432, #437) and can pick an outdated request, or one whose target no machine allows, while the next is placeable." — rule 5 goes through the intents in `turn` order, one per distinct `Asks`, and a `Noop` goes on to the next; test 16.
- **[R-7]** **[B-7]** "The exemptions contradict the rule and the code." — rules 1 and 7: an interactive profile is an ordinary platform, only `kind='fix_sandbox'` is exempt, and the bound names its cost; test 11.
- **[R-8]** **[B-8]** "The clock seam conflicts with the 30-minute gap." — rule 2 uses the slice's `now` for every read and write of the table and removes quiet rows before the refresh; the test clock moves in steps shorter than the gap.

### BLOCK findings

None.

### WARN findings

| # | Severity | Plan element | Drift dimension | Finding | Suggested fix |
|---|---|---|---|---|---|
| W-13 | warn | rule 6, "eligible" | completeness | "Eligible" is defined by capacity alone. Read literally, a machine that `candidate_compatible` refuses (for example `capability_unverified`) but that has free room has the smallest shortfall of all, and would be held for ever for a request it cannot take. The same goes for a pool at its maximum (`pool_has_capacity`). The brief means otherwise: "refused *only* because it is busy preparing", a paused pool yields no machine, and "nothing is held for a request that can never fit". | A machine can be held only if the deciding intent passed `candidate_compatible` and `pool_has_capacity` on it, and was then refused by `domains_fit` or `busy_preparing`. Collect the shortfall at those two points of the loop in `evaluate`. An intent refused before the loop (authorization, pool paused) yields no machine. Extend tests 4 and 15: a platform whose pool is full holds nothing; a machine with room that is `capability_unverified` is not the held one. |
| W-14 | warn | rule 5, "the first intent that yields a machine decides" | correctness detail | If a platform's requests are for targets that different machines allow, the deciding intent changes each time one expires and is asked again with a newer `created_at`. The hold then moves to a machine with *less* free room, and the gathered room is given away. Needs machine sets that do not overlap, so it is rare. (Round 1 suggested this wording.) | Keep the stored `held_host_id` while any queued intent of the platform still yields that machine, unless the deciding intent has one with a smaller shortfall. Or take the smallest shortfall over all distinct `Asks`. Test 16 holds with both. |
| W-15 | warn | rule 2, row start and removal | correctness detail | Both say "any intent of the platform". A fix sandbox uses a pool profile too: its refusal would start a row, and its admission would remove the row of a large platform that got nothing, so the hour begins again. | Only `ci_runner` intents start, refresh, end and decide a wait. |
| W-16 | warn | rule 2, "skipped, not waited for" | cross-cutting | The pool's connections have a `busy_timeout` of 5 s (`crates/gridops-core/src/db.rs:53`), so a plain `BEGIN IMMEDIATE` waits. The removal of quiet rows and the change of `held_host_id` at the start of a slice are writes too. | Do all upkeep in one short write transaction, only when something changes, on a connection whose timeout is 0 for that time and is put back on every path, errors included. If it is skipped, the slice goes on with what it computed: a quiet row counts as absent, the chosen machine is held in memory. |
| W-17 | warn | rule 5, after an admission | completeness | "Its row is removed and nothing is held" leaves open what happens to a younger due platform in the same slice. | Nothing is held *for that platform*; the walk goes on with the next due one. Test 4 can assert it. |
| W-18 | warn | file list, docs | completeness | `docs/per-run-runners.md` (about line 316 to 320) says that such a job "can wait long on a full machine (#477)". That is no longer true, and the file is not in the list. The comment of `a_job_that_needs_the_room_of_several_costs_a_runner_in_each_pass` (`per_run_runner_tests/one_for_one.rs`, about line 402) says the same. | Point both to the new rule; the test itself stays as it is. |
| W-19 | warn | "Why it cannot leave room empty for long" | accuracy | "Always less than one request" does not hold while the held machine fits and is only busy preparing (rule 6). | Add "or until the prepare that is under way ends" when the sentence goes into the docs. |

## Notes for the next stages

1. W-13 is how rule 6 is to be read. T writes the two extra assertions; F collects the shortfall after the two checks.
2. W-15 and W-17 settle the wording of rules 2 and 5. W-14 is a small addition to the choice of the machine.
3. W-16 applies to F. The lock test `a_slice_over_work_no_machine_can_take_needs_no_write_lock` has no wait row, so test 10 needs a case with a row older than one minute while another writer holds the lock.
4. W-18 and W-19 belong to the docs step.

## Patterns referenced

- `crates/gridops-core/src/fleet/admission.rs`: `QUEUED_SCAN`, `run_slice`, `serve_ahead`, `probe`, `evaluate`, `candidates`, `domains_fit`, `busy_preparing`, `insert_admission`
- `crates/gridops-core/src/fleet/admission_shared_tests.rs` and `admission_lock_tests.rs`
- `crates/gridops-reconciler/src/fleet.rs` (`admit_waiting`, `tick`, `refill`, `expire_queued`), `given_up.rs`, and the provisioning failure policy in `main.rs`
- `crates/gridops-core/src/fleet/warm_runner.rs`, `empty_places.rs`, `service.rs`, `db.rs`
- `migrations/0022_fleet_foundation.sql`, `docs/fleet-api.md`, `docs/per-run-runners.md`
