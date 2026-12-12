# Handoff-T-green: Phase 7 - Host I/O pressure and disk latency in host samples and fleet health (#363, copy of gridops#352)

**Date:** 2026-12-12
**Branch:** ab/352-in-session
**Issue:** #363
**Handoff-F reviewed:** docs/handoffs/0363-io-pressure/handoff-F.md
**Handoff-T-red:** docs/handoffs/0363-io-pressure/handoff-T-red.md

## Status: INCOMPLETE, not a production-code problem

The suite re-run (the GREEN confirmation) could not be finished. The reason is the machine, not F's code:

- The workspace `cargo test` run started while `~/.machine-state` read GREEN. It was stopped twice at the 10-minute background limit, before it printed any result. It is too long for one run on this host.
- The sentinel then went YELLOW (`reasons=swap=54%`, load average 0.1, 38 GB available) and stayed YELLOW for more than two hours of polling, from 17:27 to 19:18 UTC, with swap sliding only from 54 % to 53 %.
- The operator's rule is that nothing new starts locally while YELLOW, so I started no further test, build or lint run. I did not override it.

Nothing found so far says F's production code must change. The record below says what is verified, what is not, and what to run next.

## Test repairs made (T owns tests; no production code touched)

F flagged two test-side problems under "Tests that look wrong (for T)". Both were right, and I repaired both.

1. `crates/gridops-core/tests/fleet_schema.rs`. Migration 0061 appends seven columns to `host_samples`, and the upgrade guards list every column a migration appends, as #342 did for 0060.
   - `ADDED_BY_0050` goes from 6 to 7 entries, with the `host_samples` clauses exactly as 0061's `ALTER TABLE ... ADD COLUMN` lines store them.
   - `FLEET_ADDED_COLUMNS` gets the seven columns (all `None` default), with the comment "no I/O reading for any existing sample".
   - The inline added-columns list in `the_0048_rebuild_keeps_every_target_and_reference` gets the same entry.
2. `crates/gridops-host-agent/tests/io_probe.rs:42`. `format!` inside `map(...).collect()` failed `clippy::format_collect`. It is now `["   ", line, "\n"].concat()`, with the same output.

Verified after the repairs, with the build env and the process guard:
- `cargo fmt --all -- --check`: clean.
- `cargo clippy --workspace --all-targets --locked --keep-going -- -D warnings -A clippy::unused_async_trait_impl`: finished with no warning and no error. Both repaired test files compile.

Not yet run: `cargo test -p gridops-core --test fleet_schema`. F ran the same edit in a scratch copy and got 17 of 17 passing, so I expect a pass, but I have not seen it.

## GREEN confirmation

Not re-run by T (see Status). F's reported results, still to be reproduced by T:
- `fleet_io_pressure` 2, `fleet_inventory` 3, `fleet_query_contracts` 2, `io_probe` 3, API unit tests 3, `fleet_http io_pressure` 2: passing.
- `npx vitest run`: 767 passed.
- `cargo test --workspace`: 1633 passed, 3 failed. Two were `fleet_schema` upgrade guards, which the repair above is meant to fix. The third was the `release_preflight` "database is locked" under load, which passed on rerun.

## Tier 1 results

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS (ran) |
| `cargo clippy` workspace, all targets, `-D warnings` | PASS (ran) |
| `cargo test --workspace` | NOT RUN TO COMPLETION (10-minute limit twice; YELLOW afterwards) |
| `npm run lint`, `vite build`, `tsc --noEmit`, `vitest run` | NOT RE-RUN by T (YELLOW) |
| Server start and API smoke | Covered by `fleet_http io_pressure`, which runs the real API binary. NOT RE-RUN by T |

## Tier 2 results (static review, no execution needed)

- **Wire compatibility:** PASS.
  - `ObservedSample`'s two new fields use `skip_serializing_if`, so an older agent's heartbeat re-serializes byte for byte. This protects the replay digest.
  - `ObservedSample::validate` (at most 8 disks, no device twice) is called from both `InventoryReport::validate_shape` and `HeartbeatRequest::validate_shape`.
- **Data integrity and migration safety:** PASS.
  - Migration 0061 adds only nullable columns, with no table rewrite.
  - It has CHECKs of 0 to 10 000 on every pressure column, and a `json_valid` array check on `io_disks_json`.
  - Retention prunes the columns with their rows.
  - `ADD COLUMN` in SQLite has no down migration here, as with 0060.
- **Reads:** PASS.
  - `io_pressure` is `None` unless all six columns are known.
  - `io_disks` returns `QueryError::MalformedData` on bad JSON, never a panic.
  - Types are safe: no `any` was added, and the `i64`/`u64` conversions are checked.
- **Concern logic** (`io_pressure_held`): PASS. It is one aggregate read on `host_samples_host_time_idx`. NULL never counts as high, and the window must be covered (at least 2 samples, oldest within 2 min of the window start, newest within 2 min of now). This matches the oracle's constants.
- **Test quality:** PASS, with one hole noted below.
  - Each test names one behavior and sits at the cheapest tier. I did not find a redundant one.
  - The mutation checks recorded in handoff-T-red still stand.
- **Evidence appendix:** PASS. I compared every excerpt in `evidence.md` with the source: the heartbeat digest, the replay check, `latest_root_measurement`, the index, `MAX_HEARTBEAT` and the concern-order rule all match verbatim. No entry is needed from T beyond F's.
- **Playwright / a11y:** not run (Tier 3, U and S). The recorded fixtures carry `ioPressure: null` and `ioDisks: []`.
- **Coverage hole:** the Machines page `MeasurementGroup` rows ("I/O pressure", "Disk I/O") have no unit test, and U must walk them from the walkthrough seed.

## Acceptance criteria status

| Criterion | Backing test | Status |
|---|---|---|
| A loaded host shows its I/O pressure in fleet health | `fleet_http io_pressure::a_loaded_hosts_io_pressure_reaches...`, oracle end-to-end, `fleet-health-363-io-pressure.test.ts` | Reported passing by F; T to re-run |
| A test raises and clears the concern | `health_live::tests::io_pressure_held_high_for_fifteen_minutes_raises_a_concern_and_a_calm_sample_clears_it` | Reported passing by F; T to re-run |
| The protocol change follows the server-first deploy order | `fleet_io_pressure` (older sample byte-identical); CHANGELOG "Upgrading" and `docs/fleet-agent.md` carry the sentence | Docs checked by review: PASS. Tests reported passing by F |
| Thresholds from measured data, documented | `docs/design/fleet-health.md` row and measured values | Review: PASS |

## Blocking issues

None in F's production code. T's GREEN re-run is outstanding for the machine-state reason above. To finish this phase, run these when `head -1 ~/.machine-state` reads GREEN. Run each in its own call, under the build env and process guard, because the whole workspace is too long for one 10-minute call:

1. `cargo test -p gridops-core --locked --test fleet_schema --test fleet_io_pressure --test fleet_inventory --test fleet_query_contracts`
2. `cargo test -p gridops-host-agent --locked`
3. `cargo test -p gridops-api --locked --bin gridops-api`
4. `cargo test -p gridops-api --locked --test fleet_http`
5. `cargo test -p gridops-core --locked --lib`
6. `npx vitest run`

## Advisory notes

- `cargo test --workspace` takes more than 10 minutes on this host, so it needs a background timeout of 30 minutes or more, or per-package calls.
- The `release_preflight` "database is locked" flake that F saw only under high load is unrelated to this change.
