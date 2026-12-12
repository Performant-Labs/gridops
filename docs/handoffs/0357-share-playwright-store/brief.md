# Brief: #357: share the Playwright store with runners instead of copying it at every Prepare

Title (Conventional Commit): perf(host-agent): mount the Playwright store's browsers read-only into runners instead of copying them

Issue: #357 (epic #346). Rigor: in-session (operator approved fast-tracking it).

## The defect

`crates/gridops-host-agent/src/playwright_cache.rs`, `fill_runner_folder` → `copy_entry` → `verified_tree::copy_checked`: every GitHub Prepare copies **every** store entry, hashing each file, into the runner's own folder `runners/<environment>`, which Start bind-mounts read-write at `/gridops-playwright` with `PLAYWRIGHT_BROWSERS_PATH` pointing there. On a busy host the store is 5.2 GB (6 chromium and 6 chromium_headless_shell revisions, 2 firefox, 2 webkit), Prepares come about once a minute, and `runners/` holds 27 GB. A 20 s cgroup sample put 90 MB/s of writes on the agent's own service and next to nothing on any runner; the host's I/O pressure (full avg300) was 6.6%. The copy is the host's largest single writer.

## Required behaviour

1. **No copy at Prepare.** Prepare no longer copies or hashes store entries. It may still create the runner's own (empty) folder. Writes at Prepare are bounded by O(MB) regardless of store size.
2. **Each store entry is mounted read-only.** Start gives the runner, besides its own read-write folder at `/gridops-playwright` (unchanged, so new downloads still land there and are harvested), one read-only bind mount per verified store entry at `/gridops-playwright/<browser>-<revision>` (`--mount type=bind,source=<store>/<name>,target=/gridops-playwright/<name>,readonly`), taken under the shared lock that Start already holds until `docker create`. Only entries with a manifest are mounted. A job, root included, cannot change the store through the mount. Hardlinks are not acceptable: they share the inode, so a root job could change the store for every runner.
3. **Playwright accepts the mounted browsers.** Playwright treats a browser as installed when `<path>/<name>/INSTALLATION_COMPLETE` exists, and on first launch writes `DEPENDENCIES_VALIDATED` into the browser's folder. Confirm against the real Playwright (see Tests) that a read-only browser folder is used without a download and that the failed marker write is harmless. If it is not harmless, choose the smallest working alternative and record why in `decisions.md`, keeping requirement 2's guarantee that a job cannot change the store.
4. **Harvest still works for new revisions.** A browser a job downloads lands as a real folder in the runner's own folder and is harvested at Cleanup exactly as today. The mount points Docker creates in the runner's folder (empty, root-owned, no `INSTALLATION_COMPLETE`) are never harvested and never block the runner folder's removal. `harvest`, the runner-folder removal and the hourly pass never follow into or modify a store entry through a runner's folder.
5. **Eviction never breaks a running job.** An entry evicted (hash mismatch, no manifest, expired, over the cap) while a runner may have it mounted must stay readable to that runner until it no longer is: e.g. rename it aside (a bind mount keeps the renamed directory) and delete it only once no runner container mounts it, which the hourly pass already lists. Eviction no longer deletes files in place under a store path that a container could have mounted.
6. **Verification stays.** The hourly pass keeps re-hashing the store and evicting mismatches (with requirement 5). Since jobs cannot write the store, per-Prepare hashing is not needed.
7. `docs/fleet-agent.md` (the Playwright cache section) and the doc comments on `PlaywrightCache` describe the new layout: own folder read-write, store entries read-only, no copy at Prepare, how eviction waits for mounts.
8. Everything else unchanged: the setting names, GitLab runners (no cache), the prefetch (#335), the cap, the 30-day expiry, the store layout and manifests.

## Tests (T writes them first; RED before F)

- **Prepare writes O(MB), not GB:** with a store holding entries totalling at least tens of MB, a Prepare creates no file contents under the cache (outside `store/`) beyond a small bound (e.g. under 1 MB in total), measured by what lands in `runners/` and `staging/`. RED on current code, which copies every entry.
- **Start mounts each verified entry read-only:** Start's arguments carry one `readonly` bind mount per store entry with a manifest, targeted at `/gridops-playwright/<name>`, and none for an entry without one; the own folder's read-write mount and `PLAYWRIGHT_BROWSERS_PATH` are unchanged.
- **Harvest:** a runner folder holding Docker's empty mount-point folders plus one newly downloaded complete install harvests only the new install, and the folder is removed afterwards.
- **Eviction while mounted:** evicting an entry that a listed runner container mounts leaves its files readable at the path the mount refers to until no container mounts it; then it is deleted.
- **Real Playwright, real path (not a mock):** in a container from the runner image (pl-runner if it is present locally on the build host; otherwise the official Playwright image of the same Playwright version, and say which), with a store entry bind-mounted read-only at `/gridops-playwright/<name>` and `PLAYWRIGHT_BROWSERS_PATH=/gridops-playwright` on a writable folder: `npx playwright install <browser>` downloads nothing, and a headless launch of that browser succeeds. Record the commands and output in the T handoff. Run headless only.
- Existing tests otherwise unchanged and green; rewrite only the ones that assert the copy.

## Constraints

- Rust format, clippy (as CI runs it) and the full workspace tests green. The repo is public: no private host, tailnet, account or runner names in code, docs, tests or commit text; say "a busy host".
- No change to the server, the protocol or any setting name. Agent-only change.
