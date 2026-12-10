# Handoff-T-green: Phase 7 - Verified runner cache (action archives, tool cache) and the verify/prune pass

**Date:** 2026-12-10
**Branch:** feat/299-runner-cache
**Issue:** #299
**Handoff-F reviewed:** docs/handoffs/0299-runner-cache/handoff-F.md
**Handoff-T-red:** docs/handoffs/0299-runner-cache/handoff-T-red.md

## GREEN confirmation
`cargo test --locked -p gridops-host-agent` (run's build env + process guard), exit 0:
lib 30, dispatch 8, docker_gitlab 11, docker_runtime 1+1+3, git_cache 7, package_cache 7, **runner_cache 16 passed / 0 failed**, version 1.
F flagged no tests as wrong, so no test was changed.

Spot-check that the tests pin behavior (mutations of F's code in a scratch copy under `$TMPDIR`, since removed; the worktree is untouched):
| Mutation | Caught by |
|---|---|
| M1 `check_archive` never compares the recorded hash | `a_damaged_or_unrecorded_archive_is_deleted_before_the_runner_is_created`, `the_pass_evicts_damaged_unrecorded_unused_and_expired_entries` |
| M2 `verify_archives` evicts nothing | `a_damaged_or_unrecorded_archive_is_deleted_before_the_runner_is_created` |
| M3 parser accepts any SHA of 7+ chars | `the_worker_log_parser_takes_each_action_the_runner_looked_up` |

## Tier 1 results
| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` (CI's command) | PASS, exit 0 |
| Host agent suite (above) | PASS |
| `GRIDOPS_BUILD_NUMBER=4242 GRIDOPS_COMMIT=abcdef0 cargo run -p gridops-host-agent -- --version` | PASS: `gridops-host-agent 0.2.0+build.4242 (abcdef0)` |
| `cargo test --workspace --locked --no-fail-fast` | Two failures, both timing/load tests in crates this branch does not touch (`git diff origin/master -- crates/gridops-core crates/gridops-api` is empty): `gridops-core` `classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly` and a `gridops-api` fleet-health test `concurrent_misses_on_every_window_share_one_live_reading`. Each passes alone (core: 1 passed; `gridops-api --bin`: 194 passed, 4 ignored). Environmental, reproduces F's finding. |

Server start / API smoke: N/A (a host agent library and binary with no HTTP surface; `--version` smoke done).

## Tier 2 results
- **Coverage per acceptance criterion:** PASS, see below. AC11 is covered by clippy, the workspace run and the docs (`docs/fleet-agent.md` "Runner cache" section, settings rows, CHANGELOG).
- **Test quality:** PASS. 16 tests, each named for one behavior, one per AC (AC7 and AC10 have a pass test and a Cleanup/Start test at different tiers, not duplicates). Unit tier for pure functions (`enabled`, parser, `runner_args`, `cleanup_sources`), integration with a stand-in `docker` only where the Cleanup/Prepare/Start ordering is the behavior. Proportionate; nothing flagged for deletion or merge.
- **Type safety / lints:** PASS. Workspace lints forbid unwrap/expect/panic/unsafe; clippy pedantic clean.
- **Error handling:** PASS. A failed build leaves no files; a failed Start removes the folder; escaping links, absolute links and FIFOs refuse the whole entry; invalid owner/repo/SHA dropped. Cache errors log and the runner proceeds.
- **Data integrity:** PASS. Archives hashed against `.sha256` before every Start, unrecorded ones evicted; tool entries copied while hashing against a self-hashed manifest; harvest after `docker rm`; build via `git fetch` + SHA check; renames under the lock.
- **Security:** PASS. Inputs validated through #297's `mirror_path` plus 40-lowercase-hex before any path or URL; archives mounted read-only with `--mount`; setuid bits masked; harvest never follows links.
- **Migration safety:** N/A (no schema).
- **Playwright:** N/A (no UI, no e2e surface).
- **Evidence appendix:** `evidence.md` already lists the unchanged-code facts the tests rely on (`remove_shared_folder`, `git()` hardening, `mirror_path`, the `shared` condition, socket `_tool`, work root). Nothing to add.
- **Cross-check of F's results:** F's numbers reproduce exactly (suite counts, fmt, clippy, `--version`, the core timing failure).

## Acceptance criteria status
1. Setting unset leaves `docker create` unchanged: PASS (`only_the_value_on_turns_the_runner_cache_on`, `a_github_runner_gets_only_the_runner_cache_mounts_and_variables`)
2. Corrupted / unrecorded archive deleted and not mounted: PASS (`a_damaged_or_unrecorded_archive_is_deleted_before_the_runner_is_created`)
3. Archive equals `git archive`, SHA-256 recorded: PASS (`an_archive_is_git_archive_of_exactly_its_commit_and_records_its_sha256`)
4. Damaged tool entry evicted, good one copied with `.complete`: PASS (`prepare_copies_only_tool_entries_that_match_their_manifest`)
5. Harvest only `.complete` entries; socket harvests from `<work>/_tool`: PASS (`cleanup_harvests_only_complete_tool_entries_after_the_container_is_removed`, `a_socket_runner_is_harvested_from_its_work_folder_and_its_log_read_from_its_runner_root`)
6. Worker-log parser: PASS (`the_worker_log_parser_takes_each_action_the_runner_looked_up`)
7. Last use for both log locations; 30-day tool expiry: PASS (`cleanup_refreshes_last_use_only_for_archives_the_worker_log_names`, the socket test, `the_pass_evicts_damaged_unrecorded_unused_and_expired_entries`)
8. Cap: LRU archives then oldest tools, nothing outside: PASS (`over_the_cap_the_pass_evicts_least_recently_used_archives_then_oldest_tools`)
9. Harvest refuses absolute/escaping links and FIFOs; invalid names dropped: PASS (`harvest_refuses_entries_with_escaping_links_or_special_files`, `worker_log_names_that_fail_validation_are_dropped`)
10. Stale per-runner folder removed, in-use kept, not counted in cap; Start failure removes folder: PASS (`the_pass_removes_only_stale_tool_folders_with_no_container`, `over_the_cap_...`, `a_failed_start_removes_the_runner_tool_folder`)
11. Clippy, workspace tests, docs: PASS for clippy and docs; workspace tests pass except the two load-sensitive tests above in untouched crates.

## Blocking issues
None.

## Advisory notes
- Not covered by tests (as T-red and F both list): `main.rs` wiring (`_MAX_GB` warn-and-default, off with a helper socket, hourly interval), the background builder/requeue, the socket Start rename and its `EXDEV` fallback, root-owned files, the lock. S and the diff gate should look at these by reading.
- `check_archive` treats a `spawn_blocking` join error as "no problem" (`.ok()?` returns `None`). `hash_file` cannot panic in practice, so this is theoretical, but fail-closed would match "a job never runs on unverified content".
- Start always hashes every archive (the brief's size-and-mtime fast path is deliberately not built); the Io cost is unmeasured.
- Harvest's FIFO-swap race is narrow and documented by F.
