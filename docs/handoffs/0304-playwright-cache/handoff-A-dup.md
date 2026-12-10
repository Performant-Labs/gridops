# Handoff-A-dup: Phase 8 - Playwright browser cache on the machine, verified by hash  (anti-duplication gate)

**Date:** 2026-12-10
**Branch:** feat/304-playwright-cache
**Diff base:** 8e0cd05   **Diff head:** c61eb55
**Reuse map:** docs/handoffs/0304-playwright-cache/brief.md (Engineering rules 1-8) and survey
**Verdict:** PASS

## Summary
F extended the analogous objects the brief named instead of building a parallel path. The verified-tree mechanics moved out of `runner_cache/mod.rs` into one crate-private `verified_tree.rs`, and the small filesystem helpers moved into `tree.rs`. Both caches call them. `playwright_cache.rs` holds only what is Playwright-specific.

## Findings
| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | info | `src/verified_tree.rs`, `src/tree.rs` | `copy_tree`, `copy_file`, `copy_checked`, `verify_entry`, `manifest_text`/`manifest_matches`, `stage_harvest`/`place_harvest`, `children`, `hex`, `older_than`, `tree_bytes`, `touch` are each defined once. A grep finds no second definition in `runner_cache/mod.rs`, `package_cache.rs` or `playwright_cache.rs`. One code path writes and checks both caches' manifests. | none |
| 2 | info | `src/docker.rs` | The `docker ps -a` owned-environment listing is one helper, `owned_environments`, used by both passes. `remove_runner_folder` is reused with a `cache` label parameter, and `parse_shared_folders_leftover_in` takes a slice of per-runner roots. `with_playwright_cache` sits in its own `impl` block. `docker.rs` depends on the cache module and the cache module never calls Docker. | none |
| 3 | info | `src/main.rs` | One `max_gb(name, default)` helper now serves both caches. A runner-cache setting that was parsed inline is replaced by a call to it. | none |
| 4 | warn | `src/main.rs:544` | `playwright_cache()` reuses `runner_cache::BYTES_PER_GB` (no second constant, as rule 2 asks). The constant still lives in `runner_cache`, though the rest of the shared machinery is now neutral, and `package_cache` keeps its own pre-existing copy. This is inconsistent but not a parallel path. | Optional follow-up: move `BYTES_PER_GB` to a neutral module. |
| 5 | info | `src/playwright_cache.rs` | The cache's own `browser_name`, `complete_installs`, `StoreEntry` and the Prepare/Start/Cleanup/hourly-pass orchestration differ from the tool cache's (by name pattern, by marker, by store layout). The brief authorizes a new module for these. | none |

No duplication; extension is clean. No unplanned drive-by edits of shared code: `runner_cache` behaviour is unchanged (its tests are 17/17 per T-green), and the `docker.rs` and `main.rs` edits are the spots the brief named.

## Notes for F
None; PASS.
