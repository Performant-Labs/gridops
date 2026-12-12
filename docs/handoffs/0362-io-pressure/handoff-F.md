# Handoff-F: Phase 6 - #362 host I/O pressure and disk latency (A/B copy of gridops#352)

**Date:** 2026-12-12
**Branch:** ab/352-single-review (on 0248b3d, T-red)
**Issue:** #362 (closes #352 too)

## What was done

- `crates/gridops-core/src/fleet/protocol/primitives.rs`: adds `PercentHundredths` (`BoundedInteger<0, 10_000>`), so the constructor and the deserializer apply the same bound.
- `crates/gridops-core/src/fleet/protocol/inventory.rs`: adds an optional `ObservedSample.io` (`#[serde(default, skip_serializing_if = "Option::is_none")]`), plus the types `ObservedIo` (checked: at most `MAX_SAMPLE_DISKS` = 64 disks, `deny_unknown_fields`), `IoPressure`, `PressureAverages` and `ObservedDiskIo`, and a new error `InventoryPayloadError::TooManyDisks`.
- `crates/gridops-core/src/fleet/protocol/query.rs`: adds `IoReadV1` and `DiskIoReadV1` (camelCase, built from `&ObservedIo`) and `IoReadV1::busiest_disk`. `MeasurementReadV1.io: Option<IoReadV1>` is always serialized.
- `migrations/0061_host_sample_io.sql`: two nullable columns on `host_samples`. `io` holds the `ObservedIo` JSON, checked with `json_valid`. `io_full_avg300` is an INTEGER limited to 0..10000, for the concern.
- `crates/gridops-core/src/fleet/registry/inventory.rs`: `insert_samples` writes `io` and `io_full_avg300`.
- `crates/gridops-core/src/fleet/registry/queries.rs`: `latest_measurement` selects `io`, and `measurement_from_row` decodes it into `IoReadV1`. A stored value it cannot decode is `MalformedData`.
- `crates/gridops-core/src/fleet_health/mod.rs`: adds `HostLiveStats.io: Option<IoReadV1>`.
- `crates/gridops-core/src/fleet_health/fake.rs`: sets `io: None` (mechanical).
- `crates/gridops-api/src/fleet/health_live.rs`:
  - `live.io` is the latest root measurement's `io`.
  - Adds the `io-pressure:<host>` concern, with `io_pressure_since`, `hundredths_text`, `millis_text` and the constants `IO_PRESSURE_FULL_AVG300` = 500, `IO_PRESSURE_SUSTAINED_MILLIS` = 15 min and `IO_PRESSURE_LOOKBACK_MILLIS` = 24 h.
- `crates/gridops-host-agent/src/probe.rs`:
  - `io_pressure` and `disk_io`, the parsers T's tests call. `disk_io` uses `disk_counters` and `hundredths`.
  - `observe_io`, which is Linux-only and returns `None` elsewhere.
  - A Linux `disk_sampler` module. It finds the disks behind Docker's data root and the shared work root, and keeps the previous `/proc/diskstats` reading.
  - `root_sample` sets `io: observe_io()`.
- `src/features/fleet/query-contracts.ts`:
  - Adds `fleetIoSchema` and puts `io` on `fleetMeasurementSchema`, where it is required and nullable.
  - A domain's `latestMeasurement` accepts `io` as optional, because the recorded a11y fixture's domain measurement has no `io`.
- `src/features/fleet-health/types.ts`: `hostLiveStatsSchema.io` is `fleetIoSchema.nullable()`.
- `src/features/fleet/fleet-ui.tsx`: adds the shared helpers `formatHundredths` and `formatAwait`.
- `src/features/fleet-health/machine-detail.tsx`:
  - The "Now" section gets an `IoNow` block: "I/O pressure (5-min average): 6.5% full · 14.2% some".
  - Each disk gets a line: "nvme0n1 · 79% busy · 13.4 ms per I/O", or "no I/O".
  - When there is no `io`, it reads "not reported".
- `src/routes/_app/fleet.machines.$hostId.tsx`: the machine page's "Latest measurement" group gains an "I/O pressure" row and one "Disk <device>" row per disk.
- `src/features/fleet-health/fixture.json`: regenerated with fake.rs's ignored writer. The only change is `"io": null` on each `live`.
- `docs/openapi/gridops-v1.json`: the fleet health 200 example gains `"io": null` on each `live`, because the contract test compares the fake response to it.
- `docs/design/fleet-health.md`: an `io-pressure` row in the live-concern table, with the thresholds and the data behind them. The "Per machine" paragraph mentions `io`.
- `CHANGELOG.md`: an Upgrading entry (server first, migration 0061) and an Added entry.
- Test-support literals, mechanical and allowed by T: `io: None` in `inventory_tests.rs` (2), `inventory_regression_tests.rs` (1) and `query_approval_tests.rs` (1).

## Design decisions

- **Storage: a JSON column plus one copied integer.** `io` stores the whole reading, so the machine view returns it exactly. `io_full_avg300` copies the one value the concern filters on, so SQL reads a column and not `json_extract`.
  - Considered: one column per value. That is 6 pressure values plus a disk list, which needs a child table. Too heavy for a read model that returns the reading whole.
- **The concern runs on `observed_at`, in two bounded index reads.** The first read finds the newest root sample that breaks the run: under 500, or with no pressure. The second finds the oldest root sample after it. The concern is raised when that sample is 15 minutes old or more.
  - The look back stops at 24 h. A longer run reads as starting 24 h ago, so `since` is then a lower bound.
  - A machine pays for these reads only if its newest root measurement is already at 500 or more. That measurement is newest by id, as `latestRootMeasurement` is.
- **Online only.** The concern also requires the machine to be online (a sample in the last 5 min). This matches the disk alarm's recent-heartbeat rule. An offline machine is `host-offline`'s concern, and its stale pressure is not a "now" fact. The contract does not say this either way.
- **A sample without pressure breaks the run.** An older agent's sample, or one from a kernel without PSI, is not evidence of pressure.
- **Agent: `io` is read inside `root_sample`, not carried on `Measurement`.** `Measurement` is `Copy` and an existing test builds it as a full struct literal (evidence.md). `measure()` and `root_sample()` keep their signatures, as T's contract requires.
- **Disk interval.** The agent calls `root_sample` for inventory refreshes and for heartbeats, so two calls can be milliseconds apart. A call less than 1 s after the previous reading returns the previous measurement and does not take a new reading.
  - The first call only takes the baseline, so it reports `disks: []`.
  - If there is neither PSI nor a disk measurement, `io` is `None`.
- **Disk discovery.**
  - Docker's data root is `data-root` from `/etc/docker/daemon.json`, else `/var/lib/docker`. The agent reads the file and never runs `docker info`, which can hang on a saturated disk.
  - The workspace path is `gridops_core::fleet::work_folder::SHARED_WORK_ROOT`. A missing path counts as its nearest existing ancestor.
  - The disk is the path's `st_dev` resolved through `/sys/dev/block/MAJ:MIN`, then the parent if it is a partition. If that fails (btrfs anonymous devices), the mount source from `/proc/self/mountinfo` is resolved through `/sys/class/block`.
  - Disks are deduplicated, and found once per agent process.
  - Checked by hand on this host: both paths resolve to `sda`, through `sda1`.
- **Await** includes discards (from Linux 4.18, as sysstat does) and excludes flushes. Integer µs, truncated.
- **Browser.** `fleetMeasurementSchema.io` is required and nullable, which is the "always present" contract. A domain's `latestMeasurement` is optional, because the recorded a11y fixture's domain measurement predates `io`. Rust still sends `io` there.

## Reuse / extend-vs-new

- Extended the existing objects throughout: `ObservedSample`, `MeasurementReadV1`, `HostLiveStats`, `host_samples`, `collect_live`'s per-machine concern loop, and the "Now" section and `MeasurementGroup`.
- `IoReadV1` reuses `IoPressure` and `PressureAverages` from the wire, whose field names are the same in both cases. Only the disk entry needed a camelCase twin.
- The format helpers sit in the shared `fleet-ui.tsx`, beside `formatBytes`, and both views use them.
- The only new module is the agent's private `disk_sampler`. The agent had no I/O reading to extend.

## Architecture notes for A

- **Protocol (agent to server):** a new optional field on `ObservedSample`. The server must deploy first, as in the CHANGELOG Upgrading entry. An older server denies the field, and this server accepts samples both with and without it. The inventory digest of a report without `io` does not change.
- **Browser contract:** `MeasurementReadV1.io` and `HostLiveStats.io`.
- **Schema:** migration 0061 adds two nullable columns. Only the schema changes; the table is not rewritten.
- **Dependency direction:** `fleet_health::HostLiveStats` (core) now references `fleet::protocol::query::IoReadV1` (core). This is in the same crate and has the same direction as before. The browser's `fleet-health/types.ts` now imports `fleetIoSchema` from `fleet/query-contracts.ts`; `fleet-health` already imported from `fleet/`.
- **No new crates or npm dependencies.**

## Deviations from spec / wireframe

- No wireframe was given.
- Scope cap: the change touches more than 6 files and 4 surfaces (agent, protocol and storage, API concern, browser). I did not split it. It is one feature, and T's RED suite already fixes its contract across every surface, so a split would leave that contract half red. The brief also asks to implement #352 as written. This is my judgment call; the operator may disagree.
- The concern requires the machine to be online (see Design decisions). This is stricter than the contract's wording. No test is affected.

## Tier 1 self-check (incl. tests now GREEN)

Every command ran under the run's build env and process guard.

```
cargo test -p gridops-host-agent --lib probe
  io_pressure_reads_both_lines_..._in_hundredths_of_a_percent ... ok
  disk_io_derives_await_and_util_from_two_diskstats_readings ... ok
  disk_io_reports_nothing_it_cannot_measure ... ok
  disk_reaches_the_domain_budget_and_the_sample ... ok
  a_linux_hosts_root_sample_carries_its_io_pressure ... ok
  test result: ok. 5 passed
cargo test -p gridops-core --test fleet_io_pressure --test fleet_query_contracts
  fleet_io_pressure: 3 passed; fleet_query_contracts: 2 passed
cargo test -p gridops-api --test fleet_http io_pressure
  io_pressure_high_for_15_minutes_raises_a_concern_and_a_calm_sample_clears_it ... ok
  io_pressure_high_for_under_15_minutes_or_broken_by_a_dip_raises_no_concern ... ok
  a_loaded_hosts_io_reaches_the_machine_view_and_fleet_health ... ok
npx vitest run
  Test Files  75 passed (75)   Tests  766 passed (766)
cargo fmt --all -- --check                       -> clean
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl -> clean
  (without the -A, gridops-tart-agent/src/main.rs:448 fails on an unchanged, pre-existing lint; T-red used the same -A)
npx eslint <changed browser files and the new test> --max-warnings=0 -> clean
npm run build (vite build && tsc --noEmit)       -> built, typecheck clean
```

The full workspace run is in "Workspace run" below. Apart from the `fleet_schema` ledger (for T) and one flake, it is green.

## Evidence appendix

`docs/handoffs/0362-io-pressure/evidence.md`

## Tests that look wrong (for T)

- **`crates/gridops-core/tests/fleet_schema.rs`, the upgrade-column ledger.** This test is not wrong, but it needs the entry every migration that adds columns gets: #342 added one for 0060 in this same file.
  - Two tests fail at `fleet_schema.rs:493`: `the_0048_rebuild_keeps_every_target_and_reference` and `gitlab_upgrade_from_0046_keeps_the_fleet_graph_and_every_reference`. The message is `host_samples: added columns`, with left `[("io", "TEXT"), ("io_full_avg300", "INTEGER")]` and right `[]`.
  - The fix is a `host_samples` entry, `&[("io", "TEXT", None), ("io_full_avg300", "INTEGER", None)]` (both NULL for every existing row), in each `AddedColumns` list those tests use: `FLEET_ADDED_COLUMNS` (l.350) and the inline list near l.1550. Also check `LEGACY_ADDED_COLUMNS` (l.320) and the column-clause list near l.200, whose clauses must match the SQL byte for byte. Migration 0061 puts each clause on one line for that: `io TEXT CHECK (io IS NULL OR json_valid(io))` and `io_full_avg300 INTEGER CHECK (io_full_avg300 BETWEEN 0 AND 10000)`.
  - T's allowed list did not include this file, so I left it alone. It has no production-code fix: dropping the columns would break the contract's storage.

## Known issues

- I did not run the mocked Playwright a11y suite (`npm run test:a11y`). The schemas now accept its fixture's `io: null`; this is Tier 3, for U/S.
- I did not compile for macOS or Windows; only the Linux target is installed here. The non-Linux path is `observe_io` → `None`. The parsers carry `#[cfg_attr(not(target_os = "linux"), allow(dead_code))]`.
- No test covers disk discovery, as T-red noted. I checked it by hand on this host only.
- The first sample after an agent starts carries pressure but `disks: []`, because it is the disk baseline.

## Files changed

- CHANGELOG.md
- crates/gridops-api/src/fleet/health_live.rs
- crates/gridops-core/src/fleet/protocol/inventory.rs
- crates/gridops-core/src/fleet/protocol/primitives.rs
- crates/gridops-core/src/fleet/protocol/query.rs
- crates/gridops-core/src/fleet/registry/inventory.rs
- crates/gridops-core/src/fleet/registry/queries.rs
- crates/gridops-core/src/fleet_health/fake.rs
- crates/gridops-core/src/fleet_health/mod.rs
- crates/gridops-host-agent/src/probe.rs (production half; T's tests in it are unchanged)
- docs/design/fleet-health.md
- docs/openapi/gridops-v1.json
- migrations/0061_host_sample_io.sql (new)
- src/features/fleet-health/fixture.json (regenerated)
- src/features/fleet-health/machine-detail.tsx
- src/features/fleet-health/types.ts
- src/features/fleet/fleet-ui.tsx
- src/features/fleet/query-contracts.ts
- src/routes/_app/fleet.machines.$hostId.tsx

The mechanical test-support edits T allowed (`io: None`): crates/gridops-core/src/fleet/registry/inventory_tests.rs, inventory_regression_tests.rs, query_approval_tests.rs.

## Workspace run

`cargo test --workspace --locked --no-fail-fast`, run twice:

- `fleet_schema`: 15 passed, 2 failed, both times. These are the ledger tests above, for T.
- Every other test binary passed, apart from the flake below. In the second run, 50 `test result: ok` lines.
- `gridops-reconciler` `fleet_health_backfill::tests::the_backfill_waits_for_an_unknown_gitlab_path_then_lists_the_hour` failed once (second run, `fleet_health_backfill.rs:891`). It passed in the first full run and 3 of 3 times alone. It tests GitLab job categories and reads nothing this change touches, so it is a load-sensitive flake, not a regression.
