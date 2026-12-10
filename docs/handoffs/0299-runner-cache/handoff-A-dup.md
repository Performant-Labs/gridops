# Handoff-A-dup: Phase 7 - Verified runner cache (anti-duplication gate)

**Date:** 2026-12-10
**Branch:** feat/299-runner-cache
**Diff base:** 66e044a   **Diff head:** 2f9294d
**Reuse map:** docs/handoffs/0299-runner-cache/brief.md (the brief's Work and Engineering rules; the map is the brief's named seams)
**Verdict:** PASS

## Summary
F extended the objects the brief named and built no parallel path. `DockerRuntime` gets `with_runner_cache` in its own `impl` block, as `with_git_cache` and `with_package_cache` do. The existing leftover parser, `remove_shared_folder(s)`, `link_out_of`, `remove_tree`, #297's hardened `git()` and #297's `mirror_path` validator are reused, not rewritten. The new `runner_cache` module and the `tree.rs` move are both justified (the first is in the brief's Work list, the second is a spec'd refactor-to-extend).

## Findings
| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-host-agent/src/runner_cache/mod.rs:1496` (`tree_bytes`) | A third copy of the "sum file sizes under a folder, links not followed" walk (also `package_cache.rs:204` `used_bytes`, `git_cache/maintenance.rs:196` `size`). Small, and the first two already differed before this slice, so not a block. | Follow-up: one shared `tree::size` used by all three. |
| 2 | warn | `crates/gridops-host-agent/src/runner_cache/mod.rs:1465` (`touch`) | Same shape as `git_cache/store.rs:347` `touch`, but this one returns `io::Result` and creates the file, and the git one is best-effort. Different contract; not a duplicate. | None needed; can fold into `tree.rs` later if a third caller appears. |

Checked, no duplication:
- **Seam:** `with_runner_cache` / `runner_args` mirror #297 and #298. `DockerRuntime::new` keeps its signature; only a `None` field is added.
- **Leftover parsing:** `parse_shared_folders_leftover` was extended (`parse_shared_folders_leftover_in`, which takes the per-runner root), not forked. The one-argument form stays as a `#[cfg(test)]` wrapper, so the existing unit tests still run.
- **Folder removal:** per-runner folders go through `remove_shared_folders` at Cleanup and `remove_tree` then `remove_shared_folder` in the pass (`remove_runner_folder`). That is #298's pattern, with no second removal mechanism.
- **Hourly pass:** `check_runner_cache` and `check_runner_cache_hourly` follow `check_package_cache` and its task. The lock is held across `docker ps -a` and the move-aside, and the deletion is outside it.
- **Settings:** `_MAX_GB` uses the warn-and-default form of #297. No third `host_runtime_with` shape: one `with_runner_cache` call is added in `serve`.
- **Git helper and validator:** `crate::git_cache::git` (visibility widened by 2 lines) and `mirror_path`, not a new git runner or a new owner/repository validator.
- **Dependency direction:** `docker` -> `runner_cache` -> `tree`, `git_cache`. `runner_cache` never imports `docker`. `tree.rs` is a pure move of `is_real_dir`, `link_out_of`, `remove_tree` and `remove_tree_blocking`, with no copy left in `docker.rs`.
- **Hashing and manifest code** (`hash_file`, `hex`, the manifest and tree copy) has no counterpart elsewhere in the crate to fold into. `git_cache/proxy.rs` hashes inline for a different purpose.
- **No change** to `gridops-core`, the fleet protocol, `HelperRequest`, the journal or the server.

## Notes for F
None (PASS). The two warns are optional follow-up work for O.
