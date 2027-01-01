# Brief: a read-only token right for CI job wait and run-time histograms (#505)

Rigor: in-session. The issue (#505) is the specification: its Decision and its Acceptance criteria are binding. This brief
adds where to look and what to keep unchanged.

The rights part (the scope, its route marker, the route's authorization) is read by hand by the person who merges. Keep it in
as few files as possible, with no refactor of existing code, and list those files in the pull request body under a heading
"Files that decide who may read". "No refactor of existing code" covers the rights files only: `api_tokens.rs`, `boundary.rs`,
the `TOKEN_SCOPED_ROUTES` row and the route in `fleet/mod.rs`, and the new handler's extractor and admin check. The route's
data path extends health's (see Reuse).

## Amendment 1 (plan review round 1: BLOCK, rulings of the brief's author)

**Contract.** The answer has exactly the keys in #505 and no others: no `stale` key. A source failure or a computation over 2 s
is 503 `dependency_unavailable`, and the window is not computed again for 30 s. An answer under 30 s old is still served. #505
allows this ("503 ... or ..."). `pools` lists only pools with jobs in the window, in `poolId` order; `UNMANAGED` is left out.
`from` is `ceil_hour(now - window)` and `to` is `now`.

## Reuse (extend, do not copy)

- **Cache.** Make `WindowEntry`, `WindowCache` and the lookup, lock, timeout and failure sequence of `health()` generic over the
  response. What a failure serves is the caller's choice: health marks its last answer stale, job timing serves nothing. Health's
  existing tests (#240) pass unedited; they prove that health's answer did not change.
- **State.** The new per-window cache lives in `FleetHealthState`, so `with_source` and `with_clock` cover both routes and
  `state.rs` and `main.rs` need no change.
- **Source.** Add one method to `FleetHealthSource` that returns the window's `HourlyJobRow`s. `DbFleetHealthSource` answers it
  from `hour::window_rows` and drops the machine rows. Do not copy the SQL or read `fleet_health_hourly` directly: the latest
  hours are computed live and `hour.rs` keeps the one copy of that rule. `FakeFleetHealthSource` implements the method with its
  existing `hold` and `set_failing`, so a source failure can be tested.
- **Fold and types.** A pure module beside `fleet_health/usage.rs` in `gridops-core`: it sums by pool and leaves out `UNMANAGED`.
- **Handler.** A new `crates/gridops-api/src/fleet/job_timing.rs`, which reuses health's window parsing and `require_admin`. It
  takes `Result<FleetQuery<...>, FleetApiError>` and maps the error to `bad_window` (an unknown query parameter and a bad
  window both name `1h`, `24h`, `7d`). `FleetQuery` and health's own 400 do not change.

## Corrections to the tests below

- Test 5: expect each route's documented outcome from `docs/fleet-api.md`: a route that accepts tokens gives 403 naming that
  route's scope, a route that does not gives 403 `token_not_accepted`, and the host-agent routes keep their documented answer
  (401 `unauthenticated`; the enroll route ignores the header). Extend the walk in `token_access.rs` (`matrix_rows`). A write
  method on the new route is 400 `invalid_request` from the fleet envelope, not 405.
- Test 7: health's fleet categories include unmanaged jobs and its per-machine ones leave out retired and deleted machines.
  Compare with the fleet categories less the fixture's known unmanaged jobs, or with the machines' categories in a fixture with
  no retired or deleted machine.
- Test 8: a source failure is 503 `dependency_unavailable` with no stale answer, and the window is not computed again for 30 s.
- Docs: `docs/fleet-api.md` has two route tables ("Routes" and "Who may call what"): one row in each. In
  `docs/openapi/gridops-v1.json` also update the `requiredScope` enum and `bearerAuth`'s description, and add a tag for
  `timing:read`. `CHANGELOG.md` gets one line under Upgrading: after a downgrade a token that holds `timing:read` stops working
  for all its scopes.

## Words

GridOps is a public repository. In the issue, the branch, every commit, every test and fixture, every doc and the pull request
use neutral words only: no host names, tailnet or account names, no domain, no real token or login. A test token is made up at
run time by the test's own token service, never written as a literal secret.

## What exists (read before planning)

- Scopes: `crates/gridops-core/src/api_tokens.rs`, `ApiTokenScope` (declaration order is the stored and returned order: the new
  scope goes last), `as_str`, `parse`, `normalize_scopes`, and the unit tests beside them. No migration: scopes are stored as text.
- Route scopes: `crates/gridops-api/src/fleet/boundary.rs`, the `RouteScope` markers (`Read`, `Enroll`, ...). A route accepts a
  token only by naming a marker through its `FleetUser<...>` extractor; the default `CookieOnly` refuses tokens. The new route
  needs its own marker for the new scope.
- The health route to mirror (do not change its answer): `crates/gridops-api/src/fleet/health.rs` (window parsing with
  `bad_window`, `require_admin`, the 30 s cache, the 2 s computation timeout, stale for under 10 min), its source
  `health_source.rs`, the types and histogram constants in `crates/gridops-core/src/fleet_health/mod.rs`
  (`HISTOGRAM_LOWER_BOUNDS_MILLIS`, `HourlyJobRow` with `pool_id`, `wait_histogram`, `duration_histogram`, `UNMANAGED`,
  `HealthWindow`) and the rollup reading in `fleet_health/hour.rs`. Use the same hour range rule as health so the two routes
  describe the same window.
- Route wiring and the route table: `crates/gridops-api/src/fleet/mod.rs`, `crates/gridops-api/src/main.rs`.
- Token tests to extend: `crates/gridops-api/tests/fleet_http/token_access.rs`, `crates/gridops-api/tests/fleet_http/api_tokens.rs`,
  `crates/gridops-core/tests/api_tokens.rs`. Health's fixtures and contract tests: `health_contract_tests.rs`,
  `health_test_support.rs`, `crates/gridops-core/tests/fleet_health_contract.rs`.
- The token form: `src/features/fleet/api-tokens-section.tsx`, `src/features/fleet/admin-contracts.ts`,
  `tests/fleet-api-tokens.test.ts`.
- Docs: `docs/fleet-api.md` (route table and sections), `docs/fleet-automation.md`, `docs/openapi/gridops-v1.json`
  (`npm run validate:openapi`), `CHANGELOG.md`.

## Must stay exactly as it is

`fleet:read` and every other existing scope (what each reads or writes), the health route and its answer, the workload, hosts,
targets, profile, queue and capacity routes, token minting rules, the stored order of existing tokens' scopes.

## Tests first (RED before any code)

1. No token and no session: 401.
2. A token without the new right, including a token holding every existing scope: 403 naming the required scope.
3. A token with the new right, owner an administrator: 200 with exactly the wanted keys at every level (a key-set test).
4. A token with the new right and an owner who is no longer an administrator: 403.
5. The new right reads only this route: 403 on every other fleet route of the route table, read or write; a write method on the
   new route is refused.
6. An unknown window, an empty window and an unknown query parameter: 400 `invalid_request` naming `1h`, `24h`, `7d`.
7. Counts: each pool's `jobs` equals the sum of each of its two histograms; the pools' totals agree with health's per-category
   job totals for the same window over managed runners, from one shared fixture. The unmanaged key is absent.
8. Source failure: 503 `dependency_unavailable`, never a stale answer (see Amendment 1).
9. The scope parses and serializes as `timing:read`, sorts last, and an unknown scope is still refused.
10. The token form lists the new scope last.

## Done when

All acceptance boxes of #505 are met, the project's test commands pass, `npm run validate:openapi` passes and the docs name
the new route once in the route table.
