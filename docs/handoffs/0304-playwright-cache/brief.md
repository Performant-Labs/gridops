# [#304](https://github.com/Performant-Labs/gridops/issues/304) Playwright browser cache on the machine, verified by hash

- Title (Conventional Commit): feat(host-agent): cache Playwright browsers on the machine, verified by hash
- Closes (PR body): #304
- Rigor: in-session

The issue body follows, verbatim; it is the spec. #299 (runner cache, merged in #306) and #303 (merged in #305) are on master: reuse `crates/gridops-host-agent/src/runner_cache/` (manifest, copy-with-verify, harvest, per-runner folder lifecycle, lock, hourly pass) and `crate::tree` helpers rather than duplicating them.

## Problem

On Io, an aftersight CI job spends about 4 minutes in "Install Playwright browsers" (243 s on 2026-12-09, runner `linux-io-6a6b6185`). Every ephemeral runner container downloads the same browser builds again over Io's lossy, roughly 2 MB/s uplink. The Git cache (#297), the package cache (#298) and the runner cache (#299) do not cover these downloads.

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
  - Then the runner's folder is removed.
- **No shared writable directory** between running jobs, as in #299. This rules out concurrent installs into one folder.
- **Integrity and cap:** the hourly pass re-verifies store entries against their manifests and evicts mismatches. It evicts least recently used entries over the cap; use is recorded by touching `<entry>.used` when Prepare copies it. It removes orphan per-runner folders older than an hour, using #299's lock and listing rules.
- **Untrusted job output:** harvest walks with `symlink_metadata`, never follows a link, refuses absolute links, links that lead outside the entry, and FIFOs, and accepts only directory names matching `^[a-z_]+-[0-9]+$`. These are the same rules as #299's tool harvest.
- **Code:** reuse #299's `runner_cache` primitives (copy-with-verify, manifest, harvest, per-runner folder lifecycle) rather than duplicating them. If they need to be generalised, do that in this slice. A new module only for what is Playwright-specific.

## Acceptance criteria

1. Setting unset: `docker create` arguments are unchanged (test).
2. A store entry with one changed file is evicted and not copied. A good entry is copied, and Playwright's completion marker is present in the copy (test).
3. Harvest stores only entries with the completion marker, and records a manifest that verifies. A partial install is ignored and removed with the runner's folder (test).
4. Harvest refuses an absolute symlink, a link leading outside the entry, a FIFO, and a directory name that does not match the pattern (test).
5. The cap evicts least recently used entries and never touches anything outside `playwright-cache/` (test).
6. `cargo clippy --workspace --all-targets -- -D warnings` and the workspace tests pass. `docs/fleet-agent.md` gains a "Playwright browser cache" section with the setting, the layout, the trust note and how to turn it on.

## Order

Starts after #299 (runner cache) and #303 (Git cache fixes) are merged. It reuses #299's code and touches the same spots in `docker.rs` and `main.rs`.

