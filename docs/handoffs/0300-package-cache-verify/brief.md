# [#300](https://github.com/Performant-Labs/gridops/issues/300) Integrity pass for the package cache (npm verify, Cargo crate checksums)

- Title (Conventional Commit): feat(host-agent): integrity pass for the package cache (npm verify, Cargo crate checksums)
- Closes (PR body): #300
- Rigor: in-session

The issue body follows, verbatim; it is the spec. It was amended after architecture review round 1: the block (bounding how long Start waits) is resolved with option (a), a Start interrupts the npm verify, and all seven warns are folded in.

## Problem

#298 shares one npm cache and one Cargo home between runners on a machine (`<state dir>/package-cache/{npm,cargo}`). The operator's rule for every cache: every cached item is integrity-checked by hash, and a mismatch refreshes it instead of breaking the job.

- **npm** already meets it on use: `npm ci` checks every tarball against the lockfile's `integrity`, and cacache checks its content on read. But nothing removes corrupt or orphaned entries.
- **Cargo does not.** It checks a `.crate` against the index checksum only when it downloads it. An extracted `registry/src/<index>/<name>-<version>/` directory marked complete is used as is.

Moved out of #299 by its architecture review: this belongs in #298's `package_cache` module, under that module's own lock. It starts once #298 is merged.

## Design

An integrity pass, run hourly by the agent right after #298's size check (when that check did not empty the cache). It works only while no runner container of the agent is running. It never makes a GitHub Start wait more than a few seconds: Start's whole budget is 30 s (25 s net), and fleet commands run one at a time behind it.

### What runs where, and under which lock

- **Cargo, outside the lock:** walk the Cargo tree and hash the `.crate` files on a blocking thread (as `used_bytes` does). This only reads files and produces an eviction list (path, reason, bytes).
- **Cargo, under #298's exclusive `checking()` lock:** list the agent's running containers (the same `docker ps -q --no-trunc --filter label=…` listing as the size check). If a runner is running, skip and log at debug. Otherwise re-hash only the eviction candidates (Cargo may have replaced one since the first hash), delete them in **one** throwaway container, and release the lock. This part takes seconds.
- **npm, under `checking()`, interruptible by a Start:**
  - `PackageCache::starting()` signals the pass before it waits for the read lock (for example a `tokio::sync::Notify` kept in the cache value), so `add_package_cache` in `docker.rs` does not change.
  - The pass runs `npm cache verify --cache /c/npm` in a named container (`gridops-npm-verify-<id>`, no runner label), after checking that no runner is running. It waits on the container and on that signal together.
  - On the signal it runs `docker rm -f <name>`, releases the lock and logs at info that the verify was cut short. cacache writes each entry atomically, so a cut-short verify leaves the cache valid. A Start waits only for the `rm -f`.
  - The container itself is always stopped this way (or ends by itself). Never rely only on dropping the `docker()` future: that kills the client and leaves the container running.

### npm

cacache re-hashes every entry, drops corrupt ones and garbage-collects unreferenced content. The next `npm ci` refetches anything missing and checks it against the lockfile.

### Cargo

For each `registry/cache/<index>/<name>-<version>.crate`, compare its SHA-256 with the `cksum` Cargo recorded for that version in its sparse-index cache (`registry/index/<index>/.cache/<prefix>/<lowercase name>`; format: a version byte, a `u32` LE index version, the etag string and a NUL, then pairs of `<version>` NUL and `<json>` NUL). Split `<name>-<version>` carefully: versions can contain `-`.

- On a mismatch, or when no checksum can be found, delete the `.crate` and its extracted `registry/src/<index>/<name>-<version>/`. Cargo then downloads it again and checks it against the index and `Cargo.lock`.
- Also delete any extracted source directory whose `.crate` is missing (`orphan-src`).
- **Untrusted tree:** every job can write to `cargo/`. Walk without following links (`symlink_metadata`), and look only at the exact levels `registry/cache/<index>/<entry>.crate` and `registry/src/<index>/<entry>`. A link or unexpected file type there is evicted or skipped, never read through. An unreadable file is a `no-checksum` eviction or a logged skip, never a failure of the pass. Build each path from walked components; never accept `..`, `/` or an empty component.

### Deletion

Files and their parent folders belong to root (jobs run as root) and the agent runs as `gridops-agent`, so `remove_shared_folder` does not fit (it cannot remove a file, and cannot remove a folder whose parent is root's). Instead, one throwaway container per pass, from `cache.image()`, with the cache's `cargo/` mounted with `--mount type=bind`. It deletes the pass's whole eviction list as relative paths passed as separate arguments after `--` (for example `--entrypoint rm … -rf -- <paths>`), never inside `sh -c`. It uses `remove_shared_folder`'s hardening: `--rm --pull=never --network none --cap-drop ALL --cap-add DAC_OVERRIDE --cap-add FOWNER --entrypoint`, and no runner label. Put the shared `docker run` arguments in one small private helper in `docker.rs`, used by the deletion container, the npm container and (if the change stays a few lines) `remove_shared_folder`.

### Code layout

- **`package_cache` (pure and filesystem):** the Cargo index parser, name/version splitting, the hashing walk, the eviction list as data, the `npm cache verify` arguments as a pure function (like `runner_args`), and a new pure `no_runner_running(listing)` that `should_empty` also calls (its existing test passes unchanged). Put the Cargo code in `src/package_cache/cargo.rs`, declared from `package_cache.rs` (no rename).
- **`docker.rs` (Docker side):** `pub async fn verify_package_cache(cache: &PackageCache)` directly after `remove_package_cache_leftovers`: the image check (with no remembered image it skips at debug, as the size check does), the lock, the listing, the npm container and the deletion container.
- **`main.rs`:** one call inside `check_package_cache_hourly`, after the size check and only when it returned `Ok(false)`. Log its error the same way. No new task.
- No new dependencies (`sha2` and `serde_json` are already in the crate).

### Logging

Every line starts with "Package cache …". Info: each eviction (path, reason `hash-mismatch`, `no-checksum` or `orphan-src`, bytes), a cut-short npm verify, and the summary line when the pass evicted anything. Debug: a skipped pass (no image, or a runner running) and a clean pass. Warn: a failed `npm cache verify` (exit code and the tail of stderr). Nothing here ever fails the agent.

## Acceptance criteria

1. A `.crate` whose SHA-256 differs from its index `cksum` is deleted, together with its `src` directory; a good one and its `src` are kept (test with a fixture index cache entry in Cargo's real on-disk format, on the pure eviction decision).
2. An orphaned `src` directory is deleted, and a symlink at an entry level is never followed (test).
3. The pass does nothing while a runner container is running (test with a fake listing).
4. `npm cache verify` is invoked with the cache mounted, and its failure is logged without failing the agent (test on the pure argument function and the stand-in docker).
5. **A GitHub Start issued while the pass runs `npm cache verify` gets the package-cache lock within 5 s, and the verify container is removed with `docker rm -f`** (test with the existing stand-in `docker` in `tests/package_cache.rs`, whose `run` sleeps; extend that stand-in, do not add a second one).
6. The deletion container receives the eviction list as separate arguments after `--`, mounted with `--mount type=bind`, with the hardening flags (test on the recorded arguments).
7. Clippy and the workspace tests pass. `docs/fleet-agent.md`'s package-cache section describes the pass, including that a Start cuts a running npm verify short.

## Notes for the implementor

- #298 is merged on master (66e044a): `crates/gridops-host-agent/src/package_cache.rs`, and `check_package_cache` / `remove_package_cache_leftovers` / `add_package_cache` in `docker.rs`. Reuse its lock, its container listing and its removal path. #297 (`src/git_cache/`) is also on master.
- #299 (runner cache, new `src/runner_cache/`) and #303 (Git cache fixes in `src/git_cache/` and `main.rs`) run in parallel. Keep this slice inside `package_cache` and the smallest possible touch of `docker.rs` and `main.rs`.
- pl-runner image facts: runs as root, npm at /usr/bin/npm (node 22), cargo in /usr/local/cargo/bin. With the cache on, CARGO_HOME=/gridops-cache/cargo and npm_config_cache=/gridops-cache/npm inside runners.
- The workspace lints forbid unwrap/expect/panic and unsafe; clippy pedantic is on.
