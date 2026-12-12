# Handoff-A-dup: Phase 7 - Host I/O pressure and disk latency (#363)  (anti-duplication gate)

**Date:** 2026-12-12
**Branch:** ab/352-in-session
**Diff base:** b1972f3   **Diff head:** 86896e1
**Reuse map:** none (no `survey.md`); the rulings of `docs/handoffs/0363-io-pressure/handoff-A.md` served as the map
**Verdict:** PASS

## Summary
F extended the objects the plan review named and built no parallel path. Every A ruling checks out against the diff. The new types are the ones A named (two wire structs, two read structs, `DiskIoReader`, migration 0061), and none of them duplicates an existing object.

## Ruling-by-ruling check

| Ruling | Result | Evidence |
|---|---|---|
| 1 wire shape | held | `ObservedSample` gains `io_pressure` and `io_disks`, both `#[serde(default, skip_serializing_if)]`. Integer units: new `BasisPoints` alias next to `PageSize` in `primitives.rs`. One `ObservedSample::validate` called from both `InventoryReport::validate_shape` and `HeartbeatRequest::validate_shape`. `MAX_SAMPLE_DISKS = 8`. Protocol version unchanged. |
| 2 agent side | held | `Measurement` gains `io_pressure` and stays `Copy`. Rates come from a `DiskIoReader` owned by `Supervisor` (a `Mutex` field, not a `static`), with a 5 s minimum interval and a `with_disk_io` builder that mirrors `with_measurements`. Pure parsers sit in `probe.rs`. No `RuntimeHelper` method and no helper-socket message. The only `static` in `probe.rs` is the existing `PROCESS_BOOT`. |
| 3 storage | held | Migration 0061 adds nullable columns to `host_samples` (six CHECKed integers and a `json_valid` array column). `insert_samples` stays the one writer. No child table, and `retention.rs` is untouched. |
| 4 read path | held | `latest_measurement`, `measurement_from_row` and `sample_rows` select the new columns. `MeasurementReadV1` and `SampleReadV1` gain the same fields. `HostLiveStats` copies them from `latest_root_measurement` and reuses the same read types (`IoPressureReadV1`, `DiskIoReadV1`). The zod schemas are shared the same way. No second `host_samples` display query. UI formatters are written once in `fleet-ui.tsx` and used by both views. No new `data-health-section` slot. |
| 5 concern | held | One host-keyed live concern, `io-pressure:<host>`, built in `collect_live`'s per-machine loop. One bounded aggregate read (`io_pressure_held`) on `host_samples_host_time_idx`. Constants sit at the top of `health_live.rs`. Nothing is stored, so it clears on the next read. |
| 6 scope | held | `pressure_from`, `pressure_state`, admission and retention are not in the diff's file list. Names are `io_*`, and the UI says "I/O pressure". |
| 7 lockstep | held | The fake, `fixture.json`, the OpenAPI example, `hostLiveStatsSchema`, the oracle, the end-to-end test, `fleet-health.md`, `fleet-agent.md` and the CHANGELOG all carry the change, with the server-first sentence. |

## Findings

| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-core/src/fleet_health/mod.rs` (new `use crate::fleet::protocol::query::...`) | `fleet_health` now imports the wire read types from `fleet::protocol::query`. This is a new intra-crate seam, and F disclosed it. It is reuse rather than a copied struct, and the UI mirrors it (`fleet-health` already imports `fleet`). It is fine today, but if `HostLiveStats` ever needs to diverge from the machines read, give it its own type then. | None needed. |
| 2 | warn | `crates/gridops-host-agent/src/probe.rs` (`backing_disk`) | A hand-rolled glibc `major`/`minor` decode of `st_dev`. No existing helper in the codebase does this, so it is not a duplicate. It is Linux-only and unit-tested through the `io_probe` suite. | None needed. |

No duplication; the extension is clean. No architectural drift found in the rework rounds (round 2 changed only two test files).

## Notes for F
None. This is a PASS.
