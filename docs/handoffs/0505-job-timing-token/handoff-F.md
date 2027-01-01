# Handoff-F: Phase 5 - Read-only token right for CI job timing (#505)

**Date:** 2027-01-01
**Branch:** issue-0505-job-timing-token
**Issue:** #505

All 15 of T's new tests pass, and so do the existing Rust tests of both changed crates. No test was edited.

## What was done

Files that decide who may read (for the pull request body, under that heading):

- `crates/gridops-core/src/api_tokens.rs`: the scope `TimingRead` (`timing:read`), declared last.
- `crates/gridops-api/src/fleet/boundary.rs`: the route marker `Timing`, which demands that scope.
- `crates/gridops-api/src/fleet/mod.rs`: one `TOKEN_SCOPED_ROUTES` row and one route.
- `crates/gridops-api/src/fleet/job_timing.rs` (new): the handler, with `FleetUser<Timing>` and `require_admin`.

These only gain lines; nothing in them was refactored.

The data path:

- `crates/gridops-core/src/fleet_health/timing.rs` (new): the answer's types and the pure sum by pool.
- `crates/gridops-core/src/fleet_health/mod.rs`: the new method `job_rows` on `FleetHealthSource`.
- `crates/gridops-core/src/fleet_health/fake.rs`: the fake's `job_rows`, which calls T's `read_timing_rows`.
- `crates/gridops-api/src/fleet/health_source.rs`: the database's `job_rows`, from `hour::window_rows`.
- `crates/gridops-api/src/fleet/health.rs`: the window cache made generic, and the job timing cache on the health state.

The form and the docs:

- `src/features/fleet/admin-contracts.ts`, `src/features/fleet/api-tokens-section.tsx`: the scope, last, with its description.
- `docs/fleet-api.md` (one row in each of the two tables, and the section "CI job timing"), `docs/fleet-automation.md`,
  `docs/openapi/gridops-v1.json`, `docs/design/fleet-health.md`, `CHANGELOG.md`.

## Design decisions

- **What a failure serves is a function given to the cache.** `WindowCaches<T>` holds a route's three windows, its name and
  that function. Health's returns the last answer marked stale while it is under 10 minutes old; job timing's returns
  nothing, which is the 503. The alternative was a trait on the response type, which two callers do not need.
- **`computed_at` is the time the computation was given** (A's note 3). For health it equals `generated_at`, as before.
- **The log names the route** (A's note 2): "job timing source failed". Health's two texts are the same as before.
- **The administrator check comes before the query check.** A caller who is not an administrator gets 403 even with a bad
  query. On health a query with an unknown parameter is refused first, because its extractor rejects it.
- **`jobs` is the sum of `job_count`**, the number health adds up, not a sum of a histogram.

## Reuse / extend-vs-new

Extended, as the brief's Reuse section says: health's cache and its lookup, lock, timeout and failure sequence;
`FleetHealthState` (so `state.rs` and `main.rs` are unchanged); `FleetHealthSource`; health's window parsing, `bad_window`
and `require_admin`. The two new files are the ones the brief names. No SQL was added or copied.

## Architecture notes for A

- `FleetHealthSource` has one more method. Its two implementations, the database and the fake, both have it.
- `health.rs`: `WindowEntry`, `WindowCache` and the sequence are generic. `HealthParams.window`, `bad_window` and
  `requested_window` are now visible inside `fleet`.
- No new dependency, no migration, no schema change.
- The change touches more than the role's six files. The brief fixed this scope and A passed it, and most of the files gain
  a few lines, so no split was proposed.

## Deviations from spec / wireframe

- `docs/design/fleet-health.md` is not in the brief's list. It describes `FleetHealthSource`, so it gained one table row and
  one sentence.
- `CHANGELOG.md` has an entry under Added as well as the line under Upgrading, because #505 asks for the feature to be there.

## Tier 1 self-check (incl. tests now GREEN)

`cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --locked` (CI's flags): clean.

`cargo test -p gridops-core -p gridops-api --locked --no-fail-fast`: exit 0, no failure in any program.

```
gridops-api unit tests      250 passed; 0 failed; 4 ignored
control_plane_contracts      43 passed; 0 failed
fleet_http                  246 passed; 0 failed; 1 ignored
gridops-core unit tests     531 passed; 0 failed; 3 ignored

job_timing_contract_tests: all 9 ok
token_access::job_timing_route_negative_matrix ... ok
token_access::a_timing_token_reads_the_job_timing_route_and_nothing_else ... ok
token_access::the_management_route_creates_a_timing_token ... ok
timing_read_sorts_last_and_no_other_scope_holds_it ... ok
```

After a last edit to one comment, format, clippy, the API unit tests, `api_tokens` and `fleet_health_contract` ran again and
passed.

Web, in a scratch copy with its own `npm ci` (the checkout has no `node_modules`): `npm run build` with the type check,
`npm run lint` and `npm run validate:openapi` pass. `npm test`: 796 passed on the second run; see "Known issues" for the
first. `node --test scripts/fleet-health-guard.test.mjs`: 13 passed.

Not run: the tests of the other Rust crates (clippy compiled them), the Playwright suite, `scripts/test-install.sh` and
`scripts/test-build-info.sh`.

## Evidence appendix

`docs/handoffs/0505-job-timing-token/evidence.md`

## Tests that look wrong (for T)

None.

## Known issues

- **Two web tests failed in the first of three full runs.** At least one is in `tests/builtin-host-budget.test.ts`, which this
  change does not touch. Both passed in the second run, and in a third run without this change's two web files. The cause was
  not looked for.
- **The enrollment status route demands `fleet:read` while its docs say `fleet:enroll`.** T found it; it is older than #505 and
  is left alone, as the brief asks. It needs its own issue.
- **The new route also pays for the machine rows it drops.** `window_rows` reads both. The cost was not measured; the 2 s
  limit and the 30 s cache bound it.

## Files changed

- `CHANGELOG.md`
- `crates/gridops-api/src/fleet/boundary.rs`
- `crates/gridops-api/src/fleet/health.rs`
- `crates/gridops-api/src/fleet/health_source.rs`
- `crates/gridops-api/src/fleet/job_timing.rs` (new)
- `crates/gridops-api/src/fleet/mod.rs`
- `crates/gridops-core/src/api_tokens.rs`
- `crates/gridops-core/src/fleet_health/fake.rs`
- `crates/gridops-core/src/fleet_health/mod.rs`
- `crates/gridops-core/src/fleet_health/timing.rs` (new)
- `docs/design/fleet-health.md`
- `docs/fleet-api.md`
- `docs/fleet-automation.md`
- `docs/openapi/gridops-v1.json`
- `src/features/fleet/admin-contracts.ts`
- `src/features/fleet/api-tokens-section.tsx`
