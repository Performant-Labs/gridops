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
