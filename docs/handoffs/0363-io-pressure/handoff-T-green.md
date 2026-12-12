# Handoff-T-green: Phase 7 - Host I/O pressure and disk latency in host samples and fleet health (#363, copy of gridops#352)

**Date:** 2026-12-12
**Branch:** ab/352-in-session
**Issue:** #363
**Handoff-F reviewed:** docs/handoffs/0363-io-pressure/handoff-F.md
**Handoff-T-red:** docs/handoffs/0363-io-pressure/handoff-T-red.md

## Status: GREEN, no blocking issue

The sentinel read GREEN this round, so the per-package runs the previous round could not finish were done. F's production code needs no change. Round 2 is complete for T.

## Test repairs (from the previous round, now verified)

T repaired two tests that F flagged. No production code was touched.
1. `crates/gridops-core/tests/fleet_schema.rs`: the upgrade guards list migration 0061's seven `host_samples` columns. Now verified: **17 of 17 pass**.
2. `crates/gridops-host-agent/tests/io_probe.rs:42`: `concat` instead of `format!` in `collect` (`clippy::format_collect`). Now verified: clippy is clean and `io_probe` passes 3 of 3.

No further test repair was needed this round.

## GREEN confirmation

Every command ran under the build env and the process guard. `~/.machine-state` read GREEN at each start.

| Command | Result |
|---|---|
| `cargo test -p gridops-core --locked --test fleet_schema --test fleet_io_pressure --test fleet_inventory --test fleet_query_contracts` | PASS: 17, 2, 3, 2 |
| `cargo test -p gridops-host-agent --locked` | PASS: every binary, including `io_probe` 3 of 3 and lib 39 |
| `cargo test -p gridops-api --locked --bin gridops-api` | PASS: 207 passed, 4 ignored (includes the raise-and-clear test, the short-window test and `the_page_matches_the_oracle_on_the_seeded_fleet`) |
| `cargo test -p gridops-api --locked --test fleet_http` | PASS: 179 passed (includes `io_pressure`, 2 tests, with the real agent) |
| `cargo test -p gridops-core --locked --lib` | PASS: 453 passed, 1 ignored |
| `npx vitest run` | PASS: 75 files, 767 tests (includes `tests/fleet-health-363-io-pressure.test.ts`) |

**Mutation spot-check (tests pin behavior).** I set `IO_FULL_AVG300_HIGH` from 500 to 501 in `crates/gridops-api/src/fleet/health_live.rs`. `io_pressure_held_high_for_fifteen_minutes_raises_a_concern_and_a_calm_sample_clears_it` then failed with "one io-pressure concern, on host-i: []", because the test holds one sample at exactly 5.00 %. I restored the file with `git checkout`; `git status` is clean. The T-red mutation checks (older-agent byte identity, NULL never high, short window) still stand.

## Tier 1 results

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy --workspace --all-targets --locked --keep-going -- -D warnings -A clippy::unused_async_trait_impl` | PASS (exit 0) |
| `npm run lint` (`--max-warnings=0`) | PASS |
| `npx tsc --noEmit` | PASS |
| `npx vitest run` | PASS (767) |
| `cargo test --workspace --locked --no-fail-fast` | One failure, a load flake unrelated to this change (see below). Every other binary passed. |
| Server start and API smoke | PASS: `fleet_http io_pressure` runs the real API binary and the real agent |

**The one workspace failure.** `fleet::health::tests::concurrent_misses_on_every_window_share_one_live_reading` (`crates/gridops-api/src/fleet/health.rs:703`) failed once, during the workspace run, while the build and many test binaries ran at once. It uses a fake source and a fixed 200 ms sleep, so it is timing-dependent. It does not read I/O pressure, and this diff does not touch `health.rs`. It passed 5 of 5 alone, in the 207-test `gridops-api` bin run, and in the `fleet::health` group run (50 passed). I class it as a load flake and not as a blocker. F saw a similar one (`release_preflight` "database is locked") under load.

## Tier 2 results

- **Wire compatibility:** PASS. `ObservedSample`'s two new fields use `skip_serializing_if`, so an older agent's heartbeat re-serializes byte for byte (`fleet_io_pressure` pins this, and the replay digest depends on it). `ObservedSample::validate` (at most 8 disks, no device twice) runs in both `InventoryReport::validate_shape` and `HeartbeatRequest::validate_shape`.
- **Data integrity and migration safety:** PASS. Migration 0061 adds only nullable columns (no rewrite), a 0 to 10 000 CHECK on each pressure column, and a `json_valid` array CHECK on `io_disks_json`. Retention prunes them with their rows. There is no down migration, as with 0060 (`ADD COLUMN`), and the upgrade guards in `fleet_schema.rs` now cover it.
- **Reads and types:** PASS. `io_pressure` is `None` unless all six columns are known. `io_disks` returns `QueryError::MalformedData` on bad JSON. No `any` was added, and the integer conversions are checked.
- **Concern logic** (`io_pressure_held`): PASS. It is one aggregate read on `host_samples_host_time_idx`. NULL never counts as high, and the window must be covered (at least 2 samples, the oldest within 2 min of the window start, the newest within 2 min of now). The concern is a warning keyed `io-pressure:<host>`, and it names the host and its busiest disk.
- **Error paths:** PASS. Out-of-range basis points, too many disks and duplicate devices are refused (`fleet_io_pressure`). A malformed disk list is a read error and not a panic.
- **Security:** PASS. The agent's input is bounded (basis points 0 to 10 000, at most 8 disks, `UpstreamText` device names). The concern appears only in the admin-gated fleet health read, which is unchanged.
- **Test quality** (`testing/test-quality.md` section 7): PASS. Each test names one behavior and sits at the cheapest tier (unit for parsing and the window rule, core integration for schema and protocol, `fleet_http` for the real agent, vitest for the UI schemas). I found no redundant test. The suite is proportionate to a protocol, schema, API, agent and UI change.
- **Evidence appendix:** PASS. Every excerpt in `evidence.md` matches the source verbatim (checked earlier this phase), and the tests rely on nothing else outside the diff.
- **API contract / docs:** PASS. `docs/openapi/gridops-v1.json` and `src/features/fleet-health/fixture.json` carry the same new fields, the oracle (`scripts/fleet-health-oracle.py`) agrees end to end, and `docs/design/fleet-health.md` and `docs/fleet-agent.md` document the thresholds, their measured basis and the server-first order.
- **Playwright / a11y:** not run (Tier 3, for U and S). The recorded a11y fixtures carry `ioPressure: null` and `ioDisks: []`, which the new schemas accept.
- **Coverage hole for U:** the Machines page `MeasurementGroup` rows ("I/O pressure", "Disk I/O") have no unit test. U must walk them from the walkthrough seed, along with the `live-io-pressure` line in the machine detail.

## Acceptance criteria status

| Criterion | Backing test | Status |
|---|---|---|
| A loaded host shows its I/O pressure in fleet health | `fleet_http io_pressure::a_loaded_hosts_io_pressure_reaches_its_measurement_its_samples_and_fleet_health`, `the_page_matches_the_oracle_on_the_seeded_fleet`, `tests/fleet-health-363-io-pressure.test.ts` | PASS |
| A test raises and clears the concern | `health_live::tests::io_pressure_held_high_for_fifteen_minutes_raises_a_concern_and_a_calm_sample_clears_it` (mutation-checked), with the unknown and short-window cases in `io_pressure_raises_no_concern_from_an_unknown_sample_or_a_short_window` | PASS |
| The protocol change follows the server-first deploy order | `fleet_io_pressure` (an older agent's sample is byte-identical); the CHANGELOG "Upgrading" entry and `docs/fleet-agent.md` carry "Upgrade GridOps before its agents: an older GridOps refuses a sample from a newer agent." | PASS |
| Per-disk await and util, and the PSI values, sampled by the agent | `io_probe` (3), `fleet_http io_pressure::the_agent_reports_the_hosts_io_pressure_and_the_disk_behind_docker` (ran for real) | PASS |
| Thresholds chosen from measured data and documented | `docs/design/fleet-health.md` row and measured values | PASS (review) |

## Blocking issues

None.

## Advisory notes

- `fleet::health::tests::concurrent_misses_on_every_window_share_one_live_reading` is timing-sensitive (a fixed 200 ms sleep) and failed once under a full-workspace run. It is out of scope here. A follow-up could replace the sleep with a barrier.
- `cargo test --workspace` takes more than 10 minutes on this host, so run it with a background timeout of 30 minutes or more, or per package.
- U must walk the Machines page I/O rows and the machine detail line (see the coverage hole above).
