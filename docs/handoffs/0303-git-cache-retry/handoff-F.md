# Handoff-F: Phase 6 - Git cache: retry a failed bind, refuse 0.0.0.0, bound the maintenance lock, test gzip requests

**Date:** 2026-12-10
**Branch:** fix/303-git-cache-retry
**Issue:** #303

## What was done
- `crates/gridops-host-agent/src/git_cache/mod.rs`:
  - `start` refuses an unspecified IP (`0.0.0.0`, `::`, and `::ffff:0.0.0.0`) before it creates the root or the CA. The error names `GRIDOPS_AGENT_GIT_CACHE_LISTEN`.
  - The first bind stays inline. When it fails, `start` logs a WARN and still returns `Ok(Handle)`, not up, then spawns `keep_binding`. That task retries on `backoff` for as long as the agent runs, then serves.
  - New items:
    - `backoff(attempt, first, cap)`: private and pure.
    - `Config::with_backoff(first, cap)`: for tests.
    - Consts `BIND_FIRST_WAIT` (1 s), `BIND_MAX_WAIT` (60 s), `BIND_WARNINGS` (5) and `BIND_WARNING_EVERY` (60 s).
    - `Warnings`: the five-then-once-a-minute warning limit.
    - `Serving::begin`: the one place a bound listener is served. It sets the bound address, sets `up`, spawns `accept` under `Up` and logs the INFO line.
  - `Handle` gains a shared `bound: OnceLock<SocketAddr>`. `listen_addr()` and `runner_args()` report the bound address once there is one, and the configured address before that.
  - The startup line is now `Git cache: listening on <addr> for GitHub runners, its mirrors in <root>`. On recovery it adds `after <n> failed attempt(s)`.
- `crates/gridops-host-agent/src/git_cache/maintenance.rs`:
  - New `LOCK_TIMEOUT` (30 s).
  - New `pass(store, max_bytes, lock_timeout)` (one pass), which `run` calls each tick.
  - New `exclusive` helper: a bounded `write_owned()` that logs a timeout at debug. `tidy` and `evict` both use it. On timeout, `tidy` returns `Ok(())` and `evict` goes on to the next least recently used mirror.
- `crates/gridops-host-agent/src/main.rs`: the doc comment on `start_git_cache` only. No code change.
- `docs/fleet-agent.md`: the "If the cache can't start" paragraph is amended in place. It now covers the retry and its log lines, and the refused unspecified address.

## Design decisions
- **Inline first bind, background retry (A warn 1).** Keeping the first attempt inline leaves the success path exactly as it was. The shared test fixture's `runner_args()` right after `start` still carries the bound port. A retry wrapped around `start` in `main.rs` was rejected (A warn 2): it would re-run root and CA setup on every attempt and add churn in `main.rs`, which #299 is also changing.
- **Bound address in shared state.** A port-0 config could reach the retry path, and `Handle` is cloned before the retry succeeds. So the bound address goes in an `Arc<OnceLock<SocketAddr>>`, set in `Serving::begin` before `up` is set. A runner only gets `runner_args()` when `is_up()` is true, so it never sees `:0`. The alternative was to refuse to retry a port-0 bind, but that would make port 0 behave differently from a fixed port for no gain.
- **Warning limit.** Each of the first five failed binds is logged, the inline one included, as T's notes ask. After that, a warning is logged only when 60 s have passed since the last one logged. The text is `Git cache: cannot listen on <addr> (<host-i error>); retrying in <n> s`. `<n>` is `as_secs_f64()`, so production shows `1 s` … `60 s` and the tests' millisecond waits stay readable.
- **The refusal is in the module, and its message names the setting (A warn 5).** `main.rs`'s existing `Err` arm logs it as is, so `main.rs` needs no code change. The module docs already name `GRIDOPS_AGENT_GIT_CACHE_LISTEN`. `to_canonical()` catches an IPv4-mapped unspecified address as well.
- **`backoff`.** `1_u32.checked_shl(attempt)`, then `Duration::checked_mul`, then `.min(cap)`, with `cap` on overflow. It is total for any `u32` and has no panics, which the workspace denies.
- **The maintenance skip** returns `Ok(())` from `tidy`, not an `Err`. An `Err` would make `run` log a WARN; the brief asks for debug (A warn 8). A refreshed mirror that was skipped keeps its `refreshed` flag, so the next pass still collects its garbage.

## Reuse / extend-vs-new
- Extended, per A's Reuse baseline:
  - `git_cache::start`, `Handle` and `Up`/`accept` (unchanged; now started from `Serving::begin`);
  - `Config`'s `with_*` builders (`with_backoff`);
  - `tidy`, `evict` and `run` in `maintenance.rs`.
- The one new object A allowed: the private, deterministic `backoff` in `git_cache` (A warn 3, "not a parallel path"). `supervisor.rs` is untouched.
- `Serving`, `Warnings` and `exclusive` are private helpers inside the owning modules. They are not parallel paths: `Serving::begin` replaces the old inline success block, and `exclusive` replaces the two identical unbounded `write().await` lines.

## Architecture notes for A
- Layers touched: only `git_cache` (`mod.rs`, `maintenance.rs`). There are no new dependencies.
- Public API: one new `#[must_use] Config::with_backoff`, for tests.
- Contract change in `start`:
  - it now returns `Ok` with a not-up handle when the first bind fails, where it used to return `Err`;
  - it returns `Err` for an unspecified address.
- `Handle::listen_addr()` is documented as the bound address, or the configured address until the listener is bound.
- No change to `docker.rs`, `supervisor.rs`, the heartbeat, the host status, the fleet protocol, the server or `gridops-core`.

## Deviations from spec / wireframe
- The log prefix is `Git cache:`, not the brief's lowercase `git cache:` (A warn 6, the module's existing casing). Content otherwise as the brief quotes.
- The docs paragraph is two sentences, amended in place (A warn 7), not two sentences appended.

## Tier 1 self-check (incl. tests now GREEN)
All runs used the run's build env and process guard (`CARGO_TARGET_DIR=/home/deploy/.cache/cargo-target-wt-0303-ada841dd19e1`).
```
cargo fmt --all --check                                         -> FMT-OK
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl   (CI's command)
                                                                -> CLIPPY-EXIT=0
  (without the -A, clippy 1.98's unused_async_trait_impl flags 2 existing trait impls the
   change does not touch; CI allows that lint, .github/workflows/ci.yml:192)

cargo test -p gridops-host-agent --locked --no-fail-fast
  lib 32 passed; dispatch 8; docker_gitlab 11; docker_runtime 4; git_cache 9; version 1; 0 failed

T's five tests:
test git_cache::tests::a_failed_bind_is_retried_after_1_2_4_8_16_32_then_60_seconds_for_ever ... ok
test git_cache::maintenance::tests::a_pass_skips_a_mirror_a_reader_holds_and_evicts_the_next_least_recently_used ... ok
test a_cache_that_cannot_listen_at_start_keeps_trying_and_runners_get_it_once_it_listens ... ok   (5/5 repeat runs, ~2.65 s each)
test an_unspecified_listen_address_is_refused_before_anything_is_created ... ok
test a_gzipped_fetch_is_served_from_the_mirror_and_a_corrupt_one_goes_to_github_as_sent ... ok

cargo test --workspace --locked --no-fail-fast
  every suite ok except, across two full runs, one flake each in crates with no diff:
  gridops-core  classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly
                ("held the write lock 52 ms ... (over 50 ms)")
  gridops-api   concurrent_misses_on_every_window_share_one_live_reading (left: 2, right: 1)
  Both rerun alone 3/3 ok; `git diff --stat -- crates/gridops-core crates/gridops-api` is empty.
```

## Evidence appendix
`docs/handoffs/0303-git-cache-retry/evidence.md` has four facts:
- the `is_up()` filter in `docker.rs`;
- `main.rs`'s `Err` arm, which logs `start`'s error;
- `Store::locks`, which shares one `access` lock per mirror;
- serving, which holds that lock shared.

## Tests that look wrong (for T)
None.

## Known issues
- The once-a-minute warning cadence beyond the first minute has no test (T's handoff notes the same).
- The two load-sensitive flakes in `gridops-core` and `gridops-api` above are outside this change.

## Files changed
- `crates/gridops-host-agent/src/git_cache/mod.rs`
- `crates/gridops-host-agent/src/git_cache/maintenance.rs`
- `crates/gridops-host-agent/src/main.rs`
- `docs/fleet-agent.md`
