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

## F (Phase 6, implementation) - 2026-12-22
- **Decided:**
  - The setting is a boolean in each profile's `config_json`, removed when off. The 1024 MiB cap is a constant.
  - A stored setting that no longer fits makes the pool's work wait with `invalid_profile` rather than fail the scheduling slice.
  - Over HTTP, a refusal for lack of memory names the field `inMemoryTmp`.
  - No scope split: more than six files, but one setting passed through its layers.
- **Assumed:**
  - T's rule (at most half the memory limit) stands. It is one function, `in_memory_tmp_fits`, if the operator chooses another.
  - The API and the reconciler are upgraded together, since both read the profile.
- **Hedged:**
  - No runner image was checked for files in `/tmp`.
  - The agent was not run against an older API's real binary.
- **Evidence:**
  - All tests of the three changed crates pass, and so does the real-container test (handoff-F.md).
  - Source facts outside the diff are in evidence.md.

## T (Phase 7, GREEN) - 2026-12-22
- **Decided:**
  - PASS: no production change is needed.
  - Added tests for the two behaviors F reported as untested (a stored cap with no room waits with `invalid_profile`; the HTTP refusal names `inMemoryTmp`).
  - The compat test now reports a stand-in Docker backend with `in_memory_tmp`, so the agent rollout gate covers backend capabilities.
- **Assumed:**
  - Commit 872975e (the base of this branch) stands for the older control plane. The deployed commit is not known here.
- **Hedged:**
  - The full run had 14 `gridops-manager` failures, `path must be shorter than SUN_LEN`, from this session's long temporary directory. That crate is unchanged and passes 117 of 117 with a short one.
  - An API rollback while agents have reported the capability was read from code, not run.
- **Evidence:**
  - Workspace tests, clippy, format, the real-container test, the web job and the compat gate (handoff-T-green.md).
  - Five temporary breaks of the production code each failed their own test; the old API binary refused the agent with stripping removed. All breaks were reverted.

## R (combined review) - 2026-12-22
- **Decided:**
  - PASS: no drift or duplication, and the work matches the brief. Two `warn` findings: the runner's diagnostics log is lost with a stopped runner (docs), and the web form's refusal does not name the setting.
- **Assumed:**
  - The brief's "Work" section serves as the Reuse map; it has no separate table.
  - T's test and compat-gate results stand.
- **Hedged:**
  - No test or container was run in this phase. The API rollback behavior was read from code only.
- **Evidence:**
  - The diff 872975e..c4c824d, the changed source around it, and handoff-R.md.
