# Handoff-T-red: Phase 4 - #365 mount the tool cache read-only instead of copying it at Prepare

**Date:** 2026-12-12
**Branch:** fix/365-tool-cache-bind-mount (head f560d51)
**Brief / wireframe reviewed:** `docs/handoffs/0365-tool-cache-bind-mount/brief.md` (with the amendment), `handoff-A.md` (rounds 1 and 2). Wireframe: N/A (agent-only change).

## A precondition

Confirmed: A returned PASS on the amended plan (Phase 3, round 2). It raised five warnings (10-14) and no blocks. Findings 10, 11 and 12 are pinned below, as A asked.

## The contract these tests fix (F implements against it)

- **Unit layout** (amendment, A finding 10):
  - The unit is the folder `tools/store/<tool>/<version>/<arch>.unit/`.
  - It holds `<arch>/` (the tool's files, exactly as harvested) and `<arch>.complete`, a regular file.
  - Its manifest is `<arch>.unit.sha256`, beside the unit.
  - Harvest stores a job's other-arch build as its own unit too (`arm64.unit` on an x64 host).
- **Arch name** (A finding 12): `<arch>` follows Node's `os.arch()`, so `x64` or `arm64`. Only the host's arch is mounted. The tests use `cfg!(target_arch = "aarch64")` to pick `arm64`, and `x64` otherwise.
- **Mounts:** one `--mount type=bind,source=<unit>,target=<root>/<tool>/<version>,readonly` per unit that has a manifest, sorted by `<tool>/<version>`. `<root>` is:
  - `/gridops-runner-cache/tools` for a runner that does not share the socket. Its own folder is still mounted read-write at that path, and **before** the units. The three variables are unchanged.
  - `shared_work_folder(environment)/_tool` for a runner that shares the socket. It gets no tool-cache variable and no `/gridops-runner-cache/tools`.
- **Mount points:** the agent makes each `<root>/`, `<tool>/` and `<tool>/<version>/` itself, mode 0777, before `docker create`. Nothing else is in the host's view: no file and no `.complete`.
- **API the tests call:**
  - `RunnerCache::runner_args(environment, shared: bool)`, **signature unchanged**. With `shared`, it derives the work folder from `gridops_core::fleet::shared_work_folder` (A finding 4 allows this).
  - `RunnerCache::start_args(environment, work: Option<&Path>)`, still `pub(crate)`, called from the in-crate test.
  - `RunnerCache::harvest`, `DockerRuntime::call` and `docker::check_runner_cache`.
- **Conversion trigger:** the tests convert the old store through `docker::check_runner_cache`. **The pass must convert** any entry still in the old layout. Running the conversion at agent start as well (A finding 13) is F's choice; record it in `decisions.md`.
- **Eviction:** the hourly pass matches the unit path the container mounts, read from `docker ps -a --no-trunc --filter label=… --format {{.Mounts}}`, which the stand-in now answers. The tests find a moved unit by inode, so the aside name is free. A finding 11's Playwright name pin, `tests/playwright_prefetch.rs:1887`, is untouched and green.

## Tests authored

These are integration tests against the stand-in `docker` CLI, the tier that sees Prepare, Start's `docker create`, Cleanup and the hourly pass together. The exception is the socket runner's mount points. That runner's work folder is a fixed host path that tests cannot write, so one in-crate test calls `start_args` with a scratch work folder.

**New tests, `crates/gridops-host-agent/tests/runner_cache.rs`:**

| Test | Pins |
|---|---|
| `prepare_writes_no_tool_copy_however_large_the_store` (l.1497) | Req 1 and req 9. The store holds 36 MiB, three tools harvested at 12 MiB each. After one GitHub Prepare, less than 1 MiB has been written under `runner-cache/` outside `tools/store/`, and the store is unchanged. |
| `start_mounts_each_verified_unit_of_the_hosts_arch_read_only` (l.1554) | Req 2, req 3, req 4, req 9, and A findings 4, 5 and 12, for the non-shared runner through a real Start. The store holds `node 20.1.0` in the host arch and another arch, `go 1.22.0`, and `python 3.12.1` with its manifest removed. Exactly `go/1.22.0` and `node/20.1.0` are mounted, read-only and in that order, from `<ARCH>.unit`. Python and `<OTHER>.unit` appear nowhere. The own folder is still mounted read-write at `/gridops-runner-cache/tools`, before the units, and the three variables are unchanged. At create, each unit's listing holds `<ARCH>.complete` and `<ARCH>/bin/<tool>`. At create, the own folder holds exactly `go`, `go/1.22.0`, `node` and `node/20.1.0`, with no marker. Those folders and the own folder are 0777, so the agent made them; the stand-in makes mount points 0555. The Start arguments contain `runner_args(env, false)` as one run. |
| `a_runner_sharing_the_socket_gets_each_unit_read_only_in_its_work_folder_and_no_second_tool_cache` (l.1216) | Req 2 and the amendment, for the socket runner. This **replaces** `a_runner_sharing_the_socket_gets_the_archives_and_no_second_tool_cache`, whose assertions it keeps. `runner_args(env, true)` gives the archives mount first, then `go/1.22.0` and `node/20.1.0` read-only at `shared_work_folder(env)/_tool/<tool>/<version>`. `node 18.0.0` in another arch only is not mounted. The only variable is the archives one, and no `/gridops-runner-cache/tools` appears. |
| `harvest_skips_mount_points_and_stored_units_and_takes_a_new_version` (l.2408) | Req 5 and the amendment's "Harvest", from the host's view of `<work>/_tool`. That view has the empty mount points, a container job's own download of stored `node 20.1.0` (marker included) and a new `node 22.3.0`. Harvest stores exactly one unit, `node/22.3.0/<ARCH>.unit` with `<ARCH>/`, the marker and the manifest. The `node 20.1.0` unit keeps its inode, tree and manifest bytes, and nothing appears beside it. The `go` version folder is unchanged. |
| `an_evicted_unit_stays_readable_until_no_container_mounts_it` (l.2495) | Req 7 and the amendment's invariant, through `check_runner_cache`. Two units have expired, with manifests 31 days old and the unit folders and their `<ARCH>/` 3 h old. One is mounted by a running container and one by an exited container. `mounts/<env>` names the **unit path the container mounts**. After pass 1, the manifest is gone, and a folder with the unit's inode still exists under `runner-cache/` with an identical tree, `<ARCH>/` and the marker included. A new Start mounts no unit. After pass 2, with no containers, no file under `runner-cache/` still holds the unit's executable. |
| `the_pass_converts_the_old_store_into_units_without_copying` (l.2602) | Amendment "Transition" and A findings 10 and 13. The store is written by hand in today's layout: `node/20.1.0/<ARCH>/` with `<ARCH>.sha256` in today's exact manifest format (`write_old_manifest`), and a damaged `go 1.22.0`. Two passes run. Afterwards `<ARCH>.unit/<ARCH>` has the old folder's inode, `bin/node` has the old file's inode, and the tree is the same. `<ARCH>.unit/<ARCH>.complete` is a file, and `<ARCH>.unit.sha256` **still exists after two full passes**. The old folder and manifest are gone. `go` is evicted. The next Start mounts exactly the converted unit, read-only. |

**New in-crate test, `crates/gridops-host-agent/src/runner_cache/tests.rs`:**

| Test | Pins |
|---|---|
| `runner_cache::tests::a_socket_runner_gets_empty_writable_mount_points_and_no_marker_in_its_work_folder` | Req 3's marker rule and req 4, on disk, for the socket runner: `start_args(env, Some(&work))`. Afterwards `<work>/_tool` holds exactly the folders `go`, `go/1.22.0`, `node` and `node/20.1.0`. Each is 0777 and the mount points are empty. There is no file anywhere, so no `.complete`. The other-arch `node/18.0.0` gets no mount point. The arguments mount each unit read-only at `<work>/_tool/<tool>/<version>`, sorted. Nothing mentions `/gridops-runner-cache/tools`, and no `tools/runners/<env>` is made. The test reaches only `RunnerCache::{new, harvest, root, start_args}`. |

To make this test reachable I added **two lines to `src/runner_cache/mod.rs`**: `#[cfg(test)] mod tests;` at the end. They are test scaffolding, the same pattern as `docker.rs`'s `#[cfg(test)] mod externals_tests;`. I changed no production code.

**Rewritten existing tests.** Only the parts that assert the copy or name the old layout changed:

- `prepare_copies_only_tool_entries_that_match_their_manifest`: **removed**. The two Prepare/Start tests above replace it. Its damaged-entry case now belongs to the hourly pass (req 8), which `the_pass_evicts_damaged_unrecorded_unused_and_expired_entries` covers.
- `cleanup_harvests_only_complete_tool_entries_after_the_container_is_removed` now checks four things:
  - the unit layout, with the marker in the unit;
  - **A finding 7:** a stored `go` unit that the runner had mounted, whose source Cleanup's inspect therefore lists, keeps its inode, mode, tree and manifest, and is not re-harvested from its empty mount point;
  - the hourly pass then keeps the harvested unit;
  - the next Start mounts it read-only. This replaces "the next Prepare copies it".
- `a_failed_start_removes_the_runner_tool_folder`: the "Prepare must fill the folder" check is dropped. The test now asserts that the store unit survives. It fails today only on the unit layout in its setup.
- The other tests only follow the layout through the `store_entry` and `store_manifest` helpers, which now point into the unit: `a_socket_runner_is_harvested_…`, `the_pass_evicts_…`, `over_the_cap_…` and `harvest_refuses_…`.
- `tests/playwright_cache.rs` `with_the_runner_cache_too_…` now expects `tools/store/node/20.1.0/x64.unit/x64`.

**Stand-in.** The runner-cache `STAND_IN` is now the Playwright one from #357, with `cp`'s `copied` log kept. Its `start` creates 0555 mount points for nested mounts only where none exist. Its `ps -a --format {{.Mounts}}` and `inspect id-<env>` answer from `mounts/<env>`. The module doc states the layout contract.

## RED confirmation

The commands below ran under the run's build env and process guard. `cargo fmt --all -- --check` is clean, and `cargo clippy -p gridops-host-agent --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` is clean.

```
cargo test -p gridops-host-agent --locked --no-fail-fast --test runner_cache --test playwright_cache --lib
runner_cache:      9 passed; 12 failed
playwright_cache: 14 passed;  1 failed
lib:              38 passed;  1 failed
```

Every failure fails on a feature assertion. None is a compile error, a setup error or a stand-in error. Paths are shortened to `<state>`.

```
prepare_writes_no_tool_copy_however_large_the_store:
  Prepare wrote 37748784 bytes under runner-cache/ outside tools/store/ with 37749759 bytes of tools in the store: it must copy none of them (runner tool folder: ["go", "go/1.22.0", "go/1.22.0/x64", ... ])
start_mounts_each_verified_unit_of_the_hosts_arch_read_only:
  Start must mount exactly go/1.22.0 and node/20.1.0, in that order, each a read-only bind mount of its x64.unit at /gridops-runner-cache/tools/<tool>/<version> (...): []
a_runner_sharing_the_socket_gets_each_unit_read_only_in_its_work_folder_and_no_second_tool_cache:
  a socket runner must get exactly go/1.22.0 and node/20.1.0, ... at /var/lib/gridops-agent/work/<id>/_tool/<tool>/<version> (...): ["--mount", "type=bind,source=<state>/runner-cache/actions,target=/gridops-runner-cache/actions,readonly", "-e", "ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE=/gridops-runner-cache/actions"]
runner_cache::tests::a_socket_runner_gets_empty_writable_mount_points_and_no_marker_in_its_work_folder:
  in the host's view, <scratch>/work/<id>/_tool must hold exactly the agent's empty mount points for the units of the host's arch, and no .complete or other file: {}
the_pass_converts_the_old_store_into_units_without_copying:
  the pass must rename the old entry <state>/.../node/20.1.0/x64 into the unit as .../node/20.1.0/x64.unit/x64 (the same folder, nothing copied): ["x64", "x64.sha256", "x64/bin", "x64/bin/node", ...]
harvest_skips_mount_points_and_stored_units_and_takes_a_new_version:
  harvest must store node 20.1.0 as the unit <state>/.../node/20.1.0/x64.unit: Ok(["x64", "x64.sha256", "x64/bin", ...])
an_evicted_unit_stays_readable_until_no_container_mounts_it:
  harvest must store node 20.1.0 as the unit <state>/.../node/20.1.0/x64.unit: Ok(["x64", "x64.sha256", ...])
cleanup_harvests_only_complete_tool_entries_after_the_container_is_removed:
  harvest must store go 1.22.0 as the unit <state>/.../go/1.22.0/x64.unit: Ok(["x64", "x64.sha256", ...])
a_socket_runner_is_harvested_from_its_work_folder_and_its_log_read_from_its_runner_root:
  <state>/.../node/22.3.0/x64.unit/x64 is missing
the_pass_evicts_damaged_unrecorded_unused_and_expired_entries:
  <state>/.../go/1.21.0/x64.unit.sha256 is missing
over_the_cap_the_pass_evicts_least_recently_used_archives_then_oldest_tools:
  <state>/.../zig/0.13.0/x64.unit.sha256 is missing
harvest_refuses_entries_with_escaping_links_or_special_files:
  <state>/.../good/1.0.0/x64.unit/x64 is missing
a_failed_start_removes_the_runner_tool_folder:
  <state>/.../node/20.1.0/x64.unit/x64 is missing
playwright_cache::with_the_runner_cache_too_a_runner_gets_both_and_cleanup_clears_both_folders:
  Cleanup must still harvest the tools, as a unit (#365)
```

Notes on validity:

- The harvest-layout failures are feature failures. Harvest must make units (amendment, "Harvest"), and today it stores `<arch>/` with `<arch>.sha256`.
- In `harvest_skips_…`, `an_evicted_unit_…` and the cleanup test, the layout step comes before the main assertion. The main assertion fails on today's code too, for its own reason:
  - `evict_tool` deletes in place (`runner_cache/mod.rs:1113-1122`), so no folder keeps the unit's inode.
  - Today's harvest would store the job's `node 20.1.0` beside the unit, as old-layout `x64`.
- The conversion test's output shows the old `x64` and `x64.sha256` still in place after two of today's passes. `write_old_manifest` therefore writes exactly today's manifest format: had it not, today's pass would have evicted node as `hash-mismatch`, as it did the damaged `go`.
- Every other test in the three binaries passes, and so do `playwright_prefetch` (15/15, including A finding 11's pinned name), `docker_runtime`, `dispatch` and `docker_gitlab`.

### Real container-job check (brief, real path, headless)

**Image:** pl-runner:1.70.4, present locally on the build host, x86_64. The tool-cache code is the real **`@actions/tool-cache` 2.0.2**, the version `actions/setup-node` bundles, installed from npm into scratch and bind-mounted read-only. The probe runs under the image's `/usr/bin/node` with `--network none`.

**Setup.** The store unit is `<scratch>/store/node/20.20.2/x64.unit/`. Its `x64/` was `docker cp`'d from the image's `/actions-runner/externals/node20`, which is a real node v20.20.2. Beside it is an empty `x64.complete`. For each run, the agent's mount points are made fresh: `<W>/_tool/node/20.20.2/`, empty, with `<W>`, `_tool`, `node` and `20.20.2` all mode 0777. The unstored version is 22.11.0.

```
# container job: the host work folder, as the runner gives it through the socket (no nested mounts)
docker run --rm --network none --user <root|1001> -v <W>:/__w -v <W>/_tool:/__t -e RUNNER_TOOL_CACHE=/__t \
  --mount type=bind,source=<tc>/node_modules,target=/tc,readonly -e NODE_PATH=/tc ... --entrypoint node pl-runner:1.70.4 /probe/probe.js
# runner container: work folder at its own path, the unit read-only over the mount point
docker run --rm --network none --user <root|1001> -v <W>:<W> \
  --mount type=bind,source=<store>/node/20.20.2/x64.unit,target=<W>/_tool/node/20.20.2,readonly -e RUNNER_TOOL_CACHE=<W>/_tool ... /probe/probe.js
```

The output was the same for root (uid 0) and the image's `runner` (uid 1001), except for owners. Debug lines are dropped:

```
[job] find(node, 20.20.2, x64) -> ok ""                         # stored version: clean miss
[job] find(node, 22.11.0, x64) -> ok ""                         # unstored: clean miss
[job] find(node, 20.x, x64) -> ok ""                            # "evaluating 0 versions": the empty mount point is not a version
[job] cacheDir(src, node, 20.20.2, x64) -> ok "/__t/node/20.20.2/x64"   # download into the agent's empty mount point
[job] find(node, 20.20.2, x64) again -> ok "/__t/node/20.20.2/x64"
[job] cacheDir(src, node, 22.11.0, x64) -> ok "/__t/node/22.11.0/x64"
[job] find(node, 22.11.0, x64) again -> ok "/__t/node/22.11.0/x64"
-- host view after the job: node/20.20.2/{x64/,x64.complete} and node/22.11.0/{x64/,x64.complete}, owned by the job's uid,
   inside the agent's 0777 folders (what Cleanup's harvest sees)
[runner] find(node, 20.20.2, x64) -> ok "<W>/_tool/node/20.20.2/x64"     # cache hit through the read-only mount
[runner] find(node, 20.x, x64) -> ok "<W>/_tool/node/20.20.2/x64"
[runner] <W>/_tool/node/20.20.2/x64/bin/node -v -> v20.20.2
[runner] cacheDir(src, node, 22.11.0, x64) -> ok "<W>/_tool/node/22.11.0/x64"   # a job can still add a version under <tool>/
[runner] cacheDir(src, node, 20.20.2, x86) [another arch of a stored version] -> ERROR ENOENT: no such file or directory, mkdir '<W>/_tool/node/20.20.2/x86'
[runner] cacheDir(src, node, 20.20.2, x64) [without find first] -> ERROR File was unable to be removed Error: EROFS: read-only file system, rmdir '<W>/_tool/node/20.20.2/x64'
[runner] find(node, 20.20.2, x64) after those -> ok "<W>/_tool/node/20.20.2/x64"   # the stored version is unharmed
-- host view after the runner: node/20.20.2 is an empty 0777 folder (no marker); only node/22.11.0 was added
== store checksum before 854a945104acfe92, after 854a945104acfe92 (unchanged)
```

**Conclusion.** Every required case succeeds, for both uids:

- In a container job, the stored version and the unstored one are each a clean miss and then a successful download.
- The runner hits the cache through the read-only mount.
- The store does not change.

The accepted other-arch case (A finding 8) fails as the amendment expects. Its message is **`ENOENT … mkdir '<version>/x86'`**, not EROFS: `mkdirP` reports the parent it cannot create in. `cacheDir` without `find` gives `EROFS … rmdir`. F should quote both messages in `docs/fleet-agent.md`. **The stop rule does not trigger.** The script is not committed, so its essentials are recorded above.

Side note for F: a root container job leaves root-owned `x64/` and `x64.complete` inside the agent's mount point on the host. Harvest must skip them because the store has the unit (`harvest_skips_…`). The work folder's removal already handles root-owned files through the throwaway container.

## Not pinned (deliberately)

- **A socket-sharing Prepare through `DockerRuntime`.** Its externals cache is at the fixed `/var/lib/gridops-agent/externals`, which tests cannot write. Prepare's runner-cache step does not depend on the socket (`docker.rs:165-171`), so the non-shared Prepare test covers it. If F makes Prepare's step depend on the socket, no test sees that.
- **Req 6, crash recovery at agent start with mount-point folders.** Those are plain empty folders, handled as today. No test was added.
- **Req 10, the sweep, and req 11, the docs.** These are F's, and S reviews them.
- **A finding 14, lock re-entrancy.** It cannot be observed without timing. Starts in the tests run sequentially.
- **Evicted bytes not counting against the cap.** Not pinned separately. The over-cap test still holds.

## Ready for F

Confirmed: the RED is valid. Seven new tests (six integration, one in-crate) and seven rewritten tests (six in `runner_cache.rs`, one in `playwright_cache.rs`) fail, each on a feature assertion. F may implement against them.

Notes for F:

- Keep `runner_args(environment, shared: bool)` and `start_args(environment, work: Option<&Path>)` as they are. Tests call both, and F writes no tests.
- The pass must convert the old layout. Two passes must keep the converted manifest, so `sweep_orphans` must not delete `<arch>.unit.sha256`.
- Phase 6 will add `evidence.md` entries for the unchanged-code facts these tests rely on: `verified_tree` manifest format (`verified_tree.rs:7-9, 94-100, 219-222`), `STAGING_STALE_AFTER` = 2 h, `ORPHAN_AFTER` = 1 h, `shared_work_folder`, and `probe::architecture`.
