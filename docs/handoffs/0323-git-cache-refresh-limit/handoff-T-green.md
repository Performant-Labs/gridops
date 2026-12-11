# Handoff-T-green: Phase 7 - Bounded Git cache refresh on the request path (#323)

**Date:** 2026-12-10
**Branch:** fix/323-git-cache-refresh-limit
**Issue:** #323
**Handoff-F reviewed:** docs/handoffs/0323-git-cache-refresh-limit/handoff-F.md
**Handoff-T-red:** docs/handoffs/0323-git-cache-refresh-limit/handoff-T-red.md

## Test repair (T-owned, test file only)

F flagged 3 of my tests as wrong. F was right: `checked_out` runs `git checkout -B main`, which creates `refs/heads/main` in the job's repository; the direct fetch (`direct_depth_1`) has none, so `same_result`'s `for-each-ref` comparison failed for any implementation. Every earlier test calls `same_result` first and `checked_out` after. I reordered the three (comment added in each), in `crates/gridops-host-agent/tests/git_cache.rs` only. No production code touched.

- `a_fetch_waits_no_longer_than_the_limit_for_a_held_refresh_which_then_completes_in_the_background`: `same_result` before the first `checked_out`.
- `two_fetches_waiting_on_one_held_refresh_are_each_answered_within_the_limit`: the `checked_out` moved out of the spawned `job` closure to after each `same_result` in the result loop (the timing assertion stays in the closure).
- `a_fetch_waits_no_longer_than_the_limit_on_a_held_warm_up`: `same_result` then `checked_out`.

No timing assertion or premise was weakened.

## GREEN confirmation

`cargo test -p gridops-host-agent --locked --test git_cache` -> `35 passed; 0 failed` (10.9 s). Repeated 3 more times: 35/35 each (10.7, 11.2, 11.3 s). So the timing-sensitive limit and warm-up tests are stable.

Spot-check that the tests pin behavior: I made `Store::within` unbounded (`timeout_at(deadline + 3600 s, ..)`) and re-ran. All three held-refresh/held-warm-up tests FAILED on their own assertion ("the job waited past the 3s limit ... no answer within 5.5s"). Reverted (`git checkout` of store.rs; `git status` shows only the test file modified).

## Tier 1 results

| Check | Result |
|---|---|
| `cargo fmt --all --check` | PASS (exit 0) |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS (exit 0) |
| `cargo test -p gridops-host-agent --locked --test git_cache` (x4) | PASS 35/35 each |
| `cargo test --workspace --locked --no-fail-fast` | PASS except one unrelated timing flake: `gridops-core fleet_health::classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly` ("speed_check failed") under full-workspace load. gridops-core is untouched by this change; the test passes alone (0.5 s). Not caused by #323. |
| AC8 git 2.43 (`~/tmp/git243-test.sh`, ubuntu:24.04, git 2.43.0, clippy toolchain 1.98.1) | PASS: `35 passed; 0 failed` |
| git 2.53 (local) | PASS (the runs above) |

F's reported commands were re-run; results match F's scratch-copy claim (35/35) once the order is fixed.

## Tier 2 results

- **Coverage per criterion:** see below. PASS for AC1-5, AC8; AC6/AC7 see below.
- **Test quality (test-quality.md section 7):** each new test names one behavior, fails in isolation on its own assertion (RED table in handoff-T-red; mutation above), sits at integration tier because the behavior is cross-component (proxy + store + git + stand-in GitHub) with no cheaper seam. No duplicates: AC1 (single job, background completion), AC2 (two jobs, one refresh), AC3 (failure immediacy), warm-up (4 tests), settings (2), guard (1). Proportionate. PASS.
- **Type safety / lints:** workspace lints (no unwrap/expect/panic/unsafe, pedantic) clean under clippy. PASS.
- **Error handling:** failed refresh answers waiters at once (AC3 test); warm-up refusal (401/403/404) logged once and skipped; listing bounded by `LIST_TIMEOUT` and 16 MiB. PASS.
- **Concurrency/data integrity:** one refresh for two jobs (AC2 test); detached refresh keeps `REFRESH_TIMEOUT`; the first shared-lock read is also under the deadline (finding 11). PASS.
- **Security:** credential not kept for warm-up (listing is credential-less; `By::Warm` carries none); no_token test passes. PASS.
- **Migration:** none.
- **Evidence appendix:** evidence.md covers the unchanged-source facts the tests lean on (NotReady -> Declined -> pass_through, ready/used only from a job's fetch, upstream client). Complete; I added nothing.
- **Playwright:** not applicable (no UI; headless Rust change).

## Acceptance criteria status

1. Bounded wait: PASS, `a_fetch_waits_no_longer_than_the_limit_for_a_held_refresh_which_then_completes_in_the_background`.
2. Waiting on another's refresh: PASS, `two_fetches_waiting_on_one_held_refresh_are_each_answered_within_the_limit` (plus existing `concurrent_fetches_of_one_missing_commit_share_one_refresh`).
3. Failure is immediate: PASS, `a_failed_refresh_answers_every_fetch_waiting_on_it_at_once_not_after_the_limit`.
4. Warm-up: PASS, `a_mirror_a_job_used_recently_is_refreshed_on_the_warm_up_timer`, `a_mirror_no_job_used_within_the_window_is_not_refreshed`, `warm_up_failures_back_off_and_a_success_resets_the_backoff`, `a_repository_github_refuses_to_the_warm_up_is_skipped_and_logged_once`, `a_fetch_waits_no_longer_than_the_limit_on_a_held_warm_up`.
5. Config and docs: PASS, `the_refresh_limit_and_warm_up_settings_are_whole_seconds_with_defaults`, `..._documented_with_their_defaults`.
6. Refresh cost: NOT DONE (design item 3 measurement needs the lossy host or `tc netem`/root). Guard test `a_refresh_asks_github_over_protocol_v2_for_the_wanted_commit_only` pins the current arguments. No refresh-argument change was made, so no argument test is owed. The PR must state the item is deferred.
7. Sweep: listed in handoff-F as a table; no step needed new code (so no new tests owed). The PR body must carry the table.
8. Checks: PASS (fmt, clippy, workspace tests save the unrelated flake; git_cache on 2.43 and 2.53).

## Blocking issues

None. F's production code needs no change.

## Advisory notes

- AC6 (measurement) and the code half of AC7 are not delivered; the brief's urgency note ("land items 1, 2 and 6 first, then 3, 4 and 5") and A finding 12 allow O to split them. O should file a follow-up (measurement on the lossy host) and the PR must say so rather than claim AC6 done. `Proxy::authorize` (`CHECK_TIMEOUT` 60 s) can add to the request wait before the limit starts: a follow-up candidate.
- Not covered by a test: a hung warm-up listing (bounded by `LIST_TIMEOUT`), unit tests of `protocol::ls_refs`/`listed` (exercised end to end by the 5 warm-up tests), and the tidy-clock half of A finding 8.
- The classifier test flake in gridops-core is #321-style pre-existing timing sensitivity under load, not this change.
- No UI surface: U is N/A.
