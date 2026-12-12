# Handoff-T-red: Phase 4 - Host I/O pressure and disk latency in host samples and fleet health (#363, copy of gridops#352)

**Date:** 2026-12-12
**Branch:** ab/352-in-session (brief commit 7ce961d, A verdict be9c714, code base b1972f3)
**Brief / wireframe reviewed:**
- docs/handoffs/0363-io-pressure/brief.md
- docs/handoffs/0363-io-pressure/handoff-A.md (rulings 1 to 5, findings 6 and 7)
- No wireframe: no new screen. The rows go into two existing views (A finding 4).

## A precondition

Confirmed: A returned PASS on the plan (Phase 3, commit be9c714).

## Contract choices T pinned where the brief and A leave a name open

F implements against these. If F needs a different name, unit or seam, F tells O and T changes the tests. F does not edit them.

1. **Wire form** (ruling 1). `ObservedSample` gains two fields:
   - `io_pressure`: an object of six integers in hundredths of a percent (0 to 10 000): `some_avg10_basis_points`, `some_avg60_basis_points`, `some_avg300_basis_points`, `full_avg10_basis_points`, `full_avg60_basis_points`, `full_avg300_basis_points`;
   - `io_disks`: a list of `{device, await_micros, util_basis_points}`. `await_micros` may be null, because a disk with no completed I/O has no await.

   Both fields are **left out when unknown**: no `null` and no `[]` on the wire. That keeps an older agent's sample byte for byte. A sample may name **at most 8 disks**, and no device twice. Values over 10 000, and a negative await, are refused. Both requests refuse these for their values, never only because a field is unknown. The tests build every request from JSON, so they compile on today's types.
2. **Storage** (ruling 3). Six nullable `INTEGER` columns on `host_samples`, `io_{some,full}_avg{10,60,300}_basis_points`, each with a CHECK of 0 to 10 000. One nullable `io_disks_json TEXT` column, which must be NULL or a JSON array. Its elements use the wire keys (`device`, `await_micros`, `util_basis_points`). The live and end-to-end tests write these columns with SQL.
3. **Read** (ruling 4). `MeasurementReadV1`, `SampleReadV1` and `HostLiveStats` gain the same two fields, and they are **always present**:
   - `ioPressure`: an object `{someAvg10BasisPoints, …, fullAvg300BasisPoints}`, or `null`;
   - `ioDisks`: a list `[{device, awaitMicros, utilBasisPoints}]`, or `[]`. `awaitMicros` may be null.

   `HostLiveStats` takes them from the latest root measurement, the read `latestRootMeasurement` uses. The shared fixture `tests/fixtures/fleet-query-contracts.json` pins the exact JSON for Rust (round trip) and zod (strict parse).
4. **Concern** (ruling 5). The key is `io-pressure:<host id>`, with subject `Host(id)`, severity **warning** and `since` **null**.
   - **Position:** push it in `collect_live`'s per-machine loop after the `disk:` concern and before `uncertain:`. The page keeps the order of ties, so the oracle has to match it.
   - **Text:** the title or the detail names the machine. The detail names the **busiest disk by util** in the newest sample.
   - **When it is raised:** look at the root samples with `observed_at` in `[now − 15 min, now]`. There must be at least 2 of them. The oldest must be at most 2 min after the window's start, and the newest at most 2 min before `now`. Every sample must have a non-NULL `io_full_avg300_basis_points` of **≥ 500** (5.00 %).

   `scripts/fleet-health-oracle.py` encodes these constants as `IO_WINDOW`, `IO_COVER_SLACK` and `IO_FULL_AVG300_HIGH`. If F chooses other numbers, T changes the oracle.
5. **Agent pure functions** (ruling 2). These live in `gridops_host_agent::probe`:
   - `parse_io_pressure(&str) -> Option<T>`;
   - `DiskIoReader::new(Vec<String>)` (the whole-disk device names to track);
   - `DiskIoReader::read(&mut self, std::time::Instant, &str /* /proc/diskstats */) -> Vec<T>`.

   The tests compare the values as JSON, so `T` can be any type that serializes like the wire objects (for example `ObservedIoPressure` and `ObservedDiskIo`). The reader's rules:
   - await = Δ(read ms + write ms) / Δ(reads + writes completed), in µs;
   - util = Δ(ms doing I/O) / Δ(elapsed), in basis points, clamped to 10 000;
   - the minimum interval is more than 1 s and at most 10 s (A's example is 5 s);
   - the first reading gives `[]`;
   - a disk whose counters went backwards, or that is gone, is left out;
   - partitions and untracked disks are ignored.
6. **Supervisor wiring.** The real agent with nothing injected reports the host's PSI. It also reports the whole disk behind Docker's default data root (`/var/lib/docker`): a partition reports its disk. No test pins the name of an injection builder (such as `with_disk_io`), so F may add one or not.
7. **UI.** The fleet health machine detail's "Now" section has an element `[data-testid="live-io-pressure"]`:
   - **With values:** its text contains "I/O pressure", `full avg300` as a percentage (`6.5`), the busiest disk's name (`nvme0n1`) and its util (`78`).
   - **With `ioPressure: null`:** it still shows the line, with "unknown" and no "N %".
   - **Never** a bare "Pressure" in the section (A finding 6).

## Tests authored

| # | Test | Pins (brief / A) | Tier, and why |
|---|---|---|---|
| 1 | `gridops-core tests/fleet_io_pressure.rs::a_sample_carries_io_pressure_and_disks_and_an_older_agents_sample_reserializes_byte_for_byte` | **Ruling 1, server-first order.**<ul><li>A newer agent's sample round-trips exactly in the heartbeat and in the inventory.</li><li>An older agent's heartbeat re-serializes to the same bytes, which protects the replay digest.</li><li>A newer agent with nothing to say sends the older shape.</li></ul> | unit, protocol. Serde is the cheapest tier for the wire contract. |
| 2 | `…::io_values_are_basis_points_and_the_disk_list_is_short_and_unique_in_both_requests` | **Ruling 1 bounds, one shared check.**<ul><li>10 000 and 8 disks are accepted.</li><li>10 001 (PSI or util), 9 disks, a disk named twice and a negative await are refused by both requests, for their values.</li></ul> | unit, protocol |
| 3 | `gridops-core tests/fleet_inventory.rs::host_samples_hold_io_pressure_in_basis_points_and_the_disks_as_a_json_array` | **Ruling 3.**<ul><li>The seven nullable columns exist.</li><li>The CHECKs accept 0, 650, 10 000 and NULL, and refuse −1 and 10 001.</li><li>`io_disks_json` accepts `[]`, an array and NULL, and refuses non-JSON and an object.</li></ul> | schema, direct SQL. Only the schema shows CHECKs. |
| 4 | `tests/fixtures/fleet-query-contracts.json` (shared fixture), read by `gridops-core tests/fleet_query_contracts.rs` (2 tests) and `tests/fleet-query-contracts.test.ts` (3 tests, plus `fleet-query-api.test.ts` and `placement-failures.test.ts`, which load it) | **Ruling 4: the read shape in Rust and zod alike.**<ul><li>The host's `latestRootMeasurement` and the newest sample carry values, including a disk whose `awaitMicros` is null.</li><li>Two older samples carry `null` and `[]`.</li></ul> | contract fixture. This is the project's existing Rust/zod parity mechanism, so no new test is needed. |
| 5 | `gridops-host-agent tests/io_probe.rs::the_io_pressure_file_reads_as_hundredths_of_a_percent` | **Ruling 2, PSI parser.**<ul><li>12.34 % reads as 1234, and 100.00 % as 10000.</li><li>An idle host reads 0, which is known.</li><li>Empty or garbled text reads as unknown (null).</li></ul> | unit, pure function on fixture text |
| 6 | `…::a_disks_await_and_util_come_from_two_readings_and_only_from_the_disks_it_tracks` | **Ruling 2, the delta reader.**<ul><li>The first reading gives `[]`.</li><li>10 s later: sda reads 13 000 µs and 7 800 bp. An idle nvme reads util 0 and no await. The partition and the untracked disk are not reported.</li><li>A reading 1 s later gives the last rates and keeps the baseline: the reading at 20 s gives 3 000 µs and 3 000 bp, where an implementation that moved the baseline would give 2 722 µs and 2 222 bp.</li><li>A counter that went backwards, or a disk that is gone, gives no rates.</li></ul> | unit, pure function on fixture text |
| 7 | `…::a_disk_busier_than_the_interval_reads_as_one_hundred_percent` | **Ruling 2:** util is clamped to 10 000. | unit |
| 8 | `gridops-api fleet::health_live::tests::io_pressure_held_high_for_fifteen_minutes_raises_a_concern_and_a_calm_sample_clears_it` | **Brief "a test raises and clears the concern", ruling 5, ruling 4 (`HostLiveStats`).**<ul><li>A full window at ≥ 5 % (one sample exactly 500) raises exactly one `io-pressure:<host-i>` on host-i, naming host-i and `nvme0n1` (the busiest by util, listed second), not `sda`.</li><li>host-i's live stats carry the newest sample's `ioPressure` and `ioDisks`.</li><li>Host-J, whose agent reports no I/O, reads `null` and `[]`.</li><li>A newest sample at 499 clears the concern.</li></ul> | service: `collect_live` over the real schema. A suggested this level, next to the disk-alarm tests. |
| 9 | `…::io_pressure_raises_no_concern_from_an_unknown_sample_or_a_short_window` | **Ruling 5:** NULL never counts as high, and the window must be covered. A full window with one NULL sample raises nothing, and neither do 5 minutes of high samples or a single high sample. | service. This is a guard: it fails only against an implementation that ignores these rules (see the mutation check below). |
| 10 | `gridops-api fleet::health_e2e_tests::the_page_matches_the_oracle_on_the_seeded_fleet` (extended), plus `scripts/fleet-health-oracle.py` | **Finding 7, the lockstep.**<ul><li>`io_load` makes host-i loaded (6.50 % in every sample, so it gets the concern) and host-c calm (0.40 %). The other machines' agents report no I/O.</li><li>`ioPressure` and `ioDisks` join the live fields compared by name.</li><li>The oracle computes the live I/O fields and the concern from the raw tables.</li><li>Checked by hand: exactly one `io-pressure:` key (host-i), host-i's live `fullAvg300BasisPoints` is 650, and Host-J's `ioPressure` is null.</li><li>`seed_for_walkthrough` gets the same load, so U sees a loaded machine.</li></ul> | end to end against the independent oracle (the existing #204 mechanism). |
| 11 | `gridops-api tests/fleet_http/io_pressure.rs::a_loaded_hosts_io_pressure_reaches_its_measurement_its_samples_and_fleet_health` | **Done when: "A loaded host shows its I/O pressure in fleet health". Rulings 1, 3, 4 and finding 6, through the real API binary.**<ul><li>An older agent's inventory reads `ioPressure: null` and `ioDisks: []`.</li><li>A newer agent's heartbeat is accepted, and resending it gets the same receipt, so the digest is stable.</li><li>`/fleet/hosts/{id}`, `/fleet/hosts/{id}/samples` and `/fleet/health` all show the values. The older sample still reads `null` and `[]`.</li><li>`pressure_state` stays `normal`.</li></ul> | e2e over HTTP with raw agent JSON. Only this tier shows the one writer and the one read feeding all three routes. |
| 12 | `…::the_agent_reports_the_hosts_io_pressure_and_the_disk_behind_docker` (Linux only) | **Ruling 2 wiring.**<ul><li>The real `Supervisor`, with no injection, reports a six-value `ioPressure` when `/proc/pressure/io` is readable.</li><li>Within 30 s it reports the whole disk behind `/var/lib/docker`, which the test resolves itself through `st_dev`, `/sys/dev/block` and `partition`.</li><li>Every device appears once, and every util is ≤ 10 000.</li><li>A host with neither PSI nor a block-device Docker root skips the test and prints a note.</li></ul> | e2e with the real agent. It is the only test of the supervisor wiring, the device lookup and the reader's interval in real time. On the pipeline host, Docker's root is `sda1`, so the test expects `sda`. |
| 13 | `tests/fleet-health-363-io-pressure.test.ts` (2 tests) | **Ruling 4 UI, finding 6.**<ul><li>With values, the Now section's `live-io-pressure` line shows "I/O pressure", 6.5, nvme0n1 and 78.</li><li>With `null`, the line shows "unknown" and no percentage.</li><li>The section never says a bare "Pressure".</li></ul> | jsdom component test, the pattern of `fleet-health-253-live.test.ts`. The fields are added with `Object.assign`, so the file type-checks before and after the change. |

**Fixtures made type-agnostic (test-owned; this changes no behaviour).** Adding the fields would break four struct literals of `ObservedSample` in test modules. T rebuilt them from the wire form, through a `bare_sample` helper in `inventory_tests.rs`:
- `inventory_tests.rs` (×2);
- `inventory_regression_tests.rs`;
- `query_approval_tests.rs`.

T also added `..Default::default()` to the two `Measurement` literals: `probe.rs`'s test module, and `fleet_http/placement.rs::supervisor`. Each has `#[allow(clippy::needless_update, reason = …)]` until the fields exist. **F needs no test edit for the new fields.**

**Recorded API fixtures.** T added `ioPressure: null` and `ioDisks: []` to `tests/a11y/api-fixtures.json`: to every recorded measurement (9) and every fleet health `live` object (18). This is what the server will send for these older-agent samples. Until zod knows the fields, the a11y Playwright suite fails on them for the same reason as #4. T did not run it in this phase.

**Not covered here, on purpose:**
- **The Machines page `MeasurementGroup` rows.** No existing unit test renders that route. U walks it, from the walkthrough seed. This is a coverage hole, and U is told of it.
- **The lockstep items F owns** (A finding 7): `fleet_health::fake`, the regenerated `src/features/fleet-health/fixture.json`, the OpenAPI example and `hostLiveStatsSchema` / `fleetMeasurementSchema`. The existing contract tests catch drift between them once F adds the fields.
- **Docs** (`docs/design/fleet-health.md`, `docs/fleet-agent.md`) and the PR's deploy-order sentence. Phase 6 checks these by review.

## RED confirmation

**Commands.** Each ran under the build env and the process guard, on be9c714 plus these test files:
- `cargo fmt --all -- --check`: clean.
- `cargo clippy --workspace --all-targets --locked --keep-going -- -D warnings -A clippy::unused_async_trait_impl`: the **only** error is `io_probe`'s `unresolved imports gridops_host_agent::probe::DiskIoReader, parse_io_pressure`. Every other test binary compiles warning-free.
- `npm run lint`: clean. `tsc --noEmit`, after `vite build` generated the route tree: clean.
- `cargo test -p gridops-core --locked --lib`: 453 passed, 0 failed. The type-agnostic fixtures still pass.
- `cargo test -p gridops-core --locked --test fleet_io_pressure`: 0 passed, 2 failed (#1, #2).
- `cargo test -p gridops-core --locked --test fleet_inventory`: 2 passed, 1 failed (#3).
- `cargo test -p gridops-core --locked --test fleet_query_contracts`: 0 passed, 2 failed (#4).
- `cargo test -p gridops-host-agent --locked --test io_probe`: does not compile (#5 to #7; see the behavioural RED below).
- `cargo test -p gridops-api --locked --bin gridops-api -- io_pressure the_page_matches_the_oracle`: 3 failed (#8 to #10).
- `cargo test -p gridops-api --locked --test fleet_http io_pressure`: 2 failed (#11, #12).
- `npx vitest run`: 6 failed, 752 passed. The failures are #13 (2), the query contract tests (3) and `fleet-query-api` (1). `placement-failures.test.ts` fails at load.
- Regression runs of the rest: see "Other suites (regression)" below.

**Failure output on today's code:**

```
#1 #2  Error: the heartbeat refused {...} unknown field `io_disks`, expected one of `domain_local_key`, ..., `uptime_seconds`
#3     fleet_inventory.rs:207  host_samples has no nullable INTEGER column io_some_avg10_basis_points: [("id", ...), ..., ("control_plane_incarnation","TEXT",0)]
#4     Rust: Error: unknown field `ioDisks`, expected one of `observedAt`, ..., `uptimeSeconds`
       zod:  ZodError "Unrecognized keys: \"ioPressure\", \"ioDisks\""
#5-#7  error[E0432]: unresolved imports `gridops_host_agent::probe::DiskIoReader`, `gridops_host_agent::probe::parse_io_pressure`
#8 #9 #10  Error: (code: 1) no such column: io_some_avg10_basis_points      (setup step)
#11    io_pressure.rs:105  {"coverage":"partial",...,"uptimeSeconds":50}  left: Null  right: Array []   (an older sample's ioDisks)
#12    Error: timed out waiting for the agent's I/O readings (30 s)
#13    AssertionError: an I/O pressure line in the Now section: expected undefined to be defined   (both tests)
```

**Behavioural RED (stub copy in the stage temp dir, since removed).** A missing name or column shows only that the contract is absent. To show that each test fails on its behaviour, T ran the same tests on a scratch copy of the tree that has the **interface** and no behaviour:
- migration `0061` with the seven columns and their CHECKs;
- the `BasisPoints` alias;
- `ObservedIoPressure` and `ObservedDiskIo` on `ObservedSample` (skipped when empty, no count or duplicate check);
- the read types' fields, always `null` and `[]`;
- `HostLiveStats`' fields, always `null` and `[]`;
- a `parse_io_pressure` that returns `None`, and a `DiskIoReader` that returns `[]`.

Results:

```
#1, #3, #4   pass (they pin exactly that interface: the contract is the behaviour)
#2   fleet_io_pressure.rs:110  the heartbeat accepted nine disks
#5   io_probe.rs:73   left: Null  right: Object {"full_avg10_basis_points": 678, ...}
#6   io_probe.rs:129  left: []  right: ["nvme0n1", "sda"]
#7   io_probe.rs:183  left: None  right: Some(Number(10000))
#8   Error: one io-pressure concern, on host-i: []
#9   pass (guard; see the mutation check)
#10  1h at NOW_A: the API and the oracle disagree:
     host-i.live.ioPressure: API null != oracle {"fullAvg10BasisPoints":700,...}
     host-i.live.ioDisks: API [] != oracle [{"awaitMicros":2000,"device":"sda",...},...]   (and host-c, and the concern list)
#11  latestRootMeasurement {"ioDisks":[],"ioPressure":null,...}  left: Null  right: Object {...}
     (after the older-agent half and the heartbeat replay passed)
#12  Error: timed out waiting for the agent's I/O readings (30 s)
```

**Checking that the tests can pass.** These steps also ran on the scratch copy only.
- T added minimal behaviour: the shared per-sample check (≤ 8, unique), the writes in `insert_samples`, the reads in `measurement_from_row` and `sample_rows`, `HostLiveStats` taken from the latest measurement, the windowed concern in `collect_live` (oracle constants, pushed after `disk:`), and a simple PSI parser and diskstats reader (5 s minimum interval).
- Then #1 to #11 all pass, and #10 matches the oracle at NOW_A and at NOW_B.
- That shows the hand-computed numbers in #6 and #7 (13 000 / 7 800, then 3 000 / 3 000) and the oracle's live stats and concern are consistent.
- One fix came out of this probe. #11 read `/fleet/health` twice, and the API caches the page for 30 s. It now reads the page once, after the loaded heartbeat. The older-agent `null` and `[]` on that page are covered by #8.
- #12 needs the supervisor wiring, so it was not probed past its setup. The disk it expects was checked by hand on the pipeline host: `/var/lib/docker` is on dev 8:1, which is `sda1`, so the whole disk is `sda`.

**Mutation checks on the probe implementation.** Each test still fails when the behaviour it pins is removed:
- Dropping `skip_serializing_if` from `io_pressure` fails #1: the older heartbeat no longer re-serializes byte for byte.
- Letting an early reading move the baseline fails #6: `left: {"await_micros":5500,"util_basis_points":10000}`, `right: {13000, 7800}`.
- Raising the concern on the newest sample alone, with no coverage or NULL rule, fails #9.


## Ready for F

RED is valid. F may implement against these tests.

Notes for F:
- **What compiles today.** Every test binary but `gridops-host-agent`'s `io_probe` compiles on today's code. `io_probe` compiles once `probe::parse_io_pressure` and `probe::DiskIoReader::{new, read}` exist (contract choice 5).
- **The wire.** Both I/O fields need `#[serde(default, skip_serializing_if = …)]`, or #1 fails on the byte-identity check. The ≤ 8 and unique-device checks belong in the one per-sample check that both `validate_shape` call. #2 checks both requests.
- **The read types.** They always serialize `ioPressure` (null when unknown) and `ioDisks` (`[]` when none). The shared fixture round-trips exactly. zod needs `.nullable()` for `ioPressure` and an array for `ioDisks`, both required, plus a nullable `awaitMicros`.
- **The concern.** Push it after the `disk:` concern, with `since: None`, severity warning and the oracle's window rules (contract choice 4). The oracle and #8 and #9 encode them. If F chooses other thresholds from the measured data, tell O, and T changes the oracle and the tests.
- **The reader.** Its minimum interval must be more than 1 s and at most 10 s (#6). Its first reading gives `[]`. A disk with no I/O in the interval reports util 0 and no await.
- **#12.** It needs the default `Supervisor` to read `/proc/pressure/io` and the disk behind `/var/lib/docker` on Linux, with no injection. A heartbeat at least the minimum interval after the first reading must carry the disk, within 30 s.
- **The lockstep F owns.** Regenerate `src/features/fleet-health/fixture.json` from `fleet_health::fake` with the two new `HostLiveStats` fields, and update the OpenAPI example and `hostLiveStatsSchema` (A finding 7). T has updated the oracle, the end-to-end field list, the shared query fixture and the recorded a11y fixtures.
- **The UI.** #13 needs `data-testid="live-io-pressure"` in the Now section, as in contract choice 7.

## Other suites (regression)

These ran on be9c714 plus the tests, to show that the fixture changes break nothing else:
- **`cargo test -p gridops-core --locked --lib`:** 453 passed.
- **`cargo test -p gridops-host-agent --locked --lib --bins --test dispatch --test docker_runtime --test version`:** every binary passes. The lib has 39, including `probe`'s test with its `..Measurement::default()`.
- **`cargo test -p gridops-api --locked --bin gridops-api`:** 204 passed. The only failures are #8, #9 and #10.
- **`cargo test -p gridops-api --locked --test fleet_http`:** 176 passed. The failures are #11, #12 and `token_access::the_quiet_period_for_a_token_retire_is_configurable`. That last test passes when run alone (1 passed). It is a timing test that failed under the load of the parallel run, and it is unrelated: neither `placement.rs`'s `..Default::default()` nor the new module touches it.
- **`npx vitest run`:** 752 passed. The 6 failures and the one file that fails at load are listed above, all on `ioPressure` and `ioDisks`.
- **Not run in this phase:** the a11y Playwright suite (`npm run test:a11y`). Until zod knows the fields, its recorded fixtures fail for the same reason as #4.
