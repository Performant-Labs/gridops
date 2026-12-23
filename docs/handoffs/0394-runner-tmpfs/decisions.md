# Decisions: #394 in-memory /tmp for a pool's runners

## T (Phase 4, RED) - 2026-12-22
- **Decided:**
  - The pool setting is a boolean, `inMemoryTmp`, off by default and kept when a client leaves it out. The cap is fixed at 1024 MiB and travels in the command as `in_memory_tmp_mib`.
  - The cap may take at most half of the runner's memory limit (so 2048 MiB is the smallest pool). Both the save and the command check refuse more.
  - An agent declares the ability in its backend capabilities, gated by a new protocol version 3 (the 9290306 approach). Admission sends the field only to a backend that declared it, and otherwise admits the runner without it.
  - No migration.
- **Assumed:**
  - "Does not fit" means over half the memory limit. The brief gives no number; the issue's older "a quarter" would also allow the 4 GB case. The operator or R may choose another.
  - Refusing at save counts as "refuse, or clearly report".
- **Hedged:**
  - Files a runner image ships in `/tmp` would be hidden; no image was inspected.
  - Rolling back the API or an agent while a pool has the option on is left to documentation.
  - The real-container test is ignored in CI and proves ENOSPC with an otherwise idle job: a job that also fills its own memory can still be killed, as today.
- **Evidence:**
  - 13 failing tests, each for the missing feature (handoff-T-red.md). All passed against a scratch prototype, and three deliberate breaks were caught.
  - A real throwaway container with a 1 GiB tmpfs and a 2 GiB limit: "No space left on device", `oom_kill 0`, and memory use of about 1.08 GB, so the pages are charged to the container.
  - The first re-run in the worktree reused the prototype's build output from the shared target dir and passed falsely. The workspace packages were cleaned from it, and the RED above comes from the rebuild.
