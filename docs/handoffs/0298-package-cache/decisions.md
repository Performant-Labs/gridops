## Phase 3 Architecture (A, up-front plan review) - 2026-12-09T22:36:45+00:00
- **Decided:** PASS, with 0 block and 8 warn findings (docs/handoffs/0298-package-cache/handoff-A.md).
  - (1) The cache is emptied by renaming `package-cache` aside under the lock and recreating the folders. The moved-aside tree is then deleted with the existing `remove_shared_folder` (a throwaway container from the last cached runner's image), never with `remove_tree` or `std::fs`. The agent is not root, and the files a job wrote are owned by root.
  - (2) `package_cache.rs` holds the pure and filesystem parts: the setting parse, the paths, `prepare()`, `runner_args()`, the size walk and the decision over a listing. `docker.rs` holds the Docker side: listing with `docker()` and `LABEL`, and emptying. It is `docker` → `package_cache`, with no second Docker CLI wrapper.
  - (3) The seam is `DockerRuntime::with_package_cache(cache)`, the sibling of #297's `with_git_cache`, with `new(network, socket)` unchanged. It is applied once in the GitHub branch of `start`, before the image.
  - (4) The mount is `--mount type=bind,source=<state dir>/package-cache,target=/gridops-cache`, never `-v`.
  - (5) The AC3 refusal comes from the runner Start: `prepare()` runs on every cached Start. `Refusal::configuration` covers a missing or unwritable state dir and `Refusal::runtime` other IO errors. Each level below the state dir is created with `create_dir`, never `create_dir_all`. A failed prepare at startup is logged and does not end `serve`.
  - (6) The cache is wired only into `serve`'s in-process runtime. With a helper socket, one warning is logged and the cache stays off; `probe` and `helper` never touch it. One lock spans list and rename in the check and prepare, create and start in Start. F decides and records the listing scope (all labelled containers, or only those with the cache mount).
  - (7) The switch is parsed by a pure function in `package_cache`. `_MAX_GB` uses one `env_value`-shaped helper shared with #297.
  - (8) Docs: the `main.rs` doc-comment settings list, the state-dir row, a CHANGELOG Unreleased/Added entry, and a section separate from #297's.
- **Assumed:**
  - With no `survey.md`, the brief's Work list plus the externals and shared-folder code in `docker.rs` (#126) and #297's A decisions serve as the Reuse map.
  - Production Linux agents run in-process (the systemd unit sets no helper socket), so leaving the cache off in helper mode loses nothing in practice.
  - pl-runner jobs run as root, as the brief says. So the cache's contents below the first level are owned by root, and the agent (`User=gridops-agent`) cannot delete them.
  - `docker ps --filter volume=<mount point>` matches bind mounts by destination. This is taken from Docker's documentation and was not run here.
- **Hedged:**
  - Warn 6's listing scope can be read as a change to the spec, so it is left to F to decide and record, not prescribed.
  - The non-root image risk (`.github/runner/Dockerfile` ends `USER runner`) and the side effects of moving `CARGO_HOME` (where `cargo install` puts tools, a shared `credentials.toml`) are outside the architecture dimensions. They are noted for O and S, not made findings.
- **Evidence:**
  - Read: the brief; `lib.rs`, `main.rs`, `runtime.rs`, `helper.rs` (boundary and request types), `docker.rs` (whole file) and the `supervisor.rs` builders in `crates/gridops-host-agent`; `tests/docker_runtime.rs` (stand-in pattern); `gridops-core/src/fleet/work_folder.rs`; `deploy/systemd/gridops-host-agent.service`; `docs/fleet-agent.md` (settings); `CHANGELOG.md`; `.github/runner/Dockerfile` and `README.md`; `env_value` and `optional_env` in the tart agent and the manager.
  - On `feat/297-git-cache` (b1771d8): `brief.md`, `handoff-A.md`, `decisions.md`, `handoff-T-red.md`, and its diff to `tests/docker_runtime.rs`.
  - `git worktree list`: the primary checkout, the #297 worktree and this one.

## Phase 4 Tester (T, RED) - 2026-12-09T22:49:49+00:00
- **Decided:** RED is valid. Seven tests are in a new `crates/gridops-host-agent/tests/package_cache.rs` with its own stand-in `docker`, so the file merges cleanly with #297 (`tests/docker_runtime.rs` and `tests/docker_gitlab.rs` are untouched, and `Cargo.toml` is unchanged). The tests fix this contract:
  - `package_cache::{enabled, should_empty, PackageCache::{new, prepare, runner_args}}`;
  - `DockerRuntime::with_package_cache`;
  - `docker::check_package_cache(&PackageCache) -> Result<bool, _>`.
  - AC1/AC2 are pinned as "cached args minus the cache's pairs (all before the image) == plain args", with exactly three variables and one read-write `--mount type=bind`.
  - AC3 is pinned through the runner Start (`Failed{Configuration,false}`, with no create and no state dir created).
  - AC4 is pinned as a pure decision over a `docker ps -q` listing plus an end-to-end check that empties through one throwaway `docker run --rm … find /w -mindepth 1 -delete` with the runner's image.
  - AC5 runs two real concurrent `cargo fetch` against an offline local registry, with the Cargo home from `runner_args()`.
- **Assumed:**
  - A "fake listing" means `docker ps -q` output (ids, one per line). F may filter by label or by mount; the test accepts either.
  - `check_package_cache` deletes the moved-aside tree before it returns.
  - Without a cached Start since the cache value was made, the check does nothing (A decision 1).
  - `tar` is present on CI runners.
- **Hedged:**
  - The `main.rs` wiring, the shared lock, the Runtime/retryable split for other IO errors and the docs (AC7) are left to S and the diff gate. They have no test seam (a binary with no tests, or a race that needs time control).
  - The unwritable-state-dir case skips itself under root. It ran here (uid 1001).
- **Evidence:**
  - Worktree compile RED: 13 errors, all on the contract names.
  - The untouched host-agent suites stay green.
  - Stub v1 (today's behaviour) fails 6 tests on their feature assertions, and the GitLab guard is green.
  - Stub v2 (a minimal implementation, in a scratch copy under `/tmp`) passes all 7 and is clippy-clean with CI's command.
  - Eight mutations of stub v2 (`-v` mount, emptying while busy, `std::fs` delete, `create_dir_all`, top-level-only size, args after the image, GitLab gets the cache, wrong Cargo home) are each caught.
  - `cargo fmt --check` is clean.

## Phase 6 Feature Implementor (F) - 2026-12-09T22:59:53+00:00
- **Decided:** Implemented the contract T fixed; all 7 tests in `tests/package_cache.rs` pass, the rest of the host-agent suites stay green, and workspace clippy (CI flags) and fmt are clean.
  - The lock between Start and the check is a `tokio::sync::RwLock`: Start holds it shared from `prepare` until the runner runs, the check holds it exclusively across `docker ps` and the rename aside. So concurrent Starts don't serialise.
  - Listing scope (A warn 6): `docker ps -q --no-trunc --filter label=io.gridops.fleet.environment`, every running runner of the agent including GitLab ones, the brief's wording. A `volume=` filter was rejected because, if it failed to match, the cache would be emptied under running jobs. Documented: a machine that always runs a runner is never emptied.
  - Emptying: rename to `package-cache.emptying-<uuid>` under the lock, `prepare()` fresh folders, then `remove_shared_folder(aside, image)` after the lock; leftovers are retried at the next check. The image is the tag of the last cached GitHub Start.
  - Under the limit, the check makes no Docker call. `NotFound`/`PermissionDenied` from `prepare` answer `Configuration, false`, other IO errors `Runtime, true`.
  - Wired only in `serve`'s in-process runtime; with a helper socket it warns and stays off. GB = GiB; one `env_value` helper in `main.rs`.
- **Assumed:** The runner image recorded at Start is still local when the hourly check runs (Prepare pulled it; `--pull=never`). State dir paths contain no comma (the `--mount` value is CSV).
- **Hedged:** The `main.rs` wiring, the lock and log levels have no test seam and were checked by reading only. Windows was not compiled (mode bits are `cfg(unix)`). The docs add the non-root-image and moved-Cargo-home caveats A noted for O and S.
- **Evidence:** `docs/handoffs/0298-package-cache/handoff-F.md` (Tier 1 output) and `evidence.md` (7 source excerpts).

## Phase 7 Tester (T, GREEN) - 2026-12-09
- **Decided:** PASS. The suite is GREEN (package_cache 7/7; the whole host-agent crate passes), fmt and clippy (CI flags) are clean, and F's numbers reproduced. No test was wrong, so none changed.
- **Assumed:** The `main.rs` wiring, the RwLock and log levels need no test here; S and the diff gate review them by reading.
- **Hedged:** The `Runtime, true` mapping for other IO errors is untested. Windows was not compiled.
- **Evidence:** A scratch-copy mutation (dropping the "no runner running" half of `should_empty`) failed 2 of 7 tests. Handoff: `docs/handoffs/0298-package-cache/handoff-T-green.md`.
- A phase 7 (#298): anti-duplication gate PASS; two warns (env_value copy of tart agent's, serve wiring via host_runtime_with).
