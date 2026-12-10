# Handoff-A: Phase 3 - Integrity pass for the package cache (npm verify, Cargo crate checksums)  (up-front plan review, round 2)

**Date:** 2026-12-10
**Branch:** feat/300-package-cache-verify
**Brief reviewed:** docs/handoffs/0300-package-cache-verify/brief.md (amended after round 1, blob `fef4e5f`)   **Reuse map:** none (no `survey.md`). The brief's "Code layout" and "Notes for the implementor" stand in for it.   **Wireframe:** N/A (no UI)
**Verdict:** PASS

## Summary

PASS: no block findings and 6 warns. Round 1's block, Start's unbounded wait on the lock, is resolved. The brief now settles three things:

- what runs outside #298's lock and what runs under it;
- a Start interrupts a running `npm cache verify` (option (a));
- the verify container is always stopped with `docker rm -f`, never only by dropping the `docker()` future. AC5 pins the limit at 5 s.

All seven round-1 warns are folded in, and the plan still extends #298's module, lock, listing and hourly loop with no parallel path. The new warns are details of how to build the chosen design. F and T should read them before writing code. The most important is warn 1: the obvious ways to use a `Notify` either lose a Start's signal or keep a stale one.

Round 1's review (BLOCK, 1 block and 7 warns) is in git at commit `e9e5270`.

## Resolved findings

- **[R-1]** **[B-1]** "The brief requires a bounded hold but names no mechanism, and the existing lock cannot bound it." The brief's new "What runs where, and under which lock" section resolves it:
  - **Cargo hashing** runs outside the lock, on a blocking thread.
  - **Cargo work under `checking()`** takes seconds: the listing, a re-hash of only the candidates, and one deletion container.
  - **npm verify** runs under `checking()` but a Start can interrupt it. `PackageCache::starting()` signals before it waits for the read lock, so `add_package_cache` does not change. The pass waits on the named container and that signal together. On the signal it runs `docker rm -f <name>` and releases the lock.
  - **The container is always stopped** this way (or ends by itself), never only by dropping the `docker()` future.
  - **AC5** pins the limit: a Start gets the lock within 5 s and the container is removed with `docker rm -f`.

  (The task text could not read the earlier findings, so the label B-1 is this review's own numbering of round 1's only block finding.)

Round-1 warns 2 to 8, all folded in:
- one hardened deletion container per pass instead of `remove_shared_folder`;
- the split between `package_cache` and `docker.rs`;
- `no_runner_running(listing)`, which `should_empty` also calls;
- the untrusted-tree rules;
- the entry point `docker::verify_package_cache`, the `Ok(false)` hook in `main.rs` and the file `package_cache/cargo.rs`;
- log levels and the "Package cache …" prefix;
- one extended stand-in `docker`.

## Findings

| # | Severity | Plan element | Drift dimension | Finding | Suggested fix |
|---|---|---|---|---|---|
| 1 | warn | "`PackageCache::starting()` signals the pass … (for example a `tokio::sync::Notify` …)"; "It waits on the container and on that signal together" | cross-cutting (concurrency) | **The obvious ways to use `Notify` break the design in one direction or the other.**<br>- **`notify_one()` keeps a stale permit.** A Start that arrives when no pass is waiting stores a permit. Between two passes (an hour), any Start stores one. The next pass's first `notified()` then completes at once, so on any machine that had a Start in the last hour, the npm verify is cut short right away and effectively never runs. No acceptance criterion would notice.<br>- **`notify_waiters()` with the `Notified` made at the wait loses signals.** A Start that signals while the pass already holds the lock but is not yet waiting (during the `docker ps` listing, the Cargo re-hash, or the deletion container) wakes nobody. It then waits for the whole verify, up to `docker()`'s 10-minute timeout (`docker.rs:1515-1523`). That is round 1's failure, in a narrower window, and AC5 as worded would not catch it. | The signal must count from the moment the pass starts to take the lock, and must not carry over from earlier Starts. One way:<br>- Start calls `notify_waiters()`.<br>- The pass creates its `Notified` and calls `Notified::enable()` *before* `checking().await`, and polls that same future through the whole hold.<br>- Before it starts npm, the pass checks whether the signal has already fired. If it has, it skips npm, logs at info and releases the lock.<br>- `tokio::sync::RwLock` is fair, so a Start already queued before `enable()` gets its read lock before the pass's write.<br>A counter of waiting Starts, which the pass reads after it takes the lock, also works.<br>T could pin both directions: (i) a Start that finished before the pass does not cut the verify short; (ii) a Start that begins waiting while the pass holds the lock, before npm starts, still gets the lock within 5 s. |
| 2 | warn | AC5: "the existing stand-in `docker` in `tests/package_cache.rs`, whose `run` sleeps; extend that stand-in" | pattern consistency (test harness) | **The stand-in's `run` does not sleep today.**<br>- It records `run-args`, then empties only a folder mounted at `/w` under the test's state dir, and refuses anything else with exit 1 (`tests/package_cache.rs:96-110`).<br>- `rm` only echoes its last argument (`:94`).<br>- As written, the npm container and the deletion container would both be refused. | Read AC5 as "extend the stand-in's `run` so that it sleeps" (T's job, no new stand-in):<br>- **npm verify container:** one branch, keyed on the `--name gridops-npm-verify-…` (or on `npm cache verify`), that blocks until the `rm -f` for that name is recorded, or until a cap so a broken pass cannot hang the test.<br>- **Deletion container:** one branch that records its arguments and deletes the given relative paths only inside the mounted `cargo/` under the state dir.<br>- `run-args` holds only the last `run`, so keep a log per container to record both containers' arguments. |
| 3 | warn | "a named container (`gridops-npm-verify-<id>`, no runner label)"; "The container itself is always stopped this way (or ends by itself)" | cross-cutting (failure handling); naming | **What `<id>` is, and how a leftover verify container is removed, is not stated.**<br>- If the agent dies or restarts during a verify, it loses the lock with its process. The `--rm` container keeps running, and it has no runner label, so no listing, `owned()` or Cleanup ever sees it.<br>- Runners can then start while it garbage-collects the npm cache. cacache tolerates this (the next read refetches), but it breaks "only while no runner runs".<br>- The precedent is the externals fill container. It has a deterministic name (`gridops-externals-{name}`), and the agent runs `docker rm -f` on that name before it creates the container (`docker.rs:1362-1365`). | - Give the verify container a name that is deterministic per cache: one fixed suffix, or one derived from the state dir so that two agents on one daemon cannot collide.<br>- Run `docker rm -f <name>` before the `run`, as the externals fill does.<br>- Run `docker rm -f <name>` on every way the wait can end other than the container ending by itself: the Start signal, `docker()`'s 10-minute timeout, and an error. Treat "no such container" or "removal already in progress" as done (`missing()`). |
| 4 | warn | Deletion: "deletes the pass's whole eviction list as relative paths passed as separate arguments after `--`" | cross-cutting (partial failure) | **The order of the paths, and what they are relative to, are not stated.**<br>- Cargo uses an extracted `src/<name>-<version>/` as it is when its `.cargo-ok` marker is present.<br>- If the deletion container dies part-way through a folder (a Docker daemon restart, a host reboot), the folder can be left half-deleted with its marker still in place. Every job then fails on that crate until the next idle pass repairs it.<br>- The relative paths also need a working directory inside the mount. | - For each evicted `src` folder, put `<folder>/.cargo-ok` in the list before `<folder>`. `rm` handles its operands in order, so the marker goes first, and Cargo extracts the folder again if the deletion is cut short.<br>- Set the container's working directory to the mount target (`--workdir`), or join each path onto the mount target, so the relative paths resolve inside the mounted `cargo/`. AC6 can check the recorded order and `--workdir`. |
| 5 | warn | "Cargo, outside the lock: walk … and hash the `.crate` files"; "Untrusted tree … never read through" | cross-cutting (untrusted input) | **The hashing walk runs while jobs can write the tree, so checking the type by path leaves a race.**<br>- `symlink_metadata` checks the path, and a later `File::open` follows whatever the path is by then.<br>- A job that swaps a `.crate` for a FIFO between the check and the open makes `open` block forever on the `spawn_blocking` thread. The hourly loop then stalls, and with it #298's size check, until the agent restarts.<br>- A link swapped in only makes the agent hash a file it can read. Nothing is logged, and the link is evicted. | - Check the type on the opened handle (`File::metadata`) before reading, and read only a regular file.<br>- Make sure the open itself cannot block. Either put a timeout on the walk's `spawn_blocking` handle, so the loop goes on and logs a skip, or open with `O_NONBLOCK` through `OpenOptionsExt::custom_flags`. The crate has no `libc`, so the constant has to be stated, and the brief allows no new dependencies.<br>- `used_bytes` only stats files, so it is not affected. |
| 6 | warn | Logging: "Warn: a failed `npm cache verify` (exit code and the tail of stderr)" | pattern consistency | **`docker()` does not give the exit code.**<br>- Its error carries the subcommand and stderr, not the status (`docker.rs:1529-1534`).<br>- With `--rm`, `docker inspect` cannot read the code afterwards. | - Log `docker()`'s error with `{error:#}`, as `main.rs:436` does. That holds stderr.<br>- If the exit code is required, add the status to `docker()`'s one `ensure!` message. Do not add a second `Command::new("docker")` path for this container. |

No duplication or layering drift. The plan extends #298's `PackageCache`, its lock, its container listing and its hourly loop. It keeps the pure and filesystem code in `package_cache` (`package_cache/cargo.rs`) and the Docker code in `docker.rs`. The `remove_shared_folder` refactor is named in the brief, so it is a spec'd refactor-to-extend, not a drive-by edit. #299's brief (branch `feat/299-runner-cache`) does not change `remove_shared_folder` or add a `docker run` helper, so the two slices do not overlap there.

## Notes for O

None required (PASS). Warns 1 to 6 go to T and F through this file. Warn 1 is the one most worth T pinning with a test, because no current acceptance criterion would catch either way it can go wrong.

## Patterns referenced

- `crates/gridops-host-agent/src/package_cache.rs`: the `PackageCache` value (`Arc`-shared `lock` and `image`), `starting()` / `checking()` (`:112-120`), `should_empty`, `used_bytes`.
- `crates/gridops-host-agent/src/docker.rs`: `add_package_cache` (`:432-458`), `check_package_cache` and `remove_package_cache_leftovers` (`:475-531`), `remove_shared_folder` (`:964-994`), the externals fill container's `rm -f` before create (`:1362-1385`), `docker()` and `missing()` (`:1515-1544`).
- `crates/gridops-host-agent/src/main.rs:425-442`: `check_package_cache_hourly`.
- `crates/gridops-host-agent/tests/package_cache.rs:60-115`: the stand-in `docker`.
- `docs/fleet-agent.md:532-625` (the package-cache section); #299's brief on `feat/299-runner-cache` (no overlap with this slice).
