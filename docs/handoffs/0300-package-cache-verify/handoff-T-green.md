# Handoff-T-green: Phase 7 - Integrity pass for the package cache (npm verify, Cargo crate checksums)

**Date:** 2026-12-10
**Branch:** feat/300-package-cache-verify
**Issue:** #300
**Handoff-F reviewed:** docs/handoffs/0300-package-cache-verify/handoff-F.md
**Handoff-T-red:** docs/handoffs/0300-package-cache-verify/handoff-T-red.md

## GREEN confirmation
`cargo test -p gridops-host-agent --locked` (run through the run's build env and process guard): every binary ok.
`tests/package_cache.rs`: 16 passed, 0 failed (9 new for #300, 7 of #298 unchanged). lib 30, dispatch 8, docker_gitlab 11, docker_runtime 1+1+3, git_cache 7, version 1.
F's "Tests that look wrong" is "None"; no test was changed in this phase.

Spot-check that the tests pin behavior: I temporarily (a) removed `self.start.notify_waiters()` in `PackageCache::starting()` and (b) made the checksum comparison in `cargo.rs` never report a mismatch. Result: 4 of 16 failed
(`a_crate_that_does_not_match_its_index_checksum_is_evicted_with_its_source`, `the_pass_deletes_its_evictions_in_one_hardened_container_after_a_double_dash`, `a_start_during_npm_verify_gets_the_lock_within_5_s_and_the_container_is_removed`, `a_start_that_waits_before_npm_verify_begins_still_gets_the_lock_within_5_s`). Both mutations reverted with `git checkout`; the worktree is clean of production edits.

## Tier 1 results
- `cargo fmt --all --check`: FMT-OK. PASS
- `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl`: Finished, no warnings. PASS
- `cargo test -p gridops-host-agent --locked`: all ok (above). PASS
- `cargo test --workspace --locked --no-fail-fast`: every binary ok except one test in `gridops-core` lib: `fleet_health::classifier_cache_contract_tests::classifying_inside_a_gitlab_write_transaction_holds_the_lock_briefly` (436 passed, 1 failed). It is a 50 ms lock-speed check; host load average was 14-17 on 16 cores. Re-run alone, 3 of 3 pass (0.27 s). `git diff 66e044a -- crates/gridops-core` is empty and `gridops-core` does not depend on the host agent, so this is a pre-existing load flake, not caused by #300. Same result as F reported. Not blocking; advisory.
- Server start / API smoke: N/A (the pass is an agent background task with no HTTP surface; behavior is covered through the stand-in `docker` in `tests/package_cache.rs`).

## Tier 2 results
- Coverage per criterion: PASS (table below).
- Test quality: each new test names one behavior, fails in isolation for the feature's assertion (RED was a valid compile RED over the new items, then assertion failures), and uses the one extended stand-in `docker` (no second stand-in). Mutation spot-check above shows they assert behavior. Proportionate: 9 tests for 6 behavioral criteria plus the two Start-signal directions. PASS
- Type safety / lints: workspace lints forbid unwrap/expect/panic/unsafe; clippy pedantic clean. PASS
- Error handling: a failed npm verify is logged at warn and the pass answers Ok (test); unreadable/FIFO/link entries are evicted or skipped, never read through (tests). PASS
- Security (untrusted tree): no-follow walk with `symlink_metadata`, open with `O_NONBLOCK` plus inode re-check, bounded index read, `--` before paths, `--mount type=bind`, hardened container flags, no `sh -c`. Check-then-open race is reviewed by reading only (no test; noted by F and T-red). PASS (advisory)
- Data integrity: second hash under the lock before deletion; Start cuts npm short via `docker rm -f`; cacache atomic writes. PASS
- Migration safety: N/A.
- Playwright: N/A (no UI, none in project for this surface). U is N/A.
- Evidence appendix: `evidence.md` already lists F's four unchanged-code facts with verbatim excerpts; I re-read each against source (`docker()`, `missing()`, `used_bytes`, `add_package_cache`'s `starting()` call) and they match. The tests rely on nothing further outside the diff.
- Cross-check of F's results: all F-reported commands reproduced with the same outcomes (including the single core flake).

## Acceptance criteria status
1. Mismatched `.crate` + src evicted, good one kept: PASS (`a_crate_that_does_not_match_its_index_checksum_is_evicted_with_its_source`)
2. Orphan src deleted, links never followed: PASS (`an_orphaned_source_is_evicted_and_links_are_never_followed`)
3. Nothing happens while a runner runs: PASS (`the_pass_does_nothing_while_a_runner_runs`, `no_runner_runs_only_when_the_listing_names_no_container`)
4. npm verify args with cache mounted; failure logged only: PASS (`npm_cache_verify_gets_the_cache_npm_folder_through_a_bind_mount`, `npm_cache_verify_runs_in_a_named_container_and_its_failure_is_only_logged`)
5. Start during verify gets the lock within 5 s, container `docker rm -f`ed: PASS (`a_start_during_npm_verify_gets_the_lock_within_5_s_and_the_container_is_removed`, `a_start_that_waits_before_npm_verify_begins_still_gets_the_lock_within_5_s`)
6. Deletion container: one run, args after `--`, bind mount, hardening: PASS (`the_pass_deletes_its_evictions_in_one_hardened_container_after_a_double_dash`)
7. Clippy and workspace tests pass; docs describe the pass: PASS for clippy, host-agent tests and docs (`docs/fleet-agent.md` "Integrity pass"); the workspace has the one unrelated load-flake in `gridops-core` that passes alone.

## Blocking issues
None.

## Advisory notes
- The `gridops-core` speed test is flaky on a loaded host; unrelated to #300 (worth its own issue).
- Not run against real Docker or the real pl-runner image: `--entrypoint npm` with `--cap-drop ALL` and `--network none`, `npm cache verify` as root, `rm -rf --` from `--workdir`. The stand-in covers arguments only. Worth a manual check on a real host.
- The warn line for a failed npm verify has no exit code (F deviation, matches A warn 6); the test only requires npm's stderr.
- The npm container name (A warn 3) is not pinned by a test.
