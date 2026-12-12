## Phase 4 (Author tests, RED) - T — 2026-12-12
- **Decided:** No A phase ran in this rigor, so the T-red handoff fixes the contract.
  - **Wire.** Optional `ObservedSample.io` = `{pressure: {some, full: {avg10, avg60, avg300}} | null, disks: [{device, await_micros, util_hundredths}]}`. Percentages are in hundredths of a percent (0–10000). Await is in µs, and null when no I/O completed. Out-of-range values, an empty device and 65 disks are rejected.
  - **Server-first.** A sample with no `io` serializes with no key, so an older server and the inventory digest are unaffected.
  - **Browser.** camelCase `io`, always present and nullable, on `latestRootMeasurement` and fleet health `live`.
  - **Agent.** Pure parsers `probe::io_pressure` and `probe::disk_io`; util is clamped to 10000.
  - **Concern.** `io-pressure:<host>`, a warning, while the run of newest samples with `full avg300` >= 500 began 15 min or more ago (by `observed_at`). It names the host and the busiest disk, and `since` is the run's start.
  - **Tests.** 11 tests: 3 core wire, 4 agent, 3 HTTP through the real binary, 1 jsdom. Plus the shared query fixture gains `io`, and the a11y mocks gain `io: null`.
- **Assumed:**
  - **Thresholds.** The brief's example values (5%, 15 min) are the thresholds; #352's measured band is 6–7%.
  - **Samples.** One sample per heartbeat, judged on `observed_at`, as `host-offline` and the hourly rollup are.
  - **Mechanical edits.** F may add `io: None` to existing struct literals in test-support and test files, and regenerate `fixture.json` with its writer. That counts as mechanical, not test authorship.
- **Hedged:** Nothing tests the choice of disks behind Docker's data root and the workspaces, or the machine page's rendering. Those are for T-green (a live sample on the pipeline host) and for U. I did not run the mocked Playwright a11y suite, which the fixture's `io: null` breaks until the schemas have `io`. The docs, CHANGELOG and OpenAPI are S's.
- **Evidence:** Runtime RED: core 2 failed and 1 guard ok; query contracts 2 failed; fleet_http 3 failed (heartbeat 400 on `io`); vitest 4 failed out of 757. The agent's compile RED is only `io_pressure` and `disk_io` (11 × E0425). Stub v1 on a scratch copy put every test on its feature assertion. Stub v2 passed all 5 probe tests, and the mutation dropping the util clamp was killed. fmt, clippy (core, api) and eslint are clean.
## Phase 6 (Implement) - F — 2026-12-12
- **Decided:**
  - **Storage.** `host_samples` gains `io` (the `ObservedIo` JSON) and `io_full_avg300` (migration 0061, nullable). The concern filters on the column, not on JSON.
  - **Concern.** `io-pressure:<host>` needs the machine online. Two bounded reads on the `(host_id, observed_at, id)` index, at most 24 h back, run only when the newest root measurement is already at 500 or more. A sample with no pressure breaks the run. The title names the busiest disk; the detail gives its utilisation and await.
  - **Agent.** `root_sample` reads `io` itself, because `Measurement` is `Copy` and an existing test builds it as a full struct literal. The disks are behind Docker's `data-root` (from daemon.json, never `docker info`) and `SHARED_WORK_ROOT`, found through `st_dev`, `/sys/dev/block` (a partition's parent) and a mountinfo fallback. The sampler keeps the previous diskstats reading and repeats the last measurement for a call less than 1 s later.
  - **Browser.** `fleetIoSchema` is required and nullable on the root measurement, optional on a domain's measurement. "Now" and the machine page show the pressure and each disk.
  - **Scope.** Not split, although the change touches more than 6 files and 4 surfaces: one feature, whose test contract T already fixed across every surface.
- **Assumed:**
  - A stale (offline) machine's pressure is not a live concern; `host-offline` covers it.
  - Await includes discards and excludes flushes, as sysstat computes it.
- **Hedged:**
  - The `fleet_schema.rs` upgrade ledger needs 0061's two `host_samples` columns, which is a test edit and goes to T.
  - Disk discovery was checked by hand on one host only.
  - Not compiled for macOS or Windows.
  - The mocked Playwright a11y suite was not run.
- **Evidence:**
  - The probe tests pass (5), as do fleet_io_pressure (3), fleet_query_contracts (2), the fleet_http io_pressure tests (3) and vitest (766/766).
  - fmt, clippy (`-A clippy::unused_async_trait_impl`, as in T-red), eslint and `npm run build` with tsc are clean.
  - In the workspace suite, `fleet_schema` fails 2 tests on "host_samples: added columns" (the ledger).

## T (Phase 7, GREEN)

- **Decided:** Repaired the `fleet_schema.rs` upgrade-column ledger myself (F may not edit tests): `host_samples` `io` and `io_full_avg300` added to the clause list (`ADDED_BY_0050`, length 7) and to the three added-columns ledgers. The tests were right; they only lacked the entry every column-adding migration gets.
- **Decided:** Returned PASS. Three full-workspace failures (`git_cache`, `fleet_http token_access`, F's `fleet_health_backfill`) each passed on re-run alone and in their own binary, and none touches this change.
- **Assumed:** Those failures are load flakes; each passed on every isolated re-run, and the change touches none of their code.
- **Hedged:** Disk discovery has no unit test; F checked by hand on one host. Advisory, not blocking.
- **Evidence:** Mutating `IO_PRESSURE_FULL_AVG300` 500 to 600 made the raise/clear test fail; the mutation was reverted. `fleet_schema`: 15 passed and 2 failed before, 17 passed after.

## R (Phase 8, combined review)

- **Decided:** PASS, with no `block` finding. F extended `ObservedSample`, `MeasurementReadV1`, `HostLiveStats`, `host_samples` and `collect_live`, so there is no parallel path or duplication. The work matches the brief, and the protocol change follows server-first.
- **Assumed:** The brief has no Reuse map section, so I checked the extension against F's "Reuse / extend-vs-new" section and the code. The online-only condition for the concern is an accepted documented reading, and not a deviation.
- **Hedged:** Disk discovery has no automated test. The a11y Playwright suite was not run. Both are `warn` findings for follow-up.
- **Evidence:** I read the full diff from b1972f3 to 05a14f2 for the API, core, agent, migration, browser and docs. I read handoff-F and handoff-T-green, and did not rerun the tests. T's results stand: fmt, clippy, vitest 766/766, build, and `fleet_schema` 17/17.
