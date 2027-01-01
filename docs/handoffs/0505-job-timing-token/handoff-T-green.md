# Handoff-T-green: Phase 7 - Read-only token right for CI job timing (#505)

**Date:** 2027-01-01
**Branch:** issue-0505-job-timing-token
**Issue:** #505
**Handoff-F reviewed:** `docs/handoffs/0505-job-timing-token/handoff-F.md`
**Handoff-T-red:** `docs/handoffs/0505-job-timing-token/handoff-T-red.md`

**Verdict: PASS.** No blocking issue. No test was changed in this phase.

## GREEN confirmation

All 15 tests from the RED phase pass: 13 Rust (9 in `job_timing_contract_tests`, 3 in `token_access`, 1 in
`crates/gridops-core/tests/api_tokens.rs`) and 2 web.

`cargo test --workspace --locked --no-fail-fast`, run through `scripts/check-temp-leaks.sh` (no leftover files):

```
gridops-api unit tests      250 passed; 0 failed; 4 ignored
control_plane_contracts      43 passed; 0 failed
fleet_http                  246 passed; 0 failed; 1 ignored
gridops-core unit tests     531 passed; 0 failed; 3 ignored
api_tokens                   11 passed; 0 failed
```

That run exited 101 because of 15 failures in two crates this change does not touch. Neither is a fault of the change:

- `gridops-manager`, 14 tests: `path must be shorter than SUN_LEN`. The pipeline's temporary folder plus the leak check's own
  folder makes the Unix socket path too long. Rerun with the pipeline's temporary folder alone: 118 passed, 0 failed.
- `gridops-reconciler`, 1 test (`a_github_that_does_not_answer_holds_a_pass_for_ten_seconds_at_most`): a wall-clock limit, the
  pass waited 12.4 s on a loaded machine. Rerun alone: passed. The other 656 passed.

The health tests of #194 and #240 are unedited and pass, the timing-sensitive one named in the RED handoff included.

**The tests fail without the behavior.** The Rust ones were seen red before the code existed (`handoff-T-red.md`). The two web
test files, copied onto the base commit `6c1c2f78`: 2 failed, 24 passed. No production file was edited for a spot-check.

## Tier 1 results

Web commands ran in a copy of `HEAD` outside the worktree with its own `npm ci` (the worktree has no `node_modules`).

| Command | Expected | Actual | Result |
|---|---|---|---|
| `cargo fmt --all -- --check` | clean | exit 0 | PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | clean | exit 0 | PASS |
| `cargo test --workspace --locked` | pass | see above; all pass after the two reruns | PASS |
| `npm run build` (with `tsc --noEmit`) | pass | exit 0 | PASS |
| `npm run lint` | no warnings | exit 0 | PASS |
| `npm test` | pass | 79 files, 796 tests passed | PASS |
| `npm run validate:openapi` | valid | exit 0, valid, 74 warnings (not compared with the base) | PASS |
| `npm run test:a11y` | pass | first run 242 passed, 1 failed; second full run 243 passed | PASS (see advisory 1) |
| `sh scripts/test-install.sh` | pass | all passed | PASS |
| `sh scripts/test-build-info.sh` | pass | all passed | PASS |
| `node --test scripts/fleet-health-guard.test.mjs` (in the worktree; it needs git) | pass | 13 passed | PASS |

API smoke: the `token_access` tests call the route on the real API binary (200, 400, 401, 403).

The results match F's. F's two flaky web tests did not fail here.

## Tier 2 results

| Check | What was verified | Method | Result |
|---|---|---|---|
| Coverage | each brief test 1 to 10 has a passing test | mapping below | PASS |
| Test quality | each new test names a behavior and asserts answers, not internals; no duplicate worth removing | read | PASS |
| Type safety | no type error, no `any` or new cast in changed web files | `tsc`, clippy, diff read | PASS |
| Error handling | bad query 400, source failure and 2 s limit 503, no stale answer | contract tests | PASS |
| Data integrity | read only; unmanaged rows and pools without jobs left out; totals equal health's less unmanaged | contract tests | PASS |
| API contract | whole answer by equality; OpenAPI schema, example and docs agree with the types | tests, diff read | PASS |
| Security | `FleetUser<Timing>` and `require_admin`; the token reads no other route; the answer holds pool ids only | walk test, diff read | PASS |
| Health unchanged | same TTL, stale rule, timeout and failure sequence in the generic cache; `computed_at` is the same value as before | diff read, unedited health tests | PASS |
| Migration | none | diff | PASS |
| Docs | one row in each of the two tables of `docs/fleet-api.md`, section, `fleet-automation.md`, OpenAPI, `CHANGELOG.md` | diff read | PASS |
| Neutral words | no host, account, domain or literal token in the diff read | diff read | PASS |

## Acceptance criteria status

| #505 criterion | Result | Backing test |
|---|---|---|
| 401 / 403 without the right / 403 for a demoted owner | PASS | `job_timing_route_negative_matrix`, `callers_without_access_are_refused_and_read_nothing` |
| 200 with exactly the fields | PASS | `the_answer_has_the_counts_and_histograms_per_pool_and_nothing_else` |
| `jobs` equals both sums, and agrees with health | PASS | `the_pools_add_up_to_healths_jobs_on_managed_runners` |
| reads this route and nothing else; writes refused | PASS | `a_timing_token_reads_the_job_timing_route_and_nothing_else` |
| existing tokens gain nothing; health's answer unchanged | PASS | `job_timing_route_negative_matrix`, `timing_read_sorts_last_and_no_other_scope_holds_it`, unedited health tests |
| bad window or parameter is 400 naming the values | PASS | `a_bad_query_is_a_400_naming_the_windows_and_reads_nothing` |
| 503 on failure or over 2 s; cached 30 s | PASS | `a_failing_source_...`, `a_computation_over_2_seconds_...`, `an_answer_is_served_for_30_seconds_per_window` |
| token form lists it last; scope parses; unknown refused | PASS | both web tests, `the_management_route_creates_a_timing_token`, the core scope test |
| documented | PASS | diff read; `openapi_describes_the_route_and_its_scope` |
| no private names or real tokens | PASS | diff read; the pull request body is not written yet |

## Blocking issues

None.

## Advisory notes

1. The first `test:a11y` run failed once on `/settings/ai` at 360 px light (targets too close together), a screen this change does
   not touch. The same test passed 12 of 12 repeats on `HEAD` and 4 of 4 on the base, and the second full run passed. The token
   page (`/settings/api-tokens`) passed in every variant.
2. `GET /api/v1/fleet/enrollments/{enrollment_id}` demands `fleet:read` while the route table says `fleet:enroll`. It is older
   than #505 and needs its own issue.
3. The 14 `gridops-manager` socket tests fail under any long temporary folder path. This is worth an issue for the project.
4. The new route also reads the machine rows it drops (F's note). The cost was not measured; the 2 s limit and the 30 s cache
   bound it.
5. `evidence.md` gained five entries for facts in unchanged code that the tests rely on.

## Handoff

UI surface: one new checkbox in the token form. T-green is complete, no blocking issues. Ready for U.
