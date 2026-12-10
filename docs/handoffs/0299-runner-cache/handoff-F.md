# Handoff-F: Phase 6 - Verified runner cache (action archives, tool cache) and the verify/prune pass

**Date:** 2026-12-10
**Branch:** feat/299-runner-cache (rebased onto `origin/master` 66e044a, which has #297 and #298; see "Deviations")
**Issue:** #299

## What was done
- `crates/gridops-host-agent/src/runner_cache/mod.rs` (new). The whole cache, with no Docker calls:
  - `enabled`;
  - `ActionRef`, with validation through #297's `mirror_path` and a 40-lowercase-hex SHA;
  - `parse_worker_log`, which reads the `Check if action archive '<owner>/<repo>@<sha>' already exists in cache directory` trace;
  - `cleanup_sources`, `CleanupSources` and `WorkerLog`: the testable-roots picker;
  - `RunnerCache`:
    - construction and paths: `new`, `with_upstream`;
    - Start: `runner_args`, `start_args`;
    - archives: `build_archive`, `verify_archives`;
    - tools: `fill_runner_tools` (Prepare's copy-while-hashing), `harvest`;
    - Cleanup: `record_worker_logs`;
    - the pass: `verify_and_expire`, `move_stale_runner_tools_aside`, `removal_leftovers`, `enforce_cap`;
    - background builder: a bounded queue and lazily spawned builder.
- `crates/gridops-host-agent/src/tree.rs` (new). `is_real_dir`, `link_out_of`, `remove_tree` and `remove_tree_blocking`, moved unchanged out of `docker.rs` so that `runner_cache` can reuse them without depending on `docker.rs`.
- `crates/gridops-host-agent/src/docker.rs`:
  - a `runner_cache` field, and `with_runner_cache` in its own `impl` block;
  - Prepare calls `fill_runner_tools` for GitHub targets.
  - Start:
    - `start` is now a wrapper over the unchanged body, renamed `start_runner`, so that every Start failure path removes the per-runner folder;
    - `add_runner_cache` verifies the archives, then holds the lock from creating the folders through `docker create`.
  - Cleanup:
    - the mounts are read once (`container_mounts`), and the worker log is copied with `docker cp` before `docker rm`;
    - after `rm`, it records the worker log and harvests;
    - `remove_shared_folders` also removes `tools/runners/<env>`, through `parse_shared_folders_leftover_in`.
  - `check_runner_cache` (the hourly pass), with `remove_stale_runner_tools` (`docker ps -a` keyed by the environment label) and `remove_runner_folder`.
- `crates/gridops-host-agent/src/main.rs`:
  - reads `GRIDOPS_AGENT_RUNNER_CACHE` and `_MAX_GB` (warn-and-default, as #297 does);
  - the cache stays off with a warning when `GRIDOPS_AGENT_HELPER_SOCKET` is set;
  - starts the hourly task;
  - the module doc lists both settings.
- `crates/gridops-host-agent/src/lib.rs`: `pub mod runner_cache;` and `mod tree;`.
- `crates/gridops-host-agent/src/git_cache/store.rs` and `git_cache/mod.rs`: #297's hardened `git()` changes from `pub(super)` to `pub(crate)` and is re-exported, so the archive builder reuses it (2 lines of code).
- `docs/fleet-agent.md`:
  - a new "Runner cache" section covering:
    - what is cached and how each kind is verified;
    - turning it on, and the helper-socket case;
    - integrity and trust, including the limit of harvest-time hashes;
    - the hourly pass, last use, the 14-day and 30-day expiry and why tools expire by harvest time;
    - the cap and the three-cap worst case;
    - what is not cached, and why;
  - two new settings rows, and the state-dir and helper-socket rows updated.
- `CHANGELOG.md`: an Unreleased/Added entry.

## Design decisions
- **The lock** is one `Arc<tokio::sync::Mutex<()>>` inside the cloneable `RunnerCache` (`lock()` answers an `OwnedMutexGuard`).
  - Who holds it, and for how long:
    - verify, evict, Prepare's copy and the cap: per entry;
    - the archive builder and harvest: only for the final renames (they copy into private staging outside it);
    - Start: around "create folders, then `docker create`", released straight after `create` and not across `feed_secret`, so concurrent Starts aren't serialized for seconds;
    - the pass: across `docker ps -a` and the move-aside of stale per-runner folders. The deletion happens outside it.
  - Alternatives considered:
    - an `RwLock` like #298's. Not needed, because nothing here is shared-read for a long time.
    - holding the lock across the whole Start. Rejected: it would block other Starts while one waits on `feed_secret`.
- **Start's archive check runs before the lock is taken**, one archive at a time under the lock. So a Start never waits for a full re-hash by the pass, and the pass never waits for a Start's full re-hash.
- **"Requeued" after an eviction at Start happens through the next worker log**, never by parsing `<owner>_<repo>`. The runner whose archive was evicted downloads that action itself, and its worker log has a `Check if action archive` line for it, which queues it at that runner's Cleanup. This follows the brief's rule that queue entries carry owner and repository as separate fields and nothing is split back out of the folder name.
- **Tool manifest format** (`<arch>.sha256`):
  - The first line is the SHA-256 of the rest. Then there is one line per node, sorted by relative path:
    - `d <path>`;
    - `f <mode 4-digit octal> <sha256> <path>`;
    - `l <sha256 of the link target bytes> <path>`.
  - A name that is not UTF-8 or holds a line break refuses the entry.
  - File modes are masked to `0o777`, so no setuid or setgid bit is ever recorded or recreated.
  - Verification recomputes the listing from the bytes actually copied (Prepare) or read (the pass), and compares both the text and the self-hash.
- **Harvest's link check runs on the agent-owned staged copy** (`link_out_of`), not on the job's tree. The job can't change the copy between the check and the store. Absolute links and special files are refused during the walk itself.
  - A regular file is opened only after `symlink_metadata` says it is one.
  - After opening, its `dev`/`ino` must match the listing, so a swap is refused.
- **Harvest copies, it does not move.** The per-runner folder is then removed by `remove_shared_folders`, which handles root-owned files.
- **Prepare skips entries the runner folder already has with `.complete`**, so a retried Prepare does not copy again or touch a folder in use.
- **Pass order:** verify and expire, then orphan per-runner folders, then the cap. Entries already evicted for cause are not counted against the cap.
  - The tool expiry check (manifest mtime) runs before the re-hash, so an expired entry is not hashed for nothing.
  - An archive with no `.used` is `expired` 14 days after its `.sha256` was written. An archive with `.used` is `unused` 14 days after `.used`.
- **Stale staging** (`runner-cache/staging/*` older than 2 h) is swept by the pass. The fetch timeout is 30 min, so live work is never swept.
  - Leftover moved-aside folders in `runner-cache/removing/` are retried every pass.
  - If no image is known yet, a folder that `remove_tree` can't delete stays there until a runner has used the cache.
- **The background builder** is one task at a time, with a queue bounded at 32 and deduplicated by action. It is spawned lazily on the current Tokio runtime, so `RunnerCache::new` needs none, as T's contract requires.
- **`.complete` marker:** checked against `actions/toolkit` `packages/tool-cache/src/tool-cache.ts` (`find`: `fs.existsSync(\`${cachePath}.complete\`)`, line 527; `_completeToolPath`, line 685) as the brief asked. An empty file `<arch>.complete` beside `<arch>`.
- **A Cleanup of a GitLab runner** (`request.prepared` is GitLab) skips the runner cache, so there is no futile `docker cp` of a GitHub worker log.

## Reuse / extend-vs-new
- Extended **`DockerRuntime`** with a `with_runner_cache` seam in its own `impl` block, as the brief specifies (matching `with_git_cache`/`with_package_cache`). `DockerRuntime::new`'s signature is unchanged.
- Extended **`parse_shared_folders_leftover`** to recognize direct children of the passed `tools/runners` root (`parse_shared_folders_leftover_in`), as the brief requires. The one-argument form remains as a `#[cfg(test)]` wrapper, because the existing unit tests in `docker.rs` call it and F does not edit tests.
- **Reused** `remove_shared_folder`/`remove_shared_folders`, `link_out_of`, `remove_tree`, #297's `git()` and #297's owner/repository validator (`mirror_path`).
- **New module** `runner_cache` is the brief's own Work item ("`runner_cache/mod.rs` (new)").
- **New module** `tree.rs` is the one structural addition not named in the brief. It is a spec'd refactor-to-extend. The brief says both "reuse `link_out_of`" and "reuse `remove_tree`", and also "`docker.rs` depends on `runner_cache`, never the reverse". Both helpers lived in `docker.rs`, so reusing them from `runner_cache` needs them in a neutral place. The functions moved unchanged, and `docker.rs` now imports them.

## Architecture notes for A
- **Layers:** host agent only. There is no change to `gridops-core`, the fleet protocol, `HelperRequest`, the journal or the server.
- **Dependency direction:**
  - `docker` → `runner_cache` → `tree`, `git_cache` (for `git` and `mirror_path`);
  - `docker` → `tree`;
  - `runner_cache` never imports `docker`.
- **New public interface:** `gridops_host_agent::runner_cache::{enabled, ActionRef, parse_worker_log, cleanup_sources, CleanupSources, WorkerLog, RunnerCache, DEFAULT_MAX_GB, BYTES_PER_GB}`, `DockerRuntime::with_runner_cache` and `docker::check_runner_cache`.
- **Shared code touched:**
  - `git_cache::store::git` visibility (`pub(super)` → `pub(crate)`, plus a `pub(crate) use` in `git_cache/mod.rs`);
  - the four helpers moved to `tree.rs`;
  - `DockerRuntime::start` split into a wrapper and `start_runner` (the body is unchanged except for the two cache lines and `drop(runner_cache)` after `create`);
  - the Cleanup arm, which reads the mounts once and adds two runner-cache calls around `docker rm`.
- **No new crate dependencies:** it uses `sha2`, `uuid`, `tokio` and `anyhow`, all of which are already there.

## Deviations from spec / wireframe
- **Rebase:** at the brief's instruction, I rebased the branch onto `origin/master` (66e044a) before implementing.
  - The branch was local only (not on the remote), and its 4 commits held only the run's handoff docs and T's test file, so the rebase replayed cleanly. No force push is involved.
  - The pipeline commit SHAs changed: t-red is now 8a47fa9.
- **"Deleted and requeued"** at Start: the requeue is the next worker log's `Check if action archive` line, not an immediate queue entry (see Design decisions). The effect is the same within the same job's Cleanup.
- **Fast path:** none. The brief says to add size-and-mtime only if a full hash is measured above 1 s per start on Io. I could not measure on Io, so Start always hashes fully (see Known issues).
- **A Start failure removes the per-runner folder without the cache lock.** No other actor mounts it: the pass only takes folders over an hour old with no container, and an interleaving with the pass's rename is harmless.
- **The docs row for `GRIDOPS_AGENT_HELPER_SOCKET`** now says the Git cache, the package cache *and* the runner cache do not run with it. The package cache was already off with a helper socket (`main.rs` `package_cache()`), so this is a factual completion of the row I was editing.
- **Wireframe:** N/A (no UI).

## Tier 1 self-check (incl. tests now GREEN)
All runs used the run's build env and process guard (rustc and clippy 1.98.1, as CI uses).

**T's suite, now GREEN (16/16):**
```
cargo test -p gridops-host-agent --test runner_cache
running 16 tests
... (all 16) ... ok
test result: ok. 16 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.58s
```

**Format:**
```
cargo fmt --all -- --check  ->  FMT_OK
```

**Clippy, CI's exact command:**
```
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl
CLIPPY_EXIT=0
```

**The host agent's whole suite:**
```
cargo test --locked -p gridops-host-agent   TEST_EXIT=0
  lib 30, main 0, dispatch 8, docker_gitlab 11, docker_runtime 1+1+3, git_cache 7, package_cache 7, runner_cache 16, version 1
```

**CI's version smoke:**
```
GRIDOPS_BUILD_NUMBER=4242 GRIDOPS_COMMIT=abcdef0 cargo run --quiet --locked -p gridops-host-agent -- --version
gridops-host-agent 0.2.0+build.4242 (abcdef0)
```

**The whole workspace:**
```
cargo test --workspace --locked --no-fail-fast
```
Every test binary passes except one test in `gridops-core`:
```
fleet_health::classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly ... FAILED
```
Run alone, it passes:
```
cargo test --locked -p gridops-core --lib classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly
test result: ok. 1 passed (0.29s)
```
This is environmental (see Known issues): `gridops-core` is byte-identical to `origin/master` on this branch (`git diff --stat origin/master -- crates/gridops-core` is empty), and it does not depend on the host agent.

## Evidence appendix
`docs/handoffs/0299-runner-cache/evidence.md`. It covers:
- `remove_shared_folder`'s throwaway-container removal;
- #297's `git()` hardening;
- the `mirror_path` validator;
- `uses_externals_cache` as the `shared` condition;
- the socket runner's existing `<work>/_tool`;
- the work root and state dir sharing one file system under the systemd unit.

## Tests that look wrong (for T)
None.

## Known issues
- **`gridops-core` timing test under full-workspace load.** `classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly` failed in both full `cargo test --workspace` runs on this machine, and passed when run alone. That crate is unchanged here and doesn't depend on the host agent, so its test binary is the same as `master`'s. It is a 50 ms lock-hold timing check, sensitive to machine load (parallel debug builds and tests). Not caused by this change; T/S may want to confirm on CI.
- **Hash cost at Start was not measured on Io.** Start re-hashes every archive (a typical set is a few MB). The brief's size-and-mtime fast path is deliberately not built. If S or the operator measures more than 1 s per start on Io, that is the follow-up.
- **FIFO race in harvest (narrow).** A regular file is opened only after `symlink_metadata` says it is one, and its `dev`/`ino` is checked after opening. If a still-running process replaced it with a FIFO in between, `open` would block that blocking-pool thread. At Cleanup the runner container is already removed. Only a socket-profile job's own sibling containers could still be running, and the runner normally stops those. Fixing it needs `O_NONBLOCK`/`O_NOFOLLOW`, whose values are per-architecture without a `libc` dependency.
- **Root-owned files** a job made unreadable (for example `0600` as root) make harvest refuse that entry, as "a file the agent cannot read". This is safe, but such a tool is never cached. pl-runner's setup actions write world-readable trees.
- **Not exercised by tests** (as T's handoff lists): the `main.rs` wiring (the `_MAX_GB` parse, off with a helper socket, the hourly interval); the background builder and requeue; a socket Start's rename to `<work>/_tool` and its `EXDEV` fallback (absolute roots); root-owned files; the lock; log lines.
- **Non-Unix builds** compile through a `platform` fallback (no modes, and symlinks are refused). The agent ships only for Linux and macOS.

## Files changed
- `crates/gridops-host-agent/src/runner_cache/mod.rs` (new)
- `crates/gridops-host-agent/src/tree.rs` (new)
- `crates/gridops-host-agent/src/docker.rs`
- `crates/gridops-host-agent/src/main.rs`
- `crates/gridops-host-agent/src/lib.rs`
- `crates/gridops-host-agent/src/git_cache/mod.rs`
- `crates/gridops-host-agent/src/git_cache/store.rs`
- `docs/fleet-agent.md`
- `CHANGELOG.md`
