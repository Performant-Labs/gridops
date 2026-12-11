# [#304](https://github.com/Performant-Labs/gridops/issues/304) Playwright browser cache on the machine, verified by hash

- Title (Conventional Commit): feat(host-agent): cache Playwright browsers on the machine, verified by hash
- Closes (PR body): #304
- Rigor: in-session

The issue body follows, verbatim; it is the spec. #299 (runner cache, merged in #306) and #303 (merged in #305) are on master: reuse `crates/gridops-host-agent/src/runner_cache/` (manifest, copy-with-verify, harvest, per-runner folder lifecycle, lock, hourly pass) and `crate::tree` helpers rather than duplicating them.

## Problem

On the lossy host, an aftersight CI job spends about 4 minutes in "Install Playwright browsers" (243 s on 2026-12-09, runner `linux-host-i-6a6b6185`). Every ephemeral runner container downloads the same browser builds again over the lossy host's lossy, roughly 2 MB/s uplink. The Git cache (#297), the package cache (#298) and the runner cache (#299) do not cover these downloads.

The operator's rule for every cache applies: every cached item is integrity-checked, and a mismatch refreshes it instead of breaking the job.

## Design

An opt-in host cache for Playwright browsers, following the same pattern as #298 and #299.

- **Setting:** `GRIDOPS_AGENT_PLAYWRIGHT_CACHE=on`, with `GRIDOPS_AGENT_PLAYWRIGHT_CACHE_MAX_GB` (default 10), parsed with #297's warn-and-default form. Off by default. With `GRIDOPS_AGENT_HELPER_SOCKET` set it stays off and the agent logs a warning, like #298.
- **Layout:** `<state dir>/playwright-cache/`, with the browsers under `store/<browser>-<revision>/`, which is Playwright's own layout (`chromium-1234`, `firefox-5678`, `webkit-…`, `ffmpeg-…`, `chromium_headless_shell-…`). A completed install directory gets a manifest: `<browser>-<revision>.manifest`, holding the SHA-256 of every file, written by the agent.
- **Runners:** a GitHub runner container gets `PLAYWRIGHT_BROWSERS_PATH=/gridops-playwright` and a per-runner writable folder mounted there with `--mount type=bind`.
  - **In Prepare**, the agent copies each verified store entry into that folder, hashing every file as it copies, and keeps only entries that match their manifest. A mismatched or manifest-less entry is evicted from the store and not copied.
  - Playwright then finds the browsers its version needs, or downloads the missing ones into the runner's folder.
  - Start only mounts the folder; it never fails over it.
- **Harvest at cleanup:** after `docker rm`, each `<browser>-<revision>` directory in the runner's folder that is complete and not yet in the store is hashed into a manifest and moved into the store (staged, then renamed).
  - **Complete means Playwright's own marker:** the `INSTALLATION_COMPLETE` file in that directory. Check the marker name against Playwright's registry source before relying on it. A partial install (no marker) is never harvested, so a half-finished download is never reused.
  - Then the runner's folder is removed. Harvest **copies** each complete directory while hashing it into agent-owned staging and then renames the copy into the store (#299's `stage_harvest` and `place_harvest`); it never renames the job's own directory. It skips Playwright's `DEPENDENCIES_VALIDATED` marker (and the manifest leaves it out), so a later runner, possibly of another image, runs Playwright's own host-dependency check again.
- **No shared writable directory** between running jobs, as in #299. This rules out concurrent installs into one folder.
- **Integrity, expiry and cap:** the hourly pass re-verifies store entries against their manifests and evicts mismatches (`hash-mismatch`, `no-manifest`). A store entry expires 30 days after it was harvested (its manifest's mtime; `expired`), as #299's tools do. Over `GRIDOPS_AGENT_PLAYWRIGHT_CACHE_MAX_GB` the pass evicts the oldest-harvested entries first until the store is under 90% (`over-cap`). **There is no `.used` file and Prepare records no use:** Prepare copies every entry into every runner, so a copy says nothing about which revision a job needed (architecture review round 1, block 1; the same decision as #299's tool store). The cap measures only `playwright-cache/store/`; per-runner folders and staging never count. The pass also removes orphan per-runner folders older than an hour (#299's lock and `docker ps -a` listing rules), orphan manifests and stale staging, as `sweep_orphans` does.
- **Untrusted job output:** harvest walks with `symlink_metadata`, never follows a link, refuses absolute links, links that lead outside the entry, and FIFOs, and accepts only directory names matching `^[a-z_]+-[0-9]+$`. These are the same rules as #299's tool harvest.
- **Code:** reuse #299's `runner_cache` primitives (copy-with-verify, manifest, harvest, per-runner folder lifecycle) rather than duplicating them. If they need to be generalised, do that in this slice. A new module only for what is Playwright-specific.

## Acceptance criteria

1. Setting unset: `docker create` arguments are unchanged (test).
2. A store entry with one changed file is evicted and not copied. A good entry is copied, and Playwright's completion marker is present in the copy (test).
3. Harvest stores only entries with the completion marker, and records a manifest that verifies. A partial install is ignored and removed with the runner's folder (test).
4. Harvest refuses an absolute symlink, a link leading outside the entry, a FIFO, and a directory name that does not match the pattern (test).
5. The cap evicts the oldest-harvested entries first and never touches anything outside `playwright-cache/`; an entry harvested over 30 days ago is evicted (test).
6. `cargo clippy --workspace --all-targets -- -D warnings` and the workspace tests pass. `docs/fleet-agent.md` gains a "Playwright browser cache" section with the setting, the layout, the trust note and how to turn it on.

## Order

Starts after #299 (runner cache) and #303 (Git cache fixes) are merged. It reuses #299's code and touches the same spots in `docker.rs` and `main.rs`.

## Engineering rules (architecture review round 1, findings 2-8)

1. **One verified-tree module, no copies.** Move the verified-tree mechanics now private to `runner_cache/mod.rs` (copy-while-hashing `copy_tree`/`Node`/`copy_file`/`copy_checked`, `verify_entry`, manifest text and check `manifest_text`/`manifest_matches`, `stage_harvest`/`place_harvest`, `CopyError`, `Reason`, `is_direct_child`) into one crate-private neutral module beside `tree.rs` (for example `src/verified_tree.rs`), and the small filesystem helpers (`children`, `file_name`, `with_suffix`, `modified`, `older_than`, `tree_bytes`, `touch`, `hex`) into `tree.rs`. `runner_cache` and `playwright_cache` both call them. No logging inside the shared code: each cache keeps its own `Runner cache:` / `Playwright cache:` lines. Generalise by parameters (root, manifest path, lock), not a new trait. `runner_cache`'s behaviour and tests stay unchanged.
2. **Names and layout.** Setting `GRIDOPS_AGENT_PLAYWRIGHT_CACHE`, module `src/playwright_cache.rs` (`pub mod` in `lib.rs`) with `enabled()`, `DEFAULT_MAX_GB`, `PlaywrightCache::new(state_dir, max_bytes)` and `runner_args(environment)`, tests in `tests/playwright_cache.rs`. Under `<state dir>/playwright-cache/`: `store/<browser>-<revision>/` with its manifest beside it in #299's manifest format (the hash line, then the sorted `d`/`f`/`l` lines, one code path writes and checks both caches' manifests; suffix `.sha256` like #299), `runners/<environment id>/` (mode 0777, like `runner-cache/tools/runners/<environment>`), `staging/` and `removing/`, all on one filesystem so renames stay atomic. No second `BYTES_PER_GB`.
3. **Docker seams.** The module never calls Docker; `docker.rs` depends on it, never the reverse. `#[must_use] with_playwright_cache` in its own `impl` block; GitHub runners only, never GitLab. Prepare fills the runner's folder; Start mounts it; a failed Start removes it (reuse `remove_runner_folder` unchanged); Cleanup harvests after `docker rm` and before `remove_shared_folders`. `pub async fn check_playwright_cache` sits beside `check_runner_cache`. Extract the owned-environment `docker ps -a` listing into one helper both passes call, and pass `parse_shared_folders_leftover_in` the per-runner roots of both caches as a slice.
4. **Locks.** Use #298's `RwLock` shape (`package_cache.rs`): Prepare's copies and Start take it shared; eviction, harvest's rename into the store and the orphan move-aside take it exclusively, so a Start never waits for another runner's copy. A GitHub Start that holds both caches' locks takes them in a fixed order, runner cache then Playwright cache. No pass ever takes both. Prepare evicts a manifest-less entry only under the exclusive lock, because harvest renames an entry before its manifest.
5. **The image's own browsers.** `pl-runner` sets `PLAYWRIGHT_BROWSERS_PATH=/ms-playwright` and ships browsers there. With the cache on, `-e PLAYWRIGHT_BROWSERS_PATH=/gridops-playwright` overrides it and hides them, so the first job on a machine that needs one of those revisions downloads it once; after that it comes from the store. Say so in the docs. A runner sharing the Docker socket gets the same mount and variable; there is no equivalent of #299's `_tool` move, because Playwright's path is not passed to job containers.
6. **Names of harvested directories.** Check the name by hand (no `regex` dependency), like `plain_name`: lowercase letters and `_`, then `-`, then digits. Check `INSTALLATION_COMPLETE` as a regular file through `symlink_metadata` (the marker name is confirmed in playwright-core 1.63.0).
7. **Settings and the hourly task.** Extract one `max_gb(name, default)` helper in `main.rs` used by the runner cache and the Playwright cache (no third copy of the warn-and-default parse). The Playwright cache has its own hourly task, because it can be on without the runner cache.
8. **Docs.** `docs/fleet-agent.md`: the settings-table rows, the `GRIDOPS_AGENT_STATE_DIR` row (`playwright-cache`), a "Playwright browser cache" section (setting, layout, trust note, the override in rule 5, how to turn it on), and the "Disk use" worst case (four caps, plus one store copy per running GitHub runner, since Prepare copies the whole store into each). The module doc in `main.rs` and a CHANGELOG entry.
