# [#300](https://github.com/Performant-Labs/gridops/issues/300) Integrity pass for the package cache (npm verify, Cargo crate checksums)

- Title (Conventional Commit): feat(host-agent): integrity pass for the package cache (npm verify, Cargo crate checksums)
- Closes (PR body): #300
- Rigor: in-session

The issue body follows, verbatim; it is the spec.

## Problem

#298 shares one npm cache and one Cargo home between runners on a machine (`<state dir>/package-cache/{npm,cargo}`). The operator's rule for every cache: every cached item is integrity-checked by hash, and a mismatch refreshes it instead of breaking the job.

- **npm** already meets it on use: `npm ci` checks every tarball against the lockfile's `integrity`, and cacache checks its content on read. But nothing removes corrupt or orphaned entries.
- **Cargo does not.** It checks a `.crate` against the index checksum only when it downloads it. An extracted `registry/src/<index>/<name>-<version>/` directory marked complete is used as is.

Moved out of #299 by its architecture review: this belongs in #298's `package_cache` module, under that module's own lock. It starts once #298 is merged.

## Design

An integrity pass in `package_cache`, run hourly by the agent next to #298's size check. It runs only while no runner container of the agent is running, using #298's lock shared with Start. A pass that finds no such moment skips and logs that. It never holds Start past its budget.

- **npm:** run `npm cache verify --cache /c/npm` in a short-lived container of the runner image (`docker run --rm`, no runner label) with the cache mounted at `/c`. cacache re-hashes every entry, drops corrupt ones and garbage-collects unreferenced content. The next `npm ci` refetches anything missing and checks it against the lockfile.
- **Cargo:** for each `registry/cache/<index>/<name>-<version>.crate`, compare its SHA-256 with the `cksum` Cargo recorded for that version in its sparse-index cache (`registry/index/<index>/.cache/...`).
  - On a mismatch, or when no checksum can be found, delete the `.crate` and its extracted `registry/src/<index>/<name>-<version>/`. Cargo then downloads it again and checks it against the index and `Cargo.lock`.
  - Also delete any extracted source directory whose `.crate` is missing.
  - Files are owned by root (jobs run as root), so deletions go through #298's removal path (`remove_shared_folder` or a throwaway container).
- **Logging:** each eviction at info (path, reason `hash-mismatch`, `no-checksum` or `orphan-src`, bytes), plus one summary line per pass.

## Acceptance criteria

1. A `.crate` whose SHA-256 differs from its index `cksum` is deleted, together with its `src` directory; a good one and its `src` are kept (test with a fixture index cache entry in Cargo's real on-disk format).
2. An orphaned `src` directory is deleted (test).
3. The pass does nothing while a runner container is running (test with a fake listing).
4. `npm cache verify` is invoked with the cache mounted, and its failure is logged without failing the agent (test on the command).
5. Clippy and the workspace tests pass. `docs/fleet-agent.md`'s package-cache section describes the pass.



## Notes for the implementor

- #298 is merged on master (66e044a): `crates/gridops-host-agent/src/package_cache.rs`, and `check_package_cache` / `remove_package_cache_leftovers` / `add_package_cache` in `docker.rs`. Reuse its lock, its container listing and its removal path. #297 (`src/git_cache/`) is also on master.
- #299 (runner cache, new `src/runner_cache/`) and #303 (Git cache fixes in `src/git_cache/` and `main.rs`) run in parallel. Keep this slice inside `package_cache` and the smallest possible touch of `docker.rs` and `main.rs`.
- pl-runner image facts: runs as root, npm at /usr/bin/npm (node 22), cargo in /usr/local/cargo/bin. With the cache on, CARGO_HOME=/gridops-cache/cargo and npm_config_cache=/gridops-cache/npm inside runners.
- The workspace lints forbid unwrap/expect/panic and unsafe; clippy pedantic is on.
