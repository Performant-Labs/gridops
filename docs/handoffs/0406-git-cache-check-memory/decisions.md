# Decision journal: #406

## T (Phase 4, RED) — 2026-12-23T00:39:07-07:00
- **Decided:** Ten integration tests with real git on a real tmpfs, and one for the documented setting. Four `Config` methods are the whole contract; the setting is `GRIDOPS_AGENT_GIT_CACHE_CHECK_MEMORY_MB`, default 0. A pack found incomplete in memory is not retried on disk unless room ran out. CI sets `GRIDOPS_TEST_REQUIRE_TMPFS`, so a missing tmpfs fails there.
- **Assumed:** No plan or `handoff-A.md` exists at this rigor; the brief is the only source. The setting's name and its MB unit are acceptable to the operator. A CI container's `/dev/shm` is a tmpfs of at least 64 MB.
- **Hedged:** The memory held is sampled every millisecond, so a very short overshoot could be missed; it can never fail a correct design. Parsing, the real `MemAvailable` reading, the default directory, the systemd unit and the docs' text are left to Phase 6. The host measurement needs an installation.
- **Evidence:** `cargo test -p gridops-host-agent --test git_cache`: 67 passed, 11 failed, each on its own assertion. The 11 passed on a throwaway scratch prototype, and five faults put into it each failed their test.

## F (implementation) — 2026-12-23T00:55:00-07:00
- **Decided:** Copies go in `/dev/shm`, each in a new 0700 directory; the systemd unit is unchanged. One shared reservation, applied to the pack before each byte is written. 1 GiB must stay available beyond the copies, under the agent's cgroup limits too. In memory only a pass, or a failure naming a missing object, counts; anything else runs again on disk.
- **Assumed:** Mirrors use SHA-1 ids, as GitHub's repositories do. An operator lowers the machine's budget by the amount, as the docs say.
- **Hedged:** The reservation is an estimate; one that is too small costs a second check on disk, never a wrong result. On cgroup v1 the disk is always used. Writes per check on a CI host are still to be measured.
- **Evidence:** 78 Git cache tests and 58 unit tests pass. For a mirror of this repository the copy held 68,087,808 bytes against a computed limit of 68,102,919.

## T (Phase 6, GREEN) — 2026-12-23T01:17:45-07:00
- **Decided:** PASS. No production change. Nine tests added: one integration test for a copy that cannot be written in memory, seven unit tests in `memory.rs` and one for the setting. The Phase 4 stand-in trait is removed.
- **Assumed:** The 14 `gridops-manager` failures (`path must be shorter than SUN_LEN`) come from the run's long `TMPDIR`: that crate is unchanged and all 117 of its tests pass with a short one.
- **Hedged:** The workspace suite ran in parts rather than a second time whole. The agent binary was not started against a server. Disk writes per check on a CI host are still to be measured.
- **Evidence:** 66 unit and 79 Git cache tests pass on a real tmpfs, clippy and fmt clean. Five faults put into the production code each failed a test and were restored.

## R (combined review) — 2026-12-23T01:22:00-07:00
- **Decided:** PASS. `check` and `check_pack` were extended and there is no parallel path. Four warnings: a stale time bound in `maintenance.rs`, an overclaim in the docs about leftovers with the cache off, no test of the sweep with the amount at 0, and one test that returns silently on cgroup v1.
- **Assumed:** Running every failure in memory that names no missing object again on disk is within the brief, since the disk result is the check as it was before.
- **Hedged:** Tests were not run again; T-green's results are relied on. The macOS build of the new module was read, not compiled. Disk writes per check on a CI host are still to be measured.
- **Evidence:** `git diff b155bdb..22eca3f`; the changed test file removes only one import, the recording `git` script line and one line of `Fixture::restart`.

## F (fix round on PR #416) — 2026-12-23T01:44:42-07:00
- **Decided:** R's findings 1 and 2 are fixed in comments and the docs; no code changed. Findings 3 and 4 are tests, left to T-green. PR-Agent's three findings are R's 2, 3 and 4.
- **Assumed:** A reboot clears `/dev/shm`, as it does wherever that is a tmpfs.
- **Hedged:** The tests ran before T-green's changes and must run again before the push. Disk writes per check on a CI host are still to be measured.
- **Evidence:** fmt and workspace clippy clean; 21 Git cache unit tests and 79 integration tests pass on a real tmpfs, on top of the merge of `origin/master`.

## T (Phase 7, fix round on PR #416) — 2026-12-23T02:04:54-07:00
- **Decided:** PASS. Tests only: a restart with amount 0 removes a leftover copy (R 3), and the real-memory test writes a `SKIPPED` line naming cgroup v1 (R 4). It now skips only when the v1 memory controller is listed, so another unreadable limit fails it. No production change.
- **Assumed:** Six build jobs, as the request for this round says, in place of the brief's two.
- **Hedged:** The workspace suite ran in two parts, `gridops-manager` under a short `TMPDIR`. The `SKIPPED` path was shown with a substituted cgroup line, not on a cgroup v1 machine. Disk writes per check on a CI host are still to be measured.
- **Evidence:** 21 Git cache unit tests and 80 integration tests pass on a real tmpfs; fmt and workspace clippy clean. With `remove_leftovers` inside the `if`, only the new test failed; restored.

## R (combined review, fix round on PR #416) — 2026-12-23T02:07:36-07:00
- **Decided:** PASS, no new finding. The first round's four warnings are fixed; the round changes comments, docs and tests only.
- **Assumed:** The CI failure on `520afcd` is a timing failure: it is in `gridops-core`, which this branch does not change.
- **Hedged:** Tests were not run again; T-green's results are relied on. The host agent's tests have not yet run in CI, because cargo stopped at the `gridops-core` failure. Disk writes per check on a CI host are still to be measured.
- **Evidence:** `git diff e8c6f12..22a7868`; the log of CI run 51285877561; `origin/master` is e8c6f12.
