## Phase 4 Tester (T, RED) - 2026-12-09
- **Decided:**
  - **RED is valid.** In the worktree it is a compile RED on three contract items: `git_cache::backoff(attempt, first, cap)`, `Config::with_backoff(first, cap)` and `maintenance::pass(store, max_bytes, lock_timeout)`. AC3's test compiles today and fails on its assertion (`the cache started on 0.0.0.0:7878`). Behind the compile RED, each new test fails on its own assertion against stub v1 (today's behaviour under the new names).
  - **5 new tests:**
    - AC2: unit, in `git_cache/mod.rs`.
    - AC4: unit, in `git_cache/maintenance.rs`. It uses two real bare mirrors and a held shared lock: the held one is skipped within the bound and the next least recently used is evicted.
    - AC1: integration, in `tests/docker_runtime.rs`. It holds the address with a real listener, injects a 10 ms/40 ms backoff, and checks `is_up`, the runner's `GIT_CONFIG_*` before and after, a 403 from the recovered listener, and the WARN/INFO log lines with the five-then-once-a-minute limit.
    - AC3: in `tests/git_cache.rs`: `Err`, and no root created.
    - AC5: end to end, in `tests/git_cache.rs`: gzip served from the mirror, corrupt gzip passed to GitHub byte for byte.
  - **AC1 lives in `docker_runtime.rs`, not `git_cache.rs`.** It reuses the stand-in `docker`, `github_start()` and `created()`; copying them would duplicate them. The existing #297 test's rerun block moved into a shared helper, with no behaviour change.
  - **AC5's test is a guard, green before the fix.** The brief's gap 4 is missing coverage, not a defect. Two mutations show it bites.
- **Assumed:**
  - `start` returns `Ok(Handle)` with `is_up() == false` when the first bind fails (A warn 1), and `Err` for an unspecified address before `private_dir` (A warn 5).
  - The first, inline failed bind counts as one of the "first five" WARN lines. 5 or 6 lines are accepted inside the first minute.
  - The log level shows as `WARN`/`INFO` in tracing-subscriber's fmt output.
- **Hedged:**
  - The once-a-minute cadence after the first minute is not exercised: it would need a minute of real time, or a paused clock that the real bind does not follow.
  - AC1's timing (1.5 s of failures, 10 s to recover) passed 5 of 5 runs against the reference. It has not been run on a loaded CI runner.
- **Evidence:**
  - `handoff-T-red.md`: the compile errors, the stub v1 failure lines, the reference implementation GREEN on 5 consecutive runs, CI's clippy clean on the test files, and 11 mutations, each caught with its own message.
  - The run's shared Cargo target directory let the scratch copy's artifacts be run as the worktree's. They were cleaned (`cargo clean -p gridops-host-agent -p gridops-core`) and the RED was recaptured from the worktree's sources.

## Phase 6 Feature Implementor (F) - 2026-12-10
- **Decided:**
  - The first bind stays inline in `git_cache::start` (A warn 1). On failure, `start` returns `Ok(Handle)` with `is_up() == false` and spawns `keep_binding`, which waits on `backoff` between attempts for as long as the agent runs. `Up` wraps only the accept loop, as before.
  - `Handle` keeps the configured address plus a shared `OnceLock` of the bound one. `listen_addr()` and `runner_args()` report the bound address once there is one, so port 0 never reaches a runner, even on the retry path (A warn 1's invariant).
  - `backoff(attempt, first, cap)` is private and pure (A warn 3). `Config::with_backoff` is the test seam (A warn 4); the defaults are the consts `BIND_FIRST_WAIT` = 1 s and `BIND_MAX_WAIT` = 60 s.
  - The warning limit is `Warnings`: each of the first five failed binds (the inline one included), then at most one a minute measured from the last one logged. The recovery INFO line names how many attempts failed.
  - The unspecified-address refusal happens in `start` before `private_dir` (A warn 5). It uses `ip().to_canonical().is_unspecified()`, so `[::ffff:0.0.0.0]` is refused too. The error text names `GRIDOPS_AGENT_GIT_CACHE_LISTEN`, and `main.rs`'s existing `Err` arm logs it. `main.rs` changes only in a doc comment (it keeps clear of #299).
  - Maintenance: `LOCK_TIMEOUT` = 30 s, the one-pass `pass(store, max_bytes, lock_timeout)` that `run` calls each tick, and one helper, `exclusive`, that `tidy` and `evict` share. On timeout it logs at debug and returns `None`: `tidy` returns `Ok(())` and `evict` `continue`s without subtracting the size (A warn 8).
  - The log prefix is `Git cache:` (A warn 6). The existing startup line is reworded rather than duplicated. The docs paragraph is amended in place (A warn 7).
- **Assumed:**
  - "Log at most once a minute" after the first five is measured from the last warning logged, not on a fixed minute grid.
  - "retrying in <n> s" shows fractional seconds for the sub-second waits tests inject (`0.01 s`). In production it is a whole number (`1 s` … `60 s`).
- **Hedged:**
  - The once-a-minute cadence beyond the first minute is not exercised by a test (T noted the same). It is a two-line `Instant` comparison.
  - In two full workspace runs, `gridops-core`'s `classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly` (52 ms against a 50 ms limit) and `gridops-api`'s `concurrent_misses_on_every_window_share_one_live_reading` each failed once under load. Neither crate has a diff, and both pass 3 out of 3 when run alone.
- **Evidence:** `handoff-F.md` (Tier 1 output), `evidence.md` (the `is_up()` filter in `docker.rs`, `main.rs`'s `Err` arm, and the shared `access` lock in `store.rs`).

## T (Phase 7, GREEN + Tier 2)
- **Decided:** PASS. The host-agent suite and the workspace suite are green, fmt and CI's clippy are clean, and every AC has a passing test.
- **Decided:** No test needed repair (F flagged none).
- **Assumed:** F's two reported flakes in `gridops-core` and `gridops-api` are load-sensitive and unrelated; they did not recur in two full workspace runs.
- **Hedged:** The mutation spot-check was done in the worktree (the run's hook forbids a separate build dir) and restored with `git checkout`; `git status` was clean afterwards.
- **Evidence:** F's four evidence.md excerpts were compared with docker.rs:220-222, main.rs:364-370 and store.rs:117-130, 143-145: verbatim.
