# Handoff-F: Phase 6 (S rework, round 1) - Verified runner cache (action archives, tool cache) and the verify/prune pass

**Date:** 2026-12-10
**Branch:** feat/299-runner-cache (base for this round: 3a43c29)
**Issue:** #299

This round covers only the Spec Auditor's REWORK (`handoff-S.md`): findings 1 and 2, plus advisory 1. The first-round
implementation handoff is this file as committed in 34e90ff (`git show 34e90ff:docs/handoffs/0299-runner-cache/handoff-F.md`).
Its design decisions, reuse map and architecture notes still apply unchanged.

## What was done
- `crates/gridops-host-agent/src/runner_cache/mod.rs`:
  - **Finding 1 (bounded worker-log read):**
    - `read_worker_logs` dedupes with a `HashSet<ActionRef>` and keeps first-seen order in the returned `Vec`, so the cost is linear instead of quadratic.
    - It reads at most `MAX_WORKER_LOGS` (16) `Worker_*.log` files, and it no longer collects the whole folder listing first.
    - `MAX_LOG_BYTES` (64 MiB) is now one budget for all the logs together, not 64 MiB per file.
    - It parses line by line and stops at `pub const MAX_WORKER_LOG_ACTIONS` (256) distinct actions.
    - An unreadable or missing `_diag` still gives an empty list, as before.
    - The `record_worker_logs` doc now says its answer is at most `MAX_WORKER_LOG_ACTIONS`.
  - **Finding 2 (one seam for the socket decision):**
    - A private `enum Mount { Archives, Tools }` and `fn mounts(shared) -> &'static [Mount]` are now the only place where "a runner sharing the socket gets the archives only" is decided.
    - `runner_args(environment, shared)` (public signature unchanged) flattens `mounts(shared)` through `mount_args`.
    - `start_args(environment, work)` iterates `mounts(work.is_some())`. For each part it calls `set_up`, which does the same `create_dir_all(actions)` / `shared_folder(...)` with the same warnings as before, and keeps that part's arguments only if the setup succeeded. Then it renames into `<work>/_tool` for a socket runner, after the arguments as before.
    - The socket test (`tests/runner_cache.rs:897-922`) now guards the decision production uses.
  - **Advisory 1:** `check_archive` maps a `spawn_blocking` join error to an `io::Error`, which falls into `HashMismatch`. It fails closed: the archive is evicted and rebuilt.
- `docs/fleet-agent.md`: the "What gets cached" bullet now states the worker-log bound (16 files, 64 MiB in all, first 256 distinct actions).
- `docs/handoffs/0299-runner-cache/evidence.md`, `decisions.md`: entries appended for this round.

## Design decisions
- **Bound values.** 256 actions and 16 files are generous: an ephemeral runner writes one worker log, and a real job names tens of actions. The constant is `pub` so T's count-based test can use it instead of copying the number. I made the byte limit a total rather than per-file. Otherwise 16 files of 64 MiB each would still let the agent read 1 GiB per Cleanup.
- **Order.** First-seen order is kept, as before, so the same actions are queued in the same order (the queue is bounded at 32).
- **Finding 2, option (a).** This is the option S preferred. I considered passing setup outcomes into `runner_args`, but that would change its public signature and T's test. I also considered filtering the strings `runner_args` returns, which is fragile. Instead, the part list is the shared decision, and turning a part into arguments (`mount_args`) is shared too. Start adds only its side effects (`set_up`, the socket rename).

## Reuse / extend-vs-new
Unchanged from the first round. This round extends `read_worker_logs`, `runner_args` and `start_args` in place, and adds nothing parallel.

## Architecture notes for A
- None at the module level. No new module, no new dependency, no change to dependency direction.
- The only public-surface change is one new public constant, `runner_cache::MAX_WORKER_LOG_ACTIONS`. The `Mount`, `mounts`, `mount_args`, `set_up` and `MAX_WORKER_LOGS` additions are private.

## Deviations from spec / wireframe
None. The brief caps the log read size. This round adds the per-Cleanup action and file-count bounds that S asked for, and the docs now say so.

## Tier 1 self-check (incl. tests now GREEN)
All runs used the run's build env and process guard (toolchain 1.98.1, clippy 0.1.98).
```
$ cargo fmt --all -- --check
FMT-OK
$ cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl   # CI's command
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 26.06s
CLIPPY-EXIT=0
$ cargo test -p gridops-host-agent
test result: ok. 30 passed   (lib unit tests)
tests/dispatch.rs        ok. 8 passed
tests/docker_gitlab.rs   ok. 11 passed
tests/docker_runtime.rs  ok (1 + 1 + 3)
tests/git_cache.rs       ok. 7 passed
tests/package_cache.rs   ok. 7 passed
tests/runner_cache.rs    ok. 16 passed; 0 failed
tests/version.rs         ok. 1 passed
```
I also ran plain `cargo clippy --workspace --all-targets -- -D warnings` without CI's `-A` flag. It fails on `gridops-tart-agent`, on the `unused_async_trait_impl` lint that CI allows. That crate is not touched here.

## Evidence appendix
`docs/handoffs/0299-runner-cache/evidence.md`. This round appended two entries:
- Start passes a work folder exactly when the runner shares the socket (`docker.rs:583-585`).
- Cleanup awaits `record_worker_logs` before the harvest and the folder removal (`docker.rs:657-666`).

## Tests that look wrong (for T)
None wrong. Two follow-ups are T's to make (I edited no test):
- **Finding 1 needs a new test.** It should be count-based and go through `record_worker_logs`. Write a `_diag/Worker_*.log` with more than `runner_cache::MAX_WORKER_LOG_ACTIONS` distinct valid lookup lines, and assert the answer is `<= MAX_WORKER_LOG_ACTIONS`. A good choice is `== MAX_WORKER_LOG_ACTIONS` with SHA-like names generated from a counter. Use an offline cache, so the queued builds never reach a network. The queue holds at most 32.
- **Finding 2.** `a_runner_sharing_the_socket_gets_the_archives_and_no_second_tool_cache` needs no change: it now exercises the production decision through `runner_args` -> `mounts`. A mutation of `mounts(true)` that adds `Mount::Tools` would now fail both that test and a socket Start.

## Known issues
- An action past the 256th distinct one in a runner's logs is ignored for that Cleanup. Its `.used` is not refreshed and no build is queued for it. This is the intended bound, and the next runner that names it within the bound picks it up again.
- S's other advisories stay open as follow-ups: the unmeasured re-hash on the lossy host, untested wiring, the `docker cp` of the whole `_diag`, A-dup's two warns, the load-sensitive timing tests and the unnumbered #298 follow-up issue.

## Files changed
This round:
- `crates/gridops-host-agent/src/runner_cache/mod.rs`
- `docs/fleet-agent.md`

All of the branch's production files (both rounds):
- `crates/gridops-host-agent/src/runner_cache/mod.rs` (new)
- `crates/gridops-host-agent/src/tree.rs` (new)
- `crates/gridops-host-agent/src/docker.rs`
- `crates/gridops-host-agent/src/main.rs`
- `crates/gridops-host-agent/src/lib.rs`
- `crates/gridops-host-agent/src/git_cache/mod.rs`
- `crates/gridops-host-agent/src/git_cache/store.rs`
- `docs/fleet-agent.md`
- `CHANGELOG.md`
