# Handoff-A-dup: Phase 7 - Host I/O pressure and disk latency (#363)  (anti-duplication gate, round 2)

**Date:** 2026-12-12
**Branch:** ab/352-in-session
**Diff base:** b1972f3   **Diff head:** 6907c79 (the previous A-dup pass covered up to 86896e1)
**Reuse map:** none (no `survey.md`); the rulings of `docs/handoffs/0363-io-pressure/handoff-A.md` served as the map
**Verdict:** PASS

## Summary
The previous A-dup pass (PASS at 86896e1) found every A ruling held. Since then the only production change is S's rework item 1, in `src/routes/_app/fleet.machines.$hostId.tsx` (`MeasurementGroup`), plus a new Playwright spec. F extended the existing `MeasurementGroup` and reused `PropertyRow` unchanged through its existing `title` prop, and added no component, prop or parallel path. The rulings are unaffected.

## Re-check of the rework delta (86896e1..6907c79)

| Item | Result | Evidence |
|---|---|---|
| Rendering fix | extends the existing object | The value text is built once (`ioPressure`, `diskIo`) and rendered in a `whitespace-normal` span inside the existing `PropertyRow`, with the text also as `title`. This is the pattern already in `src/routes/_app/runner-pools.$poolId.index.tsx:123-124` (`whitespace-normal` span, full text as `title`). F rejected a `wrap` prop on the shared `PropertyRow` as a drive-by edit, which is the right call. |
| Ruling 4 (one read path, shared formatters) | still held | `formatBasisPoints` and `formatDiskIo` are still the single shared formatters from `fleet-ui.tsx`. No second display query or copy. |
| New spec `tests/a11y/machine-io-rows.spec.ts` | follows the neighbours | It uses the `open` and `EditAnswer` helpers from `tests/a11y/api` and the same `edit` hook as the other specs there. `tests/a11y/README.md` is updated in step. |
| Rulings 1, 2, 3, 5, 6, 7 | untouched by the rework | No Rust, migration, protocol, oracle, fixture or docs file changed in the rework. |

## Findings

| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-core/src/fleet_health/mod.rs` (new `use crate::fleet::protocol::query::...`) | Carried from the previous pass. `fleet_health` now imports the wire read types from `fleet::protocol::query`. This is reuse rather than a copied struct, and F disclosed it. If `HostLiveStats` ever needs to diverge from the machines read, give it its own type then. | None needed. |
| 2 | warn | `crates/gridops-host-agent/src/probe.rs` (`backing_disk`) | Carried from the previous pass. A hand-rolled `major`/`minor` decode of `st_dev`. No existing helper does this, so it is not a duplicate. Linux-only and unit-tested in `io_probe`. | None needed. |

No duplication; the extension is clean. No architectural drift was introduced in the rework round.

## Notes for F
None. This is a PASS.
