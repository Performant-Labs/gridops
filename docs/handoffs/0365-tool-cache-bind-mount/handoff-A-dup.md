# Handoff-A-dup: Phase 7 - #365 tool cache bind mount  (anti-duplication gate)

**Date:** 2026-12-12
**Branch:** fix/365-tool-cache-bind-mount
**Diff base:** 510047d   **Diff head:** b3a241a
**Reuse map:** none (no survey.md); the amended brief's "Reuse" section and `handoff-A.md` stand in
**Verdict:** PASS

## Summary
F extended `RunnerCache` in place, as #357 extended `PlaywrightCache`, and moved #357's eviction mechanics into the shared `verified_tree` seam the amended brief named. No parallel path exists. The old copy path (`fill_runner_tools`, `place_runner_tool`, `move_into_work_folder`, `evict_tool`, `copy_checked`) is removed, not kept beside the new one.

## Findings
| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | info | `verified_tree.rs` (`Eviction`, `move_aside`, `evictions`, `remove_unmounted`) | Eviction code moved once and used by both caches. `runner_cache/mod.rs:1260-1300` and `playwright_cache.rs` are thin wrappers holding only their own log lines. No second `Eviction` type or listing or deletion loop. | none |
| 2 | info | `docker.rs` (`mounted_evictions`) | `mounted_by_owned_containers` reused unchanged. `remove_unmounted_evictions(&PlaywrightCache)` became one function over `&[Eviction]` that both hourly passes call. | none |
| 3 | info | `probe.rs` (`architecture_name`) | One arch-name mapping; `unavailable_backend` now calls it, so there is no inline copy left. | none |
| 4 | info | `runner_cache/mod.rs` (`args`) | `runner_args` and `start_args` go through one mount decision (A finding 4). Mount points use `tree::shared_folder` (A finding 5). | none |
| 5 | warn | `runner_cache/mod.rs` unit-mount code vs `playwright_cache.rs` `mountable_entries` | The per-entry read-only `--mount` assembly follows the Playwright cache's shape, in each cache's own module. The two have different layouts and targets, and the brief called for mirroring #357. It is not a parallel path. If a third cache needs it, lift it into `verified_tree`. | follow-up only |

Drift re-check: none found. `Eviction`'s `folder` and `name` fields were made `pub(crate)` for the wrappers' log lines, a small widening inside the crate. Conversion renames (`mod.rs:1348`, `1392`) are the brief's in-place transition. `main.rs` change is a single call at agent start, which the brief and A finding 13 asked for.

No duplication; extension is clean.

## Notes for F
None.
