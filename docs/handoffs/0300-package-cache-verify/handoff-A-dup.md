# Handoff-A-dup: Phase 7 - Integrity pass for the package cache (anti-duplication gate)

**Date:** 2026-12-10
**Branch:** feat/300-package-cache-verify
**Diff base:** 66e044a   **Diff head:** 513c4a9
**Reuse map:** docs/handoffs/0300-package-cache-verify/brief.md (Design / Code layout)
**Verdict:** PASS

## Summary
F extended #298's objects rather than building a parallel path. The integrity pass reuses `PackageCache` (its lock, `image()`, `used_bytes` walk), the same `docker ps` listing (through the extracted `no_runner_running`, which `should_empty` now calls), `docker()` and `missing()`. The only new file, `package_cache/cargo.rs`, is the location the brief names.

## Findings
| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-host-agent/src/docker.rs` `remove_container` | A small `docker rm -f <name>` wrapper that tolerates "missing" and "already in progress"; other sites in `docker.rs` call `docker(&["rm","-f",..])` inline with their own tolerance. Not a parallel path, but a candidate to share later. | Optional follow-up. |
| 2 | warn | `crates/gridops-host-agent/src/package_cache/cargo.rs` `names_in`, `entry`, `size` | Adds a no-follow walk beside `used_bytes`. It has different needs (exact levels, link handling, inode checks), and `size` calls `super::used_bytes`, so the byte count is reused. | None needed. |

Checks against the brief:
- `remove_shared_folder` now builds its args through the new `throwaway_run` helper (the brief's spec'd refactor-to-extend). The arguments are unchanged.
- `main.rs` touches only `check_package_cache_hourly`; there is no new task.
- `add_package_cache` in `docker.rs` is unchanged; the Start signal lives in `PackageCache::starting()`.
- The tests extend the existing stand-in `docker` in `tests/package_cache.rs`; no second stand-in was added.
- No new dependencies.
- The Docker side (`verify_package_cache`) follows `remove_package_cache_leftovers`. Dependencies still point docker -> package_cache. The pure code is in `package_cache`.

No duplication; extension is clean. No architectural drift found.

## Notes for F
None.
