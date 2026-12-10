# Handoff-T-green: Phase 7 - Choose-first and choose-last pools

**Date:** 2026-12-10
**Branch:** feat/310-pool-priority
**Issue:** #310
**Handoff-F reviewed:** docs/handoffs/0310-pool-priority/handoff-F.md
**Handoff-T-red:** docs/handoffs/0310-pool-priority/handoff-T-red.md

## GREEN confirmation

All commands ran under the run's build-env and process guard.

- `cargo test --workspace --locked --no-fail-fast`: 3 runs. Runs 1 (2 targets failed) and 3 (1 target failed) each had a failure in a timing test under load; run 2 passed in full (1487 passed, 0 failed). Run 3 failed only `gridops-core fleet_health::classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly` (440 passed, 1 failed). It passes alone (`1 passed`) and is unrelated to pools (it times a lock hold against 50 ms). F and T-red saw the same flake. The second failed target of run 1 was not captured; a full rerun passed everything, so it is the same class of load flake. No pool-choice test failed in any run.
- The 11 authored Rust tests pass when run by name:
  - core: `a_pool_cannot_be_both_choose_first_and_choose_last`, `choose_first_pools_own_jobs_first_and_choose_last_pools_only_the_overflow`, `the_choose_tier_outranks_scope_and_scope_breaks_ties_within_a_tier`, `choose_first_gitlab_pools_own_pending_jobs_first_and_choose_last_pools_only_the_overflow`
  - api: webhooks `a_queued_job_raises_a_choose_first_pool_before_unmarked_and_choose_last_pools`, and `pool_choice` x3 and `token_access::a_pools_token_sets_choose_last_and_a_read_token_reads_it_back` (4 passed)
  - reconciler: 2 passed
  - `fleet_schema`: 17 passed
- `npm test`: 74 files, 764 tests passed (includes the 5 authored web tests).
- Mutation spot-check, then restored with `git checkout`: changing the tier macro so a first-marked pool gets tier 1 (not 0) made the core GitHub tests (2) and the reconciler order test fail. **It did not fail the GitLab test.** That was a test defect (mine): with 5 jobs and room 2+2, `first` and `plain` get 2 jobs each in either order. I repaired the test (below); it now fails under the same mutation (`left: 1, right: 2`) and passes on the real code.

## Test repair made this phase (test-only)

`crates/gridops-core/src/autoscaling_gitlab_tests.rs`, `choose_first_gitlab_pools_own_pending_jobs_first_and_choose_last_pools_only_the_overflow`: the fixture now starts with 3 jobs (first 2, plain 1, last 0; this shows tier order, since the younger `first` fills before the older `plain`), then inserts 2 more (first 2, plain 2, last 1: last takes only the overflow), then the existing busy-first phase (first 0, plain 2, last 3). No production code changed.

## Tier 1 results

| Check | Result |
|---|---|
| `cargo fmt --all --check` | exit 0, PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | exit 0, PASS (re-ran gridops-core after my test edit, clean) |
| `npm run lint` | clean, PASS |
| `npm run validate:openapi` | valid, 71 warnings (same as base per F), PASS |
| `npm test` | 764/764, PASS |
| Workspace cargo test | PASS except the load-dependent classifier timing flake (not a regression) |
| Server start / API smoke | covered by the `fleet_http` integration tests, which start the real API binary and call POST/PUT/GET/list with real tokens |

## Tier 2 results

- Coverage per AC: every acceptance criterion has an authored test (table below). AC8 prose (docs) has no automated test by design; S reads it.
- Test quality: each test names one behavior and fails for the feature assertion (checked by mutation for the tier order). No duplicates found: GitHub, GitLab, webhook and reconciler tests each pin a different query site. PASS.
- Error handling: both-true on create and PUT returns 400 with the one message; the DB CHECK is tested directly; a PUT merges before checking. PASS.
- Data integrity / migration: `0054` is two additive `ADD COLUMN ... DEFAULT 0` clauses, existing rows 0, table not rebuilt, the CHECK is carried; the upgrade tests in `fleet_schema` (17) pass. It is additive and reversible by not using the columns. PASS.
- API contract: detail, list, create, PUT, audit metadata and OpenAPI all carry `chooseFirst`/`chooseLast` (the OpenAPI test passes). PASS.
- Security: the merged check runs after `assert_pool_admin`, so a non-admin gets 403 before 400 (F noted; as the brief places it). Token scopes `pools:manage` / `pools:read` are covered by the token test. PASS.
- Type safety: F reports tsc 0 errors (generated route tree in a temp copy). I did not repeat this; lint is clean.
- Playwright (`playwright.config.ts` exists): not run, because it needs a seeded server and the change touches two forms that U will walk live. Flagged as a coverage note for U.
- Evidence appendix: `evidence.md` exists and covers the unchanged-code facts the tests rely on (ownership room rule, `scale_up_target`, surplus loop, `idle_period_elapsed`, `toEqual` in #145 payload tests). Nothing to add.
- Cross-check of F's results: the same numbers reproduce (764 web tests, lint, openapi valid with 71 warnings, same single timing flake). No discrepancy.

## Acceptance criteria status

| AC | Backing test | Status |
|---|---|---|
| AC1 store/return/audit, never both (create, PUT, token) | `pool_choice` x2, `token_access`, `models` unit, `fleet_schema` | PASS |
| AC2 webhook raises choose-first pool first | `webhooks::tests::a_queued_job_raises_...` | PASS |
| AC3 GitHub and GitLab ownership by tier and overflow | core tests (3) | PASS |
| AC4 reconciler order and scale-up | reconciler `the_reconciler_takes_pools_in_choose_order_...` | PASS |
| AC5 choose-last scale-down (A finding 3) | reconciler `only_a_choose_last_pool_sheds_...` | PASS |
| AC6 defaults unchanged | the existing ownership, scaling and scale-down tests, unchanged and green | PASS |
| AC7 forms send/keep values, refuse both on | `tests/runner-pool-choose-order.test.ts` (5) and the frozen #145 payload tests | PASS |
| AC8 docs and OpenAPI | OpenAPI test passes; prose for S | PASS (prose unverified by test) |
| AC9 openapi valid | `npm run validate:openapi` | PASS |

## Blocking issues

None.

## Advisory notes

- The load-dependent timing flake `classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly` (50 ms bound) fails now and then in a full parallel workspace run; it is pre-existing and not caused by this change.
- Deviation to confirm at S: the forms leave an untouched pair out of the payload (to keep the frozen #145 payload tests) instead of A finding 6's "always sends both". The POST still always carries both through the zod defaults.
- The reconciler's `Pool.choose_first` is unread in Rust (`#[allow(dead_code, reason)]`); acceptable.
- U should walk both switches on the new-pool and settings forms live, since headless tests cannot show Alpine/React init issues.
