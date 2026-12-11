# Handoff-F: Phase 6 - Shared host package cache (npm, Cargo) (#298)

**Date:** 2026-12-09
**Branch:** feat/298-package-cache (base 5fafbc2, T's RED PASS)
**Issue:** #298

## What was done
- `crates/gridops-host-agent/src/package_cache.rs` (new): the parts that need no Docker.
  - `enabled` (exactly `on`) and `should_empty` (over the limit and an all-blank `docker ps -q` listing).
  - `PackageCache` (`Clone`, with clones sharing an `Arc<RwLock<()>>` and an `Arc<Mutex<Option<String>>>` for the last runner image). It has `new`, `root`, `max_bytes`, `prepare` and `runner_args`.
  - Crate-private: `starting`/`checking` (the two sides of the lock), `remember_image`/`image`, `used_bytes` (a whole-tree walk on a blocking thread), `move_aside` and `leftovers`.
  - `DEFAULT_MAX_GB` and `BYTES_PER_GB`.
- `crates/gridops-host-agent/src/lib.rs`: `pub mod package_cache;`.
- `crates/gridops-host-agent/src/docker.rs`:
  - a `package_cache: Option<PackageCache>` field, initialised to `None` in `new` (one line each);
  - one 5-line block in the GitHub branch of `start`, right after `create_args` and the image;
  - a separate `impl DockerRuntime` block with `#[must_use] with_package_cache` and the private `add_package_cache`;
  - the free `pub async fn check_package_cache(&PackageCache) -> anyhow::Result<bool>` and `remove_package_cache_leftovers`.
- `crates/gridops-host-agent/src/main.rs`:
  - the settings in the doc comment;
  - `package_cache()`, which reads the switch, warns and stays off with a helper socket, parses `_MAX_GB`, runs a startup `prepare` that only warns, and spawns the hourly task;
  - `check_package_cache_hourly`, and the `env_value` helper (the tart agent's shape);
  - `host_runtime_with(docker)` so `serve`'s in-process runtime gets the cache. `host_runtime()` delegates to it, and `probe`/`helper` are unchanged.
- `docs/fleet-agent.md`: two rows in the settings table and the package cache added to the state-dir row. A new `## Package cache` section covers what is shared, turning it on (a systemd drop-in), concurrent jobs, trust (including the `CARGO_HOME` side effects and non-root images), disk and cleanup (including the listing scope), and the `GRIDOPS_HOST_CACHE` signal with an example step.
- `CHANGELOG.md`: an `Unreleased` → `Added` entry.

## Design decisions
- **Lock: `tokio::sync::RwLock`, not a `Mutex`.** A Start holds the **read** side from `prepare` until its runner runs (`feed_secret` returned). The check holds the **write** side from `docker ps` until the cache is moved aside and fresh folders are made. So concurrent Starts do not wait on each other, and the check never decides "idle" while a cached runner is starting. I considered a `Mutex` (A warn 6 says "one lock"). It would serialise every GitHub Start on the machine for the length of `feed_secret` (at least 0.6 s each), for nothing.
- **Listing scope (A warn 6, recorded as asked):** `docker ps -q --no-trunc --filter label=io.gridops.fleet.environment`. Every running runner container of the agent counts, GitLab runners included, which is the brief's own wording ("no runner container of the agent is running").
  - I rejected `--filter volume=/gridops-cache`. If a Docker version did not match a bind mount's destination, the listing would come back empty while jobs run, and the cache would be emptied under them. The label filter's worst case is that the cache is not emptied.
  - Consequence: a machine that always runs a runner (persistent, or back-to-back GitLab jobs) is never emptied. This is documented in `fleet-agent.md` and in the doc comment of `check_package_cache`.
- **The check, in order:**
  1. No remembered image → `Ok(false)`, nothing run, logged at debug.
  2. Remove leftovers (`package-cache.emptying-*`) with `remove_shared_folder`.
  3. Walk the size. At or under the limit → `Ok(false)` at debug, with no Docker call, so a Docker outage does not log a warning every hour.
  4. Take the write lock, list, and use `should_empty`. Then `move_aside()` renames the root to `package-cache.emptying-<uuid>` and `prepare()`s fresh 0755 folders.
  5. Release the lock, log at info, delete the aside tree with `remove_shared_folder(aside, image)` (called, not copied), and return `Ok(true)` only after that.
  - A failed throwaway container only logs; the next pass retries the leftover.
- **The remembered image is the Start's tag (`prepared.image`)**, recorded in `add_package_cache` before the socket branch may swap `image` for the image id. That keeps the whole change to `start` in one block (#297 merge). The runner image is on the machine already (Prepare pulled it), and `remove_shared_folder` uses `--pull=never`. If it has since been pruned, the emptying fails with a warning and is retried next hour.
- **Start refusal:** `prepare()` errors of kind `NotFound` (a missing state dir) and `PermissionDenied` answer `Configuration, false`. Any other IO error answers `Runtime, true`, per A warn 5's split. Every level is created with `DirBuilder::create` (never `create_dir_all`), with mode 0755 set explicitly after creation so the agent's umask does not matter. An existing folder is left as it is. An existing *file* in the folder's place is an error.
- **The cache block comes before the socket branch** in `start`, so a refused cache leaves no shared work folder or runner root behind.
- **GB means GiB** (`1024^3`), the same reading as T's `PLENTY` ("what the default limit comes to"). The conversion is in one place: `max_gb.saturating_mul(package_cache::BYTES_PER_GB)` in `main.rs`.
- **Hourly loop:** `tokio::time::interval(1 h)` with `MissedTickBehavior::Delay`. The first immediate tick is skipped, because no image is known at startup anyway. Errors are logged at warn and never end `serve`.
- **Helper socket:** with `GRIDOPS_AGENT_HELPER_SOCKET` set (on Unix, where it is honoured), one warning is logged and the cache stays off. `HelperRequest` is unchanged.

## Reuse / extend-vs-new
- **Extended:** `DockerRuntime`, with a sibling `with_*` builder, the field and one block in `start`. `remove_shared_folder` is reused as it is for the privileged emptying. `docker()`, `LABEL` and `Refusal` are reused. `--mount type=bind` follows `shared_socket_args`.
- **New:** `package_cache.rs`. The brief's Work list names it, and A warn 2 justifies it: it holds the pure and filesystem parts, and its dependency runs `docker` → `package_cache`, never the other way.
- **New:** `env_value` in `main.rs`. The host agent had no numeric setting. It copies the tart agent's helper shape (A warn 7). #297 has no production code yet, so whichever merges second should reuse this one.

## Architecture notes for A
- **Layers:** host-agent crate only. No change to `gridops-core`, the protocol, `HelperRequest`, the journal or the server.
- **New public API:**
  - the `package_cache` module (`enabled`, `should_empty`, `PackageCache::{new, root, max_bytes, prepare, runner_args}`, `DEFAULT_MAX_GB`, `BYTES_PER_GB`);
  - `DockerRuntime::with_package_cache`;
  - `docker::check_package_cache`.
- **Dependencies:** no new crates. `uuid` and `tokio` were already dependencies.
- **Shared spots touched for #297's merge:** the field, its `new()` initialiser, one block after `let mut image = …` in `start`, the `serve` `_` arm and `host_runtime`, the main.rs doc comment, the settings table, and the CHANGELOG `Added` list. Everything else is in separate items or sections.

## Deviations from spec / wireframe
- None against the brief or A's seams. Two choices go further than either says:
  - The `GRIDOPS_HOST_CACHE` example uses `actions/setup-node`'s `cache:` input.
  - The docs add the non-root-image and `CARGO_HOME` side-effect caveats that A noted for O and S.
- No wireframe (no UI).

## Tier 1 self-check (incl. tests now GREEN)
Every run went through the run's build env and process guard (rustc 1.98.1, uid 1001, so the unwritable-state-dir case runs).
```
cargo test -p gridops-host-agent --test package_cache
test only_the_exact_value_on_turns_the_package_cache_on ... ok
test the_cache_is_emptied_only_when_over_the_limit_and_no_runner_runs ... ok
test a_gitlab_runner_never_gets_the_package_cache ... ok
test two_cargo_fetches_sharing_the_runner_cargo_home_both_succeed ... ok
test a_github_runner_gets_the_package_cache_mount_and_variables_and_nothing_else ... ok
test a_cached_start_creates_missing_folders_and_refuses_without_a_usable_state_dir ... ok
test the_hourly_check_empties_a_full_cache_only_when_no_runner_runs ... ok
test result: ok. 7 passed; 0 failed

cargo test -p gridops-host-agent
  lib 30 passed; main 0; dispatch 8; docker_gitlab 10; docker_runtime 1+1+2 (reruns); package_cache 7; version 1; doctests 0 -- all ok

cargo fmt --all --check                                                                         -> FMT-OK
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl -> Finished, no warnings
RUSTDOCFLAGS="-D warnings" cargo doc -p gridops-host-agent --no-deps
  -> one error, pre-existing and not in this diff: dispatch.rs:125 links to private `Self::recover`. CI does not run rustdoc.
```
No server applies (a CLI agent).

## Evidence appendix
`docs/handoffs/0298-package-cache/evidence.md` has seven entries:
- the GitLab early return;
- the image appended after the cache block;
- `LABEL` on every runner;
- `remove_shared_folder`;
- the `Refusal` codes;
- `docker()` failing on a non-zero exit;
- the systemd `User=`/`StateDirectory`.

## Tests that look wrong (for T)
None.

## Known issues
- **Not covered by tests** (T left these to S and the diff gate): the `main.rs` wiring, the RwLock between Start and the check, the `Runtime, true` mapping for other IO errors, and log levels. They were reviewed by reading only.
- **Windows:** the mode bits are `#[cfg(unix)]`, but I did not compile for a Windows target (it is not a deployment target).
- **A state dir path with a comma** would break the `--mount` value, which Docker parses as CSV. Real state dirs (`/var/lib/gridops-agent`, `~/.gridops/host-agent`) have none, and the code does not guard against it.
- **AC5** is met by T's offline concurrent `cargo fetch` test. The rollout measurement on the lossy host (cold and warm `npm ci`) is the operator's.

## Files changed
- `crates/gridops-host-agent/src/package_cache.rs` (new)
- `crates/gridops-host-agent/src/lib.rs`
- `crates/gridops-host-agent/src/docker.rs`
- `crates/gridops-host-agent/src/main.rs`
- `docs/fleet-agent.md`
- `CHANGELOG.md`
