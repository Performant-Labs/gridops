# Handoff-T-red: Phase 4 - Integrity pass for the package cache (npm verify, Cargo crate checksums) (#300)

**Date:** 2026-12-10
**Branch:** feat/300-package-cache-verify (head b6760d3, A's PASS in round 2; no production code yet)
**Brief / wireframe reviewed:** `docs/handoffs/0300-package-cache-verify/brief.md` (amended after A's round 1), `docs/handoffs/0300-package-cache-verify/handoff-A.md`, `docs/handoffs/0300-package-cache-verify/decisions.md`. Wireframe: N/A (no UI).

## A precondition
Confirmed. A returned **PASS** on the plan in round 2 (b6760d3, `chore(#300): a -- verdict: PASS`), with 0 block and 6 warn findings. Round 1's BLOCK (e9e5270) is resolved by the amended brief. The tests follow A's warns where they name a testable behaviour:
- **warn 1** (the `Notify` semantics) is pinned in both directions, as A asked: a Start that finished before the pass does not cut it short, and a Start that begins waiting while the pass holds the lock *before* npm starts still gets the lock within 5 s.
- **warn 2:** the existing stand-in `docker` is extended, not duplicated. Its `run` now blocks for the npm container, and it deletes the paths of the deletion container. Each container keeps its own argument log.
- **warn 4:** AC6 checks that `<src>/.cargo-ok` comes before `<src>`, and that every path resolves inside the mount (through `--workdir`, or as an absolute path under the target).
- **warn 5:** the FIFO cases are covered: a `.crate` that is a FIFO, or a link to one, must never block the walk. The check-then-open race is not tested (see "Not tested").
- **warn 6:** AC4's log check needs only npm's stderr in the warn line, not the exit code.
- **warn 3** (a deterministic name for the npm container, and `rm -f` before `run`) is **not** pinned. It is A's suggestion, not the brief's. It is left for review.

All tests are in **`crates/gridops-host-agent/tests/package_cache.rs`** (#298's file). It is the only file changed: there is no new test file, no new dependency and no `Cargo.toml` change. The tests use `sha2`, `serde_json`, `tracing`, `tracing-subscriber`, `tokio` and `uuid`, which the crate already depends on, plus the system `mkfifo`.

## Contract the tests fix (F must provide these names)
In Rust, a RED over new items starts as a compile RED (the #126, #140, #146, #148, #297 and #298 precedent).

- **`package_cache::no_runner_running(listing: &str) -> bool`** (pub). It is true only when the `docker ps -q` listing names no container; blank lines name none. `should_empty` calls it, and its existing test is unchanged.
- **`pub mod cargo;`** declared from `package_cache.rs`, in `src/package_cache/cargo.rs`, with:
  - `pub enum Reason { HashMismatch, NoChecksum, OrphanSrc }`, deriving at least `Debug, Clone, Copy, PartialEq` (the log names are `hash-mismatch`, `no-checksum` and `orphan-src`);
  - `pub struct Eviction { pub path: PathBuf, pub reason: Reason, pub bytes: u64 }`, deriving at least `Debug`. The test builds expected values with a struct literal, so these three fields must be the only ones, and all pub.
    - `path` is **relative to the Cargo home**: `registry/cache/<index>/<name>-<version>.crate`, or `registry/src/<index>/<name>-<version>`.
    - `bytes` is the size of the `.crate`, or the sum of the regular files under the source folder (links are not followed).
  - **`pub fn evictions(cargo_home: &Path) -> Vec<Eviction>`**: the pure, synchronous eviction decision (the first hash). It deletes nothing. A `.crate` that fails its check yields **two** entries with the same reason: the `.crate`, and its source folder when that exists. An orphaned source yields one `OrphanSrc` entry.
- **`PackageCache::npm_verify_args(&self, image: &str) -> Vec<String>`** (pub). It holds the npm verify container's own `docker run` arguments, from its mount to its command:
  - a read-write `--mount type=bind,…` before the image (never `-v`);
  - the image, exactly once;
  - after the image, `cache verify --cache <dir>` (or `npm cache verify --cache <dir>`), where `<dir>` reaches the cache's `npm/` folder through that mount;
  - no runner label.

  The `run`, the hardening flags and `--name` may come from the private shared helper in `docker.rs`, and so may `--entrypoint npm`. The pure check accepts both layouts.
- **`gridops_host_agent::docker::verify_package_cache(cache: &PackageCache)`**: `pub async`, returns `Result<T, E>` with `T: Debug` and `E: Debug` (`anyhow::Result<()>` is expected). The tests call it in the same task as a Start (`tokio::join!`), so it need not be `Send`.

**Behaviour the tests rely on:**
- **No image, no pass.** With no remembered image (no cached GitHub Start since the value was made), it answers `Ok` and runs no container.
- **The listing.** Under the lock it lists the runners with a `ps` call that names `io.gridops.fleet.environment` (or `/gridops-cache`), as `check_package_cache` does. With a running id listed it answers `Ok`, runs no container and deletes nothing.
- **The deletion container**, run when there is anything to delete:
  - exactly **one** `docker run` per pass, from the remembered image;
  - before the image: `--rm`, `--pull never` (or `--pull=never`), `--network none`, `--cap-drop ALL`, `--cap-add DAC_OVERRIDE` and `--cap-add FOWNER`;
  - `--entrypoint rm` (or a path ending in `/rm`), with no `-c` anywhere and no `-v`;
  - exactly one `--mount`: `type=bind`, `source=<state>/package-cache/cargo`, any target, not read-only;
  - after the image: recursive and forced flags (`-rf`, `-r -f` or `--recursive --force`), then `--`, then the paths;
  - each path is either relative, with `--workdir`/`-w` set to the target (or a folder inside it), or absolute under the target;
  - the paths are exactly the evictions left after the re-hash, plus `<src>/.cargo-ok` for each evicted source folder, placed **before** that folder.
- **The re-hash.** The pass hashes again under the lock, after the listing: a candidate that is good by then is kept. The stand-in rewrites one crate with good bytes during `ps`.
- **The npm container:**
  - one attached `docker run` (no `--detach`; the stand-in models `docker run` blocking until the container ends);
  - `--name gridops-npm-verify-…`, `--rm`, no runner label, and the remembered image;
  - `npm` as the entrypoint (`--entrypoint npm` or `/usr/bin/npm`), or `--entrypoint ""` with `npm` first after the image;
  - the `npm_verify_args` shape above.

  A run that a Start did not interrupt must be allowed to end by itself.
- **A failed `npm cache verify`** (`docker run` exits 1 with stderr) is logged at **WARN**. The record contains `Package cache` and npm's last stderr line, and logging `docker()`'s error with `{error:#}` does that. The pass then answers **`Ok`**.
- **A Start during the verify.** The pass runs `docker rm -f <that name>` (or `container rm --force`), and the Start gets the lock within 5 s. The cut-short pass answers `Ok`. A Start that signals while the pass holds the lock but before npm runs must not be lost.

## Tests authored
All are in `crates/gridops-host-agent/tests/package_cache.rs`, after #298's tests. Nine are new. #298's seven are unchanged, and they still pass against the extended stand-in (see stub v2 below).

| Test | AC / behaviour | Tier, and why |
|---|---|---|
| `a_crate_that_does_not_match_its_index_checksum_is_evicted_with_its_source` | **AC1.** The fixture is a Cargo home with sparse-index `.cache` files in Cargo's real on-disk format (`0x03`, `u32` LE `2`, the etag and a NUL, then `<version>` NUL `<json>` NUL pairs), copied from a real file on this host.<br>- **Kept, crate and source:** `serde-1.0.200`, `sha-1-0.10.1` (a `-<digit>` in the name), `pre-release-0.1.0-alpha.1` (a `-` in the version), `MixedCase-1.0.0` (a lowercase index path), `cc-1.2.0` (`2/`) and `syn-2.0.0` (`3/s/`). Each index lists a decoy `0.0.1` line with a wrong checksum first.<br>- **Evicted:**<br>&nbsp;&nbsp;- `bad-crate-1.0.0` (tampered): `HashMismatch` for both its `.crate` and its source;<br>&nbsp;&nbsp;- `nochk-1.0.0`: its index has only `0.9.0`, and that line holds 1.0.0's very checksum. `NoChecksum` for both;<br>&nbsp;&nbsp;- `unindexed-3.1.4`: no index file. `NoChecksum`.<br>- The list must be **exactly** these 5 `(path, reason, bytes)`, and nothing on disk is deleted. | Unit, on the pure decision, as the AC asks. |
| `an_orphaned_source_is_evicted_and_links_are_never_followed` | **AC2** and the brief's "untrusted tree".<br>- `orphan-2.0.0/` with no `.crate` is evicted as `OrphanSrc` with its bytes, and a good `serde` beside it is kept.<br>- A `.crate` that is a **link to a FIFO**, and one that **is a FIFO**: the walk must end within 20 s (it runs on its own thread).<br>- `registry/cache/evil` and `registry/src/evil` are **links to an outside folder** holding a `.crate` and a source.<br>- `registry/src/<index>/linkdir-1.0.0` is a **link to an outside 1 MiB folder**.<br>- Every eviction must be plain relative components, with no ancestor that is a link or not a real folder. A listed `linkdir` must count fewer than 1 MiB. | Unit, on the pure decision. A link that is followed shows up in the eviction paths the deletion container would get, which is the real danger. |
| `no_runner_runs_only_when_the_listing_names_no_container` | **AC3's** pure function: `""` and `"\n  \n"` are idle; one or two ids are busy. | Unit. |
| `npm_cache_verify_gets_the_cache_npm_folder_through_a_bind_mount` | **AC4's** pure argument function: a bind `--mount` (read-write, no `-v`), the image once, `[npm] cache verify --cache <dir>` after it, `<dir>` mapped through the mount to `<state>/package-cache/npm`, and no runner label. | Unit, as the AC asks. |
| `the_pass_does_nothing_while_a_runner_runs` | **AC3** end to end. A failing crate is on disk.<br>(1) There is no image yet: `Ok`, no `run`, the crate intact.<br>(2) After a Start, `ps` lists a running id: `Ok`, **no `run` at all** (neither container), the crate and its source intact, and a `ps` call named the agent's label. | Integration, with the stand-in's fake listing. |
| `the_pass_deletes_its_evictions_in_one_hardened_container_after_a_double_dash` | **AC6**, plus AC1/AC2 on disk.<br>- The fixture has a good `serde`, a tampered `bad-crate` with its source, an orphaned `orphan-2.0.0`, and `fixed-later`, which is bad at the first hash. The stand-in's `ps-hook` rewrites `fixed-later` with good bytes while the pass lists the runners.<br>- **One** deletion container is run, with all the flags and the mount listed in the contract.<br>- The paths after `--` are exactly `bad-crate`'s `.crate`, its source, the orphan, and each of those two folders' `.cargo-ok`, which come before their folder.<br>- On disk, `bad-crate` and the orphan are gone; `serde` and `fixed-later` are kept. | Integration. The stand-in records the arguments and performs the deletion inside the mount, so the paths are checked as the container would resolve them. |
| `npm_cache_verify_runs_in_a_named_container_and_its_failure_is_only_logged` | **AC4** end to end, and A warn 1 direction (i). Logs are captured with a `tracing_subscriber` in the rerun process.<br>- After a Start that has **finished**, the pass runs `npm cache verify` **once**. The recorded `run` passes the npm check with `whole = true` (npm really is the program), has `--rm`, and is named `gridops-npm-verify-…`.<br>- It **ends by itself**, so the earlier Start did not cut it short.<br>- With `npm-mode=fail` (exit 1, stderr ending `npm error verify broke on …`), the pass answers `Ok`, npm ran a second time, and a **WARN** record holds `Package cache` and `verify broke`. | Integration with the stand-in. |
| `a_start_during_npm_verify_gets_the_lock_within_5_s_and_the_container_is_removed` | **AC5.** `npm-mode=wait`, so the verify would run 20 s. Once the stand-in reports the verify container running, a GitHub Start through a runtime with the same cache is timed. All of this runs in one `tokio::join!` with a 60 s guard.<br>- The Start succeeds in **< 5 s**.<br>- A `rm -f <that name>` call follows the run.<br>- The verify did not end by itself.<br>- The pass answers `Ok`. | Integration with the extended stand-in, as the AC asks. |
| `a_start_that_waits_before_npm_verify_begins_still_gets_the_lock_within_5_s` | **A warn 1 direction (ii).**<br>- A first pass, with no Start, counts the pass's `ps` calls (*k*). It must list the runners, and its verify must run to its end.<br>- In the second pass the stand-in's *k*-th `ps` (the one just before npm, under the lock) takes 2 s. A Start issued during it must succeed in **< 5 s**, the pass answers `Ok`, and a verify that did run must have been removed. | Integration. This is the only test that catches a `Notify` that loses a Start's signal. |

**Deliberately not tested** (left for review by S and the diff gate):
- **The `main.rs` hook:** one call after the size check, only on `Ok(false)`, with its error logged. `main.rs` is a binary with no tests, as in #298.
- **The time-of-check/time-of-use race in the hashing walk** (A warn 5: a file swapped for a FIFO between `symlink_metadata` and `open`). It cannot be timed deterministically. The in-place FIFO and the link to a FIFO cover the "never blocks" half.
- **A warn 3:** a deterministic name for the npm container, `rm -f` before `run`, and `rm -f` on the 10-minute timeout or on an error. The brief does not ask for these, so they are left as A's suggestion. The stand-in tolerates an `rm -f` before `run`: the run clears its removal marker when it starts.
- **Log lines other than the npm-failure warn:** the eviction info lines, the cut-short info, the debug skips and the summary.
- **`docs/fleet-agent.md`, and clippy (AC7).** T checks these at Phase 6.

## RED confirmation
Every run went through the run's build env and process guard. The toolchain was rustc 1.98.1 (CI's), on uid 1001.

**1. Compile RED in the worktree (the real state).** Only the four contract items are missing.
```
cargo test -p gridops-host-agent --test package_cache
  4 error[E0425]: cannot find function `no_runner_running` in module `package_cache`
  8 error[E0425]: cannot find function `verify_package_cache` in module `docker`
  1 error[E0432]: unresolved import `gridops_host_agent::package_cache::cargo`
  1 error[E0599]: no method named `npm_verify_args` found for struct `PackageCache` in the current scope
error: could not compile `gridops-host-agent` (test "package_cache") due to 14 previous errors

cargo test -p gridops-host-agent --lib --bins --test dispatch --test docker_runtime --test docker_gitlab --test git_cache --test version
  lib 30 passed; main 0; dispatch 8; docker_gitlab 11; docker_runtime 1+1+3 (its reruns); git_cache 7; version 1   (untouched suites stay green)
cargo fmt -p gridops-host-agent --check   -> clean
```

**2. Runtime RED behind the compile RED.** These runs used throwaway stubs in a scratch copy of the workspace under `/tmp`. The stubs were never in the worktree, were never staged, and have been removed.

**Stub v1: today's behaviour under the new names.**
- `no_runner_running` always answers false.
- `npm_verify_args` is empty.
- `cargo::evictions` is empty.
- `verify_package_cache` answers `Ok(())` and does nothing.

It compiles against the tests, with no type errors in the test code. **All 9 new tests fail on their own feature assertion**, and #298's 7 pass against the extended stand-in:
```
no_runner_runs_only_when_the_listing_names_no_container                     panicked: assertion failed: package_cache::no_runner_running("")
npm_cache_verify_gets_the_cache_npm_folder_through_a_bind_mount             Error: registry.example/pl-runner:pinned must appear exactly once: []
a_crate_that_does_not_match_its_index_checksum_is_evicted_with_its_source   Error: the eviction list is wrong (expected the 5 evictions, got [])
an_orphaned_source_is_evicted_and_links_are_never_followed                  Error: the source of a crate whose .crate is gone must be evicted as orphan-src with its bytes: []
the_pass_does_nothing_while_a_runner_runs                                   Error: the pass must list the agent's runner containers:
the_pass_deletes_its_evictions_in_one_hardened_container_after_a_double_dash Error: the evictions must be deleted by exactly one throwaway container, not 0:
npm_cache_verify_runs_in_a_named_container_and_its_failure_is_only_logged   Error: the pass must run npm cache verify once, in a container named gridops-npm-verify-…: []
a_start_during_npm_verify_gets_the_lock_within_5_s_and_the_container_is_removed  Error: the pass never ran npm cache verify:
a_start_that_waits_before_npm_verify_begins_still_gets_the_lock_within_5_s  Error: the first pass must list the runners and run npm cache verify to its end (0 listings, verify ended ""):
test result: FAILED. 7 passed; 9 failed
```

**Stub v2: a minimal implementation of the contract in the scratch copy.** It shows the suite can be satisfied, and that the extended stand-in works for every container. It has:
- the walk in `cargo.rs`, which checks types with `symlink_metadata` and opens files with `O_NONBLOCK`;
- a `Notify` in `PackageCache`, which `starting()` fires with `notify_waiters()`;
- in `verify_package_cache`, the `Notified` is enabled before `checking()`, and the pass skips npm when that signal has already fired.

Result: **16 passed, 0 failed** (about 4 s). Clippy with CI's command (`cargo clippy -p gridops-host-agent --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl`) reports **nothing in `tests/package_cache.rs`**. Its one finding, `manual_contains`, was fixed in the worktree file.

**Mutations of stub v2.** Each is caught by the test meant to catch it:

| Mutation | Failing test(s) and message |
|---|---|
| M1: `starting()` uses `notify_one()` (a stale permit, A warn 1) | npm (AC4): `the pass must run npm cache verify once …: []`; (ii): `the first pass must … run npm cache verify to its end (1 listings, verify ended "")`; AC5: `the pass never ran npm cache verify` |
| M2: the `Notified` is made at the npm wait, not enabled before the lock (A warn 1, the lost signal) | (ii) only: `a Start that began waiting while the pass listed the runners before npm cache verify took 24.95s to get the lock` |
| M3: on the signal, the `docker()` future is dropped and there is no `rm -f` | AC5: ``the verify container must be removed with `docker rm -f gridops-npm-verify-x` `` |
| M4: no interruption at all | AC5: `a Start during npm cache verify took 22.37s to get the package-cache lock` |
| M5a: split `<name>-<version>` only at the last `-` | AC1: `the eviction list is wrong` (`pre-release-0.1.0-alpha.1`) |
| M5b: split only at the first `-` | AC1: `the eviction list is wrong` (`sha-1`, `bad-crate`); AC6: `the deletion container must get exactly the evictions` |
| M6: follow links (`fs::metadata`, `Path::is_dir`, no `O_NONBLOCK`) | AC2: `the eviction registry/cache/evil/elsewhere-1.0.0.crate goes through registry/cache/evil, which is not a real folder: a link was followed` |
| M7: no re-hash under the lock | AC6: `the deletion container must get exactly the evictions` (`fixed-later` was in the list) |
| M8: no `.cargo-ok` before its folder (A warn 4) | AC6: `the deletion container must get exactly the evictions (and their .cargo-ok markers)` |
| M9: delete through `--entrypoint /bin/sh … -c 'rm -rf -- "$@"'` | AC6: `the deletion container must run rm as its entrypoint, never a shell` |
| M10: a failed npm verify fails the pass (`result?`) | AC4: ``a failed npm cache verify must not fail the pass: Err(`docker run` failed: npm warn …`` |
| M11: the npm cache mounted with `-v` | AC4 pure: `the npm verify container must mount the cache with --mount, not -v`; AC4 stand-in |
| M12: the listing is ignored | AC3: `while a runner runs the pass must run no container and delete nothing` |
| M13: take the first index line's `cksum`, whatever its version | AC1: `the eviction list is wrong`; AC2: `a good crate must be kept`; AC6 |
| M14: the index file name is not lowercased | AC1: `the eviction list is wrong` (`MixedCase`) |
| M15: the Cargo deletion runs while a runner runs (only npm checks the listing) | AC3: `while a runner runs the pass must run no container and delete nothing` |

One first-draft mutation, "try the `-` positions from the right", survived. It is equivalent, not a hole: the index lookup tells the candidates apart, so it still finds the right split. M5a and M5b replace it.

## Notes for F
- **`Eviction` and `Reason`.** The test builds `Eviction { path, reason, bytes }` literals, so keep exactly these three pub fields. `Reason` needs `Clone + Copy + PartialEq + Debug`. The pure `evictions` must not delete anything; the test checks the files afterwards.
- **What the stand-in's `ps` does.** It counts its calls, runs a `ps-hook` (AC6 repairs `fixed-later` there), and, in test (ii), holds the *k*-th call for 2 s. Test (ii) first runs a pass to count *k*, so the listing just before npm must happen under the lock that npm runs under. The brief has it that way.
- **How the stand-in's npm container ends.** It ends when an `rm`, `kill` or `stop` names it, or when it reaches its own end (0.5 s by default, 20 s in `wait` mode). After `rm -f` it exits 137, which `docker()` reports as an error: treat that as "cut short" (info), not as a failed verify (warn). An `rm -f <name>` before `run` (A warn 3) is harmless, because the run clears its removal marker when it starts.
- **The deletion container** must not be `--detach`ed. The stand-in deletes the paths after the **last** `--`. A relative path needs `--workdir` (or `-w`) equal to the mount target; an absolute path must lie under the target.
- **A failing stand-in test** prints the rerun's stdout and stderr, and every `docker` call the stand-in saw.
- **Evidence appendix.** These tests rely on two facts of unchanged code:
  - a Start reaches the cache's lock through `add_package_cache` → `cache.starting()` (`docker.rs:440`);
  - `docker()`'s error carries stderr (`docker.rs:1529-1534`).

  T adds them to `evidence.md` at Phase 6 if F has not.

## Ready for F
**RED is valid.** Each new test fails before the feature, for the right reason:
- in the worktree, it fails only on the missing contract items (14 E0425/E0432/E0599 errors, all in `tests/package_cache.rs`), and the untouched suites stay green;
- behind that, against today's behaviour (stub v1), each fails on its own feature assertion.

A minimal implementation passes all 16 tests, and each of 16 plausible wrong implementations is caught by the test meant for it. F may implement against these tests.
