# Handoff-T-red: Phase 4 - Shared host package cache (npm, Cargo) (#298)

**Date:** 2026-12-09
**Branch:** feat/298-package-cache (head 671c91d, A's PASS; no production code yet)
**Brief / wireframe reviewed:** `docs/handoffs/0298-package-cache/brief.md`, `docs/handoffs/0298-package-cache/handoff-A.md`, `docs/handoffs/0298-package-cache/decisions.md`. Wireframe: N/A (no UI).

## A precondition
Confirmed. A returned **PASS** on the plan (671c91d, `chore(#298): a -- verdict: PASS`), with 0 block and 8 warn findings. The tests follow A's seams:
- warn 1: emptying goes through a throwaway container from the last cached runner's image, never `std::fs`;
- warn 2: the decision is pure, over a listing given as data;
- warn 3: `DockerRuntime::new(None, None)` is unchanged, and `with_package_cache(cache)` adds the cache;
- warn 4: `--mount type=bind`, never `-v`;
- warn 5: the AC3 refusal comes from the runner Start, and a missing state dir is never created;
- warn 7: the switch parse is pure.

All the tests are in a **new file**, `crates/gridops-host-agent/tests/package_cache.rs`, with its own stand-in `docker`. `tests/docker_runtime.rs` and `tests/docker_gitlab.rs` are not touched, so this merges cleanly with #297 (A's "Coexistence" note). There is no `Cargo.toml` change: the test uses only the crate's existing dependencies (`sha2`, `uuid`, `serde_json`, `tokio`, `anyhow`) and the system `tar`.

## Contract the tests fix (F must provide these names)
In Rust, a RED over new items starts as a compile RED (the #126, #140, #146, #148 and #297 precedent).

- `pub mod package_cache;` in `crates/gridops-host-agent/src/lib.rs`.
- `package_cache::enabled(value: Option<&str>) -> bool`: true only for exactly `"on"`. `main.rs` passes `env::var("GRIDOPS_AGENT_PACKAGE_CACHE").ok().as_deref()`.
- `package_cache::should_empty(used_bytes: u64, max_bytes: u64, listing: &str) -> bool`. `listing` is the output of `docker ps -q` (one container id per line), and blank lines name no container. The result is true only when `used_bytes > max_bytes` **and** the listing names no container.
- `package_cache::PackageCache: Clone`, with these methods:
  - `new(state_dir: PathBuf, max_bytes: u64) -> PackageCache`. The root is `state_dir/package-cache`. Clones share state: the hourly check must know the image of a Start made through a clone.
  - `prepare(&self) -> std::io::Result<()>` (synchronous). It creates `package-cache`, `npm/` and `cargo/` when they are missing, each with mode **0755**, and keeps what is in them. It never creates the state dir.
  - `runner_args(&self) -> Vec<String>`: adjacent flag/value pairs, which are one `--mount type=bind,source=<root>,target=/gridops-cache` (no `readonly`) and `-e` for `npm_config_cache=/gridops-cache/npm`, `CARGO_HOME=/gridops-cache/cargo` and `GRIDOPS_HOST_CACHE=on`. `src=`/`dst=`/`destination=` are accepted for the mount keys, and `--env` for `-e`.
- `DockerRuntime::with_package_cache(self, cache: PackageCache) -> Self`.
- `gridops_host_agent::docker::check_package_cache(cache: &PackageCache)`, `async`, returns `Result<bool, E>` with `E: Debug`. `Ok(true)` means it emptied the cache. It is a free function, so the hourly task can hold a clone of the cache and not the runtime (A warn 6).

**Behaviour the tests rely on:**
- **Start (GitHub only).** A runtime with the cache runs `prepare()` on every GitHub Start, before `docker create`. It adds `runner_args()` before the image and changes no other argument.
  - A `prepare` error for a missing state dir (`NotFound`) or an unwritable one (`PermissionDenied`) answers `Failed { Configuration, retryable: false }`, and nothing is created.
  - GitLab Starts get none of it.
- **The check.** The cache's size is the bytes of the files in the whole tree.
  - It lists the agent's running runner containers with a `docker ps` (or `docker container ls`) call. The call names the label `io.gridops.fleet.environment` or the mount `/gridops-cache`, and the listing scope is F's to decide (A warn 6).
  - When `should_empty` holds, it empties the cache with **one** `docker run --rm … --network none … <folder>:/w … <runner image> … find /w -mindepth 1 -delete`. This is `remove_shared_folder`, and the `<folder>` mount may be `-v` or `--mount`.
  - The check returns only after that, leaving `package-cache/npm` and `package-cache/cargo` empty with mode 0755, and nothing else in the state dir. A moved-aside tree must be gone by then.
  - With no cached GitHub Start since the cache value was made, it has no image, so it answers `Ok(false)` and runs nothing.

## Tests authored
All are in `crates/gridops-host-agent/tests/package_cache.rs`.

| Test | AC / behaviour | Tier, and why |
|---|---|---|
| `only_the_exact_value_on_turns_the_package_cache_on` | AC1 ("unset or anything else: off"). `Some("on")` is on. `None`, `""`, `off`, `ON`, `On`, ` on`, `on `, `1`, `true` and `yes` are off. | Unit, on a pure function. `main.rs` has no tests (A warn 7). |
| `the_cache_is_emptied_only_when_over_the_limit_and_no_runner_runs` | AC4's decision over a fake `docker ps -q` listing: over and idle empties, blank lines count as idle, at or under the limit never empties, and one or two running ids never empties. | Unit, on the pure decision (A warn 2). This is the AC's "fake listing". |
| `a_github_runner_gets_the_package_cache_mount_and_variables_and_nothing_else` | AC1 + AC2. The **same** Start request runs through `new(None, None)` and through `new(None, None).with_package_cache(..)`, with each `docker create` recorded NUL-separated.<br>- The plain arguments name no `/gridops-cache`, `package-cache`, `npm_config_cache`, `CARGO_HOME` or `GRIDOPS_HOST_CACHE`, and the plain Start creates no folder.<br>- In the cached arguments, the cache's pairs are removed only when they come **before the image**, and what is left must **equal** the plain arguments.<br>- Exactly the three variables are there. Exactly one mount is there: `type=bind`, source `<state>/package-cache`, target `/gridops-cache`, not read-only. A `-v`/`--volume` pair for the cache fails the test.<br>- The stand-in records that `npm/` and `cargo/` existed **at `docker create`**.<br>- `npm_config_cache` and `CARGO_HOME`, mapped through the mount, are the cache's `npm/` and `cargo/`. | Integration with the stand-in `docker`. These are the `docker create` arguments the AC names. |
| `a_gitlab_runner_never_gets_the_package_cache` | AC2 ("a GitLab runner does not"). A runtime with the cache and the socket starts a GitLab runner (the stand-in prints the ready marker), and its create arguments contain none of the cache's names or paths. **Guard**: RED only at compile. | Integration with the stand-in. |
| `a_cached_start_creates_missing_folders_and_refuses_without_a_usable_state_dir` | AC3, through four Starts:<br>- With the state dir present and no cache, the Start succeeds and `package-cache`, `npm` and `cargo` are 0755.<br>- With `npm/` removed and a file a job left in `cargo/registry/`, the next Start recreates `npm/` with 0755, keeps the file, and the folders exist at create.<br>- With a **missing** state dir, the Start answers `Failed{Configuration,false}`, no `docker create` happens, and the state dir is not created.<br>- With an **unwritable** state dir (0555), the Start answers `Failed{Configuration,false}` and no create happens. This case is skipped, with a message, only when running as root. | Integration. The AC is about the Start's answer and whether a container is created. |
| `the_hourly_check_empties_a_full_cache_only_when_no_runner_runs` | AC4 end to end. A 2 MiB file sits four folders down, under a 1 MiB limit (so only a whole-tree walk sees it over), plus an npm entry.<br>1. No cached Start yet, over the limit and idle: `Ok(false)`, nothing run, the files intact.<br>2. A Start with a 30 GB limit, idle: `Ok(false)`, nothing run.<br>3. A Start with the 1 MiB limit, and `ps` lists a running id: `Ok(false)`, nothing run. A `ps` call named the agent's label or the mount.<br>4. Idle: `Ok(true)`. Exactly one `docker run` happened, with `--rm`, `--network none`, the **runner's image** and `find /w -mindepth 1 -delete`. The stand-in empties that folder (only inside the test's state dir), the old content is gone, `npm/` and `cargo/` are there again (0755, empty), and the state dir holds only `package-cache`.<br>5. Checking again: `Ok(false)`, with no second run. | Integration with the stand-in. The stand-in records the throwaway container, which is how A warn 1 is checked without relying on `std::fs`. |
| `two_cargo_fetches_sharing_the_runner_cargo_home_both_succeed` | AC5 ("real concurrency check"), offline.<br>- `prepare()` runs, and `CARGO_HOME` is taken from `runner_args()` and mapped to the host through the mount. It must be `<state>/package-cache/cargo`.<br>- A local registry is built: 12 crates of 40 files each, packed with `tar`, with sha256 checksums in the index.<br>- Two projects, two separate "checkouts", each replace crates-io with that registry. Two `cargo fetch` run **at once** with that `CARGO_HOME` and nothing else `CARGO_*`.<br>- Both exit 0, Cargo's `.package-cache` lock is in the shared `CARGO_HOME`, there is one `registry/src/<source>` folder, and every crate is extracted completely (`.cargo-ok` and its last file). | End to end with the real `cargo` (`$CARGO`). The AC asks for real processes. A local registry keeps it network-free and deterministic, so it runs in CI and no manual check is needed. |

**Deliberately not tested** (left for review by S and the diff gate):
- The `main.rs` wiring: on only in `serve`, off with a helper socket, the `_MAX_GB` parse and the GB-to-bytes conversion, the startup `prepare` that only logs, and the hourly `tokio` interval.
- The lock shared between Start and the check.
- The "Runtime, retryable" answer for other IO errors.
- Log levels.
- `docs/fleet-agent.md`, the CHANGELOG and the `main.rs` doc comment (AC7).

`main.rs` is a binary with no tests, and the lock race needs time control. None of these has an AC with a test requirement except AC7, which is docs.

## RED confirmation
All runs went through the run's build env and process guard, with rustc 1.98.1 (CI's) and uid 1001, so the unwritable-state-dir case **runs** and is not skipped.

**1. Compile RED in the worktree (the real state): only the contract items are missing.**
```
cargo test -p gridops-host-agent --test package_cache
error[E0432]: unresolved import `gridops_host_agent::package_cache`          --> tests/package_cache.rs:41:5
error[E0425]: cannot find function `check_package_cache` in module `docker`  --> tests/package_cache.rs:669, 682, 702, 718, 763
error[E0599]: no method named `with_package_cache` found for struct `DockerRuntime`  --> tests/package_cache.rs:433, 520, 556, 595, 623, 678, 691
error: could not compile `gridops-host-agent` (test "package_cache") due to 13 previous errors

cargo test -p gridops-host-agent --lib --bins --test dispatch --test docker_runtime --test docker_gitlab --test version
  lib 30 passed; main 0; dispatch 8; docker_gitlab 10; docker_runtime 2 (+ reruns); version 1   (untouched suites stay green)
cargo fmt -p gridops-host-agent --check   -> clean
```

**2. Runtime RED behind the compile RED.** These runs used throwaway stubs in a scratch copy of the tree (`/tmp`). The stubs were never in the worktree and never staged.

**Stub v1: today's behaviour under the new names.** `enabled` and `should_empty` always answer false, `runner_args` is empty, `prepare` is a no-op, `with_package_cache` is a no-op, and the check answers `Ok(false)`.
```
only_the_exact_value_on_turns_the_package_cache_on                         panicked: assertion failed: package_cache::enabled(Some("on"))
the_cache_is_emptied_only_when_over_the_limit_and_no_runner_runs           panicked: assertion failed: package_cache::should_empty(MAX + 1, MAX, idle)
a_github_runner_gets_the_package_cache_mount_and_variables_and_nothing_else  Error: the runner must get exactly the three cache variables: []
a_cached_start_creates_missing_folders_and_refuses_without_a_usable_state_dir Error: <tmp>/state/package-cache is missing
the_hourly_check_empties_a_full_cache_only_when_no_runner_runs              Error: the check must list the agent's runner containers: inspect -f {{.Id}} gridops-…
two_cargo_fetches_sharing_the_runner_cargo_home_both_succeed               Error: the cache gives a runner no CARGO_HOME: []
a_gitlab_runner_never_gets_the_package_cache                               ok   (guard)
```

**Stub v2: a minimal implementation of the contract in the scratch copy.** It has a field, the builder, a block after `create_args` in the GitHub branch, and `check_package_cache` with rename-aside + `prepare()` + `remove_shared_folder`. It shows the suite is satisfiable, and that the stand-in, the local registry and the concurrent `cargo fetch` all work: **7 passed, 0 failed** (about 1.2 s). Clippy with CI's command (`cargo clippy -p gridops-host-agent --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl`) is clean on `tests/package_cache.rs`.

**Mutations of stub v2. Each was caught, and by the test meant to catch it:**
| Mutation | Failing test(s) and message |
|---|---|
| M1: mount with `-v <root>:/gridops-cache` | AC2: `the cache must be mounted with --mount, not -v …`; AC3: `npm/ and cargo/ must exist before the runner is created: ""`; AC5: `no --mount holds CARGO_HOME=…` |
| M2: empty even while a runner runs | AC4 end to end: `the cache must not be emptied while a runner runs: Ok(true)`; the AC4 unit test |
| M3: delete the moved-aside tree with `std::fs::remove_dir_all` | AC4 end to end: `the files are emptied by one throwaway container` |
| M4: `create_dir_all` (creates a missing state dir) | AC3: `a missing state directory must refuse the Start as a configuration error: Succeeded {…}` |
| M5: size of the top level only | AC4 end to end: `a full cache with no runner running must be emptied: Ok(false)` |
| M6: cache arguments after the image | AC1/2: `the package cache changed more than its own arguments (or put them after the image)` |
| M7: GitLab runners get the cache too | AC2 GitLab: `a GitLab runner got /gridops-cache: […]` |
| M8: `CARGO_HOME=/gridops-cache/cargo/registry` | AC2: `exactly the three cache variables`; AC5: `CARGO_HOME must be the prepared cargo/ folder of the cache` |

## Notes for F
- `PackageCache` clones must share the remembered image (and the lock, per A warn 6). The end-to-end AC4 test starts through `runtime.with_package_cache(cache.clone())` and then checks with `&cache`.
- The stand-in answers `docker ps`/`docker container ls` with whatever the test put in `ps-output` (a container id, or nothing), whatever the filters. Your listing call must name `io.gridops.fleet.environment` (through `LABEL`) or `/gridops-cache`. Record the scope you chose in `handoff-F.md` (A warn 6).
- The stand-in's `run` empties the folder mounted at `/w` (by `-v X:/w` or `--mount …,target=/w`) only when it lies inside the test's state dir. Any other `run` fails, so an emptying that mounts something else shows up as a failure.
- `check_package_cache` must finish deleting the moved-aside tree before it returns. A background deletion would fail the "nothing else in the state directory" assertion.
- The unwritable case relies on `create_dir` under a 0555 folder giving `PermissionDenied` and the missing case on `NotFound`. Both must map to `Configuration, false`.
- A failing Docker-side test prints the rerun's stdout and stderr and every `docker` call the stand-in saw.

## Ready for F
RED is valid. Each new test fails before the feature for the right reason:
- in the worktree, on the missing contract items only (13 E0432/E0425/E0599 errors, all in `tests/package_cache.rs`), while the untouched suites stay green;
- behind that, against today's behaviour (stub v1), on its own feature assertion. The GitLab test is a guard and is green by design once it compiles.

A minimal implementation passes all 7, and 8 plausible wrong implementations are each caught. F may implement against these tests.
