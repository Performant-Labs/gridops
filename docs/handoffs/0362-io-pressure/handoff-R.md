# Handoff-R: Phase 8 - #362 host I/O pressure and disk latency (combined review)

**Date:** 2026-12-12
**Branch:** ab/352-single-review
**Issue:** #362 (closes #352 too)
**Diff base:** b1972f3   **Diff head:** 05a14f2
**Reuse map:** docs/handoffs/0362-io-pressure/brief.md (the brief has no Reuse map section; F's "Reuse / extend-vs-new" section in handoff-F.md was checked against the code instead)
**Handoff-T reviewed:** docs/handoffs/0362-io-pressure/handoff-T-green.md
**Handoff-F reviewed:** docs/handoffs/0362-io-pressure/handoff-F.md
**Verdict:** PASS

## Summary
PASS. F extended the existing objects and built no parallel path: `ObservedSample`, `MeasurementReadV1`, `HostLiveStats`, `host_samples`, `collect_live`'s per-machine concern loop, the "Now" section and the machine page's measurement group. The only new module is the agent's private `disk_sampler`, and the agent had no I/O reading to extend. The work matches the brief on each point: samples carry pressure and per-disk await and util, both views show them, the `io-pressure:<host>` concern names the host and disk, the thresholds are documented from #352's data, and the protocol change follows server-first.

## T precondition
Confirmed: handoff-T-green.md reports zero blocking issues. Its flakes (`git_cache`, `fleet_http token_access`, `fleet_health_backfill`) each passed alone, and none touches this change.

## Findings

| # | Tag | Severity | File:line | Finding | Required change |
|---|---|---|---|---|---|
| 1 | spec | warn | `crates/gridops-host-agent/src/probe.rs` (`disk_sampler::workload_disks`, `disk_of`) | Disk discovery (Docker data-root, `SHARED_WORK_ROOT`, `st_dev` to `/sys/dev/block`, the mountinfo fallback) has no automated test. F checked it by hand on one host (both paths resolve to `sda`). | Follow-up: a unit test over the mountinfo and partition-parent logic with injected paths. |
| 2 | spec | warn | `crates/gridops-api/src/fleet/health_live.rs` (`io-pressure` block) | The concern also requires the machine to be online (`recent.is_some()`). The brief does not say so; F documented it, and `host-offline` covers stale hosts. | None. Noted as a deliberate, documented reading. |
| 3 | spec | warn | `docs/design/fleet-health.md`, `fleet-health/machine-detail.tsx` | The first sample after an agent starts has `disks: []` (the disk baseline), so the concern's title and detail can lack a disk name until the next heartbeat at least 1 s later. The detail falls back to "No disk ... was measured." | None. Documented. |
| 4 | drift | warn | `crates/gridops-api/src/fleet/health_live.rs:714` (`io_pressure_since`) | Raw SQL sits in the API crate beside `undelivered_since`, as its neighbours do. `measurement` is the newest root sample by id, while the run is read by `observed_at`. Both are consistent with existing concerns. | None. |
| 5 | spec | warn | the live "Now" I/O block and the machine-page rows | They have jsdom coverage only. The mocked Playwright a11y suite (`npm run test:a11y`) was not run. It is Tier 3, and the schemas accept the fixture's `io: null`. | Follow-up: run the a11y suite. |

No `block` finding.

## Spec compliance
- Agent samples gain `/proc/pressure/io` (some/full avg10/avg60/avg300) and per-disk await and util for the disks behind Docker and the runner workspaces: YES. `io_pressure`, `disk_io`, `observe_io` and `disk_sampler`. Values are in hundredths of a percent, bounded 0..10000, at most 64 disks. A missing PSI reading is `None`, not 0.
- Shown in the host view: YES. The "Now" `IoNow` block in machine-detail and the machine page's "I/O pressure" and "Disk <device>" rows.
- Fleet-health concern when pressure stays high, naming host and disk: YES. `io-pressure:<host>` is a warning raised when `full avg300` >= 5.00% (500) held for 15 minutes. The title carries the busiest disk, and `since` is the run start. It clears when the newest sample falls under 5%, and a sample with no pressure breaks the run. The look back is bounded at 24 h, and two index reads run only for a host already at or over the threshold.
- Thresholds from measured data, documented: YES. The `docs/design/fleet-health.md` row cites #352's measurements (6-7% `full avg300`, 12-14 ms await, 75-79% util, queue 32).
- Done when "a loaded host shows its I/O pressure in fleet health": YES. `a_loaded_hosts_io_reaches_the_machine_view_and_fleet_health` and `fleet-health-362-io.test.ts`.
- Done when "a test raises and clears the concern": YES. `io_pressure_high_for_15_minutes_raises_a_concern_and_a_calm_sample_clears_it`, plus the under-15-minutes and dip cases. T's mutation check (500 to 600) killed the raise/clear test.
- Done when "the protocol change follows server-first": YES. `ObservedSample.io` is optional with `skip_serializing_if`, so a sample without `io` is byte-stable and the inventory digest is unchanged. The CHANGELOG Upgrading entry names server first and rollback order. Migration 0061 adds two nullable columns with CHECKs and no rewrite. It is the next number after 0060, and `fleet_schema` pins it (17 pass).
- The PR closes #362 and #352: a PR-time item. The brief says so, and the CHANGELOG cites both.

## Quality audit

| Area | Result | Notes |
|---|---|---|
| API consistency | PASS | `io` is always present and nullable on `latestRootMeasurement` and `live`. It follows the existing camelCase read types. OpenAPI examples were updated, and there is no schema section to extend. |
| Error handling | PASS | An undecodable stored `io` is `MalformedData`. Counters going backwards give `None`. Out-of-range values, an empty device and 65 disks are rejected. |
| UI/UX match to spec | PASS | The pressure and each disk with util and await. "not reported", "not measured" and "no I/O" cover the empty states. |
| Accessibility | N/A | The a11y suite was not run (finding 5). The new markup is plain text, a list and property rows. |
| Architecture gate | PASS | No parallel path. The dependency direction is unchanged: the same crate, and `fleet-health` already imported from `fleet/`. No new crates or npm dependencies. |
| Code organization | PASS | The Linux code is cfg-gated, with `dead_code` allows on the parsers for other targets. The format helpers sit in shared `fleet-ui.tsx` beside `formatBytes`. |
| Security | PASS | The field is bounded and `deny_unknown_fields`. No new endpoints or auth surface. The agent reads `daemon.json` and never calls `docker info`. |
| Performance | PASS | The concern's reads are indexed and bounded, and only a host whose newest sample is already over the threshold runs them. The agent reuses the last measurement for calls under 1 s apart. |
| Visual regression | N/A | Not run (finding 5). |
| Naming consistency | PASS | `io-pressure:<host>` matches `uncertain:<host>` and the other concern keys. The migration name follows its neighbours. |
| Test quality (`testing/test-quality.md` §7) | PASS | Each test names one behavior at the cheapest sufficient tier: parser unit tests, wire JSON tests, one API integration file, jsdom for the UI. T's ledger repair to `fleet_schema.rs` is the entry every column migration gets. |

## Scope check
F delivered the brief's scope and nothing outside it. It touches more than 6 files and 4 surfaces and was not split. F gave a written reason: one feature, with T's contract fixed across every surface. That is acceptable. The only edits to existing tests are the mechanical `io: None` literals T allowed, the regenerated fixtures and T's ledger repair. The brief has no Reuse map, so there is no declared extension that F skipped.

## Advisory notes
- Not compiled for macOS or Windows. The non-Linux path is `observe_io` returning `None`.
- Await includes discards and excludes flushes, as sysstat does. That is documented in F's handoff.
