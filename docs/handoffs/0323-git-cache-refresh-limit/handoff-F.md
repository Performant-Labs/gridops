# Handoff-F: Phase 6 - Bounded Git cache refresh on the request path (#323)

**Date:** 2026-12-10
**Branch:** fix/323-git-cache-refresh-limit (on 0bbff89, T's RED commit)
**Issue:** #323

## What was done

Design items 1, 2, 4 and 6, and AC5's settings and docs, are implemented against T's RED suite. Items 3 and 5 are recorded below, with no code change for them (see "Known issues").

- `crates/gridops-host-agent/src/git_cache/store.rs`:
  - **Items 1 and 2.** `Store::ready` sets one deadline when it starts (`began + request_limit`). It bounds every wait on the mirror with `within(deadline, …)`: the first shared-lock read, the `refresh` mutex, the second shared-lock read, and the join of the refresh task.
  - **Past the limit**, it drops the wait and returns `NotReady::OverLimit(limit)`, or `NotReady::Busy(limit)` for a lock that upkeep holds. Dropping the `JoinHandle` detaches the refresh task: it carries on in the background under `REFRESH_TIMEOUT`.
  - **AC3.** `Locks` gains a `failed: AtomicU64`. `refresh()` counts a failure before the caller lets go of the `refresh` mutex. A fetch that sees the count change while it waited returns `RefreshFailed` at once, and starts no refresh of its own.
  - **Item 6.** The refresh-failure warning moved into the spawned task, so it is logged whether or not a fetch still waits. A limit hit is a warning naming the repository and the limit, with a running count. The counts live in a new `tallies` map.
  - **Item 4's store side.**
    - `By::{Job, Warm}` on `refresh`: only a job's refresh touches `USED_MARKER`.
    - A job clock (`jobs`: the last use and the wants within the window). Only `ready` and `used` write it.
    - `Store::warm`: try-lock the `refresh` mutex, take the shared lock with a bound, then `refresh(…, None, By::Warm)` of the tips the mirror lacks. It never re-creates a mirror that is gone.
    - `job_uses`, `warm_ended`, and the `with_request_limit` / `with_warm_window` builders.
- `crates/gridops-host-agent/src/git_cache/warm.rs` (new): the warm-up task beside `maintenance::run`.
  - **Schedule.** It ticks at a quarter of the interval, clamped to 10 ms–15 s. It starts one task per due mirror.
  - **A run.** Each warm-up lists `HEAD` and `refs/heads/` (`Proxy::list`). It warms `HEAD`'s tip, plus the branches whose tip a job asked for within the window.
  - **Timing.** Waits are interval × 2^(n−1) after the n-th failure in a row (via `super::backoff`, capped at 30 min), plus jitter in [0, wait/4]. A success resets the wait.
  - **Refusal.** A 401, 403 or 404 marks the mirror refused: it is logged once at info and never retried until restart.
- `crates/gridops-host-agent/src/git_cache/proxy.rs`: `Proxy::list` and the `Unlisted::{Refused, Failed}` enum.
  - It sends a credential-less `GET info/refs` and then a protocol v2 `ls-refs` POST naming its `ref-prefix`es.
  - It is bounded by `LIST_TIMEOUT` (60 s), and the body it reads is capped at 16 MiB.
  - It sends its own user agent (`git/gridops-git-cache-<version>`).
- `crates/gridops-host-agent/src/git_cache/protocol.rs`: two pure helpers, `ls_refs(prefixes)` (builds the request) and `listed(body)` (parses the answer).
- `crates/gridops-host-agent/src/git_cache/mod.rs`:
  - the `DEFAULT_REQUEST_REFRESH_LIMIT` (60 s), `DEFAULT_WARM_INTERVAL` (3 min) and `DEFAULT_WARM_WINDOW` (1 h) constants;
  - the public `Config::with_request_refresh_limit` / `with_warm_interval` / `with_warm_window` builders;
  - `pub fn seconds_setting(name, value, default)`;
  - `start()` passes the limit to the store and spawns `warm::run` unless the interval or the window is 0;
  - the module header is updated.
- `crates/gridops-host-agent/src/git_cache/maintenance.rs`: the header comment only. The "no periodic fetch" sentence was false after this change (A finding 13).
- `crates/gridops-host-agent/src/main.rs`: reads `GRIDOPS_AGENT_GIT_CACHE_REFRESH_LIMIT_SECS`, `…_WARM_INTERVAL_SECS` and `…_WARM_WINDOW_SECS` through `seconds_setting`, and documents them in the header.
- `docs/fleet-agent.md`:
  - three Settings rows, each with its default and what 0 means;
  - the "miss is fetched once" bullet is rewritten for the limit, and a "Busy mirrors are kept warm" bullet is new;
  - the pass-through reasons, the new log lines, the Security bullet (a credential lives on with a background refresh; a warm-up uses none) and the upkeep paragraph.

## Design decisions

- **The deadline starts when `ready` starts, not at its first wait (A finding 1, finding 11).**
  - It also bounds the first shared-lock read (`:390` before). Under tokio's write-preferring `RwLock` that read can wait behind maintenance's `gc` for up to 30 minutes.
  - So no fetch waits on its mirror past the limit for any lock. Finding 11 is in scope, at no extra cost.
  - The local `cat-file` and `open` calls between the waits are not under the deadline. They are local git commands, each bounded by `GIT_TIMEOUT`.
- **The request limit is clamped to `REFRESH_TIMEOUT` (60 min).** No refresh outlasts that, so a longer wait means nothing, and `began + limit` can never overflow.
- **What 0 means** (T left it to F):
  - a limit of 0 means a fetch the mirror can't answer at once goes to GitHub at once, and the refresh carries on in the background. `timeout_at` polls the inner future first, so a free lock is still taken.
  - an interval or window of 0 turns the warm-up off.
  - All three are documented.
- **AC3 is a failure counter, not a shared result.** The counter extends `Locks`, and the single flight stays the mutex. The alternative, broadcasting the in-flight refresh's result to its waiters, would have reshaped `ready` more.
  - A fetch that waited while any refresh failed goes to GitHub, even one whose wants differed.
  - Warm-up failures count too, so a job waiting on a warm-up that fails is answered at once.
- **The listing is a hand-built `ls-refs`, not `git ls-remote`.**
  - **A planned `git ls-remote` (A finding 9) sends no `ref-prefix` at all.** A probe on git 2.53 with `GIT_TRACE_PACKET` showed this for `HEAD`, `HEAD 'refs/heads/*'` and `--heads`: the server lists every ref. On GitHub that means every `refs/pull/*`, every interval, over a lossy link.
  - **`ls-refs` names only what the warm-up needs.** It sends `ref-prefix HEAD` and `ref-prefix refs/heads/`.
  - **Using the proxy's client also gives the refusal as a status code** (401/403/404), with no stderr to parse.
  - **The parsing is pure** and lives in `protocol.rs`, beside the rest of the protocol v2 code. It parses the cache's *own* answer; nothing of the jobs' `ls-refs` is parsed in `proxy` (A's parallel-path list).
- **The listing does `GET info/refs` first, as git does,** before the stateless POST. GitHub's v2 endpoint is only exercised through git's own sequence, and one extra small request every few minutes is cheap.
- **"Refs jobs fetched recently" is `HEAD` plus each branch whose listed tip is a commit a job asked for within the window.**
  - A matched branch stays tracked while it was matched within the window, so after it moves, its new tip is warmed too.
  - The wants are kept in the job clock and pruned to the window on every write and read. Nothing is recorded when the warm-up is off.
- **Clocks (A finding 8).**
  - A warm refresh writes `served`, tidy's clock, so tidy keeps what was warmed.
  - It does not `touch` `USED_MARKER`, the eviction clock.
  - It does not write the job clock (the window).
- **Jitter is at most a quarter of the wait.** Reading 5 allows up to the whole wait. A quarter keeps the production cadence near 3–3.75 min and the tests' bounds comfortable.
- **Logging (item 6).** All lines carry the `Git cache:` prefix and `{:.1}s` durations, and each count is "since the agent started", as A finding 3 proposed.
  - A limit hit is a warning.
  - A warm-up that fetched something is info. One that found the mirror current is debug, unless it ends a run of failures.
  - A warm-up failure is a warning, with its count in a row, its total and the next wait.
  - A refusal is info, once.
- **`forget(path, None)` also drops the job clock and the tallies** (A finding 3). A rebuild's swap calls it too, so a rebuilt mirror is warmed again from its next job fetch.

## Reuse / extend-vs-new

Extended, as A's Phase 7 baseline lists:

- `Store::ready` gets one deadline and new `NotReady` variants.
- `Store::refresh` gets the `By` parameter. Item 4 goes through it and through `Store::fetch`, and no second fetch builder exists.
- The `Store` maps gain `jobs` and `tallies`, and `Locks` gains `failed`, in place.
- The public `Config` builders sit beside `with_max_bytes`, the defaults beside `DEFAULT_MAX_BYTES`, and `main.rs::start_git_cache` reads the settings.
- `NotReady` reaches GitHub through `Declined` and `pass_through`.
- The warm-up reuses `super::backoff` and `rand` jitter.

One new module, `git_cache/warm.rs`, as A finding 7 allowed ("a sibling `git_cache/warm.rs` with no locks of its own"). It holds no lock beside `Locks`: its per-mirror state is a local map owned by its loop and fed by an mpsc channel. No new ref namespace, credential seam, config file, metrics subsystem or partial-answer path.

## Architecture notes for A

- **New module:** `git_cache/warm.rs`. It depends on `store` (`Store`, `Mirror`, `Warmed`) and `proxy` (`Proxy::list`, `Unlisted`).
- **New public API, all in `git_cache`:**
  - the `DEFAULT_REQUEST_REFRESH_LIMIT`, `DEFAULT_WARM_INTERVAL` and `DEFAULT_WARM_WINDOW` constants;
  - `Config::with_request_refresh_limit`, `with_warm_interval` and `with_warm_window`;
  - `seconds_setting`.
- **Visibility change:** `store::REFRESH_TIMEOUT` is now `pub(super)`. The variable is unchanged; only `Store` uses it.
- **Protocol layer:** two pure functions in `protocol.rs`. It still does no I/O.
- **Proxy layer:** `Proxy::list` is a new outbound request of the cache's own, like `authorize`, with no credential.
- **No dependency or crate changes.** `rand` and `reqwest` were already dependencies.

## Deviations from spec / wireframe

- **Listing.** It uses a protocol v2 `ls-refs` over the proxy's client instead of `git ls-remote` through `store::git` (A finding 9). The reason is above: `ls-remote` sends no `ref-prefix`.
- **The first shared-lock read is also under the deadline** (finding 11, left to O). This makes the bound stricter, never looser.
- **Design item 1's "serve the existing mirror's objects so the client fetches only the missing tip"** is not built, per A finding 5. A fetch is one stateless request with one answer, so no seam allows a partial answer. The docs say so.
- No wireframe (no UI).

## Tier 1 self-check (incl. tests now GREEN)

Everything was run through the run's build env and process guard.

```
cargo fmt --all --check                                   -> exit 0
cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl -> exit 0
cargo test -p gridops-host-agent --locked --test git_cache
  ... the 8 new feature tests that pass as committed:
  test a_failed_refresh_answers_every_fetch_waiting_on_it_at_once_not_after_the_limit ... ok
  test a_mirror_a_job_used_recently_is_refreshed_on_the_warm_up_timer ... ok
  test a_mirror_no_job_used_within_the_window_is_not_refreshed ... ok
  test warm_up_failures_back_off_and_a_success_resets_the_backoff ... ok
  test a_repository_github_refuses_to_the_warm_up_is_skipped_and_logged_once ... ok
  test the_refresh_limit_and_warm_up_settings_are_whole_seconds_with_defaults ... ok
  test the_refresh_limit_and_warm_up_settings_are_documented_with_their_defaults ... ok
  test a_refresh_asks_github_over_protocol_v2_for_the_wanted_commit_only ... ok
  test a_fetch_waits_no_longer_than_the_limit_for_a_held_refresh_which_then_completes_in_the_background ... FAILED
  test two_fetches_waiting_on_one_held_refresh_are_each_answered_within_the_limit ... FAILED
  test a_fetch_waits_no_longer_than_the_limit_on_a_held_warm_up ... FAILED
  test result: FAILED. 32 passed; 3 failed   (all 24 earlier tests pass)
cargo test --workspace --locked --no-fail-fast            -> every other binary ok; the only failures are the 3 above
```

**The 3 failures are a test bug (see "Tests that look wrong"), not the behaviour.** Each fails at its last step, `same_result`, after its timing assertions passed:

```
Error: `git for-each-ref --format=%(objectname) %(refname)` gives, through the cache:
e6b85c3f… refs/heads/main
e6b85c3f… refs/remotes/origin/main
and straight from GitHub:
e6b85c3f… refs/remotes/origin/main
```

**The check on a copy.** I built a scratch copy of the tree under `/tmp` (since removed). It holds this change and T's test file with only one edit: `same_result` moved before `checked_out` in those 3 tests, the order every earlier test uses. On that copy the whole suite passed **5 runs out of 5**: `test result: ok. 35 passed; 0 failed`, each in about 10–11 s. The timing-sensitive warm-up and limit tests are therefore stable at the tests' 400 ms and 3 s scales.

## Evidence appendix

`docs/handoffs/0323-git-cache-refresh-limit/evidence.md`

## Tests that look wrong (for T)

These tests call `checked_out` before `same_result`:

- `a_fetch_waits_no_longer_than_the_limit_for_a_held_refresh_which_then_completes_in_the_background`
- `two_fetches_waiting_on_one_held_refresh_are_each_answered_within_the_limit`, in the `job` closure
- `a_fetch_waits_no_longer_than_the_limit_on_a_held_warm_up`

**Why they fail.** `checked_out` runs `git checkout -B main`, which creates `refs/heads/main` in the job's repository. The direct fetch (`direct_depth_1`) is never checked out. So `same_result`'s `for-each-ref` comparison fails for any implementation.

**The fix.** Every earlier test calls `same_result` first and `checked_out` after (e.g. lines 2247 and 2266). Swapping the order in these three makes them pass (above). I did not edit the test file.

**The rest is verified.** On the base tree these 3 tests failed on their own assertions, as T's RED table shows: the first two on the limit, the held warm-up one on its premise (no warm-up). So the RED for the behaviour stands. With the order swapped, every timing assertion in them passes.

## Known issues

- **AC6: item 3's measurement is not done.** No refresh-argument changes were made.
  - The 245 s one-commit fetch can only be measured against the lossy host's mirrors and link, or with `tc netem` loss, which needs root. I had neither.
  - What holds already is pinned by T's guard test: the refresh speaks protocol v2, fetches exact wants with `--no-tags`, and sends no `ls-refs`.
  - My own probe shows a by-SHA fetch sends no `ls-refs` and a by-name one sends `ref-prefix`.
  - The candidates (`fetch.negotiationAlgorithm=skipping`, `--negotiation-tip`) trade fewer negotiation rounds for possibly larger packs. They should not ship without numbers.
  - **Recommendation:** a follow-up measured on the lossy host, with T adding an argument test per change, as handoff-T-red planned.
- **AC7: item 5's sweep is listed here, with no code change.** A finding 12 allowed O to split the code out. Each blocking network step of the host agent, its limit and its fallback:

  | Step | Limit | Fallback / why none |
  |---|---|---|
  | Git cache refresh `git fetch` (request path) | `REFRESH_TIMEOUT` 60 min for the fetch; a job waits at most `REFRESH_LIMIT_SECS` (new) | pass-through to GitHub; the fetch carries on in the background |
  | Git cache rebuild `git fetch` | `REFRESH_TIMEOUT` 60 min | runs in the background; the request goes to GitHub at once |
  | Git cache warm-up listing (new) | `LIST_TIMEOUT` 60 s; 30 s connect | failure backoff; refusal: skipped until restart |
  | Git cache warm-up `git fetch` (new) | `REFRESH_TIMEOUT` 60 min | failure backoff; jobs wait at most the limit |
  | Git cache `Proxy::authorize` (`GET info/refs`) | `CHECK_TIMEOUT` 60 s | `Unknown`: pass-through. It runs before `ready`, so a stalled GitHub can add up to 60 s before the refresh limit starts. Not changed here; a candidate for the follow-up |
  | Git cache `pass_through` | 30 s connect, no total | streams the job's own answer: the job's git owns the transfer and its low-speed limits, and a total limit would cut large clones |
  | GridOps API (`client.rs`) | 10 s connect, 30 s total; long poll 40 s | supervisor backoff. The long poll is #318's |
  | `docker pull` (prepare) and Harbor pulls (`docker.rs::docker`) | 10 min | #318's (prepare's unconditional pull); not duplicated here |
  | Native runner download (`native.rs`) | 30 s metadata, 10 min archive | the job's start fails and is reported |
  | Runner cache `git` fetch (`runner_cache`) | `FETCH_TIMEOUT` 30 min | cache miss: the runner downloads itself |
  | Privileged helper calls (`helper.rs`) | 330 s per call | the call fails |
  | Package cache, Playwright cache | no agent-side network: mounts only; the job's own tools download | none needed |
- **Not covered by a test.**
  - **A hung warm-up listing.** It is bounded by `LIST_TIMEOUT`. A test would need a stand-in that holds the `info/refs` answer for longer than a test should run, unless T adds a seam for it.
  - **The protocol helpers `ls_refs` and `listed`.** They are exercised end to end by the 5 warm-up tests, but they have no unit test.
  - **The tidy-clock half of A finding 8,** as handoff-T-red says.
- **The warm-up warms only repositories GitHub serves without a credential** (A finding 10). The incident's private repository is covered by items 1 and 2: its jobs are bounded by the limit.
- **AC8's git 2.43 run (`~/tmp/git243-test.sh`)** is T's, at Phase 6. The new listing does not use the local git, and the refresh arguments are unchanged.

## Files changed

- `crates/gridops-host-agent/src/git_cache/store.rs`
- `crates/gridops-host-agent/src/git_cache/warm.rs` (new)
- `crates/gridops-host-agent/src/git_cache/proxy.rs`
- `crates/gridops-host-agent/src/git_cache/protocol.rs`
- `crates/gridops-host-agent/src/git_cache/mod.rs`
- `crates/gridops-host-agent/src/git_cache/maintenance.rs` (module comment only)
- `crates/gridops-host-agent/src/main.rs`
- `docs/fleet-agent.md`
