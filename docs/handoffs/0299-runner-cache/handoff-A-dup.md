# Handoff-A-dup: Phase 7 - Verified runner cache (anti-duplication gate), round 2 (after the S rework)

**Date:** 2026-12-10
**Branch:** feat/299-runner-cache
**Diff base:** 66e044a (whole branch); this round's delta is 2f9294d..4d5ded7 (F's S-rework commit c2634b0)
**Reuse map:** docs/handoffs/0299-runner-cache/brief.md (the brief's Work and Engineering rules; the map is the brief's named seams)
**Verdict:** PASS

## Summary
The S rework (bounded worker-log read, one seam for the socket decision, fail-closed join error) extends `runner_cache/mod.rs` in place and adds no parallel path and no new object that has a counterpart elsewhere. Finding 2 of S was itself a duplication (the shared-or-not decision written twice, in `runner_args` and in `start_args`). The rework folds both onto one private `mounts(shared)` and one `mount_args`, which removes the duplication. The round-1 PASS (extension of `DockerRuntime`, `parse_shared_folders_leftover_in`, `remove_shared_folder(s)`, `link_out_of`, `remove_tree`, `git_cache::git`, `mirror_path`) is unchanged. The delta touches `docker.rs` not at all.

## Findings
| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-host-agent/src/runner_cache/mod.rs:1476` (`read_worker_logs`) | It now calls `fs::read_dir(...).flatten().map(path)` inline, a lazy version of the module's own `children()` (`mod.rs:1589`), so the listing is not collected before `take(MAX_WORKER_LOGS)`. This is deliberate (the point of the bound) and the contract differs (lazy vs collected), so not a duplicate. | None needed. If a second lazy caller appears, give `children` an iterator twin. |
| 2 | warn | `crates/gridops-host-agent/src/runner_cache/mod.rs:1496` (`tree_bytes`) | Carried over from round 1: a third copy of "sum file sizes under a folder, links not followed" (also `package_cache.rs` `used_bytes`, `git_cache/maintenance.rs` `size`). | Follow-up: one shared `tree::size`. |
| 3 | warn | `crates/gridops-host-agent/src/runner_cache/mod.rs` (`touch`) | Carried over from round 1: same shape as `git_cache/store.rs` `touch` with a different contract. | None needed now. |

Checked, no duplication or drift in this round:
- **Socket decision:** `mounts(shared)` is the only place where "a socket runner gets the archives only" is decided. `runner_args` (pure) and `start_args` (with side effects, via `set_up`) both go through it and through `mount_args`. No second copy remains.
- **Worker-log parsing:** `read_worker_logs` still uses the single line parser `parse_lookup` (also behind the public `parse_worker_log`), and the dedupe uses the existing `ActionRef` as the key. No second parser.
- **Bounds:** `MAX_WORKER_LOGS`, `MAX_LOG_BYTES` and `MAX_WORKER_LOG_ACTIONS` are new constants for a new bound. They do not repeat the queue bound (`MAX_QUEUED`), which limits builds, not log reads. The one `pub` addition is `MAX_WORKER_LOG_ACTIONS`.
- **Layering and dependency direction:** unchanged. `docker` -> `runner_cache` -> `tree`, `git_cache`. `runner_cache` imports nothing from `docker`. No new module, no new dependency.
- **Error handling:** the `check_archive` join error is mapped into the existing `HashMismatch` path (evict and rebuild), not into a new reason or a new error type.
- **Docs:** `docs/fleet-agent.md` has the one added sentence in the existing "What gets cached" bullet, no second section.

## Notes for F
None (PASS). The three warns are optional follow-up work for O.
