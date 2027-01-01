# Handoff-T-red: Phase 4 - Read-only token right for CI job timing (#505)

**Date:** 2027-01-01
**Branch:** issue-0505-job-timing-token
**Brief / wireframe reviewed:** `docs/handoffs/0505-job-timing-token/brief.md` (with Amendment 1), `handoff-A.md`, issue #505. No wireframe.

## A precondition

Confirmed: A returned PASS on the plan (round 2).

## What F needs to know first

1. **The fake source is ready except for one line.** `FakeFleetHealthSource` now has `timing_rows()`, `timing_calls()` and
   `read_timing_rows()` (own counter, `hold` and `set_failing`). Give the new `FleetHealthSource` method any name; the fake's
   implementation of it is `self.read_timing_rows().await`. Only that line is yours in `fake.rs`.
2. **The tests name no Rust symbol that you will add.** They reach the scope with `ApiTokenScope::parse("timing:read")`, so the
   crates compile today and each test fails on its own assertion. The names of the scope variant, the marker, the module and
   the types are free.
3. **`GET /api/v1/fleet/enrollments/{enrollment_id}` demands `fleet:read`, not the documented `fleet:enroll`.** The handler
   (`enrollment::status`) uses `FleetUser<Read>`; `docs/fleet-api.md`, the OpenAPI document and `TOKEN_SCOPED_ROUTES` say
   `fleet:enroll`. It dates from #16, and no test saw it because the documented-matrix test uses a token with every scope.
   The brief says existing scopes stay as they are, so **do not fix it here**. The walk test carries one named exception
   for that row. It needs an issue of its own.
4. `fleet/mod.rs` is one of the rights files. My only change there is the `#[cfg(test)] mod job_timing_contract_tests;` line.

## Tests authored

Brief test numbers in brackets.

`crates/gridops-core/tests/api_tokens.rs` (integration, the real token store; the stored order is only visible there)

| Test | Pins |
|---|---|
| `timing_read_sorts_last_and_no_other_scope_holds_it` | [9] parses and serializes as `timing:read`; near misses are refused; stored last; a token with the eight earlier scopes keeps their order and does not hold it |

`crates/gridops-api/tests/fleet_http/token_access.rs` (HTTP against the real API binary; a bearer token is only real there)

| Test | Pins |
|---|---|
| `job_timing_route_negative_matrix` | [1, 2, 4] 401 with no credential; 403 naming `timing:read` for a token with every other scope; 403 for a demoted owner; expired, revoked, malformed and cookie-plus-token refused; the token's answer equals the session's |
| `a_timing_token_reads_the_job_timing_route_and_nothing_else` | [5] walks every row of "Who may call what": 200 on the new route only, each other route's documented refusal; POST, PUT, PATCH and DELETE on the new route are 400 `invalid_request` |
| `the_management_route_creates_a_timing_token` | [3, 9] an administrator creates the token, the scope comes back last, and the token reads the route with 200 |

The file's `ALL_SCOPES` became `all_scopes()`, which includes `timing:read` once the server knows it, so the existing
"every scope" tests cover it after F.

`crates/gridops-api/src/fleet/job_timing_contract_tests.rs` (new; in-crate router tests, because the fake source and the clock can only be injected there)

| Test | Pins |
|---|---|
| `the_answer_has_the_counts_and_histograms_per_pool_and_nothing_else` | [3, 7] the whole answer by equality, so an added key at any level fails; summed over categories and machines; `poolId` order; no unmanaged key and no pool without jobs |
| `the_bounds_are_the_windows_whole_hours_up_to_now` | `from`, `to`, `generatedAt` and the 24 h default, at a clock that is not on a whole hour |
| `a_bad_query_is_a_400_naming_the_windows_and_reads_nothing` | [6] unknown window, empty window, unknown parameter |
| `callers_without_access_are_refused_and_read_nothing` | [1] no session 401, member session 403, source not called |
| `an_answer_is_served_for_30_seconds_per_window` | the 30 s cache, one per window; health's two reads are never called |
| `a_failing_source_is_a_503_and_is_not_asked_again_for_30_seconds` | [8] an answer under 30 s old is still served; then 503, never the last answer; not computed again for 30 s; health's cache is not affected |
| `a_computation_over_2_seconds_is_a_503_and_is_not_repeated_for_30_seconds` | [8] the 2 s limit |
| `the_pools_add_up_to_healths_jobs_on_managed_runners` | [7] one seeded database for both routes, rolled and live hours, GitHub and GitLab jobs, every window: pools' jobs equal health's fleet categories less the known unmanaged jobs; both histograms sum to `jobs` |
| `openapi_describes_the_route_and_its_scope` | security, the one parameter, the documented statuses, `requiredScope` ends with `timing:read` |

Web (vitest)

| Test | Pins |
|---|---|
| `tests/fleet-api-tokens.test.ts`: "knows timing:read, last in the server's stored order" | [10] the contract's scope list and order; near misses refused |
| `tests/api-tokens-section.test.ts`: "is offered last and is sent when chosen" | [10] the form itself offers it last and sends it |

Already covered by existing tests, so not repeated: the OpenAPI document, the scope table, the router and the docs table agree
with each other (`openapi.rs`, `access.rs`); health's answer and cache are unchanged (#194, #240 tests, unedited). Not
covered by a test: the prose in `docs/fleet-automation.md` and `CHANGELOG.md`, the first route table in `docs/fleet-api.md`,
and the log line's name (A's note 2). Those are for review.

## RED confirmation

`cargo test -p gridops-core -p gridops-api --locked --no-fail-fast`: 13 new tests fail, each on the missing feature.

```
timing_read_sorts_last_and_no_other_scope_holds_it
  Error: timing:read is not a token scope
job_timing_route_negative_matrix
  Error: timing:read is not a token scope
a_timing_token_reads_the_job_timing_route_and_nothing_else
  Error: timing:read is not a token scope
the_management_route_creates_a_timing_token
  left: 400  right: 201
the_answer_has_the_counts_and_histograms_per_pool_and_nothing_else        left: 404  right: 200
the_bounds_are_the_windows_whole_hours_up_to_now                          left: 404  right: 200
a_bad_query_is_a_400_naming_the_windows_and_reads_nothing                 left: 404  right: 400
callers_without_access_are_refused_and_read_nothing                       left: 404  right: 401
an_answer_is_served_for_30_seconds_per_window                             left: 404  right: 200
a_failing_source_is_a_503_and_is_not_asked_again_for_30_seconds           left: 404  right: 200
a_computation_over_2_seconds_is_a_503_and_is_not_repeated_for_30_seconds  left: 404  right: 503
the_pools_add_up_to_healths_jobs_on_managed_runners                       left: 404  right: 200
openapi_describes_the_route_and_its_scope
  Error: OpenAPI has no get /api/v1/fleet/job-timing
```

Each 404 body is the fleet envelope's `not_found`: the route does not exist.

`npx vitest run tests/fleet-api-tokens.test.ts tests/api-tokens-section.test.ts`: 2 failed, 24 passed.

```
knows timing:read, last in the server's stored order
  expected [ 'fleet:read', ... (6) ] to deeply equal [ 'fleet:read', ... (7) ]   - "timing:read"
is offered last and is sent when chosen
  expected 'api-token-scope-fleet:recover' to be 'api-token-scope-timing:read'
```

**The assertions after the first failure were checked too.** A throwaway implementation in a scratch copy outside the worktree
turned all 15 new tests green, along with the existing health, OpenAPI, access and token tests. That run is how the enrollment
mismatch was found. The throwaway cache was not the generic one the brief asks for, so it says nothing about that design.
None of it is in the worktree.

**Checks on the test code:** `cargo fmt --check` and `cargo clippy --workspace --all-targets` (CI's flags) pass; `eslint` and
`tsc --noEmit` pass. No type error waits for F's code. The checkout has no `node_modules`, so the web checks ran in a scratch
copy with its own `npm ci`.

**A flaky test that is not part of the RED:** `fleet::health::tests::concurrent_misses_on_every_window_share_one_live_reading`
(#240) failed once in 5 full runs of the API unit tests with the new tests, and once in 4 runs with them skipped. Alone it
passed 5 of 5. It waits a fixed 200 ms for three requests to arrive, which a loaded machine can miss. It was not run at the base
commit, and it is not edited here. F changes the code it tests: rerun it alone before reading a failure as a regression.

## Ready for F

Confirmed RED is valid; F may implement against these tests.
