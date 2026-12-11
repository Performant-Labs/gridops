# Handoff-T-green: Phase 7 (round 2, after S's REWORK) - Verified runner cache (action archives, tool cache) and the verify/prune pass

**Date:** 2026-12-10
**Branch:** feat/299-runner-cache
**Issue:** #299
**Handoff-F reviewed:** docs/handoffs/0299-runner-cache/handoff-F.md (S rework round 1: bounded worker-log read, one socket seam, `check_archive` fails closed)
**Handoff-T-red:** docs/handoffs/0299-runner-cache/handoff-T-red.md
**Handoff-S reviewed:** docs/handoffs/0299-runner-cache/handoff-S.md (REWORK, findings 1 and 2)

## What I changed this round (tests only)
F flagged no test as wrong, and named one follow-up that is T's: S's finding 1 needs a count-based test. I added it; no production file was touched.

- **New test** `a_worker_log_naming_more_actions_than_the_bound_is_read_only_up_to_the_bound` (`crates/gridops-host-agent/tests/runner_cache.rs`, tier: integration through the public `RunnerCache::record_worker_logs`, the cheapest tier that exercises the real `read_worker_logs`).
  - Pins: AC9 / the brief's "untrusted job output" rule and S finding 1. A `_diag/Worker_*.log` naming `MAX_WORKER_LOG_ACTIONS + 50` distinct valid actions, each line written twice, is answered with exactly `MAX_WORKER_LOG_ACTIONS`. A second small log (three lines, two distinct actions) answers 2, so the dedupe is pinned as well as the bound.
  - Count-based, no timing; the cache is offline (`file://` upstream that does not exist), so the queued builds never reach the network. The bound is read from the `pub` constant, not copied.
- The socket test (`a_runner_sharing_the_socket_gets_the_archives_and_no_second_tool_cache`, S finding 2) needed no change; it now exercises the production decision (`runner_args` -> `mounts`).
- Suite is now 17 tests in `tests/runner_cache.rs`. `cargo fmt` applied; the file is the only change in the worktree.

## GREEN confirmation
Run with the run's build env and process guard:
`cargo test -p gridops-host-agent --test runner_cache` -> `test result: ok. 17 passed; 0 failed`.

Spot-check that the tests fail when the behavior is removed (mutations of F's production code, each reverted straight after with `git checkout`; the worktree has no production diff):
| Mutation | Result |
|---|---|
| `read_worker_logs`: remove both `actions.len() >= MAX_WORKER_LOG_ACTIONS` checks | New test FAILED: `306 distinct actions in the log must give exactly the bound (256), got 306`. Other 16 pass |
| `mounts(true)` returns `[Archives, Tools]` (socket runner also gets a tool cache) | `a_runner_sharing_the_socket_gets_the_archives_and_no_second_tool_cache` FAILED. Other 16 pass |

## Tier 1 results
| Check | Command | Result |
|---|---|---|
| Format | `cargo fmt --all -- --check` | FMT-OK, PASS |
| Clippy (CI's command) | `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` | exit 0, PASS (matches F's report) |
| Host-agent suite | `cargo test -p gridops-host-agent` | lib 30, dispatch 8, docker_gitlab 11, docker_runtime 1+1+3, git_cache 7, package_cache 7, runner_cache 17, version 1: all ok, PASS. Same as F's numbers except the one test I added |
| Server start / API smoke | N/A: the host agent is not an HTTP server and no API surface changed; the stand-in `docker` tests drive Start/Prepare/Cleanup through `RuntimeHelper::call` |  |

F's reported commands reproduced; no discrepancy. As before, plain clippy without CI's `-A` fails only on `gridops-tart-agent`'s `unused_async_trait_impl`, which this branch does not touch.

## Tier 2 results
| Check | Method | Result |
|---|---|---|
| Coverage per AC | one or more tests per AC, mapped below | PASS |
| Test quality (`test-quality.md` §7) | each of the 17 tests names a behavior, fails in isolation for its own reason (mutations above), sits at the cheapest sufficient tier (pure parse/args tests are unit-style; Start/Cleanup/pass tests need the stand-in `docker`); the new test overlaps no other (the parser tests cover line format, not the per-Cleanup bound). Proportionate: no test to delete or merge | PASS |
| Type safety | workspace lints forbid unwrap/expect/panic/unsafe; clippy pedantic clean; no `#[allow]` added | PASS |
| Error handling | failed build leaves nothing, failed Start removes the folder, escaping/absolute links and FIFOs refuse the entry, invalid owner/repo/SHA dropped, `check_archive` join error now fails closed (S advisory 1, folded in by F) | PASS |
| Data integrity | hash-on-use for archives, copy-while-hashing for tools, harvest after `docker rm`, renames under the lock | PASS |
| Security | worker-log read now bounded (16 files, 64 MiB in all, 256 distinct actions) and linear (HashSet), pinned by the new test; validation before any path or URL; read-only `--mount` | PASS |
| Migration safety | no schema | N/A |
| Playwright | project has none for this crate | N/A |
| Evidence appendix | my test relies on no fact in unchanged code beyond the new `pub` constant (in the diff); `evidence.md` already carries F's two entries for this round, nothing to add | PASS |

## Acceptance criteria status
1. Setting unset leaves `docker create` unchanged: PASS (`a_github_runner_gets_only_the_runner_cache_mounts_and_variables`, `only_the_value_on_turns_the_runner_cache_on`).
2. Corrupted or unrecorded archive deleted before create: PASS (`a_damaged_or_unrecorded_archive_is_deleted_before_the_runner_is_created`).
3. Archive equals `git archive`, SHA recorded: PASS (`an_archive_is_git_archive_of_exactly_its_commit_and_records_its_sha256`).
4. Tool entry with a changed file evicted, good one copied with `.complete`: PASS (`prepare_copies_only_tool_entries_that_match_their_manifest`).
5. Harvest only `.complete` entries, manifest verifies, socket profile from `<work>/_tool`: PASS (`cleanup_harvests_only_complete_tool_entries_after_the_container_is_removed`, `a_socket_runner_is_harvested_from_its_work_folder_and_its_log_read_from_its_runner_root`).
6. Worker-log parser format: PASS (`the_worker_log_parser_takes_each_action_the_runner_looked_up`).
7. Last use for both log locations, 30-day tool expiry: PASS (`cleanup_refreshes_last_use_only_for_archives_the_worker_log_names`, the socket test, `the_pass_evicts_damaged_unrecorded_unused_and_expired_entries`).
8. Cap LRU then oldest-harvest, nothing outside `runner-cache/`: PASS (`over_the_cap_the_pass_evicts_least_recently_used_archives_then_oldest_tools`).
9. Harvest refuses absolute/escaping links and FIFOs; invalid names dropped: PASS (`harvest_refuses_entries_with_escaping_links_or_special_files`, `worker_log_names_that_fail_validation_are_dropped`); plus the new bound test for the job-controlled worker log.
10. Stale per-runner folder removed, in-use kept, not counted toward the cap, failed Start removes folder: PASS (`the_pass_removes_only_stale_tool_folders_with_no_container`, `a_failed_start_removes_the_runner_tool_folder`).
11. Clippy (CI's command) and tests, docs: PASS for the host-agent crate; docs and CHANGELOG present (docs updated this round with the worker-log bound).
S finding 1: PASS (new test, mutation-verified). S finding 2: PASS (socket test now guards the production decision, mutation-verified).

## Blocking issues
None.

## Advisory notes
- Untested by design (unchanged from last round): `main.rs` wiring, the background builder and requeue, the socket Start's rename to `<work>/_tool` and its `EXDEV` fallback, root-owned files, the lock.
- The 16-file bound (`MAX_WORKER_LOGS`) is private and has no test; the action bound dominates it for any realistic log set, and the brief names no file count.
- Two load-sensitive timing tests in `gridops-core` / `gridops-api` fail in a full parallel workspace run and pass alone (untouched crates; as in the previous round). CI should confirm.
- S's other advisories (unmeasured re-hash on the lossy host, A-dup's two warns, #298 follow-up issue number) remain open as follow-ups.
