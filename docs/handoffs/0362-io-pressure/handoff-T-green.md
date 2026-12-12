# Handoff-T-green: Phase 7 - #362 host I/O pressure and disk latency (A/B copy of gridops#352)

**Date:** 2026-12-12
**Branch:** ab/352-single-review
**Issue:** #362 (closes #352 too)
**Handoff-F reviewed:** docs/handoffs/0362-io-pressure/handoff-F.md
**Handoff-T-red:** docs/handoffs/0362-io-pressure/handoff-T-red.md

## Test repair made in this phase (the one change)

F flagged the `host_samples` upgrade-column ledger in `crates/gridops-core/tests/fleet_schema.rs`. The test was right and was missing the entry every column-adding migration gets (as #342 did for 0060). I added it (test-only, no production change):

- `ADDED_BY_0050` (the clause list; length 6 to 7): `host_samples` with `io TEXT CHECK (io IS NULL OR json_valid(io))` and `io_full_avg300 INTEGER CHECK (io_full_avg300 BETWEEN 0 AND 10000)`, matching migration 0061 byte for byte.
- `LEGACY_ADDED_COLUMNS`, `FLEET_ADDED_COLUMNS` and the inline 0046 upgrade list: `("io","TEXT",None)` and `("io_full_avg300","INTEGER",None)` (NULL for every existing row).
- Result: `cargo test -p gridops-core --test fleet_schema` -> 17 passed (was 15 passed, 2 failed).

## GREEN confirmation

- Phase-4 suite, all passing: `fleet_io_pressure` (3), `fleet_query_contracts` (2), host-agent `probe` tests (5), `fleet_http io_pressure` (3), vitest (75 files, 766 tests, including `fleet-health-362-io.test.ts`).
- Spot-check (mutation): raised `IO_PRESSURE_FULL_AVG300` from 500 to 600 in `health_live.rs`; `io_pressure_high_for_15_minutes_raises_a_concern_and_a_calm_sample_clears_it` FAILED as it should. The mutation was reverted (`git checkout`); the worktree has only my test edit.
- Test edits by F: only the allowed mechanical `io: None` literals (`inventory_tests.rs` 2, `inventory_regression_tests.rs` 1, `query_approval_tests.rs` 1) plus the regenerated `fixture.json`. Confirmed by diff 0248b3d..6454d5b. The existing `probe.rs` tests are unchanged apart from an import line.

## Tier 1 results

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS (clean) |
| `npx vitest run` | PASS, 766/766 |
| `npm run build` (vite build + `tsc --noEmit`) | PASS |
| `cargo test --workspace --locked --no-fail-fast` (after my ledger fix) | 51 `test result: ok`; 1 failure, a load flake (below) |
| API smoke | covered by `fleet_http` integration tests through the real API router (`io_pressure` 3/3; full `fleet_http` 180 passed on re-run) |

Flakes, both unrelated to this change, each passing on re-run:
- Workspace run 1: `gridops-host-agent --test git_cache a_repository_github_refuses_to_the_warm_up_is_skipped_and_logged_once` failed once; 3 of 3 passes when re-run alone (44/44 each). This change touches only `probe.rs` in that crate.
- Workspace run 2: `fleet_http token_access::a_read_only_fleet_token_is_told_it_is_not_accepted_on_the_audit_log` failed once; the full `fleet_http` binary then passed 180/180, and the test passed alone.
- F reported a third flake (`fleet_health_backfill`) of the same kind. All three came during full parallel workspace runs on a host under load, which is what this story is about.

## Tier 2 results

- Coverage: each brief criterion has a test (host view, fleet health, concern raise and clear, protocol/server-first): PASS.
- Test quality: each test names one behavior, the tiers are the cheapest sufficient (parsers in-crate unit, wire JSON unit, one API integration file, jsdom for UI), and there is no duplication. PASS.
- Types and lint: no `any` casts; clippy `-D warnings` and tsc are clean. PASS.
- Error handling and data integrity: values over 10000, an empty device and more than 64 disks are rejected; PSI missing gives `null`, not 0; counters going backwards give `None`; the DB columns carry `CHECK`s (`json_valid`, 0..10000); an undecodable stored `io` is `MalformedData`. PASS.
- Server-first: a sample without `io` serializes with no `io` key (inventory digest stable); the CHANGELOG Upgrading entry names the order. PASS.
- Migration safety: 0061 adds two nullable columns (schema-only, no rewrite, existing rows NULL), pinned by the `fleet_schema` upgrade tests. It is additive and has no down migration, which matches the repo's convention. PASS.
- Security: the new field is bounded (64 disks, 0..10000, `deny_unknown_fields`); there are no new endpoints or auth surfaces. PASS.
- Playwright: not run (`npm run test:a11y` is mocked-fixture Tier 3, and F noted it; the schemas accept the fixture's `io: null`). Coverage gap to hand to U/S: the live "Now" I/O block and the machine-page rows have only jsdom coverage.

## Acceptance criteria status

- A loaded host shows its I/O pressure in fleet health: PASS (`a_loaded_hosts_io_reaches_the_machine_view_and_fleet_health`; `fleet-health-362-io.test.ts`).
- A test raises and clears the concern: PASS (`io_pressure_high_for_15_minutes_raises_a_concern_and_a_calm_sample_clears_it`; the non-sustained and dip cases pass).
- Protocol change follows server-first deploy order: PASS (digest-stable absence test, Upgrading entry).
- Agent samples gain PSI and disk await/util: PASS (parser tests plus the live-host `root_sample` test). Disk discovery has no unit test (F checked by hand on one host); advisory.

## Blocking issues

None. F's production code needs no change.

## Advisory notes

- The concern requires the host to be online (a sample in the last 5 min), stricter than the contract's wording. That is reasonable (`host-offline` owns stale hosts) and no test is affected.
- The first agent sample after start carries pressure but `disks: []` (the disk baseline); the concern still works on pressure.
- Disk discovery on non-Linux and btrfs paths is untested in CI.
- F's scope-cap note (more than 6 files, 4 surfaces, not split) stands for O to weigh.
