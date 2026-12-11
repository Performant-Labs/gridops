# Handoff-T-green: Phase 7 - Playwright browser cache on the machine, verified by hash (#304)

**Date:** 2026-12-10
**Branch:** feat/304-playwright-cache
**Issue:** #304
**Handoff-F reviewed:** docs/handoffs/0304-playwright-cache/handoff-F.md
**Handoff-T-red:** docs/handoffs/0304-playwright-cache/handoff-T-red.md

## GREEN confirmation
F changed production files and docs only (`git diff 9731c0d..HEAD --stat`: no file under `tests/`). F reports no test that looks wrong, and none needed repair.

```
$ cargo test -p gridops-host-agent       (run under the run's build env and process guard)
lib 32, main 0, dispatch 8, docker_gitlab 11, docker_runtime 4 (+1+1), git_cache 9, package_cache 7,
playwright_cache 10, runner_cache 17, version 1  -> every suite ok, 0 failed
```
`tests/playwright_cache.rs`: 10 passed, 0 failed (2.31 s). `tests/runner_cache.rs` is unchanged and 17/17 green, which is the regression check for moving the verified-tree code.

**Spot-check that the tests pin behavior.** In a scratch copy of HEAD under `$TMPDIR` (removed on exit; the worktree was never touched), I made harvest accept any directory name and ignore the `INSTALLATION_COMPLETE` marker. Result: 8 passed, 2 failed (`harvest_refuses_escaping_links_special_files_and_names_off_the_pattern` and `cleanup_harvests_only_complete_browsers_after_the_container_is_removed`). The other 22 mutations were run against stub v2 in Phase 4.

## Tier 1 results
| Check | Command | Result |
|---|---|---|
| Format | `cargo fmt --all --check` | PASS (clean) |
| Host-agent tests | `cargo test -p gridops-host-agent` | PASS (above) |
| Workspace tests | `cargo test --workspace` | PASS: every suite `ok`, 0 failed (437, 194, 172, 156, 117 ... ; ignored tests are existing ones) |
| Clippy, AC6's literal command | `cargo clippy --workspace --all-targets --keep-going -- -D warnings` | **FAIL, pre-existing**: 7 errors, all `unused async for async trait impl function with no .await statements` (`clippy::unused_async_trait_impl`, rustc 1.98) in `gridops-api` (3 sites), `gridops-host-agent` `helper.rs:188` and `native.rs:200`, `gridops-manager` `main.rs`, `gridops-tart-agent` `main.rs`. None of these files is in this change's diff. |
| Clippy, that lint allowed | `... -- -D warnings -A clippy::unused_async_trait_impl` | PASS (clean, every crate, every target, including all files this change touches) |
| Server start / API smoke | n/a | Not applicable: the host agent's behaviour is covered through the stand-in `docker` in the integration tests; no HTTP surface changes. |

## Tier 2 results
- **Coverage per criterion:** PASS (table below).
- **Test quality:** PASS. Each of the 10 tests names one behavior, runs through the cheapest tier that can see it (one unit test on `enabled`/`DEFAULT_MAX_GB`, the rest integration through the stand-in `docker` because harvest and Prepare have no public entry point), and asserts outcomes (stored files, manifests, eviction, `docker create` arguments), not call structure. The suite is proportionate: no test duplicates another, and the one cross-cache test is the only place both interact. Nothing to delete or merge.
- **Type safety:** PASS. No `unsafe`, `unwrap()` or `expect(` in `playwright_cache.rs` or `verified_tree.rs`; clippy clean on changed files.
- **Error handling:** PASS. Mismatch, missing manifest, expiry, partial install, hostile links, FIFO, bad names, failed Start and orphaned folders each have a test. An unparseable `..._MAX_GB` goes through the shared warn-and-default `max_gb` (in `main.rs`, which has no tests; reviewed by reading, listed in T-red as left for S).
- **Data integrity / security:** PASS. Name check `^[a-z_]+-[0-9]+$` is hand-written and correct (read `browser_name`); the marker is checked through `symlink_metadata` as a regular file; harvest copies into agent-owned staging and never renames the job's directory; eviction re-checks the folder's identity under the exclusive lock.
- **Migration safety:** N/A (no schema). The refactor keeps `runner_cache` manifests byte-identical (`skip` is empty there) and its 17 tests green.
- **API contract:** PASS. Names match the brief's rules 2 and 3; manifest is `store/<name>.sha256` per A finding 1.
- **Playwright / e2e:** N/A (Rust crate, no browser tests).
- **Evidence appendix:** `evidence.md` lists F's two unchanged-code facts (`container_mounts` output shape, `remove_shared_folder`). My tests rely on nothing further outside the diff other than the stand-in `docker` they ship, so I added nothing.
- **F's results cross-checked:** every number F reported reproduced (playwright_cache 10, runner_cache 17, the workspace totals, and the same 7 clippy errors; clean with the lint allowed).

## Acceptance criteria status
1. Setting unset leaves `docker create` unchanged: PASS (`a_github_runner_gets_only_the_playwright_mount_and_variable`).
2. Changed file evicted and not copied; good entry copied with marker: PASS (`prepare_copies_only_browsers_that_match_their_manifest`).
3. Harvest stores only marked installs, with a verifying manifest; partial removed with the folder: PASS (`cleanup_harvests_only_complete_browsers_after_the_container_is_removed`).
4. Harvest refuses absolute links, escaping links, FIFOs, bad names: PASS (`harvest_refuses_escaping_links_special_files_and_names_off_the_pattern`).
5. Cap evicts oldest-harvested first, touches nothing outside `playwright-cache/store/`; 30-day expiry: PASS (`over_the_cap_...`, `the_pass_evicts_damaged_unrecorded_and_expired_browsers`).
6. Clippy and workspace tests pass; docs section: PARTIAL. Workspace tests PASS; `docs/fleet-agent.md` has the "Playwright browser cache" section (line 792), the settings rows (313-314) and the `STATE_DIR`/`HELPER_SOCKET` rows. The literal clippy command fails only on the 7 pre-existing `unused_async_trait_impl` errors in files outside this change (see Advisory notes).

## Blocking issues
None for F's production code. The one open item (AC6's clippy command) is not caused by this change and is not fixable inside it without editing seven unrelated files in four crates.

## Advisory notes
- **AC6 clippy decision for O/S/the operator:** the literal command fails on the toolchain's new lint in code this change does not touch (T-red saw the same two host-agent sites on clean code). Either fix them in a separate small change or accept "clean with that one lint allowed" for this story. The change's own files are clean.
- `main.rs` (`max_gb`, off with `GRIDOPS_AGENT_HELPER_SOCKET`, the hourly task) has no tests, as on #297-#299; S should read it.
- Lock fairness ("at most one entry's copy") is documented, not tested or measured on the lossy host's disk.
- No UI surface: U is N/A.
