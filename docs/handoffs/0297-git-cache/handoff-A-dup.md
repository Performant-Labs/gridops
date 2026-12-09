# Handoff-A-dup: Phase 7 - Per-machine Git cache for ephemeral runners (#297)  (anti-duplication gate)

**Date:** 2026-12-09
**Branch:** feat/297-git-cache
**Diff base:** decc23d8534170b8c5289dfec4fbea65f1aa4572   **Diff head:** 28301e98e148bb0919cac4ee951243aaa4cf18ea
**Reuse map:** none (no `survey.md`); the brief's Work list and `handoff-A.md` (warn 1-8) stand in for it
**Verdict:** PASS

## Summary
F extended the existing objects and built no parallel path. `DockerRuntime` got a `with_git_cache` builder and one 3-line addition in the GitHub branch of `start`. `GridOps`-level layers (`gridops-core`, `HelperRequest`, the journal) are untouched. The new `git_cache/` module is the one the brief names. The crate has no inbound listener, proxy, CA, git-mirror or upload-pack code to extend, and the only other listener in the workspace is the Tart agent's axum server, a different crate and role.

## Findings
| # | Severity | File:line | Finding | Suggested fix |
|---|---|---|---|---|
| 1 | warn | `crates/gridops-host-agent/src/git_cache/store.rs:404` | `git()` is shaped like `docker()` in `docker.rs:1390` (timeout, kill_on_drop, stderr in the error). It is a separate function and not a shared one. This is justified: `docker()` is private to its module, hard-codes `docker`, and the cache needs env shielding (`GIT_*` removal, `GIT_CONFIG_*` for secrets) that `docker()` has no use for. No other `Command::new("git")` exists in the agent. | None now. If a third child-process helper appears, lift the common timeout/kill/stderr wrapper into one place. |
| 2 | warn | `crates/gridops-host-agent/src/git_cache/maintenance.rs:196` | `size()` is a small directory walk. `docker.rs` has a tree walk (`docker.rs:1296-1388`) but it removes a tree and does not measure one, so there is nothing to reuse. | None. |
| 3 | warn | `crates/gridops-host-agent/src/git_cache/store.rs:101` | `lock()` (poison-tolerant `Mutex` guard) is a local copy of what `docker.rs` does for `last_problem`. It is trivial and module-private. | None; fold into a crate helper only if a third use appears. |

Earlier warns re-checked and honoured: the `with_*` builder seam (warn 2), the `--mount ...,readonly` form via `runner_args` (warn 3), reqwest for every upstream call with hyper used only on the inbound side (warn 4), aws-lc-rs named explicitly with no process default (warn 5), secrets in `SecretString` / sensitive headers and env-only to children (warn 6), the doc statements about inbound connections updated in `lib.rs`, `main.rs` and `fleet-agent.md` (warn 7), `mod.rs` directory layout with tests in `tests/` (warn 8). The cache runs only in `serve`'s in-process branch (warn 1), and `GRIDOPS_AGENT_HELPER_SOCKET` set logs a warning and starts no cache. GitLab and native runners are unchanged. No drive-by edits to shared code: `docker.rs` +15, `lib.rs`, `main.rs` are the files the brief names. `flate2` is beyond the brief's dependency list, but it is already in the lock, is workspace-declared, and F justified it in `handoff-F.md`.

## Notes for F
None; no block.
