# Handoff-A-dup: Phase 7 - Git cache: retry a failed bind, refuse 0.0.0.0, bound the maintenance lock, test gzip requests  (anti-duplication gate)

**Date:** 2026-12-10
**Branch:** fix/303-git-cache-retry
**Diff base:** 11c1cf0   **Diff head:** 6d2e3ba
**Reuse map:** none (no `survey.md`); the "Reuse baseline for Phase 7" in `handoff-A.md` stands in for it.
**Verdict:** PASS

## Summary
PASS. F extended the objects the baseline named and built no parallel path. The retry lives in `git_cache::start`/`Handle`/`Up`/`accept` (`mod.rs`), the lock bound in `tidy`/`evict`/`run` (`maintenance.rs`), the injected backoff in a `Config::with_*` builder, and the gzip tests through the existing `Fixture::upload_pack`. The only new object, the private `backoff` function in `git_cache`, was justified in writing in handoff-A (warn 3).

## Findings
| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | info | `src/git_cache/mod.rs` (`backoff`) | New private pure function beside the existing `supervisor::backoff`. Not duplication: the supervisor's is private, jittered, capped at 30 s and not injectable; handoff-A warn 3 allowed this one. `supervisor.rs` is untouched. | none |
| 2 | info | `src/git_cache/mod.rs` (`Serving`, `Warnings`, `keep_binding`) | Private helpers inside the owning module. `Serving::begin` replaces the old inline success block (the first bind stays inline in `start`, as handoff-A warn 1 asked), so there is one serve path, not two. | none |
| 3 | info | `src/git_cache/maintenance.rs` (`exclusive`, `pass`) | `exclusive` replaces both unbounded `write().await` sites; `run` delegates to `pass`. One path, as handoff-A warn 4 and 8 asked. | none |
| 4 | info | `tests/git_cache.rs`, `tests/docker_runtime.rs` | `upload_pack` is extended with an `Encoding` argument instead of a second request builder. In `docker_runtime.rs` the stand-in-rerun boilerplate is extracted into `with_creates_recording_stand_in` and reused by the old and new tests. `docker_runtime.rs` is outside the brief's listed test scope, but the change is a test-only reuse that keeps the new AC1 test from copying the old one. | none |
| 5 | info | `src/docker.rs`, `src/supervisor.rs`, `src/main.rs` | No code change in `docker.rs` or `supervisor.rs`. `main.rs` changes only a doc comment, so there is no overlap with #299. The unspecified-address refusal is in `git_cache::start` only (one place), and `main.rs`'s existing `Err` arm logs it. | none |

No duplication; extension is clean. No architectural drift: layering, dependency direction (no new imports across modules), naming ("Git cache:" prefix, `with_*` builders) and abstraction level match neighboring code.

## Notes for F
None (PASS).
