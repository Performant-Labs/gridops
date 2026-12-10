# Handoff-A-dup: Phase 7 - Never serve history from an unverified Git cache mirror (#315)  (anti-duplication gate)

**Date:** 2026-12-10
**Branch:** fix/315-git-cache-verify
**Diff base:** 26ddd8fde07acd56e756a1d536078c026aac3d45   **Diff head:** 01fee70ef0477a173406e92532c571a571aaddef
**Reuse map:** none in this run (no `survey.md`); the brief's "Notes for the implementor" and `handoff-A.md` served as the map. `brief.md` is not in the worktree (copy at `refs/aftersight/interrupted/315-A_ARCH-2`).
**Verdict:** PASS

## Summary
F extended the objects the plan named and built no parallel path. The change stays in `crates/gridops-host-agent/src/git_cache/` (`store.rs`, `proxy.rs`, `maintenance.rs`, `mod.rs`) plus its tests and its `docs/fleet-agent.md` section. Check, rebuild and swap reuse the existing `Store` seams: one `ready()` trigger, one `Store::fetch` builder shared by refresh and rebuild, the `staging()` shared by `create` and rebuild, the `command()`/`UPLOAD_PACK_CONFIG` seam shared by serving and the check, and the exclusive-lock pattern. No new module, lock type, serving path or second `git` spawn path was added.

## Findings
| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-host-agent/src/git_cache/maintenance.rs:66` | `maintenance::exclusive` remains as a thin logging wrapper over the new `Store::exclusive`. It is not a duplicate lock path (it delegates), but the two names invite a later split. | Optional: fold the logging into the caller and drop the wrapper. |
| 2 | warn | `crates/gridops-host-agent/src/git_cache/maintenance.rs:101` | `directories()`, `work()` and `remove_leftovers()` add a directory walker beside `mirrors()`. F hoisted the walker out of `mirrors()` and `mirrors()` uses it, so it is not a second copy. | None. |

No duplication; extension is clean. `staging()` at `runner_cache/mod.rs:361` and `playwright_cache.rs:160` are unrelated methods of other caches with the same name, so they are not analogues of the git-cache `staging()`. No drift in layering (`store` imports neither `maintenance` nor `protocol`; `maintenance` imports `store` only; public API of `git_cache` unchanged). F's deviation from A's Phase-3 finding 7 (start-up sweep in `start()`, not in the maintenance task) is documented and is within the same module, so I do not count it as drift.

## Notes for F
None required (PASS).
