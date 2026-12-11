# Handoff-T-green: Phase 7 - Never serve history from an unverified Git cache mirror (#315)

**Date:** 2026-12-10
**Branch:** fix/315-git-cache-verify
**Issue:** #315
**Handoff-F reviewed:** docs/handoffs/0315-git-cache-verify/handoff-F.md
**Handoff-T-red:** docs/handoffs/0315-git-cache-verify/handoff-T-red.md
**Brief:** read from `refs/aftersight/interrupted/315-A_ARCH-2` (d606cb7); `brief.md` is not in the worktree.

## GREEN confirmation

Every command ran through the build env and process guard.

- `cargo test -p gridops-host-agent --locked --test git_cache` gives 24 passed, 0 failed. It ran 7 times before my test edit and 3 times after it, all green. The 8 RED tests from Phase 4 and AC3 all pass.
- F said "Tests that look wrong: None". I found one weakness, in a test, and repaired it myself (next section). No production file is modified by me (`git status` shows only `tests/git_cache.rs`).

### Test repair: `a_stale_bitmap_in_a_verified_mirror_is_never_used_to_serve`

Spot-check by mutation: I removed `("pack.useBitmaps", "false")` from `UPLOAD_PACK_CONFIG` (the serve-time layer). The suite stayed 24/24 green. The cause is that `MIRROR_CONFIG` also writes `pack.useBitmaps=false` into the mirror's own config, so the mirror config alone kept the bitmap unread, and the test pinned no layer on its own. The test now runs `git config --unset-all pack.useBitmaps` on the mirror before it plants the stale bitmaps, so only the serve-time env setting protects the fetch.

- With the real code: 24/24 green, 3 runs.
- With the mutation (serve-time setting removed): the test fails, `fatal: Failed to traverse parents of commit b35a8e0d…`, the AC6 failure. Production restored with `git checkout`.

### Other mutation spot-checks (production reverted after each)

- `servable()` serves history without any verification: `a_whole_looking_mirror_missing_a_parent_…`, `a_whole_mirror_with_a_bitmap_from_its_shallow_days_…` and `a_history_fetch_while_the_mirror_is_verified_…` fail (3 of 24). So the AC1, AC2, AC4 and AC5 tests pin the behavior.

## Tier 1 results

| Check | Command | Result |
|---|---|---|
| format | `cargo fmt --all --check` | PASS |
| clippy | `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` (and again `-p gridops-host-agent` after my test edit) | PASS, no warnings |
| host-agent lib | `cargo test -p gridops-host-agent --locked --lib` | PASS 32/32 |
| host-agent all binaries | `cargo test -p gridops-host-agent --locked` | PASS: dispatch 8, docker_gitlab 11, docker_runtime, git_cache 24, package_cache 17, playwright_cache 11, runner_cache 17, version 1 |
| gridops-core lib | `cargo test -p gridops-core --locked --lib` | 436 passed, 1 failed: `fleet_health::classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly`. A lock-hold timing test; it passes alone (1 passed, 0.38 s) and the crate has no diff in this change. Load average was 13-20 on 16 cores. Same result F reported. Not blocking. |
| F's reported commands | all re-run above | same results as F, except the core flake that I also saw |

Server start and API smoke: not applicable beyond the e2e suite, which starts the cache, a TLS proxy and `git http-backend` itself. Playwright: the project has none for this change (Rust crate, no UI).

## Tier 2 results

- **Test coverage per acceptance criterion:** PASS (table below).
- **Test quality (`test-quality.md` §7):** PASS after the repair. Each test names a behavior and fails on its feature assertion (Phase-4 RED). The suite is proportionate: one e2e tier, which is the cheapest sufficient one (real git, TLS, `git http-backend`); each of the 9 new tests pins a separate behavior. No test to delete or merge. AC1(a) and AC1(b) share the helper `passed_through_then_rebuilt` rather than copying it.
- **Type safety / lints:** PASS. No `unwrap`/`expect`/`panic!`/`unsafe` in `git_cache/*.rs` (grep clean); the workspace lints deny them.
- **Error handling:** PASS. A failed check marks the mirror broken and logs a WARN with the repository and first missing object; a failed rebuild waits 10 min (`REBUILD_RETRY_AFTER`); a failed upload-pack after sending is a WARN and unverifies the mirror (test pins the warning). The rebuild-failure back-off itself has no test of its own (advisory below).
- **Data integrity:** PASS. The rebuild builds beside the old mirror and swaps under the exclusive lock (old to `.replaced-<uuid>`, new into place), so the path never sits empty. `forget(path, None)` drops the verification record on eviction. Scratch repositories are removed after the check and leftovers after 6 h.
- **API contract:** PASS. `git_cache::{start, Config, Handle, mirror_path, git}` keep their signatures; the shapes served are unchanged (all 15 existing tests pass).
- **Security:** PASS. `no_token_reaches_a_log_line_a_childs_arguments_or_a_file` passes with the rebuild's header held in a `SecretString` and the check holding no credential. Git runs through the one `command()` seam with a fixed environment.
- **Migration safety:** PASS. Existing mirrors are configured and stripped of `*.bitmap` once (idempotent); nothing is changed in schema or data formats.
- **Playwright / UI:** not applicable. No UI surface.
- **Evidence appendix:** F's `evidence.md` lists the unchanged-source facts the tests rely on (`proxy.rs` pass-through, `history` in `protocol.rs`, the env seam in `command()`, the refresh's shared lock, eviction's `forget`). I added nothing: my test edit relies on no unchanged source fact (it unsets a key the diff itself writes).

## Acceptance criteria status

| AC | Status | Backing test |
|---|---|---|
| 1(a) missing parent, no `shallow` | PASS | `a_whole_looking_mirror_missing_a_parent_is_passed_through_and_rebuilt` |
| 1(b) stale shallow-era bitmap | PASS | `a_whole_mirror_with_a_bitmap_from_its_shallow_days_is_passed_through_and_rebuilt` |
| 2 rebuilt, then served | PASS | the same two tests (second full fetch served, `fsck` clean) |
| 3 several tips made whole | PASS (green on ec57fac too, reason recorded in handoff-T-red) | `several_depth_1_tips_made_whole_by_a_history_fetch_of_one_all_get_their_history` |
| 4 off the critical path | PASS | `a_history_fetch_while_the_mirror_is_verified_is_passed_through_and_the_next_after_is_served` |
| 5 normal path verifies; existing tests pass | PASS | same test (pins that the check ran) + the 15 existing tests |
| 6 trigger and class | PASS | `a_mirror_gcd_while_shallow_then_made_whole_serves_a_whole_full_fetch`, `every_mirror_new_or_existing_is_configured_to_write_no_bitmap`, `the_bitmaps_an_existing_mirror_holds_are_deleted_when_the_cache_opens_it`, `a_stale_bitmap_in_a_verified_mirror_is_never_used_to_serve` (now isolating the serve-time layer). Other derived indexes: reasons recorded (F confirms T's list, adds none) |
| 7 docs | PASS (read as present in `docs/fleet-agent.md` § Git cache; the diff adds 94 lines; wording is S's to judge) | none (docs) |
| 8 checks | PASS, with the unrelated `gridops-core` timing flake noted | fmt, clippy, tests above |
| 9 git 2.43 and a lossy-host-seeded real fetch | NOT RUN, the operator's session by the brief. Tests ran on git 2.53 only | none |
| Item 4 WARN after sending | PASS | `upload_pack_failing_after_it_started_sending_is_a_warning_naming_the_repository` |

## Blocking issues

None.

## Advisory notes

- AC9 (git 2.43, a real aftersight `fetch-depth: 0` against a lossy-host-style seeded mirror) remains the operator's before staging.
- The rebuild back-off (`REBUILD_RETRY_AFTER`, 10 min) and the 6 h leftover removal have no test. Both are guards the brief does not spell out; a test would need to fake time or a failing GitHub. Acceptable.
- The two layers against bitmaps (mirror config, serve-time env) are now each pinned: the config by `every_mirror_new_or_existing_…`, the serve time by the repaired test.
- The sweep inside `start()` (deviation from A finding 7) is stable: 10 green runs of the suite in this phase.
- `no_token_reaches_a_log_line_…` walks every file under the root while a background check removes `.verifying-*`; F notes it is racy in principle. It passed in all my runs. Worth watching for a flake.
- The check's time on the lossy host is unmeasured; F measured about 4 s on a 248 MiB bare clone, and for that long after each refresh history fetches go to GitHub. O's call whether a follow-up scopes the check to what a refresh added.
