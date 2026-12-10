# Handoff-T-green: Phase 7 - Git cache: retry a failed bind, refuse 0.0.0.0, bound the maintenance lock, test gzip requests (#303)

**Date:** 2026-12-10
**Branch:** fix/303-git-cache-retry (head d2d7502, F's implementation)
**Issue:** #303
**Handoff-F reviewed:** docs/handoffs/0303-git-cache-retry/handoff-F.md
**Handoff-T-red:** docs/handoffs/0303-git-cache-retry/handoff-T-red.md

## GREEN confirmation
Run through the run's build env and process guard.
- `cargo test -p gridops-host-agent --locked --no-fail-fast`: lib 32, dispatch 8, docker_gitlab 11, docker_runtime 4, git_cache 9, version 1 passed; 0 failed.
- All five Phase-4 tests pass: `a_failed_bind_is_retried_after_1_2_4_8_16_32_then_60_seconds_for_ever`, `a_pass_skips_a_mirror_a_reader_holds_and_evicts_the_next_least_recently_used`, `a_cache_that_cannot_listen_at_start_keeps_trying_and_runners_get_it_once_it_listens` (about 2.6 s), `an_unspecified_listen_address_is_refused_before_anything_is_created`, `a_gzipped_fetch_is_served_from_the_mirror_and_a_corrupt_one_goes_to_github_as_sent`.
- `cargo test --workspace --locked --no-fail-fast`, run twice: 42 suites `ok`, no `FAILED` line. The two flakes F saw in `gridops-core` and `gridops-api` did not reappear (and are outside the diff).
- **Spot-check that the tests bite on F's code:** in the worktree, temporarily made `exclusive` unbounded (`Ok(access.write_owned().await)`) and the unspecified-address check `if false`. The pass test failed after 20 s with `the pass waited for the mirror a reader holds instead of skipping it`. The sources were restored with `git checkout -- crates/gridops-host-agent/src`; `git status` was clean afterwards. The other mutations are those of handoff-T-red (all caught).

## Tier 1 results
| Check | Result |
|---|---|
| `cargo fmt --all --check` | PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` (CI's command, ci.yml:192) | PASS, exit 0 |
| host-agent suite and workspace suite | PASS (above) |
| Build / server start | The crate builds. No HTTP surface changed; the cache's listener is exercised end to end by the tests (real TLS, real git). |

## Tier 2 results
- Coverage per AC: every criterion has a test (below). PASS.
- Test quality: each test names one behavior, fails for its own assertion (T-red mutation table plus the spot-check above), and sits at the cheapest tier (unit for `backoff` and `pass`; integration/e2e where git, TLS or the Docker runtime are the point). The suite is proportionate (5 tests for 4 gaps); no redundancy found. PASS.
- Type safety / lints: no unwrap/expect/panic or unsafe in the diff (workspace lints deny them; clippy clean). `backoff` is total via `checked_shl`/`checked_mul`. PASS.
- Error handling: the unspecified address is refused before the root and CA exist (tested); a bind failure becomes a retry, not an `Err`; a skipped lock returns `Ok` and logs at debug. PASS.
- Data integrity: a skipped mirror is never touched without its exclusive lock (tested: the held mirror survives the pass); the `refreshed` flag is kept so its garbage is collected next pass. `up` is set only after the bound address is stored and the accept task is spawned, so a runner never gets `:0`. PASS.
- API contract / security: no fleet protocol, server or `gridops-core` change (the diff is host-agent, docs and handoffs only). `to_canonical()` also refuses `::ffff:0.0.0.0`. PASS.
- Migration safety: N/A. Playwright / UI: N/A (no UI surface).
- Evidence appendix: F's four entries were checked against the source and match verbatim (docker.rs:220-222, main.rs:364-370, store.rs:117-130, store.rs:143-145). The tests rely on no other unchanged source fact; no additions needed.
- F's results re-run: they match F's handoff (clippy exit 0 with CI's `-A`, same pass counts).

## Acceptance criteria status
1. Failed bind recovers, `is_up()` false then true, runner gets `GIT_CONFIG_*`: PASS (`a_cache_that_cannot_listen_at_start_keeps_trying_...`).
2. Backoff 1, 2, 4, 8, 16, 32, 60, 60...: PASS (`a_failed_bind_is_retried_after_...`).
3. `0.0.0.0:7878` and `[::]:7878` refused, no handle, no root created: PASS (`an_unspecified_listen_address_is_refused_...`).
4. Held mirror skipped within the bound, another mirror evicted: PASS (`a_pass_skips_a_mirror_a_reader_holds_...`).
5. Gzip fetch served from the mirror; corrupt gzip passes through: PASS (`a_gzipped_fetch_is_served_...`).
6. Clippy and workspace tests pass; docs updated (`docs/fleet-agent.md` paragraph amended): PASS.

## Blocking issues
None.

## Advisory notes
- The log prefix is `Git cache:` (existing casing), not the brief's lowercase `git cache:`; the tests match content only, and the docs use the same casing. Accepted per A's warn 6.
- The once-a-minute cadence after the first minute is not tested (it needs a real 60 s wait); the first-five-then-at-most-one limit is.
- The debug line for a skipped mirror and the `main.rs` error line are untested by design (left for S).
- `Config::with_backoff` is public API of the library crate; it is `#[must_use]` and documented as for tests.

No UI surface: U is N/A, ready for S.
