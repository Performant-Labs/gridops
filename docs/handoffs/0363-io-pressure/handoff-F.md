# Handoff-F: Phase 6 (rework round 3, S REWORK) - Host I/O pressure and disk latency (#363, copy of gridops#352)

**Date:** 2026-12-12
**Branch:** ab/352-in-session (S REWORK e01bc44)
**Issue:** #363

## What was done

- `src/routes/_app/fleet.machines.$hostId.tsx`, `MeasurementGroup`: S's item 1. Each I/O value is built once (`ioPressure`, `diskIo`). The value is rendered in a `whitespace-normal` span inside the existing `PropertyRow` cell, so it wraps and is no longer clipped to one line. The full text is passed as the row's `title`.
  - "I/O pressure" gets a `title` only when it is known. "Unknown" stays plain text, like the other rows.
  - The row text and the order of the rows are unchanged.

## Design decisions

- **The wrap is done in the caller, not in `PropertyRow`.** `PropertyRow` is shared by every detail view, and its one-line `sm:truncate` is right for short values. I followed the local pattern in `runner-pools.$poolId.index.tsx:123`: a `whitespace-normal` span with the full text as the row's `title`. The span leaves out that pattern's `sm:truncate`, so the I/O rows wrap at every width.
  - Alternative considered: a `wrap` prop on `PropertyRow`. It was rejected because it would be an edit to shared code that the rework does not need.
- **The rows wrap at every width, not only at `lg+`.** At 360 px the cell already wrapped. With 8 disks, the "Disk I/O" row was also cut off at 768 px (S advisory). One rule fixes both.
- **The disks are not reordered.** S offered "busiest disk first" as optional, so that a long list would lose the least useful disk. With wrapping, no disk is lost, so I kept the agent's order. That is also the order the stored list and the API use.

## Reuse / extend-vs-new

This round extends `MeasurementGroup` (A's ruling) and reuses `PropertyRow` unchanged, through its existing `title` prop. No new object.

## Architecture notes for A

None. This is a single-component rendering change. No shared component, contract or dependency changed.

## Deviations from spec / wireframe

None. There is no wireframe.

## Tier 1 self-check (incl. tests now GREEN)

Every command ran under the build env and the process guard, with the sentinel reading GREEN.

```
npm run lint                                  -> LINT_EXIT=0
npm run build (vite build && tsc --noEmit)    -> BUILD_EXIT=0
npx vitest run                                -> Test Files 75 passed (75); Tests 767 passed (767)

Scratch render check (Playwright, a spec and config in $TMPDIR, removed afterwards; host-i loaded through
the suite's `edit` hook with the brief's figures: full avg300 650, some avg300 801, disks sda 30%/2 ms and
nvme0n1 78%/13 ms; then 8 disks). It asserts scrollWidth <= clientWidth for every "Latest measurement" row:
  old code, 1280 px, 2 disks -> FAILED: I/O pressure sw 248 > cw 159; Disk I/O sw 390 > cw 159; title null
  fixed code:
    360 px  2 disks: I/O pressure 224/224 (2 lines), Disk I/O 224/224 (2 lines)
    768 px  2 disks: both 632/632 (1 line)
    1280 px 2 disks: I/O pressure 159/159 (2 lines), Disk I/O 159/159 (3 lines)
    360 / 768 / 1280 px, 8 disks: Disk I/O 224/224, 632/632, 159/159 (8, 3, 12 lines)
    titles: "6.5% full · 8.01% some (5-min average)"
            "sda 30% busy, 2 ms per I/O; nvme0n1 78% busy, 13 ms per I/O"
  6 passed. Screenshots at 360 and 1280 px read both rows in full.

Repo browser suite (tests/a11y, all 241, through a scratch config that only swaps the executable to the
cached Chromium 1248, because the pinned 1255 is not installed here):
  241 passed (1.4m)
```

My first attempt ran on the pinned 1255, which is not installed, so the browser did not launch. It wrote `test-results/` (git-ignored) into the worktree, and I removed it.

## Evidence appendix

docs/handoffs/0363-io-pressure/evidence.md. This round adds three entries:
- `PropertyRow`'s `sm:truncate` cell and `title` (`src/components/page.tsx:272`);
- the 296 px panel at `lg` (`src/components/page.tsx:256`);
- the wrapping-span pattern that is followed (`src/routes/_app/runner-pools.$poolId.index.tsx:123`).

## Tests that look wrong (for T)

None. S's item 2 is a test that has not been written yet, not a wrong one. It needs a 1280 px check under `tests/a11y` for the host page with a loaded measurement, and it is T's to write. The scratch check above is a working shape for it:
- Use `open(page, { path: "/fleet/machines/0f000001-0000-4000-8000-000000000001", role: "admin", theme: "light", ready: "text=Latest measurement", edit })` at a 1280 px viewport, where `edit` sets `item.latestRootMeasurement.ioPressure` and `ioDisks` on `GET /api/v1/fleet/hosts/0f000001-…`.
- Assert that every `dd` under the "Latest measurement" group has `scrollWidth <= clientWidth`.
- It fails on the old code with 248 and 390 against 159.

## Known issues

- The repo's pinned Chromium (1255) is not installed on this host, so both browser runs used the cached 1248, as S's audit did.
- S's advisory on the concern text ("5.00%" and "13.0 ms" against "5%" and "13 ms" on screen) is not addressed. It is non-blocking and is in `health_live.rs`, which this rework does not touch.

## Files changed

- src/routes/_app/fleet.machines.$hostId.tsx

---

# Earlier rounds (record)

# Handoff-F: Phase 6 (rework round 2) - Host I/O pressure and disk latency (#363, copy of gridops#352)

**Date:** 2026-12-12
**Branch:** ab/352-in-session (F 6c1608c, T-green 1206875)
**Issue:** #363

## Round 2: rework from T-green, nothing for F to change

T-green returned BLOCK with one finding. That finding says itself that no production-code change is needed: "No finding in F's production code needs to change, and F has nothing to address." The open item is T's GREEN re-run, which the machine sentinel stopped.

- **What I changed this round:** no production file. `git diff --stat 6c1608c..HEAD` shows only T's two repaired tests (`crates/gridops-core/tests/fleet_schema.rs`, `crates/gridops-host-agent/tests/io_probe.rs`), plus T's handoff and `decisions.md`. So the production diff is the one T's static Tier 2 review passed.
- **The two test repairs:** these are the ones I flagged in round 1 under "Tests that look wrong (for T)", and T applied them as given. I did not touch them.
- **Tier 1 self-check this round:** not run. At 19:20 UTC the machine sentinel's state read `YELLOW` (since 17:00, updated 19:19:57). The operator's rule is that nothing new starts locally while YELLOW, so I started no build or test. The round-1 results below still describe the production code, which has not changed.
- **Routing:** the open finding needs no production change, so I report `done: false, testOnly: true` and do not report `done` on an unchanged diff. The next step is T's per-package GREEN run when the sentinel reads GREEN, in T's six commands (handoff-T-green.md, "Blocking issues").

## Tests that look wrong (for T), round 2

None new. Both round-1 items are repaired. This round's finding is test-side only (the GREEN re-run). It does not touch production code.

---

# Round 1 record (unchanged production code)


**Date:** 2026-12-12
**Branch:** ab/352-in-session (brief 7ce961d, A be9c714, T-red 03f3120, code base b1972f3)
**Issue:** #363 (closes #363 and #352)

## What was done

**Core: wire, storage, read**
- `crates/gridops-core/src/fleet/protocol/primitives.rs`: the new `BasisPoints = BoundedInteger<0, 10_000>` alias, next to `PageSize` and `AttemptNumber`.
- `crates/gridops-core/src/fleet/protocol/inventory.rs`: `ObservedSample` gets two fields, both `#[serde(default, skip_serializing_if)]`:
  - `io_pressure: Option<ObservedIoPressure>`, with six `BasisPoints`;
  - `io_disks: Vec<ObservedDiskIo>`, each `{device: UpstreamText, await_micros: Option<BrowserUint53>, util_basis_points: BasisPoints}`.

  Also added: `MAX_SAMPLE_DISKS = 8`, and one `ObservedSample::validate` (at most 8 disks, no device twice) called from both `InventoryReport::validate_shape` and `HeartbeatRequest::validate_shape`. Two new `InventoryPayloadError` variants: `TooManyDisks` and `DuplicateDisk`.
- `crates/gridops-core/src/fleet/protocol/query.rs`: new `IoPressureReadV1` and `DiskIoReadV1` (camelCase, with `From<ObservedDiskIo>`). `MeasurementReadV1` and `SampleReadV1` get `io_pressure: Option<IoPressureReadV1>` and `io_disks: Vec<DiskIoReadV1>`, which are always serialized.
- `migrations/0061_host_samples_io_pressure.sql` (new): six nullable `INTEGER` columns `io_{some,full}_avg{10,60,300}_basis_points`, each with `CHECK (… BETWEEN 0 AND 10000)`, and `io_disks_json TEXT`, which must be NULL or a `json_valid` array.
- `crates/gridops-core/src/fleet/registry/inventory.rs`: `insert_samples` (the one writer) writes the seven columns. The new `io_disks_json` helper gives NULL when the sample has no disks.
- `crates/gridops-core/src/fleet/registry/queries.rs`: `latest_measurement` and `sample_rows` select the columns. The new helpers `io_pressure_columns`, `io_pressure` and `io_disks` feed `measurement_from_row` and `sample_projection`. Pressure is `None` unless all six columns are known.
- `crates/gridops-core/src/fleet_health/mod.rs`: `HostLiveStats` gets `io_pressure` and `io_disks`, which reuse the query read types.
- `crates/gridops-core/src/fleet_health/fake.rs`: the fixture's machines get calm I/O readings:
  - host-i, Host-J and host-c each have one, all under 5 %;
  - host-e (offline) and the MacBook (no PSI on macOS) read `null` and `[]`.

**API: the live half and the concern**
- `crates/gridops-api/src/fleet/health_live.rs`:
  - `HostLiveStats` copies the I/O values from `latest_root_measurement`.
  - New constants `IO_FULL_AVG300_HIGH = 500`, `IO_WINDOW_MILLIS = 15 min` and `IO_COVER_SLACK_MILLIS = 2 min`, the oracle's values.
  - New `io_pressure_held`: one aggregate read over the window.
  - The `io-pressure:<host>` concern is a warning with `since: None`, linked to `/fleet/health#machine-<id>`, and pushed after `disk:` and before `uncertain:`.
  - New `percent_text` helper, and the module doc's list of queries is updated.

**Agent**
- `crates/gridops-host-agent/src/probe.rs`:
  - `Measurement.io_pressure` is read in `measure()` on Linux, and is `None` on macOS and Windows.
  - `parse_io_pressure` reads the kernel's two-decimal percentages exactly, without floats.
  - `DiskIoReader::{new, for_host, read, sample}` and `DISK_IO_MIN_INTERVAL = 5 s`.
  - The Linux-only `workspace_disks` and `backing_disk` find the disks behind `/var/lib/docker` and `SHARED_WORK_ROOT` through `st_dev` and `/sys/dev/block`. A partition reports its disk, and each disk is listed once.
  - `root_sample` passes `io_pressure` through and leaves `io_disks` empty.
- `crates/gridops-host-agent/src/supervisor.rs`:
  - New field `disks: std::sync::Mutex<probe::DiskIoReader>`, built by `DiskIoReader::for_host()` and carried through `with_runtime`.
  - New builder `with_disk_io`.
  - New private `root_sample`, which adds the disk rates. All three sample sites use it: the first inventory, the inventory refresh and the heartbeat.

**UI**
- `src/features/fleet/query-contracts.ts`: `fleetIoPressureSchema` and `fleetDiskIoSchema`, added to `fleetMeasurementSchema` and `sampleReadV1Schema`, plus their types `FleetIoPressure` and `FleetDiskIo`.
- `src/features/fleet-health/types.ts`: `hostLiveStatsSchema` gets `ioPressure` and `ioDisks`, reusing the two schemas above.
- `src/features/fleet/fleet-ui.tsx`: the shared helpers `formatBasisPoints`, `busiestDisk` (first of equals) and `formatDiskIo`.
- `src/features/fleet-health/machine-detail.tsx`: an `IoPressureLine` (`data-testid="live-io-pressure"`) under "Disk free" in the Now section. It shows "I/O pressure: 6.5% stalled (5-min average) · busiest disk nvme0n1 78% busy, 13 ms per I/O", or "I/O pressure: unknown".
- `src/routes/_app/fleet.machines.$hostId.tsx`: `MeasurementGroup` gets an "I/O pressure" row (full and some, 5-min average, or "Unknown") and a "Disk I/O" row, which is left out when there are no disks.

**Lockstep and docs**
- `src/features/fleet-health/fixture.json`: regenerated from the fake (`GRIDOPS_REGENERATE_FLEET_HEALTH_FIXTURE=1`).
- `docs/openapi/gridops-v1.json`: the `/fleet/health` 200 example gets the same fields, inserted in place in the file's hand formatting. The example now equals `fixture.json`.
- `docs/design/fleet-health.md`:
  - a row for the `io-pressure:<host>` live concern, with its rules, its thresholds and the measured data behind them;
  - the live-half paragraph now names `ioPressure` and `ioDisks`.
- `docs/fleet-agent.md`: a new "I/O pressure" section covering:
  - what the agent samples, and from which disks;
  - that it is Linux only;
  - its limitations;
  - where the values show and what the concern does;
  - that it is not the admission "Pressure";
  - the #331-style sentence: "Upgrade GridOps before its agents: an older GridOps refuses a sample from a newer agent."
- `CHANGELOG.md` (Unreleased):
  - Upgrading: server first, and migration 0061;
  - Added: I/O pressure on fleet machines.

## Design decisions

- **Scope cap considered, not applied.** The change touches more than 6 files across the protocol, schema, API, agent and UI. But it is one vertical feature that A reviewed and T tested as a unit, with interlocked tests: the shared query fixture, the oracle end-to-end test, and the HTTP test through the real agent. It is not a polish or sweep batch. A split would leave half of T's RED suite failing on the other half's contract.
- **The concern is one aggregate read.** The window condition is `samples ≥ 2`, `known = samples`, `MIN(full_avg300) ≥ 500`, the oldest sample at most 2 min after the window's start and the newest at most 2 min before `now`. It comes from one `COUNT/MIN/MAX` row on `host_samples_host_time_idx`, with the oracle's root-domain filter.
  - Alternative considered: fetching the rows and checking them in Rust. That reads more data for the same answer.
- **The busiest disk comes from the latest root measurement.** The concern's detail takes it from the read that already feeds `HostLiveStats`, so the concern and the machine detail always name the same disk. Ties go to the first disk in the agent's order, in both Rust (`rev().max_by_key`) and TypeScript.
- **Pressure reads all or nothing.** `ioPressure` is `null` unless all six columns are known, which is the oracle's rule. The agent sends the six values as one object, so a partial row only comes from a hand edit.
- **The PSI parser does not use floats.** It splits the kernel's `12.34` into a whole part and two decimals, so 100.00 reads exactly as 10000 and no rounding can push a value past the bound.
- **The reader's minimum interval is 5 s** (T allows more than 1 s and at most 10 s). An inventory refresh and the heartbeat that follows it build samples milliseconds apart, so the second one returns the first's rates. A disk whose counters went backwards, or that disappeared, is left out. The baseline then moves to the new reading, so that disk reports again after the next interval.
- **The disks are found once, when the supervisor is built.** This avoids a `stat` on every heartbeat. A workspace folder created after the agent starts is picked up on restart, which is documented as a hedge.
- **`with_disk_io` builder.** A's ruling 2 asks for an injection builder that mirrors `with_measurements`. No test needs one today, but it is also the escape hatch for a non-default Docker `data-root`.
- **The read types are shared, not copied.** `HostLiveStats` reuses `IoPressureReadV1` and `DiskIoReadV1` from `protocol::query` instead of declaring its own, and zod's `hostLiveStatsSchema` likewise reuses the query-contract schemas. This adds one `fleet_health → fleet::protocol::query` import inside `gridops-core` and one `fleet-health → fleet/query-contracts` import in the UI, where `fleet-health` already imports from `fleet`.
- **The fake fixture raises no `io-pressure` concern.** Its machines read under 5 %. Adding a fake concern would change the concern counts that existing UI tests pin. The walkthrough seed, set up by T, has the loaded machine for U.
- **Threshold data.** The brief's loaded host read 6–7 %. This pipeline host is busy (load average around 30) but healthy: it read 0.07 % now and averages 0.13 % over 19 days of uptime (`full total` divided by uptime). The figures are recorded in the design doc. The constants are T's oracle constants, so I made no change that would send T back.

## Reuse / extend-vs-new

There is no `survey.md`. Every A ruling is an extension of an existing object:
- `ObservedSample` and the existing `validate_shape` pair;
- `insert_samples`, the one writer;
- `latest_measurement`, `measurement_from_row` and `sample_rows`, the one read, feeding `MeasurementReadV1`, `SampleReadV1` and `HostLiveStats`;
- `collect_live`'s per-machine loop, for the concern;
- `probe::Measurement` and `Supervisor`, with a builder like `with_measurements`;
- `MachineDetail`'s Now section, with no new `data-health-section` slot;
- `MeasurementGroup`.

The new objects are the ones A named: the two wire structs, the two read structs, `DiskIoReader` and migration 0061. None of them parallels an existing object. There is no `RuntimeHelper` method, no helper-socket message, no child table and no change to retention.

## Architecture notes for A

- **Layers touched:**
  - core protocol (a wire contract change, additive and optional);
  - core schema (migration 0061);
  - the core registry, both writer and reader;
  - the core fleet_health type;
  - the API's live health;
  - the agent's probe and supervisor;
  - the UI schemas and two views.
- **Contract change:** two optional fields on `ObservedSample`. The protocol version is unchanged, and the server deploys first, as stated in the CHANGELOG and `fleet-agent.md`. The read DTOs gain two always-present fields.
- **Shared components changed:** `fleet-ui.tsx` gets three new exported helpers. No existing helper changed.
- **New intra-crate import:** `fleet_health::mod` imports `fleet::protocol::query::{DiskIoReadV1, IoPressureReadV1}`.
- **Finding 6 (scope):** `pressure_from`, `pressure_state`, admission, the headroom score and `fleet_host_hourly` are untouched. Names are `io_*` and "I/O pressure" throughout.

## Deviations from spec / wireframe

None. There is no wireframe: no new screen.

## Tier 1 self-check (incl. tests now GREEN)

Every command ran under the build env and the process guard.

```
cargo fmt --all -- --check                                   -> clean
cargo clippy --workspace --all-targets --locked --keep-going -- -D warnings -A clippy::unused_async_trait_impl
  -> the only error is in T's test file:
     error: use of `format!` to build up a string from an iterator
       --> crates/gridops-host-agent/tests/io_probe.rs:42:5     (clippy::format_collect; see "Tests that look wrong")
     No production code has a warning.

cargo test -p gridops-core --test fleet_io_pressure --test fleet_inventory --test fleet_query_contracts
  test a_sample_carries_io_pressure_and_disks_and_an_older_agents_sample_reserializes_byte_for_byte ... ok
  test io_values_are_basis_points_and_the_disk_list_is_short_and_unique_in_both_requests ... ok
  test host_samples_hold_io_pressure_in_basis_points_and_the_disks_as_a_json_array ... ok
  test shared_browser_query_responses_roundtrip_without_aliases_or_version_drift ... ok
  test query_text_and_tag_bounds_match_browser_unicode_rules ... ok
cargo test -p gridops-host-agent --test io_probe
  test the_io_pressure_file_reads_as_hundredths_of_a_percent ... ok
  test a_disk_busier_than_the_interval_reads_as_one_hundred_percent ... ok
  test a_disks_await_and_util_come_from_two_readings_and_only_from_the_disks_it_tracks ... ok
cargo test -p gridops-api --bin gridops-api -- io_pressure the_page_matches_the_oracle
  test fleet::health_live::tests::io_pressure_raises_no_concern_from_an_unknown_sample_or_a_short_window ... ok
  test fleet::health_live::tests::io_pressure_held_high_for_fifteen_minutes_raises_a_concern_and_a_calm_sample_clears_it ... ok
  test fleet::health_e2e_tests::the_page_matches_the_oracle_on_the_seeded_fleet ... ok
cargo test -p gridops-api --test fleet_http io_pressure
  test io_pressure::a_loaded_hosts_io_pressure_reaches_its_measurement_its_samples_and_fleet_health ... ok
  test io_pressure::the_agent_reports_the_hosts_io_pressure_and_the_disk_behind_docker ... ok   (ran for real here: PSI and sda)

npm run lint                       -> clean (exit 0)
npx vite build && npx tsc --noEmit -> exit 0
npx vitest run                     -> Test Files 75 passed (75); Tests 767 passed (767)
                                      (includes tests/fleet-health-363-io-pressure.test.ts (2) and the query-contract,
                                       fleet-query-api and placement-failures files T listed as failing)

cargo test --workspace --locked --no-fail-fast  -> 1633 passed, 3 failed:
  - fleet_schema::gitlab_upgrade_from_0046_keeps_the_fleet_graph_and_every_reference   } T's upgrade guards list every column a
  - fleet_schema::the_0048_rebuild_keeps_every_target_and_reference                    } migration appends: `host_samples: added
                                                                                          columns left: [("io_some_avg10_basis_points",
                                                                                          "INTEGER"), ...] right: []`. Test-only; see below.
  - fleet_http release_preflight::the_release_preflight_fails_a_token_that_cannot_operate_without_operating
      -> "database is locked" under the host's load (load average ~30); passes on rerun (4 passed, the module alone).
Reruns after the last edits:
  gridops-core lib 453 passed; fleet_io_pressure 2, fleet_inventory 3, fleet_query_contracts 2 passed;
  gridops-host-agent: every binary passes; one run hit a flake in playwright_cache::prepare_copies_no_browser_however_large_the_store
    (a stand-in-process test that does not touch the probe or the supervisor); the file then passed 3 of 3 runs (15 passed each);
  gridops-api bin `io_pressure the_page_matches_the_oracle health_` 42 passed; fleet_http io_pressure 2 passed.
```

The a11y Playwright suite (`npm run test:a11y`) was not run: it is Tier 3, owned by U and S. Its recorded fixtures carry `ioPressure: null` and `ioDisks: []`, which the new zod schemas accept.

## Evidence appendix

docs/handoffs/0363-io-pressure/evidence.md. It covers:
- the heartbeat digest, and the replay check that compares it;
- `latest_root_measurement` as the one read;
- `host_samples_host_time_idx`;
- the 15 s heartbeat;
- the rule that the page keeps the order of tied concerns.

## Tests that look wrong (for T)

- **`crates/gridops-core/tests/fleet_schema.rs`: two upgrade guards need migration 0061's columns.** `gitlab_upgrade_from_0046_keeps_the_fleet_graph_and_every_reference` and `the_0048_rebuild_keeps_every_target_and_reference` list every column a migration appends to an existing table. They fail with `host_samples: added columns left: [("io_some_avg10_basis_points", "INTEGER"), …, ("io_disks_json", "TEXT")] right: []`. T's RED handoff did not run `fleet_schema`. The fix is test-only and the same one #342 made for 0060. I applied it in a scratch copy outside the worktree (since removed), and `fleet_schema` then passed 17 of 17. I did not edit the file.
  1. `ADDED_BY_0050`: change the size from 6 to 7, and add an entry after `webhook_deliveries`:
     ```rust
     // 0061 (#363): a sample's I/O pressure and disks.
     (
         "host_samples",
         &[
             "io_some_avg10_basis_points INTEGER CHECK (io_some_avg10_basis_points BETWEEN 0 AND 10000)",
             "io_some_avg60_basis_points INTEGER CHECK (io_some_avg60_basis_points BETWEEN 0 AND 10000)",
             "io_some_avg300_basis_points INTEGER CHECK (io_some_avg300_basis_points BETWEEN 0 AND 10000)",
             "io_full_avg10_basis_points INTEGER CHECK (io_full_avg10_basis_points BETWEEN 0 AND 10000)",
             "io_full_avg60_basis_points INTEGER CHECK (io_full_avg60_basis_points BETWEEN 0 AND 10000)",
             "io_full_avg300_basis_points INTEGER CHECK (io_full_avg300_basis_points BETWEEN 0 AND 10000)",
             "io_disks_json TEXT CHECK (io_disks_json IS NULL OR (json_valid(io_disks_json) AND json_type(io_disks_json) = 'array'))",
         ],
     ),
     ```
  2. `FLEET_ADDED_COLUMNS` (not `LEGACY_ADDED_COLUMNS`, whose old schema has no `host_samples`), after `webhook_deliveries`: `("host_samples", &[("io_some_avg10_basis_points", "INTEGER", None), …the other five PSI columns…, ("io_disks_json", "TEXT", None)])`, with the comment `// 0061 (#363): no I/O reading for any existing sample.`
  3. Add the same `host_samples` entry to the inline added-columns list in `the_0048_rebuild_keeps_every_target_and_reference`, after its `webhook_deliveries` entry (about line 1575).

  Then run `cargo fmt`. Each `ADD COLUMN` in 0061 is one line, so each clause is the stored text exactly.
- `crates/gridops-host-agent/tests/io_probe.rs:42`: `lines.iter().map(|line| format!("   {line}\n")).collect()` fails `cargo clippy --all-targets -D warnings` with `clippy::format_collect`. It was hidden at RED because `io_probe` did not compile. The fix is test-only, for example `fold` with `write!`, or `lines.iter().map(|line| ["   ", line, "\n"].concat()).collect()`. The tests pass; only the lint fails.

## Known issues

- **Disks that are not reported:**
  - a Docker daemon with a non-default `data-root`;
  - a workspace or Docker folder on a filesystem that is not a block device (btrfs subvolumes, overlay, tmpfs).

  This is documented in `fleet-agent.md`. A ruling 2 allowed it as a documented limitation. Reading `DockerRootDir` would take the `docker info` probe, and in socket-helper mode that path goes through the helper.
- **Disk lookup timing:** the disks are looked up when the supervisor is built, so a workspace folder created later is picked up only after a restart.
- **Machines page:** the `MeasurementGroup` rows have no unit test. T flagged this, and U walks them from the walkthrough seed.

## Files changed

- CHANGELOG.md
- crates/gridops-api/src/fleet/health_live.rs (production part only; T's tests in its `mod tests` are unchanged)
- crates/gridops-core/src/fleet/protocol/inventory.rs
- crates/gridops-core/src/fleet/protocol/primitives.rs
- crates/gridops-core/src/fleet/protocol/query.rs
- crates/gridops-core/src/fleet/registry/inventory.rs
- crates/gridops-core/src/fleet/registry/queries.rs
- crates/gridops-core/src/fleet_health/fake.rs
- crates/gridops-core/src/fleet_health/mod.rs
- crates/gridops-host-agent/src/probe.rs (production part only; T's `mod tests` is unchanged)
- crates/gridops-host-agent/src/supervisor.rs
- docs/design/fleet-health.md
- docs/fleet-agent.md
- docs/openapi/gridops-v1.json
- migrations/0061_host_samples_io_pressure.sql (new)
- src/features/fleet-health/fixture.json (regenerated)
- src/features/fleet-health/machine-detail.tsx
- src/features/fleet-health/types.ts
- src/features/fleet/fleet-ui.tsx
- src/features/fleet/query-contracts.ts
- src/routes/_app/fleet.machines.$hostId.tsx
