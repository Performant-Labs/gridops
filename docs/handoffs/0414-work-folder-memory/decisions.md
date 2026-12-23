# Decisions: #414 a job's work folder in memory

## T (Phase 4, RED) - 2026-12-23
- **Decided:**
  - Something must hold the volume mounted from Start to Cleanup; the prototype used a small second container per runner. The tests require the result, not that means.
  - Reserve: 2,304 MiB (test database 1,280 + Git cache 1,024).
  - A bad entry disables only its own pool; a pool named twice is refused altogether.
  - The use logged is the use at the job's end, not the highest.
  - A Start that fails with the volume, at create or at start, is tried once more on disk.
  - The sweep runs with or without the setting, and only takes volumes of its own work root.
- **Assumed:**
  - "One clear log line" for a missing setting means none at warn level: such a host behaves as today.
  - The real-Docker tests stay `#[ignore]`d, as the crate's existing one is, so CI does not run them.
- **Hedged:**
  - Checked only on a rootless daemon; CI hosts run a rootful one.
  - In the worktree 12 of 13 tests fail on a missing test hook. Their failure on behavior was shown in a scratch copy with only the hooks.
- **Evidence:**
  - By hand on Docker 29.1: a tmpfs volume is empty again once its last container exits, and keeps its files while another running container mounts it.
  - 13 failing tests; all pass on a scratch prototype; ten single breaks were each caught (handoff-T-red.md).

## F (Phase 5, implementation) - 2026-12-23
- **Decided:**
  - A second small container per runner (the holder) keeps the volume mounted from Start to Cleanup and does what the agent cannot do in a volume.
  - Everything Docker-side is in one new submodule of `docker.rs`; the runner cache still knows nothing of Docker.
  - Cleanup copies out only finished tools the store lacks and the files that name Go versions, frees the memory, then harvests from the copy.
  - The setting is also read by the separate helper process, since that is where the containers are made.
- **Assumed:**
  - Runner images have a shell with `stat`, `find`, `head`, `df` and `sleep`. Without them the folder is on disk.
  - A volume name with the environment's id is never taken: the id is a fresh random UUID.
- **Hedged:**
  - A volume that a leftover container of the job still mounts cannot be removed at Cleanup. It is logged, and the sweep at the next agent start tries again.
  - Checked on a rootless daemon only.
- **Evidence:**
  - All 13 tests of `work_in_memory.rs` pass, six of them on a real Docker 29.1; the crate's other tests pass (handoff-F.md, evidence.md).

## T (Phase 6, GREEN) - 2026-12-23
- **Decided:**
  - PASS: no production code must change.
  - Added three stand-in tests for F's untested behaviour (mount points that cannot be made, a runner container already gone, a volume still in use); removed the temporary `Contract` trait.
  - The broken settings-table row in `docs/fleet-agent.md` is advisory: it is a one-line documentation fix, not a production code change.
- **Assumed:**
  - The host agent's crate is the full impacted suite; no other crate's code changed.
- **Hedged:**
  - Rootless daemon only. A second Start for a live environment was read in the code, not exercised.
- **Evidence:**
  - 16 of 16 tests in `work_in_memory.rs`; the crate's suite under the temp-leak check; eight single breaks each caught (handoff-T-green.md).

## R (Phase 7, combined review) - 2026-12-23
- **Decided:**
  - REWORK (production): one blocking finding, the settings-table row in `docs/fleet-agent.md` that a blank line cuts off. No code change is required.
  - No parallel path: the holder and the new submodule are justified, and the existing readers, the harvest and the Go read are reused.
- **Assumed:**
  - T's test results stand; no test was run again.
- **Hedged:**
  - The teardown of a live holder and link by a second Start was read in the code, not exercised (warning only).
  - Whether the binary-level test is skipped on CI was not checked.
- **Evidence:**
  - handoff-R.md, findings 1 to 9.

## F (Phase 5, round 2) - 2026-12-23
- **Decided:**
  - Fixed R's findings 1 to 4, 7 and 9.
  - Finding 6 needs no code: a second Start of a live runner answers with its container and never reaches the folder in memory.
  - Finding 8 stays: sharing the pool-name check means changing `gridops-core`, which is out of scope.
- **Assumed:**
  - The worst case for jobs that write from other containers adds the whole cap per runner.
- **Hedged:**
  - If Docker fails to answer the first look for the container and then recovers at once, finding 6 can still happen. By reading only.
  - Finding 5 is T's; whether CI skips that test was not checked.
- **Evidence:**
  - All 16 tests of `work_in_memory.rs` and the crate's suite pass; a second Start was run in a scratch copy (handoff-F.md, evidence.md).

## T (Phase 7, GREEN, round 2) - 2026-12-23
- **Decided:**
  - PASS: no production code must change.
  - The binary test skips on a host with a readable agent folder, and in a container only when `work/` holds a link; a skip is now visible.
  - Added one stand-in test: a second Start of a live runner leaves its folder in memory alone.
- **Assumed:**
  - A `/.dockerenv` file means no host agent writes to the agent folder the test can see.
- **Hedged:**
  - CI's run of the binary test was not observed. Rootless daemon only.
- **Evidence:**
  - 17 of 17 in `work_in_memory.rs`; the crate's suite under the temp-leak check after a clean rebuild; three breaks each caught; the binary test run and skipped in throwaway containers (handoff-T-green.md).

## R (Phase 7, combined review, round 2) - 2026-12-23
- **Decided:**
  - PASS: round 1's blocking finding is fixed, and no new blocking finding.
  - Round 1's finding 6 is withdrawn: a repeated Start answers with the existing container. The case that remains is a warning.
  - `pool_name` repeating the core check stays a warning, for the operator to file.
- **Assumed:**
  - T's round 2 test results stand; no test was run again.
- **Hedged:**
  - The remaining second-Start case was read in the code, not exercised. CI's run of the binary test was not observed. Rootless daemon only.
- **Evidence:**
  - handoff-R.md (round 2); a trial merge with origin/master has no conflict.
