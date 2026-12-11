# Handoff-T-green: Phase 7 - Shared host package cache (npm, Cargo) (#298)

**Date:** 2026-12-09
**Branch:** feat/298-package-cache (head 9bc5626, F's implementation)
**Issue:** #298
**Handoff-F reviewed:** docs/handoffs/0298-package-cache/handoff-F.md
**Handoff-T-red:** docs/handoffs/0298-package-cache/handoff-T-red.md

## GREEN confirmation
Run through the run's build env and process guard (uid 1001, so the unwritable-state-dir case runs, not skipped):
`cargo test -p gridops-host-agent`
- lib 30 passed; main 0; dispatch 8; docker_gitlab 10; docker_runtime 1+1+2 (reruns); **package_cache 7 passed, 0 failed**; version 1. All ok.
- The 7 authored tests: only_the_exact_value_on_turns_the_package_cache_on, the_cache_is_emptied_only_when_over_the_limit_and_no_runner_runs, a_github_runner_gets_the_package_cache_mount_and_variables_and_nothing_else, a_gitlab_runner_never_gets_the_package_cache, a_cached_start_creates_missing_folders_and_refuses_without_a_usable_state_dir, the_hourly_check_empties_a_full_cache_only_when_no_runner_runs, two_cargo_fetches_sharing_the_runner_cargo_home_both_succeed.

**Spot-check (behavior removed -> test fails):** in a scratch copy of HEAD (in a temp dir, removed afterwards; the worktree is untouched) I dropped the "no runner is running" half of `should_empty`. `the_cache_is_emptied_only_when_over_the_limit_and_no_runner_runs` and `the_hourly_check_empties_a_full_cache_only_when_no_runner_runs` both FAILED (5 passed, 2 failed). T-red already recorded eight further mutations caught against the stub.

No test was wrong: F flagged none, and I changed no test in this phase.

## Tier 1 results
- `cargo test -p gridops-host-agent` -> all green (above). PASS
- `cargo fmt --all --check` -> clean. PASS
- `cargo clippy --workspace --all-targets --locked -- -D warnings -A clippy::unused_async_trait_impl` -> Finished, no warnings. PASS
- Build/compile: covered by the above. PASS
- Server start / API smoke: N/A (a CLI agent; no server or HTTP endpoint changed). The Docker behaviour is exercised through the stand-in `docker` in the tests.
- F's reported command results reproduced exactly (same counts, same fmt/clippy results). F's note that `cargo doc -D warnings` fails on a pre-existing link at dispatch.rs:125 is outside this diff; CI does not run rustdoc.

## Tier 2 results
- **Coverage per AC:** AC1-AC5 each have a test (below). AC7 (docs/CHANGELOG/main.rs doc comment) is present in the diff (docs/fleet-agent.md, CHANGELOG.md, main.rs header). PASS
- **Test quality (test-quality.md section 7):** each test names one behavior and fails in isolation for the right reason (feature assertion, per T-red). Tiers are the cheapest sufficient: two pure unit tests, the rest integration with a stand-in docker, one real-cargo end-to-end for AC5. No duplicates. 7 tests for this change is proportionate. PASS
- **Type safety:** Rust; no `unsafe`, no `unwrap` in the new production code. PASS
- **Error handling:** `prepare` NotFound/PermissionDenied -> `Configuration, false`; other IO -> `Runtime, true`; the first two tested, the third read only (listed under gaps). The hourly task logs failures and never ends `serve`. PASS
- **Data integrity:** `DirBuilder::create` (never `create_dir_all`) so the state dir is never created; an existing folder is kept; a file in a folder's place is an error; the emptying is a rename under the write lock, then deletion through a throwaway container (not `std::fs`), with leftovers retried. The RwLock stops the check from deciding "idle" while a cached runner starts. PASS (lock reviewed by reading)
- **API contract:** `--mount type=bind,...` (no `-v`), read-write, three variables, GitLab never gets it; the arguments come before the image. Matches the brief and A's seams. PASS
- **Security:** the cache is opt-in (exact `on`), off with a helper socket (warned), emptying by a networkless, cap-dropped container. The trust and Cargo-home caveats are documented. PASS
- **Migration safety:** N/A (no schema change).
- **Playwright:** N/A (no web UI in this change).
- **Evidence appendix:** `evidence.md` has seven entries from F. I checked the load-bearing ones against source (GitLab early return, image appended after the cache block, the label, `remove_shared_folder`). The tests rely on nothing further in unchanged code, so I added no entries.

## Acceptance criteria status
- AC1 (off unless exactly `on`; on adds mount + 3 variables, nothing else changes): PASS, `only_the_exact_value_on_turns_the_package_cache_on`, `a_github_runner_gets_the_package_cache_mount_and_variables_and_nothing_else`.
- AC2 (GitHub only, GitLab none): PASS, `a_github_runner_gets_...` and `a_gitlab_runner_never_gets_the_package_cache`.
- AC3 (missing folders created at 0755; missing/unwritable state dir refuses the Start): PASS, `a_cached_start_creates_missing_folders_and_refuses_without_a_usable_state_dir`.
- AC4 (hourly check empties only when over the limit and no runner runs, whole-tree size, privileged emptying): PASS, `the_cache_is_emptied_only_when_over_the_limit_and_no_runner_runs`, `the_hourly_check_empties_a_full_cache_only_when_no_runner_runs`.
- AC5 (two concurrent jobs share the Cargo home): PASS, `two_cargo_fetches_sharing_the_runner_cargo_home_both_succeed` (real cargo, offline registry). The lossy-host cold/warm `npm ci` measurement is the operator's rollout step.
- AC7 (docs): present in the diff.

## Blocking issues
None.

## Advisory notes
- **Untested wiring (for S and the diff gate):** `main.rs` (`package_cache()`, the helper-socket off switch, the `_MAX_GB` parse and GB->bytes, the hourly loop), the Start/check RwLock, the `Runtime, true` mapping, and log levels. Reviewed by reading: they look correct. `Duration::from_hours` needs a recent Rust; CI's 1.98.1 builds it.
- **Listing scope:** the check counts every labelled runner container (GitLab included), so a machine that always runs a runner never gets its cache emptied. This is documented and fails safe.
- **move_aside:** if the rename succeeds and the following `prepare()` fails, the root is gone until the next Start's `prepare` recreates it. The Start refuses cleanly in that case, so this is low risk.
- **A comma in the state dir** would break the CSV `--mount` value; real state dirs have none.
- Windows was not compiled (mode bits are `cfg(unix)`).
- No UI surface: U is N/A.
