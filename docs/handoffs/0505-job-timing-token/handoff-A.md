# Handoff-A: Phase 3 - Read-only token right for CI job timing (#505)  (up-front plan review)

**Date:** 2027-01-01
**Branch:** issue-0505-job-timing-token
**Brief reviewed:** `docs/handoffs/0505-job-timing-token/brief.md`   **Reuse map:** none (no `survey.md`; the brief's "What exists" section stands in)   **Wireframe:** N/A
**Verdict:** BLOCK

## Summary

The rights design is right: a scope declared last, its own `RouteScope` marker, one `TOKEN_SCOPED_ROUTES` row, `require_admin`
in the handler. It follows the existing seams and needs no change. Two points about the route itself are open. The brief asks
for an exact key set and also allows a `stale` mark that is not in it. And it says to "mirror" the health route without saying
whether its private cache and its source are extended or copied. Both are short amendments to the brief.

## Findings

### BLOCK findings

- [correctness] **The answer's contract contradicts itself on `stale`.** Test 3 (and #505's second criterion) wants exactly the
  listed keys at every level; `stale` is not one of them. Test 8 allows "the last good answer marked stale as health does",
  which adds that key. An answer with the key fails test 3; an old answer without it is unmarked. T and F cannot both follow the
  brief as written. Suggested fix: choose 503 only. #505 allows it ("503 ... or ..."), and it is the one choice that meets both criteria.
- [completeness] **Extend or copy is not decided for the cache and the source.** In `crates/gridops-api/src/fleet/health.rs`,
  `WindowEntry`, `WindowCache`, `HealthCache` and the compute sequence in `health()` are private and typed on `FleetHealth`, and
  `FleetHealthSource` returns no job rows. "Mirror" can mean a second copy of the cache (a parallel path that Phase 7 would
  refuse) or a change to `health.rs` (which "no refactor of existing code" and "must stay exactly as it is" seem to forbid). The
  brief must name the choice. It also decides whether test 8 can be written: closing the database makes `require_admin` answer
  503 first, so a source failure needs an injectable source. Suggested fix: extend, as set out in Notes for O, item 2.

### Other findings

| # | Severity | Plan element | Drift dimension | Finding | Suggested fix |
|---|---|---|---|---|---|
| 3 | warn | Test 6, unknown query parameter | error handling | Health does not name the allowed values here. `FleetQuery` (`query_boundary.rs`) answers a bare `invalid_request`; only a bad `window` value reaches `bad_window`. Mirroring health fails test 6. | In the new handler take `Result<FleetQuery<...>, FleetApiError>` (axum supports it) and map the error to `bad_window`. Do not change `FleetQuery` or health's own 400. |
| 4 | warn | Test 5, "403 on every other fleet route" | cross-cutting | Not true of the host-agent routes: in `docs/fleet-api.md` they answer `401 unauthenticated`, and `/fleet/agent/enroll` ignores the header. | Expect by the matrix's outcome: `accepted` gives 403 naming that route's scope; `token_not_accepted` gives that 403; agent routes keep their documented answer. Extend the walk in `token_access.rs` (`matrix_rows`). |
| 5 | warn | Test 5, write method on the new route | error handling | The fleet envelope turns a 405 into `400 invalid_request`. | Assert 400 `invalid_request`, not 405. |
| 6 | warn | Test 7, agreement with health | pattern consistency | Health's fleet categories include unmanaged jobs; its per-machine ones leave out retired and deleted machines. Neither equals the pools' total in general. | Compare with the fleet categories less the fixture's known unmanaged jobs, or with the machines' categories in a fixture with no retired or deleted machine. |
| 7 | warn | `pools` contents | contract | Not stated: order, and whether a pool with no jobs appears. The rollup has rows only for pools with jobs. | State: only pools with jobs in the window, in `poolId` order. |
| 8 | warn | "the new route once in the route table" | docs | `docs/fleet-api.md` has two tables, "Routes" and "Who may call what". The test in `access.rs` requires the second; the health route is in both. | One row in each. |
| 9 | warn | OpenAPI | pattern consistency | The scope list is also in the `requiredScope` enum and in `bearerAuth`'s description, and the `fleet-read` tag says `fleet:read`. No test checks these. | Update both lists and add a tag for `timing:read`. |
| 10 | warn | Rollback | cross-cutting | `authenticate` refuses a token that holds any scope it does not know, so after a downgrade a token with `timing:read` stops working for all its scopes. | One line in `CHANGELOG.md` under Upgrading. |

## Notes for O

Amend the brief, then re-invoke with the same arguments:

1. **Contract.** State: "The answer has exactly the keys in #505. There is no `stale` key. A source failure or a computation over
   2 s is 503 `dependency_unavailable`, and the window is not computed again for 30 s. An answer under 30 s old is still served."
   Rewrite test 8 to match.
2. **Extend, not copy.** Add a "Reuse" section:
   - *Cache:* make `WindowEntry` and `WindowCache`, and the lookup, lock, timeout and failure sequence of `health()`, generic over
     the response. What a failure serves is the caller's choice: health marks its last answer stale, job timing serves nothing.
     Health's existing tests (#240) pass unedited; they prove that its answer did not change.
   - *State:* the new per-window cache lives in `FleetHealthState`, so `with_source` and `with_clock` cover both routes and
     `state.rs` and `main.rs` need no change.
   - *Source:* add one method to `FleetHealthSource` that returns the window's `HourlyJobRow`s. `DbFleetHealthSource` answers it
     from `hour::window_rows` and drops the machine rows. Do not copy the SQL or read `fleet_health_hourly` directly: the latest
     hours are computed live, and `hour.rs` keeps one copy of that rule. `FakeFleetHealthSource` implements it with its existing
     `hold` and `set_failing`.
   - *Fold and types:* a pure module beside `fleet_health/usage.rs` in `gridops-core`. It sums by pool and leaves out `UNMANAGED`.
     `from` is `ceil_hour(now - window)` and `to` is `now`.
   - *Handler:* a new `crates/gridops-api/src/fleet/job_timing.rs`, which reuses health's window parsing and `require_admin`.
   - Say that "no refactor of existing code" covers the rights files only: `api_tokens.rs`, `boundary.rs`, the
     `TOKEN_SCOPED_ROUTES` row and route in `fleet/mod.rs`, and the handler's extractor and admin check.
3. Correct tests 5, 6 and 7 and the docs line as in findings 3 to 8. These do not block by themselves.

## Patterns referenced

- `crates/gridops-api/src/fleet/health.rs`, `health_source.rs`, `health_test_support.rs`
- `crates/gridops-core/src/fleet_health/hour.rs` (`window_rows`, `live_hours`), `window.rs`, `usage.rs`
- `crates/gridops-api/src/fleet/boundary.rs`, `query_boundary.rs`, `mod.rs`
- `crates/gridops-api/src/access.rs` and `crates/gridops-api/tests/fleet_http/token_access.rs`
- `docs/fleet-api.md`, `docs/openapi/gridops-v1.json`
