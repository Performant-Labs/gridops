# Handoff-F: Phase 6 - #365 mount the tool cache read-only instead of copying it at Prepare

**Date:** 2026-12-12
**Branch:** fix/365-tool-cache-bind-mount (base 8bf36ca)
**Issue:** #365

## What was done

- `crates/gridops-host-agent/src/runner_cache/mod.rs`: the tool store is now made of units, and no tool is copied into a runner.
  - **Layout.** A unit is `tools/store/<tool>/<version>/<arch>.unit/{<arch>/, <arch>.complete}`, with its manifest `<arch>.unit.sha256` beside it.
  - **Start.** `start_args` makes the mount points (0777) and mounts each unit of the host's arch that has a manifest, read-only, at `<root>/<tool>/<version>`. This decision and `runner_args` are the same code (`args`).
  - **Harvest** builds units in staging (`stage_unit`). It skips a unit the store has (or an old-layout entry) and skips any `<arch>` ending in `.unit`.
  - **Conversion.** `convert_old_entries` and `convert_old_store` convert the layout before #365 by renames.
  - **The pass** verifies a unit with `verify_unit` (shape plus manifest) under the shared lock, and evicts with `evict` (move aside into `evicted/`) under the exclusive lock.
  - **Eviction cleanup.** `evictions` and `remove_unmounted_evictions` delete an evicted unit once no container mounts it.
  - **Lock.** It is now a `RwLock`.
  - **Removed:** `fill_runner_tools`, `place_runner_tool`, `move_into_work_folder` and `evict_tool`.
- `crates/gridops-host-agent/src/verified_tree.rs`:
  - The shared eviction mechanics, moved from the Playwright cache: `Eviction`, `move_aside`, `evictions(store, evicted, depth)` and `remove_unmounted`.
  - `copy_checked` removed. It had no caller left.
- `crates/gridops-host-agent/src/playwright_cache.rs`: `evict`, `evictions` and `remove_unmounted_evictions` now call the `verified_tree` helpers. Behaviour, log lines and the on-disk `evicted/<name>-<uuid>` name are unchanged, and its local `Eviction` is removed.
- `crates/gridops-host-agent/src/docker.rs`:
  - Prepare no longer touches the runner cache.
  - Start holds the runner cache's shared guard until after `feed_secret` (`docker start`).
  - `add_runner_cache` returns a read guard.
  - The pass converts, then verifies, and finally deletes unmounted evictions. `remove_unmounted_evictions(&PlaywrightCache)` became `mounted_evictions(&[Eviction])`, which both passes use.
  - `unavailable_backend` uses `probe::architecture_name()`.
  - Stale doc comments are updated.
- `crates/gridops-host-agent/src/probe.rs`: new `architecture_name()` (`x64` / `arm64`), the one place that maps the arch to that name.
- `crates/gridops-host-agent/src/main.rs`: `check_runner_cache_hourly` converts the old store at agent start, before its first wait.
- `docs/fleet-agent.md`:
  - The runner cache's *Tools* section is rewritten: the unit layout, the read-only mounts, the mount points, the container-job miss, the other-arch case with T's measured messages, harvest, and the conversion.
  - Lines updated: the socket section's `_tool` bullet, "a copy that fails", "never copied to a runner again", the pass's eviction into `evicted/`, the disk-use section (`evicted/` is not counted) and the worst-case line (the store is no longer copied per runner).

## Design decisions

- **Manifest content unchanged; the marker is checked for shape only.** The unit's manifest lists `<arch>/` with relative paths, exactly as before #365. Because of that, the conversion is pure renames and a converted manifest verifies unchanged. A finding 10's `.unit.sha256` name keeps `sweep_orphans` correct with no change to it. The alternative, hashing the marker into the manifest, would have needed every old manifest rewritten.
  - `verify_unit` additionally requires that the unit hold exactly `<arch>/` (a real folder) and `<arch>.complete` (a regular file). A unit with anything else in it is `hash-mismatch`.
- **Harvest builds the unit in staging.** After the unchanged `stage_harvest`, `stage_unit` wraps `<staging>/entry` into `<staging>/unit/<arch>`, adds the marker, and renames that folder back to `<staging>/entry`. The shared `place_harvest` is therefore unchanged, and Playwright is untouched.
- **One mount decision.** `RunnerCache::args(environment, work, set_up)` lists the mountable units once, and both `runner_args` (with `set_up` always true) and `start_args` (with the real set-up) go through it. The test pins this: Start's arguments equal `runner_args`.
  - `ToolRoot { host, target }` gives the host folder for the mount points and the container path for the targets. For a socket runner both are `<work>/_tool`; otherwise they are `tools/runners/<env>` and `/gridops-runner-cache/tools`.
  - If any mount point cannot be made, the units part is dropped as a whole, so Docker never creates a mount point as root.
- **Shared eviction helper in `verified_tree`.** It renames `store/<name>` to `evicted/<parent of name>/<leaf>-<simple uuid>` (A finding 11's suggestion). Listing walks a caller-given depth and recovers the leaf with `rsplit_once('-')`, which is exact because a simple UUID has no `-`. The helper takes no lock and logs nothing; each cache passes a callback for its own log lines. After a deletion it removes the `evicted/<tool>/<version>/` folders it left empty.
- **Docker side generic over the sources.** I chose a function, `mounted_evictions(&[Eviction])` (which lists Docker only when an eviction waits), over a trait implemented by both caches. Each pass calls `evictions()`, then `mounted_evictions`, then its own `remove_unmounted_evictions`. A trait with an async method seemed too much for two call sites.
- **Start's archive check.** Under a `RwLock`, keeping `verify_archives` exclusive while it hashes would make each Start's check wait for another Start's whole `docker start`, because that Start now holds the shared side. It now hashes under the shared side and deletes under the exclusive side, only if `still_is(path, identity)`, the same pattern the pass uses for units. It still runs before Start's shared guard, as A finding 14 requires.
- **Conversion at agent start and in every pass** (A finding 13; the tests require the pass). It works one entry at a time under the exclusive lock. An entry that cannot be converted is deleted in place: it was never mounted, so that is safe. Harvest also skips when the store still has an old-layout `<arch>/`, so no duplicate unit is made before the conversion reaches it.

## Reuse / extend-vs-new

- `RunnerCache` was extended in place, following #357's `PlaywrightCache`. The read-only per-entry mounts mirror `runner_args` / `mountable_entries`, and the `RwLock` contract and the evict-by-identity pattern are reused.
- #357's eviction code (the rename aside, the listing, deleting what is unmounted) moved into `verified_tree`, and both caches use it. No `Eviction`, `evictions` or `remove_unmounted_evictions` logic is duplicated in `runner_cache/`; its methods are thin wrappers that hold the log lines.
- `docker::mounted_by_owned_containers` is reused unchanged.
- `tree::shared_folder` makes the mount points.
- `probe::architecture()` is reused through the one new `architecture_name()` mapping, which `unavailable_backend` now calls too, so there is no third inline copy.

## Architecture notes for A

- **Shared seam.** `verified_tree` has a planned refactor-to-extend (the brief's amendment, "Reuse"):
  - added: `Eviction`, `move_aside`, `evictions`, `remove_unmounted`;
  - removed: `copy_checked` (A finding 6);
  - unchanged: the contract (paths only, no lock, no log) and the module doc, which now mentions eviction.
- **Playwright cache.** Only its eviction internals now delegate. Its public behaviour and its tests are unchanged: `playwright_cache` passes 15/15 and `playwright_prefetch` 15/15, including the pinned `evicted/<name>-<uuid>`.
- **Lock.** `RunnerCache::lock()`, which returned an `OwnedMutexGuard`, is replaced by `reading()` and `writing()`. The lock order is unchanged: the runner cache, then Playwright. Both guards are now dropped after `feed_secret`.
- **Public API.**
  - `RunnerCache::runner_args(env, shared)` keeps its signature. With `shared`, it now also returns unit mounts.
  - New `pub async fn RunnerCache::convert_old_store()` (called from `main.rs`) and `pub const fn probe::architecture_name()`.
  - `fill_runner_tools` (`pub(crate)`) is removed.
- **No new dependencies, no schema or wire change.** The on-disk layout of `runner-cache/tools/store/` changes, with a conversion. `runner-cache/evicted/` is new.

## Deviations from spec / wireframe

None. No wireframe applies (agent-only change).

- **The marker's shape is checked.** The brief says the marker "is not hashed but must exist". I implemented that as a shape check on the unit: exactly `<arch>/` and the marker. This is a slightly stricter reading.
- **What Prepare does now.** Req 1 says Prepare "no longer copies or hashes tool-store entries". Prepare now does nothing for the runner cache at all; Start makes the runner's own folder, as it already did when Prepare had made none.

## Tier 1 self-check (incl. tests now GREEN)

Every command ran under the run's build env and process guard.

```
cargo build -p gridops-host-agent --all-targets --locked                        -> clean, no warnings
cargo fmt --all -- --check                                                      -> exit 0
cargo clippy -p gridops-host-agent --all-targets --locked -- -D warnings \
  -A clippy::unused_async_trait_impl                                            -> clean
cargo test -p gridops-host-agent --locked --no-fail-fast
  unittests src/lib.rs        39 passed; 0 failed   (incl. runner_cache::tests::a_socket_runner_gets_empty_writable_mount_points_and_no_marker_in_its_work_folder)
  tests/dispatch.rs           1 + 14 passed
  tests/docker_gitlab.rs      11 passed
  tests/docker_pull.rs        4 passed
  tests/docker_runtime.rs     1 + 1 + 5 passed
  tests/git_cache.rs          44 passed
  tests/package_cache.rs      17 passed
  tests/playwright_cache.rs   15 passed; 0 failed   (was 14/1 at RED)
  tests/playwright_prefetch.rs 15 passed
  tests/runner_cache.rs       21 passed; 0 failed   (was 9/12 at RED)
  tests/version.rs            1 passed
```

All 14 tests that were RED now pass:

- the 7 new tests: `prepare_writes_no_tool_copy_however_large_the_store`, `start_mounts_each_verified_unit_of_the_hosts_arch_read_only`, `a_runner_sharing_the_socket_gets_each_unit_read_only_in_its_work_folder_and_no_second_tool_cache`, `harvest_skips_mount_points_and_stored_units_and_takes_a_new_version`, `an_evicted_unit_stays_readable_until_no_container_mounts_it`, `the_pass_converts_the_old_store_into_units_without_copying`, and the in-crate socket test;
- the 7 rewritten tests.

No test file was edited: `git status` shows only production files and docs.

## Evidence appendix

`docs/handoffs/0365-tool-cache-bind-mount/evidence.md` quotes these unchanged-code facts:

- `shared_folder`'s 0777;
- `stage_harvest`'s staging layout;
- `place_harvest`'s order and its refusal when the target exists;
- relative manifest paths;
- `sweep_orphans`' rule (A finding 10);
- `cleanup_sources`' direct-child rule (A finding 7);
- `shared_socket_args`' `<work>/_tool`;
- `shared_runner` creating the work folder first;
- `mounted_by_owned_containers`' whole-source match;
- `Architecture`'s snake_case spelling.

## Tests that look wrong (for T)

None.

## Known issues

- **Not pinned by a test** (T's handoff already lists these):
  - the conversion at agent start, in `main.rs`;
  - lock re-entrancy (A finding 14), and `verify_archives` now hashing under the shared side;
  - evicted bytes not counting against the cap: by construction, only `actions/` and `tools/store/` are measured.
- **Hourly pass waits on Starts.** With Start holding the runner cache's shared guard until `docker start`, the pass's exclusive steps (eviction, harvest rename, conversion, container listing) wait for in-flight `docker start`s, one entry at a time. This is the same trade-off #357 made for Playwright.
- **Only partly verifiable here.** The after-merge checks in the brief's "Done when" (cgroup write rate on a busy host, a real setup-node or setup-go hit, a real container job) are for the orchestrator.

## Files changed

- `crates/gridops-host-agent/src/runner_cache/mod.rs`
- `crates/gridops-host-agent/src/verified_tree.rs`
- `crates/gridops-host-agent/src/playwright_cache.rs`
- `crates/gridops-host-agent/src/docker.rs`
- `crates/gridops-host-agent/src/probe.rs`
- `crates/gridops-host-agent/src/main.rs`
- `docs/fleet-agent.md`
