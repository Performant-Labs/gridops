# Handoff-T-red: Phase 4 - Bounded Git cache refresh on the request path (#323)

**Date:** 2026-12-10
**Branch:** fix/323-git-cache-refresh-limit (HEAD af093b1, the A commit on 1e860a3)
**Brief / wireframe reviewed:**
- `docs/handoffs/0323-git-cache-refresh-limit/brief.md` (the spec: issue #323's body, verbatim)
- `docs/handoffs/0323-git-cache-refresh-limit/handoff-A.md` (findings 1, 2, 4, 8, 9, 10 and 14 shape these tests)
- No wireframe (no UI).

## A precondition

Confirmed: A returned PASS on the plan (Phase 3), with 0 block and 14 warn findings. O recorded no decision on A's open points, so the readings below settle the ones the tests need (A's "Notes for O").

## Readings F must implement against

These are the contract. Each is pinned by a test below.

1. **The public API** (A finding 4):
   - `git_cache::Config::with_request_refresh_limit(Duration)`, `with_warm_interval(Duration)` and `with_warm_window(Duration)`. These are production builders, not "For tests".
   - `git_cache::DEFAULT_REQUEST_REFRESH_LIMIT` (60 s), `DEFAULT_WARM_INTERVAL` (3 min) and `DEFAULT_WARM_WINDOW` (1 h), beside `DEFAULT_MAX_BYTES`.
   - `git_cache::seconds_setting(name: &str, value: Option<&str>, default: Duration) -> Duration`:
     - unset or blank gives `default`;
     - a whole number of seconds, trimmed, gives that number (`"0"` gives zero);
     - anything else (`"1.5"`, `"-1"`, `"90s"`, `"ninety"`) gives `default`, logged naming `name`, as `max_gb` does. It never stops the agent.
   - `main.rs` reads the settings through it. That part is untested, because `main.rs` is a binary with no tests.
2. **The settings** are `GRIDOPS_AGENT_GIT_CACHE_REFRESH_LIMIT_SECS` (60), `GRIDOPS_AGENT_GIT_CACHE_WARM_INTERVAL_SECS` (180) and `GRIDOPS_AGENT_GIT_CACHE_WARM_WINDOW_SECS` (3600). These are A's names with A's unit suffix. Each gets a row in `docs/fleet-agent.md`'s settings table that starts `` | `NAME` | `` and contains `default N` (or ``default `N` ``). What 0 means for each is F's to decide and document; no test pins it.
3. **Item 6, the limit hit.** When a request's wait hits the limit, a line at info or warning level names the repository (`acme/widgets`) and contains the word `limit`, in any case. F may put `limit` in the new `NotReady` text: today's pass-through info line already names `/acme/widgets/…` (A finding 2).
4. **AC3 settles what A finding 1 left to F.** A request waiting on a refresh that fails is answered at once, and it does **not** start a refresh of its own and wait on that.
5. **Warm-up cadence (AC4).**
   - After the n-th failure in a row, the next warm-up of that mirror waits at least the interval doubled n−1 times, e.g. `super::backoff(n-1, warm_interval, cap)`, or longer.
   - Jitter only adds to a wait, and adds at most the wait itself, so each wait is in [w, 2w].
   - A success resets the wait to `warm_interval`.
   - The tests use a 400 ms interval, so the warm-up's own timing must hold at that scale.
6. **The warm-up has no credential** (A finding 10).
   - It warms a repository that GitHub serves without one: the tests make `acme/widgets` public in the stand-in.
   - A repository GitHub refuses (401 to the credential-less listing) is skipped until the agent restarts, with no retry and no backoff. It is logged **once**, at info or warning level, in a line that names it and contains `warm`. No other info or warning line about warming it may appear.
   - Warming fetches `HEAD`, the default branch, at least: the tests push to `main`.
   - A warm-up does not count as a job's use of the mirror (A finding 8).
7. **How the stand-in tells a job's request from the cache's own:** by User-Agent. A job's `git` sets `http.userAgent` to `git/2.53.0 (a GridOps job)` (`JOB_AGENT`), and the cache passes it on with what it forwards, as today. The cache's own requests must not carry the job's User-Agent: the refresh's `git fetch`, the warm-up, and anything new. `Proxy::authorize` copying it into the check it makes for a job is correct as it is.

## Tests authored

All are in `crates/gridops-host-agent/tests/git_cache.rs`.

- **Why most are end to end.** AC1–4 concern the cache's answer to a real `git` client over its proxy, with GitHub's side held or cut, or something the cache does on a timer. No cheaper tier can see that: the store and the proxy are private, and the behaviour lives in how they interleave with a real fetch.
- **The two exceptions.** AC5's parse and docs checks are plain `#[test]`s against the public API and the doc file. They are the cheapest tier.

| Test | Pins | Tier |
|---|---|---|
| `a_fetch_waits_no_longer_than_the_limit_for_a_held_refresh_which_then_completes_in_the_background` | **AC1** and item 6. Limit 3 s. GitHub holds the cache's refresh of the commit. The job's depth-1 fetch must succeed within 3 s + 2.5 s, check out correctly and match a direct fetch (`same_result`). An info or warning line must name `acme/widgets` and `limit`. Then the hold is released. The mirror must get the commit with no further request, so the refresh was not cancelled. The next job's fetch must not reach GitHub. Exactly 1 refresh must run. | e2e |
| `two_fetches_waiting_on_one_held_refresh_are_each_answered_within_the_limit` | **AC2** (item 2). The refresh is held. Job 1 starts; job 2 starts once job 1's refresh is held at GitHub. Each must be answered within limit + margin of its own start and match direct. Exactly 1 cache fetch of the commit may reach GitHub. After release, the mirror gets the commit, and `refreshes == 1`. The 2.5 s margin is under the 3 s limit, so a request that waits the limit twice (6 s) fails the 5.5 s bound. | e2e |
| `a_failed_refresh_answers_every_fetch_waiting_on_it_at_once_not_after_the_limit` | **AC3**. Limit 30 s. The stall plan is [hold then reset, hold]. Job 1's refresh is held. Job 2 is waiting on it once its `git` has listed refs, plus 1 s. Then GitHub cuts the refresh's answer mid-stream (a reset). Both jobs must be answered within 5 s of the failure, and both check out. Any later refresh would be held, so a waiter that starts its own refresh is not answered. | e2e |
| `a_mirror_a_job_used_recently_is_refreshed_on_the_warm_up_timer` | **AC4 bullet 1**. Warm interval 400 ms; `acme/widgets` is public. A job uses the mirror, then a commit is pushed to `main`. The mirror must get it within 20 s with no job asking, and a job's fetch of it must then not reach GitHub. | e2e |
| `a_mirror_no_job_used_within_the_window_is_not_refreshed` | **AC4 bullet 2**. Interval 400 ms, window 3 s. Premise: a warm-up reaches GitHub within the window. From window + 2 intervals + 1 s after the job's use, and for 10 intervals after, the cache sends GitHub nothing for the mirror, and a commit pushed then never reaches it. | e2e |
| `warm_up_failures_back_off_and_a_success_resets_the_backoff` | **AC4 bullet 3**. Interval 400 ms. While GitHub cuts every answer to the cache's own requests, 4 failed warm-ups are grouped into runs (requests within 150 ms are one run). The gap after the third failure must be at least 3 intervals; with no backoff it is at most 2. Then `main` gets a commit and the outage ends. A warm-up must succeed (the mirror gets the commit within 40 s). The outage then resumes, and the next warm-up must come within 6 intervals of the success; a backoff that was not reset waits at least 8. | e2e |
| `a_fetch_waits_no_longer_than_the_limit_on_a_held_warm_up` | **AC4 bullet 4**. Limit 3 s, interval 400 ms. The stall on `main`'s new head is set before the push. Premise: a warm-up's fetch of it is held at GitHub. A job's fetch of that commit must be answered within limit + margin and match direct. | e2e |
| `a_repository_github_refuses_to_the_warm_up_is_skipped_and_logged_once` | **Design item 4** ("skipped … and logged once", A finding 10). `acme/widgets` is private. Premise: a warm-up reaches GitHub. Over the next 10 intervals, no request of the cache's own for it may come later than 1 s after the first. Exactly one info or warning line names `acme/widgets` and contains `warm`. | e2e |
| `the_refresh_limit_and_warm_up_settings_are_whole_seconds_with_defaults` | **AC5** (read with defaults). Checks the three default constants and `seconds_setting` on 10 values (reading 1). | unit (public API) |
| `the_refresh_limit_and_warm_up_settings_are_documented_with_their_defaults` | **AC5** (documented). The settings table rows and defaults (reading 2), checked with `include_str!` as `gridops-core`'s doc contract tests do. | unit |
| `a_refresh_asks_github_over_protocol_v2_for_the_wanted_commit_only` | **AC6, the part known before measurement** (item 3: "protocol v2", "only the requested wants … no `+refs/*` or tag sweep"). Every cache upload-pack call to GitHub for a refresh is a v2 `command=fetch` with no `ls-refs`, no `include-tag` and exactly one `want`, the job's commit. The refresh's `git` arguments contain `--no-tags` and no `refs/heads`, `refs/tags` or `*`. **A guard: green on base** (see below). | e2e |

**Harness changes (test code only):**
- **The stand-in GitHub tells job requests from the cache's own** by User-Agent (`JOB_AGENT`, set in `Fixture::client`). It also records each request's time, whether it was a job's, and whether it cut the answer.
- **`GitHub::stall(sha, plan)` with `Treatment::{Hold, HoldThenReset}`.** It holds the cache's own fetches of a commit until `GitHub::release()`. A release lets go only of what is held at that moment. `until_stalled` and `stalled` count arrivals.
- **A "reset" is an answer cut mid-body (`Cut`).** The answer gets 200 headers and a first chunk, then the connection ends. It is not a connection dropped before the answer starts. The first RED run showed why: curl silently resends a request once when a reused connection closes before any reply (the stand-in saw a second, identical refresh POST), so that is not a failure at all. A mid-body cut fails `git fetch` at once, as the lossy host's `curl 56 Recv failure` did.
- **`GitHub::outage(bool)`** cuts every answer to the cache's own requests. Jobs' requests are not affected.
- **`GitHub::publish(repo)`** lets a request with no credential read the repository, as a public one. A bad token still gets 401.
- **New helpers:** `fixture_with(run, configure)`, `Fixture::fetched_within`, `direct_depth_1`, `mirror_has`, `until_mirror_has`, `GitHub::cache_requests`, `job_requests`, `Captured::logged` (info or warning lines), and `runs` (grouping a warm-up run's requests).
- **Existing tests:** all 24 are unchanged in their assertions. `concurrent_fetches_of_one_missing_commit_share_one_refresh` stays on the default 60 s limit and the 2 s `slow` sleep (A finding 14).

## RED confirmation

**On the tree as committed** (af093b1 plus this test file), the suite does not compile. Every error is the #323 API that reading 1 names, and nothing else:

```
cargo test -p gridops-host-agent --locked --test git_cache --no-run
error[E0425]: cannot find function `seconds_setting` in module `git_cache`            (1)
error[E0425]: cannot find value `DEFAULT_REQUEST_REFRESH_LIMIT` in module `git_cache` (2)
error[E0425]: cannot find value `DEFAULT_WARM_INTERVAL` in module `git_cache`         (2)
error[E0425]: cannot find value `DEFAULT_WARM_WINDOW` in module `git_cache`           (2)
error[E0599]: no method named `with_request_refresh_limit` found for struct `…git_cache::Config` (4)
error[E0599]: no method named `with_warm_interval` found for struct `…git_cache::Config`         (4)
error: could not compile `gridops-host-agent` (test "git_cache") due to 15 previous errors
```

(`with_warm_window` is reported once `with_warm_interval` exists, since it is chained after it.) This is the API the ACs require: settable limits, a warm interval and a window, with defaults. It is not a typo or a setup error.

**Behavioural RED.** A compile error alone proves only that the API is missing. To show that each test fails on the behaviour, I ran the suite on a scratch copy of af093b1 (`git archive`, under `/tmp`, since removed) that differs only in having the API as no-op stubs. The builders return `self` unchanged, the constants have their right values, and `seconds_setting` always returns the default. Through the build env and process guard:

`cargo clippy -p gridops-host-agent --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl`: clean.
`cargo fmt --check -p gridops-host-agent` (real tree): clean.
`cargo test -p gridops-host-agent --locked --test git_cache` gave `test result: FAILED. 25 passed; 10 failed` in 32 s (the final run, after the limit and margin were set to 3 s and 2.5 s). The 24 existing tests and the AC6 guard pass. The 10 feature tests fail on their own assertion:

| Test | Failing output | Why it is the right reason |
|---|---|---|
| AC1 `a_fetch_waits_no_longer_than_the_limit_for_a_held_refresh_…` | `Error: with GitHub's side of the refresh held, the job waited past the 3s limit` / `Caused by: a job's depth-1 fetch of 424ef9f… through the cache got no answer within 5.5s` | Base waits on the refresh with no limit. The recorded git calls end at the held `fetch --quiet --depth=1 … +<sha>:refs/gridops/want/<sha>`. |
| AC2 `two_fetches_waiting_on_one_held_refresh_…` | `Error: the first of two jobs waiting on one held refresh` / `Caused by: a job's depth-1 fetch of 6b31cca… through the cache got no answer within 5.5s` | Same cause: no limit. |
| AC3 `a_failed_refresh_answers_every_fetch_waiting_on_it_at_once_…` | `Error: the second job got no answer within 5s of its refresh failing (the limit is 30s)` | Job 1 was answered at once. Base already passes the starter through on failure. The recorded calls show **2** refresh `git fetch`es: the waiter took the mutex after the failure and started its own refresh, which GitHub held. That is the behaviour AC3 forbids. |
| AC4.1 `a_mirror_a_job_used_recently_is_refreshed_on_the_warm_up_timer` | `Error: no warm-up fetched main's new head into the mirror a job used within 20s` | There is no warm-up. |
| AC4.2 `a_mirror_no_job_used_within_the_window_is_not_refreshed` | `Error: no warm-up of the mirror reached GitHub within the 3s window after a job used it` | The premise fails because there is no warm-up. The test cannot pass vacuously. |
| AC4.3 `warm_up_failures_back_off_and_a_success_resets_the_backoff` | `Error: 0 failed warm-up(s) of the mirror in 30s while GitHub cut short its answers to the cache; expected 4` | There is no warm-up. |
| AC4.4 `a_fetch_waits_no_longer_than_the_limit_on_a_held_warm_up` | `Error: no warm-up asked GitHub for main's new head within 20s` | The premise fails because there is no warm-up. |
| Item 4 `a_repository_github_refuses_to_the_warm_up_…` | `Error: no warm-up of the mirror a job used reached GitHub within 20s` | There is no warm-up. |
| AC5 `…_are_whole_seconds_with_defaults` | `Error: the setting Some("90") gives 7s, not 90s` | The stub ignores the value. |
| AC5 `…_are_documented_with_their_defaults` | `Error: docs/fleet-agent.md's settings table has no row for GRIDOPS_AGENT_GIT_CACHE_REFRESH_LIMIT_SECS with "default 60": None` | The settings are not documented. |

**`a_refresh_asks_github_over_protocol_v2_for_the_wanted_commit_only` passes on base, on purpose.** It is a regression guard for the part of item 3 that is already true: the refresh speaks v2 (git 2.53 defaults to it, and `command()` blanks the user and system config), and the refspecs are exact. It keeps item 3's changes from widening the fetch. This is recorded rather than hidden, as #315's AC3 was.

**The harness, checked on the same scratch copy** with a throwaway probe test, since removed:
- an anonymous `ls-remote` of private `acme/widgets` fails, and succeeds once the repository is `publish`ed;
- with `outage(true)` it fails;
- a held `git fetch` completes after `release()`;
- a second hold is not let go by the earlier release.

So the GREEN path's controls work, not only the RED path's.

## Not authored here, and why

- **AC6, the item-3 changes, and AC7, the sweep.** "Each with a test of the arguments used" and "each one added has a test" depend on what F's measurement and sweep find, which no one knows before the code. F lists each refresh-argument change and each added limit in `handoff-F.md`, with how it can be observed. T then adds one test per item at Phase 6, as #315's T did for derived indexes. For config passed through `command()`'s environment, T extends the recording `git` to log `GIT_CONFIG_KEY_n`/`VALUE_n` for an allowlist that never includes `http.extraheader` (A finding 6), and `no_token_reaches_…` must still pass.
- **AC8 (checks; git 2.43 and 2.53).** Run at Phase 6, including `~/tmp/git243-test.sh` for 2.43.
- **The tidy clock half of A finding 8** (a warmed want ref writes `served`, not the job clock) is not pinned. Only the window half is, by AC4 bullet 2. An observable test of it would need a week-old agent clock.

## Ready for F

Confirmed: the RED is valid. On the committed tree the only failures are the missing #323 API. With that API stubbed, every feature test fails on its own assertion, and the 24 existing tests and the AC6 guard pass. F may implement against these tests and the readings above.

Staged by explicit path: `crates/gridops-host-agent/tests/git_cache.rs`.
