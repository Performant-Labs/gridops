# Handoff-T-green: Phase 7 - Git cache: serve every checkout fetch shape from a full mirror

**Date:** 2026-12-10
**Branch:** feat/311-git-cache-full
**Issue:** #311
**Handoff-F reviewed:** docs/handoffs/0311-git-cache-full/handoff-F.md
**Handoff-T-red:** docs/handoffs/0311-git-cache-full/handoff-T-red.md

## GREEN confirmation

`cargo test -p gridops-host-agent --locked --no-fail-fast` (under the run's build env and process guard): every binary ok, including `git_cache` 15 passed, 0 failed (7 previously RED tests now pass, 8 retained tests still pass). F reported "Tests that look wrong: None"; I found none, so no test was changed in this phase.

Spot-check that the tests pin behavior: I temporarily changed `store.rs` line 305 so a history request on a shallow mirror ran `--depth=1` instead of `--unshallow`. `an_unshallow_after_a_depth_1_checkout_completes_from_the_mirror` and `fetch_tags_brings_every_tag_in_reach_and_its_repeat_never_reaches_github` failed (13 passed, 2 failed). The file was restored to F's version (`git status` clean).

## Tier 1 results

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | PASS (exit 0) |
| `cargo test --workspace --locked --no-fail-fast` | PASS, every result line ok, 0 failed |
| F's two reported timing failures (`gridops-api` concurrent_misses_on_every_window_share_one_live_reading, `gridops-core` classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly) | Did not reproduce: both passed in my full workspace run (api 194 passed, core 437 passed). Load flakes in code this branch does not touch. Discrepancy with F noted. |
| Changes outside git_cache | Source diff since the A commit is confined to `crates/gridops-host-agent/src/git_cache/{mod,protocol,proxy,store}.rs`, `tests/git_cache.rs`, `docs/fleet-agent.md`, handoff docs. No api/core change. |
| Server start / API smoke | N/A (the e2e suite starts the real proxy over TLS with real git and `git http-backend`) |

## Tier 2 results

- Test coverage: each of AC1-AC7 has an e2e test (see handoff-T-red.md table); AC8 by the retained tests (AC8 read as in T-red); AC9 by the docs update (Git cache section: shapes table, shallow-then-whole mirrors, expected sizes incl. `size-pack`, pass-through cases, log lines); AC10 by the Tier 1 rows. PASS.
- Test quality: each test names a behavior, runs real git at the only sufficient tier (e2e, required by the brief), no duplicates found; suite proportionate (7 new, 1 replaced, 1 amended). PASS.
- Type safety / lints: workspace lints forbid unwrap/expect/panic/unsafe; grep of protocol/proxy/store finds none; clippy pedantic clean. PASS.
- Error handling: unknown arguments, a real miss, `want-ref`/`deepen-not`, refresh failure and still-shallow paths decline with a reason and pass through unchanged; the AC7 test asserts a byte-identical request to GitHub and an identical answer. PASS.
- Data integrity: refresh single-flight per repo (retained concurrency test), incremental refresh asserted by object count (AC6), `git fsck` clean in the same-result checks. PASS.
- Security: GitHub authorization check and credential-through-environment rules kept; the token test now also covers a full-history refresh and a real pass-through. PASS.
- Migration safety: no schema or on-disk format change; existing shallow mirrors keep working (state read from git; upload-pack settings passed per call). PASS.
- Playwright: N/A (no UI surface).
- Evidence appendix: `evidence.md` already lists the unchanged-source facts the tests/impl rely on (per-call upload-pack config, `command(config)` seam, maintenance want-ref expiry and `gc --prune=now`). No additions needed.

## Acceptance criteria status

1. fetch-depth 0: PASS (`a_full_checkout_matches_one_from_github_and_its_repeat_never_reaches_github`)
2. fetch-depth N: PASS (`a_depth_2_checkout_gets_two_commits_and_its_repeat_never_reaches_github`)
3. --unshallow: PASS (`an_unshallow_after_a_depth_1_checkout_completes_from_the_mirror`)
4. Tags: PASS (`fetch_tags_brings_every_tag_in_reach_and_its_repeat_never_reaches_github`, plus the `+refs/tags/*` refspec in AC1's test)
5. PR refs: PASS (`a_pull_request_merge_commit_is_fetched_into_the_mirror_once_and_then_served`)
6. Incremental refresh: PASS (`a_commit_pushed_after_the_mirror_went_full_is_fetched_into_it_incrementally`)
7. Pass-through: PASS (`an_unrecognised_fetch_and_a_real_miss_pass_through_and_get_githubs_answer`)
8. No regressions: PASS (retained tests green; the one replaced test is explained in handoff-T-red.md)
9. Docs: PASS by reading
10. Checks: PASS

## Blocking issues

None.

## Advisory notes

- Not e2e tested (not in the ACs): `filter`, `deepen-since`, `deepen-relative`; F checked them by a raw upload-pack probe only. The stand-in GitHub does not advertise `filter`.
- F's known issues (a boundary GitHub has lost keeps a mirror shallow; a root-commit first fetch makes the mirror whole; whether GitHub advertises `ref-in-want`) are correct-but-slower edge cases, untested. Worth S's eye.
- The "PR ref" shape is not named in the log (a want by object ID is indistinguishable from any other want); the brief asked for it in the shape list. A deviation F recorded; for S to judge.
- The exact `actions/checkout` command lines for the PR body are in handoff-T-red.md and handoff-F.md (T's sweep, not a fresh source re-sweep).
- Tests ran on git 2.53 here; production is 2.43.
- No UI surface: U is N/A.
