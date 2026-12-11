# Handoff-F: Phase 6 - Playwright browser cache on the machine, verified by hash

**Date:** 2026-12-10
**Branch:** feat/304-playwright-cache (base 9731c0d)
**Issue:** #304

## What was done
- `crates/gridops-host-agent/src/verified_tree.rs` (new, crate-private): the verified-tree code moved out of `runner_cache` (rule 1, A finding 2). It holds:
  - `copy_tree`, `Node`, `copy_file`, `copy_checked`, `verify_entry`;
  - the manifest text and check (`manifest_text`, `manifest_matches`; one code path for both caches);
  - `stage_harvest` (now with a `skip` list of top-level names), `place_harvest`;
  - `CopyError`, `Reason`, `PassSummary`;
  - entry `entry_bytes`/`remove_entry`, `new_staging(staging, kind)`;
  - the per-runner folder lifecycle: `move_stale_aside(runners, removing, owned, on_moved)`, `remove_stale_staging`, and `ORPHAN_AFTER`/`STAGING_STALE_AFTER`.

  It takes no lock and does no logging.
- `crates/gridops-host-agent/src/tree.rs`: gains the small filesystem helpers `children`, `file_name`, `with_suffix`, `modified`, `older_than`, `tree_bytes`, `touch`, `hex`, `is_direct_child`, `shared_folder` and the `platform` module, all moved unchanged from `runner_cache`.
- `crates/gridops-host-agent/src/runner_cache/mod.rs`: the moved code is gone, and the cache calls the shared modules instead. Every call site keeps its behaviour:
  - `stage_harvest(.., &[])`;
  - `StoreEntry::bytes`/`remove` and `new_staging` delegate to the shared module;
  - `move_stale_runner_tools_aside` and the staging sweep call the shared lifecycle functions and keep their `Runner cache:` log lines.
- `crates/gridops-host-agent/src/playwright_cache.rs` (new, `pub mod`). Public items: `enabled`, `DEFAULT_MAX_GB = 10`, `PlaywrightCache::new(state_dir, max_bytes)`, `root`, `max_bytes` and `runner_args(environment)`. Crate-private:
  - the Prepare fill, `start_args`, `mounted_folder` and `harvest`;
  - the pass: `verify_and_expire` (re-hash, `no-manifest`, `expired` by the manifest's mtime, orphan manifests, stale staging), `move_stale_runner_folders_aside`, `removal_leftovers`, and `enforce_cap` (oldest harvest first, down to 90%, `store/` only);
  - the hand-written name check `^[a-z_]+-[0-9]+$` and the `INSTALLATION_COMPLETE` regular-file check;
  - its own `RwLock` and its own remembered image.
- `crates/gridops-host-agent/src/docker.rs`:
  - the `playwright_cache` field;
  - `#[must_use] with_playwright_cache` in its own `impl` block, with the Start part (`add_playwright_cache`), the failed-Start removal and the Cleanup parts before and after `docker rm`;
  - Prepare fills the folder (GitHub only), and Start takes the runner cache's lock, then the Playwright cache's;
  - a failed Start removes the folder; Cleanup harvests after `docker rm` and before `remove_shared_folders`;
  - `pub async fn check_playwright_cache` beside `check_runner_cache`, with one shared `owned_environments()` (`docker ps -a`) helper for both passes;
  - `parse_shared_folders_leftover_in` takes `&[&Path]` roots;
  - `remove_runner_folder` takes the cache's name for its warning (A finding 3).
- `crates/gridops-host-agent/src/lib.rs`: `pub mod playwright_cache;` and `mod verified_tree;`.
- `crates/gridops-host-agent/src/main.rs`:
  - one `max_gb(name, default)` warn-and-default helper, used by the runner cache and the Playwright cache (rule 7);
  - `playwright_cache()`, which stays off with `GRIDOPS_AGENT_HELPER_SOCKET` and logs a warning;
  - its own hourly task, `check_playwright_cache_hourly`;
  - wiring into `serve`, and the module doc.
- `docs/fleet-agent.md`:
  - two settings rows, and `playwright-cache` added to the `STATE_DIR` and `HELPER_SOCKET` rows;
  - a new "Playwright browser cache" section: how runners use it, the image override (rule 5), the layout, turning it on, integrity and trust, the hourly pass, and Disk use with the four-cap worst case plus one copy of each store per running GitHub runner;
  - the runner cache's worst-case line now points to that section.
- `CHANGELOG.md`: an Unreleased "Added" entry (#304).

## Design decisions
- **Where the shared code lives.** It goes in a neutral `verified_tree.rs` beside `tree.rs`, not in `runner_cache`. Generic filesystem helpers and `platform` go in `tree.rs`, as rule 1 and A finding 2 ask, so neither cache imports from the other.
  - `is_direct_child` moved to `tree.rs`. It is a plain path check, and A said either module is acceptable.
  - I chose free functions `entry_bytes`/`remove_entry` over a shared entry struct. Each cache's `StoreEntry` keeps its own fields (the runner cache's has tool, version and arch), so the shared part is the two operations.
- **The `DEPENDENCIES_VALIDATED` skip** is a `skip: &[&str]` of top-level names on `stage_harvest`/`copy_tree`. A skipped name is neither copied nor listed nor inspected. The runner cache passes `&[]`, so its manifests stay byte-identical.
- **Locks (rule 4, A finding 4).**
  - Prepare takes the shared lock per entry, never across the whole fill.
  - The pass re-hashes under the shared lock.
  - Eviction, by Prepare or the pass, takes the exclusive lock and evicts only if the entry folder is still the same one. The check compares dev/inode from `symlink_metadata`. Without it, a pass eviction followed by a fresh harvest between the two lock phases could delete the new, good entry.
  - Harvest stages outside any lock and takes the exclusive lock only for `place_harvest`.
  - The pass's `docker ps -a` and move-aside run under the exclusive lock, as #299 does under its mutex.
  - Start holds the shared lock from creating the folder until `docker create`.
  - The bound is documented as "at most one entry's copy", not "never".
- **A manifest-less entry seen by Prepare** is evicted under the exclusive lock, after the identity re-check. Harvest renames entry and manifest together under the exclusive lock, so under either lock a manifest-less entry can only be crash debris.
- **Orphan-manifest sweep** runs under the exclusive lock. The stale-staging sweep runs outside it, because staging is the agent's own and only stale (over 2 h) folders are removed.
- **Cleanup finds the runner's folder from the container's mounts.** It takes the mount that is a direct child of `playwright-cache/runners`, the same way the runner cache finds its tool folder. It does not use the request's environment id.
- **`max_gb`** uses `runner_cache::BYTES_PER_GB` as the one byte constant, so no second `BYTES_PER_GB` is added (rule 2).
- **`runner_args(environment)`** has no `shared` flag: a socket runner gets the same mount and variable (rule 5).

## Reuse / extend-vs-new
- I extended #299's `runner_cache` primitives by moving them into a neutral module that both caches call (rule 1). Nothing was copied.
- The new `playwright_cache` module holds only what is Playwright-specific: the layout, the name and marker rules, the store walk, the lock and the log lines. This is the brief's "Code" bullet: "A new module only for what is Playwright-specific".
- The Docker seams mirror the runner and package caches: own `impl` block, `with_*`, `add_*`, the failed-Start removal, and `check_*`.
- The `docker ps -a` listing is now one helper, `owned_environments`, called by both passes.

## Architecture notes for A
- **New crate-private module `verified_tree`**. The dependency direction is `runner_cache` -> `verified_tree` -> `tree`, and `playwright_cache` -> `verified_tree` -> `tree`. Neither cache depends on the other.
- **New public module `playwright_cache`.** `docker.rs` depends on it; it never calls Docker.
- **Changed crate-private signatures in `docker.rs`:**
  - `parse_shared_folders_leftover_in(inspect, &[&Path])`;
  - `remove_runner_folder(folder, image, cache_name)`.
- **Public API additions:** `DockerRuntime::with_playwright_cache` and `docker::check_playwright_cache`.
- **Unchanged public API:**
  - `runner_cache`'s `pub` items keep their signatures.
  - `runner_cache::is_direct_child` and `runner_cache::PassSummary` were `pub(crate)` and are now `tree::is_direct_child` and `verified_tree::PassSummary`.
- No new dependencies.

## Deviations from spec / wireframe
- I followed A finding 1: the manifest is `store/<browser>-<revision>.sha256`, not the Design bullet's `.manifest`.
- Otherwise none. No wireframe (no UI).

## Tier 1 self-check (incl. tests now GREEN)
All runs used the run's build env and process guard.

```
$ cargo fmt -p gridops-host-agent              # clean; no test file changed (git status shows only production files)
$ cargo test -p gridops-host-agent --test playwright_cache
running 10 tests
test only_the_value_on_turns_the_playwright_cache_on_and_its_cap_defaults_to_10_gb ... ok
test the_pass_removes_only_stale_playwright_folders_with_no_container ... ok
test the_pass_evicts_damaged_unrecorded_and_expired_browsers ... ok
test harvest_refuses_escaping_links_special_files_and_names_off_the_pattern ... ok
test a_failed_start_removes_the_playwright_folder ... ok
test cleanup_harvests_only_complete_browsers_after_the_container_is_removed ... ok
test with_the_runner_cache_too_a_runner_gets_both_and_cleanup_clears_both_folders ... ok
test a_github_runner_gets_only_the_playwright_mount_and_variable ... ok
test prepare_copies_only_browsers_that_match_their_manifest ... ok
test over_the_cap_the_pass_evicts_the_oldest_harvested_browsers_and_nothing_else ... ok
test result: ok. 10 passed; 0 failed

$ cargo test -p gridops-host-agent
lib 32, main 0, dispatch 8, docker_gitlab 11, docker_runtime 1+1+4, git_cache 9, package_cache 7,
playwright_cache 10, runner_cache 17, version 1 -- all ok, 0 failed
```

**Clippy.** `cargo clippy --workspace --all-targets -- -D warnings` fails, but only on code this change does not touch. All 7 errors are one new lint (`clippy::unused_async_trait_impl`, rustc 1.98):
```
crates/gridops-api/src/fleet/boundary.rs:78, enrollment.rs:46, resources/route_security.rs:16
crates/gridops-host-agent/src/helper.rs:188, native.rs:200     (T-red noted these two on clean code)
crates/gridops-manager/src/main.rs:236
crates/gridops-tart-agent/src/main.rs:448
```
Because the host-agent lib stops on two of them, that run never lints its binary or tests. With only that lint allowed, the whole workspace, including every file this change touches, is clean:
```
$ cargo clippy --workspace --all-targets --keep-going -- -D warnings -A clippy::unused_async_trait_impl
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 30.59s
```

**Workspace tests.** `cargo test --workspace` exits 0. Every suite reports `test result: ok` with 0 failed. The largest suites passed 437, 194, 172, 156 and 117 tests; the ignored tests are the repository's existing ones.

## Evidence appendix
`docs/handoffs/0304-playwright-cache/evidence.md`. It covers `container_mounts`' output shape and `remove_shared_folder`'s removal path, both unchanged code that the Cleanup path relies on.

## Tests that look wrong (for T)
None.

## Known issues
- **AC6's clippy command fails on master's own code.** The pre-existing `unused_async_trait_impl` errors are listed above, in seven untouched files across four crates. Fixing them is outside #304's scope, and it would be a drive-by on other areas' code. O or the operator should decide whether that lands separately.
- **Lock fairness.** Tokio's `RwLock` is write-preferring, so a Start can wait behind a queued eviction or harvest rename plus at most one in-flight entry copy. This is documented in the code as "at most one entry's copy". It is not measured on the lossy host's disk.

## Files changed
- `crates/gridops-host-agent/src/verified_tree.rs` (new)
- `crates/gridops-host-agent/src/playwright_cache.rs` (new)
- `crates/gridops-host-agent/src/tree.rs`
- `crates/gridops-host-agent/src/runner_cache/mod.rs`
- `crates/gridops-host-agent/src/docker.rs`
- `crates/gridops-host-agent/src/lib.rs`
- `crates/gridops-host-agent/src/main.rs`
- `docs/fleet-agent.md`
- `CHANGELOG.md`
