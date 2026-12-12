# Handoff-A-dup: Phase 7 - #357 share the Playwright store read-only  (anti-duplication gate)

**Date:** 2026-12-12
**Branch:** perf/357-share-playwright-store
**Diff base:** faeca1d   **Diff head:** 20b46a8
**Reuse map:** none (no `survey.md`); the baseline table in `handoff-A.md` stands in for it
**Verdict:** PASS

## Summary

PASS. F extended `PlaywrightCache` in place, as the baseline named. It added no new module, service or parallel path. `fill_runner_folder` and `copy_entry` are removed, so the copy path is gone rather than kept beside the new one. The read-only mounts use the same `--mount ...,readonly` form as `RunnerCache::archive_args`, and `runner_args` decides them in one place for Start and the test oracle. Eviction moves entries aside as `verified_tree::move_stale_aside` does. The Docker listing sits in `docker.rs` and passes a plain set into the cache, as `move_stale_runner_folders_aside(&owned)` does. `verified_tree.rs` and `runner_cache/` are untouched, so shared code is not edited in passing.

## Findings

| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-host-agent/src/docker.rs:1198` | `mounted_by_owned_containers` is a third Docker mount listing, beside `owned_environments` and `container_mounts`. It is not a duplicate: it answers a different question (which store sources any container of the agent in any state mounts), and one `ps -a --format {{.Mounts}}` call avoids a race with Cleanup that `ps -q` plus `inspect` has. Its doc comment gives the reason. | None needed. If a fourth consumer of "mounts of the agent's containers" appears, fold the three into one helper. |
| 2 | warn | `crates/gridops-host-agent/src/playwright_cache.rs:537` | A new `evicted/` folder beside `staging/` and `removing/`, and a small `Eviction` record. Both are justified in `handoff-A.md` finding 1 and `handoff-F.md`: the two existing aside folders are emptied whatever is mounted, which breaks req 5. `Eviction` here is a different type from `package_cache::cargo::Eviction` and does not clash. | None needed. |
| 3 | warn | `crates/gridops-host-agent/src/verified_tree.rs:233` | `copy_checked` is now used only by the runner cache. It stays in the shared module, as `handoff-A.md` finding 6 asked. | None needed. |

No block findings. The planned changes to the neighbours (the guard held through `feed_secret` in `docker.rs`, `Prefetch::begin` counting evicted names) are the ones `handoff-A.md` findings 3 and 4 named, so they are not drive-by edits. No drift appeared during rework: T's only later change was to a test stand-in.

## Notes for F

None. No fold is needed.
