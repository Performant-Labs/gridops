# Handoff-T-red: Phase 4 - #362 host I/O pressure and disk latency (A/B copy of gridops#352)

**Date:** 2026-12-12
**Branch:** ab/352-single-review (head c9159d3)
**Brief / wireframe reviewed:** `docs/handoffs/0362-io-pressure/brief.md` (= gridops#352). Wireframe: none. The brief gives no layout; the UI half is pinned only by the text the "Now" detail must show (below).

## A precondition

There is no `handoff-A.md` in this run's handoff directory. This rigor runs no Phase 3 plan review (the branch is the single-review arm of the A/B), so there is no A verdict to confirm. The brief is thin, and no A finding fixes a contract. So **this handoff is the contract**: names, wire shape, units, the concern rule and its thresholds. F implements against it. A contract change goes back through T.

## The contract these tests fix (F implements against it)

**Wire (agent to server), `ObservedSample.io`.** Optional. It is absent when the agent measured no I/O, which is how an older agent's sample looks.

```json
"io": {
  "pressure": {"some": {"avg10": 2310, "avg60": 1875, "avg300": 1420},
               "full": {"avg10": 812,  "avg60": 701,  "avg300": 650}},
  "disks": [{"device": "nvme0n1", "await_micros": 13400, "util_hundredths": 7900},
            {"device": "sda", "await_micros": null, "util_hundredths": 0}]
}
```

- The PSI averages and `util_hundredths` are hundredths of a percent, so 0 to 10000. `/proc` prints two decimals, so nothing is lost.
- `await_micros` is the interval's I/O time divided by the I/Os completed in it, in µs (iostat's `await`). It is `null` when no I/O completed.
- `pressure` is `null` where the kernel exposes no PSI.
- `device` is the kernel block device name, a non-empty `UpstreamText`.
- The server rejects any of these: a value over 10000, an empty device name, or 65 disks in one sample (any cap of 64 or less satisfies the test).
- **Server-first:** the server accepts a sample with no `io`, and a sample with no `io` **serializes with no `io` key**: no `"io": null`. An older server denies unknown fields, and the inventory digest serializes the samples (`canonical_inventory_bytes`). New agents still need the server deployed first: the CHANGELOG Upgrading entry and the PR body's deploy section are F's and O's (not tested).

**Browser, camelCase.** `HostReadV1.latestRootMeasurement.io` (machine view) and fleet health `hosts[].live.io` (`HostLiveStats.io`):

```json
{"pressure": {"some": {...}, "full": {...}} | null,
 "disks": [{"device", "awaitMicros", "utilHundredths"}]}
```

Both are **always present**, and `null` when the newest root sample has no I/O. Disks keep the agent's order. `SampleReadV1` is not pinned.

**Agent parsers** (`gridops-host-agent/src/probe.rs`, called from the in-crate tests, so they can stay private):

- `io_pressure(text: &str) -> Option<T: Serialize>`: the `/proc/pressure/io` text. It returns `None` unless both the `some` and the `full` line parse.
- `disk_io(device: &str, before: &str, after: &str, elapsed_millis: u64) -> Option<T: Serialize>`: two `/proc/diskstats` readings.
  - It matches the device name exactly; a partition is not its disk.
  - It reads the 11-field format too.
  - util is Δ`io_ticks` / elapsed, **clamped to 10000**.
  - It returns `None` when the device is missing, `elapsed_millis` is 0, or the counters went backwards.
  - The tests serialize the return value, so its type and field names are F's to choose, as long as the JSON matches.
- `measure()` and `root_sample(observed_at, Measurement)` keep their signatures. On a Linux host with PSI, `root_sample(_, measure())` carries `io.pressure`.
- Where the agent keeps the previous diskstats reading, and how it finds the disks behind Docker's data root and the runner workspaces, is F's to choose. That part has no unit test (see Hedged).

**The concern.**
- Key `io-pressure:<host id>`, severity `warning`, subject `{"kind":"host","id":<host id>}`.
- It is raised while the unbroken run of the host's newest samples with `full avg300 >= 500` (5.00%, inclusive), ordered by `observed_at` as `host-offline` reads them, began **15 minutes or more** before now.
- A newest sample under 500 clears it. So does a run that a sample under 500 broke, or a run that began under 15 minutes ago.
- The title or detail names the host and the **busiest disk** (highest `util`) of the newest sample.
- The link is an app path containing the host id. `since` is when the run began (between the run's first sample and now − 15 min).
- The thresholds are the brief's: the loaded host measured 6–7%. They go in `docs/design/fleet-health.md`'s live-concern table (S checks the docs; not tested).

**Mechanical edits F may make to test-support or test files** (T-green checks that they are only these): add `io: None` (or the field's empty value) to existing `ObservedSample` and `HostLiveStats` struct literals; these are in `fleet/registry/inventory_tests.rs`, `inventory_regression_tests.rs`, `query_approval_tests.rs` and `fleet_health/fake.rs`. Also regenerate `src/features/fleet-health/fixture.json` with fake.rs's ignored writer. No other test edits. `scripts/fleet-health-oracle.py` needs no change: the e2e seed sends no `io`, so it raises no `io-pressure` concern.

## Tests authored

| Test | File | Pins | Tier, and why |
|---|---|---|---|
| `a_sample_with_io_pressure_and_disk_latency_is_accepted_and_keeps_every_value` | `crates/gridops-core/tests/fleet_io_pressure.rs:85` | AC1 wire. A heartbeat whose sample has `io` is accepted and round-trips exactly. So do `pressure: null` with disks, and pressure with `disks: []`. | Unit, JSON only, so it pins the wire and not the Rust types. |
| `a_sample_without_io_is_accepted_and_serializes_without_an_io_key` | same, l.112 | Server-first and digest stability. **Guard**: green today by design. It fails if F accepts `io` but serializes `"io": null` for every sample. | Unit. |
| `io_values_outside_their_range_are_rejected` | same, l.129 | Data integrity at the wire. 10000 is accepted. A value of 10001 in `full` or `some`, a util of 10001, an empty device and 65 disks are each rejected. | Unit. It first asserts that the boundary body is accepted, so today's blanket rejection can't pass it. |
| `io_pressure_reads_both_lines_of_proc_pressure_io_in_hundredths_of_a_percent` | `crates/gridops-host-agent/src/probe.rs:368` | AC1 agent. Both lines are read in hundredths, including 100.00 → 10000 and 0.04 → 4. An empty file, `some` only, a bad number, or not a PSI file gives `None`, never zero. | In-crate unit test of a pure parser. |
| `disk_io_derives_await_and_util_from_two_diskstats_readings` | same, l.424 | AC1 agent. `nvme0n1`: 1,000 I/Os over 13,400 ms gives 13400 µs, and 7,900 ms busy out of 10,000 gives 7900; its partition's counters are ignored. An idle 11-field `sda` gives `null` and 0. A `vdb` busy 10,050 ms of 10,000 is clamped to 10000. | Unit. |
| `disk_io_reports_nothing_it_cannot_measure` | same, l.449 | A missing device, an empty second reading, 0 ms elapsed, or counters that went backwards give `None`. Control: the same call in order gives `Some`. | Unit. |
| `a_linux_hosts_root_sample_carries_its_io_pressure` | same, l.466 (Linux only) | Wiring through the existing `measure()` and `root_sample()`. Whether PSI exists is read independently of the parser: with PSI, each average in `io.pressure` is a number up to 10000; without it, pressure is null. | Live on the host: the one test that reaches `/proc`. |
| `a_loaded_hosts_io_reaches_the_machine_view_and_fleet_health` | `crates/gridops-api/tests/fleet_http/io_pressure.rs:226` | **Done-when 1** and AC2. A real agent session's heartbeat with `io` reaches `GET /hosts/{id}` `latestRootMeasurement.io` and `GET /health` `hosts[].live.io` in browser form. An older agent's sample (no `io`) is accepted and reads `io: null` in both. | Integration through the real API binary: protocol, storage, read model and concern all in one path, with no storage schema pinned. |
| `io_pressure_high_for_15_minutes_raises_a_concern_and_a_calm_sample_clears_it` | same, l.268 | **Done-when 2.** Samples at −16, −12 (exactly 500), −8, −4 and −0.5 min raise exactly one `io-pressure:<id>`. It is a warning about the host, names `io-saturated` and `nvme0n1`, links to the host, and its `since` falls in [first sample, now − 15 min]. A sample at now with 120 clears it, and live `io` shows 120. | Integration. The second read uses window `7d`, because the response is cached 30 s per window and its live part is recomputed on each read. |
| `io_pressure_high_for_under_15_minutes_or_broken_by_a_dip_raises_no_concern` | same, l.362 | Not sustained. `io-short` (low at −16) and `io-dip` (499 at −8, which also pins the threshold from below) raise nothing. Control: `io-sustained` raises, so an empty list can't pass. | Integration. |
| `machine detail — I/O now › shows the loaded machine's I/O pressure and each disk's await and utilisation` | `tests/fleet-health-362-io.test.ts` | AC2 in fleet health. The fixture with `live.io` added parses through `fleetHealthSchema`, and host-i's "Now" section shows "I/O pressure", 6.5 %, `nvme0n1`, 13.4 ms, 79 % and `sda`. | jsdom component test, the house style (`fleet-health-202-detail.test.ts`). |

**Test data changed:**

- **`tests/fixtures/fleet-query-contracts.json`:** `hostResults[0].item.latestRootMeasurement` gains the loaded `io`. Rust parity (`fleet_query_contracts.rs`, both tests) and the browser `fleet-query-contracts.test.ts` therefore pin the camelCase shape of `MeasurementReadV1`. `fleet-query-api.test.ts` and `placement-failures.test.ts` import the same fixture, so they fail today on the same unknown key.
- **`tests/a11y/api-fixtures.json`:** `"io": null` is added to the 8 recorded `latestRootMeasurement`s and the 18 fleet-health host `live` objects. This is the "always present" contract. It breaks the mocked Playwright a11y run until the browser schemas have `io` (I did not run it).
- **`crates/gridops-api/tests/fleet_http.rs`:** one `mod io_pressure;` line.

## RED confirmation

Every command ran under the run's build env and process guard. `cargo fmt --all -- --check` is clean. `cargo clippy -p gridops-core -p gridops-api --tests --locked -- -D warnings -A clippy::unused_async_trait_impl` is clean. eslint is clean on the new TS file. `tsc --noEmit` reports no error in the new or changed tests; its 81 errors come from the route tree, which is not generated in a fresh checkout.

**1. Runtime RED in the worktree (core, API, browser):**

```
cargo test -p gridops-core --test fleet_io_pressure --test fleet_query_contracts --no-fail-fast
  a_sample_with_io_..._keeps_every_value  FAILED  Error: the server must accept a sample's `io` (pressure and per-disk await and util): unknown field `io`, expected one of `domain_local_key`, ... `uptime_seconds`
  io_values_outside_their_range_are_rejected  FAILED  Error: 100.00% pressure and a disk 100% busy are valid readings: unknown field `io`, ...
  a_sample_without_io_..._without_an_io_key  ok   (guard)
  shared_browser_query_responses_roundtrip_...  FAILED  Error: unknown field `io`, expected one of `observedAt`, ... `uptimeSeconds`
  query_text_and_tag_bounds_match_browser_unicode_rules  FAILED  assertion failed: parses(body)   (same fixture)

cargo test -p gridops-api --test fleet_http io_pressure
  all 3 FAILED at io_pressure.rs:159: "<machine>'s heartbeat 1 must be accepted: {"code":"invalid_request",...}"  left: 400 right: 200

npx vitest run   (75 files)
  FAIL fleet-health-362-io.test.ts  ZodError unrecognized_keys ["io"] at hosts[n].live
  FAIL fleet-query-contracts.test.ts (2)  ZodError unrecognized_keys ["io"] at item.latestRootMeasurement
  FAIL fleet-query-api.test.ts, placement-failures.test.ts  same fixture, same key
  Tests 4 failed | 753 passed
```

**2. Compile RED in the worktree (agent), only the two contract functions:**

```
cargo test -p gridops-host-agent --lib probe
      8 error[E0425]: cannot find function `disk_io` in this scope
      3 error[E0425]: cannot find function `io_pressure` in this scope
```

**3. The runtime RED behind the first failure.** This ran on a scratch copy of the tree under `$TMPDIR`. It was never in the worktree, never staged, and is removed.

**Stub v1** is today's behaviour under the new names:
- `ObservedSample.io: Option<serde_json::Value>`, accepted and ignored, with `skip_serializing_if`;
- `io_pressure` and `disk_io` return `None`;
- `root_sample` sets `io: None`;
- the browser `hostLiveStatsSchema` takes `io: z.unknown()`.

Each test then fails on its own feature assertion:

```
probe: io_pressure_reads_...           left: Null  right: {"full":{...650...},"some":{...}}
probe: disk_io_derives_...             "await is the interval's I/O time over its completed I/Os; ..."  left: Null
probe: disk_io_reports_nothing_...     assertion failed: disk_io("nvme0n1", BEFORE, AFTER, 10_000).is_some()   (the control)
probe: a_linux_hosts_root_sample_...   panicked at probe.rs:485 (this host has PSI; io.pressure missing)
core:  io_values_outside_their_range_are_rejected  panicked at fleet_io_pressure.rs:164 ("... must be rejected")
fleet_http: a_loaded_hosts_io_...      "the machine view shows the newest sample's I/O pressure and disks"  left: Null
fleet_http: io_pressure_high_for_15_...  "one I/O pressure concern, for the saturated machine"  left: []
fleet_http: ..._under_15_minutes_or_broken_by_a_dip_...  "only io-sustained (...) has had its pressure high for 15 minutes"  left: []
vitest: AssertionError: expected 'NowOnlineRunners running:Test · 3Buil…' to match /I\/O pressure/
```

The heartbeats with sample times 16 minutes in the past are accepted, and in a separate stub run the health response lists `io-saturated` as online. So the HTTP tests' setup is sound: they fail on the feature and nothing else.

Two of the probe tests needed fixing against stub v1, and I fixed both:
- The Linux live test had used the parser under test to decide whether PSI exists, so it passed against the stub. It now reads `/proc/pressure/io` independently.
- The HTTP machines reused `enrolled()`'s single idempotency key, so the second machine got 200 where 201 was expected. Each machine now has its own key.

**Stub v2 (satisfiability, agent):** a 40-line minimal `io_pressure` and `disk_io`, plus `root_sample` filling `io.pressure` from `/proc`. All 5 probe tests pass, and clippy is clean on the test lines. The mutation that drops the util clamp is killed by `disk_io_derives_...` ("busy time past the interval is clamped to 100%").

## Ready for F

RED is valid. Everything outside the agent fails at runtime, on its feature assertion. The agent's compile RED covers only `io_pressure` and `disk_io`; stub v1 puts each probe test on its own assertion, and stub v2 shows they can all pass. The guard test (`a_sample_without_io_...`) is green by design. F may implement against these tests.

Not covered by an automated test, for T-green, U and S:
- **The machine page** (`/fleet/machines/:id` `MeasurementGroup`). The repo has no render test for it. Its data is pinned by the HTTP test and the shared contract fixture; U walks it.
- **The disks behind Docker's data root and the runner workspaces.** No test checks that the agent picks the right ones, deduplicates them, or maps a partition to its disk; no Linux test host here has a fixed layout for it. T-green checks a live sample on the pipeline host.
- **The docs** for the thresholds (`docs/design/fleet-health.md`), the CHANGELOG Upgrading entry, and OpenAPI (`docs/openapi/gridops-v1.json`).
