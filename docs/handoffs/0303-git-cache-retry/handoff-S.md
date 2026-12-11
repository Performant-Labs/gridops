# Handoff-S: Phase 8 - Git cache: retry a failed bind, refuse 0.0.0.0, bound the maintenance lock, test gzip requests (#303)

**Date:** 2026-12-10
**Branch:** fix/303-git-cache-retry (head 0626efa; diff base 11c1cf0)
**Issue:** #303
**Brief (the spec):** docs/handoffs/0303-git-cache-retry/brief.md
**Handoff-T reviewed:** docs/handoffs/0303-git-cache-retry/handoff-T-green.md (and handoff-T-red.md)
**Handoff-A reviewed:** docs/handoffs/0303-git-cache-retry/handoff-A.md (plan) and handoff-A-dup.md (anti-duplication gate)
**Handoff-F reviewed:** docs/handoffs/0303-git-cache-retry/handoff-F.md
**Operator-facing report:** N/A (no visual surface; the markdown handoff is the only deliverable)

## A precondition
Confirmed. `handoff-A.md` is PASS (0 block, 9 warn, all addressed by F and T). `handoff-A-dup.md` is PASS (no duplication, no drift).

## T precondition
Confirmed. `handoff-T-green.md` reports "Blocking issues: None". Tier 1 (fmt, CI's clippy command, host-agent and workspace tests) and Tier 2 are PASS, and the RED handoff shows 11 mutations each caught.

## Visual-diff-tool precondition (visual / web projects only)
Not applicable. The change is a Rust host-agent module (listener, background task, maintenance lock) plus a docs paragraph. There is no rendered surface, so the Browser-tool and Visual-diff-tool preconditions do not apply, and no HTML report or pixel diff is owed.

## Preview / spec sanity check
Done before the audit. The brief is coherent and contains no defect against domain conventions: its backoff, log and lock-bound requirements do not contradict each other, and its scope matches the code that owns each gap. The one wording mismatch is the lowercase `git cache:` prefix against the module's existing `Git cache:`. That is not a source-of-truth defect. A raised it (warn 6), F followed the module's casing, and the log lines match the brief's content. No ADVISORY-HOLD.

## Visual diff results (visual / web projects only)
N/A (no visual surface).

## Spec compliance

I read the production diff (`git diff 11c1cf0..HEAD` for `src/` and `docs/fleet-agent.md`) and the test diff against the brief's Solution items and acceptance criteria. I did not re-run Tier 1 or Tier 2; those are T's, and T ran them twice.

### Solution items

| # | Requirement | Compliant | Evidence |
|---|---|---|---|
| 1 | Retry the bind for as long as the agent runs: backoff from 1 s, doubling, capped at 60 s, forever, in a background task. Runners created meanwhile get no cache settings; `is_up()` false until bound. CA and root setup keep their behaviour. | YES | `start` (`mod.rs`) does root, CA and proxy first, exactly as before. The first bind stays inline (A warn 1). On failure, `start` returns `Ok(Handle)` with `up = false` and spawns `keep_binding`, which sleeps on `backoff(attempt, first, cap)` and retries with no attempt limit (`attempt` saturates). `Serving::begin` sets `bound`, then `up`, then spawns `accept` under the existing `Up` guard. `docker.rs:221` already filters on `is_up()`, so runners get no settings in the meantime (evidence.md, quoted verbatim and checked by T). A root or CA failure still returns `Err`, so there is still no cache then. |
| 2 | Log the state. Info when listening. Warn `cannot listen on <addr> (<error>); retrying in <n> s` on a failed attempt: each of the first five, then at most once a minute. Info on recovery after failures. Heartbeat and host status untouched. | YES | `Warnings::failed` logs the first `BIND_WARNINGS` (5) failures, the inline one included, then only when `BIND_WARNING_EVERY` (60 s) has passed since the last one logged. The text is `Git cache: cannot listen on {listen} ({error}); retrying in {n} s`; `{n}` is `as_secs_f64()`, so production prints `1` to `60`. `Serving::begin` logs `Git cache: listening on <addr> ...` at info, with `after <n> failed attempt(s)` on recovery. The diff has no heartbeat, host-status, protocol, server or core change. The prefix casing deviates from the brief by A's warn 6, content as quoted. |
| 3 | Refuse an unspecified IP (`0.0.0.0`, `::`) at startup, log an error naming the setting, run without the cache, no retry. | YES | `start` checks `config.listen.ip().to_canonical().is_unspecified()` first, before `private_dir` and the CA, and `bail!`s with a message that names `GRIDOPS_AGENT_GIT_CACHE_LISTEN`. `main.rs`'s existing `Err` arm logs it at error level as `running without the Git cache: ...` and returns `None` (evidence.md, main.rs:364-370). Nothing is spawned, so nothing retries. The check is in one place (A warn 5). It also refuses `::ffff:0.0.0.0` via `to_canonical()`, a small extension of the same rule. |
| 4 | Bounded maintenance lock: `tidy` and `evict` try the exclusive lock with a bound (30 s). On timeout, skip that mirror for the pass, log at debug, go on. Eviction picks the next least recently used mirror if it still needs space. | YES | `LOCK_TIMEOUT` is 30 s. The helper `exclusive` is `tokio::time::timeout(bound, access.write_owned())` on the same per-mirror `access` lock that serving holds shared (`Store::locks`, store.rs:117-130, 143-145). On timeout it logs `tracing::debug!` and returns `None`. `tidy` returns `Ok(())` (so `run` does not log a warn; A warn 8), and `evict` does `continue` without subtracting the skipped mirror's size, so the loop moves to the next least recently used one. `run` delegates each tick to `pass(store, max_bytes, LOCK_TIMEOUT)`. I checked that a skipped mirror keeps its `refreshed` flag: `take_refreshed` runs only after the lock is held. |
| 5 | Docs: in `docs/fleet-agent.md`, one sentence on the retry and its log lines, and one on the refused unspecified address. | YES | The "If the cache can't start" paragraph (`docs/fleet-agent.md:504-512`) is amended in place (A warn 7). It states the retry, both log lines, the five-then-once-a-minute limit, the 1 s doubling to 60 s schedule, and that runners created meanwhile get no cache. It also states that `0.0.0.0` and `::` are refused, with an error naming the setting and no cache. The existing startup-line quote is corrected to `Git cache: listening on …`. `Config::new`, `start` and `start_git_cache` doc comments are updated too. The other mention, `fleet-agent.md:307` ("Never `0.0.0.0`"), is still true. |

### Acceptance criteria

| AC | Requirement | Compliant | Test and what it proves |
|---|---|---|---|
| 1 | A failing first bind succeeds once the holder releases; `is_up()` false before and true after; a runner created after recovery gets `GIT_CONFIG_*`; short injected backoff. | YES | `a_cache_that_cannot_listen_at_start_keeps_trying_and_runners_get_it_once_it_listens` (`tests/docker_runtime.rs`). A real listener holds the address, `Config::with_backoff(10 ms, 40 ms)` injects the waits, `start` returns `Ok` within 10 s, and `is_up()` is false. The first runner gets no `GIT_CONFIG_*`. After the holder is dropped, `is_up()` turns true, the next runner gets `GIT_CONFIG_COUNT=2` with `http://<addr>`, and the address answers as the cache (a 403 to a `CONNECT example.com:443`). The log lines are also pinned: 5 or 6 WARN lines, then an INFO `listening on`. |
| 2 | Backoff 1, 2, 4, 8, 16, 32, 60, 60… s, as a unit test on a pure function. | YES | `a_failed_bind_is_retried_after_1_2_4_8_16_32_then_60_seconds_for_ever` (`mod.rs`, in-module). It asserts the exact sequence for attempts 0 to 9, the cap at large attempts and `u32::MAX` (no overflow), and the same doubling from injected values. |
| 3 | `0.0.0.0:7878` and `[::]:7878` refused; no handle created. | YES | `an_unspecified_listen_address_is_refused_before_anything_is_created` (`tests/git_cache.rs`). For both addresses, `start` returns `Err` and the cache root does not exist afterwards. |
| 4 | While a reader holds a mirror's shared lock, a pass skips that mirror within the bound and still tidies or evicts another; short injected bound. | YES | `a_pass_skips_a_mirror_a_reader_holds_and_evicts_the_next_least_recently_used` (`maintenance.rs`, in-module). Two real bare mirrors. The pass, with a 200 ms bound, finishes inside a 20 s limit, leaves the held mirror and evicts the other. After the reader is dropped, the next pass evicts the held one. |
| 5 | A gzip upload-pack `fetch` is served from the mirror, as the uncompressed one is (end to end); a corrupt gzip body passes through to upstream. | YES | `a_gzipped_fetch_is_served_from_the_mirror_and_a_corrupt_one_goes_to_github_as_sent` (`tests/git_cache.rs`). Real git, real TLS, `git http-backend`. The identity and gzip requests each get 200 with a `packfile` and do not reach GitHub. A corrupt body reaches GitHub byte for byte with its `gzip` header. `Fixture::upload_pack` gains an `Encoding` argument instead of a second request builder (A warn 9). `decoded` in `proxy.rs` is unchanged: the test is a guard, green before the change. |
| 6 | `cargo clippy --workspace --all-targets -- -D warnings` and the workspace tests pass; docs updated. | YES | T re-ran both: clippy with CI's command (`ci.yml:192`, which adds `-A clippy::unused_async_trait_impl`, a lint that flags two untouched trait impls on rustc 1.98), exit 0. The host-agent suite is 32+8+11+4+9+1, 0 failed, and the workspace suite ran twice with no `FAILED`. F's two load flakes in `gridops-core` and `gridops-api` did not recur and sit in crates with no diff. Docs are updated (row 5). |

## Quality audit

| Area | Result | Notes |
|------|--------|-------|
| API consistency | N/A | No HTTP, fleet-protocol or server contract changed. `Config::with_backoff` is the one new public item, in the style of `with_upstream` and `with_max_bytes` (`#[must_use]`, "For tests."). |
| Error handling | PASS | A bind failure becomes a rate-limited, logged retry and not an `Err`. The refusal happens before anything is created. A lock timeout returns `Ok` and logs at debug, so no spurious warn. `backoff` is total: `checked_shl`, `checked_mul`, then `min(cap)`, with no panic path. |
| UI/UX match to spec | N/A | No UI. |
| Accessibility | N/A | No UI. |
| Architecture gate | PASS | A: PASS with 9 warns, all reflected in F's design. A-dup: PASS, no parallel path. No quality finding conflicts with A. |
| Code organization | PASS | The change lives in the owning modules. `Serving`, `Warnings`, `keep_binding` and `exclusive` are private and small. No dead code, no commented-out code, no TODO/FIXME, no `dbg!`/`println!`. `git diff --check` is clean. |
| Security | PASS | The listener refuses an address no runner can reach, and the check is not bypassable through an IPv4-mapped form. The new log lines carry the address and the host-i error only, with no token or credential. The lock bound removes a way for one slow client to stall upkeep for every mirror (the brief's gap 3). |
| Performance | PASS | The retry is a sleeping background task with a 60 s ceiling. A timed-out lock wait is dropped, which also frees its place in the lock queue. See advisory 1 for the wait itself. |
| Visual regression | N/A | No visual surface. |
| Naming consistency | PASS | `Git cache:` prefix as in every other line of the module, `with_*` builder, `LOCK_TIMEOUT` beside `GC_TIMEOUT` and `GIT_TIMEOUT`, and `BIND_*` consts. The brief's lowercase prefix is the one accepted deviation (A warn 6). |
| Test quality (`testing/test-quality.md` §7) | PASS | See below. |

### Test quality, per test (§7 rubric)

| Test | Tier | One behaviour | Fails alone, for its own reason | Not duplicate | Behavioural |
|---|---|---|---|---|---|
| `a_failed_bind_is_retried_after_1_2_4_8_16_32_then_60_seconds_for_ever` | unit, on a pure function (cheapest) | the wait schedule | yes: a backoff that ignores its arguments fails it (T-red mutation 4) | yes | yes: pure input and output |
| `a_pass_skips_a_mirror_a_reader_holds_and_evicts_the_next_least_recently_used` | unit, in-module (the pass, the lock and the bound are private; A rules out a public trigger) | a held mirror does not stall the pass | yes: unbounded `tidy` or `evict`, a pass that ignores its bound, and "go on without the lock" each fail with their own message (T-red mutations 5 to 8; T-green spot-check) | yes | yes: the mirror still exists or is gone, and the pass returns |
| `a_cache_that_cannot_listen_at_start_keeps_trying_and_runners_get_it_once_it_listens` | integration, in `docker_runtime.rs` where the stand-in `docker` lives | a cache that fails its first bind recovers and then serves runners | yes: no rate limit, no WARN, and "up but nothing accepts" each fail with a distinct message (T-red mutations 1 to 3); a `start` that gives up on a held address fails it too (T-red stub-v1 RED) | yes | yes: what a runner gets and what the log says |
| `an_unspecified_listen_address_is_refused_before_anything_is_created` | integration on the public API, no fixture | an unspecified address is refused with nothing created | yes: the check placed after `private_dir` fails it (mutation 11) | yes | yes |
| `a_gzipped_fetch_is_served_from_the_mirror_and_a_corrupt_one_goes_to_github_as_sent` | end to end (the AC asks for it; real git and TLS are the point) | the gzip request path | yes: a `decoded` that does not gunzip, and a cache that answers a corrupt body itself, each fail (mutations 9 and 10) | see advisory 4 | yes |

Suite: 5 new tests for 4 gaps and 6 criteria, which is proportionate (the first test checks a pure function, the others each cover one of the remaining criteria). There is no coverage padding, no assertion-free test, no snapshot and no mock-shaped assertion. The one existing test that was reshaped (`a_github_runner_gets_the_git_cache_through_its_environment_...`) only had its rerun boilerplate moved into `with_creates_recording_stand_in`, which the new AC1 test shares. Its behaviour is unchanged, and it passes. I found no "delete or merge" finding that rises above advisory (3 and 4 below).

## Scope check
- **Delivered:** all five Solution items and all six acceptance criteria. Nothing is under-delivered.
- **Files:** `git_cache/mod.rs`, `git_cache/maintenance.rs`, `main.rs` (doc comment only, no code), `docs/fleet-agent.md`, `tests/git_cache.rs`, and `tests/docker_runtime.rs`.
  - The brief's parenthetical scope lists `tests/git_cache.rs` as the test file. `tests/docker_runtime.rs` is in the same crate (`crates/gridops-host-agent`, the brief's stated boundary), but not in that parenthetical. A-dup noted it. I accept it: AC1 needs a runner created after recovery, and the stand-in `docker`, `github_start()` and `created()` that the #297 runner test uses live only in `docker_runtime.rs`. Copying them into `git_cache.rs` would have duplicated them. T's decision log gives the same reason.
  - I checked the cost of that choice against #299: `git merge-tree` of this branch with `feat/299-runner-cache` reports no conflict.
- **Not touched:** `docker.rs`, `supervisor.rs`, the heartbeat, host status, the fleet protocol, the server, `gridops-core`, any `Cargo.toml`/`Cargo.lock` and CI. The worktree is clean.
- **Over-delivery:** none of substance. The `::ffff:0.0.0.0` refusal is one `to_canonical()` call in the same check (advisory 5).

## Verdict

PASS — all acceptance criteria met, spec-compliant, quality acceptable. Ready for O to commit.

## Advisory notes
Non-blocking; none needs F or T before commit.

1. **A pending exclusive lock still holds back new readers for up to the bound.** `tokio::sync::RwLock` is write-preferring, so while `exclusive` waits (at most 30 s, once in `tidy` and once in `evict` per hourly pass) for a mirror whose shared lock a stalled runner holds, a new fetch for that same mirror queues behind the waiter. Before this change that wait had no end; now it ends, and the timed-out future drops out of the queue. The brief asked for `tokio::time::timeout` of 30 s, so this is as specified. If it shows up in practice, a shorter bound or a `try_write` first would limit it. It is a possible follow-up, not a defect in this change.
2. **The once-a-minute cadence after the first minute has no test.** F, T and the decision log all say so. It is a two-line `Instant` comparison, and the first-five-then-at-most-one limit is pinned. Accepted.
3. **`backoff`'s overflow loop is wider than its branches.** In `a_failed_bind_is_retried_after_...`, attempts 64, 1 000 and `u32::MAX` take the same `checked_shl` overflow branch as 32. A cut to `[31, 32, u32::MAX]` would lose nothing. The cost is one line, so I did not make it a finding.
4. **The identity request in the AC5 test overlaps an existing test.** The control (`Encoding::Identity`) re-proves what the AC3 test `a_token_github_refuses_...` already owns. It is kept on purpose: it separates "the cache is broken" from "the gzip path is broken" when the test fails, and it costs one POST. Acceptable.
5. **`::ffff:0.0.0.0` is refused but not tested.** `to_canonical()` makes it free, and the AC names only `0.0.0.0` and `::`. A one-line extra case in AC3's loop would pin it if O wants it.
6. **Handoff-T-green.md misstates an order.** It says `up` is set after the accept task is spawned. In `Serving::begin`, `up` is stored just before `tokio::spawn(accept(...))`. This is harmless, since the listener is already bound and an early connection waits in the backlog for the accept loop's first turn. Only the sentence is wrong.
7. **The new docs sentence is long.** The retry description in `docs/fleet-agent.md` runs about seven lines as one sentence. It is correct and complete. If O edits the docs, splitting it at "runners created meanwhile get no cache" would read better.
8. **The brief's literal clippy command needs CI's allow on rustc 1.98.** `cargo clippy --workspace --all-targets -- -D warnings` flags two existing trait impls through `clippy::unused_async_trait_impl`. CI already allows that lint (`ci.yml:192`), and the diff does not touch those impls. Not caused by this change.
