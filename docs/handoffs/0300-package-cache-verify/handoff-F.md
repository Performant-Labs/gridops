# Handoff-F: Phase 6 - Integrity pass for the package cache (npm verify, Cargo crate checksums)

**Date:** 2026-12-10
**Branch:** feat/300-package-cache-verify
**Issue:** #300

## What was done
- `crates/gridops-host-agent/src/package_cache/cargo.rs` (new): the pure, filesystem-only Cargo side.
  - `Reason { HashMismatch, NoChecksum, OrphanSrc }`, shown as `hash-mismatch` / `no-checksum` / `orphan-src`.
  - `Eviction { path, reason, bytes }`.
  - `evictions(cargo_home)`: the first hash, outside the lock.
  - `recheck(cargo_home, candidates)` (crate-private): the second hash, under the lock, of the candidates only.
  - `deletion_paths(cargo_home, evictions)` (crate-private): the arguments after `--`, each `.cargo-ok` before its folder.
  - The sparse-index cache parser, the `<name>-<version>` split, and a no-follow, non-blocking reader.
- `crates/gridops-host-agent/src/package_cache.rs`:
  - declares `pub mod cargo;`;
  - adds `pub fn no_runner_running(listing)`, which `should_empty` now calls;
  - adds `PackageCache::npm_verify_args(&self, image)`;
  - adds a `start: Arc<Notify>` field. `starting()` signals it (`notify_waiters`) before it waits for the read lock, and `next_start()` hands the pass its `Notified`.
- `crates/gridops-host-agent/src/docker.rs`:
  - `pub async fn verify_package_cache(cache)`, directly after `remove_package_cache_leftovers`, with its private helpers `start_waiting`, `delete_cargo_evictions`, `verify_npm_cache`, `npm_verify_container` and `remove_container`;
  - a private `throwaway_run(entrypoint)` helper with the shared hardened `docker run` start, now also used by `remove_shared_folder` (its arguments are unchanged).
- `crates/gridops-host-agent/src/main.rs`: `check_package_cache_hourly` calls `verify_package_cache` only when the size check returns `Ok(false)`, and logs its error at warn the same way. No new task.
- `docs/fleet-agent.md`: a new "Integrity pass" subsection under "Package cache" says that a Start cuts a running npm verify short. The "Trust" paragraph says what the pass does and does not cover.

## Design decisions
- **The Start signal (A warn 1).** `starting()` calls `notify_waiters()`, which keeps no permit, so a Start that no pass is listening for is forgotten. That rules out the stale permit `notify_one` would leave.
  - The pass makes its `Notified` and calls `enable()` *before* `checking().await`, and polls that same future through the whole hold. tokio wakes a `Notified` for `notify_waiters()` from the moment it is made. So a Start that waits at any point of the pass is seen: during the lock wait, the listing, the Cargo re-hash or deletion, or the npm verify.
  - The signal is checked without waiting (`poll` with `Waker::noop()`) at two points. After the listing, a waiting Start puts the whole pass off. After the Cargo deletion, it puts npm off. During npm, a `select!` (biased toward the signal) drops the `docker run` client and runs `docker rm -f <name>`.
  - Considered: a counter of waiting Starts. Rejected because it needs decrement bookkeeping in `add_package_cache`, which the brief keeps unchanged.
- **A Start after the listing puts off the Cargo deletion too.** The brief bounds only npm, and says the Cargo part "takes seconds". Stopping there as well makes the Start wait less, and a bad crate only waits an hour. That is no worse than before #300.
- **The npm container's name (A warn 3, not pinned by T).** The name is `gridops-npm-verify-<first 12 hex of SHA-256 of the cache root>`: the same on every pass, and different for two agents on one daemon.
  - `docker rm -f <name>` runs before `run`, as the externals fill does. A failure there skips npm with a warn.
  - `docker rm -f` also runs on the Start signal, and on any `run` error. A `run` error covers `docker()`'s 10-minute timeout and an npm failure, where the `--rm` container is already gone.
  - `remove_container` treats `missing()` and "already in progress" as done.
- **Hardening for the npm container as well:** `throwaway_run` gives it `--rm --pull=never --network none --cap-drop ALL --cap-add DAC_OVERRIDE --cap-add FOWNER`, as the brief asks. The command is `--entrypoint npm`. `npm_verify_args` bind-mounts only `<root>/npm`, at `/c/npm`, and passes `cache verify --cache /c/npm`.
- **The deletion container:**
  - `throwaway_run("rm")`;
  - `--mount type=bind,source=<root>/cargo,target=/c/cargo` and `--workdir /c/cargo`;
  - the image, `-rf --`, then relative paths;
  - each evicted source folder's `.cargo-ok` before the folder (A warn 4).
  - A source entry that is a **link** gets no `.cargo-ok` path. `<link>/.cargo-ok` would resolve through the link, outside the mount, so only the link itself is removed.
- **Bound on the argument list.** `deletion_paths` stops at 256 KiB of path text, and the rest waits for the next pass, with an info line. Without the bound, a pathological pass (thousands of `no-checksum` crates) could hit `E2BIG` and fail every hour. It is still one container per pass.
- **Untrusted tree (A warn 5).**
  - Only `registry/{cache,src}/<index>/<entry>` is walked. Index folders that are links are skipped.
  - Types come from `DirEntry::file_type` and `symlink_metadata`.
  - A `.crate` that is not a regular file is a `NoChecksum` eviction, and is never opened.
  - A file is opened with `O_NONBLOCK`, so a FIFO swapped in opens at once. Its type and `(dev, ino)` are then checked on the open handle against the `lstat` taken before, so a link or FIFO swapped in after the check is never read.
  - The crate has no `libc`, so `O_NONBLOCK` is a constant (`0o4000`) for Linux x86_64/aarch64, the agent's two architectures (`Architecture::{X64, Arm64}`). Other targets get 0. That keeps the inode check, but an open there could still block.
  - The index cache file is read with the same opener, and each folder on its path must be a real folder. The read stops at 64 MiB; a file over that counts as no checksum.
- **A source entry that is not a real folder** (a link or a file) is evicted even when its crate is good, with `NoChecksum`. With no `.crate` it is `OrphanSrc`. Cargo never extracts such an entry, and `rm -rf` removes only the link.
- **The index parser is lenient** about the cache version byte. It skips 5 bytes and the header up to its NUL, then reads `version NUL json NUL` pairs. It also requires the JSON `vers` to equal the version. A misparse can only fail to match, which evicts the crate so Cargo downloads it again. It can never keep a crate whose hash differs.
- **The `<name>-<version>` split:** each `-` followed by a digit is tried from the left. The first split whose index file has a line for exactly that version wins.

## Reuse / extend-vs-new
Extended #298's objects, as the brief says. Nothing parallel was added:
- `PackageCache`: the same value. Its lock, `starting()` / `checking()`, `image()` and the private `used_bytes()` walk are reused for the bytes of a source folder.
- The same `docker ps -q --no-trunc --filter label=…` listing, through the extracted `no_runner_running`, which `should_empty` now calls.
- `docker()` and `missing()`.
- `remove_shared_folder`'s hardening, now in one `throwaway_run` helper that all three throwaway containers share. This is the brief's spec'd refactor-to-extend.
- The hourly loop in `main.rs`.

The one new file, `package_cache/cargo.rs`, is the brief's named location ("Put the Cargo code in `src/package_cache/cargo.rs`").

## Architecture notes for A
- **Layers:** the pure and filesystem code is in `package_cache` (+ `package_cache/cargo.rs`), the Docker code in `docker.rs`, and one call is added in `main.rs`. Dependencies still point `docker` → `package_cache`.
- **New public items:**
  - `package_cache::no_runner_running`;
  - `package_cache::cargo::{Reason, Eviction, evictions}`;
  - `PackageCache::npm_verify_args`;
  - `docker::verify_package_cache`.
- **Crate-private:** `PackageCache::next_start`, `cargo::{recheck, deletion_paths}`, `docker::throwaway_run`.
- **`PackageCache`** has a new private field (`Arc<Notify>`). Clones share it.
- **`remove_shared_folder`** builds its args through `throwaway_run`. They are byte-for-byte the same, and #298's tests still pass.
- **No new dependencies:** `sha2`, `serde` (derive) and `serde_json` were already in the crate.
- **#299 and #303** do not touch `remove_shared_folder` or `package_cache`. `main.rs` changes only inside `check_package_cache_hourly`.

## Deviations from spec / wireframe
- **The warn for a failed npm verify has no exit code.** The brief says "exit code and the tail of stderr", but `docker()` does not return the code. Following A warn 6, the line logs `docker()`'s error with `{error:#}`, which holds npm's stderr. `docker()`'s shared error message was not changed to add the status, because that would be a drive-by edit of a function used everywhere.
- **The whole of npm's stderr is logged, not only its tail.** `docker()` trims it but does not shorten it. `npm cache verify`'s stderr is a few lines.
- **A Start that arrives after the listing also puts off the Cargo deletion,** not only npm (see Design decisions). The brief does not forbid this, and it only shortens the Start's wait.
- No wireframe (no UI).

## Tier 1 self-check (incl. tests now GREEN)
Every run went through the run's build env and process guard: rustc 1.98.1, CI's toolchain.
```
cargo fmt --all --check                                   -> FMT-OK
cargo build -p gridops-host-agent --all-targets           -> Finished
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl
                                                          -> Finished, no warnings
cargo test -p gridops-host-agent --test package_cache
  running 16 tests
  test only_the_exact_value_on_turns_the_package_cache_on ... ok
  test the_cache_is_emptied_only_when_over_the_limit_and_no_runner_runs ... ok
  test npm_cache_verify_gets_the_cache_npm_folder_through_a_bind_mount ... ok
  test no_runner_runs_only_when_the_listing_names_no_container ... ok
  test a_crate_that_does_not_match_its_index_checksum_is_evicted_with_its_source ... ok
  test an_orphaned_source_is_evicted_and_links_are_never_followed ... ok
  test a_gitlab_runner_never_gets_the_package_cache ... ok
  test two_cargo_fetches_sharing_the_runner_cargo_home_both_succeed ... ok
  test the_pass_does_nothing_while_a_runner_runs ... ok
  test a_github_runner_gets_the_package_cache_mount_and_variables_and_nothing_else ... ok
  test a_cached_start_creates_missing_folders_and_refuses_without_a_usable_state_dir ... ok
  test the_hourly_check_empties_a_full_cache_only_when_no_runner_runs ... ok
  test a_start_during_npm_verify_gets_the_lock_within_5_s_and_the_container_is_removed ... ok
  test the_pass_deletes_its_evictions_in_one_hardened_container_after_a_double_dash ... ok
  test npm_cache_verify_runs_in_a_named_container_and_its_failure_is_only_logged ... ok
  test a_start_that_waits_before_npm_verify_begins_still_gets_the_lock_within_5_s ... ok
  test result: ok. 16 passed; 0 failed; finished in 3.79s
cargo test -p gridops-host-agent (all targets)
  lib 30 passed; main 0; dispatch 8; docker_gitlab 11; docker_runtime 1+1+3; git_cache 7;
  package_cache 16; version 1; doctests 0   -- all ok
```
Workspace: `cargo test --workspace --locked --no-fail-fast`. Every test binary passed except one test in
**`gridops-core`**, a crate this change does not touch:
```
gridops_core lib: 436 passed; 1 failed
  fleet_health::classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly ... FAILED
all other binaries ok (gridops-agent 41, gridops-api 194, control_plane_contracts 42, fleet_http 156,
  gridops-core integration tests (all ok), gridops-host-agent (all, as above), gridops-manager 117,
  gridops-reconciler 172, gridops-tart-agent 54)
cargo test -p gridops-core --lib --locked classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly
  x3 -> ok, ok, ok (0.25 s)
```
That test is a 50 ms write-lock speed check. It fails only with its whole lib running in parallel, on a
host with load average 19 on 16 cores (other pipelines). `git diff 66e044a -- crates/gridops-core Cargo.toml Cargo.lock`
is empty, and `gridops-core` does not depend on the host agent. So the binary under test is the same as
on master, and the failure has nothing to do with #300. Flagged for T at Phase 7 to re-run on a quieter host.

## Evidence appendix
`docs/handoffs/0300-package-cache-verify/evidence.md`. It has four facts from unchanged code:
- a Start reaches the lock through `starting()`;
- `docker()`'s `kill_on_drop` and 10-minute timeout, and that its error carries stderr but no exit code;
- `missing()`;
- `used_bytes` does not follow links below its root.

## Tests that look wrong (for T)
None.

## Known issues
- **One `gridops-core` speed test fails under host load.** It is `classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly`, in a crate with no diff on this branch. It passes alone (3/3). See Tier 1.
- **Not tested and not run against real Docker or a real pl-runner image** (Tier 2/3 belong to T, U and S): `--entrypoint npm` with `--cap-drop ALL` and `--network none`, `npm cache verify --cache /c/npm` as root, and `rm -rf --` from the `--workdir`. The stand-in covers the arguments only.
- **tokio's `Notify` guarantee** is from tokio's own documentation (`tokio-1.53.1/src/sync/notify.rs:530`, outside this repository). It says a `Notified` receives `notify_waiters()` wakeups as soon as it is made. T's test (ii) exercises it.
- **The time-of-check/time-of-use race in the walk** has no test, as T noted. The inode comparison and `O_NONBLOCK` are the guard, and they are reviewed by reading only.
- **On targets other than Linux x86_64/aarch64,** `O_NONBLOCK` is 0. The agent ships only for these two architectures.
- **An index cache in a future Cargo format** that the lenient parser cannot read would make every crate `no-checksum`. Every crate would then be downloaded again once per pass while the cache is idle. That costs bandwidth and nothing else, and it shows as info lines.

## Files changed
- `crates/gridops-host-agent/src/package_cache/cargo.rs` (new)
- `crates/gridops-host-agent/src/package_cache.rs`
- `crates/gridops-host-agent/src/docker.rs`
- `crates/gridops-host-agent/src/main.rs`
- `docs/fleet-agent.md`
