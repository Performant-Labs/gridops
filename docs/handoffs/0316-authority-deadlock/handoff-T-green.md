# Handoff-T-green: Phase 7 - Break the uncertain-placement authority deadlock (#316)

**Date:** 2026-12-11
**Branch:** fix/316-authority-deadlock
**Issue:** #316
**Handoff-F reviewed:** docs/handoffs/0316-authority-deadlock/handoff-F.md
**Handoff-T-red:** docs/handoffs/0316-authority-deadlock/handoff-T-red.md

## GREEN confirmation

All 13 tests authored in Phase 4 pass. The full workspace passes except one timing test that fails only under load.

- `cargo test --workspace --locked --no-fail-fast`: 1532 passed, 1 failed. The failure is `fleet_health::classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly`, the load-sensitive timing check T-red and F both recorded. Run alone it passes (`cargo test -p gridops-core --locked --lib classifying_inside_a_gitlab_write`: 1 passed in 0.27 s). Nothing in its path changed.
- The new tests: `fleet_http uncertain::` 6/6, `admission_tests` #7 and #8, `fleet_finish_tests::uncertain` 2/2, `fleet_queue_eligibility` 3/3. All are inside the workspace run above.

**Spot check that the tests pin behavior.** T mutated `fleet_host_takes_new_work!` so it never excludes an uncertain placement, re-ran the new tests, and reverted it (`git status` shows no production file changed). The gating tests fail, as they should:
- `fleet_queue_eligibility`: 3 of 3 fail (#11, #12, #13).
- core `admission_tests`: both fail (#7, #8).
- reconciler: #10 fails.
- `fleet_http`: #1, #5 and #6 fail.

Tests #2, #3, #4 and #9 pin other behaviors (no release without proof, the refusal log and count). They correctly survive that mutation. T-red showed them failing on the pre-change code.

## Test repairs (the four tests F flagged; test-only, no production change)

1. `crates/gridops-core/tests/fleet_schema.rs` (`the_0048_rebuild_keeps_every_target_and_reference`, `gitlab_upgrade_from_0046_keeps_the_fleet_graph_and_every_reference`): migration 0055 adds `fleet_hosts.refused_command_count INTEGER NOT NULL DEFAULT 0`. I added `("fleet_hosts", &[("refused_command_count", "INTEGER", Some(0))])` to `FLEET_ADDED_COLUMNS` and to the inline added-columns list of the 0046 upgrade test. I also added the column clause to `ADDED_BY_0050` (array size 4 to 5), so the byte-for-byte definition comparison still strips only the known added column and a later migration that loosens `fleet_hosts` still fails the upgrade tests.
2. `crates/gridops-core/tests/gitlab_pool_fleet.rs` (`a_pool_with_github_and_gitlab_jobs_counts_both_and_lists_only_github_jobs`, `a_spare_runner_registered_to_a_github_repository_does_not_cover_a_gitlab_job`): these count one pool's own GitHub and GitLab jobs (#181). `gh-pool` has no machine, so `gl-pool`, linked to the same connection, now correctly takes the GitLab job (#316 design 4, AC5). Both tests now delete `gl-pool`'s link to `conn-project`, with a comment saying why. The fall-through itself is pinned by `fleet_queue_eligibility.rs`. I did not give `gh-pool` a machine: that would also change `choose_platform`'s room and `behind` result, which these tests do not pin.

   Dependence to know: with `gl-pool` out, `gh-pool` keeps both jobs though ineligible, because F's rule keeps the job with the first pool as `over_capacity` when every candidate is full or ineligible.

Both files pass: `fleet_schema` 17/17, `gitlab_pool_fleet` 8/8.

## Tier 1 results

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | exit 0, PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | exit 0, PASS |
| `cargo test --workspace --locked --no-fail-fast` | 1532 passed, 1 timing flake (passes alone), PASS |
| `npm run lint` | exit 0, PASS |
| `npm test` | 74 files, 764 tests passed, PASS |
| F's reported commands re-run | Match F's numbers. The only difference: the two `fleet_schema` and two `gitlab_pool_fleet` failures F listed are now repaired and pass. |

I did not start a server or curl endpoints: the e2e tests in `fleet_http` run the real API binary and a real host agent over HTTP, so they are the API smoke. `npm run typecheck` is not in AC10. F noted it fails only on route-id types because the generated route tree is absent.

## Tier 2 results

- **Coverage per criterion:** every AC has a test (see below). PASS.
- **Test quality:** each new test names one behavior and fails at the assertion it pins (T-red's output and the mutation above). Tiers are the cheapest sufficient: admission SQL and queue ownership at core integration, the refusal log and count at reconciler, delivery through the poll at e2e. No test duplicates another. 13 new tests plus 4 repaired for a change this size is proportionate. PASS.
- **Type safety:** no `any` or `unwrap`/`expect`/`panic` added (clippy with the workspace lints passes). `IssuedCommand` is `#[must_use]`, and the four production callers are updated. PASS.
- **Error handling:** refusal paths are tested (no authority, new work withheld, stale epoch via #6, duplicate). A failed, unanswered and undelivered cleanup each settle nothing (#2, #3, #4). PASS.
- **Data integrity:** the refusal count is written in the refusing IMMEDIATE transaction. The new-work check for a start is inside that transaction, so a placement going uncertain cannot race it. The `host_commands` row keeps the placement's epoch for its composite FK. Release happens only through the existing `apply_to_placement` then `release` path, on `Cleaned`. PASS.
- **API contract:** no protocol, poll or agent change. `HostLiveRead.uncertain_placements` is an additive field, and the `uncertain:<host>` detail text is pinned by #2 and #4. PASS.
- **Security:** `UNDELIVERABLE` reads the sealed epoch from the server's own envelope (`payload_json`), not from the agent. The agent still validates the binding. A stale-epoch command can only be a cleanup. PASS.
- **Migration safety:** `0055` is an additive `ADD COLUMN ... NOT NULL DEFAULT 0`: existing rows get 0 and no data changes. The repo's migrations are forward-only. `fleet_schema` checks the added column and that the rest of the schema is byte-identical. PASS.
- **Playwright:** the project has none for this surface. Not run.
- **Evidence appendix:** the repaired tests rely on no unchanged-code fact beyond what `evidence.md` and the diff already show (the over-capacity fall-through is in the changed `assign_queued_jobs`). No entry added.

## Acceptance criteria status

| AC | Status | Backing test |
|---|---|---|
| 1 Deadlock broken, delivered through `poll_commands`, settled on `Cleaned` | PASS | `uncertain::an_uncertain_placement_is_settled_by_the_agents_cleanup_and_the_machine_works_again` |
| 2 No release without proof (failed, unanswered, undelivered) | PASS | `uncertain::a_failed_cleanup_settles_nothing`, `an_unanswered_cleanup_settles_nothing_until_its_answer_arrives`, `an_undelivered_cleanup_settles_nothing_however_long_it_waits` |
| 3 New-work gate: admission, scaler room, start issue, retry | PASS | `admission_tests::a_machine_with_an_uncertain_placement_takes_no_new_work_until_it_settles`, `no_start_is_issued_to_a_machine_with_an_uncertain_placement`, `fleet_finish_tests::uncertain::a_prepared_runner_is_not_started_while_...`, `uncertain::a_retried_start_is_not_placed_on_...` |
| 4 Eligibility returns at once | PASS | #1, #7, #10, #11 to #13 (each asserts the state after settling) |
| 5 Queue fall-through, GitHub and GitLab, both views | PASS | `fleet_queue_eligibility` 3/3 |
| 6 Refusal logged and counted, duplicate neither; health detail | PASS | `fleet_finish_tests::uncertain::a_refused_cleanup_is_logged_and_counted_and_a_duplicate_is_not`; `uncertain::a_failed_cleanup_settles_nothing` and `an_undelivered_...` (health detail) |
| 7 Stale epoch | PASS | `uncertain::an_uncertain_placement_from_before_a_recovery_is_settled_and_the_machine_works_again` (F found it stranded and fixed it, with no stop-and-report) |
| 8 Sweep lists | PASS (review) | handoff-F "Sweep" tables list every `issue_command` caller and every reader of `authority_expires_at` with a verdict. Stranding ones are covered by #1, #6, #8 and #10. |
| 9 Docs | PASS (review) | `docs/fleet-agent.md` "Uncertain placements" section and `docs/fleet-automation.md` row are present |
| 10 Checks | PASS | see Tier 1 |

## Blocking issues

None.

## Advisory notes

- The Phase 5 tests (#1 to #6) cover the happy and refusal paths of design 6. The `UNRECEIVED` choice to keep the row epoch (a stale-epoch cleanup lost to an earlier session goes uncertain at its deadline and `finish` re-issues it) has no direct test. It is reached only indirectly. This is worth a look from A or S, not a block.
- F's known issues are real and unchanged: an uncertain placement with no `RunnerStarted` evidence stays uncertain until the admin repair (PR body wording is in handoff-F), and a refused per-pass inspect or cleanup raises `refused_command_count` by one each pass.
- The fake fleet-health source and fixtures keep the old `uncertain` detail text (demo data).
- No UI surface changed beyond one waiting-reason string in `fleet-profile-section.tsx` (`uncertain_placements`), covered by `npm test` and lint. A walkthrough by U is optional for that string.
